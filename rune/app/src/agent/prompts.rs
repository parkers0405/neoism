//! Pending interactions retain their source session. Presentation follows family membership,
//! never sidebar expansion, loaded history, or which child happens to have an open tab.
use super::question_policy::{self, NeoismAgentPendingQuestion, QuestionCommit};
use crate::{app::App, tabs::TabKind, ui::theme::rgb};
use neoism_protocol::agent::{AgentClientMessage as C, AgentServerMessage as M, PermissionDecision as D};
use rune::{el, text, El, Key, KeyEvent, TextEdit, Tx};
use serde_json::Value;

pub struct Prompt {
    session: String,
    id: String,
    permission: Option<(String, Vec<String>)>,
    question: Option<NeoismAgentPendingQuestion>,
    edit: TextEdit,
    selected: usize,
    responding: bool,
    error: Option<String>,
}

#[derive(Default)]
pub struct Prompts { pending: Vec<Prompt> }

impl Prompts {
    pub(crate) fn direct(&self, id: &str) -> bool { self.pending.iter().any(|p| p.session == id) }
    fn insert(&mut self, prompt: Prompt) {
        // Stream reattach replays pending requests. Do not erase typed answers or progress.
        if !self.pending.iter().any(|p| p.session == prompt.session && p.id == prompt.id && p.permission.is_some() == prompt.permission.is_some()) {
            self.pending.push(prompt);
        }
    }
    fn question(&mut self, session: &str, request: &Value) {
        let mut q = question_policy::question_request_from_event(request);
        if q.id.is_empty() || q.questions.is_empty() { return; }
        q.session_id = session.into();
        let mut edit = TextEdit::new("");
        edit.focused = true;
        self.insert(Prompt { session: session.into(), id: q.id.clone(), permission: None, question: Some(q), edit, selected: 0, responding: false, error: None });
    }
    fn permission(&mut self, session: &str, id: &str, title: &str, patterns: Vec<String>) {
        if id.is_empty() { return; }
        self.insert(Prompt { session: session.into(), id: id.into(), permission: Some((title.into(), patterns)), question: None,
            edit: TextEdit::new(""), selected: 1, responding: false, error: None });
    }
    pub fn reconnect(&mut self) {
        // Replies outstanding on a dead socket will never receive an ack. Keep the answer
        // available for retry until the authoritative hydration removes or confirms it.
        for p in &mut self.pending { p.responding = false; }
    }
}

impl App {
    fn prompt_index(&self) -> Option<usize> {
        let TabKind::Agent { session: Some(viewed) } = &self.active_tab().kind else { return None };
        let root = self.families.root_of(viewed);
        self.composer.prompts.pending.iter().enumerate()
            .filter(|(_, p)| p.session == *viewed || (viewed == root && self.families.root_of(&p.session) == root))
            .min_by_key(|(i, p)| (p.permission.is_none(), *i)).map(|(i, _)| i)
    }
    pub(crate) fn has_prompt(&self) -> bool { self.prompt_index().is_some() }

    pub(super) fn has_direct_prompt(&self, id: &str) -> bool {
        self.composer.prompts.direct(id)
    }

    pub(crate) fn sync_prompt_focus(&mut self, enabled: bool) -> bool {
        let active = self.prompt_index();
        let mut changed = false;
        for (i, p) in self.composer.prompts.pending.iter_mut().enumerate() {
            let focused = enabled && Some(i) == active && p.question.is_some() && !p.responding;
            if p.edit.focused != focused { p.edit.focused = focused; changed = true; }
        }
        changed
    }

    pub(crate) fn question_prompt(&self) -> bool {
        self.prompt_index().is_some_and(|i| self.composer.prompts.pending[i].question.is_some())
    }

    pub(crate) fn submit_pending_prompt(&mut self) -> bool {
        let Some(i) = self.prompt_index() else { return false };
        let p = &self.composer.prompts.pending[i];
        self.reply_prompt((p.session.clone(), p.id.clone()), None, false);
        true
    }

    /// The underlying composer is not an alternate prompt buffer. If clicked while a card
    /// is up, edits/paste/IME still go to that card's native field, leaving the draft intact.
    pub(crate) fn composer_edit(&mut self) -> &mut TextEdit {
        if let Some(i) = self.prompt_index() { return &mut self.composer.prompts.pending[i].edit; }
        let i = self.active;
        &mut self.tabs[i].draft
    }

    pub(crate) fn pending_prompt_changed(&mut self) -> bool {
        if !self.has_prompt() { return false; }
        self.prompt_changed();
        true
    }

