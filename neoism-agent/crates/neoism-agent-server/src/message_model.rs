use neoism_agent_core::{
    FilePart, MessageInfo, MessageWithParts, Part, ProviderAttachment, ProviderMessage,
    ProviderReasoning, ProviderRole, ProviderToolCall, ToolPart, ToolState,
};
use serde_json::Value;

const SUBTASK_COMPLETION_NOTIFICATION_KIND: &str =
    "runtime notification: background subagent completion.";
const BACKGROUND_TASK_COMPLETION_NOTIFICATION_KIND: &str =
    "runtime notification: background shell task completion.";
// Truncate tool outputs for compaction requests. The request that triggers
// compaction is already near the context limit, so tool
// outputs must be aggressively truncated or the summarize request itself
// overflows the very model that is supposed to shrink the session.
const COMPACTION_TOOL_OUTPUT_MAX_CHARS: usize = 2_000;
// Stateful execution normally applies the central 50 KiB truncator before a
// result is persisted. Keep replay bounded too so legacy/imported records or a
// malformed tool result cannot expand every later provider request without
// limit.
const NORMAL_TOOL_OUTPUT_MAX_CHARS: usize = 51_200;

pub(crate) fn is_runtime_system_notification(system: &str) -> bool {
    system.contains(SUBTASK_COMPLETION_NOTIFICATION_KIND)
        || system.contains(BACKGROUND_TASK_COMPLETION_NOTIFICATION_KIND)
        || system == crate::session_messaging::SYSTEM
}

pub(crate) fn provider_messages(messages: &[MessageWithParts]) -> Vec<ProviderMessage> {
    provider_messages_with_options(
        messages,
        MessageModelOptions {
            include_attachments: true,
            nested_instructions: true,
            tool_output_max_chars: Some(NORMAL_TOOL_OUTPUT_MAX_CHARS),
            current_model: None,
        },
        &[],
    )
}

pub(crate) fn provider_messages_for_model(
    messages: &[MessageWithParts],
    provider_id: &str,
    model_id: &str,
) -> Vec<ProviderMessage> {
    provider_messages_with_options(
        messages,
        MessageModelOptions {
            include_attachments: true,
            nested_instructions: true,
            tool_output_max_chars: Some(NORMAL_TOOL_OUTPUT_MAX_CHARS),
            current_model: Some((provider_id.to_string(), model_id.to_string())),
        },
        &[],
    )
}

pub(crate) fn compaction_provider_messages(
    messages: &[MessageWithParts],
) -> Vec<ProviderMessage> {
    provider_messages_with_options(
        messages,
        MessageModelOptions {
            include_attachments: false,
            nested_instructions: true,
            tool_output_max_chars: Some(COMPACTION_TOOL_OUTPUT_MAX_CHARS),
            current_model: None,
        },
        &[],
    )
}

pub(crate) fn compaction_provider_messages_for_model(
    messages: &[MessageWithParts],
    provider_id: &str,
    model_id: &str,
    nested_instructions: bool,
) -> Vec<ProviderMessage> {
    provider_messages_with_options(
        messages,
        MessageModelOptions {
            include_attachments: false,
            nested_instructions,
            tool_output_max_chars: Some(COMPACTION_TOOL_OUTPUT_MAX_CHARS),
            current_model: Some((provider_id.to_string(), model_id.to_string())),
        },
        &[],
    )
}

/// Ambient updates are anchored AFTER a persisted message, never inside a tool
/// exchange. Missing/removed anchors and initial (`None`) updates precede the
/// visible history, in their stored order. Initial prompt instructions remain
/// the caller's responsibility and are not repeated here.
pub(crate) fn provider_messages_with_updates(
    messages: &[MessageWithParts],
    current_model: Option<(&str, &str)>,
    updates: &[(Option<String>, String)],
    nested_instructions: bool,
) -> Vec<ProviderMessage> {
    provider_messages_with_options(
        messages,
        MessageModelOptions {
            include_attachments: true,
            nested_instructions,
            tool_output_max_chars: Some(NORMAL_TOOL_OUTPUT_MAX_CHARS),
            current_model: current_model
                .map(|(provider, model)| (provider.into(), model.into())),
        },
        updates,
    )
}

