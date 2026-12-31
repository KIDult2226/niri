//! Explicit `touchscreen-edge-zone-width` exclusive hot-zone regressions.
//!
//! These drive the real touch input path with wl_touch clients and assert that a
//! configured non-zero border zone owns the entire contact sequence from first down,
//! never dispatches to surfaces/layers/dock hot zones, and leaves no stuck state.

use std::rc::Rc;
use std::time::{Duration, Instant};

use niri_config::Config;
use niri_ipc::{DockEdge, DockEdgeZone, EdgeGesturePhase, Event};
use smithay::backend::input::{InputEvent, InputTime, TouchSlot};
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};
use smithay::utils::{Logical, Point, Rectangle, Size};
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::{ClientId, LayerConfigureProps, LayerMargin, TouchEvent};
use super::test_input_backend::{
    TestInputBackend, TestTouchCancelEvent, TestTouchDownEvent, TestTouchFrameEvent,
    TestTouchMotionEvent, TestTouchUpEvent,
};
use super::Fixture;
use crate::ipc::server::IpcServer;
use crate::layout::resize_handle::ResizeHandle;
use crate::window::mapped::MappedId;

const W: u16 = 800;
const H: u16 = 600;
const ZONE: f64 = 12.0;

fn setup_with(gestures: &str) -> Fixture {
    setup_with_extra_layout(gestures, "")
}

fn config_for(gestures: &str, extra_layout: &str) -> Config {
    let text = format!(
        r#"
        layout {{
            gaps 0
            default-column-width {{ proportion 1.0; }}
            border {{ off; }}
            focus-ring {{ off; }}
            shadow {{ off; }}
            {extra_layout}
        }}
        hotkey-overlay {{ skip-at-startup; }}
        animations {{ off; }}
        gestures {{
            {gestures}
        }}
        "#
    );
    Config::parse_mem(&text).unwrap()
}

fn setup_with_extra_layout(gestures: &str, extra_layout: &str) -> Fixture {
    let mut f = Fixture::with_config(config_for(gestures, extra_layout));
    f.add_output(1, (W, H));
    let _touch = f.niri().seat.add_touch();
    f
}

fn map_window(f: &mut Fixture, client: ClientId) -> (MappedId, WlSurface) {
    let w = f.client(client).create_window();
    let client_surface = w.surface.clone();
    w.set_title("edge-zone");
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

fn map_layer(
    f: &mut Fixture,
    client: ClientId,
    namespace: &str,
    rect: Rectangle<i32, Logical>,
) -> WlSurface {
    map_layer_on(f, client, namespace, rect, Layer::Overlay)
}

fn map_layer_on(
    f: &mut Fixture,
    client: ClientId,
    namespace: &str,
    rect: Rectangle<i32, Logical>,
    layer: Layer,
) -> WlSurface {
    let layer = f.client(client).create_layer(None, layer, namespace);
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Top | Anchor::Left),
        size: Some((rect.size.w as u32, rect.size.h as u32)),
        margin: Some(LayerMargin {
            top: rect.loc.y,
            left: rect.loc.x,
            ..Default::default()
        }),
        kb_interactivity: Some(KeyboardInteractivity::None),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(client);

    let layer = f.client(client).layer(&surface);
    layer.attach_new_buffer();
    layer.set_size(rect.size.w as u16, rect.size.h as u16);
    layer.ack_last_and_commit();
    f.double_roundtrip(client);
    surface
}

fn tile_pos_size(f: &mut Fixture, id: MappedId) -> (Point<f64, Logical>, Size<f64, Logical>) {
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

fn is_floating(f: &mut Fixture, id: MappedId) -> bool {
    let window = f.niri().find_window_by_id(id).unwrap();
    f.niri()
        .layout
        .active_workspace()
        .unwrap()
        .is_floating(&window)
}

fn focus_is(f: &mut Fixture, id: MappedId) -> bool {
    f.niri().layout.focus().is_some_and(|w| w.id() == id)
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

fn touch_cancel(f: &mut Fixture, time: u64) {
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchCancel {
            event: TestTouchCancelEvent {
                time: InputTime::from_micros(time),
                slot: slot(0),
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

fn client_touch_events(f: &mut Fixture, client: ClientId, surface: &WlSurface) -> Vec<TouchEvent> {
    f.double_roundtrip(client);
    let surface = f.client(client).state.surfaces.get_mut(surface).unwrap();
    let start = surface.touch_events_looked_at;
    surface.touch_events_looked_at = surface.touch_events_received.len();
    surface.touch_events_received[start..].to_vec()
}

fn has_down(events: &[TouchEvent]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, TouchEvent::Down { .. }))
}

fn has_up(events: &[TouchEvent]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, TouchEvent::Up { .. }))
}

fn bottom_center() -> Point<f64, Logical> {
    Point::from((f64::from(W) / 2., f64::from(H) - 1.))
}

fn bottom_boundary() -> Point<f64, Logical> {
    Point::from((f64::from(W) / 2., f64::from(H) - ZONE))
}

const BOTTOM_OVERVIEW: &str = r#"
    touchscreen-edge-zone-width 12
    touchscreen-edge-swipe {
        bottom { toggle-overview; }
    }
"#;

#[test]
fn explicit_width_boundary_is_passive_and_cancels_only_when_gesture_triggers() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let start = bottom_boundary();

    touch_down(&mut f, slot(0), start, 0);
    assert!(f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(!f.niri().touch_input_suspended);
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "boundary touch-down must reach the client until a gesture triggers: {events:?}"
    );
    assert!(focus_is(&mut f, id));

    touch_motion(&mut f, slot(0), start - Point::from((0., 20.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_some());
    assert!(f.niri().layout.is_overview_open());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "recognized bottom-edge gesture must cancel the client: {events:?}"
    );
    assert!(focus_is(&mut f, id));

    touch_up(&mut f, slot(0), 20_000);
    assert!(!f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(f.niri().touch_edge_zone_output.is_none());
    assert!(!f.niri().touch_input_suspended);
    assert!(!f.niri().seat.get_touch().unwrap().is_grabbed());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        !has_up(&events),
        "cancelled touch must not deliver an up: {events:?}"
    );

    if f.niri().layout.is_overview_open() {
        assert!(f.niri().layout.close_overview());
        f.niri_complete_animations();
    }
    let normal = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    touch_down(&mut f, slot(0), normal, 30_000);
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "normal touch must reach client: {events:?}"
    );
    touch_up(&mut f, slot(0), 40_000);
    let events = client_touch_events(&mut f, app, &surface);
    assert!(has_up(&events), "normal up must reach client: {events:?}");
}

#[test]
fn explicit_width_outside_zone_is_normal_and_not_old_48px() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    // 20px from the bottom: outside the explicit 12px zone, inside the legacy 48px zone.
    let start = Point::from((f64::from(W) / 2., f64::from(H) - 20.));

    touch_down(&mut f, slot(0), start, 0);
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "outside touch must reach client: {events:?}"
    );
    assert!(focus_is(&mut f, id));

    touch_motion(&mut f, slot(0), start - Point::from((0., 30.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_none());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Motion { .. })),
        "outside drag must reach client: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "legacy zone must not cancel outside touch: {events:?}"
    );

    touch_up(&mut f, slot(0), 20_000);
    let events = client_touch_events(&mut f, app, &surface);
    assert!(has_up(&events), "outside up must reach client: {events:?}");
    assert!(f.niri().touch_edge_overview_output.is_none());
}

