//! Trusted text-input-v3 cursor geometry and confirmed editor-tap IPC regressions.
//!
//! Geometry is content-local, normalized out of window-geometry/subsurface offsets,
//! validated against the focused window, coalesced while typing, and cleared on
//! focus/deactivation/lock/resize. Confirmed taps supplement a missing cursor rect.

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_channel::Receiver;
use niri_ipc::{Event, Reply, Request, Response, TextInputGeometryEvent};
use smithay::backend::input::{InputEvent, InputTime, TouchSlot};
use smithay::reexports::wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ZwpTextInputV3;
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::ZwpInputMethodV2;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface as ServerSurface;
use smithay::utils::{Logical, Point, Rectangle};
use wayland_client::protocol::wl_surface::WlSurface as ClientSurface;

use super::client::{ClientId, LayerConfigureProps, LayerMargin};
use super::test_input_backend::{
    TestInputBackend, TestTouchDownEvent, TestTouchFrameEvent, TestTouchUpEvent,
};
use super::Fixture;
use crate::ipc::server::IpcServer;
use crate::window::mapped::MappedId;

const NAMESPACE: &str = "test-osk";

fn setup() -> Fixture {
    let mut f = Fixture::new();
    f.add_output(1, (800, 600));
    f.niri().trusted_shell_test_pid = Some(std::process::id());
    let server = IpcServer::start(&f.niri().event_loop, None).unwrap();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();
    let _touch = f.niri().seat.add_touch();
    f
}

