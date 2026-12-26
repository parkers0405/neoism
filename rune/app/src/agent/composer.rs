//! The floating composer card, its chip row and path bar (`reference/09`), and the slash,
//! model and agent menus that open above it (`reference/10..13`).

use super::slash::Kind;
use crate::app::App;
use crate::tabs::TabKind;
use crate::ui::icon;
use crate::ui::theme::{glyph, rgb};
use rune::{Color, El, Tx, col, el, row, text};

/// The agent chip's colour (`agent_chip_accent`): Build red, Plan yellow, others the accent.
fn agent_accent(app: &App, label: &str) -> u32 {
    let p = app.pal;
    if label.eq_ignore_ascii_case("build") { p.red } else if label.eq_ignore_ascii_case("plan") { p.yellow } else { p.accent }
}

impl App {
    /// Ctrl+C clears the composer, or with nothing typed stops the running chat. Esc stops
    /// at once when work is queued, otherwise twice within a second. A selection still copies.
    pub fn composer_interrupt_key(&mut self, e: &rune::KeyEvent) -> bool {
        let i = self.active;
        let session = match &self.tabs[i].kind { TabKind::Agent { session: Some(id) } => Some(id.clone()), _ => None };
        let running = session.as_ref().is_some_and(|id| self.sessions.get(id).is_some_and(|s| s.streaming));
        if crate::keys::ctrl_letter(e) == Some('c') && !e.mods.shift {
            let draft = &self.tabs[i].draft;
            if draft.anchor != draft.focus || self.selection.copy.selected.is_some() { return false; }
            if !draft.text.is_empty() {
                let tab = self.tabs[i].id;
                self.tabs[i].draft.clear();
                self.tabs[i].pastes.clear();
                self.attach.pending.remove(&tab);
                self.clear_draft_attachment_images(tab);
                self.composer_changed();
                return true;
            }
            if let (true, Some(id)) = (running, &session) { self.stop(id); return true; }
            return false;
        }
        if e.key == rune::Key::Escape && running && !e.mods.ctrl && !e.mods.alt {
            if let Some(id) = &session { self.interrupt_like_escape(id); }
            return true;
        }
        false
    }

    fn interrupt_like_escape(&mut self, session: &str) {
        let now = std::time::Instant::now();
        let twice = self.esc_at.take().is_some_and(|at| now.duration_since(at) < std::time::Duration::from_secs(1));
        if twice || self.sessions.get(session).is_some_and(|s| s.queued_prompts > 0) {
            // Interrupt only the active run; the server hands off to the queued steer.
            self.stop(session);
        } else {
            self.esc_at = Some(now);
        }
    }

    fn chip_index(kind: Kind) -> usize { match kind { Kind::Agent => 0, Kind::Model => 1, _ => 2 } }

    /// Milliseconds into a chip's scramble, while it plays.
    pub fn chip_scramble_ms(&self, kind: Kind) -> Option<f32> {
        let (_, started) = &self.chip_scramble[Self::chip_index(kind)];
        let ms = ((self.tools.clock - started) * 1000.0) as f32;
        (ms >= 0.0 && ms < crate::ui::status::SCRAMBLE_MS).then_some(ms)
    }

    /// Start a chip's scramble when its value changes (the first value appears at rest).
    /// Returns whether one is playing.
    pub fn tick_chip_scramble(&mut self) -> bool {
        let now = self.tools.clock;
        let labels = [self.agent.clone(), self.model.clone(), self.effort.clone()];
        for (slot, label) in self.chip_scramble.iter_mut().zip(labels) {
            if slot.0 != label {
                let first = slot.0.is_empty();
                *slot = (label, if first { f64::NEG_INFINITY } else { now });
            }
        }
        let moving = [Kind::Agent, Kind::Model, Kind::Thinking].iter().any(|k| self.chip_scramble_ms(*k).is_some());
        // One more tick after the last scramble ends, so the chips are drawn at rest.
        moving | std::mem::replace(&mut self.chip_scramble_moving, moving)
    }
}

#[cfg(test)]
mod interrupt_tests {
    use super::*;

