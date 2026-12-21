//! Touch corner grips resize a window's width and nothing else.
//!
//! These drive the real input path with a wl_touch client under the finger: a horizontal
//! drag on a grip must resize, while taps and vertical scrolls at the very same corner must
//! still reach the client, because that is where client-side close/back buttons live.

use niri_config::Config;
use smithay::backend::input::{InputEvent, InputTime, TouchSlot};
use smithay::utils::{Logical, Point, Size};
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::{ClientId, TouchEvent};
use super::test_input_backend::{
    TestInputBackend, TestTouchDownEvent, TestTouchFrameEvent, TestTouchMotionEvent,
    TestTouchUpEvent,
};
use super::Fixture;
use crate::layout::resize_handle::ResizeHandle;
use crate::window::mapped::MappedId;

const W: u16 = 800;
const H: u16 = 600;

const CONFIG: &str = r#"
layout {
    gaps 0
    default-column-width { proportion 1.0; }
    border { off; }
    focus-ring { off; }
    shadow { off; }
    touch-resize-handles
}
hotkey-overlay { skip-at-startup; }
animations { off; }
"#;

fn setup() -> Fixture {
    let config = Config::parse_mem(CONFIG).unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (W, H));
    // Touch is normally added on device hotplug; the headless fixture has to add it
    // explicitly, and it must exist before the client binds the seat.
    let _touch = f.niri().seat.add_touch();
    f
}

fn map_window(f: &mut Fixture, client: ClientId) -> (MappedId, WlSurface) {
    let w = f.client(client).create_window();
    let client_surface = w.surface.clone();
    w.set_title("touch-resize-handles");
    w.commit();
    f.double_roundtrip(client);

    let w = f.client(client).window(&client_surface);
    w.set_size(W, H);
    w.attach_new_buffer();
    w.ack_last_and_commit();
    f.double_roundtrip(client);
    f.niri_complete_animations();

    let id = f.niri().layout.focus().unwrap().id();
    (id, client_surface)
}

fn tile(f: &mut Fixture, id: MappedId) -> (Point<f64, Logical>, Size<f64, Logical>) {
    let (pos, size) = f
        .niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id() == id)
        .map(|(tile, pos, _)| (pos, tile.tile_expected_or_current_size()))
        .expect("window is in the layout");
    (pos, size)
}

/// Center of one visible grip, in output coordinates.
fn grip_point(f: &mut Fixture, id: MappedId, handle: ResizeHandle) -> Point<f64, Logical> {
    let (pos, size) = tile(f, id);
    let (_, rect) = ResizeHandle::grip_rects(size, 0.)
        .into_iter()
        .find(|(h, _)| *h == handle)
        .expect("handle is in ALL_HANDLES");
    pos + Point::from((rect.loc.x + rect.size.w / 2., rect.loc.y + rect.size.h / 2.))
}

fn slot(n: u32) -> TouchSlot {
    TouchSlot::from(Some(n))
}

fn touch_down(f: &mut Fixture, slot: TouchSlot, location: Point<f64, Logical>, time: u64) {
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchDown {
            event: TestTouchDownEvent {
                time: InputTime::from_micros(time),
                slot,
                location,
            },
        });
    touch_frame(f, time);
}

fn touch_motion(f: &mut Fixture, slot: TouchSlot, location: Point<f64, Logical>, time: u64) {
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchMotion {
            event: TestTouchMotionEvent {
                time: InputTime::from_micros(time),
                slot,
                location,
            },
        });
}

fn touch_up(f: &mut Fixture, slot: TouchSlot, time: u64) {
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchUp {
            event: TestTouchUpEvent {
                time: InputTime::from_micros(time),
                slot,
            },
        });
    touch_frame(f, time);
}

fn touch_frame(f: &mut Fixture, time: u64) {
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchFrame {
            event: TestTouchFrameEvent {
                time: InputTime::from_micros(time),
            },
        });
}

fn client_touch_events(f: &mut Fixture, client: ClientId, surface: &WlSurface) -> Vec<TouchEvent> {
    f.double_roundtrip(client);
    let surface = f.client(client).state.surfaces.get_mut(surface).unwrap();
    let start = surface.touch_events_looked_at;
    surface.touch_events_looked_at = surface.touch_events_received.len();
    surface.touch_events_received[start..].to_vec()
}