fn map_layer(f: &mut Fixture, client: ClientId, rect: Rectangle<i32, Logical>) -> ClientSurface {
    let layer = f
        .client(client)
        .create_layer(None, Layer::Overlay, NAMESPACE);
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

fn add_trusted_layer(f: &mut Fixture) -> Rc<()> {
    let osk = f.add_client();
    map_layer(
        f,
        osk,
        Rectangle::new(Point::from((0, 500)), (800, 100).into()),
    );
    let owner = Rc::new(());
    f.niri()
        .set_trusted_input_layer(&owner, std::process::id(), Some(NAMESPACE.to_owned()));
    owner
}

fn subscribe_geometry(f: &mut Fixture) -> Receiver<TextInputGeometryEvent> {
    f.niri()
        .ipc_server
        .as_ref()
        .unwrap()
        .test_text_input_geometry_subscription(std::process::id(), NAMESPACE)
}

fn map_window(
    f: &mut Fixture,
    client: ClientId,
    surface_size: (u16, u16),
    geometry: (i32, i32, i32, i32),
) -> (MappedId, ClientSurface, ServerSurface) {
    let w = f.client(client).create_window();
    let surface = w.surface.clone();
    w.set_title("text-input-geometry");
    w.commit();
    f.double_roundtrip(client);

    let w = f.client(client).window(&surface);
    w.set_size(surface_size.0, surface_size.1);
    w.xdg_surface
        .set_window_geometry(geometry.0, geometry.1, geometry.2, geometry.3);
    w.attach_new_buffer();
    w.ack_last_and_commit();
    f.double_roundtrip(client);
    f.niri_complete_animations();

    let mapped = f.niri().layout.focus().unwrap();
    let id = mapped.id();
    let server_surface = mapped.toplevel().wl_surface().clone();
    (id, surface, server_surface)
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

fn send_cursor_rect(
    f: &mut Fixture,
    client: ClientId,
    text_input: &ZwpTextInputV3,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    text_input.set_cursor_rectangle(x, y, w, h);
    text_input.commit();
    f.double_roundtrip(client);
}

fn clear_event() -> TextInputGeometryEvent {
    TextInputGeometryEvent::TextInputGeometry {
        window_id: None,
        rect: None,
    }
}

fn geometry_event(id: MappedId, rect: [i32; 4]) -> TextInputGeometryEvent {
    TextInputGeometryEvent::TextInputGeometry {
        window_id: Some(id.get()),
        rect: Some(rect),
    }
}

fn tap_event(id: MappedId, point: [i32; 2]) -> TextInputGeometryEvent {
    TextInputGeometryEvent::TextInputTap {
        window_id: id.get(),
        point,
    }
}

fn recv_one(rx: &Receiver<TextInputGeometryEvent>) -> TextInputGeometryEvent {
    rx.try_recv().expect("expected a geometry event")
}

fn assert_no_event(rx: &Receiver<TextInputGeometryEvent>) {
    assert!(rx.try_recv().is_err(), "unexpected geometry event");
}

#[test]
fn trusted_shell_identity_policy_rejects_lookalikes() {
    use std::path::Path;

    use crate::niri::{cgroup_indicates_trusted_shell, shell_exe_path_is_trusted};

    let valid = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/dms.service";
    assert!(cgroup_indicates_trusted_shell(valid, 1000));
    assert!(cgroup_indicates_trusted_shell(
        "1:blkio:/\n0::/user.slice/user-1001.slice/user@1001.service/app.slice/dms.service",
        1001
    ));
    assert!(!cgroup_indicates_trusted_shell(valid, 1001));
    assert!(!cgroup_indicates_trusted_shell(
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/evil-dms.service",
        1000
    ));
    assert!(!cgroup_indicates_trusted_shell(
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/dms.service.scope",
        1000
    ));
    assert!(!cgroup_indicates_trusted_shell(
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/run-123.scope",
        1000
    ));
    assert!(!cgroup_indicates_trusted_shell(
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/kitty.scope/dms.service",
        1000
    ));
    assert!(!cgroup_indicates_trusted_shell(
        "0::/user.slice/user-1000.slice/user@1000.service/dms.service",
        1000
    ));
    assert!(!cgroup_indicates_trusted_shell(
        "0::/system.slice/dms.service",
        1000
    ));
    assert!(shell_exe_path_is_trusted(Path::new("/usr/bin/dms")));
    assert!(!shell_exe_path_is_trusted(Path::new("/tmp/dms")));
    assert!(!shell_exe_path_is_trusted(Path::new("/usr/bin/dms-evil")));
}

#[test]
#[ignore = "requires the live daily Dux shell service on this host"]
fn host_daily_dux_shell_identity_is_accepted() {
    let mut accepted = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap() {
        let Ok(entry) = entry else { continue };
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) else {
            continue;
        };
        if exe == std::path::Path::new("/usr/bin/dms")
            && crate::niri::pid_is_trusted_desktop_shell(pid)
        {
            accepted.push(pid);
        }
    }
    eprintln!("accepted daily Dux shell pids: {accepted:?}");
    assert!(
        !accepted.is_empty(),
        "no live daily Dux shell process accepted"
    );
    assert!(
        !crate::niri::pid_is_trusted_desktop_shell(std::process::id()),
        "test process must not be accepted as the daily shell"
    );
}

#[test]
fn untrusted_client_cannot_register_trust_or_subscribe_geometry() {
    let mut f = setup();
    f.niri().trusted_shell_test_pid = Some(u32::MAX);

    let name = format!("untrusted-geom-{}-{}", std::process::id(), std::line!());
    let server = IpcServer::start(&f.niri().event_loop, Some(OsStr::new(&name))).unwrap();
    let path = server.socket_path.clone().unwrap();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();

    let osk = f.add_client();
    map_layer(
        &mut f,
        osk,
        Rectangle::new(Point::from((0, 500)), (800, 100).into()),
    );
    let layer_surface = f
        .niri()
        .contents_under(Point::from((50., 550.)))
        .surface
        .expect("test layer is mapped")
        .0;
    let owner = Rc::new(());
    f.niri()
        .set_trusted_input_layer(&owner, std::process::id(), Some(NAMESPACE.to_owned()));
    assert!(!f.niri().is_trusted_input_surface(&layer_surface));
    assert!(!f
        .niri()
        .is_trusted_text_input_namespace(std::process::id(), NAMESPACE));

    let stream = UnixStream::connect(&path).unwrap();
    stream.set_nonblocking(true).unwrap();
    let mut reader = BufReader::new(stream);

    let reply = ipc_request(
        &mut f,
        &mut reader,
        &serde_json::json!({"SetTrustedInputLayer": {"namespace": NAMESPACE}}),
    );
    assert!(
        matches!(&reply, Err(err) if err == "not a trusted desktop shell process"),
        "unexpected untrusted registration reply: {reply:?}"
    );

    let request = Request::SubscribeTextInputGeometry {
        namespace: NAMESPACE.to_owned(),
    };
    let reply = ipc_request(
        &mut f,
        &mut reader,
        &serde_json::to_value(&request).unwrap(),
    );
    assert!(
        matches!(&reply, Err(err) if err == "not a trusted input layer"),
        "unexpected untrusted subscription reply: {reply:?}"
    );
}

#[test]
fn geometry_stream_clears_and_revokes_when_keyboard_layer_unmaps() {
    let mut f = setup();
    let osk = f.add_client();
    let layer_surface = map_layer(
        &mut f,
        osk,
        Rectangle::new(Point::from((0, 500)), (800, 100).into()),
    );
    let owner = Rc::new(());
    f.niri()
        .set_trusted_input_layer(&owner, std::process::id(), Some(NAMESPACE.to_owned()));
    let rx = subscribe_geometry(&mut f);

    let client = f.add_client();
    let (id, _client_surface, _server_surface) =
        map_window(&mut f, client, (300, 200), (0, 0, 300, 200));
    let (_im, text_input) = enable_text_input(&mut f, client);
    send_cursor_rect(&mut f, client, &text_input, 10, 20, 0, 16);
    assert_eq!(recv_one(&rx), geometry_event(id, [10, 20, 0, 16]));

    let layer = f.client(osk).layer(&layer_surface);
    layer.attach_null();
    layer.commit();
    f.double_roundtrip(osk);
    assert_eq!(recv_one(&rx), clear_event());

    // The revoked stream must not receive later geometry even if the layer remaps.
    send_cursor_rect(&mut f, client, &text_input, 12, 22, 0, 16);
    assert_no_event(&rx);
}

fn touch_tap(f: &mut Fixture, location: Point<f64, Logical>) {
    let slot: TouchSlot = Some(0).into();
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchDown {
            event: TestTouchDownEvent {
                time: InputTime::from_micros(0),
                slot,
                location,
            },
        });
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchFrame {
            event: TestTouchFrameEvent {
                time: InputTime::from_micros(10_000),
            },
        });
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchUp {
            event: TestTouchUpEvent {
                time: InputTime::from_micros(50_000),
                slot,
            },
        });
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchFrame {
            event: TestTouchFrameEvent {
                time: InputTime::from_micros(60_000),
            },
        });
}

