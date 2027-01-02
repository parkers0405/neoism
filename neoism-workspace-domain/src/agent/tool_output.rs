fn summarize_tool_output(tool: &str, output: &str) -> String {
    if output.trim().is_empty() {
        return "completed".to_string();
    }
    let line_count = output.lines().count().max(1);
    let lower = tool.to_ascii_lowercase();
    if lower.contains("read") || lower.contains("grep") || lower.contains("glob") {
        return if line_count == 1 {
            "1 line".to_string()
        } else {
            format!("{line_count} lines")
        };
    }
    let first = output
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(output)
        .trim();
    if line_count > 1 {
        format!("{}  (+{} lines)", truncate_line(first, 120), line_count - 1)
    } else {
        truncate_line(first, 160)
    }
}

fn tool_input_summary(input: &Value) -> Option<String> {
    for key in [
        "command",
        "path",
        "filePath",
        "file_path",
        "pattern",
        "query",
        "q",
    ] {
        if let Some(value) = input.get(key).and_then(Value::as_str) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(truncate_line(value, 160));
            }
        }
    }
    None
}

struct UnwrappedToolOutput {
    content: String,
    lang: Option<String>,
    path: Option<String>,
    line_offset: Option<usize>,
}

fn unwrap_tool_output(raw: &str) -> UnwrappedToolOutput {
    let path = extract_tag(raw, "path").map(str::to_string);
    let mut content = extract_tag(raw, "content")
        .map(str::to_string)
        .unwrap_or_else(|| raw.to_string());
    if path.is_some() && content == raw {
        content = strip_tag(&strip_tag(raw, "path"), "type");
    }
    content = content.trim_matches('\n').to_string();
    let mut first_line = None;
    content = content
        .lines()
        .map(|line| strip_line_prefix(line, &mut first_line))
        .collect::<Vec<_>>()
        .join("\n")
        .trim_matches('\n')
        .to_string();
    let lang = path.as_deref().and_then(lang_from_path);
    UnwrappedToolOutput {
        content,
        lang,
        path,
        line_offset: first_line.map(|line| line.saturating_sub(1)),
    }
}

fn extract_tag<'a>(raw: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = raw.find(&open)? + open.len();
    let end = raw[start..].find(&close)? + start;
    Some(raw[start..end].trim())
}

fn strip_tag(raw: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let Some(start) = raw.find(&open) else {
        return raw.to_string();
    };
    let Some(end) = raw[start + open.len()..].find(&close) else {
        return raw.to_string();
    };
    let end = start + open.len() + end + close.len();
    format!("{}{}", &raw[..start], &raw[end..])
}

fn strip_line_prefix(line: &str, first_line: &mut Option<usize>) -> String {
    let trimmed = line.trim_start();
    let Some(colon) = trimmed.find(':') else {
        return line.to_string();
    };
    let prefix = trimmed[..colon].trim_start_matches("Line").trim();
    if prefix.is_empty() || !prefix.chars().all(|ch| ch.is_ascii_digit()) {
        return line.to_string();
    }
    if first_line.is_none() {
        *first_line = prefix.parse::<usize>().ok();
    }
    trimmed[colon + 1..].trim_start().to_string()
}

fn todos_from_state(state: &Value) -> Vec<NeoismAgentTodo> {
    let todos = state
        .get("metadata")
        .and_then(|metadata| metadata.get("todos"))
        .and_then(Value::as_array)
        .or_else(|| {
            state
                .get("input")
                .and_then(|input| input.get("todos"))
                .and_then(Value::as_array)
        });
    todos
        .map(|todos| {
            todos
                .iter()
                .map(|todo| {
                    let status = todo
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("pending")
                        .replace('-', "_");
                    let status = match status.as_str() {
                        "completed" => "completed",
                        "in_progress" | "active" => "in_progress",
                        _ => "pending",
                    };
                    NeoismAgentTodo {
                        status: status.to_string(),
                        content: todo
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or("(empty)")
                            .trim()
                            .to_string(),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn todo_marker(status: &str) -> &'static str {
    match status {
        "completed" => "x",
        "in_progress" => ">",
        _ => " ",
    }
}

fn is_todo_tool(tool: &str) -> bool {
    matches!(
        tool.to_ascii_lowercase().as_str(),
        "todowrite" | "todo_write" | "todo"
    )
}

fn is_edit_tool(tool: &str) -> bool {
    let normalized = tool
        .chars()
        .filter(|ch| *ch != '_' && *ch != '-')
        .flat_map(char::to_lowercase)
        .collect::<String>();
    matches!(
        normalized.as_str(),
        "applypatch" | "patch" | "edit" | "write" | "multiedit"
    )
}

fn is_unsettled_edit_tool(tool: &str, status: &str) -> bool {
    let normalized = tool
        .chars()
        .filter(|ch| *ch != '_' && *ch != '-')
        .flat_map(char::to_lowercase)
        .collect::<String>();
    matches!(normalized.as_str(), "applypatch" | "patch")
        && matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "pending" | "running" | "streaming"
        )
}

fn edit_tool_detail(tool: &str, state: &Value) -> Option<String> {
    if !is_edit_tool(tool) {
        return None;
    }
    let input = state.get("input").cloned().unwrap_or(Value::Null);
    let metadata = state.get("metadata").cloned().unwrap_or(Value::Null);
    if input.is_null() && metadata.is_null() {
        return None;
    }
    serde_json::to_string(&json!({
        "neoismToolDetail": "edit",
        "tool": tool,
        "input": input,
        "metadata": metadata,
    }))
    .ok()
}

fn tool_name(tool: &str) -> String {
    if tool.is_empty() {
        return "Tool".to_string();
    }
    if is_todo_tool(tool) {
        return "TodoWrite".to_string();
    }
    tool.split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("")
}

fn infer_lang_from_title(title: &str) -> String {
    let lower = title.to_ascii_lowercase();
    if lower.contains("bash")
        || lower.contains("shell")
        || lower.contains("command")
        || lower.contains("grep")
        || lower.contains("glob")
        || lower.contains("find")
    {
        return "shell".to_string();
    }
    if let Some(path) = title
        .split('(')
        .nth(1)
        .and_then(|rest| rest.split(')').next())
    {
        if let Some(lang) = lang_from_path(path) {
            return lang;
        }
    }
    String::new()
}

fn lang_from_path(path: &str) -> Option<String> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    let lang = match ext.as_str() {
        "rs" => "rust",
        "blood" => "blood",
        "ts" => "typescript",
        "tsx" => "tsx",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "go" => "go",
        "lua" => "lua",
        "json" | "jsonc" => "json",
        "toml" => "toml",
        "sql" => "sql",
        "yaml" | "yml" => "yaml",
        "sh" | "bash" => "bash",
        "md" | "markdown" => "markdown",
        _ => return None,
    };
    Some(lang.to_string())
}

fn short_path(path: &str) -> String {
    let parts = path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if parts.len() <= 2 {
        path.to_string()
    } else {
        parts[parts.len() - 2..].join("/")
    }
}

fn truncate_line(value: &str, max_chars: usize) -> String {
    let value = value.replace(['\n', '\r'], " ");
    if value.chars().count() <= max_chars {
        return value;
    }
    let mut out = value.chars().take(max_chars).collect::<String>();
    out.push_str("...");
    out
}