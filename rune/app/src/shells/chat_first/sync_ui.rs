//! Observe one initial project reconciliation, not a global sync percentage.
use crate::{app::App, ui::{modal, theme::rgb}};
use neoism_protocol::{agent::AgentClientMessage, all_devices::Feature, sync_progress::{Phase, Project, Snapshot, State}};
use rune::{El, col, el, row, text};
use std::time::{Duration, Instant};

const STALL: Duration = Duration::from_secs(30);
const LOST: &str = "Progress is unavailable. Check the connection on both devices.";
const STALLED: &str = "No recent progress. Check that both devices are online.";

#[derive(Default)]
pub(crate) struct FirstSync {
    pending: Option<(u64, u32, u64, String)>,
    next: Option<Instant>,
    shown: bool,
    active: Option<Session>,
    #[cfg(debug_assertions)]
    pub(super) sample: Option<String>,
}

struct Session {
    origin: String,
    round: u64,
    index: usize,
    project: Project,
    changed: Instant,
    paused: Option<&'static str>,
}

impl FirstSync {
    fn stop(&mut self) -> bool {
        self.next = None;
        self.pending = None;
        self.active.take().is_some()
    }

    fn pause(&mut self, reason: &'static str) -> bool {
        self.active.as_mut().is_some_and(|s| s.paused.replace(reason) != Some(reason))
    }

    // Round numbers are daemon-local. Never stitch a retry or a second link onto this bar.
    pub(super) fn observe(&mut self, origin: String, snapshot: Snapshot, now: Instant) -> bool {
        if self.active.is_none() {
            if self.shown { return false; }
            let Some((r, project)) = snapshot.projects.iter().find_map(|r| {
                let p = r.progress.started.last()?;
                (r.state == State::Active && r.age_ms < STALL.as_millis() as u64
                    && p.had_baseline == Some(false)
                    && !matches!(p.phase, Phase::Verified | Phase::Paused | Phase::Conflict))
                    .then_some((r, p))
            }) else { return false };
            self.shown = true;
            self.active = Some(Session { origin, round: r.round, index: r.progress.started.len() - 1,
                project: project.clone(), changed: now, paused: None });
            self.next = None;
            return true;
        }
        let s = self.active.as_mut().unwrap();
        let Some(r) = snapshot.projects.iter().find(|r| r.round == s.round && origin == s.origin) else {
            return self.pause(LOST);
        };
        if matches!(r.state, State::Interrupted | State::Stale) { return self.pause(LOST); }
        let Some(p) = r.progress.started.get(s.index) else { return self.pause(LOST) };
        match p.phase {
            Phase::Conflict => return self.pause("This project has conflicting changes. Review them in All Devices."),
            Phase::Paused => return self.pause("File sync is paused. Check your All Devices settings."),
            Phase::Verified => return self.stop(),
            _ => {}
        }
        if r.state != State::Active || p.had_baseline != Some(false) { return self.pause(LOST); }
        let changed = *p != s.project;
        if changed { s.changed = now; s.project = p.clone(); }
        if r.age_ms >= STALL.as_millis() as u64 || now.duration_since(s.changed) >= STALL {
            return self.pause(STALLED);
        }
        s.paused.take().is_some() || changed
    }
}

impl App {
    fn first_sync_enabled(&self) -> bool {
        !cfg!(target_os = "ios") && self.mobile_pairing.all && self.mobile_pairing.policy.allows(Feature::Files)
    }

    pub(super) fn tick_first_sync(&mut self, tx: &mut rune::Tx) -> bool {
        #[cfg(debug_assertions)]
        if self.first_sync.sample.is_some() { return false; }
        if !self.first_sync_enabled() { return self.first_sync.stop(); }
        let state = &mut self.first_sync;
        if state.shown && state.active.is_none() { return false; }
        let now = Instant::now();
        if let Some(next) = state.next && next > now {
            tx.wake_after(next - now);
            return false;
        }
        let timeout = state.pending.take().is_some();
        let mut changed = timeout && state.pause(LOST);
        let local = self.device_sources().find_map(|s| {
            let d = s.daemon?;
            if !s.online || s.selection.is_some() || d.http_target().is_some() { return None; }
            Some((d.clone(), d.local_sync_origin()?))
        });
        let state = &mut self.first_sync;
        let wait = if let Some((d, origin)) = local {
            let request_id = uuid::Uuid::new_v4().as_u64_pair().0;
            state.pending = Some((request_id, d.link_number, d.target_epoch(), origin));
            d.agent(&AgentClientMessage::GetSyncProgress { request_id });
            Duration::from_secs(5)
        } else {
            changed |= state.pause(LOST);
            Duration::from_secs(2)
        };
        state.next = Some(now + wait);
        tx.wake_after(wait);
        changed
    }

