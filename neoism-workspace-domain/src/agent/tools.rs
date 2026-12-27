fn tool_block(part: &Value) -> NeoismAgentMessage {
    let tool = part.get("tool").and_then(Value::as_str).unwrap_or("tool");
    let state = part.get("state").unwrap_or(&Value::Null);
    let shell = state.get("metadata").filter(|metadata| metadata.get("directShell").and_then(Value::as_bool) == Some(true))
        .or_else(|| part.get("metadata").filter(|metadata| metadata.get("directShell").and_then(Value::as_bool) == Some(true)));
    if let Some(shell) = shell.filter(|_| tool == "bash") {
        let status = state.get("status").and_then(Value::as_str).unwrap_or("pending");
        let command = shell.get("command").and_then(Value::as_str)
            .or_else(|| state.pointer("/input/command").and_then(Value::as_str)).unwrap_or("");
        let output = state.get("output").and_then(Value::as_str)
            .or_else(|| shell.get("output").and_then(Value::as_str)).unwrap_or("");
        let mut detail = output.to_owned();
        if let Some(error) = state.get("error").and_then(Value::as_str).filter(|error| !error.is_empty() && *error != output) {
            if !detail.is_empty() { detail.push('\n'); }
            detail.push_str(error);
        }
        let cwd = shell.get("cwd").and_then(Value::as_str).unwrap_or("");
        let exit = shell.get("exitCode").and_then(Value::as_i64);
        let label = exit.map(|code| format!("{cwd}  |  exit {code}"))
            .unwrap_or_else(|| format!("{cwd}  |  {status}"));
        let mut message = agent_message_tool(command, label, if exit.is_some_and(|code| code != 0) { "error" } else { status },
            "user_shell", NeoismAgentOutputKind::Text, "", Vec::new());
        message.detail = output_text::normalize_notebook_carriage_returns(
            &output_text::strip_ansi_escapes(&detail));
        return message;
    }
    let status = state
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("pending");
    let display_status = task_runtime_status(tool, state).unwrap_or(status);
    if status == "pending" {
        let mut message = ordinary_tool_block(tool, state, part.get("metadata"));
        // Retain pending input verbatim for raw deltas and reconnect baselines.
        // Running/completed snapshots replace this with the semantic tool detail.
        message.detail = state.get("raw").and_then(Value::as_str).unwrap_or_default().to_owned();
        return message;
    }
    if tool == "compose" {
        // Do not serialize generic input/output first: composition values can be
        // enormous, and the bounded projection is the only visible detail.
        let (title, preview, detail) = composition::presentation(part);
        let mut message = agent_message_tool(
            title,
            preview,
            display_status,
            tool,
            NeoismAgentOutputKind::Text,
            "javascript",
            Vec::new(),
        );
        message.detail = detail;
        message.tool_batch_id = part
            .get("metadata")
            .and_then(|metadata| metadata.get("toolBatchID"))
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned);
        message.composition_children = composition::children(part);
        return message;
    }
    ordinary_tool_block(tool, state, part.get("metadata"))
}

