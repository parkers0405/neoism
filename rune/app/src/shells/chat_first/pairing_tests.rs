//! Pairing persistence, invite parsing, and chat identity tests.

use super::{
    App, ChatProfile, Device, accept_scanned_invite, ask_forget, claim_body, forget_at, pair_device,
    parse_invite, remember_device_at, restore_devices_at, save_devices_at, select_device, select_local_device,
};
use crate::app::Sidebar;

#[test]
fn desktop_launches_locally_and_switching_systems_keeps_history_visible() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mobile-devices.json");
    let remote = Device { name: "Studio".into(), endpoint: "wss://studio.invalid/session".into(), token: "fixture".into(), profile: None, workspace_root: None, neo_look: None };
    save_devices_at(std::slice::from_ref(&remote), &path).unwrap();
    let mut app = App::new_surface("/local".into(), true);
    app.chat_chrome.workspace_tabs = false;
    app.mobile_pairing.local_name = Some("This computer".into());
    restore_devices_at(&mut app, &path);
    assert_eq!(app.workspaces.len(), 1, "a saved desktop must not reopen on launch");
    assert!(app.server.link.current.is_none());
    assert!(app.mobile_pairing.saved == [remote.clone()], "the system must stay in the picker");

    app.sidebar = Some(Sidebar::Conversations);
    for _ in 0..2 {
        app.mobile_pairing.devices = true;
        select_device(&mut app, remote.clone());
        assert_eq!(app.server.link.current.as_ref().unwrap().endpoint, remote.endpoint);
        assert_eq!(app.sidebar, Some(Sidebar::Conversations));
        assert!(!app.mobile_pairing.devices);

        app.mobile_pairing.devices = true;
        select_local_device(&mut app);
        assert!(app.server.link.current.is_none());
        assert_eq!(app.sidebar, Some(Sidebar::Conversations));
        assert!(!app.mobile_pairing.devices);
        assert_eq!(app.workspaces.len(), 2);
    }

    app.chat_chrome.workspace_tabs = true;
    app.mobile_pairing.devices = true;
    select_device(&mut app, remote.clone());
    app.tabs[0].draft.replace_text("first draft");
    app.mobile_pairing.devices = true;
    select_device(&mut app, remote);
    assert_eq!((app.workspaces.len(), app.workspace_active), (4, 3));
    assert_ne!(app.workspaces[2].id, app.workspaces[3].id);
    assert!(app.active_tab().draft.text.is_empty());
    app.mobile_pairing.devices = true;
    select_local_device(&mut app);
    assert_eq!((app.workspaces.len(), app.workspace_active), (5, 4));
    assert!(app.server.link.current.is_none());
    app.select_workspace(2);
    assert_eq!(app.active_tab().draft.text, "first draft");
}

#[test]
fn forget_system_cancels_safely_and_drops_only_the_confirmed_saved_connection() {
    let mut app = App::new_surface(String::new(), true);
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mobile-devices.json");
    let device = |host: &str| Device { name: "Studio".into(), endpoint: format!("wss://{host}.invalid/session"), token: host.into(), profile: None, workspace_root: None, neo_look: None };
    let first = device("one");
    let other = device("two");
    app.mobile_pairing.saved = vec![first.clone(), other.clone()];
    select_device(&mut app, first.clone());
    ask_forget(&mut app, &first.endpoint);
    app.run_modal_action(crate::ui::modal::Action::Close);
    assert_eq!(app.mobile_pairing.saved.len(), 2);
    ask_forget(&mut app, &first.endpoint);
    forget_at(&mut app, &path);
    let saved: Vec<Device> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].endpoint, other.endpoint);
    assert_eq!(app.server.link.current.as_ref().unwrap().endpoint, other.endpoint);
    assert!(!app.workspaces.iter().any(|w| w.server.as_deref() == Some(&first.selection().id)));
    ask_forget(&mut app, &other.endpoint);
    forget_at(&mut app, &path);
    assert!(app.mobile_pairing.gate && app.mobile_pairing.saved.is_empty());
    assert!(app.server.link.current.is_none());
    assert_eq!(std::fs::read(&path).unwrap(), b"[]");
}

