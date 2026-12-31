use std::time::Duration;

use niri_config::Action;
use smithay::backend::input::TouchSlot;
use smithay::desktop::Window;
use smithay::input::touch::{
    DownEvent, GrabStartData as TouchGrabStartData, MotionEvent, OrientationEvent, ShapeEvent,
    TouchGrab, TouchInnerHandle, UpEvent,
};
use smithay::input::SeatHandler;
use smithay::output::Output;
use smithay::utils::{IsAlive, Logical, Point};

use crate::input::touch_swipe_tracker::{GestureEvent, SwipeDirection, TouchSwipeGestureTracker};
use crate::layout::TouchGesturePreviewKind;
use crate::niri::State;
use crate::utils::ResizeEdge;

/// Gesture state for a 3-finger touchscreen swipe outside the overview.
///
/// Feeds deltas into the same `Layout::workspace_switch_gesture_*` and `view_offset_gesture_*`
/// pipeline that the touchpad path uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GestureState {
    /// The tracker is still collecting fingers / hasn't exceeded the movement threshold.
    Recognizing,
    /// Horizontal swipe — drives `view_offset_gesture_*`.
    ViewOffset,
    /// Three-finger vertical swipes use the normalized 300px touchpad distance.
    /// One-finger direct manipulation in Overview still tracks the screen 1:1.
    WorkspaceSwitch,
    /// Horizontal swipe in column-resize mode — drives
    /// `Layout::interactive_resize_*` on the focused window.
    ColumnResize,
    /// Discrete gesture (bound quick flick): swallow events and run the pending
    /// action when the gesture completes.
    Discrete,
    /// Four-finger vertical drag: close / un/fullscreen with live progress.
    FixedWindowVertical,
    /// Four/five-finger pinch: close / un/fullscreen with live progress.
    FixedWindowPinch,
    /// Three-finger pinch inward/outward: continuous Overview open/close.
    OverviewPinch,
}

#[derive(Debug)]
struct WindowGestureState {
    window: Window,
    window_id: Option<u64>,
    kind: TouchGesturePreviewKind,
    progress: f64,
    pivot_frac: Point<f64, Logical>,
    start_centroid: Point<f64, Logical>,
}

/// How far the tracked gesture must travel before it commits the previewed action.
const WINDOW_GESTURE_COMMIT_PROGRESS: f64 = 0.35;
/// Pixels of four-finger vertical travel that map to progress 1.
const WINDOW_GESTURE_DISTANCE_PX: f64 = 140.0;
/// Scale change mapped to progress 1 for fullscreen pinch/spread.
const WINDOW_GESTURE_PINCH_TRAVEL: f64 = 0.35;
/// Scale change mapped to progress 1 for iPadOS-style pinch-to-close so window
/// scaling tracks finger contraction ~1:1 from 1.0 down to 0.35.
const WINDOW_GESTURE_PINCH_CLOSE_TRAVEL: f64 = 0.65;
/// Sensitivity mapping 3-finger pinch/spread scale deltas into Overview movement.
pub(super) const OVERVIEW_PINCH_SCALE_TO_PX: f64 = 900.0;

pub(crate) fn pinch_progress(kind: TouchGesturePreviewKind, scale: f64) -> f64 {
    match kind {
        TouchGesturePreviewKind::PinchClose => {
            ((1. - scale).max(0.) / WINDOW_GESTURE_PINCH_CLOSE_TRAVEL).clamp(0., 1.)
        }
        TouchGesturePreviewKind::Close | TouchGesturePreviewKind::ExitFullscreen => {
            ((1. - scale).max(0.) / WINDOW_GESTURE_PINCH_TRAVEL).clamp(0., 1.)
        }
        TouchGesturePreviewKind::EnterFullscreen => {
            ((scale - 1.).max(0.) / WINDOW_GESTURE_PINCH_TRAVEL).clamp(0., 1.)
        }
    }
}