#[test]
fn explicit_width_second_finger_cancels_edge_candidate_and_keeps_client_touches() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let start = bottom_center();

    touch_down(&mut f, slot(0), start, 0);
    assert!(f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "first down must reach client: {events:?}"
    );

    // A second finger cancels the edge candidate; two fingers stay below the
    // multi-finger swipe threshold, so both touches remain client-owned.
    touch_down(&mut f, slot(1), Point::from((200., 300.)), 1_000);
    assert!(!f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    assert!(!f.niri().touch_input_suspended);
    touch_motion(&mut f, slot(1), Point::from((120., 180.)), 3_000);
    touch_motion(&mut f, slot(0), start - Point::from((0., 30.)), 5_000);
    assert!(!f.niri().layout.is_overview_open());

    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "cancelled edge candidate must not cancel client touches: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Motion { .. })),
        "secondary finger motion must reach client: {events:?}"
    );

    touch_up(&mut f, slot(0), 6_000);
    touch_up(&mut f, slot(1), 8_000);
    assert!(!f.niri().layout.is_overview_open());
    assert!(!f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(has_up(&events), "touches must lift normally: {events:?}");
    assert!(focus_is(&mut f, id));

    let normal = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    touch_down(&mut f, slot(0), normal, 10_000);
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "post-cleanup touch must work: {events:?}"
    );
    touch_up(&mut f, slot(0), 11_000);
}

#[test]
fn explicit_width_cancel_ends_overview_once_and_cleans_edge_state() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let start = bottom_center();

    touch_down(&mut f, slot(0), start, 0);
    touch_motion(&mut f, slot(0), start - Point::from((0., 30.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_some());
    assert!(f.niri().layout.is_overview_open());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "overview takeover must cancel client touch: {events:?}"
    );

    touch_cancel(&mut f, 20_000);
    assert!(!f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(f.niri().touch_edge_zone_output.is_none());
    assert!(!f.niri().touch_input_suspended);
    assert!(f.niri().touch_swipe_tracker.slots().next().is_none());
    assert!(!f.niri().seat.get_touch().unwrap().is_grabbed());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TouchEvent::Up { .. })),
        "cancelled gesture must not synthesize an up: {events:?}"
    );
    assert!(focus_is(&mut f, id));

    if f.niri().layout.is_overview_open() {
        assert!(f.niri().layout.close_overview());
        f.niri_complete_animations();
    }
    let normal = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    touch_down(&mut f, slot(0), normal, 30_000);
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "cancel must leave touch working: {events:?}"
    );
    touch_up(&mut f, slot(0), 40_000);
}

#[test]
fn explicit_width_discrete_action_triggers_once_and_swallows_until_up() {
    let mut f = setup_with(
        r#"
        touchscreen-edge-zone-width 12
        touchscreen-edge-swipe {
            continuous-overview false
            top { toggle-window-floating; }
        }
        "#,
    );
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let start = Point::from((f64::from(W) / 2., 5.));

    touch_down(&mut f, slot(0), start, 0);
    assert!(f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    assert!(!is_floating(&mut f, id));
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "down must reach client before trigger: {events:?}"
    );

    touch_motion(
        &mut f,
        slot(0),
        Point::from((f64::from(W) / 2., 50.)),
        10_000,
    );
    assert!(is_floating(&mut f, id), "top swipe must fire bound action");
    assert!(focus_is(&mut f, id));
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "triggered top action must cancel client touch: {events:?}"
    );

    // Extra motion is swallowed and cannot fire the action a second time.
    touch_motion(
        &mut f,
        slot(0),
        Point::from((f64::from(W) / 2., 200.)),
        20_000,
    );
    assert!(is_floating(&mut f, id), "action must not repeat");
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events.is_empty(),
        "post-trigger motion must stay swallowed: {events:?}"
    );

    touch_up(&mut f, slot(0), 30_000);
    assert!(!f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events.is_empty(),
        "post-trigger up must stay swallowed: {events:?}"
    );
}

#[test]
fn explicit_width_bound_corner_wins_and_unbound_corner_falls_back_to_edge() {
    // Bound top-left corner wins over the bound top edge.
    let mut f = setup_with(
        r#"
        touchscreen-edge-zone-width 12
        touchscreen-edge-swipe {
            continuous-overview false
            top { toggle-overview; }
        }
        touchscreen-corner-swipe {
            top-left { toggle-window-floating; }
        }
        "#,
    );
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    touch_down(&mut f, slot(0), Point::from((3., 3.)), 0);
    let events = client_touch_events(&mut f, app, &surface);
    assert!(has_down(&events));
    touch_motion(&mut f, slot(0), Point::from((35., 35.)), 10_000);
    assert!(is_floating(&mut f, id), "bound corner must win");
    assert!(
        !f.niri().layout.is_overview_open(),
        "top edge action must not also fire"
    );
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "rooted corner must cancel client: {events:?}"
    );
    touch_up(&mut f, slot(0), 20_000);

    // Unbound top-left corner falls back to the only effective adjacent edge (top).
    let mut f = setup_with(
        r#"
        touchscreen-edge-zone-width 12
        touchscreen-edge-swipe {
            continuous-overview false
            top { toggle-window-floating; }
        }
        "#,
    );
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    touch_down(&mut f, slot(0), Point::from((3., 3.)), 0);
    let events = client_touch_events(&mut f, app, &surface);
    assert!(has_down(&events));
    touch_motion(&mut f, slot(0), Point::from((3., 50.)), 10_000);
    assert!(is_floating(&mut f, id), "unbound corner must not be dead");
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "fallback top edge must cancel client: {events:?}"
    );
    touch_up(&mut f, slot(0), 20_000);
}

#[test]
fn bound_corner_competes_with_virtual_keyboard_layer_but_normal_keys_stay_with_keyboard() {
    let mut f = setup_with(
        r#"
        touchscreen-corner-swipe {
            bottom-right { toggle-overview; }
        }
        "#,
    );
    let app = f.add_client();
    let (id, _app_surface) = map_window(&mut f, app);
    let keyboard_client = f.add_client();
    let keyboard_surface = map_layer(
        &mut f,
        keyboard_client,
        "dms:plugins:virtualKeyboard",
        Rectangle::new(Point::from((0, 0)), (W as i32, H as i32).into()),
    );
    f.niri_complete_animations();

    // A bound bottom-right corner swipe must be able to compete with the Dux virtual
    // keyboard layer covering the bottom-right screen corner.
    let start = Point::from((f64::from(W) - 3., f64::from(H) - 3.));
    touch_down(&mut f, slot(0), start, 0);
    assert!(
        f.niri().touch_edge_swipe_tracker.has_legacy_tracked(),
        "bound corner must arm alongside the keyboard layer"
    );
    touch_motion(
        &mut f,
        slot(0),
        Point::from((f64::from(W) - 30., f64::from(H) - 30.)),
        10_000,
    );
    assert!(
        f.niri().layout.is_overview_open(),
        "bound corner action must fire even with virtualKeyboard underneath"
    );
    let events = client_touch_events(&mut f, keyboard_client, &keyboard_surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "corner takeover must cancel the keyboard touch: {events:?}"
    );
    touch_up(&mut f, slot(0), 20_000);
    assert!(!f.niri().touch_edge_swipe_tracker.has_legacy_tracked());

    assert!(f.niri().layout.close_overview());
    f.niri_complete_animations();

    // Normal keyboard touches outside the corner zone still go to the keyboard.
    let key = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    touch_down(&mut f, slot(0), key, 30_000);
    let events = client_touch_events(&mut f, keyboard_client, &keyboard_surface);
    assert!(
        has_down(&events),
        "normal virtual keyboard key must receive touch down: {events:?}"
    );
    touch_up(&mut f, slot(0), 40_000);
    let events = client_touch_events(&mut f, keyboard_client, &keyboard_surface);
    assert!(
        has_up(&events),
        "normal virtual keyboard key must receive touch up: {events:?}"
    );
    assert!(!f.niri().layout.is_overview_open());
    assert!(focus_is(&mut f, id));
}

