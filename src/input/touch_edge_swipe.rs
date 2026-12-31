//! Single-finger edge and corner swipe gestures.
//!
//! A finger starting within `EDGE_ZONE_PX` of an output edge and swiping inward past
//! `TRIGGER_PX` fires the action bound to that zone; a finger starting in a corner square and
//! swiping diagonally inward past `CORNER_TRIGGER_PX` on both axes fires the corner's action.
//! A grab swallows the remaining touch events so surfaces under the finger don't receive a
//! stray drag.
//!
//! The bottom edge has a continuous mode: after `OVERVIEW_START_PX` of upward travel the
//! gesture begins driving the Overview and every further motion becomes an update, so the
//! finger pulls the overview open in step with its travel and can drag it back to cancel.
//! Shell-owned hot zones (a hidden dock's peek strip) are excluded before any of this: touches
//! that start inside one belong to the surface under the finger.

use niri_config::Action;
use smithay::backend::input::TouchSlot;
use smithay::input::touch::{
    DownEvent, GrabStartData as TouchGrabStartData, MotionEvent, OrientationEvent, ShapeEvent,
    TouchGrab, TouchInnerHandle, UpEvent,
};
use smithay::input::SeatHandler;
use smithay::utils::{Logical, Point, Rectangle};

use crate::niri::State;

/// How close to a screen edge (logical pixels) a touch must start to count as an edge swipe.
/// Corner zones are the `EDGE_ZONE_PX`-sided squares where two adjacent edge strips overlap.
const EDGE_ZONE_PX: f64 = 48.0;

/// Inward movement (logical pixels) required to trigger an edge swipe.
const TRIGGER_PX: f64 = 40.0;

/// Per-axis inward movement (logical pixels) required to trigger a corner swipe, on BOTH
/// axes — a mostly-straight swipe near a corner fires nothing on purpose. Half of
/// `TRIGGER_PX`: a 45-degree diagonal covering the same on-screen distance as a straight
/// edge swipe.
const CORNER_TRIGGER_PX: f64 = TRIGGER_PX / 2.0;

/// Upward travel (logical pixels) that starts a continuous bottom-edge Overview gesture.
/// Small on purpose: the response must feel immediate, while still separating an upward
/// swipe from a tap. `TRIGGER_PX` is not used here — waiting 40px is what made the old
/// one-shot toggle feel dead.
const OVERVIEW_START_PX: f64 = 10.0;

/// Horizontal travel (logical px) on the collapsed dock pill that commits a single-step
/// column switch (natural drag: left swipe pulls the right window in).
const PILL_SWITCH_PX: f64 = 28.0;

/// Upward travel (logical px) mapping the collapsed pill's `up` progress to 1.0,
/// matching the continuously-driven Overview travel distance.
const PILL_OVERVIEW_TRAVEL_PX: f64 = 300.0;

/// Horizontal padding (logical px) around the narrow dock pill visual for thumb hits.
const PILL_HIT_PAD_PX: f64 = 24.0;
/// Extra vertical reach above a shell-reported pill height so taps on the pill's
/// rounded top edge still count as pill gestures.
const PILL_HIT_VERTICAL_PAD_PX: f64 = 4.0;

/// Average upward travel (logical px) for a two-finger bottom-edge swipe to toggle
/// the virtual keyboard.
const TWO_FINGER_BOTTOM_UP_PX: f64 = 32.0;

/// Maximum distance from the bottom edge (logical px) for the second finger of a
/// two-finger bottom-edge virtual-keyboard swipe.
const TWO_FINGER_BOTTOM_ZONE_PX: f64 = 64.0;

/// Movement threshold (logical px) that cancels a stationary pill long-press.
const PILL_HOLD_SLOP_PX: f64 = 12.0;

/// The zone a single-finger swipe started in, relative to the output the touch landed on.
/// Corners win when the start is within `EDGE_ZONE_PX` of two adjacent edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwipeZone {
    Bottom,
    Top,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl SwipeZone {
    /// All zones in the order used by per-zone action snapshots.
    pub const ALL: [Self; 8] = [
        Self::Bottom,
        Self::Top,
        Self::Left,
        Self::Right,
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];

    pub fn index(self) -> usize {
        match self {
            Self::Bottom => 0,
            Self::Top => 1,
            Self::Left => 2,
            Self::Right => 3,
            Self::TopLeft => 4,
            Self::TopRight => 5,
            Self::BottomLeft => 6,
            Self::BottomRight => 7,
        }
    }

    /// Classify a start position against an output's global-logical geometry. Returns `None`
    /// when the position is not in any edge zone. Corner zones take priority over edges;
    /// within ties the order is deterministic (top row before bottom, left before right) —
    /// only relevant for outputs smaller than `2 * EDGE_ZONE_PX`.
    pub fn classify(pos: Point<f64, Logical>, geom: Rectangle<f64, Logical>) -> Option<Self> {
        let near_left = pos.x - geom.loc.x <= EDGE_ZONE_PX;
        let near_right = geom.loc.x + geom.size.w - pos.x <= EDGE_ZONE_PX;
        let near_top = pos.y - geom.loc.y <= EDGE_ZONE_PX;
        let near_bottom = geom.loc.y + geom.size.h - pos.y <= EDGE_ZONE_PX;

        match (near_top, near_bottom, near_left, near_right) {
            (true, _, true, _) => Some(Self::TopLeft),
            (true, _, _, true) => Some(Self::TopRight),
            (_, true, true, _) => Some(Self::BottomLeft),
            (_, true, _, true) => Some(Self::BottomRight),
            (_, true, _, _) => Some(Self::Bottom),
            (true, _, _, _) => Some(Self::Top),
            (_, _, true, _) => Some(Self::Left),
            (_, _, _, true) => Some(Self::Right),
            (false, false, false, false) => None,
        }
    }

    /// Whether movement by `(dx, dy)` from the start position completes this zone's swipe.
    /// Edges: `TRIGGER_PX` inward with the inward axis dominant (`|inward| >= |along|`).
    /// Corners: `CORNER_TRIGGER_PX` inward on both axes (deliberately no dominance rule
    /// and no edge fallback).
    fn triggered(self, dx: f64, dy: f64) -> bool {
        match self {
            Self::Bottom => dy <= -TRIGGER_PX && dy.abs() >= dx.abs(),
            Self::Top => dy >= TRIGGER_PX && dy.abs() >= dx.abs(),
            Self::Left => dx >= TRIGGER_PX && dx.abs() >= dy.abs(),
            Self::Right => dx <= -TRIGGER_PX && dx.abs() >= dy.abs(),
            Self::TopLeft => dx >= CORNER_TRIGGER_PX && dy >= CORNER_TRIGGER_PX,
            Self::TopRight => dx <= -CORNER_TRIGGER_PX && dy >= CORNER_TRIGGER_PX,
            Self::BottomLeft => dx >= CORNER_TRIGGER_PX && dy <= -CORNER_TRIGGER_PX,
            Self::BottomRight => dx <= -CORNER_TRIGGER_PX && dy <= -CORNER_TRIGGER_PX,
        }
    }
}

/// Effective single-finger edge/corner gestures configured for an explicit
/// `touchscreen-edge-zone-width`.
///
/// Unbound actions do not reserve space. The bottom edge is effective when bound or
/// when continuous Overview is active with no bottom binding / `toggle-overview`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EffectiveEdgeZones {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
    pub top_left: bool,
    pub top_right: bool,
    pub bottom_left: bool,
    pub bottom_right: bool,
    pub bottom_continuous: bool,
}

impl EffectiveEdgeZones {
    pub fn from_gestures(gestures: &niri_config::Gestures) -> Self {
        let edge = &gestures.touchscreen_edge_swipe;
        let corner = &gestures.touchscreen_corner_swipe;
        let bottom_continuous =
            edge.continuous_overview && matches!(edge.bottom, None | Some(Action::ToggleOverview));
        Self {
            top: edge.top.is_some(),
            bottom: edge.bottom.is_some() || bottom_continuous,
            left: edge.left.is_some(),
            right: edge.right.is_some(),
            top_left: corner.top_left.is_some(),
            top_right: corner.top_right.is_some(),
            bottom_left: corner.bottom_left.is_some(),
            bottom_right: corner.bottom_right.is_some(),
            bottom_continuous,
        }
    }
}

/// Classification result for the explicit-width exclusive hot zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExclusiveEdgeHit {
    pub zone: SwipeZone,
    pub continuous: bool,
}