    pub(crate) fn apply_prompt_event(&mut self, event: &M) -> bool {
        let prompts = &mut self.composer.prompts;
        match event {
            M::ToolUseRequest { session_id, request_id, title, tool, patterns, .. } => {
                prompts.permission(session_id, request_id, &format!("{tool} · {title}"), patterns.clone());
            }
            M::QuestionAsked { session_id, request } => prompts.question(session_id, request),
            M::QuestionsUpdated { session_id, requests } | M::PermissionsUpdated { session_id, requests } => {
                let permission = matches!(event, M::PermissionsUpdated { .. });
                prompts.pending.retain(|p| p.session != *session_id || p.permission.is_some() != permission
                    || requests.iter().any(|r| r["id"].as_str() == Some(&p.id)));
                for r in requests {
                    if permission {
                        let patterns = r["patterns"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                        prompts.permission(session_id, r["id"].as_str().unwrap_or_default(), r["title"].as_str().unwrap_or("Allow tool?"), patterns);
                    } else { prompts.question(session_id, r); }
                }
            }
            M::PermissionRemoved { session_id, request_id } | M::QuestionRemoved { session_id, request_id } => {
                let permission = matches!(event, M::PermissionRemoved { .. });
                prompts.pending.retain(|p| p.session != *session_id || p.id != *request_id || p.permission.is_some() != permission);
            }
            M::PermissionReplyFailed { request_id, error } | M::QuestionReplyFailed { request_id, error } => {
                let permission = matches!(event, M::PermissionReplyFailed { .. });
                for p in prompts.pending.iter_mut().filter(|p| p.id == *request_id && p.permission.is_some() == permission) {
                    p.responding = false;
                    p.error = Some(error.clone());
                }
            }
            _ => return false,
        }
        true
    }

    fn prompt_changed(&mut self) {
        let Some(i) = self.prompt_index() else { return };
        let p = &mut self.composer.prompts.pending[i];
        if let Some(q) = &mut p.question {
            q.typed = p.edit.text.clone();
            q.selected = 0;
            q.scroll_offset = 0;
        }
    }

    /// A click carries its request identity: a delayed click must never approve the next card.
    fn reply_prompt(&mut self, identity: (String, String), choice: Option<usize>, reject: bool) {
        let Some(i) = self.prompt_index() else { return };
        let paired_neo = self.paired_neo_stream(self.families.root_of(&identity.0));
        let p = &mut self.composer.prompts.pending[i];
        if (p.session.clone(), p.id.clone()) != identity || p.responding { return; }
        // The personal chat grant cannot answer prompts, even alongside a full workspace socket.
        if paired_neo {
            p.error = Some("Respond to this request on the paired desktop.".into());
            return;
        }
        let message = if p.permission.is_some() {
            let selected = if reject { 2 } else { choice.unwrap_or(p.selected) };
            C::ApproveTool { session_id: p.session.clone(), request_id: p.id.clone(), decision: match selected { 0 => D::Always, 1 => D::Yes, _ => D::No } }
        } else if reject {
            C::RejectQuestion { session_id: p.session.clone(), request_id: p.id.clone() }
        } else {
            let q = p.question.as_mut().unwrap();
            if let Some(choice) = choice { q.selected = choice; }
            // A failed final POST retries the SAME full answer, not an extra empty question.
            let answers = if q.current >= q.questions.len() { q.answers.clone() } else {
                match q.commit_selected() {
                    QuestionCommit::Nothing => return,
                    QuestionCommit::Advanced => { p.edit.clear(); return; }
                    QuestionCommit::Finished(answers) => answers,
                }
            };
            C::AnswerQuestion { session_id: p.session.clone(), request_id: p.id.clone(), answers }
        };
        p.responding = true;
        p.error = None;
        self.send_agent(message);
    }

    pub(crate) fn prompt_key(&mut self, e: &KeyEvent) -> bool {
        let Some(i) = self.prompt_index() else { return false };
        if e.mods.alt || e.mods.logo || e.mods.ctrl { return false; }
        let p = &mut self.composer.prompts.pending[i];
        if p.responding { return true; }
        let identity = (p.session.clone(), p.id.clone());
        match &e.key {
            Key::Up | Key::Down => {
                let delta = if e.key == Key::Up { -1 } else { 1 };
                if let Some(q) = &mut p.question { q.move_selection(delta); }
                else { p.selected = (p.selected as isize + delta).rem_euclid(3) as usize; }
            }
            Key::Escape => self.reply_prompt(identity, None, true),
            Key::Enter => self.reply_prompt(identity, None, false),
            Key::Text(t) if p.permission.is_some() => {
                match t.to_lowercase().as_str() {
                    "a" => self.reply_prompt(identity, Some(0), false),
                    "y" => self.reply_prompt(identity, Some(1), false),
                    "n" => self.reply_prompt(identity, Some(2), false),
                    _ => {}
                }
            }
            _ => return false, // The native question TextEdit owns typing, selection, IME/paste.
        }
        true
    }
}

/// Root prompts sit above the composer; child prompts sit at the foot of their read-only pane.
pub fn card(app: &App) -> El {
    let Some(i) = app.prompt_index() else { return el() };
    let p = &app.composer.prompts.pending[i];
    let s = app.ty.scale();
    let tab = app.active_tab().id;
    let area = app.rects.get(&format!("agent-area:{tab}"));
    let child = app.active_session().is_some_and(|id| app.families.is_child(&id));
    let anchor = if child {
        area.map(|&[x, y, w, h]| {
            let inset = (if w >= 700.0 { super::timeline::COLUMN_PAD_X - 16.0 } else { 12.0 }).min(w * 0.2);
            [x + inset, y + h, w - inset * 2.0, 0.0]
        })
    } else { app.rects.get(&format!("composer-card:{tab}")).copied() };
    let Some([x, y, width, _]) = anchor else { return el() };
    let palette = app.pal;
    let identity = (p.session.clone(), p.id.clone());
    let source = if !child && app.families.is_child(&p.session) {
        format!("Subagent {} · ", app.families.member(&p.session).map_or(p.session.as_str(), |m| m.title.as_str()))
    } else { String::new() };
    let (title, rows, selected) = if let Some((title, patterns)) = &p.permission {
        (format!("{source}Permission required · {title}"), vec![("Always".into(), patterns.join(" · ")), ("Yes".into(), "Allow once".into()), ("No".into(), "Reject this request".into())], p.selected)
    } else {
        let q = p.question.as_ref().unwrap();
        let item = q.current_item().or_else(|| q.questions.last()).unwrap();
        (format!("{source}({}/{}) {}", (q.current + 1).min(q.questions.len()), q.questions.len(), item.text),
            q.visible_rows().into_iter().map(|r| (r.label, r.description)).collect(), q.selected)
    };
    let top = area.map_or(0.0, |r| r[1]) + 8.0 * s;
    let row_h = 46.0 * s;
    let fit = (((y - top - 90.0 * s) / row_h).floor().max(1.0) as usize).min(7);
    let first = selected.saturating_sub(fit - 1).min(rows.len().saturating_sub(fit));
    let visible = rows.len().min(fit);
    let height = (82.0 * s + visible as f32 * row_h).min((y - top - 6.0 * s).max(0.0));
    let font = |size| rune::tok::TextStyle::new(size * s, 400.0).mono();
    let mut card = el().key(format!("agent-prompt:{}:{}", p.session, p.id)).w(width).h(height)
        .fill(rgb(palette.bg)).radius(14.0 * s).border(s, rgb(palette.border)).clip_rounded(14.0 * s)
        .on_press(|_: &mut App| {})
        .child(text(title).font(font(13.0)).color(rgb(palette.fg)).truncate().w(width - 70.0 * s).absolute(14.0 * s, 9.0 * s));
    let reject_id = identity.clone();
    card = card.child(el().w(22.0 * s).h(22.0 * s).radius(6.0 * s).center().hover(rgb(palette.red).alpha(0.15)).child(text("\u{f0156}").font(rune::tok::TextStyle::new(14.0 * s, 400.0).family(crate::ui::theme::NERD)).color(rgb(palette.red))).absolute(width - 34.0 * s, 5.0 * s)
        .on_press(move |a: &mut App| a.reply_prompt(reject_id.clone(), None, true)));
    if p.question.is_some() && !p.responding {
        card = card.child(rune::text_input(&p.edit, font(13.0)).key("agent-prompt-answer").w(width - 28.0 * s)
            .placeholder("Type an answer or choose an option", rgb(palette.muted)).color(rgb(palette.fg))
            .on_edit(|a: &mut App| { let i = a.prompt_index().unwrap(); &mut a.composer.prompts.pending[i].edit })
            .on_input_change(|a: &mut App, _: &mut Tx| a.prompt_changed())
            .on_input_key(|a: &mut App, e: &KeyEvent, tx: &mut Tx| a.prompt_key(e) || crate::keys::shortcut(a, e, tx))
            .absolute(14.0 * s, 31.0 * s));
    }
    for (index, (label, description)) in rows.into_iter().enumerate().skip(first).take(visible) {
        let id = identity.clone();
        let row = el().w(width).h(row_h).fill(rgb(if index == selected { palette.hover } else { palette.bg }))
            .child(text(label).font(font(14.0)).color(rgb(palette.fg)).truncate().w(width - 28.0 * s).absolute(14.0 * s, 4.0 * s))
            .child(text(description).font(font(12.0)).color(rgb(palette.muted)).truncate().w(width - 28.0 * s).absolute(14.0 * s, 25.0 * s))
            .on_press(move |a: &mut App| a.reply_prompt(id.clone(), Some(index), false));
        card = card.child(row.absolute(0.0, 54.0 * s + (index - first) as f32 * row_h));
    }
    let hint = p.error.clone().unwrap_or_else(|| if p.responding { "sending…".into() } else { "↑↓ choose · enter answer · esc reject".into() });
    card = card.child(text(hint).font(font(12.0)).color(rgb(if p.error.is_some() { palette.red } else { palette.muted }))
        .truncate().w(width - 28.0 * s).absolute(14.0 * s, height - 22.0 * s));
    el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).child(card.absolute(x, (y - height - 6.0 * s).max(top)))
}