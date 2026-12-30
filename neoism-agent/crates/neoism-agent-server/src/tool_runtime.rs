use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use neoism_agent_core::{
    event_type, EventPayload, Id, IdKind, MessageId, MessageInfo, MessageWithParts, Part,
    PermissionAction, PermissionRule, PromptPart, PromptRequest, QuestionRequestInfo,
    SessionInfo, TodoInfo, UserModel,
};
use serde_json::{json, Value};

use crate::error::ApiError;
use crate::project_routes::project_info;
use crate::session_actions::append_child_subtask_prompt;
use crate::state::{AppState, QuestionPending};
use crate::tool_composition::background::RestartMode;
use crate::{
    execute_mcp_gateway, now_millis, parse_permission_required_error, permission, plugin,
    tool,
};

#[cfg(test)]
pub(crate) async fn execute_tool_call(
    state: &AppState,
    directory: &str,
    permissions: Vec<PermissionRule>,
    tool_name: &str,
    input: Value,
) -> Result<tool::ToolExecutionResult, String> {
    let snapshot = state.plugin_snapshot(directory).await;
    execute_tool_call_with_env_and_cancel(
        state,
        None,
        directory,
        permissions,
        tool_name,
        input,
        BTreeMap::new(),
        None,
        &snapshot,
    )
    .await
}

async fn execute_tool_call_with_env_and_cancel(
    state: &AppState,
    session_id: Option<&Id>,
    directory: &str,
    permissions: Vec<PermissionRule>,
    tool_name: &str,
    input: Value,
    env: BTreeMap<String, String>,
    cancel: Option<Arc<AtomicBool>>,
    snapshot: &crate::workspace_runtime::PluginGenerationLease,
) -> Result<tool::ToolExecutionResult, String> {
    snapshot
        .ensure_active()
        .map_err(|error| error.to_string())?;
    let started = crate::perf::now();
    let input_bytes = input.to_string().len();
    let services = state.services().clone();
    let session = match session_id {
        Some(session_id) => state
            .inner
            .store
            .get_session(session_id.as_str())
            .await
            .map_err(|error| error.to_string())?,
        None => None,
    };
    if session_id.is_some() && session.is_none() {
        return Err("tool session not found".into());
    }
    let execution = session
        .as_ref()
        .map(|session| crate::caller::session_execution_policy(&services, session))
        .unwrap_or_else(|| {
            crate::workspace_runtime::directory_execution_policy(
                &services,
                std::path::Path::new(directory),
            )
        });
    let mcp_auth = match session.as_ref() {
        Some(session) => crate::mcp_auth::McpAuthStore::for_session(&services, session)
            .map_err(|error| error.to_string())?,
        None => {
            if let Some(worker) = &services.workspace_worker {
                crate::mcp_auth::McpAuthStore::from_services(
                    &services,
                    neoism_agent_service_api::CredentialScope {
                        tenant_id: worker.tenant_id().into(),
                        workspace_id: Some(worker.workspace_id().into()),
                    },
                    true,
                )
                .map_err(|error| error.to_string())?
            } else {
                crate::mcp_auth::McpAuthStore::local(&services)
            }
        }
    };
    let contribution = crate::agent_tool_registry::tool_contribution(snapshot, tool_name);
    if contribution
        .is_some_and(|item| item.plugin_id == neoism_agent_builtins::plugin::mcp::ID)
    {
        if let Some(result) = execute_mcp_gateway(
            directory,
            tool_name,
            input.clone(),
            &permissions,
            cancel.clone(),
            Some(state.clone()),
            snapshot,
            &execution,
            &mcp_auth,
        )
        .await
        .map_err(|error| format!("{error:#}"))?
        {
            let result = settle_direct_tool_result(result, false)?;
            log_tool_perf(
                "mcp_gateway",
                directory,
                tool_name,
                input_bytes,
                &result,
                started,
            );
            return Ok(result);
        }
    }
    if contribution.is_some_and(|item| {
        item.plugin_id == neoism_agent_builtins::plugin::custom_tools::ID
    }) {
        ensure_native_process_tool(state, session_id, Some(directory), tool_name).await?;
        let result = crate::custom_tool::execute(
            &services,
            directory,
            tool_name,
            input.clone(),
            &permissions,
            env.clone(),
            cancel.clone(),
        )
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| {
            format!("custom tool {tool_name} disappeared from the workspace snapshot")
        })?;
        let result = settle_direct_tool_result(result, false)?;
        log_tool_perf(
            "custom",
            directory,
            tool_name,
            input_bytes,
            &result,
            started,
        );
        return Ok(result);
    }
    let formatter = crate::config::formatter_value(snapshot.config());
    let runtime = snapshot.runtime_tools.get(tool_name).cloned();
    let runtime = runtime.ok_or_else(|| format!("unknown tool {tool_name}"))?;
    if matches!(tool_name, "bash" | "background_task") {
        ensure_native_process_tool(state, session_id, Some(directory), tool_name).await?;
    }
    let definition = runtime.definition();
    if let Some(permission) = definition.permission {
        let target = input
            .get(&permission.argument)
            .and_then(Value::as_str)
            .unwrap_or("*");
        ensure_tool_permission(&permissions, &permission.permission, target)?;
    }
    let result = crate::workspace_runtime::scope_generation(
        snapshot.clone(),
        runtime.execute(neoism_agent_plugin_api::PluginToolInvocation {
            tenant_id: session
                .as_ref()
                .map(|session| crate::caller::session_tenant(session).to_string())
                .unwrap_or_else(|| "local".to_string()),
            subject: session.as_ref().and_then(|session| {
                session
                    .extra
                    .get(crate::caller::CREATED_BY_EXTRA_KEY)
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }),
            workspace_id: session.as_ref().and_then(|session| {
                session.workspace_id.as_ref().map(ToString::to_string)
            }),
            execution_mode: match execution {
                neoism_agent_service_api::ExecutionPolicy::Disabled => {
                    neoism_agent_plugin_api::PluginExecutionMode::Disabled
                }
                neoism_agent_service_api::ExecutionPolicy::NativeLocal => {
                    neoism_agent_plugin_api::PluginExecutionMode::NativeLocal
                }
            },
            directory: directory.to_string(),
            session_id: session_id.map(ToString::to_string),
            arguments: input,
            permission_rules: permissions,
            env,
            cancel,
            formatter,
            generation: Some(snapshot.generation),
        }),
    )
    .await
    .map_err(|error| error.to_string())?;
    let result = tool::ToolExecutionResult {
        title: result.title,
        output: result.output,
        metadata: result.metadata,
    };
    let result = settle_direct_tool_result(result, false)?;
    log_tool_perf(
        "builtin",
        directory,
        tool_name,
        input_bytes,
        &result,
        started,
    );
    Ok(result)
}

async fn ensure_native_process_tool(
    state: &AppState,
    session_id: Option<&Id>,
    directory: Option<&str>,
    tool_name: &str,
) -> Result<(), String> {
    let Some(session_id) = session_id else {
        let policy = directory
            .map(|directory| {
                crate::workspace_runtime::directory_execution_policy(
                    state.services(),
                    std::path::Path::new(directory),
                )
            })
            .unwrap_or(neoism_agent_service_api::ExecutionPolicy::Disabled);
        return if crate::caller::native_execution_allowed(&policy) {
            Ok(())
        } else {
            Err(format!(
                "native process tool {tool_name} requires an admitted directory/session"
            ))
        };
    };
    let session = state
        .inner
        .store
        .get_session(session_id.as_str())
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("session {session_id} not found"))?;
    let policy = crate::caller::session_execution_policy(state.services(), &session);
    let scoped = directory.is_none_or(|directory| {
        crate::caller::services_allow_session_path(
            state.services(),
            &session,
            std::path::Path::new(directory),
        )
    });
    if crate::caller::native_execution_allowed(&policy) && scoped {
        return Ok(());
    }
    Err(format!(
        "native process tool {tool_name} is unavailable for this session/directory"
    ))
}

fn log_tool_perf(
    runtime: &str,
    directory: &str,
    tool_name: &str,
    input_bytes: usize,
    result: &tool::ToolExecutionResult,
    started: Option<std::time::Instant>,
) {
    tracing::info!(
        target: "neoism_agent::perf",
        tool = tool_name,
        directory,
        runtime,
        input_bytes,
        output_bytes = result.output.len(),
        metadata_bytes = result.metadata.as_ref().map(|value| value.to_string().len()),
        elapsed_ms = crate::perf::elapsed_ms(started),
        "tool execution completed"
    );
}

fn settle_direct_tool_result(
    result: tool::ToolExecutionResult,
    persist_artifact: bool,
) -> Result<tool::ToolExecutionResult, String> {
    let result = truncate_direct_tool_result(result, persist_artifact)?;
    result
        .validate(&tool::standard_output_schema())
        .map_err(|error| error.to_string())?;
    Ok(result)
}

