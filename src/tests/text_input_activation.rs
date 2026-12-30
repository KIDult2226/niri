//! Text-input-v3 edit-focus activation IPC regression.
//!
//! The shell gets a one-shot {@code TextInputActiveChanged { active }} event. It must be emitted
//! from a real text-input-v3 enable/commit while the client has keyboard focus, deduplicated,
//! and retracted on focus loss, disable/destroy and lock. No other event payload is allowed.

use async_channel::Receiver;
use niri_ipc::Event;
use smithay::input::pointer::MotionEvent;
use smithay::utils::SERIAL_COUNTER;
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::ClientId;
use super::Fixture;
use crate::ipc::server::IpcServer;
use crate::window::mapped::MappedId;

fn setup() -> Fixture {
    let mut f = Fixture::new();
    f.add_output(1, (800, 600));
    let server = IpcServer::start(&f.niri().event_loop, None).unwrap();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();
    f
}

fn map_window(f: &mut Fixture, client: ClientId) -> (MappedId, WlSurface) {
    let w = f.client(client).create_window();
    let surface = w.surface.clone();
    w.set_title("text-input");
    w.commit();
    f.double_roundtrip(client);

    let w = f.client(client).window(&surface);
    w.set_size(200, 100);
    w.attach_new_buffer();
    w.ack_last_and_commit();
    f.double_roundtrip(client);

    let id = f.niri().layout.focus().unwrap().id();
    (id, surface)
}

fn subscribe(f: &mut Fixture) -> Receiver<Event> {
    f.niri_state().ipc_refresh_layout();
    f.niri()
        .ipc_server
        .as_ref()
        .unwrap()
        .test_event_subscription()
}

fn active_events(rx: &Receiver<Event>) -> Vec<bool> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let Event::TextInputActiveChanged { active } = event {
            events.push(active);
        }
    }
    events
}

fn exact_json(active: bool) -> &'static str {
    if active {
        r#"{"TextInputActiveChanged":{"active":true}}"#
    } else {
        r#"{"TextInputActiveChanged":{"active":false}}"#
    }
}

#[test]
fn real_enable_activates_once_and_disable_retracts() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, _surface) = map_window(&mut f, client);
    let rx = subscribe(&mut f);

    let _input_method = f.client(client).create_input_method();
    f.double_roundtrip(client);

    let text_input = f.client(client).create_text_input();
    text_input.enable();
    text_input.commit();
    f.double_roundtrip(client);

    let events = active_events(&rx);
    assert_eq!(events, [true], "one activation event");
    assert_eq!(
        serde_json::to_string(&Event::TextInputActiveChanged { active: true }).unwrap(),
        exact_json(true)
    );

    // Re-enabling the already-active input must not emit a second true.
    text_input.enable();
    text_input.commit();
    f.double_roundtrip(client);
    assert!(
        active_events(&rx).is_empty(),
        "duplicate activation emitted"
    );

    // A real protocol disable deactivates.
    text_input.disable();
    text_input.commit();
    f.double_roundtrip(client);
    assert_eq!(active_events(&rx), [false]);
    assert_eq!(
        serde_json::to_string(&Event::TextInputActiveChanged { active: false }).unwrap(),
        exact_json(false)
    );
}

#[test]
fn focus_loss_retracts_and_plain_focus_changes_do_not_activate() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, _surface) = map_window(&mut f, client);
    let rx = subscribe(&mut f);

    let _input_method = f.client(client).create_input_method();
    f.double_roundtrip(client);

    let text_input = f.client(client).create_text_input();
    text_input.enable();
    text_input.commit();
    f.double_roundtrip(client);
    assert_eq!(active_events(&rx), [true]);

    // Keyboard focus moves to another window: the app lost edit focus.
    let (_second, _) = map_window(&mut f, client);
    assert_eq!(active_events(&rx), [false]);

    // A further ordinary focus change is deduplicated, not an activation.
    let (_third, _) = map_window(&mut f, client);
    assert!(active_events(&rx).is_empty());

    // Pointer motion alone never opens text input.
    let pointer = f.niri().seat.get_pointer().unwrap();
    pointer.motion(
        f.niri_state(),
        None,
        &MotionEvent {
            location: (10., 10.).into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: smithay::backend::input::InputTime::now(),
        },
    );
    pointer.frame(f.niri_state());
    assert!(active_events(&rx).is_empty());
}

