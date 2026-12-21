//! Real-renderer checks for a window opened from a launch origin.
//!
//! Runs a headless compositor with an EGL renderer and asserts the painted
//! framebuffer, not source code: an exterior origin (dock icon, bar button) must
//! fold through the genie funnel — narrow where it crosses the dock, and back
//! into the same point when the window closes — while an interior origin keeps
//! the container transform, which never leaves the window rect.
//!
//! `pixels()` and `window()` mirror the private helpers of the other render
//! tests; `set_time()` is reused from `super::animations`.

use std::time::{Duration, Instant};

use niri_config::Config;
use smithay::backend::allocator::Fourcc;
use smithay::output::Output;
use smithay::utils::{Logical, Point, Rectangle, Scale, Transform};
use wayland_client::protocol::wl_surface::WlSurface;

use super::animations::set_time;
use super::client::ClientId;
use super::Fixture;
use crate::render_helpers::shaders::{ProgramType, Shaders};
use crate::render_helpers::{render_to_vec, RenderCtx, RenderTarget};
use crate::utils::output_size;
use crate::window::mapped::MappedId;

const WIDTH: usize = 800;
const HEIGHT: usize = 600;

/// Both shaders draw a shape that depends only on their `morph` parameter, so a
/// linear 1000 ms timeline samples the same frames the default 150 ms
/// ease-out-expo launch goes through, with finer resolution and no rounding.
const OPEN_CLOSE: &str = r#"
    window-open { duration-ms 1000; curve "linear"; from-pointer; }
    window-close { duration-ms 1000; curve "linear"; }
"#;

/// Headless compositor with a renderer, or `None` on machines without EGL.
fn setup() -> Option<Fixture> {
    let config = Config::parse_mem(&format!(
        r#"
        layout {{ gaps 0; border {{ off; }}; focus-ring {{ off; }}; shadow {{ off; }}; }}
        hotkey-overlay {{ skip-at-startup; }}
        animations {{ {OPEN_CLOSE} }}
        "#
    ))
    .unwrap();
    let mut f = Fixture::with_config(config);
    // Skip instead of failing when the machine cannot create a GL renderer.
    f.niri_state().backend.headless().add_renderer().ok()?;
    f.add_output(1, (WIDTH as u16, HEIGHT as u16));
    Some(f)
}

fn has_genie_shader(f: &mut Fixture) -> bool {
    f.niri_state()
        .backend
        .with_primary_renderer(|renderer| {
            Shaders::get(renderer).program(ProgramType::Genie).is_some()
        })
        .unwrap_or(false)
}

fn blue_window(f: &mut Fixture, client: ClientId) -> (WlSurface, MappedId) {
    let w = f.client(client).create_window();
    let surface = w.surface.clone();
    w.set_title("launch-origin");
    w.xdg_toplevel.set_app_id("launch-origin-test".into());
    w.commit();
    f.double_roundtrip(client);

    let w = f.client(client).window(&surface);
    let buffer = w
        .spbm
        .create_u32_rgba_buffer(0, 0, u32::MAX, u32::MAX, &w.qh, ());
    w.surface.attach(Some(&buffer), 0, 0);
    w.set_size(240, 180);
    w.ack_last_and_commit();
    f.double_roundtrip(client);

    let id = f.niri().layout.focus().unwrap().id();
    (surface, id)
}

fn pixels(f: &mut Fixture, output: &Output) -> Vec<u8> {
    let state = f.niri_state();
    state.niri.update_render_elements(Some(output));
    state
        .backend
        .with_primary_renderer(|renderer| {
            let elements = state.niri.render_to_vec(
                RenderCtx {
                    renderer,
                    target: RenderTarget::Output,
                    xray: None,
                },
                output,
                false,
            );
            let scale = Scale::from(output.current_scale().fractional_scale());
            render_to_vec(
                renderer,
                output_size(output).to_physical_precise_round(scale),
                scale,
                Transform::Normal,
                Fourcc::Abgr8888,
                elements.into_iter().rev(),
            )
            .unwrap()
        })
        .unwrap()
}

fn tile_rect(f: &mut Fixture, id: MappedId) -> Rectangle<f64, Logical> {
    f.niri()
        .layout
        .active_workspace()
        .unwrap()
        .tiles_with_render_positions()
        .find(|(tile, _, _)| tile.window().id() == id)
        .map(|(tile, pos, _)| Rectangle::new(pos, tile.animated_tile_size()))
        .unwrap()
}