/// Classify a first-finger touch-down for the explicit-width reserved edge zone.
///
/// Distances are measured from the output geometry in logical pixels. The boundary
/// is inclusive. A bound corner wins inside its corner square; otherwise the nearest
/// effective adjacent edge is used (ties prefer Top, Bottom, Left, Right in that order).
/// A stroke that starts outside the configured width is never claimed by the legacy
/// 48px zone.
pub fn classify_exclusive(
    pos: Point<f64, Logical>,
    geom: Rectangle<f64, Logical>,
    width: f64,
    effective: EffectiveEdgeZones,
) -> Option<ExclusiveEdgeHit> {
    if !width.is_finite() || width <= 0.0 {
        return None;
    }

    let dist_left = pos.x - geom.loc.x;
    let dist_right = geom.loc.x + geom.size.w - pos.x;
    let dist_top = pos.y - geom.loc.y;
    let dist_bottom = geom.loc.y + geom.size.h - pos.y;

    let within = |d: f64| d >= 0.0 && d <= width;
    let near_left = within(dist_left);
    let near_right = within(dist_right);
    let near_top = within(dist_top);
    let near_bottom = within(dist_bottom);

    // Bound corners win, matching the legacy classifier's deterministic corner order.
    if near_top && near_left && effective.top_left {
        return Some(ExclusiveEdgeHit {
            zone: SwipeZone::TopLeft,
            continuous: false,
        });
    }
    if near_top && near_right && effective.top_right {
        return Some(ExclusiveEdgeHit {
            zone: SwipeZone::TopRight,
            continuous: false,
        });
    }
    if near_bottom && near_left && effective.bottom_left {
        return Some(ExclusiveEdgeHit {
            zone: SwipeZone::BottomLeft,
            continuous: false,
        });
    }
    if near_bottom && near_right && effective.bottom_right {
        return Some(ExclusiveEdgeHit {
            zone: SwipeZone::BottomRight,
            continuous: false,
        });
    }

    // No bound corner here: use the nearest effective edge in range. This also lets
    // an unbound corner fall through to an effective adjacent edge instead of leaving
    // a dead corner square.
    let mut best: Option<(f64, u8, SwipeZone)> = None;
    let mut consider = |active: bool, dist: f64, rank: u8, zone: SwipeZone| {
        if !active || !within(dist) {
            return;
        }
        let replace = match best {
            None => true,
            Some((best_dist, best_rank, _)) => {
                dist < best_dist || (dist == best_dist && rank < best_rank)
            }
        };
        if replace {
            best = Some((dist, rank, zone));
        }
    };
    consider(effective.top, dist_top, 0, SwipeZone::Top);
    consider(effective.bottom, dist_bottom, 1, SwipeZone::Bottom);
    consider(effective.left, dist_left, 2, SwipeZone::Left);
    consider(effective.right, dist_right, 3, SwipeZone::Right);

    let (_, _, zone) = best?;
    Some(ExclusiveEdgeHit {
        zone,
        continuous: effective.bottom_continuous && zone == SwipeZone::Bottom,
    })
}

/// Outcome of lifting one finger during exclusive edge-zone ownership.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExclusiveUpOutcome {
    pub handled: bool,
    pub ended_overview: bool,
    pub session_ended: bool,
}

/// Outcome of cancelling the whole touch stream during exclusive edge-zone ownership.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExclusiveCancelOutcome {
    pub handled: bool,
    pub ended_overview: bool,
}

/// What a tracked edge stroke wants to do next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EdgeSwipeEvent {
    /// A discrete zone action fired; the caller runs it and swallows the rest.
    Trigger(SwipeZone),
    /// A top-edge swipe fired while fullscreen; `left` picks the left (notifications)
    /// or right (control center) half of the top edge.
    TriggerTop { left: bool },
    /// The bottom edge began a continuous Overview gesture.
    OverviewBegin,
    /// The finger moved `delta_y` logical pixels (positive is upward) since the last event.
    OverviewUpdate { delta_y: f64 },
    /// Left/right edge began a continuous column scroll gesture.
    EdgeScrollBegin { zone: SwipeZone },
    /// Finger movement since the last event during a left/right edge scroll.
    EdgeScrollUpdate { delta_x: f64 },
    /// Horizontal preview on the collapsed dock pill began.
    /// `focus_right` is true for a leftward swipe (natural drag pulls the right window in).
    PillHorizontalBegin {
        focus_right: bool,
        delta_x: f64,
        progress: f64,
    },
    /// Horizontal preview movement on the collapsed dock pill.
    PillHorizontalUpdate {
        focus_right: bool,
        delta_x: f64,
        progress: f64,
    },
    /// Two fingers swiped up together from the bottom edge (toggle virtual keyboard).
    TwoFingerBottomUp,
}

/// How a continuous edge gesture ended.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EdgeSwipeEnd {
    Overview,
    HorizontalScroll,
    PillHorizontal {
        focus_right: bool,
        commit: bool,
        progress: f64,
    },
}

/// A shell-owned range along the bottom edge, in output-local logical coordinates.
///
/// Touches that start inside one belong to the surface under the finger (a hidden dock's
/// peek strip), so the compositor never arms an edge gesture there.
#[derive(Debug, Clone, Copy)]
pub struct BottomHotZone {
    pub start: f64,
    pub end: f64,
    /// Vertical reach from the bottom edge. Zero keeps the legacy edge-width-only
    /// classification for shells that do not report a pill height.
    pub height: f64,
}

impl BottomHotZone {
    fn contains(&self, x: f64) -> bool {
        self.start <= x && x <= self.end
    }

    pub fn contains_padded(&self, x: f64, pad: f64) -> bool {
        self.start - pad <= x && x <= self.end + pad
    }
}

#[derive(Debug, Default)]
pub struct EdgeSwipeTracker {
    /// The tracked finger and its classified zone, if a single-finger edge gesture is in
    /// progress (legacy behavior when `touchscreen-edge-zone-width` is omitted).
    tracked: Option<Tracked>,
    /// Explicit-width exclusive hot-zone session; owns all contacts from first down until
    /// the last contact is released or cancelled.
    exclusive: Option<ExclusiveTracked>,
}

#[derive(Debug)]
struct ExclusiveTracked {
    owner: TouchSlot,
    slots: Vec<TouchSlot>,
    start: Point<f64, Logical>,
    zone: SwipeZone,
    continuous: bool,
    action: Option<Action>,
    latched: bool,
    overview: bool,
    primary_active: bool,
    aborted: bool,
    last: Point<f64, Logical>,
    in_pill_zone: bool,
    pill_horizontal: Option<bool>,
    output_geom: Rectangle<f64, Logical>,
    two_finger_bottom: bool,
    second_slot: Option<TouchSlot>,
    second_start: Point<f64, Logical>,
    second_last: Point<f64, Logical>,
}

#[derive(Debug)]
struct Tracked {
    slot: TouchSlot,
    /// Where the finger started.
    start: Point<f64, Logical>,
    /// Zone classified at touch-down from the start position and output geometry; fixed for
    /// the stroke.
    zone: SwipeZone,
    /// Whether the gesture already fired; further motion is ignored until the finger lifts.
    latched: bool,
    /// Whether this stroke drives the Overview continuously instead of firing once.
    continuous: bool,
    /// Whether the continuous overview gesture already began.
    overview: bool,
    /// Left/right edge: drives the horizontal view-offset gesture continuously.
    edge_scroll: bool,
    /// Horizontal scroll gesture has begun.
    edge_started: bool,
    /// Top edge start was left of the output center.
    top_left: bool,
    /// Whether the touch landed in the collapsed dock pill zone (non-fullscreen).
    in_pill_zone: bool,
    /// Active collapsed-pill horizontal preview; `Some(true)` is a left swipe
    /// (natural drag pulling the right column in), `Some(false)` is a right swipe.
    pill_horizontal: Option<bool>,
    /// Output geometry used to recognize a second bottom-edge finger.
    output_geom: Rectangle<f64, Logical>,
    /// True once two fingers started near the bottom edge (virtual keyboard gesture).
    two_finger_bottom: bool,
    second_slot: Option<TouchSlot>,
    second_start: Point<f64, Logical>,
    second_last: Point<f64, Logical>,
    /// Last fed position, for continuous gesture deltas.
    last: Point<f64, Logical>,
    /// Explicit-width strokes snapshot the configured action at touch-down;
    /// legacy strokes resolve it from the live config when the gesture triggers.
    fixed_action: Option<Option<Action>>,
}

impl EdgeSwipeTracker {
    /// Arm tracking if `pos` falls in an edge/corner zone of `output_geom`, unless it starts
    /// inside one of `bottom_zones` (shell-owned bottom hot zones such as a hidden dock's peek
    /// strip; those touches keep flowing to the surface). A second finger while tracking
    /// clears it instead (single-finger discipline). Returns the zone that was armed, if any.
    pub fn touch_down(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
        output_geom: Rectangle<f64, Logical>,
        bottom_zones: &[BottomHotZone],
        continuous_bottom: bool,
    ) -> Option<SwipeZone> {
        self.touch_down_context(
            slot,
            pos,
            output_geom,
            bottom_zones,
            continuous_bottom,
            true,
        )
    }

    /// Like [`Self::touch_down`], but takes whether the top-edge fullscreen gesture
    /// is currently enabled (top edge is inert unless a fullscreen window is focused).
    pub fn touch_down_context(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
        output_geom: Rectangle<f64, Logical>,
        bottom_zones: &[BottomHotZone],
        continuous_bottom: bool,
        top_enabled: bool,
    ) -> Option<SwipeZone> {
        if self.tracked.is_some() {
            // A second finger landed; this is not a clean single-finger gesture.
            self.tracked = None;
            return None;
        }

        let zone = SwipeZone::classify(pos, output_geom)?;
        if !top_enabled
            && matches!(
                zone,
                SwipeZone::Top | SwipeZone::TopLeft | SwipeZone::TopRight
            )
        {
            return None;
        }

        if matches!(
            zone,
            SwipeZone::Bottom | SwipeZone::BottomLeft | SwipeZone::BottomRight
        ) {
            let x = pos.x - output_geom.loc.x;
            if bottom_zones.iter().any(|zone| zone.contains(x)) {
                debug!("touch_edge_swipe: ignoring bottom swipe at x={x:.0} (shell hot zone)");
                return None;
            }
        }

        let continuous = continuous_bottom && zone == SwipeZone::Bottom;
        let edge_scroll = matches!(zone, SwipeZone::Left | SwipeZone::Right);
        let top_left = pos.x - output_geom.loc.x < output_geom.size.w / 2.;
        debug!(
            "touch_edge_swipe: tracking zone {zone:?} from ({:.0},{:.0}) continuous={continuous} edge_scroll={edge_scroll}",
            pos.x, pos.y
        );
        self.tracked = Some(Tracked {
            slot,
            start: pos,
            zone,
            latched: false,
            continuous,
            overview: false,
            edge_scroll,
            edge_started: false,
            top_left,
            in_pill_zone: false,
            pill_horizontal: None,
            output_geom,
            two_finger_bottom: false,
            second_slot: None,
            second_start: Point::from((0., 0.)),
            second_last: Point::from((0., 0.)),
            last: pos,
            fixed_action: None,
        });
        Some(zone)
    }

