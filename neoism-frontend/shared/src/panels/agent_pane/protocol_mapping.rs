//! Mapping between the shared agent-pane outbound queue and the daemon
//! WebSocket protocol.
//!
//! The pane records host-agnostic [`OutboundAgentCommand`] values. Web and
//! desktop remotes should not each invent their own translation table; this
//! module is the shared contract for the daemon-backed agent runtime.

use base64::Engine;
use neoism_protocol::agent::{AgentClientMessage, Attachment, PermissionDecision};
use serde_json::Value;

use crate::panels::agent_pane::outbound::OutboundAgentCommand;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentProtocolMappingContext {
    pub active_session_id: Option<String>,
    pub default_directory: Option<String>,
    pub default_agent: Option<String>,
    pub default_model: Option<String>,
    pub default_connection_id: Option<String>,
    pub default_thinking: Option<String>,
    pub local_author: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AgentProtocolMapping {
    Messages(Vec<AgentClientMessage>),
    PendingPrompt(PendingAgentProtocolPrompt),
    EnsureSession,
    OpenUrl(String),
    Unsupported(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAgentProtocolPrompt {
    pub message_id: String,
    pub text: String,
    pub author: Option<String>,
    pub sender: Option<neoism_protocol::agent::SenderProfile>,
    /// Attachments extracted from the prompt's `file` parts. Carried so
    /// the no-session path (prompt queued until `ThreadCreated`) ships
    /// the same attachments a live-session `SubmitPrompt` would.
    pub attachments: Vec<Attachment>,
    pub mode: Option<String>,
    pub model: Option<String>,
    pub connection_id: Option<String>,
    pub thinking: Option<String>,
    pub delivery: neoism_protocol::agent::PromptDelivery,
}

pub fn map_outbound_command(
    command: OutboundAgentCommand,
    context: &AgentProtocolMappingContext,
) -> AgentProtocolMapping {
    map_outbound_command_with_sender(command, context, None)
}

pub fn map_outbound_command_with_sender(
    command: OutboundAgentCommand,
    context: &AgentProtocolMappingContext,
    sender: Option<neoism_protocol::agent::SenderProfile>,
) -> AgentProtocolMapping {
    use AgentClientMessage as Msg;
    use AgentProtocolMapping as Mapping;
    use OutboundAgentCommand as Cmd;

    match command {
        Cmd::EnsureSession => Mapping::EnsureSession,
        Cmd::SendPrompt {
            message_id,
            text,
            parts,
            system: _,
            agent,
            model,
            thinking,
            delivery,
            transcript_echo: _,
        } => {
            let attachments = parts.into_iter().filter_map(part_attachment).collect();
            let mode = agent.or_else(|| context.default_agent.clone());
            let model = non_empty(model).or_else(|| context.default_model.clone());
            let thinking = thinking.or_else(|| context.default_thinking.clone());
            match context.active_session_id.clone() {
                Some(session_id) => Mapping::Messages(vec![Msg::SubmitPrompt {
                    session_id,
                    message_id,
                    text,
                    author: context.local_author.clone(),
                    sender: sender.filter(|profile| profile.valid()),
                    attachments,
                    mode,
                    model,
                    connection_id: context.default_connection_id.clone(),
                    thinking,
                    delivery,
                }]),
                None => Mapping::PendingPrompt(PendingAgentProtocolPrompt {
                    message_id,
                    text,
                    author: context.local_author.clone(),
                    sender: sender.filter(|profile| profile.valid()),
                    attachments,
                    mode,
                    model,
                    connection_id: context.default_connection_id.clone(),
                    thinking,
                    delivery,
                }),
            }
        }
        Cmd::SwitchSession { session_id } => Mapping::Messages(vec![
            Msg::SwitchThread {
                session_id: session_id.clone(),
            },
            Msg::GetHistory {
                session_id: session_id.clone(),
                cursor: None,
                limit: Some(200),
            },
            Msg::ResumeStream { session_id },
        ]),
        Cmd::AbortSession => context
            .active_session_id
            .clone()
            .map(|session_id| vec![Msg::CancelInflight { session_id }])
            .map(Mapping::Messages)
            .unwrap_or_else(|| Mapping::Messages(vec![Msg::Cancel])),
        Cmd::StopBackgroundTask { session_id, job_id } => {
            Mapping::Messages(vec![Msg::StopBackgroundTask { session_id, job_id }])
        }
        Cmd::CompactSessionRequest {
            session_id,
            request_id,
        } => Mapping::Messages(vec![Msg::Compact {
            session_id,
            request_id: Some(request_id),
        }]),
        Cmd::CompactSession => context
            .active_session_id
            .clone()
            .map(|session_id| vec![Msg::Compact {
                session_id,
                request_id: None,
            }])
            .map(Mapping::Messages)
            .unwrap_or(Mapping::Unsupported("compact requires an active session")),
        Cmd::UndoSession => context
            .active_session_id
            .clone()
            .map(|session_id| vec![Msg::UndoSession { session_id }])
            .map(Mapping::Messages)
            .unwrap_or(Mapping::Unsupported("undo requires an active session")),
        Cmd::RedoSession => context
            .active_session_id
            .clone()
            .map(|session_id| vec![Msg::RedoSession { session_id }])
            .map(Mapping::Messages)
            .unwrap_or(Mapping::Unsupported("redo requires an active session")),
        Cmd::ApplyConfigDefaults => Mapping::Messages(vec![Msg::GetConfigDefaults {
            directory: context.default_directory.clone(),
        }]),
        Cmd::PersistConfigChoice { model, thinking } => {
            Mapping::Messages(vec![Msg::PersistConfigChoice {
                directory: context.default_directory.clone(),
                model,
                thinking,
            }])
        }
        Cmd::SetInputHelpVisible { visible } => {
            Mapping::Messages(vec![Msg::SetInputHelpVisible { visible }])
        }
        Cmd::SetSidebarVisible { visible } => {
            Mapping::Messages(vec![Msg::SetSidebarVisible { visible }])
        }
        Cmd::RefreshModelCatalog { request_id, directory } => Mapping::Messages(vec![Msg::ListModelCatalog { request_id: request_id.clone(), directory: directory.clone() }]),
        Cmd::RefreshModelContextLimit | Cmd::RefreshModels => {
            Mapping::Messages(vec![Msg::ListProviders])
        }
        Cmd::RefreshSessions { directory, cursor } => {
            Mapping::Messages(vec![Msg::ListThreads {
                directory,
                limit: Some(50),
                cursor,
            }])
        }
        Cmd::LoadOlderTimeline {
            session_id,
            before,
            limit,
        } => Mapping::Messages(vec![Msg::GetHistory {
            session_id,
            cursor: before,
            limit: Some(limit.min(u32::MAX as usize) as u32),
        }]),
        Cmd::RefreshAgents { directory } => Mapping::Messages(vec![Msg::ListAgents {
            directory: directory.or_else(|| context.default_directory.clone()),
        }]),
        Cmd::RefreshSkills { directory } | Cmd::ShowSkills { directory } => {
            Mapping::Messages(vec![Msg::ListSkills {
                directory: directory.or_else(|| context.default_directory.clone()),
            }])
        }
        Cmd::ReplyPermission { id, reply } => context
            .active_session_id
            .clone()
            .map(|session_id| permission_reply_messages(session_id, id, reply))
            .map(Mapping::Messages)
            .unwrap_or(Mapping::Unsupported(
                "permission reply requires an active session",
            )),
        // Structured questions (the `question` tool). Desktop answers
        // over HTTP (`POST /question/{id}/reply` / `/reject`); the
        // daemon proxies the same semantics behind these envelopes.
        Cmd::ReplyQuestion { id, answers } => match context.active_session_id.clone() {
            Some(session_id) => Mapping::Messages(vec![Msg::AnswerQuestion {
                request_id: id,
                session_id,
                answers,
            }]),
            None => Mapping::Unsupported("question reply requires an active session"),
        },
        Cmd::RejectQuestion { id } => match context.active_session_id.clone() {
            Some(session_id) => Mapping::Messages(vec![Msg::RejectQuestion {
                request_id: id,
                session_id,
            }]),
            None => Mapping::Unsupported("question reject requires an active session"),
        },
        Cmd::ApplyAgent { session_id, agent } => {
            Mapping::Messages(vec![Msg::SetAgent { session_id, agent }])
        }
        Cmd::ApplyModel { session_id, model } => {
            let connection_id = model
                .get("connectionId")
                .and_then(Value::as_str)
                .map(str::to_string);
            let thinking = model
                .get("variant")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            let model = model_value_to_wire_model(&model);
            Mapping::Messages(vec![Msg::SetModel {
                session_id,
                model,
                connection_id,
                thinking,
            }])
        }
        Cmd::ApplyThinking {
            session_id,
            model,
            thinking,
        } => Mapping::Messages(vec![Msg::SetModel {
            session_id,
            model,
            connection_id: context.default_connection_id.clone(),
            thinking,
        }]),
        Cmd::SlashCommand { name, args } => context
            .active_session_id
            .clone()
            .map(|session_id| {
                let text = if args.trim().is_empty() {
                    format!("/{name}")
                } else {
                    format!("/{name} {}", args.trim())
                };
                vec![Msg::SlashCommand { session_id, text }]
            })
            .map(Mapping::Messages)
            .unwrap_or(Mapping::Unsupported(
                "slash command requires an active session",
            )),
        Cmd::RefreshMcp { directory } => Mapping::Messages(vec![Msg::ShowMcp {
            directory: directory.or_else(|| context.default_directory.clone()),
        }]),
        Cmd::McpOauthAuthorize { name, directory } => {
            Mapping::Messages(vec![Msg::McpOauthAuthorize {
                name,
                directory: directory.or_else(|| context.default_directory.clone()),
                redirect_uri: None,
            }])
        }
        Cmd::McpSetEnabled {
            name,
            enabled,
            directory,
        } => Mapping::Messages(vec![Msg::McpSetEnabled {
            name,
            enabled,
            directory: directory.or_else(|| context.default_directory.clone()),
        }]),
        Cmd::McpConnect { name, directory } => Mapping::Messages(vec![Msg::McpConnect {
            name,
            directory: directory.or_else(|| context.default_directory.clone()),
            redirect_uri: None,
        }]),
        Cmd::McpDisconnect { name, directory } => {
            Mapping::Messages(vec![Msg::McpDisconnect {
                name,
                directory: directory.or_else(|| context.default_directory.clone()),
            }])
        }
        Cmd::McpRemoveAuth { name, directory } => {
            Mapping::Messages(vec![Msg::McpRemoveAuth {
                name,
                directory: directory.or_else(|| context.default_directory.clone()),
            }])
        }
        Cmd::ShowPermissions { session_id } => {
            Mapping::Messages(vec![Msg::ShowPermissions { session_id }])
        }
        Cmd::ShowQuestions { session_id } => {
            Mapping::Messages(vec![Msg::ShowQuestions { session_id }])
        }
        Cmd::HandleQueue { session_id, action } => {
            Mapping::Messages(vec![Msg::HandleQueue { session_id, action }])
        }
        Cmd::HandlePermit {
            session_id,
            reply,
            id,
        } => Mapping::Messages(vec![Msg::HandlePermit {
            session_id,
            reply,
            request_id: id,
        }]),
        Cmd::HandleAnswer { session_id, answer } => {
            Mapping::Messages(vec![Msg::HandleAnswer { session_id, answer }])
        }
        Cmd::HandleReject { session_id, id } => {
            Mapping::Messages(vec![Msg::HandleReject {
                session_id,
                request_id: id,
            }])
        }
        Cmd::SetTitle { session_id, title } => {
            Mapping::Messages(vec![Msg::SetTitle { session_id, title }])
        }
        Cmd::DeleteSession { session_id } => {
            Mapping::Messages(vec![Msg::DeleteThread { session_id }])
        }
        Cmd::SetSessionPinned { session_id, pinned } => {
            Mapping::Messages(vec![Msg::SetPinned { session_id, pinned }])
        }
        // The `/connect` provider-auth flow maps onto the daemon's
        // provider-auth WebSocket variants, which the daemon proxies to the
        // agent-server's HTTP surface (`GET /provider`, `GET /provider/auth`,
        // `PUT`/`DELETE /auth/:id`, `POST /provider/:id/oauth/…`). Replies
        // flow back through the pane's `apply_connect_catalog` /
        // `apply_connect_oauth_url` / `note_connect_finished` /
        // `note_connect_failed` setters.
        Cmd::OpenUrl { url } => Mapping::OpenUrl(url),
        Cmd::RefreshConnectProviders { directory, request_id } => {
            Mapping::Messages(vec![Msg::ConnectListProviders {
                directory: directory.or_else(|| context.default_directory.clone()),
                request_id,
            }])
        }
        Cmd::RefreshProviderConnections { provider_id } => {
            Mapping::Messages(vec![Msg::ConnectListConnections { provider_id }])
        }
        Cmd::ConnectStoreApiKey {
            provider_id,
            key,
            label,
            connection_id,
        } => Mapping::Messages(vec![Msg::ConnectStoreApiKey {
            provider_id,
            key,
            label,
            connection_id,
        }]),
        Cmd::ConnectDisconnect {
            provider_id,
            connection_id,
        } => Mapping::Messages(vec![Msg::ConnectDisconnect {
            provider_id,
            connection_id,
        }]),
        Cmd::ConnectRename {
            provider_id,
            connection_id,
            label,
        } => Mapping::Messages(vec![Msg::ConnectRename {
            provider_id,
            connection_id,
            label,
        }]),
        Cmd::ConnectSetDefault {
            provider_id,
            connection_id,
        } => Mapping::Messages(vec![Msg::ConnectSetDefault {
            provider_id,
            connection_id,
        }]),
        Cmd::ConnectOauthAuthorize {
            provider_id,
            method_index,
            label,
            connection_id,
        } => Mapping::Messages(vec![Msg::ConnectOauthAuthorize {
            provider_id,
            method_index,
            label,
            connection_id,
        }]),
        Cmd::ConnectOauthCallback {
            provider_id,
            method_index,
            code,
            attempt_id,
        } => Mapping::Messages(vec![Msg::ConnectOauthCallback {
            provider_id,
            method_index,
            code,
            attempt_id,
        }]),
    }
}

fn part_attachment(part: Value) -> Option<Attachment> {
    if part.get("type").and_then(Value::as_str) != Some("file") {
        return None;
    }
    let mime = part.get("mime").and_then(Value::as_str)?.to_string();
    let url = part.get("url").and_then(Value::as_str)?;
    let (_, encoded) = url.strip_prefix("data:")?.split_once(',')?;
    Some(Attachment {
        kind: mime,
        path: part
            .get("filename")
            .and_then(Value::as_str)
            .map(str::to_string),
        bytes: base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()?,
    })
}

pub fn followup_after_thread_created(session_id: String) -> Vec<AgentClientMessage> {
    vec![
        AgentClientMessage::GetHistory {
            session_id: session_id.clone(),
            cursor: None,
            limit: Some(200),
        },
        AgentClientMessage::ResumeStream { session_id },
    ]
}

fn permission_reply_messages(
    session_id: String,
    id: String,
    reply: String,
) -> Vec<AgentClientMessage> {
    match reply.as_str() {
        "reject" | "no" | "deny" => vec![AgentClientMessage::DenyTool {
            request_id: id,
            session_id,
        }],
        "always" => vec![AgentClientMessage::ApproveTool {
            request_id: id,
            session_id,
            decision: PermissionDecision::Always,
        }],
        _ => vec![AgentClientMessage::ApproveTool {
            request_id: id,
            session_id,
            decision: PermissionDecision::Yes,
        }],
    }
}

fn model_value_to_wire_model(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            let provider = value.get("providerId")?.as_str()?;
            let model = value.get("modelId")?.as_str()?;
            Some(format!("{provider}/{model}"))
        })
        .unwrap_or_default()
}

fn non_empty(value: String) -> Option<String> {
    (!value.trim().is_empty()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_sessions_preserves_explicit_catalog_scope_and_pagination() {
        let context = AgentProtocolMappingContext {
            default_directory: Some("/active-project".to_string()),
            ..AgentProtocolMappingContext::default()
        };
        for directory in [None, Some("/other-project".to_string())] {
            for cursor in [None, Some("next-page".to_string())] {
                let AgentProtocolMapping::Messages(messages) = map_outbound_command(
                    OutboundAgentCommand::RefreshSessions {
                        directory: directory.clone(),
                        cursor: cursor.clone(),
                    },
                    &context,
                ) else {
                    panic!("expected messages");
                };
                assert!(matches!(messages.as_slice(),
                    [AgentClientMessage::ListThreads {
                        directory: mapped_directory, limit: Some(50), cursor: mapped_cursor,
                    }] if mapped_directory == &directory && mapped_cursor == &cursor
                ));
            }
        }
        // Execution-scoped commands retain their default-directory fallback.
        let AgentProtocolMapping::Messages(messages) = map_outbound_command(
            OutboundAgentCommand::RefreshSkills { directory: None },
            &context,
        ) else {
            panic!("expected messages");
        };
        assert!(matches!(messages.as_slice(),
            [AgentClientMessage::ListSkills { directory: Some(directory) }]
                if directory == "/active-project"
        ));
    }

    #[test]
    fn compact_request_keeps_origin_and_identity_after_switch() {
        let mapped = map_outbound_command(
            OutboundAgentCommand::CompactSessionRequest {
                session_id: "origin".into(),
                request_id: "request".into(),
            },
            &AgentProtocolMappingContext {
                active_session_id: Some("other".into()),
                ..AgentProtocolMappingContext::default()
            },
        );
        let AgentProtocolMapping::Messages(messages) = mapped else {
            panic!("expected messages");
        };
        assert!(matches!(messages.as_slice(),
            [AgentClientMessage::Compact { session_id, request_id: Some(request_id) }]
            if session_id == "origin" && request_id == "request"
        ));
    }

    #[test]
    fn switch_session_requests_session_history_and_stream() {
        let mapped = map_outbound_command(
            OutboundAgentCommand::SwitchSession {
                session_id: "s1".to_string(),
            },
            &AgentProtocolMappingContext::default(),
        );
        let AgentProtocolMapping::Messages(messages) = mapped else {
            panic!("expected messages");
        };
        assert!(matches!(
            messages[0],
            AgentClientMessage::SwitchThread { .. }
        ));
        assert!(matches!(messages[1], AgentClientMessage::GetHistory { .. }));
        assert!(matches!(
            messages[2],
            AgentClientMessage::ResumeStream { .. }
        ));
    }

    #[test]
    fn send_prompt_without_session_becomes_pending_prompt() {
        let context = AgentProtocolMappingContext {
            local_author: Some("Parker".to_string()),
            ..AgentProtocolMappingContext::default()
        };
        let mapped = map_outbound_command(
            OutboundAgentCommand::SendPrompt {
                message_id: crate::panels::agent_pane::outbound::next_prompt_message_id(),
                text: "hello".to_string(),
                parts: Vec::new(),
                system: None,
                agent: None,
                model: String::new(),
                thinking: None,
                delivery: neoism_protocol::agent::PromptDelivery::Steer,
                transcript_echo: true,
            },
            &context,
        );
        let AgentProtocolMapping::PendingPrompt(prompt) = mapped else {
            panic!("expected pending prompt");
        };
        assert_eq!(prompt.author.as_deref(), Some("Parker"));
    }

    #[test]
    fn send_prompt_with_session_carries_local_author() {
        let context = AgentProtocolMappingContext {
            active_session_id: Some("s1".to_string()),
            local_author: Some("Remote peer".to_string()),
            ..AgentProtocolMappingContext::default()
        };
        let mapped = map_outbound_command(
            OutboundAgentCommand::SendPrompt {
                message_id: crate::panels::agent_pane::outbound::next_prompt_message_id(),
                text: "hello".to_string(),
                parts: Vec::new(),
                system: None,
                agent: None,
                model: String::new(),
                thinking: None,
                delivery: neoism_protocol::agent::PromptDelivery::Steer,
                transcript_echo: true,
            },
            &context,
        );
        let AgentProtocolMapping::Messages(messages) = mapped else {
            panic!("expected protocol message");
        };
        assert!(matches!(
            &messages[0],
            AgentClientMessage::SubmitPrompt { author, .. }
                if author.as_deref() == Some("Remote peer")
        ));
    }

    #[test]
    fn pending_prompt_carries_file_part_attachments() {
        // No-session prompts must keep their attachments: the wasm
        // bridge queues the PendingPrompt until `ThreadCreated`, and a
        // pasted image dropped here would silently vanish.
        let parts = vec![
            serde_json::json!({ "type": "text", "text": "look [image1]" }),
            serde_json::json!({
                "type": "file",
                "url": "data:image/png;base64,aGk=",
                "filename": "shot.png",
                "mime": "image/png",
            }),
        ];
        let mapped = map_outbound_command(
            OutboundAgentCommand::SendPrompt {
                message_id: crate::panels::agent_pane::outbound::next_prompt_message_id(),
                text: "look [image1]".to_string(),
                parts,
                system: None,
                agent: None,
                model: String::new(),
                thinking: None,
                delivery: neoism_protocol::agent::PromptDelivery::Steer,
                transcript_echo: true,
            },
            &AgentProtocolMappingContext::default(),
        );
        let AgentProtocolMapping::PendingPrompt(prompt) = mapped else {
            panic!("expected pending prompt");
        };
        assert_eq!(prompt.attachments.len(), 1);
        assert_eq!(prompt.attachments[0].kind, "image/png");
        assert_eq!(prompt.attachments[0].path.as_deref(), Some("shot.png"));
        assert_eq!(prompt.attachments[0].bytes, b"hi".to_vec());
    }

    #[test]
    fn undo_redo_map_to_session_protocol_messages() {
        let context = AgentProtocolMappingContext {
            active_session_id: Some("s1".to_string()),
            ..AgentProtocolMappingContext::default()
        };

        let undo = map_outbound_command(OutboundAgentCommand::UndoSession, &context);
        let AgentProtocolMapping::Messages(messages) = undo else {
            panic!("expected undo message");
        };
        assert!(matches!(
            &messages[0],
            AgentClientMessage::UndoSession { session_id } if session_id == "s1"
        ));

        let redo = map_outbound_command(OutboundAgentCommand::RedoSession, &context);
        let AgentProtocolMapping::Messages(messages) = redo else {
            panic!("expected redo message");
        };
        assert!(matches!(
            &messages[0],
            AgentClientMessage::RedoSession { session_id } if session_id == "s1"
        ));
    }

    #[test]
    fn undo_redo_require_active_session() {
        assert!(matches!(
            map_outbound_command(
                OutboundAgentCommand::UndoSession,
                &AgentProtocolMappingContext::default()
            ),
            AgentProtocolMapping::Unsupported(_)
        ));
        assert!(matches!(
            map_outbound_command(
                OutboundAgentCommand::RedoSession,
                &AgentProtocolMappingContext::default()
            ),
            AgentProtocolMapping::Unsupported(_)
        ));
    }

    #[test]
    fn question_reply_and_reject_map_to_question_envelopes() {
        let context = AgentProtocolMappingContext {
            active_session_id: Some("s1".to_string()),
            ..AgentProtocolMappingContext::default()
        };

        let reply = map_outbound_command(
            OutboundAgentCommand::ReplyQuestion {
                id: "que_1".to_string(),
                answers: vec![vec!["Yes".to_string()], vec!["prod".to_string()]],
            },
            &context,
        );
        assert_eq!(
            reply,
            AgentProtocolMapping::Messages(vec![AgentClientMessage::AnswerQuestion {
                request_id: "que_1".to_string(),
                session_id: "s1".to_string(),
                answers: vec![vec!["Yes".to_string()], vec!["prod".to_string()]],
            }])
        );

        let reject = map_outbound_command(
            OutboundAgentCommand::RejectQuestion {
                id: "que_1".to_string(),
            },
            &context,
        );
        assert_eq!(
            reject,
            AgentProtocolMapping::Messages(vec![AgentClientMessage::RejectQuestion {
                request_id: "que_1".to_string(),
                session_id: "s1".to_string(),
            }])
        );
    }

    #[test]
    fn question_reply_requires_active_session() {
        assert!(matches!(
            map_outbound_command(
                OutboundAgentCommand::ReplyQuestion {
                    id: "que_1".to_string(),
                    answers: vec![vec!["Yes".to_string()]],
                },
                &AgentProtocolMappingContext::default()
            ),
            AgentProtocolMapping::Unsupported(_)
        ));
        assert!(matches!(
            map_outbound_command(
                OutboundAgentCommand::RejectQuestion {
                    id: "que_1".to_string(),
                },
                &AgentProtocolMappingContext::default()
            ),
            AgentProtocolMapping::Unsupported(_)
        ));
    }

    #[test]
    fn session_verbs_map_to_daemon_protocol() {
        let context = AgentProtocolMappingContext::default();

        assert_eq!(
            map_outbound_command(
                OutboundAgentCommand::SetTitle {
                    session_id: "s1".to_string(),
                    title: "Renamed".to_string(),
                },
                &context,
            ),
            AgentProtocolMapping::Messages(vec![AgentClientMessage::SetTitle {
                session_id: "s1".to_string(),
                title: "Renamed".to_string(),
            }])
        );
        assert_eq!(
            map_outbound_command(
                OutboundAgentCommand::DeleteSession {
                    session_id: "s1".to_string(),
                },
                &context,
            ),
            AgentProtocolMapping::Messages(vec![AgentClientMessage::DeleteThread {
                session_id: "s1".to_string(),
            }])
        );
        assert_eq!(
            map_outbound_command(
                OutboundAgentCommand::SetSessionPinned {
                    session_id: "s1".to_string(),
                    pinned: true,
                },
                &context,
            ),
            AgentProtocolMapping::Messages(vec![AgentClientMessage::SetPinned {
                session_id: "s1".to_string(),
                pinned: true,
            }])
        );
    }

    #[test]
    fn input_help_preference_maps_to_daemon_protocol() {
        let mapped = map_outbound_command(
            OutboundAgentCommand::SetInputHelpVisible { visible: false },
            &AgentProtocolMappingContext::default(),
        );
        assert_eq!(
            mapped,
            AgentProtocolMapping::Messages(vec![
                AgentClientMessage::SetInputHelpVisible { visible: false }
            ])
        );
    }

    #[test]
    fn first_run_config_choice_maps_to_insert_only_daemon_message() {
        let mapped = map_outbound_command(
            OutboundAgentCommand::PersistConfigChoice {
                model: Some("opencode/free".to_string()),
                thinking: None,
            },
            &AgentProtocolMappingContext::default(),
        );
        assert_eq!(
            mapped,
            AgentProtocolMapping::Messages(vec![
                AgentClientMessage::PersistConfigChoice {
                    directory: None,
                    model: Some("opencode/free".to_string()),
                    thinking: None,
                }
            ])
        );
    }
}
