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
    /// The left/right edge began a continuous column scroll gesture.
    EdgeScrollBegin { zone: SwipeZone },
    /// Finger movement since the last event during a left/right edge scroll.
    EdgeScrollUpdate { delta_x: f64 },
}

/// How a continuous edge gesture ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeSwipeEnd {
    Overview,
    HorizontalScroll,
}

/// A shell-owned range along the bottom edge, in output-local logical coordinates.
///
/// Touches that start inside one belong to the surface under the finger (a hidden dock's
/// peek strip), so the compositor never arms an edge gesture there.
#[derive(Debug, Clone, Copy)]
pub struct BottomHotZone {
    pub start: f64,
    pub end: f64,
}

impl BottomHotZone {
    fn contains(&self, x: f64) -> bool {
        self.start <= x && x <= self.end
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
    /// Last fed position, for continuous gesture deltas.
    last: Point<f64, Logical>,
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
            last: pos,
        });
        Some(zone)
    }

    /// Feed finger motion; returns the next gesture event, if any.
    pub fn touch_motion(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
    ) -> Option<EdgeSwipeEvent> {
        let tracked = self.tracked.as_mut()?;
        if tracked.slot != slot || tracked.latched {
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

        // Top edge only arms in fullscreen; left/right half chooses the shell popout.
        if tracked.zone == SwipeZone::Top {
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
                if dy <= -OVERVIEW_START_PX && dy.abs() >= dx.abs() {
                    tracked.overview = true;
                    tracked.last = pos;
                    debug!(
                        "touch_edge_swipe: continuous bottom overview began from ({:.0},{:.0})",
                        tracked.start.x, tracked.start.y
                    );
                    return Some(EdgeSwipeEvent::OverviewBegin);
                }

                // Predominantly horizontal travel is a surface drag, not an edge swipe.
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
        if tracked.slot != slot {
            // Put back an unrelated slot's tracking.
            self.tracked = Some(tracked);
            return None;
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
        if self.exclusive.is_some() || self.tracked.is_some() {
            return false;
        }
        debug!(
            "touch_edge_swipe: exclusive hot zone {zone:?} from ({:.0},{:.0}) continuous={continuous}",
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
        });
        true
    }

    /// Add a subsequent contact to an active exclusive session. Returns true when the
    /// event was consumed by exclusive ownership.
    pub fn exclusive_touch_down(&mut self, slot: TouchSlot) -> bool {
        let Some(ex) = self.exclusive.as_mut() else {
            return false;
        };
        if !ex.slots.contains(&slot) {
            ex.slots.push(slot);
        }
        true
    }

    /// Feed motion for a contact during exclusive ownership. Only the owning primary finger
    /// drives the gesture; all other contacts are ignored (but remain swallowed).
    pub fn exclusive_touch_motion(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
    ) -> Option<EdgeSwipeEvent> {
        let ex = self.exclusive.as_mut()?;
        if slot != ex.owner || !ex.primary_active || ex.latched || ex.aborted {
            return None;
        }

        let dx = pos.x - ex.start.x;
        let dy = pos.y - ex.start.y;

        if ex.continuous {
            if !ex.overview {
                if dy <= -OVERVIEW_START_PX && dy.abs() >= dx.abs() {
                    ex.overview = true;
                    ex.last = pos;
                    debug!(
                        "touch_edge_swipe: exclusive continuous bottom overview began from ({:.0},{:.0})",
                        ex.start.x, ex.start.y
                    );
                    return Some(EdgeSwipeEvent::OverviewBegin);
                }

                // Predominantly horizontal travel cancels the gesture, but ownership stays
                // with this touch sequence until all contacts lift.
                if dx.abs() >= OVERVIEW_START_PX && dx.abs() > dy.abs() {
                    debug!("touch_edge_swipe: exclusive bottom swipe turned horizontal, aborting gesture");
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
        // Swallowed; release the grab when the initiating finger lifts.
        if event.slot == self.slot {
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
}
