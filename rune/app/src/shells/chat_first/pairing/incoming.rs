//! Settings-only observations. Never turn these into saved devices or targets.
use crate::{app::App, settings::Category};
use std::time::{Duration, Instant};

#[derive(PartialEq, serde::Deserialize)]
pub(super) struct Grant {
    pub id: String,
    pub active: bool,
    pub platform: Option<String>,
}

#[derive(PartialEq, serde::Deserialize)]
pub(super) struct Status {
    pub incoming_workspaces: Vec<Grant>,
    pub no_matches: bool,
}

#[derive(Default)]
pub(super) struct Links {
    pub status: Option<Result<Status, ()>>,
    pending: Option<std::sync::mpsc::Receiver<Result<Status, ()>>>,
    next: Option<Instant>,
}

fn fetch() -> Option<Status> {
    // Use the published loopback address and daemon credential, never the
    // selected workspace or its bearer. Never follow a redirect.
    let (mut url, token) = crate::daemon::quick_invite_target().ok()?;
    url.set_path("/mobile-device/link-status");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    runtime.block_on(async {
        let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3)).build().ok()?;
        let response = client.get(url).bearer_auth(token).send().await.ok()?;
        if response.status() != 200 || response.content_length()? > 16384 { return None; }
        let mut status: Status = response.json().await.ok()?;
        let grants = &mut status.incoming_workspaces;
        for grant in grants.iter_mut() {
            grant.id = uuid::Uuid::parse_str(&grant.id).ok()?.to_string();
        }
        grants.sort_by(|a, b| a.id.cmp(&b.id));
        grants.dedup_by(|a, b| a.id == b.id);
        Some(status)
    })
}

impl App {
    pub(crate) fn tick_incoming_links(&mut self, tx: &mut rune::Tx) -> bool {
        let links = &mut self.mobile_pairing.incoming;
        if cfg!(target_os = "ios") || !self.settings.as_ref().is_some_and(|s| s.category == Category::Devices) {
            *links = Links::default();
            return false;
        }
        if std::env::var_os("NEOISM_RUNE_OFFLINE").is_some() { return false; }
        let now = Instant::now();
        let wait = links.next.map(|t| t.saturating_duration_since(now)).unwrap_or_default();
        if let Some(rx) = &links.pending {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) if !wait.is_zero() => {
                    tx.wake_after(wait);
                    return false;
                }
                _ => Err(()),
            };
            links.pending = None;
            let delay = Duration::from_secs(3);
            links.next = Some(now + delay);
            tx.wake_after(delay);
            let changed = links.status.as_ref() != Some(&result);
            links.status = Some(result);
            return changed;
        }
        if !wait.is_zero() { tx.wake_after(wait); return false; }
        let (send, recv) = std::sync::mpsc::channel();
        links.pending = Some(recv);
        let timeout = Duration::from_secs(4);
        links.next = Some(now + timeout);
        tx.wake_after(timeout);
        let wake = self.waker.clone();
        std::thread::spawn(move || {
            if send.send(fetch().ok_or(())).is_ok() && let Some(wake) = wake { wake(); }
        });
        false
    }
}