    #[test]
    fn reconnect_sends_wait_for_their_workspace_once_in_order() {
        use crate::daemon::Inbound;
        let mut app = App::new_surface(String::new(), true);
        app.load_fixture("chat", "Chat", "[]");
        app.composer.selection.model = "local/one".into();
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        app.apply(Inbound::Disconnected("wifi".into()));
        for text in ["one", "two"] {
            app.tabs[app.active].draft.replace_text(text);
            app.submit();
            assert!(app.active_tab().draft.text.is_empty());
            assert!(app.modal.is_none());
        }
        assert!(!app.agent_sent.borrow().iter().any(|m| m.contains("SubmitPrompt")));
        app.server.link.current = Some(crate::servers::Selection {
            endpoint: "wss://desk.example.ts.net/mobile-device/session".into(), ..Default::default()
        });
        app.apply(Inbound::Connected { again: true });
        app.apply(Inbound::Connected { again: true });
        let prompts: Vec<_> = app.agent_sent.borrow().iter().filter_map(|m| {
            let message: serde_json::Value = serde_json::from_str(m).ok()?;
            Some(message.get("SubmitPrompt")?["text"].as_str()?.to_owned())
        }).collect();
        assert_eq!(prompts, ["one", "two"]);
    }

    #[test]
    fn mobile_send_uses_desktop_steer_without_stopping_the_stream() {
        let mut app = App::new_surface(String::new(), true);
        app.load_fixture("busy", "Busy chat", "[]");
        app.composer.selection.model = "local/one".into();
        app.connection = crate::app::Connection::Connected;
        app.workspace_ready = true;
        app.sessions.get_mut("busy").unwrap().streaming = true;
        app.tabs[app.active].draft.replace_text("Follow up when finished");
        let mut rt = rune::Runtime::new(app, |a, _| composer(a, 390.0), (390.0, 300.0), rune::Env::default());
        rt.frame(0.0);
        let [x, y, w, h] = rt.elements().iter().find(|e| e.key.as_deref() == Some("composer-send")).unwrap().rect;
        rt.touch(1, rune::TouchPhase::Started, x + w / 2.0, y + h / 2.0, 0.0);
        rt.touch(1, rune::TouchPhase::Ended, x + w / 2.0, y + h / 2.0, 0.01);
        rt.frame(1.0 / 60.0);
        let sent = rt.state.agent_sent.borrow();
        let delivery = serde_json::to_value(neoism_protocol::agent::PromptDelivery::Steer).unwrap();
        assert!(sent.iter().filter_map(|message| serde_json::from_str::<serde_json::Value>(message).ok()).any(|message| {
            message["SubmitPrompt"]["delivery"] == delivery && message["SubmitPrompt"]["text"] == "Follow up when finished"
        }));
        assert!(!sent.iter().any(|message| message.contains("CancelInflight")));
        assert!(rt.state.active_tab().draft.text.is_empty());
    }

    #[test]
    fn mobile_stop_takes_one_tap_with_and_without_queued_steers() {
        for count in [0, 2] {
            let mut app = App::new_surface(String::new(), true);
            app.load_fixture("busy", "Busy chat", "[]");
            app.sessions.get_mut("busy").unwrap().streaming = true;
            app.apply_agent(neoism_protocol::agent::AgentServerMessage::QueueUpdate {
                session_id: "busy".into(), count, preview: None, started_at: None,
            });
            let mut rt = rune::Runtime::new(app, |a, _| composer(a, 390.0), (390.0, 300.0), rune::Env::default());
            rt.frame(0.0);
            let (x, y) = rt.find("composer-send").unwrap();
            rt.touch(1, rune::TouchPhase::Started, x, y, 0.0);
            rt.frame(1.0 / 60.0);
            rt.touch(1, rune::TouchPhase::Ended, x, y, 0.05);
            rt.frame(1.0 / 60.0);
            let sent = rt.state.agent_sent.borrow();
            assert_eq!(sent.iter().filter(|message| message.contains("CancelInflight")).count(), 1);
            assert_eq!(rt.state.sessions["busy"].queued_prompts, count);
        }
    }

