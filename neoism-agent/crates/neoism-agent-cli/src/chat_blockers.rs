use serde_json::{json, Value};

use crate::chat_session::ensure_success_response;
use crate::chat_status::{permission_reply_alias, session_items};

pub(crate) enum StreamBlocker {
    Permission {
        id: String,
        title: String,
    },
    Question {
        id: String,
        label: String,
        count: usize,
    },
}

impl StreamBlocker {
    pub(crate) fn status(&self) -> String {
        match self {
            Self::Permission { title, .. } => {
                format!("{title} · allow once (y), always allow (a), deny (n)")
            }
            Self::Question { label, count, .. } if *count > 1 => {
                format!("Answer {count} questions separated by semicolons: {label}")
            }
            Self::Question { label, .. } => format!("Answer: {label}"),
        }
    }
}

pub(crate) async fn submit_stream_blocker(
    client: &reqwest::Client,
    server: &str,
    blocker: &StreamBlocker,
    input: &str,
) -> anyhow::Result<bool> {
    match blocker {
        StreamBlocker::Permission { id, .. } => {
            let Some(reply) = permission_reply_alias(input) else {
                return Ok(false);
            };
            submit_permission_reply(client, server, id, reply).await?;
        }
        StreamBlocker::Question { id, count, .. } => {
            submit_question_answer(client, server, id, input, *count).await?;
        }
    }
    Ok(true)
}

pub(crate) fn parse_permission_reply_and_id<'a>(
    mut parts: impl Iterator<Item = &'a str>,
) -> Option<(&'static str, Option<&'a str>)> {
    let result = match parts.next() {
        Some(value) => match permission_reply_alias(value) {
            Some(reply) => (reply, parts.next()),
            None => ("once", Some(value)),
        },
        None => ("once", None),
    };
    parts.next().is_none().then_some(result)
}

pub(crate) fn pending_choices(
    session: &str,
    requested: Option<&str>,
    permissions: &Value,
    questions: &Value,
) -> Vec<StreamBlocker> {
    let matches = |item: &&Value| requested.is_none_or(|id| item["id"] == id);
    let permissions = session_items(permissions, session)
        .into_iter().filter(matches).map(permission_blocker);
    let questions = session_items(questions, session)
        .into_iter().filter(matches).map(question_blocker);
    permissions.chain(questions)
        .collect::<Option<Vec<_>>>().unwrap_or_default()
}

pub(crate) async fn choose_pending(
    ui: Option<&mut crate::chat_ui::BottomPrompt>,
    action: &str,
    mut choices: Vec<StreamBlocker>,
) -> anyhow::Result<Option<StreamBlocker>> {
    if choices.len() <= 1 {
        return Ok(choices.pop());
    }
    let Some(ui) = ui else { return Ok(None) };
    let names: Vec<_> = choices.iter().map(|choice| match choice {
        StreamBlocker::Permission { title, .. } => format!("Permission: {title}"),
        StreamBlocker::Question { label, .. } => format!("Question: {label}"),
    }).collect();
    let items = names.iter().map(|name| (name.clone(), String::new())).collect();
    let Some(name) = crate::chat_picker::pick_with_search(ui, action, items, 0).await? else {
        return Ok(None);
    };
    let mut matching = choices.into_iter().zip(names).filter(|(_, n)| n == &name);
    Ok(match (matching.next(), matching.next()) {
        (Some((choice, _)), None) => Some(choice),
        _ => None,
    })
}

pub(crate) async fn submit_permission_reply(
    client: &reqwest::Client,
    server: &str,
    id: &str,
    reply: &str,
) -> anyhow::Result<()> {
    ensure_success_response(
        client
            .post(format!("{server}/v2/interactions/permissions/{id}/reply"))
            .json(&json!({ "reply": reply }))
            .send()
            .await?,
    )
    .await
    .map(|_| ())
}

pub(crate) async fn submit_question_answer(
    client: &reqwest::Client,
    server: &str,
    id: &str,
    input: &str,
    count: usize,
) -> anyhow::Result<()> {
    let answers = if count <= 1 {
        vec![vec![input.trim().to_string()]]
    } else {
        input
            .split(';')
            .map(|answer| vec![answer.trim().to_string()])
            .collect::<Vec<_>>()
    };
    ensure_success_response(
        client
            .post(format!("{server}/v2/interactions/questions/{id}/reply"))
            .json(&json!({ "answers": answers }))
            .send()
            .await?,
    )
    .await
    .map(|_| ())
}

pub(crate) async fn submit_question_reject(
    client: &reqwest::Client,
    server: &str,
    id: &str,
) -> anyhow::Result<()> {
    ensure_success_response(
        client
            .post(format!("{server}/v2/interactions/questions/{id}/reject"))
            .send()
            .await?,
    )
    .await
    .map(|_| ())
}

pub(crate) fn permission_blocker(properties: &Value) -> Option<StreamBlocker> {
    let mut title = properties.get("title").or_else(|| properties.get("permission"))
        .and_then(Value::as_str).unwrap_or("Allow tool?").to_string();
    for (key, prefix) in [("patterns", " · "), ("always", " · always: ")] {
        if let Some(patterns) = properties[key].as_array() {
            for pattern in patterns.iter().filter_map(Value::as_str) {
                title.push_str(prefix);
                title.push_str(pattern);
            }
        }
    }
    title.retain(|ch| !ch.is_control());
    Some(StreamBlocker::Permission {
        id: properties.get("id").and_then(Value::as_str)?.to_string(),
        title,
    })
}

pub(crate) fn question_blocker(properties: &Value) -> Option<StreamBlocker> {
    let questions = properties.get("questions").and_then(Value::as_array)?;
    let mut label = questions
        .iter()
        .map(|question| {
            question
                .get("question")
                .or_else(|| question.get("label"))
                .and_then(Value::as_str)
                .unwrap_or("Question")
        })
        .collect::<Vec<_>>().join("; ");
    label.retain(|ch| !ch.is_control());
    Some(StreamBlocker::Question {
        id: properties.get("id").and_then(Value::as_str)?.to_string(),
        label,
        count: questions.len().max(1),
    })
}