#[test]
fn unbound_corner_and_virtual_keyboard_taps_pass_through() {
    let mut f = setup_with(
        r#"
        touchscreen-corner-swipe {
            top-left { toggle-overview; }
        }
        "#,
    );
    let app = f.add_client();
    let (id, _app_surface) = map_window(&mut f, app);
    let keyboard_client = f.add_client();
    let keyboard_surface = map_layer(
        &mut f,
        keyboard_client,
        "dms:plugins:virtualKeyboard",
        Rectangle::new(Point::from((0, 0)), (W as i32, H as i32).into()),
    );
    f.niri_complete_animations();

    // An unbound bottom-right corner tap (no movement) must pass to the keyboard.
    let corner = Point::from((f64::from(W) - 3., f64::from(H) - 3.));
    touch_down(&mut f, slot(0), corner, 0);
    let events = client_touch_events(&mut f, keyboard_client, &keyboard_surface);
    assert!(
        has_down(&events),
        "keyboard must receive touch down on an unbound corner tap: {events:?}"
    );
    touch_up(&mut f, slot(0), 10_000);
    let events = client_touch_events(&mut f, keyboard_client, &keyboard_surface);
    assert!(
        has_up(&events),
        "keyboard must receive touch up on an unbound corner tap: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "unbound corner tap must not cancel keyboard touch: {events:?}"
    );
    assert!(!f.niri().layout.is_overview_open());

    // A normal center key tap also stays with the keyboard.
    let key = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    touch_down(&mut f, slot(0), key, 20_000);
    let events = client_touch_events(&mut f, keyboard_client, &keyboard_surface);
    assert!(
        has_down(&events),
        "key down must reach keyboard: {events:?}"
    );
    touch_up(&mut f, slot(0), 30_000);
    let events = client_touch_events(&mut f, keyboard_client, &keyboard_surface);
    assert!(has_up(&events), "key up must reach keyboard: {events:?}");
    assert!(!f.niri().layout.is_overview_open());
    assert!(focus_is(&mut f, id));
}

#[test]
fn bound_corner_competes_with_arbitrary_overlay_layers() {
    let mut f = setup_with(
        r#"
        touchscreen-corner-swipe {
            bottom-right { toggle-overview; }
        }
        "#,
    );
    let app = f.add_client();
    let (id, _app_surface) = map_window(&mut f, app);
    let layer_client = f.add_client();
    let layer_surface = map_layer(
        &mut f,
        layer_client,
        "test-overlay",
        Rectangle::new(Point::from((0, 0)), (W as i32, H as i32).into()),
    );
    f.niri_complete_animations();

    let start = Point::from((f64::from(W) - 3., f64::from(H) - 3.));
    touch_down(&mut f, slot(0), start, 0);
    assert!(
        f.niri().touch_edge_swipe_tracker.has_legacy_tracked(),
        "edge hot zone must compete above arbitrary overlay layers"
    );
    let events = client_touch_events(&mut f, layer_client, &layer_surface);
    assert!(
        has_down(&events),
        "layer still receives touch down: {events:?}"
    );
    touch_motion(
        &mut f,
        slot(0),
        Point::from((f64::from(W) - 30., f64::from(H) - 30.)),
        10_000,
    );
    assert!(f.niri().layout.is_overview_open());
    let events = client_touch_events(&mut f, layer_client, &layer_surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "recognized corner must cancel overlay touch: {events:?}"
    );
    touch_up(&mut f, slot(0), 20_000);
    assert!(focus_is(&mut f, id));
}

#[test]
fn edge_hot_zone_competes_above_overlay_layer_but_tap_still_passes() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, _app_surface) = map_window(&mut f, app);
    let layer_client = f.add_client();
    let layer_surface = map_layer(
        &mut f,
        layer_client,
        "test-overlay",
        Rectangle::new(Point::from((0, 0)), (W as i32, H as i32).into()),
    );
    f.niri_complete_animations();

    // A full-width dock hot zone exists, and a layer covers the bottom edge, but
    // the compositor hot zone still competes; a short tap is left with the layer.
    let owner = Rc::new(());
    let output_name = f.niri_output(1).name();
    f.niri().set_dock_edge_zones(
        &owner,
        vec![DockEdgeZone {
            output: output_name,
            edge: DockEdge::Bottom,
            start: 0.,
            end: f64::from(W),
            height: None,
        }],
    );

    let start = bottom_center();
    touch_down(&mut f, slot(0), start, 0);
    assert!(f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    let events = client_touch_events(&mut f, layer_client, &layer_surface);
    assert!(
        has_down(&events),
        "overlay layer must still receive touch down: {events:?}"
    );
    assert!(focus_is(&mut f, id));
    touch_up(&mut f, slot(0), 1_000);
    let events = client_touch_events(&mut f, layer_client, &layer_surface);
    assert!(
        has_up(&events),
        "tap up must reach overlay layer: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "short tap must not be cancelled: {events:?}"
    );
    assert!(!f.niri().layout.is_overview_open());

    // A real bottom-edge swipe over the same layer triggers and cancels the layer.
    touch_down(&mut f, slot(0), start, 10_000);
    let events = client_touch_events(&mut f, layer_client, &layer_surface);
    assert!(has_down(&events));
    touch_motion(&mut f, slot(0), start - Point::from((0., 20.)), 20_000);
    assert!(f.niri().touch_edge_overview_output.is_some());
    assert!(f.niri().layout.is_overview_open());
    let events = client_touch_events(&mut f, layer_client, &layer_surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "edge swipe takeover must cancel overlay layer: {events:?}"
    );
    touch_up(&mut f, slot(0), 30_000);
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(focus_is(&mut f, id));
}

#[test]
fn explicit_width_bottom_competes_passively_where_no_layer_surface_covers() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let layer_client = f.add_client();
    // A layer that stops above the bottom edge does not interact with the edge touch.
    let layer_surface = map_layer(
        &mut f,
        layer_client,
        "test-overlay-top",
        Rectangle::new(Point::from((0, 0)), ((W / 2) as i32, (H / 2) as i32).into()),
    );
    f.niri_complete_animations();

    let start = bottom_center();
    touch_down(&mut f, slot(0), start, 0);
    assert!(f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "down must reach window until gesture: {events:?}"
    );
    assert!(client_touch_events(&mut f, layer_client, &layer_surface).is_empty());

    touch_motion(&mut f, slot(0), start - Point::from((0., 20.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_some());
    assert!(f.niri().layout.is_overview_open());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "gesture must cancel the client: {events:?}"
    );
    assert!(client_touch_events(&mut f, layer_client, &layer_surface).is_empty());
    touch_up(&mut f, slot(0), 20_000);
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(focus_is(&mut f, id));
}

#[test]
fn bound_corner_gesture_beats_corner_resize_grip() {
    let mut f = setup_with_extra_layout(
        r#"
        touchscreen-edge-zone-width 12
        touchscreen-edge-swipe {
            continuous-overview false
            bottom { toggle-overview; }
        }
        touchscreen-corner-swipe {
            bottom-left { toggle-overview; }
        }
        "#,
        "touch-resize-handles",
    );
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let (pos, size) = tile_pos_size(&mut f, id);
    let (_, grip_rect) = ResizeHandle::grip_rects(size, 0.)
        .into_iter()
        .find(|(handle, _)| *handle == ResizeHandle::BottomLeft)
        .unwrap();
    let start = pos
        + Point::from((
            grip_rect.loc.x + grip_rect.size.w / 2.,
            grip_rect.loc.y + grip_rect.size.h / 2.,
        ));
    assert!(start.y >= f64::from(H) - ZONE);
    let before = size.w;

    touch_down(&mut f, slot(0), start, 0);
    assert!(f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "down must reach window before trigger: {events:?}"
    );

    // A recognized diagonal corner gesture must beat the resize grip candidate.
    touch_motion(&mut f, slot(0), start + Point::from((30., -30.)), 10_000);
    assert!(f.niri().layout.is_overview_open());
    let (_, after_size) = tile_pos_size(&mut f, id);
    assert_eq!(
        after_size.w, before,
        "corner gesture must win over resize grip"
    );
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "corner gesture must cancel the client touch: {events:?}"
    );

    touch_up(&mut f, slot(0), 20_000);
    assert!(!f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
}