    #[test]
    fn send_button_dispatches_goal_through_correlated_goal_admission() {
        let mut app = App::new();
        app.load_fixture("goal-click", "Goal", "[]");
        app.composer.selection.model = "local/one".into();
        app.tabs[app.active].draft.replace_text("/goal ship it");
        let mut rt = rune::Runtime::new(app, |a: &App, _: &mut rune::Cx<App>| composer(a, 700.0),
            (800.0, 400.0), rune::Env::new(true, 1.0));
        for _ in 0..120 { rt.frame(1.0 / 120.0); }
        let rect = rt.elements().iter().find(|element| element.key.as_deref() == Some("composer-send")).unwrap().rect;
        let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 120.0);
        let sent = rt.state.agent_sent.borrow();
        assert!(sent.iter().any(|message| message.contains("SubmitPrompt") && message.contains("/goal ship it")));
        assert!(!sent.iter().any(|message| message.contains("SlashCommand")));
    }

    #[test]
    fn one_escape_interrupts_the_run_without_clearing_its_queued_steers_or_draft() {
        use crate::daemon::{Daemon, Target};
        use std::time::Duration;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/session", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut socket = tungstenite::accept(tcp).unwrap();
            socket.read().unwrap(); // Hello
            socket.send(tungstenite::Message::text(r#"{"WorkspaceReply":{"request_id":0,"message":{"HelloAck":{}}}}"#)).unwrap();
            let request: serde_json::Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(request["Agent"]["message"], serde_json::json!({"CancelInflight": {"session_id": "steer"}}));
        });
        let mut app = App::new();
        app.load_fixture("steer", "Steering", "[]");
        app.sessions.get_mut("steer").unwrap().streaming = true;
        app.apply_agent(neoism_protocol::agent::AgentServerMessage::QueueUpdate {
            session_id: "steer".into(), count: 2, preview: None, started_at: None,
        });
        app.tabs[app.active].draft.text = "An unfinished draft".into();
        let (daemon, _inbox) = Daemon::start_to(Some(Target { url, ..Default::default() }), || {});
        app.daemon = Some(daemon);
        assert!(app.composer_interrupt_key(&rune::KeyEvent { key: rune::Key::Escape, mods: Default::default() }));
        assert_eq!(app.sessions["steer"].queued_prompts, 2);
        assert_eq!(app.active_tab().draft.text, "An unfinished draft");
        server.join().unwrap();
    }
}

fn pill_inset(app: &App) -> f32 {
    if cfg!(target_os = "ios") { 6.0 } else { (app.ty.size * 0.25).max(6.0) }
}

fn pill_height(app: &App) -> f32 {
    (app.ty.size * 1.6).max(44.0) + 2.0 * pill_inset(app)
}

/// The measured card still includes the old draft on the commit that clears it.
pub(super) fn empty_card_height(app: &App, tab: u64) -> f32 {
    use crate::shells::chat_first::InputBarStyle;
    let style = app.chat_chrome.input_bar_style;
    let footer = match style {
        InputBarStyle::SingleLine => 0.0,
        _ => app.rects.get(&format!("chat-composer-footer:{tab}")).map_or(0.0, |r| r[3])
            + if matches!(style, InputBarStyle::BelowInput) { 3.0 * app.ty.scale() } else { 0.0 },
    };
    pill_height(app) + footer
}

