//! From the workspace root:
//! `NEOISM_AGENT_DISABLE_MODELS_FETCH=1 nice -n 15 cargo run --locked --jobs 1 -p neoism-agent-server --example compose_job_smoke`
//!
//! Checks live handoff, ephemeral jobs and both restartable checkpoint modes across a graceful embedded Agent
//! restart. Only the fake model listens on a socket (ephemeral loopback port).

use std::{sync::atomic::{AtomicUsize, Ordering}, time::{Duration, SystemTime, UNIX_EPOCH}};

use anyhow::{anyhow, ensure, Context, Result};
use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    routing::post,
    Json, Router,
};
use futures::StreamExt;
use neoism_agent_core::event_type;
use neoism_agent_server::{standard_services, EmbeddedAgent, EmbeddedOptions};
use serde_json::{json, Value};

const FIRST: &str = "Launch the background compose smoke job before restart.";
const SECOND: &str = "Launch the background compose smoke job after restart.";
const LIVE: &str = "Start compose in foreground and hand it off if the fixture is still running.";
const LIVE_INLINE: &str = "Complete the handoff-enabled composition before the cutoff.";
const SAVE_ONLY: &str = "Save a background composition checkpoint without enabling resume.";
static LIVE_CALLS: AtomicUsize = AtomicUsize::new(0);
static PAGE_CALLS: AtomicUsize = AtomicUsize::new(0);
static RELEASE_LIVE_CALL: tokio::sync::Notify = tokio::sync::Notify::const_new();
const WAIT_START: &str = "Start a background wait until ";
const WRONG_MODE: &str = "Attempt foreground resume of checkpoint ";
const WRONG_MODEL: &str = "Attempt background resume with a different model for checkpoint ";
const MIXED_START: &str = "Checkpoint a mixed native and MCP script.";
const MIXED_RESUME: &str = "Resume the mixed native and MCP checkpoint ";
const WAIT_RESUME: &str = "Resume the background wait checkpoint ";
const SESSION_START: &str = "Checkpoint a read of the owning session title.";
const SESSION_RESUME: &str = "Resume the owning session title checkpoint ";
const SESSION_REUSE: &str = "Reuse the owning session title checkpoint ";
const BEFORE_TITLE: &str = "Session title before restart";
const AFTER_TITLE: &str = "Session title after restart";
const TIMEOUT: Duration = Duration::from_secs(20);

// Only the fixture prompts can trigger tool calls, and only if the real product offers compose.
// Follow-up and auxiliary generations receive an ordinary text response.
async fn fake_model(
    Json(request): Json<Value>,
) -> ([(header::HeaderName, &'static str); 1], String) {
    let messages = request["messages"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let latest_user = messages
        .iter()
        .rposition(|message| message["role"] == "user");
    let compose_offered = request["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|tool| tool["function"]["name"] == "compose")
    });
    let job = latest_user.and_then(|index| {
        let (id, arguments) = compose_call(messages[index]["content"].as_str()?.trim())?;
        let already_called = messages[index + 1..].iter().any(|message| {
            message["tool_call_id"] == id
                || message["tool_calls"]
                    .as_array()
                    .is_some_and(|calls| calls.iter().any(|call| call["id"] == id))
        });
        (compose_offered && !already_called).then_some((id, arguments))
    });

    let (delta, finish) = match job {
        Some((id, arguments)) => (
            json!({"role":"assistant","tool_calls":[{"index":0,"id":id,"type":"function",
                "function":{"name":"compose","arguments":arguments.to_string()}}]}),
            "tool_calls",
        ),
        None => (
            json!({"role":"assistant","content":"Compose job smoke"}),
            "stop",
        ),
    };
    let chunk = json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]});
    let end = json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}],
        "usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}});
    (
        [(header::CONTENT_TYPE, "text/event-stream")],
        format!("data: {chunk}\n\ndata: {end}\n\ndata: [DONE]\n\n"),
    )
}

