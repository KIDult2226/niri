//! Adaptive frame pacing state for the DRM/TTY backend.
//!
//! See `docs/frame-pacing.md` for the design. This module only contains deterministic
//! policy/state-machine logic so it can be unit tested without a DRM device.

use std::ffi::OsStr;
use std::time::Duration;

use calloop::RegistrationToken;

/// Minimum composition lead before the next VBlank (SurfaceFlinger-style sfOffset).
pub const SF_OFFSET_MIN: Duration = Duration::from_micros(2_500);
/// Upper end of the nominal SurfaceFlinger-style base offset range.
///
/// The effective lead may grow past this when the measured composition duration needs it; the
/// hard upper bound is the output's refresh interval (see `AdaptiveSfOffset::new`).
pub const SF_OFFSET_BASE_MAX: Duration = Duration::from_micros(3_500);
/// Initial composition lead.
pub const SF_OFFSET_INITIAL: Duration = Duration::from_micros(3_000);
/// Step used when relaxing or reacting to missed VBlanks.
pub const SF_OFFSET_STEP: Duration = Duration::from_micros(250);
/// Extra headroom demanded on top of measured composition time.
pub const COMPOSE_SAFETY_MARGIN: Duration = Duration::from_micros(500);
/// Spare headroom required before the offset is relaxed.
pub const OFFSET_RELAX_MARGIN: Duration = Duration::from_micros(1_000);
/// Consecutive cheap compositions required before lowering the offset one step.
pub const OFFSET_RELAX_AFTER: u8 = 8;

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

/// Adaptive deadline lead.
///
/// Starts at 3.0 ms, never goes below 2.5 ms, and grows above the nominal 3.5 ms ceiling up to
/// the output's refresh interval whenever measured composition time requires more lead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptiveSfOffset {
    offset: Duration,
    max_offset: Duration,
    stable_frames: u8,
}

impl Default for AdaptiveSfOffset {
    fn default() -> Self {
        Self::new(Duration::from_micros(8_333))
    }
}

impl AdaptiveSfOffset {
    pub fn new(refresh_interval: Duration) -> Self {
        let max_offset = refresh_interval.max(SF_OFFSET_MIN);
        Self {
            offset: SF_OFFSET_INITIAL.clamp(SF_OFFSET_MIN, max_offset),
            max_offset,
            stable_frames: 0,
        }
    }

    pub fn offset(&self) -> Duration {
        self.offset
    }

    pub fn max_offset(&self) -> Duration {
        self.max_offset
    }

    /// Composition start deadline for a frame that should scan out at `next_vblank`.
    pub fn deadline(&self, next_vblank: Duration) -> Duration {
        next_vblank.saturating_sub(self.offset)
    }

    /// Decide whether a redraw requested at `now` should wait until the late-lock deadline.
    pub fn plan_redraw(&self, next_vblank: Duration, now: Duration) -> DeadlinePlan {
        let deadline = self.deadline(next_vblank);
        if deadline > now {
            DeadlinePlan::At(deadline)
        } else {
            DeadlinePlan::Immediate
        }
    }

    /// Feed the measured wall time of one actual composition pass.
    pub fn record_composition(&mut self, compose_time: Duration) {
        let required = compose_time.saturating_add(COMPOSE_SAFETY_MARGIN);
        if required > self.offset {
            self.offset = required.clamp(SF_OFFSET_MIN, self.max_offset);
            self.stable_frames = 0;
        } else if required.saturating_add(OFFSET_RELAX_MARGIN) <= self.offset {
            self.stable_frames = self.stable_frames.saturating_add(1);
            if self.stable_frames >= OFFSET_RELAX_AFTER {
                self.offset = self
                    .offset
                    .saturating_sub(SF_OFFSET_STEP)
                    .clamp(SF_OFFSET_MIN, self.max_offset);
                self.stable_frames = 0;
            }
        } else {
            self.stable_frames = 0;
        }
    }

    /// A DRM sequence gap happened: buy a little extra headroom for the compositor.
    pub fn note_vblank_missed(&mut self) {
        self.offset = self
            .offset
            .saturating_add(SF_OFFSET_STEP)
            .clamp(SF_OFFSET_MIN, self.max_offset);
        self.stable_frames = 0;
    }
}