/// The floating composer card with its chip row and path bar (`reference/09`).
pub fn composer(app: &App, max_w: f32) -> El {
    let p = app.pal;
    let tab = app.active_tab();
    let tab_id = tab.id;
    let mobile_draft = app.chat_first && matches!(&tab.kind, TabKind::Agent { session: None });
    let compact = app.chat_first && !mobile_draft;
    let desktop_chat = app.chat_first && !cfg!(target_os = "ios");
    // The original block extends past the insertion point, including at the end of a wrapped line.
    let cursor_room = if desktop_chat { (app.ty.chat_composer().size * 0.6).max(2.0) } else { 0.0 };
    let streaming = !app.has_prompt() && matches!(&tab.kind, TabKind::Agent { session: Some(id) } if app.sessions.get(id).is_some_and(|s| s.streaming));
    let input = rune::text_input(&tab.draft, app.ty.chat_composer());
    let input = if app.chat_first { input.touch_edit_menu() } else { input }
        // Keys through this field (list arrows, wheel-free navigation) commit animated: without
        // it Rune lands every change in the commit at once, cutting the slides mid-list.
        .animate_edit_layout()
        .key(format!("composer:{}", tab.id))
        .caret(if app.chat_first && !desktop_chat { rgb(p.fg) } else { Color::TRANSPARENT }, crate::ui::cursor::selection(app))
        .placeholder(if app.is_neo() { format!("Message {}", app.neo_lights.name) } else { "Ask anything".into() }, rgb(p.dim))
        .color(rgb(p.fg)).w_full().min_h(if desktop_chat { (app.ty.size * 1.6).max(26.0) } else { 26.0 })
        .pill_colors(rgb(p.blue).alpha(0.2), Some(rgb(p.blue)))
        .on_layout(move |s: &mut App, rect| {
            if s.chat_first && !cfg!(target_os = "ios") { s.rects.insert(format!("composer:{tab_id}"), rect); }
        })
        .on_edit(move |s: &mut App| { s.select_tab(tab_id); s.composer_edit() })
        .on_input_change(move |s: &mut App, tx: &mut Tx| {
            s.select_tab(tab_id);
            if !s.pending_prompt_changed() {
                let slash_open = |s: &App| s.composer.picker.as_ref().is_some_and(|p| p.kind == Kind::Slash);
                let was_open = slash_open(s);
                s.composer_changed();
                if s.chat_first && was_open != slash_open(s) { tx.animated(); }
            }
        })
        .on_input_key(move |s: &mut App, e: &rune::KeyEvent, tx: &mut Tx| { s.select_tab(tab_id); s.image_preview_key(e, tx) || s.agent_composer_key(e, tx) || s.timeline_jump_key(e, tx) || s.composer_interrupt_key(e) || crate::keys::shortcut(s, e, tx) })
        .on_input_paste(move |s: &mut App, content: &rune::ClipboardContent, _: &mut Tx| { s.select_tab(tab_id); s.paste_composer(content) })
        .on_submit(move |s: &mut App, tx: &mut Tx| { s.select_tab(tab_id); if !s.submit_pending_prompt() && !s.submit_command(tx) { s.submit(); } });
    // Keep the provider name on the chip unless the composer is in a narrow pane.
    let cs = app.ty.scale();
    let card_key = format!("composer-card:{tab_id}");
    let card_width = app.rects.get(&card_key).map_or(max_w, |r| r[2]);
    let model_label = match app.model.split_once('/') {
        Some(_) if card_width < 320.0 * cs => app.model.rsplit('/').next().unwrap_or(&app.model).to_owned(),
        Some((provider, model)) => {
            let name = app.composer.providers.iter().find(|p| p.id.eq_ignore_ascii_case(provider) && !p.name.is_empty())
                .map_or(provider, |p| p.name.as_str());
            format!("{name}/{model}")
        }
        None => app.model.clone(),
    };
    let model = row().key("composer-model").label("Choose model").h(if app.chat_first { 44.0 } else { 30.0 * cs }).gap(7.0 * cs).center_y().shrink()
        .px(if mobile_draft { 8.0 } else { 0.0 }).radius(8.0).hover(rgb(p.hover))
        .child(super::slash::provider_mark(app, 14.0 * cs))
        .child(text(model_label).font(app.ty.sans(13.5, 500.0)).color(rgb(p.fg)).truncate().shrink())
        .child(icon(app, glyph::CHEVRON_DOWN, 0.45, rgb(p.muted)))
        .on_press(move |s: &mut App| {
            s.select_tab(tab_id);
            s.mobile_composer_menu = false;
            if s.composer.picker.as_ref().is_some_and(|picker| picker.kind == Kind::Model) { s.close_prompt_picker(); } else { s.open_selection(Kind::Model); }
        });
    let send_size = if app.chat_first { 44.0 } else { 36.0 };
    let has_draft = !tab.draft.text.trim().is_empty();
    let stop = streaming && !(app.chat_first && has_draft);
    let highlighted = streaming || (app.chat_first && has_draft);
    let send_icon_scale = if app.chat_first { 0.9_f32.min(20.0 / app.ty.size) } else { 0.9 };
    let send = el().key("composer-send").label(if stop { "Stop response" } else if streaming { "Queue message" } else { "Send message" })
        .preserve_focus_on_press(cfg!(target_os = "ios"))
        .w(send_size).h(send_size).radius(if compact { 22.0 } else { 8.0 }).center()
        .fill(if highlighted { rgb(p.fg) } else { rgb(p.muted).alpha(0.6) })
        .child(icon(app, if stop { glyph::STOP } else { glyph::ARROW_UP }, send_icon_scale, if highlighted { rgb(p.bg) } else { rgb(p.fg) }))
        .on_press_tx(move |s: &mut App, tx: &mut Tx| {
            s.select_tab(tab_id);
            if stop {
                if let Some(id) = s.active_session()
                    && s.sessions.get(&id).is_some_and(|session| session.streaming)
                {
                    s.stop(&id);
                }
                return;
            }
            #[cfg(target_os = "ios")]
            tx.blur();
            if s.submit_pending_prompt() { return; }
            if !s.submit_command(tx) { s.submit(); }
        });
    let attach = el().key("composer-attach").label(if app.chat_first { "Attach a photo" } else { "Attach an image or PDF" }).w(send_size).h(send_size).radius(8.0).center()
        .fill(if app.composer_attach_hover == Some(tab_id) { rgb(p.hover) } else { rgb(p.hover).alpha(0.0) })
        .child(icon(app, glyph::PLUS, 1.5, rgb(if app.composer_attach_hover == Some(tab_id) { p.fg } else { p.dim })))
        .on_hover_change(move |s: &mut App, inside: bool, _: &mut Tx| {
            if inside { s.composer_attach_hover = Some(tab_id); } else if s.composer_attach_hover == Some(tab_id) { s.composer_attach_hover = None; }
        })
        .on_press_tx(move |s: &mut App, tx| {
            s.select_tab(tab_id);
            if s.chat_first { crate::mobile_photo::choose(s, tx); } else { s.request_attach(); }
        });
    let plus = || el().key("mobile-composer-options").label("Add photo").w(44.0).h(44.0).radius(22.0).center().hover(rgb(p.hover))
        .child(text("+").font(rune::TextStyle::new((25.0 * cs).min(30.0), 400.0)).color(rgb(p.fg)))
        .on_press(|a: &mut App| {
            a.close_prompt_picker();
            a.tabs[a.active].draft.focused = false;
            a.mobile_composer_menu = !a.mobile_composer_menu;
        });
    let mic = || -> Option<El> {
        #[cfg(target_os = "ios")]
        if app.chat_first {
            return Some(el().key("composer-mic").role("button").label("Dictate message")
                .preserve_focus_on_press(true)
                .w(44.0).h(44.0).radius(22.0).center().hover(rgb(p.hover))
                .child(text("\u{f036c}").font(app.ty.icon_sized(17.0)).color(rgb(p.dim)))
                .on_press_tx(move |a: &mut App, tx| crate::mobile_dictation::start(a, tab_id, tx)));
        }
        None
    };
    let recording = app.mobile_dictation.as_ref().and_then(|d| d.bar(app));
    let bar = if let Some(recording) = recording { recording } else if compact {
        use crate::shells::chat_first::InputBarStyle;
        let inset = pill_inset(app);
        let single_line_height = pill_height(app);
        let style = app.chat_chrome.input_bar_style;
        let buttons_below = matches!(style, InputBarStyle::UnifiedSendBelow | InputBarStyle::OutlinedSendBelow);
        let (send_in_input, send_in_footer) = if buttons_below { (None, Some(send)) } else { (Some(send), None) };
        let chrome = |body: El| body.radius(single_line_height / 2.0)
            .backdrop_blur(10.0).fill(rgb(p.bg).mix(rgb(p.surface), 0.42).alpha(0.78))
            .border(1.0, rgb(p.fg).alpha(0.13)).shadow(3.0, 14.0, Color::BLACK.alpha(0.14));
        let input_row = row().key("composer-pill").min_h(single_line_height).w_full().px(inset).py(inset).gap(inset).center_y()
            .child_opt((!buttons_below).then(plus))
            .child(rune::auto_grow(input, 1, 6).w(0.0).grow(1.0).min_w(0.0).mr(cursor_room)
                .ml(if buttons_below { 12.0 * cs } else { 0.0 }))
            .child_opt(mic())
            .child_opt(send_in_input);
        match style {
            InputBarStyle::SingleLine => chrome(input_row),
            InputBarStyle::BelowInput => col().w_full().gap(3.0 * cs).child(chrome(input_row))
                .child(crate::shells::chat_first::composer_footer(app, None, None)),
            InputBarStyle::Unified | InputBarStyle::Outlined | InputBarStyle::UnifiedSendBelow | InputBarStyle::OutlinedSendBelow => {
                let input_row = if matches!(style, InputBarStyle::Outlined | InputBarStyle::OutlinedSendBelow) {
                    input_row.radius(single_line_height / 2.0).border(1.0, rgb(p.fg).alpha(0.13))
                } else { input_row };
                chrome(col().key("composer-pill-with-footer").w_full().child(input_row)
                    .child(crate::shells::chat_first::composer_footer(app, buttons_below.then(|| plus().w(40.0).h(36.0)), send_in_footer)))
            }
        }
    } else {
        col().w_full().gap(if mobile_draft { 8.0 } else { 22.0 })
            .child(if mobile_draft { col().w_full().pr(cursor_room).child(input.min_h((app.ty.size * 1.6).max(52.0))) } else { input })
            .child(row().key("composer-chip-row").w_full().gap(6.0).center_y()
                .child(if mobile_draft { plus() } else { attach }.ml(-8.0)).child(el().grow(1.0)).child(model.mr(8.0)).child_opt(mic()).child(send))
    };
    // Where this tab's card is. The card's own key is shared by every tab and workspace, so it
    // stays one element and Rune reports its rect only when it moves: a tab or workspace whose
    // card lands where the last one was never heard its bounds (`select_workspace` drops them),
    // and the caret clip shrank to the bare text line, cutting the glass block's top and bottom.
    // This unpainted probe fills the card and is keyed per tab, so it reports on mount.
    let bounds = el().key(format!("composer-card-bounds:{tab_id}")).absolute(0.0, 0.0).w_full().h_full()
        .on_layout(move |s: &mut App, r: [f32; 4]| { s.rects.insert(card_key.clone(), r); });
    let card = col().key("agent-input-card").w_full().child(bounds)
        .on_drop_files(move |s: &mut App, files: &[std::path::PathBuf], _: &mut Tx| {
            s.select_tab(tab_id);
            s.attach_images(files);
        });
    let card = if compact { card.gap(6.0) } else if mobile_draft {
        card.radius(18.0).fill(rgb(p.bg)).border(1.0, rgb(p.border)).px(14.0).pt(14.0).pb(8.0).gap(8.0)
    } else {
        card.radius(18.0).fill(rgb(p.bg)).border(1.0, rgb(p.border)).px(20.0).pt(16.0).pb(12.0).gap(22.0).child(stars(app, tab_id))
    };
    let card = card
        // Attached images ride at the top of the card, over the text.
        .child_opt(super::attach::composer_strip(app, tab_id))
        .child(bar);
    let footer = row().key("composer-footer").grow(1.0).shrink().h(32.0).px(18.0).center_y().justify_between()
        .fill(rgb(p.surface).alpha(0.7)).corners([0.0, 0.0, 12.0, 12.0])
        .child(row().gap(10.0).center_y()
            .child(icon(app, glyph::FOLDER, 0.85, rgb(p.dim)))
            .child(text(format!("{}/", app.display_cwd())).font(app.ty.small()).color(rgb(p.fg)).truncate().shrink()).shrink())
        // The context label appears once a conversation reports usage; the group lands at once
        // so `/ commands` never slides to make room for it.
        .child(row().key("composer-footer-right").gap(10.0).center_y().instant_changes()
            .child_opt(app.context_label().map(|label| el().key("context").h(24.0).px(8.0).mr(10.0).radius(6.0).center().hover(rgb(p.fg).alpha(0.1)).cursor(rune::Cursor::Pointer)
                .child(text(label).font(app.ty.small()).color(rgb(p.muted)))
                .on_press(|a: &mut App| a.toggle_context_panel())))
            .child(text("/").key("slash").font(app.ty.small()).color(rgb(p.fg)))
            .child(text("commands").key("commands").font(app.ty.small()).color(rgb(p.muted))));
    // "Replying to …": a strip tucked behind the card's top edge, with a way out of it.
    let session = match &app.active_tab().kind { TabKind::Agent { session: Some(id) } => Some(id.as_str()), _ => None };
    let replying = app.reply_to.as_ref().filter(|(reply, _)| Some(reply.as_str()) == session).map(|(_, quoted)| {
        row().key("composer-reply").h(40.0).mx(22.0).mb(-10.0).pb(10.0).px(14.0).gap(10.0).center_y().clip_rounded(14.0)
            .fill(rgb(p.bg).mix(rgb(p.surface), 0.5)).corners([14.0, 14.0, 0.0, 0.0]).border(1.0, rgb(p.border))
            .child(text(crate::ui::theme::glyph::REPLY).font(app.ty.icon_sized(13.0)).color(rgb(p.muted)))
            .child(text("Replying to").font(app.ty.sans(13.0, 500.0)).color(rgb(p.fg)))
            .child(el().grow(1.0).shrink().min_w(0.0).child(text(quoted.clone()).font(app.ty.sans(13.0, 400.0)).color(rgb(p.muted)).truncate().w_full()))
            .child(el().key("composer-reply-close").w(22.0).h(22.0).radius(6.0).center().hover(rgb(p.fg).alpha(0.1))
                .child(text("\u{f0156}").font(app.ty.icon_sized(13.0)).color(rgb(p.dim)))
                .on_press(|a: &mut App| a.reply_to = None))
    });
    let column = col().w_full().max_w(max_w).child_opt(replying).child(card);
    if mobile_draft {
        column.child(row().w_full().px(12.0).child(row().w_full().h(36.0).px(10.0).gap(8.0).center_y()
            .fill(rgb(p.surface).alpha(0.7)).corners([0.0, 0.0, 12.0, 12.0])
            .child(row().key("mobile-composer-folder").label("Choose a folder").h_full().px(4.0).gap(8.0).center_y().radius(6.0).hover(rgb(p.hover))
                .on_layout(|a: &mut App, rect| { a.rects.insert("mobile-composer-folder".into(), rect); })
                .grow(1.0).shrink().min_w(0.0)
                .child(icon(app, glyph::FOLDER, 0.85, rgb(p.dim)))
                .child(text(app.new_chat_folder_label()).font(app.ty.small()).color(rgb(p.fg)).truncate().shrink())
                .on_press(|a: &mut App| {
                    a.close_prompt_picker();
                    a.mobile_composer_menu = false;
                    a.tabs[a.active].draft.focused = false;
                    a.open_composer_project_menu();
                }))
            .child(el().label("Agent commands").h_full().px(4.0).center().hover(rgb(p.hover))
                .child(text("/ commands").font(app.ty.small()).color(rgb(p.dim)))
                .on_press(App::open_mobile_commands))))
    } else if compact || app.composer.hints_hidden { column } else { column.child(row().w_full().px(28.0).child(footer)) }
}

