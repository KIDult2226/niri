//! Explicit `touchscreen-edge-zone-width` exclusive hot-zone regressions.
//!
//! These drive the real touch input path with wl_touch clients and assert that a
//! configured non-zero border zone owns the entire contact sequence from first down,
//! never dispatches to surfaces/layers/dock hot zones, and leaves no stuck state.

use std::rc::Rc;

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
    let layer = f
        .client(client)
        .create_layer(None, Layer::Overlay, namespace);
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
fn explicit_width_owns_first_touch_inclusive_boundary_and_has_no_click_through() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let start = bottom_boundary();

    touch_down(&mut f, slot(0), start, 0);
    assert!(f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(
        !f.niri().touch_edge_swipe_tracker.has_legacy_tracked(),
        "explicit width must not arm the passive legacy tracker"
    );
    assert!(f.niri().touch_swipe_tracker.slots().next().is_none());
    assert!(!f.niri().touch_input_suspended);
    assert!(
        f.niri().seat.get_touch().unwrap().is_grabbed() == false,
        "exclusive owner must not leave a Smithay touch grab"
    );
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
    assert!(focus_is(&mut f, id));

    touch_motion(&mut f, slot(0), start - Point::from((0., 20.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_some());
    assert!(f.niri().layout.is_overview_open());
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
    assert!(focus_is(&mut f, id));

    touch_up(&mut f, slot(0), 20_000);
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(f.niri().touch_edge_zone_output.is_none());
    assert!(!f.niri().touch_input_suspended);
    assert!(client_touch_events(&mut f, app, &surface).is_empty());

    // The next normal touch is not wedged and reaches the client.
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
fn explicit_width_swallows_secondary_fingers_and_primary_up_keeps_last_contact_owned() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let start = bottom_center();

    touch_down(&mut f, slot(0), start, 0);
    // Three-finger gesture material would normally be recognizable; none enters the other tracker.
    touch_down(&mut f, slot(1), Point::from((200., 300.)), 1_000);
    touch_down(&mut f, slot(2), Point::from((250., 300.)), 2_000);
    assert!(f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(f.niri().touch_swipe_tracker.slots().next().is_none());
    assert!(!f.niri().touch_input_suspended);
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
    assert!(focus_is(&mut f, id));

    // Moving the secondary fingers cannot take over or reach the client.
    touch_motion(&mut f, slot(1), Point::from((120., 180.)), 3_000);
    touch_motion(&mut f, slot(2), Point::from((480., 180.)), 4_000);
    assert!(f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(!f.niri().touch_input_suspended);
    assert!(client_touch_events(&mut f, app, &surface).is_empty());

    // Primary starts Overview.
    touch_motion(&mut f, slot(0), start - Point::from((0., 30.)), 5_000);
    assert!(f.niri().touch_edge_overview_output.is_some());

    // Primary lifts first: Overview ends, but remaining contacts stay swallowed.
    touch_up(&mut f, slot(0), 6_000);
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
    assert!(focus_is(&mut f, id));

    // Remaining contacts still cannot reach the client or another recognizer.
    touch_motion(&mut f, slot(1), Point::from((100., 100.)), 7_000);
    touch_up(&mut f, slot(1), 8_000);
    assert!(f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
    touch_up(&mut f, slot(2), 9_000);
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(f.niri().touch_edge_zone_output.is_none());
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
    assert!(focus_is(&mut f, id));

    // State is clean for a subsequent normal touch.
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
fn explicit_width_cancel_ends_overview_once_and_cleans_exclusive_state() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let start = bottom_center();

    touch_down(&mut f, slot(0), start, 0);
    touch_motion(&mut f, slot(0), start - Point::from((0., 30.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_some());
    assert!(f.niri().layout.is_overview_open());

    touch_cancel(&mut f, 20_000);
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(f.niri().touch_edge_zone_output.is_none());
    assert!(!f.niri().touch_input_suspended);
    assert!(f.niri().touch_swipe_tracker.slots().next().is_none());
    assert!(!f.niri().seat.get_touch().unwrap().is_grabbed());
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
    assert!(focus_is(&mut f, id));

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
    assert!(f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(!is_floating(&mut f, id));
    assert!(client_touch_events(&mut f, app, &surface).is_empty());

    touch_motion(
        &mut f,
        slot(0),
        Point::from((f64::from(W) / 2., 50.)),
        10_000,
    );
    assert!(is_floating(&mut f, id), "top swipe must fire bound action");
    assert!(focus_is(&mut f, id));

    // Extra motion is swallowed and cannot fire the action a second time.
    touch_motion(
        &mut f,
        slot(0),
        Point::from((f64::from(W) / 2., 200.)),
        20_000,
    );
    assert!(is_floating(&mut f, id), "action must not repeat");
    assert!(client_touch_events(&mut f, app, &surface).is_empty());

    touch_up(&mut f, slot(0), 30_000);
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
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
    touch_motion(&mut f, slot(0), Point::from((35., 35.)), 10_000);
    assert!(is_floating(&mut f, id), "bound corner must win");
    assert!(
        !f.niri().layout.is_overview_open(),
        "top edge action must not also fire"
    );
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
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
    touch_motion(&mut f, slot(0), Point::from((3., 50.)), 10_000);
    assert!(is_floating(&mut f, id), "unbound corner must not be dead");
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
    touch_up(&mut f, slot(0), 20_000);
}

#[test]
fn overlay_layer_owns_edge_touch_over_explicit_zone_and_dock_hot_zone() {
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

    // A full-width dock hot zone exists, but the layer-shell surface under the finger owns
    // the touch: layer surfaces (dock peek strip, top bar) take priority over the compositor
    // edge hot zone so the surface under the finger keeps receiving input.
    let owner = Rc::new(());
    let output_name = f.niri_output(1).name();
    f.niri().set_dock_edge_zones(
        &owner,
        vec![DockEdgeZone {
            output: output_name,
            edge: DockEdge::Bottom,
            start: 0.,
            end: f64::from(W),
        }],
    );

    let start = bottom_center();
    touch_down(&mut f, slot(0), start, 0);
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(client_touch_events(&mut f, app, &_app_surface).is_empty());
    let events = client_touch_events(&mut f, layer_client, &layer_surface);
    assert!(
        has_down(&events),
        "overlay layer must own the edge touch: {events:?}"
    );
    assert!(focus_is(&mut f, id));

    touch_motion(&mut f, slot(0), start - Point::from((0., 20.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(!f.niri().layout.is_overview_open());
    touch_up(&mut f, slot(0), 20_000);
    let events = client_touch_events(&mut f, layer_client, &layer_surface);
    assert!(has_up(&events), "overlay layer must receive the up: {events:?}");
    assert!(f.niri().touch_edge_overview_output.is_none());

    // Normal touches elsewhere keep going to the layer as well.
    let normal = Point::from((f64::from(W) / 2., f64::from(H) / 2.));
    touch_down(&mut f, slot(0), normal, 30_000);
    let events = client_touch_events(&mut f, layer_client, &layer_surface);
    assert!(
        has_down(&events),
        "layer must receive normal touch: {events:?}"
    );
    touch_up(&mut f, slot(0), 40_000);
    let events = client_touch_events(&mut f, layer_client, &layer_surface);
    assert!(has_up(&events), "layer must receive normal up: {events:?}");
    assert!(focus_is(&mut f, id));
}

#[test]
fn explicit_width_still_owns_bottom_where_no_layer_surface_covers() {
    let mut f = setup_with(BOTTOM_OVERVIEW);
    let app = f.add_client();
    let (id, surface) = map_window(&mut f, app);
    let layer_client = f.add_client();
    // A layer that stops above the bottom edge does not take the edge touch.
    let layer_surface = map_layer(
        &mut f,
        layer_client,
        "test-overlay-top",
        Rectangle::new(
            Point::from((0, 0)),
            ((W / 2) as i32, (H / 2) as i32).into(),
        ),
    );
    f.niri_complete_animations();

    let start = bottom_center();
    touch_down(&mut f, slot(0), start, 0);
    assert!(f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
    assert!(client_touch_events(&mut f, layer_client, &layer_surface).is_empty());

    touch_motion(&mut f, slot(0), start - Point::from((0., 20.)), 10_000);
    assert!(f.niri().touch_edge_overview_output.is_some());
    assert!(f.niri().layout.is_overview_open());
    assert!(client_touch_events(&mut f, layer_client, &layer_surface).is_empty());
    touch_up(&mut f, slot(0), 20_000);
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(focus_is(&mut f, id));
}

#[test]
fn explicit_width_beats_corner_resize_grip() {
    let mut f = setup_with_extra_layout(BOTTOM_OVERVIEW, "touch-resize-handles");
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
    // The bottom-left grip center is 10px from both edges, inside the 12px reserved zone.
    assert!(start.y >= f64::from(H) - ZONE);
    let before = size.w;

    touch_down(&mut f, slot(0), start, 0);
    assert!(f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(client_touch_events(&mut f, app, &surface).is_empty());

    // A horizontal drag would start a grip resize in the normal path; exclusive ownership
    // must swallow it instead.
    touch_motion(&mut f, slot(0), start + Point::from((50., 0.)), 10_000);
    let (_, after_size) = tile_pos_size(&mut f, id);
    assert_eq!(
        after_size.w, before,
        "exclusive hot zone must beat resize grip"
    );
    assert!(client_touch_events(&mut f, app, &surface).is_empty());

    touch_up(&mut f, slot(0), 20_000);
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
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
    assert!(f.niri().touch_edge_swipe_tracker.exclusive_active());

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
    touch_up(&mut f, slot(0), 20_000);
    assert!(f.niri().touch_edge_overview_output.is_none());
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
    assert!(focus_is(&mut f, id));

    // The next touch uses the reloaded width 0: no reservation, normal delivery.
    touch_down(&mut f, slot(0), start, 30_000);
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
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
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
    touch_up(&mut f, slot(0), 20_000);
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
    assert!(f.niri().touch_edge_swipe_tracker.exclusive_active());
    let events = client_touch_events(&mut f, app, &surface);
    assert!(
        events.is_empty(),
        "aborted exclusive stroke must stay swallowed: {events:?}"
    );

    touch_up(&mut f, slot(0), 30_000);
    assert!(progress_phases(&rx).is_empty(), "no duplicate End");
    assert!(!f.niri().touch_edge_swipe_tracker.exclusive_active());
    assert!(client_touch_events(&mut f, app, &surface).is_empty());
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
