use client::ClientId;
use insta::assert_snapshot;
use niri_config::Config;
use smithay::backend::input::{ButtonState, InputEvent, InputTime, MouseButton};
use smithay::utils::Point;
use wayland_client::protocol::wl_surface::WlSurface;

use super::test_input_backend::{TestInputBackend, TestPointerButtonEvent, TestPointerMotionEvent};
use super::*;
use crate::layout::LayoutElement as _;

// Sets up a fixture with two outputs and 100×100 window.
fn set_up() -> (Fixture, ClientId, WlSurface) {
    set_up_with_config(Config::default())
}

fn set_up_with_config(config: Config) -> (Fixture, ClientId, WlSurface) {
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    f.add_output(2, (1280, 720));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);

    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.set_size(100, 100);
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    (f, id, surface)
}

#[test]
fn windowed_fullscreen() {
    let (mut f, id, surface) = set_up();

    let _ = f.client(id).window(&surface).recent_configures();

    let niri = f.niri();
    let mapped = niri.layout.windows().next().unwrap().1;
    let window_id = mapped.window.clone();

    // Enable windowed fullscreen.
    niri.layout.toggle_windowed_fullscreen(&window_id);
    f.double_roundtrip(id);

    // Should request fullscreen state with the tiled size.
    let window = f.client(id).window(&surface);
    assert_snapshot!(
        window.format_recent_configures(),
        @"size: 936 × 1048, bounds: 1888 × 1048, states: [Activated, Fullscreen]"
    );

    let mapped = f.niri().layout.windows().next().unwrap().1;
    // Not committed yet.
    assert!(!mapped.is_windowed_fullscreen());

    // Commit in response.
    let window = f.client(id).window(&surface);
    window.ack_last_and_commit();
    f.roundtrip(id);

    let mapped = f.niri().layout.windows().next().unwrap().1;
    // Now it is committed.
    assert!(mapped.is_windowed_fullscreen());

    // Disable windowed fullscreen.
    f.niri().layout.toggle_windowed_fullscreen(&window_id);
    f.double_roundtrip(id);

    // Should request without fullscreen state with the tiled size.
    let window = f.client(id).window(&surface);
    assert_snapshot!(
        window.format_recent_configures(),
        @"size: 936 × 1048, bounds: 1888 × 1048, states: [Activated]"
    );

    let mapped = f.niri().layout.windows().next().unwrap().1;
    // Not committed yet.
    assert!(mapped.is_windowed_fullscreen());

    // Commit in response.
    let window = f.client(id).window(&surface);
    window.ack_last_and_commit();
    f.roundtrip(id);

    let mapped = f.niri().layout.windows().next().unwrap().1;
    // Now it is committed.
    assert!(!mapped.is_windowed_fullscreen());
}

#[test]
fn windowed_fullscreen_chain() {
    let (mut f, id, surface) = set_up();

    let _ = f.client(id).window(&surface).recent_configures();

    let mapped = f.niri().layout.windows().next().unwrap().1;
    let window_id = mapped.window.clone();

    f.niri().layout.toggle_windowed_fullscreen(&window_id);
    f.roundtrip(id);
    f.niri().layout.toggle_windowed_fullscreen(&window_id);
    f.roundtrip(id);
    f.niri().layout.toggle_windowed_fullscreen(&window_id);
    f.roundtrip(id);
    f.niri().layout.toggle_windowed_fullscreen(&window_id);
    f.double_roundtrip(id);

    // Should be four configures matching the four requests.
    let window = f.client(id).window(&surface);
    assert_snapshot!(
        window.format_recent_configures(),
        @r"
    size: 936 × 1048, bounds: 1888 × 1048, states: [Activated, Fullscreen]
    size: 936 × 1048, bounds: 1888 × 1048, states: [Activated]
    size: 936 × 1048, bounds: 1888 × 1048, states: [Activated, Fullscreen]
    size: 936 × 1048, bounds: 1888 × 1048, states: [Activated]
    "
    );

    let window = f.client(id).window(&surface);
    let serials = Vec::from_iter(
        window.configures_received[window.configures_received.len() - 4..]
            .iter()
            .map(|(s, _c)| *s),
    );

    let get_state = |f: &mut Fixture| {
        let mapped = f.niri().layout.windows().next().unwrap().1;
        format!(
            "fs {}, wfs {}",
            mapped.sizing_mode().is_fullscreen(),
            mapped.is_windowed_fullscreen()
        )
    };

    let mut states = vec![get_state(&mut f)];
    for serial in serials {
        let window = f.client(id).window(&surface);
        window.xdg_surface.ack_configure(serial);
        window.commit();
        f.roundtrip(id);
        states.push(get_state(&mut f));
    }

    // We expect fs to always be false (because each Fullscreen state request corresponded to a
    // windowed fullscreen), and wfs to toggle on and off.
    assert_snapshot!(
        states.join("\n"),
        @r"
    fs false, wfs false
    fs false, wfs true
    fs false, wfs false
    fs false, wfs true
    fs false, wfs false
    "
    );
}

