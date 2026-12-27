fn mcp_identity(value: &str) -> Option<String> {
    let mut result = String::new();
    for (index, ch) in value.trim().chars().enumerate() {
        if index == TOOL_TITLE_TARGET_MAX_CHARS {
            result.push('…');
            break;
        }
        if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            result.push(ch);
        } else if ch.is_whitespace()
            || ch.is_control()
            || matches!(ch, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        {
            result.push('_');
        } else {
            return None;
        }
    }
    (!result.is_empty()).then_some(result)
}

fn mcp_bound_label(label: &str) -> String {
    let mut chars = label.chars();
    let mut bounded: String = chars.by_ref().take(TOOL_TITLE_TARGET_MAX_CHARS).collect();
    if chars.next().is_some() {
        bounded.push('…');
    }
    bounded
}

// Universal identifier humanization; no service/brand or semantic lookup table.
fn mcp_words(identity: &str) -> Vec<String> {
    let chars: Vec<char> = identity.chars().collect();
    let mut spaced = String::new();
    for (i, &ch) in chars.iter().enumerate() {
        if matches!(ch, '_' | '-' | '.') {
            spaced.push(' ');
        } else {
            if i > 0
                && ch.is_uppercase()
                && (chars[i - 1].is_lowercase()
                    || chars[i - 1].is_numeric()
                    || (chars[i - 1].is_uppercase()
                        && chars.get(i + 1).is_some_and(|next| next.is_lowercase())))
            {
                spaced.push(' ');
            }
            spaced.push(ch);
        }
    }
    spaced
        .split_whitespace()
        .map(|word| {
            let lower = word.to_lowercase();
            let mut chars = lower.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

fn mcp_label(client: &str, tool: &str) -> Option<String> {
    let service = mcp_words(client);
    let mut words = mcp_words(tool);
    if service.is_empty() || words.is_empty() {
        return None;
    }
    if words.len() >= service.len()
        && words
            .iter()
            .zip(&service)
            .all(|(word, prefix)| word.to_lowercase() == prefix.to_lowercase())
    {
        words.drain(..service.len());
    }
    Some(mcp_bound_label(
        &service
            .into_iter()
            .chain(words)
            .collect::<Vec<_>>()
            .join(" "),
    ))
}

fn mcp_runtime_identity(runtime: &str) -> Option<(String, String)> {
    let (client, tool) = runtime.strip_prefix("mcp__")?.split_once("__")?;
    Some((mcp_identity(client)?, mcp_identity(tool)?))
}

fn mcp_call_identity(target: &str) -> Option<(String, String)> {
    if target.starts_with("mcp__") {
        return mcp_runtime_identity(target);
    }
    let (client, tool) = target.split_once('.')?;
    Some((mcp_identity(client)?, mcp_identity(tool)?))
}

fn mcp_discovery_title(namespace: Option<&str>) -> String {
    namespace
        .and_then(mcp_identity)
        .map(|namespace| mcp_words(&namespace))
        .filter(|words| !words.is_empty())
        .map(|words| mcp_bound_label(&format!("Find {} Tools", words.join(" "))))
        .unwrap_or_else(|| "Find Tools".to_owned())
}

/// Server keys are routing identity, never the humanized/sanitized title.
fn mcp_server_key(value: &str) -> Option<&str> {
    (!value.is_empty() && value.len() <= 512 && value.trim() == value
        && !value.chars().any(|c| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')))
        .then_some(value)
}

fn mcp_target_server(target: &str) -> Option<&str> {
    let (server, tool) = if let Some(runtime) = target.strip_prefix("mcp__") {
        runtime.split_once("__")?
    } else {
        target.split_once('.')?
    };
    mcp_server_key(tool)?;
    mcp_server_key(server)
}

pub(super) fn mcp_tool_presentation(
    tool: &str, state: &Value, metadata: Option<&Value>,
) -> Option<super::mcp_icon::McpToolPresentation> {
    use super::mcp_icon::McpToolPresentation;
    for mcp in [state.get("metadata").and_then(|m| m.get("mcp")),
        metadata.and_then(|m| m.get("toolResult")).and_then(|m| m.get("mcp"))].into_iter().flatten() {
        let server = mcp["client"].as_str().and_then(mcp_server_key)
            .or_else(|| mcp["runtimeId"].as_str().and_then(mcp_target_server));
        if let Some(server) = server {
            return Some(McpToolPresentation::new(Some(server.into()), &mcp["presentation"]));
        }
    }
    let input = &state["input"];
    if tool == "execute" {
        let server = match input["action"].as_str() {
            Some("call") => input["tool"].as_str().and_then(mcp_target_server),
            Some("search") => input["namespace"].as_str().and_then(mcp_server_key),
            _ => None,
        };
        return Some(McpToolPresentation::new(server.map(str::to_owned), &Value::Null));
    }
    tool.starts_with("mcp__").then(|| McpToolPresentation::new(
        mcp_target_server(tool).map(str::to_owned), &Value::Null))
}

fn mcp_tool_title(
    tool: &str,
    state: &Value,
    part_metadata: Option<&Value>,
) -> Option<String> {
    let error_mcp = part_metadata
        .and_then(|metadata| metadata.get("toolResult"))
        .and_then(|result| result.get("mcp"));
    for mcp in [
        state
            .get("metadata")
            .and_then(|metadata| metadata.get("mcp")),
        error_mcp,
    ]
    .into_iter()
    .flatten()
    {
        let identity = mcp
            .get("client")
            .and_then(Value::as_str)
            .and_then(mcp_identity)
            .zip(
                mcp.get("tool")
                    .and_then(Value::as_str)
                    .and_then(mcp_identity),
            );
        let title = identity
            .and_then(|(client, tool)| mcp_label(&client, &tool))
            .or_else(|| {
                mcp.get("runtimeId")
                    .and_then(Value::as_str)
                    .and_then(mcp_runtime_identity)
                    .and_then(|(client, tool)| mcp_label(&client, &tool))
            });
        if title.is_some() {
            return title;
        }
    }
    let input = state.get("input").unwrap_or(&Value::Null);
    if tool == "execute" {
        return Some(match input.get("action").and_then(Value::as_str) {
            Some("call") => input
                .get("tool")
                .and_then(Value::as_str)
                .and_then(mcp_call_identity)
                .and_then(|(client, tool)| mcp_label(&client, &tool))
                .unwrap_or_else(|| "Execute".to_owned()),
            Some("search") => {
                mcp_discovery_title(input.get("namespace").and_then(Value::as_str))
            }
            _ => "Execute".to_owned(),
        });
    }
    if tool.starts_with("mcp__") {
        return Some(
            mcp_runtime_identity(tool)
                .and_then(|(client, tool)| mcp_label(&client, &tool))
                .unwrap_or_else(|| "Execute".to_owned()),
        );
    }
    None
}

fn tool_title(tool: &str, state: &Value) -> String {
    if let Some(title) = mcp_tool_title(tool, state, None) {
        return title;
    }
    if tool == "task" {
        return task_tool_title(state, None);
    }
    let name = tool_name(tool);
    let input = state.get("input").unwrap_or(&Value::Null);
    let path = input
        .get("path")
        .or_else(|| input.get("filePath"))
        .or_else(|| input.get("file_path"))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty());
    if let Some(path) = path {
        // Read activity is presented as a file-list accordion. Keep the full
        // identity so files with the same basename are not accidentally merged.
        if matches!(tool.to_ascii_lowercase().as_str(), "read" | "read_file" | "readfile" | "view" | "cat") {
            return format!("{name}({path})");
        }
        return format!(
            "{name}({})",
            truncate_line(&short_path(path), TOOL_TITLE_TARGET_MAX_CHARS)
        );
    }

    // A shell command is not a filesystem path. Passing it through
    // `short_path` made every slash a path separator and retained an enormous
    // tail after the final two slashes. Multiline commands could consequently
    // consume the four-row title cap and make the body look vertically cut
    // off. Keep the useful `Bash(command)` label, but normalize
    // it to a bounded single-line preview.
    let inline_target = input
        .get("command")
        .or_else(|| input.get("pattern"))
        .or_else(|| input.get("q"))
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty());
    inline_target
        .map(|target| {
            format!(
                "{name}({})",
                truncate_line(target, TOOL_TITLE_TARGET_MAX_CHARS)
            )
        })
        .unwrap_or(name)
}

fn tool_body(
    tool: &str,
    status: &str,
    state: &Value,
    todos: &[NeoismAgentTodo],
) -> String {
    if status == "completed" {
        if is_todo_tool(tool) {
            if todos.is_empty() {
                return "todos updated".to_string();
            }
            return todos
                .iter()
                .map(|todo| format!("{} {}", todo_marker(&todo.status), todo.content))
                .collect::<Vec<_>>()
                .join("\n");
        }
        let title = state
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let output = state
            .get("output")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !title.is_empty() {
            return title.to_string();
        }
        return summarize_tool_output(tool, output);
    }
    if status == "error" {
        return state
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("tool failed")
            .trim()
            .to_string();
    }
    state
        .get("input")
        .and_then(tool_input_summary)
        .or_else(|| {
            state
                .get("input")
                .and_then(|input| serde_json::to_string(input).ok())
                .map(|input| truncate_line(&input, 160))
        })
        .unwrap_or_default()
}

fn raw_tool_body(
    tool: &str,
    status: &str,
    state: &Value,
    todos: &[NeoismAgentTodo],
) -> String {
    if status == "completed" {
        if is_todo_tool(tool) {
            if todos.is_empty() {
                return "todos updated".to_string();
            }
            return todos
                .iter()
                .map(|todo| format!("{} {}", todo_marker(&todo.status), todo.content))
                .collect::<Vec<_>>()
                .join("\n");
        }
        let title = state
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let output = state
            .get("output")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !title.is_empty() && !output.is_empty() {
            return format!("{title}\n{output}");
        }
        return if !title.is_empty() {
            title.to_string()
        } else {
            output.to_string()
        };
    }
    if status == "error" {
        return state
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("tool failed")
            .trim()
            .to_string();
    }
    state
        .get("input")
        .and_then(|input| serde_json::to_string_pretty(input).ok())
        .unwrap_or_default()
}