fn dispatch_server_timers(f: &mut Fixture) {
    let server = &mut f.state.server;
    server
        .event_loop
        .dispatch(Duration::ZERO, &mut server.state)
        .unwrap();
}

#[test]
fn cursor_geometry_normalizes_csd_and_subsurface_and_validates() {
    let mut f = setup();
    let owner = add_trusted_layer(&mut f);
    let rx = subscribe_geometry(&mut f);

    let client = f.add_client();
    let (id, client_surface, surface) = map_window(&mut f, client, (320, 220), (10, 20, 300, 200));
    assert_eq!(
        f.niri().layout.focus().unwrap().window.geometry(),
        Rectangle::new(Point::from((10, 20)), (300, 200).into())
    );

    let (_im, text_input) = enable_text_input(&mut f, client);
    assert_no_event(&rx);

    // 24,71 raw surface coords minus CSD window geometry origin (10,20).
    send_cursor_rect(&mut f, client, &text_input, 24, 71, 0, 16);
    assert_eq!(
        recv_one(&rx),
        geometry_event(id, [14, 51, 0, 16]),
        "zero-width caret must be accepted and normalized"
    );

    // Visual lift never changes content-local cursor coordinates.
    let window = f.niri().find_window_by_id(id).unwrap();
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&owner, window, 40.)
            .unwrap(),
        40.
    );
    send_cursor_rect(&mut f, client, &text_input, 24, 101, 0, 16);
    assert_eq!(recv_one(&rx), geometry_event(id, [14, 81, 0, 16]));

    // A cursor rectangle from a subsurface adds its parent-relative position.
    let _subsurface = f
        .client(client)
        .create_positioned_subsurface(&client_surface, 5, 7);
    f.double_roundtrip(client);
    let children = smithay::wayland::compositor::get_children(&surface);
    assert_eq!(children.len(), 1);
    f.niri().on_text_input_cursor_rectangle(
        &children[0],
        Some(Rectangle::new(Point::from((15, 25)), (5, 10).into())),
    );
    assert_eq!(recv_one(&rx), geometry_event(id, [10, 12, 5, 10]));

    // Out-of-bounds or zero-area rectangles clear instead of reusing stale geometry.
    send_cursor_rect(&mut f, client, &text_input, 400, 10, 5, 5);
    assert_eq!(recv_one(&rx), clear_event());

    send_cursor_rect(&mut f, client, &text_input, 30, 40, 10, 10);
    assert_eq!(recv_one(&rx), geometry_event(id, [20, 20, 10, 10]));
    send_cursor_rect(&mut f, client, &text_input, 30, 40, 0, 0);
    assert_eq!(recv_one(&rx), clear_event());

    // Caret at the right content edge (x == width, w == 0) remains valid.
    send_cursor_rect(&mut f, client, &text_input, 310, 204, 0, 16);
    assert_eq!(recv_one(&rx), geometry_event(id, [300, 184, 0, 16]));
}

