//! cargo test --locked -p neoism-agent-server --test unsync -- --nocapture
use anyhow::{ensure, Result};
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use neoism_agent_core::{
    CreatedTime, Id, IdKind, MessageInfo, MessageWithParts, Part, TextPart, UserMessage,
    UserModel,
};
use neoism_agent_server::{standard_services, EmbeddedAgent, EmbeddedOptions};
use neoism_agent_service_api::daemon_credential::{issue, DaemonCredentialClaims};
use serde_json::{json, Value};
use std::{
    fs,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

const PATH: &str = "/v2/office-sync/unsync";
const KEY: &str = "unsync-disposable-signing-key";

fn incoming() -> Result<Value> {
    use neoism_protocol::office_sync::{Cursor, Kind, Office, Operation, Page, Request};
    let dir = "/project".to_string();
    let repo = format!("git:v1:{}", "a".repeat(64));
    let office = Office {
        origin_id: "desktop".into(),
        appointment_id: "role".into(),
        session_id: "ses_build".into(),
        kind: Kind::Minister,
        git_repo_key: repo.clone(),
        revoked: false,
        profile: neoism_protocol::agent::Minister {
            name: "Minister of Maps".into(),
            responsibility: "Maps".into(),
            avatar: 1,
        },
    };
    Ok(serde_json::to_value(Request {
        peer: "c".repeat(64),
        projects: [(dir.clone(), repo)].into(),
        op: Operation::Apply {
            directory: dir,
            page: Page {
                office,
                after: Cursor::default(),
                more: false,
                records: vec![],
                cursor: Cursor {
                    revision: 1,
                    digest: "d".repeat(64),
                },
            },
        },
    })?)
}

async fn post(
    agent: &EmbeddedAgent,
    token: &str,
    path: &str,
    input: Value,
) -> Result<(u16, Value)> {
    let req = Request::post(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(input.to_string()))?;
    let response = agent.request(req).await?;
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 65536).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes))),
    ))
}

fn message(session: &str, mid: &str, model: &str, body: &str) -> Result<String> {
    let session_id = Id::parse(IdKind::Session, session.to_owned())?;
    let id = Id::parse(IdKind::Message, mid.to_owned())?;
    Ok(serde_json::to_string(&MessageWithParts {
        info: MessageInfo::User(UserMessage {
            id: id.clone(),
            session_id: session_id.clone(),
            time: CreatedTime { created: 10 },
            agent: "neo".into(),
            model: UserModel {
                provider_id: "local".into(),
                model_id: model.into(),
                connection_id: None,
                variant: None,
            },
            system: None,
            tools: None,
            author: None,
            sender: None,
        }),
        parts: vec![Part::Text(TextPart {
            id: Id::ascending(IdKind::Part),
            session_id,
            message_id: id,
            text: body.into(),
            synthetic: None,
            time: None,
        })],
    })?)
}

