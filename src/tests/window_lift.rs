//! Temporary visual window lift (keyboard avoidance) regressions.
//!
//! Lifting must move the visual window, hit testing and popup targets together,
//! without changing layout geometry, column widths, neighbors or focus.

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::{Duration, Instant};

use niri_ipc::{Reply, Response};
use smithay::utils::{Logical, Point, Rectangle};
use wayland_client::protocol::wl_surface::WlSurface;

use super::Fixture;
use crate::ipc::server::IpcServer;
use crate::window::mapped::MappedId;

fn setup() -> Fixture {
    let mut f = Fixture::new();
    f.add_output(1, (800, 600));
    f
}

fn map_window(
    f: &mut Fixture,
    client: super::client::ClientId,
    title: &str,
    size: (u16, u16),
) -> (MappedId, WlSurface) {
    let w = f.client(client).create_window();
    let surface = w.surface.clone();
    w.set_title(title);
    w.commit();
    f.double_roundtrip(client);

    let w = f.client(client).window(&surface);
    w.set_size(size.0, size.1);
    w.attach_new_buffer();
    w.ack_last_and_commit();
    f.double_roundtrip(client);
    f.niri_complete_animations();

    let id = f.niri().layout.focus().unwrap().id();
    (id, surface)
}

fn tile_render_rect(f: &mut Fixture, id: MappedId) -> Rectangle<f64, Logical> {
    f.niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id().get() == id.get())
        .map(|(tile, pos, _)| Rectangle::new(pos, tile.animated_tile_size()))
        .unwrap()
}

fn tile_ipc_layout(f: &mut Fixture, id: MappedId) -> niri_ipc::WindowLayout {
    f.niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_ipc_layouts()
        .find(|(tile, _)| tile.window().id().get() == id.get())
        .map(|(_, layout)| layout)
        .unwrap()
}

#[test]
fn lift_moves_visual_hit_and_popup_only() {
    let mut f = setup();
    let client = f.add_client();
    let (first_id, _) = map_window(&mut f, client, "first", (400, 300));
    let (second_id, _) = map_window(&mut f, client, "second", (400, 300));
    f.niri_complete_animations();

    let first_before = tile_render_rect(&mut f, first_id);
    let second_before = tile_render_rect(&mut f, second_id);
    let first_ipc_before = tile_ipc_layout(&mut f, first_id);
    let second_ipc_before = tile_ipc_layout(&mut f, second_id);
    assert_eq!(second_ipc_before.lift_y, 0.);

    let second_window = f.niri().find_window_by_id(second_id).unwrap();
    let output = f.niri_output(1);
    let layout_before = f.niri().layout.window_under(
        &output,
        Point::from((
            second_before.loc.x + second_before.size.w / 2.,
            second_before.loc.y + second_before.size.h - 10.,
        )),
    );
    assert!(layout_before.is_some());
    let popup_target_before = f.niri().layout.popup_target_rect(&second_window, true);

    let owner = Rc::new(());
    let applied = f
        .niri()
        .layout
        .set_window_lift(&owner, second_window.clone(), 120.)
        .unwrap();
    assert_eq!(applied, 120.);
    assert_eq!(f.niri().layout.window_lift_y(&second_window), 120.);

    // Visual position moves up; the neighbor and every layout/size value stay put.
    let first_after = tile_render_rect(&mut f, first_id);
    let second_after = tile_render_rect(&mut f, second_id);
    assert_eq!(first_after, first_before);
    assert_eq!(second_after.loc.x, second_before.loc.x);
    assert_eq!(second_after.loc.y, second_before.loc.y - 120.);
    assert_eq!(second_after.size, second_before.size);

    let first_ipc_after = tile_ipc_layout(&mut f, first_id);
    let second_ipc_after = tile_ipc_layout(&mut f, second_id);
    assert_eq!(first_ipc_after, first_ipc_before);
    assert_eq!(
        second_ipc_after.tile_pos_in_workspace_view,
        second_ipc_before.tile_pos_in_workspace_view
    );
    assert_eq!(second_ipc_after.tile_size, second_ipc_before.tile_size);
    assert_eq!(second_ipc_after.window_size, second_ipc_before.window_size);
    assert_eq!(
        second_ipc_after.window_offset_in_tile,
        second_ipc_before.window_offset_in_tile
    );
    assert_eq!(second_ipc_after.lift_y, 120.);

    // Hit testing follows the lifted rect: the natural bottom strip is now empty,
    // and a point 120px higher hits the window.
    let natural_bottom_point = Point::from((
        second_before.loc.x + second_before.size.w / 2.,
        second_before.loc.y + second_before.size.h - 10.,
    ));
    assert!(f
        .niri()
        .layout
        .window_under(&output, natural_bottom_point)
        .is_none());
    let lifted_point = natural_bottom_point - Point::from((0., 120.));
    assert_eq!(
        f.niri()
            .layout
            .window_under(&output, lifted_point)
            .map(|(window, _)| window.id().get()),
        Some(second_id.get())
    );

    // Popup constraint targets follow the visual window.
    let popup_target_after = f.niri().layout.popup_target_rect(&second_window, true);
    assert_eq!(popup_target_after.loc.y, popup_target_before.loc.y + 120.);
    assert_eq!(popup_target_after.loc.x, popup_target_before.loc.x);

    // Clamp allows the window top to leave the output, bounded by output height.
    let applied = f
        .niri()
        .layout
        .set_window_lift(&owner, second_window.clone(), 5000.)
        .unwrap();
    assert_eq!(applied, 600.);
    assert_eq!(f.niri().layout.window_lift_y(&second_window), 600.);
    let second_clamped = tile_render_rect(&mut f, second_id);
    assert_eq!(second_clamped.loc.y, second_before.loc.y - 600.);

    // Absolute set replaces, clear with 0 restores.
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&owner, second_window.clone(), 30.)
            .unwrap(),
        30.
    );
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&owner, second_window.clone(), 0.)
            .unwrap(),
        0.
    );
    assert_eq!(f.niri().layout.window_lift_y(&second_window), 0.);
    assert_eq!(tile_render_rect(&mut f, second_id), second_before);
}