    pub(crate) fn receive_sync_progress(&mut self, id: u64, snapshot: Snapshot) -> bool {
        if !self.first_sync_enabled() { return self.first_sync.stop(); }
        let Some((expected, link, epoch, origin)) = &self.first_sync.pending else { return false };
        if id != *expected || self.server.link.current.is_some() || !self.daemon.as_ref().is_some_and(|d|
            d.link_number == *link && d.target_epoch() == *epoch && d.http_target().is_none()
                && d.local_sync_origin().as_ref() == Some(origin)) { return false; }
        let now = Instant::now();
        let state = &mut self.first_sync;
        let (_, _, _, origin) = state.pending.take().unwrap();
        let changed = state.observe(origin, snapshot, now);
        let fast = state.active.as_ref().is_some_and(|s| s.paused.is_none());
        state.next = Some(now + Duration::from_millis(if fast { 400 } else { 2000 }));
        changed
    }
}

fn count(n: usize) -> String {
    let mut value = n.to_string();
    for i in (1..value.len()).rev().skip(2).step_by(3) { value.insert(i, ','); }
    value
}

fn recover(app: &mut App) {
    if app.first_sync.active.as_ref().is_some_and(|s| s.paused.is_some()) { app.first_sync.stop(); }
}

pub(super) fn view(app: &App) -> Option<El> {
    let session = app.first_sync.active.as_ref()?;
    let project = &session.project;
    let p = app.pal;
    let ty = app.ty;
    let s = ty.scale();
    let width = (332.0 * s).min(modal::available(app, 12.0)[0]);
    let label = |value: String| text(value).font(ty.sans(12.0, 450.0)).color(rgb(p.dim));
    let title = if session.paused.is_some() { "Sync paused" } else { "Syncing project files" };
    let mut card = col().key("sync-card").role("dialog").label(title).w(width)
        .radius(13.0 * s).fill(rgb(p.bg)).border(1.0, rgb(p.border)).padding(18.0 * s)
        .child(text(title).font(ty.sans(15.0, 600.0)).color(rgb(p.fg)).w_full().truncate());
    if let Some(reason) = session.paused {
        let button = |key, name: &'static str| row().key(key).role("button").label(name).center()
            .cursor(rune::Cursor::Pointer).px(10.0 * s).h(30.0 * s).radius(7.0 * s).hover(rgb(p.hover))
            .child(text(name).font(ty.sans(12.0, 550.0)).color(rgb(p.fg)));
        card = card.child(label(reason.into()).mt(6.0 * s).w_full().wrap())
            .child(row().mt(14.0 * s).w_full().justify_end().gap(6.0 * s)
                .child(button("sync-return", "Back to chat").on_press(recover))
                .child(button("sync-settings", "All Devices").fill(rgb(p.surface)).on_press(|a: &mut App| {
                    recover(a);
                    super::open_settings(a);
                    if let Some(settings) = &mut a.settings { settings.category = crate::settings::Category::Devices; }
                })));
    } else {
        let (sentence, phase, units, noun) = match project.phase {
            Phase::Applying => ("Neoism is applying file changes from your paired device to this project.", "Applying", Some(&project.applied_paths), "changes"),
            Phase::Transferring => ("Neoism is exchanging project files with your paired device.", "Transferring", Some(&project.worktree_bytes), "bytes"),
            Phase::FastForward => ("Neoism is syncing Git history with your paired device.", "Transferring", Some(&project.git_bytes), "bytes"),
            Phase::Verifying => ("Neoism is checking the updated files in this project.", "Verifying", None, ""),
            _ => ("Neoism is comparing this project’s files with the ones on your paired device.", "Scanning", None, ""),
        };
        card = card.child(label(sentence.into()).mt(6.0 * s).w_full().wrap());
        if let Some(work) = units {
            let total = work.total.filter(|&n| n > 0 && n >= work.done);
            let done = count(work.done);
            let status = match total {
                Some(n) => format!("{done} of {} {noun}", count(n)),
                None => format!("{done} {noun}"),
            };
            if let Some(n) = total {
                let fraction = (work.done as f64 / n as f64) as f32;
                let reduced = app.neo_lights.reduced || crate::glass_cursor::reduce_motion()
                    || std::env::var("NEOISM_REDUCED_MOTION").as_deref() == Ok("1");
                // A zero-bounce spring follows the latest confirmed measurement, never a timer.
                let track = row().key("file-track").role("progressbar").label(status.clone())
                    .mt(14.0 * s).w_full().h(4.0 * s).radius(2.0 * s).fill(rgb(p.border))
                    .child(el().key(format!("file-fill:{phase}:{n}")).w_frac(fraction).h_full()
                        .radius(2.0 * s).fill(rgb(p.fg)).motion(rune::Spring::new(0.38, 0.0))
                        .transition(rune::Transition::none()));
                card = card.child(if reduced { track.instant_changes() } else { track });
            }
            card = card.child(row().mt(9.0 * s).w_full().center_y().gap(8.0 * s)
                .child(label(phase.into()).grow(1.0).shrink().truncate()).child(label(status).shrink().truncate()));
        }
    }
    Some(modal::layer("sync-preview").fill(rgb(p.bg).alpha(0.72)).modal(false, recover)
        .on_press(|_: &mut App| {}).on_wheel(|_: &mut App, _, _: &mut rune::Tx| true)
        .child(col().key("sync-crop").padding(12.0 * s).child(card)))
}