/// Pixels of the blue window content: `(x, y)` from the top-left of the output.
fn sheet(frame: &[u8]) -> Vec<(usize, usize)> {
    frame
        .chunks_exact(4)
        .enumerate()
        .filter(|(_, p)| p[2] > 128 && p[2] > p[0] + 40 && p[2] > p[1] + 40)
        .map(|(i, _)| (i % WIDTH, i / WIDTH))
        .collect()
}

fn bbox(points: &[(usize, usize)]) -> (usize, usize, usize, usize) {
    let mut bbox = (usize::MAX, usize::MAX, 0, 0);
    for (x, y) in points {
        bbox.0 = bbox.0.min(*x);
        bbox.1 = bbox.1.min(*y);
        bbox.2 = bbox.2.max(*x);
        bbox.3 = bbox.3.max(*y);
    }
    bbox
}

fn row_widths(points: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut widths = [0_usize; HEIGHT];
    for (_, y) in points {
        widths[*y] += 1;
    }
    widths
        .into_iter()
        .enumerate()
        .filter(|(_, w)| *w > 0)
        .collect()
}

fn painted_at(frame: &[u8], y: usize) -> usize {
    sheet(frame).into_iter().filter(|(_, py)| *py == y).count()
}

fn frame_at(f: &mut Fixture, output: &Output, ms: u64) -> Vec<u8> {
    set_time(f.niri(), Duration::from_millis(ms));
    f.niri().advance_animations();
    pixels(f, output)
}

/// A funnel is much wider away from the launch point than at the mouth; a rigid
/// rectangle grows uniformly. The launch point is below the window here, so the
/// top rows are the far end and the bottom rows the neck.
fn assert_funnel_mouth_narrower(frame: &[u8], rect: &Rectangle<f64, Logical>, label: &str) {
    let rows = row_widths(&sheet(frame));
    assert!(
        rows.len() > 40,
        "{label}: sheet too thin: {} rows",
        rows.len()
    );
    let quarter = rows.len() / 4;
    let far: usize = rows[..quarter].iter().map(|(_, w)| *w).sum();
    let near: usize = rows[rows.len() - quarter..].iter().map(|(_, w)| *w).sum();
    assert!(far > near * 2, "{label}: no funnel, far={far} near={near}");

    // Where the sheet crosses the window's bottom edge it must still be narrow,
    // or the animation paints a window-wide rect over the dock.
    let dock_line = painted_at(frame, rect.loc.y as usize + rect.size.h as usize - 1);
    assert!(
        (dock_line as f64) < rect.size.w * 0.75,
        "{label}: {dock_line} px wide at the window's bottom edge"
    );
}