#[test]
fn lift_rejects_invalid_unfocused_and_stale_clear_is_noop() {
    let mut f = setup();
    let client = f.add_client();
    let (first_id, _) = map_window(&mut f, client, "first", (400, 300));
    let (second_id, _) = map_window(&mut f, client, "second", (400, 300));
    f.niri_complete_animations();

    let first = f.niri().find_window_by_id(first_id).unwrap();
    let second = f.niri().find_window_by_id(second_id).unwrap();
    let owner = Rc::new(());

    assert!(f
        .niri()
        .layout
        .set_window_lift(&owner, second.clone(), -1.)
        .is_err());
    assert!(f
        .niri()
        .layout
        .set_window_lift(&owner, second.clone(), f64::NAN)
        .is_err());
    assert!(f
        .niri()
        .layout
        .set_window_lift(&owner, second.clone(), f64::INFINITY)
        .is_err());
    assert!(f
        .niri()
        .layout
        .set_window_lift(&owner, first.clone(), 50.)
        .is_err());
    assert_eq!(f.niri().layout.window_lift_y(&second), 0.);

    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&owner, second.clone(), 50.)
            .unwrap(),
        50.
    );

    // A clear for a different (stale) window id must not clear the active lift.
    let other_owner = Rc::new(());
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&other_owner, first.clone(), 0.)
            .unwrap(),
        0.
    );
    assert_eq!(f.niri().layout.window_lift_y(&second), 50.);
    // A different connection cannot clear an owned lift by guessing its id.
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&other_owner, second.clone(), 0.)
            .unwrap(),
        0.
    );
    assert_eq!(f.niri().layout.window_lift_y(&second), 50.);

    // Same owner clears idempotently.
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&owner, second.clone(), 0.)
            .unwrap(),
        0.
    );
    assert_eq!(f.niri().layout.window_lift_y(&second), 0.);
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&owner, second.clone(), 0.)
            .unwrap(),
        0.
    );
}

