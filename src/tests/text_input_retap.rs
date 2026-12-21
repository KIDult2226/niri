//! Text-input retap IPC regression.
//!
//! The shell gets a one-shot `TextInputRetapped {}` event (wire form
//! `{"TextInputRetapped":{}}`) only for a real short tap or complete left click on the surface
//! tree that already holds text-input-v3 edit focus. It must survive a keyboard dismiss that the
//! client never observed (same edit focus, no activation transition) and must not fire for moves,
//! swipes, multi-finger contacts, cancellations, focus changes, locks, modals, or shell surfaces.

use async_channel::Receiver;
use niri_ipc::Event;
use smithay::backend::input::{ButtonState, InputEvent, InputTime, MouseButton, TouchSlot};
use smithay::reexports::wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ZwpTextInputV3;
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::ZwpInputMethodV2;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource as _;
use smithay::utils::{Logical, Point};
use wayland_client::Proxy as _;

use super::client::{ClientId, LayerConfigureProps};
use super::test_input_backend::{
    TestInputBackend, TestPointerButtonEvent, TestPointerMotionEvent, TestTouchCancelEvent,
    TestTouchDownEvent, TestTouchFrameEvent, TestTouchMotionEvent, TestTouchUpEvent,
};
use super::Fixture;
use crate::ipc::server::IpcServer;
use crate::window::mapped::MappedId;

fn setup() -> Fixture {
    let mut f = Fixture::new();
    f.add_output(1, (800, 600));
    let server = IpcServer::start(&f.niri().event_loop, None).unwrap();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();

    // Touch is normally added on device hotplug; the headless fixture has to add it explicitly.
    let _touch = f.niri().seat.add_touch();
    f
}

fn map_window(f: &mut Fixture, client: ClientId) -> (MappedId, WlSurface) {
    let w = f.client(client).create_window();
    let client_surface = w.surface.clone();
    w.set_title("text-input-retap");
    w.commit();
    f.double_roundtrip(client);

    let w = f.client(client).window(&client_surface);
    w.set_size(200, 100);
    w.attach_new_buffer();
    w.ack_last_and_commit();
    f.double_roundtrip(client);
    f.niri_complete_animations();

    let id = f.niri().layout.focus().unwrap().id();
    let window = f.niri().find_window_by_id(id).unwrap();
    let surface = window.toplevel().unwrap().wl_surface().clone();
    (id, surface)
}

fn enable_text_input(f: &mut Fixture, client: ClientId) -> (ZwpInputMethodV2, ZwpTextInputV3) {
    let input_method = f.client(client).create_input_method();
    f.double_roundtrip(client);
    let text_input = f.client(client).create_text_input();
    text_input.enable();
    text_input.commit();
    f.double_roundtrip(client);
    (input_method, text_input)
}

fn subscribe(f: &mut Fixture) -> Receiver<Event> {
    f.niri_state().ipc_refresh_layout();
    f.niri()
        .ipc_server
        .as_ref()
        .unwrap()
        .test_event_subscription()
}

fn retaps(rx: &Receiver<Event>) -> usize {
    let mut retaps = 0;
    while let Ok(event) = rx.try_recv() {
        if matches!(event, Event::TextInputRetapped {}) {
            retaps += 1;
        }
    }
    retaps
}

fn window_point(f: &mut Fixture, surface: &WlSurface) -> Point<f64, Logical> {
    let origin = f
        .niri()
        .layout
        .window_render_location(surface)
        .expect("window must be rendered");
    origin + Point::from((20., 20.))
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

fn tap(f: &mut Fixture, location: Point<f64, Logical>) {
    let slot = Some(0).into();
    touch_down(f, slot, location, 0);
    touch_up(f, slot, 50_000);
}

fn pointer_move(f: &mut Fixture, location: Point<f64, Logical>, time: u64) {
    let current = f.niri().seat.get_pointer().unwrap().current_location();
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::PointerMotion {
            event: TestPointerMotionEvent {
                time: InputTime::from_micros(time),
                delta: location - current,
            },
        });
}

fn pointer_button(f: &mut Fixture, state: ButtonState, time: u64) {
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::PointerButton {
            event: TestPointerButtonEvent {
                time: InputTime::from_micros(time),
                button: MouseButton::Left,
                state,
            },
        });
}

