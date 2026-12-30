use std::cell::Cell;
use std::time::Duration;

use smithay::backend::input::{InputTime, TouchSlot};
use smithay::desktop::Window;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::input::tablet::tool::{TabletToolGrab, TabletToolInnerHandle};
use smithay::input::tablet::TabletSeatHandler;
use smithay::input::touch::{
    DownEvent, GrabStartData as TouchGrabStartData, MotionEvent, OrientationEvent, ShapeEvent,
    TouchGrab, TouchInnerHandle, UpEvent,
};
use smithay::input::{tablet, SeatHandler};
use smithay::output::Output;
use smithay::utils::{IsAlive, Logical, Point, SERIAL_COUNTER};
use niri_config::Action;

use crate::input::AnyStartData;
use crate::layout::workspace::{Workspace, WorkspaceId};
use crate::layout::TouchGesturePreviewKind;
use crate::niri::State;
use crate::window::Mapped;

// When the touch is stationary for this much time, it becomes an interactive move.
const INTERACTIVE_MOVE_THRESHOLD: Duration = Duration::from_millis(500);
/// Upward travel (logical px) for a two-finger swipe up on an Overview window card.
const TWO_FINGER_CLOSE_START_PX: f64 = 16.0;
const TWO_FINGER_CLOSE_DISTANCE_PX: f64 = 140.0;
const TWO_FINGER_CLOSE_COMMIT_PROGRESS: f64 = 0.35;

pub struct TouchOverviewGrab {
    start_data: AnyStartData<State>,
    start_timestamp: Duration,
    last_location: Point<f64, Logical>,
    output: Output,
    start_pos_within_output: Point<f64, Logical>,
    workspace_id: Option<WorkspaceId>,
    workspace_matched_narrow: bool,
    window: Option<Window>,
    gesture: GestureState,
    /// When set, lifting or replacing this grab in `Recognizing` will never trigger
    /// tap-to-activate / exit Overview (used when handing off to a multi-finger grab).
    suppress_tap_on_ungrab: Cell<bool>,
    /// Secondary slot state for Overview two-finger swipe-up card close.
    second_slot: Option<TouchSlot>,
    second_start: Point<f64, Logical>,
    second_pos: Point<f64, Logical>,
    extra_slots: usize,
    two_finger_close: Option<(Window, u64, f64)>,

    // Accumulated and applied in frame().
    new_location: Point<f64, Logical>,
    event_timestamp: Option<Duration>,
}

#[derive(Debug, Clone, Copy)]
enum GestureState {
    Recognizing,
    ViewOffset,
    WorkspaceSwitch,
    InteractiveMove,
    TwoFingerClose,
}

impl TouchOverviewGrab {
    pub fn new(
        start_data: AnyStartData<State>,
        start_timestamp: Duration,
        output: Output,
        start_pos_within_output: Point<f64, Logical>,
        workspace_id: Option<WorkspaceId>,
        workspace_matched_narrow: bool,
        window: Option<Window>,
    ) -> Self {
        let location = start_data.location();

        Self {
            last_location: location,
            start_timestamp,
            start_data,
            output,
            start_pos_within_output,
            workspace_id,
            workspace_matched_narrow,
            window,
            gesture: GestureState::Recognizing,
            suppress_tap_on_ungrab: Cell::new(false),
            second_slot: None,
            second_start: Point::from((0., 0.)),
            second_pos: Point::from((0., 0.)),
            extra_slots: 0,
            two_finger_close: None,
            new_location: location,
            event_timestamp: None,
        }
    }

    pub fn window(&self) -> Option<&Window> {
        self.window.as_ref()
    }

    /// Prevent `on_ungrab` in `Recognizing` from activating a window or exiting Overview.
    pub fn suppress_tap(&self) {
        self.suppress_tap_on_ungrab.set(true);
    }

    fn two_finger_centroid_delta(&self) -> (Point<f64, Logical>, f64, f64) {
        let start1 = self.start_data.location();
        let start2 = self.second_start;
        let start_c = Point::from(((start1.x + start2.x) / 2., (start1.y + start2.y) / 2.));
        let cur_c: Point<f64, Logical> = Point::from((
            (self.new_location.x + self.second_pos.x) / 2.,
            (self.new_location.y + self.second_pos.y) / 2.,
        ));
        (start_c, cur_c.x - start_c.x, cur_c.y - start_c.y)
    }