#[test]
fn scan_pinned_v2_immediately_starts_a_claim_and_retains_the_ca_for_reconnect() {
    let mut app = App::new_surface(String::new(), true);
    app.mobile_pairing.gate = true;
    let base = include_str!("../../../fixtures/device-v2-qr.txt").trim().replace("studio.example.invalid", "127.0.0.1:1");
    let profile = ChatProfile { author: "Párker".into(), gold: true };
    let qr = crate::device_pair::with_profile(&base, &profile).unwrap();
    let invite = crate::device_pair::parse(&qr).unwrap();
    let ca = invite.ca.as_deref().unwrap();
    assert_eq!(claim_body(&invite, "stale password", false), serde_json::json!({"code":"fixture", "device_label":"Neoism Mobile"}));
    assert_eq!(claim_body(&invite, "", true), serde_json::json!({"code":"fixture", "device_label":"Neoism Desktop", "workspace":true}));
    accept_scanned_invite(&mut app, &qr);
    let pending = app.mobile_pairing.claim.as_ref().unwrap();
    assert_eq!(pending.endpoint, format!("wss://127.0.0.1:1/mobile-device/session#{ca}"));
    assert_eq!(pending.profile.as_ref(), Some(&profile));
    assert!(app.mobile_pairing.saved.is_empty());
    assert!(app.mobile_pairing.password.text.is_empty());
}

#[test]
fn desktop_workspace_replaces_the_scoped_entry_and_reopens_the_granted_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mobile-devices.json");
    let mut saved: Vec<Device> = serde_json::from_str(r#"[
        {"name":"Studio","endpoint":"wss://desk.invalid/mobile-device/session#pin","token":"old"}
    ]"#).unwrap();
    let full = Device { name: "Studio".into(), endpoint: "wss://desk.invalid/mobile-device/workspace#pin".into(),
        token: "new".into(), profile: None, workspace_root: Some("/host/project".into()), neo_look: None };
    remember_device_at(&mut saved, full.clone(), &path).unwrap();
    assert_eq!(saved.len(), 1);
    let mut app = App::new_surface(String::new(), true);
    app.mobile_pairing.saved = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    select_device(&mut app, full);
    assert_eq!(app.cwd, "/host/project");
    assert!(!app.paired_chat_device());
    assert!(app.server.link.adopt.is_none());
    let current = app.server.link.current.as_ref().unwrap();
    assert!(current.pairing_token.is_none());
    assert_eq!(current.auth_token.as_deref(), Some("new"));
}