    /// Unified legacy-mode touch-down supporting:
    /// - unbound corners falling through to adjacent active edges,
    /// - bound top corners remaining active even outside fullscreen,
    /// - collapsed dock pill hits (recorded as `in_pill_zone` instead of excluded), and
    /// - two-finger bottom-edge swipe up (virtual keyboard).
    /// Returns `(armed_zone, in_pill_zone)`.
    #[allow(clippy::too_many_arguments)]
    pub fn touch_down_unified(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
        output_geom: Rectangle<f64, Logical>,
        bottom_zones: &[BottomHotZone],
        continuous_bottom: bool,
        top_enabled: bool,
        fullscreen: bool,
        corners_bound: [bool; 4], // [top_left, top_right, bottom_left, bottom_right]
    ) -> (Option<SwipeZone>, bool) {
        let effective = EffectiveEdgeZones {
            top: top_enabled,
            bottom: true,
            left: true,
            right: true,
            top_left: corners_bound[0],
            top_right: corners_bound[1],
            bottom_left: corners_bound[2],
            bottom_right: corners_bound[3],
            bottom_continuous: continuous_bottom,
        };
        self.touch_down_contending(
            slot,
            pos,
            output_geom,
            bottom_zones,
            None,
            effective,
            fullscreen,
            None,
        )
    }

    /// Unified passive touch-down for both legacy and explicit-width edge zones.
    /// The touch is still delivered to the surface/layer under the finger; only a
    /// recognized edge/corner gesture takes the stream over later.
    #[allow(clippy::too_many_arguments)]
    pub fn touch_down_contending(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
        output_geom: Rectangle<f64, Logical>,
        bottom_zones: &[BottomHotZone],
        zone_width: Option<f64>,
        effective: EffectiveEdgeZones,
        fullscreen: bool,
        fixed_actions: Option<&[Option<Action>; 8]>,
    ) -> (Option<SwipeZone>, bool) {
        if let Some(tracked) = self.tracked.as_mut() {
            let dist_bottom = output_geom.loc.y + output_geom.size.h - pos.y;
            if tracked.zone == SwipeZone::Bottom
                && !tracked.overview
                && !tracked.latched
                && !tracked.two_finger_bottom
                && slot != tracked.slot
                && dist_bottom >= 0.0
                && dist_bottom <= TWO_FINGER_BOTTOM_ZONE_PX
            {
                tracked.two_finger_bottom = true;
                tracked.second_slot = Some(slot);
                tracked.second_start = pos;
                tracked.second_last = pos;
                return (Some(SwipeZone::Bottom), false);
            }
            // A second finger elsewhere (or a third finger) cancels edge tracking.
            self.tracked = None;
            return (None, false);
        }

        let x = pos.x - output_geom.loc.x;
        let dist_bottom = output_geom.loc.y + output_geom.size.h - pos.y;
        let explicit_pill_hit = !fullscreen
            && dist_bottom >= 0.0
            && bottom_zones.iter().any(|z| {
                z.height > 0.0
                    && z.contains_padded(x, PILL_HIT_PAD_PX)
                    && dist_bottom <= z.height + PILL_HIT_VERTICAL_PAD_PX
            });
        let hit = if explicit_pill_hit {
            Some(ExclusiveEdgeHit {
                zone: SwipeZone::Bottom,
                continuous: effective.bottom_continuous,
            })
        } else {
            let width = zone_width.unwrap_or(EDGE_ZONE_PX);
            if width <= 0.0 {
                return (None, false);
            }
            classify_exclusive(pos, output_geom, width, effective)
        };
        let Some(hit) = hit else {
            return (None, false);
        };
        let zone = hit.zone;
        let in_pill_zone = !fullscreen
            && zone == SwipeZone::Bottom
            && bottom_zones
                .iter()
                .any(|z| z.contains_padded(x, PILL_HIT_PAD_PX));
        let continuous = effective.bottom_continuous && zone == SwipeZone::Bottom;
        let edge_scroll = matches!(zone, SwipeZone::Left | SwipeZone::Right);
        let top_left = x < output_geom.size.w / 2.;
        self.tracked = Some(Tracked {
            slot,
            start: pos,
            zone,
            latched: false,
            continuous,
            overview: false,
            edge_scroll,
            edge_started: false,
            top_left,
            in_pill_zone,
            pill_horizontal: None,
            output_geom,
            two_finger_bottom: false,
            second_slot: None,
            second_start: Point::from((0., 0.)),
            second_last: Point::from((0., 0.)),
            last: pos,
            fixed_action: fixed_actions.map(|actions| actions[zone.index()].clone()),
        });
        (Some(zone), in_pill_zone)
    }

    /// Explicit-width actions are snapshotted at touch-down; None means legacy
    /// live-config lookup on trigger.
    pub fn tracked_fixed_action(&self) -> Option<Option<Action>> {
        self.tracked.as_ref().and_then(|t| t.fixed_action.clone())
    }

    /// True when the tracked touch moved past the stationary pill long-press slop.
    pub fn moved_past_pill_hold_slop(&self, pos: Point<f64, Logical>) -> bool {
        let start = if let Some(ex) = &self.exclusive {
            ex.start
        } else if let Some(t) = &self.tracked {
            t.start
        } else {
            return true;
        };
        (pos.x - start.x).hypot(pos.y - start.y) >= PILL_HOLD_SLOP_PX
    }

    /// True when the tracked stroke started in the collapsed dock pill zone.
    pub fn tracked_in_pill_zone(&self) -> bool {
        self.tracked.as_ref().is_some_and(|t| t.in_pill_zone)
    }

    /// Current upward travel progress for a pill-started continuous Overview gesture.
    pub fn tracked_pill_overview_progress(&self) -> Option<f64> {
        let tracked = self.tracked.as_ref()?;
        if !tracked.in_pill_zone || !tracked.overview {
            return None;
        }
        Some(((tracked.start.y - tracked.last.y).max(0.) / PILL_OVERVIEW_TRAVEL_PX).clamp(0., 1.))
    }

    /// True when a collapsed-pill horizontal preview is active.
    pub fn active_pill_horizontal(&self) -> bool {
        self.tracked
            .as_ref()
            .is_some_and(|t| t.pill_horizontal.is_some())
    }

    /// True when the legacy tracker is currently in a two-finger bottom-edge swipe.
    pub fn is_two_finger_bottom(&self) -> bool {
        self.tracked.as_ref().is_some_and(|t| t.two_finger_bottom)
            || self
                .exclusive
                .as_ref()
                .is_some_and(|ex| ex.two_finger_bottom)
    }

    /// Feed finger motion; returns the next gesture event, if any.
    pub fn touch_motion(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
    ) -> Option<EdgeSwipeEvent> {
        let tracked = self.tracked.as_mut()?;
        if tracked.latched {
            return None;
        }

        if tracked.two_finger_bottom {
            if slot == tracked.slot {
                tracked.last = pos;
            } else if tracked.second_slot == Some(slot) {
                tracked.second_last = pos;
            } else {
                return None;
            }
            let start_cx = (tracked.start.x + tracked.second_start.x) / 2.;
            let start_cy = (tracked.start.y + tracked.second_start.y) / 2.;
            let cur_cx = (tracked.last.x + tracked.second_last.x) / 2.;
            let cur_cy = (tracked.last.y + tracked.second_last.y) / 2.;
            let avg_dx = cur_cx - start_cx;
            let avg_dy = cur_cy - start_cy;
            if avg_dy <= -TWO_FINGER_BOTTOM_UP_PX && avg_dy.abs() > avg_dx.abs() {
                tracked.latched = true;
                return Some(EdgeSwipeEvent::TwoFingerBottomUp);
            }
            return None;
        }

        if tracked.slot != slot {
            return None;
        }

        let dx = pos.x - tracked.start.x;
        let dy = pos.y - tracked.start.y;

        // Left/right edges are fixed continuous column-scroll gestures. The caller
        // feeds the deltas into the view-offset gesture, so the columns follow the
        // finger and rubber-band/snap back at the queue edges instead of swapping
        // windows when there is nowhere left to scroll.
        if tracked.edge_scroll {
            let inward = match tracked.zone {
                SwipeZone::Left => dx,
                SwipeZone::Right => -dx,
                _ => 0.,
            };
            if !tracked.edge_started {
                if inward >= OVERVIEW_START_PX && inward >= dy.abs() {
                    tracked.edge_started = true;
                    tracked.last = pos;
                    debug!(
                        "touch_edge_swipe: {:?} edge scroll began at ({:.0},{:.0})",
                        tracked.zone, pos.x, pos.y
                    );
                    return Some(EdgeSwipeEvent::EdgeScrollBegin { zone: tracked.zone });
                }
                // Predominantly vertical travel from an edge is not a horizontal
                // edge scroll; release it so the surface can handle the gesture.
                if dy.abs() >= OVERVIEW_START_PX && dy.abs() > inward.abs() {
                    self.tracked = None;
                }
                return None;
            }
            let delta_x = pos.x - tracked.last.x;
            tracked.last = pos;
            if delta_x == 0. {
                return None;
            }
            return Some(EdgeSwipeEvent::EdgeScrollUpdate { delta_x });
        }

        // Top edge: explicit-width configs may still bind a discrete top action,
        // which keeps its touch-down snapshot; otherwise (including the legacy
        // mode used by Dux settings) the fullscreen two-swipe top-bar hint applies.
        if tracked.zone == SwipeZone::Top {
            if tracked.fixed_action.as_ref().is_some_and(|a| a.is_some()) {
                if tracked.zone.triggered(dx, dy) {
                    tracked.latched = true;
                    debug!("touch_edge_swipe: top action triggered");
                    return Some(EdgeSwipeEvent::Trigger(SwipeZone::Top));
                }
                return None;
            }
            if !tracked.latched && dy >= TRIGGER_PX && dy.abs() >= dx.abs() {
                tracked.latched = true;
                debug!(
                    "touch_edge_swipe: top swipe triggered left={}",
                    tracked.top_left
                );
                return Some(EdgeSwipeEvent::TriggerTop {
                    left: tracked.top_left,
                });
            }
            return None;
        }

        if tracked.continuous {
            if !tracked.overview {
                if tracked.in_pill_zone {
                    if let Some(focus_right) = tracked.pill_horizontal {
                        let delta_x = pos.x - tracked.last.x;
                        tracked.last = pos;
                        let dx_total = pos.x - tracked.start.x;
                        let progress = (dx_total.abs() / PILL_SWITCH_PX).clamp(0., 1.);
                        return Some(EdgeSwipeEvent::PillHorizontalUpdate {
                            focus_right,
                            delta_x,
                            progress,
                        });
                    }

                    let slop = PILL_HOLD_SLOP_PX;
                    if dx.abs() >= slop && dx.abs() > dy.abs() {
                        let focus_right = dx < 0.0;
                        tracked.pill_horizontal = Some(focus_right);
                        tracked.last = pos;
                        let progress = (dx.abs() / PILL_SWITCH_PX).clamp(0., 1.);
                        return Some(EdgeSwipeEvent::PillHorizontalBegin {
                            focus_right,
                            delta_x: dx,
                            progress,
                        });
                    }

                    if dy <= -slop && dy.abs() >= dx.abs() {
                        tracked.overview = true;
                        tracked.last = pos;
                        debug!(
                            "touch_edge_swipe: pill continuous bottom overview began from ({:.0},{:.0})",
                            tracked.start.x, tracked.start.y
                        );
                        return Some(EdgeSwipeEvent::OverviewBegin);
                    }
                    return None;
                }

                if dy <= -OVERVIEW_START_PX && dy.abs() >= dx.abs() {
                    tracked.overview = true;
                    tracked.last = pos;
                    debug!(
                        "touch_edge_swipe: continuous bottom overview began from ({:.0},{:.0})",
                        tracked.start.x, tracked.start.y
                    );
                    return Some(EdgeSwipeEvent::OverviewBegin);
                }

                // Predominantly horizontal travel outside the pill is a surface drag, not an edge swipe.
                if dx.abs() >= OVERVIEW_START_PX && dx.abs() > dy.abs() {
                    debug!("touch_edge_swipe: bottom swipe turned horizontal, releasing");
                    self.tracked = None;
                }
                return None;
            }

            let delta_y = tracked.last.y - pos.y;
            tracked.last = pos;
            if delta_y == 0. {
                return None;
            }
            return Some(EdgeSwipeEvent::OverviewUpdate { delta_y });
        }

        if tracked.zone.triggered(dx, dy) {
            tracked.latched = true;
            debug!("touch_edge_swipe: {:?} swipe triggered", tracked.zone);
            return Some(EdgeSwipeEvent::Trigger(tracked.zone));
        }

        None
    }