pub(crate) fn mobile_menu(app: &App) -> El {
    let Some([x, y, _, _]) = app.rects.get(&format!("composer-card:{}", app.active_tab().id)).copied() else { return el() };
    let p = app.pal;
    let panel = col().key("mobile-composer-menu").w((app.window[0] - 28.0).min(176.0)).padding(5.0).radius(14.0)
        .transition(super::slash::composer_transition(app.ty.scale()))
        .backdrop_blur(14.0).fill(rgb(p.bg).alpha(0.96)).border(1.0, rgb(p.border)).shadow(4.0, 20.0, Color::BLACK.alpha(0.22))
        .on_press(|_: &mut App| {})
        .child(row().key("mobile-composer-photo").label("Photo").w_full().h(44.0).px(12.0).gap(9.0).center_y().radius(9.0).hover(rgb(p.hover))
            .child(text("\u{f02e9}").font(app.ty.icon_sized(17.0)).color(rgb(p.dim)))
            .child(text("Photo").font(app.ty.sans(14.0, 550.0)).color(rgb(p.fg)))
            .on_press_tx(|a: &mut App, tx| { a.mobile_composer_menu = false; crate::mobile_photo::choose(a, tx); }));
    let offset = 62.0;
    #[cfg(target_os = "ios")]
    let (panel, offset) = if crate::mobile_photo::camera_phone() {
        let camera = row().key("mobile-composer-camera").label("Take Photo").w_full().h(44.0).px(12.0).gap(9.0).center_y().radius(9.0).hover(rgb(p.hover))
            .child(text("\u{f0100}").font(app.ty.icon_sized(17.0)).color(rgb(p.dim)))
            .child(text("Take Photo").font(app.ty.sans(14.0, 550.0)).color(rgb(p.fg)))
            .on_press(crate::mobile_photo::take_photo);
        (panel.child(camera), offset + 44.0)
    } else { (panel, offset) };
    el().key("mobile-composer-menu-scrim").transition(rune::Transition::none()).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .on_press(|a: &mut App| a.mobile_composer_menu = false)
        .child(panel.absolute(x, (y - offset).max(0.0)))
}