#[test]
fn horizontal_cursor_updates_coalesce_and_vertical_updates_are_immediate() {
    let mut f = setup();
    let _owner = add_trusted_layer(&mut f);
    let rx = subscribe_geometry(&mut f);

    let client = f.add_client();
    let (id, _client_surface, _surface) = map_window(&mut f, client, (300, 200), (0, 0, 300, 200));
    let (_im, text_input) = enable_text_input(&mut f, client);

    send_cursor_rect(&mut f, client, &text_input, 10, 20, 0, 16);
    assert_eq!(recv_one(&rx), geometry_event(id, [10, 20, 0, 16]));

    // Typing moves only x; no IPC event until the trailing timer fires.
    for x in [12, 14, 16] {
        send_cursor_rect(&mut f, client, &text_input, x, 20, 0, 16);
    }
    assert_no_event(&rx);

    // A vertical change publishes immediately and cancels the pending horizontal one.
    send_cursor_rect(&mut f, client, &text_input, 16, 40, 0, 16);
    assert_eq!(recv_one(&rx), geometry_event(id, [16, 40, 0, 16]));
    std::thread::sleep(Duration::from_millis(300));
    dispatch_server_timers(&mut f);
    assert_no_event(&rx);

    // Pause after horizontal typing flushes the latest rectangle once.
    for x in [18, 20] {
        send_cursor_rect(&mut f, client, &text_input, x, 40, 0, 16);
    }
    assert_no_event(&rx);
    std::thread::sleep(Duration::from_millis(300));
    dispatch_server_timers(&mut f);
    assert_eq!(recv_one(&rx), geometry_event(id, [20, 40, 0, 16]));
    assert_no_event(&rx);
}

#[test]
fn confirmed_editor_tap_is_content_local_and_lift_independent() {
    let mut f = setup();
    let owner = add_trusted_layer(&mut f);
    let rx = subscribe_geometry(&mut f);

    let client = f.add_client();
    let (id, _client_surface, surface) = map_window(&mut f, client, (320, 220), (10, 20, 300, 200));
    let (_im, text_input) = enable_text_input(&mut f, client);

    let geometry = f.niri().layout.focus().unwrap().window.geometry();
    let window_origin = f.niri().layout.window_render_location(&surface).unwrap();
    let content_origin =
        window_origin + Point::from((geometry.loc.x as f64, geometry.loc.y as f64));
    touch_tap(&mut f, content_origin + Point::from((30., 40.)));
    assert_eq!(recv_one(&rx), tap_event(id, [30, 40]));

    // Lifted hit testing maps the visual tap back to the same content point.
    let window = f.niri().find_window_by_id(id).unwrap();
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&owner, window, 40.)
            .unwrap(),
        40.
    );
    let lifted_origin = f.niri().layout.window_render_location(&surface).unwrap();
    assert_eq!(lifted_origin.x, window_origin.x);
    assert_eq!(lifted_origin.y, window_origin.y - 40.);
    let lifted_content_origin =
        lifted_origin + Point::from((geometry.loc.x as f64, geometry.loc.y as f64));
    touch_tap(&mut f, lifted_content_origin + Point::from((50., 60.)));
    assert_eq!(recv_one(&rx), tap_event(id, [50, 60]));

    // Cursor geometry wins over a tap-only anchor, and taps while geometry exists are ignored.
    send_cursor_rect(&mut f, client, &text_input, 30, 50, 0, 16);
    assert_eq!(recv_one(&rx), geometry_event(id, [20, 30, 0, 16]));
    touch_tap(&mut f, lifted_content_origin + Point::from((70., 80.)));
    assert_no_event(&rx);
}

