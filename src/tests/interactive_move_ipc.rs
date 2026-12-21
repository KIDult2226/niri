//! Regression tests for interactive-move IPC ordering.
//!
//! A shell (Dux Zones) reads the layout when it receives the final `InteractiveMove` end event.
//! The compositor must publish the committed window/workspace/layout state to the same event
//! stream before that single end event, for pointer and touch alike. A cancelled touch sequence
//! has its own terminal `cancel` phase and must never look like a normal drop.

use async_channel::Receiver;
use niri_ipc::{Event, InteractiveMovePhase};
use smithay::backend::input::InputTime;
use smithay::desktop::Window;
use smithay::input::pointer::{Focus, GrabStartData, MotionEvent};
use smithay::input::touch::{self, GrabStartData as TouchGrabStartData};
use smithay::output::Output;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::ClientId;
use super::Fixture;
use crate::input::move_grab::MoveGrab;
use crate::input::AnyStartData;
use crate::ipc::server::IpcServer;
use crate::window::mapped::MappedId;

fn setup() -> Fixture {
    let mut f = Fixture::new();
    f.add_output(1, (1280, 720));
    f.add_output(2, (1280, 720));

    let server = IpcServer::start(&f.niri().event_loop, None).unwrap();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();

    f
}

fn map_window(f: &mut Fixture) -> (ClientId, MappedId, Window, WlSurface) {
    let client = f.add_client();
    let w = f.client(client).create_window();
    let surface = w.surface.clone();
    w.set_title("interactive-move-ipc");
    w.commit();
    f.double_roundtrip(client);

    let w = f.client(client).window(&surface);
    w.set_size(400, 300);
    w.attach_new_buffer();
    w.ack_last_and_commit();
    f.double_roundtrip(client);

    let id = f.niri().layout.focus().unwrap().id();
    let window = f.niri().find_window_by_id(id).unwrap();
    (client, id, window, surface)
}

fn subscribe(f: &mut Fixture) -> Receiver<Event> {
    // Populate the event-stream cache first so the end refresh only emits real changes.
    f.niri_state().ipc_refresh_layout();
    f.niri()
        .ipc_server
        .as_ref()
        .unwrap()
        .test_event_subscription()
}

/// Returns the window's current output, the other output, and start/target points.
fn positions(
    f: &mut Fixture,
    window: &Window,
) -> (Output, Output, Point<f64, Logical>, Point<f64, Logical>) {
    let out1 = f.niri_output(1);
    let out2 = f.niri_output(2);

    let start_output = f
        .niri()
        .layout
        .workspaces()
        .find_map(|(mon, _, ws)| {
            ws.has_window(window)
                .then(|| mon.map(|mon| mon.output().clone()))
                .flatten()
        })
        .expect("window must be on an output");
    let target_output = if start_output == out1 { out2 } else { out1 };

    let start_geo = f
        .niri()
        .global_space
        .output_geometry(&start_output)
        .unwrap();
    let target_geo = f
        .niri()
        .global_space
        .output_geometry(&target_output)
        .unwrap();
    let start = start_geo.loc.to_f64() + Point::from((100., 100.));
    let target = target_geo.loc.to_f64() + Point::from((300., 300.));
    (start_output, target_output, start, target)
}

fn collect(rx: &Receiver<Event>) -> Vec<Event> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

fn assert_single_end_after_layout(events: &[Event], id: MappedId, output: &str) {
    let end_indices: Vec<_> = events
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            matches!(
                e,
                Event::InteractiveMove {
                    phase: InteractiveMovePhase::End,
                    ..
                }
            )
        })
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        end_indices.len(),
        1,
        "expected exactly one end: {events:#?}"
    );
    let end_index = end_indices[0];

    let layout_index = events
        .iter()
        .position(|e| match e {
            Event::WindowOpenedOrChanged { window } => window.id == id.get(),
            Event::WindowLayoutsChanged { changes } => {
                changes.iter().any(|(wid, _)| *wid == id.get())
            }
            Event::WorkspacesChanged { .. } => true,
            _ => false,
        })
        .expect("committed layout must be published on the same stream");

    assert!(
        layout_index < end_index,
        "layout event {layout_index} must precede end {end_index}: {events:#?}"
    );

    match &events[end_index] {
        Event::InteractiveMove { output: out, .. } => assert_eq!(out, output),
        _ => unreachable!(),
    }
}

