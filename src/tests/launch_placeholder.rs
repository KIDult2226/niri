//! Real-buffer tests for the shell launch placeholder hide/reveal contract.
//!
//! These run a headless compositor with an EGL renderer, so they verify that the actual
//! framebuffer contains zero window pixels while the placeholder card is supposed to cover
//! the window, and that the window appears once revealed.

use std::time::Duration;

use niri_config::Config;
use smithay::backend::allocator::Fourcc;
use smithay::output::Output;
use smithay::utils::{Scale, Transform};
use wayland_client::protocol::wl_surface::WlSurface;

use super::Fixture;
use crate::render_helpers::{render_to_vec, RenderCtx, RenderTarget};
use crate::utils::output_size;
use crate::window::mapped::MappedId;

fn setup() -> Fixture {
    let config = Config::parse_mem(
        r#"
        layout { gaps 0; border { off; }; focus-ring { off; }; shadow { off; }; }
        hotkey-overlay { skip-at-startup; }
        animations { window-open { off; }; }
        "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.niri_state().backend.headless().add_renderer().unwrap();
    f.add_output(1, (800, 600));
    f
}

fn red_window(f: &mut Fixture) -> (WlSurface, MappedId) {
    let client = f.add_client();
    let w = f.client(client).create_window();
    let surface = w.surface.clone();
    w.set_title("wechat");
    w.xdg_toplevel.set_app_id("wechat".into());
    w.commit();
    f.double_roundtrip(client);

    let w = f.client(client).window(&surface);
    let buffer = w
        .spbm
        .create_u32_rgba_buffer(u32::MAX, 0, 0, u32::MAX, &w.qh, ());
    w.surface.attach(Some(&buffer), 0, 0);
    w.set_size(240, 180);
    w.ack_last_and_commit();
    f.double_roundtrip(client);

    let id = f.niri().layout.focus().unwrap().id();
    (surface, id)
}

fn pixels(f: &mut Fixture, output: &Output, target: RenderTarget) -> Vec<u8> {
    let state = f.niri_state();
    state.niri.update_render_elements(Some(output));
    state
        .backend
        .with_primary_renderer(|renderer| {
            let elements = state.niri.render_to_vec(
                RenderCtx {
                    renderer,
                    target,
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

fn red_pixels(f: &mut Fixture, output: &Output) -> usize {
    pixels(f, output, RenderTarget::Output)
        .chunks_exact(4)
        .filter(|p| p[0] > 180 && p[1] < 80 && p[2] < 80)
        .count()
}

#[test]
fn placeholder_hides_window_until_finished() {
    let mut f = setup();
    let (_surface, id) = red_window(&mut f);
    let output = f.niri_output(1);
    let window = f.niri().find_window_by_id(id).unwrap();

    f.niri()
        .layout
        .start_placeholder_launch_for_window(&window, None);

    // Not a single window pixel: no surface, border, shadow, blur or SSD titlebar.
    assert_eq!(red_pixels(&mut f, &output), 0);

    assert!(f.niri().layout.finish_launch_placeholder(Some(&window)));
    f.niri_complete_animations();
    assert!(
        red_pixels(&mut f, &output) > 1000,
        "window must be visible after FinishLaunchPlaceholder"
    );
}

#[test]
fn placeholder_safety_timeout_reveals_without_ipc() {
    let mut f = setup();
    let (_surface, _id) = red_window(&mut f);
    let output = f.niri_output(1);

    {
        let ws = f.niri().layout.workspaces_mut().next().unwrap();
        let tile = ws.tiles_mut().next().unwrap();
        tile.start_placeholder_launch_with_timeout(None, Duration::from_millis(5));
    }
    assert_eq!(red_pixels(&mut f, &output), 0);

    std::thread::sleep(Duration::from_millis(10));
    f.niri().advance_animations();
    assert!(
        red_pixels(&mut f, &output) > 1000,
        "the safety timeout must reveal the window even without the IPC action"
    );
}