/// Composition timing state attached to one output.
#[derive(Debug)]
pub struct FramePacing {
    pub enabled: bool,
    pub offset: AdaptiveSfOffset,
    pub deadline_timer: Option<RegistrationToken>,
}

impl FramePacing {
    pub fn new(enabled: bool, refresh_interval: Option<Duration>) -> Self {
        let refresh_interval = refresh_interval.unwrap_or(Duration::from_micros(16_667));
        Self {
            enabled,
            offset: AdaptiveSfOffset::new(refresh_interval),
            deadline_timer: None,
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
        assert!(offset.offset() >= SF_OFFSET_MIN && offset.offset() <= SF_OFFSET_BASE_MAX);

        let next_vblank = 100 * MS;
        assert_eq!(offset.deadline(next_vblank), 97 * MS);
        assert_eq!(
            offset.plan_redraw(next_vblank, 94 * MS),
            DeadlinePlan::At(97 * MS)
        );
        // Already at/past the deadline: compose immediately instead of arming a negative timer.
        assert_eq!(
            offset.plan_redraw(next_vblank, 97 * MS),
            DeadlinePlan::Immediate
        );
        assert_eq!(
            offset.plan_redraw(next_vblank, 99 * MS),
            DeadlinePlan::Immediate
        );

        // The hard upper bound is one refresh interval, not the nominal 3.5 ms sfOffset ceiling.
        offset.record_composition(Duration::from_millis(50));
        assert_eq!(offset.offset(), REFRESH_120);
        assert_eq!(offset.max_offset(), REFRESH_120);
        // At the full-interval lead the deadline lands on the VBlank itself and is already in the
        // past when the VBlank callback runs: the output falls back to composing immediately.
        assert_eq!(offset.deadline(REFRESH_120), Duration::ZERO);
        assert_eq!(offset.plan_redraw(REFRESH_120, MS), DeadlinePlan::Immediate);

        // Cheap frames still relax all the way down to the 2.5 ms minimum.
        for _ in 0..400 {
            offset.record_composition(Duration::ZERO);
        }
        assert_eq!(offset.offset(), SF_OFFSET_MIN);
    }

    #[test]
    fn composition_pressure_raises_above_base_range_and_relaxes_slowly() {
        let mut offset = AdaptiveSfOffset::new(REFRESH_120);

        // 1.2 ms compose + 0.5 ms margin = 1.7 ms, comfortably below the 3.0 ms offset.
        for _ in 0..(OFFSET_RELAX_AFTER - 1) {
            offset.record_composition(Duration::from_micros(1_200));
            assert_eq!(offset.offset(), Duration::from_micros(3_000));
        }
        offset.record_composition(Duration::from_micros(1_200));
        assert_eq!(offset.offset(), SF_OFFSET_INITIAL - SF_OFFSET_STEP);

        // Pressure raises immediately to cover measurement + safety margin.
        offset.record_composition(Duration::from_micros(2_800));
        assert_eq!(offset.offset(), Duration::from_micros(3_300));

        // Regression test for B2: a composition longer than the 3.5 ms sfOffset ceiling must
        // expand the effective lead instead of clamping and missing every VBlank.
        offset.record_composition(Duration::from_micros(3_400));
        assert_eq!(offset.offset(), Duration::from_micros(3_900));
        offset.record_composition(Duration::from_micros(5_000));
        assert_eq!(offset.offset(), Duration::from_micros(5_500));
        assert!(offset.offset() > SF_OFFSET_BASE_MAX);
        assert!(offset.offset() <= REFRESH_120);

        // A frame right at the neutral band does not advance relaxation or lower the lead.
        let before = offset.offset();
        offset.record_composition(Duration::from_micros(4_500));
        assert_eq!(offset.offset(), before);

        // A missed VBlank bumps the offset one step, then clamps at one refresh interval.
        offset.note_vblank_missed();
        assert_eq!(offset.offset(), Duration::from_micros(5_750));
        for _ in 0..20 {
            offset.note_vblank_missed();
        }
        assert_eq!(offset.offset(), REFRESH_120);

        let mut low = AdaptiveSfOffset::new(REFRESH_120);
        low.note_vblank_missed();
        assert_eq!(low.offset(), SF_OFFSET_INITIAL + SF_OFFSET_STEP);
        for _ in 0..30 {
            low.note_vblank_missed();
        }
        assert_eq!(low.offset(), REFRESH_120);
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