pub struct TouchSwipeGrab {
    start_data: TouchGrabStartData<State>,
    output: Output,
    tracker: TouchSwipeGestureTracker,
    gesture: GestureState,
    /// Whether horizontal swipes should resize the focused window's width
    /// (`touchscreen-swipe horizontal-swipe "resize-column"`).
    resize_mode: bool,
    /// Window being resized in `GestureState::ColumnResize`.
    resize_window: Option<Window>,
    /// Cumulative horizontal delta of the resize gesture, from its start.
    resize_dx: f64,
    /// Action to run when a discrete gesture completes.
    pending_action: Option<Action>,
    /// Active fixed four-finger/pinch preview.
    window_gesture: Option<WindowGestureState>,
    /// True while `OverviewPinch` owns an active `overview_gesture_begin()`.
    overview_pinch_active: bool,
    /// Touch motion events received since the last TouchFrame. They are applied to
    /// the gesture tracker together in `frame()` so that several moving fingers
    /// produce one gesture update and one redraw per frame.
    pending_motions: Vec<(TouchSlot, Point<f64, Logical>, Duration)>,
}

impl TouchSwipeGrab {
    pub fn new(
        start_data: TouchGrabStartData<State>,
        output: Output,
        tracker: TouchSwipeGestureTracker,
        resize_mode: bool,
    ) -> Self {
        let gesture = if tracker.is_active() {
            match tracker.direction() {
                SwipeDirection::Horizontal => GestureState::ViewOffset,
                SwipeDirection::Vertical => GestureState::WorkspaceSwitch,
            }
        } else {
            GestureState::Recognizing
        };

        Self {
            start_data,
            output,
            tracker,
            gesture,
            resize_mode,
            resize_window: None,
            resize_dx: 0.,
            pending_action: None,
            window_gesture: None,
            overview_pinch_active: false,
            pending_motions: Vec::new(),
        }
    }

    /// A horizontal swipe in column-resize mode: the caller has already begun
    /// the interactive resize and applied `initial_delta_x`; the grab feeds
    /// the remaining (incremental) deltas into `Layout::interactive_resize_*`
    /// and ends the resize when the gesture completes.
    pub fn new_column_resize(
        start_data: TouchGrabStartData<State>,
        output: Output,
        tracker: TouchSwipeGestureTracker,
        window: Window,
        initial_delta_x: f64,
    ) -> Self {
        Self {
            start_data,
            output,
            tracker,
            gesture: GestureState::ColumnResize,
            resize_mode: true,
            resize_window: Some(window),
            resize_dx: initial_delta_x,
            pending_action: None,
            window_gesture: None,
            overview_pinch_active: false,
            pending_motions: Vec::new(),
        }
    }

    /// A discrete swipe gesture: no animated layout gesture, just swallow the touch
    /// events and run `action` when the gesture ends.
    pub fn new_discrete(
        start_data: TouchGrabStartData<State>,
        output: Output,
        tracker: TouchSwipeGestureTracker,
        action: Action,
    ) -> Self {
        Self {
            start_data,
            output,
            tracker,
            gesture: GestureState::Discrete,
            resize_mode: false,
            resize_window: None,
            resize_dx: 0.,
            pending_action: Some(action),
            window_gesture: None,
            overview_pinch_active: false,
            pending_motions: Vec::new(),
        }
    }

    /// A four-finger vertical drag previewing close / exit-fullscreen / enter-fullscreen.
    pub fn new_window_gesture(
        start_data: TouchGrabStartData<State>,
        output: Output,
        tracker: TouchSwipeGestureTracker,
        window: Window,
        window_id: Option<u64>,
        kind: TouchGesturePreviewKind,
        progress: f64,
    ) -> Self {
        Self {
            start_data,
            output,
            tracker,
            gesture: GestureState::FixedWindowVertical,
            resize_mode: false,
            resize_window: None,
            resize_dx: 0.,
            pending_action: None,
            window_gesture: Some(WindowGestureState {
                window,
                window_id,
                kind,
                progress: progress.clamp(0., 1.),
                pivot_frac: Point::from((0.5, 0.5)),
                start_centroid: Point::from((0., 0.)),
            }),
            overview_pinch_active: false,
            pending_motions: Vec::new(),
        }
    }

