//! Trusted local input-layer interaction and popup/focus preservation regressions.
//!
//! Clicking the on-screen keyboard overlay must not activate a window underneath,
//! change application keyboard focus, or dismiss an app's xdg_popup grab. Only an
//! explicitly registered same-process layer namespace gets the popup-grab exception.

use std::rc::Rc;

use smithay::backend::input::{ButtonState, InputEvent, InputTime, MouseButton, TouchSlot};
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity,
};
use smithay::utils::{Logical, Point, Rectangle};
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::{ClientId, LayerConfigureProps, LayerMargin};
use super::test_input_backend::{
    TestInputBackend, TestPointerButtonEvent, TestPointerMotionEvent, TestTouchDownEvent,
    TestTouchFrameEvent, TestTouchUpEvent,
};
use super::Fixture;
use crate::niri::KeyboardFocus;
use crate::window::mapped::MappedId;

fn setup() -> Fixture {
    let mut f = Fixture::new();
    f.add_output(1, (800, 600));
    f.niri().trusted_shell_test_pid = Some(std::process::id());
    let _touch = f.niri().seat.add_touch();
    f
}

fn map_window(
    f: &mut Fixture,
    client: ClientId,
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

fn grab_popup(f: &mut Fixture, client: ClientId, parent: &WlSurface) {
    let popup_surface = {
        let popup = f.client(client).create_grabbed_popup(parent, 1);
        let surface = popup.surface.clone();
        surface.commit();
        surface
    };
    f.double_roundtrip(client);
    let _ = popup_surface;
    assert!(f.niri().popup_grab.is_some(), "popup grab must be active");
}

fn popup_done(f: &mut Fixture, client: ClientId) -> bool {
    f.client(client).state.popups.iter().any(|popup| popup.done)
}

fn focus_is(f: &mut Fixture, id: MappedId) -> bool {
    f.niri().layout.focus().is_some_and(|w| w.id() == id)
}

#[test]
fn trusted_layer_click_keeps_popup_focus_and_text_input() {
    let mut f = setup();
    let app = f.add_client();
    let (app_id, app_surface) = map_window(&mut f, app, "app", (500, 400));
    f.niri_complete_animations();

    // Enable text-input-v3 focus on the app.
    let _input_method = f.client(app).create_input_method();
    f.double_roundtrip(app);
    let text_input = f.client(app).create_text_input();
    text_input.enable();
    text_input.commit();
    f.double_roundtrip(app);
    f.niri_state().update_keyboard_focus();
    assert!(f.niri().text_input_active);
    assert!(matches!(
        f.niri().keyboard_focus,
        KeyboardFocus::Layout { .. }
    ));

    // Setting/clearing a visual lift never changes keyboard or text-input focus.
    let app_window = f.niri().find_window_by_id(app_id).unwrap();
    let lift_owner = Rc::new(());
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&lift_owner, app_window.clone(), 40.)
            .unwrap(),
        40.
    );
    assert!(focus_is(&mut f, app_id));
    assert!(f.niri().text_input_active);
    assert!(matches!(
        f.niri().keyboard_focus,
        KeyboardFocus::Layout { .. }
    ));
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&lift_owner, app_window, 0.)
            .unwrap(),
        0.
    );
    assert!(f.niri().text_input_active);

    grab_popup(&mut f, app, &app_surface);

    let osk = f.add_client();
    map_layer(
        &mut f,
        osk,
        "test-osk",
        Rectangle::new(Point::from((100, 150)), (300, 200).into()),
    );
    let owner = Rc::new(());
    f.niri()
        .set_trusted_input_layer(&owner, std::process::id(), Some("test-osk".into()));
    let point = Point::from((150., 200.));
    let layer_surface = f.niri().contents_under(point).surface.unwrap().0;
    assert!(f.niri().is_trusted_input_surface(&layer_surface));

    assert!(f.niri().contents_under(point).layer.is_some());

    click(&mut f, point);
    f.double_roundtrip(app);
    assert!(
        !popup_done(&mut f, app),
        "trusted OSK click must not dismiss popup"
    );
    assert!(focus_is(&mut f, app_id), "app focus must remain");
    assert!(f.niri().text_input_active, "text input focus must remain");
    assert!(matches!(
        f.niri().keyboard_focus,
        KeyboardFocus::Layout { .. }
    ));

    touch_tap(&mut f, point);
    f.double_roundtrip(app);
    assert!(
        !popup_done(&mut f, app),
        "trusted OSK touch must not dismiss popup"
    );
    assert!(focus_is(&mut f, app_id));
    assert!(f.niri().text_input_active);
    assert!(matches!(
        f.niri().keyboard_focus,
        KeyboardFocus::Layout { .. }
    ));

    // An untrusted layer namespace is not exempt: clicking it dismisses the popup.
    let other = f.add_client();
    map_layer(
        &mut f,
        other,
        "untrusted-layer",
        Rectangle::new(Point::from((500, 300)), (150, 150).into()),
    );
    let other_point = Point::from((550., 350.));
    assert!(f.niri().contents_under(other_point).layer.is_some());
    click(&mut f, other_point);
    f.double_roundtrip(app);
    assert!(
        popup_done(&mut f, app),
        "untrusted layer click must dismiss popup"
    );
    assert!(focus_is(&mut f, app_id));
}