#[test]
fn unfullscreen_before_fullscreen_ack_doesnt_prevent_view_offset_save_restore() {
    let (mut f, id, _surface) = set_up();

    let window2 = f.client(id).create_window();
    let surface2 = window2.surface.clone();
    window2.commit();
    f.roundtrip(id);

    let window2 = f.client(id).window(&surface2);
    window2.attach_new_buffer();
    window2.set_size(200, 200);
    window2.ack_last_and_commit();
    f.double_roundtrip(id);

    let _ = f.client(id).window(&surface2).recent_configures();

    let niri = f.niri();
    let mapped2 = niri.layout.windows().last().unwrap().1;
    let window2_id = mapped2.window.clone();

    // The view position is at the first window.
    assert_snapshot!(niri.layout.active_workspace().unwrap().scrolling().view_pos(), @"-16");

    // Fullscreen window2 and send the configure so we can clear pending.
    niri.layout.set_fullscreen(&window2_id, true);
    f.double_roundtrip(id);

    // Before acking, unfullscreen the column, clearing the pending fullscreen flag.
    f.niri().layout.set_fullscreen(&window2_id, false);

    // Now, window2 receives the fullscreen configure and resizes in response.
    let window2 = f.client(id).window(&surface2);
    assert_snapshot!(
        window2.format_recent_configures(),
        @"size: 1920 × 1080, bounds: 1888 × 1048, states: [Activated, Fullscreen]"
    );
    let (_, configure) = window2.configures_received.last().unwrap();
    window2.set_size(configure.size.0 as u16, configure.size.1 as u16);
    window2.ack_last_and_commit();
    f.double_roundtrip(id);
    f.niri_complete_animations();

    // The view position is now at the fullscreen-sized window2.
    assert_snapshot!(f.niri().layout.active_workspace().unwrap().scrolling().view_pos(), @"116");

    // Now, window2 receives the unfullscreen configure and resizes in response.
    let window2 = f.client(id).window(&surface2);
    assert_snapshot!(
        window2.format_recent_configures(),
        @"size: 936 × 1048, bounds: 1888 × 1048, states: [Activated]"
    );
    window2.set_size(200, 200);
    window2.ack_last_and_commit();
    f.roundtrip(id);
    f.niri_complete_animations();

    // The view position should restore to the first window.
    assert_snapshot!(f.niri().layout.active_workspace().unwrap().scrolling().view_pos(), @"-16");
}

#[test]
fn interactive_move_unfullscreen_to_scrolling_restores_size() {
    let (mut f, id, surface) = set_up();

    let _ = f.client(id).window(&surface).recent_configures();

    let niri = f.niri();
    let mapped = niri.layout.windows().next().unwrap().1;
    let window = mapped.window.clone();
    niri.layout.set_fullscreen(&window, true);
    f.double_roundtrip(id);

    // This should request a fullscreen size.
    assert_snapshot!(
        f.client(id).window(&surface).format_recent_configures(),
        @"size: 1920 × 1080, bounds: 1888 × 1048, states: [Activated, Fullscreen]"
    );

    // Start an interactive move which causes an unfullscreen.
    let output = f.niri_output(1);
    let niri = f.niri();
    let mapped = niri.layout.windows().next().unwrap().1;
    let window = mapped.window.clone();
    niri.layout
        .interactive_move_begin(window.clone(), &output, Point::default());
    niri.layout.interactive_move_update(
        &window,
        Point::from((1000., 0.)),
        output,
        Point::default(),
    );
    f.double_roundtrip(id);

    // This should request the tiled size.
    assert_snapshot!(
        f.client(id).window(&surface).format_recent_configures(),
        @"size: 936 × 1048, bounds: 1920 × 1080, states: [Activated]"
    );
}