#[test]
fn pointer_move_publishes_layout_before_single_end() {
    let mut f = setup();
    let (_client, id, window, _surface) = map_window(&mut f);
    let before_ws = f
        .niri()
        .layout
        .workspaces()
        .find(|(_, _, ws)| ws.has_window(&window))
        .unwrap()
        .2
        .id()
        .get();
    let (_start_output, target_output, start, target) = positions(&mut f, &window);
    let rx = subscribe(&mut f);

    let pointer = f.niri().seat.get_pointer().unwrap();
    pointer.motion(
        f.niri_state(),
        None,
        &MotionEvent {
            location: start,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
        },
    );

    let grab = MoveGrab::new(
        f.niri_state(),
        AnyStartData::Pointer(GrabStartData {
            focus: None,
            button: 0x110,
            location: start,
        }),
        window,
        false,
        None,
    )
    .unwrap();
    pointer.set_grab(
        f.niri_state(),
        grab,
        SERIAL_COUNTER.next_serial(),
        Focus::Clear,
    );

    pointer.motion(
        f.niri_state(),
        None,
        &MotionEvent {
            location: target,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
        },
    );
    pointer.frame(f.niri_state());
    assert!(f.niri().layout.interactive_move_is_moving());

    pointer.unset_grab(
        f.niri_state(),
        SERIAL_COUNTER.next_serial(),
        InputTime::now(),
    );

    let events = collect(&rx);
    assert_single_end_after_layout(&events, id, &target_output.name());

    // The published window state must be the post-drop one, not the stale pre-drop workspace.
    let after_ws = events.iter().find_map(|e| match e {
        Event::WindowOpenedOrChanged { window } if window.id == id.get() => window.workspace_id,
        _ => None,
    });
    assert_ne!(
        after_ws,
        Some(before_ws),
        "window workspace must be updated before end: {events:#?}"
    );
}

#[test]
fn touch_move_publishes_layout_before_single_end() {
    let mut f = setup();
    let (_client, id, window, _surface) = map_window(&mut f);
    let (_start_output, target_output, start, target) = positions(&mut f, &window);
    let rx = subscribe(&mut f);

    let touch = f.niri().seat.add_touch();
    let slot = Some(0).into();
    let grab = MoveGrab::new(
        f.niri_state(),
        AnyStartData::Touch(TouchGrabStartData {
            focus: None,
            slot,
            location: start,
        }),
        window,
        false,
        None,
    )
    .unwrap();
    touch.set_grab(f.niri_state(), grab, SERIAL_COUNTER.next_serial());

    touch.motion(
        f.niri_state(),
        None,
        &touch::MotionEvent {
            slot,
            location: target,
            time: InputTime::now(),
        },
    );
    touch.frame(f.niri_state());
    assert!(f.niri().layout.interactive_move_is_moving());

    // A shell wake confirmation during the grab must not turn this drop into a cancel.
    f.niri_state().do_action(
        niri_config::Action::PowerOnMonitors,
        false,
        InputTime::now(),
    );

    touch.up(
        f.niri_state(),
        &touch::UpEvent {
            slot,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
        },
    );

    let events = collect(&rx);
    assert_single_end_after_layout(&events, id, &target_output.name());
}

