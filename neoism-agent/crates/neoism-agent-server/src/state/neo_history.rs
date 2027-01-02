//! Display projections never enter messages, recovery or the prompt queue.
//! Portable context is a bounded, untrusted extract, not model turn replay.
mod portable;
use super::{decode_json, text, AppState, SessionInfo, SessionStore};
use crate::{caller, error::ApiError, neo, session_message_routes::MessageListQuery};
use neoism_agent_core::{
    AssistantMessage, AssistantPath, CompletedTime, CreatedTime, Id, IdKind, MessageInfo,
    MessageWithParts, Part, TextPart, UserMessage, UserModel,
};
pub(super) use portable::CREATE;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

// Ignore appearance, receipts and any future non-display checkpoint fields.
#[derive(Deserialize, Serialize)]
struct Snapshot {
    id: String,
    turns: Vec<Turn>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    id: String,
    created: u64,
    parent: Option<String>,
    text: String,
}

struct Source {
    session: String,
    // None denotes the current root. Its real IDs must still match live events.
    host: Option<String>,
    local_info: Option<String>,
}

impl Source {
    fn display_id(&self, id: &str) -> String {
        // A caller-supplied native ID must not impersonate a projected cursor.
        if self.host.is_none() && !id.starts_with("msg_nh_") {
            return id.to_owned();
        }
        let host = self.host.as_deref().unwrap_or("local");
        // The host is a private pairing digest, never a wire field. Length
        // framing prevents ambiguous session/message pairs. Neither text nor
        // mutable timestamps are identity, even for identical adjacent turns.
        let hash = Sha256::new()
            .chain_update(host)
            .chain_update((self.session.len() as u64).to_be_bytes())
            .chain_update(&self.session)
            .chain_update(id)
            .finalize();
        format!("msg_nh_{hash:x}")
    }
}

struct Entry {
    clock: u64,
    source: usize,
    position: usize,
    id: String,
    remote: Option<Turn>,
}

fn eligible(info: &SessionInfo, dormant: bool) -> bool {
    if !info.is_neo()
        || info.task_parent_id().is_some()
        || info.workspace_id.is_some()
        || info.time.archived.is_some()
        || caller::session_tenant(info) != "local"
        || info.extra.contains_key("externalAgent")
        || info.extra.contains_key("neoSessionId")
        || info.extra.contains_key("neoOwnerKey")
        || !neo::legacy_owned(info)
    {
        return false;
    }
    let field = |name: &str| info.extra.get(name).and_then(Value::as_str);
    // install_neo parks the former local personal root without its owner key.
    // Never infer ownership from a title, directory or model name.
    if dormant {
        return info.agent.as_deref() == Some("neo")
            && field("sessionScope") == Some("root")
            && field("neoOwner") == Some(neo::OWNER)
            && field(caller::CREATED_BY_EXTRA_KEY) == Some(neo::OWNER);
    }
    !info.extra.contains_key("neoOwner") && !info.extra.contains_key("sessionScope")
}

impl AppState {
    pub(crate) async fn neo_history_page(
        &self,
        root: &SessionInfo,
        claims: Option<&caller::CallerClaims>,
        query: &MessageListQuery,
    ) -> Result<Option<Vec<MessageWithParts>>, ApiError> {
        self.history_view(root, claims, query, false).await
    }

    async fn history_view(
        &self,
        root: &SessionInfo,
        claims: Option<&caller::CallerClaims>,
        query: &MessageListQuery,
        outside_root: bool,
    ) -> Result<Option<Vec<MessageWithParts>>, ApiError> {
        if claims
            .is_some_and(|c| !neo::root_operator(c) || !caller::allows_session(c, root))
            || !neo::personal(self, root).await?
        {
            return Ok(None);
        }
        let path = neoism_agent_service_api::server_registry::config_directory()
            .join("config.json");
        let enabled = tokio::fs::read_to_string(path)
            .await
            .ok()
            .and_then(|text| neoism_protocol::jsonc_edit::parse_config(&text).ok())
            .is_some_and(|v| {
                use neoism_protocol::all_devices::{Feature, Policy};
                Policy::from_config(&v).allows(Feature::History)
            });
        if !enabled {
            if query
                .cursor
                .as_deref()
                .is_some_and(|s| s.starts_with("msg_nh_") || s.starts_with("prt_nh_"))
            {
                return Ok(Some(vec![]));
            }
            return Ok(None);
        }
        let store = &self.inner.store;
        let (sources, mut entries) = store.timeline(root, claims).await?;
        if outside_root {
            entries.retain(|e| sources[e.source].host.is_some());
        }
        // Clock regressions cannot put a response before its prompt. Order
        // equal logical times by stable source identity then source position.
        entries.sort_unstable_by_key(|e| (e.clock, e.source, e.position));
        if query.order.as_deref() == Some("desc") {
            entries.reverse();
        }
        let mut start = 0;
        if let Some(cursor) = query.cursor.as_deref().filter(|s| !s.is_empty()) {
            let mid = cursor.strip_prefix("prt_nh_").unwrap_or(cursor);
            let mut found = entries
                .iter()
                .position(|e| sources[e.source].display_id(&e.id) == mid);
            if found.is_none() && cursor.starts_with("prt_") {
                // A live (pre-refresh) native part cursor still names its row.
                if let Some(pos) =
                    store.message_position(root.id.as_str(), cursor).await?
                {
                    let row = store.db.fetch_optional(
                        "SELECT id FROM messages WHERE session_id = ? AND position = ? AND tenant_id = 'local'",
                        vec![text(root.id.as_str()), super::int(pos)],
                    ).await?;
                    if let Some(row) = row {
                        let id = row.get_str("id")?;
                        found = entries
                            .iter()
                            .position(|e| sources[e.source].host.is_none() && e.id == id);
                    }
                }
            }
            // Never restart a page after a revoked link or removed cursor.
            let Some(index) = found else {
                return Ok(Some(vec![]));
            };
            start = index + 1;
        }
        let limit = query.limit.filter(|n| *n > 0).unwrap_or(usize::MAX);
        let mut result = Vec::new();
        for batch in entries[start..].chunks_mut(limit.min(64)) {
            let mut local = store.local_turns(&sources, batch).await?;
            for entry in batch {
                let source = &sources[entry.source];
                let Some(turn) = entry.remote.take().or_else(|| local.remove(&entry.id))
                else {
                    continue;
                };
                if let Some(message) = turn.display(source, &root.id) {
                    result.push(message);
                    if result.len() == limit {
                        return Ok(Some(result));
                    }
                }
            }
        }
        Ok(Some(result))
    }
}

