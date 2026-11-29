//! Wall-clock NES frame scheduling, independent of the display refresh rate.
//!
//! A slow LVGL/GPU pass must reduce only the number of presented pictures, not
//! the number of emulated frames. Each pump tick asks for a bounded batch; the
//! caller advances every frame in that batch but renders and publishes only its
//! last frame. Time is compared with wrapping signed subtraction, so the u32
//! microsecond clock can wrap during a long session without stopping the game.

use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};

/// One NTSC frame: 1,000,000 * 29,780 / 1,789,773, truncated to microseconds.
pub const FRAME_PERIOD_US: u32 = 16_639;

/// Maximum frames emulated by one UI-timer callback.
///
/// Three frames bound a callback at ~28 ms of emulation. Larger batches are
/// what made 0.9.6 stutter: the LVGL task cannot refresh the panel while a
/// batch runs, so a five-frame catch-up froze the UI for ~46 ms and the next
/// refresh landed late, which produced more backlog — a self-sustaining
/// oscillation between "too many frames" and "no frames".
pub const MAX_CATCHUP_FRAMES: u32 = 3;

/// Frames per displayed picture when the device keeps up.
///
/// Emulating one frame costs ~9.3 ms on this watch and a landscape refresh
/// costs another ~13 ms, so publishing every frame (16.6 ms of game time)
/// cannot fit: the display would steal the emulator's time and the game would
/// fall behind. Two frames give a steady ~30 fps picture while the NES keeps
/// its own 60.1 fps.
pub const PUBLISH_MIN_FRAMES: u32 = 2;

/// Most frames one picture may aggregate when the device cannot keep up.
/// Matches [`MAX_CATCHUP_FRAMES`]: a picture can only aggregate what one
/// callback is allowed to emulate.
pub const PUBLISH_MAX_FRAMES: u32 = MAX_CATCHUP_FRAMES;

/// Consecutive pictures that left frames behind before the interval grows:
/// the device is short of time, so show fewer pictures.
///
/// The interval only ever widens, and `reset()` re-evaluates from the fast
/// cadence. Narrowing it again after a calm run would make the cadence
/// oscillate: 30 fps cannot quite hold, so it drops to 20 fps, which leaves
/// slack, so it rises to 30 fps, which falls behind again — a visible speed
/// wobble every few seconds for no gain.
const STRAIN_LIMIT: u32 = 4;

/// A gap beyond this is a suspend/stall, not useful real-time backlog.
pub const STALL_RESET_US: u32 = 500_000;

/// The work due at one pump tick.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FramePlan {
    /// Scheduled timestamp of the first frame in this batch.
    pub first_due_us: u32,
    /// Number of NES frames to emulate. Zero means the pump was early.
    pub steps: u32,
    /// Full, uncapped number of frames that were due. For diagnostics only.
    pub due_frames: u32,
    /// Whether a long stall caused the schedule to be re-anchored at `now`.
    pub stalled: bool,
}

impl FramePlan {
    pub const fn idle() -> Self {
        Self {
            first_due_us: 0,
            steps: 0,
            due_frames: 0,
            stalled: false,
        }
    }

    /// Frames deliberately abandoned by a long-stall reset.
    ///
    /// Ordinary backlog over the per-tick cap is deferred, not dropped: the
    /// next callback continues from the old deadline and catches it up.
    pub fn discarded(self) -> u32 {
        if self.stalled {
            self.due_frames.saturating_sub(self.steps)
        } else {
            0
        }
    }
}

/// Shared schedule state. It lives in statics in the device module, but the
/// same type is instantiated locally by the host tests.
pub struct FrameFlow {
    next_due_us: AtomicU32,
    anchored: AtomicU8,
    keep_speed: AtomicU8,
}

impl FrameFlow {
    pub const fn new() -> Self {
        Self {
            next_due_us: AtomicU32::new(0),
            anchored: AtomicU8::new(0),
            keep_speed: AtomicU8::new(1),
        }
    }

    /// Forgets the old deadline. The next plan starts one frame immediately;
    /// paused wall time is never replayed as game time.
    pub fn reset(&self) {
        self.next_due_us.store(0, Ordering::Release);
        self.anchored.store(0, Ordering::Release);
    }

