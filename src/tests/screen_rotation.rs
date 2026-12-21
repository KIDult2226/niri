//! Read back actual output pixels, including the output transform and damage tracking.
use std::time::Duration;

use niri_config::Config;
use niri_ipc::{OutputAction, Transform};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesTexture;
use smithay::backend::renderer::{Bind as _, Color32F, ExportMem as _};
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;
use wayland_client::protocol::wl_pointer::ButtonState;
use wayland_client::protocol::wl_surface::WlSurface;

use super::animations::set_time;
use super::client::{ClientId, LayerConfigureProps};
use super::Fixture;
use crate::render_helpers::{copy_framebuffer, create_texture, RenderCtx, RenderTarget};

struct Panel {
    f: Fixture,
    output: Output,
    tracker: OutputDamageTracker,
    framebuffer: GlesTexture,
    client: ClientId,
    bar: WlSurface,
}

impl Panel {
    fn config(extra: &str) -> Config {
        Config::parse_mem(&format!(
            r#"
            layout {{ gaps 0; border {{ off; }}; focus-ring {{ off; }}; shadow {{ off; }}; }}
            hotkey-overlay {{ skip-at-startup; }}
            window-rule {{ block-out-from "screen-capture"; }}
            output "headless-1" {{ scale 1.25; }}
            animations {{ window-open {{ off; }}; {extra} }}
            "#
        ))
        .unwrap()
    }

    fn new(extra: &str) -> Self {
        let mut f = Fixture::with_config(Self::config(extra));
        f.niri_state().backend.headless().add_renderer().unwrap();
        f.add_output(1, (400, 240));
        let output = f.niri_output(1);
        let tracker = OutputDamageTracker::from_output(&output);
        let size = output.current_mode().unwrap().size;
        let framebuffer = f
            .niri_state()
            .backend
            .with_primary_renderer(|r| create_texture(r, size, Fourcc::Abgr8888).unwrap())
            .unwrap();
        let client = f.add_client();
        let window = f.client(client).create_window();
        let surface = window.surface.clone();
        window.commit();
        f.double_roundtrip(client);
        let w = f.client(client).window(&surface);
        let red = w
            .spbm
            .create_u32_rgba_buffer(u32::MAX, 0, 0, u32::MAX, &w.qh, ());
        w.surface.attach(Some(&red), 0, 0);
        w.set_size(112, 84);
        w.ack_last_and_commit();
        f.double_roundtrip(client);
        let layer = f.client(client).create_layer(None, Layer::Top, "bar");
        let bar = layer.surface.clone();
        layer.set_configure_props(LayerConfigureProps {
            anchor: Some(Anchor::Left | Anchor::Right | Anchor::Top),
            size: Some((0, 12)),
            ..Default::default()
        });
        layer.commit();
        f.double_roundtrip(client);
        let layer = f.client(client).layer(&bar);
        let green = layer
            .spbm
            .create_u32_rgba_buffer(0, u32::MAX, 0, u32::MAX, &layer.qh, ());
        layer.surface.attach(Some(&green), 0, 0);
        layer.set_size(320, 12);
        layer.ack_last_and_commit();
        f.double_roundtrip(client);
        set_time(f.niri(), Duration::ZERO);
        Self {
            f,
            output,
            tracker,
            framebuffer,
            client,
            bar,
        }
    }

    fn turn(&mut self, transform: Transform) {
        self.f
            .niri_state()
            .apply_transient_output_config("headless-1", OutputAction::Transform { transform });
    }

    fn frame(&mut self, ms: u64) -> Vec<u8> {
        set_time(self.f.niri(), Duration::from_millis(ms));
        self.f.niri().advance_animations();
        self.pixels(RenderTarget::Output)
    }

    fn pixels(&mut self, target: RenderTarget) -> Vec<u8> {
        let s = self.f.niri_state();
        s.niri.update_render_elements(Some(&self.output));
        s.backend
            .with_primary_renderer(|renderer| {
                let scene = s.niri.render_to_vec(
                    RenderCtx {
                        renderer,
                        target,
                        xray: None,
                    },
                    &self.output,
                    false,
                );
                // Use the real per-element capture flags and preserve undamaged pixels.
                let mut fb = renderer.bind(&mut self.framebuffer).unwrap();
                self.tracker
                    .render_output(renderer, &mut fb, 1, &scene, Color32F::TRANSPARENT)
                    .unwrap();
                let mapping = copy_framebuffer(renderer, &fb, Fourcc::Abgr8888).unwrap();
                renderer.map_texture(&mapping).unwrap().to_vec()
            })
            .unwrap()
    }
}

fn difference(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 4).count()
}

fn red(frame: &[u8]) -> usize {
    frame
        .chunks_exact(4)
        .filter(|p| p[0] > 190 && p[1] < 60)
        .count()
}

