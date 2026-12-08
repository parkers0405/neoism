//! Desktop device pairing and native QR artwork.

use super::{feather, modal::Modal, theme::rgb};
use crate::{app::App, servers};
use rune::{El, Pixels, Tx, el, row, text};
use std::time::{Duration, Instant};

pub fn button(app: &App, height: f32) -> El {
    let p = app.pal;
    row().key("workspace-phone-share").label("Pair a phone")
        .help("Pair a phone").w(34.0).h(height).center().radius(6.0).hover(rgb(p.hover))
        .child(feather::view(app, feather::Icon::QrCode, 15.0, p.accent))
        .on_press(open)
}

pub(crate) fn open(app: &mut App) {
    open_default_with(app, crate::daemon::quick_invite_target);
}

fn open_default_with(app: &mut App, local: impl FnOnce() -> Result<(url::Url, String), String>) {
    if cfg!(target_os = "ios") || app.server.link.current.is_some() || app.server.connecting().is_some() {
        open_with(app, local);
        return;
    }
    open_scoped_with(app, false, local);
}

pub(super) fn advanced(app: &mut App) {
    if cfg!(target_os = "ios") || app.server.link.current.is_some() || app.server.connecting().is_some() { return; }
    use super::modal::{Action, Button};
    let button = |label: &str, action| Button { label: label.into(), key: String::new(), action };
    let mut buttons = vec![button("Chat only", Action::PairChatOnly)];
    if crate::startup::absolute(&app.cwd) { buttons.push(button("Share current folder", Action::PairFolder)); }
    buttons.push(button("Share entire system", Action::PairSystem));
    buttons.push(button("Cancel", Action::Close));
    app.modal = Some(Modal { title: "Advanced pairing".into(),
        body: format!("Choose what an added device can browse.\n\nCurrent folder: {}\n\nEntire system starts at the filesystem root (current drive on Windows) and includes sensitive files your account can read. Files are read-only.", app.cwd),
        buttons, selected: 0 });
}

pub(crate) struct PendingInvite {
    reply: crate::device_pair::Reply<InviteReply>,
    copy: bool,
    scoped: bool,
}

impl PendingInvite {
    pub(crate) fn copies_link(&self) -> bool { self.copy }
}

fn request_invite(app: &mut App, endpoint: url::Url, token: String, copy: bool, body: serde_json::Value) {
    let scoped = body.get("file_scope").is_some();
    let reply = crate::device_pair::request(endpoint, body, Some(token), None, app.waker.clone());
    app.device_invite = Some(PendingInvite { reply, copy, scoped });
}

pub(crate) fn copy_link(app: &mut App) {
    if cfg!(target_os = "ios") || app.device_invite.is_some() || app.pairing_copy.is_some()
        || app.server.link.current.is_some() || app.server.connecting().is_some() { return; }
    match crate::daemon::quick_invite_target() {
        Ok((endpoint, token)) => request_invite(app, endpoint, token, true, serde_json::json!({})),
        Err(error) => {
            app.mobile_pairing.devices = false;
            app.modal = Some(Modal::notice("Pairing unavailable", &error));
        }
    }
}

fn open_with(app: &mut App, local: impl FnOnce() -> Result<(url::Url, String), String>) {
    if cfg!(target_os = "ios") { return; }
    if app.server.connecting().is_some() {
        app.modal = Some(Modal::notice("Open on phone", "Wait for the current server connection to finish, then try again."));
        return;
    }
    if let Some(server) = &app.server.link.current {
        // Only an owned, running Fast Server can issue a new display of its invite.
        app.modal = Some(if server.temporary && server.hosted {
            match servers::invite(&server.id) {
                Ok(invite) => {
                    let modal = Modal::fast_server_ready(&server.name, &invite);
                    app.server.ready_invite = Some(invite);
                    modal
                }
                Err(error) => Modal::notice("Invite unavailable", &error),
            }
        } else {
            Modal::notice("Open on phone", "This workspace is on another server. Open a local project to host it, or ask the host for their Fast Server invite.")
        });
        return;
    }

    app.modal = Some(match local() {
        Ok((endpoint, token)) => {
            request_invite(app, endpoint, token, false, serde_json::json!({}));
            Modal::notice("Pair a phone", "Generating a one-time code…")
        }
        Err(error) => Modal::notice("Pairing unavailable", &error),
    });
}

pub(super) fn open_scoped(app: &mut App, system: bool) {
    open_scoped_with(app, system, crate::daemon::quick_invite_target);
}