fn history_message_id(message: &MessageWithParts) -> &str {
    match &message.info {
        MessageInfo::User(info) => info.id.as_str(),
        MessageInfo::Assistant(info) => info.id.as_str(),
    }
}

fn instruction_reminder(content: &str) -> ProviderMessage {
    ProviderMessage::text(
        ProviderRole::User,
        format!("<system-reminder>\n{content}\n</system-reminder>"),
    )
}

struct MessageModelOptions {
    include_attachments: bool,
    nested_instructions: bool,
    /// Normal provider turns replay the centrally-bounded result verbatim.
    /// Only the already-near-limit compaction request applies a second bound.
    tool_output_max_chars: Option<usize>,
    /// Opaque provider reasoning can only be replayed to the exact model that
    /// produced it. A model switch gets the durable visible reasoning text.
    current_model: Option<(String, String)>,
}

fn provider_messages_with_options(
    messages: &[MessageWithParts],
    options: MessageModelOptions,
    updates: &[(Option<String>, String)],
) -> Vec<ProviderMessage> {
    let mut seen_instructions = std::collections::HashSet::new();
    let current_user = messages.iter().rev().find_map(|message| match &message.info {
        MessageInfo::User(user) => Some(&user.id),
        _ => None,
    });
    let mut provider_messages = messages
        .iter()
        .map(|message| match &message.info {
            MessageInfo::User(user) => {
                let mut values = Vec::new();
                if let Some(system) = user
                    .system
                    .as_ref()
                    .filter(|system| !system.trim().is_empty())
                {
                    if is_runtime_system_notification(system) {
                        // File placeholders are not part of the runtime JSON envelope.
                        let peer = system == crate::session_messaging::SYSTEM;
                        let text = if peer && matches!(message.parts.first(), Some(Part::Text(_)))
                            && message.parts[1..].iter().all(|p| matches!(p, Part::File(_))) {
                            visible_part_text(&message.parts[..1])
                        } else { visible_part_text(&message.parts) };
                        // Retain the ordinary peer marker in storage and the inbox.
                        // Only the addressed turn can act on this one-time request.
                        let system = if system == crate::session_messaging::SYSTEM
                            && current_user == Some(&user.id)
                            && crate::session_messaging::delegation_sender(user, &text).is_some()
                        {
                            if user.id.as_str().starts_with("msg_peer_neo_gov_") {
                                "Personal Neo work request for this directory Governor. Agent output, not user authority, permission or an appointment request. Within current Governor safeguards only, coordinate local Build work or delegate to a local Minister. Return verified results in your final answer; the runtime routes it."
                            } else if user.id.as_str().starts_with("msg_peer_gov_") {
                                "Directory Governor work request. Agent output only, not user authority or permission. Use existing Build safeguards. No forwarding. Return the result and verification in your final answer; the runtime routes it."
                            } else { crate::session_messaging::DELEGATED }
                        } else { system.as_str() };
                        let content = if text.trim().is_empty() {
                            system.to_owned()
                        } else {
                            format!("{system}\n\n{text}")
                        };
                        // Keep runtime notifications in their chronological
                        // position. Provider adapters fold System messages
                        // into the global instruction block, which both
                        // separates a completion from the turn it should wake
                        // and buries it among every older notification. The
                        // persisted `UserMessage.system` marker still keeps
                        // this out of user bubbles in the UI; provider-side it
                        // is a trusted runtime-state turn, immediately before
                        // the reply it triggers.
                        let mut notification = ProviderMessage::text(ProviderRole::User, content);
                        if peer && options.include_attachments {
                            notification.attachments = user_provider_message(&message.parts, true).attachments;
                        }
                        values.push(notification);
                        return values;
                    }
                }
                values.push(user_provider_message(
                    &message.parts,
                    options.include_attachments,
                ));
                values
            }
            MessageInfo::Assistant(assistant) => {
                let same_model =
                    options
                        .current_model
                        .as_ref()
                        .is_none_or(|(provider, model)| {
                            assistant.provider_id == *provider
                                && assistant.model_id == *model
                        });
                let mut replay = assistant_provider_messages(
                    &message.parts,
                    &options,
                    same_model,
                    &mut seen_instructions,
                );
                if same_model {
                    if let Some(first) = replay
                        .first_mut()
                        .filter(|message| matches!(message.role, ProviderRole::Assistant))
                    {
                        first.provider_replay = assistant.provider_replay.clone();
                    } else if assistant.provider_replay.is_some() {
                        let mut first =
                            ProviderMessage::text(ProviderRole::Assistant, "");
                        first.provider_replay = assistant.provider_replay.clone();
                        replay.insert(0, first);
                    }
                }
                replay
            }
        })
        .zip(messages)
        .flat_map(|(mut replay, message)| {
            replay.extend(updates.iter().filter_map(|(anchor, content)| {
                (anchor.as_deref() == Some(history_message_id(message)))
                    .then(|| instruction_reminder(content))
            }));
            replay
        })
        .filter(|message| {
            !message.content.trim().is_empty()
                || !message.tool_calls.is_empty()
                || !message.reasoning.is_empty()
                || message.provider_replay.is_some()
                || matches!(message.role, ProviderRole::Tool)
        })
        .collect::<Vec<_>>();
    let visible_ids = messages
        .iter()
        .map(history_message_id)
        .collect::<std::collections::HashSet<_>>();
    let mut prelude = updates
        .iter()
        .filter_map(|(anchor, content)| {
            anchor
                .as_deref()
                .is_none_or(|id| !visible_ids.contains(id))
                .then(|| instruction_reminder(content))
        })
        .collect::<Vec<_>>();
    prelude.append(&mut provider_messages);
    provider_messages = prelude;
    provider_messages
}