async fn execute_stateful_tool_call(
    state: &AppState,
    session_id: &Id,
    message_id: &Id,
    _call_id: &str,
    directory: &str,
    permissions: &[PermissionRule],
    base_permissions: &[PermissionRule],
    tool_name: &str,
    input: Value,
    env: BTreeMap<String, String>,
    cancel: Option<Arc<AtomicBool>>,
    snapshot: &crate::workspace_runtime::PluginGenerationLease,
    progress: Option<crate::tool_composition::ProgressSink>,
) -> Result<Option<tool::ToolExecutionResult>, String> {
    match tool_name {
        "workflow" if input == json!({"action": "current"}) => {
            crate::ensure_tool_permission(permissions, "workflow", "*")?;
            Ok(Some(tool::ToolExecutionResult {
                title: "Current conversation".into(),
                output: json!({"sessionId": session_id}).to_string(),
                metadata: None,
            }))
        }
        "workflow" => crate::workflow::agent_tool(state, directory, permissions, input)
            .await
            .map(Some),
        "compose" => {
            if input.get("handoffAfterMs").is_some() {
                return Err("compose handoffAfterMs requires the interactive provider dispatcher".into());
            }
            if background_restart_mode(&input)?.is_some() {
                return Err("restartable background compose requires the interactive provider dispatcher".into());
            }
            crate::ensure_tool_permission(permissions, "compose", "*")
                .map_err(|error| error.to_string())?;
            let program = match (input.get("code"), input.get("resume"), input.get("durable"), input.get("resumeValue"), input.get("input")) {
                (Some(Value::String(code)), None, None | Some(Value::Bool(false)), None, data) =>
                    crate::tool_composition::Program::Immediate(code, data),
                (Some(Value::String(code)), None, Some(Value::Bool(true)), None, data) =>
                    crate::tool_composition::Program::Durable(code, data),
                (None, Some(Value::String(id)), None, value, None) =>
                    crate::tool_composition::Program::Resume(id, value.unwrap_or(&Value::Null)),
                _ => return Err("compose requires code (optionally durable) or a resume checkpoint ID".into()),
            };
            return crate::tool_composition::run(
                state,
                session_id,
                message_id,
                directory,
                permissions,
                crate::state::composition_wait::explicitly_allowed(base_permissions),
                program,
                snapshot.clone(),
                cancel,
                progress,
            )
            .await
            .map(Some);
        }
        "move_chat" => {
            let directory = string_arg(&input, "directory")
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| "tool argument directory is required".to_string())?;
            let create = input
                .get("create_directory")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let switch_workspace = input
                .get("switch_workspace")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let info = state
                .inner
                .store
                .get_session(session_id.as_str())
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("session {session_id} not found"))?;
            let existing = crate::session_routes::resolve_session_directory(
                state.services(),
                &info.directory,
                &directory,
                false,
            );
            let project_context = match existing {
                Ok(project_context) => project_context,
                Err(_) if create => {
                    let requested = std::path::Path::new(directory.trim());
                    if requested.is_absolute()
                        || directory.trim().starts_with('~')
                        || requested.components().any(|component| {
                            matches!(
                                component,
                                std::path::Component::ParentDir
                                    | std::path::Component::RootDir
                                    | std::path::Component::Prefix(_)
                            )
                        })
                    {
                        return Err("A new project must use a child path inside the current workspace"
                            .to_string());
                    }
                    let candidate = std::path::Path::new(&info.directory).join(requested);
                    let ancestor = candidate
                        .ancestors()
                        .find(|path| path.exists())
                        .ok_or_else(|| {
                            "new project has no accessible ancestor".to_string()
                        })?;
                    let ancestor = crate::windows_process::canonicalize_path(ancestor)
                        .map_err(|error| error.to_string())?;
                    if !ancestor.starts_with(std::path::Path::new(&info.directory)) {
                        return Err("A new project must use a child path inside the current workspace"
                            .to_string());
                    }
                    crate::session_routes::resolve_session_directory(
                        state.services(),
                        &info.directory,
                        &directory,
                        true,
                    )
                    .map_err(|error| error.to_string())?
                }
                Err(error) => return Err(error.to_string()),
            };
            let destination = project_context.directory;
            if !crate::caller::services_allow_session_path(
                state.services(),
                &info,
                std::path::Path::new(&destination),
            ) {
                return Err("move_chat destination is outside this tenant's authorized directories".to_string());
            }
            if !std::path::Path::new(&destination)
                .starts_with(std::path::Path::new(&info.directory))
            {
                ensure_tool_permission(
                    permissions,
                    "external_directory",
                    &format!("{destination}/*"),
                )?;
            }
            state.inner.pending_session_moves.lock().await.insert(
                session_id.to_string(),
                crate::session_move::PendingSessionMove {
                    directory: destination.clone(),
                    switch_workspace,
                },
            );
            Ok(Some(tool::ToolExecutionResult {
                title: "Chat move scheduled".to_string(),
                output: format!(
                    "This chat will move to {destination} after the current response. Do not run more workspace tools in this response."
                ),
                metadata: Some(json!({
                    "directory": destination,
                    "switchWorkspace": switch_workspace,
                    "deferred": true,
                })),
            }))
        }
        "todowrite" => {
            ensure_tool_permission(permissions, "todowrite", "*")?;
            let todos = input
                .get("todos")
                .cloned()
                .ok_or_else(|| "tool argument todos is required".to_string())
                .and_then(|value| {
                    serde_json::from_value::<Vec<TodoInfo>>(value)
                        .map_err(|error| error.to_string())
                })?;
            state
                .inner
                .todos
                .write()
                .await
                .insert(session_id.to_string(), todos.clone());
            state.publish(EventPayload::new(
                event_type::TODO_UPDATED,
                json!({ "sessionID": session_id, "todos": todos }),
            ));
            let open = todos
                .iter()
                .filter(|todo| todo.status != "completed")
                .count();
            let output = serde_json::to_string_pretty(&todos)
                .map_err(|error| error.to_string())?;
            Ok(Some(tool::ToolExecutionResult {
                title: format!("{open} todos"),
                output,
                metadata: Some(json!({ "todos": todos })),
            }))
        }
        "session_message" => {
            crate::session_messaging::execute_native(state, session_id.as_str(), message_id, &input, permissions).await.map(Some)
        }
        "session_search" => {
            ensure_tool_permission(permissions, "session_search", "*")?;
            let query = input
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|query| !query.is_empty())
                .ok_or_else(|| "tool argument query is required".to_string())?;
            let limit = input
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(20)
                .min(100) as usize;
            let scope_session = input
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty());
            let session = state
                .inner
                .store
                .get_session(session_id.as_str())
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("session {session_id} not found"))?;
            let scope_session = if crate::state::cabinet::governor(state, &session).await.map_err(|e| e.to_string())?.is_some() {
                if scope_session.is_some_and(|s| s != session_id.as_str()) { return Err("Search is limited to this chat".into()); }
                Some(session_id.as_str())
            } else { scope_session };
            let tenant = crate::caller::session_tenant(&session);
            let scope = if tenant == "local" {
                crate::state::TenantQueryScope::LocalAll
            } else {
                crate::state::TenantQueryScope::Tenant(tenant)
            };
            let hits = state
                .inner
                .store
                .search_messages(scope, query, scope_session, limit)
                .await
                .map_err(|error| error.to_string())?;
            let output =
                serde_json::to_string_pretty(&hits).map_err(|error| error.to_string())?;
            Ok(Some(tool::ToolExecutionResult {
                title: format!("{} hits for \"{query}\"", hits.len()),
                output,
                metadata: Some(json!({ "hitCount": hits.len(), "query": query })),
            }))
        }
        "question" => {
            ensure_tool_permission(permissions, "question", "*")?;
            let questions = input
                .get("questions")
                .and_then(Value::as_array)
                .cloned()
                .ok_or_else(|| "tool argument questions is required".to_string())?;
            if questions.is_empty() {
                return Err("tool argument questions must not be empty".to_string());
            }
            let (sender, receiver) = tokio::sync::oneshot::channel();
            let request = QuestionRequestInfo {
                id: Id::ascending(IdKind::Question).to_string(),
                session_id: session_id.to_string(),
                message_id: message_id.to_string(),
                questions: questions.clone(),
            };
            state
                .inner
                .store
                .save_question_request(&request)
                .await
                .map_err(|error| error.to_string())?;
            state
                .inner
                .question_waiters
                .write()
                .await
                .insert(request.id.clone(), QuestionPending { sender });
            state
                .inner
                .questions
                .write()
                .await
                .insert(request.id.clone(), request.clone());
            state.publish(EventPayload::new(
                event_type::QUESTION_ASKED,
                json!(request),
            ));

            let answers = receiver
                .await
                .map_err(|_| "question request was closed".to_string())??;
            let formatted = questions
                .iter()
                .enumerate()
                .map(|(index, question)| {
                    let label = question
                        .get("question")
                        .or_else(|| question.get("label"))
                        .and_then(Value::as_str)
                        .unwrap_or("Question");
                    let answer = answers
                        .get(index)
                        .filter(|items| !items.is_empty())
                        .map(|items| items.join(", "))
                        .unwrap_or_else(|| "Unanswered".to_string());
                    format!("\"{label}\"=\"{answer}\"")
                })
                .collect::<Vec<_>>()
                .join(", ");
            Ok(Some(tool::ToolExecutionResult {
                title: format!(
                    "Asked {} question{}",
                    questions.len(),
                    if questions.len() == 1 { "" } else { "s" }
                ),
                output: format!(
                    "User has answered your questions: {formatted}. You can now continue with the user's answers in mind."
                ),
                metadata: Some(json!({ "answers": answers })),
            }))
        }
        "background_task" => {
            ensure_native_process_tool(state, Some(session_id), None, tool_name).await?;
            let result = crate::background_job::start_background_task_tool(
                state,
                snapshot.clone(),
                session_id,
                permissions,
                input,
                env,
            )
            .await?;
            Ok(Some(result))
        }
        "background_task_result" => {
            ensure_tool_permission(permissions, "background_task_result", "*")?;
            let result = crate::background_job::background_task_result_tool(
                snapshot.background().map_err(|error| error.to_string())?,
                session_id,
                input,
            )
            .await?;
            Ok(Some(result))
        }
        "neo_task" => {
            ensure_tool_permission(permissions, "neo_task", "*")?;
            let parent = state.inner.store.get_session(session_id.as_str()).await.map_err(|error| error.to_string())?
                .ok_or_else(|| "Session not found".to_string())?;
            if !parent.is_neo() { return Err("neo_task is only available to Neo".into()); }
            let delegate = crate::neo::delegate(state, &parent, &input).await.map_err(|e| e.to_string())?;
            let mut input = input;
            input["subagent_type"] = json!("build");
            input["background"] = json!(true);
            input["task_id"] = json!(delegate.id);
            crate::plugins::subagents::start_task_tool(state, snapshot.clone(), session_id, input, cancel.clone()).await.map(Some)
        }
        "task" => {
            let mut input = input;
            let parent = state.inner.store.get_session(session_id.as_str()).await.map_err(|e| e.to_string())?.ok_or("Missing parent")?;
            if crate::session_messaging::governor_task(state, &parent, message_id).await? {
                if input.get("directory").is_some_and(|path| path != &parent.directory)
                    || input.get("workspace_id").is_some() || input.get("session_id").is_some() { return Err("Invalid Governor task scope".into()); }
                if input.get("subagent_type").and_then(Value::as_str).is_none_or(|name| matches!(name, "" | "default")) {
                    input["subagent_type"] = json!("build");
                }
            }
            let agent_name = crate::plugins::subagents::task_agent_name(snapshot.config().default_subagent_harness.as_deref(), &input)?;
            ensure_tool_permission(permissions, "task", &agent_name)?;
            crate::plugins::subagents::start_task_tool(
                state,
                snapshot.clone(),
                session_id,
                input,
                cancel.clone(),
            )
            .await
            .map(Some)
        }
        "subagent_options" => preview_subagent_options(
            state, session_id, permissions, input, cancel, snapshot,
        )
        .await
        .map(Some),
        "task_result" => {
            ensure_tool_permission(permissions, "task_result", "*")?;
            let result = crate::plugins::subagents::task_result_tool(
                state, snapshot, session_id, input,
            )
            .await?;
            Ok(Some(result))
        }
        "stop_task" => {
            ensure_tool_permission(permissions, "stop_task", "*")?;
            let result = crate::plugins::subagents::stop_task_tool(
                state, snapshot, session_id, input,
            )
            .await?;
            Ok(Some(result))
        }
        "complete_goal" => {
            ensure_tool_permission(permissions, "complete_goal", "*")?;
            let status = validate_goal_completion(&input)?;
            let summary = string_arg(&input, "summary").expect("validated summary");
            let mut info = state
                .inner
                .store
                .get_session(session_id.as_str())
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("session {session_id} not found"))?;
            if !crate::plugins::enabled(
                snapshot,
                neoism_agent_builtins::plugin::goals::ID,
            ) {
                return Err("Goal plugin is disabled for the workspace".to_string());
            }
            let Some(mut goal) = info.goal() else {
                return Ok(Some(tool::ToolExecutionResult {
                    title: "No active goal".to_string(),
                    output: "There is no persistent goal to complete for this session."
                        .to_string(),
                    metadata: None,
                }));
            };
            goal = neoism_agent_builtins::plugin::goals::complete(
                goal,
                status,
                &summary,
                now_millis(),
            );
            info.set_goal(&goal);
            info.time.updated = now_millis()
                .max(info.time.updated.saturating_add(1))
                .max(goal.updated);
            state
                .inner
                .store
                .update_session(&info)
                .await
                .map_err(|error| error.to_string())?;
            state.publish(EventPayload::new(
                event_type::SESSION_UPDATED,
                json!({ "sessionID": session_id, "info": info }),
            ));
            let (title, output) = match status {
                neoism_agent_core::GoalStatus::Blocked => (
                    "Goal blocked".to_string(),
                    "The persistent goal is marked blocked; autonomous continuation has stopped. The user has been shown why."
                        .to_string(),
                ),
                _ => (
                    "Goal complete".to_string(),
                    "The persistent goal is marked complete; autonomous continuation has stopped."
                        .to_string(),
                ),
            };
            Ok(Some(tool::ToolExecutionResult {
                title,
                output,
                metadata: Some(
                    json!({ "status": status.label(), "summary": goal.summary }),
                ),
            }))
        }
        "plan_enter" => {
            ensure_tool_permission(permissions, "plan_enter", "*")?;
            let mut info = state
                .inner
                .store
                .get_session(session_id.as_str())
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("session {session_id} not found"))?;
            info.extra.insert(
                "mode".to_string(),
                json!({ "type": "plan", "entered": now_millis() }),
            );
            info.time.updated = now_millis();
            state
                .inner
                .store
                .update_session(&info)
                .await
                .map_err(|error| error.to_string())?;
            state.publish(EventPayload::new(
                event_type::SESSION_UPDATED,
                json!({ "sessionID": session_id, "info": info }),
            ));
            Ok(Some(tool::ToolExecutionResult {
                title: "Entered plan mode".to_string(),
                output:
                    "Plan mode is active for this session. Do not edit files until plan mode exits."
                        .to_string(),
                metadata: Some(json!({ "mode": "plan" })),
            }))
        }
        "plan_exit" => {
            ensure_tool_permission(permissions, "plan_exit", "*")?;
            let mut info = state
                .inner
                .store
                .get_session(session_id.as_str())
                .await
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("session {session_id} not found"))?;
            info.extra.remove("mode");
            info.time.updated = now_millis();
            state
                .inner
                .store
                .update_session(&info)
                .await
                .map_err(|error| error.to_string())?;
            state.publish(EventPayload::new(
                event_type::SESSION_UPDATED,
                json!({ "sessionID": session_id, "info": info }),
            ));
            Ok(Some(tool::ToolExecutionResult {
                title: "Exited plan mode".to_string(),
                output: "Plan mode is no longer active for this session.".to_string(),
                metadata: Some(json!({ "mode": "build" })),
            }))
        }
        _ => Ok(None),
    }
}

