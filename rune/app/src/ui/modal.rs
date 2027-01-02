//! The universal modal (`shared/src/widgets/modal.rs`): a centered 560 pt card, 13 pt
//! corners, 18 pt padding, a 15 pt title with a close mark, 12 pt dim body lines on 19 pt, then
//! 32 pt action rows with their key hints. About uses it; confirmations and forms can too.

use super::theme::rgb;
use crate::app::App;
use rune::{Color, El, Key, KeyEvent, Tx, col, el, row, text};

const WIDTH: f32 = 560.0;
const RADIUS: f32 = 13.0;
const PAD: f32 = 18.0;
const TITLE: f32 = 15.0;
const BODY: f32 = 12.0;
const LINE_H: f32 = 19.0;
const ACTION: f32 = 13.0;
const ACTION_H: f32 = 32.0;

/// Mount directly on the shell. Reserve chrome on opposite edges equally so
/// it limits the size of large cards without moving their center.
pub(crate) fn layer(key: &'static str) -> El {
    col().key(key).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center()
}

pub(crate) fn available(app: &App, margin: f32) -> [f32; 2] {
    std::array::from_fn(|i| (app.window[i] - 2.0 * (app.dialog_insets[i] + margin)).max(1.0))
}

pub(crate) fn scroll_body(body: El) -> El {
    body.shrink().min_h(0.0).scroll(rune::ScrollSpec { stick_bottom: false })
}

const FAST_INVITE_PROMPT: &str = "Invite a collaborator with this link and your password:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Close,
    DeliveryPrimary,
    DeliveryDismiss,
    DiscardTab(u64),
    SaveTab(u64),
    /// Stop the server connection in progress.
    CancelConnect,
    /// Remove the server or system awaiting confirmation.
    ConfirmRemove,
    ConfirmFork,
    ForgetDevice,
    UnsyncOnly,
    UnsyncStable,
    CopyServerInvite,
    CopyDeviceInvite,
    ClosePairedFile,
    Workflow(crate::workflows::Operation),
}

pub struct Button {
    pub label: String,
    pub key: String,
    pub action: Action,
}

pub struct Modal {
    pub title: String,
    pub body: String,
    pub buttons: Vec<Button>,
    pub selected: usize,
}

impl Modal {
    pub(crate) const UNSYNC_RESTORE: &'static str = "Remove chats copied from other computers and restore synced settings and files where safe. Your local chats and the originals on other computers stay in place.";

    /// Separate opt-in to replace the application. Enter/Escape must default to
    /// cancelling, not restoring data or changing the installed version.
    pub(crate) fn unsync(keep_version: Action, return_to_stable: Action) -> Self {
        Self {
            title: "Unsync this computer?".into(),
            body: format!("{}\n\nReturning to stable also downloads the latest stable version and restarts Neoism after the restore succeeds. Save work in every window first.", Self::UNSYNC_RESTORE),
            buttons: vec![
                Button { label: "Unsync only · Keep nightly".into(), key: String::new(), action: keep_version },
                Button { label: "Unsync and return to stable".into(), key: String::new(), action: return_to_stable },
                Button { label: "Cancel".into(), key: "Esc".into(), action: Action::Close },
            ],
            selected: 2,
        }
    }

    pub fn fast_server_ready(name: &str, invite: &str) -> Self {
        Self { title: "Fast Server ready".into(),
            body: format!("{name}\n\n{FAST_INVITE_PROMPT}\n\n{invite}\n\nClick the link to copy the invite.\nStop hosting ends this temporary session; project files are kept."),
            buttons: vec![Button { label: "Copy invite".into(), key: "Enter".into(), action: Action::CopyServerInvite },
                Button { label: "Close".into(), key: "Esc".into(), action: Action::Close }], selected: 0 }
    }

    pub fn unsaved(tab: u64, title: &str, can_save: bool) -> Self {
        let mut buttons = vec![Button { label: "Keep editing".into(), key: "Esc".into(), action: Action::Close }];
        if can_save { buttons.push(Button { label: "Save and close".into(), key: String::new(), action: Action::SaveTab(tab) }); }
        buttons.push(Button { label: "Discard changes and close".into(), key: String::new(), action: Action::DiscardTab(tab) });
        Self { title: "Unsaved changes".into(), body: format!("{title} has changes that have not been saved."), buttons, selected: 0 }
    }

    /// A message with a single Close button.
    pub fn notice(title: &str, body: &str) -> Modal {
        Modal { title: title.into(), body: body.into(),
            buttons: vec![Button { label: "Close".into(), key: "Esc".into(), action: Action::Close }], selected: 0 }
    }

    /// "About Neoism": the release version and the commit this build came from.
    pub fn about() -> Modal {
        let manifest = include_str!("../../../../Cargo.toml");
        let version = manifest.split("[workspace.package]").nth(1)
            .and_then(|s| s.lines().find(|l| l.trim().starts_with("version =")))
            .and_then(|l| l.split('"').nth(1)).unwrap_or("dev");
        let commit = option_env!("GIT_HASH").unwrap_or("dev");
        Modal {
            title: "About Neoism".into(),
            body: format!("Neoism  v{version}\n\nA terminal-first workspace for code, notes,\nagents, and multiplayer editing.\n\nCommit\n{commit}"),
            buttons: vec![Button { label: "OK".into(), key: "Enter".into(), action: Action::Close }],
            selected: 0,
        }
    }
}