#[test]
fn interactive_move_unmaximize_to_scrolling_restores_size() {
    let (mut f, id, surface) = set_up();

    let _ = f.client(id).window(&surface).recent_configures();

    let niri = f.niri();
    let mapped = niri.layout.windows().next().unwrap().1;
    let window = mapped.window.clone();
    niri.layout.set_maximized(&window, true);
    f.double_roundtrip(id);

    // This should request a maximized size.
    assert_snapshot!(
        f.client(id).window(&surface).format_recent_configures(),
        @"size: 1920 × 1080, bounds: 1888 × 1048, states: [Activated, Maximized]"
    );

    // Start an interactive move which causes an unmaximize.
    let output = f.niri_output(1);
    let niri = f.niri();
    let mapped = niri.layout.windows().next().unwrap().1;
    let window = mapped.window.clone();
    niri.layout
        .interactive_move_begin(window.clone(), &output, Point::default());
    niri.layout.interactive_move_update(
        &window,
        Point::from((1000., 0.)),
        output,
        Point::default(),
    );
    f.double_roundtrip(id);

    // This should request the tiled size.
    assert_snapshot!(
        f.client(id).window(&surface).format_recent_configures(),
        @"size: 936 × 1048, bounds: 1920 × 1080, states: [Activated]"
    );
}

#[test]
fn fullscreen_max_size() {
    let config = r#"
    window-rule {
        open-fullscreen true
        max-width 500
        max-height 700
    }
    "#;
    let config = Config::parse_mem(config).unwrap();
    let (mut f, id, surface) = set_up_with_config(config);

    assert_snapshot!(
        f.client(id).window(&surface).format_recent_configures(),
        @"
    size: 500 × 700, bounds: 1888 × 1048, states: [Fullscreen]
    size: 500 × 700, bounds: 1888 × 1048, states: [Fullscreen, Activated]
    "
    );
}

#[test]
fn fullscreen_min_size() {
    let config = r#"
    window-rule {
        open-fullscreen true
        min-width 2000
        min-height 3000
    }
    "#;
    let config = Config::parse_mem(config).unwrap();
    let (mut f, id, surface) = set_up_with_config(config);

    assert_snapshot!(
        f.client(id).window(&surface).format_recent_configures(),
        @"
    size: 2000 × 3000, bounds: 1888 × 1048, states: [Fullscreen]
    size: 2000 × 3000, bounds: 1888 × 1048, states: [Fullscreen, Activated]
    "
    );
}

#[test]
fn maximized_max_size() {
    let config = r#"
    window-rule {
        open-maximized-to-edges true
        max-width 500
        max-height 700
    }
    "#;
    let config = Config::parse_mem(config).unwrap();
    let (mut f, id, surface) = set_up_with_config(config);

    assert_snapshot!(
        f.client(id).window(&surface).format_recent_configures(),
        @"
    size: 500 × 700, bounds: 1888 × 1048, states: [Maximized]
    size: 500 × 700, bounds: 1888 × 1048, states: [Maximized, Activated]
    "
    );
}

#[test]
fn maximized_min_size() {
    let config = r#"
    window-rule {
        open-maximized-to-edges true
        min-width 2000
        min-height 3000
    }
    "#;
    let config = Config::parse_mem(config).unwrap();
    let (mut f, id, surface) = set_up_with_config(config);

    assert_snapshot!(
        f.client(id).window(&surface).format_recent_configures(),
        @"
    size: 2000 × 3000, bounds: 1888 × 1048, states: [Maximized]
    size: 2000 × 3000, bounds: 1888 × 1048, states: [Maximized, Activated]
    "
    );
}

fn clear_configures(f: &mut Fixture, id: ClientId, surface: &WlSurface) {
    let _ = f.client(id).window(surface).recent_configures();
}

fn ack_last(f: &mut Fixture, id: ClientId, surface: &WlSurface) {
    f.client(id).window(surface).ack_last_and_commit();
    f.double_roundtrip(id);
}