fn validate_goal_completion(input: &Value) -> Result<neoism_agent_core::GoalStatus, String> {
    use neoism_agent_core::GoalStatus;
    let status = match input.get("status").and_then(Value::as_str) {
        Some("complete") => GoalStatus::Complete,
        Some("blocked") => GoalStatus::Blocked,
        _ => return Err("complete_goal requires an explicit status: complete or blocked. The goal remains active.".into()),
    };
    if input
        .get("summary")
        .and_then(Value::as_str)
        .is_none_or(|text| text.trim().is_empty())
    {
        return Err("complete_goal requires a non-empty summary of the entire result or the concrete blocker. The goal remains active.".into());
    }
    Ok(status)
}

#[cfg(test)]
mod goal_completion_tests {
    use super::*;

    #[test]
    fn goal_completion_rejects_implicit_or_unsupported_completion() {
        for input in [
            json!({"summary":"Only finished X"}),
            json!({"status":"done", "summary":"Done"}),
            json!({"status":"complete", "summary":" "}),
        ] {
            assert!(validate_goal_completion(&input).is_err());
        }
    }

    #[test]
    fn goal_completion_accepts_explicit_results_without_extra_audit_fields() {
        assert_eq!(
            validate_goal_completion(&json!({"status":"complete", "summary":"Implemented and verified the entire goal."})).unwrap(),
            neoism_agent_core::GoalStatus::Complete
        );
        assert_eq!(validate_goal_completion(&json!({"status":"blocked", "summary":"Deployment needs credentials which only the user can supply."})).unwrap(), neoism_agent_core::GoalStatus::Blocked);
    }
}