#[test]
fn explicit_zero_disables_edges_but_keeps_multi_finger_gesture() {
    let mut f = setup_with(
        r#"
        touchscreen-edge-zone-width 0
        touchscreen-edge-swipe {
            bottom { toggle-overview; }
        }
        touchscreen-swipe {
            tap { toggle-window-floating; }
        }
        "#,
    );
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);

    // Edge/corner recognition is disabled; touch goes straight through.
    let start = bottom_center();
    touch_down(&mut f, slot(0), start, 0);
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(has_down(&events), "width 0 must not reserve: {events:?}");
    touch_motion(&mut f, slot(0), start - Point::from((0., 30.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_none());
    touch_up(&mut f, slot(0), 20_000);
    assert!(!is_floating(&mut f, id));

    // Three-finger tap still works (multi-finger tracker unaffected); the
    // configurable tap action is ignored by the fixed gesture table and
    // maximizes the focused column instead.
    let before_tap = {
        let (_, size) = tile_pos_size(&mut f, id);
        size.w
    };
    let center = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    touch_down(&mut f, slot(0), center, 30_000);
    touch_down(&mut f, slot(1), center + Point::from((20., 0.)), 31_000);
    touch_down(&mut f, slot(2), center + Point::from((40., 0.)), 32_000);
    touch_up(&mut f, slot(0), 40_000);
    touch_up(&mut f, slot(1), 41_000);
    touch_up(&mut f, slot(2), 42_000);
    let after_tap = {
        let (_, size) = tile_pos_size(&mut f, id);
        size.w
    };
    assert!(
        after_tap != before_tap,
        "three-finger tap must toggle maximize with fixed gestures: {before_tap} -> {after_tap}"
    );
    assert!(!is_floating(&mut f, id));
}

#[test]
fn missing_width_preserves_legacy_passive_48px_behavior() {
    let mut f = setup_with(
        r#"
        touchscreen-edge-swipe {
            bottom { toggle-overview; }
        }
        "#,
    );
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let start = Point::from((f64::from(W) / 2., f64::from(H) - 20.));

    // Legacy KDL: touch is delivered until the old 10px continuous trigger fires, then the
    // client is cancelled and Overview starts.
    touch_down(&mut f, slot(0), start, 0);
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "legacy touch down must reach client: {events:?}"
    );
    touch_motion(&mut f, slot(0), start - Point::from((0., 20.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_some());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "legacy takeover must cancel client touch: {events:?}"
    );
    touch_up(&mut f, slot(0), 20_000);
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(focus_is(&mut f, id));
}

#[test]
fn explicit_width_does_not_cross_lock_or_wake_touch() {
    // Locked/locking session: explicit hot zone must not reserve or steal touches.
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let locker = f.add_client();
    let c = f.client(locker);
    let _lock = c
        .state
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&c.qh, ());
    f.double_roundtrip(locker);
    assert!(f.niri().is_locking_or_locked());

    let start = bottom_center();
    touch_down(&mut f, slot(0), start, 0);
    assert!(
        !f.niri().touch_edge_swipe_tracker.exclusive_active(),
        "exclusive hot zone must not cross lock/locking"
    );
    touch_motion(&mut f, slot(0), start - Point::from((0., 30.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_none());
    touch_up(&mut f, slot(0), 20_000);
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "locked touch must not be taken over by edge gesture: {events:?}"
    );
    assert!(focus_is(&mut f, id));

    // A touch that wakes inactive monitors is delivered normally rather than reserved.
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    assert!(f.niri().monitors_active);
    f.niri().monitors_active = false;
    let start = bottom_center();
    touch_down(&mut f, slot(0), start, 0);
    assert!(
        !f.niri().touch_edge_swipe_tracker.exclusive_active(),
        "wake touch must not be reserved by edge hot zone"
    );
    assert!(f.niri().monitors_active);
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "wake touch must reach client: {events:?}"
    );
    touch_up(&mut f, slot(0), 20_000);
    assert!(focus_is(&mut f, id));
}

fn progress_phases(rx: &async_channel::Receiver<Event>) -> Vec<EdgeGesturePhase> {
    let mut phases = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let Event::EdgeGestureProgress { phase, .. } = event {
            phases.push(phase);
        }
    }
    phases
}

#[test]
fn explicit_width_config_hot_reload_locks_started_gesture_and_applies_to_next() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let start = bottom_center();

    touch_down(&mut f, slot(0), start, 0);
    assert!(f.niri().touch_edge_swipe_tracker.has_legacy_tracked());

    // Hot-reload to a disabled width and a different action while the stroke is active.
    let reloaded = config_for(
        r#"
        touchscreen-edge-zone-width 0
        touchscreen-edge-swipe {
            bottom { toggle-window-floating; }
        }
        "#,
        "",
    );
    f.niri_state().reload_config(Ok(reloaded));

    // The started stroke keeps its locked width/mode/continuous decision.
    touch_motion(&mut f, slot(0), start - Point::from((0., 30.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_some());
    assert!(f.niri().layout.is_overview_open());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "locked stroke must cancel client: {events:?}"
    );
    touch_up(&mut f, slot(0), 20_000);
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(focus_is(&mut f, id));
    if f.niri().layout.is_overview_open() {
        assert!(f.niri().layout.close_overview());
        f.niri_complete_animations();
    }

    // The next touch uses the reloaded width 0: no edge reservation, normal delivery.
    touch_down(&mut f, slot(0), start, 30_000);
    assert!(!f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        has_down(&events),
        "reloaded width 0 must allow touch: {events:?}"
    );
    touch_up(&mut f, slot(0), 40_000);
}

