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
    fn config_with(extra: &str, desktop_color: Option<&str>) -> Config {
        let layout_color =
            desktop_color.map_or_else(String::new, |c| format!("background-color \"{c}\";"));
        let overview_color = desktop_color.map_or_else(String::new, |c| {
            format!("overview {{ backdrop-color \"{c}\"; }}")
        });
        Config::parse_mem(&format!(
            r#"
            layout {{ gaps 0; border {{ off; }}; focus-ring {{ off; }}; shadow {{ off; }}; {layout_color} }}
            hotkey-overlay {{ skip-at-startup; }}
            {overview_color}
            window-rule {{ block-out-from "screen-capture"; }}
            output "headless-1" {{ scale 1.25; }}
            animations {{ window-open {{ off; }}; {extra} }}
            "#
        ))
        .unwrap()
    }

    fn config(extra: &str) -> Config {
        Self::config_with(extra, None)
    }

    fn new(extra: &str) -> Self {
        Self::new_with_config(Self::config(extra))
    }

    fn new_with_desktop(extra: &str) -> Self {
        Self::new_with_config(Self::config_with(extra, Some("#ff00ff")))
    }

    fn new_with_config(config: Config) -> Self {
        let mut f = Fixture::with_config(config);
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

    fn create_lock_surface(&mut self) -> WlSurface {
        let output = self.f.client(self.client).output("headless-1");
        let surface = {
            let client = self.f.client(self.client);
            client.create_lock_surface(&output).surface.clone()
        };
        self.f.double_roundtrip(self.client);
        surface
    }

    fn map_lock_surface(&mut self, color: (u32, u32, u32, u32)) -> WlSurface {
        let surface = self.create_lock_surface();
        self.ack_lock_surface(&surface, color);
        assert!(matches!(
            self.f.niri().lock_state,
            crate::niri::LockState::Locked(_)
        ));
        surface
    }

    fn map_lock_surface_until_locking(&mut self, color: (u32, u32, u32, u32)) -> WlSurface {
        let surface = self.create_lock_surface();
        {
            let client = self.f.client(self.client);
            let lock_surface = client.lock_surface(&surface);
            lock_surface.ack_last();
            lock_surface.attach_color(color.0, color.1, color.2, color.3);
            lock_surface.fit_last_configure();
            lock_surface.commit();
            client.connection.flush().unwrap();
        }
        let server = &mut self.f.state.server;
        server
            .event_loop
            .dispatch(Duration::ZERO, &mut server.state)
            .unwrap();
        assert!(matches!(
            self.f.niri().lock_state,
            crate::niri::LockState::Locking(_)
        ));
        surface
    }

    fn ack_lock_surface(&mut self, surface: &WlSurface, color: (u32, u32, u32, u32)) {
        {
            let client = self.f.client(self.client);
            let lock_surface = client.lock_surface(surface);
            lock_surface.ack_last();
            lock_surface.attach_color(color.0, color.1, color.2, color.3);
            lock_surface.fit_last_configure();
            lock_surface.commit();
        }
        self.f.double_roundtrip(self.client);
    }

    fn resize_lock_surface(&mut self, surface: &WlSurface, color: (u32, u32, u32, u32)) {
        self.f.double_roundtrip(self.client);
        self.ack_lock_surface(surface, color);
    }

    fn destroy_lock_surface_role(&mut self, surface: &WlSurface) {
        {
            let client = self.f.client(self.client);
            client.lock_surface(surface).lock_surface.destroy();
        }
        self.f.double_roundtrip(self.client);
    }

    fn unlock(&mut self) {
        {
            let client = self.f.client(self.client);
            client.unlock_session();
        }
        self.f.double_roundtrip(self.client);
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
        .filter(|p| p[0] > 190 && p[1] < 60 && p[2] < 60)
        .count()
}

fn green(frame: &[u8]) -> usize {
    frame
        .chunks_exact(4)
        .filter(|p| p[1] > 190 && p[0] < 60 && p[2] < 60)
        .count()
}

fn blue(frame: &[u8]) -> usize {
    frame
        .chunks_exact(4)
        .filter(|p| p[2] > 190 && p[0] < 60 && p[1] < 60)
        .count()
}

fn magenta(frame: &[u8]) -> usize {
    frame
        .chunks_exact(4)
        .filter(|p| p[0] > 190 && p[1] < 60 && p[2] > 190)
        .count()
}

fn blue_green_mix(frame: &[u8]) -> usize {
    frame
        .chunks_exact(4)
        .filter(|p| p[0] < 60 && p[1] > 60 && p[1] < 235 && p[2] > 60 && p[2] < 235)
        .count()
}

fn lock_backdrop(frame: &[u8]) -> usize {
    frame
        .chunks_exact(4)
        .filter(|p| p[0].abs_diff(76) <= 3 && p[1].abs_diff(25) <= 3 && p[2].abs_diff(25) <= 3)
        .count()
}

fn rotation_matte(frame: &[u8]) -> usize {
    frame
        .chunks_exact(4)
        .filter(|p| p[0].abs_diff(38) <= 3 && p[1].abs_diff(38) <= 3 && p[2].abs_diff(38) <= 3)
        .count()
}

#[test]
fn egl_lock_surface_reconfigures_with_the_output_transform() {
    let mut panel =
        Panel::new_with_desktop("screen-rotation { duration-ms 400; curve \"linear\"; };");
    let lock = panel.map_lock_surface((0, u32::MAX, 0, u32::MAX));
    let initial = panel
        .f
        .client(panel.client)
        .lock_surface(&lock)
        .configures_received
        .last()
        .unwrap()
        .1;
    assert_eq!(initial, (320, 192));

    panel.turn(Transform::_90);
    panel.f.double_roundtrip(panel.client);
    let turned = panel
        .f
        .client(panel.client)
        .lock_surface(&lock)
        .configures_received
        .last()
        .unwrap()
        .1;
    assert_eq!(
        turned,
        (192, 320),
        "lock surface must be reconfigured for portrait"
    );

    panel.resize_lock_surface(&lock, (0, u32::MAX, 0, u32::MAX));
    let after = panel.frame(400);
    assert_eq!(
        green(&after),
        after.len() / 4,
        "portrait lock surface must cover the output"
    );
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

#[test]
fn egl_locked_rotation_animates_the_locked_surface_only() {
    let mut panel =
        Panel::new_with_desktop("screen-rotation { duration-ms 400; curve \"linear\"; };");
    let lock = panel.map_lock_surface((0, 0, u32::MAX, u32::MAX));
    let before = panel.frame(0);
    assert_eq!(red(&before), 0);
    assert_eq!(magenta(&before), 0);
    assert!(blue(&before) > 5000);

    panel.turn(Transform::_90);
    assert_eq!(difference(&before, &panel.frame(0)), 0);

    panel.resize_lock_surface(&lock, (0, u32::MAX, 0, u32::MAX));
    let moving = panel.frame(100);
    let mid = panel.frame(200);
    let settling = panel.frame(300);
    let after = panel.frame(400);

    assert!(difference(&moving, &mid) > 1000);
    assert!(difference(&mid, &settling) > 1000);
    assert!(difference(&settling, &after) > 1000);
    assert_eq!(difference(&after, &panel.frame(401)), 0);

    for frame in [&before, &moving, &mid, &settling, &after] {
        assert_eq!(
            red(frame),
            0,
            "unlocked desktop window leaked into locked rotation"
        );
        assert_eq!(
            magenta(frame),
            0,
            "unlocked desktop backdrop leaked into locked rotation"
        );
        assert_eq!(
            lock_backdrop(frame),
            0,
            "locked rotation must not expose the red lock fallback"
        );
    }
    assert!(blue(&moving) > 2000);
    assert_eq!(green(&moving), 0);
    assert!(rotation_matte(&moving) > 1000);
    assert_eq!(blue(&mid), 0);
    assert_eq!(green(&mid), 0);
    assert!(
        blue_green_mix(&mid) > 1000,
        "midpoint must show the old-blue to live-green crossfade"
    );
    assert!(rotation_matte(&mid) > 1000);
    assert_eq!(blue(&settling), 0);
    assert!(green(&settling) > 5000);
    assert!(rotation_matte(&settling) > 0);
    assert!(green(&after) > 5000);
    assert_eq!(blue(&after), 0);
    assert_eq!(rotation_matte(&after), 0);
}

#[test]
fn egl_locked_rotation_moves_like_the_desktop_over_a_neutral_matte() {
    let mut panel =
        Panel::new_with_desktop("screen-rotation { duration-ms 400; curve \"linear\"; };");
    let lock = panel.map_lock_surface((0, 0, u32::MAX, u32::MAX));
    let shm = panel.f.client(panel.client).state.shm.clone().unwrap();
    panel.f.double_roundtrip(panel.client);
    {
        let client = panel.f.client(panel.client);
        client.lock_surface(&lock).attach_pattern(
            &shm,
            320,
            192,
            [(255, 255, 255), (0, 0, 255), (0, 0, 255), (255, 255, 255)],
        );
    }
    panel.f.double_roundtrip(panel.client);
    let before = panel.frame(0);
    assert_eq!(red(&before), 0);
    assert_eq!(magenta(&before), 0);
    assert!(blue(&before) > 5000);

    panel.turn(Transform::_90);
    let start = panel.frame(0);
    assert_eq!(difference(&before, &start), 0);
    assert_eq!(lock_backdrop(&start), 0);
    assert_eq!(rotation_matte(&start), 0);

    panel.f.double_roundtrip(panel.client);
    {
        let client = panel.f.client(panel.client);
        let lock_surface = client.lock_surface(&lock);
        assert_eq!(
            lock_surface.configures_received.last().unwrap().1,
            (192, 320)
        );
        lock_surface.ack_last();
        lock_surface.attach_pattern(
            &shm,
            192,
            320,
            [(0, 255, 0), (255, 255, 255), (255, 255, 255), (0, 255, 0)],
        );
    }
    panel.f.double_roundtrip(panel.client);
    let moving = panel.frame(100);
    let mid = panel.frame(200);
    let settling = panel.frame(300);
    let after = panel.frame(400);

    assert!(difference(&before, &moving) > 1000);
    assert!(difference(&moving, &mid) > 1000);
    assert!(difference(&mid, &settling) > 1000);
    assert!(difference(&settling, &after) > 1000);
    assert!(difference(&before, &after) > 1000);

    for frame in [&before, &start, &moving, &mid, &settling, &after] {
        assert_eq!(red(frame), 0);
        assert_eq!(magenta(frame), 0);
        assert_eq!(
            lock_backdrop(frame),
            0,
            "the red lock fallback must never appear, even mid-rotation"
        );
    }
    assert!(blue(&moving) > 5000);
    assert_eq!(green(&moving), 0);
    assert!(rotation_matte(&moving) > 1000);
    assert_eq!(blue(&mid), 0);
    assert_eq!(green(&mid), 0);
    assert!(rotation_matte(&mid) > 1000);
    assert_eq!(blue(&settling), 0);
    assert!(green(&settling) > 5000);
    assert!(rotation_matte(&settling) > 0);
    assert_eq!(blue(&after), 0);
    assert!(green(&after) > 5000);
    assert_eq!(rotation_matte(&after), 0);
    assert_eq!(
        difference(&after, &panel.pixels(RenderTarget::ScreenCapture)),
        0
    );
}

#[test]
fn egl_locked_rotation_waits_for_lock_surface_reconfigure() {
    let mut panel =
        Panel::new_with_desktop("screen-rotation { duration-ms 400; curve \"linear\"; };");
    let lock = panel.map_lock_surface((0, 0, u32::MAX, u32::MAX));
    let before = panel.frame(0);
    panel.turn(Transform::_90);

    // Without a new lock-surface buffer, the transition stays at frame zero;
    // no stretched old frame is ever morphed into the new aspect ratio.
    let waiting = panel.frame(100);
    let waiting_past_duration = panel.frame(500);
    for frame in [&waiting, &waiting_past_duration] {
        assert_eq!(difference(&before, frame), 0);
        assert_eq!(red(frame), 0);
        assert_eq!(magenta(frame), 0);
        assert_eq!(lock_backdrop(frame), 0);
        assert_eq!(green(frame), 0);
        assert_eq!(rotation_matte(frame), 0);
    }

    // Once the client commits the rotated lock surface, the desktop card
    // transition starts from the old frame and hands off to the new frame.
    panel.resize_lock_surface(&lock, (0, u32::MAX, 0, u32::MAX));
    let moving = panel.frame(600);
    let mid = panel.frame(700);
    let settling = panel.frame(800);
    let after = panel.frame(1000);
    for frame in [&moving, &mid, &settling, &after] {
        assert_eq!(red(frame), 0);
        assert_eq!(magenta(frame), 0);
        assert_eq!(lock_backdrop(frame), 0);
    }
    assert!(difference(&before, &moving) > 1000);
    assert!(difference(&moving, &mid) > 1000);
    assert!(difference(&mid, &settling) > 1000);
    assert!(difference(&settling, &after) > 1000);
    assert!(blue(&moving) > 2000);
    assert_eq!(green(&moving), 0);
    assert!(rotation_matte(&moving) > 1000);
    assert_eq!(blue(&mid), 0);
    assert_eq!(green(&mid), 0);
    assert!(blue_green_mix(&mid) > 1000);
    assert!(rotation_matte(&mid) > 1000);
    assert_eq!(blue(&settling), 0);
    assert!(green(&settling) > 5000);
    assert!(rotation_matte(&settling) > 0);
    assert_eq!(blue(&after), 0);
    assert!(green(&after) > 5000);
    assert_eq!(rotation_matte(&after), 0);
    assert_eq!(
        difference(&after, &panel.pixels(RenderTarget::ScreenCapture)),
        0
    );
}

#[test]
fn egl_locked_rotation_reversal_stays_fullscreen() {
    let mut panel =
        Panel::new_with_desktop("screen-rotation { duration-ms 400; curve \"linear\"; };");
    let lock = panel.map_lock_surface((0, 0, u32::MAX, u32::MAX));
    panel.turn(Transform::_90);
    panel.f.double_roundtrip(panel.client);
    panel.resize_lock_surface(&lock, (0, u32::MAX, 0, u32::MAX));
    let turning = panel.frame(100);

    panel.turn(Transform::Normal);
    panel.f.double_roundtrip(panel.client);
    panel.resize_lock_surface(&lock, (0, 0, u32::MAX, u32::MAX));
    let reversing = panel.frame(108);
    let settled = panel.frame(700);

    for frame in [&turning, &reversing, &settled] {
        assert_eq!(red(frame), 0);
        assert_eq!(magenta(frame), 0);
        assert_eq!(lock_backdrop(frame), 0);
    }
    assert_eq!(difference(&settled, &panel.frame(701)), 0);
    assert!(blue(&settled) > 5000);
    assert_eq!(green(&settled), 0);
}

#[test]
fn egl_locked_rotation_is_not_captured_and_clears_on_unlock() {
    let mut panel =
        Panel::new_with_desktop("screen-rotation { duration-ms 400; curve \"linear\"; };");
    let lock = panel.map_lock_surface((0, 0, u32::MAX, u32::MAX));
    let before = panel.frame(0);
    assert_eq!(red(&before), 0);
    assert_eq!(magenta(&before), 0);
    assert!(blue(&before) > 5000);

    panel.turn(Transform::_90);
    assert_eq!(difference(&before, &panel.frame(0)), 0);
    panel.resize_lock_surface(&lock, (0, u32::MAX, 0, u32::MAX));
    let _ = panel.frame(100);
    let mid = panel.frame(200);
    assert!(difference(&before, &mid) > 1000);
    assert_eq!(blue(&mid), 0);
    assert_eq!(green(&mid), 0);
    assert!(blue_green_mix(&mid) > 1000);

    for target in [RenderTarget::ScreenCapture, RenderTarget::Screencast] {
        let capture = panel.pixels(target);
        assert_eq!(red(&capture), 0);
        assert_eq!(magenta(&capture), 0);
        assert_eq!(blue(&capture), 0);
        assert!(green(&capture) > 5000);
        assert!(difference(&mid, &capture) > 1000);
    }

    panel.unlock();
    let unlocked = panel.frame(200);
    assert_eq!(blue(&unlocked), 0);
    assert!(red(&unlocked) > 2000);
    assert!(magenta(&unlocked) > 5000);
    assert!(difference(&mid, &unlocked) > 1000);
}

#[test]
fn egl_replacing_a_lock_surface_drops_the_old_locked_transition() {
    let mut panel =
        Panel::new_with_desktop("screen-rotation { duration-ms 400; curve \"linear\"; };");
    let first = panel.map_lock_surface((0, 0, u32::MAX, u32::MAX));
    let before = panel.frame(0);
    assert_eq!(red(&before), 0);
    assert_eq!(magenta(&before), 0);
    assert!(blue(&before) > 5000);

    panel.turn(Transform::_90);
    assert_eq!(difference(&before, &panel.frame(0)), 0);
    panel.resize_lock_surface(&first, (0, 0, u32::MAX, 0));
    let mid = panel.frame(200);
    assert!(difference(&before, &mid) > 1000);
    assert_eq!(magenta(&mid), 0);
    assert_eq!(red(&mid), 0);

    panel.destroy_lock_surface_role(&first);
    let second = panel.map_lock_surface((0, u32::MAX, 0, u32::MAX));
    assert_ne!(first, second);

    let replaced = panel.frame(100);
    assert_eq!(blue(&replaced), 0);
    assert_eq!(magenta(&replaced), 0);
    assert_eq!(red(&replaced), 0);
    assert!(green(&replaced) > 5000);
    assert_eq!(difference(&replaced, &panel.frame(500)), 0);
}

#[test]
fn egl_screen_rotation_rejects_waiting_and_locking_states() {
    let mut panel =
        Panel::new_with_desktop("screen-rotation { duration-ms 400; curve \"linear\"; };");
    panel.f.client(panel.client).request_lock();
    panel.f.double_roundtrip(panel.client);
    assert!(panel.f.niri().is_locking_or_locked());
    assert!(!panel.f.niri().is_locked());
    assert!(matches!(
        panel.f.niri().lock_state,
        crate::niri::LockState::WaitingForSurfaces { .. }
    ));
    panel.turn(Transform::_90);
    let waiting = panel.frame(0);
    assert!(magenta(&waiting) > 5000);
    assert_eq!(difference(&waiting, &panel.frame(200)), 0);

    let mut panel =
        Panel::new_with_desktop("screen-rotation { duration-ms 400; curve \"linear\"; };");
    let _lock = panel.map_lock_surface_until_locking((0, 0, u32::MAX, u32::MAX));
    assert!(panel.f.niri().is_locking_or_locked());
    assert!(matches!(
        panel.f.niri().lock_state,
        crate::niri::LockState::Locking(_)
    ));
    panel.turn(Transform::_90);
    let locking = panel.frame(0);
    assert_eq!(red(&locking), 0);
    assert_eq!(magenta(&locking), 0);
    assert_eq!(difference(&locking, &panel.frame(200)), 0);
    assert!(matches!(
        panel.f.niri().lock_state,
        crate::niri::LockState::Locking(_)
    ));
}