#[test]
fn dock_origin_folds_through_the_genie_funnel_and_back() {
    let Some(mut f) = setup() else {
        return;
    };
    if !has_genie_shader(&mut f) {
        return;
    }

    let client = f.add_client();
    // A dock icon just below the window (a 60 px dock gap): the launch origin.
    let origin = Point::from((100., 240.));
    f.niri()
        .last_pointer_press
        .set(Some((origin, Instant::now())));
    set_time(f.niri(), Duration::ZERO);
    let (surface, id) = blue_window(&mut f, client);
    let output = f.niri_output(1);
    let rect = tile_rect(&mut f, id);
    let bottom = rect.loc.y + rect.size.h;

    // Nothing yet: the funnel starts swallowed by the mouth at the icon.
    let at_zero = frame_at(&mut f, &output, 0);
    assert!(
        sheet(&at_zero).is_empty(),
        "window must be invisible at launch"
    );

    // First visible frame: still at the icon, not already at the window.
    let early = frame_at(&mut f, &output, 50);
    let (x0, y0, x1, y1) = bbox(&sheet(&early));
    assert!(
        ((x0 + x1) as f64 / 2. - origin.x).abs() < 30.,
        "early sheet x {x0}..{x1}"
    );
    assert!(
        ((y0 + y1) as f64 / 2. - origin.y).abs() < 30.,
        "early sheet y {y0}..{y1}"
    );
    assert!(x1 - x0 < 100, "early sheet already too wide: {x0}..{x1}");
    assert!(
        y0 as f64 >= bottom - 1.,
        "early sheet must sit in the dock band, not over the window"
    );

    // Midway the sheet is a funnel: wide at the window, narrow at the icon.
    let middle = frame_at(&mut f, &output, 500);
    assert_funnel_mouth_narrower(&middle, &rect, "open middle");
    let mid = bbox(&sheet(&middle));
    assert!(
        (mid.3 as f64) > bottom,
        "funnel must reach the dock, not stop at the window"
    );

    // At the end of the transition the whole window is on screen.
    let end = frame_at(&mut f, &output, 999);
    let (x0, y0, x1, y1) = bbox(&sheet(&end));
    assert!(
        x0 as f64 <= rect.loc.x + 1.
            && y0 as f64 <= rect.loc.y + 1.
            && x1 as f64 >= rect.loc.x + rect.size.w - 2.
            && y1 as f64 >= bottom - 2.,
        "end {x0},{y0}..{x1},{y1} vs window {rect:?}"
    );

    // Closing folds the same window back into the same icon.
    f.niri_complete_animations();
    set_time(f.niri(), Duration::ZERO);
    f.client(client).window(&surface).xdg_toplevel.destroy();
    f.double_roundtrip(client);

    let close_start = frame_at(&mut f, &output, 0);
    let (x0, y0, x1, y1) = bbox(&sheet(&close_start));
    assert!(
        x0 as f64 <= rect.loc.x + 1.
            && y0 as f64 <= rect.loc.y + 1.
            && x1 as f64 >= rect.loc.x + rect.size.w - 2.
            && y1 as f64 >= bottom - 2.,
        "close must start from the whole window: {x0},{y0}..{x1},{y1}"
    );

    let close_middle = frame_at(&mut f, &output, 500);
    assert_funnel_mouth_narrower(&close_middle, &rect, "close middle");
    let closed_mid = bbox(&sheet(&close_middle));
    let dx = |a: usize, b: usize| (a as i64 - b as i64).abs();
    assert!(
        dx(closed_mid.0, mid.0) <= 3
            && dx(closed_mid.1, mid.1) <= 3
            && dx(closed_mid.2, mid.2) <= 3
            && dx(closed_mid.3, mid.3) <= 3,
        "close must retrace the opening funnel: open {mid:?} close {closed_mid:?}"
    );

    let close_end = frame_at(&mut f, &output, 999);
    let points = sheet(&close_end);
    if !points.is_empty() {
        let (x0, y0, x1, y1) = bbox(&points);
        assert!(
            ((x0 + x1) as f64 / 2. - origin.x).abs() < 30.
                && ((y0 + y1) as f64 / 2. - origin.y).abs() < 30.
                && x1 - x0 < 100,
            "close must end at the icon: {x0},{y0}..{x1},{y1}"
        );
    }
}

#[test]
fn interior_origin_keeps_the_container_transform() {
    let Some(mut f) = setup() else {
        return;
    };

    let client = f.add_client();
    // The press is inside the window's final rect (an app drawer or list row).
    let origin = Point::from((120., 90.));
    f.niri()
        .last_pointer_press
        .set(Some((origin, Instant::now())));
    set_time(f.niri(), Duration::ZERO);
    let (_surface, id) = blue_window(&mut f, client);
    let output = f.niri_output(1);
    let rect = tile_rect(&mut f, id);

    let early = frame_at(&mut f, &output, 50);
    let points = sheet(&early);
    assert!(!points.is_empty(), "container transform must be visible");
    let (x0, y0, x1, y1) = bbox(&points);
    assert!(
        (x1 - x0) < (rect.size.w * 0.5) as usize,
        "container transform must start small: {x0}..{x1}"
    );
    assert!(
        x0 as f64 >= rect.loc.x - 1.
            && y0 as f64 >= rect.loc.y - 1.
            && (x1 as f64) <= rect.loc.x + rect.size.w + 1.
            && (y1 as f64) <= rect.loc.y + rect.size.h + 1.,
        "container transform must stay inside the window: {x0},{y0}..{x1},{y1} vs {rect:?}"
    );

    let middle = frame_at(&mut f, &output, 500);
    let (x0, y0, x1, y1) = bbox(&sheet(&middle));
    assert!(
        x0 as f64 >= rect.loc.x - 1.
            && y0 as f64 >= rect.loc.y - 1.
            && (x1 as f64) <= rect.loc.x + rect.size.w + 1.
            && (y1 as f64) <= rect.loc.y + rect.size.h + 1.,
        "container transform must not spill outside the window: {x0},{y0}..{x1},{y1}"
    );

    let end = frame_at(&mut f, &output, 999);
    let (x0, y0, x1, y1) = bbox(&sheet(&end));
    assert!(
        x0 as f64 <= rect.loc.x + 1.
            && y0 as f64 <= rect.loc.y + 1.
            && x1 as f64 >= rect.loc.x + rect.size.w - 2.
            && y1 as f64 >= rect.loc.y + rect.size.h - 2.,
        "end {x0},{y0}..{x1},{y1} vs window {rect:?}"
    );
}