/// Faint stars inside the composer card: spread over the card's own size (and clipped to its
/// corners), each twinkling on one of a few shared phases (`App::tick_stars`), so the field
/// sparkles without re-running a view.
fn stars(app: &App, tab_id: u64) -> El {
    let p = app.pal;
    let [_, _, w, h] = app.rects.get(&format!("composer-card:{tab_id}")).copied().unwrap_or([0.0, 0.0, 820.0, 112.0]);
    let (w, h) = ((w - 8.0).max(40.0), (h - 8.0).max(24.0));
    let mut layer = el().key("composer-stars").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).clip_rounded(18.0);
    let mut seed: u32 = 0x9e37_79b9;
    // About one star per 1,900 square points, as the reference card has.
    let count = ((w * h / 1900.0) as usize).clamp(18, 72);
    for i in 0..count {
        seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5;
        let x = (seed % 1000) as f32 / 1000.0;
        let y = ((seed >> 10) % 1000) as f32 / 1000.0;
        let size = if i % 7 == 0 { 2.0 } else { 1.2 };
        layer = layer.child(el().w(size).h(size).radius(size / 2.0).fill(rgb(p.fg).alpha(if i % 7 == 0 { 0.85 } else { 0.6 }))
            .absolute(4.0 + x * w, 4.0 + y * h).live_opacity(&app.star_twinkle[i % app.star_twinkle.len()]));
    }
    layer
}