#[test]
fn overlay_click_does_not_activate_window_underneath() {
    let mut f = setup();
    let app = f.add_client();
    let (first_id, _) = map_window(&mut f, app, "first", (400, 300));
    let (second_id, _) = map_window(&mut f, app, "second", (400, 300));
    f.niri_complete_animations();
    assert!(focus_is(&mut f, second_id));

    let first_rect = f
        .niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id().get() == first_id.get())
        .map(|(tile, pos, _)| Rectangle::new(pos, tile.animated_tile_size()))
        .unwrap();
    let click_point = Point::from((first_rect.loc.x + 100., first_rect.loc.y + 100.));

    let osk = f.add_client();
    map_layer(
        &mut f,
        osk,
        "test-osk",
        Rectangle::new(
            Point::from((first_rect.loc.x as i32, (first_rect.loc.y + 20.) as i32)),
            (first_rect.size.w as i32, 200).into(),
        ),
    );
    let owner = Rc::new(());
    f.niri()
        .set_trusted_input_layer(&owner, std::process::id(), Some("test-osk".into()));

    assert!(f.niri().contents_under(click_point).layer.is_some());
    click(&mut f, click_point);
    assert!(
        focus_is(&mut f, second_id),
        "clicking overlay over first window must not focus it"
    );
}

#[test]
fn trusted_layer_click_on_other_output_or_locked_is_not_trusted() {
    let mut f = setup();
    let app = f.add_client();
    let (app_id, app_surface) = map_window(&mut f, app, "app", (500, 400));
    f.niri_complete_animations();
    grab_popup(&mut f, app, &app_surface);

    let osk = f.add_client();
    map_layer(
        &mut f,
        osk,
        "test-osk",
        Rectangle::new(Point::from((100, 150)), (300, 200).into()),
    );
    let point = Point::from((150., 200.));
    let layer_surface = f.niri().contents_under(point).surface.unwrap().0;
    let owner = Rc::new(());
    f.niri()
        .set_trusted_input_layer(&owner, std::process::id(), Some("test-osk".into()));
    assert!(f.niri().is_trusted_input_surface(&layer_surface));

    // Locking the session removes trust immediately.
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
    assert!(!f.niri().is_trusted_input_surface(&layer_surface));
    assert!(!focus_is(&mut f, app_id) || f.niri().is_locked());
}