impl SessionStore {
    async fn local_timeline(
        &self,
        root: Option<&SessionInfo>,
        claims: Option<&caller::CallerClaims>,
    ) -> anyhow::Result<(Vec<Source>, Vec<Entry>)> {
        let mut sources = Vec::new();
        let mut entries = Vec::new();
        let rows = self.db.fetch_all(
            "SELECT s.id, s.info_json, f.successor FROM sessions s
             LEFT JOIN neo_fences f ON f.session_id = s.id
             WHERE s.tenant_id = 'local' AND json_extract(s.info_json, '$.sessionRole') = 'neo'
             ORDER BY s.id", vec![],
        ).await?;
        for row in rows {
            let session = row.get_str("id")?;
            let raw = row.get_str("info_json")?;
            let Ok(info) = serde_json::from_str::<SessionInfo>(&raw) else {
                continue;
            };
            let current = root.is_some_and(|r| session == r.id.as_str());
            let fence = row.get_opt_str("successor")?;
            if session != info.id.as_str()
                || claims.is_some_and(|c| !caller::allows_session(c, &info))
            {
                continue;
            }
            if current {
                anyhow::ensure!(
                    fence.is_none() && root.is_some_and(|r| info.extra == r.extra),
                    "Personal history changed"
                );
            } else if fence.as_deref().is_some_and(|f| f != "dormant")
                || !eligible(&info, fence.is_some())
            {
                continue;
            }
            // Use only the position index and clocks before paging, not the
            // transcript blobs (which may contain very large tool results).
            let keys = self.db.fetch_all(
                "SELECT id, created FROM messages WHERE tenant_id = 'local' AND session_id = ? ORDER BY position, id",
                vec![text(&session)],
            ).await?;
            let mut clock = 0;
            for (position, key) in keys.into_iter().enumerate() {
                clock = clock.max(key.get_i64("created")?.max(0) as u64);
                entries.push(Entry {
                    clock,
                    source: sources.len(),
                    position,
                    id: key.get_str("id")?,
                    remote: None,
                });
            }
            sources.push(Source {
                session,
                host: (!current).then(|| "local".to_owned()),
                local_info: Some(raw),
            });
        }
        anyhow::ensure!(
            root.is_none() || sources.iter().any(|s| s.host.is_none()),
            "Personal history changed"
        );
        Ok((sources, entries))
    }

    async fn timeline(
        &self,
        root: &SessionInfo,
        claims: Option<&caller::CallerClaims>,
    ) -> anyhow::Result<(Vec<Source>, Vec<Entry>)> {
        let (mut sources, mut entries) = self.local_timeline(Some(root), claims).await?;
        let synchronized = self.append_portable(&mut sources, &mut entries).await?;

        // A release can precede installation after a crash. Only the atomic
        // install's persistent pin proves the copy has become native history.
        // Never resurrect deleted turns from a frozen recovery checkpoint.
        let copies = self.db.fetch_all(
            "SELECT session_id, source FROM neo_checkpoints ORDER BY source, session_id", vec![],
        ).await?;
        for copy in copies {
            let host = copy.get_str("source")?;
            if synchronized.contains(&host) || !neo::trusted_history_source(&host).await {
                continue;
            }
            let session = copy.get_str("session_id")?;
            let Some(row) = self.db.fetch_optional(
                "SELECT snapshot FROM neo_checkpoints WHERE session_id = ? AND source = ?
                 AND (released = 0 OR NOT EXISTS (SELECT 1 FROM neo_primary WHERE session_id = neo_checkpoints.session_id))",
                vec![text(&session), text(&host)],
            ).await? else { continue };
            let Ok(snapshot) = decode_json::<Snapshot>(row.get_str("snapshot")?) else {
                continue;
            };
            if snapshot.id != session || !session.starts_with("ses_") {
                continue;
            }
            let mut ids = HashSet::new();
            if !snapshot.turns.iter().all(|t| {
                t.id.starts_with("msg_")
                    && t.parent.as_ref().is_none_or(|p| ids.contains(p))
                    && ids.insert(&t.id)
            }) {
                continue;
            }
            let mut clock = 0;
            for (position, turn) in snapshot.turns.into_iter().enumerate() {
                clock = clock.max(turn.created);
                entries.push(Entry {
                    clock,
                    source: sources.len(),
                    position,
                    id: turn.id.clone(),
                    remote: Some(turn),
                });
            }
            sources.push(Source {
                session,
                host: Some(host),
                local_info: None,
            });
        }
        Ok((sources, entries))
    }