#[test]
fn stream_clears_on_disable_and_focus_loss() {
    let mut f = setup();
    let _owner = add_trusted_layer(&mut f);
    let rx = subscribe_geometry(&mut f);

    let client = f.add_client();
    let (id, _client_surface, _surface) = map_window(&mut f, client, (300, 200), (0, 0, 300, 200));
    let (_im, text_input) = enable_text_input(&mut f, client);

    send_cursor_rect(&mut f, client, &text_input, 10, 20, 0, 16);
    assert_eq!(recv_one(&rx), geometry_event(id, [10, 20, 0, 16]));

    text_input.disable();
    text_input.commit();
    f.double_roundtrip(client);
    assert_eq!(recv_one(&rx), clear_event());

    text_input.enable();
    text_input.commit();
    f.double_roundtrip(client);
    send_cursor_rect(&mut f, client, &text_input, 12, 22, 0, 16);
    assert_eq!(recv_one(&rx), geometry_event(id, [12, 22, 0, 16]));

    // Re-enabling without a new cursor rect is a new edit session and clears old geometry.
    text_input.enable();
    text_input.commit();
    f.double_roundtrip(client);
    assert_eq!(recv_one(&rx), clear_event());

    send_cursor_rect(&mut f, client, &text_input, 14, 24, 0, 16);
    assert_eq!(recv_one(&rx), geometry_event(id, [14, 24, 0, 16]));

    // Focusing another window clears the old window's stream state immediately.
    let (_second, _client_second, _server_second) =
        map_window(&mut f, client, (300, 200), (0, 0, 300, 200));
    assert_eq!(recv_one(&rx), clear_event());

    // Stale requests from the old window cannot reuse its geometry.
    send_cursor_rect(&mut f, client, &text_input, 40, 60, 0, 16);
    assert_no_event(&rx);
}

#[test]
fn stream_clears_on_lock_and_window_content_resize() {
    let mut f = setup();
    let _owner = add_trusted_layer(&mut f);
    let rx = subscribe_geometry(&mut f);

    let client = f.add_client();
    let (id, _client_surface, _surface) =
        map_window(&mut f, client, (320, 220), (10, 20, 300, 200));
    let (_im, text_input) = enable_text_input(&mut f, client);
    send_cursor_rect(&mut f, client, &text_input, 24, 71, 0, 16);
    assert_eq!(recv_one(&rx), geometry_event(id, [14, 51, 0, 16]));

    // Locking retracts edit focus and clears geometry.
    let locker = f.add_client();
    let c = f.client(locker);
    let _lock = c
        .state
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&c.qh, ());
    f.double_roundtrip(locker);
    if let crate::niri::LockState::WaitingForSurfaces {
        confirmation,
        deadline_token,
    } = std::mem::take(&mut f.niri().lock_state)
    {
        f.niri().event_loop.remove(deadline_token);
        f.niri().lock_state = crate::niri::LockState::Locking(confirmation);
    }
    assert!(f.niri().is_locked());
    assert!(!f
        .niri()
        .is_trusted_text_input_namespace(std::process::id(), NAMESPACE));
    assert_eq!(recv_one(&rx), clear_event());

    // Fresh unlocked fixture for resize invalidation.
    let mut f = setup();
    let _owner = add_trusted_layer(&mut f);
    let rx = subscribe_geometry(&mut f);
    let client = f.add_client();
    let (id, client_surface, _surface) = map_window(&mut f, client, (320, 220), (10, 20, 300, 200));
    let (_im, text_input) = enable_text_input(&mut f, client);
    send_cursor_rect(&mut f, client, &text_input, 24, 71, 0, 16);
    assert_eq!(recv_one(&rx), geometry_event(id, [14, 51, 0, 16]));

    let w = f.client(client).window(&client_surface);
    w.set_size(340, 240);
    w.xdg_surface.set_window_geometry(10, 20, 320, 220);
    w.attach_new_buffer();
    w.commit();
    f.double_roundtrip(client);
    f.niri().validate_text_input_geometry();
    assert_eq!(recv_one(&rx), clear_event());
    assert_no_event(&rx);
}