/// Shared ordinary mapper for provider tools and UI-only audited compose calls.
fn ordinary_tool_block(tool: &str, state: &Value, metadata: Option<&Value>) -> NeoismAgentMessage {
    let status = state.get("status").and_then(Value::as_str).unwrap_or("pending");
    let display_status = task_runtime_status(tool, state).unwrap_or(status);
    let mut todos = if is_todo_tool(tool) {
        todos_from_state(state)
    } else {
        Vec::new()
    };
    let terminal_output = (status == "running")
        .then(|| {
            metadata
                .and_then(|metadata| metadata.get("terminalOutput"))
                .and_then(Value::as_str)
                .filter(|output| !output.is_empty())
        })
        .flatten();
    let raw_detail = if let Some(terminal_output) = terminal_output {
        terminal_output.to_owned()
    } else if tool == "task" {
        state
            .get("output")
            .and_then(Value::as_str)
            .filter(|output| !output.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| raw_tool_body(tool, display_status, state, &todos))
    } else {
        raw_tool_body(tool, display_status, state, &todos)
    };
    let output = unwrap_tool_output(&raw_detail);
    let preview = tool_body(tool, display_status, state, &todos);
    let explicit_todos = state.pointer("/metadata/todos").is_some_and(Value::is_array)
        || state.pointer("/input/todos").is_some_and(Value::is_array);
    let output_kind = if status != "error" && (!todos.is_empty() || (is_todo_tool(tool) && explicit_todos)) {
        NeoismAgentOutputKind::Todos
    } else {
        NeoismAgentOutputKind::Text
    };
    if output_kind == NeoismAgentOutputKind::Todos && output.content.is_empty() {
        todos = todos_from_state(state);
    }
    // Explicit identity/discovery/fallback branch: humanized labels have no
    // parentheses, and must never acquire a path from tool output.
    let mcp_title = mcp_tool_title(tool, state, metadata);
    let base_title = if let Some(title) = &mcp_title {
        title.clone()
    } else if tool == "task" {
        task_tool_title(state, metadata)
    } else {
        tool_title(tool, state)
    };
    let title = if let Some(path) = output.path.as_deref() {
        if mcp_title.is_some() || base_title.contains('(') {
            base_title.clone()
        } else {
            format!("{base_title}({})", short_path(path))
        }
    } else {
        base_title.clone()
    };
    let mut message = agent_message_tool(
        title,
        preview,
        display_status,
        tool,
        output_kind,
        output
            .lang
            .unwrap_or_else(|| infer_lang_from_title(&base_title)),
        todos,
    );
    message.detail = if status == "error" {
        output.content
    } else if is_unsettled_edit_tool(tool, display_status) {
        String::new()
    } else {
        edit_tool_detail(tool, state).unwrap_or(output.content)
    };
    message.line_offset = output.line_offset;
    if tool == "task" {
        message.agent_kind = Some(task_agent_kind(state, metadata));
    }
    message.mcp = mcp_tool_presentation(tool, state, metadata);
    // Only native provider batch provenance is authoritative. Broad external
    // message/turn IDs do not describe a model-response tool-call batch.
    message.tool_batch_id = metadata
        .and_then(|metadata| metadata.get("toolBatchID"))
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .map(str::to_owned);
    message
}

fn task_agent_kind(
    state: &Value,
    part_metadata: Option<&Value>,
) -> super::icon::AgentKind {
    use super::icon::AgentKind;
    for metadata in [state.get("metadata"), part_metadata].into_iter().flatten() {
        if let Some(provider) = metadata.get("provider") {
            return provider.as_str().and_then(AgentKind::from_external_agent)
                .unwrap_or(AgentKind::Neoism);
        }
        if let Some(agent) = metadata.get("agent") {
            return agent.as_str().and_then(AgentKind::from_canonical_agent)
                .unwrap_or(AgentKind::Neoism);
        }
    }
    state.pointer("/input/subagent_type").and_then(Value::as_str)
        .and_then(AgentKind::from_canonical_agent).unwrap_or(AgentKind::Neoism)
}

fn task_runtime_status<'a>(tool: &str, state: &'a Value) -> Option<&'a str> {
    if tool != "task" {
        return None;
    }
    state
        .get("metadata")
        .and_then(|metadata| metadata.get("status"))
        .and_then(Value::as_str)
        .or_else(|| {
            state
                .get("output")
                .and_then(Value::as_str)
                .and_then(task_status_from_output)
        })
}

fn task_status_from_output(output: &str) -> Option<&str> {
    output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("status:")
            .map(str::trim)
            .filter(|status| !status.is_empty())
    })
}

