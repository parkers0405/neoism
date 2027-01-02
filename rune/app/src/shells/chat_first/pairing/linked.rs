//! Settings uses the same address book and confirmation flows as the picker.
use super::*;
use crate::ui::{feather::{self, Icon}, theme::rgb};
use rune::{El, col, el, row, text};

impl App {
    #[cfg(debug_assertions)]
    pub(crate) fn linked_devices_scene(&mut self) {
        use crate::daemon::Daemon;
        assert!(std::env::var_os("NEOISM_RUNE_OFFLINE").is_some());
        self.mobile_pairing.local_name = Some("MacBook Pro".into());
        self.mobile_pairing.saved.clear();
        let local = self.workspace_active;
        self.daemon = Some(Daemon::capture_scoped_requests().0);
        self.daemon.as_ref().unwrap().preview_peer_version(Some("0.7.227"));
        self.connection = Connection::Connected;
        self.workspace_ready = true;
        for (name, url, version, online) in [
            ("Studio Mac", "wss://studio.invalid", Some("0.7.223"), true),
            ("Desktop", "wss://desktop.invalid", Some("0.7.219"), true),
            ("Build server", "https://build.invalid", None, true),
            ("Travel Mac", "wss://travel.invalid", None, false),
        ] {
            let endpoint = if is_instance(url) { url.to_owned() } else { format!("{url}{}", crate::device_pair::SESSION) };
            let d = Device { name: name.into(), endpoint, token: "preview".into(), workspace_root: None, profile: None, neo_look: None };
            self.mobile_pairing.saved.push(d.clone());
            if !online { continue; }
            let opening = device_opening(d.selection());
            let capture = Daemon::capture_scoped_requests().0;
            capture.preview_compute_target(opening.target.clone().unwrap());
            capture.preview_peer_version(version);
            self.open_workspace(opening);
            self.daemon = Some(capture);
            self.connection = Connection::Connected;
            self.workspace_ready = true;
        }
        self.select_workspace(local);
        self.open_settings();
        self.settings.as_mut().unwrap().category = crate::settings::Category::Devices;
    }