impl App {
    fn activate_modal_action(&mut self, action: Action, tx: &mut Tx) {
        if matches!(action, Action::CopyServerInvite | Action::CopyDeviceInvite) {
            let invite = if action == Action::CopyDeviceInvite { self.device_qr.clone() } else { self.server.ready_invite.clone() };
            if let Some(invite) = invite {
                if action == Action::CopyServerInvite { self.clipboard = Some(invite.clone()); }
                tx.copy(invite);
                if let Some(modal) = &mut self.modal {
                    if let Some(button) = modal.buttons.iter_mut().find(|b| b.action == action) { button.label = "Invite copied".into(); }
                }
            }
        } else { self.run_modal_action(action); }
    }

    pub fn run_modal_action(&mut self, action: Action) {
        self.modal = None;
        self.device_qr = None;
        self.device_invite = None;
        if action != Action::ForgetDevice { self.mobile_pairing.forgetting = None; }
        if action != Action::ConfirmFork { self.fork_confirmation = None; }
        match action {
            Action::DeliveryPrimary | Action::DeliveryDismiss => self.finish_delivery_sheet(action),
            Action::ConfirmFork => self.confirm_fork(),
            Action::Close => self.finish_delivery_sheet(Action::Close),
            Action::DiscardTab(id) => { if let Some(i) = self.tabs.iter().position(|t| t.id == id) { self.close_tab_now(i); } }
            Action::SaveTab(id) => self.save_and_close(id),
            Action::CancelConnect => self.cancel_connect(),
            Action::ConfirmRemove => self.confirm_remove(),
            Action::ForgetDevice => crate::shells::chat_first::forget_device(self),
            Action::UnsyncOnly | Action::UnsyncStable => self.begin_unsync(action == Action::UnsyncStable),
            Action::CopyServerInvite | Action::CopyDeviceInvite => {},
            Action::ClosePairedFile => {},
            Action::Workflow(operation) => self.confirm_workflow_operation(operation),
        }
    }

    /// Esc, the close mark or a click outside: a connection in progress is cancelled with it.
    pub fn dismiss_modal(&mut self) {
        self.finish_delivery_sheet(Action::Close);
        let cancels = self.modal.as_ref().is_some_and(|m| m.buttons.iter().any(|b| b.action == Action::CancelConnect));
        self.modal = None;
        self.device_qr = None;
        self.device_invite = None;
        self.server.confirm = None;
        self.fork_confirmation = None;
        self.mobile_pairing.forgetting = None;
        if cancels { self.cancel_connect(); }
    }

    pub fn modal_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(modal) = &mut self.modal else { return false };
        let count = modal.buttons.len().max(1);
        match event.key {
            Key::Escape => self.dismiss_modal(),
            Key::Up => modal.selected = (modal.selected + count - 1) % count,
            Key::Down | Key::Tab => modal.selected = (modal.selected + 1) % count,
            Key::Enter => {
                let action = modal.buttons.get(modal.selected).map_or(Action::Close, |b| b.action);
                self.activate_modal_action(action, tx);
            }
            _ => {}
        }
        true
    }
}

pub(crate) fn chat_view(app: &App, bottom: f32) -> El {
    let Some(m) = app.modal.as_ref().filter(|m| m.buttons.first().is_some_and(|b| b.action == Action::DeliveryPrimary)) else {
        return view(app);
    };
    let p = app.pal;
    let dark = crate::ui::theme::is_dark(p.bg);
    let blue = rgb(if dark { 0x53a9ff } else { 0x005cbc });
    let red = rgb(if dark { 0xff625b } else { 0xc51f1a });
    let surface = rgb(if dark { 0x222225 } else { 0xffffff });
    let mut sheet = col().key("delivery-sheet").w_full().max_w(420.0).gap(8.0);
    let mut options = col().w_full().fill(surface).radius(16.0).clip_rounded(16.0)
        .child(col().w_full().items_center().py(14.0).px(20.0).gap(5.0)
            .child(text(m.title.clone()).font(app.ty.sans(15.0, 600.0)).color(rgb(p.fg)))
            .child(text(m.body.clone()).wrap().font(app.ty.sans(13.0, 400.0)).color(rgb(if dark { 0xc2c2c7 } else { 0x55555a }))));
    for (i, button) in m.buttons.iter().enumerate() {
        let action = button.action;
        let cancel = action == Action::Close;
        let mut control = row().key(format!("delivery-action:{i}")).role("button").label(button.label.clone())
            .w_full().h((48.0 * app.ty.scale()).max(48.0)).center().cursor(rune::Cursor::Pointer)
            .fill(if m.selected == i && !cancel { rgb(p.hover) } else { surface }).hover(rgb(p.hover))
            .child(text(button.label.clone()).font(app.ty.sans(16.0, if cancel { 600.0 } else { 500.0 }))
                .color(if action == Action::DeliveryDismiss { red } else { blue }))
            .on_press(move |a: &mut App| if cancel { a.dismiss_modal(); } else { a.run_modal_action(action); });
        if cancel {
            control = control.radius(16.0);
            sheet = sheet.child(options).child(control);
            break;
        }
        options = options.child(el().w_full().h(0.5).fill(rgb(p.border))).child(control);
    }
    col().key("modal-scrim").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).items_center()
        .justify_end().px(12.0).pb(bottom + 12.0).fill(Color::BLACK.alpha(0.42))
        .on_press(|a: &mut App| a.dismiss_modal()).child(sheet.on_press(|_: &mut App| {}))
}