#[test]
fn lift_clears_on_focus_move_resize_and_workspace_change() {
    let mut f = setup();
    let client = f.add_client();
    let (first_id, _) = map_window(&mut f, client, "first", (400, 300));
    f.niri_complete_animations();
    let first = f.niri().find_window_by_id(first_id).unwrap();
    let owner = Rc::new(());

    // Focus change.
    f.niri()
        .layout
        .set_window_lift(&owner, first.clone(), 80.)
        .unwrap();
    let (_second_id, _) = map_window(&mut f, client, "second", (400, 300));
    f.niri().refresh_layout();
    assert_eq!(f.niri().layout.window_lift_y(&first), 0.);

    // Re-focus the first window and lift again.
    f.niri().layout.activate_window(&first);
    f.niri().refresh_layout();
    f.niri()
        .layout
        .set_window_lift(&owner, first.clone(), 80.)
        .unwrap();
    let output = f.niri_output(1);
    let start = Point::from((100., 100.));
    assert!(f
        .niri()
        .layout
        .interactive_move_begin(first.clone(), &output, start));
    assert_eq!(f.niri().layout.window_lift_y(&first), 0.);
    f.niri().layout.interactive_move_end(&first);
    f.niri().refresh_layout();

    // Re-lift, then a layout action (resize) clears it.
    f.niri()
        .layout
        .set_window_lift(&owner, first.clone(), 80.)
        .unwrap();
    assert!(f
        .niri()
        .layout
        .interactive_resize_begin(first.clone(), crate::utils::ResizeEdge::RIGHT));
    assert_eq!(f.niri().layout.window_lift_y(&first), 0.);
    f.niri().layout.interactive_resize_end(&first);

    // Owner cleanup mirrors an IPC connection closing.
    f.niri()
        .layout
        .set_window_lift(&owner, first.clone(), 80.)
        .unwrap();
    f.niri().layout.clear_window_lift_for_owner(&owner);
    assert_eq!(f.niri().layout.window_lift_y(&first), 0.);
}

fn ipc_request(
    f: &mut Fixture,
    reader: &mut BufReader<UnixStream>,
    request: &serde_json::Value,
) -> Reply {
    let stream = reader.get_mut();
    stream
        .write_all(format!("{}\n", serde_json::to_string(request).unwrap()).as_bytes())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        f.state.server.dispatch();
        let mut line = String::new();
        if reader.read_line(&mut line).is_ok() && line.ends_with('\n') {
            return serde_json::from_str(&line).unwrap();
        }
        assert!(Instant::now() < deadline, "IPC reply timed out");
    }
}