#[test]
fn explicit_width_locks_discrete_action_snapshot_across_config_reload() {
    let mut f = setup_with(
        r#"
        touchscreen-edge-zone-width 12
        touchscreen-edge-swipe {
            continuous-overview false
            top { toggle-window-floating; }
        }
        "#,
    );
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let start = Point::from((f64::from(W) / 2., 5.));

    touch_down(&mut f, slot(0), start, 0);
    assert!(f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(has_down(&events));
    let reloaded = config_for(
        r#"
        touchscreen-edge-zone-width 0
        touchscreen-edge-swipe {
            continuous-overview false
            top { toggle-overview; }
        }
        "#,
        "",
    );
    f.niri_state().reload_config(Ok(reloaded));

    touch_motion(
        &mut f,
        slot(0),
        Point::from((f64::from(W) / 2., 50.)),
        10_000,
    );
    assert!(
        is_floating(&mut f, id),
        "started stroke must keep its locked action"
    );
    assert!(
        !f.niri().layout.is_overview_open(),
        "reloaded action must not run"
    );
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "locked action must cancel client: {events:?}"
    );
    touch_up(&mut f, slot(0), 20_000);
    assert!(!f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
}

#[test]
fn continuous_overview_gate_abort_emits_one_end_and_keeps_swallowing() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let server = IpcServer::start(&f.niri().event_loop, None).unwrap();
    let rx = server.test_event_subscription();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let start = bottom_center();

    touch_down(&mut f, slot(0), start, 0);
    touch_motion(&mut f, slot(0), start - Point::from((0., 30.)), 10_000);
    assert_eq!(progress_phases(&rx), vec![EdgeGesturePhase::Begin]);
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "overview takeover must cancel client: {events:?}"
    );

    // A security/lock gate change mid-stroke aborts and settles once.
    let locker = f.add_client();
    let c = f.client(locker);
    let _lock = c
        .state
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&c.qh, ());
    f.double_roundtrip(locker);
    assert!(f.niri().is_locking_or_locked());
    touch_motion(&mut f, slot(0), start - Point::from((0., 40.)), 20_000);
    assert_eq!(progress_phases(&rx), vec![EdgeGesturePhase::End]);
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(!f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    assert!(f.niri().seat.get_touch().unwrap().is_grabbed());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events.is_empty(),
        "aborted stroke must stay swallowed: {events:?}"
    );

    touch_up(&mut f, slot(0), 30_000);
    assert!(progress_phases(&rx).is_empty(), "no duplicate End");
    assert!(!f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    assert!(!f.niri().seat.get_touch().unwrap().is_grabbed());
    assert!(!has_up(&client_touch_events(&mut f, app, &surface)));
    assert!(focus_is(&mut f, id));
}

fn edge_gesture_hints(rx: &async_channel::Receiver<Event>) -> Vec<(String, DockEdge, String)> {
    let mut hints = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let Event::EdgeGestureHint { output, zone, hint } = event {
            hints.push((output, zone, hint));
        }
    }
    hints
}

fn swipe_down_from_top(
    f: &mut Fixture,
    client: ClientId,
    surface: &WlSurface,
    x: f64,
    time: u64,
) -> Vec<TouchEvent> {
    let start = Point::from((x, 3.));
    touch_down(f, slot(0), start, time);
    touch_motion(f, slot(0), Point::from((x, 60.)), time + 10_000);
    let events = client_touch_events(f, client, surface);
    touch_up(f, slot(0), time + 20_000);
    events
}

#[test]
fn fullscreen_top_edge_double_swipe_confirms_and_reveals_with_2s_window() {
    let mut f = setup_with("");
    let server = IpcServer::start(&f.niri().event_loop, None).unwrap();
    let rx = server.test_event_subscription();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let output = f.niri_output(1).name();

    // Non-fullscreen: the top edge stays inert and never arms or emits hints.
    let events = swipe_down_from_top(&mut f, app, &surface, f64::from(W) / 4., 0);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "non-fullscreen top swipe must not be taken over: {events:?}"
    );
    assert!(edge_gesture_hints(&rx).is_empty());
    assert!(f.niri().fullscreen_top_bar_armed.is_none());

    // Fullscreen: the first swipe confirms (does not spawn panels); the second swipe
    // within 2s asks Dux to reveal the top bar for 5 seconds.
    let window_id = f.niri().layout.windows().next().unwrap().1.window.clone();
    f.niri().layout.toggle_fullscreen(&window_id);
    assert!(f.niri().layout.focused_window_is_fullscreen());

    let events = swipe_down_from_top(&mut f, app, &surface, f64::from(W) / 4., 100_000);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "first top swipe must swallow the client touch: {events:?}"
    );
    assert_eq!(
        edge_gesture_hints(&rx),
        vec![(
            output.clone(),
            DockEdge::Top,
            "fullscreen-bar-confirm".into()
        )]
    );
    assert!(f.niri().fullscreen_top_bar_armed.is_some());

    // Left/right halves no longer matter: swipe the other half for the reveal.
    let events = swipe_down_from_top(&mut f, app, &surface, f64::from(W) * 3. / 4., 200_000);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "second top swipe must swallow the client touch: {events:?}"
    );
    assert_eq!(
        edge_gesture_hints(&rx),
        vec![(
            output.clone(),
            DockEdge::Top,
            "fullscreen-bar-reveal".into()
        )]
    );
    assert!(f.niri().fullscreen_top_bar_armed.is_none());

    // The reveal consumes the armed window; the next swipe starts a fresh pair.
    let _ = swipe_down_from_top(&mut f, app, &surface, f64::from(W) / 4., 300_000);
    assert_eq!(
        edge_gesture_hints(&rx),
        vec![(
            output.clone(),
            DockEdge::Top,
            "fullscreen-bar-confirm".into()
        )]
    );
    assert!(f.niri().fullscreen_top_bar_armed.is_some());

    // An expired arm re-arms as a fresh first swipe instead of revealing.
    let (armed_output, _) = f.niri().fullscreen_top_bar_armed.clone().unwrap();
    f.niri().fullscreen_top_bar_armed =
        Some((armed_output, Instant::now() - Duration::from_millis(2001)));
    let _ = swipe_down_from_top(&mut f, app, &surface, f64::from(W) / 4., 400_000);
    assert_eq!(
        edge_gesture_hints(&rx),
        vec![(
            output.clone(),
            DockEdge::Top,
            "fullscreen-bar-confirm".into()
        )]
    );
    let (_, armed_at) = f.niri().fullscreen_top_bar_armed.clone().unwrap();
    assert!(armed_at.elapsed() < Duration::from_millis(1000));

    // And the next swipe within the new window reveals.
    let _ = swipe_down_from_top(&mut f, app, &surface, f64::from(W) / 4., 500_000);
    assert_eq!(
        edge_gesture_hints(&rx),
        vec![(output, DockEdge::Top, "fullscreen-bar-reveal".into())]
    );
    assert!(f.niri().fullscreen_top_bar_armed.is_none());
    assert!(!f.niri().layout.is_overview_open());
    assert!(focus_is(&mut f, id));
}

#[test]
fn continuous_overview_begin_has_exactly_one_end_on_up_cancel_and_legacy_cancel() {
    // Explicit-width exclusive path: normal lift.
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let server = IpcServer::start(&f.niri().event_loop, None).unwrap();
    let rx = server.test_event_subscription();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();
    let app = f.add_client();
    let (_id, _surface) = map_window(&mut f, app);

    let start = bottom_center();
    touch_down(&mut f, slot(0), start, 0);
    touch_motion(&mut f, slot(0), start - Point::from((0., 30.)), 10_000);
    assert_eq!(progress_phases(&rx), vec![EdgeGesturePhase::Begin]);
    touch_up(&mut f, slot(0), 20_000);
    assert_eq!(progress_phases(&rx), vec![EdgeGesturePhase::End]);
    assert!(progress_phases(&rx).is_empty());

    // Explicit-width exclusive path: hardware cancel.
    touch_down(&mut f, slot(0), start, 30_000);
    touch_motion(&mut f, slot(0), start - Point::from((0., 30.)), 40_000);
    assert_eq!(progress_phases(&rx), vec![EdgeGesturePhase::Begin]);
    touch_cancel(&mut f, 50_000);
    assert_eq!(progress_phases(&rx), vec![EdgeGesturePhase::End]);
    assert!(progress_phases(&rx).is_empty());

    // Legacy (missing width) path: hardware cancel must also settle and End once.
    let mut f = setup_with(
        r#"
        touchscreen-edge-swipe {
            bottom { toggle-overview; }
        }
        "#,
    );
    let server = IpcServer::start(&f.niri().event_loop, None).unwrap();
    let rx = server.test_event_subscription();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();
    let app = f.add_client();
    let (_id, _surface) = map_window(&mut f, app);

    let start = Point::from((f64::from(W) / 2., f64::from(H) - 20.));
    touch_down(&mut f, slot(0), start, 0);
    touch_motion(&mut f, slot(0), start - Point::from((0., 20.)), 10_000);
    assert_eq!(progress_phases(&rx), vec![EdgeGesturePhase::Begin]);
    touch_cancel(&mut f, 20_000);
    assert_eq!(progress_phases(&rx), vec![EdgeGesturePhase::End]);
    assert!(progress_phases(&rx).is_empty());
}