fn compose_call(prompt: &str) -> Option<(&'static str, Value)> {
    let simple = |answer| json!({"background":true,"code":"return input.answer;","input":{"answer":answer}});
    if prompt == "SDK retained result budget" {
        Some(("call_large", json!({"background":true,"code":r#"
            const schema = JSON.parse(describe('tools.neoism.read').inputSchemaJson);
            if (!schema.properties.filePath || describe('neoism.compose') !== null) throw 'bad catalog';
            for(let i=0;i<18;i++){await tools.neoism.read({filePath:'large.txt'});}return 1;
        "#})))
    } else if prompt == FIRST {
        Some(("call_before_restart", simple(41)))
    } else if prompt == SECOND {
        Some(("call_after_restart", simple(42)))
    } else if prompt == LIVE {
        Some(("call_live", json!({"handoffAfterMs":1000,"code":
            "return (await tools.smoke_mcp.echo({before:true,live:true})).data.before;"})))
    } else if prompt == LIVE_INLINE {
        Some(("call_live_inline", json!({"handoffAfterMs":5000,"code":"return 'inline';"})))
    } else if prompt == SAVE_ONLY {
        Some(("call_save_only", json!({"background":true,"durable":true,"code":"suspend(); return 1;"})))
    } else if let Some(deadline) = prompt.strip_prefix(WAIT_START) {
        Some((
            "call_wait_start",
            json!({"backgroundWait":true,"input":deadline.parse::<u64>().ok()?,
                "code":"return await tools.neoism.durable_wait_until({deadlineMs:input});"}),
        ))
    } else if let Some(checkpoint) = prompt.strip_prefix(WRONG_MODE) {
        Some(("call_wrong_mode", json!({"resume":checkpoint})))
    } else if let Some(checkpoint) = prompt.strip_prefix(WRONG_MODEL) {
        Some(("call_wrong_model", json!({"backgroundWait":true,"resume":checkpoint})))
    } else if prompt == MIXED_START {
        Some(("call_mixed_start", json!({"durable":true,"code":
            r#"
                const file = await tools.neoism.read({filePath:'fixture.txt'});
                const before = file.output.includes('before restart');
                async function* pages() {
                    let cursor = 1;
                    do {
                        const page = (await tools.smoke_mcp.echo({before, page: cursor})).data;
                        cursor = page.next;
                        yield page;
                    } while (cursor !== null);
                }
                const seen = [];
                for await (const page of pages()) {
                    seen.push([page.page, page.before]);
                    if (seen.length === 1) suspend();
                    if (seen.length === 2) break;
                }
                return seen;
            "#
        })))
    } else if let Some(checkpoint) = prompt.strip_prefix(MIXED_RESUME) {
        Some(("call_mixed_resume", json!({"resume":checkpoint})))
    } else if let Some(checkpoint) = prompt.strip_prefix(WAIT_RESUME) {
        Some((
            "call_wait_resume",
            json!({"backgroundWait":true,"resume":checkpoint}),
        ))
    } else if prompt == SESSION_START {
        Some(("call_session_start", json!({"backgroundSession":true,"code":
            "if (describe('neoism.read') !== null || describe('smoke_mcp.echo') !== null) { throw 'unexpected catalog'; } let refused = false; try { await tools.neoism.read_session_title({sessionId:'other'}); } catch (error) { refused = true; } if (!refused) { throw 'accepted an out-of-schema selector'; } const before = (await tools.neoism.read_session_title({})).output; suspend(); const after = (await tools.neoism.read_session_title({})).output; return {before:before,after:after};"
        })))
    } else if let Some(checkpoint) = prompt.strip_prefix(SESSION_RESUME) {
        Some(("call_session_resume", json!({"backgroundSession":true,"resume":checkpoint})))
    } else if let Some(checkpoint) = prompt.strip_prefix(SESSION_REUSE) {
        Some(("call_session_reuse", json!({"backgroundSession":true,"resume":checkpoint})))
    } else {
        None
    }
}

async fn fake_mcp(Json(request): Json<Value>) -> Json<Value> {
    if request["method"] == "tools/call" && request["params"]["arguments"]["live"] == true {
        LIVE_CALLS.fetch_add(1, Ordering::SeqCst);
        if tokio::time::timeout(TIMEOUT, RELEASE_LIVE_CALL.notified()).await.is_err() {
            return Json(json!({"jsonrpc":"2.0","id":request["id"],"error":{
                "code":-32603,"message":"smoke never released the in-flight call"
            }}));
        }
    }
    let result = match request["method"].as_str().unwrap_or_default() {
        "initialize" => json!({"protocolVersion":"2024-11-05","capabilities":{"tools":{}},
            "serverInfo":{"name":"smoke_mcp","version":"1"}}),
        "tools/list" => json!({"tools":[{"name":"echo","description":"Echo a fixture boolean",
            "inputSchema":{"type":"object","properties":{"before":{"type":"boolean"},"live":{"type":"boolean"},"page":{"type":"integer"}},"required":["before"]}}]}),
        "tools/call" if request["params"]["arguments"]["page"].is_number() => {
            let requested = request["params"]["arguments"]["page"].as_u64().unwrap_or_default();
            let ordinal = PAGE_CALLS.fetch_add(1, Ordering::SeqCst) as u64 + 1;
            json!({"content": [{"type":"text","text":"fixture page"}], "structuredContent": {
                "page": requested, "next": requested + 1,
                "before": requested == ordinal && request["params"]["arguments"]["before"] == true
            }})
        }
        "tools/call" => json!({"content":[{"type":"text","text":"fixture"}],"structuredContent":
            {"before":request["params"]["arguments"]["before"]}}),
        _ => json!({}),
    };
    Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
}

async fn request(
    agent: &EmbeddedAgent,
    method: Method,
    path: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> Result<Value> {
    let mut builder = Request::builder().method(method.clone()).uri(path);
    if let Ok(token) = std::env::var("NEOISM_AGENT_TOKEN") {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = if let Some(body) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(body.to_string())
    } else {
        Body::empty()
    };
    let label = format!("{method} {path}");
    let (status, bytes) = tokio::time::timeout(TIMEOUT, async {
        let response = agent.request(builder.body(body)?).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
        anyhow::Ok((status, bytes))
    })
    .await
    .with_context(|| format!("{label} timed out"))?
    .with_context(|| label.clone())?;
    ensure!(
        status == expected,
        "{label}: expected {expected}, got {status}: {}",
        String::from_utf8_lossy(&bytes)
    );
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes)
        .with_context(|| format!("{label} returned invalid JSON"))
}

async fn get(agent: &EmbeddedAgent, path: &str) -> Result<Value> {
    request(agent, Method::GET, path, None, StatusCode::OK).await
}

async fn submit(agent: &EmbeddedAgent, session: &str, prompt: &str) -> Result<()> {
    let model = if prompt.starts_with(WRONG_MODEL) { "alternate" } else { "fixture" };
    request(
        agent,
        Method::POST,
        &format!("{session}/prompt"),
        Some(json!({
            "model":{"providerId":"compose-smoke","modelId":model},
            "parts":[{"type":"text","text":prompt}]
        })),
        StatusCode::NO_CONTENT,
    )
    .await?;
    Ok(())
}

async fn wait_turn(agent: &EmbeddedAgent, session: &str) -> Result<()> {
    request(
        agent,
        Method::POST,
        &format!("{session}/wait"),
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    Ok(())
}

async fn terminal_job(agent: &EmbeddedAgent, session: &str) -> Result<Value> {
    let jobs = format!("{session}/compose-jobs");
    let job = tokio::time::timeout(TIMEOUT, async {
        loop {
            let list = get(agent, &jobs).await?;
            let rows = list
                .as_array()
                .ok_or_else(|| anyhow!("expected a job list, got {list}"))?;
            ensure!(
                rows.len() <= 1,
                "expected exactly one launch in the current Agent: {list}"
            );
            if let Some(row) = rows.first() {
                let id = row["jobId"].as_str().context("job summary omitted jobId")?;
                let detail = get(agent, &format!("{jobs}/{id}")).await?;
                ensure!(
                    detail["jobId"] == id,
                    "summary/detail job ID mismatch: {detail}"
                );
                if detail.get("finishedAt").is_some() {
                    return anyhow::Ok(detail);
                }
                ensure!(
                    matches!(detail["status"].as_str(), Some("running" | "stopping")),
                    "unexpected job state: {detail}"
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    match job {
        Ok(result) => result,
        Err(_) => {
            let messages = get(agent, &format!("{session}/messages?limit=6")).await;
            anyhow::bail!("no terminal background compose job in {session}; recent messages: {messages:?}");
        }
    }
}

fn completed_value(job: &Value) -> Result<Value> {
    ensure!(
        job["status"] == "completed",
        "compose job did not complete: {job}"
    );
    let output: Value = serde_json::from_str(
        job["result"]["output"]
            .as_str()
            .with_context(|| format!("missing job output: {job}"))?,
    )?;
    Ok(output["value"].clone())
}

async fn launch_and_finish(
    agent: &EmbeddedAgent,
    session: &str,
    prompt: &str,
    answer: u64,
) -> Result<String> {
    submit(agent, session, prompt).await?;
    let job = terminal_job(agent, session).await?;
    let value = completed_value(&job)?;
    ensure!(
        value.as_f64() == Some(answer as f64),
        "wrong compose result: {value}"
    );
    wait_turn(agent, session).await?;
    Ok(job["jobId"].as_str().context("missing job ID")?.to_owned())
}

async fn new_session(agent: &EmbeddedAgent, query: &str, title: &str) -> Result<String> {
    new_session_with_background_grant(agent, query, title, "local_interactive").await
}

async fn new_session_with_background_grant(
    agent: &EmbeddedAgent, query: &str, title: &str, pattern: &str,
) -> Result<String> {
    create_session(agent, query, title, pattern, false).await
}

async fn create_session(
    agent: &EmbeddedAgent, query: &str, title: &str, pattern: &str, title_grant: bool,
) -> Result<String> {
    let mut permission = vec![
        json!({"permission":"compose","pattern":"*","action":"allow"}),
        json!({"permission":"read","pattern":"*","action":"allow"}),
        json!({"permission":"mcp","pattern":"mcp__smoke_mcp__echo","action":"allow"}),
        json!({"permission":"compose_background","pattern":pattern,"action":"allow"}),
        json!({"permission":"durable_wait_until","pattern":"local_deadline","action":"allow"}),
    ];
    if title_grant {
        permission.push(json!({"permission":"read_session_title","pattern":"owned_session","action":"allow"}));
    }
    let created = request(
        agent,
        Method::POST,
        &format!("/v2/sessions?{query}"),
        Some(json!({"title":title,"permission":permission})),
        StatusCode::OK,
    )
    .await?;
    let id = created["id"]
        .as_str()
        .context("session creation omitted id")?;
    Ok(format!("/v2/sessions/{id}"))
}

async fn live_handoff(agent: &EmbeddedAgent, session: &str) -> Result<()> {
    submit(agent, session, LIVE_INLINE).await?;
    let state = tool_state(agent, session, "call_live_inline").await?;
    let inline: Value = serde_json::from_str(state["output"].as_str()
        .with_context(|| format!("handoff-enabled compose did not return inline: {state}"))?)?;
    ensure!(inline["ok"] == true && inline["value"] == "inline", "wrong inline result: {inline}");
    wait_turn(agent, session).await?;
    ensure!(get(agent, &format!("{session}/compose-jobs")).await? == json!([]),
        "inline composition unexpectedly created a background job");
    submit(agent, session, LIVE).await?;
    let state = tool_state(agent, session, "call_live").await?;
    let ack: Value = serde_json::from_str(state["output"].as_str()
        .with_context(|| format!("live compose did not acknowledge: {state}"))?)?;
    ensure!(ack["status"] == "accepted" && ack.get("pauseUrl").is_none(), "unexpected handoff: {ack}");
    ensure!(LIVE_CALLS.load(Ordering::SeqCst) == 1, "handoff did not acknowledge an in-flight fixture call");
    let id = ack["jobId"].as_str().context("handoff omitted job ID")?;
    let session_id = session.rsplit('/').next().context("missing session ID")?;
    let mut request = Request::builder().uri(format!("/v2/events?tail=true&sessionId={session_id}"));
    if let Ok(token) = std::env::var("NEOISM_AGENT_TOKEN") {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = tokio::time::timeout(TIMEOUT, agent.request(request.body(Body::empty())?))
        .await.context("opening the completion event stream timed out")??;
    ensure!(response.status() == StatusCode::OK && response.headers().get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok()).is_some_and(|value| value.starts_with("text/event-stream")),
        "expected a session event stream");
    RELEASE_LIVE_CALL.notify_one();
    let completion = tokio::time::timeout(TIMEOUT, async {
        let mut events = response.into_body().into_data_stream();
        let mut pending = Vec::new();
        while let Some(chunk) = events.next().await {
            pending.extend_from_slice(&chunk?);
            ensure!(pending.len() <= 1024 * 1024, "event fixture exceeded its buffer limit");
            while let Some(end) = pending.windows(2).position(|window| window == b"\n\n") {
                let frame = std::str::from_utf8(&pending[..end])?;
                if frame.lines().any(|line| line.strip_prefix("event: ") == Some(event_type::SESSION_BACKGROUND_TASK_COMPLETED)) {
                    let data = frame.lines().find_map(|line| line.strip_prefix("data: "))
                        .context("completion event omitted data")?;
                    let event: Value = serde_json::from_str(data)?;
                    if event["data"]["jobID"] == id {
                        return anyhow::Ok(event);
                    }
                }
                pending.drain(..end + 2);
            }
        }
        anyhow::bail!("event stream closed before the compose job completed");
    }).await.context("compose completion event timed out")??;
    ensure!(completion["data"]["sessionID"] == session_id && completion["data"]["status"] == "completed"
        && completion["data"]["result"] == "See the background composition status endpoint.",
        "unexpected completion notification: {completion}");
    let job = terminal_job(agent, session).await?;
    ensure!(job["jobId"] == ack["jobId"] && completed_value(&job)? == true, "wrong live result: {job}");
    ensure!(LIVE_CALLS.load(Ordering::SeqCst) == 1, "live fixture was replayed");
    wait_turn(agent, session).await?;
    expect_checkpoints(agent, session, json!([])).await?;
    println!("PASS: live handoff continued once and emitted a scoped completion notification without a checkpoint");
    Ok(())
}

async fn tool_state(agent: &EmbeddedAgent, session: &str, call: &str) -> Result<Value> {
    tokio::time::timeout(TIMEOUT, async {
        loop {
            let page = get(agent, &format!("{session}/messages?limit=12")).await?;
            let messages = page["items"].as_array().context("missing message list")?;
            for part in messages
                .iter()
                .filter_map(|msg| msg["parts"].as_array())
                .flatten()
            {
                let state = &part["state"];
                if part["tool"] == "compose"
                    && part["callId"] == call
                    && matches!(state["status"].as_str(), Some("completed" | "error"))
                {
                    return anyhow::Ok(state.clone());
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .with_context(|| format!("no terminal compose tool part for {call} in {session}"))?
}

fn unix_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

async fn expect_checkpoints(
    agent: &EmbeddedAgent,
    session: &str,
    expected: Value,
) -> Result<()> {
    let list = get(agent, &format!("{session}/compose-checkpoints")).await?;
    ensure!(
        list == expected,
        "expected checkpoints {expected}, got {list}"
    );
    Ok(())
}

async fn mixed_start(agent: &EmbeddedAgent, session: &str) -> Result<String> {
    submit(agent, session, MIXED_START).await?;
    let state = tool_state(agent, session, "call_mixed_start").await?;
    ensure!(state["status"] == "completed", "mixed launch failed: {state}");
    wait_turn(agent, session).await?;
    let list = get(agent, &format!("{session}/compose-checkpoints")).await?;
    let id = list[0].as_str().with_context(|| format!("missing mixed checkpoint: {list}"))?;
    expect_checkpoints(agent, session, json!([id])).await?;
    ensure!(PAGE_CALLS.load(Ordering::SeqCst) == 1, "pagination did not park after exactly one MCP call");
    Ok(id.to_owned())
}

async fn mixed_resume(agent: &EmbeddedAgent, session: &str, other_session: &str, checkpoint: &str) -> Result<()> {
    expect_checkpoints(agent, session, json!([checkpoint])).await?;
    let details = get(agent, &format!("{session}/compose-checkpoints?details=true")).await?;
    ensure!(details == json!([{"checkpointId": checkpoint, "mode": "foreground"}]),
        "unexpected foreground checkpoint details after restart: {details}");
    let other_details = get(agent, &format!("{other_session}/compose-checkpoints?details=true")).await?;
    ensure!(other_details == json!([]), "foreground checkpoint leaked into a different session: {other_details}");
    request(agent, Method::DELETE, &format!("{other_session}/compose-checkpoints/{checkpoint}"),
        None, StatusCode::NOT_FOUND).await?;
    submit(agent, other_session, &format!("{MIXED_RESUME}{checkpoint}")).await?;
    let refused = tool_state(agent, other_session, "call_mixed_resume").await?;
    ensure!(refused["status"] == "error", "different session resumed foreground checkpoint: {refused}");
    wait_turn(agent, other_session).await?;
    ensure!(PAGE_CALLS.load(Ordering::SeqCst) == 1, "wrong-session resume dispatched an MCP page");
    expect_checkpoints(agent, session, json!([checkpoint])).await?;
    submit(agent, session, &format!("{MIXED_RESUME}{checkpoint}")).await?;
    let state = tool_state(agent, session, "call_mixed_resume").await?;
    let output = state["output"].as_str().with_context(|| format!("mixed resume failed: {state}"))?;
    let result: Value = serde_json::from_str(output)?;
    ensure!(result["value"] == json!([[1, true], [2, true]]), "native result or pagination position did not survive restart: {result}");
    ensure!(PAGE_CALLS.load(Ordering::SeqCst) == 2, "pagination replayed or pulled past the consumer's break");
    wait_turn(agent, session).await?;
    expect_checkpoints(agent, session, json!([])).await?;
    println!("PASS: native read and lazy MCP pagination survived restart and wrong-session attempts without rereading, replay, or extra pulls");
    Ok(())
}

async fn save_only_start(agent: &EmbeddedAgent, session: &str) -> Result<String> {
    submit(agent, session, SAVE_ONLY).await?;
    let job = terminal_job(agent, session).await?;
    ensure!(job["status"] == "suspended", "expected a save-only suspension: {job}");
    let checkpoint = job["checkpointId"].as_str().context("save-only job omitted checkpoint ID")?;
    wait_turn(agent, session).await?;
    expect_checkpoints(agent, session, json!([checkpoint])).await?;
    Ok(checkpoint.to_owned())
}

async fn save_only_discard(agent: &EmbeddedAgent, session: &str, checkpoint: &str) -> Result<()> {
    let path = format!("{session}/compose-checkpoints");
    let details = get(agent, &format!("{path}?details=true")).await?;
    ensure!(details == json!([{"checkpointId": checkpoint, "mode": "saveOnly"}]),
        "unexpected save-only metadata after restart: {details}");
    submit(agent, session, &format!("{WRONG_MODE}{checkpoint}")).await?;
    let result = tool_state(agent, session, "call_wrong_mode").await?;
    ensure!(result["status"] == "error", "save-only checkpoint was resumed: {result}");
    wait_turn(agent, session).await?;
    expect_checkpoints(agent, session, json!([checkpoint])).await?;
    request(agent, Method::DELETE, &format!("{path}/{checkpoint}"), None, StatusCode::NO_CONTENT).await?;
    expect_checkpoints(agent, session, json!([])).await?;
    println!("PASS: save-only checkpoint stayed non-runnable after restart and could be discarded");
    Ok(())
}

async fn pause_wait(agent: &EmbeddedAgent, session: &str) -> Result<(String, u64)> {
    let deadline = unix_ms()? + 12_000;
    submit(agent, session, &format!("{WAIT_START}{deadline}")).await?;
    let state = tool_state(agent, session, "call_wait_start").await?;
    let ack: Value = serde_json::from_str(
        state["output"]
            .as_str()
            .with_context(|| format!("wait launch did not acknowledge: {state}"))?,
    )?;
    let id = ack["jobId"]
        .as_str()
        .context("wait launch omitted job ID")?;
    let pause = ack["pauseUrl"]
        .as_str()
        .context("wait launch omitted pause URL")?;
    ensure!(
        pause == format!("{session}/compose/{id}/pause"),
        "unexpected pause URL: {pause}"
    );
    wait_turn(agent, session).await?;
    // The public pause status does not expose accepted operation handles. Give the wait task
    // time to reach its await; below we prove acceptance by resuming after the deadline.
    tokio::time::sleep(Duration::from_millis(250)).await;
    let status = get(agent, pause).await?;
    ensure!(
        status["active"] == true && status["requested"] == false,
        "not a live wait: {status}"
    );
    let runtime_url = format!("{session}/runtime");
    let runtime = get(agent, &runtime_url).await?;
    ensure!(
        runtime["runningBackgroundTasks"].as_array().is_some_and(|jobs| {
            jobs.iter().any(|job| job["jobID"] == id || job["jobId"] == id)
        }),
        "active compose job missing from the runtime activity feed: {runtime}"
    );
    request(agent, Method::POST, pause, None, StatusCode::NO_CONTENT).await?;
    let job = terminal_job(agent, session).await?;
    ensure!(
        job["jobId"] == id && job["status"] == "suspended" && unix_ms()? < deadline,
        "wait did not suspend before deadline: {job}"
    );
    let runtime = get(agent, &runtime_url).await?;
    ensure!(
        runtime["runningBackgroundTasks"] == json!([]),
        "suspended compose job still appears active: {runtime}"
    );
    let checkpoint = job["checkpointId"]
        .as_str()
        .context("suspended wait omitted checkpoint ID")?;
    expect_checkpoints(agent, session, json!([checkpoint])).await?;
    Ok((checkpoint.to_owned(), deadline))
}

async fn cancel_wait(agent: &EmbeddedAgent, session: &str, other_session: &str) -> Result<()> {
    let deadline = unix_ms()? + 60_000;
    submit(agent, session, &format!("{WAIT_START}{deadline}")).await?;
    let state = tool_state(agent, session, "call_wait_start").await?;
    let ack: Value = serde_json::from_str(state["output"].as_str()
        .with_context(|| format!("wait launch did not acknowledge: {state}"))?)?;
    let id = ack["jobId"].as_str().context("wait launch omitted job ID")?;
    wait_turn(agent, session).await?;
    let path = format!("{session}/compose-jobs/{id}");
    request(agent, Method::DELETE, &format!("{other_session}/compose-jobs/{id}"), None, StatusCode::NOT_FOUND).await?;
    ensure!(get(agent, &path).await?["status"] == "running", "another session affected the active job");
    request(agent, Method::DELETE, &path, None, StatusCode::OK).await?;
    let job = terminal_job(agent, session).await?;
    ensure!(job["jobId"] == id && job["status"] == "cancelled", "expected the cancelled job: {job}");
    expect_checkpoints(agent, session, json!([])).await?;
    ensure!(get(agent, &format!("{session}/runtime")).await?["runningBackgroundTasks"] == json!([]),
        "cancelled job remains in the activity feed");
    println!("PASS: only the owning session could cancel its background job; no checkpoint was created");
    Ok(())
}

async fn resume_wait(
    agent: &EmbeddedAgent,
    session: &str,
    checkpoint: &str,
    deadline: u64,
) -> Result<()> {
    expect_checkpoints(agent, session, json!([checkpoint])).await?;
    let details = get(agent, &format!("{session}/compose-checkpoints?details=true")).await?;
    ensure!(details == json!([{"checkpointId": checkpoint, "mode": "backgroundWait"}]),
        "unexpected wait checkpoint details after restart: {details}");
    submit(agent, session, &format!("{WRONG_MODE}{checkpoint}")).await?;
    let rejected = tool_state(agent, session, "call_wrong_mode").await?;
    ensure!(
        rejected["status"] == "error"
            && rejected["error"]
                .as_str()
                .is_some_and(|error| error.contains("checkpoint unavailable")),
        "wrong mode was not refused: {rejected}"
    );
    wait_turn(agent, session).await?;
    expect_checkpoints(agent, session, json!([checkpoint])).await?;

    submit(agent, session, &format!("{WRONG_MODEL}{checkpoint}")).await?;
    let rejected = tool_state(agent, session, "call_wrong_model").await?;
    ensure!(
        rejected["status"] == "error"
            && rejected["error"].as_str().is_some_and(|error| error.contains("authority changed")),
        "resume with a different resolved model was not refused: {rejected}"
    );
    wait_turn(agent, session).await?;
    expect_checkpoints(agent, session, json!([checkpoint])).await?;

    // An expired deadline cannot start a fresh wait. Completion now proves reattachment
    // to an accepted operation, even though there is no public pre-pause ID to compare.
    tokio::time::timeout(TIMEOUT, async {
        while unix_ms()? <= deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("UTC clock did not pass wait deadline")??;
    submit(agent, session, &format!("{WAIT_RESUME}{checkpoint}")).await?;
    let job = terminal_job(agent, session).await?;
    let value = completed_value(&job)?;
    let operation = value["operationId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("resumed wait omitted operation ID")?;
    ensure!(
        value["deadlineMs"].as_f64() == Some(deadline as f64),
        "wrong wait deadline: {value}"
    );
    wait_turn(agent, session).await?;
    expect_checkpoints(agent, session, json!([])).await?;
    println!("PASS: checkpoint {checkpoint} survived restart and mode/model refusals; reattached to operation {operation}");
    Ok(())
}

async fn session_title_start(agent: &EmbeddedAgent, session: &str, ungranted: &str) -> Result<String> {
    submit(agent, ungranted, SESSION_START).await?;
    let refused = tool_state(agent, ungranted, "call_session_start").await?;
    ensure!(refused["status"] == "error" && refused["error"].as_str().is_some_and(|error|
        error.contains("exact read_session_title / owned_session")), "ordinary read grant allowed backgroundSession: {refused}");
    wait_turn(agent, ungranted).await?;
    ensure!(get(agent, &format!("{ungranted}/compose-jobs")).await? == json!([]), "refused start created a job");
    submit(agent, session, SESSION_START).await?;
    let job = terminal_job(agent, session).await?;
    ensure!(job["status"] == "suspended", "read-only composition did not suspend: {job}");
    wait_turn(agent, session).await?;
    Ok(job["checkpointId"].as_str().context("session title checkpoint omitted its ID")?.to_owned())
}

async fn session_title_resume(agent: &EmbeddedAgent, session: &str, checkpoint: &str) -> Result<()> {
    let details = get(agent, &format!("{session}/compose-checkpoints?details=true")).await?;
    ensure!(details == json!([{"checkpointId": checkpoint, "mode": "backgroundSession"}]),
        "unexpected session title checkpoint details: {details}");
    submit(agent, session, &format!("{WAIT_RESUME}{checkpoint}")).await?;
    let refused = tool_state(agent, session, "call_wait_resume").await?;
    ensure!(refused["status"] == "error" && refused["error"].as_str().is_some_and(|error|
        error.contains("checkpoint unavailable")), "wait-only mode could claim session title checkpoint: {refused}");
    wait_turn(agent, session).await?;
    expect_checkpoints(agent, session, json!([checkpoint])).await?;

    request(agent, Method::PATCH, session, Some(json!({"title":AFTER_TITLE})), StatusCode::OK).await?;
    submit(agent, session, &format!("{SESSION_RESUME}{checkpoint}")).await?;
    let job = terminal_job(agent, session).await?;
    let value = completed_value(&job)?;
    ensure!(value == json!({"before":BEFORE_TITLE,"after":AFTER_TITLE}), "title was replayed or not refreshed after resume: {value}");
    wait_turn(agent, session).await?;
    expect_checkpoints(agent, session, json!([])).await?;

    submit(agent, session, &format!("{SESSION_REUSE}{checkpoint}")).await?;
    let refused = tool_state(agent, session, "call_session_reuse").await?;
    ensure!(refused["status"] == "error" && refused["error"].as_str().is_some_and(|error|
        error.contains("checkpoint unavailable")), "claimed session title checkpoint was reusable: {refused}");
    wait_turn(agent, session).await?;
    println!("PASS: backgroundSession enforced its grant and fixed catalog, retained the old title across restart, read the new title, and refused wrong mode and reuse");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir(&workspace)?;
    let workspace = workspace.canonicalize()?;
    std::fs::write(workspace.join("fixture.txt"), "before restart")?;
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair(
            "directory",
            workspace.to_str().context("workspace path must be UTF-8")?,
        )
        .finish();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let base_url = format!("http://{address}/v1");
    let fake = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/v1/chat/completions", post(fake_model)).route("/mcp", post(fake_mcp)),
        )
        .await
    });
    let options = || {
        EmbeddedOptions::new(temp.path().join("agent.db"), standard_services()).with_config(json!({
            "dangerouslySkipPermissions": false,
            "enabledProviders": ["compose-smoke"],
            "model": "compose-smoke/fixture",
            "smallModel": "compose-smoke/fixture",
            "mcp": {"smoke_mcp": {"type":"remote","url":format!("http://{address}/mcp"),"oauth":false}},
            "provider": {"compose-smoke": {
                "npm": "@ai-sdk/openai-compatible", "auth": "none",
                "options": {"baseURL": base_url},
                "models": {
                    "fixture": {"toolCall":true,"limit":{"context":65536,"output":4096}},
                    "alternate": {"toolCall":true,"limit":{"context":65536,"output":4096}}
                }
            }}
        }))
    };
    let agent = EmbeddedAgent::open(options()?).await?;
    if std::env::args().nth(1).as_deref() == Some("--sdk-http") {
        // Only the SDK slice; do not repeat the restart or reviewed-provider suites.
        std::fs::write(workspace.join("large.txt"), "0123456789abcdef".repeat(1536))?;
        let owner = new_session(&agent, &query, "SDK owner").await?;
        let other = new_session(&agent, &query, "SDK non-owner").await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let app = agent.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(move |req: Request<Body>| {
                let app = app.clone();
                async move { app.request(req).await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE) }
            })).await
        });
        let status = tokio::process::Command::new("node")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdk/typescript/scripts/compose-http.mjs"))
            .args([&url, owner.rsplit('/').next().unwrap(), other.rsplit('/').next().unwrap()])
            .kill_on_drop(true).status().await?;
        server.abort();
        agent.close().await?;
        ensure!(status.success(), "SDK HTTP lifecycle failed");
        return Ok(());
    }
    let before = async {
        let session = new_session(&agent, &query, "Ephemeral compose smoke").await?;
        let job = launch_and_finish(&agent, &session, FIRST, 41).await?;
        let wildcard_session = new_session_with_background_grant(&agent, &query, "Wildcard compose grant smoke", "*").await?;
        submit(&agent, &wildcard_session, LIVE_INLINE).await?;
        let refused = tool_state(&agent, &wildcard_session, "call_live_inline").await?;
        ensure!(refused["status"] == "error" && refused["error"].as_str().is_some_and(|error|
            error.contains("explicit compose_background / local_interactive allow rule")),
            "wildcard allowed live composition: {refused}");
        wait_turn(&agent, &wildcard_session).await?;
        ensure!(get(&agent, &format!("{wildcard_session}/compose-jobs")).await? == json!([]),
            "refused handoff created a job");
        let live_session = new_session(&agent, &query, "Live compose smoke").await?;
        live_handoff(&agent, &live_session).await?;
        let cancelled_session = new_session(&agent, &query, "Cancel compose smoke").await?;
        cancel_wait(&agent, &cancelled_session, &session).await?;
        let mixed_session = new_session(&agent, &query, "Mixed compose smoke").await?;
        let mixed_checkpoint = mixed_start(&agent, &mixed_session).await?;
        let save_only_session = new_session(&agent, &query, "Save-only compose smoke").await?;
        let save_only_checkpoint = save_only_start(&agent, &save_only_session).await?;
        let title_session = create_session(&agent, &query, BEFORE_TITLE, "local_interactive", true).await?;
        let ungranted = new_session(&agent, &query, "No session title grant").await?;
        let title_checkpoint = session_title_start(&agent, &title_session, &ungranted).await?;
        let durable_session =
            new_session(&agent, &query, "Background wait smoke").await?;
        let (checkpoint, deadline) = pause_wait(&agent, &durable_session).await?;
        anyhow::Ok((session, job, durable_session, checkpoint, deadline, mixed_session, mixed_checkpoint, save_only_session, save_only_checkpoint, title_session, title_checkpoint))
    }
    .await;
    agent.close().await.context("close before restart")?;
    drop(agent);
    let (session, first_job, durable_session, checkpoint, deadline, mixed_session, mixed_checkpoint, save_only_session, save_only_checkpoint, title_session, title_checkpoint) = before?;
    std::fs::write(workspace.join("fixture.txt"), "after restart")?;

    let agent = EmbeddedAgent::open(options()?)
        .await
        .context("reopen same database")?;
    let after = async {
        get(&agent, &session).await.context("session must survive restart")?;
        let jobs = format!("{session}/compose-jobs");
        let list = get(&agent, &jobs).await?;
        ensure!(list == json!([]), "ordinary job registry must be empty after restart: {list}");
        request(&agent, Method::GET, &format!("{jobs}/{first_job}"), None, StatusCode::NOT_FOUND).await?;
        let second_job = launch_and_finish(&agent, &session, SECOND, 42).await?;
        ensure!(first_job != second_job, "new launch reused the old job ID");
        println!("PASS: job {first_job} completed and was cleared by restart; new job {second_job} completed in the restored session");
        resume_wait(&agent, &durable_session, &checkpoint, deadline).await?;
        session_title_resume(&agent, &title_session, &title_checkpoint).await?;
        save_only_discard(&agent, &save_only_session, &save_only_checkpoint).await?;
        mixed_resume(&agent, &mixed_session, &session, &mixed_checkpoint).await
    }.await;
    agent.close().await.context("close after restart")?;
    fake.abort();
    after
}