impl App {
    /// Step the stars' twinkle: each phase swells and fades on its own period, with a brief
    /// bright glint near its peak. Returns whether an input bar is on screen to sparkle.
    pub(crate) fn tick_stars(&self, clock: f64) -> bool {
        let showing = self.layout.panes().iter().filter_map(|pane| pane.active_tab())
            .any(|id| self.tabs.iter().any(|t| t.id == id && matches!(t.kind, TabKind::Agent { .. })));
        if !showing { return false; }
        for (i, phase) in self.star_twinkle.iter().enumerate() {
            let t = clock as f32 * (0.55 + 0.17 * i as f32) + i as f32 * 1.9;
            let swell = 0.5 + 0.5 * t.sin();
            let glint = (0.5 + 0.5 * (t * 2.3 + 0.7).sin()).powi(8);
            phase.set((0.22 + 0.48 * swell + 0.55 * glint).min(1.0));
        }
        true
    }
}

/// What floats over the agent pane: the picker card above the composer, and a playing skit.
pub fn overlay(app: &App, safe_area: [f32; 4]) -> El {
    el().key("agent-overlay").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(super::slash::effect_layer(app))
        .child(if app.has_prompt() { super::prompts::card(app) } else { super::slash::picker_card(app, safe_area) })
        .child(super::attach::preview(app, safe_area))
        // The chat-first shell draws the reader over its whole root instead.
}

