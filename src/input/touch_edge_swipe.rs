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

/// What a tracked edge stroke wants to do next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EdgeSwipeEvent {
    /// A discrete zone action fired; the caller runs it and swallows the rest.
    Trigger(SwipeZone),
    /// The bottom edge began a continuous Overview gesture.
    OverviewBegin,
    /// The finger moved `delta_y` logical pixels (positive is upward) since the last event.
    OverviewUpdate { delta_y: f64 },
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
    /// progress.
    tracked: Option<Tracked>,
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
        if self.tracked.is_some() {
            // A second finger landed; this is not a clean single-finger gesture.
            self.tracked = None;
            return None;
        }

        let zone = SwipeZone::classify(pos, output_geom)?;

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
        debug!(
            "touch_edge_swipe: tracking zone {zone:?} from ({:.0},{:.0}) continuous={continuous}",
            pos.x, pos.y
        );
        self.tracked = Some(Tracked {
            slot,
            start: pos,
            zone,
            latched: false,
            continuous,
            overview: false,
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

    /// Feed a finger lift; returns `true` when a continuous Overview gesture must end.
    pub fn touch_up(&mut self, slot: TouchSlot) -> bool {
        let Some(tracked) = self.tracked.take() else {
            return false;
        };
        if tracked.slot != slot {
            // Put back an unrelated slot's tracking.
            self.tracked = Some(tracked);
            return false;
        }
        tracked.slot == slot && tracked.overview
    }

    /// Whether a continuous Overview gesture is currently driving the Overview.
    pub fn active_continuous(&self) -> bool {
        self.tracked.as_ref().is_some_and(|t| t.overview)
    }

    /// Drop any in-progress tracking. Returns `true` when an active continuous Overview
    /// gesture was dropped and the caller must end it.
    pub fn reset(&mut self) -> bool {
        let overview = self.tracked.take().is_some_and(|t| t.overview);
        overview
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
        assert_eq!(
            tracker.touch_motion(slot(0), pt(500.0, 60.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::Top))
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
        assert_eq!(tracker.touch_motion(slot(0), pt(30.0, 640.0)), None);
        assert_eq!(
            tracker.touch_motion(slot(0), pt(60.0, 640.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::Left))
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
        assert_eq!(tracker.touch_motion(slot(0), pt(955.0, 640.0)), None);
        assert_eq!(
            tracker.touch_motion(slot(0), pt(950.0, 640.0)),
            Some(EdgeSwipeEvent::Trigger(SwipeZone::Right))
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
            Some(EdgeSwipeEvent::Trigger(SwipeZone::Left))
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
            Some(EdgeSwipeEvent::Trigger(SwipeZone::Top))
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
}
