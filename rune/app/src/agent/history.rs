//! GPUiX's history-edit projection: paint now, mutate serially, rebase on acknowledgement.
use super::*;
use std::collections::VecDeque;

#[derive(Clone, Default)]
struct State {
    messages: Vec<HistoryMessage>,
    redo: Vec<Vec<HistoryMessage>>,
}

impl State {
    fn step(&mut self, redo: bool) {
        if redo {
            if let Some(turn) = self.redo.pop() { self.messages.extend(turn); }
        } else if let Some(at) = self.messages.iter().rposition(|m| m.kind == HistoryMessageKind::User) {
            self.redo.push(self.messages.split_off(at));
        }
    }
}

#[derive(Default)]
pub(super) struct Edits {
    base: State,
    pub pending: VecDeque<bool>,
}

impl Session {
    pub(super) fn reset_history_edits(&mut self) {
        // A lost acknowledgement is ambiguous: never replay a possibly applied undo.
        if !self.history_edits.pending.is_empty() {
            self.restart_at(Vec::new(), None);
            self.loaded = false;
        }
        self.history_edits = Edits::default();
    }

    pub(super) fn clear_history_redo(&mut self) { self.history_edits.base.redo.clear(); }

    fn project_history(&mut self) {
        let mut projected = self.history_edits.base.clone();
        for &redo in &self.history_edits.pending { projected.step(redo); }
        self.restart_at(projected.messages, self.older_cursor.clone());
    }
}

impl App {
    pub(crate) fn edit_agent_history(&mut self, id: &str, redo: bool) {
        let session = self.sessions.entry(id.to_owned()).or_default();
        let send = session.history_edits.pending.is_empty();
        if send { session.history_edits.base.messages = session.messages.clone(); }
        session.history_edits.pending.push_back(redo);
        session.project_history();
        if send { self.send_agent(AgentClientMessage::EditSessionHistory { session_id: id.to_owned(), redo }); }
    }

    pub(super) fn agent_history_edited(&mut self, id: &str, error: Option<String>, messages: Option<Vec<HistoryMessage>>, cursor: Option<String>) {
        let Some(session) = self.sessions.get_mut(id) else { return };
        let Some(redo) = session.history_edits.pending.pop_front() else { return };
        if error.is_none() {
            session.history_edits.base.step(redo);
            if let Some(mut messages) = messages {
                self.mobile_outbox.reconcile(id, &messages);
                identify_anonymous_rows(&mut messages);
                for message in &messages { session.note_message(message); }
                session.history_edits.base.messages = messages;
                session.older_cursor = cursor;
                session.loaded = true;
            }
        }
        session.project_history();
        self.mobile_outbox.overlay(id, session);
        let next = session.history_edits.pending.front().copied();
        if let Some(redo) = next { self.send_agent(AgentClientMessage::EditSessionHistory { session_id: id.to_owned(), redo }); }
        if let Some(message) = error {
            self.apply_agent(AgentServerMessage::Notice {
                session_id: id.to_owned(), title: "History edit failed".into(), body: message,
                level: neoism_protocol::agent::NoticeLevel::Warn,
            });
        }
    }
}