impl App {
    /// The footer's context reading (`context-usage.ts`): the newest usage with tokens, as
    /// `14.5k (2%)` against the session's window, else the catalog's, else the usage's own.
    pub fn context_label(&self) -> Option<String> {
        let TabKind::Agent { session: Some(id) } = &self.active_tab().kind else { return None };
        let session = self.sessions.get(id)?;
        let usage = session.messages.iter().rev().filter_map(|m| m.usage.as_ref()).find(|u| u.input > 0 || u.output > 0 || u.total > 0)?;
        let total = if usage.total > 0 { usage.total } else { usage.input + usage.output };
        let model = self.composer.selection.model.to_lowercase();
        let limit = session.context_limit.filter(|l| *l > 0)
            .or_else(|| self.composer.context_limit(&model).filter(|l| *l > 0))
            .or(usage.context_limit.filter(|l| *l > 0));
        let count = match total {
            n if n >= 1_000_000 => format!("{:.1}m", n as f64 / 1_000_000.0),
            n if n >= 10_000 => format!("{:.1}k", n as f64 / 1000.0),
            n => n.to_string(),
        };
        Some(match limit {
            Some(limit) if (total as f64) < limit as f64 / 100.0 => format!("{count} (<1%)"),
            Some(limit) => format!("{count} ({:.0}%)", total as f64 / limit as f64 * 100.0),
            None => count,
        })
    }
}

trait ChildOpt {
    fn child_opt(self, child: Option<El>) -> Self;
}

impl ChildOpt for El {
    fn child_opt(self, child: Option<El>) -> El {
        match child { Some(c) => self.child(c), None => self }
    }
}