    /// Selects whether the NES keeps its own clock when the display cannot
    /// show every frame.
    ///
    /// On (the default) the schedule catches up, so a 30-45 fps display still
    /// plays the game at 60.10 fps. Off restores the pre-0.9.6 behaviour: one
    /// frame per due tick, re-anchored at the present, so the *display* rate
    /// becomes the game's rate and the game runs slow. The schedule is reset
    /// so a mid-game change cannot replay the old mode's backlog.
    pub fn set_keep_speed(&self, on: bool) {
        self.keep_speed.store(on as u8, Ordering::Release);
        self.reset();
    }

    pub fn keeps_speed(&self) -> bool {
        self.keep_speed.load(Ordering::Acquire) != 0
    }

    /// Returns the bounded batch due at `now_us` without changing the schedule.
    pub fn plan(&self, now_us: u32) -> FramePlan {
        if self.anchored.load(Ordering::Acquire) == 0 {
            return FramePlan {
                first_due_us: now_us,
                steps: 1,
                due_frames: 1,
                stalled: false,
            };
        }

        let due = self.next_due_us.load(Ordering::Acquire);
        // This is the wrapping-safe form of `now_us - due`: values within one
        // signed-u32 half-range retain their ordering across the wrap.
        let late = now_us.wrapping_sub(due) as i32;
        if late < 0 {
            return FramePlan::idle();
        }
        let late = late as u32;
        let due_frames = late / FRAME_PERIOD_US + 1;
        if late > STALL_RESET_US {
            return FramePlan {
                first_due_us: now_us,
                steps: 1,
                due_frames,
                stalled: true,
            };
        }
        if !self.keeps_speed() {
            // The display's rate is the game's rate: emulate one frame, then
            // move the deadline to the present instead of working off a
            // backlog. `first_due_us = now_us` is what makes `commit` re-anchor
            // rather than schedule the next frame in the past.
            return FramePlan {
                first_due_us: now_us,
                steps: 1,
                due_frames,
                stalled: false,
            };
        }

        FramePlan {
            first_due_us: due,
            steps: due_frames.min(MAX_CATCHUP_FRAMES),
            due_frames,
            stalled: false,
        }
    }

    /// Commits only frames that actually completed successfully.
    ///
    /// The old scheduler also discarded all remaining time whenever its cap
    /// was reached. This one retains ordinary backlog for the next tick; only
    /// `plan.stalled` deliberately abandons the pre-stall interval.
    pub fn commit(&self, plan: FramePlan, completed: u32) {
        if plan.steps == 0 {
            return;
        }
        let completed = completed.min(plan.steps);
        let next = if completed == 0 {
            plan.first_due_us
        } else {
            plan.first_due_us
                .wrapping_add(completed.wrapping_mul(FRAME_PERIOD_US))
        };
        self.next_due_us.store(next, Ordering::Release);
        self.anchored.store(1, Ordering::Release);
    }

    #[cfg(test)]
    fn next_due(&self) -> u32 {
        self.next_due_us.load(Ordering::Acquire)
    }
}

/// Decides when the emulated picture is worth showing.
///
/// The old code published on every timer tick. Because a landscape refresh
/// costs about as much as two emulated frames, that turned into a feedback
/// loop: the refresh ate the emulator's time, the next tick fell behind, its
/// batch grew, and the panel got pictures at irregular intervals — the visible
/// stutter. Gating on *emulated frames* instead of ticks makes the picture
/// cadence fixed in game time, so the interval is constant even when a batch
/// runs long.
///
/// The interval adapts only upwards: four consecutive pictures that left
/// frames behind mean the device, not the schedule, is the limit, so the next
/// picture aggregates three frames instead of two.
pub struct PublishGate {
    every: AtomicU32,
    pending: AtomicU32,
    strained: AtomicU32,
    enabled: AtomicU8,
}

impl PublishGate {
    pub const fn new() -> Self {
        Self {
            every: AtomicU32::new(PUBLISH_MIN_FRAMES),
            pending: AtomicU32::new(0),
            strained: AtomicU32::new(0),
            enabled: AtomicU8::new(1),
        }
    }

