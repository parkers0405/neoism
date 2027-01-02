use super::*;
use neoism_agent_core::{Id, IdKind, MessageInfo, MessageWithParts, Part};
use serde::{Deserialize, Serialize};

// Positive projection, never session export. Local paths, reasoning, files,
// tool calls, synthetic instructions, permissions and provider state stay put.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    pub id: String,
    pub epoch: u64,
    pub predecessor: String,
    pub created: u64,
    pub appearance: Value,
    turns: Vec<Turn>,
    pub receipts: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Turn {
    id: String,
    created: u64,
    parent: Option<String>,
    text: String,
}

fn presentation(value: &Value) -> Value {
    let mut fields = json!({});
    if let Some(name) = value["name"].as_str().filter(|s| s.len() <= 96 && !s.chars().any(char::is_control)) {
        fields["name"] = json!(name);
    }
    for k in ["shape", "face", "color", "speed", "clay", "dough_color", "clay_shapes"] {
        if value[k].as_u64().is_some_and(|n| n <= 255) { fields[k] = value[k].clone(); }
    }
    for k in ["follow", "blink", "dough_plain"] {
        if value[k].is_boolean() { fields[k] = value[k].clone(); }
    }
    for k in ["dough_rgb", "shape_rgb"] {
        if serde_json::from_value::<[u8;3]>(value[k].clone()).is_ok() { fields[k] = value[k].clone(); }
    }
    fields
}

pub(crate) fn visible(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if ["password", "api_key", "api-key", "api key", "secret", "ndm_", "bearer ", "private key", "sk-", "token=", "token:", "data:", "file://"]
        .iter().any(|k| lower.contains(k)) || text.split_whitespace().any(|s| s.len() >= 48) {
        return "[Sensitive content omitted]".into();
    }
    text.to_owned()
}

impl Snapshot {
    pub async fn capture(state: &AppState, root: &SessionInfo) -> anyhow::Result<Self> {
        let id = root.id.as_str();
        let mut turns = Vec::new();
        let mut hidden = std::collections::HashSet::new();
        for message in state.inner.store.list_messages(id).await? {
            let summary = message.parts.iter().any(|p| matches!(p, Part::Compaction(_)));
            let (mid, created, parent) = match message.info {
                MessageInfo::User(m) => {
                    anyhow::ensure!(m.session_id == root.id, "Wrong session");
                    if summary || m.id.as_str().starts_with("msg_peer_") || m.id.as_str().starts_with(crate::workflow::WORKFLOW_WAKE_MESSAGE_PREFIX)
                        || m.author.as_deref() == Some(neoism_agent_core::UserMessage::NEO_TASK_AUTHOR) {
                        hidden.insert(m.id);
                        continue;
                    }
                    (m.id, m.time.created, None)
                }
                MessageInfo::Assistant(m) => {
                    if summary || hidden.contains(&m.parent_id) { continue; }
                    anyhow::ensure!(m.session_id == root.id && m.time.completed.is_some(), "Unsettled response");
                    (m.id, m.time.created, Some(m.parent_id.to_string()))
                }
            };
            let text = message.parts.into_iter().filter_map(|p| match p {
                Part::Text(t) if t.synthetic != Some(true) => Some(t.text),
                _ => None,
            }).collect::<Vec<_>>().join("\n");
            turns.push(Turn { id: mid.to_string(), created, parent,
                text: if text.is_empty() { "[Non-text content omitted]".into() } else { visible(&text) } });
        }
        let appearance = match root.extra.get("neoAppearance") {
            Some(value) => presentation(value),
            None => presentation(&config().await?["neo"]),
        };
        let receipts = state.inner.store.neo_receipts(id).await?;
        let (epoch, predecessor) = super::authority(state, id).await?;
        Ok(Self { id: id.into(), epoch, predecessor, created: root.time.created, appearance, turns, receipts })
    }

    pub fn extends(&self, old: &Self) -> anyhow::Result<usize> {
        anyhow::ensure!(self.created == old.created && self.turns.starts_with(&old.turns), "Divergent personal history");
        anyhow::ensure!(old.receipts.iter().all(|item| self.receipts.binary_search(item).is_ok()), "Lost prompt receipt");
        Ok(old.turns.len())
    }

    pub fn restore(&self) -> anyhow::Result<Vec<MessageWithParts>> {
        anyhow::ensure!(self.epoch < i64::MAX as u64 && (if self.epoch == 0 { self.predecessor.is_empty() } else { hex(&self.predecessor) }), "Invalid predecessor");
        anyhow::ensure!(self.receipts.windows(2).all(|w| w[0].0 < w[1].0), "Duplicate receipts");
        anyhow::ensure!(presentation(&self.appearance) == self.appearance, "Invalid appearance");
        let session = Id::parse(IdKind::Session, self.id.clone())?;
        let mut ids = std::collections::HashSet::new();
        for (mid, digest) in &self.receipts {
            Id::parse(IdKind::Message, mid.clone())?;
            anyhow::ensure!(hex(digest), "Invalid receipt");
        }
        self.turns.iter().map(|turn| {
            let id = Id::parse(IdKind::Message, turn.id.clone())?;
            anyhow::ensure!(ids.insert(&turn.id), "Duplicate message");
            let info = if let Some(parent) = &turn.parent {
                anyhow::ensure!(ids.contains(parent) && parent != &turn.id, "Missing parent");
                MessageInfo::Assistant(neoism_agent_core::AssistantMessage {
                    provider_replay: None, id: id.clone(), session_id: session.clone(),
                    time: neoism_agent_core::CompletedTime { created: turn.created, streamed: None, completed: Some(turn.created) },
                    parent_id: Id::parse(IdKind::Message, parent.clone())?, mode: "neo".into(), agent: "neo".into(),
                    path: neoism_agent_core::AssistantPath { root: String::new(), cwd: String::new() },
                    cost: 0., tokens: Default::default(), model_id: "history".into(), provider_id: "local".into(),
                    finish: Some("stop".into()), error: None,
                })
            } else {
                MessageInfo::User(neoism_agent_core::UserMessage {
                    id: id.clone(), session_id: session.clone(), time: neoism_agent_core::CreatedTime { created: turn.created },
                    agent: "neo".into(), model: neoism_agent_core::UserModel { provider_id: "local".into(),
                        model_id: "history".into(), connection_id: None, variant: None },
                    system: None, tools: None, author: None, sender: None,
                })
            };
            let text = Part::Text(neoism_agent_core::TextPart { id: Id::ascending(IdKind::Part),
                session_id: session.clone(), message_id: id, text: visible(&turn.text), synthetic: None, time: None });
            Ok(MessageWithParts { info, parts: vec![text] })
        }).collect()
    }
}