#[test]
fn bar_and_dock_taps_pass_through_to_layers() {
    let mut f = setup_with("");
    let app = f.add_client();
    let (id, _app_surface) = map_window(&mut f, app);
    let bar_client = f.add_client();
    let bar_surface = map_layer_on(
        &mut f,
        bar_client,
        "dms:bar",
        Rectangle::new(Point::from((0, 0)), (W as i32, 48).into()),
        Layer::Top,
    );
    let dock_client = f.add_client();
    let dock_surface = map_layer_on(
        &mut f,
        dock_client,
        "dms:dock",
        Rectangle::new(Point::from((0, (H - 48) as i32)), (W as i32, 48).into()),
        Layer::Top,
    );
    f.niri_complete_animations();

    // Tap the top bar center: the touch must reach Dux and never be cancelled.
    let bar_point = Point::from((f64::from(W) / 2., 10.));
    touch_down(&mut f, slot(0), bar_point, 0);
    let events = client_touch_events(&mut f, bar_client, &bar_surface);
    assert!(has_down(&events), "bar tap must receive down: {events:?}");
    touch_up(&mut f, slot(0), 10_000);
    let events = client_touch_events(&mut f, bar_client, &bar_surface);
    assert!(has_up(&events), "bar tap must receive up: {events:?}");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "bar tap must not be cancelled: {events:?}"
    );
    assert!(!f.niri().layout.is_overview_open());

    // Tap a bottom dock icon (inside the bottom edge hot zone): goes to Dux.
    let dock_point = Point::from((f64::from(W) / 2., f64::from(H) - 10.));
    touch_down(&mut f, slot(0), dock_point, 20_000);
    assert!(
        f.niri().touch_edge_swipe_tracker.has_legacy_tracked(),
        "bottom hot zone competes while the touch is still pending"
    );
    let events = client_touch_events(&mut f, dock_client, &dock_surface);
    assert!(has_down(&events), "dock tap must receive down: {events:?}");
    touch_up(&mut f, slot(0), 30_000);
    let events = client_touch_events(&mut f, dock_client, &dock_surface);
    assert!(has_up(&events), "dock tap must receive up: {events:?}");
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "dock tap must not be cancelled: {events:?}"
    );
    assert!(!f.niri().layout.is_overview_open());
    assert!(focus_is(&mut f, id));
}

#[test]
fn edge_and_corner_swipes_starting_on_bar_and_dock_still_trigger() {
    let mut f = setup_with(
        r#"
        touchscreen-corner-swipe {
            top-right { toggle-overview; }
            bottom-left { toggle-overview; }
        }
        "#,
    );
    let app = f.add_client();
    let (id, _app_surface) = map_window(&mut f, app);
    let bar_client = f.add_client();
    let bar_surface = map_layer_on(
        &mut f,
        bar_client,
        "dms:bar",
        Rectangle::new(Point::from((0, 0)), (W as i32, 48).into()),
        Layer::Top,
    );
    let dock_client = f.add_client();
    let dock_surface = map_layer_on(
        &mut f,
        dock_client,
        "dms:dock",
        Rectangle::new(Point::from((0, (H - 48) as i32)), (W as i32, 48).into()),
        Layer::Top,
    );
    f.niri_complete_animations();

    // Left edge swipe starting on the bar layer must still scroll columns.
    let left = Point::from((5., 10.));
    touch_down(&mut f, slot(0), left, 0);
    assert!(f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    let events = client_touch_events(&mut f, bar_client, &bar_surface);
    assert!(has_down(&events));
    touch_motion(&mut f, slot(0), left + Point::from((30., 0.)), 10_000);
    assert!(f.niri().touch_edge_swipe_tracker.active_edge_scroll());
    let events = client_touch_events(&mut f, bar_client, &bar_surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "left edge gesture must cancel bar touch: {events:?}"
    );
    touch_up(&mut f, slot(0), 20_000);

    // Right edge swipe starting on the dock layer must also scroll columns.
    let right = Point::from((f64::from(W) - 5., f64::from(H) - 10.));
    touch_down(&mut f, slot(0), right, 30_000);
    let events = client_touch_events(&mut f, dock_client, &dock_surface);
    assert!(has_down(&events));
    touch_motion(&mut f, slot(0), right - Point::from((30., 0.)), 40_000);
    assert!(f.niri().touch_edge_swipe_tracker.active_edge_scroll());
    let events = client_touch_events(&mut f, dock_client, &dock_surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "right edge gesture must cancel dock touch: {events:?}"
    );
    touch_up(&mut f, slot(0), 50_000);

    // Top-right corner swipe starting on the bar must trigger its bound corner action.
    let top_right = Point::from((f64::from(W) - 3., 3.));
    touch_down(&mut f, slot(0), top_right, 60_000);
    let events = client_touch_events(&mut f, bar_client, &bar_surface);
    assert!(has_down(&events));
    touch_motion(
        &mut f,
        slot(0),
        Point::from((f64::from(W) - 30., 30.)),
        70_000,
    );
    assert!(f.niri().layout.is_overview_open());
    let events = client_touch_events(&mut f, bar_client, &bar_surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "top-right corner must cancel bar touch: {events:?}"
    );
    touch_up(&mut f, slot(0), 80_000);
    assert!(f.niri().layout.close_overview());
    f.niri_complete_animations();

    // Bottom-left corner swipe starting on the dock must trigger its bound action.
    let bottom_left = Point::from((3., f64::from(H) - 3.));
    touch_down(&mut f, slot(0), bottom_left, 90_000);
    let events = client_touch_events(&mut f, dock_client, &dock_surface);
    assert!(has_down(&events));
    touch_motion(
        &mut f,
        slot(0),
        Point::from((30., f64::from(H) - 30.)),
        100_000,
    );
    assert!(f.niri().layout.is_overview_open());
    let events = client_touch_events(&mut f, dock_client, &dock_surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "bottom-left corner must cancel dock touch: {events:?}"
    );
    touch_up(&mut f, slot(0), 110_000);
    assert!(focus_is(&mut f, id));
}

#[test]
fn transfer_shelf_panel_owns_left_right_edges_but_top_edge_still_competes() {
    let mut f = setup_with("");
    let app = f.add_client();
    let (id, _app_surface) = map_window(&mut f, app);
    let shelf_client = f.add_client();
    let shelf_surface = map_layer(
        &mut f,
        shelf_client,
        "dms-transferShelf-panel",
        Rectangle::new(Point::from((0, 0)), (W as i32, H as i32).into()),
    );
    f.niri_complete_animations();

    // Right/left edge touches landing on the Transfer Shelf panel are kept by the
    // layer (card + drag handle share one namespace in current Dux).
    for (time, start, end) in [
        (
            0,
            Point::from((f64::from(W) - 3., f64::from(H) / 2.)),
            Point::from((f64::from(W) - 35., f64::from(H) / 2.)),
        ),
        (
            20_000,
            Point::from((3., f64::from(H) / 2.)),
            Point::from((35., f64::from(H) / 2.)),
        ),
    ] {
        touch_down(&mut f, slot(0), start, time);
        assert!(
            !f.niri().touch_edge_swipe_tracker.has_legacy_tracked(),
            "transferShelf panel must keep left/right edge touches"
        );
        let events = client_touch_events(&mut f, shelf_client, &shelf_surface);
        assert!(
            has_down(&events),
            "shelf layer must receive down: {events:?}"
        );
        touch_motion(&mut f, slot(0), end, time + 10_000);
        let events = client_touch_events(&mut f, shelf_client, &shelf_surface);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, TouchEvent::Cancel)),
            "shelf left/right drag must not be cancelled: {events:?}"
        );
        touch_up(&mut f, slot(0), time + 20_000);
        let events = client_touch_events(&mut f, shelf_client, &shelf_surface);
        assert!(has_up(&events), "shelf layer must receive up: {events:?}");
    }

    // Fullscreen top edge center is not in the left/right exception: the double-swipe
    // top-bar hint still competes over the same full-output panel layer.
    let window_id = f.niri().layout.windows().next().unwrap().1.window.clone();
    f.niri().layout.toggle_fullscreen(&window_id);
    assert!(f.niri().layout.focused_window_is_fullscreen());
    let start = Point::from((f64::from(W) / 2., 3.));
    touch_down(&mut f, slot(0), start, 60_000);
    assert!(f.niri().touch_edge_swipe_tracker.has_legacy_tracked());
    let events = client_touch_events(&mut f, shelf_client, &shelf_surface);
    assert!(has_down(&events));
    touch_motion(
        &mut f,
        slot(0),
        Point::from((f64::from(W) / 2., 60.)),
        70_000,
    );
    assert!(f.niri().fullscreen_top_bar_armed.is_some());
    let events = client_touch_events(&mut f, shelf_client, &shelf_surface);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "top edge takeover must cancel shelf layer: {events:?}"
    );
    touch_up(&mut f, slot(0), 80_000);
    assert!(focus_is(&mut f, id));
}