    /// A four/five-finger pinch previewing close / exit-fullscreen / enter-fullscreen.
    #[allow(clippy::too_many_arguments)]
    pub fn new_pinch_gesture(
        start_data: TouchGrabStartData<State>,
        output: Output,
        tracker: TouchSwipeGestureTracker,
        window: Window,
        window_id: Option<u64>,
        kind: TouchGesturePreviewKind,
        progress: f64,
        pivot_frac: Point<f64, Logical>,
        start_centroid: Point<f64, Logical>,
    ) -> Self {
        Self {
            start_data,
            output,
            tracker,
            gesture: GestureState::FixedWindowPinch,
            resize_mode: false,
            resize_window: None,
            resize_dx: 0.,
            pending_action: None,
            window_gesture: Some(WindowGestureState {
                window,
                window_id,
                kind,
                progress: progress.clamp(0., 1.),
                pivot_frac,
                start_centroid,
            }),
            overview_pinch_active: false,
            pending_motions: Vec::new(),
        }
    }

    /// A three-finger pinch/spread continuously driving Overview open/close.
    pub fn new_overview_pinch(
        start_data: TouchGrabStartData<State>,
        output: Output,
        tracker: TouchSwipeGestureTracker,
    ) -> Self {
        Self {
            start_data,
            output,
            tracker,
            gesture: GestureState::OverviewPinch,
            resize_mode: false,
            resize_window: None,
            resize_dx: 0.,
            pending_action: None,
            window_gesture: None,
            overview_pinch_active: true,
            pending_motions: Vec::new(),
        }
    }

    fn update_window_preview(&mut self, data: &mut State) -> bool {
        let Some(ws) = &mut self.window_gesture else {
            return false;
        };
        if ws.kind == TouchGesturePreviewKind::PinchClose {
            let centroid = self.tracker.centroid();
            let drag_delta = Point::from((
                centroid.x - ws.start_centroid.x,
                centroid.y - ws.start_centroid.y,
            ));
            data.niri
                .layout
                .set_touch_gesture_pinch_anchor(&ws.window, ws.pivot_frac, drag_delta);
        }
        data.niri
            .layout
            .set_touch_gesture_preview(&ws.window, ws.kind, ws.progress)
    }

    fn finish_overview_pinch(&mut self, data: &mut State) {
        if !self.overview_pinch_active {
            return;
        }
        self.overview_pinch_active = false;
        data.niri.layout.overview_gesture_end();
    }

    fn finish_window_preview(&mut self, data: &mut State, commit: bool) {
        let Some(ws) = self.window_gesture.take() else {
            return;
        };
        if commit && ws.progress >= WINDOW_GESTURE_COMMIT_PROGRESS {
            let action = match ws.kind {
                TouchGesturePreviewKind::Close | TouchGesturePreviewKind::PinchClose => {
                    // Hold the preview progress until unmap so ClosingWindow picks up
                    // smoothly from the same frame with zero snap-back flash.
                    data.niri.layout.hold_touch_gesture_close_commit(&ws.window);
                    if let Some(id) = ws.window_id {
                        Action::CloseWindowById(id)
                    } else {
                        Action::CloseWindow
                    }
                }
                TouchGesturePreviewKind::ExitFullscreen => {
                    data.niri.layout.clear_touch_gesture_preview(&ws.window);
                    Action::UnsetWindowFullscreen
                }
                TouchGesturePreviewKind::EnterFullscreen => {
                    data.niri.layout.clear_touch_gesture_preview(&ws.window);
                    Action::SetWindowFullscreen
                }
            };
            // Deferred until the touch lock is released (same as discrete swipes).
            data.niri.pending_touch_action = Some(action);
        } else {
            data.niri.layout.cancel_touch_gesture_preview(&ws.window);
        }
    }

    fn flush_pending_motions(
        &mut self,
        data: &mut State,
        handle: &mut TouchInnerHandle<'_, State>,
    ) -> bool {
        if self.pending_motions.is_empty() {
            return false;
        }
        let ev = self.tracker.touch_motions(&self.pending_motions);
        self.pending_motions.clear();
        if self.handle_gesture_event(ev, data) {
            handle.unset_grab(self, data);
            return true;
        }
        false
    }

