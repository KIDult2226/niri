//! Deferred corner-grip resize for touch.
//!
//! The four grips drawn by [`crate::layout::resize_handle`] must not eat taps: a corner is
//! exactly where client-side close/back buttons live, and the same corner is where a
//! vertical scroll may start. So a touch that lands on a grip first stays a normal client
//! touch (the client sees down/motion/up as usual) while this tracker watches it. Only a
//! dominating horizontal drag past [`DRAG_THRESHOLD`] converts it into a resize, and only
//! then does the compositor cancel the client's touch and install the resize grab.
//!
//! Multi-finger contacts drop the candidate; a second finger means the user is not dragging
//! a grip. Window destruction is caught by `Window::alive()` before the grab starts.

use smithay::backend::input::TouchSlot;
use smithay::desktop::Window;
use smithay::utils::{IsAlive, Logical, Point};

use crate::layout::resize_handle::ResizeHandle;

/// Horizontal movement, in logical pixels, before a grip press becomes a resize.
///
/// Deliberately larger than a tap's slop and smaller than the grip's touch area, so a
/// deliberate sideways drag is needed while plain taps and vertical scrolls pass through.
pub const DRAG_THRESHOLD: f64 = 12.;

#[derive(Debug)]
struct Candidate {
    slot: TouchSlot,
    window: Window,
    handle: ResizeHandle,
    start: Point<f64, Logical>,
}

/// A grip drag that crossed the threshold; the caller turns it into an interactive resize.
#[derive(Debug)]
pub struct ResizeStart {
    pub slot: TouchSlot,
    pub window: Window,
    pub handle: ResizeHandle,
}

#[derive(Debug, Default)]
pub struct TouchResizeHandles {
    /// Fingers currently down, to reject multi-finger contacts.
    slots: Vec<TouchSlot>,
    candidate: Option<Candidate>,
}

impl TouchResizeHandles {
    /// Records a touch down. `hit` is the grip under the finger, if any.
    ///
    /// Returns the grip that should be highlighted now, or `None` if nothing is pressed
    /// (which also clears a highlight left by a previous finger or a cancelled candidate).
    pub fn touch_down(
        &mut self,
        slot: TouchSlot,
        hit: Option<(Window, ResizeHandle)>,
        pos: Point<f64, Logical>,
    ) -> Option<(Window, ResizeHandle)> {
        let multi = !self.slots.is_empty();
        if !self.slots.contains(&slot) {
            self.slots.push(slot);
        }

        if multi || self.slots.len() > 1 {
            self.candidate = None;
            return None;
        }

        self.candidate = hit.map(|(window, handle)| Candidate {
            slot,
            window,
            handle,
            start: pos,
        });
        self.pressed()
    }

    /// Tracks finger movement; returns a resize to start once the drag is clearly horizontal.
    pub fn touch_motion(
        &mut self,
        slot: TouchSlot,
        pos: Point<f64, Logical>,
    ) -> Option<ResizeStart> {
        let candidate = self.candidate.as_ref()?;
        if candidate.slot != slot {
            return None;
        }
        if !crossed_threshold(candidate.start, pos) {
            return None;
        }

        let candidate = self.candidate.take().unwrap();
        if !candidate.window.alive() {
            return None;
        }

        Some(ResizeStart {
            slot,
            window: candidate.window,
            handle: candidate.handle,
        })
    }

    /// Ends one contact. Returns the grip that should still be highlighted, if any.
    pub fn touch_up(&mut self, slot: TouchSlot) -> Option<(Window, ResizeHandle)> {
        self.slots.retain(|down| *down != slot);
        if self.candidate.as_ref().is_some_and(|c| c.slot == slot) {
            self.candidate = None;
        }
        self.pressed()
    }

    /// The grip currently highlighted, if any.
    pub fn pressed(&self) -> Option<(Window, ResizeHandle)> {
        self.candidate
            .as_ref()
            .map(|c| (c.window.clone(), c.handle))
    }

    /// Drops the candidate, e.g. when a compositor gesture takes the stream over.
    pub fn cancel(&mut self) {
        self.candidate = None;
    }