#[test]
fn text_input_survives_keyboard_layer_map_unmap_and_lift() {
    let mut f = setup();
    let app = f.add_client();
    let (app_id, _) = map_window(&mut f, app, "app", (500, 400));
    f.niri_complete_animations();
    let app_window = f.niri().find_window_by_id(app_id).unwrap();

    let _input_method = f.client(app).create_input_method();
    f.double_roundtrip(app);
    let text_input = f.client(app).create_text_input();
    text_input.enable();
    text_input.commit();
    f.double_roundtrip(app);
    f.niri_state().update_keyboard_focus();
    assert!(f.niri().text_input_active);
    assert!(matches!(
        f.niri().keyboard_focus,
        KeyboardFocus::Layout { .. }
    ));
    let rect_before = f
        .niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id().get() == app_id.get())
        .map(|(tile, pos, _)| Rectangle::new(pos, tile.animated_tile_size()))
        .unwrap();

    // Opening the non-focusable keyboard layer must not alter text-input edit focus,
    // keyboard focus, or the app layout geometry.
    let osk = f.add_client();
    let layer_surface = map_layer(
        &mut f,
        osk,
        "test-osk",
        Rectangle::new(Point::from((0, 0)), (800, 600).into()),
    );
    let owner = Rc::new(());
    f.niri()
        .set_trusted_input_layer(&owner, std::process::id(), Some("test-osk".into()));
    assert!(f.niri().text_input_active);
    assert!(focus_is(&mut f, app_id));
    assert!(matches!(
        f.niri().keyboard_focus,
        KeyboardFocus::Layout { .. }
    ));
    let rect_layer = f
        .niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id().get() == app_id.get())
        .map(|(tile, pos, _)| Rectangle::new(pos, tile.animated_tile_size()))
        .unwrap();
    assert_eq!(
        rect_layer, rect_before,
        "keyboard layer must not resize app"
    );

    // Visual lift also leaves text-input focus and layout geometry unchanged.
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&owner, app_window.clone(), 90.)
            .unwrap(),
        90.
    );
    assert!(f.niri().text_input_active);
    assert!(focus_is(&mut f, app_id));
    assert!(matches!(
        f.niri().keyboard_focus,
        KeyboardFocus::Layout { .. }
    ));
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&owner, app_window.clone(), 0.)
            .unwrap(),
        0.
    );
    assert!(f.niri().text_input_active);

    // Hiding/destroying the keyboard layer keeps the edit focus alive.
    let layer = f.client(osk).layer(&layer_surface);
    layer.attach_null();
    layer.commit();
    f.double_roundtrip(osk);
    assert!(f.niri().text_input_active);
    assert!(focus_is(&mut f, app_id));
    assert!(matches!(
        f.niri().keyboard_focus,
        KeyboardFocus::Layout { .. }
    ));
}

#[test]
fn trusted_keyboard_unmap_clears_lift() {
    let mut f = setup();
    let app = f.add_client();
    let (app_id, _) = map_window(&mut f, app, "app", (500, 400));
    f.niri_complete_animations();
    let app_window = f.niri().find_window_by_id(app_id).unwrap();

    let osk = f.add_client();
    let layer_surface = map_layer(
        &mut f,
        osk,
        "test-osk",
        Rectangle::new(Point::from((100, 150)), (300, 200).into()),
    );
    let owner = Rc::new(());
    f.niri()
        .set_trusted_input_layer(&owner, std::process::id(), Some("test-osk".into()));
    assert_eq!(
        f.niri()
            .layout
            .set_window_lift(&owner, app_window.clone(), 55.)
            .unwrap(),
        55.
    );

    let layer = f.client(osk).layer(&layer_surface);
    layer.attach_null();
    layer.commit();
    f.double_roundtrip(osk);
    assert_eq!(f.niri().layout.window_lift_y(&app_window), 0.);
}