    fn handle_gesture_event(&mut self, event: Option<GestureEvent>, data: &mut State) -> bool {
        let Some(event) = event else {
            return false;
        };

        match event {
            // A HoldSwipe here means the hold had no action bound, so it fell
            // through to the animated gesture path — same handling as Begin.
            GestureEvent::Begin {
                direction,
                delta_x,
                delta_y,
                timestamp,
                ..
            }
            | GestureEvent::HoldSwipe {
                direction,
                delta_x,
                delta_y,
                timestamp,
                ..
            } => {
                match direction {
                    SwipeDirection::Horizontal => {
                        let mut began_resize = false;
                        if self.resize_mode {
                            began_resize = self.begin_column_resize(data, delta_x);
                        }

                        if !began_resize {
                            data.niri
                                .layout
                                .view_offset_gesture_begin(&self.output, None, false);
                            data.niri
                                .layout
                                .view_offset_gesture_enable_edge_rubber_band();
                            self.gesture = GestureState::ViewOffset;
                            data.niri
                                .layout
                                .view_offset_gesture_update(-delta_x, timestamp, false);
                        }
                    }
                    SwipeDirection::Vertical => {
                        data.niri
                            .layout
                            .workspace_switch_gesture_begin(&self.output, true);
                        self.gesture = GestureState::WorkspaceSwitch;
                        data.niri
                            .layout
                            .workspace_switch_gesture_update(-delta_y, timestamp, true);
                    }
                }
                data.niri.queue_redraw_all();
            }
            GestureEvent::Update {
                delta_x,
                delta_y,
                timestamp,
            } => {
                let ongoing = match self.gesture {
                    GestureState::Recognizing | GestureState::Discrete => return false,
                    GestureState::ViewOffset => data
                        .niri
                        .layout
                        .view_offset_gesture_update(-delta_x, timestamp, false)
                        .is_some(),
                    GestureState::WorkspaceSwitch => data
                        .niri
                        .layout
                        .workspace_switch_gesture_update(-delta_y, timestamp, true)
                        .is_some(),
                    GestureState::ColumnResize => {
                        let Some(window) = self.resize_window.as_ref().filter(|w| w.alive()) else {
                            // The window went away; stop the gesture.
                            return true;
                        };
                        self.resize_dx += delta_x;
                        data.niri
                            .layout
                            .interactive_resize_update(window, Point::from((self.resize_dx, 0.)))
                    }
                    GestureState::FixedWindowVertical => {
                        let Some(ws) = self.window_gesture.as_mut() else {
                            return true;
                        };
                        // Downward drags grow Close/ExitFullscreen progress; upward
                        // drags grow EnterFullscreen progress with the same 1:1
                        // finger distance mapping (and reverse to cancel).
                        let vertical_delta = if ws.kind == TouchGesturePreviewKind::EnterFullscreen
                        {
                            -delta_y
                        } else {
                            delta_y
                        };
                        ws.progress = (ws.progress + vertical_delta / WINDOW_GESTURE_DISTANCE_PX)
                            .clamp(0., 1.);
                        self.update_window_preview(data)
                    }
                    GestureState::FixedWindowPinch | GestureState::OverviewPinch => return false,
                };

                if ongoing {
                    data.niri.queue_redraw_all();
                } else {
                    // Gesture pipeline says stop.
                    return true;
                }
            }
            GestureEvent::End { .. } => {
                match self.gesture {
                    GestureState::Recognizing => {}
                    GestureState::Discrete => {
                        // Do NOT run the action here: we are inside a grab
                        // callback, with the seat's touch mutex held, and
                        // do_action() -> touch.cancel() would deadlock on it.
                        // Defer to on_touch_up, which runs after the lock is
                        // released.
                        data.niri.pending_touch_action = self.pending_action.take();
                    }
                    GestureState::ViewOffset => {
                        data.niri.layout.view_offset_gesture_end(Some(false));
                    }
                    GestureState::WorkspaceSwitch => {
                        data.niri.layout.workspace_switch_gesture_end(Some(true));
                    }
                    GestureState::ColumnResize => {
                        if let Some(window) = self.resize_window.as_ref().filter(|w| w.alive()) {
                            data.niri.layout.interactive_resize_end(window);
                        }
                    }
                    GestureState::FixedWindowVertical => {
                        self.finish_window_preview(data, true);
                    }
                    GestureState::FixedWindowPinch => {
                        self.finish_window_preview(data, true);
                    }
                    GestureState::OverviewPinch => {
                        self.finish_overview_pinch(data);
                    }
                }
                data.niri.queue_redraw_all();
                return true;
            }
            GestureEvent::PinchBegin { scale, .. } => {
                if self.gesture == GestureState::OverviewPinch {
                    return false;
                }
                if let Some(ws) = self.window_gesture.as_mut() {
                    ws.progress = pinch_progress(ws.kind, scale);
                    self.update_window_preview(data);
                    data.niri.queue_redraw_all();
                }
                return false;
            }
            GestureEvent::PinchUpdate {
                scale,
                delta_scale,
                timestamp,
            } => {
                if self.gesture == GestureState::OverviewPinch {
                    // Integrate absolute scale differences so reversing a pinch
                    // returns exactly to the starting point, regardless of frame rate.
                    let previous = if delta_scale > 0. {
                        scale / delta_scale
                    } else {
                        scale
                    };
                    let delta_y = (previous - scale) * OVERVIEW_PINCH_SCALE_TO_PX;
                    if data
                        .niri
                        .layout
                        .overview_gesture_update(delta_y, timestamp)
                        .is_some()
                    {
                        data.niri.queue_redraw_all();
                    }
                    return false;
                }
                if let Some(ws) = self.window_gesture.as_mut() {
                    ws.progress = pinch_progress(ws.kind, scale);
                    self.update_window_preview(data);
                    data.niri.queue_redraw_all();
                }
                return false;
            }
            GestureEvent::PinchEnd { .. } => {
                if self.gesture == GestureState::OverviewPinch {
                    self.finish_overview_pinch(data);
                } else {
                    self.finish_window_preview(data, true);
                }
                data.niri.queue_redraw_all();
                return true;
            }
            GestureEvent::Tap { .. } => {
                // Taps cannot occur once a gesture grab is installed; nothing to do.
            }
            GestureEvent::Cancel => {
                match self.gesture {
                    GestureState::Recognizing | GestureState::Discrete => {}
                    GestureState::ViewOffset => {
                        data.niri.layout.view_offset_gesture_end(None);
                    }
                    GestureState::WorkspaceSwitch => {
                        data.niri.layout.workspace_switch_gesture_end(None);
                    }
                    GestureState::ColumnResize => {
                        if let Some(window) = self.resize_window.as_ref().filter(|w| w.alive()) {
                            data.niri.layout.interactive_resize_end(window);
                        }
                    }
                    GestureState::FixedWindowVertical | GestureState::FixedWindowPinch => {
                        self.finish_window_preview(data, false);
                    }
                    GestureState::OverviewPinch => {
                        self.finish_overview_pinch(data);
                    }
                }
                data.niri.queue_redraw_all();
                return true;
            }
        }

        false
    }