    fn finish_two_finger_close(&mut self, state: &mut State, commit: bool) {
        let Some((window, mapped_id, progress)) = self.two_finger_close.take() else {
            return;
        };
        if commit && progress >= TWO_FINGER_CLOSE_COMMIT_PROGRESS {
            state.niri.layout.hold_touch_gesture_close_commit(&window);
            state.niri.pending_touch_action = Some(Action::CloseWindowById(mapped_id));
        } else {
            state.niri.layout.cancel_touch_gesture_preview(&window);
        }
        state.niri.queue_redraw_all();
    }

    fn on_frame(&mut self, data: &mut State) -> bool {
        let Some(timestamp) = self.event_timestamp.take() else {
            return true;
        };

        // Two-finger swipe up on a window card inside Overview closes that card
        // without exiting Overview.
        if matches!(self.gesture, GestureState::Recognizing)
            && self.extra_slots == 1
            && self.second_slot.is_some()
        {
            let (start_c, dx, dy) = self.two_finger_centroid_delta();
            if -dy >= TWO_FINGER_CLOSE_START_PX && (-dy) > dx.abs() {
                let target = self
                    .window
                    .as_ref()
                    .and_then(|win| {
                        data.niri
                            .layout
                            .workspaces()
                            .flat_map(|(_, _, ws)| ws.tiles())
                            .find(|tile| &tile.window().window == win)
                            .map(|tile| (win.clone(), tile.window().id().get()))
                    })
                    .or_else(|| {
                        data.niri
                            .window_under(start_c)
                            .map(|m| (m.window.clone(), m.id().get()))
                    });
                if let Some((window, mapped_id)) = target {
                    let progress = (-dy / TWO_FINGER_CLOSE_DISTANCE_PX).clamp(0., 1.);
                    self.gesture = GestureState::TwoFingerClose;
                    self.suppress_tap_on_ungrab.set(true);
                    self.two_finger_close = Some((window.clone(), mapped_id, progress));
                    data.niri.layout.set_touch_gesture_preview(
                        &window,
                        TouchGesturePreviewKind::Close,
                        progress,
                    );
                    data.niri.queue_redraw_all();
                }
            }
            return true;
        }

        if matches!(self.gesture, GestureState::TwoFingerClose) {
            let (_, _, dy) = self.two_finger_centroid_delta();
            let progress = (-dy / TWO_FINGER_CLOSE_DISTANCE_PX).clamp(0., 1.);
            if let Some((window, _, stored)) = self.two_finger_close.as_mut() {
                *stored = progress;
                let window = window.clone();
                data.niri.layout.set_touch_gesture_preview(
                    &window,
                    TouchGesturePreviewKind::Close,
                    progress,
                );
                data.niri.queue_redraw_all();
            }
            return true;
        }

        // Wait while 2+ fingers are down so multi-finger gestures are not hijacked
        // by single-finger Overview pan/move.
        if matches!(self.gesture, GestureState::Recognizing) && self.extra_slots > 0 {
            return true;
        }

        let layout = &mut data.niri.layout;

        // Check if we should become interactive move.
        if matches!(self.gesture, GestureState::Recognizing) {
            if let Some(window) = self.window.as_ref().filter(|win| win.alive()) {
                let passed = timestamp.saturating_sub(self.start_timestamp);
                if INTERACTIVE_MOVE_THRESHOLD <= passed
                    && layout.interactive_move_begin(
                        window.clone(),
                        &self.output,
                        self.start_pos_within_output,
                    )
                {
                    self.gesture = GestureState::InteractiveMove;

                    if !self.start_data.is_touch() {
                        data.niri
                            .cursor_manager
                            .set_cursor_image(CursorImageStatus::Named(CursorIcon::Grabbing));
                    }
                }
            }
        }

        // Check if we should become a spatial scroll.
        if matches!(self.gesture, GestureState::Recognizing) {
            let c = self.new_location - self.start_data.location();

            // Check if the gesture moved far enough to decide. Threshold copied from libadwaita.
            if c.x * c.x + c.y * c.y >= 16. * 16. {
                if let Some(ws_id) = self.workspace_id.filter(|_| c.x.abs() > c.y.abs()) {
                    if let Some((ws_idx, ws)) = layout.find_workspace_by_id(ws_id) {
                        if ws.current_output() == Some(&self.output) {
                            layout.view_offset_gesture_begin(&self.output, Some(ws_idx), false);
                            self.gesture = GestureState::ViewOffset;

                            if !self.start_data.is_touch() {
                                data.niri.cursor_manager.set_cursor_image(
                                    CursorImageStatus::Named(CursorIcon::AllScroll),
                                );
                            }
                        }
                    }
                }

                if matches!(self.gesture, GestureState::Recognizing) {
                    layout.workspace_switch_gesture_begin(&self.output, false);
                    self.gesture = GestureState::WorkspaceSwitch;

                    if !self.start_data.is_touch() {
                        data.niri
                            .cursor_manager
                            .set_cursor_image(CursorImageStatus::Named(CursorIcon::AllScroll));
                    }
                }
            }
        }

        // Do nothing if still recognizing.
        if matches!(self.gesture, GestureState::Recognizing) {
            return true;
        }

        let delta = self.new_location - self.last_location;
        self.last_location = self.new_location;

        let ongoing = match self.gesture {
            GestureState::Recognizing | GestureState::TwoFingerClose => unreachable!(),
            GestureState::ViewOffset => layout
                .view_offset_gesture_update(-delta.x, timestamp, false)
                .is_some(),
            GestureState::WorkspaceSwitch => layout
                .workspace_switch_gesture_update(-delta.y, timestamp, false)
                .is_some(),
            GestureState::InteractiveMove => {
                let window = self.window.as_ref().unwrap();
                if let Some((output, pos_within_output)) = data.niri.output_under(self.new_location)
                {
                    let output = output.clone();
                    data.niri.layout.interactive_move_update(
                        window,
                        delta,
                        output,
                        pos_within_output,
                    )
                } else {
                    false
                }
            }
        };

        if ongoing {
            data.niri.queue_redraw_all();
        }

        ongoing
    }