#[test]
fn client_maximize_column_restores_manual_width_and_syncs_state() {
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();
    let window_id = f.niri().layout.windows().next().unwrap().1.window.clone();

    // Hand-resize the tiled column to 500 logical pixels.
    f.niri()
        .layout
        .set_window_width(Some(&window_id), niri_ipc::SizeChange::SetFixed(500));
    f.double_roundtrip(id);
    clear_configures(&mut f, id, &surface);

    // A CSD/xdg maximize request becomes a full-width tiled column with gaps.
    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 1888 × 1048, bounds: 1888 × 1048, states: [Activated, Maximized]"
    );
    ack_last(&mut f, id, &surface);

    let mapped = f.niri().layout.windows().next().unwrap().1;
    assert_eq!(
        mapped.sizing_mode(),
        crate::layout::SizingMode::MaximizedColumn
    );

    // Repeating set_maximized(true) while already maximized must not toggle the width.
    clear_configures(&mut f, id, &surface);
    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    let repeated = f.client(id).window(&surface).format_recent_configures();
    assert!(
        repeated.contains("size: 1888 × 1048")
            && repeated.contains("states: [Activated, Maximized]"),
        "repeat set_maximized must stay full-width: {repeated:?}"
    );
    ack_last(&mut f, id, &surface);

    // Unmaximize restores the remembered hand-adjusted width and clears Maximized.
    clear_configures(&mut f, id, &surface);
    f.client(id).window(&surface).unset_maximized();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 500 × 1048, bounds: 1888 × 1048, states: [Activated]"
    );
    ack_last(&mut f, id, &surface);
    let mapped = f.niri().layout.windows().next().unwrap().1;
    assert_eq!(mapped.sizing_mode(), crate::layout::SizingMode::Normal);
}

#[test]
fn meta_f_full_width_then_client_maximize_restores_once() {
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();

    // Meta+F first press: ordinary full-width column, client stays Normal.
    f.niri().layout.toggle_full_width();
    f.double_roundtrip(id);
    clear_configures(&mut f, id, &surface);

    // One CSD maximize click must restore the remembered width, not need a second click.
    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 936 × 1048, bounds: 1888 × 1048, states: [Activated]"
    );
    ack_last(&mut f, id, &surface);

    // The next maximize click now enters the full-width Maximized column.
    clear_configures(&mut f, id, &surface);
    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 1888 × 1048, bounds: 1888 × 1048, states: [Activated, Maximized]"
    );
    ack_last(&mut f, id, &surface);
}

#[test]
fn client_maximize_then_meta_f_script_clears_maximized_state() {
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();

    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 1888 × 1048, bounds: 1888 × 1048, states: [Activated, Maximized]"
    );
    ack_last(&mut f, id, &surface);

    // The second Meta+F press calls set-column-width with the script's half width
    // (output 1920, default gaps 16 -> (1920 - 3*16) / 2 = 936).
    clear_configures(&mut f, id, &surface);
    f.niri()
        .layout
        .set_column_width(niri_ipc::SizeChange::SetFixed(936));
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 936 × 1048, bounds: 1888 × 1048, states: [Activated]"
    );
    ack_last(&mut f, id, &surface);
    let mapped = f.niri().layout.windows().next().unwrap().1;
    assert_eq!(mapped.sizing_mode(), crate::layout::SizingMode::Normal);
}

#[test]
fn client_maximize_column_preserves_fullscreen_state() {
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();
    let window_id = f.niri().layout.windows().next().unwrap().1.window.clone();

    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    let _ = f.client(id).window(&surface).recent_configures();
    ack_last(&mut f, id, &surface);

    f.niri().layout.toggle_fullscreen(&window_id);
    f.double_roundtrip(id);
    let full = f.client(id).window(&surface).format_recent_configures();
    assert!(
        full.contains("size: 1920 × 1080") && full.contains("states: [Activated, Fullscreen]"),
        "real fullscreen must remain fullscreen: {full:?}"
    );
    ack_last(&mut f, id, &surface);

    clear_configures(&mut f, id, &surface);
    f.niri().layout.toggle_fullscreen(&window_id);
    f.double_roundtrip(id);
    let unfull = f.client(id).window(&surface).format_recent_configures();
    assert!(
        unfull.contains("size: 1888 × 1048") && unfull.contains("states: [Activated, Maximized]"),
        "unfullscreen must return to the column-maximized state: {unfull:?}"
    );
}