fn open_scoped_with(app: &mut App, system: bool, local: impl FnOnce() -> Result<(url::Url, String), String>) {
    if cfg!(target_os = "ios") || app.server.link.current.is_some() || app.server.connecting().is_some() { return; }
    let root = if system && !cfg!(windows) { Some(std::path::Path::new("/")) }
        else if system { std::path::Path::new(&app.cwd).ancestors().last() }
        else { Some(std::path::Path::new(&app.cwd)) };
    let Some(path) = root.filter(|p| p.is_absolute()).and_then(|p| p.to_str()) else {
        app.modal = Some(Modal::notice("Pairing unavailable", "Open a local folder first."));
        return;
    };
    let body = serde_json::json!({"file_scope": {"kind": if system { "system" } else { "directory" }, "path": path}});
    let generating = Modal::notice("Pair a phone", &format!("Generating a one-time code…\n\nRead-only files: {path}"));
    app.device_qr = None;
    app.modal = Some(match local() {
        Ok((endpoint, token)) => {
            request_invite(app, endpoint, token, false, body);
            generating
        }
        Err(error) => Modal::notice("Pairing unavailable", &error),
    });
}

pub(super) fn open_chat_only(app: &mut App) { open_with(app, crate::daemon::quick_invite_target); }

#[derive(serde::Deserialize)]
pub(crate) struct InviteReply {
    invite: String,
    #[serde(default)]
    file_scope_granted: bool,
}

pub(super) const QR_TITLE: &str = "Pair this computer";

fn invite_with_profile(app: &App, invite: String) -> String {
    let profile = crate::device_pair::ChatProfile { author: app.local_name.clone(), gold: app.orbs.uses_gold(&app.local_name) };
    let profiled = crate::device_pair::with_profile(&invite, &profile)
        .filter(|qr| qrcode::QrCode::new(qr.as_bytes()).is_ok());
    profiled.unwrap_or(invite)
}

pub(crate) fn ready(app: &mut App, invite: String) -> Modal {
    app.device_qr = Some(invite_with_profile(app, invite));
    let mut modal = Modal::notice(QR_TITLE, "");
    modal.buttons.insert(0, super::modal::Button { label: "Copy pairing link".into(), key: "Enter".into(), action: super::modal::Action::CopyDeviceInvite });
    modal.buttons.insert(1, super::modal::Button { label: "Advanced sharing…".into(), key: String::new(), action: super::modal::Action::PairAdvanced });
    modal
}

pub(crate) fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let result = app.device_invite.as_ref().and_then(|pending| pending.reply.lock().unwrap().take().map(|result| (pending.copy, pending.scoped, result)));
    let mut changed = result.is_some();
    if let Some((copy, scoped, result)) = result {
        app.device_invite = None;
        if copy || app.modal.as_ref().is_some_and(|m| m.title == "Pair a phone") {
            match result {
                Ok(reply) if scoped && !reply.file_scope_granted => {
                    app.modal = Some(Modal::notice("Pairing unavailable", "The host daemon did not grant file access. Update the daemon before sharing files."));
                }
                Ok(reply) if crate::device_pair::parse(&reply.invite).is_ok_and(|i| i.scan_only) => {
                    if copy {
                        app.pairing_copy = Some(tx.copy_secret(invite_with_profile(app, reply.invite), Duration::from_secs(60)));
                    } else { app.modal = Some(ready(app, reply.invite)); }
                }
                result => {
                    app.mobile_pairing.devices = false;
                    let error = result.err().unwrap_or_else(|| "The local daemon returned an invalid device invite.".into());
                    app.modal = Some(Modal::notice("Pairing unavailable", &error));
                }
            }
        }
    }
    if let Some(state) = app.pairing_copy.as_ref().map(rune::SecretCopy::state) {
        match state {
            rune::SecretState::Pending => tx.wake_after(Duration::from_millis(30)),
            state => {
                app.pairing_copy = None;
                changed = true;
                if state == rune::SecretState::Holding {
                    app.pairing_copied_until = Some(Instant::now() + Duration::from_secs(2));
                } else if let rune::SecretState::Failed(error) = state {
                    app.mobile_pairing.devices = false;
                    app.modal = Some(Modal::notice("Could not copy pairing link", &error));
                }
            }
        }
    }
    if let Some(until) = app.pairing_copied_until {
        if let Some(left) = until.checked_duration_since(Instant::now()) { tx.wake_after(left); }
        else { app.pairing_copied_until = None; changed = true; }
    }
    changed
}

pub(crate) fn copy_toast(app: &App) -> Option<El> {
    app.pairing_copied_until?;
    let p = app.pal;
    Some(el().key("pairing-copy-toast").pin(Some(0.0), None, Some(0.0), Some(22.0)).center()
        .child(row().px(13.0).h(34.0).center_y().radius(9.0).fill(rgb(p.bg)).border(1.0, rgb(p.border))
            .shadow(3.0, 12.0, rune::Color::BLACK.alpha(0.16))
            .child(text("Pairing link copied").font(app.ty.sans(13.0, 550.0)).color(rgb(p.fg)))))
}

