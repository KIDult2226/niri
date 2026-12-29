//! Adaptive frame pacing state for the DRM/TTY backend.
//!
//! See `docs/frame-pacing.md` for the design. This module only contains deterministic
//! policy/state-machine logic so it can be unit tested without a DRM device.

use std::ffi::OsStr;
use std::time::Duration;

use calloop::RegistrationToken;

/// Lower bound of the SurfaceFlinger-style post-composition submit margin (sfOffset).
pub const SF_OFFSET_MIN: Duration = Duration::from_micros(2_500);
/// Upper bound of the SurfaceFlinger-style post-composition submit margin (sfOffset).
pub const SF_OFFSET_MAX: Duration = Duration::from_micros(3_500);
/// Initial post-composition submit margin.
pub const SF_OFFSET_INITIAL: Duration = Duration::from_micros(3_000);
/// Step used when adapting the submit margin or decaying the composition estimate.
pub const SF_OFFSET_STEP: Duration = Duration::from_micros(250);
/// Spare headroom required before the composition estimate is decayed.
pub const OFFSET_RELAX_MARGIN: Duration = Duration::from_micros(500);
/// Consecutive cheaper compositions required before lowering the composition estimate one step.
pub const OFFSET_RELAX_AFTER: u8 = 8;
/// If the late-lock deadline is closer than this, compose immediately rather than risk a late
/// timer wakeup eating the post-composition submit margin.
pub const MIN_TIMER_DELAY: Duration = Duration::from_micros(500);

/// Consecutive missed VBlanks needed to enable adaptive ahead rendering.
pub const AHEAD_TRIGGER_MISSES: u8 = 2;
/// Consecutive normal VBlanks needed to leave adaptive ahead rendering.
pub const AHEAD_RELEASE_VBLANKS: u8 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadlinePlan {
    /// The deadline is still in the future: arm a timer for this monotonic time.
    At(Duration),
    /// The deadline has already passed (or there is no presentation grid yet): render now.
    Immediate,
}

/// Adaptive late-lock deadline lead.
///
/// The effective lead is `compose_estimate + submit_margin`, where `submit_margin` is a
/// SurfaceFlinger-style sfOffset in [2.5 ms, 3.5 ms]. The submit margin is the time between the
/// compositor finishing `queue_frame` and the target VBlank, so the DRM atomic page flip reaches
/// the kernel early enough to latch at that VBlank. It starts at 3.0 ms and grows towards
/// 3.5 ms on missed VBlanks (never below 2.5 ms).
///
/// `compose_estimate` follows the measured `backend.render` duration: it rises immediately and
/// decays slowly (0.25 ms per 8 cheaper frames). The total lead is clamped to one refresh
/// interval; when the full interval is needed the deadline falls on the VBlank itself and
/// `plan_redraw` returns `Immediate`, which falls back to composing right after VBlank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptiveSfOffset {
    offset: Duration,
    compose_estimate: Duration,
    submit_margin: Duration,
    max_lead: Duration,
    stable_frames: u8,
}

impl Default for AdaptiveSfOffset {
    fn default() -> Self {
        Self::new(Duration::from_micros(8_333))
    }
}

impl AdaptiveSfOffset {
    pub fn new(refresh_interval: Duration) -> Self {
        let max_lead = refresh_interval.max(SF_OFFSET_MIN);
        let submit_margin = SF_OFFSET_INITIAL.clamp(SF_OFFSET_MIN, SF_OFFSET_MAX);
        let mut this = Self {
            offset: submit_margin,
            compose_estimate: Duration::ZERO,
            submit_margin,
            max_lead,
            stable_frames: 0,
        };
        this.recompute_offset();
        this
    }

    fn recompute_offset(&mut self) {
        let wanted = self.compose_estimate.saturating_add(self.submit_margin);
        self.offset = wanted.clamp(SF_OFFSET_MIN, self.max_lead);
    }

    /// Effective deadline lead (`compose_estimate + submit_margin`, clamped to the refresh).
    pub fn offset(&self) -> Duration {
        self.offset
    }

    pub fn max_offset(&self) -> Duration {
        self.max_lead
    }

    pub fn compose_estimate(&self) -> Duration {
        self.compose_estimate
    }

    pub fn submit_margin(&self) -> Duration {
        self.submit_margin
    }