#[derive(Debug, Clone, PartialEq)]
struct PillEvent {
    output: String,
    kind: String,
    phase: String,
    progress: f64,
}

fn drain_pill_events(rx: &async_channel::Receiver<Event>) -> (Vec<PillEvent>, bool) {
    let mut pills = Vec::new();
    let mut reveal = false;
    while let Ok(event) = rx.try_recv() {
        match event {
            Event::DockPillGesture {
                output,
                kind,
                phase,
                progress,
            } => pills.push(PillEvent {
                output,
                kind,
                phase,
                progress,
            }),
            Event::DockRevealRequested { .. } => reveal = true,
            _ => {}
        }
    }
    (pills, reveal)
}

fn dispatch_niri_timers(f: &mut Fixture) {
    let server = &mut f.state.server;
    server
        .event_loop
        .dispatch(Duration::ZERO, &mut server.state)
        .unwrap();
}

fn install_pill_ipc(
    f: &mut Fixture,
) -> (
    async_channel::Receiver<Event>,
    String,
    Rc<()>,
    Point<f64, Logical>,
) {
    let server = IpcServer::start(&f.niri().event_loop, None).unwrap();
    let rx = server.test_event_subscription();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();
    let output = f.niri_output(1).name();
    let owner = Rc::new(());
    let x = f64::from(W) / 2.;
    f.niri().set_dock_edge_zones(
        &owner,
        vec![DockEdgeZone {
            output: output.clone(),
            edge: DockEdge::Bottom,
            start: x - 20.,
            end: x + 20.,
            height: Some(30.0),
        }],
    );
    (rx, output, owner, Point::from((x, f64::from(H) - 10.)))
}

#[test]
fn dock_pill_height_extends_hit_zone_beyond_edge_width() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let (rx, _output, _owner, _point) = install_pill_ipc(&mut f);

    // 20px above the bottom edge is outside the 12px edge zone, but still inside
    // the 30px thick pill reported by the shell, so it starts a pill long press.
    let point = Point::from((f64::from(W) / 2., f64::from(H) - 20.0));
    touch_down(&mut f, slot(0), point, 0);
    let (events, _) = drain_pill_events(&rx);
    assert_eq!(events.len(), 1, "expected hold begin: {events:?}");
    assert_eq!(events[0].kind, "hold");
    assert_eq!(events[0].phase, "begin");

    touch_up(&mut f, slot(0), 10_000);
    let (events, reveal) = drain_pill_events(&rx);
    assert!(!reveal);
    assert!(
        events
            .iter()
            .any(|e| e.kind == "hold" && e.phase == "cancel"),
        "early lift must cancel hold: {events:?}"
    );
}

#[test]
fn dock_pill_hold_reports_progress_reveal_and_cancels_early_lift() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let (rx, output, _owner, point) = install_pill_ipc(&mut f);
    let app = f.add_client();
    let (_id, _surface) = map_window(&mut f, app);

    touch_down(&mut f, slot(0), point, 0);
    let (events, reveal) = drain_pill_events(&rx);
    assert!(!reveal);
    assert_eq!(
        events,
        vec![PillEvent {
            output: output.clone(),
            kind: "hold".into(),
            phase: "begin".into(),
            progress: 0.0,
        }]
    );

    // Early lift cancels the hold and stops periodic updates.
    std::thread::sleep(Duration::from_millis(45));
    dispatch_niri_timers(&mut f);
    let (events, reveal) = drain_pill_events(&rx);
    assert!(!reveal);
    assert!(!events.is_empty());
    assert!(events
        .iter()
        .all(|e| e.kind == "hold" && e.phase == "update"));
    assert!(events.iter().any(|e| e.progress > 0.0 && e.progress < 1.0));
    touch_up(&mut f, slot(0), 100_000);
    let (events, reveal) = drain_pill_events(&rx);
    assert!(!reveal);
    assert_eq!(
        events,
        vec![PillEvent {
            output: output.clone(),
            kind: "hold".into(),
            phase: "cancel".into(),
            progress: 0.0,
        }]
    );
    std::thread::sleep(Duration::from_millis(350));
    dispatch_niri_timers(&mut f);
    let (events, reveal) = drain_pill_events(&rx);
    assert!(!reveal, "cancelled hold timer must not reveal the dock");
    assert!(
        events.is_empty(),
        "cancelled hold must not keep updating: {events:?}"
    );

    // Full hold reaches progress 1, then ends with DockRevealRequested, and the
    // swallowed contact waits for lift without emitting a cancel.
    touch_down(&mut f, slot(0), point, 200_000);
    let (events, _) = drain_pill_events(&rx);
    assert_eq!(events.len(), 1);
    assert_eq!(
        (events[0].kind.as_str(), events[0].phase.as_str()),
        ("hold", "begin")
    );
    let start = Instant::now();
    let mut updates = Vec::new();
    let mut revealed = false;
    let mut end_seen = false;
    while start.elapsed() < Duration::from_millis(500) && !revealed {
        std::thread::sleep(Duration::from_millis(8));
        dispatch_niri_timers(&mut f);
        let (events, r) = drain_pill_events(&rx);
        for event in events {
            if event.phase == "update" {
                updates.push(event.progress);
            }
            if event.phase == "end" {
                assert_eq!(event.kind, "hold");
                assert_eq!(event.progress, 1.0);
                end_seen = true;
            }
        }
        revealed |= r;
    }
    assert!(
        updates.len() >= 2,
        "expected periodic hold updates: {updates:?}"
    );
    assert!(updates.windows(2).all(|w| w[1] >= w[0]));
    assert!(
        end_seen && revealed,
        "hold must end with progress 1 before reveal"
    );
    assert!(f.niri().dock_pill_long_press_triggered);
    assert!(f.niri().seat.get_touch().unwrap().is_grabbed());

    touch_up(&mut f, slot(0), 300_000);
    let (events, reveal) = drain_pill_events(&rx);
    assert!(!reveal);
    assert!(
        events.is_empty(),
        "long-press end already emitted: {events:?}"
    );
    assert!(!f.niri().dock_pill_long_press_triggered);
}