fn step_finish_block(part: &Value) -> Option<NeoismAgentMessage> {
    let usage = usage_from_step_finish(part)?;
    let price = if usage.cost_micros > 0 {
        format!(" - {}", format_cost_micros(usage.cost_micros))
    } else {
        String::new()
    };
    let cache = usage.cache_read.saturating_add(usage.cache_write);
    let cache_suffix = if cache > 0 {
        format!(", {cache} cache")
    } else {
        String::new()
    };
    let mut message = agent_message_system(
        "Context",
        format!(
            "{} tokens ({} in, {} out, {} thinking{cache_suffix}){price}",
            usage.total, usage.input, usage.output, usage.reasoning
        ),
    );
    message.usage = Some(usage);
    Some(message)
}

fn usage_from_step_finish(part: &Value) -> Option<NeoismAgentUsage> {
    let tokens = part.get("tokens")?;
    let input = token_field(tokens, &["input"]);
    let output = token_field(tokens, &["output"]);
    let reasoning = token_field(tokens, &["reasoning"]);
    let cache = tokens.get("cache").unwrap_or(&Value::Null);
    let cache_read = token_field(cache, &["read"])
        .saturating_add(token_field(tokens, &["cacheRead", "cache_read"]));
    let cache_write = token_field(cache, &["write"])
        .saturating_add(token_field(tokens, &["cacheWrite", "cache_write"]));
    // The server normalizes these buckets (cache removed from input,
    // reasoning removed from output), so summing all five reconstructs the
    // full context usage.
    let total = input
        .saturating_add(output)
        .saturating_add(reasoning)
        .saturating_add(cache_read)
        .saturating_add(cache_write)
        .max(token_field(tokens, &["totalTokens", "total_tokens"]));
    let cost = part
        .get("cost")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .max(0.0);
    Some(NeoismAgentUsage {
        input,
        output,
        reasoning,
        cache_read,
        cache_write,
        total,
        cost_micros: (cost * 1_000_000.0).round().clamp(0.0, u64::MAX as f64) as u64,
        context_limit: {
            let limit = token_field(tokens, &["contextLimit", "context_limit"]);
            (limit > 0).then_some(limit)
        },
    })
}

fn token_field(value: &Value, keys: &[&str]) -> u64 {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_u64))
        .unwrap_or(0)
}

fn format_cost_micros(micros: u64) -> String {
    let dollars = micros as f64 / 1_000_000.0;
    if dollars < 0.01 {
        format!("${dollars:.6}")
    } else {
        format!("${dollars:.4}")
    }
}

const TOOL_TITLE_TARGET_MAX_CHARS: usize = 96;

fn task_tool_title(state: &Value, part_metadata: Option<&Value>) -> String {
    let input = state.get("input").unwrap_or(&Value::Null);
    let requested = input
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let resolved = resolved_task_session_id(state, part_metadata);
    // Before resolution the input is provisional. A nonexistent requested ID
    // can fall back to a new child: authoritative metadata/output must win.
    let continuation =
        requested.is_some_and(|id| resolved.is_none_or(|child| child == id));
    let name = if continuation { "Follow-up" } else { "Task" };
    let agent = [state.get("metadata"), part_metadata]
        .into_iter()
        .flatten()
        .find_map(|metadata| metadata.get("agent").and_then(Value::as_str))
        .or_else(|| input.get("subagent_type").and_then(Value::as_str))
        .map(str::trim)
        .filter(|agent| !agent.is_empty());
    let description = input
        .get("description")
        .and_then(Value::as_str)
        .filter(|description| !description.trim().is_empty())
        .or_else(|| state.get("title").and_then(Value::as_str))
        .filter(|description| !description.trim().is_empty());
    let target = match (agent, description) {
        (Some(agent), Some(description)) => format!("@{agent} · {description}"),
        (Some(agent), None) => format!("@{agent}"),
        (None, Some(description)) => description.to_owned(),
        (None, None) => return name.to_owned(),
    };
    format!(
        "{name}({})",
        truncate_line(&target, TOOL_TITLE_TARGET_MAX_CHARS)
    )
}

// Identity fields only: never inspect arguments, prose, output, or executable code.
// Bound by Unicode scalar count, not bytes; neutralize whitespace/control spoofing.