    pub(crate) fn linked_devices(&self, compact: bool) -> El {
        let p = self.pal;
        let inset = if compact { 10.0 } else { 16.0 };
        let add = row().key("settings-add-device").label("Add device").gap(6.0).center_y().h(if compact { 40.0 } else { 32.0 })
                .px(if compact { 8.0 } else { 12.0 }).radius(7.0).fill(rgb(p.fg).alpha(0.06))
                .border(1.0, rgb(p.fg).alpha(0.12)).hover(rgb(p.fg).alpha(0.12))
                .child(feather::view(self, Icon::Plus, 14.0, p.fg))
                .child(text("Add device").font(self.ty.sans(13.0, 550.0)).color(rgb(p.fg)))
                .on_press(super::pair_another);
        let tile = |kind| el().w(34.0).h(34.0).radius(8.0).center()
            .fill(rgb(p.fg).alpha(0.055)).border(1.0, rgb(p.fg).alpha(0.09))
            .child(feather::view(self, kind, 17.0, p.dim));
        let saved = &self.mobile_pairing.saved;
        let local = self.device_name(None).unwrap_or("This phone");
        let local_version = self.device_sources().filter(|s| s.selection.is_none() && s.online)
            .find_map(|s| s.daemon?.peer_version());
        let platform = match std::env::consts::OS {
            "macos" => "macOS", "ios" => "iOS", "windows" => "Windows", "linux" => "Linux", other => other,
        };
        let mut card = col().w_full().radius(11.0).clip_rounded(11.0)
            .border(1.0, rgb(p.fg).alpha(0.1)).fill(rgb(p.fg).alpha(0.045))
            .child(row().w_full().h(66.0).px(inset).gap(12.0).center_y().fill(rgb(p.fg).alpha(0.035))
                .border_sides([0.0,0.0,1.0,0.0],rgb(p.fg).alpha(0.07))
                .child(tile(Icon::Server))
                .child(col().grow(1.0).w(0.0).gap(3.0)
                    .child(text(local.to_owned()).font(self.ty.sans(14.0, 600.0)).color(rgb(p.fg)).truncate())
                    .child(text(local_version.map_or_else(|| platform.to_owned(), |v| format!("{platform} · v{v}")))
                        .font(self.ty.sans(12.5, 450.0)).color(rgb(p.dim)).truncate()))
                .child(text("This device").font(self.ty.sans(11.5, 500.0)).color(rgb(p.dim))
                    .px(7.0).py(3.0).radius(5.0).fill(rgb(p.fg).alpha(0.065))))
            .child(row().w_full().px(inset).h(42.0).center_y().gap(6.0)
                .child(text("Linked devices").font(self.ty.sans(13.0, 550.0)).color(rgb(p.dim)))
                .child(text(saved.len().to_string()).font(self.ty.sans(13.0, 450.0)).color(rgb(p.dim).alpha(0.75))));

        // Match the live transport as well as the saved selection. Multiple
        // tabs can represent one host; prefer a ready tab reporting a version.
        let sources: Vec<_> = self.device_sources().filter(|s| s.online && s.selection.is_some()).collect();
        for (i, device) in saved.iter().enumerate() {
            let connected = sources.iter().filter_map(|s| {
                let selection = s.selection?;
                if selection.endpoint != device.endpoint || selection.auth_token.as_deref() != Some(&device.token) { return None; }
                let daemon = s.daemon?;
                let target = daemon.http_target()?;
                (target.url == device.endpoint && target.auth_token == selection.auth_token).then(|| daemon.peer_version())
            }).max_by_key(Option::is_some);
            let online = connected.is_some();
            let status = match connected {
                Some(Some(v)) => format!("Connected · v{v}"),
                Some(None) => "Connected · Version unknown".into(),
                None => "Not connected".into(),
            };
            let (kind, role) = if is_instance(&device.endpoint) { (Icon::Terminal, "Agent server") }
                else if device.workspace_root.is_some() { (Icon::Monitor, "Workspace") }
                else { (Icon::Monitor, "Chat host") };
            let endpoint = device.endpoint.clone();
            let connect = endpoint.clone();
            let name = if device.name.is_empty() { "Unnamed device" } else { device.name.as_str() };
            let entry = col().grow(1.0).w(0.0).gap(4.0)
                .child(row().w_full().center_y().gap(8.0)
                    .child(text(name.to_owned()).font(self.ty.sans(14.0, 600.0)).color(rgb(if online { p.fg } else { p.dim })).shrink().truncate())
                    .child(text(role).font(self.ty.sans(12.0, 450.0)).color(rgb(p.dim).alpha(0.82))))
                .child(row().w_full().gap(6.0).center_y()
                    .child(el().w(6.0).h(6.0).radius(3.0).fill(rgb(if online { p.green } else { p.muted })))
                    .child(text(status).font(self.ty.sans(12.5, 450.0)).color(rgb(p.dim)).shrink().truncate()));
            card = card.child(row().w_full().pl(inset).pr(inset - 6.0).center_y()
                .child(row().key(format!("linked-open-{i}")).label(format!("Open {name}"))
                    .grow(1.0).w(0.0).h(60.0).center_y().gap(12.0).radius(7.0).hover(rgb(p.fg).alpha(0.04))
                    .child(tile(kind)).child(entry).on_press(move |a: &mut App| {
                        if let Some(d) = a.mobile_pairing.saved.iter().find(|d| d.endpoint == connect).cloned() {
                            a.settings = None;
                            a.mobile_pairing.devices = true;
                            select_device(a, d);
                        }
                    }))
                .child(el().key(format!("linked-unlink-{i}")).label(format!("Unlink {name}"))
                    .h(40.0).px(7.0).center().radius(6.0).hover(rgb(p.hover))
                    .child(text("Unlink").font(self.ty.sans(13.0, 500.0)).color(rgb(p.dim)))
                    .on_press(move |a: &mut App| ask_forget(a, &endpoint))));
            if i + 1 < saved.len() {
                card = card.child(el().ml(inset + 46.0).mr(inset).h(1.0).fill(rgb(p.fg).alpha(0.075)));
            }
        }
        col().w_full()
            .child(row().w_full().center_y()
                .child(text("Link").font(self.ty.sans(17.0, 650.0)).color(rgb(p.fg)).grow(1.0))
                .child(add))
            .child(text("Connect your phones, computers, and servers.").font(self.ty.sans(13.5, 450.0)).color(rgb(p.dim)).wrap().mt(4.0))
            .child(card.mt(if compact { 16.0 } else { 26.0 }))
    }
}