#[test]
fn dock_pill_vertical_up_reports_progress_and_drives_overview() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let (rx, output, _owner, point) = install_pill_ipc(&mut f);
    let app = f.add_client();
    let (_id, surface) = map_window(&mut f, app);

    touch_down(&mut f, slot(0), point, 0);
    let (events, _) = drain_pill_events(&rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].phase, "begin");

    let first = point - Point::from((0., 20.));
    touch_motion(&mut f, slot(0), first, 10_000);
    let (events, _) = drain_pill_events(&rx);
    assert_eq!(events[0].kind, "hold");
    assert_eq!(events[0].phase, "cancel");
    assert_eq!(events[0].progress, 0.0);
    let up_events: Vec<_> = events.iter().filter(|e| e.kind == "up").collect();
    assert_eq!(
        up_events[0].phase, "begin",
        "expected up begin after hold cancel: {events:?}"
    );
    assert_eq!(up_events[0].progress, 0.0);
    assert_eq!(
        (up_events[1].phase.as_str(), up_events[1].output.as_str()),
        ("update", output.as_str())
    );
    assert!((up_events[1].progress - 20.0 / 300.0).abs() < 1e-6);

    let second = point - Point::from((0., 50.));
    touch_motion(&mut f, slot(0), second, 20_000);
    let (events, _) = drain_pill_events(&rx);
    let up_update = events
        .iter()
        .find(|e| e.kind == "up" && e.phase == "update")
        .unwrap();
    assert!((up_update.progress - 50.0 / 300.0).abs() < 1e-6);
    assert!(f.niri().layout.is_overview_open());

    let cancel_events = client_touch_events(&mut f, app, &surface);
    assert!(
        cancel_events
            .iter()
            .any(|event| matches!(event, TouchEvent::Cancel)),
        "pill up takeover must cancel the surface touch: {cancel_events:?}"
    );

    touch_up(&mut f, slot(0), 30_000);
    let (events, reveal) = drain_pill_events(&rx);
    assert!(!reveal);
    let up_end = events
        .iter()
        .find(|e| e.kind == "up" && e.phase == "end")
        .unwrap();
    assert!((up_end.progress - 50.0 / 300.0).abs() < 1e-6);
    assert!(!f.niri().layout.is_overview_open());
}

#[test]
fn dock_pill_horizontal_previews_commits_one_step_or_rebounds() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let (rx, output, _owner, point) = install_pill_ipc(&mut f);
    let c0 = f.add_client();
    let (id0, _s0) = map_window(&mut f, c0);
    let c1 = f.add_client();
    let (id1, _s1) = map_window(&mut f, c1);
    let c2 = f.add_client();
    let (id2, _s2) = map_window(&mut f, c2);
    f.niri().layout.focus_column(0);
    f.niri_complete_animations();
    assert!(
        focus_is(&mut f, id0),
        "three columns start focused on the left"
    );
    let x_before = tile_pos_size(&mut f, id0).0.x;

    // Left swipe previews continuously; dragging far still commits only one column.
    touch_down(&mut f, slot(0), point, 0);
    let _ = drain_pill_events(&rx);
    touch_motion(&mut f, slot(0), point - Point::from((20., 0.)), 10_000);
    let (events, _) = drain_pill_events(&rx);
    assert_eq!(
        events
            .iter()
            .map(|e| (e.kind.as_str(), e.phase.as_str()))
            .collect::<Vec<_>>(),
        vec![("hold", "cancel"), ("left", "begin"), ("left", "update")]
    );
    let left_update = events
        .iter()
        .find(|e| e.kind == "left" && e.phase == "update")
        .unwrap();
    assert_eq!(left_update.output, output);
    assert!((left_update.progress - 20.0 / 28.0).abs() < 1e-6);
    let x_moved = tile_pos_size(&mut f, id0).0.x;
    assert!(
        x_moved < x_before,
        "left drag moves the column queue left: {x_before} -> {x_moved}"
    );

    touch_motion(&mut f, slot(0), point - Point::from((200., 0.)), 20_000);
    let (events, _) = drain_pill_events(&rx);
    let far = events
        .iter()
        .find(|e| e.kind == "left" && e.phase == "update")
        .unwrap();
    assert_eq!(far.progress, 1.0);
    assert!(
        focus_is(&mut f, id0),
        "commit happens on lift (focus={:?}, ids={:?})",
        f.niri().layout.focus().map(|w| w.id()),
        (id0, id1, id2)
    );
    touch_up(&mut f, slot(0), 30_000);
    let (events, _) = drain_pill_events(&rx);
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "left")
            .map(|e| (e.phase.as_str(), e.progress))
            .collect::<Vec<_>>()
            .last(),
        Some(&("end", 1.0))
    );
    f.niri_complete_animations();
    assert!(
        focus_is(&mut f, id1),
        "left swipe commits exactly one column right"
    );
    assert!(
        !focus_is(&mut f, id2),
        "far left drag must still commit only one step"
    );

    // Right swipe from the middle column commits one step left.
    touch_down(&mut f, slot(0), point, 100_000);
    let _ = drain_pill_events(&rx);
    touch_motion(&mut f, slot(0), point + Point::from((60., 0.)), 110_000);
    let (events, _) = drain_pill_events(&rx);
    assert!(events
        .iter()
        .any(|e| e.kind == "right" && e.phase == "begin"));
    assert!(events
        .iter()
        .any(|e| e.kind == "right" && e.phase == "update"));
    touch_up(&mut f, slot(0), 120_000);
    let (events, _) = drain_pill_events(&rx);
    assert!(events
        .iter()
        .any(|e| e.kind == "right" && e.phase == "end" && e.progress == 1.0));
    f.niri_complete_animations();
    assert!(focus_is(&mut f, id0), "right swipe commits one column left");

    // Below threshold rebounds to the same column and emits cancel.
    let before_cancel = tile_pos_size(&mut f, id0).0.x;
    touch_down(&mut f, slot(0), point, 200_000);
    let _ = drain_pill_events(&rx);
    touch_motion(&mut f, slot(0), point - Point::from((18., 0.)), 210_000);
    let (events, _) = drain_pill_events(&rx);
    assert!(events
        .iter()
        .any(|e| e.kind == "left" && e.phase == "update"));
    touch_up(&mut f, slot(0), 220_000);
    let (events, _) = drain_pill_events(&rx);
    assert!(events
        .iter()
        .any(|e| e.kind == "left" && e.phase == "cancel" && e.progress == 0.0));
    f.niri_complete_animations();
    assert!(
        focus_is(&mut f, id0),
        "sub-threshold drag must not switch columns"
    );
    assert!((tile_pos_size(&mut f, id0).0.x - before_cancel).abs() < 1.0);
}

#[test]
fn dock_pill_events_are_not_emitted_outside_the_shell_pill_zone() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let (rx, _output, _owner, _point) = install_pill_ipc(&mut f);
    let app = f.add_client();
    let (_id, _surface) = map_window(&mut f, app);
    let non_pill = Point::from((f64::from(W) / 4., f64::from(H) - 10.));

    touch_down(&mut f, slot(0), non_pill, 0);
    let (events, reveal) = drain_pill_events(&rx);
    assert!(events.is_empty() && !reveal);
    touch_motion(&mut f, slot(0), non_pill - Point::from((0., 30.)), 10_000);
    let (events, reveal) = drain_pill_events(&rx);
    assert!(
        events.is_empty() && !reveal,
        "non-pill bottom overview must not emit pill events: {events:?}"
    );
    assert!(f.niri().layout.is_overview_open());
    touch_up(&mut f, slot(0), 20_000);
}