#[test]
fn client_maximize_unfocused_window_does_not_steal_focus() {
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();

    let id2 = f.add_client();
    let window2 = f.client(id2).create_window();
    let surface2 = window2.surface.clone();
    window2.commit();
    f.roundtrip(id2);

    let window2 = f.client(id2).window(&surface2);
    window2.attach_new_buffer();
    window2.set_size(100, 100);
    window2.ack_last_and_commit();
    f.double_roundtrip(id2);

    // Find the focused (second) window id.
    let focused_id = f.niri().layout.focus().unwrap().id().clone();
    clear_configures(&mut f, id, &surface);
    clear_configures(&mut f, id2, &surface2);

    // Request maximize on the *unfocused* first window.
    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    let first_cfg = f.client(id).window(&surface).format_recent_configures();
    assert!(
        first_cfg.contains("size: 1888 × 1048") && first_cfg.contains("states: [Maximized]"),
        "unfocused window must be maximized without focusing: {first_cfg:?}"
    );
    assert_eq!(f.niri().layout.focus().unwrap().id(), focused_id);

    // Adjacent tiled window remains in the layout unchanged while the other column toggles.
    assert_eq!(f.niri().layout.windows().count(), 2);
    let second_cfg = f.client(id2).window(&surface2).format_recent_configures();
    assert!(
        second_cfg.is_empty(),
        "adjacent column must not be resized when maximizing another column: {second_cfg:?}"
    );
    ack_last(&mut f, id, &surface);
    clear_configures(&mut f, id, &surface);
    clear_configures(&mut f, id2, &surface2);

    f.client(id).window(&surface).unset_maximized();
    f.double_roundtrip(id);
    let restored = f.client(id).window(&surface).format_recent_configures();
    assert!(
        restored.contains("size: 936 × 1048") && !restored.contains("Maximized"),
        "unmaximize must restore half width while keeping the adjacent column: {restored:?}"
    );
    let second_cfg_after = f.client(id2).window(&surface2).format_recent_configures();
    assert!(
        second_cfg_after.is_empty(),
        "adjacent column must not be resized when restoring width: {second_cfg_after:?}"
    );
    assert_eq!(f.niri().layout.windows().count(), 2);
}

#[test]
fn ssd_toggle_maximize_and_trusted_action_states() {
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();
    let window_id = f.niri().layout.windows().next().unwrap().1.window.clone();

    // Compositor-drawn titlebar button: normal -> full-width column with Maximized state.
    f.niri()
        .layout
        .set_column_maximized_request(&window_id, true, true);
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 1888 × 1048, bounds: 1888 × 1048, states: [Activated, Maximized]"
    );
    ack_last(&mut f, id, &surface);

    // Second click restores the remembered half width in one click.
    clear_configures(&mut f, id, &surface);
    f.niri()
        .layout
        .set_column_maximized_request(&window_id, true, true);
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 936 × 1048, bounds: 1888 × 1048, states: [Activated]"
    );
    ack_last(&mut f, id, &surface);

    // Meta+F full-width first, then one titlebar toggle click restores as well.
    f.niri().layout.toggle_full_width();
    f.double_roundtrip(id);
    ack_last(&mut f, id, &surface);
    clear_configures(&mut f, id, &surface);
    f.niri()
        .layout
        .set_column_maximized_request(&window_id, true, true);
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 936 × 1048, bounds: 1888 × 1048, states: [Activated]"
    );
}

#[test]
fn explicit_maximize_to_edges_action_is_unchanged() {
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();
    let window_id = f.niri().layout.windows().next().unwrap().1.window.clone();

    f.niri()
        .layout
        .set_column_maximized_request(&window_id, true, false);
    let _ = f.client(id).window(&surface).recent_configures();
    // Reset to normal by the column path.
    f.niri()
        .layout
        .set_column_maximized_request(&window_id, false, false);
    f.double_roundtrip(id);
    let _ = f.client(id).window(&surface).recent_configures();

    // Explicit maximize-window-to-edges keeps the old to-edges geometry.
    f.niri().layout.set_maximized(&window_id, true);
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 1920 × 1080, bounds: 1888 × 1048, states: [Activated, Maximized]"
    );
}

#[test]
fn near_full_fixed_column_restores_script_half_width() {
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();
    let window_id = f.niri().layout.windows().next().unwrap().1.window.clone();

    f.niri()
        .layout
        .set_window_width(Some(&window_id), niri_ipc::SizeChange::SetFixed(1880));
    f.double_roundtrip(id);
    let _ = f.client(id).window(&surface).recent_configures();
    let window = f.client(id).window(&surface);
    window.set_size(1880, 1048);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let _ = f.client(id).window(&surface).recent_configures();

    // toggle-half-full.sh would see the near-full width and set half width once.
    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    let configures = f.client(id).window(&surface).format_recent_configures();
    assert!(
        configures.contains("size: 936 × 1048") && configures.contains("states: [Activated]"),
        "near-full column should restore half width in one request: {configures:?}"
    );
    let mapped = f.niri().layout.windows().next().unwrap().1;
    assert_eq!(mapped.sizing_mode(), crate::layout::SizingMode::Normal);
}