    async fn local_turns(
        &self,
        sources: &[Source],
        batch: &[Entry],
    ) -> anyhow::Result<HashMap<String, Turn>> {
        let mut turns = HashMap::new();
        let mut groups = HashMap::<usize, Vec<_>>::new();
        for entry in batch.iter().filter(|e| e.remote.is_none()) {
            groups
                .entry(entry.source)
                .or_default()
                .push(text(&entry.id));
        }
        for (index, mut ids) in groups {
            let source = &sources[index];
            let Some(raw) = &source.local_info else {
                continue;
            };
            let params = vec!["?"; ids.len()].join(",");
            ids.extend([text(&source.session), text(raw)]);
            let rows = self.db.fetch_all(&format!(
                "SELECT m.id, m.message_json FROM messages m JOIN sessions s ON m.session_id = s.id
                 WHERE m.id IN ({params}) AND s.id = ? AND s.info_json = ?
                 AND m.tenant_id = 'local' AND s.tenant_id = 'local'"), ids).await?;
            for row in rows {
                let Ok(message) =
                    decode_json::<MessageWithParts>(row.get_str("message_json")?)
                else {
                    continue;
                };
                let (id, sid, created, parent) = match message.info {
                    MessageInfo::User(m)
                        if m.author.as_deref() != Some(UserMessage::NEO_TASK_AUTHOR) =>
                    {
                        (m.id, m.session_id, m.time.created, None)
                    }
                    MessageInfo::Assistant(m) if m.time.completed.is_some() => (
                        m.id,
                        m.session_id,
                        m.time.created,
                        Some(m.parent_id.to_string()),
                    ),
                    _ => continue,
                };
                if sid.as_str() != source.session
                    || id.as_str() != row.get_str("id")?
                    || message
                        .parts
                        .iter()
                        .any(|p| matches!(p, Part::Compaction(_)))
                {
                    continue;
                }
                let text = message
                    .parts
                    .into_iter()
                    .filter_map(|p| match p {
                        Part::Text(t)
                            if t.synthetic != Some(true)
                                && t.session_id == sid
                                && t.message_id == id =>
                        {
                            Some(t.text)
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                turns.insert(
                    id.to_string(),
                    Turn {
                        id: id.to_string(),
                        created,
                        parent,
                        text,
                    },
                );
            }
        }
        Ok(turns)
    }
}

impl Turn {
    fn display(self, source: &Source, root: &Id) -> Option<MessageWithParts> {
        if !self.visible() {
            return None;
        }
        let id = Id::parse(IdKind::Message, source.display_id(&self.id)).ok()?;
        let created = self.created;
        let info = if let Some(parent) = self.parent {
            MessageInfo::Assistant(AssistantMessage {
                id: id.clone(),
                session_id: root.clone(),
                parent_id: Id::parse(IdKind::Message, source.display_id(&parent)).ok()?,
                time: CompletedTime {
                    created,
                    streamed: None,
                    completed: Some(created),
                },
                mode: "neo".into(),
                agent: "neo".into(),
                model_id: "history".into(),
                provider_id: "local".into(),
                path: AssistantPath {
                    root: String::new(),
                    cwd: String::new(),
                },
                cost: 0.,
                tokens: Default::default(),
                finish: Some("stop".into()),
                error: None,
                provider_replay: None,
            })
        } else {
            MessageInfo::User(UserMessage {
                id: id.clone(),
                session_id: root.clone(),
                time: CreatedTime { created },
                agent: "neo".into(),
                model: UserModel {
                    provider_id: "local".into(),
                    model_id: "history".into(),
                    connection_id: None,
                    variant: None,
                },
                system: None,
                tools: None,
                author: None,
                sender: None,
            })
        };
        let part = Part::Text(TextPart {
            id: Id::parse(IdKind::Part, format!("prt_nh_{id}")).ok()?,
            session_id: root.clone(),
            message_id: id,
            text: portable::portable(&self.text),
            synthetic: None,
            time: None,
        });
        Some(MessageWithParts {
            info,
            parts: vec![part],
        })
    }
}