#[test]
fn initial_activation_tap_is_first_ipc_snapshot_and_retap_updates() {
    let mut f = setup();
    let name = format!("geom-activation-{}-{}", std::process::id(), std::line!());
    let server = IpcServer::start(&f.niri().event_loop, Some(OsStr::new(&name))).unwrap();
    let path = server.socket_path.clone().unwrap();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();
    let _owner = add_trusted_layer(&mut f);
    let events = f
        .niri()
        .ipc_server
        .as_ref()
        .unwrap()
        .test_event_subscription();

    let client = f.add_client();
    let (id, _client_surface, surface) = map_window(&mut f, client, (320, 220), (10, 20, 300, 200));
    let geometry = f.niri().layout.focus().unwrap().window.geometry();
    let origin = f.niri().layout.window_render_location(&surface).unwrap();
    let content_origin = origin + Point::from((geometry.loc.x as f64, geometry.loc.y as f64));

    // DroidLoom never sends set_cursor_rectangle: the activating tap completes first, then the
    // editor enables text input, then DMS maps the keyboard and subscribes.
    touch_tap(&mut f, content_origin + Point::from((30., 40.)));
    let (_input_method, text_input) = enable_text_input(&mut f, client);

    let mut retapped = false;
    while let Ok(event) = events.try_recv() {
        if matches!(event, Event::TextInputRetapped {}) {
            retapped = true;
        }
    }
    assert!(
        !retapped,
        "initial activation must not be promoted to TextInputRetapped"
    );

    let stream = UnixStream::connect(&path).unwrap();
    stream.set_nonblocking(true).unwrap();
    let mut reader = BufReader::new(stream);
    let request = Request::SubscribeTextInputGeometry {
        namespace: NAMESPACE.to_owned(),
    };
    let reply = ipc_request(
        &mut f,
        &mut reader,
        &serde_json::to_value(&request).unwrap(),
    );
    assert!(
        matches!(reply, Ok(Response::Handled)),
        "unexpected subscribe reply: {reply:?}"
    );
    assert_eq!(
        read_geometry_event(&mut f, &mut reader),
        tap_event(id, [30, 40])
    );

    // A retap after subscription updates the anchor in place.
    touch_tap(&mut f, content_origin + Point::from((55., 65.)));
    assert_eq!(
        read_geometry_event(&mut f, &mut reader),
        tap_event(id, [55, 65])
    );

    // Real caret geometry arrives later and immediately replaces the tap fallback.
    send_cursor_rect(&mut f, client, &text_input, 30, 50, 0, 16);
    assert_eq!(
        read_geometry_event(&mut f, &mut reader),
        geometry_event(id, [20, 30, 0, 16])
    );
    assert!(f.niri().text_input_tap.is_none());
}

#[test]
fn activation_before_touch_up_publishes_tap_without_retapped_event() {
    let mut f = setup();
    let _owner = add_trusted_layer(&mut f);
    let events = f
        .niri()
        .ipc_server
        .as_ref()
        .unwrap()
        .test_event_subscription();

    let client = f.add_client();
    let (id, _client_surface, surface) = map_window(&mut f, client, (320, 220), (10, 20, 300, 200));
    let geometry = f.niri().layout.focus().unwrap().window.geometry();
    let origin = f.niri().layout.window_render_location(&surface).unwrap();
    let content_origin = origin + Point::from((geometry.loc.x as f64, geometry.loc.y as f64));
    let point = content_origin + Point::from((25., 35.));

    let slot: TouchSlot = Some(0).into();
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchDown {
            event: TestTouchDownEvent {
                time: InputTime::from_micros(0),
                slot,
                location: point,
            },
        });
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchFrame {
            event: TestTouchFrameEvent {
                time: InputTime::from_micros(10_000),
            },
        });
    // Enable commits before touch-up, as some clients do on press.
    let (_input_method, _text_input) = enable_text_input(&mut f, client);
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchUp {
            event: TestTouchUpEvent {
                time: InputTime::from_micros(50_000),
                slot,
            },
        });
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchFrame {
            event: TestTouchFrameEvent {
                time: InputTime::from_micros(60_000),
            },
        });

    let mut retapped = false;
    while let Ok(event) = events.try_recv() {
        if matches!(event, Event::TextInputRetapped {}) {
            retapped = true;
        }
    }
    assert!(!retapped, "activation tap before touch-up must not retap");
    assert_eq!(
        f.niri().text_input_stream_snapshot(),
        tap_event(id, [25, 35])
    );
}

fn tap_location_at_content(
    f: &mut Fixture,
    surface: &ServerSurface,
    x: f64,
    y: f64,
) -> Point<f64, Logical> {
    let geometry = f.niri().layout.focus().unwrap().window.geometry();
    let origin = f.niri().layout.window_render_location(surface).unwrap();
    origin + Point::from((geometry.loc.x as f64 + x, geometry.loc.y as f64 + y))
}