#[test]
fn maximize_column_action_atomically_toggles_regular_tiled_window() {
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();
    let window_id = f.niri().layout.focus().unwrap().window.clone();

    // Hand-resize to a remembered width (equivalent to 500 on the 3x output).
    f.niri()
        .layout
        .set_window_width(Some(&window_id), niri_ipc::SizeChange::SetFixed(500));
    f.double_roundtrip(id);
    let _ = f.client(id).window(&surface).recent_configures();

    // Meta+F action: direct atomic full-width MaximizedColumn toggle.
    f.niri_state()
        .do_action(niri_config::Action::MaximizeColumn, false, InputTime::now());
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 1888 × 1048, bounds: 1888 × 1048, states: [Activated, Maximized]"
    );
    ack_last(&mut f, id, &surface);

    // Same action restores the remembered 500 width in one press.
    clear_configures(&mut f, id, &surface);
    f.niri_state()
        .do_action(niri_config::Action::MaximizeColumn, false, InputTime::now());
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 500 × 1048, bounds: 1888 × 1048, states: [Activated]"
    );
    ack_last(&mut f, id, &surface);

    // Client/titlebar maximize followed by the action remains in the same state machine.
    clear_configures(&mut f, id, &surface);
    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 1888 × 1048, bounds: 1888 × 1048, states: [Activated, Maximized]"
    );
    ack_last(&mut f, id, &surface);

    clear_configures(&mut f, id, &surface);
    f.niri_state()
        .do_action(niri_config::Action::MaximizeColumn, false, InputTime::now());
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 500 × 1048, bounds: 1888 × 1048, states: [Activated]"
    );
}

#[test]
fn maximize_column_action_near_full_matches_script_behavior() {
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();
    let window_id = f.niri().layout.focus().unwrap().window.clone();

    f.niri()
        .layout
        .set_window_width(Some(&window_id), niri_ipc::SizeChange::SetFixed(1880));
    f.double_roundtrip(id);
    let _ = f.client(id).window(&surface).recent_configures();
    let window = f.client(id).window(&surface);
    window.set_size(1880, 1048);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let _ = f.client(id).window(&surface).recent_configures();

    // Near-full fixed column -> half width in one press, client stays Normal.
    f.niri_state()
        .do_action(niri_config::Action::MaximizeColumn, false, InputTime::now());
    f.double_roundtrip(id);
    let configures = f.client(id).window(&surface).format_recent_configures();
    assert!(
        configures.contains("size: 936 × 1048") && configures.contains("states: [Activated]"),
        "near-full column should restore half width in one press: {configures:?}"
    );
    let mapped = f.niri().layout.focus().unwrap();
    assert_eq!(mapped.sizing_mode(), crate::layout::SizingMode::Normal);
    // Commit the client's new half size so the column's measured width updates.
    f.client(id).window(&surface).set_size(936, 1048);
    ack_last(&mut f, id, &surface);

    // Next press maximizes the half-width column, next restores it.
    clear_configures(&mut f, id, &surface);
    f.niri_state()
        .do_action(niri_config::Action::MaximizeColumn, false, InputTime::now());
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 1888 × 1048, bounds: 1888 × 1048, states: [Activated, Maximized]"
    );
    f.client(id).window(&surface).set_size(1888, 1048);
    ack_last(&mut f, id, &surface);

    clear_configures(&mut f, id, &surface);
    f.niri_state()
        .do_action(niri_config::Action::MaximizeColumn, false, InputTime::now());
    f.double_roundtrip(id);
    assert_eq!(
        f.client(id).window(&surface).format_recent_configures(),
        "size: 936 × 1048, bounds: 1888 × 1048, states: [Activated]"
    );
}

