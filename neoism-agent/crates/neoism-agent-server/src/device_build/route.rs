use super::*;
use crate::state::TenantQueryScope;

const INCOMPATIBLE: &str =
    "No permitted online desktop matches the exact project, branch, Build model and tools. No fallback or start.";

async fn query(d: &Device, request: Request) -> Option<Reply> {
    let mut socket = probe(d).await?;
    timeout(Duration::from_secs(10), exchange(&mut socket, &request))
        .await
        .ok()?
}

pub async fn capabilities() -> Vec<Discovery> {
    discover(devices().await.unwrap_or_default()).await
}

pub(super) async fn discover(devices: Vec<Device>) -> Vec<Discovery> {
    stream::iter(devices)
        .map(|d| async move {
            let capability = match query(&d, Request::Capabilities {}).await {
                Some(Reply::Capabilities { capability: c })
                    if c.enabled
                        && c.desktop
                        && host::valid_name(&c.provider)
                        && host::valid_name(&c.model)
                        && host::valid_name(&c.branch)
                        && matches!(c.platform.as_str(), "linux" | "windows" | "macos")
                        && c.variant.as_deref().is_none_or(host::valid_name)
                        && c.git_key.strip_prefix("git:v1:").is_some_and(valid_hash)
                        && c.tools.len() <= host::TOOLS.len()
                        && c.tools.iter().all(|s| host::TOOLS.contains(&s.as_str())) =>
                {
                    Some(c)
                }
                _ => None,
            };
            Discovery {
                target: d.target,
                name: d.name,
                workspace: d.workspace,
                available: capability.is_some(),
                capability,
            }
        })
        .buffered(4)
        .collect()
        .await
}

pub(crate) async fn delegate(
    state: &AppState,
    session: &Id,
    assistant: &Id,
    call: &str,
    input: &Value,
    permissions: &[PermissionRule],
) -> Result<ToolExecutionResult, String> {
    if input.get("workspace_id").is_some()
        || input.get("session_id").is_some()
        || input["durable"] != true
        || input.as_object().is_none_or(|o| {
            o.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "description" | "prompt" | "directory" | "target" | "durable" | "required_tools"
                )
            })
        })
    {
        return Err("Remote Build requires a fresh portable task and one exact local project".into());
    }
    let directory = input["directory"].as_str().ok_or(INCOMPATIBLE)?.to_owned();
    let target = input
        .get("target")
        .map(|v| v.as_str().map(str::to_owned).ok_or(INCOMPATIBLE))
        .transpose()?;
    let tools = input
        .get("required_tools")
        .map(|v| serde_json::from_value::<Vec<String>>(v.clone()).map_err(|_| INCOMPATIBLE))
        .transpose()?;
    start(
        state,
        session,
        assistant,
        call,
        permissions,
        target,
        Some(directory),
        input["prompt"].as_str().ok_or(INCOMPATIBLE)?.into(),
        tools,
    )
    .await
}