    /// Begin a live column resize on the focused window, applying the gesture's
    /// cumulative `delta_x` so far. Returns false when there is nothing to
    /// resize (no focused window, or the layout refused); the caller then
    /// falls back to the animated view-offset gesture.
    fn begin_column_resize(&mut self, data: &mut State, delta_x: f64) -> bool {
        let Some(window) = data.niri.layout.focus().map(|m| m.window.clone()) else {
            return false;
        };

        if !data
            .niri
            .layout
            .interactive_resize_begin(window.clone(), ResizeEdge::RIGHT)
        {
            return false;
        }

        self.gesture = GestureState::ColumnResize;
        self.resize_window = Some(window.clone());
        self.resize_dx = delta_x;
        data.niri
            .layout
            .interactive_resize_update(&window, Point::from((delta_x, 0.)));

        true
    }

    fn on_ungrab(&mut self, data: &mut State) {
        match self.gesture {
            GestureState::Recognizing | GestureState::Discrete => {}
            GestureState::ViewOffset => {
                data.niri.layout.view_offset_gesture_end(Some(false));
            }
            GestureState::WorkspaceSwitch => {
                data.niri.layout.workspace_switch_gesture_end(Some(true));
            }
            GestureState::ColumnResize => {
                if let Some(window) = self.resize_window.as_ref().filter(|w| w.alive()) {
                    data.niri.layout.interactive_resize_end(window);
                }
            }
            GestureState::FixedWindowVertical | GestureState::FixedWindowPinch => {
                self.finish_window_preview(data, false);
            }
            GestureState::OverviewPinch => {
                self.finish_overview_pinch(data);
            }
        }
        data.niri.queue_redraw_all();
    }
}