    pub fn reset(&self) {
        self.every.store(PUBLISH_MIN_FRAMES, Ordering::Release);
        self.pending.store(0, Ordering::Release);
        self.strained.store(0, Ordering::Release);
    }

    /// Enables or disables the fixed picture cadence.
    ///
    /// Disabled: every emulated frame is published, which is the 0.9.5
    /// behaviour. It matches [`FrameFlow::set_keep_speed`] being off — the
    /// display rate and the game rate are the same thing again.
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on as u8, Ordering::Release);
        self.reset();
    }

    fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire) != 0
    }

    /// Frames per picture currently in effect.
    pub fn every(&self) -> u32 {
        if self.enabled() {
            self.every.load(Ordering::Acquire)
        } else {
            1
        }
    }

    /// Whether a batch of `steps` frames will complete the next picture.
    /// Called before emulating so the last frame of the batch is the only one
    /// that has to draw pixels.
    pub fn peek(&self, steps: u32) -> bool {
        if !self.enabled() {
            return true;
        }
        let every = self.every.load(Ordering::Acquire).max(1);
        self.pending.load(Ordering::Acquire) + steps >= every
    }

    /// Records a finished batch and returns whether this batch is the picture.
    ///
    /// `deferred` is the number of due frames the batch could not fit; it is
    /// the signal that the device, not the schedule, is the limit.
    pub fn commit(&self, steps: u32, deferred: u32) -> bool {
        if !self.enabled() {
            self.pending.store(0, Ordering::Relaxed);
            self.strained.store(0, Ordering::Relaxed);
            return true;
        }
        let every = self.every.load(Ordering::Acquire).max(1);
        let pending = self.pending.load(Ordering::Acquire) + steps;
        if pending < every {
            self.pending.store(pending, Ordering::Release);
            return false;
        }
        self.pending.store(0, Ordering::Release);

        if deferred == 0 {
            self.strained.store(0, Ordering::Relaxed);
        } else {
            let strained = self.strained.load(Ordering::Relaxed) + 1;
            if strained >= STRAIN_LIMIT && every < PUBLISH_MAX_FRAMES {
                self.every.store(every + 1, Ordering::Release);
                self.strained.store(0, Ordering::Relaxed);
            } else {
                self.strained.store(strained, Ordering::Relaxed);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(flow: &FrameFlow, now_us: u32) -> FramePlan {
        let plan = flow.plan(now_us);
        flow.commit(plan, plan.steps);
        plan
    }

    #[test]
    fn first_tick_and_early_ticks() {
        let flow = FrameFlow::new();
        assert_eq!(run(&flow, 1_000).steps, 1);
        assert_eq!(flow.next_due(), 17_639);
        assert_eq!(run(&flow, 17_638).steps, 0);
        assert_eq!(run(&flow, 17_639).steps, 1);
    }

    #[test]
    fn nominal_clock_does_not_run_at_timer_rate() {
        let flow = FrameFlow::new();
        let mut frames = 0u32;
        let mut now = 1_000u32;
        for _ in 0..3_600 {
            frames += run(&flow, now).steps;
            now = now.wrapping_add(16_000);
        }
        let elapsed = 3_599 * 16_000;
        let expected = 1 + elapsed / FRAME_PERIOD_US;
        assert!((frames as i32 - expected as i32).unsigned_abs() <= 1);
    }

    fn assert_real_time_at_pump_period(period_us: u32, seconds: u32, tolerance: i32) {
        let flow = FrameFlow::new();
        let mut frames = 0u32;
        let mut now = 1_000u32;
        let ticks = seconds * 1_000_000 / period_us;
        for _ in 0..ticks {
            frames += run(&flow, now).steps;
            now = now.wrapping_add(period_us);
        }
        let elapsed = (ticks - 1) * period_us;
        let expected = 1 + elapsed / FRAME_PERIOD_US;
        assert!(
            (frames as i32 - expected as i32).unsigned_abs() as i32 <= tolerance,
            "period={period_us} frames={frames} expected={expected}"
        );
    }

    #[test]
    fn low_display_rates_keep_ntsc_speed() {
        // The measured landscape case, sustained for ten minutes.
        assert_real_time_at_pump_period(22_000, 600, 1);
        // Regular two/three-frame catch-up, for two minutes each.
        assert_real_time_at_pump_period(33_000, 120, 1);
        // 20 fps is the slowest rate a three-frame batch can serve: 3 * 16639
        // = 49.917 ms against a 50 ms pump leaves 83 us per tick, i.e. 0.17 %
        // of game time, which is the cap's own limit and not a scheduling leak.
        assert_real_time_at_pump_period(50_000, 120, 30);
    }

    #[test]
    fn cap_retains_backlog_instead_of_discarding_time() {
        let flow = FrameFlow::new();
        run(&flow, 1_000);
        let now = 1_000 + FRAME_PERIOD_US * 8;
        // The first frame ran at t=0, so t=P..8P gives eight due frames.
        let plan = run(&flow, now);
        assert_eq!(plan.due_frames, 8);
        assert_eq!(plan.steps, MAX_CATCHUP_FRAMES);
        assert_eq!(plan.discarded(), 0);
        assert_eq!(plan.due_frames - plan.steps, 5);
        assert!(!plan.stalled);
        assert_eq!(flow.next_due(), 1_000 + FRAME_PERIOD_US * 4);

        // No catch-up time is thrown away: the following tick continues from
        // the old schedule instead of being re-anchored to "now".
        let next = flow.plan(now);
        assert_eq!(next.first_due_us, 1_000 + FRAME_PERIOD_US * 4);
        assert_eq!(next.steps, 3);
    }

    #[test]
    fn long_stall_runs_one_frame_and_reanchors() {
        let flow = FrameFlow::new();
        run(&flow, 1_000);
        let now = 1_000 + STALL_RESET_US + FRAME_PERIOD_US + 1;
        let plan = run(&flow, now);
        assert!(plan.stalled);
        assert_eq!(plan.steps, 1);
        assert!(plan.discarded() > MAX_CATCHUP_FRAMES);
        assert_eq!(flow.next_due(), now + FRAME_PERIOD_US);
    }

    #[test]
    fn failed_frames_do_not_advance_the_schedule() {
        let flow = FrameFlow::new();
        run(&flow, 1_000);
        let now = 1_000 + FRAME_PERIOD_US * 5;
        let plan = flow.plan(now);
        assert_eq!(plan.steps, MAX_CATCHUP_FRAMES);
        flow.commit(plan, 2);
        assert_eq!(flow.next_due(), 1_000 + FRAME_PERIOD_US * 3);
        // Two frames were committed, so the remaining three are still due and
        // the next batch starts exactly there.
        assert_eq!(flow.plan(now).steps, 3);
    }

    #[test]
    fn zero_and_wraparound_are_safe() {
        let flow = FrameFlow::new();
        assert_eq!(run(&flow, 0).steps, 1);

        let near_wrap = u32::MAX - FRAME_PERIOD_US / 2;
        let flow = FrameFlow::new();
        run(&flow, near_wrap);
        let after_wrap = near_wrap.wrapping_add(FRAME_PERIOD_US * 2);
        let plan = run(&flow, after_wrap);
        assert_eq!(plan.steps, 2);
        assert_eq!(run(&flow, after_wrap).steps, 0);
    }

    #[test]
    fn pause_reset_never_replays_paused_time() {
        let flow = FrameFlow::new();
        run(&flow, 1_000);
        flow.reset();
        let plan = run(&flow, 10_000_000);
        assert_eq!(plan.steps, 1);
        assert_eq!(plan.discarded(), 0);
        assert!(!plan.stalled);
        assert_eq!(flow.next_due(), 10_000_000 + FRAME_PERIOD_US);
    }

    #[test]
    fn disabled_keep_speed_runs_one_frame_per_tick_and_reanchors() {
        let flow = FrameFlow::new();
        flow.set_keep_speed(false);
        // 45.45 fps display: the old behaviour runs 45.45 frames per second,
        // i.e. the game itself slows down, and never accumulates a backlog.
        let mut now = 1_000u32;
        for _ in 0..1_000 {
            let plan = run(&flow, now);
            assert_eq!(plan.steps, 1);
            assert_eq!(plan.discarded(), 0);
            // Deadline is the present, not the missed one: no catch-up.
            assert_eq!(flow.next_due(), now + FRAME_PERIOD_US);
            now = now.wrapping_add(22_000);
        }
    }

    #[test]
    fn re_enabling_keep_speed_starts_a_clean_schedule() {
        let flow = FrameFlow::new();
        flow.set_keep_speed(false);
        run(&flow, 1_000);
        run(&flow, 23_000);
        flow.set_keep_speed(true);
        let plan = run(&flow, 90_000_000);
        assert_eq!(plan.steps, 1);
        assert_eq!(plan.discarded(), 0);
        assert_eq!(flow.next_due(), 90_000_000 + FRAME_PERIOD_US);
    }

    #[test]
    fn disabled_gate_publishes_every_frame() {
        let gate = PublishGate::new();
        gate.set_enabled(false);
        assert_eq!(gate.every(), 1);
        for _ in 0..10 {
            assert!(gate.peek(1));
            assert!(gate.commit(1, PUBLISH_MAX_FRAMES));
        }
        // Re-enabling restores the two-frame cadence.
        gate.set_enabled(true);
        assert_eq!(gate.every(), PUBLISH_MIN_FRAMES);
        assert!(!gate.peek(1));
    }

    #[test]
    fn gate_holds_the_picture_until_it_is_due() {
        let gate = PublishGate::new();
        assert_eq!(gate.every(), PUBLISH_MIN_FRAMES);
        assert!(!gate.peek(1));
        assert!(!gate.commit(1, 0));
        assert!(gate.peek(1));
        assert!(gate.commit(1, 0));
        // The counter resets with the picture, not with the tick.
        assert!(!gate.commit(1, 0));
        assert!(gate.commit(1, 0));
    }

    #[test]
    fn gate_peek_matches_commit() {
        let gate = PublishGate::new();
        for steps in [1u32, 2, 3, 1, 1, 2] {
            let peek = gate.peek(steps);
            assert_eq!(peek, gate.commit(steps, 0), "steps={steps}");
        }
    }

    #[test]
    fn gate_stretches_when_a_picture_keeps_leaving_frames_behind() {
        let gate = PublishGate::new();
        for _ in 0..STRAIN_LIMIT - 1 {
            assert!(gate.commit(PUBLISH_MIN_FRAMES, 1));
        }
        assert_eq!(gate.every(), PUBLISH_MIN_FRAMES);
        // The fourth strained picture widens the interval: the device is the
        // limit, so show fewer pictures instead of queueing more work.
        assert!(gate.commit(PUBLISH_MIN_FRAMES, 1));
        assert_eq!(gate.every(), PUBLISH_MIN_FRAMES + 1);
    }

    #[test]
    fn gate_keeps_the_wider_cadence_until_reset() {
        let gate = PublishGate::new();
        for _ in 0..STRAIN_LIMIT {
            gate.commit(PUBLISH_MIN_FRAMES, 1);
        }
        assert_eq!(gate.every(), PUBLISH_MIN_FRAMES + 1);
        // A calm run must not narrow it again: 30 fps nearly fits, so it would
        // rise, fall behind, widen, and repeat — a visible speed wobble.
        for _ in 0..500 {
            gate.commit(3, 0);
        }
        assert_eq!(gate.every(), PUBLISH_MIN_FRAMES + 1);
        gate.reset();
        assert_eq!(gate.every(), PUBLISH_MIN_FRAMES);
    }

    #[test]
    fn gate_never_exceeds_the_batch_cap() {
        let gate = PublishGate::new();
        for _ in 0..200 {
            gate.commit(PUBLISH_MAX_FRAMES, 2);
        }
        assert_eq!(gate.every(), PUBLISH_MAX_FRAMES);
        assert_eq!(gate.every(), MAX_CATCHUP_FRAMES);
    }
}