#[test]
fn activating_tap_negative_boundaries_drop_stale_points() {
    // Next touch invalidates the completed activation tap before it can be published.
    let mut f = setup();
    let _owner = add_trusted_layer(&mut f);
    let client = f.add_client();
    let (_id, _client_surface, surface) =
        map_window(&mut f, client, (320, 220), (10, 20, 300, 200));
    let first = tap_location_at_content(&mut f, &surface, 30., 40.);
    let second = tap_location_at_content(&mut f, &surface, 50., 60.);
    touch_tap(&mut f, first);
    assert!(f.niri().pending_activation_tap.is_some());
    let slot: TouchSlot = Some(0).into();
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchDown {
            event: TestTouchDownEvent {
                time: InputTime::from_micros(0),
                slot,
                location: second,
            },
        });
    assert!(
        f.niri().pending_activation_tap.is_none(),
        "next touch must invalidate the old activation tap"
    );
    // A long press is not a tap; nothing is retained for activation.
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::TouchUp {
            event: TestTouchUpEvent {
                time: InputTime::from_micros(600_000),
                slot,
            },
        });
    let (_input_method, _text_input) = enable_text_input(&mut f, client);
    assert_eq!(f.niri().text_input_stream_snapshot(), clear_event());

    // Unactivated timeout drops the pending tap.
    let mut f = setup();
    let _owner = add_trusted_layer(&mut f);
    let client = f.add_client();
    let (_id, _client_surface, surface) =
        map_window(&mut f, client, (320, 220), (10, 20, 300, 200));
    let point = tap_location_at_content(&mut f, &surface, 30., 40.);
    touch_tap(&mut f, point);
    let (tap, _) = f.niri().pending_activation_tap.take().unwrap();
    f.niri().pending_activation_tap = Some((tap, Instant::now() - Duration::from_secs(3)));
    let (_input_method, _text_input) = enable_text_input(&mut f, client);
    assert_eq!(f.niri().text_input_stream_snapshot(), clear_event());

    // Focus change to another window drops the old window's activation tap.
    let mut f = setup();
    let _owner = add_trusted_layer(&mut f);
    let client = f.add_client();
    let (_id, _client_surface, surface) =
        map_window(&mut f, client, (320, 220), (10, 20, 300, 200));
    let point = tap_location_at_content(&mut f, &surface, 30., 40.);
    touch_tap(&mut f, point);
    let (_second_id, _second_surface, _second_server_surface) =
        map_window(&mut f, client, (300, 200), (0, 0, 300, 200));
    assert!(f.niri().pending_activation_tap.is_none());
    let (_input_method, _text_input) = enable_text_input(&mut f, client);
    assert_eq!(f.niri().text_input_stream_snapshot(), clear_event());

    // Window size change invalidates the pending point.
    let mut f = setup();
    let _owner = add_trusted_layer(&mut f);
    let client = f.add_client();
    let (_id, client_surface, surface) = map_window(&mut f, client, (320, 220), (10, 20, 300, 200));
    let point = tap_location_at_content(&mut f, &surface, 30., 40.);
    touch_tap(&mut f, point);
    let w = f.client(client).window(&client_surface);
    w.set_size(340, 240);
    w.xdg_surface.set_window_geometry(10, 20, 320, 220);
    w.attach_new_buffer();
    w.commit();
    f.double_roundtrip(client);
    f.niri().validate_text_input_geometry();
    assert!(f.niri().pending_activation_tap.is_none());
    let (_input_method, _text_input) = enable_text_input(&mut f, client);
    assert_eq!(f.niri().text_input_stream_snapshot(), clear_event());

    // Locking drops the pending activation tap immediately.
    let mut f = setup();
    let _owner = add_trusted_layer(&mut f);
    let client = f.add_client();
    let (_id, _client_surface, surface) =
        map_window(&mut f, client, (320, 220), (10, 20, 300, 200));
    let point = tap_location_at_content(&mut f, &surface, 30., 40.);
    touch_tap(&mut f, point);
    assert!(f.niri().pending_activation_tap.is_some());
    let locker = f.add_client();
    let c = f.client(locker);
    let _lock = c
        .state
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&c.qh, ());
    f.double_roundtrip(locker);
    if let crate::niri::LockState::WaitingForSurfaces {
        confirmation,
        deadline_token,
    } = std::mem::take(&mut f.niri().lock_state)
    {
        f.niri().event_loop.remove(deadline_token);
        f.niri().lock_state = crate::niri::LockState::Locking(confirmation);
    }
    assert!(f.niri().pending_activation_tap.is_none());
    assert_eq!(f.niri().text_input_stream_snapshot(), clear_event());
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
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn read_geometry_event(
    f: &mut Fixture,
    reader: &mut BufReader<UnixStream>,
) -> TextInputGeometryEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        f.state.server.dispatch();
        let mut line = String::new();
        if reader.read_line(&mut line).is_ok() && line.ends_with('\n') {
            return serde_json::from_str(&line).unwrap();
        }
        assert!(Instant::now() < deadline, "geometry event timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn trusted_geometry_stream_subscription_auth_snapshot_and_revoke() {
    let mut f = setup();
    let name = format!("geom-test-{}-{}", std::process::id(), std::line!());
    let server = IpcServer::start(&f.niri().event_loop, Some(OsStr::new(&name))).unwrap();
    let path = server.socket_path.clone().unwrap();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();

    let stream = UnixStream::connect(&path).unwrap();
    stream.set_nonblocking(true).unwrap();
    let mut reader = BufReader::new(stream);

    let reply = ipc_request(&mut f, &mut reader, &serde_json::json!("Capabilities"));
    let Reply::Ok(Response::Capabilities(capabilities)) = reply else {
        panic!("unexpected capabilities reply: {reply:?}");
    };
    assert!(capabilities.text_input_geometry);

    let reply = ipc_request(
        &mut f,
        &mut reader,
        &serde_json::json!({"SubscribeTextInputGeometry": {"namespace": ""}}),
    );
    assert!(
        matches!(&reply, Err(err) if err == "invalid input layer namespace"),
        "unexpected invalid namespace reply: {reply:?}"
    );

    let reply = ipc_request(
        &mut f,
        &mut reader,
        &serde_json::json!({"SubscribeTextInputGeometry": {"namespace": NAMESPACE}}),
    );
    assert!(
        matches!(&reply, Err(err) if err == "not a trusted input layer"),
        "unexpected untrusted reply: {reply:?}"
    );

    // Registering trust on the request connection (same process) authorizes the dedicated socket.
    let owner = add_trusted_layer(&mut f);
    let request = Request::SubscribeTextInputGeometry {
        namespace: NAMESPACE.to_owned(),
    };
    let reply = ipc_request(
        &mut f,
        &mut reader,
        &serde_json::to_value(&request).unwrap(),
    );
    assert!(
        matches!(reply, Ok(Response::Handled)),
        "unexpected subscribe reply: {reply:?}"
    );
    assert_eq!(read_geometry_event(&mut f, &mut reader), clear_event());

    let client = f.add_client();
    let (id, _client_surface, _surface) = map_window(&mut f, client, (300, 200), (0, 0, 300, 200));
    let (_im, text_input) = enable_text_input(&mut f, client);
    send_cursor_rect(&mut f, client, &text_input, 10, 20, 0, 16);
    assert_eq!(
        read_geometry_event(&mut f, &mut reader),
        geometry_event(id, [10, 20, 0, 16])
    );

    // Revoking the trusted namespace sends a clear and revokes the existing stream.
    f.niri()
        .set_trusted_input_layer(&owner, std::process::id(), None);
    assert_eq!(read_geometry_event(&mut f, &mut reader), clear_event());

    // Re-registering trust does not silently revive the revoked stream; a new subscription gets
    // the current snapshot instead.
    f.niri()
        .set_trusted_input_layer(&owner, std::process::id(), Some(NAMESPACE.to_owned()));
    send_cursor_rect(&mut f, client, &text_input, 14, 22, 0, 16);
    for _ in 0..4 {
        f.state.server.dispatch();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    assert!(line.is_empty(), "revoked stream received: {line}");

    let stream2 = UnixStream::connect(&path).unwrap();
    stream2.set_nonblocking(true).unwrap();
    let mut reader2 = BufReader::new(stream2);
    let reply = ipc_request(
        &mut f,
        &mut reader2,
        &serde_json::to_value(&request).unwrap(),
    );
    assert!(matches!(reply, Ok(Response::Handled)));
    assert_eq!(
        read_geometry_event(&mut f, &mut reader2),
        geometry_event(id, [14, 22, 0, 16])
    );
}