#[tokio::test]
async fn local_bridge() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = &dir.path().canonicalize()?;
    if std::env::var_os("UNSYNC_DISPOSABLE").is_none() {
        let status = Command::new(std::env::current_exe()?)
            .env_clear()
            .current_dir(root)
            .env("HOME", root)
            .env("NEOISM_CONFIG_HOME", root)
            .env("XDG_RUNTIME_DIR", root)
            .env("NEOISM_AGENT_STATE_DIR", root)
            .env("NEOISM_DAEMON_TOKEN", KEY)
            .env("NEOISM_AGENT_TOKEN", "ordinary")
            .env("UNSYNC_DISPOSABLE", root)
            .args(["--exact", "local_bridge", "--nocapture"])
            .status()?;
        ensure!(status.success());
        return Ok(());
    }
    let home = std::env::current_dir()?;
    let config =
        neoism_agent_service_api::server_registry::config_directory().join("config.json");
    ensure!(
        config.starts_with(&home) && !config.exists(),
        "expected fresh config under {home:?}, got {config:?}"
    );
    fs::create_dir_all(config.parent().unwrap())?;
    let master = |enabled: bool| {
        fs::write(
            &config,
            json!({"agent":{"all-devices":enabled}}).to_string(),
        )
    };
    master(false)?;
    let path = root.join("local.db");
    let open = || {
        EmbeddedAgent::open(
            EmbeddedOptions::new(&path, standard_services())
                .with_config(json!({}))
                .unwrap(),
        )
    };
    let agent = open().await?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let token = issue(
        &DaemonCredentialClaims::system_workflow(now, 60).map_err(anyhow::Error::msg)?,
        KEY.as_bytes(),
    )
    .map_err(anyhow::Error::msg)?;
    let resolve = "/v2/neo/resolve";
    let (code, result) = post(&agent, &token, resolve, json!({"expected":""})).await?;
    ensure!(
        code == 200 && result["status"] == "ready",
        "{code}: {result}"
    );
    let mac = result["session_id"].as_str().unwrap();
    agent.close().await?;
    let database = turso::Builder::new_local(path.to_str().unwrap())
        .experimental_index_method(true)
        .build()
        .await?;
    let db = database.connect()?;
    let key = json!(["local", "local-operator"]).to_string();
    let desktop = "ses_desktop";
    db.execute("UPDATE sessions SET info_json=json_set(info_json,'$.draft','Mac draft') WHERE id=?", [mac]).await?;
    db.execute(
        "UPDATE sessions SET info_json=json_remove(info_json,'$.neoOwnerKey') WHERE id=?",
        [mac],
    )
    .await?;
    db.execute("INSERT INTO neo_fences VALUES(?,'dormant')", [mac])
        .await?;
    db.execute(
        "UPDATE neo_primary SET session_id=? WHERE owner_key=?",
        [desktop, &key],
    )
    .await?;
    db.execute("INSERT INTO sessions SELECT ?1,'local',json_set(info_json,'$.id',?1,'$.neoOwnerKey',?2,'$.time.created',1,'$.draft','local draft'),updated FROM sessions WHERE id=?3", [desktop,&key,mac]).await?;
    for (sid, mid, model, body, pos) in [
        (mac, "msg_mac", "native", "original", 0),
        (desktop, "msg_remote", "history", "Desktop text", 0),
        (desktop, "msg_new", "native", "local work", 1),
    ] {
        db.execute("INSERT INTO messages(id,tenant_id,session_id,message_json,created,position) VALUES(?,'local',?,?,10,?)",(mid,sid,message(sid,mid,model,body)?,pos)).await?;
    }
    let snapshot = json!({"id":desktop,"created":1,"epoch":0,"predecessor":"","appearance":{},"receipts":[["msg_remote","a".repeat(64)]],
        "turns":[{"id":"msg_remote","parent":null,"created":10,"text":"Desktop text"}]});
    db.execute(
        "INSERT INTO neo_checkpoints VALUES(?,?,?,?,1,2)",
        (
            desktop,
            "b".repeat(64),
            "c".repeat(64),
            snapshot.to_string(),
        ),
    )
    .await?;
    db.execute(
        "INSERT INTO mobile_prompt_receipts VALUES('msg_remote',?,?)",
        (desktop, "a".repeat(64)),
    )
    .await?;
    for sql in ["INSERT INTO office_records VALUES('desktop','chat','msg_d',1,'history')",
        "INSERT INTO office_replicas VALUES('desktop','chat','cabinet','digest')",
        "INSERT INTO office_commits VALUES('desktop','chat',0)","INSERT INTO office_acks VALUES('desktop','chat',1,'digest')",
        "INSERT INTO neo_history_copies VALUES('desktop','cursor','history')",
        "INSERT INTO office_revocations VALUES('other')",
        "INSERT INTO sessions SELECT 'ses_local','local',json_set(json_remove(info_json,'$.neoOwnerKey','$.sessionRole','$.neoOwner','$.sessionScope'),'$.id','ses_local','$.agent','build'),updated FROM sessions WHERE id='ses_desktop'",
        "INSERT INTO session_cabinet(session_id,directory,minister,appointment) VALUES('ses_local','/local','{}','native')"] {
        db.execute(sql, ()).await?;
    }
    let agent = open().await?;
    ensure!(post(&agent, "ordinary", PATH, json!({})).await?.0 == 403);
    ensure!(
        post(&agent, &token, &format!("{PATH}?peer=x"), json!({}))
            .await?
            .0
            == 403
    );
    master(true)?;
    ensure!(post(&agent, &token, PATH, json!({})).await?.0 == 409);
    let applied = post(&agent, &token, "/v2/office-sync", incoming()?).await?;
    ensure!(applied.0 == 200, "{applied:?}");
    master(false)?;
    let pending = post(&agent, &token, PATH, json!({})).await?;
    ensure!(
        pending.0 == 409 && pending.1.to_string().contains("handoff"),
        "{pending:?}"
    );
    db.execute("UPDATE neo_checkpoints SET requested=0", ())
        .await?;
    db.execute("UPDATE messages SET message_json=replace(message_json,'Desktop text','edited') WHERE id='msg_remote'",()).await?;
    let refused = post(&agent, &token, PATH, json!({})).await?;
    ensure!(
        refused.0 == 409 && refused.1.to_string().contains("local edits"),
        "{refused:?}"
    );
    ensure!(db
        .query("SELECT 1 FROM office_records", ())
        .await?
        .next()
        .await?
        .is_some());
    db.execute("UPDATE messages SET message_json=replace(message_json,'edited','Desktop text') WHERE id='msg_remote'",()).await?;
    // Force a constraint failure after copying the new work but before repointing.
    db.execute(
        "INSERT INTO neo_retired_receipts VALUES('msg_remote','ses_conflict','prior')",
        (),
    )
    .await?;
    ensure!(post(&agent, &token, PATH, json!({})).await?.0 == 409);
    ensure!(db
        .query("SELECT 1 FROM neo_unsync_archive", ())
        .await?
        .next()
        .await?
        .is_none());
    ensure!(db
        .query(
            "SELECT 1 FROM neo_primary WHERE session_id='ses_desktop'",
            ()
        )
        .await?
        .next()
        .await?
        .is_some());
    db.execute(
        "DELETE FROM neo_retired_receipts WHERE session_id='ses_conflict'",
        (),
    )
    .await?;
    let ok = post(&agent, &token, PATH, json!({})).await?;
    ensure!(ok == (200, json!({"status":"restored"})), "{ok:?}");
    agent.close().await?;
    drop(db);
    drop(database);
    let agent = open().await?;
    ensure!(
        post(&agent, &token, "/v2/office-sync", incoming()?)
            .await?
            .0
            == 403
    );
    let probe = post(&agent, &token, resolve, json!({})).await?;
    ensure!(
        probe.1["session_id"] == mac && probe.1["status"] == "existing",
        "{probe:?}"
    );
    let stale = post(
        &agent,
        &token,
        "/v2/sessions/ses_desktop/prompt",
        json!({"messageId":"msg_remote","agent":"neo","parts":[{"type":"text","text":"do not replay"}]}),
    ).await?;
    ensure!(stale.0 == 409 || stale.0 == 404, "{stale:?}");
    ensure!(post(&agent, &token, PATH, json!({})).await? == ok);
    agent.close().await?;
    let db = turso::Builder::new_local(path.to_str().unwrap())
        .experimental_index_method(true)
        .build()
        .await?
        .connect()?;
    for table in [
        "office_records",
        "office_replicas",
        "office_acks",
        "office_commits",
        "neo_history_copies",
        "neo_checkpoints",
        "neo_primary",
        "prompt_queue",
        "session_runs",
    ] {
        ensure!(
            db.query(&format!("SELECT 1 FROM {table}"), ())
                .await?
                .next()
                .await?
                .is_none(),
            "{table}"
        );
    }
    for sql in ["SELECT 1 FROM sessions WHERE json_extract(info_json,'$.draft')='Mac draft' AND json_extract(info_json,'$.neoOwnerKey') IS NOT NULL",
        "SELECT 1 FROM messages WHERE id='msg_mac' AND instr(message_json,'original')>0",
        "SELECT 1 FROM neo_retired_receipts WHERE message_id='msg_remote'",
        "SELECT 1 FROM neo_fences WHERE session_id='ses_desktop' AND successor='unsynced'",
        "SELECT 1 FROM neo_unsync_archive WHERE item='msg_new' AND instr(body,'local work')>0",
        "SELECT 1 FROM neo_unsync_archive WHERE item='session' AND instr(body,'local draft')>0",
        "SELECT 1 FROM office_revocations WHERE peer='other'", "SELECT 1 FROM session_cabinet WHERE appointment='native'",
        "SELECT 1 WHERE NOT EXISTS(SELECT 1 FROM sessions WHERE id='ses_desktop') AND NOT EXISTS(SELECT 1 FROM messages WHERE session_id='ses_desktop')"] {
        ensure!(db.query(sql,()).await?.next().await?.is_some(),"{sql}");
    }
    Ok(())
}
