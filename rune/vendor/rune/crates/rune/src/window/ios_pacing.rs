//! Pace an active scroll from Core Animation, not from drawable backpressure.
use std::{cell::Cell, time::{Duration, Instant}};
use objc2_video::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_video::encode::{Encode, Encoding};
use objc2_video::rc::Retained;
use objc2_video::runtime::{AnyClass, AnyObject, NSObject};
use objc2_foundation_video::NSString;
mod state;
use state::Schedule;

#[repr(C)]
#[derive(Clone, Copy)]
struct FrameRateRange { minimum: f32, maximum: f32, preferred: f32 }
// SAFETY: matches QuartzCore's CAFrameRateRange, three consecutive floats.
unsafe impl Encode for FrameRateRange {
    const ENCODING: Encoding = Encoding::Struct("CAFrameRateRange", &[f32::ENCODING; 3]);
}

struct Tick { target: Cell<Option<(Instant, Duration)>>, wake: crate::Waker }

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneIOSDisplayTick"]
    #[ivars = Tick]
    struct Target;

    impl Target {
        #[unsafe(method(tick:))]
        fn tick(&self, link: &AnyObject) {
            #[link(name = "QuartzCore", kind = "framework")]
            unsafe extern "C" { fn CACurrentMediaTime() -> f64; }
            // SAFETY: CADisplayLink invokes this selector on the main run loop with itself.
            let (previous, target, media_now): (f64, f64, f64) = unsafe {
                (msg_send![link, timestamp], msg_send![link, targetTimestamp], CACurrentMediaTime())
            };
            let Ok(period) = Duration::try_from_secs_f64(target - previous) else { return };
            let now = Instant::now();
            // Keep the display's time base even if UIKit invokes us a little
            // late. Substituting `now` injects callback jitter into momentum.
            let Ok(delay) = Duration::try_from_secs_f64((target - media_now).abs()) else { return };
            let deadline = if target >= media_now { now.checked_add(delay) } else { now.checked_sub(delay) };
            let Some(deadline) = deadline else { return };
            let tick = self.ivars();
            if let Some(at) = super::ios_scroll_trace_time() {
                eprintln!("[ios-scroll] callback={at:.6} target={target:.6} period_ms={:.3}", period.as_secs_f64() * 1000.0);
            }
            // If the event loop was busy, replace the stale deadline rather than enqueue another draw.
            if tick.target.replace(Some((deadline, period))).is_none() { (tick.wake)(); }
        }
    }
);

pub(super) struct DisplayLink {
    link: Retained<AnyObject>,
    target: Retained<Target>,
    schedule: Cell<Schedule>,
    period: Cell<Duration>,
}

impl DisplayLink {
    pub(super) fn new(wake: crate::Waker) -> Option<Self> {
        let disabled = std::env::var_os("RUNE_IOS_DISABLE_DISPLAY_LINK").is_some();
        let class = AnyClass::get(c"CADisplayLink");
        let run_loop = AnyClass::get(c"NSRunLoop");
        if super::ios_scroll_trace_time().is_some() {
            eprintln!("[ios-scroll] scheduler disabled={disabled} display_class={} loop_class={}", class.is_some(), run_loop.is_some());
        }
        if disabled { return None; }
        let (class, run_loop) = (class?, run_loop?);
        let target = Target::alloc().set_ivars(Tick { target: Cell::new(None), wake });
        // SAFETY: the window is created on the main thread. This path is used on iOS 16+.
        let (target, link) = unsafe {
            let target: Retained<Target> = msg_send![super(target), init];
            let link: Retained<AnyObject> = msg_send![class, displayLinkWithTarget: &*target, selector: sel!(tick:)];
            let _: () = msg_send![&*link, setPreferredFrameRateRange: FrameRateRange { minimum: 60.0, maximum: 120.0, preferred: 120.0 }];
            let _: () = msg_send![&*link, setPaused: true];
            let main: Retained<AnyObject> = msg_send![run_loop, mainRunLoop];
            // winit drains user events only in default mode. A common-mode callback cannot
            // drive that event loop while UIKit is tracking in a different mode.
            let mode = NSString::from_str("kCFRunLoopDefaultMode");
            let _: () = msg_send![&*link, addToRunLoop: &*main, forMode: &*mode];
            (target, link)
        };
        Some(Self { link, target, schedule: Cell::new(Schedule::default()), period: Cell::new(Duration::from_micros(16_667)) })
    }

    pub(super) fn running(&self) -> bool { self.schedule.get().paced() }

    pub(super) fn pending(&self) -> bool { self.schedule.get().active() && self.target.ivars().target.get().is_some() }

    pub(super) fn wait_for_tick(&self, scrolling: bool) -> bool {
        self.schedule.get().wait_for_tick(scrolling, self.pending())
    }

    pub(super) fn fallback_at(&self) -> Option<Instant> { self.schedule.get().deadline() }

    pub(super) fn recover_if_stalled(&mut self, now: Instant) -> bool {
        let mut schedule = self.schedule.get();
        if !schedule.expire(now) { return false; }
        self.schedule.set(schedule);
        self.target.ivars().target.set(None);
        // SAFETY: the host and display link are owned by the main thread.
        unsafe { let _: () = msg_send![&*self.link, setPaused: true]; }
        if let Some(at) = super::ios_scroll_trace_time() { eprintln!("[ios-scroll] scheduler_stalled={at:.6}"); }
        true
    }

    pub(super) fn set_running(&mut self, running: bool) {
        let mut schedule = self.schedule.get();
        let was_active = schedule.active();
        schedule.set_active(running, Instant::now());
        self.schedule.set(schedule);
        let running = schedule.active();
        if was_active == running { return; }
        if let Some(at) = super::ios_scroll_trace_time() {
            eprintln!("[ios-scroll] scheduler_running={running} at={at:.6}");
        }
        self.target.ivars().target.set(None);
        // SAFETY: only the main-thread window host pauses and resumes this link.
        unsafe { let _: () = msg_send![&*self.link, setPaused: !running]; }
        // UIKit can paint after AboutToWait. Force a new turn so the watchdog is armed
        // even if the first callback never arrives. No drawable is rendered by this wake.
        if running { (self.target.ivars().wake)(); }
    }

    pub(super) fn take_target(&self) -> Option<Instant> {
        let (at, period) = self.target.ivars().target.take()?;
        let mut schedule = self.schedule.get();
        schedule.delivered(Instant::now());
        self.schedule.set(schedule);
        self.period.set(period);
        if crate::window::ios_scroll_trace_time().is_some() {
            eprintln!("[ios-scroll] display_tick_ms={:.3}", period.as_secs_f64() * 1000.0);
        }
        Some(at)
    }

    pub(super) fn period(&self) -> Duration { self.period.get() }
}

impl Drop for DisplayLink {
    fn drop(&mut self) {
        // SAFETY: invalidate on the same main thread that added it, releasing the target.
        unsafe { let _: () = msg_send![&*self.link, invalidate]; }
    }
}