#[test]
fn corner_drag_resizes_width_only() {
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let (_, before) = tile(&mut f, id);
    let start = grip_point(&mut f, id, ResizeHandle::TopRight);

    touch_down(&mut f, slot(0), start, 0);
    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        matches!(events.first(), Some(TouchEvent::Down { .. })),
        "the grip press must still reach the client first: {events:?}"
    );

    // Cross the horizontal threshold: the compositor takes over and cancels the client.
    touch_motion(&mut f, slot(0), start + Point::from((30., 0.)), 10_000);
    touch_frame(&mut f, 10_000);
    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        events.iter().any(|e| *e == TouchEvent::Cancel),
        "the resize takeover must cancel the client's touch: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, TouchEvent::Up { .. })),
        "a lift here would be a click at the corner: {events:?}"
    );

    // Drag another 60 px to the right and let the grab apply it.
    touch_motion(&mut f, slot(0), start + Point::from((90., 0.)), 20_000);
    touch_frame(&mut f, 20_000);
    f.niri_complete_animations();

    let (_, during) = tile(&mut f, id);
    assert!(
        (during.w - (before.w + 60.)).abs() < 1.5,
        "right grip must widen by the drag distance: before {before:?} after {during:?}"
    );
    assert!(
        (during.h - before.h).abs() < 0.5,
        "a width drag must not change the height: before {before:?} after {during:?}"
    );

    touch_up(&mut f, slot(0), 30_000);
    f.niri_complete_animations();
    let (_, after) = tile(&mut f, id);
    assert!(
        (after.w - during.w).abs() < 0.5,
        "the width must stay after the finger lifts: {after:?}"
    );
}

#[test]
fn left_grip_drags_the_left_edge() {
    let mut f = setup();
    let client = f.add_client();
    let (id, _surface) = map_window(&mut f, client);
    let (_, before) = tile(&mut f, id);
    let start = grip_point(&mut f, id, ResizeHandle::TopLeft);

    // Dragging the left edge to the left widens the window.
    touch_down(&mut f, slot(0), start, 0);
    touch_motion(&mut f, slot(0), start - Point::from((30., 0.)), 10_000);
    touch_frame(&mut f, 10_000);
    touch_motion(&mut f, slot(0), start - Point::from((90., 0.)), 20_000);
    touch_frame(&mut f, 20_000);
    f.niri_complete_animations();

    let (_, during) = tile(&mut f, id);
    assert!(
        (during.w - (before.w + 60.)).abs() < 1.5,
        "left grip must widen by the drag distance: before {before:?} after {during:?}"
    );
    assert!((during.h - before.h).abs() < 0.5);
}

#[test]
fn tap_on_a_grip_still_reaches_the_client() {
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let (_, before) = tile(&mut f, id);
    let start = grip_point(&mut f, id, ResizeHandle::TopRight);

    touch_down(&mut f, slot(0), start, 0);
    touch_up(&mut f, slot(0), 10_000);

    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        matches!(events.first(), Some(TouchEvent::Down { .. })),
        "a corner tap must deliver a real touch down: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(e, TouchEvent::Up { .. })),
        "a corner tap must deliver a real touch up, not a cancel: {events:?}"
    );
    assert!(
        !events.iter().any(|e| *e == TouchEvent::Cancel),
        "a tap must never be cancelled: {events:?}"
    );

    let (_, after) = tile(&mut f, id);
    assert!(
        (after.w - before.w).abs() < 0.5,
        "a tap must not resize: before {before:?} after {after:?}"
    );
}

#[test]
fn vertical_drag_on_a_grip_scrolls_instead_of_resizing() {
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let (_, before) = tile(&mut f, id);
    let start = grip_point(&mut f, id, ResizeHandle::TopRight);

    touch_down(&mut f, slot(0), start, 0);
    // A scroll starts at the corner: vertical-dominant motion must stay with the client.
    touch_motion(&mut f, slot(0), start + Point::from((10., 80.)), 10_000);
    touch_frame(&mut f, 10_000);
    touch_motion(&mut f, slot(0), start + Point::from((14., 160.)), 20_000);
    touch_frame(&mut f, 20_000);

    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TouchEvent::Motion { .. })),
        "a vertical scroll must keep reaching the client: {events:?}"
    );
    assert!(
        !events.iter().any(|e| *e == TouchEvent::Cancel),
        "a vertical scroll must not be cancelled: {events:?}"
    );

    let (_, during) = tile(&mut f, id);
    assert!(
        (during.w - before.w).abs() < 0.5,
        "a vertical scroll must not resize: before {before:?} after {during:?}"
    );

    touch_up(&mut f, slot(0), 30_000);
}

#[test]
fn a_second_finger_cancels_the_grip() {
    let mut f = setup();
    let client = f.add_client();
    let (id, _surface) = map_window(&mut f, client);
    let (_, before) = tile(&mut f, id);
    let start = grip_point(&mut f, id, ResizeHandle::TopRight);

    touch_down(&mut f, slot(0), start, 0);
    // A second finger anywhere means this is not a grip drag.
    touch_down(&mut f, slot(1), start + Point::from((-200., 200.)), 5_000);
    touch_motion(&mut f, slot(0), start + Point::from((90., 0.)), 10_000);
    touch_frame(&mut f, 10_000);

    let (_, during) = tile(&mut f, id);
    assert!(
        (during.w - before.w).abs() < 0.5,
        "a multi-finger touch must not resize: before {before:?} after {during:?}"
    );

    touch_up(&mut f, slot(1), 20_000);
    touch_up(&mut f, slot(0), 30_000);
}