impl TouchGrab<State> for TouchSwipeGrab {
    fn down(
        &mut self,
        data: &mut State,
        handle: &mut TouchInnerHandle<'_, State>,
        _focus: Option<(<State as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        event: &DownEvent,
    ) {
        // Swallowed — passing a null focus through does NOT stop delivery:
        // smithay routes touch motion to the focus recorded at down time, so
        // the gesture would keep driving the surface under the fingers.
        let timestamp = Duration::from_micros(event.time.micros());
        if self.flush_pending_motions(data, handle) {
            return;
        }
        let ev = self
            .tracker
            .touch_down(event.slot, event.location, timestamp);
        if self.handle_gesture_event(ev, data) {
            handle.unset_grab(self, data);
        }
    }

    fn up(&mut self, data: &mut State, handle: &mut TouchInnerHandle<'_, State>, event: &UpEvent) {
        // Swallowed (see down).
        let timestamp = Duration::from_micros(event.time.micros());
        if self.flush_pending_motions(data, handle) {
            return;
        }
        let ev = self.tracker.touch_up(event.slot, timestamp);
        if self.handle_gesture_event(ev, data) {
            handle.unset_grab(self, data);
        }
    }

    fn motion(
        &mut self,
        _data: &mut State,
        _handle: &mut TouchInnerHandle<'_, State>,
        _focus: Option<(<State as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // Swallowed (see down). Queue the sample; `frame()` applies all pending
        // finger motions together so multi-finger updates coalesce into one redraw.
        let timestamp = Duration::from_micros(event.time.micros());
        self.pending_motions
            .push((event.slot, event.location, timestamp));
    }

    fn frame(&mut self, data: &mut State, handle: &mut TouchInnerHandle<'_, State>) {
        self.flush_pending_motions(data, handle);
        handle.frame(data);
    }

    fn cancel(&mut self, data: &mut State, handle: &mut TouchInnerHandle<'_, State>) {
        handle.cancel(data);
        handle.unset_grab(self, data);
    }

    fn shape(
        &mut self,
        data: &mut State,
        handle: &mut TouchInnerHandle<'_, State>,
        event: &ShapeEvent,
    ) {
        handle.shape(data, event);
    }

    fn orientation(
        &mut self,
        data: &mut State,
        handle: &mut TouchInnerHandle<'_, State>,
        event: &OrientationEvent,
    ) {
        handle.orientation(data, event);
    }

    fn start_data(&self) -> &TouchGrabStartData<State> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut State) {
        self.on_ungrab(data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinch_close_progress_is_immediate_without_accidental_commit() {
        let initial = pinch_progress(TouchGesturePreviewKind::PinchClose, 0.92);
        assert!(
            initial > 0.0,
            "expected immediate visual feedback, got {initial}"
        );
        assert!(
            initial < WINDOW_GESTURE_COMMIT_PROGRESS,
            "recognition scale should not auto-commit: {initial} >= {WINDOW_GESTURE_COMMIT_PROGRESS}"
        );

        let mid = pinch_progress(TouchGesturePreviewKind::PinchClose, 0.72);
        assert!(
            mid >= WINDOW_GESTURE_COMMIT_PROGRESS && mid < 1.0,
            "mid pinch should commit while still tracking further contraction, got {mid}"
        );

        let full = pinch_progress(TouchGesturePreviewKind::PinchClose, 0.35);
        assert_eq!(full, 1.0);
    }
}
