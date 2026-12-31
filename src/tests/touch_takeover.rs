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

fn setup_passthrough() -> Fixture {
    let mut text = CONFIG.to_owned();
    text.push_str(
        r#"
gestures {
    fullscreen-passthrough-app "TOUCH-TAKEOVER.desktop";
}
"#,
    );
    let config = Config::parse_mem(&text).unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (W, H));
    let _touch = f.niri().seat.add_touch();
    f
}

fn map_window(f: &mut Fixture, client: ClientId) -> (MappedId, WlSurface) {
    let w = f.client(client).create_window();
    let client_surface = w.surface.clone();
    w.xdg_toplevel.set_app_id("touch-takeover".into());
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

fn preview_state(
    f: &mut Fixture,
    id: MappedId,
) -> Option<(crate::layout::TouchGesturePreviewKind, f64)> {
    let window = f.niri().find_window_by_id(id).unwrap();
    f.niri().layout.touch_gesture_preview_state(&window)
}

fn preview_visual(f: &mut Fixture, id: MappedId) -> Option<(f64, f64, f64)> {
    let window = f.niri().find_window_by_id(id).unwrap();
    f.niri().layout.touch_gesture_preview_visual(&window)
}

fn four_finger_row(center: Point<f64, Logical>) -> [Point<f64, Logical>; 4] {
    std::array::from_fn(|i| center + Point::from((((i as f64) - 1.5) * 20., 0.)))
}

fn four_finger_square(center: Point<f64, Logical>, radius: f64) -> [Point<f64, Logical>; 4] {
    [
        center + Point::from((-radius, -radius)),
        center + Point::from((radius, -radius)),
        center + Point::from((-radius, radius)),
        center + Point::from((radius, radius)),
    ]
}

fn touch_down_points(f: &mut Fixture, points: &[Point<f64, Logical>; 4], time: u64) {
    for (i, point) in points.iter().enumerate() {
        touch_down(f, slot(i as u32), *point, time);
    }
}

fn touch_motion_points(f: &mut Fixture, points: &[Point<f64, Logical>; 4], time: u64) {
    for (i, point) in points.iter().enumerate() {
        touch_motion(f, slot(i as u32), *point, time);
    }
    touch_frame(f, time);
}

fn touch_up_first_finger(f: &mut Fixture, time: u64) {
    touch_up(f, slot(0), time);
}

fn touch_up_remaining_fingers(f: &mut Fixture, start_time: u64) {
    for i in 1..4 {
        touch_up(f, slot(i), start_time + i as u64 * 1_000);
    }
}

fn five_finger_star(center: Point<f64, Logical>, radius: f64) -> [Point<f64, Logical>; 5] {
    std::array::from_fn(|i| {
        let angle = std::f64::consts::FRAC_PI_2 + i as f64 * std::f64::consts::TAU / 5.;
        center + Point::from((angle.cos() * radius, angle.sin() * radius))
    })
}

fn five_finger_down(f: &mut Fixture, points: &[Point<f64, Logical>; 5], time: u64) {
    for (i, point) in points.iter().enumerate() {
        touch_down(f, slot(i as u32), *point, time);
    }
}

fn five_finger_move(f: &mut Fixture, points: &[Point<f64, Logical>; 5], time: u64) {
    for (i, point) in points.iter().enumerate() {
        touch_motion(f, slot(i as u32), *point, time);
    }
    touch_frame(f, time);
}

fn five_finger_finish(f: &mut Fixture, time: u64) {
    touch_up(f, slot(0), time);
    for i in 1..5 {
        touch_up(f, slot(i), time + i as u64 * 1_000);
    }
    f.niri_complete_animations();
}

fn swipe4_points(
    f: &mut Fixture,
    id: MappedId,
    up: bool,
    distance: f64,
    time: u64,
) -> Option<(crate::layout::TouchGesturePreviewKind, f64)> {
    let center = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    let start = four_finger_row(center);
    touch_down_points(f, &start, 0);
    let sign = if up { -1. } else { 1. };
    let moved: [Point<f64, Logical>; 4] =
        std::array::from_fn(|i| start[i] + Point::from((0., sign * distance)));
    touch_motion_points(f, &moved, time);
    preview_state(f, id)
}

fn finish_swipe4_commit(f: &mut Fixture, time: u64) {
    touch_up_first_finger(f, time);
    touch_up_remaining_fingers(f, time + 5_000);
    f.niri_complete_animations();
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

#[test]
fn four_finger_swipe_up_previews_fullscreen_with_progress_and_reverse_cancels() {
    // Commit: live preview tracks upward travel, then commits SetWindowFullscreen.
    let mut f = setup();
    let client = f.add_client();
    let (id, _surface) = map_window(&mut f, client);
    assert!(!f.niri().layout.focused_window_is_fullscreen());

    let center = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    let start = four_finger_row(center);
    touch_down_points(&mut f, &start, 0);
    assert_eq!(preview_state(&mut f, id), None);

    let moved: [Point<f64, Logical>; 4] =
        std::array::from_fn(|i| start[i] + Point::from((0., -30.)));
    touch_motion_points(&mut f, &moved, 20_000);
    let (kind, p1) = preview_state(&mut f, id).expect("swipe up must start a preview");
    assert_eq!(
        kind,
        crate::layout::TouchGesturePreviewKind::EnterFullscreen
    );
    assert!(p1 > 0.05 && p1 < 0.35, "unexpected initial progress {p1}");
    let (alpha, scale, offset_y) = preview_visual(&mut f, id).unwrap();
    assert_eq!(alpha, 1.0);
    assert!(
        scale > 1.0,
        "EnterFullscreen preview must scale up: {scale}"
    );
    assert!(
        offset_y < 0.0,
        "EnterFullscreen preview must lift: {offset_y}"
    );

    let farther: [Point<f64, Logical>; 4] =
        std::array::from_fn(|i| start[i] + Point::from((0., -70.)));
    touch_motion_points(&mut f, &farther, 30_000);
    let (kind, p2) = preview_state(&mut f, id).expect("preview must stay live");
    assert_eq!(
        kind,
        crate::layout::TouchGesturePreviewKind::EnterFullscreen
    );
    assert!(
        p2 > p1 && p2 >= 0.35,
        "preview progress must grow: {p1} -> {p2}"
    );
    let (_, scale2, _) = preview_visual(&mut f, id).unwrap();
    assert!(scale2 > scale, "preview visual must follow progress");

    touch_up_first_finger(&mut f, 40_000);
    assert!(f.niri().layout.focused_window_is_fullscreen());
    assert_eq!(preview_state(&mut f, id), None);
    touch_up_remaining_fingers(&mut f, 45_000);
    f.niri_complete_animations();

    // Cancel: reversing back to the start cancels the preview and leaves layout unchanged.
    let mut f = setup();
    let client = f.add_client();
    let (id, _surface) = map_window(&mut f, client);
    let center = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    let start = four_finger_row(center);
    touch_down_points(&mut f, &start, 0);
    let up: [Point<f64, Logical>; 4] = std::array::from_fn(|i| start[i] + Point::from((0., -30.)));
    touch_motion_points(&mut f, &up, 20_000);
    let (kind, p1) = preview_state(&mut f, id).unwrap();
    assert_eq!(
        kind,
        crate::layout::TouchGesturePreviewKind::EnterFullscreen
    );
    assert!(p1 > 0.05 && p1 < 0.35);

    let reversed: [Point<f64, Logical>; 4] =
        std::array::from_fn(|i| start[i] + Point::from((0., 5.)));
    touch_motion_points(&mut f, &reversed, 30_000);
    let (kind, p2) = preview_state(&mut f, id).unwrap();
    assert_eq!(
        kind,
        crate::layout::TouchGesturePreviewKind::EnterFullscreen
    );
    assert!(p2 < p1, "reverse drag must reduce progress: {p1} -> {p2}");
    assert_eq!(
        preview_visual(&mut f, id),
        Some((1.0, 1.0, 0.0)),
        "reversed EnterFullscreen preview must relax to rest"
    );

    touch_up_first_finger(&mut f, 40_000);
    assert!(!f.niri().layout.focused_window_is_fullscreen());
    f.niri_complete_animations();
    assert_eq!(preview_state(&mut f, id), None);
    assert_eq!(preview_visual(&mut f, id), Some((1.0, 1.0, 0.0)));
    touch_up_remaining_fingers(&mut f, 45_000);
}

#[test]
fn four_finger_pinch_out_previews_fullscreen_and_reverse_cancels() {
    // Commit: outward spread previews EnterFullscreen and commits SetWindowFullscreen.
    let mut f = setup();
    let client = f.add_client();
    let (id, _surface) = map_window(&mut f, client);
    let center = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    let start = four_finger_square(center, 50.);
    touch_down_points(&mut f, &start, 0);
    let spread = four_finger_square(center, 60.);
    touch_motion_points(&mut f, &spread, 20_000);
    let (kind, p1) = preview_state(&mut f, id).expect("pinch outward must start a preview");
    assert_eq!(
        kind,
        crate::layout::TouchGesturePreviewKind::EnterFullscreen
    );
    assert!(p1 >= 0.35, "outward pinch should build progress: {p1}");
    let (alpha, scale, offset_y) = preview_visual(&mut f, id).unwrap();
    assert_eq!(alpha, 1.0);
    assert!(scale > 1.0 && offset_y < 0.0);

    let spread_more = four_finger_square(center, 70.);
    touch_motion_points(&mut f, &spread_more, 30_000);
    let (kind, p2) = preview_state(&mut f, id).unwrap();
    assert_eq!(
        kind,
        crate::layout::TouchGesturePreviewKind::EnterFullscreen
    );
    assert!(p2 >= p1);
    let (_, scale2, offset2) = preview_visual(&mut f, id).unwrap();
    assert!(scale2 >= scale && offset2 <= offset_y);

    touch_up_first_finger(&mut f, 40_000);
    assert!(f.niri().layout.focused_window_is_fullscreen());
    assert_eq!(preview_state(&mut f, id), None);
    touch_up_remaining_fingers(&mut f, 45_000);
    f.niri_complete_animations();

    // Cancel: spreading then pinching back to the start returns the preview to rest.
    let mut f = setup();
    let client = f.add_client();
    let (id, _surface) = map_window(&mut f, client);
    let center = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    let start = four_finger_square(center, 50.);
    touch_down_points(&mut f, &start, 0);
    let spread = four_finger_square(center, 60.);
    touch_motion_points(&mut f, &spread, 20_000);
    let (kind, p1) = preview_state(&mut f, id).unwrap();
    assert_eq!(
        kind,
        crate::layout::TouchGesturePreviewKind::EnterFullscreen
    );
    assert!(p1 >= 0.35);

    let back = four_finger_square(center, 50.);
    touch_motion_points(&mut f, &back, 30_000);
    let (kind, p2) = preview_state(&mut f, id).unwrap();
    assert_eq!(
        kind,
        crate::layout::TouchGesturePreviewKind::EnterFullscreen
    );
    assert!(p2 < p1, "pinch back must reduce progress: {p1} -> {p2}");
    assert_eq!(preview_visual(&mut f, id), Some((1.0, 1.0, 0.0)));

    touch_up_first_finger(&mut f, 40_000);
    assert!(!f.niri().layout.focused_window_is_fullscreen());
    f.niri_complete_animations();
    assert_eq!(preview_state(&mut f, id), None);
    touch_up_remaining_fingers(&mut f, 45_000);
}

#[test]
fn fullscreen_exit_restores_previous_floating_or_tiled_state() {
    // Floating window: swipe up enters fullscreen, swipe down exits back to floating.
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let window = f.niri().find_window_by_id(id).unwrap();
    f.niri().layout.toggle_window_floating(Some(&window));
    assert!(is_floating(&mut f, id));
    assert!(!f.niri().layout.focused_window_is_fullscreen());

    let _ = swipe4_points(&mut f, id, true, 70., 20_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(
        kind,
        crate::layout::TouchGesturePreviewKind::EnterFullscreen
    );
    assert!(p >= 0.35);
    finish_swipe4_commit(&mut f, 40_000);
    assert!(f.niri().layout.focused_window_is_fullscreen());
    assert!(f.niri().find_window_by_id(id).is_some());

    let _ = swipe4_points(&mut f, id, false, 70., 100_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(kind, crate::layout::TouchGesturePreviewKind::ExitFullscreen);
    assert!(p >= 0.35);
    finish_swipe4_commit(&mut f, 120_000);
    assert!(!f.niri().layout.focused_window_is_fullscreen());
    assert!(
        is_floating(&mut f, id),
        "fullscreen exit must restore floating"
    );
    assert!(f.niri().find_window_by_id(id).is_some());

    // Floating fullscreen exit via pinch inward also restores floating.
    let window = f.niri().find_window_by_id(id).unwrap();
    f.niri().layout.set_fullscreen(&window, true);
    assert!(f.niri().layout.focused_window_is_fullscreen());
    let center = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    let start = four_finger_square(center, 60.);
    touch_down_points(&mut f, &start, 200_000);
    let pinch = four_finger_square(center, 45.);
    touch_motion_points(&mut f, &pinch, 220_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(kind, crate::layout::TouchGesturePreviewKind::ExitFullscreen);
    assert!(p >= 0.35);
    touch_up_first_finger(&mut f, 240_000);
    touch_up_remaining_fingers(&mut f, 245_000);
    f.niri_complete_animations();
    assert!(!f.niri().layout.focused_window_is_fullscreen());
    assert!(is_floating(&mut f, id), "pinch exit must restore floating");

    // Repeating pinch inward on the restored normal floating window closes it.
    let start = four_finger_square(center, 60.);
    touch_down_points(&mut f, &start, 300_000);
    let pinch = four_finger_square(center, 45.);
    touch_motion_points(&mut f, &pinch, 320_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(kind, crate::layout::TouchGesturePreviewKind::PinchClose);
    assert!(p >= 0.35);
    touch_up_first_finger(&mut f, 340_000);
    touch_up_remaining_fingers(&mut f, 345_000);
    f.niri_complete_animations();
    f.double_roundtrip(client);
    assert!(f.client(client).window(&surface).close_requested);

    // Tiled window: up enters fullscreen; down exits back to tiled (not closed/floating).
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    assert!(!is_floating(&mut f, id));
    let _ = swipe4_points(&mut f, id, true, 70., 20_000);
    finish_swipe4_commit(&mut f, 40_000);
    assert!(f.niri().layout.focused_window_is_fullscreen());

    let _ = swipe4_points(&mut f, id, false, 70., 100_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(kind, crate::layout::TouchGesturePreviewKind::ExitFullscreen);
    assert!(p >= 0.35);
    finish_swipe4_commit(&mut f, 120_000);
    assert!(!f.niri().layout.focused_window_is_fullscreen());
    assert!(!is_floating(&mut f, id));
    assert!(f.niri().find_window_by_id(id).is_some());

    // Now a normal window: down previews Close (not ExitFullscreen); reversing
    // upward relaxes the preview and releasing cancels without closing.
    let _ = swipe4_points(&mut f, id, false, 70., 200_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(kind, crate::layout::TouchGesturePreviewKind::Close);
    assert!(p >= 0.35);
    let center = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    let start = four_finger_row(center);
    let back: [Point<f64, Logical>; 4] = std::array::from_fn(|i| start[i] + Point::from((0., -5.)));
    touch_motion_points(&mut f, &back, 210_000);
    let (kind, p2) = preview_state(&mut f, id).unwrap();
    assert_eq!(kind, crate::layout::TouchGesturePreviewKind::Close);
    assert!(p2 < 0.35, "reverse must drop below commit threshold: {p2}");
    touch_up_first_finger(&mut f, 220_000);
    touch_up_remaining_fingers(&mut f, 225_000);
    f.niri_complete_animations();
    assert_eq!(preview_state(&mut f, id), None);
    assert!(f.niri().find_window_by_id(id).is_some());

    // Another downward four-finger swipe on the normal window commits Close.
    let _ = swipe4_points(&mut f, id, false, 70., 300_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(kind, crate::layout::TouchGesturePreviewKind::Close);
    assert!(p >= 0.35);
    finish_swipe4_commit(&mut f, 320_000);
    f.double_roundtrip(client);
    assert!(f.client(client).window(&surface).close_requested);
}

#[test]
fn five_finger_swipe_and_pinch_follow_same_fullscreen_preview_path() {
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let window = f.niri().find_window_by_id(id).unwrap();
    f.niri().layout.toggle_window_floating(Some(&window));
    assert!(is_floating(&mut f, id));
    let center = Point::from((f64::from(W) / 2., f64::from(H) / 2.));

    // Five-finger swipe up previews and commits EnterFullscreen.
    let start = five_finger_star(center, 50.);
    let up: [Point<f64, Logical>; 5] = std::array::from_fn(|i| start[i] + Point::from((0., -70.)));
    five_finger_down(&mut f, &start, 0);
    five_finger_move(&mut f, &up, 20_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(
        kind,
        crate::layout::TouchGesturePreviewKind::EnterFullscreen
    );
    assert!(p >= 0.35, "five-finger up progress: {p}");
    assert!(preview_visual(&mut f, id).unwrap().1 > 1.0);
    five_finger_finish(&mut f, 40_000);
    assert!(f.niri().layout.focused_window_is_fullscreen());

    // Five-finger swipe down exits fullscreen and restores floating.
    let start = five_finger_star(center, 50.);
    let down: [Point<f64, Logical>; 5] = std::array::from_fn(|i| start[i] + Point::from((0., 70.)));
    five_finger_down(&mut f, &start, 100_000);
    five_finger_move(&mut f, &down, 120_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(kind, crate::layout::TouchGesturePreviewKind::ExitFullscreen);
    assert!(p >= 0.35, "five-finger down progress: {p}");
    five_finger_finish(&mut f, 140_000);
    assert!(!f.niri().layout.focused_window_is_fullscreen());
    assert!(is_floating(&mut f, id));
    assert!(f.niri().find_window_by_id(id).is_some());

    // Five-finger pinch outward previews and commits EnterFullscreen.
    let start = five_finger_star(center, 50.);
    let spread = five_finger_star(center, 60.);
    five_finger_down(&mut f, &start, 200_000);
    five_finger_move(&mut f, &spread, 220_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(
        kind,
        crate::layout::TouchGesturePreviewKind::EnterFullscreen
    );
    assert!(p >= 0.35, "five-finger spread progress: {p}");
    assert!(preview_visual(&mut f, id).unwrap().1 > 1.0);
    five_finger_finish(&mut f, 240_000);
    assert!(f.niri().layout.focused_window_is_fullscreen());

    // Five-finger pinch inward exits fullscreen and restores floating.
    let start = five_finger_star(center, 60.);
    let pinch = five_finger_star(center, 50.);
    five_finger_down(&mut f, &start, 300_000);
    five_finger_move(&mut f, &pinch, 320_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(kind, crate::layout::TouchGesturePreviewKind::ExitFullscreen);
    assert!(p >= 0.35, "five-finger pinch progress: {p}");
    five_finger_finish(&mut f, 340_000);
    assert!(!f.niri().layout.focused_window_is_fullscreen());
    assert!(is_floating(&mut f, id));
    assert!(f.niri().find_window_by_id(id).is_some());

    // Repeating five-finger pinch inward on the restored normal window closes it.
    let start = five_finger_star(center, 60.);
    let pinch = five_finger_star(center, 45.);
    five_finger_down(&mut f, &start, 400_000);
    five_finger_move(&mut f, &pinch, 420_000);
    let (kind, p) = preview_state(&mut f, id).unwrap();
    assert_eq!(kind, crate::layout::TouchGesturePreviewKind::PinchClose);
    assert!(p >= 0.35, "five-finger close pinch progress: {p}");
    five_finger_finish(&mut f, 440_000);
    f.double_roundtrip(client);
    assert!(f.client(client).window(&surface).close_requested);
}

#[test]
fn default_fullscreen_three_finger_workspace_swipe_is_handled_by_niri() {
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let window = f.niri().find_window_by_id(id).unwrap();
    f.niri().layout.set_fullscreen(&window, true);
    f.niri_complete_animations();
    assert!(f.niri().layout.focused_window_is_fullscreen());

    let ws_before = f.niri().layout.active_workspace().unwrap().id();
    let center = Point::from((f64::from(W) / 2., 450.));
    let fingers = 3usize;
    let start: Vec<Point<f64, Logical>> = (0..fingers)
        .map(|i| center + Point::from(((i as f64 - 1.) * 20., 0.)))
        .collect();
    for (i, point) in start.iter().enumerate() {
        touch_down(&mut f, slot(i as u32), *point, 0);
    }
    let events = client_touch_events(&mut f, client, &surface);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, TouchEvent::Down { .. }))
            .count(),
        fingers,
        "all three fingers must reach the fullscreen window first: {events:?}"
    );

    for (i, point) in start.iter().enumerate() {
        touch_motion(
            &mut f,
            slot(i as u32),
            *point + Point::from((0., -200.)),
            20_000,
        );
    }
    touch_frame(&mut f, 20_000);
    let events = client_touch_events(&mut f, client, &surface);
    assert_cancelled(&events);

    for i in 0..fingers {
        touch_up(&mut f, slot(i as u32), 40_000 + i as u64 * 1_000);
    }
    f.niri_complete_animations();

    let ws_after = f.niri().layout.active_workspace().unwrap().id();
    assert_ne!(
        ws_before, ws_after,
        "default fullscreen 3-finger vertical swipe must switch workspaces"
    );
    assert!(
        f.niri().layout.focus().is_none(),
        "switched to the empty neighboring workspace"
    );
}

#[test]
fn whitelisted_fullscreen_app_receives_three_four_five_finger_touches() {
    let mut f = setup_passthrough();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client);
    let window = f.niri().find_window_by_id(id).unwrap();
    f.niri().layout.set_fullscreen(&window, true);
    f.niri_complete_animations();
    assert!(f.niri().layout.focused_window_is_fullscreen());
    let ws_before = f.niri().layout.active_workspace().unwrap().id();
    let center = Point::from((f64::from(W) / 2., f64::from(H) / 2.));

    for (gesture_idx, fingers) in [3usize, 4, 5].into_iter().enumerate() {
        let base = (gesture_idx as u64 + 1) * 100_000;
        let start: Vec<Point<f64, Logical>> = (0..fingers)
            .map(|i| {
                let offset = (i as f64 - (fingers as f64 - 1.) / 2.) * 20.;
                center + Point::from((offset, 0.))
            })
            .collect();
        for (i, point) in start.iter().enumerate() {
            touch_down(&mut f, slot(i as u32), *point, base);
        }
        let events = client_touch_events(&mut f, client, &surface);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, TouchEvent::Down { .. }))
                .count(),
            fingers,
            "whitelisted app must receive all {fingers} downs: {events:?}"
        );

        let moved: Vec<Point<f64, Logical>> = start
            .iter()
            .map(|point| *point + Point::from((0., 70.)))
            .collect();
        for (i, point) in moved.iter().enumerate() {
            touch_motion(&mut f, slot(i as u32), *point, base + 20_000);
        }
        touch_frame(&mut f, base + 20_000);
        let events = client_touch_events(&mut f, client, &surface);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, TouchEvent::Motion { .. }))
                .count(),
            fingers,
            "whitelisted app must receive all {fingers} motions: {events:?}"
        );
        assert!(
            !events.iter().any(|e| *e == TouchEvent::Cancel),
            "whitelisted fullscreen touches must not be cancelled: {events:?}"
        );

        for i in 0..fingers {
            touch_up(&mut f, slot(i as u32), base + 40_000 + i as u64 * 1_000);
        }
        let events = client_touch_events(&mut f, client, &surface);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, TouchEvent::Up { .. }))
                .count(),
            fingers,
            "whitelisted app must receive all {fingers} ups: {events:?}"
        );
        assert!(
            !events.iter().any(|e| *e == TouchEvent::Cancel),
            "whitelisted fullscreen touches must not be cancelled: {events:?}"
        );

        assert_eq!(
            preview_state(&mut f, id),
            None,
            "{fingers}-finger gesture must not trigger a Niri preview"
        );
        assert!(f.niri().layout.focused_window_is_fullscreen());
    }

    let ws_after = f.niri().layout.active_workspace().unwrap().id();
    assert_eq!(
        ws_before, ws_after,
        "whitelisted app gestures must not switch workspaces"
    );
}