#[test]
fn egl_turns_preserve_the_first_frame_and_hand_off_to_live_layers() {
    let mut panel = Panel::new("screen-rotation { duration-ms 400; curve \"linear\"; };");
    let mut time = 0;
    for to in [
        Transform::_90,
        Transform::Normal,
        Transform::_270,
        Transform::_90,
        Transform::_270,
        Transform::_180,
        Transform::Normal,
    ] {
        let before = panel.frame(time);
        assert!(red(&before) > 2000);
        panel.turn(to);
        assert_eq!(difference(&before, &panel.frame(time)), 0, "{to:?}");
        let width = crate::utils::output_size(&panel.output).w as u16;
        let layer = panel.f.client(panel.client).layer(&panel.bar);
        layer.set_size(width, 12);
        layer.commit();
        panel.f.double_roundtrip(panel.client);
        let moving = panel.frame(time + 100);
        let mid = panel.frame(time + 200);
        let settling = panel.frame(time + 300);
        let near_end = panel.frame(time + 399);
        time += 400;
        let after = panel.frame(time);
        assert!(difference(&before, &moving) > 1000);
        assert!(difference(&moving, &mid) > 1000);
        assert!(difference(&settling, &after) > 1000);
        assert!(difference(&near_end, &after) < 5000, "jump at {to:?}");
        assert!(mid.chunks_exact(4).all(|p| p[3] == 255));
        // The top bar must remain on the edge, not get cropped or split into two ghost bars.
        let green = mid
            .chunks_exact(4)
            .filter(|p| p[1] > 220 && p[0] < 30)
            .count();
        assert!(green > 500, "lost bar during {to:?}: {green}");
        for frame in [&moving, &mid, &settling] {
            // Both the top bar and the application should clear the panel edges.
            for (i, pixel) in frame.chunks_exact(4).enumerate() {
                if i % 400 == 0 || i % 400 == 399 || i / 400 == 0 || i / 400 == 239 {
                    assert!(pixel[0] < 190 && pixel[1] < 190, "clipped at {to:?}: {i}");
                }
            }
        }
        assert_eq!(difference(&after, &panel.frame(time + 1)), 0);
    }
}

#[test]
fn egl_reversing_a_turn_does_not_shrink_the_scene_twice() {
    for ms in [100, 200, 300] {
        let mut panel = Panel::new("screen-rotation { duration-ms 400; curve \"linear\"; };");
        let start = panel.frame(0);
        panel.turn(Transform::_90);
        let middle = panel.frame(ms);
        panel.turn(Transform::Normal);
        assert_eq!(difference(&middle, &panel.frame(ms)), 0, "reverse at {ms}");
        if ms == 100 {
            assert!(red(&panel.frame(ms + 140)) >= red(&middle));
        }
        assert_eq!(difference(&start, &panel.frame(ms + 400)), 0);
    }
}

#[test]
fn egl_reverse_is_continuous_and_input_finishes_only_the_touched_output() {
    let mut panel = Panel::new("");
    panel.f.add_output(2, (400, 240));
    let start = panel.frame(0);
    panel.turn(Transform::_90);
    let middle = panel.frame(108);
    assert!(difference(&start, &middle) > 1000);
    panel.turn(Transform::Normal);
    assert_eq!(difference(&middle, &panel.frame(108)), 0);
    let external = panel.f.niri_output(2).current_location().to_f64();
    panel
        .f
        .niri()
        .finish_rotation_at(external + smithay::utils::Point::from((10., 10.)));
    assert_eq!(difference(&middle, &panel.frame(108)), 0);
    let pointer = panel.f.client(panel.client).state.virtual_pointer();
    pointer.motion_absolute(0, 1, 1, 1024, 1024);
    pointer.button(0, 0x110, ButtonState::Pressed);
    pointer.button(1, 0x110, ButtonState::Released);
    pointer.frame();
    panel.f.double_roundtrip(panel.client);
    assert_eq!(difference(&start, &panel.frame(108)), 0);
}

#[test]
fn egl_theme_change_does_not_replay_a_turn_after_motion_is_disabled() {
    let mut panel = Panel::new("");
    panel.turn(Transform::_90);
    let moving = panel.frame(110);
    let s = panel.f.niri_state();
    s.backend
        .with_primary_renderer(|r| s.niri.do_screen_transition(r, Some(500)));
    s.reload_config(Ok(Panel::config("screen-rotation { off; };")));
    let stopped = panel.frame(111);
    assert!(difference(&moving, &stopped) > 1000);
    assert_eq!(difference(&stopped, &panel.frame(1000)), 0);
}

#[test]
fn egl_rotation_never_leaks_the_output_into_captures_or_a_lock() {
    let mut panel = Panel::new("");
    panel.turn(Transform::_90);
    assert!(red(&panel.frame(0)) > 2000);
    for target in [RenderTarget::ScreenCapture, RenderTarget::Screencast] {
        assert_eq!(red(&panel.pixels(target)), 0);
    }
    let c = panel.f.client(panel.client);
    let _lock = c
        .state
        .session_lock_manager
        .as_ref()
        .unwrap()
        .lock(&c.qh, ());
    panel.f.double_roundtrip(panel.client);
    assert!(panel.f.niri().is_locking_or_locked());
    let locked = panel.frame(30);
    assert_eq!(difference(&locked, &panel.frame(500)), 0);
}

#[test]
fn egl_motion_opt_out_and_no_op_have_no_stale_frame() {
    for extra in [
        "off;",
        "screen-rotation { off; };",
        "screen-rotation { duration-ms 0; };",
    ] {
        let mut panel = Panel::new(extra);
        let before = panel.frame(0);
        panel.turn(Transform::_90);
        let after = panel.frame(0);
        assert!(difference(&before, &after) > 1000);
        assert_eq!(difference(&after, &panel.frame(200)), 0);
    }
    let mut panel = Panel::new("");
    let before = panel.frame(0);
    panel.turn(Transform::Normal);
    assert_eq!(difference(&before, &panel.frame(110)), 0);
}