const QUIET: usize = 4;
const PIXELS_PER_MODULE: usize = 8;

fn qr_bitmap(invite: &str) -> Option<(u32, Vec<u8>)> {
    let code = qrcode::QrCode::new(invite.as_bytes()).ok()?;
    let modules = code.width();
    let side = (modules + 2 * QUIET) * PIXELS_PER_MODULE;
    // Opaque black-and-white QR, including the standard four-module quiet zone. Render whole
    // modules into one texture so Rune needn't lay out or paint hundreds of individual cells.
    let mut rgba = vec![255; side * side * 4];
    for (index, color) in code.into_colors().into_iter().enumerate() {
        if color != qrcode::Color::Dark { continue; }
        let x = (index % modules + QUIET) * PIXELS_PER_MODULE;
        let y = (index / modules + QUIET) * PIXELS_PER_MODULE;
        for dy in 0..PIXELS_PER_MODULE {
            let start = ((y + dy) * side + x) * 4;
            for pixel in rgba[start..start + PIXELS_PER_MODULE * 4].chunks_exact_mut(4) {
                pixel[..3].fill(0);
            }
        }
    }
    Some((side as u32, rgba))
}

pub fn qr_view(app: &App, invite: &str) -> El {
    let s = app.ty.scale();
    // Leave room for the instructions and controls. A QR-pinned CA can need over 100 modules.
    let device = crate::device_pair::is_device_link(invite);
    let available = (if device { 448.0 } else { 224.0 } * s).min(app.window[0] - 16.0 - 40.0 * s)
        .min(app.window[1] * if device { 0.58 } else { 0.40 }).max(0.0);
    let code = rune::memo("workspace-invite-qr", (invite, available.to_bits()), || {
        if let Some((side, rgba)) = qr_bitmap(invite) {
            let module = side as f32 / PIXELS_PER_MODULE as f32;
            let size = (available / module).floor() * module;
            if size > 0.0 {
                let image = Pixels::new();
                image.set(side, side, rgba);
                return el().w(size).h(size).pixels(&image);
            }
        }
        rune::text("Cannot display this code. Enlarge the window or generate a new invite.").wrap().color(rgb(app.pal.dim))
    });
    el().w_full().center().mb(10.0 * s).child(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_copy_puts_a_claimable_link_on_the_clipboard_and_shows_toast() {
        let mut app = App::new_surface(String::new(), true);
        app.device_invite = Some(PendingInvite {
            reply: std::sync::Arc::new(std::sync::Mutex::new(Some(Ok(InviteReply {
                invite: "neoism://device?origin=https://desk.invalid&v=2&code=fixture".into(),
                file_scope_granted: false,
            })))),
            copy: true,
            scoped: false,
        });
        let clipboard = rune::clipboard::memory();
        let mut rt = rune::Runtime::new(app, |a, _| copy_toast(a).unwrap_or_else(el), (400.0, 300.0), rune::Env::default());
        rt.use_clipboard(&clipboard);
        rt.update(|a, tx| { poll(a, tx); });
        rt.frame(0.0);
        rt.update(|a, tx| { poll(a, tx); });
        rt.frame(0.016);
        let copied = clipboard.text().unwrap();
        let invite = crate::device_pair::parse(copied.as_str()).unwrap();
        assert_eq!(invite.code, "fixture");
        assert!(invite.scan_only);
        assert!(rt.elements().iter().any(|el| el.key.as_deref() == Some("pairing-copy-toast")));
    }

    #[tokio::test]
    async fn normal_pairing_requests_current_folder_and_opens_qr_directly() {
        use axum::{Json, Router, http::HeaderMap, routing::post};
        const INVITE: &str = "neoism://device?origin=https://desk.invalid&v=2&code=fixture";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mobile-device/quick-invite", listener.local_addr().unwrap()).parse().unwrap();
        let service = Router::new().route("/mobile-device/quick-invite", post(|headers: HeaderMap, Json(body): Json<serde_json::Value>| async move {
            assert_eq!(headers["authorization"], "Bearer local-test");
            assert_eq!(body, serde_json::json!({"file_scope":{"kind":"directory","path":std::env::temp_dir()}}));
            Json(serde_json::json!({"invite": INVITE, "file_scope_granted": true}))
        }));
        let server = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        let mut app = App::new_surface(String::new(), true);
        app.cwd = std::env::temp_dir().to_str().unwrap().into();
        app.local_name = "Párker + %".into();
        app.orbs = super::super::orb::Orbs::new(Some(app.local_name.clone()));
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        app.waker = Some(std::sync::Arc::new(move || { let _ = send.send(()); }));
        open_default_with(&mut app, || Ok((url, "local-test".into())));
        let generating = app.modal.as_ref().unwrap();
        assert!(generating.body.starts_with("Generating a one-time code"));
        assert_eq!(generating.buttons.len(), 1);
        assert_eq!(generating.buttons[0].action, super::super::modal::Action::Close);
        assert!(app.device_invite.as_ref().unwrap().scoped);
        tokio::time::timeout(std::time::Duration::from_secs(5), receive.recv()).await.unwrap().unwrap();
        assert!(poll(&mut app, &mut Tx::default()));
        assert!(app.server.connecting().is_none());
        assert!(app.server.ready_invite.is_none());
        assert!(app.form.is_none());
        let qr = app.device_qr.as_deref().unwrap();
        let parsed = crate::device_pair::parse(qr).unwrap();
        assert!(parsed.scan_only);
        assert_eq!(parsed.profile.unwrap(), crate::device_pair::ChatProfile { author: app.local_name.clone(), gold: true });
        let modal = app.modal.as_ref().unwrap();
        assert_eq!(modal.title, QR_TITLE);
        assert_eq!(modal.buttons.len(), 3);
        assert_eq!(modal.buttons[0].action, super::super::modal::Action::CopyDeviceInvite);
        assert_eq!(modal.buttons[1].action, super::super::modal::Action::PairAdvanced);
        assert_eq!(modal.buttons[2].action, super::super::modal::Action::Close);
        server.abort();
    }

    #[test]
    fn normal_pairing_without_a_local_folder_does_not_grant_a_broader_scope() {
        let mut app = App::new_surface(String::new(), true);
        app.cwd = "relative".into();
        open_default_with(&mut app, || panic!("must not request an unscoped or system invite"));
        assert_eq!(app.modal.unwrap().title, "Pairing unavailable");
        assert!(app.device_invite.is_none());
    }

    #[test]
    fn whole_system_sharing_requires_the_advanced_action() {
        use super::super::modal::Action;
        let mut app = App::new_surface(String::new(), true);
        app.modal = Some(ready(&mut app, "neoism://device?origin=https://desk.invalid&v=2&code=fixture".into()));
        assert!(!app.modal.as_ref().unwrap().buttons.iter().any(|b| b.action == Action::PairSystem));
        app.run_modal_action(Action::PairAdvanced);
        let modal = app.modal.as_ref().unwrap();
        assert_eq!(modal.title, "Advanced pairing");
        assert!(modal.body.contains("sensitive files"));
        assert!(modal.buttons.iter().any(|b| b.action == Action::PairSystem));
        assert!(app.device_invite.is_none());
        assert!(app.device_qr.is_none());
    }

    #[test]
    fn scoped_pairing_requires_daemon_acknowledgment() {
        let mut app = App::new_surface(String::new(), true);
        app.modal = Some(Modal::notice("Pair a phone", "Generating a one-time code…"));
        app.device_invite = Some(PendingInvite {
            reply: std::sync::Arc::new(std::sync::Mutex::new(Some(Ok(InviteReply {
                invite: "neoism://device?origin=https://desk.invalid&v=2&code=fixture".into(),
                file_scope_granted: false,
            })))), copy: false, scoped: true,
        });
        assert!(poll(&mut app, &mut Tx::default()));
        assert_eq!(app.modal.unwrap().title, "Pairing unavailable");
        assert!(app.device_qr.is_none());
    }

    #[test]
    fn workspace_qr_remote_guest_cannot_reuse_a_previous_invite() {
        let mut app = App::new();
        app.server.ready_invite = Some("https://previous.example.invalid/".into());
        app.server.link.current = Some(servers::Selection { id: "guest".into(), temporary: true, ..Default::default() });
        open(&mut app);
        assert!(app.form.is_none());
        let modal = app.modal.unwrap();
        assert!(!modal.body.contains("previous.example"));
        assert!(modal.buttons.iter().all(|button| button.action == super::super::modal::Action::Close));
    }

    #[test]
    fn workspace_qr_bitmap_keeps_a_full_opaque_quiet_zone() {
        let (side, pixels) = qr_bitmap("https://phone-share.example.invalid/?name=Team+project").unwrap();
        let side = side as usize;
        let border = QUIET * PIXELS_PER_MODULE;
        assert_eq!(pixels.len(), side * side * 4);
        for (i, pixel) in pixels.chunks_exact(4).enumerate() {
            let (x, y) = (i % side, i / side);
            if x < border || y < border || x >= side - border || y >= side - border {
                assert_eq!(pixel, [255; 4]);
            }
        }
        let top_left_finder = (border * side + border) * 4;
        assert_eq!(&pixels[top_left_finder..top_left_finder + 4], &[0, 0, 0, 255]);
    }
}