    fn on_ungrab(&mut self, state: &mut State) {
        if matches!(self.gesture, GestureState::TwoFingerClose) {
            self.finish_two_finger_close(state, false);
            return;
        }
        let layout = &mut state.niri.layout;
        match self.gesture {
            GestureState::Recognizing => {
                if self.suppress_tap_on_ungrab.get() {
                    return;
                }
                // Tap to activate.
                layout.focus_output(&self.output);

                // Activate the workspace if necessary.
                if self.window.is_some() || self.workspace_matched_narrow {
                    // When activating a window, we want to activate the window's current
                    // workspace. Otherwise, find the workspace that we tapped on.
                    let ws_matches = |ws: &Workspace<Mapped>| {
                        if let Some(window) = &self.window {
                            ws.has_window(window)
                        } else if let Some(ws_id) = self.workspace_id {
                            ws.id() == ws_id
                        } else {
                            false
                        }
                    };

                    let ws_idx = if let Some((Some(mon), ws_idx, _)) =
                        layout.workspaces().find(|(_, _, ws)| ws_matches(ws))
                    {
                        // The workspace could've moved to a different output in the meantime.
                        (*mon.output() == self.output).then_some(ws_idx)
                    } else {
                        None
                    };

                    if let Some(ws_idx) = ws_idx {
                        layout.toggle_overview_to_workspace(ws_idx);
                    }
                }

                if let Some(window) = self.window.as_ref() {
                    layout.activate_window(window);
                }
            }
            GestureState::ViewOffset => {
                layout.view_offset_gesture_end(Some(false));
            }
            GestureState::WorkspaceSwitch => {
                layout.workspace_switch_gesture_end(Some(false));
            }
            GestureState::InteractiveMove => {
                layout.interactive_move_end(self.window.as_ref().unwrap());
            }
            GestureState::TwoFingerClose => unreachable!(),
        };

        if !self.start_data.is_touch() {
            state
                .niri
                .cursor_manager
                .set_cursor_image(CursorImageStatus::default_named());
        }

        state.niri.queue_redraw_all();
    }
}