/// Hard backstop against runaway subagent recursion, independent of the
/// permission-based guard: a session more than this many levels deep in the
/// parent chain may not spawn further subagents. (Codex defaults to depth 1;
/// we leave headroom for agents whose config explicitly grants `task`.)
pub(crate) const MAX_SUBTASK_DEPTH: usize = 3;

/// Number of ancestors above `session` in the subagent tree (root => 0).
pub(crate) async fn session_subtask_depth(
    state: &AppState,
    session: &SessionInfo,
) -> usize {
    let mut depth = 0usize;
    let mut ancestor = session.parent_id.clone();
    // Bounded walk so malformed parent links can never loop forever.
    while let Some(id) = ancestor {
        depth += 1;
        if depth >= 16 {
            break;
        }
        ancestor = match state.inner.store.get_session(id.as_str()).await {
            Ok(Some(info)) => info.parent_id,
            _ => None,
        };
    }
    depth
}

fn dangerously_skip_permissions_enabled(
    config: &neoism_agent_core::AgentConfigDocument,
) -> bool {
    config.dangerously_skip_permissions
}

async fn preview_subagent_options(
    state: &AppState,
    session_id: &Id,
    permissions: &[PermissionRule],
    input: Value,
    cancel: Option<Arc<AtomicBool>>,
    snapshot: &crate::workspace_runtime::PluginGenerationLease,
) -> Result<tool::ToolExecutionResult, String> {
    use axum::extract::{Query, State};
    use axum::http::HeaderMap;
    use crate::external_agent::options;

    snapshot.ensure_active().map_err(|error| error.to_string())?;
    let session = state
        .inner
        .store
        .get_session(session_id.as_str())
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "subagent_options requires an active session".to_string())?;
    let services = state.services();
    // The HTTP preview requires live caller claims on a worker; do not mint
    // request credentials from persisted session metadata.
    if services.hosted
        || services.workspace_worker.is_some()
        || !crate::caller::native_execution_allowed(
            &crate::caller::session_execution_policy(services, &session),
        )
    {
        return Err("external subagent options are unavailable for this session".into());
    }
    let directory =
        crate::windows_process::canonicalize_path(std::path::Path::new(&session.directory))
            .map_err(|error| format!("cannot resolve the current session directory: {error}"))?;
    if !crate::caller::services_allow_session_path(services, &session, &directory) {
        return Err("external subagent options directory is outside the session scope".into());
    }
    let runtime =
        subagent_options_runtime(snapshot.config().default_subagent_harness.as_deref(), &input)?;
    let provider = runtime.provider_id();
    // Preview has its own approval. It must not inspect a denied harness or
    // grant a task approval that would later be reused to start a child.
    if permission::evaluate("task", runtime.agent_name(), permissions).action
        == PermissionAction::Deny
    {
        return Err(format!("task permission denies external harness {provider}"));
    }
    ensure_tool_permission(permissions, "subagent_options", provider)?;

    // Reuse the existing preview (including provider discovery and cache
    // semantics), not the session selection or task-spawn APIs.
    let query = serde_json::from_value(json!({"provider": provider, "directory": directory}))
        .map_err(|error| format!("invalid external options preview request: {error}"))?;
    let preview = options::preview(State(state.clone()), Query(query), HeaderMap::new(), None);
    let response = match cancel {
        Some(cancel) => tokio::select! {
            biased;
            _ = crate::session_loop::wait_for_cancellation(cancel) => return Err("tool call aborted".into()),
            response = preview => response,
        },
        None => preview.await,
    }
    .map_err(|error| format!("{provider} options preview failed: {error}"))?;
    let response = serde_json::to_value(response.0).map_err(|error| error.to_string())?;
    subagent_options_result(provider, response)
}

fn subagent_options_runtime(
    configured: Option<&str>,
    input: &Value,
) -> Result<crate::external_agent::ExternalRuntime, String> {
    let args = input
        .as_object()
        .ok_or("subagent_options requires an object")?;
    if args.keys().any(|key| key != "subagent_type") {
        return Err("subagent_options only accepts subagent_type".into());
    }
    if args.contains_key("subagent_type") && string_arg(input, "subagent_type").is_none() {
        return Err("subagent_type must be a non-empty string".into());
    }
    let name = crate::plugins::subagents::task_agent_name(configured, input)?;
    crate::external_agent::ExternalRuntime::resolve(&name).ok_or_else(|| {
        format!("{name:?} is not an external subagent harness; specify an external subagent_type")
    })
}

fn subagent_options_result(
    provider: &str,
    mut response: Value,
) -> Result<tool::ToolExecutionResult, String> {
    if response["catalogStale"] == true {
        return Err(format!(
            "{provider} returned a stale options catalog; retry before selecting a model"
        ));
    }
    Ok(tool::ToolExecutionResult {
        title: format!("{provider} subagent options"),
        output: json!({
            "provider": provider,
            "configOptions": response["configOptions"].take(),
            "selectedOptions": response["selectedOptions"].take(),
        })
        .to_string(),
        metadata: None,
    })
}

#[cfg(test)]
mod subagent_options_tests {
    use super::*;

    #[test]
    fn resolves_only_external_harnesses_and_rejects_scope_arguments() {
        let resolve = |input| {
            subagent_options_runtime(Some("claude-code"), &input).map(|runtime| runtime.provider_id())
        };
        assert_eq!(resolve(json!({})).unwrap(), "claude");
        assert_eq!(
            resolve(json!({"subagent_type": "default"})).unwrap(),
            "claude"
        );
        assert_eq!(
            resolve(json!({"subagent_type": "openai-codex"})).unwrap(),
            "codex"
        );
        for input in [
            json!({"subagent_type": "explore"}),
            json!({"subagent_type": "unknown"}),
            json!({"subagent_type": " "}),
            json!({"directory": "/elsewhere"}),
            json!({"session_id": "another"}),
            json!({"external_options": {"model": "unverified"}}),
        ] {
            assert!(resolve(input).is_err());
        }
        assert!(subagent_options_runtime(None, &json!({})).is_err());
    }

