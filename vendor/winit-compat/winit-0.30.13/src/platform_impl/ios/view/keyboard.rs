use std::time::{Duration, Instant};

/// A docked keyboard's bottom occlusion as UIKit dismisses it. The caller takes the max with
/// the hardware safe area, so a keyboard never takes the home-indicator padding with it.
#[derive(Clone, Copy, Default)]
pub(super) struct Dismissal {
    transition: Option<Transition>,
}

#[derive(Clone, Copy)]
struct Transition {
    from: f32,
    started: Instant,
    duration: Duration,
    curve: i64,
}

impl Dismissal {
    pub(super) fn start(&mut self, from: f32, now: Instant, seconds: f64, curve: i64) {
        // willHide and willChangeFrame can describe the same dismissal. A late notification
        // must not restart the animation that already began at responder resignation.
        if self.transition.is_some() || from <= 0.0 || !seconds.is_finite() || seconds <= 0.0 {
            return;
        }
        let duration = Duration::from_secs_f64(seconds.min(1.0));
        self.transition = Some(Transition { from, started: now, duration, curve });
    }

    pub(super) fn sample(self, now: Instant) -> (f32, bool) {
        let Some(t) = self.transition else { return (0.0, false) };
        let elapsed = now.saturating_duration_since(t.started);
        if elapsed >= t.duration {
            return (0.0, false);
        }
        let progress = elapsed.as_secs_f32() / t.duration.as_secs_f32();
        (t.from * (1.0 - ease(progress, t.curve)), true)
    }
}

fn ease(time: f32, curve: i64) -> f32 {
    let (x1, y1, x2, y2) = match curve {
        1 => (0.42, 0.0, 1.0, 1.0), // ease in
        2 => (0.0, 0.0, 0.58, 1.0), // ease out
        3 => return time,           // linear
        0 => (0.42, 0.0, 0.58, 1.0), // ease in/out
        // UIKit also reports a private keyboard curve (7). Approximate its quick start
        // and smooth finish, but still land at the actual duration from the notification.
        _ => (0.25, 0.1, 0.25, 1.0),
    };
    if time <= 0.0 || time >= 1.0 { return time; }
    let bezier = |t: f32, p: f32, q: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * p + 3.0 * u * t * t * q + t * t * t
    };
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..14 {
        let mid = (lo + hi) * 0.5;
        if bezier(mid, x1, x2) < time { lo = mid; } else { hi = mid; }
    }
    bezier((lo + hi) * 0.5, y1, y2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_starts_on_the_next_frame_and_lands_on_time() {
        let mut dismissal = Dismissal::default();
        let now = Instant::now();
        dismissal.start(320.0, now, 0.25, 7);
        assert_eq!(dismissal.sample(now), (320.0, true));
        let (first, active) = dismissal.sample(now + Duration::from_millis(16));
        assert!(first < 320.0 && active);
        let (mid, active) = dismissal.sample(now + Duration::from_millis(125));
        assert!(mid < first && mid > 0.0 && active);
        assert_eq!(dismissal.sample(now + Duration::from_millis(250)), (0.0, false));
    }

    #[test]
    fn duplicate_dismissal_does_not_restart_and_reopening_cancels_it() {
        let mut dismissal = Dismissal::default();
        let now = Instant::now();
        dismissal.start(320.0, now, 0.25, 0);
        let later = now + Duration::from_millis(100);
        let before = dismissal.sample(later);
        dismissal.start(320.0, later, 0.25, 0);
        assert_eq!(dismissal.sample(later), before);
        dismissal = Dismissal::default();
        assert_eq!(dismissal.sample(later), (0.0, false));
        dismissal.start(320.0, later, 0.0, 0);
        assert_eq!(dismissal.sample(later), (0.0, false));
    }
}