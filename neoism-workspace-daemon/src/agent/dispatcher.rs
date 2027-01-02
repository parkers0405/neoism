use super::*;

/// Handle a single inbound `AgentClientMessage` envelope from the
/// WebSocket router. Routes layer-1 envelopes to the legacy direct
/// proxy and layer-2 envelopes to the embedded agent-server.
pub fn dispatch(session: &AgentSession, msg: AgentClientMessage) {
    let inner = session.inner.clone();
    match msg {
        // Only the hosting socket can authenticate a local desktop operator.
        AgentClientMessage::ListOfficeReplicas { .. } | AgentClientMessage::OfficeHistory { .. }
        | AgentClientMessage::GetSyncProgress { .. } | AgentClientMessage::UnsyncComputer { .. }
        | AgentClientMessage::ProjectSync { .. } => {
            let _ = inner.tx.send(AgentServerMessage::Error { message: "Project sync requires the local daemon".into() });
        }
        // The socket owns workspace admission and outer request correlation.
        request @ (AgentClientMessage::GetSubagentModels { .. }
        | AgentClientMessage::GetSubagentDefault { .. }
        | AgentClientMessage::SetSubagentDefault { .. }) => {
            let _ = inner.tx.send(super::subagent_picker::failure(
                request, "A workspace-scoped agent envelope is required".into(),
            ));
        }
        // -- Layer 1: direct Claude proxy --------------------------
        AgentClientMessage::SendMessage { text, attachments } => {
            session.send_message(text, attachments);
        }
        AgentClientMessage::Cancel => session.cancel(),
        AgentClientMessage::NewThread => session.new_thread(),
        AgentClientMessage::ReplyPermission { .. } => {
            // Layer-1 permission gating remains unimplemented — the
            // chrome surfaces the request, but Anthropic's API
            // doesn't tunnel a tool-use loop back through the
            // streaming response, so there's no decision to forward.
            // Drop silently rather than half-implement.
        }

        // -- Layer 2: agent-server proxy ---------------------------
        AgentClientMessage::ForkThread { session_id, message_id } => {
            session.spawn_request(async move { handle_fork_thread(inner, session_id, message_id).await });
        }
        AgentClientMessage::CreateThread {
            title,
            directory,
            agent,
            model,
            connection_id,
            thinking,
            external_provider,
        } => {
            session.spawn_request(async move {
                handle_create_thread(
                    inner,
                    title,
                    directory,
                    agent,
                    model,
                    connection_id,
                    thinking,
                    external_provider,
                    true,
                )
                .await;
            });
        }
        AgentClientMessage::SwitchThread { session_id } => {
            let ticket = Arc::new(());
            {
                let mut pending = inner.pending_switches.lock();
                if pending.contains_key(&session_id) { return; }
                pending.insert(session_id.clone(), ticket.clone());
            }
            session.spawn_request(async move {
                tokio::select! {
                    biased;
                    _ = inner.tx.closed() => (),
                    _ = handle_switch_thread(inner.clone(), session_id, Some(ticket)) => (),
                }
            });
        }
        AgentClientMessage::DeleteThread { session_id } => {
            session.spawn_request(async move {
                handle_delete_thread(inner, session_id).await;
            });
        }
        AgentClientMessage::SearchThreads {
            query,
            generation,
            directory,
        } => {
            session.spawn_request(async move {
                handle_search_threads(inner, query, generation, directory).await;
            });
        }
        AgentClientMessage::GetComputeCapabilities { request_id, directory } => {
            session.spawn_request(handle_compute_capabilities(inner, request_id, directory));
        }
        AgentClientMessage::ListSessionProjects {
            catalog_identity,
            generation,
        } => {
            super::events::start_catalog_event_stream(&inner, None);
            session.spawn_request(async move {
                handle_session_projects(inner, catalog_identity, generation).await;
            });
        }
        AgentClientMessage::ListProjectSessions {
            catalog_identity,
            directory,
            cursor,
            generation,
        } => {
            session.spawn_request(async move {
                handle_project_sessions(
                    inner,
                    catalog_identity,
                    directory,
                    cursor,
                    generation,
                )
                .await;
            });
        }
        AgentClientMessage::ListThreads {
            directory,
            limit,
            cursor,
        } => {
            if cursor.is_none() {
                super::events::start_catalog_event_stream(&inner, directory.as_deref().filter(|d| !d.is_empty()));
            }
            session.spawn_request(async move {
                fetch_thread_page(inner, directory, limit, cursor).await;
            });
        }
        AgentClientMessage::GetGoal {
            session_id,
            request_id,
        } => {
            session.spawn_request(async move {
                handle_get_goal(inner, session_id, request_id).await;
            });
        }
        AgentClientMessage::GetHistory {
            session_id,
            cursor,
            limit,
        } => {
            session.spawn_request(async move {
                handle_get_history(inner, session_id, cursor, limit).await;
            });
        }
        AgentClientMessage::ResumeStream { session_id } => {
            super::events::resume_event_stream(&inner, session_id);
        }
        AgentClientMessage::StopStream { session_id } => {
            stop_event_stream(&inner, &session_id);
        }
        AgentClientMessage::SubmitPrompt {
            session_id,
            message_id,
            text,
            author,
            sender,
            attachments,
            mode,
            model,
            connection_id,
            thinking,
            delivery,
        } => {
            session.spawn_request(async move {
                handle_submit_prompt(
                    inner,
                    session_id,
                    message_id,
                    text,
                    author,
                    sender,
                    attachments,
                    mode,
                    model,
                    connection_id,
                    thinking,
                    delivery,
                )
                .await;
            });
        }
        AgentClientMessage::CancelInflight { session_id } => {
            cancel_inflight(&inner, &session_id);
            let inner = inner.clone();
            session.spawn_request(async move {
                let _ = post_no_body(&inner, &format!("/v2/sessions/{session_id}/abort"))
                    .await;
            });
        }
        AgentClientMessage::ClearQueue { session_id } => {
            session.spawn_request(async move {
                handle_clear_queue(inner, session_id).await;
            });
        }
        AgentClientMessage::StopBackgroundTask { session_id, job_id } => {
            session.spawn_request(async move {
                if let Err(err) = http_delete(
                    &inner,
                    &format!("/v2/sessions/{session_id}/jobs/{job_id}"),
                )
                .await
                {
                    emit_error(&inner.tx, err);
                }
            });
        }
        AgentClientMessage::RetryLast { session_id } => {
            session.spawn_request(async move {
                handle_retry_last(inner, session_id).await;
            });
        }
        AgentClientMessage::UndoSession { session_id } => {
            session.spawn_request(async move {
                handle_session_history(inner, session_id, "undo", "undo").await;
            });
        }
        AgentClientMessage::EditSessionHistory { session_id, redo } => {
            session.spawn_request(async move {
                let action = if redo { "redo" } else { "undo" };
                let error = post_no_body(&inner, &format!("/v2/sessions/{session_id}/{action}"))
                    .await.err().map(|err| err.to_string());
                let page = if error.is_none() {
                    match fetch_history(&inner, &session_id, None, Some(200)).await {
                        Ok(page) => Some(page),
                        Err(err) => { emit_error(&inner.tx, err); None }
                    }
                } else { None };
                let (messages, next_cursor) = match page {
                    Some((messages, cursor)) => (Some(messages), cursor),
                    None => (None, None),
                };
                let _ = inner.tx.send(AgentServerMessage::SessionHistoryEdited {
                    session_id, error, messages, next_cursor,
                });
            });
        }
        AgentClientMessage::RedoSession { session_id } => {
            session.spawn_request(async move {
                handle_session_history(inner, session_id, "redo", "redo").await;
            });
        }
        AgentClientMessage::ApproveTool {
            request_id,
            session_id,
            decision,
        } => {
            session.spawn_request(async move {
                handle_permission_reply(inner, session_id, request_id, decision).await;
            });
        }
        AgentClientMessage::DenyTool {
            request_id,
            session_id,
        } => {
            session.spawn_request(async move {
                handle_permission_reply(
                    inner,
                    session_id,
                    request_id,
                    PermissionDecision::No,
                )
                .await;
            });
        }
        AgentClientMessage::ApplyEdit {
            session_id,
            edit_id,
        } => {
            // The agent-server doesn't yet expose a typed "apply
            // proposed edit" endpoint distinct from the tool's own
            // permission gate; bridge the apply decision through the
            // matching permission once it lands. Until then forward
            // it as a "once" approval keyed on the edit id so simple
            // gated edits resolve.
            session.spawn_request(async move {
                handle_permission_reply(
                    inner,
                    session_id,
                    edit_id,
                    PermissionDecision::Yes,
                )
                .await;
            });
        }
        AgentClientMessage::RejectEdit {
            session_id,
            edit_id,
        } => {
            session.spawn_request(async move {
                handle_permission_reply(
                    inner,
                    session_id,
                    edit_id,
                    PermissionDecision::No,
                )
                .await;
            });
        }
        AgentClientMessage::SetProvider {
            session_id,
            provider_id,
        } => {
            session.spawn_request(async move {
                handle_set_provider(inner, session_id, provider_id).await;
            });
        }
        AgentClientMessage::SetModel {
            session_id,
            model,
            connection_id,
            thinking,
        } => {
            session.spawn_request(async move {
                handle_set_model(inner, session_id, model, connection_id, thinking).await;
            });
        }
        AgentClientMessage::SetAgent { session_id, agent } => {
            session.spawn_request(async move {
                handle_set_agent(inner, session_id, agent).await;
            });
        }
        AgentClientMessage::SetThinkingMode {
            session_id,
            thinking,
        } => {
            session.spawn_request(async move {
                handle_set_thinking(inner, session_id, thinking).await;
            });
        }
        AgentClientMessage::ListModelCatalog { request_id, directory } => {
            session.spawn_request(async move {
                handle_model_catalog(inner, Some(request_id), directory).await;
            });
        }
        AgentClientMessage::ListProviders => {
            session.spawn_request(async move {
                handle_list_providers(inner).await;
            });
        }
        AgentClientMessage::GetConfigDefaults { directory } => {
            session.spawn_request(async move {
                handle_get_config_defaults(inner, directory).await;
            });
        }
        AgentClientMessage::PersistConfigChoice {
            directory,
            model,
            thinking,
        } => {
            session.spawn_request(async move {
                handle_persist_config_choice(inner, directory, model, thinking).await;
            });
        }
        AgentClientMessage::SetInputHelpVisible { visible } => {
            session.spawn_request(async move {
                handle_set_input_help_visible(inner, visible).await;
            });
        }
        AgentClientMessage::SetSidebarVisible { visible } => {
            session.spawn_request(async move {
                handle_set_sidebar_visible(inner, visible).await;
            });
        }
        AgentClientMessage::ListAgents { directory } => {
            session.spawn_request(async move {
                handle_list_agents(inner, directory).await;
            });
        }
        AgentClientMessage::ListSkills { directory } => {
            session.spawn_request(async move {
                handle_list_skills(inner, directory).await;
            });
        }
        AgentClientMessage::ShowMcp { directory } => {
            session.spawn_request(async move {
                handle_list_mcp(inner, directory).await;
            });
        }
        AgentClientMessage::McpOauthAuthorize {
            name,
            directory,
            redirect_uri,
        } => {
            session.spawn_request(async move {
                handle_mcp_oauth_authorize(inner, name, directory, redirect_uri).await;
            });
        }
        AgentClientMessage::McpSetEnabled {
            name,
            enabled,
            directory,
        } => {
            session.spawn_request(async move {
                handle_mcp_set_enabled(inner, name, enabled, directory).await;
            });
        }
        AgentClientMessage::McpConnect {
            name,
            directory,
            redirect_uri,
        } => {
            session.spawn_request(async move {
                handle_mcp_simple_action(inner, name, directory, "connect", redirect_uri)
                    .await;
            });
        }
        AgentClientMessage::McpDisconnect { name, directory } => {
            session.spawn_request(async move {
                handle_mcp_simple_action(inner, name, directory, "disconnect", None)
                    .await;
            });
        }
        AgentClientMessage::McpOauthCallback { name, code, state } => {
            session.spawn_request(handle_mcp_callback(inner, name, code, state));
        }
        AgentClientMessage::McpRemoveAuth { name, directory } => {
            session.spawn_request(async move {
                handle_mcp_remove_auth(inner, name, directory).await;
            });
        }
        AgentClientMessage::ShowPermissions { session_id } => {
            session.spawn_request(async move {
                handle_show_permissions(inner, session_id).await;
            });
        }
        AgentClientMessage::ShowQuestions { session_id } => {
            session.spawn_request(async move {
                handle_show_questions(inner, session_id).await;
            });
        }
        AgentClientMessage::StartSubagent {
            session_id,
            agent,
            prompt,
        } => {
            session.spawn_request(async move {
                handle_start_subagent(inner, session_id, agent, prompt).await;
            });
        }
        AgentClientMessage::Compact {
            session_id,
            request_id,
        } => {
            session.spawn_request(async move {
                handle_compact(inner, session_id, request_id).await;
            });
        }
        AgentClientMessage::SlashCommand { session_id, text } => {
            session.spawn_request(async move {
                handle_slash_command(inner, session_id, text).await;
            });
        }
        AgentClientMessage::HandleQueue { session_id, action } => {
            session.spawn_request(async move {
                handle_queue(inner, session_id, action).await;
            });
        }
        AgentClientMessage::HandlePermit {
            session_id,
            reply,
            request_id,
        } => {
            session.spawn_request(async move {
                handle_permit(inner, session_id, reply, request_id).await;
            });
        }
        AgentClientMessage::HandleAnswer { session_id, answer } => {
            session.spawn_request(async move {
                handle_answer(inner, session_id, answer).await;
            });
        }
        AgentClientMessage::HandleReject {
            session_id,
            request_id,
        } => {
            session.spawn_request(async move {
                handle_reject(inner, session_id, request_id).await;
            });
        }
        AgentClientMessage::AnswerQuestion {
            request_id,
            session_id,
            answers,
        } => {
            session.spawn_request(async move {
                handle_answer_question(inner, session_id, request_id, answers).await;
            });
        }
        AgentClientMessage::RejectQuestion {
            request_id,
            session_id,
        } => {
            session.spawn_request(async move {
                handle_reject_question(inner, session_id, request_id).await;
            });
        }
        AgentClientMessage::SetTitle { session_id, title } => {
            session.spawn_request(async move {
                handle_set_title(inner, session_id, title).await;
            });
        }
        AgentClientMessage::SetCabinetEnabled { enabled } => {
            session.spawn_request(handle_cabinet(inner, Some(json!({"enabled": enabled}))));
        }
        AgentClientMessage::SetGovernor { session_id, directory, governor } => {
            session.spawn_request(handle_cabinet(inner, Some(json!({
                "session_id": session_id, "directory": directory, "governor": governor,
            }))));
        }
        AgentClientMessage::SetMinister { session_id, directory, minister } => {
            session.spawn_request(handle_cabinet(inner, Some(json!({
                "session_id": session_id, "directory": directory, "minister": minister,
            }))));
        }
        AgentClientMessage::SetPinned { session_id, pinned } => {
            session.spawn_request(async move {
                handle_set_pinned(inner, session_id, pinned).await;
            });
        }

        // -- Provider connect / auth flow (`/connect` picker) ------
        AgentClientMessage::ConnectListProviders { directory, request_id } => {
            session.spawn_request(async move {
                handle_connect_list_providers(inner, directory, request_id).await;
            });
        }
        AgentClientMessage::ConnectListConnections { provider_id } => {
            session.spawn_request(async move {
                handle_connect_list_connections(inner, provider_id).await;
            });
        }
        AgentClientMessage::ConnectStoreApiKey {
            provider_id,
            key,
            label,
            connection_id,
        } => {
            session.spawn_request(async move {
                handle_connect_store_api_key(
                    inner,
                    provider_id,
                    key,
                    label,
                    connection_id,
                )
                .await;
            });
        }
        AgentClientMessage::ConnectDisconnect {
            provider_id,
            connection_id,
        } => {
            session.spawn_request(async move {
                handle_connect_disconnect(inner, provider_id, connection_id).await;
            });
        }
        AgentClientMessage::ConnectRename {
            provider_id,
            connection_id,
            label,
        } => {
            session.spawn_request(async move {
                handle_connect_rename(inner, provider_id, connection_id, label).await;
            });
        }
        AgentClientMessage::ConnectSetDefault {
            provider_id,
            connection_id,
        } => {
            session.spawn_request(async move {
                handle_connect_set_default(inner, provider_id, connection_id).await;
            });
        }
        AgentClientMessage::ConnectOauthAuthorize {
            provider_id,
            method_index,
            label,
            connection_id,
        } => {
            session.spawn_request(async move {
                handle_connect_oauth_authorize(
                    inner,
                    provider_id,
                    method_index,
                    label,
                    connection_id,
                )
                .await;
            });
        }
        AgentClientMessage::ConnectOauthCallback {
            provider_id,
            method_index,
            code,
            attempt_id,
        } => {
            session.spawn_request(async move {
                handle_connect_oauth_callback(
                    inner,
                    provider_id,
                    method_index,
                    code,
                    attempt_id,
                )
                .await;
            });
        }

        // Workspace peers must never resolve the host's root assistant.
        AgentClientMessage::GetNeoTaskActivity { session_id } => {
            session.spawn_request(handle_neo_task_activity(inner, session_id));
        }
        AgentClientMessage::OpenNeo { request_id } => {
            let _ = inner.tx.send(AgentServerMessage::NeoOpened { request_id, session_id: None });
        }
        AgentClientMessage::ResolveNeo { request_id, .. }
        | AgentClientMessage::NeoHandoff { request_id, .. } => {
            // Only the authenticated mobile chat bridge handles owner resolution.
            let _ = inner.tx.send(AgentServerMessage::NeoResolved {
                request_id, status: "pending".into(), session_id: None,
            });
        }
        AgentClientMessage::Ping => {
            let _ = inner.tx.send(AgentServerMessage::Pong);
        }
        AgentClientMessage::GetChatImage { session_id, source, accept_base64, preview_first } => {
            session.spawn_request(super::chat_image::handle(inner, session_id, source, accept_base64, preview_first));
        }
    }
}
