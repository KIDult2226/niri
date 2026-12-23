//! Gesture takeovers must cancel the touches clients already saw.
//!
//! A synthetic lift is a zero-distance tap: a Dock icon launches on a drag that
//! was meant to cancel it, and any client that saw `down` then `up` at the same
//! spot can act on the click. These tests drive the real input path with a
//! wl_touch client under the finger and assert what the client actually saw.

use niri_config::Config;
use smithay::backend::input::{InputEvent, InputTime, TouchSlot};
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::{ClientId, TouchEvent};
use super::test_input_backend::{
    TestInputBackend, TestTouchCancelEvent, TestTouchDownEvent, TestTouchFrameEvent,
    TestTouchMotionEvent, TestTouchUpEvent,
};
use super::Fixture;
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
}
hotkey-overlay { skip-at-startup; }
animations { off; }
"#;

fn setup() -> Fixture {
    setup_with("")
}

fn setup_with(edge_swipe: &str) -> Fixture {
    let mut text = CONFIG.to_owned();
    if !edge_swipe.is_empty() {
        text.push_str(&format!(
            "gestures {{\n    touchscreen-edge-swipe {{\n        {edge_swipe}\n    }}\n}}\n"
        ));
    }
    let config = Config::parse_mem(&text).unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (W, H));

    // Touch is normally added on device hotplug; the headless fixture has to
    // add it explicitly, and it must exist before the client binds the seat so
    // the seat advertises the touch capability.
    let _touch = f.niri().seat.add_touch();
    f
}

fn map_window(f: &mut Fixture, client: ClientId) -> (MappedId, WlSurface) {
    let w = f.client(client).create_window();
    let client_surface = w.surface.clone();
    w.set_title("touch-takeover");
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

fn tile_pos_size(f: &mut Fixture, id: MappedId) -> (Point<f64, Logical>, f64) {
    let (pos, size) = f
        .niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id() == id)
        .map(|(tile, pos, _)| (pos, tile.tile_size()))
        .expect("window is in the layout");
    (pos, size.h)
}

/// A point inside the window, in the bottom edge swipe band.
fn bottom_edge_point(f: &mut Fixture, id: MappedId) -> Point<f64, Logical> {
    let (pos, height) = tile_pos_size(f, id);
    assert!(
        height >= f64::from(H) - 1.,
        "the test window must reach the bottom edge (height {height})"
    );
    // Centered horizontally so the start classifies as Bottom, not a corner.
    pos + Point::from((f64::from(W) / 2., height - 10.))
}

fn is_floating(f: &mut Fixture, id: MappedId) -> bool {
    let window = f.niri().find_window_by_id(id).unwrap();
    f.niri()
        .layout
        .active_workspace()
        .unwrap()
        .is_floating(&window)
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

fn touch_cancel(f: &mut Fixture, slot: TouchSlot, time: u64) {
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchCancel {
            event: TestTouchCancelEvent {
                time: InputTime::from_micros(time),
                slot,
            },
        });
}

fn touch_frame(f: &mut Fixture, time: u64) {
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchFrame {
            event: TestTouchFrameEvent {
                time: InputTime::from_micros(time),
            },
        });
}

/// Touch events the client received since the last call.
fn client_touch_events(f: &mut Fixture, client: ClientId, surface: &WlSurface) -> Vec<TouchEvent> {
    f.double_roundtrip(client);
    let surface = f.client(client).state.surfaces.get_mut(surface).unwrap();
    let start = surface.touch_events_looked_at;
    surface.touch_events_looked_at = surface.touch_events_received.len();
    surface.touch_events_received[start..].to_vec()
}

fn assert_cancelled(events: &[TouchEvent]) {
    assert!(
        events.iter().any(|e| *e == TouchEvent::Cancel),
        "the takeover must cancel the client's touch: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, TouchEvent::Up { .. })),
        "a lift here is a zero-distance tap (a Dock icon would launch): {events:?}"
    );
}

#[test]
fn bottom_edge_overview_cancels_the_client_touch() {
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let down = bottom_edge_point(&mut f, id);

    touch_down(&mut f, slot(0), down, 0);
    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        matches!(events.first(), Some(TouchEvent::Down { .. })),
        "the window under the finger must receive the touch down: {events:?}"
    );

    // Drag up from the bottom edge: this starts the continuous Overview and
    // takes the stream away from the Dock surface.
    touch_motion(&mut f, slot(0), down - Point::from((0., 120.)), 20_000);

    let events = client_touch_events(&mut f, client, &surface);
    assert_cancelled(&events);
    assert!(
        f.niri().touch_edge_overview_output.is_some(),
        "the continuous Overview must have begun"
    );
    assert!(
        f.niri().seat.get_touch().unwrap().is_grabbed(),
        "the gesture must own the touch stream"
    );

    // The real lift arrives later; it must not leak a second end event to the
    // client (the sequence was already cancelled).
    touch_up(&mut f, slot(0), 40_000);
    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        !events.iter().any(|e| matches!(e, TouchEvent::Up { .. })),
        "a cancelled touch must not be lifted afterwards: {events:?}"
    );
}