#[test]
fn touch_cancel_emits_cancel_not_end_and_finalizes_once() {
    let mut f = setup();
    let (_client, id, window, _surface) = map_window(&mut f);
    let (_start_output, target_output, start, target) = positions(&mut f, &window);
    let rx = subscribe(&mut f);

    let touch = f.niri().seat.add_touch();
    let slot = Some(0).into();
    let grab = MoveGrab::new(
        f.niri_state(),
        AnyStartData::Touch(TouchGrabStartData {
            focus: None,
            slot,
            location: start,
        }),
        window,
        false,
        None,
    )
    .unwrap();
    touch.set_grab(f.niri_state(), grab, SERIAL_COUNTER.next_serial());

    touch.motion(
        f.niri_state(),
        None,
        &touch::MotionEvent {
            slot,
            location: target,
            time: InputTime::now(),
        },
    );
    touch.frame(f.niri_state());
    assert!(f.niri().layout.interactive_move_is_moving());

    // A second finger joins the same multi-touch sequence before it is cancelled.
    let second_slot = Some(1).into();
    touch.down(
        f.niri_state(),
        None,
        &touch::DownEvent {
            slot: second_slot,
            location: target + Point::from((20., 20.)),
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
        },
    );
    touch.frame(f.niri_state());

    // Real cancellation path: Smithay calls TouchGrab::cancel for a cancelled stream.
    touch.cancel(f.niri_state());
    // A repeated cancel/up for the same multi-touch sequence must not finalize again.
    touch.cancel(f.niri_state());
    for released in [slot, second_slot] {
        touch.up(
            f.niri_state(),
            &touch::UpEvent {
                slot: released,
                serial: SERIAL_COUNTER.next_serial(),
                time: InputTime::now(),
            },
        );
    }

    let events = collect(&rx);
    let terminal: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::InteractiveMove { phase, output, .. } => Some((*phase, output.clone())),
            _ => None,
        })
        .collect();

    assert_eq!(
        terminal
            .iter()
            .filter(|(phase, _)| *phase == InteractiveMovePhase::Cancel)
            .count(),
        1,
        "exactly one cancel terminal phase: {events:#?}"
    );
    assert!(
        !terminal
            .iter()
            .any(|(phase, _)| *phase == InteractiveMovePhase::End),
        "cancel must not emit a normal end: {events:#?}"
    );
    assert_eq!(
        terminal.last().unwrap().0,
        InteractiveMovePhase::Cancel,
        "cancel must be the last phase: {events:#?}"
    );
    assert_eq!(terminal.last().unwrap().1, target_output.name());
    assert!(!f.niri().layout.interactive_move_is_moving());

    // No residual drag state: the window is back in a workspace.
    let window = f.niri().find_window_by_id(id).unwrap();
    assert!(f
        .niri()
        .layout
        .workspaces()
        .any(|(_, _, ws)| ws.has_window(&window)));
}

#[test]
fn normal_release_without_net_layout_change_has_single_end() {
    let mut f = setup();
    let (_client, id, window, _surface) = map_window(&mut f);
    let (_start_output, _other_output, start, _other_target) = positions(&mut f, &window);
    let rx = subscribe(&mut f);

    let pointer = f.niri().seat.get_pointer().unwrap();
    pointer.motion(
        f.niri_state(),
        None,
        &MotionEvent {
            location: start,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
        },
    );
    let grab = MoveGrab::new(
        f.niri_state(),
        AnyStartData::Pointer(GrabStartData {
            focus: None,
            button: 0x110,
            location: start,
        }),
        window,
        false,
        None,
    )
    .unwrap();
    pointer.set_grab(
        f.niri_state(),
        grab,
        SERIAL_COUNTER.next_serial(),
        Focus::Clear,
    );

    let nudged = start + Point::from((40., 40.));
    for location in [nudged, start] {
        pointer.motion(
            f.niri_state(),
            None,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time: InputTime::now(),
            },
        );
        pointer.frame(f.niri_state());
    }
    pointer.unset_grab(
        f.niri_state(),
        SERIAL_COUNTER.next_serial(),
        InputTime::now(),
    );

    let events = collect(&rx);
    let terminal: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::InteractiveMove { phase, .. } => Some(*phase),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminal,
        [
            InteractiveMovePhase::Begin,
            InteractiveMovePhase::Update,
            InteractiveMovePhase::Update,
            InteractiveMovePhase::End
        ],
        "a no-net-change release still has exactly one end: {events:#?}"
    );
    assert!(!f.niri().layout.interactive_move_is_moving());

    let window = f.niri().find_window_by_id(id).unwrap();
    assert!(f
        .niri()
        .layout
        .workspaces()
        .any(|(_, _, ws)| ws.has_window(&window)));
}

#[test]
fn destroyed_window_during_touch_move_has_no_terminal_phase() {
    let mut f = setup();
    let (client, id, window, surface) = map_window(&mut f);
    let (_start_output, _target_output, start, target) = positions(&mut f, &window);
    let rx = subscribe(&mut f);

    let touch = f.niri().seat.add_touch();
    let slot = Some(0).into();
    let grab = MoveGrab::new(
        f.niri_state(),
        AnyStartData::Touch(TouchGrabStartData {
            focus: None,
            slot,
            location: start,
        }),
        window,
        false,
        None,
    )
    .unwrap();
    touch.set_grab(f.niri_state(), grab, SERIAL_COUNTER.next_serial());
    touch.motion(
        f.niri_state(),
        None,
        &touch::MotionEvent {
            slot,
            location: target,
            time: InputTime::now(),
        },
    );
    touch.frame(f.niri_state());

    f.client(client).window(&surface).xdg_toplevel.destroy();
    f.double_roundtrip(client);
    touch.cancel(f.niri_state());

    let events = collect(&rx);
    assert!(
        !events.iter().any(|e| matches!(
            e,
            Event::InteractiveMove {
                phase: InteractiveMovePhase::End | InteractiveMovePhase::Cancel,
                ..
            }
        )),
        "a destroyed window must not emit a drop or cancel terminal phase: {events:#?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::WindowClosed { id: closed } if *closed == id.get())),
        "consumers must still get WindowClosed to finish the move: {events:#?}"
    );
    assert!(!f.niri().layout.interactive_move_is_moving());
}