    /// Composition start deadline for a frame that should scan out at `next_vblank`.
    pub fn deadline(&self, next_vblank: Duration) -> Duration {
        next_vblank.saturating_sub(self.offset)
    }

    /// Decide whether a redraw requested at `now` should wait until the late-lock deadline.
    pub fn plan_redraw(&self, next_vblank: Duration, now: Duration) -> DeadlinePlan {
        let deadline = self.deadline(next_vblank);
        if deadline > now.saturating_add(MIN_TIMER_DELAY) {
            DeadlinePlan::At(deadline)
        } else {
            DeadlinePlan::Immediate
        }
    }

    /// Feed the measured wall time of one actual composition pass.
    pub fn record_composition(&mut self, compose_time: Duration) {
        if compose_time > self.compose_estimate {
            self.compose_estimate = compose_time;
            self.stable_frames = 0;
        } else if compose_time.saturating_add(OFFSET_RELAX_MARGIN) <= self.compose_estimate {
            self.stable_frames = self.stable_frames.saturating_add(1);
            if self.stable_frames >= OFFSET_RELAX_AFTER {
                self.compose_estimate = self.compose_estimate.saturating_sub(SF_OFFSET_STEP);
                self.stable_frames = 0;
            }
        } else {
            self.stable_frames = 0;
        }
        self.recompute_offset();
    }

    /// Feed both the composition time and the actual remaining time to the target VBlank.
    ///
    /// If the deadline lead was already sized for this composition but the frame still reached
    /// the driver with less than `submit_margin` to spare (late timer wakeup, long
    /// `queue_frame`, etc.), absorb the deficit into the composition estimate so the next
    /// deadline starts earlier. When `compose_time` itself just raised the estimate, the new
    /// lead already includes the full submit margin and no extra deficit is added.
    pub fn record_submission(&mut self, compose_time: Duration, submit_slack: Duration) {
        let estimate_was_high_enough = compose_time <= self.compose_estimate;
        self.record_composition(compose_time);
        if estimate_was_high_enough && submit_slack < self.submit_margin {
            let deficit = self.submit_margin.saturating_sub(submit_slack);
            self.compose_estimate = self.compose_estimate.saturating_add(deficit);
            self.recompute_offset();
        }
    }

    /// A DRM sequence gap happened: buy extra post-composition headroom for the KMS flip.
    pub fn note_vblank_missed(&mut self) {
        self.submit_margin = self
            .submit_margin
            .saturating_add(SF_OFFSET_STEP)
            .clamp(SF_OFFSET_MIN, SF_OFFSET_MAX);
        self.recompute_offset();
        self.stable_frames = 0;
    }
}

/// Composition timing state attached to one output.
#[derive(Debug)]
pub struct FramePacing {
    pub enabled: bool,
    pub offset: AdaptiveSfOffset,
    pub deadline_timer: Option<RegistrationToken>,
    /// Set when the frame just queued relies on the VBlank callback release (render skipped
    /// incrementing the sequence and sending callbacks). Cleared in `Tty::on_vblank`.
    pub pending_vblank_callbacks: bool,
    /// Once late-lock cannot fit this output's real workload, stay on the legacy
    /// callback-after-submit cadence until the output is recreated.
    legacy_fallback: bool,
    missed_vblank_streak: u8,
}

impl FramePacing {
    pub fn new(enabled: bool, refresh_interval: Option<Duration>) -> Self {
        let refresh_interval = refresh_interval.unwrap_or(Duration::from_micros(16_667));
        Self {
            enabled,
            offset: AdaptiveSfOffset::new(refresh_interval),
            deadline_timer: None,
            pending_vblank_callbacks: false,
            legacy_fallback: false,
            missed_vblank_streak: 0,
        }
    }

    /// Whether this output should currently use VBlank frame callbacks + the late-lock deadline.
    pub fn uses_late_lock(&self) -> bool {
        self.enabled && !self.legacy_fallback
    }

    pub fn uses_legacy_cadence(&self) -> bool {
        !self.uses_late_lock()
    }

    pub fn is_in_legacy_fallback(&self) -> bool {
        self.enabled && self.legacy_fallback
    }

    fn fallback_to_legacy(&mut self, reason: &'static str) {
        if !self.legacy_fallback {
            self.legacy_fallback = true;
            // Frame callbacks for a frame already queued under late-lock are still released
            // in on_vblank via pending_vblank_callbacks.
            tracing::debug!(
                reason,
                "late-lock frame pacing exceeded the refresh budget; falling back to legacy cadence"
            );
        }
    }