#[test]
fn maximize_column_action_preserves_floating_fullscreen_and_no_focus() {
    // Floating window: action stays a no-op and keeps floating.
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();
    let window_id = f.niri().layout.focus().unwrap().window.clone();
    f.niri().layout.toggle_window_floating(Some(&window_id));
    f.double_roundtrip(id);
    f.niri_complete_animations();
    f.niri_state()
        .do_action(niri_config::Action::MaximizeColumn, false, InputTime::now());
    f.double_roundtrip(id);
    assert!(f.niri().layout.focus().unwrap().is_floating());
    assert_eq!(
        f.niri().layout.focus().unwrap().sizing_mode(),
        crate::layout::SizingMode::Normal
    );

    // Pending fullscreen and committed fullscreen keep the legacy toggle_full_width branch.
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();
    let window_id = f.niri().layout.focus().unwrap().window.clone();
    f.niri().layout.toggle_fullscreen(&window_id);
    f.niri_state()
        .do_action(niri_config::Action::MaximizeColumn, false, InputTime::now());
    f.double_roundtrip(id);
    let _ = f.client(id).window(&surface).recent_configures();
    ack_last(&mut f, id, &surface);
    assert_eq!(
        f.niri().layout.focus().unwrap().sizing_mode(),
        crate::layout::SizingMode::Fullscreen
    );
    f.niri_state()
        .do_action(niri_config::Action::MaximizeColumn, false, InputTime::now());
    f.double_roundtrip(id);
    assert_eq!(
        f.niri().layout.focus().unwrap().sizing_mode(),
        crate::layout::SizingMode::Fullscreen
    );

    // No focused window is also a safe existing-path no-op.
    let mut empty = Fixture::with_config(Config::default());
    empty.add_output(1, (1920, 1080));
    empty
        .niri_state()
        .do_action(niri_config::Action::MaximizeColumn, false, InputTime::now());
}

fn fractional_output_fixture(extra_config: &str) -> (Fixture, ClientId, WlSurface) {
    let config = Config::parse_mem(&format!(
        r#"
        output "headless-1" {{
            scale 3.0
        }}
        {extra_config}
        "#
    ))
    .unwrap();
    let mut f = Fixture::with_config(config);
    // 2560 / 3 = 853.333… logical pixels tall.
    f.add_output(1, (3840, 2560));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);

    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.set_size(100, 100);
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    (f, id, surface)
}

#[test]
fn open_fullscreen_rounds_fractional_output_size_up() {
    let (mut f, id, surface) = fractional_output_fixture(
        r#"
        window-rule {
            open-fullscreen true
        }
        "#,
    );

    let configures = f.client(id).window(&surface).format_recent_configures();
    assert!(
        configures.contains("size: 1280 × 854"),
        "fractional fullscreen height must ceil to cover the output: {configures}"
    );
}

#[test]
fn fullscreen_request_covers_fractional_output() {
    let (mut f, id, surface) = fractional_output_fixture("");
    let _ = f.client(id).window(&surface).recent_configures();

    let mapped = f.niri().layout.focus().unwrap();
    let mapped_id = mapped.id();
    let window_id = mapped.window.clone();
    f.niri().layout.set_fullscreen(&window_id, true);
    f.double_roundtrip(id);

    let configures = f.client(id).window(&surface).format_recent_configures();
    assert!(
        configures.contains("size: 1280 × 854"),
        "fullscreen configure must ceil the fractional height: {configures}"
    );

    let window = f.client(id).window(&surface);
    window.set_size(1280, 854);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    f.niri_complete_animations();

    let ws = f.niri().layout.active_workspace().unwrap();
    let (tile, tile_pos, _) = ws
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id() == mapped_id)
        .unwrap();

    // The window starts at the top edge with no centering gap, and its physical height
    // covers all 2560 output pixels (the overflow is clipped by the compositor).
    assert_eq!(tile_pos.y, 0.);
    assert_eq!(tile.window_loc().y, 0.);
    assert!(
        tile.window_size().h * 3. >= 2560.,
        "{:?}",
        tile.window_size()
    );
}