fn click(f: &mut Fixture, location: Point<f64, Logical>) {
    pointer_move(f, location, 0);
    pointer_button(f, ButtonState::Pressed, 10_000);
    pointer_button(f, ButtonState::Released, 60_000);
}

#[test]
fn touch_tap_on_focused_editor_retaps_repeatedly() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, surface) = map_window(&mut f, client);
    let (_input_method, text_input) = enable_text_input(&mut f, client);
    let rx = subscribe(&mut f);
    assert_eq!(retaps(&rx), 0, "subscribe and enable must not retap");

    let point = window_point(&mut f, &surface);

    tap(&mut f, point);
    assert_eq!(retaps(&rx), 1, "a real tap on the editor must retap once");

    // Toolkits like GTK re-enable an already-active text input on taps without changing the
    // compositor state. That duplicate enable must not emit anything by itself.
    text_input.enable();
    text_input.commit();
    f.double_roundtrip(client);
    assert_eq!(retaps(&rx), 0, "a duplicate enable must not retap");

    // The shell hid the keyboard; the client never saw a disable, so no activation transition
    // will re-notify. A second tap must still be observable.
    tap(&mut f, point);
    assert_eq!(retaps(&rx), 1, "a second tap after a manual dismiss retaps");

    // A small in-slop wobble is still a tap.
    let slot = Some(0).into();
    touch_down(&mut f, slot, point, 100_000);
    touch_motion(&mut f, slot, point + Point::from((3., 2.)), 110_000);
    touch_up(&mut f, slot, 150_000);
    assert_eq!(retaps(&rx), 1);
}

#[test]
fn complete_left_click_retaps_and_a_drag_does_not() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, surface) = map_window(&mut f, client);
    let (_input_method, _text_input) = enable_text_input(&mut f, client);
    let rx = subscribe(&mut f);
    let point = window_point(&mut f, &surface);

    click(&mut f, point);
    assert_eq!(retaps(&rx), 1, "a complete left click must retap");

    // Press, drag well past the slop, release: not a click.
    pointer_move(&mut f, point, 100_000);
    pointer_button(&mut f, ButtonState::Pressed, 110_000);
    pointer_move(&mut f, point + Point::from((100., 0.)), 120_000);
    pointer_move(&mut f, point, 130_000);
    pointer_button(&mut f, ButtonState::Released, 140_000);
    assert_eq!(retaps(&rx), 0, "a drag must not retap");
}

#[test]
fn touch_swipe_multi_touch_and_cancel_do_not_retap() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, surface) = map_window(&mut f, client);
    let (_input_method, _text_input) = enable_text_input(&mut f, client);
    let rx = subscribe(&mut f);
    let point = window_point(&mut f, &surface);

    // Swipe past the slop.
    let slot = Some(0).into();
    touch_down(&mut f, slot, point, 0);
    touch_motion(&mut f, slot, point + Point::from((120., 0.)), 20_000);
    touch_up(&mut f, slot, 40_000);
    assert_eq!(retaps(&rx), 0, "a swipe must not retap");

    // Two fingers, even if both lift within the tap window.
    touch_down(&mut f, slot, point, 100_000);
    let second = Some(1).into();
    touch_down(&mut f, second, point + Point::from((20., 20.)), 110_000);
    touch_up(&mut f, second, 130_000);
    touch_up(&mut f, slot, 140_000);
    assert_eq!(retaps(&rx), 0, "a multi-finger tap must not retap");

    // A cancelled stream must not retap, and must not wedge the next real tap.
    touch_down(&mut f, slot, point, 200_000);
    touch_cancel(&mut f, slot, 210_000);
    assert_eq!(retaps(&rx), 0, "a cancelled touch must not retap");

    touch_down(&mut f, slot, point, 300_000);
    touch_up(&mut f, slot, 330_000);
    assert_eq!(retaps(&rx), 1, "a fresh tap after cancel must retap");
}

#[test]
fn long_press_is_not_a_tap() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, surface) = map_window(&mut f, client);
    let (_input_method, _text_input) = enable_text_input(&mut f, client);
    let rx = subscribe(&mut f);
    let point = window_point(&mut f, &surface);

    let slot = Some(0).into();
    touch_down(&mut f, slot, point, 0);
    touch_up(&mut f, slot, 600_000);
    assert_eq!(retaps(&rx), 0, "a long press must not retap");
}