impl TouchGrab<State> for TouchOverviewGrab {
    fn down(
        &mut self,
        data: &mut State,
        handle: &mut TouchInnerHandle<'_, State>,
        _focus: Option<(<State as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        event: &DownEvent,
    ) {
        handle.down(data, None, event);

        if event.slot == self.start_data.unwrap_touch().slot {
            return;
        }

        self.extra_slots += 1;
        if self.extra_slots == 1 && matches!(self.gesture, GestureState::Recognizing) {
            self.second_slot = Some(event.slot);
            self.second_start = event.location;
            self.second_pos = event.location;
        } else if self.extra_slots >= 2 {
            // Three or more fingers belong to `TouchSwipeGestureTracker`
            // (e.g. 3-finger spread or 4/5-finger close).
            self.suppress_tap_on_ungrab.set(true);
            if matches!(self.gesture, GestureState::TwoFingerClose) {
                self.finish_two_finger_close(data, false);
                self.gesture = GestureState::Recognizing;
            }
        }

        if matches!(self.gesture, GestureState::InteractiveMove) {
            if let Some(window) = &self.window.as_ref() {
                data.niri.layout.toggle_window_floating(Some(window));
                data.niri.queue_redraw_all();
            }
        }
    }

    fn up(&mut self, data: &mut State, handle: &mut TouchInnerHandle<'_, State>, event: &UpEvent) {
        handle.up(data, event);

        if matches!(self.gesture, GestureState::TwoFingerClose) {
            if event.slot == self.start_data.unwrap_touch().slot
                || self.second_slot == Some(event.slot)
            {
                self.finish_two_finger_close(data, true);
                if event.slot != self.start_data.unwrap_touch().slot {
                    self.second_slot = None;
                    self.extra_slots = self.extra_slots.saturating_sub(1);
                }
                handle.unset_grab(self, data);
                return;
            }
        }

        if event.slot != self.start_data.unwrap_touch().slot {
            if self.second_slot == Some(event.slot) {
                self.second_slot = None;
            }
            self.extra_slots = self.extra_slots.saturating_sub(1);
            return;
        }

        handle.unset_grab(self, data);
    }

    fn motion(
        &mut self,
        data: &mut State,
        handle: &mut TouchInnerHandle<'_, State>,
        _focus: Option<(<State as SeatHandler>::TouchFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);

        if self.second_slot == Some(event.slot) {
            self.second_pos = event.location;
            self.event_timestamp = Some(Duration::from_micros(event.time.micros()));
            return;
        }

        if event.slot != self.start_data.unwrap_touch().slot {
            return;
        }

        self.new_location = event.location;
        self.event_timestamp = Some(Duration::from_micros(event.time.micros()));
    }

    fn frame(&mut self, data: &mut State, handle: &mut TouchInnerHandle<'_, State>) {
        handle.frame(data);

        if !self.on_frame(data) {
            // The gesture is no longer ongoing.
            handle.unset_grab(self, data);
        }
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
        self.start_data.unwrap_touch()
    }

    fn unset(&mut self, data: &mut State) {
        self.on_ungrab(data);
    }
}

impl TabletToolGrab<State> for TouchOverviewGrab {
    fn start_data(&self) -> &tablet::tool::GrabStartData<State> {
        self.start_data.unwrap_tablet_tool()
    }

    fn proximity_out(
        &mut self,
        data: &mut State,
        handle: &mut TabletToolInnerHandle<'_, State>,
        event: &tablet::tool::ProximityOutEvent,
    ) {
        handle.proximity_out(data, event);
        handle.unset_grab(self, data, event.serial, event.time, false);
    }

    fn motion(
        &mut self,
        data: &mut State,
        handle: &mut TabletToolInnerHandle<'_, State>,
        _focus: Option<(<State as TabletSeatHandler>::ToolFocus, Point<f64, Logical>)>,
        event: &tablet::tool::MotionEvent,
    ) {
        handle.motion(data, None, event);

        self.new_location = event.location;
        self.event_timestamp = Some(Duration::from_micros(event.time.micros()));
    }

    fn down(
        &mut self,
        data: &mut State,
        handle: &mut TabletToolInnerHandle<'_, State>,
        event: &tablet::tool::DownEvent,
    ) {
        handle.down(data, event);
    }

    fn up(
        &mut self,
        data: &mut State,
        handle: &mut TabletToolInnerHandle<'_, State>,
        event: &tablet::tool::UpEvent,
    ) {
        handle.up(data, event);
        handle.unset_grab(self, data, event.serial, event.time, true);
    }

    fn button(
        &mut self,
        data: &mut State,
        handle: &mut TabletToolInnerHandle<'_, State>,
        event: &tablet::tool::ButtonEvent,
    ) {
        handle.button(data, event);
    }

    fn axis(
        &mut self,
        data: &mut State,
        handle: &mut TabletToolInnerHandle<'_, State>,
        frame: tablet::tool::AxisFrame,
    ) {
        handle.axis(data, frame);
    }

    fn frame(
        &mut self,
        data: &mut State,
        handle: &mut TabletToolInnerHandle<'_, State>,
        time: InputTime,
    ) {
        handle.frame(data, time);

        if !self.on_frame(data) {
            // The gesture is no longer ongoing.
            handle.unset_grab(
                self,
                data,
                SERIAL_COUNTER.next_serial(),
                InputTime::now(),
                true,
            );
        }
    }

    fn unset(&mut self, data: &mut State) {
        self.on_ungrab(data);
    }
}