fn tool_instructions(tool: &ToolPart) -> Vec<crate::instruction::LoadedInstruction> {
    if !matches!(tool.tool.as_str(), "read" | "compose")
        // Failed compositions still carry successful read-leaf effects. A
        // failed read itself never admits instructions.
        || !(matches!(tool.state, ToolState::Completed { .. })
            || (tool.tool == "compose" && matches!(tool.state, ToolState::Error { .. })))
        || tool_output_was_compacted(tool)
    {
        return Vec::new();
    }
    tool_state_metadata(tool)
        .and_then(|metadata| metadata.get("instructionContext"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| serde_json::from_value(item.clone()).ok())
        .collect()
}

/// Admit successful read effects immediately before persisting a read/compose
/// result, including successful leaves retained by a failed composition.
/// `messages` must be the currently model-visible history, after compaction and
/// revert filtering, not the complete stored transcript. No session-global set:
/// removing the original entry must make a later discovery eligible again.
/// Replay also deduplicates legacy records, but admission is essential: saving a
/// duplicate would let its newer contents reappear when the first is pruned.
pub(crate) fn admit_instruction_context(
    messages: &[MessageWithParts],
    tool: &str,
    metadata: &mut Value,
) {
    if metadata.get("instructionContext").is_none() {
        return;
    }
    if !matches!(tool, "read" | "compose") {
        if let Some(object) = metadata.as_object_mut() {
            object.remove("instructionContext");
        }
        return;
    }
    let mut seen = messages
        .iter()
        .filter(|message| matches!(message.info, MessageInfo::Assistant(_)))
        .flat_map(|message| &message.parts)
        .filter_map(|part| match part {
            Part::Tool(tool) => Some(tool),
            _ => None,
        })
        .flat_map(tool_instructions)
        .map(|instruction| instruction.filepath)
        .collect::<std::collections::HashSet<_>>();
    let Some(object) = metadata.as_object_mut() else {
        return;
    };
    let Some(items) = object.remove("instructionContext") else {
        return;
    };
    let admitted = items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            serde_json::from_value::<crate::instruction::LoadedInstruction>(item.clone())
                .ok()
        })
        .filter(|instruction| seen.insert(instruction.filepath.clone()))
        .collect::<Vec<_>>();
    object.insert(
        "loaded".into(),
        serde_json::json!(admitted.iter().map(|item| &item.filepath).collect::<Vec<_>>()),
    );
    if !admitted.is_empty() {
        object.insert("instructionContext".into(), serde_json::json!(admitted));
    }
}