#[test]
fn no_retap_without_an_active_editor() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, surface) = map_window(&mut f, client);
    let rx = subscribe(&mut f);
    let point = window_point(&mut f, &surface);

    tap(&mut f, point);
    assert_eq!(retaps(&rx), 0, "no text input, no retap");

    // Enabling without a committed text-input state must not fall back to surface guessing.
    let (_input_method, text_input) = enable_text_input(&mut f, client);
    text_input.disable();
    text_input.commit();
    f.double_roundtrip(client);
    tap(&mut f, point);
    assert_eq!(retaps(&rx), 0, "a disabled text input must not retap");
}

#[test]
fn focus_change_blocks_retap() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, surface) = map_window(&mut f, client);
    let (_input_method, _text_input) = enable_text_input(&mut f, client);
    let rx = subscribe(&mut f);
    let point = window_point(&mut f, &surface);

    // Tap on the focused editor works.
    tap(&mut f, point);
    assert_eq!(retaps(&rx), 1);

    // Another window takes keyboard focus. A tap that would activate the old window must not
    // retap, because the editor was not focused when the gesture started.
    let (_second_id, _second_surface) = map_window(&mut f, client);
    tap(&mut f, point);
    assert_eq!(retaps(&rx), 0, "focus switch must not retap");
}

#[test]
fn lock_blocks_retap() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, surface) = map_window(&mut f, client);
    let (_input_method, _text_input) = enable_text_input(&mut f, client);
    let rx = subscribe(&mut f);
    let point = window_point(&mut f, &surface);

    let (lock_manager, qh) = {
        let c = f.client(client);
        (c.state.session_lock_manager.clone().unwrap(), c.qh.clone())
    };
    let _lock = lock_manager.lock(&qh, ());
    f.double_roundtrip(client);

    tap(&mut f, point);
    assert_eq!(retaps(&rx), 0, "lock must block retap");
}

#[test]
fn shell_layer_taps_do_not_retap_the_editor() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, surface) = map_window(&mut f, client);
    let (_input_method, _text_input) = enable_text_input(&mut f, client);
    let rx = subscribe(&mut f);

    // A shell surface above the editor, like a dock or keyboard step.
    let layer = f
        .client(client)
        .create_layer(None, Layer::Top, "shell-layer");
    let layer_surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Top | Anchor::Left),
        size: Some((100, 50)),
        kb_interactivity: Some(KeyboardInteractivity::None),
        margin: Some(super::client::LayerMargin {
            left: 16,
            top: 16,
            ..Default::default()
        }),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(client);
    let layer = f.client(client).layer(&layer_surface);
    layer.attach_new_buffer();
    layer.set_size(100, 50);
    layer.ack_last_and_commit();
    f.double_roundtrip(client);

    let layer_point = Point::from((40., 40.));
    assert_eq!(
        f.niri()
            .contents_under(layer_point)
            .surface
            .map(|(surface, _)| surface.id().protocol_id()),
        Some(layer_surface.id().protocol_id()),
        "touch must reach the shell layer"
    );

    tap(&mut f, layer_point);
    assert_eq!(
        retaps(&rx),
        0,
        "a shell layer tap must not retap the editor"
    );

    // The editor below the layer still retaps. Find a point on it that the shell layer does not
    // cover (tile geometry and window offsets are not fixed by the fixture).
    let mut editor_point = None;
    'scan: for x in (20..780).step_by(10) {
        for y in (20..580).step_by(10) {
            let point = Point::from((x as f64, y as f64));
            let under = f.niri().contents_under(point);
            let Some((window, _)) = under.window.as_ref() else {
                continue;
            };
            if window.toplevel().unwrap().wl_surface().id() != surface.id() {
                continue;
            }
            if under.surface.as_ref().is_some_and(|(surface, _)| {
                surface.id().protocol_id() == layer_surface.id().protocol_id()
            }) {
                continue;
            }
            editor_point = Some(point);
            break 'scan;
        }
    }
    let point = editor_point.expect("the editor must be reachable below the shell layer");
    tap(&mut f, point);
    assert_eq!(
        retaps(&rx),
        1,
        "the editor below the layer must still retap"
    );
}