#[test]
fn legacy_override_is_never_uploaded_and_old_hosts_are_read_only() {
    use neoism_protocol::agent::AgentServerMessage::NeoAppearance;
    let mut app = App::new_surface(String::new(), true);
    let host: Device = serde_json::from_str(r#"{"name":"Studio","endpoint":"wss://desk.invalid/mobile-device/session#pin","token":"one","neo_look":{"shape":6}}"#).unwrap();
    let (daemon, requests) = crate::daemon::Daemon::capture_requests();
    daemon.retarget(crate::daemon::Target { url: host.endpoint.clone(), auth_token: Some(host.token.clone()), ..Default::default() });
    app.daemon = Some(daemon);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.server.link.current = Some(host.selection());
    app.mobile_pairing.saved.push(host);
    let local = app.neo_lights.look;
    app.apply_agent(NeoAppearance(Default::default()));
    assert_eq!(app.neo_lights.look.shape, 0);
    app.edit_neo_profile(neoism_protocol::agent::NeoProfileChange::Name("New".into()));
    assert!(app.modal.is_some() && requests().is_empty());
    let mut host = neoism_protocol::agent::NeoAvatar::default();
    host.name = "Sky".into();
    host.look.shape = 3;
    app.apply_agent(NeoAppearance(host.clone()));
    assert_eq!(app.neo_lights.name, "Sky");
    assert_eq!(app.neo_lights.look, host.look);
    app.neo_lights.set_paired(None);
    assert_eq!(app.neo_lights.look, local);
}

#[test]
fn paired_neo_appearance_tracks_its_host_without_overwriting_local_choices() {
    use neoism_protocol::agent::AgentServerMessage::NeoAppearance;
    let mut app = App::new_surface(String::new(), true);
    let local = (app.neo_lights.name.clone(), app.neo_lights.look);
    let host: Device = serde_json::from_str(r#"{"name":"Studio","endpoint":"wss://desk.invalid/mobile-device/session#pin","token":"one"}"#).unwrap();
    let profile = serde_json::from_str::<neoism_protocol::agent::NeoAvatar>(r#"{"name":"Pip","shape":6,"color":5,"face":4,"blink":false}"#).unwrap();
    assert!(!app.apply_agent(NeoAppearance(profile.clone())));
    app.server.link.current = Some(host.selection());
    assert!(app.apply_agent(NeoAppearance(profile.clone())));
    assert_eq!(app.neo_lights.name, "Pip");
    assert_eq!(app.neo_lights.look.shape, 6);
    assert_eq!(app.neo_lights.look.color, 5);
    assert!(!app.neo_lights.look.blink);
    assert!(app.neo_lights.follows_host());
    let mut updated = profile.clone();
    updated.name = "Sky".into();
    updated.look.shape = 999;
    app.apply_agent(NeoAppearance(updated));
    assert_eq!(app.neo_lights.look, Default::default());
    let parked = app.neo_lights.set_paired(None).unwrap();
    assert_eq!(parked.name, "Sky");
    assert_eq!((app.neo_lights.name.clone(), app.neo_lights.look), local);
}

#[test]
fn chat_profile_refresh_is_persisted_and_scoped_to_the_paired_credential() {
    let mut app = App::new_surface(String::new(), true);
    app.local_name = "Phone".into();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("mobile-devices.json");
    app.mobile_pairing.saved = serde_json::from_str(r#"[
        {"name":"Studio","endpoint":"wss://desk.invalid/mobile-device/session","token":"old"},
        {"name":"Studio","endpoint":"wss://other.invalid/mobile-device/session","token":"other"}
    ]"#).unwrap();
    let mut updated = app.mobile_pairing.saved[0].clone();
    let other = app.mobile_pairing.saved[1].selection();
    app.server.link.current = Some(updated.selection());
    assert!(app.paired_chat_profile().is_none());
    updated.profile = Some(ChatProfile { author: "Exact desktop".into(), gold: true });
    updated.token = "new".into();
    remember_device_at(&mut app.mobile_pairing.saved, updated.clone(), &path).unwrap();
    app.mobile_pairing.saved = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(app.mobile_pairing.saved.len(), 2);
    assert!(app.paired_chat_profile().is_none(), "old credential must not select the new profile");
    app.server.link.current = Some(updated.selection());
    assert_eq!(app.chat_orb_identity(Some("Exact desktop")), ("Exact desktop", true));
    assert_eq!(app.chat_orb_identity(Some("Exact desktop ")), ("Exact desktop", false));
    assert_eq!(app.chat_orb_identity(Some("Phone")), ("Phone", false));
    assert_eq!(app.chat_orb_identity(None), ("unknown-user", false));
    app.orbs = crate::ui::orb::Orbs::new(Some(app.local_name.clone()));
    let (daemon, requests) = crate::daemon::Daemon::capture_requests();
    daemon.retarget(crate::daemon::Target { url: updated.endpoint.clone(), auth_token: Some(updated.token.clone()), ..Default::default() });
    app.daemon = Some(daemon);
    app.connection = crate::app::Connection::Connected;
    app.workspace_ready = true;
    app.apply_agent(neoism_protocol::agent::AgentServerMessage::MobilePromptReady);
    app.submit_prompt("profile-test", "hello".into());
    let echo = &app.sessions["profile-test"].messages[0];
    assert_eq!(app.chat_orb_identity(echo.author.as_deref()), ("Phone", true));
    app.poll_mobile_outbox(&mut rune::Tx::default(), std::time::Instant::now());
    let (family, wire) = requests().pop().unwrap();
    assert_eq!(family, crate::daemon::Family::MobilePrompt);
    let sent: neoism_protocol::agent::AgentClientMessage = serde_json::from_value(wire).unwrap();
    let neoism_protocol::agent::AgentClientMessage::SubmitPrompt { author, .. } = sent else { panic!("expected prompt") };
    assert_eq!(author.as_deref(), Some("Phone"));

    // Even a palette-only refresh on an otherwise identical saved device is a write.
    updated.profile.as_mut().unwrap().gold = false;
    remember_device_at(&mut app.mobile_pairing.saved, updated, &path).unwrap();
    app.mobile_pairing.saved = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(app.chat_orb_identity(Some("Exact desktop")), ("Exact desktop", false));
    app.server.link.current = Some(other);
    assert!(app.paired_chat_profile().is_none(), "same host label is not a match");
    app.server.link.current = None;
    assert!(app.paired_chat_profile().is_none());
}

#[test]
fn scan_only_starts_claim_immediately_and_never_sends_stale_password() {
    let mut app = App::new_surface(String::new(), true);
    app.mobile_pairing.gate = true;
    // Reserve a local port; never contact a real host or save a credential.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let legacy = format!("neoism://device?origin=https://{}&code=sample", listener.local_addr().unwrap());
    accept_scanned_invite(&mut app, &legacy);
    pair_device(&mut app);
    assert!(app.mobile_pairing.claim.is_none());
    assert_eq!(claim_body(&crate::device_pair::parse(&legacy).unwrap(), "secret", true)["password"], "secret");
    let scan = format!("{legacy}&v=2");
    app.mobile_pairing.password.replace_text("stale");
    accept_scanned_invite(&mut app, &scan);
    assert!(app.mobile_pairing.claim.is_some());
    assert_eq!(claim_body(&crate::device_pair::parse(&scan).unwrap(), "stale", false), serde_json::json!({"code":"sample", "device_label":"Neoism Mobile"}));
}

#[test]
fn password_protected_desktop_qr_is_accepted_before_password_entry() {
    let mut app = App::new_surface(String::new(), true);
    app.mobile_pairing.gate = true;
    let invite = "https://sample.opentunnel.xyz/?name=Studio";
    accept_scanned_invite(&mut app, invite);
    assert!(app.modal.is_none());
    assert_eq!(app.mobile_pairing.invite.text, invite);
    assert!(parse_invite(&app.mobile_pairing.invite.text, "").is_err());
    let device = parse_invite(&app.mobile_pairing.invite.text, "host-password").unwrap();
    assert_eq!(device.endpoint, "wss://sample.opentunnel.xyz/session");
    assert_eq!(device.token, "host-password");

    accept_scanned_invite(&mut app, "not a pairing link");
    assert!(app.modal.is_some());
    assert_eq!(app.mobile_pairing.invite.text, invite);
}

#[test]
fn qr_capability_is_kept_out_of_the_endpoint() {
    let token = "a".repeat(64);
    let device = parse_invite(&format!("https://example.com/?name=Studio#neoism-fast={token}"), "").unwrap();
    assert_eq!(device.name, "Studio");
    assert_eq!(device.endpoint, "wss://example.com/session");
    assert_eq!(device.selection().auth_token.as_deref(), Some(token.as_str()));
    assert!(parse_invite("https://example.com/", "").is_err());
}