pub fn view(app: &App) -> El {
    let Some(modal) = &app.modal else { return el() };
    let p = app.pal;
    let s = app.ty.scale();
    let can_copy_invite = modal.buttons.iter().any(|b| b.action == Action::CopyServerInvite);
    let device_qr = modal.title == super::phone_share::QR_TITLE && app.device_qr.is_some();
    let qr_card = device_qr;
    let mut body = col().w_full().mt(10.0 * s);
    if device_qr && let Some(invite) = &app.device_qr {
        body = body.child(super::phone_share::qr_view(app, invite));
    }
    let paired_file = modal.buttons.iter().any(|b| b.action == Action::ClosePairedFile);
    if paired_file {
        body = body.child(col().key("paired-file-preview").w_full().h((app.window[1] * 0.55).max(60.0))
            .scroll(rune::ScrollSpec { stick_bottom: false })
            .child(text(modal.body.clone()).font(app.ty.sized(BODY).lh(LINE_H * s)).color(rgb(p.fg)).w_full().wrap()));
    }
    for line in modal.body.lines().filter(|_| !paired_file) {
        let invite = can_copy_invite && app.server.ready_invite.as_deref() == Some(line);
        if invite {
            body = body.child(el().w_full().min_h(LINE_H * s).center_y()
                .child(text(line.to_owned()).font(app.ty.sized(BODY).lh(LINE_H * s)).color(rgb(p.accent)).wrap().w_full())
                .on_press_tx(|a: &mut App, tx: &mut Tx| a.activate_modal_action(Action::CopyServerInvite, tx)));
            continue;
        }
        // A long line wraps inside the card (on the same 19 pt lines) instead of running out of it.
        body = body.child(el().w_full().min_h(LINE_H * s).center_y()
            .child(text(line.to_owned()).font(app.ty.sized(BODY).lh(LINE_H * s)).color(rgb(p.dim)).wrap().w_full()));
    }
    let mut actions = col().w_full().mt(14.0 * s).border_sides([1.0, 0.0, 0.0, 0.0], rgb(p.border)).pt(8.0 * s);
    for (index, button) in modal.buttons.iter().enumerate() {
        let selected = index == modal.selected;
        let action = button.action;
        let row = row().w_full().h(ACTION_H * s).px(10.0 * s).center_y().justify_between().radius(6.0 * s);
        let row = match action {
            Action::CopyDeviceInvite => row.key("copy-device-invite").label(button.label.clone()),
            Action::UnsyncOnly => row.key("unsync-only").label(button.label.clone()),
            Action::UnsyncStable => row.key("unsync-stable").label(button.label.clone()),
            _ => row,
        };
        actions = actions.child(row
            .fill(if selected { rgb(p.hover) } else { Color::TRANSPARENT })
            .child(text(button.label.clone()).font(app.ty.sized(ACTION)).color(rgb(p.fg)))
            .child(text(button.key.clone()).font(app.ty.sized(BODY)).color(rgb(p.muted)))
            .on_press_tx(move |a: &mut App, tx: &mut Tx| a.activate_modal_action(action, tx)));
    }
    let [w, h] = available(app, 8.0);
    let card = col().key("modal").w((WIDTH * s).min(w)).max_h(h).padding(PAD * s).radius(RADIUS * s)
        .fill(rgb(p.bg)).border(1.0, rgb(p.border))
        .on_press(|_: &mut App| {})
        .child(row().w_full().center_y().justify_between()
            .child(text(modal.title.clone()).font(app.ty.sized_bold(TITLE)).color(rgb(p.fg)))
            .child(el().w(24.0 * s).h(24.0 * s).center()
                .child(text("\u{00d7}").font(app.ty.sized(18.0)).color(rgb(p.muted)))
                .on_press(|a: &mut App| a.dismiss_modal())))
        .child(scroll_body(body.key("modal-body")))
        .child(actions.key("modal-actions"));
    layer("modal-scrim")
        .fill(if qr_card { Color::BLACK.alpha(0.5) } else { Color::TRANSPARENT })
        .on_press(|a: &mut App| a.dismiss_modal())
        .child(card)
}

/// Swallow keys while a modal is open (the caller routes them here first).
pub fn keys(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool { app.modal_key(event, tx) }