fn pointer_move(f: &mut Fixture, location: Point<f64, smithay::utils::Logical>, time: u64) {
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

#[test]
fn actual_ssd_maximize_button_click_toggles_full_width_column() {
    use crate::layout::ssd_titlebar::{button_rects, SsdButton};

    let config = Config::parse_mem(
        r#"
layout {
    gaps 16
    border { off; }
    focus-ring { off; }
    shadow { off; }
}
window-rule {
    ssd-titlebar true
}
animations { off; }
hotkey-overlay { skip-at-startup; }
"#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    f.add_output(2, (1280, 720));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);

    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.set_size(800, 600);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    f.niri_complete_animations();
    let _ = f.client(id).window(&surface).recent_configures();

    let window_id = f.niri().layout.focus().unwrap().id().clone();
    let button_point = |f: &mut Fixture| -> Point<f64, smithay::utils::Logical> {
        let ws = f.niri().layout.active_workspace().unwrap();
        let (tile, tile_pos, _) = ws
            .tiles_with_render_positions()
            .find(|(tile, _, _)| tile.window().id() == window_id)
            .unwrap();
        let bar = tile.ssd_bar_rect().expect("window has an SSD titlebar");
        let style = tile.ssd_style().unwrap();
        let (_, rect) = button_rects(bar, style)
            .into_iter()
            .find(|(b, _)| *b == SsdButton::Maximize)
            .expect("maximize button");
        tile_pos + Point::from((rect.loc.x + rect.size.w / 2., rect.loc.y + rect.size.h / 2.))
    };

    // First real pointer click on the compositor-drawn maximize button.
    let point = button_point(&mut f);
    pointer_move(&mut f, point, 0);
    pointer_button(&mut f, ButtonState::Pressed, 10_000);
    pointer_button(&mut f, ButtonState::Released, 20_000);
    f.double_roundtrip(id);
    let first = f.client(id).window(&surface).format_recent_configures();
    assert!(
        first.contains("size: 1888 × 1016") && first.contains("states: [Activated, Maximized]"),
        "SSD maximize click must produce full-width Maximized column: {first:?}"
    );
    ack_last(&mut f, id, &surface);
    let mapped = f.niri().layout.windows().next().unwrap().1;
    assert_eq!(
        mapped.sizing_mode(),
        crate::layout::SizingMode::MaximizedColumn
    );
    f.niri_complete_animations();
    let _ = f.client(id).window(&surface).recent_configures();

    // Second click on the same (now restore) button restores the remembered width.
    let point = button_point(&mut f);
    pointer_move(&mut f, point, 100_000);
    pointer_button(&mut f, ButtonState::Pressed, 110_000);
    pointer_button(&mut f, ButtonState::Released, 120_000);
    f.double_roundtrip(id);
    let second = f.client(id).window(&surface).format_recent_configures();
    assert!(
        second.contains("size: 936 × 1016")
            && second.contains("states: [Activated]")
            && !second.contains("Maximized"),
        "second SSD click must restore half width and clear Maximized: {second:?}"
    );
}

#[test]
fn client_maximize_before_map_opens_full_width_column_and_restores() {
    let mut f = Fixture::with_config(Config::default());
    f.add_output(1, (1920, 1080));
    f.add_output(2, (1280, 720));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    // DroidLoom fit-output windows call set_maximized() before their initial map.
    window.set_maximized();
    window.commit();
    f.roundtrip(id);

    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.set_size(1888, 1048);
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    let mapped = f.niri().layout.windows().next().unwrap().1;
    assert_eq!(
        mapped.sizing_mode(),
        crate::layout::SizingMode::MaximizedColumn
    );
    let _ = f.client(id).window(&surface).recent_configures();

    // Client's restore button (unset_maximized) restores the remembered default width.
    f.client(id).window(&surface).unset_maximized();
    f.double_roundtrip(id);
    let configures = f.client(id).window(&surface).format_recent_configures();
    assert!(
        configures.contains("size: 936 × 1048")
            && configures.contains("states: [Activated]")
            && !configures.contains("Maximized"),
        "unset_maximized must restore normal tiled width/state: {configures:?}"
    );
    ack_last(&mut f, id, &surface);
    let mapped = f.niri().layout.windows().next().unwrap().1;
    assert_eq!(mapped.sizing_mode(), crate::layout::SizingMode::Normal);
}

#[test]
fn client_maximize_from_floating_restores_floating_size() {
    let (mut f, id, surface) = set_up();
    let _ = f.client(id).window(&surface).recent_configures();

    f.niri().layout.toggle_window_floating(None);
    f.double_roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(200, 200);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let _ = f.client(id).window(&surface).recent_configures();

    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    let maximized = f.client(id).window(&surface).format_recent_configures();
    assert!(
        maximized.contains("size: 1888 × 1048")
            && maximized.contains("states: [Activated, Maximized]"),
        "floating maximize must become a full-width Maximized column: {maximized:?}"
    );
    ack_last(&mut f, id, &surface);
    clear_configures(&mut f, id, &surface);

    f.client(id).window(&surface).unset_maximized();
    f.double_roundtrip(id);
    let restored = f.client(id).window(&surface).format_recent_configures();
    assert!(
        restored.contains("size: 200 × 200")
            && restored.contains("states: [Activated]")
            && !restored.contains("Maximized"),
        "unmaximize must restore the floating size and clear Maximized: {restored:?}"
    );
}
