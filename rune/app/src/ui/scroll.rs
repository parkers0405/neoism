//! One scroll feel for every reading surface: code and Markdown files, the agent transcript,
//! the terminal, and the side panels.
//!
//! - A mouse wheel notch moves three lines on a critically damped glide (0.39 s response, the
//!   terminal's), and consecutive notches extend the same motion.
//! - Trackpad pixels apply directly. On macOS the OS alone supplies momentum: both finger
//!   and momentum events move only their reported distance, with no extra coast. Elsewhere
//!   bounded, continuously decaying momentum retains GPUiX's timeline physics and surface gain.
//!
//! The motion is stepped on the frame clock and placed with `Tx::scroll_to_instant` relative
//! to where the view is each frame, so it animates even while a composer holds focus (Rune
//! lands its own scroll requests at once then) and stays correct when the view shifts under it
//! (older history prepended, rows measured).

use rune::{Tx, WheelEvent};
use std::collections::HashMap;
use std::rc::Rc;

/// A wheel notch, as Rune reports it, in points.
const NOTCH: f32 = 40.0;
/// The notch glide's response (2π/ω).
const NOTCH_RESPONSE: f32 = 0.39;
/// GPUiX's precision-trackpad velocity injection, bound, decay and stop threshold.
#[cfg(not(target_os = "macos"))]
const TRACKPAD_INJECTION: f32 = 7.0;
#[cfg(not(target_os = "macos"))]
const TRACKPAD_MAX: f32 = 2800.0;
const TRACKPAD_TAU: f32 = 0.28;
const TRACKPAD_STOP: f32 = 50.0;

/// How a surface reads its scroll position: (offset, max).
pub type Source = Rc<dyn Fn() -> (f32, f32)>;

#[derive(Default)]
pub struct Scroller {
    /// Notch glide: distance still to travel and the glide's velocity (pt/s).
    remaining: f32,
    vel: f32,
    /// Trackpad: direct movement not yet applied and continuously decaying velocity.
    pending: f32,
    /// Native momentum reported by the OS but not yet placed.
    release: f32,
    coast: f32,
    clock: Option<f64>,
    source: Option<Source>,
    /// The offset last placed and what the view reported then: a placement Rune hasn't applied
    /// yet (the view still reads as before) is where the next step starts from.
    placed: Option<f32>,
    seen: Option<f32>,
    /// The offset the last step started from.
    from: f32,
}

impl Scroller {
    pub fn moving(&self) -> bool {
        self.remaining.abs() > 0.25 || self.vel.abs() > 2.0 || self.pending != 0.0 || self.release != 0.0 || self.coast.abs() >= TRACKPAD_STOP
    }

    /// Feed a wheel event: `notch_px` is how far one notch travels on this surface.
    pub fn wheel(&mut self, e: &WheelEvent, notch_px: f32, source: Source) {
        // Release events often have no delta. They must not cancel or restart the glide.
        if e.dy == 0.0 { return; }
        self.source = Some(source);
        if e.precise {
            self.remaining = 0.0;
            self.vel = 0.0;
            let (reported, max) = self.source.as_ref().unwrap()();
            let max = max.max(0.0);
            let offset = (self.offset(reported) + self.pending).clamp(0.0, max);
            let d = -e.dy;
            self.pending += (offset + d).clamp(0.0, max) - offset;
            // AppKit already sends the decaying momentum deltas. Adding a coast to either
            // finger or momentum events would move beyond the native distance, even before
            // release. No phase/idle timer may synthesize a second tail on macOS.
            #[cfg(target_os = "macos")]
            { self.coast = 0.0; }
            #[cfg(not(target_os = "macos"))]
            {
                // Include queued movement in the edge check: an event burst at an end must not
                // build hidden velocity or eat the first movement back in the other direction.
                if (d > 0.0 && offset < max - 0.5) || (d < 0.0 && offset > 0.5) {
                    self.coast = (self.coast + d * TRACKPAD_INJECTION).clamp(-TRACKPAD_MAX, TRACKPAD_MAX);
                } else {
                    self.coast = 0.0;
                }
            }
        } else {
            self.coast = 0.0;
            self.remaining += -e.dy / NOTCH * notch_px;
        }
    }

    fn offset(&self, reported: f32) -> f32 {
        // Unchanged since the last frame while a placement is pending: start from the placement.
        // Moved some other way (history prepended, rows measured): follow the view.
        match (self.placed, self.seen) {
            (Some(placed), Some(seen)) if (reported - seen).abs() < 0.01 => placed,
            _ => reported,
        }
    }

