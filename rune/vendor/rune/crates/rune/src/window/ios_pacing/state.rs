//! The display link earns pacing ownership by delivering a tick; a stalled link
//! cannot restart until the scrolling interaction has ended.
use std::time::{Duration, Instant};

const STALL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Default)]
pub(crate) struct Schedule {
    started: Option<Instant>,
    tick: Option<Instant>,
    failed: bool,
}

impl Schedule {
    pub(crate) fn active(self) -> bool { self.started.is_some() }
    pub(crate) fn paced(self) -> bool { self.tick.is_some() }
    /// Once the link has proved it is ticking, UIKit paints and live updates
    /// during a scroll must share its next frame, not submit another drawable.
    /// Startup, rest and watchdog recovery still use ordinary redraws.
    pub(crate) fn wait_for_tick(self, scrolling: bool, pending: bool) -> bool {
        scrolling && self.paced() && !pending
    }
    pub(crate) fn deadline(self) -> Option<Instant> { self.tick.or(self.started).map(|at| at + STALL) }

    pub(crate) fn set_active(&mut self, active: bool, now: Instant) {
        if !active { *self = Self::default(); }
        else if !self.failed && self.started.is_none() { self.started = Some(now); }
    }

    pub(crate) fn delivered(&mut self, now: Instant) {
        if self.active() { self.tick = Some(now); }
    }

    pub(crate) fn expire(&mut self, now: Instant) -> bool {
        if !self.deadline().is_some_and(|due| now >= due) { return false; }
        *self = Self { failed: true, ..Self::default() };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_keeps_normal_redraws_until_a_tick_and_cannot_extend_its_timeout() {
        let now = Instant::now();
        let mut s = Schedule::default();
        s.set_active(true, now);
        assert!(s.active());
        assert!(!s.paced());
        assert!(!s.wait_for_tick(true, false));
        s.set_active(true, now + Duration::from_millis(40));
        assert_eq!(s.deadline(), Some(now + STALL));
        s.delivered(now + Duration::from_millis(45));
        assert!(s.paced());
        assert!(s.wait_for_tick(true, false));
        assert!(!s.wait_for_tick(true, true));
        assert!(!s.wait_for_tick(false, false));
        assert_eq!(s.deadline(), Some(now + Duration::from_millis(145)));
    }

    #[test]
    fn late_tick_does_not_trigger_restart_loop_or_override_recovery() {
        let now = Instant::now();
        let mut s = Schedule::default();
        s.set_active(true, now);
        assert!(!s.expire(now + Duration::from_millis(99)));
        assert!(s.expire(now + STALL));
        for ms in [101, 125, 200] {
            s.set_active(true, now + Duration::from_millis(ms));
            s.delivered(now + Duration::from_millis(ms));
            assert!(!s.active());
            assert!(!s.paced());
            assert!(s.deadline().is_none());
        }
        s.set_active(false, now + Duration::from_millis(210));
        s.set_active(true, now + Duration::from_millis(220));
        assert!(s.active());
    }

    #[test]
    fn variable_refresh_and_rest_do_not_leave_a_watchdog_armed() {
        let now = Instant::now();
        let mut s = Schedule::default();
        s.set_active(true, now);
        for ms in [8, 16, 33, 66, 83] {
            let at = now + Duration::from_millis(ms);
            assert!(!s.expire(at));
            s.delivered(at);
        }
        s.set_active(false, now + Duration::from_millis(90));
        assert!(!s.paced());
        assert!(s.deadline().is_none());
    }
}