#[test]
fn ipc_set_window_lift_replies_and_publishes_layout_event() {
    let mut f = setup();
    let name = format!("lift-test-{}-{}", std::process::id(), std::line!());
    let server = IpcServer::start(&f.niri().event_loop, Some(OsStr::new(&name))).unwrap();
    let path = server.socket_path.clone().unwrap();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();

    let client = f.add_client();
    let (id, _) = map_window(&mut f, client, "lift-ipc", (400, 300));
    f.niri_complete_animations();
    f.niri_state().ipc_refresh_layout();
    let rx = f
        .niri()
        .ipc_server
        .as_ref()
        .unwrap()
        .test_event_subscription();

    let stream = UnixStream::connect(&path).unwrap();
    stream.set_nonblocking(true).unwrap();
    let mut reader = BufReader::new(stream);

    let capabilities = ipc_request(&mut f, &mut reader, &serde_json::json!("Capabilities"));
    let Reply::Ok(Response::Capabilities(capabilities)) = capabilities else {
        panic!("unexpected capabilities reply");
    };
    assert!(capabilities.window_lift);
    assert!(capabilities.trusted_input_layer);
    assert!(capabilities.text_input_geometry);

    let reply = ipc_request(
        &mut f,
        &mut reader,
        &serde_json::json!({"SetWindowLift": {"id": id.get(), "lift": 90.0}}),
    );
    let Reply::Ok(Response::WindowLift { id: got_id, lift }) = reply else {
        panic!("unexpected SetWindowLift reply: {reply:?}");
    };
    assert_eq!(got_id, id.get());
    assert_eq!(lift, 90.);

    let window = f.niri().find_window_by_id(id).unwrap();
    assert_eq!(f.niri().layout.window_lift_y(&window), 90.);

    let mut saw_layout = false;
    while let Ok(event) = rx.try_recv() {
        if let niri_ipc::Event::WindowLayoutsChanged { changes } = event {
            for (wid, layout) in changes {
                if wid == id.get() && layout.lift_y == 90. {
                    saw_layout = true;
                }
            }
        }
    }
    assert!(
        saw_layout,
        "WindowLayoutsChanged with lift_y must be pushed"
    );

    let reply = ipc_request(
        &mut f,
        &mut reader,
        &serde_json::json!({"SetWindowLift": {"id": id.get(), "lift": 0.0}}),
    );
    assert!(matches!(
        reply,
        Reply::Ok(Response::WindowLift { id: got_id, lift: 0.0 }) if got_id == id.get()
    ));
    assert_eq!(f.niri().layout.window_lift_y(&window), 0.);

    // Invalid request is an error reply and keeps the connection usable.
    let reply = ipc_request(
        &mut f,
        &mut reader,
        &serde_json::json!({"SetWindowLift": {"id": id.get(), "lift": -5.0}}),
    );
    assert!(reply.is_err());
    let reply = ipc_request(&mut f, &mut reader, &serde_json::json!("Capabilities"));
    assert!(matches!(reply, Reply::Ok(Response::Capabilities(_))));

    // Disconnect clears an active lift.
    let reply = ipc_request(
        &mut f,
        &mut reader,
        &serde_json::json!({"SetWindowLift": {"id": id.get(), "lift": 40.0}}),
    );
    assert!(reply.is_ok());
    assert_eq!(f.niri().layout.window_lift_y(&window), 40.);
    drop(reader);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        f.state.server.dispatch();
        if f.niri().layout.window_lift_y(&window) == 0. {
            break;
        }
        assert!(Instant::now() < deadline, "lift survived IPC disconnect");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn lift_clears_on_workspace_switch_and_output_rotation() {
    use niri_config::Action;
    use smithay::backend::input::InputTime;

    let mut f = setup();
    let client = f.add_client();
    let (id, _) = map_window(&mut f, client, "ws", (400, 300));
    f.niri_complete_animations();
    let window = f.niri().find_window_by_id(id).unwrap();
    let owner = Rc::new(());

    f.niri()
        .layout
        .set_window_lift(&owner, window.clone(), 80.)
        .unwrap();
    f.niri_state()
        .do_action(Action::FocusWorkspaceDown(false), false, InputTime::now());
    f.niri().refresh_layout();
    assert_eq!(f.niri().layout.window_lift_y(&window), 0.);

    // Switch back and re-lift, then rotate the output.
    f.niri_state()
        .do_action(Action::FocusWorkspaceUp(false), false, InputTime::now());
    f.niri().refresh_layout();
    assert!(f.niri().layout.focus().is_some());
    f.niri()
        .layout
        .set_window_lift(&owner, window.clone(), 80.)
        .unwrap();
    f.niri_state().apply_transient_output_config(
        "headless-1",
        niri_ipc::OutputAction::Transform {
            transform: niri_ipc::Transform::_90,
        },
    );
    f.niri().refresh_layout();
    assert_eq!(f.niri().layout.window_lift_y(&window), 0.);
}

#[test]
fn floating_lift_keeps_size_and_position_restores() {
    let mut f = setup();
    let client = f.add_client();
    let (id, surface) = map_window(&mut f, client, "float", (300, 200));
    f.niri_complete_animations();
    let window = f.niri().find_window_by_id(id).unwrap();
    // Make it floating.
    f.niri().layout.set_window_floating(Some(&window), true);
    f.niri_complete_animations();
    let before = tile_render_rect(&mut f, id);
    let ipc_before = tile_ipc_layout(&mut f, id);
    assert!(ipc_before.pos_in_scrolling_layout.is_none());

    let owner = Rc::new(());
    let applied = f
        .niri()
        .layout
        .set_window_lift(&owner, window.clone(), 75.)
        .unwrap();
    assert_eq!(applied, 75.);
    let after = tile_render_rect(&mut f, id);
    assert_eq!(after.loc.x, before.loc.x);
    assert_eq!(after.loc.y, before.loc.y - 75.);
    assert_eq!(after.size, before.size);
    let ipc_after = tile_ipc_layout(&mut f, id);
    assert_eq!(
        ipc_after.tile_pos_in_workspace_view,
        ipc_before.tile_pos_in_workspace_view
    );
    assert_eq!(ipc_after.window_size, ipc_before.window_size);
    assert_eq!(ipc_after.lift_y, 75.);

    let _ = surface;
    f.niri().layout.clear_window_lift();
    assert_eq!(tile_render_rect(&mut f, id), before);
}