#[test]
fn move_with_no_output_under_final_pointer_ends_at_last_committed_placement() {
    let mut f = setup();
    let (_client, id, window, _surface) = map_window(&mut f);
    let (_start_output, target_output, start, target) = positions(&mut f, &window);
    let target_geo = f
        .niri()
        .global_space
        .output_geometry(&target_output)
        .unwrap();
    let rx = subscribe(&mut f);

    let pointer = f.niri().seat.get_pointer().unwrap();
    pointer.motion(
        f.niri_state(),
        None,
        &MotionEvent {
            location: start,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
        },
    );
    let grab = MoveGrab::new(
        f.niri_state(),
        AnyStartData::Pointer(GrabStartData {
            focus: None,
            button: 0x110,
            location: start,
        }),
        window,
        false,
        None,
    )
    .unwrap();
    pointer.set_grab(
        f.niri_state(),
        grab,
        SERIAL_COUNTER.next_serial(),
        Focus::Clear,
    );

    // Commit one valid placement on output 2...
    pointer.motion(
        f.niri_state(),
        None,
        &MotionEvent {
            location: target,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
        },
    );
    pointer.frame(f.niri_state());

    // ...then release outside every output. There is no output to report, but the layout
    // committed to the last valid placement and the shell must get a single end for it.
    pointer.motion(
        f.niri_state(),
        None,
        &MotionEvent {
            location: Point::from((-5000., -5000.)),
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
        },
    );
    pointer.frame(f.niri_state());
    pointer.unset_grab(
        f.niri_state(),
        SERIAL_COUNTER.next_serial(),
        InputTime::now(),
    );

    let events = collect(&rx);
    assert_single_end_after_layout(&events, id, &target_output.name());

    let target_within_output = target - target_geo.loc.to_f64();
    let (x, y) = events
        .iter()
        .find_map(|e| match e {
            Event::InteractiveMove {
                phase: InteractiveMovePhase::End,
                x,
                y,
                ..
            } => Some((*x, *y)),
            _ => None,
        })
        .unwrap();
    assert!((x - target_within_output.x).abs() < 1e-6, "x={x}");
    assert!((y - target_within_output.y).abs() < 1e-6, "y={y}");
}

#[test]
fn closed_window_does_not_emit_a_snapping_end_event() {
    let mut f = setup();
    let (client, id, window, surface) = map_window(&mut f);
    let (_start_output, _target_output, start, target) = positions(&mut f, &window);
    let rx = subscribe(&mut f);

    let pointer = f.niri().seat.get_pointer().unwrap();
    pointer.motion(
        f.niri_state(),
        None,
        &MotionEvent {
            location: start,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
        },
    );
    let grab = MoveGrab::new(
        f.niri_state(),
        AnyStartData::Pointer(GrabStartData {
            focus: None,
            button: 0x110,
            location: start,
        }),
        window,
        false,
        None,
    )
    .unwrap();
    pointer.set_grab(
        f.niri_state(),
        grab,
        SERIAL_COUNTER.next_serial(),
        Focus::Clear,
    );
    pointer.motion(
        f.niri_state(),
        None,
        &MotionEvent {
            location: target,
            serial: SERIAL_COUNTER.next_serial(),
            time: InputTime::now(),
        },
    );
    pointer.frame(f.niri_state());

    // The dragged window disappears while the drag is in flight.
    f.client(client).window(&surface).xdg_toplevel.destroy();
    f.double_roundtrip(client);
    pointer.unset_grab(
        f.niri_state(),
        SERIAL_COUNTER.next_serial(),
        InputTime::now(),
    );

    let events = collect(&rx);
    assert!(
        !events.iter().any(|e| matches!(
            e,
            Event::InteractiveMove {
                phase: InteractiveMovePhase::End | InteractiveMovePhase::Cancel,
                ..
            }
        )),
        "a vanished window must not produce a terminal phase: {events:#?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::WindowClosed { id: closed } if *closed == id.get())),
        "consumers must get WindowClosed to clear the move UI: {events:#?}"
    );
    assert!(!f.niri().layout.interactive_move_is_moving());
}