    /// Feed a finger lift; returns which continuous gesture must end.
    pub fn touch_up_event(&mut self, slot: TouchSlot) -> Option<EdgeSwipeEnd> {
        let tracked = self.tracked.take()?;
        if tracked.two_finger_bottom && (tracked.slot == slot || tracked.second_slot == Some(slot))
        {
            return None;
        }
        if tracked.slot != slot {
            // Put back an unrelated slot's tracking.
            self.tracked = Some(tracked);
            return None;
        }
        if let Some(focus_right) = tracked.pill_horizontal {
            let dx = tracked.last.x - tracked.start.x;
            let progress = (dx.abs() / PILL_SWITCH_PX).clamp(0., 1.);
            let commit = if focus_right {
                dx <= -PILL_SWITCH_PX
            } else {
                dx >= PILL_SWITCH_PX
            };
            return Some(EdgeSwipeEnd::PillHorizontal {
                focus_right,
                commit,
                progress,
            });
        }
        if tracked.overview {
            Some(EdgeSwipeEnd::Overview)
        } else if tracked.edge_scroll && tracked.edge_started {
            Some(EdgeSwipeEnd::HorizontalScroll)
        } else {
            None
        }
    }

    /// Feed a finger lift; returns `true` when a continuous Overview gesture must end.
    pub fn touch_up(&mut self, slot: TouchSlot) -> bool {
        matches!(self.touch_up_event(slot), Some(EdgeSwipeEnd::Overview))
    }

    /// Whether a continuous Overview gesture is currently driving the Overview.
    pub fn active_continuous(&self) -> bool {
        self.tracked.as_ref().is_some_and(|t| t.overview)
    }

    /// Whether a left/right edge scroll gesture is active.
    pub fn active_edge_scroll(&self) -> bool {
        self.tracked
            .as_ref()
            .is_some_and(|t| t.edge_scroll && t.edge_started)
    }

    /// Drop any in-progress tracking. Returns `true` when an active continuous Overview
    /// gesture was dropped and the caller must end it.
    pub fn reset(&mut self) -> bool {
        let overview = self.tracked.take().is_some_and(|t| t.overview);
        overview
    }
    pub fn has_legacy_tracked(&self) -> bool {
        self.tracked.is_some()
    }

    pub fn exclusive_active(&self) -> bool {
        self.exclusive.is_some()
    }

