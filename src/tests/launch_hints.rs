//! Shell launch hints: which toplevel owns a click's origin, and when.
//!
//! The shell drops `{app_id, origin, created}` files into
//! `$XDG_RUNTIME_DIR/niri/launch-hints` before exec'ing the app. niri reads one
//! at the first initial configure and keeps the origin for the window's first
//! buffer, so a cold start that takes seconds still folds out of the clicked
//! icon. These tests pin that hand-off: the origin has to survive an arbitrary
//! gap between the initial configure and the map, and it must not be spent by a
//! window that did not come from the launch.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use niri_config::Config;
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_surface::WlSurface;

use super::client::ClientId;
use super::Fixture;
use crate::window::mapped::MappedId;

const APP_ID: &str = "niri-hint-dock-launch";
const ORIGIN: [f64; 2] = [120., 520.];

fn setup() -> Fixture {
    let config = Config::parse_mem(
        r#"
        layout { gaps 0; border { off; }; focus-ring { off; }; shadow { off; }; }
        hotkey-overlay { skip-at-startup; }
        animations {
            window-open { duration-ms 1000; curve "linear"; from-pointer; }
        }
        "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (800, 600));
    f
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn hint_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("niri-launch-hints-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_hint(
    dir: &Path,
    name: &str,
    app_id: &str,
    origin: [f64; 2],
    created: u64,
    card: bool,
) -> PathBuf {
    let path = dir.join(format!("{name}.json"));
    let payload = format!(
        r#"{{"app_id":"{app_id}","origin":[{},{}],"icon_size":32,"shell_placeholder":{card},"created":{created}}}"#,
        origin[0], origin[1]
    );
    std::fs::write(&path, payload).unwrap();
    path
}

/// Creates a toplevel and commits without a buffer, i.e. gets the initial
/// configure (where niri reads the hint) but does not map yet.
fn create_configured_window(f: &mut Fixture, app_id: Option<&str>) -> (ClientId, WlSurface) {
    let client = f.add_client();
    let w = f.client(client).create_window();
    let surface = w.surface.clone();
    if let Some(app_id) = app_id {
        w.xdg_toplevel.set_app_id(app_id.into());
    }
    w.commit();
    f.double_roundtrip(client);
    (client, surface)
}

/// Commits the first buffer: the window maps and the open animation starts.
fn map_window(f: &mut Fixture, client: ClientId, surface: &WlSurface) -> MappedId {
    let w = f.client(client).window(surface);
    w.attach_new_buffer();
    w.set_size(240, 180);
    w.ack_last_and_commit();
    f.double_roundtrip(client);
    f.niri().layout.focus().unwrap().id()
}

fn tile_open_origin(f: &mut Fixture, id: MappedId) -> Option<Point<f64, Logical>> {
    f.niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id() == id)
        .and_then(|(tile, _, _)| tile.open_origin())
}

fn tile_is_placeholder_hidden(f: &mut Fixture, id: MappedId) -> bool {
    f.niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id() == id)
        .is_some_and(|(tile, _, _)| tile.is_placeholder_hidden())
}

fn tile_open_icon_size(f: &mut Fixture, id: MappedId) -> f64 {
    f.niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id() == id)
        .map(|(tile, _, _)| tile.open_icon_size())
        .unwrap()
}