    /// Advance to `clock`; the new offset to place, if it moves.
    pub fn step(&mut self, clock: f64) -> Option<f32> {
        let (reported, max) = self.source.as_ref()?();
        let offset = self.offset(reported);
        let dt = self.clock.map_or(1.0 / 120.0, |last| (clock - last).clamp(0.0, 0.05)) as f32;
        self.clock = Some(clock);
        let mut by = std::mem::take(&mut self.pending);
        if self.remaining.abs() > 0.25 || self.vel.abs() > 2.0 {
            let omega = std::f32::consts::TAU / NOTCH_RESPONSE;
            let steps = ((dt / 0.004).ceil() as usize).max(1);
            let h = dt / steps as f32;
            for _ in 0..steps {
                self.vel += (omega * omega * self.remaining - 2.0 * omega * self.vel) * h;
                let d = self.vel * h;
                self.remaining -= d;
                by += d;
            }
            if self.remaining.abs() <= 0.25 && self.vel.abs() <= 2.0 { by += self.remaining; self.remaining = 0.0; self.vel = 0.0; }
        }
        // Near rest, single-point momentum reports can be 40 ms apart. Ease only
        // distance already received, in display time, and land the final fraction.
        if self.release != 0.0 {
            let left = self.release * (-dt / 0.022).exp();
            let left = if left.abs() < 0.0625 { 0.0 } else { left };
            by += self.release - left;
            self.release = left;
        }
        if self.coast.abs() >= TRACKPAD_STOP {
            self.coast *= (-dt / TRACKPAD_TAU).exp();
            by += self.coast * dt;
        } else {
            self.coast = 0.0;
        }
        if by == 0.0 { return None; }
        self.from = offset;
        let target = (offset + by).clamp(0.0, max.max(0.0));
        self.placed = Some(target);
        self.seen = Some(reported);
        // At an end, whatever pushes past it stops.
        if (target <= 0.0 && by < 0.0) || (target >= max && by > 0.0) {
            self.remaining = 0.0;
            self.vel = 0.0;
            self.coast = 0.0;
            self.release = 0.0;
        }
        ((target - offset).abs() > 0.01).then_some(target)
    }
}

/// `NEOISM_RUNE_TRACE_SCROLL=1`: each stepped frame's reported offset, content end and placement.
static TRACE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("NEOISM_RUNE_TRACE_SCROLL").is_some());

/// A step a view's owner places itself (`Scrollers::own`): from this offset to that one.
pub struct Move {
    pub key: String,
    pub from: f32,
    pub to: f32,
}

/// Every scroll view's scroller, by its Rune key.
#[derive(Default)]
pub struct Scrollers {
    views: HashMap<String, Scroller>,
    /// Views whose steps are handed to their owner instead of placed here (`Scrollers::own`).
    owned: std::collections::HashSet<String>,
    moves: Vec<Move>,
    /// Views that scroll sideways (`Scrollers::sideways`): their steps place `x`.
    across: std::collections::HashSet<String>,
}

impl Scrollers {
    pub fn wheel(&mut self, key: &str, e: &WheelEvent, notch_px: f32, source: Source) {
        let view = self.views.entry(key.to_owned()).or_default();
        if !e.precise && e.dy > 0.0 && key.starts_with("conversation:") {
            // An upward notch must not be spent braking a downward glide.
            view.remaining = view.remaining.min(0.0);
            view.vel = view.vel.min(0.0);
            let (offset, max) = source();
            if max - offset <= 1.0 && view.pending == 0.0 {
                // Clear the bottom pin before streaming can absorb a subpixel spring step.
                let lead = (e.dy / NOTCH * notch_px).min(3.0);
                view.pending = -lead;
                view.remaining += lead;
            }
        }
        view.wheel(e, notch_px, source);
    }

    /// Hand this view's steps to its owner (`take_moves`) rather than placing them at an
    /// absolute offset. A transcript holds a row in place instead: an offset placed in the
    /// frame its rows are measured (an older page just landed) wins over Rune keeping the
    /// reader's row where it was, and the view jumps by the difference.
    pub fn own(&mut self, key: &str) {
        if !self.owned.contains(key) { self.owned.insert(key.to_owned()); }
    }