    #[test]
    fn exposes_exact_advertised_models_but_refuses_stale_catalogs() {
        let options = json!([{
            "id": "provider-model", "type": "select", "category": "model",
            "currentValue": "base", "options": [{"value": "fast", "name": "Fast"}]
        }]);
        let mut response = json!({
            "configOptions": options,
            "selectedOptions": {},
            "externalSessionId": "not-for-the-agent",
        });
        let result = subagent_options_result("codex", response.clone()).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&result.output).unwrap(),
            json!({"provider": "codex", "configOptions": options, "selectedOptions": {}})
        );
        response["catalogStale"] = json!(true);
        assert!(subagent_options_result("codex", response)
            .unwrap_err()
            .contains("stale"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn previews_current_session_without_starting_a_task() {
        use axum::{body::Body, http::Request};
        use std::os::unix::fs::PermissionsExt;
        use tower::ServiceExt;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let directory = root.to_str().unwrap();
        let adapter = root.join("fx");
        std::fs::write(
            &adapter,
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s\n' "$line" >> requests.log
  id=${line#*\"id\":}; id=${id%%,*}
  case "$line" in
    *'"method":"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1}}\n' "$id" ;;
    *'"method":"session/new"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"preview-only","configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"fast","options":[{"value":"fast","name":"Fast"}]}]}}\n' "$id" ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::set_permissions(&adapter, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut services = crate::standard_services();
        services.executables = Arc::new(
            crate::executable::test_support::FakeExecutableService::with("fx", &adapter),
        );
        let state = AppState::open_database_with_services(root.join("agent.sqlite3"), services)
            .await
            .unwrap();
        let response = crate::app(state.clone())
            .oneshot(
                Request::post("/v2/sessions")
                    .header("x-neoism-directory", directory)
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(response.status().is_success());
        let bytes = axum::body::to_bytes(response.into_body(), 64_000).await.unwrap();
        let session: SessionInfo = serde_json::from_slice(&bytes).unwrap();
        let snapshot = state.plugin_snapshot(directory).await;
        let input = json!({"subagent_type": "fx"});
        let mut permissions = vec![PermissionRule {
            permission: "subagent_options".into(),
            pattern: "fx".into(),
            action: PermissionAction::Allow,
        }];
        permissions.push(PermissionRule {
            permission: "task".into(),
            pattern: "fx".into(),
            action: PermissionAction::Deny,
        });
        let denied = preview_subagent_options(
            &state,
            &session.id,
            &permissions,
            input.clone(),
            None,
            &snapshot,
        )
        .await
        .unwrap_err();
        drop(snapshot);
        assert!(denied.contains("task permission denies"));
        assert!(!root.join("requests.log").exists());
        permissions.pop();
        let result = execute_tool_call_with_permission_wait(
            &state,
            &session.id,
            &Id::ascending(IdKind::Message),
            directory,
            permissions,
            "options-preview",
            "subagent_options",
            input,
        )
        .await
        .unwrap();
        let output: Value = serde_json::from_str(&result.output).unwrap();
        assert_eq!(output["configOptions"][0]["options"][0]["value"], "fast");
        let calls = std::fs::read_to_string(root.join("requests.log")).unwrap();
        assert!(calls.contains(directory));
        assert!(!calls.contains("session/prompt"));
        assert!(!calls.contains("session/set_config_option"));
        state.shutdown().await.unwrap();
    }
}

pub(crate) fn ensure_tool_permission(
    permissions: &[PermissionRule],
    permission_name: &str,
    target: &str,
) -> Result<(), crate::permission_runtime::PermissionCheckError> {
    match permission::evaluate(permission_name, target, permissions).action {
        PermissionAction::Allow => Ok(()),
        PermissionAction::Ask => Err(crate::permission_runtime::permission_required(
            permission_name,
            target,
        )),
        PermissionAction::Deny => Err(crate::permission_runtime::permission_denied(
            permission_name,
            target,
        )),
    }
}

fn string_arg(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned)
}

fn last_text_part(message: &MessageWithParts) -> Option<String> {
    message.parts.iter().rev().find_map(|part| match part {
        Part::Text(text) => Some(text.text.clone()),
        _ => None,
    })
}

pub(crate) fn last_assistant_error(message: &MessageWithParts) -> Option<String> {
    let MessageInfo::Assistant(assistant) = &message.info else {
        return None;
    };
    assistant
        .error
        .as_ref()
        .and_then(|error| {
            error
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| error.as_str())
        })
        .map(str::to_string)
}

pub(crate) fn last_assistant_text(message: &MessageWithParts) -> Option<String> {
    let MessageInfo::Assistant(assistant) = &message.info else { return None; };
    if assistant.time.completed.is_none()
        || assistant.error.is_some()
        || assistant.finish.as_deref() == Some("tool-calls")
    {
        return None;
    }
    last_text_part(message)
}

/// A task belongs to this session if the session appears anywhere in the
/// task's ancestor chain — not just as the direct parent. Grandchildren are
/// real work this session caused (a subagent's own subagents), and the model
/// must be able to inspect and stop them; matching direct children only left
/// nested subagent trees invisible and unstoppable from the root session.
pub(crate) async fn ensure_child_task_belongs_to_parent(
    state: &AppState,
    parent: &SessionInfo,
    child: &SessionInfo,
) -> Result<(), String> {
    if crate::state::cabinet::governor(state, parent).await.map_err(|e| e.to_string())?.is_some()
        && (parent.directory != child.directory || !crate::session_messaging::can_share(parent, child)
            || !crate::neo::legacy_owned(child)) { return Err("Task is outside this directory".into()); }
    let mut ancestor = child.task_parent_id();
    let mut hops = 0usize;
    while let Some(id) = ancestor {
        if id.as_str() == parent.id.as_str() {
            return Ok(());
        }
        hops += 1;
        if hops >= 16 {
            break;
        }
        ancestor = match state.inner.store.get_session(id.as_str()).await {
            Ok(Some(info)) => info.task_parent_id(),
            _ => None,
        };
    }
    Err(format!(
        "task_id {} is not a subagent task for session {}",
        child.id, parent.id
    ))
}

/// Every session in the subagent tree rooted at `root_id` (children,
/// grandchildren, ...), breadth-first.
pub(crate) async fn descendant_sessions(
    state: &AppState,
    root_id: &str,
) -> Result<Vec<SessionInfo>, String> {
    let mut queue = vec![root_id.to_string()];
    let mut visited = std::collections::HashSet::from([root_id.to_string()]);
    let mut descendants = Vec::new();
    while let Some(id) = queue.pop() {
        let children = state
            .inner
            .store
            .list_task_sessions(&id)
            .await
            .map_err(|error| error.to_string())?;
        for child in children {
            if visited.insert(child.id.to_string()) {
                queue.push(child.id.to_string());
                descendants.push(child);
            }
        }
    }
    Ok(descendants)
}

pub(crate) async fn session_is_running(state: &AppState, session_id: &str) -> bool {
    state
        .inner
        .session_coordinator
        .active_run(session_id)
        .await
        .is_some()
}

pub(crate) async fn steer_child_task_prompt(
    state: &AppState,
    child_session_id: &str,
    parts: Vec<PromptPart>,
    agent: &str,
    model: Option<UserModel>,
) -> Result<usize, String> {
    let generation = Id::ascending(IdKind::Message);
    let request = PromptRequest {
        message_id: Some(generation.clone()),
        model,
        agent: Some(agent.to_string()),
        no_reply: false,
        system: None,
        tools: None,
        author: None,
        sender: None,
        parts,
    };
    // Persist the exact drain generation before the queue row can run.
    crate::session_actions::mark_subtask_notify_on_idle(
        state,
        child_session_id,
        &generation,
    )
    .await
    .map_err(|error| error.to_string())?;
    let event_request = request.clone();
    let (start_worker, queue_len) =
        crate::session_queue::enqueue_prompt_request_with_delivery(
            state,
            child_session_id,
            request,
            "steer",
        )
        .await
        .map_err(|error| error.to_string())?;
    // Match a human steering the main agent: the active child absorbs this at
    // its next step boundary. If its run ends first, the same durable row falls
    // back to the worker as a new turn. Keep the child completion obligation
    // across both paths.
    crate::session_queue::publish_prompt_queue_changed(
        state,
        child_session_id,
        "enqueue",
        Some(&event_request),
        Some("steer"),
        0,
    )
    .await;
    crate::session_queue::publish_prompt_queue_status(state, child_session_id, queue_len)
        .await;
    if start_worker {
        crate::session_queue::spawn_drain_prompt_queue(
            state.clone(),
            child_session_id.to_string(),
        );
    }
    Ok(queue_len)
}

pub(crate) fn task_running_output(child_session_id: &str) -> String {
    [
        format!("task_id: {child_session_id}"),
        "status: running".to_string(),
        String::new(),
        "The subagent is still running. Unless the user explicitly asked you to continue with independent work, stop your turn now and wait for the subagent completion notification."
            .to_string(),
    ]
    .join("\n")
}

pub(crate) async fn task_result_output_for_child(
    state: &AppState,
    child: &SessionInfo,
) -> Result<(String, String), String> {
    let lifecycle = match child
        .extra
        .get(crate::execution_activity::EXECUTION_ID_KEY)
        .and_then(Value::as_str)
    {
        Some(execution_id) => state
            .inner
            .store
            .execution_subtask_status(execution_id, child.id.as_str())
            .await
            .map_err(|error| error.to_string())?,
        None => None,
    };
    // The durable branch lifecycle is authoritative. A cancelled provider
    // future can leave its in-memory run entry behind until cleanup retries;
    // reporting that zombie as running hides the actual task failure.
    if lifecycle.as_deref() != Some("failed")
        && session_is_running(state, child.id.as_str()).await
    {
        return Ok((
            "running".to_string(),
            task_running_output(child.id.as_str()),
        ));
    }
    let messages = state
        .inner
        .store
        .list_messages(child.id.as_str())
        .await
        .map_err(|error| error.to_string())?;
    // A resumed generation must never reuse an older generation's final reply.
    let current = messages.iter().rev()
        .take_while(|message| !matches!(message.info, MessageInfo::User(_)))
        .find(|message| matches!(message.info, MessageInfo::Assistant(_)));
    if lifecycle.as_deref() == Some("failed") {
        let error = current
            .and_then(last_assistant_error)
            .unwrap_or_else(|| {
                "Subagent task terminated before producing a result.".to_string()
            });
        return Ok((
            "error".to_string(),
            [
                format!("task_id: {}", child.id),
                "status: error".to_string(),
                String::new(),
                "<task_error>".to_string(),
                error,
                "</task_error>".to_string(),
            ]
            .join("\n"),
        ));
    }
    if let Some(error) = current.and_then(last_assistant_error)
        .filter(|_| lifecycle.as_deref() != Some("outstanding"))
    {
        let output = [
            format!("task_id: {}", child.id),
            "status: error".to_string(),
            String::new(),
            "<task_error>".to_string(),
            error,
            "</task_error>".to_string(),
        ]
        .join("\n");
        return Ok(("error".to_string(), output));
    }
    if let Some(text) = current.and_then(last_assistant_text)
        .filter(|_| lifecycle.as_deref() != Some("outstanding"))
    {
        return Ok((
            "completed".to_string(),
            task_result_output(child.id.as_str(), text),
        ));
    }
    Ok((
        "pending".to_string(),
        [
            format!("task_id: {}", child.id),
            "status: pending".to_string(),
            String::new(),
            "No subagent result is available yet.".to_string(),
        ]
        .join("\n"),
    ))
}

pub(crate) async fn task_status_for_child(
    state: &AppState,
    child: &SessionInfo,
) -> Result<String, String> {
    let (status, _) = task_result_output_for_child(state, child).await?;
    Ok(status)
}

pub(crate) fn task_result_output(child_session_id: &str, text: String) -> String {
    [
        format!(
            "task_id: {child_session_id} (for resuming to continue this task if needed)"
        ),
        "status: completed".to_string(),
        String::new(),
        "<task_result>".to_string(),
        text,
        "</task_result>".to_string(),
    ]
    .join("\n")
}

pub(crate) async fn run_child_task_prompt_with_cancel(
    state: &AppState,
    child_id: &str,
    generation: MessageId,
    parts: Vec<PromptPart>,
    agent: String,
    model: Option<UserModel>,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<MessageWithParts, ApiError> {
    let abort_task = cancel.map(|cancel| {
        let state = state.clone();
        let child_id = child_id.to_string();
        tokio::spawn(async move {
            while !cancel.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            crate::session_actions::abort_session_run(&state, &child_id).await;
        })
    });
    let result =
        append_child_subtask_prompt(state, child_id, generation, parts, agent, model)
            .await;
    if let Some(task) = abort_task {
        task.abort();
    }
    result
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(crate) async fn execute_tool_call_in_generation(
    state: &AppState,
    session_id: &Id,
    message_id: &Id,
    directory: &str,
    permissions: Vec<PermissionRule>,
    call_id: &str,
    tool_name: &str,
    input: Value,
    snapshot: crate::workspace_runtime::PluginGenerationLease,
) -> Result<tool::ToolExecutionResult, String> {
    execute_tool_call_scoped(
        state,
        session_id,
        message_id,
        directory,
        permissions,
        call_id,
        tool_name,
        input,
        snapshot,
        Default::default(),
    )
    .await
}

fn background_restart_mode(input: &Value) -> Result<Option<RestartMode>, String> {
    let mut selected = None;
    for mode in [RestartMode::WaitV1, RestartMode::SessionV1] {
        if let Some(flag) = input.get(mode.argument()) {
            if flag != &Value::Bool(true) {
                return Err(format!("compose {} must be explicitly true", mode.argument()));
            }
            if selected.replace(mode).is_some() {
                return Err("compose restart modes cannot be combined".into());
            }
        }
    }
    Ok(selected)
}

fn validate_background_restart_input(input: &Value, mode: RestartMode) -> Result<(), String> {
    let valid = input.as_object().is_some_and(|obj| {
        obj.keys().all(|key| key == mode.argument() || matches!(key.as_str(), "code" | "input" | "resume" | "resumeValue"))
            && match (obj.get("code"), obj.get("resume")) {
                (Some(Value::String(_)), None) => !obj.contains_key("resumeValue"),
                (None, Some(Value::String(_))) => !obj.contains_key("input"),
                _ => false,
            }
    });
    if valid {
        Ok(())
    } else {
        Err(format!("{} requires code with optional input, or resume with optional resumeValue; omit other modes", mode.argument()))
    }
}

fn live_compose_cutoff(input: &Value) -> Result<Option<u64>, String> {
    let Some(cutoff) = input.get("handoffAfterMs") else { return Ok(None) };
    let cutoff = cutoff.as_u64().filter(|ms| (1..=60_000).contains(ms))
        .ok_or("compose handoffAfterMs must be an integer from 1 to 60000")?;
    if !input.as_object().is_some_and(|obj| {
        obj.get("code").is_some_and(Value::is_string)
            && obj.keys().all(|key| matches!(key.as_str(), "handoffAfterMs" | "code" | "input"))
    }) {
        return Err("compose handoffAfterMs requires code with optional input and cannot be combined with other modes".into());
    }
    Ok(Some(cutoff))
}

// Boxing this boundary makes compose -> child -> dispatcher recursion explicitly Send.
pub(crate) fn execute_tool_call_scoped<'a>(
    state: &'a AppState,
    session_id: &'a Id,
    message_id: &'a Id,
    directory: &'a str,
    permissions: Vec<PermissionRule>,
    call_id: &'a str,
    tool_name: &'a str,
    input: Value,
    snapshot: crate::workspace_runtime::PluginGenerationLease,
    scope: crate::tool_composition::CallScope,
) -> futures::future::BoxFuture<'a, Result<tool::ToolExecutionResult, String>> {
    Box::pin(async move {
        let started = crate::perf::now();
        let input_bytes = input.to_string().len();
        if crate::agent_tool_registry::tool_contribution(&snapshot, tool_name).is_none() {
            return Err(format!("unknown or disabled tool {tool_name}"));
        }
        let workspace_directory = crate::workspace_runtime::canonical_location(directory)
            .to_string_lossy()
            .into_owned();
        let directory = workspace_directory.as_str();
        let mut one_time_rules = Vec::new();
        let session = state
            .inner
            .store
            .get_session(session_id.as_str())
            .await
            .map_err(|error| error.to_string())?;
        // Existing-chat workflows own only this turn. Never stamp the shared session
        // with workflowRunID, which would also restrict later interactive turns.
        let unattended = session
            .as_ref()
            .is_some_and(|session| session.extra.contains_key("workflowRunID"))
            || matches!(
                state.inner.session_coordinator.queue_identity(session_id.as_str()).await.0,
                Some((_, Some(id))) if id.starts_with(crate::workflow::WORKFLOW_WAKE_MESSAGE_PREFIX)
            );
        if let Some(owner) = &scope.background_owner {
            if !scope.child {
                return Err("background composition no longer owns this session/directory".into());
            }
            owner.ensure_dispatch(state, session.as_ref().ok_or("background composition session not found")?, directory, &snapshot)?;
        }
        if tool_name == "workflow"
            && (unattended
                || scope.child
                || !session.as_ref().is_some_and(|session| {
                    crate::caller::session_tenant(session) == "local"
                        && crate::workflow::agent_tool_available(
                            state,
                            &snapshot,
                            &crate::caller::session_execution_policy(state.services(), session),
                        )
                }))
        {
            return Err("workflow requires an interactive local session with Workflows enabled".into());
        }
        let tenant_id = session
            .as_ref()
            .map(|session| crate::caller::session_tenant(session).to_string())
            .unwrap_or_else(|| "local".to_string());
        let project_id = session
            .as_ref()
            .map(|session| session.project_id.clone())
            .unwrap_or_else(|| project_info(state, directory.to_string()).id);
        let approval_scope = (tenant_id, project_id);
        // Invocation hooks are part of one logical tool call. Approval may resume
        // permission evaluation, but it must never rerun hooks or regenerate the
        // environment and thereby duplicate plugin side effects.
        let ctx = plugin::ToolExecutionContext {
            tool_id: tool_name.to_string(),
            directory: directory.to_string(),
            session_id: Some(session_id.to_string()),
            message_id: Some(message_id.to_string()),
            call_id: Some(call_id.to_string()),
        };
        let explicit_background = tool_name == "compose" && input["background"] == true;
        let explicit_detached_durable = explicit_background && input["durable"] == true;
        let restart_mode = if tool_name == "compose" { background_restart_mode(&input)? } else { None };
        let restart_target = restart_mode.and_then(|_| input.get("resume").cloned());
        let live_cutoff = if tool_name == "compose" { live_compose_cutoff(&input)? } else { None };
        let automatic = tool_name == "compose" && !unattended && !scope.child
            && scope.interactive_run.is_some() && scope.progress.is_some()
            && input["code"].is_string()
            && input.as_object().is_some_and(|obj| obj.keys().all(|k| matches!(k.as_str(), "code" | "input")))
            && crate::tool_composition::background::continuation_allowed(&permissions)
            && crate::tool_composition::background::continuation_allowed(
                session.as_ref().and_then(|s| s.permission.as_deref()).unwrap_or_default());
        let live_context = if automatic || live_cutoff.is_some() {
            let admission = async {
                use crate::tool_composition::background;
                if unattended || scope.child || (!automatic && !background::explicitly_allowed(&permissions)) {
                    return Err("live compose requires an explicit compose_background / local_interactive allow rule".into());
                }
                // Unlike ordinary foreground compose, even the root cannot use an
                // approval, auto-approval or a new permission prompt in this mode.
                crate::ensure_tool_permission(&permissions, "compose", "*").map_err(|error| error.to_string())?;
                let mut owner = background::Owner::new(state, session.as_ref().ok_or("composition session not found")?, directory)?;
                if automatic { owner.automatic = Some(Default::default()); }
                let run = state.inner.session_coordinator.active_run(session_id.as_str()).await
                    .filter(|run| scope.interactive_run.as_deref() == Some(run.id.as_str()))
                    .ok_or("live compose requires an active interactive provider turn")?;
                if run.cancel.load(std::sync::atomic::Ordering::SeqCst)
                    || scope.cancel.as_ref().is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
                    || !state.inner.store.fresh_interactive_prompt_claim(session_id.as_str(), &run.id).await.map_err(|err| err.to_string())?
                {
                    return Err("live compose requires a fresh, uncancelled interactive turn".into());
                }
                snapshot.ensure_active().map_err(|err| err.to_string())?;
                if snapshot.is_retiring() || state.is_retired() {
                    return Err("live composition runtime is retiring".into());
                }
                let model = scope.progress.as_ref().ok_or("live compose requires a live provider message")?.model_id().await;
                Ok::<_, String>((owner, run, model))
            }.await;
            // Opportunistic transfer must not deny an ordinary foreground call.
            if automatic { admission.ok() } else { Some(admission?) }
        } else {
            None
        };
        if let Some(mode) = restart_mode {
            validate_background_restart_input(&input, mode)?;
        }
        if explicit_background && (input.get("resume").is_some() || input.get("resumeValue").is_some()) {
            return Err("background compose cannot resume a checkpoint".into());
        }
        let mut hooked_input = input;
        plugin::tool_execute_before(&snapshot, &ctx, &mut hooked_input)
            .map_err(|error| error.to_string())?;
        if tool_name == "compose" && live_compose_cutoff(&hooked_input)? != live_cutoff {
            return Err("compose handoffAfterMs must be explicit and cannot be changed by a hook".into());
        }
        if let Some((owner, run, model)) = live_context {
            if automatic && !hooked_input.as_object().is_some_and(|obj| obj.keys().all(|k| matches!(k.as_str(), "code" | "input"))) {
                return Err("a hook cannot change the live compose mode".into());
            }
            let cutoff = live_cutoff.map(std::time::Duration::from_millis).unwrap_or_else(|| {
                #[cfg(test)]
                if let Some(cutoff) = scope.test_foreground_wait { return cutoff; }
                std::time::Duration::from_secs(120)
            });
            return crate::tool_composition::background::LiveLaunch {
                progress: if automatic { scope.progress.clone() } else { None },
                owner, model, cutoff, message: message_id.clone(), permissions,
                snapshot: snapshot.clone(),
                code: hooked_input["code"].as_str().ok_or("live compose requires code")?.to_owned(),
                input: hooked_input.get("input").cloned(),
            }.run(state, &run, scope.cancel.as_deref(), |result| {
                plugin::tool_execute_after(&snapshot, &ctx, result).map_err(|error| error.to_string())
            }).await;
        }
        let background_code = if tool_name == "compose" {
            if background_restart_mode(&hooked_input)? != restart_mode {
                return Err("compose restart mode must be explicit and cannot be changed by a hook".into());
            }
            if let Some(mode) = restart_mode {
                validate_background_restart_input(&hooked_input, mode)?;
                if hooked_input.get("resume") != restart_target.as_ref() {
                    return Err("a hook cannot change the restartable background resume target".into());
                }
                hooked_input.get("code").and_then(Value::as_str)
            } else {
                match hooked_input.get("background") {
                    Some(Value::Bool(true)) if explicit_background => {
                        if hooked_input.get("resume").is_some() || hooked_input.get("resumeValue").is_some() {
                            return Err("background compose cannot resume a checkpoint".into());
                        }
                        if !matches!(hooked_input.get("durable"), None | Some(Value::Bool(_)))
                            || (hooked_input["durable"] == true) != explicit_detached_durable
                        {
                            return Err("background compose durable mode must be explicit and cannot be changed by a hook".into());
                        }
                        Some(hooked_input.get("code").and_then(Value::as_str)
                            .ok_or_else(|| "background compose requires code".to_string())?)
                    }
                    None if !explicit_background => None,
                    Some(Value::Bool(false)) if !explicit_background && hooked_input.get("resume").is_none() => None,
                    _ => return Err("compose background must be an explicit boolean and cannot be changed by a hook".into()),
                }
            }
        } else {
            None
        };
        if let Some((validator, mcp_path)) = &scope.validation {
            let child_input = if let Some(path) = mcp_path {
                if hooked_input["action"] != "call" || hooked_input["tool"] != *path {
                    return Err("composition hook changed the captured MCP target".into());
                }
                &hooked_input["arguments"]
            } else {
                &hooked_input
            };
            validator
                .validate(child_input)
                .map_err(|error| format!("invalid hooked child input: {error}"))?;
        }
        let mut env = BTreeMap::new();
        let is_custom_tool =
            crate::agent_tool_registry::tool_contribution(&snapshot, tool_name)
                .is_some_and(|contribution| {
                    contribution.plugin_id
                        == neoism_agent_builtins::plugin::custom_tools::ID
                });
        if tool_name == "bash" || tool_name == "background_task" || is_custom_tool {
            plugin::shell_env(
                &snapshot,
                &plugin::ShellEnvContext {
                    cwd: directory.to_string(),
                    session_id: Some(session_id.to_string()),
                    call_id: Some(call_id.to_string()),
                },
                &mut env,
            )
            .map_err(|error| error.to_string())?;
        }
        // Detached leaves must not bind to either the originating turn or a
        // newer turn in this session. Their interpreter owns cancellation.
        let foreground_authority = || scope.background_owner.as_ref().is_none_or(|owner| owner.pin_foreground());
        let active_run = if scope.background_owner.is_none() {
            state.inner.session_coordinator.active_run(session_id.as_str()).await
        } else {
            None
        };
        let background_context = if restart_mode.is_some() || background_code.is_some() {
            use crate::tool_composition::background;
            if scope.child || !background::explicitly_allowed(&permissions) {
                return Err("background compose requires an explicit compose_background / local_interactive allow rule".into());
            }
            let run = active_run.as_ref().filter(|run| scope.interactive_run.as_deref() == Some(run.id.as_str()))
                .ok_or_else(|| "background compose requires an active interactive provider turn".to_string())?;
            let session = session.as_ref().ok_or_else(|| "composition session not found".to_string())?;
            let owner = background::Owner::new(state, session, directory)?;
            if !state.inner.store.fresh_interactive_prompt_claim(session_id.as_str(), &run.id).await.map_err(|err| err.to_string())? {
                return Err("background compose cannot be started by a recovered or automated turn".into());
            }
            let progress = scope.progress.as_ref().ok_or_else(|| "background compose requires a live provider message".to_string())?;
            let authority = if let Some(mode) = restart_mode {
                let model = scope.interactive_model.as_ref().ok_or("restartable background compose requires a resolved interactive model")?;
                Some(background::WaitAuthority::new(mode, session, &permissions, model)?)
            } else { None };
            Some((owner, progress.model_id().await, authority))
        } else {
            None
        };
        let cancel_bridge = crate::tool_composition::CancellationBridge::new(
            scope.cancel.clone(),
            active_run.as_ref().map(|run| run.cancel.clone()),
        );
        let cancel = cancel_bridge.flag();
        for _ in 0..4 {
            if cancel
                .as_ref()
                .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
            {
                return Err("tool call aborted".into());
            }
            let mut effective = permissions.clone();
            // A detached run has only the turn's base authority. It cannot
            // pick up session approvals or request a new grant after handoff.
            if scope.background_owner.is_none() {
                effective.extend(
                    state.inner.permission_approvals.read().await.get(&approval_scope)
                        .cloned().unwrap_or_default(),
                );
            }
            effective.extend(one_time_rules.clone());
            let execution = if let (Some((owner, model, authority)), Some(run)) =
                (&background_context, &active_run)
            {
                match crate::ensure_tool_permission(&effective, "compose", "*") {
                    Ok(()) => {
                        use crate::tool_composition::background::Work;
                        let work = if let Some(id) = restart_target.as_ref().and_then(Value::as_str) {
                            Work::ResumeWait { id: id.to_owned(),
                                value: hooked_input.get("resumeValue").cloned().unwrap_or(Value::Null),
                                authority: authority.clone().ok_or("restartable background authority is missing")?,
                            }
                        } else {
                            Work::Start { code: background_code.ok_or("background compose requires code")?.to_owned(),
                                input: hooked_input.get("input").cloned(), durable: explicit_detached_durable || restart_mode.is_some(),
                                wait: authority.clone(),
                            }
                        };
                        return crate::tool_composition::background::Launch {
                            owner: owner.clone(),
                            message: message_id.clone(),
                            model: model.clone(),
                            permissions,
                            snapshot: snapshot.clone(),
                            work,
                        }
                        .start(state, &run.id, &run.cancel, |ack| {
                            plugin::tool_execute_after(&snapshot, &ctx, ack)
                                .map_err(|err| err.to_string())
                        }).await;
                    }
                    Err(error) => Err(error.to_string()),
                }
            } else {
                match execute_stateful_tool_call(
                    state,
                    session_id,
                    message_id,
                    call_id,
                    directory,
                    &effective,
                    &permissions,
                    tool_name,
                    hooked_input.clone(),
                    env.clone(),
                    cancel.clone(),
                    &snapshot,
                    scope.progress.clone(),
                )
                .await
                {
                    Ok(Some(result)) => Ok(result),
                    Ok(None) => {
                        execute_tool_call_with_env_and_cancel(
                            state,
                            Some(session_id),
                            directory,
                            effective,
                            tool_name,
                            hooked_input.clone(),
                            env.clone(),
                            cancel.clone(),
                            &snapshot,
                        )
                        .await
                    }
                    Err(error) => Err(error),
                }
            };
            match execution {
                Ok(mut result) => {
                    // Preserve known leaf effects before after-hooks, including
                    // hooks that fail or outlive composition's cleanup budget.
                    if let Some(effects) = &scope.effects {
                        effects
                            .record(call_id, tool_name, result.metadata.as_ref())
                            .await;
                    }
                    plugin::tool_execute_after(&snapshot, &ctx, &mut result)
                        .map_err(|error| error.to_string())?;
                    if !scope.child {
                        if let Some(session) = session.as_ref() {
                            apply_central_metadata_bounds(state, session, &mut result)
                                .await?;
                        }
                    }
                    apply_central_output_truncation(&mut result)?;
                    publish_lsp_updated_if_needed(state, &result);
                    tracing::info!(
                        target: "neoism_agent::perf",
                        session_id = %session_id,
                        message_id = %message_id,
                        call_id,
                        tool = tool_name,
                        directory,
                        input_bytes,
                        output_bytes = result.output.len(),
                        metadata_bytes = result.metadata.as_ref().map(|value| value.to_string().len()),
                        elapsed_ms = crate::perf::elapsed_ms(started),
                        "stateful tool execution completed"
                    );
                    return Ok(result);
                }
                Err(error) => {
                    let Some((permission, patterns)) =
                        parse_permission_required_error(&error)
                    else {
                        tracing::warn!(
                            target: "neoism_agent::perf",
                            session_id = %session_id,
                            message_id = %message_id,
                            call_id,
                            tool = tool_name,
                            directory,
                            input_bytes,
                            elapsed_ms = crate::perf::elapsed_ms(started),
                            error = %error,
                            "stateful tool execution failed"
                        );
                        return Err(error);
                    };
                    if unattended || !foreground_authority() {
                        return Err(crate::permission_runtime::permission_denied(
                            permission,
                            patterns.first().cloned().unwrap_or_else(|| "*".to_string()),
                        )
                        .to_string());
                    }
                    if scope.background_owner.is_some() {
                        let approvals = state.inner.permission_approvals.read().await;
                        let cached = approvals.get(&approval_scope).map(Vec::as_slice).unwrap_or_default();
                        if !patterns.is_empty() && patterns.iter().all(|pattern| {
                            crate::permission::evaluate(&permission, pattern, cached).action == PermissionAction::Allow
                        }) {
                            one_time_rules.extend(cached.iter().cloned());
                            continue;
                        }
                    }
                    // `dangerouslySkipPermissions` converts every ASK into an
                    // automatic one-time allow. Explicit DENY rules never reach
                    // this branch (they fail with "is denied", which does not
                    // parse as a permission-required error), so agent-level
                    // denies — e.g. `task` for sub-agents — keep denying even
                    // in skip-permissions mode.
                    // Clipboard replacement still requires a human grant.
                    if permission != "computer_clipboard"
                        && dangerously_skip_permissions_enabled(snapshot.config())
                    {
                        one_time_rules.extend(patterns.into_iter().map(|pattern| {
                            PermissionRule {
                                permission: permission.clone(),
                                pattern,
                                action: PermissionAction::Allow,
                            }
                        }));
                        continue;
                    }
                    let grant =
                        crate::permission_runtime::ask_permission_for_tool_cancellable(
                            state,
                            session_id,
                            message_id,
                            call_id,
                            tool_name,
                            &hooked_input,
                            &error,
                            cancel.clone(),
                        )
                        .await?;
                    one_time_rules.extend(grant);
                }
            }
        }
        Err("permission approval did not satisfy the tool call".to_string())
    })
}

pub(crate) async fn apply_central_metadata_bounds(
    state: &AppState,
    session: &neoism_agent_core::SessionInfo,
    result: &mut tool::ToolExecutionResult,
) -> Result<(), String> {
    let Some(metadata) = result.metadata.as_mut() else {
        return Ok(());
    };
    let tenant_id = crate::caller::session_tenant(session);
    crate::artifact_routes::externalize_tool_attachments(
        state,
        tenant_id,
        session.id.as_str(),
        metadata,
    )
    .await
    .map_err(|error| error.to_string())?;
    crate::snapshot::externalize_metadata_snapshots(
        state,
        tenant_id,
        session.id.as_str(),
        metadata,
    )
    .await
    .map_err(|error| error.to_string())
}

#[cfg(test)]
pub(crate) async fn execute_tool_call_with_permission_wait(
    state: &AppState,
    session_id: &Id,
    message_id: &Id,
    directory: &str,
    permissions: Vec<PermissionRule>,
    call_id: &str,
    tool_name: &str,
    input: Value,
) -> Result<tool::ToolExecutionResult, String> {
    let snapshot = state.plugin_snapshot(directory).await;
    execute_tool_call_in_generation(
        state,
        session_id,
        message_id,
        directory,
        permissions,
        call_id,
        tool_name,
        input,
        snapshot,
    )
    .await
}

fn truncate_direct_tool_result(
    mut result: tool::ToolExecutionResult,
    enabled: bool,
) -> Result<tool::ToolExecutionResult, String> {
    if enabled {
        apply_central_output_truncation(&mut result)?;
    }
    Ok(result)
}

pub(crate) fn apply_central_output_truncation(
    result: &mut tool::ToolExecutionResult,
) -> Result<(), String> {
    // User shell output is already bounded by local_process (1 MiB/stream).
    // Unlike model tools, its persisted terminal transcript must not be summarized.
    if crate::session_actions::shell::is_direct_shell() {
        return Ok(());
    }
    // Enrich outputs spilled by an individual tool or provider. Historically
    // these had outputPath but no artifact registration.
    let existing_path = result
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("outputPath"))
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
        .map(ToOwned::to_owned);
    if let Some(path_string) = existing_path {
        let has_artifact = result
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("artifact"))
            .is_some_and(|artifact| !artifact.is_null());
        if !has_artifact {
            if let Ok(full_output) = std::fs::read_to_string(&path_string) {
                let artifact = crate::tool::artifact::metadata(
                    None,
                    "tool-output",
                    &result.title,
                    &path_string,
                    &full_output,
                );
                let metadata = result.metadata.get_or_insert_with(|| json!({}));
                metadata["artifact"] = artifact;
            }
        }
        return Ok(());
    }
    let original_output = result.output.clone();
    let truncated = crate::tool::truncate::truncate_output(&original_output)
        .map_err(|error| format!("failed to retain complete tool output: {error}"))?;
    if !truncated.truncated {
        return Ok(());
    }
    result.output = truncated.output;

    let mut metadata = match result.metadata.take() {
        Some(Value::Object(map)) => map,
        Some(other) => {
            let mut map = serde_json::Map::new();
            map.insert("value".to_string(), other);
            map
        }
        None => serde_json::Map::new(),
    };
    metadata.insert("truncated".to_string(), json!(truncated.truncated));
    if let Some(path) = truncated.output_path {
        let path_string = path.to_string_lossy().to_string();
        metadata.insert("outputPath".to_string(), json!(path_string.clone()));
        metadata.insert(
            "artifact".to_string(),
            crate::tool::artifact::metadata(
                None,
                "tool-output",
                &result.title,
                &path_string,
                &original_output,
            ),
        );
    }
    result.metadata = Some(Value::Object(metadata));
    Ok(())
}

pub(crate) fn publish_lsp_updated_if_needed(
    state: &AppState,
    result: &tool::ToolExecutionResult,
) {
    if crate::lsp::tool_result_has_diagnostics(result) {
        state.publish(EventPayload::new(event_type::LSP_UPDATED, json!({})));
    }
}