#[test]
fn hint_origin_survives_from_initial_configure_to_a_slow_first_frame() {
    let mut f = setup();
    let dir = hint_dir("late-frame");
    let hint = write_hint(&dir, "launch", APP_ID, ORIGIN, now_ms(), false);
    f.niri().launch_hint_dir = Some(dir.clone());

    let (client, surface) = create_configured_window(&mut f, Some(APP_ID));

    // The hint is one-shot: the window that requested the initial configure owns
    // it, so a later window of the app cannot be morphed out of this click.
    assert!(
        !hint.exists(),
        "the initial configure must consume the hint"
    );

    // The app is slow to produce its first frame; that gap must not cost the
    // animation, because the origin was already read.
    let id = map_window(&mut f, client, &surface);
    assert_eq!(
        tile_open_origin(&mut f, id),
        Some(Point::from((ORIGIN[0], ORIGIN[1]))),
        "a late first frame must still fold out of the launch origin"
    );
    assert_eq!(tile_open_icon_size(&mut f, id), 32.);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn expired_hint_is_removed_and_does_not_animate() {
    let mut f = setup();
    let dir = hint_dir("expired");
    let created = now_ms() - 31_000;
    let hint = write_hint(&dir, "launch", APP_ID, ORIGIN, created, false);
    f.niri().launch_hint_dir = Some(dir.clone());

    let (client, surface) = create_configured_window(&mut f, Some(APP_ID));
    assert!(!hint.exists(), "an expired hint must be cleaned up");

    let id = map_window(&mut f, client, &surface);
    assert_eq!(
        tile_open_origin(&mut f, id),
        None,
        "an expired hint must not animate a later window of the app"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn expired_card_hint_never_holds_the_window() {
    // A shell-placeholder hint only holds the window for its card. Once it is
    // stale it must not hide anything: the window appears normally instead of
    // waiting for a reveal that will never come.
    let mut f = setup();
    let dir = hint_dir("expired-card");
    let hint = write_hint(&dir, "launch", APP_ID, ORIGIN, now_ms() - 31_000, true);
    f.niri().launch_hint_dir = Some(dir.clone());

    let (client, surface) = create_configured_window(&mut f, Some(APP_ID));
    assert!(!hint.exists(), "an expired card hint must be cleaned up");

    let id = map_window(&mut f, client, &surface);
    assert!(
        !tile_is_placeholder_hidden(&mut f, id),
        "a stale card marker must never hide the window"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hint_for_another_app_is_left_for_its_own_window() {
    let mut f = setup();
    let dir = hint_dir("other-app");
    let hint = write_hint(&dir, "launch", APP_ID, ORIGIN, now_ms(), false);
    f.niri().launch_hint_dir = Some(dir.clone());

    // An unrelated window opens while the hint is fresh.
    let (client, surface) = create_configured_window(&mut f, Some("unrelated-app"));
    let id = map_window(&mut f, client, &surface);
    assert_eq!(tile_open_origin(&mut f, id), None);
    assert!(
        hint.exists(),
        "a window with a different app_id must not consume the hint"
    );

    // The launched app's own window still gets the click.
    let (client, surface) = create_configured_window(&mut f, Some(APP_ID));
    let id = map_window(&mut f, client, &surface);
    assert_eq!(
        tile_open_origin(&mut f, id),
        Some(Point::from((ORIGIN[0], ORIGIN[1])))
    );
    assert!(!hint.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn app_idless_window_never_takes_a_hint() {
    let mut f = setup();
    let dir = hint_dir("app-idless");
    let hint = write_hint(&dir, "launch", APP_ID, ORIGIN, now_ms(), false);
    f.niri().launch_hint_dir = Some(dir.clone());

    // No app_id: the toplevel is indistinguishable from any other window that
    // opens while the hint is fresh, so it gets nothing.
    let (client, surface) = create_configured_window(&mut f, None);
    let id = map_window(&mut f, client, &surface);
    assert_eq!(tile_open_origin(&mut f, id), None);
    assert!(
        hint.exists(),
        "an unidentified window must not spend the hint"
    );

    // The launched app's own window still gets the click.
    let (client, surface) = create_configured_window(&mut f, Some(APP_ID));
    let id = map_window(&mut f, client, &surface);
    assert_eq!(
        tile_open_origin(&mut f, id),
        Some(Point::from((ORIGIN[0], ORIGIN[1])))
    );
    assert!(!hint.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn late_app_id_claims_only_its_own_origin_only_hint() {
    let mut f = setup();
    let dir = hint_dir("late-app-id");
    let origin = [140., 540.];
    let hint = write_hint(&dir, "target", APP_ID, origin, now_ms() - 1_000, false);
    // A newer hint of another app must not be taken by the retry.
    let other = write_hint(
        &dir,
        "other",
        "some-drawer-app",
        [300., 300.],
        now_ms(),
        true,
    );
    f.niri().launch_hint_dir = Some(dir.clone());

    // The app commits no app_id before its initial configure.
    let (client, surface) = create_configured_window(&mut f, None);
    assert!(
        hint.exists(),
        "a hint must wait for a window it can identify"
    );
    assert!(other.exists());

    // The app_id arrives in the commit that maps the window.
    let w = f.client(client).window(&surface);
    w.xdg_toplevel.set_app_id(APP_ID.into());
    w.attach_new_buffer();
    w.set_size(240, 180);
    w.ack_last_and_commit();
    f.double_roundtrip(client);

    let id = f.niri().layout.focus().unwrap().id();
    assert_eq!(
        tile_open_origin(&mut f, id),
        Some(Point::from((origin[0], origin[1]))),
        "the late app_id must still fold out of its own launch origin"
    );
    assert!(!hint.exists(), "the claimed hint is one-shot");
    assert!(
        other.exists(),
        "the retry must never take another app's hint"
    );
    assert!(
        !tile_is_placeholder_hidden(&mut f, id),
        "the late retry is origin-only, never a card hold"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn app_id_arriving_after_the_first_frame_neither_retargets_nor_spends_the_hint() {
    let mut f = setup();
    let dir = hint_dir("post-map-app-id");
    let hint = write_hint(&dir, "launch", APP_ID, ORIGIN, now_ms(), false);
    f.niri().launch_hint_dir = Some(dir.clone());

    // The window maps before it has any app_id, so nothing may claim the hint:
    // an unidentified toplevel is indistinguishable from any other window that
    // opens while the hint is fresh.
    let (client, surface) = create_configured_window(&mut f, None);
    let id = map_window(&mut f, client, &surface);
    assert_eq!(tile_open_origin(&mut f, id), None);
    assert!(
        hint.exists(),
        "an unidentified window must not spend the hint"
    );

    // The app_id arrives only after the window is already up, i.e. after its
    // open animation started without an origin. That animation cannot be
    // replayed from a later event, and the hint must not be spent here either:
    // a hint is spent when it animates a window's first frame, not when an
    // app_id shows up afterwards.
    let w = f.client(client).window(&surface);
    w.xdg_toplevel.set_app_id(APP_ID.into());
    w.commit();
    f.double_roundtrip(client);

    let app_id = f
        .niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id() == id)
        .map(|(tile, _, _)| {
            let toplevel = tile.window().toplevel();
            crate::utils::with_toplevel_role(toplevel, |role| role.app_id.clone())
        })
        .expect("window stays mapped");
    assert_eq!(
        app_id.as_deref(),
        Some(APP_ID),
        "the late app_id actually reached the compositor"
    );
    assert_eq!(
        tile_open_origin(&mut f, id),
        None,
        "a mapped window must not be retargeted by a later app_id"
    );
    assert!(
        hint.exists(),
        "a late app_id must not spend the hint of its own launch"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parallel_windows_take_one_hint_each() {
    let mut f = setup();
    let dir = hint_dir("parallel");
    let older = [100., 500.];
    let newer = [200., 520.];
    let first = write_hint(&dir, "first", APP_ID, older, now_ms() - 1_000, false);
    let second = write_hint(&dir, "second", APP_ID, newer, now_ms(), false);
    f.niri().launch_hint_dir = Some(dir.clone());

    // Two windows of the same app, both configured before either maps.
    let (client_a, surface_a) = create_configured_window(&mut f, Some(APP_ID));
    let (client_b, surface_b) = create_configured_window(&mut f, Some(APP_ID));
    assert!(
        !first.exists() && !second.exists(),
        "each configure claims one"
    );

    let id_a = map_window(&mut f, client_a, &surface_a);
    let id_b = map_window(&mut f, client_b, &surface_b);
    let mut origins = [
        tile_open_origin(&mut f, id_a),
        tile_open_origin(&mut f, id_b),
    ];
    origins.sort_by(|a, b| a.unwrap().x.total_cmp(&b.unwrap().x));
    assert_eq!(
        origins,
        [
            Some(Point::from((older[0], older[1]))),
            Some(Point::from((newer[0], newer[1])))
        ],
        "each launch keeps its own origin"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn known_window_does_not_take_a_hint_written_after_its_configure() {
    let mut f = setup();
    let dir = hint_dir("after-configure");
    f.niri().launch_hint_dir = Some(dir.clone());

    // The window is configured while no hint exists, with its app_id known, so
    // its claim is final: a click on the same app written afterwards belongs to
    // another window and must not be taken at the first frame.
    let (client, surface) = create_configured_window(&mut f, Some(APP_ID));
    let hint = write_hint(&dir, "later", APP_ID, ORIGIN, now_ms(), false);

    let id = map_window(&mut f, client, &surface);
    assert_eq!(tile_open_origin(&mut f, id), None);
    assert!(
        hint.exists(),
        "a later launch's hint belongs to its own window"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancelled_toplevel_gives_the_launch_environment_back() {
    let mut f = setup();
    let dir = hint_dir("cancelled");
    let hint = write_hint(&dir, "launch", APP_ID, ORIGIN, now_ms(), false);
    f.niri().launch_hint_dir = Some(dir.clone());

    // The file hint is claimed at the initial configure.
    let (client, surface) = create_configured_window(&mut f, Some(APP_ID));
    assert!(!hint.exists());

    // Simulate the launch environment being spent by this toplevel.
    let pid = 424_242;
    f.niri().consumed_placeholder_pids.insert(pid);
    let server_surface = f
        .niri()
        .unmapped_windows
        .keys()
        .next()
        .cloned()
        .expect("configured toplevel is still unmapped");
    f.niri()
        .unmapped_windows
        .get_mut(&server_surface)
        .unwrap()
        .placeholder_pid = Some(pid);

    // The toplevel never maps; its destruction must return the environment so
    // the app's real window can still use it.
    f.client(client).window(&surface).xdg_toplevel.destroy();
    f.double_roundtrip(client);
    assert!(
        !f.niri().consumed_placeholder_pids.contains(&pid),
        "a cancelled toplevel must not spend the launch environment"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pointer_origin_is_only_used_while_it_is_recent() {
    // No launch hint: a pointer press is the only remaining anchor, and it must
    // be recent. This is why a slow cold start cannot rely on the press alone.
    let mut f = setup();
    let press = Point::from((200., 500.));
    f.niri()
        .last_pointer_press
        .set(Some((press, Instant::now() - Duration::from_secs(3))));
    let (client, surface) = create_configured_window(&mut f, Some("slow-cold-start"));
    let id = map_window(&mut f, client, &surface);
    assert_eq!(
        tile_open_origin(&mut f, id),
        None,
        "a press older than the pointer window must not animate a slow launch"
    );

    let mut f = setup();
    f.niri()
        .last_pointer_press
        .set(Some((press, Instant::now())));
    let (client, surface) = create_configured_window(&mut f, Some("fast-launch"));
    let id = map_window(&mut f, client, &surface);
    assert_eq!(tile_open_origin(&mut f, id), Some(press));
}