    /// A sideways delta for a horizontal view (a wide table), in points along it: the same
    /// platform scroll policy as a vertical one, placed on `x`. Keep the original event's
    /// phase, momentum and modifiers when remapping its selected axis.
    pub fn sideways(&mut self, key: &str, e: &WheelEvent, delta: f32, notch_px: f32, source: Source, tx: &mut Tx) {
        if delta == 0.0 { return; }
        if !self.across.contains(key) { self.across.insert(key.to_owned()); }
        let mut remapped = *e;
        remapped.dx = 0.0;
        remapped.dy = delta;
        take(self, key, &remapped, notch_px, source, tx);
    }

    /// This frame's steps of owned views.
    pub fn take_moves(&mut self) -> Vec<Move> { std::mem::take(&mut self.moves) }

    /// Glide a view to `target` (a cursor jump, a goto-line), the far part of a long trip cut
    /// at once so only the last `reach` points animate (Neovide's long-jump rule).
    pub fn glide_to(&mut self, key: &str, offset: f32, target: f32, reach: f32, source: Source, tx: &mut Tx) {
        let far = target - offset;
        let start = if far.abs() > reach {
            let near = target - reach * far.signum();
            tx.scroll_to_instant(key.to_owned(), 0.0, near);
            near
        } else { offset };
        let s = self.views.entry(key.to_owned()).or_default();
        s.source = Some(source);
        s.pending = 0.0;
        s.release = 0.0;
        s.coast = 0.0;
        s.remaining = target - start;
        s.placed = Some(start);
        s.seen = Some(offset);
        tx.wake_after(std::time::Duration::ZERO);
    }

    /// Stop a view's motion (the app moved it itself: a jump, following new output).
    pub fn stop(&mut self, key: &str) { self.views.remove(key); }

    /// Step every moving view one frame. Returns whether any moved or still moves.
    pub fn step(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let mut any = false;
        let Scrollers { views, owned, moves, across } = self;
        views.retain(|key, scroller| {
            let to = scroller.step(clock);
            if *TRACE { if let Some((offset, max)) = scroller.source.as_ref().map(|s| s()) { eprintln!("[scroll] {key} clock={clock:.4} offset={offset:.2} max={max:.2} to={to:?}"); } }
            match to {
                Some(to) if owned.contains(key) => moves.push(Move { key: key.clone(), from: scroller.from, to }),
                Some(to) if across.contains(key) => tx.scroll_to_x(key.clone(), to),
                Some(to) => tx.scroll_to_instant(key.clone(), 0.0, to),
                None => {}
            }
            let moving = scroller.moving();
            // Precise macOS deltas have no synthetic tail, but their placements
            // still need the display heartbeat, especially in an otherwise idle editor.
            any |= moving || to.is_some();
            moving
        });
        any
    }
}

/// A wheel handler body for a view whose scroll mirror is `source`: horizontal trackpad swipes
/// are left to Rune; everything vertical goes through the shared scroller.
pub fn handle(app_scrollers: &mut Scrollers, key: &str, e: &WheelEvent, notch_px: f32, source: Source, tx: &mut Tx) -> bool {
    if !take(app_scrollers, key, e, notch_px, source, tx) { return false; }
    tx.live_only();
    true
}

/// `handle` for a view whose handler changed state the view reads (it re-runs).
pub fn take(app_scrollers: &mut Scrollers, key: &str, e: &WheelEvent, notch_px: f32, source: Source, tx: &mut Tx) -> bool {
    #[cfg(target_os = "macos")]
    if key.starts_with("conversation:") || app_scrollers.across.contains(key) {
        if !e.momentum && (e.phase == rune::GesturePhase::Began || e.dy != 0.0) {
            if let Some(s) = app_scrollers.views.get_mut(key) { s.release = 0.0; }
        } else if e.precise && e.momentum && e.dy != 0.0 && e.dx.abs() <= e.dy.abs() {
            let s = app_scrollers.views.entry(key.to_owned()).or_default();
            let (reported, max) = source();
            let at = (s.offset(reported) + s.pending + s.release).clamp(0.0, max.max(0.0));
            s.release += (at - e.dy).clamp(0.0, max.max(0.0)) - at;
            s.source = Some(source);
            tx.wake_after(std::time::Duration::ZERO);
            return true;
        }
    }
    if e.dy == 0.0 || (e.precise && e.dx.abs() > e.dy.abs()) { return false; }
    app_scrollers.wheel(key, e, notch_px, source);
    tx.wake_after(std::time::Duration::ZERO);
    true
}