#[test]
fn destroying_the_text_input_retracts() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, _surface) = map_window(&mut f, client);
    let rx = subscribe(&mut f);

    let _input_method = f.client(client).create_input_method();
    f.double_roundtrip(client);

    let text_input = f.client(client).create_text_input();
    text_input.enable();
    text_input.commit();
    f.double_roundtrip(client);
    assert_eq!(active_events(&rx), [true]);

    text_input.destroy();
    f.double_roundtrip(client);
    assert_eq!(active_events(&rx), [false]);
}

#[test]
fn lock_retracts_and_blocks_reactivation() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, _surface) = map_window(&mut f, client);
    let rx = subscribe(&mut f);

    let _input_method = f.client(client).create_input_method();
    f.double_roundtrip(client);

    let text_input = f.client(client).create_text_input();
    text_input.enable();
    text_input.commit();
    f.double_roundtrip(client);
    assert_eq!(active_events(&rx), [true]);

    let (lock_manager, qh) = {
        let c = f.client(client);
        (c.state.session_lock_manager.clone().unwrap(), c.qh.clone())
    };
    let _lock = lock_manager.lock(&qh, ());
    f.double_roundtrip(client);
    assert_eq!(active_events(&rx), [false], "lock must retract edit focus");

    // A client re-enabling while the lock is requested must not leak a true.
    text_input.enable();
    text_input.commit();
    f.double_roundtrip(client);
    assert!(
        active_events(&rx).is_empty(),
        "activation leaked while locking"
    );
}

#[test]
fn empty_cursor_on_enable_waits_for_real_caret() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, _surface) = map_window(&mut f, client);
    let rx = subscribe(&mut f);

    let _input_method = f.client(client).create_input_method();
    f.double_roundtrip(client);

    let text_input = f.client(client).create_text_input();
    text_input.enable();
    text_input.set_cursor_rectangle(20, 20, 0, 0);
    text_input.commit();
    f.double_roundtrip(client);
    assert!(
        active_events(&rx).is_empty(),
        "window-level empty cursor must not activate edit focus"
    );

    // Focusing a real text field publishes a non-empty caret rectangle.
    text_input.set_cursor_rectangle(30, 40, 0, 18);
    text_input.commit();
    f.double_roundtrip(client);
    assert_eq!(active_events(&rx), [true]);

    text_input.disable();
    text_input.commit();
    f.double_roundtrip(client);
    assert_eq!(active_events(&rx), [false]);
}

#[test]
fn valid_cursor_on_enable_activates_immediately() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, _surface) = map_window(&mut f, client);
    let rx = subscribe(&mut f);

    let _input_method = f.client(client).create_input_method();
    f.double_roundtrip(client);

    let text_input = f.client(client).create_text_input();
    text_input.enable();
    text_input.set_cursor_rectangle(30, 40, 0, 18);
    text_input.commit();
    f.double_roundtrip(client);
    assert_eq!(active_events(&rx), [true]);
}

#[test]
fn empty_cursor_enable_dropped_on_focus_loss_stays_silent() {
    let mut f = setup();
    let client = f.add_client();
    let (_id, _surface) = map_window(&mut f, client);
    let rx = subscribe(&mut f);

    let _input_method = f.client(client).create_input_method();
    f.double_roundtrip(client);

    let text_input = f.client(client).create_text_input();
    text_input.enable();
    text_input.set_cursor_rectangle(20, 20, 0, 0);
    text_input.commit();
    f.double_roundtrip(client);
    assert!(active_events(&rx).is_empty());

    let (_second, _) = map_window(&mut f, client);
    assert!(
        active_events(&rx).is_empty(),
        "pending empty-cursor enable must not emit activation or stale retraction"
    );
}