    /// Feed one submitted frame. Falls back to legacy cadence as soon as the measured compose
    /// cost plus the sfOffset submit margin cannot fit inside one refresh interval; late-lock
    /// then cannot overlap client rendering with the post-compose KMS flip wait and would drop
    /// to one frame per two VBlanks.
    pub fn record_submission(&mut self, compose_time: Duration, submit_slack: Duration) {
        if !self.enabled {
            return;
        }
        self.offset.record_submission(compose_time, submit_slack);
        let required = self
            .offset
            .compose_estimate()
            .saturating_add(self.offset.submit_margin());
        if required >= self.offset.max_offset() {
            self.fallback_to_legacy("late_lock_over_budget");
        }
    }

    /// Feed one DRM VBlank sequence delta. Two consecutive missed VBlanks also indicate that
    /// the late-lock schedule is losing flips, so fall back rather than stay at 60 fps.
    pub fn note_vblank(&mut self, sequence_delta: u32) {
        if !self.enabled || self.legacy_fallback {
            return;
        }
        if sequence_delta > 1 {
            self.missed_vblank_streak = self.missed_vblank_streak.saturating_add(1);
            self.offset.note_vblank_missed();
            if self.missed_vblank_streak >= 2 {
                self.fallback_to_legacy("late_lock_missed_vblank");
            }
        } else if sequence_delta == 1 {
            self.missed_vblank_streak = 0;
        }
    }
}

/// `NIRI_LATE_LOCK_FRAME=0` restores the legacy frame callback and redraw cadence.
pub fn late_lock_enabled_from_env() -> bool {
    std::env::var_os("NIRI_LATE_LOCK_FRAME").is_none_or(|v| v != "0")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderAheadMode {
    /// Never allow rendering a successor frame before the previous flip's VBlank.
    Off,
    /// Dynamic triple buffering: enable only after consecutive missed VBlanks, revert when stable.
    Adaptive,
    /// Legacy static render-ahead for comparison.
    Always,
}

impl RenderAheadMode {
    /// Parse `NIRI_RENDER_AHEAD`: unset/`0` off, `1`/`adaptive` adaptive, `always`/`force`/`2` static.
    pub fn from_env_value(value: Option<&OsStr>) -> Self {
        let Some(value) = value else {
            return Self::Off;
        };
        match value.to_str().unwrap_or("") {
            "" | "0" | "false" | "off" => Self::Off,
            "always" | "force" | "2" => Self::Always,
            "1" | "adaptive" | "dynamic" | "true" | "on" => Self::Adaptive,
            _ => Self::Off,
        }
    }

    pub fn from_env() -> Self {
        let value = std::env::var_os("NIRI_RENDER_AHEAD");
        Self::from_env_value(value.as_deref())
    }
}

/// Per-output dynamic render-ahead policy driven by DRM VBlank sequence deltas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderAheadPolicy {
    mode: RenderAheadMode,
    active: bool,
    consecutive_misses: u8,
    stable_vblanks: u8,
}

impl RenderAheadPolicy {
    pub fn new(mode: RenderAheadMode) -> Self {
        Self {
            mode,
            active: false,
            consecutive_misses: 0,
            stable_vblanks: 0,
        }
    }

    pub fn mode(&self) -> RenderAheadMode {
        self.mode
    }

    pub fn is_active(&self) -> bool {
        self.mode == RenderAheadMode::Always
            || (self.mode == RenderAheadMode::Adaptive && self.active)
    }

    pub fn allows_ahead(&self) -> bool {
        self.is_active()
    }