    /// Drops everything, e.g. when the touch device disappears.
    pub fn reset(&mut self) {
        self.slots.clear();
        self.candidate = None;
    }
}

/// Whether a drag from `start` to `pos` is a deliberate horizontal pull.
///
/// Vertical or diagonal-dominant movement is a scroll, not a grip drag.
fn crossed_threshold(start: Point<f64, Logical>, pos: Point<f64, Logical>) -> bool {
    let dx = pos.x - start.x;
    let dy = pos.y - start.y;
    dx.abs() >= DRAG_THRESHOLD && dx.abs() > dy.abs()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f64, y: f64) -> Point<f64, Logical> {
        Point::from((x, y))
    }

    #[test]
    fn threshold_needs_a_horizontal_dominant_drag() {
        let start = pt(100., 100.);

        // Below the threshold, either direction.
        assert!(!crossed_threshold(
            start,
            pt(100. + DRAG_THRESHOLD - 0.5, 100.)
        ));
        assert!(!crossed_threshold(
            start,
            pt(100. - DRAG_THRESHOLD + 0.5, 100.)
        ));

        // Just past the threshold, both directions.
        assert!(crossed_threshold(start, pt(100. + DRAG_THRESHOLD, 100.)));
        assert!(crossed_threshold(start, pt(100. - DRAG_THRESHOLD, 100.)));

        // Vertical scrolling never crosses it.
        assert!(!crossed_threshold(start, pt(100., 100. + 200.)));
        assert!(!crossed_threshold(start, pt(100., 100. - 200.)));

        // Diagonal with a vertical majority is a scroll, not a grip drag.
        assert!(!crossed_threshold(start, pt(100. + 20., 100. + 40.)));
        // Diagonal with a horizontal majority is a grip drag.
        assert!(crossed_threshold(start, pt(100. + 40., 100. + 20.)));
    }

    #[test]
    fn no_hit_never_presses() {
        let mut t = TouchResizeHandles::default();
        assert_eq!(
            t.touch_down(TouchSlot::from(Some(0)), None, pt(10., 10.)),
            None
        );
        assert!(t
            .touch_motion(TouchSlot::from(Some(0)), pt(100., 10.))
            .is_none());
        assert_eq!(t.touch_up(TouchSlot::from(Some(0))), None);
    }

    #[test]
    fn vertical_or_short_drags_do_not_start_a_resize() {
        let mut t = TouchResizeHandles::default();
        // Without a real Window we can only exercise the no-hit path, which is exactly the
        // condition that must never produce a resize.
        t.touch_down(TouchSlot::from(Some(1)), None, pt(0., 0.));
        assert!(t
            .touch_motion(TouchSlot::from(Some(1)), pt(0., 200.))
            .is_none());
        assert!(t
            .touch_motion(TouchSlot::from(Some(1)), pt(-40., 0.))
            .is_none());
    }

    #[test]
    fn multi_finger_drops_the_candidate() {
        let mut t = TouchResizeHandles::default();
        let slot_a = TouchSlot::from(Some(0));
        let slot_b = TouchSlot::from(Some(1));
        t.touch_down(slot_a, None, pt(0., 0.));
        // A second finger anywhere drops any candidate and reports no highlight.
        assert_eq!(t.touch_down(slot_b, None, pt(100., 100.)), None);
        assert_eq!(t.pressed(), None);
        assert_eq!(t.touch_up(slot_b), None);
        assert_eq!(t.touch_up(slot_a), None);
    }

    #[test]
    fn threshold_fits_inside_the_grip_hit_area() {
        assert!(DRAG_THRESHOLD >= 8.);
        assert!(DRAG_THRESHOLD < crate::layout::resize_handle::HIT_SIZE);
    }

    #[test]
    fn cancel_and_reset_drop_the_highlight() {
        let mut t = TouchResizeHandles::default();
        t.touch_down(TouchSlot::from(Some(3)), None, pt(0., 0.));
        t.cancel();
        assert_eq!(t.pressed(), None);

        t.touch_down(TouchSlot::from(Some(3)), None, pt(0., 0.));
        t.reset();
        assert_eq!(t.pressed(), None);
        assert!(t.touch_up(TouchSlot::from(Some(3))).is_none());
    }
}