pub(super) async fn start(
    state: &AppState,
    session: &Id,
    assistant: &Id,
    call: &str,
    permissions: &[PermissionRule],
    target: Option<String>,
    directory: Option<String>,
    prompt: String,
    required: Option<Vec<String>>,
) -> Result<ToolExecutionResult, String> {
    desktop_neo_turn(state, session, assistant).await?;
    if !valid_prompt(&prompt) || call.is_empty() {
        return Err("Invalid or sensitive Build instructions".into());
    }
    let store = &state.inner.store;
    let parent = store
        .get_session(session.as_str())
        .await
        .map_err(|_| UNAVAILABLE)?
        .ok_or(UNAVAILABLE)?;
    let id = hash(json!(["device-build-v1", session, assistant, call]).to_string());
    let input_hash = hash(json!([target, directory, prompt, required]).to_string());
    if let Some(old) = store
        .device_dispatch(session.as_str(), &id)
        .await
        .map_err(|_| UNAVAILABLE)?
    {
        if input_hash != old.input_hash || target.as_ref().is_some_and(|t| *t != old.target) {
            return Err(INCOMPATIBLE.into());
        }
        ensure_tool_permission(permissions, "device_build", &old.target)?;
        resolve(&old.target).await?;
        return Ok(output(&refresh(state, old).await));
    }
    let candidates = if let Some(t) = &target {
        ensure_tool_permission(permissions, "device_build", t)?;
        vec![resolve(t).await?]
    } else {
        ensure_tool_permission(permissions, "device_build", "list")?;
        devices()
            .await?
            .into_iter()
            .filter(|d| ensure_tool_permission(permissions, "device_build", &d.target).is_ok())
            .collect()
    };
    let mut ready = discover(candidates).await;
    // A legacy explicit start can omit the source directory only when there
    // is exactly one corresponding native project in this personal catalog.
    let projects = store
        .session_projects(TenantQueryScope::Tenant("local"), None)
        .await
        .map_err(|_| UNAVAILABLE)?;
    let root = if let Some(dir) = directory {
        if !projects.iter().any(|(p, _)| *p == dir) {
            return Err(INCOMPATIBLE.into());
        }
        dir
    } else {
        let remote = ready.first().and_then(|d| d.capability.as_ref()).ok_or(INCOMPATIBLE)?;
        let pair = (remote.git_key.clone(), remote.branch.clone());
        tokio::task::spawn_blocking(move || {
            let mut matches = projects
                .into_iter()
                .map(|(p, _)| p)
                .filter(|p| host::identity(p).as_ref() == Some(&pair));
            matches.next().filter(|_| matches.next().is_none())
        })
        .await
        .map_err(|_| UNAVAILABLE)?
        .ok_or(INCOMPATIBLE)?
    };
    if std::path::Path::new(&root).starts_with(&parent.directory) {
        return Err(INCOMPATIBLE.into());
    }
    let local = host::capability(state, &root).await.ok_or(INCOMPATIBLE)?;
    let permitted = |tool: &str| {
        let permission = host::permission(tool);
        ensure_tool_permission(permissions, permission, "*").is_ok()
            && !permissions.iter().any(|r| {
                r.action != neoism_agent_core::PermissionAction::Allow
                    && (r.permission == permission || r.permission.contains('*'))
            })
    };
    let allowed: Vec<_> = local.tools.iter().filter(|t| permitted(t)).cloned().collect();
    if required
        .as_ref()
        .is_some_and(|need| need.iter().any(|t| !allowed.contains(t)))
    {
        return Err(INCOMPATIBLE.into());
    }
    ready.sort_by(|a, b| a.target.cmp(&b.target));
    let (dest, mut expected) = ready
        .into_iter()
        .find_map(|d| {
            let c = d.capability?;
            (c.git_key == local.git_key
                && c.branch == local.branch
                && c.provider == local.provider
                && c.model == local.model
                && c.variant == local.variant
                && allowed.iter().all(|t| c.tools.contains(t)))
            .then_some((d.target, c))
        })
        .ok_or(INCOMPATIBLE)?;
    expected.tools.retain(|t| allowed.contains(t));
    let device = resolve(&dest).await?;
    let mut socket = probe(&device).await.ok_or(UNAVAILABLE)?;
    desktop_neo_turn(state, session, assistant).await?;
    if host::capability(state, &root).await != Some(local) {
        return Err(INCOMPATIBLE.into());
    }
    resolve(&dest).await?;
    let mut job = Dispatch {
        id: id.clone(),
        input_hash,
        owner: session.to_string(),
        target: dest,
        fingerprint: fingerprint(&id, &prompt, &expected),
        receipt: None,
    };
    if !store.device_reserve(&job).await.map_err(|_| UNAVAILABLE)? {
        return Ok(output(
            &store
                .device_dispatch(session.as_str(), &id)
                .await
                .map_err(|_| UNAVAILABLE)?
                .filter(|old| old.input_hash == job.input_hash && old.target == job.target)
                .ok_or(UNAVAILABLE)?,
        ));
    }
    let request = Request::Submit {
        request_id: id,
        prompt,
        expected,
    };
    if let Ok(Some(Reply::Receipt { receipt })) =
        timeout(Duration::from_secs(32), exchange(&mut socket, &request)).await
    {
        if let Ok(updated) = store.device_ack(&job, receipt).await {
            job = updated;
        }
    }
    let mut result = output(&job);
    if let Some(r) = &job.receipt {
        result.output=json!({"target":job.target,"request_id":job.id,"workspace":device.workspace,"untrusted":true,
            "host":{"session_id":r.session_id,"state":if r.outcome==Outcome::Pending {"unconfirmed"} else {"accepted"}}}).to_string();
    }
    Ok(result)
}