    /// Feed one DRM VBlank sequence delta (`current - previous`).
    pub fn note_vblank(&mut self, sequence_delta: u32) {
        if self.mode != RenderAheadMode::Adaptive {
            return;
        }

        if sequence_delta > 1 {
            self.stable_vblanks = 0;
            if !self.active {
                self.consecutive_misses = self.consecutive_misses.saturating_add(1);
                if self.consecutive_misses >= AHEAD_TRIGGER_MISSES {
                    self.active = true;
                    self.consecutive_misses = 0;
                    self.stable_vblanks = 0;
                }
            }
        } else if sequence_delta == 1 {
            self.consecutive_misses = 0;
            if self.active {
                self.stable_vblanks = self.stable_vblanks.saturating_add(1);
                if self.stable_vblanks >= AHEAD_RELEASE_VBLANKS {
                    self.active = false;
                    self.stable_vblanks = 0;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);
    const REFRESH_120: Duration = Duration::from_nanos(8_333_333);

    #[test]
    fn offset_bounds_and_deadline_planning() {
        let mut offset = AdaptiveSfOffset::new(REFRESH_120);
        assert_eq!(offset.offset(), SF_OFFSET_INITIAL);
        assert_eq!(offset.submit_margin(), SF_OFFSET_INITIAL);
        assert_eq!(offset.compose_estimate(), Duration::ZERO);
        assert_eq!(offset.max_offset(), REFRESH_120);

        let next_vblank = 100 * MS;
        assert_eq!(offset.deadline(next_vblank), 97 * MS);
        assert_eq!(
            offset.plan_redraw(next_vblank, 94 * MS),
            DeadlinePlan::At(97 * MS)
        );
        // Already at/past the deadline, or within MIN_TIMER_DELAY of it: compose immediately
        // instead of risking a late timer wakeup.
        assert_eq!(
            offset.plan_redraw(next_vblank, Duration::from_micros(96_600)),
            DeadlinePlan::Immediate
        );
        assert_eq!(
            offset.plan_redraw(next_vblank, 97 * MS),
            DeadlinePlan::Immediate
        );
        assert_eq!(
            offset.plan_redraw(next_vblank, 99 * MS),
            DeadlinePlan::Immediate
        );

        // The hard upper bound is one refresh interval; a huge compose duration hits it and
        // falls back to composing immediately at VBlank.
        offset.record_composition(Duration::from_millis(50));
        assert_eq!(offset.offset(), REFRESH_120);
        assert_eq!(offset.deadline(REFRESH_120), Duration::ZERO);
        assert_eq!(offset.plan_redraw(REFRESH_120, MS), DeadlinePlan::Immediate);

        // Cheap frames slowly decay the huge compose estimate; it stops just below one relax
        // margin instead of underflowing. The submit margin stays in its nominal range.
        for _ in 0..2000 {
            offset.record_composition(Duration::ZERO);
        }
        assert_eq!(offset.compose_estimate(), OFFSET_RELAX_MARGIN / 2);
        assert_eq!(offset.offset(), SF_OFFSET_INITIAL + OFFSET_RELAX_MARGIN / 2);
        assert!(offset.submit_margin() >= SF_OFFSET_MIN);
        assert!(offset.submit_margin() <= SF_OFFSET_MAX);
    }

    #[test]
    fn deadline_keeps_post_composition_submit_margin_before_vblank() {
        let mut offset = AdaptiveSfOffset::new(REFRESH_120);

        // 2 ms compose with a 3.0 ms submit margin: lead = 5 ms; composing at the deadline
        // finishes 3 ms before the target VBlank for the KMS page flip.
        let compose = Duration::from_millis(2);
        offset.record_composition(compose);
        assert_eq!(offset.offset(), Duration::from_millis(5));
        assert_eq!(offset.offset() - compose, offset.submit_margin());

        // 3.4 ms compose pushes the effective lead past the nominal 3.5 ms offset and still
        // keeps the full 3.0 ms queue-to-VBlank margin (regression test for B2).
        let compose = Duration::from_micros(3_400);
        offset.record_composition(compose);
        assert_eq!(offset.offset(), Duration::from_micros(6_400));
        assert!(offset.offset() > SF_OFFSET_MAX);
        assert_eq!(offset.offset() - compose, offset.submit_margin());

        // 5 ms compose: lead = 8.0 ms on 120 Hz; the remaining 0.33 ms timer delay is below
        // MIN_TIMER_DELAY, so we compose immediately and still keep >3 ms before VBlank.
        let compose = Duration::from_millis(5);
        offset.record_composition(compose);
        assert_eq!(offset.offset(), Duration::from_millis(8));
        assert_eq!(offset.offset() - compose, offset.submit_margin());
        assert_eq!(
            offset.plan_redraw(REFRESH_120, Duration::ZERO),
            DeadlinePlan::Immediate
        );

        // 4 ms compose: lead = 7.0 ms leaves a 1.33 ms timer delay, so we can sleep until then.
        let mut four = AdaptiveSfOffset::new(REFRESH_120);
        four.record_composition(Duration::from_millis(4));
        assert_eq!(four.offset(), Duration::from_millis(7));
        assert_eq!(
            four.plan_redraw(REFRESH_120, Duration::ZERO),
            DeadlinePlan::At(Duration::from_nanos(1_333_333))
        );

        // A frame just below the estimate does not trigger decay or change the lead.
        let before = four.offset();
        four.record_composition(Duration::from_micros(3_900));
        assert_eq!(four.offset(), before);

        // Eight cheaper frames decay the compose estimate by one 0.25 ms step.
        let mut decay = AdaptiveSfOffset::new(REFRESH_120);
        decay.record_composition(Duration::from_millis(4));
        for _ in 0..(OFFSET_RELAX_AFTER - 1) {
            decay.record_composition(Duration::ZERO);
            assert_eq!(decay.compose_estimate(), Duration::from_millis(4));
        }
        decay.record_composition(Duration::ZERO);
        assert_eq!(decay.compose_estimate(), Duration::from_micros(3_750));
        assert_eq!(
            decay.offset(),
            Duration::from_micros(3_750) + decay.submit_margin()
        );

        // The first frame raises the compose estimate so the next lead already includes the
        // full submit margin; no extra deficit is double-counted.
        let mut slack = AdaptiveSfOffset::new(REFRESH_120);
        slack.record_submission(Duration::from_millis(2), Duration::ZERO);
        assert_eq!(slack.compose_estimate(), Duration::from_millis(2));
        assert_eq!(slack.offset(), Duration::from_millis(5));

        // If the lead was already sized for this compose time but the frame still queued with
        // only 2.5 ms slack, absorb the 0.5 ms deficit for the next deadline.
        slack.record_submission(Duration::from_millis(2), Duration::from_micros(2_500));
        assert_eq!(slack.compose_estimate(), Duration::from_micros(2_500));
        assert_eq!(slack.offset(), Duration::from_micros(5_500));

        // Enough slack leaves the estimate unchanged.
        slack.record_submission(Duration::from_millis(2), Duration::from_millis(3));
        assert_eq!(slack.compose_estimate(), Duration::from_micros(2_500));
        assert_eq!(slack.offset(), Duration::from_micros(5_500));
    }

    #[test]
    fn missed_vblank_raises_submit_margin_within_sfoffset_range() {
        let mut offset = AdaptiveSfOffset::new(REFRESH_120);
        offset.note_vblank_missed();
        assert_eq!(offset.submit_margin(), Duration::from_micros(3_250));
        assert_eq!(offset.offset(), Duration::from_micros(3_250));

        for _ in 0..10 {
            offset.note_vblank_missed();
        }
        assert_eq!(offset.submit_margin(), SF_OFFSET_MAX);
        assert_eq!(offset.offset(), SF_OFFSET_MAX);

        // With heavy composition the margin still only occupies its 2.5–3.5 ms range.
        offset.record_composition(Duration::from_millis(4));
        assert_eq!(offset.submit_margin(), SF_OFFSET_MAX);
        assert_eq!(offset.offset(), Duration::from_millis(4) + SF_OFFSET_MAX);
    }

    #[test]
    fn late_lock_falls_back_to_legacy_when_budget_cannot_fit() {
        let mut pacing = FramePacing::new(true, Some(REFRESH_120));
        assert!(pacing.uses_late_lock());
        assert!(!pacing.uses_legacy_cadence());

        // A 6.76 ms Y900 GPU compose + 3.0 ms submit margin exceeds the 8.33 ms refresh
        // interval: late-lock cannot overlap client rendering with the KMS flip wait, so it
        // must fall back to the legacy callback-after-submit cadence.
        pacing.record_submission(Duration::from_micros(6_760), Duration::ZERO);
        assert!(pacing.is_in_legacy_fallback());
        assert!(pacing.uses_legacy_cadence());
        assert!(!pacing.uses_late_lock());

        // Disabled env switch starts directly in legacy cadence.
        let disabled = FramePacing::new(false, Some(REFRESH_120));
        assert!(disabled.uses_legacy_cadence());
        assert!(!disabled.uses_late_lock());
        assert!(!disabled.is_in_legacy_fallback());
    }

    #[test]
    fn late_lock_falls_back_after_consecutive_missed_vblanks() {
        let mut pacing = FramePacing::new(true, Some(REFRESH_120));
        // Light frames stay on late-lock.
        pacing.record_submission(Duration::from_millis(1), Duration::from_millis(3));
        assert!(pacing.uses_late_lock());

        // One missed VBlank bumps the submit margin but does not fall back yet.
        pacing.note_vblank(2);
        assert!(pacing.uses_late_lock());
        assert_eq!(pacing.offset.submit_margin(), Duration::from_micros(3_250));

        // A normal VBlank resets the streak.
        pacing.note_vblank(1);
        pacing.note_vblank(2);
        assert!(pacing.uses_late_lock());

        // Two consecutive missed VBlanks trigger the legacy cadence fallback.
        pacing.note_vblank(2);
        assert!(pacing.is_in_legacy_fallback());
        assert!(pacing.uses_legacy_cadence());
    }

    #[test]
    fn render_ahead_modes_parse_env_values() {
        assert_eq!(RenderAheadMode::from_env_value(None), RenderAheadMode::Off);
        assert_eq!(
            RenderAheadMode::from_env_value(Some(OsStr::new("0"))),
            RenderAheadMode::Off
        );
        assert_eq!(
            RenderAheadMode::from_env_value(Some(OsStr::new("1"))),
            RenderAheadMode::Adaptive
        );
        assert_eq!(
            RenderAheadMode::from_env_value(Some(OsStr::new("adaptive"))),
            RenderAheadMode::Adaptive
        );
        assert_eq!(
            RenderAheadMode::from_env_value(Some(OsStr::new("always"))),
            RenderAheadMode::Always
        );
        assert_eq!(
            RenderAheadMode::from_env_value(Some(OsStr::new("force"))),
            RenderAheadMode::Always
        );
        assert_eq!(
            RenderAheadMode::from_env_value(Some(OsStr::new("unknown"))),
            RenderAheadMode::Off
        );
    }

    #[test]
    fn adaptive_ahead_requires_consecutive_misses_and_has_hysteresis() {
        let mut policy = RenderAheadPolicy::new(RenderAheadMode::Adaptive);
        assert!(!policy.allows_ahead(), "starts double-buffered");

        // One missed VBlank is not enough.
        policy.note_vblank(2);
        assert!(!policy.allows_ahead());
        // A normal VBlank resets the consecutive-miss counter.
        policy.note_vblank(1);
        assert!(!policy.allows_ahead());
        policy.note_vblank(3);
        assert!(!policy.allows_ahead());

        // Two consecutive misses enable dynamic triple buffering.
        policy.note_vblank(2);
        assert!(policy.allows_ahead());

        // Stable VBlanks below the threshold keep it enabled.
        for _ in 0..(AHEAD_RELEASE_VBLANKS - 1) {
            policy.note_vblank(1);
            assert!(policy.allows_ahead());
        }
        // Another miss resets the stability count; it does not disable ahead.
        policy.note_vblank(2);
        assert!(policy.allows_ahead());
        for _ in 0..(AHEAD_RELEASE_VBLANKS - 1) {
            policy.note_vblank(1);
            assert!(policy.allows_ahead());
        }
        // Threshold of consecutive stable VBlanks releases ahead.
        policy.note_vblank(1);
        assert!(!policy.allows_ahead());

        // Re-trigger still requires two consecutive misses.
        policy.note_vblank(4);
        assert!(!policy.allows_ahead());
        policy.note_vblank(2);
        assert!(policy.allows_ahead());
    }

    #[test]
    fn off_and_always_modes_ignore_vblank_history() {
        let mut off = RenderAheadPolicy::new(RenderAheadMode::Off);
        for delta in [2, 2, 2, 1, 1] {
            off.note_vblank(delta);
            assert!(!off.allows_ahead());
        }

        let mut always = RenderAheadPolicy::new(RenderAheadMode::Always);
        assert!(always.allows_ahead());
        for delta in [1, 1, 2, 1] {
            always.note_vblank(delta);
            assert!(always.allows_ahead());
        }
    }

    #[test]
    fn duplicate_sequence_does_not_count_as_stable_or_missed() {
        let mut policy = RenderAheadPolicy::new(RenderAheadMode::Adaptive);
        policy.note_vblank(2);
        policy.note_vblank(2);
        assert!(policy.allows_ahead());
        for _ in 0..AHEAD_RELEASE_VBLANKS {
            policy.note_vblank(0);
        }
        assert!(policy.allows_ahead(), "delta 0 must not release ahead");
    }
}