#[test]
fn trusted_input_layer_registration_is_connection_owned() {
    use std::ffi::OsStr;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    use crate::ipc::server::IpcServer;

    let mut f = setup();
    let name = format!("trust-test-{}-{}", std::process::id(), std::line!());
    let server = IpcServer::start(&f.niri().event_loop, Some(OsStr::new(&name))).unwrap();
    let path = server.socket_path.clone().unwrap();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();

    let osk = f.add_client();
    map_layer(
        &mut f,
        osk,
        "test-osk",
        Rectangle::new(Point::from((100, 150)), (300, 200).into()),
    );
    let layer_surface = f
        .niri()
        .contents_under(Point::from((150., 200.)))
        .surface
        .unwrap()
        .0;
    assert!(!f.niri().is_trusted_input_surface(&layer_surface));

    let stream = UnixStream::connect(&path).unwrap();
    stream.set_nonblocking(true).unwrap();
    let mut reader = BufReader::new(stream);
    let request = serde_json::json!({"SetTrustedInputLayer": {"namespace": "test-osk"}});
    reader
        .get_mut()
        .write_all(format!("{}\n", serde_json::to_string(&request).unwrap()).as_bytes())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        f.state.server.dispatch();
        let mut line = String::new();
        if reader.read_line(&mut line).is_ok() && line.ends_with('\n') {
            let reply: niri_ipc::Reply = serde_json::from_str(&line).unwrap();
            assert!(reply.is_ok(), "{reply:?}");
            break;
        }
        assert!(Instant::now() < deadline, "trust reply timed out");
    }

    assert!(f.niri().is_trusted_input_surface(&layer_surface));
    // Another namespace is not trusted.
    let other = f.add_client();
    map_layer(
        &mut f,
        other,
        "other-osk",
        Rectangle::new(Point::from((500, 150)), (100, 100).into()),
    );
    let other_surface = f
        .niri()
        .contents_under(Point::from((550., 200.)))
        .surface
        .unwrap()
        .0;
    assert!(!f.niri().is_trusted_input_surface(&other_surface));

    drop(reader);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        f.state.server.dispatch();
        if !f.niri().is_trusted_input_surface(&layer_surface) {
            break;
        }
        assert!(Instant::now() < deadline, "trust survived IPC disconnect");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn layer_click_on_unfocused_output_focuses_output_without_activating_underneath() {
    let mut f = Fixture::new();
    f.add_output(1, (800, 600));
    f.add_output(2, (800, 600));

    let out1 = f.niri_output(1);
    let out2 = f.niri_output(2);
    let out1_name = out1.name();
    let out1_geo = f.niri().global_space.output_geometry(&out1).unwrap();
    let out2_geo = f.niri().global_space.output_geometry(&out2).unwrap();

    let app = f.add_client();
    f.niri_focus_output(1);
    let (win1_first, _) = map_window(&mut f, app, "out1-first", (350, 300));
    let (win1_second, _) = map_window(&mut f, app, "out1-second", (350, 300));
    f.niri_complete_animations();
    assert!(focus_is(&mut f, win1_second));

    let win1_first_rect = f
        .niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id().get() == win1_first.get())
        .map(|(tile, pos, _)| Rectangle::new(pos, tile.animated_tile_size()))
        .unwrap();

    f.niri_focus_output(2);
    let (win2_id, _) = map_window(&mut f, app, "out2-win", (400, 300));
    f.niri_complete_animations();
    assert_eq!(f.niri().layout.active_output(), Some(&out2));
    assert!(focus_is(&mut f, win2_id));

    let shell = f.add_client();
    f.roundtrip(shell);
    let out1_wl = f.client(shell).output(&out1_name);
    let layer = f
        .client(shell)
        .create_layer(Some(&out1_wl), Layer::Top, "test-bar");
    let layer_surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Top | Anchor::Left),
        size: Some((800, 40)),
        kb_interactivity: Some(KeyboardInteractivity::None),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(shell);
    let layer = f.client(shell).layer(&layer_surface);
    layer.attach_new_buffer();
    layer.set_size(800, 40);
    layer.ack_last_and_commit();
    f.double_roundtrip(shell);

    let bar_point = Point::from((
        out1_geo.loc.x as f64 + win1_first_rect.loc.x + 100.,
        out1_geo.loc.y as f64 + 20.,
    ));
    assert!(out1_geo.to_f64().contains(bar_point));
    assert!(!out2_geo.to_f64().contains(bar_point));
    assert!(f.niri().contents_under(bar_point).layer.is_some());

    click(&mut f, bar_point);
    assert_eq!(
        f.niri().layout.active_output(),
        Some(&out1),
        "clicking a layer surface on output 1 must focus output 1"
    );
    assert!(
        focus_is(&mut f, win1_second),
        "clicking a layer surface above an unfocused window must not activate that window"
    );
}