#[test]
fn multi_finger_swipe_takeover_cancels_instead_of_lifting() {
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let (pos, height) = tile_pos_size(&mut f, id);
    let center = pos + Point::from((f64::from(W) / 2., height / 2.));

    let fingers = [slot(0), slot(1), slot(2)];
    for (i, slot) in fingers.into_iter().enumerate() {
        touch_down(&mut f, slot, center + Point::from((i as f64 * 20., 0.)), 0);
    }
    let events = client_touch_events(&mut f, client, &surface);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, TouchEvent::Down { .. }))
            .count(),
        3,
        "all three fingers must reach the window: {events:?}"
    );

    // Move all three past the recognition threshold: the swipe gesture takes
    // the stream over.
    for (i, slot) in fingers.into_iter().enumerate() {
        touch_motion(
            &mut f,
            slot,
            center + Point::from((i as f64 * 20., -40.)),
            20_000,
        );
    }
    touch_frame(&mut f, 20_000);

    let events = client_touch_events(&mut f, client, &surface);
    assert_cancelled(&events);

    for slot in fingers {
        touch_up(&mut f, slot, 40_000);
    }
    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        !events.iter().any(|e| matches!(e, TouchEvent::Up { .. })),
        "cancelled touches must not be lifted afterwards: {events:?}"
    );
}

#[test]
fn hardware_touch_cancel_reaches_the_client_as_cancel() {
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let (pos, height) = tile_pos_size(&mut f, id);
    let point = pos + Point::from((f64::from(W) / 2., height / 2.));

    touch_down(&mut f, slot(0), point, 0);
    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        matches!(events.first(), Some(TouchEvent::Down { .. })),
        "the window must receive the touch down: {events:?}"
    );

    // The device is cancelled mid-touch (no lift will ever arrive).
    touch_cancel(&mut f, slot(0), 10_000);

    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        events.iter().any(|e| *e == TouchEvent::Cancel),
        "a hardware cancel must reach the client as wl_touch.cancel, not as a lift: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, TouchEvent::Up { .. })),
        "a hardware cancel must not look like a tap: {events:?}"
    );

    // The slot must be reusable: a cancelled sequence that left smithay's slot
    // state behind would swallow the next touch on this finger forever.
    touch_down(&mut f, slot(0), point, 20_000);
    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        matches!(events.first(), Some(TouchEvent::Down { .. })),
        "a cancelled slot must be reusable: {events:?}"
    );
}

#[test]
fn tap_at_the_bottom_edge_still_reaches_the_client() {
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let down = bottom_edge_point(&mut f, id);

    // A still tap inside the bottom edge band is not a swipe: it must stay a
    // normal click and must not be cancelled.
    touch_down(&mut f, slot(0), down, 0);
    touch_up(&mut f, slot(0), 90_000);

    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        events.iter().any(|e| matches!(e, TouchEvent::Down { .. })),
        "the tap must reach the window: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(e, TouchEvent::Up { .. })),
        "a still tap must end with a lift: {events:?}"
    );
    assert!(
        !events.iter().any(|e| *e == TouchEvent::Cancel),
        "a still tap must not be cancelled: {events:?}"
    );
    assert!(
        f.niri().touch_edge_overview_output.is_none(),
        "a still tap must not start the Overview"
    );
}

#[test]
fn fixed_bottom_swipe_enters_overview_and_ignores_custom_action() {
    let mut f = setup_with("bottom { toggle-window-floating; }");
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let down = bottom_edge_point(&mut f, id);
    assert!(!is_floating(&mut f, id), "the window starts tiled");

    touch_down(&mut f, slot(0), down, 0);
    let events = client_touch_events(&mut f, client, &surface);
    assert!(
        matches!(events.first(), Some(TouchEvent::Down { .. })),
        "the window under the finger must receive the touch down: {events:?}"
    );

    // 120 px inward past the start threshold: the fixed bottom gesture pulls
    // the Overview out continuously and does not run the old custom action.
    touch_motion(&mut f, slot(0), down - Point::from((0., 120.)), 20_000);

    let events = client_touch_events(&mut f, client, &surface);
    assert_cancelled(&events);
    assert!(
        f.niri().touch_edge_overview_output.is_some(),
        "bottom swipe must enter continuous overview"
    );
    assert!(
        !is_floating(&mut f, id),
        "custom bottom action must be ignored by fixed gestures"
    );
    assert!(
        f.niri().seat.get_touch().unwrap().is_grabbed(),
        "the swallow grab must own the rest of the stroke"
    );
}