    /// Start exclusive ownership for an explicit-width hit. Only a fresh touch sequence
    /// with no legacy stroke may reserve.
    pub fn start_exclusive(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
        zone: SwipeZone,
        continuous: bool,
        action: Option<Action>,
    ) -> bool {
        self.start_exclusive_unified(
            slot,
            pos,
            zone,
            continuous,
            action,
            false,
            Rectangle::new(Point::from((0., 0.)), (0., 0.).into()),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_exclusive_unified(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
        zone: SwipeZone,
        continuous: bool,
        action: Option<Action>,
        in_pill_zone: bool,
        output_geom: Rectangle<f64, Logical>,
    ) -> bool {
        if self.exclusive.is_some() || self.tracked.is_some() {
            return false;
        }
        debug!(
            "touch_edge_swipe: exclusive hot zone {zone:?} from ({:.0},{:.0}) continuous={continuous} in_pill_zone={in_pill_zone}",
            pos.x, pos.y
        );
        self.exclusive = Some(ExclusiveTracked {
            owner: slot,
            slots: vec![slot],
            start: pos,
            zone,
            continuous,
            action,
            latched: false,
            overview: false,
            primary_active: true,
            aborted: false,
            last: pos,
            in_pill_zone,
            pill_horizontal: None,
            output_geom,
            two_finger_bottom: false,
            second_slot: None,
            second_start: Point::from((0., 0.)),
            second_last: Point::from((0., 0.)),
        });
        true
    }

    /// Add a subsequent contact to an active exclusive session. Returns true when the
    /// event was consumed by exclusive ownership.
    pub fn exclusive_touch_down(&mut self, slot: TouchSlot) -> bool {
        self.exclusive_touch_down_at(slot, None)
    }

    /// Same as [`Self::exclusive_touch_down`], additionally recognizing a second finger
    /// near the bottom edge as a two-finger virtual-keyboard swipe.
    pub fn exclusive_touch_down_at(
        &mut self,
        slot: TouchSlot,
        pos: Option<Point<f64, Logical>>,
    ) -> bool {
        let Some(ex) = self.exclusive.as_mut() else {
            return false;
        };
        if !ex.slots.contains(&slot) {
            ex.slots.push(slot);
        }
        if ex.zone == SwipeZone::Bottom
            && ex.output_geom.size.h > 0.0
            && !ex.overview
            && !ex.latched
            && !ex.aborted
            && !ex.two_finger_bottom
            && ex.slots.len() == 2
        {
            if let Some(p) = pos {
                let dist_bottom = ex.output_geom.loc.y + ex.output_geom.size.h - p.y;
                if dist_bottom >= 0.0 && dist_bottom <= TWO_FINGER_BOTTOM_ZONE_PX {
                    ex.two_finger_bottom = true;
                    ex.second_slot = Some(slot);
                    ex.second_start = p;
                    ex.second_last = p;
                }
            }
        }
        true
    }

    /// Feed motion for a contact during exclusive ownership. Only the owning primary finger
    /// drives single-finger gestures; two-finger bottom swipe tracks both fingers.
    pub fn exclusive_touch_motion(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
    ) -> Option<EdgeSwipeEvent> {
        let ex = self.exclusive.as_mut()?;
        if !ex.primary_active || ex.latched || ex.aborted {
            return None;
        }

        if ex.two_finger_bottom {
            if slot == ex.owner {
                ex.last = pos;
            } else if ex.second_slot == Some(slot) {
                ex.second_last = pos;
            } else {
                return None;
            }
            let start_cx = (ex.start.x + ex.second_start.x) / 2.;
            let start_cy = (ex.start.y + ex.second_start.y) / 2.;
            let cur_cx = (ex.last.x + ex.second_last.x) / 2.;
            let cur_cy = (ex.last.y + ex.second_last.y) / 2.;
            let avg_dx = cur_cx - start_cx;
            let avg_dy = cur_cy - start_cy;
            if avg_dy <= -TWO_FINGER_BOTTOM_UP_PX && avg_dy.abs() > avg_dx.abs() {
                ex.latched = true;
                ex.aborted = true;
                return Some(EdgeSwipeEvent::TwoFingerBottomUp);
            }
            return None;
        }

        if slot != ex.owner {
            return None;
        }

        let dx = pos.x - ex.start.x;
        let dy = pos.y - ex.start.y;

        if ex.continuous {
            if !ex.overview {
                if ex.in_pill_zone {
                    if let Some(focus_right) = ex.pill_horizontal {
                        let delta_x = pos.x - ex.last.x;
                        ex.last = pos;
                        let dx_total = pos.x - ex.start.x;
                        let progress = (dx_total.abs() / PILL_SWITCH_PX).clamp(0., 1.);
                        return Some(EdgeSwipeEvent::PillHorizontalUpdate {
                            focus_right,
                            delta_x,
                            progress,
                        });
                    }
                    let slop = PILL_HOLD_SLOP_PX;
                    if dx.abs() >= slop && dx.abs() > dy.abs() {
                        let focus_right = dx < 0.0;
                        ex.pill_horizontal = Some(focus_right);
                        ex.last = pos;
                        let progress = (dx.abs() / PILL_SWITCH_PX).clamp(0., 1.);
                        return Some(EdgeSwipeEvent::PillHorizontalBegin {
                            focus_right,
                            delta_x: dx,
                            progress,
                        });
                    }
                    if dy <= -slop && dy.abs() >= dx.abs() {
                        ex.overview = true;
                        ex.last = pos;
                        debug!(
                            "touch_edge_swipe: exclusive pill continuous bottom overview began from ({:.0},{:.0})",
                            ex.start.x, ex.start.y
                        );
                        return Some(EdgeSwipeEvent::OverviewBegin);
                    }
                    return None;
                }

                if dy <= -OVERVIEW_START_PX && dy.abs() >= dx.abs() {
                    ex.overview = true;
                    ex.last = pos;
                    debug!(
                        "touch_edge_swipe: exclusive continuous bottom overview began from ({:.0},{:.0})",
                        ex.start.x, ex.start.y
                    );
                    return Some(EdgeSwipeEvent::OverviewBegin);
                }

                // Predominantly horizontal travel outside the pill cancels the gesture,
                // while keeping ownership until all contacts lift.
                if dx.abs() >= OVERVIEW_START_PX && dx.abs() > dy.abs() {
                    debug!(
                        "touch_edge_swipe: exclusive bottom swipe turned horizontal, aborting gesture"
                    );
                    ex.aborted = true;
                    ex.latched = true;
                }
                return None;
            }

            let delta_y = ex.last.y - pos.y;
            ex.last = pos;
            if delta_y == 0. {
                return None;
            }
            return Some(EdgeSwipeEvent::OverviewUpdate { delta_y });
        }

        if ex.zone.triggered(dx, dy) {
            ex.latched = true;
            ex.aborted = true;
            debug!("touch_edge_swipe: exclusive {:?} swipe triggered", ex.zone);
            return Some(EdgeSwipeEvent::Trigger(ex.zone));
        }
        None
    }

    /// Abort any pending trigger/overview while keeping exclusive ownership of the contacts.
    /// Returns true when an active continuous Overview must be ended.
    pub fn exclusive_abort_gesture(&mut self) -> bool {
        let Some(ex) = self.exclusive.as_mut() else {
            return false;
        };
        ex.latched = true;
        ex.aborted = true;
        if ex.overview {
            ex.overview = false;
            true
        } else {
            false
        }
    }

    pub fn exclusive_action(&self) -> Option<Action> {
        self.exclusive.as_ref().and_then(|ex| ex.action.clone())
    }

    pub fn exclusive_overview_active(&self) -> bool {
        self.exclusive.as_ref().is_some_and(|ex| ex.overview)
    }

    /// Lift one contact from an exclusive session. Primary lift ends a continuous Overview
    /// but keeps swallowing any remaining contacts until the last one leaves.
    pub fn exclusive_touch_up(&mut self, slot: TouchSlot) -> ExclusiveUpOutcome {
        let Some(ex) = self.exclusive.as_mut() else {
            return ExclusiveUpOutcome::default();
        };

        let position = ex.slots.iter().position(|s| *s == slot);
        let was_primary = position.is_some() && ex.owner == slot && ex.primary_active;
        if let Some(position) = position {
            ex.slots.remove(position);
        }

        let mut ended_overview = false;
        if was_primary {
            ex.primary_active = false;
            if ex.overview {
                ex.overview = false;
                ended_overview = true;
            }
        }

        let session_ended = ex.slots.is_empty();
        if session_ended {
            self.exclusive = None;
        }

        ExclusiveUpOutcome {
            handled: true,
            ended_overview,
            session_ended,
        }
    }

    /// Hardware touch cancel: drop all exclusive ownership.
    pub fn exclusive_cancel(&mut self) -> ExclusiveCancelOutcome {
        let Some(ex) = self.exclusive.take() else {
            return ExclusiveCancelOutcome::default();
        };
        ExclusiveCancelOutcome {
            handled: true,
            ended_overview: ex.overview,
        }
    }

    /// Drop tracking and return which continuous gesture (if any) was active.
    pub fn take_continuous_end(&mut self) -> Option<EdgeSwipeEnd> {
        let tracked = self.tracked.take()?;
        if let Some(focus_right) = tracked.pill_horizontal {
            let dx = tracked.last.x - tracked.start.x;
            let progress = (dx.abs() / PILL_SWITCH_PX).clamp(0., 1.);
            return Some(EdgeSwipeEnd::PillHorizontal {
                focus_right,
                commit: false,
                progress,
            });
        }
        if tracked.overview {
            Some(EdgeSwipeEnd::Overview)
        } else if tracked.edge_scroll && tracked.edge_started {
            Some(EdgeSwipeEnd::HorizontalScroll)
        } else {
            None
        }
    }
}

/// Swallows touch events for the remainder of an edge swipe so surfaces under the finger don't
/// receive a stray drag after the gesture fires.
pub struct EdgeSwipeGrab {
    start_data: TouchGrabStartData<State>,
    slot: TouchSlot,
}

impl EdgeSwipeGrab {
    pub fn new(start_data: TouchGrabStartData<State>, slot: TouchSlot) -> Self {
        Self { start_data, slot }
    }
}

impl TouchGrab<State> for EdgeSwipeGrab {
    fn down(
        &mut self,
        _data: &mut State,
        _handle: &mut TouchInnerHandle<'_, State>,
        _focus: Option<(<State as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        _event: &DownEvent,
    ) {
        // Swallowed.
    }

    fn up(&mut self, data: &mut State, handle: &mut TouchInnerHandle<'_, State>, event: &UpEvent) {
        // Swallowed; release the grab when the initiating finger lifts. The grab
        // hides this lift from State::on_touch_up, so finish the passive edge
        // tracker here or the next touch would still see its latched stroke.
        if event.slot == self.slot {
            data.reset_touch_edge_gesture();
            handle.unset_grab(self, data);
        }
    }

    fn motion(
        &mut self,
        _data: &mut State,
        _handle: &mut TouchInnerHandle<'_, State>,
        _focus: Option<(<State as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        _event: &MotionEvent,
    ) {
        // Swallowed.
    }

    fn frame(&mut self, _data: &mut State, _handle: &mut TouchInnerHandle<'_, State>) {
        // Swallowed.
    }

    fn cancel(&mut self, data: &mut State, handle: &mut TouchInnerHandle<'_, State>) {
        data.reset_touch_edge_gesture();
        handle.unset_grab(self, data);
    }

    fn shape(
        &mut self,
        _data: &mut State,
        _handle: &mut TouchInnerHandle<'_, State>,
        _event: &ShapeEvent,
    ) {
        // Swallowed.
    }

    fn orientation(
        &mut self,
        _data: &mut State,
        _handle: &mut TouchInnerHandle<'_, State>,
        _event: &OrientationEvent,
    ) {
        // Swallowed.
    }

    fn start_data(&self) -> &TouchGrabStartData<State> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut State) {}
}

#[cfg(test)]
mod tests {
    use smithay::utils::Size;

    use super::*;

    fn slot(id: u32) -> TouchSlot {
        TouchSlot::from(Some(id))
    }

    fn pt(x: f64, y: f64) -> Point<f64, Logical> {
        Point::from((x, y))
    }

    fn geom(x: f64, y: f64, w: f64, h: f64) -> Rectangle<f64, Logical> {
        Rectangle::new(Point::from((x, y)), Size::from((w, h)))
    }

    #[test]
    fn swipe_up_from_bottom_edge_triggers() {
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(
                slot(0),
                pt(500.0, 1270.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            Some(SwipeZone::Bottom)
        );
        assert_eq!(tracker.touch_motion(slot(0), pt(500.0, 1240.0)), None);
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 1220.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::Bottom))
        );
        // Latched: no second trigger.
        assert_eq!(tracker.touch_motion(slot(0), pt(500.0, 1000.0)), None);
    }

    #[test]
    fn swipe_down_from_top_edge_triggers() {
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(
                slot(0),
                pt(500.0, 10.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            Some(SwipeZone::Top)
        );
        assert_eq!(tracker.touch_motion(slot(0), pt(500.0, 30.0)), None);
        // Center point is not left of the output center: right half -> control center.
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 60.0)),
            Some(EdgeSwipeEvent::TriggerTop { left: false })
        );

        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(
                slot(0),
                pt(200.0, 10.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            Some(SwipeZone::Top)
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(200.0, 60.0)),
            Some(EdgeSwipeEvent::TriggerTop { left: true })
        );
    }

    #[test]
    fn swipe_right_from_left_edge_triggers() {
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(
                slot(0),
                pt(10.0, 640.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            Some(SwipeZone::Left)
        );
        // Ten logical pixels inward starts the live horizontal scroll gesture.
        assert_eq!(
            tracker.touch_motion(slot(0), pt(20.0, 640.0)),
            Some(EdgeSwipeEvent::EdgeScrollBegin {
                zone: SwipeZone::Left
            })
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(50.0, 640.0)),
            Some(EdgeSwipeEvent::EdgeScrollUpdate { delta_x: 30.0 })
        );
        // Reversing feeds a negative delta, so the view can rubber-band back before release.
        assert_eq!(
            tracker.touch_motion(slot(0), pt(37.0, 640.0)),
            Some(EdgeSwipeEvent::EdgeScrollUpdate { delta_x: -13.0 })
        );
        assert_eq!(
            tracker.touch_up_event(slot(0)),
            Some(EdgeSwipeEnd::HorizontalScroll)
        );
    }

    #[test]
    fn swipe_left_from_right_edge_triggers() {
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(
                slot(0),
                pt(990.0, 640.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            Some(SwipeZone::Right)
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(980.0, 640.0)),
            Some(EdgeSwipeEvent::EdgeScrollBegin {
                zone: SwipeZone::Right
            })
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(950.0, 640.0)),
            Some(EdgeSwipeEvent::EdgeScrollUpdate { delta_x: -30.0 })
        );
        assert_eq!(
            tracker.touch_up_event(slot(0)),
            Some(EdgeSwipeEnd::HorizontalScroll)
        );
    }

    #[test]
    fn wrong_direction_does_not_trigger() {
        let mut tracker = EdgeSwipeTracker::default();
        tracker.touch_down(
            slot(0),
            pt(500.0, 1270.0),
            geom(0., 0., 1000., 1280.),
            &[],
            false,
        );
        // Downward motion from the bottom edge.
        assert_eq!(tracker.touch_motion(slot(0), pt(500.0, 1300.0)), None);
        // Mostly-horizontal movement past the threshold.
        assert_eq!(tracker.touch_motion(slot(0), pt(700.0, 1240.0)), None);

        let mut tracker = EdgeSwipeTracker::default();
        tracker.touch_down(
            slot(0),
            pt(10.0, 640.0),
            geom(0., 0., 1000., 1280.),
            &[],
            false,
        );
        // Leftward motion from the left edge.
        assert_eq!(tracker.touch_motion(slot(0), pt(-30.0, 640.0)), None);
    }

    #[test]
    fn corner_swipes_trigger() {
        let g = geom(0., 0., 1000., 1280.);

        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(10.0, 10.0), g, &[], false),
            Some(SwipeZone::TopLeft)
        );
        assert_eq!(tracker.touch_motion(slot(0), pt(25.0, 25.0)), None);
        assert_eq!(
            tracker.touch_motion(slot(0), pt(31.0, 31.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::TopLeft))
        );

        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(990.0, 10.0), g, &[], false),
            Some(SwipeZone::TopRight)
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(965.0, 35.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::TopRight))
        );

        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(10.0, 1270.0), g, &[], false),
            Some(SwipeZone::BottomLeft)
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(35.0, 1245.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::BottomLeft))
        );

        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(990.0, 1270.0), g, &[], false),
            Some(SwipeZone::BottomRight)
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(965.0, 1245.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::BottomRight))
        );
    }

    #[test]
    fn mostly_straight_swipe_near_corner_does_not_trigger() {
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(
                slot(0),
                pt(10.0, 1270.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            Some(SwipeZone::BottomLeft)
        );
        // Mostly-horizontal: dy too small for the corner, dominance fails the bottom edge.
        assert_eq!(tracker.touch_motion(slot(0), pt(200.0, 1255.0)), None);
        // Continuing right past any edge threshold still fires nothing.
        assert_eq!(tracker.touch_motion(slot(0), pt(400.0, 1256.0)), None);

        // Mostly-vertical mirror.
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(
                slot(0),
                pt(10.0, 1270.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            Some(SwipeZone::BottomLeft)
        );
        assert_eq!(tracker.touch_motion(slot(0), pt(25.0, 1000.0)), None);
    }

    #[test]
    fn corner_zone_wins_over_edges() {
        assert_eq!(
            SwipeZone::classify(pt(5.0, 5.0), geom(0., 0., 1000., 1280.)),
            Some(SwipeZone::TopLeft)
        );
        assert_eq!(
            SwipeZone::classify(pt(995.0, 1275.0), geom(0., 0., 1000., 1280.)),
            Some(SwipeZone::BottomRight)
        );
    }

    #[test]
    fn touch_outside_edge_zone_ignored() {
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(
                slot(0),
                pt(500.0, 1000.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            None
        );
        assert_eq!(tracker.touch_motion(slot(0), pt(500.0, 900.0)), None);

        // Zone boundary: exactly 48px from the bottom edge arms, 49px does not.
        assert_eq!(
            tracker.touch_down(
                slot(1),
                pt(500.0, 1232.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            Some(SwipeZone::Bottom)
        );
        tracker.touch_up(slot(1));
        assert_eq!(
            tracker.touch_down(
                slot(1),
                pt(500.0, 1231.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            None
        );
    }

    #[test]
    fn second_finger_aborts() {
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(
                slot(0),
                pt(500.0, 1270.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            Some(SwipeZone::Bottom)
        );
        assert_eq!(
            tracker.touch_down(
                slot(1),
                pt(600.0, 1270.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            None
        );
        assert_eq!(tracker.touch_motion(slot(0), pt(500.0, 1200.0)), None);
    }

    #[test]
    fn rearms_after_finger_lifts() {
        let mut tracker = EdgeSwipeTracker::default();
        tracker.touch_down(
            slot(0),
            pt(500.0, 1270.0),
            geom(0., 0., 1000., 1280.),
            &[],
            false,
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 1220.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::Bottom))
        );
        tracker.touch_up(slot(0));
        assert_eq!(
            tracker.touch_down(
                slot(0),
                pt(500.0, 1270.0),
                geom(0., 0., 1000., 1280.),
                &[],
                false
            ),
            Some(SwipeZone::Bottom)
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 1220.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::Bottom))
        );
    }

    #[test]
    fn geometry_is_per_output() {
        // The same global point is 10px from the second output's left edge...
        assert_eq!(
            SwipeZone::classify(pt(1930.0, 700.0), geom(1920., 0., 1000., 1280.)),
            Some(SwipeZone::Left)
        );
        // ...and mid-screen on the first output (classify assumes the point
        // lies inside the geometry it is given, as output_under() guarantees).
        assert_eq!(
            SwipeZone::classify(pt(1000.0, 700.0), geom(0., 0., 1920., 1280.)),
            None
        );
        // Right edge of the first output.
        assert_eq!(
            SwipeZone::classify(pt(1910.0, 700.0), geom(0., 0., 1920., 1280.)),
            Some(SwipeZone::Right)
        );

        // End-to-end against the second output's geometry.
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(
                slot(0),
                pt(1930.0, 700.0),
                geom(1920., 0., 1000., 1280.),
                &[],
                false
            ),
            Some(SwipeZone::Left)
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(1980.0, 700.0)),
            Some(EdgeSwipeEvent::EdgeScrollBegin {
                zone: SwipeZone::Left
            })
        );
    }

    #[test]
    fn bottom_hot_zone_keeps_touch_for_the_surface() {
        let g = geom(0., 0., 1000., 1280.);
        let zones = [BottomHotZone {
            start: 420.,
            end: 580.,
            height: 0.0,
        }];

        // Inside the shell's peek strip: never arm an edge gesture, even in a corner overlap.
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(500.0, 1270.0), g, &zones, true),
            None
        );
        assert_eq!(tracker.touch_motion(slot(0), pt(500.0, 1180.0)), None);

        // A stroke starting outside the strip still arms.
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(200.0, 1270.0), g, &zones, true),
            Some(SwipeZone::Bottom)
        );

        // Boundaries are inclusive.
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(420.0, 1270.0), g, &zones, true),
            None
        );
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(580.0, 1270.0), g, &zones, true),
            None
        );
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(581.0, 1270.0), g, &zones, true),
            Some(SwipeZone::Bottom)
        );
    }

    #[test]
    fn hot_zone_coordinates_are_output_local() {
        // Second output starting at x=1920: a zone at 0..120 must not block a stroke that
        // starts 600px into the first output.
        let g = geom(1920., 0., 1000., 1280.);
        let zones = [BottomHotZone {
            start: 0.,
            end: 120.,
            height: 0.0,
        }];
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(1940.0, 1270.0), g, &zones, true),
            None
        );
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(2500.0, 1270.0), g, &zones, true),
            Some(SwipeZone::Bottom)
        );
    }

    #[test]
    fn continuous_bottom_overview_tracks_the_finger_and_cancels() {
        let g = geom(0., 0., 1000., 1280.);
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(500.0, 1270.0), g, &[], true),
            Some(SwipeZone::Bottom)
        );

        // Below the start deadzone nothing happens: taps and small jitter stay quiet.
        assert_eq!(tracker.touch_motion(slot(0), pt(500.0, 1268.0)), None);
        // 8px is still inside the deadzone.
        assert_eq!(tracker.touch_motion(slot(0), pt(500.0, 1262.0)), None);
        // 10px upward starts the continuous gesture.
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 1260.0)),
            Some(EdgeSwipeEvent::OverviewBegin)
        );
        // Further travel is fed as upward deltas.
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 1230.0)),
            Some(EdgeSwipeEvent::OverviewUpdate { delta_y: 30.0 })
        );
        // Dragging back gives a negative delta, so the overview can be pulled closed again.
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 1250.0)),
            Some(EdgeSwipeEvent::OverviewUpdate { delta_y: -20.0 })
        );
        // Lift ends the gesture.
        assert!(tracker.touch_up(slot(0)));
        // The stroke is over; a second lift is not a gesture end.
        assert!(!tracker.touch_up(slot(0)));
    }

    #[test]
    fn continuous_bottom_aborts_when_the_finger_drags_horizontally() {
        let g = geom(0., 0., 1000., 1280.);
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(500.0, 1270.0), g, &[], true),
            Some(SwipeZone::Bottom)
        );
        // Dominant horizontal travel is a surface drag: no overview, tracker dropped.
        assert_eq!(tracker.touch_motion(slot(0), pt(540.0, 1266.0)), None);
        // Even a later upward move cannot resurrect the dropped stroke.
        assert_eq!(tracker.touch_motion(slot(0), pt(540.0, 1180.0)), None);
        assert!(!tracker.touch_up(slot(0)));
    }

    #[test]
    fn continuous_disabled_keeps_the_discrete_trigger() {
        let g = geom(0., 0., 1000., 1280.);
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(500.0, 1270.0), g, &[], false),
            Some(SwipeZone::Bottom)
        );
        assert_eq!(tracker.touch_motion(slot(0), pt(500.0, 1250.0)), None);
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 1220.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::Bottom))
        );
        // Latched: no further events, and the lift is not a continuous end.
        assert_eq!(tracker.touch_motion(slot(0), pt(500.0, 1100.0)), None);
        assert!(!tracker.touch_up(slot(0)));
    }

    #[test]
    fn continuous_mode_leaves_other_edges_discrete() {
        let g = geom(0., 0., 1000., 1280.);
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(500.0, 10.0), g, &[], true),
            Some(SwipeZone::Top)
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 60.0)),
            Some(EdgeSwipeEvent::TriggerTop { left: false })
        );
    }

    #[test]
    fn reset_reports_an_active_continuous_gesture() {
        let g = geom(0., 0., 1000., 1280.);
        let mut tracker = EdgeSwipeTracker::default();
        tracker.touch_down(slot(0), pt(500.0, 1270.0), g, &[], true);
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 1255.0)),
            Some(EdgeSwipeEvent::OverviewBegin)
        );
        assert!(tracker.reset());

        let mut tracker = EdgeSwipeTracker::default();
        tracker.touch_down(slot(0), pt(500.0, 1270.0), g, &[], false);
        assert!(!tracker.reset());
    }

    #[test]
    fn effective_zones_only_include_bound_or_continuous_edges() {
        let config = niri_config::Config::parse_mem("").unwrap();
        let eff = EffectiveEdgeZones::from_gestures(&config.gestures);
        assert!(eff.bottom);
        assert!(eff.bottom_continuous);
        assert!(!eff.top && !eff.left && !eff.right);
        assert!(!eff.top_left && !eff.top_right && !eff.bottom_left && !eff.bottom_right);

        // A corner-only binding with continuous_overview explicitly disabled has no
        // effective edge; the corner alone is reserved.
        let config = niri_config::Config::parse_mem(
            r#"
            gestures {
                touchscreen-edge-zone-width 12
                touchscreen-edge-swipe {
                    continuous-overview false
                }
                touchscreen-corner-swipe {
                    top-left { focus-column-left; }
                }
            }
            "#,
        )
        .unwrap();
        let eff = EffectiveEdgeZones::from_gestures(&config.gestures);
        assert!(!eff.bottom && !eff.top && !eff.left && !eff.right);
        assert!(eff.top_left && !eff.top_right && !eff.bottom_left && !eff.bottom_right);

        // Bottom bound to a non-overview action disables continuous mode but keeps the edge.
        let config = niri_config::Config::parse_mem(
            r#"
            gestures {
                touchscreen-edge-swipe {
                    bottom { toggle-window-floating; }
                    top { focus-column-left; }
                }
            }
            "#,
        )
        .unwrap();
        let eff = EffectiveEdgeZones::from_gestures(&config.gestures);
        assert!(eff.bottom && eff.top && !eff.bottom_continuous);
    }

    #[test]
    fn exclusive_hot_zone_boundary_is_inclusive_and_has_no_legacy_fallback() {
        let g = geom(0., 0., 1000., 1280.);
        let eff = EffectiveEdgeZones {
            bottom: true,
            bottom_continuous: true,
            ..Default::default()
        };

        // 12 logical px from the bottom is inside (inclusive); 13 px is outside, even
        // though it is inside the legacy 48px zone.
        let hit = classify_exclusive(pt(500.0, 1268.0), g, 12.0, eff).unwrap();
        assert_eq!(hit.zone, SwipeZone::Bottom);
        assert!(hit.continuous);
        assert_eq!(classify_exclusive(pt(500.0, 1267.0), g, 12.0, eff), None);
        assert_eq!(classify_exclusive(pt(500.0, 1232.0), g, 12.0, eff), None);

        // Width zero disables classification.
        assert_eq!(classify_exclusive(pt(500.0, 1279.9), g, 0.0, eff), None);

        // Unbound top/left/right edges are not reserved.
        assert_eq!(classify_exclusive(pt(500.0, 1.0), g, 12.0, eff), None);
        assert_eq!(classify_exclusive(pt(1.0, 600.0), g, 12.0, eff), None);
        assert_eq!(classify_exclusive(pt(999.0, 600.0), g, 12.0, eff), None);
    }

    #[test]
    fn exclusive_corner_priority_and_nearest_effective_edge() {
        let g = geom(0., 0., 1000., 1280.);

        // Bound corner wins even when the touch is closer to one adjacent edge.
        let eff = EffectiveEdgeZones {
            top: true,
            left: true,
            top_left: true,
            ..Default::default()
        };
        let hit = classify_exclusive(pt(2.0, 9.0), g, 12.0, eff).unwrap();
        assert_eq!(hit.zone, SwipeZone::TopLeft);
        assert!(!hit.continuous);

        // Unbound corner falls through to the nearest effective adjacent edge.
        let eff = EffectiveEdgeZones {
            top: true,
            left: true,
            ..Default::default()
        };
        assert_eq!(
            classify_exclusive(pt(5.0, 9.0), g, 12.0, eff).unwrap().zone,
            SwipeZone::Left
        );
        assert_eq!(
            classify_exclusive(pt(9.0, 5.0), g, 12.0, eff).unwrap().zone,
            SwipeZone::Top
        );

        // Equal distance tie is deterministic: Top before Left.
        assert_eq!(
            classify_exclusive(pt(5.0, 5.0), g, 12.0, eff).unwrap().zone,
            SwipeZone::Top
        );

        // Only one adjacent edge bound: use it instead of leaving a dead corner.
        let eff = EffectiveEdgeZones {
            left: true,
            ..Default::default()
        };
        assert_eq!(
            classify_exclusive(pt(5.0, 5.0), g, 12.0, eff).unwrap().zone,
            SwipeZone::Left
        );

        // Neither adjacent edge nor corner bound: no reservation.
        let eff = EffectiveEdgeZones::default();
        assert_eq!(classify_exclusive(pt(5.0, 5.0), g, 12.0, eff), None);

        // Bottom continuous wins the unbound bottom-left corner when it is the only
        // effective adjacent edge.
        let eff = EffectiveEdgeZones {
            bottom: true,
            bottom_continuous: true,
            ..Default::default()
        };
        let hit = classify_exclusive(pt(5.0, 1278.0), g, 12.0, eff).unwrap();
        assert_eq!(hit.zone, SwipeZone::Bottom);
        assert!(hit.continuous);
    }

    #[test]
    fn exclusive_session_tracks_multiple_slots_and_ends_overview_on_primary_up() {
        let mut tracker = EdgeSwipeTracker::default();
        let start = pt(500.0, 1275.0);
        assert!(tracker.start_exclusive(slot(0), start, SwipeZone::Bottom, true, None,));
        assert!(tracker.exclusive_active());
        assert_eq!(
            tracker.exclusive_touch_motion(slot(0), pt(500.0, 1250.0)),
            Some(EdgeSwipeEvent::OverviewBegin)
        );
        assert_eq!(
            tracker.exclusive_touch_motion(slot(0), pt(500.0, 1240.0)),
            Some(EdgeSwipeEvent::OverviewUpdate { delta_y: 10.0 })
        );

        // A second contact is swallowed and cannot drive or cancel the primary gesture.
        assert!(tracker.exclusive_touch_down(slot(1)));
        assert_eq!(
            tracker.exclusive_touch_motion(slot(1), pt(100.0, 100.0)),
            None
        );
        assert_eq!(
            tracker.exclusive_touch_motion(slot(0), pt(500.0, 1230.0)),
            Some(EdgeSwipeEvent::OverviewUpdate { delta_y: 10.0 })
        );

        // Primary lifts first: Overview ends once, but ownership remains for slot 1.
        let up = tracker.exclusive_touch_up(slot(0));
        assert!(up.handled && up.ended_overview && !up.session_ended);
        assert!(tracker.exclusive_active());
        assert_eq!(
            tracker.exclusive_touch_motion(slot(1), pt(500.0, 1200.0)),
            None
        );

        // Last contact lifts: clean state, ready for the next gesture.
        let up = tracker.exclusive_touch_up(slot(1));
        assert!(up.handled && !up.ended_overview && up.session_ended);
        assert!(!tracker.exclusive_active());

        // A new session can start immediately.
        assert!(tracker.start_exclusive(slot(0), start, SwipeZone::Bottom, true, None,));
        let cancel = tracker.exclusive_cancel();
        assert!(cancel.handled && !cancel.ended_overview);
        assert!(!tracker.exclusive_active());
    }

    #[test]
    fn exclusive_discrete_trigger_latches_once_and_keeps_swallowing() {
        let mut tracker = EdgeSwipeTracker::default();
        assert!(tracker.start_exclusive(
            slot(0),
            pt(500.0, 5.0),
            SwipeZone::Top,
            false,
            Some(Action::ToggleWindowFloating),
        ));
        assert!(tracker.exclusive_touch_down(slot(1)));
        assert_eq!(
            tracker.exclusive_touch_motion(slot(0), pt(500.0, 30.0)),
            None
        );
        assert_eq!(
            tracker.exclusive_touch_motion(slot(0), pt(500.0, 60.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::Top))
        );
        // Latched: further motion cannot retrigger.
        assert_eq!(
            tracker.exclusive_touch_motion(slot(0), pt(500.0, 200.0)),
            None
        );
        let up = tracker.exclusive_touch_up(slot(0));
        assert!(up.handled && !up.ended_overview && !up.session_ended);
        assert_eq!(
            tracker.exclusive_touch_motion(slot(1), pt(500.0, 200.0)),
            None
        );
        let up = tracker.exclusive_touch_up(slot(1));
        assert!(up.session_ended);
        assert!(!tracker.exclusive_active());
    }

    #[test]
    fn exclusive_continuous_horizontal_drag_aborts_but_keeps_ownership() {
        let mut tracker = EdgeSwipeTracker::default();
        assert!(tracker.start_exclusive(slot(0), pt(500.0, 1275.0), SwipeZone::Bottom, true, None,));
        // Predominantly horizontal travel aborts the gesture.
        assert_eq!(
            tracker.exclusive_touch_motion(slot(0), pt(540.0, 1270.0)),
            None
        );
        // Even a later upward move cannot resurrect it.
        assert_eq!(
            tracker.exclusive_touch_motion(slot(0), pt(540.0, 1100.0)),
            None
        );
        assert!(tracker.exclusive_active());
        let up = tracker.exclusive_touch_up(slot(0));
        assert!(up.session_ended && !up.ended_overview);
        assert!(!tracker.exclusive_active());
    }

    #[test]
    fn exclusive_abort_gesture_ends_overview_once_but_keeps_slots() {
        let mut tracker = EdgeSwipeTracker::default();
        assert!(tracker.start_exclusive(slot(0), pt(500.0, 1275.0), SwipeZone::Bottom, true, None,));
        assert_eq!(
            tracker.exclusive_touch_motion(slot(0), pt(500.0, 1250.0)),
            Some(EdgeSwipeEvent::OverviewBegin)
        );
        assert!(tracker.exclusive_overview_active());
        assert!(tracker.exclusive_abort_gesture());
        assert!(!tracker.exclusive_overview_active());
        assert!(!tracker.exclusive_abort_gesture());
        assert!(tracker.exclusive_active());
        assert_eq!(
            tracker.exclusive_touch_motion(slot(0), pt(500.0, 1200.0)),
            None
        );
        let up = tracker.exclusive_touch_up(slot(0));
        assert!(up.session_ended && !up.ended_overview);
        assert!(!tracker.exclusive_active());
    }

    #[test]
    fn top_edge_is_inert_without_fullscreen_window() {
        let g = geom(0., 0., 1000., 1280.);
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down_context(slot(0), pt(200.0, 10.0), g, &[], true, false),
            None
        );
        assert_eq!(tracker.touch_motion(slot(0), pt(200.0, 80.0)), None);
    }

    #[test]
    fn top_edge_halves_select_left_and_right_widgets() {
        let g = geom(0., 0., 1000., 1280.);
        let mut left = EdgeSwipeTracker::default();
        assert_eq!(
            left.touch_down_context(slot(0), pt(250.0, 10.0), g, &[], true, true),
            Some(SwipeZone::Top)
        );
        assert_eq!(
            left.touch_motion(slot(0), pt(250.0, 70.0)),
            Some(EdgeSwipeEvent::TriggerTop { left: true })
        );
        let mut right = EdgeSwipeTracker::default();
        assert_eq!(
            right.touch_down_context(slot(0), pt(750.0, 10.0), g, &[], true, true),
            Some(SwipeZone::Top)
        );
        assert_eq!(
            right.touch_motion(slot(0), pt(750.0, 70.0)),
            Some(EdgeSwipeEvent::TriggerTop { left: false })
        );
    }

    #[test]
    fn edge_scroll_begins_inward_and_can_reverse() {
        let g = geom(0., 0., 1000., 1280.);
        let mut tracker = EdgeSwipeTracker::default();
        assert_eq!(
            tracker.touch_down(slot(0), pt(1000.0 - 4.0, 600.0), g, &[], false),
            Some(SwipeZone::Right)
        );
        // Moving back toward the edge (outward) does not arm.
        assert_eq!(tracker.touch_motion(slot(0), pt(1000.0 - 1.0, 600.0)), None);
        assert_eq!(
            tracker.touch_motion(slot(0), pt(980.0, 600.0)),
            Some(EdgeSwipeEvent::EdgeScrollBegin {
                zone: SwipeZone::Right
            })
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(960.0, 600.0)),
            Some(EdgeSwipeEvent::EdgeScrollUpdate { delta_x: -20.0 })
        );
        assert_eq!(
            tracker.touch_motion(slot(0), pt(970.0, 600.0)),
            Some(EdgeSwipeEvent::EdgeScrollUpdate { delta_x: 10.0 })
        );
        assert_eq!(
            tracker.touch_up_event(slot(0)),
            Some(EdgeSwipeEnd::HorizontalScroll)
        );
    }

    #[test]
    fn pill_height_extends_hit_zone_beyond_explicit_edge_width() {
        let g = geom(0., 0., 1000., 1280.);
        let zones = [BottomHotZone {
            start: 472.0,
            end: 528.0,
            height: 40.0,
        }];
        let eff = EffectiveEdgeZones {
            top: false,
            bottom: true,
            left: true,
            right: true,
            top_left: false,
            top_right: false,
            bottom_left: false,
            bottom_right: false,
            bottom_continuous: true,
        };
        let mut tracker = EdgeSwipeTracker::default();
        let (zone, in_pill) = tracker.touch_down_contending(
            slot(0),
            pt(500.0, 1250.0),
            g,
            &zones,
            Some(12.0),
            eff,
            false,
            None,
        );
        assert_eq!(zone, Some(SwipeZone::Bottom));
        assert!(
            in_pill,
            "touch 30px above bottom inside thick pill must be a pill hit"
        );
        tracker.reset();

        // Outside the pill's vertical reach and explicit edge width: inert.
        let mut tracker = EdgeSwipeTracker::default();
        let (zone, in_pill) = tracker.touch_down_contending(
            slot(0),
            pt(500.0, 1235.0),
            g,
            &zones,
            Some(12.0),
            eff,
            false,
            None,
        );
        assert_eq!(zone, None);
        assert!(!in_pill);

        // Bottom-edge touch horizontally outside the pill: edge gesture, not pill.
        let mut tracker = EdgeSwipeTracker::default();
        let (zone, in_pill) = tracker.touch_down_contending(
            slot(0),
            pt(600.0, 1272.0),
            g,
            &zones,
            Some(12.0),
            eff,
            false,
            None,
        );
        assert_eq!(zone, Some(SwipeZone::Bottom));
        assert!(!in_pill);
    }

    #[test]
    fn pill_zone_switches_left_natural_and_still_opens_overview() {
        let g = geom(0., 0., 1000., 1280.);
        let zones = [BottomHotZone {
            start: 472.0,
            end: 528.0,
            height: 0.0,
        }];
        let mut tracker = EdgeSwipeTracker::default();
        let (zone, in_pill) = tracker.touch_down_unified(
            slot(0),
            pt(465.0, 1270.0),
            g,
            &zones,
            true,
            false,
            false,
            [false; 4],
        );
        assert_eq!(zone, Some(SwipeZone::Bottom));
        assert!(in_pill);
        // Crossing the hold slop starts a live leftward preview (right column follows).
        let begin = tracker.touch_motion(slot(0), pt(453.0, 1269.0));
        let Some(EdgeSwipeEvent::PillHorizontalBegin {
            focus_right,
            delta_x,
            progress,
        }) = begin
        else {
            panic!("expected pill horizontal begin, got {begin:?}");
        };
        assert!(focus_right);
        assert_eq!(delta_x, -12.0);
        assert!((progress - 12.0 / PILL_SWITCH_PX).abs() < 1e-6);

        // Further movement keeps updating progress instead of switching instantly.
        let update = tracker.touch_motion(slot(0), pt(437.0, 1268.0));
        let Some(EdgeSwipeEvent::PillHorizontalUpdate {
            focus_right: update_right,
            delta_x: update_dx,
            progress: update_progress,
        }) = update
        else {
            panic!("expected pill horizontal update, got {update:?}");
        };
        assert!(update_right);
        assert_eq!(update_dx, -16.0);
        assert!((update_progress - 1.0).abs() < 1e-6);
        assert_eq!(
            tracker.touch_up_event(slot(0)),
            Some(EdgeSwipeEnd::PillHorizontal {
                focus_right: true,
                commit: true,
                progress: 1.0,
            })
        );

        // Releasing before the 28px threshold commits nothing.
        let mut cancel_tracker = EdgeSwipeTracker::default();
        cancel_tracker.touch_down_unified(
            slot(0),
            pt(465.0, 1270.0),
            g,
            &zones,
            true,
            false,
            false,
            [false; 4],
        );
        assert!(matches!(
            cancel_tracker.touch_motion(slot(0), pt(448.0, 1269.0)),
            Some(EdgeSwipeEvent::PillHorizontalBegin { .. })
        ));
        let Some(EdgeSwipeEnd::PillHorizontal {
            commit, progress, ..
        }) = cancel_tracker.touch_up_event(slot(0))
        else {
            panic!("expected pill horizontal end");
        };
        assert!(!commit);
        assert!(progress < 1.0);

        // Fullscreen disables pill zone.
        let mut tracker = EdgeSwipeTracker::default();
        let (zone, in_pill) = tracker.touch_down_unified(
            slot(0),
            pt(500.0, 1270.0),
            g,
            &zones,
            true,
            true,
            true,
            [false; 4],
        );
        assert_eq!(zone, Some(SwipeZone::Bottom));
        assert!(!in_pill);
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 1250.0)),
            Some(EdgeSwipeEvent::OverviewBegin)
        );
    }

    #[test]
    fn two_finger_bottom_swipe_up_triggers_keyboard_event() {
        let g = geom(0., 0., 1000., 1280.);
        let mut tracker = EdgeSwipeTracker::default();
        tracker.touch_down_unified(
            slot(0),
            pt(420.0, 1270.0),
            g,
            &[],
            true,
            false,
            false,
            [false; 4],
        );
        tracker.touch_down_unified(
            slot(1),
            pt(520.0, 1272.0),
            g,
            &[],
            true,
            false,
            false,
            [false; 4],
        );
        assert!(tracker.is_two_finger_bottom());
        tracker.touch_motion(slot(0), pt(420.0, 1230.0));
        assert_eq!(
            tracker.touch_motion(slot(1), pt(520.0, 1232.0)),
            Some(EdgeSwipeEvent::TwoFingerBottomUp)
        );
        assert_eq!(tracker.touch_motion(slot(1), pt(520.0, 1180.0)), None);
    }
}