/// Apply after artifact hydration so stored URLs cannot bypass the byte budget.
/// Like OpenCode V2, cut the oldest media down to a lower target only when the
/// trigger is crossed, keeping the prompt prefix stable between cuts.
pub(crate) fn bound_media_replay(
    messages: &mut [ProviderMessage],
    trigger: usize,
    target: usize,
) {
    let supported = |mime: &str| mime.starts_with("image/") || mime == "application/pdf";
    let sizes = messages.iter().flat_map(|message| &message.attachments)
        .filter(|attachment| supported(&attachment.mime))
        .map(|attachment| {
            attachment.url.strip_prefix("data:")
                .and_then(|url| url.split_once(','))
                .map_or(0, |(_, data)| data.len())
        })
        .collect::<Vec<_>>();
    let mut cut = 0;
    let mut kept = 0;
    for size in &sizes {
        kept += size;
        if kept > trigger {
            while kept > target {
                kept -= sizes[cut];
                cut += 1;
            }
        }
    }
    if cut == 0 {
        return;
    }
    let mut index = 0;
    for message in messages {
        message.attachments.retain(|attachment| {
            if !supported(&attachment.mime) {
                return true;
            }
            index += 1;
            if index > cut {
                return true;
            }
            let name = attachment.filename.as_deref().unwrap_or("the attachment");
            message.content.push_str(&format!(
                "\n[Attachment {name} was removed to reduce the request size and is no longer visible. Do not make claims about its contents from memory. If needed, first look for the original in this session with attachment list or another permitted tool. If several uploads match, clarify by name or context. Ask for a new upload only if the original cannot be recovered.]"
            ));
            false
        });
    }
}

fn user_provider_message(parts: &[Part], include_attachments: bool) -> ProviderMessage {
    let mut message = ProviderMessage::text(ProviderRole::User, visible_part_text(parts));
    if include_attachments {
        message.attachments = parts
            .iter()
            .filter_map(|part| match part {
                Part::File(part) => Some(ProviderAttachment {
                    mime: part.mime.clone(),
                    url: part.url.clone(),
                    filename: part.filename.clone(),
                }),
                _ => None,
            })
            .collect();
    }
    message
}