pub(super) fn output(job: &Dispatch) -> ToolExecutionResult {
    let status = job.receipt.as_ref().map(|r| r.outcome);
    ToolExecutionResult{title:"Paired workspace Build".into(), metadata:None, output:json!({"target":job.target,"request_id":job.id,
        "host":{"session_id":job.receipt.as_ref().map(|r|&r.session_id),"state":status},"untrusted":true,
        "delivery":if status.is_none() {"Unknown. Use receipt only; never repeat or substitute the start."} else {"Host receipt"}}).to_string()}
}

pub(super) async fn refresh(state: &AppState, job: Dispatch) -> Dispatch {
    if !job.receipt.as_ref().is_some_and(|r| r.outcome.terminal()) {
        if let Ok(d) = resolve(&job.target).await {
            if let Some(Reply::Receipt { receipt }) = query(
                &d,
                Request::Receipt {
                    request_id: job.id.clone(),
                },
            )
            .await
            {
                if let Ok(next) = state.inner.store.device_ack(&job, receipt).await {
                    return next;
                }
            }
        }
    }
    job
}

async fn recover(state: &AppState, job: Dispatch) {
    let store = &state.inner.store;
    let _ = store.device_checked(&job, false).await;
    let Ok(Some(owner)) = store.get_session(&job.owner).await else {
        return;
    };
    if !owner.is_neo()
        || owner.time.archived.is_some()
        || crate::caller::session_tenant(&owner) != "local"
        || resolve(&job.target).await.is_err()
    {
        return;
    }
    let job = refresh(state, job).await;
    let Some(r) = job.receipt.as_ref().filter(|r| r.outcome.terminal()) else {
        return;
    };
    // Only locally generated identifiers and the finite outcome cross this
    // boundary. Host text must never become an instruction or grant to Neo.
    let message =
        json!({"untrusted_remote_build":true,"target":job.target,"request_id":job.id,"outcome":r.outcome});
    let Ok(prompt) = serde_json::from_value(json!({"messageId":format!("msg_device_result_{}",job.id),
        "system":crate::session_actions::SUBTASK_COMPLETION_SYSTEM_MARKER,"parts":[{"type":"text","text":message.to_string()}]}))
    else {
        return;
    };
    if resolve(&job.target).await.is_ok()
        && crate::session_queue::enqueue_client_prompt(state, &job.owner, prompt, "queue", true, None)
            .await
            .is_ok()
    {
        let _ = store.device_checked(&job, true).await;
    }
}

pub(crate) fn resume(state: &AppState) {
    if state.services().workspace_worker.is_some() || state.services().hosted {
        return;
    }
    let weak = std::sync::Arc::downgrade(&state.inner);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let Some(inner) = weak.upgrade() else { return };
            let state = AppState { inner };
            if state.is_retired() {
                return;
            }
            if let Ok(jobs) = state.inner.store.device_pending().await {
                stream::iter(jobs)
                    .for_each_concurrent(3, |job| recover(&state, job))
                    .await;
            }
        }
    });
}