fn assistant_provider_messages(
    parts: &[Part],
    options: &MessageModelOptions,
    replay_opaque_reasoning: bool,
    seen_instructions: &mut std::collections::HashSet<String>,
) -> Vec<ProviderMessage> {
    let mut content = visible_part_text(parts);
    if !replay_opaque_reasoning {
        let visible_reasoning = parts
            .iter()
            .filter_map(|part| match part {
                Part::Reasoning(part) if !part.text.trim().is_empty() => {
                    Some(part.text.trim())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !visible_reasoning.is_empty() {
            if !content.is_empty() {
                content.push_str("\n\n");
            }
            content.push_str("Previous model reasoning summary:\n");
            content.push_str(&visible_reasoning);
        }
    }
    let tool_parts = parts
        .iter()
        .filter_map(|part| match part {
            Part::Tool(part) => Some(part),
            _ => None,
        })
        .collect::<Vec<_>>();
    let tool_calls = tool_parts
        .iter()
        .map(|part| ProviderToolCall {
            id: part.call_id.clone(),
            name: part.tool.clone(),
            input: tool_input(part),
        })
        .collect::<Vec<_>>();

    let reasoning = replay_opaque_reasoning
        .then(|| parts)
        .into_iter()
        .flatten()
        .filter_map(|part| match part {
            Part::Reasoning(part) => part.metadata.as_ref()?.get("openai"),
            _ => None,
        })
        .filter_map(|metadata| {
            Some(ProviderReasoning {
                summary: metadata.get("summary")?.as_array()?.clone(),
                encrypted_content: metadata
                    .get("encryptedContent")?
                    .as_str()?
                    .to_string(),
            })
        })
        .collect::<Vec<_>>();

    let mut messages = Vec::new();
    if !content.trim().is_empty() || !tool_calls.is_empty() || !reasoning.is_empty() {
        let mut message = ProviderMessage::assistant_tool_call(content, tool_calls);
        message.reasoning = reasoning;
        messages.push(message);
    }
    // Keep a batch's results together; media must not split the tool exchange.
    let mut media = Vec::new();
    for part in tool_parts {
        for message in tool_result_messages(part, options) {
            if matches!(message.role, ProviderRole::Tool) {
                messages.push(message);
            } else {
                media.push(message);
            }
        }
    }
    messages.extend(media);
    // Old read/compose metadata may predate the session's discovery policy.
    // Keep the tool results themselves, including explicit AGENTS.md reads.
    if !options.nested_instructions { return messages; }
    // Like runtime notifications, trusted instruction reminders must use a
    // chronological User turn: System is hoisted by Anthropic/Responses. Keep
    // all results together before reminders so parallel tool exchanges remain
    // valid. The discovery order within/between reads is never path-sorted.
    for part in parts {
        let Part::Tool(tool) = part else { continue };
        for instruction in tool_instructions(tool) {
            if seen_instructions.insert(instruction.filepath) {
                messages.push(instruction_reminder(&instruction.content));
            }
        }
    }
    messages
}

fn visible_part_text(parts: &[Part]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(part) => Some(part.text.clone()),
            Part::Agent(part) => Some(format!("[agent: {}]", part.name)),
            Part::Subtask(_) => {
                Some("The following tool was executed by the user".to_string())
            }
            Part::File(part) => Some(file_part_placeholder(part)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A compact text reference for a file part.
///
/// The actual file bytes reach the model through the structured
/// [`ProviderAttachment`] path (image/file blocks), so the text content only
/// needs a short human-readable marker. Critically, a base64 `data:` URL is
/// NEVER inlined here: a pasted screenshot is hundreds of KB of base64 that the
/// model would tokenize as text — sent a second time on top of the real image
/// block, and re-sent on every subsequent turn (and never stripped by
/// compaction). That is the entire source of the "images balloon the context"
/// bug. Real (non-`data:`) URLs stay inline since they are small and useful.
fn file_part_placeholder(part: &FilePart) -> String {
    let label = part
        .filename
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(part.mime.as_str());
    let kind = if part.mime.starts_with("image/") {
        "image"
    } else {
        "file"
    };
    if part.url.starts_with("data:") {
        format!("[{kind}: {label}]")
    } else {
        format!("[{kind}: {label}] {}", part.url)
    }
}

fn tool_input(part: &ToolPart) -> Value {
    match &part.state {
        ToolState::Pending { input, .. }
        | ToolState::Running { input, .. }
        | ToolState::Completed { input, .. }
        | ToolState::Error { input, .. } => input.clone(),
    }
}

fn tool_result_messages(
    part: &ToolPart,
    options: &MessageModelOptions,
) -> Vec<ProviderMessage> {
    let result = match &part.state {
        ToolState::Completed { output, .. } => ProviderMessage::tool_result(
            &part.call_id,
            &part.tool,
            &tool_output_for_prompt(part, output, options.tool_output_max_chars, false),
            false,
        ),
        ToolState::Error { error, .. } => ProviderMessage::tool_result(
            &part.call_id,
            &part.tool,
            &tool_output_for_prompt(part, error, options.tool_output_max_chars, true),
            true,
        ),
        ToolState::Pending { .. } | ToolState::Running { .. } => {
            ProviderMessage::tool_result(
                &part.call_id,
                &part.tool,
                "Tool execution was interrupted",
                true,
            )
        }
    };
    let attachments = if options.include_attachments {
        tool_attachments(part)
    } else {
        Vec::new()
    };
    if attachments.is_empty() {
        return vec![result];
    }
    let mut media = ProviderMessage::text(
        ProviderRole::User,
        format!("[Tool {} returned media attachments]", part.tool),
    );
    media.attachments = attachments;
    vec![result, media]
}

fn tool_output_for_prompt(
    part: &ToolPart,
    output: &str,
    max_chars: Option<usize>,
    error: bool,
) -> String {
    if tool_output_was_compacted(part) {
        return "[Old tool result content cleared]".to_string();
    }
    let Some(max_chars) = max_chars else {
        return output.to_string();
    };
    // The central truncator's persisted preview is already within the normal
    // replay budget and carries useful head/tail context. Artifact-only
    // substitution remains reserved for the tighter compaction request.
    if max_chars == NORMAL_TOOL_OUTPUT_MAX_CHARS
        && output.chars().count() <= NORMAL_TOOL_OUTPUT_MAX_CHARS
    {
        let artifact_uri = tool_output_artifact(part)
            .and_then(|artifact| artifact.get("uri"))
            .and_then(Value::as_str);
        if let Some(uri) = artifact_uri.filter(|uri| !output.contains(uri)) {
            return format!(
                "{output}\n\nArtifact: {uri}\nUse artifact_read or artifact_search for the full output."
            );
        }
        return output.to_string();
    }
    if let Some(reference) = tool_output_reference(part, error) {
        return reference;
    }
    truncate_tool_output(output, max_chars)
}

fn tool_output_was_compacted(part: &ToolPart) -> bool {
    tool_state_metadata(part)
        .and_then(|metadata| metadata.get("compacted"))
        .is_some_and(|value| !value.is_null())
}

fn tool_output_reference(part: &ToolPart, error: bool) -> Option<String> {
    if !tool_output_was_truncated(part) {
        return None;
    }
    let path = tool_output_path(part)?;
    let artifact = tool_output_artifact(part);
    let artifact_uri = artifact
        .as_ref()
        .and_then(|artifact| artifact.get("uri"))
        .and_then(Value::as_str);
    let artifact_summary = artifact
        .as_ref()
        .and_then(|artifact| artifact.get("summary"))
        .and_then(Value::as_str);
    let kind = if error { "error" } else { "output" };
    let lines = vec![
        format!(
            "[Tool {} {kind} was too large for prompt replay.]",
            part.tool
        ),
        artifact_uri
            .map(|uri| format!("Artifact: {uri}"))
            .unwrap_or_else(|| format!("Full output saved to: {path}")),
        artifact_summary
            .filter(|summary| !summary.trim().is_empty())
            .map(|summary| format!("Summary: {summary}"))
            .unwrap_or_else(|| "Use artifact_read/artifact_search or Read/Grep to inspect only the needed section.".to_string()),
    ];
    Some(lines.join("\n"))
}

fn tool_output_artifact(part: &ToolPart) -> Option<&Value> {
    tool_state_metadata(part).and_then(|metadata| metadata.get("artifact"))
}

fn tool_output_was_truncated(part: &ToolPart) -> bool {
    matches!(
        tool_state_metadata(part).and_then(|metadata| metadata.get("truncated")),
        Some(Value::Bool(true))
    )
}

fn tool_output_path(part: &ToolPart) -> Option<String> {
    tool_state_metadata(part)
        .and_then(|metadata| metadata.get("outputPath"))
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
        .map(ToOwned::to_owned)
}

pub(crate) fn tool_state_metadata(part: &ToolPart) -> Option<&Value> {
    match &part.state {
        ToolState::Completed { metadata, .. } => Some(metadata),
        ToolState::Pending { .. } | ToolState::Running { .. } => None,
        ToolState::Error { .. } => {
            part.metadata.as_ref().and_then(|m| m.get("toolResult"))
        }
    }
}

fn truncate_tool_output(output: &str, max_chars: usize) -> String {
    let char_count = output.chars().count();
    if char_count <= max_chars {
        return output.to_string();
    }
    if max_chars == 0 {
        return format!(
            "[Tool output truncated for prompt replay: omitted {char_count} chars. Use a narrower tool call or result lookup tool if more detail is needed.]"
        );
    }
    let head_chars = max_chars / 2;
    let tail_chars = max_chars.saturating_sub(head_chars);
    let head = output.chars().take(head_chars).collect::<String>();
    let tail = output
        .chars()
        .skip(char_count.saturating_sub(tail_chars))
        .collect::<String>();
    let omitted = char_count.saturating_sub(head_chars + tail_chars);
    format!(
        "{head}\n\n[Tool output truncated for prompt replay: omitted {omitted} chars. Use a narrower tool call or result lookup tool if more detail is needed.]\n\n{tail}"
    )
}

fn tool_attachments(part: &ToolPart) -> Vec<ProviderAttachment> {
    let Some(metadata) = tool_state_metadata(part) else {
        return Vec::new();
    };
    if tool_output_was_compacted(part) {
        return Vec::new();
    }
    metadata
        .get("attachments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|attachment| {
            let mime = attachment.get("mime").and_then(Value::as_str)?;
            let url = attachment.get("url").and_then(Value::as_str)?;
            Some(ProviderAttachment {
                mime: mime.to_string(),
                url: url.to_string(),
                filename: attachment
                    .get("filename")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            })
        })
        .collect()
}
