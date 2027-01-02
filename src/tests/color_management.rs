//! Reproduction/regression tests for the color-management protocol handlers. These drive the same
//! requests that real clients (wayland-info, mpv gpu-next) send. Because niri builds smithay with
//! `use_system_lib`, a panic in a server dispatch handler unwinds across the C libwayland frame and
//! aborts the process — so any handler panic shows up here as a failing test.

use std::sync::Mutex;
use niri_config::output::Hdr;
use niri_config::{Config, Output};
use smithay::reexports::wayland_protocols::wp::color_management::v1::client::wp_color_manager_v1::{
    Primaries, RenderIntent, TransferFunction,
};

use wayland_client::protocol::wl_surface::WlSurface;

use super::client::ClientId;
use super::*;
use crate::backend::OutputHdrCaps;

/// A fixture whose config opts an output into HDR, so the (gated) `wp_color_manager_v1` global is
/// advertised. Without an HDR-enabled output, niri does not advertise color management at all.
fn fixture_with_hdr() -> Fixture {
    let mut config = Config::default();
    config.outputs.0.push(Output {
        name: "headless-1".to_owned(),
        hdr: Some(Hdr::default()),
        ..Default::default()
    });
    Fixture::with_config(config)
}

#[test]
fn global_is_advertised_and_bound() {
    let mut f = fixture_with_hdr();
    f.add_output(1, (1920, 1080));

    let id = f.add_client();
    f.double_roundtrip(id);

    assert!(
        f.client(id).state.color_manager.is_some(),
        "wp_color_manager_v1 was not advertised/bound"
    );
}

#[test]
fn global_not_advertised_without_hdr_config() {
    // Default config (no `hdr` on any output) must not advertise color management.
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id = f.add_client();
    f.double_roundtrip(id);

    assert!(
        f.client(id).state.color_manager.is_none(),
        "wp_color_manager_v1 must not be advertised without an HDR-enabled output"
    );
}

#[test]
fn probe_output_image_description_like_wayland_info() {
    let mut f = fixture_with_hdr();
    f.add_output(1, (1920, 1080));

    let id = f.add_client();
    f.double_roundtrip(id);

    // get_output -> get_image_description -> get_information, as wayland-info does.
    f.client(id).probe_output_color_management();
    f.double_roundtrip(id);
}

#[test]
fn create_parametric_hdr_description_like_mpv() {
    let mut f = fixture_with_hdr();
    f.add_output(1, (1920, 1080));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);

    // create_parametric_creator -> set BT.2020 + PQ + mastering metadata -> create -> attach to the
    // surface, as mpv --vo=gpu-next does for HDR content.
    f.client(id).create_and_attach_hdr_description(
        &surface,
        TransferFunction::St2084Pq,
        Primaries::Bt2020,
        RenderIntent::Perceptual,
    );
    f.double_roundtrip(id);
}

/// Fixture whose output is `hdr mode="on"` with backend HDR capabilities injected, simulating an
/// HDR-capable monitor on the TTY backend.
fn fixture_with_hdr_mode_on() -> Fixture {
    use niri_config::output::HdrMode;

    let mut config = Config::default();
    config.outputs.0.push(Output {
        name: "headless-1".to_owned(),
        hdr: Some(Hdr {
            mode: HdrMode::On,
            ..Default::default()
        }),
        ..Default::default()
    });
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));

    // The headless backend doesn't probe HDR capabilities; inject them like the TTY backend would.
    f.niri_output(1).user_data().insert_if_missing(|| {
        Mutex::new(OutputHdrCaps {
            supported: true,
            max_luminance: 800,
            min_luminance: 100,
            max_frame_avg_luminance: 600,
        })
    });
    f
}

#[test]
fn feedback_preferred_defaults_to_srgb() {
    let mut f = fixture_with_hdr();
    f.add_output(1, (1920, 1080));

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);

    f.client(id).probe_surface_preferred(&surface);
    f.double_roundtrip(id);

    let client = f.client(id);
    assert_eq!(client.state.info_tf, Some(TransferFunction::Srgb));
    assert_eq!(client.state.info_primaries, Some(Primaries::Srgb));
}

/// Fixture whose output is `hdr mode="auto"` with backend HDR capabilities injected, simulating an
/// HDR-capable monitor on the TTY backend.
fn fixture_with_hdr_mode_auto() -> Fixture {
    use niri_config::output::HdrMode;

    let mut config = Config::default();
    config.outputs.0.push(Output {
        name: "headless-1".to_owned(),
        hdr: Some(Hdr {
            mode: HdrMode::Auto,
            ..Default::default()
        }),
        ..Default::default()
    });
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));

    f.niri_output(1).user_data().insert_if_missing(|| {
        Mutex::new(OutputHdrCaps {
            supported: true,
            max_luminance: 800,
            min_luminance: 100,
            max_frame_avg_luminance: 600,
        })
    });
    f
}

#[test]
fn feedback_preferred_is_pq_with_mode_on() {
    let mut f = fixture_with_hdr_mode_on();

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    // An SDL3-style client probes the preferred description once at startup, before going
    // fullscreen. With mode "on" it must see PQ/BT.2020 right away.
    f.client(id).probe_surface_preferred(&surface);
    f.double_roundtrip(id);

    let client = f.client(id);
    assert_eq!(client.state.info_tf, Some(TransferFunction::St2084Pq));
    assert_eq!(client.state.info_primaries, Some(Primaries::Bt2020));
}

#[test]
fn feedback_preferred_stays_srgb_in_fullscreen_mode_auto() {
    let mut f = fixture_with_hdr_mode_auto();
    let output = f.niri_output(1);

    let id = f.add_client();
    let surface = fullscreen_window(&mut f, id);
    f.niri().refresh_color_management();
    f.double_roundtrip(id);

    // An SDR fullscreen window in auto mode must keep receiving sRGB as preferred so clients
    // following preferred_changed do not switch to PQ and latch HDR on.
    f.client(id).probe_surface_preferred(&surface);
    f.double_roundtrip(id);
    assert_eq!(f.client(id).state.info_tf, Some(TransferFunction::Srgb));
    assert_eq!(f.client(id).state.info_primaries, Some(Primaries::Srgb));
    assert!(f.niri().output_hdr_image_description(&output).is_none());
    assert!(!f.niri().output_blend_description(&output).is_hdr());

    let preferred_changed_before = f.client(id).state.preferred_changed.len();

    // A client-initiated PQ/BT.2020 commit must still engage fullscreen HDR on the output while
    // leaving the window's preferred description at sRGB (avoiding HDR->SDR latching).
    f.client(id).create_and_attach_hdr_description(
        &surface,
        TransferFunction::St2084Pq,
        Primaries::Bt2020,
        RenderIntent::Perceptual,
    );
    f.roundtrip(id);
    f.client(id).window(&surface).surface.commit();
    f.double_roundtrip(id);
    f.niri().refresh_color_management();
    f.double_roundtrip(id);

    assert!(f
        .niri()
        .output_hdr_image_description(&output)
        .is_some_and(|d| d.is_hdr()));
    assert!(f.niri().output_blend_description(&output).is_hdr());

    f.client(id).requery_preferred();
    f.double_roundtrip(id);
    let client = f.client(id);
    assert_eq!(client.state.info_tf, Some(TransferFunction::Srgb));
    assert_eq!(client.state.info_primaries, Some(Primaries::Srgb));
    assert_eq!(
        client.state.preferred_changed.len(),
        preferred_changed_before,
        "auto mode must not send preferred_changed to push PQ"
    );
}

#[test]
fn preferred_identities_are_stable() {
    let mut f = fixture_with_hdr_mode_on();

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    f.client(id).probe_surface_preferred(&surface);
    f.double_roundtrip(id);
    f.client(id).requery_preferred();
    f.double_roundtrip(id);

    let identities = &f.client(id).state.ready_identities;
    assert!(
        identities.len() >= 2,
        "expected two ready events, got {identities:?}"
    );
    let last_two = &identities[identities.len() - 2..];
    assert_eq!(
        last_two[0], last_two[1],
        "the same preferred description must keep the same identity"
    );
}

#[test]
fn hdr_description_on_subsurface_engages() {
    // winewayland (Proton) attaches the HDR image description to a Vulkan *subsurface* of the
    // toplevel, not the toplevel surface itself. Engagement must search the surface tree.
    let mut f = fixture_with_hdr_mode_on();

    let id = f.add_client();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.set_fullscreen(None);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let window = f.client(id).window(&surface);
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    // Vulkan-style subsurface carrying the HDR description.
    let subsurface = f.client(id).create_committed_subsurface(&surface);
    f.roundtrip(id);
    f.client(id).create_and_attach_hdr_description(
        &subsurface,
        TransferFunction::St2084Pq,
        Primaries::Bt2020,
        RenderIntent::Perceptual,
    );
    f.roundtrip(id);
    // The description is double-buffered; commit the subsurface and sync via the parent.
    let subsurface_clone = subsurface.clone();
    subsurface_clone.commit();
    f.client(id).window(&surface).surface.commit();
    f.double_roundtrip(id);

    let output = f.niri_output(1);
    let desc = f.niri().output_hdr_image_description(&output);
    assert!(
        desc.is_some_and(|d| d.is_hdr()),
        "HDR description on a subsurface must engage HDR, got {desc:?}"
    );
}

/// Sets up a fullscreen window with a committed buffer and returns its surface, the shared
/// preamble of the engagement tests.
fn fullscreen_window(f: &mut Fixture, id: ClientId) -> WlSurface {
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.set_fullscreen(None);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let window = f.client(id).window(&surface);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

#[test]
fn windows_scrgb_engages_hdr() {
    // winewayland in scRGB mode uses create_windows_scrgb rather than a parametric
    // description; it must become ready, attach, and engage HDR like PQ content.
    let mut f = fixture_with_hdr_mode_on();

    let id = f.add_client();
    let surface = fullscreen_window(&mut f, id);

    let ready_before = f.client(id).state.ready_identities.len();
    f.client(id).create_and_attach_scrgb_description(&surface);
    f.roundtrip(id);
    // The description is double-buffered surface state.
    f.client(id).window(&surface).surface.commit();
    f.double_roundtrip(id);

    let ready = &f.client(id).state.ready_identities;
    assert!(
        ready.len() > ready_before,
        "the scRGB image description must deliver ready, got {ready:?}"
    );

    let output = f.niri_output(1);
    let desc = f.niri().output_hdr_image_description(&output);
    assert!(
        desc.is_some_and(|d| d.windows_scrgb),
        "a fullscreen scRGB description must engage HDR with the flag intact, got {desc:?}"
    );
}

#[test]
fn windows_bt2100_engages_hdr() {
    // winewayland maps VK_COLOR_SPACE_HDR10_ST2084_EXT swapchains through the v3
    // create_windows_bt2100 request; the description must become ready, attach, and engage
    // HDR like other PQ content.
    let mut f = fixture_with_hdr_mode_on();

    let id = f.add_client();
    let surface = fullscreen_window(&mut f, id);

    let ready_before = f.client(id).state.ready_identities.len();
    f.client(id).create_and_attach_bt2100_description(&surface);
    f.roundtrip(id);
    f.client(id).window(&surface).surface.commit();
    f.double_roundtrip(id);

    let ready = &f.client(id).state.ready_identities;
    assert!(
        ready.len() > ready_before,
        "the BT.2100 image description must deliver ready, got {ready:?}"
    );

    let output = f.niri_output(1);
    let desc = f.niri().output_hdr_image_description(&output);
    assert!(
        desc.is_some_and(|d| d.windows_bt2100),
        "a fullscreen BT.2100 description must engage HDR with the flag intact, got {desc:?}"
    );
}

#[test]
fn output_description_luminances_satisfy_wine_hdr_check() {
    // winewayland only reports an HDR display to Windows when the output image description's
    // max target luminance exceeds its reference white — both read from the info events. Probe
    // the output like the wine driver does and evaluate its exact condition.
    let mut f = fixture_with_hdr_mode_on();

    let id = f.add_client();
    f.double_roundtrip(id);

    f.client(id).probe_output_color_management();
    f.double_roundtrip(id);

    let client = f.client(id);
    let (_, _, reference_lum) = client
        .state
        .info_luminances
        .expect("the luminances info event must be sent");
    let (_, max_target_lum) = client
        .state
        .info_target_luminance
        .expect("the target_luminance info event must be sent");
    // Reference white 203 cd/m² (default), max target = the injected EDID max of 800 cd/m².
    assert_eq!(reference_lum, 203);
    assert_eq!(max_target_lum, 800);
    assert!(
        max_target_lum > reference_lum,
        "wine's HDR display detection requires max target luminance > reference white"
    );
}

#[test]
fn extended_target_volume_roundtrip() {
    use smithay::wayland::color::management::{Chromaticities, Primaries as ServerPrimaries};

    // A target color volume (BT.2020 mastering primaries) exceeding the container primaries
    // (sRGB) requires the advertised extended_target_volume feature; without it, smithay
    // fails the description gracefully and set_image_description would raise a protocol
    // error. The mastering primaries must round-trip into the engaged description, where the
    // TTY backend forwards them as ST 2086 metadata.
    let mut f = fixture_with_hdr_mode_on();

    let id = f.add_client();
    let surface = fullscreen_window(&mut f, id);

    f.client(id)
        .create_and_attach_hdr_description_with_target_volume(
            &surface,
            TransferFunction::St2084Pq,
            Primaries::Srgb,
            RenderIntent::Perceptual,
        );
    f.roundtrip(id);
    f.client(id).window(&surface).surface.commit();
    f.double_roundtrip(id);

    let output = f.niri_output(1);
    let desc = f
        .niri()
        .output_hdr_image_description(&output)
        .expect("PQ description must engage HDR");
    assert_eq!(
        desc.mastering_primaries,
        Some(Chromaticities::from_named(ServerPrimaries::Bt2020)),
        "client mastering display primaries must be preserved"
    );
    assert_eq!(desc.primaries.named, Some(ServerPrimaries::Srgb));
}

#[test]
fn custom_primaries_description() {
    use smithay::wayland::color::management::Chromaticities;

    // A set_primaries client provides raw chromaticity coordinates instead of a named set;
    // the description must be created (the feature is advertised) and the raw values must be
    // visible server-side, with no named primaries attached.
    let mut f = fixture_with_hdr_mode_on();

    let id = f.add_client();
    let surface = fullscreen_window(&mut f, id);

    // Display P3 coordinates, in protocol wire units (xy * 1e6).
    let p3 = [
        (680_000, 320_000),
        (265_000, 690_000),
        (150_000, 60_000),
        (312_700, 329_000),
    ];
    f.client(id).create_and_attach_custom_primaries_description(
        &surface,
        TransferFunction::St2084Pq,
        p3,
        RenderIntent::Perceptual,
    );
    f.roundtrip(id);
    f.client(id).window(&surface).surface.commit();
    f.double_roundtrip(id);

    let output = f.niri_output(1);
    let desc = f
        .niri()
        .output_hdr_image_description(&output)
        .expect("PQ description must engage HDR");
    assert_eq!(desc.primaries.named, None);
    assert_eq!(
        desc.primaries.values,
        Some(Chromaticities {
            red: p3[0],
            green: p3[1],
            blue: p3[2],
            white: p3[3],
        })
    );
}

mod windowed {
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::sync::{Arc, OnceLock};

    use smithay::backend::allocator::Fourcc;
    use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
    use smithay::utils::Transform;
    use wayland_client::protocol::{wl_registry, wl_shm};
    use wayland_client::{Connection, Dispatch, QueueHandle};

    use super::*;
    use crate::layout::ActivateWindow;
    use crate::render_helpers::blend::set_frame_blend;
    use crate::render_helpers::{render_to_vec, RenderCtx, RenderTarget};
    use crate::tests::client::{LayerConfigureProps, State};

    // Single-pixel protocol buffers take the solid-color path. Use real SHM textures.
    type Shm = Arc<OnceLock<wl_shm::WlShm>>;
    impl Dispatch<wl_registry::WlRegistry, Shm> for State {
        fn event(
            _: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            shm: &Shm,
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name, interface, ..
            } = event
            {
                if interface == "wl_shm" {
                    shm.set(registry.bind(name, 1, qh, ())).unwrap();
                }
            }
        }
    }

    fn map(f: &mut Fixture, id: ClientId, shm: &wl_shm::WlShm, value: u8) -> WlSurface {
        let w = f.client(id).create_window();
        let surface = w.surface.clone();
        w.commit();
        f.double_roundtrip(id);
        let w = f.client(id).window(&surface);
        use smithay::reexports::rustix::fs::{memfd_create, MemfdFlags};
        let mut file = std::fs::File::from(memfd_create("pq", MemfdFlags::CLOEXEC).unwrap());
        file.write_all(&[value, value, value, 255]).unwrap();
        let pool = shm.create_pool(file.as_fd(), 4, &w.qh, ());
        let buf = pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Xrgb8888, &w.qh, ());
        w.surface.attach(Some(&buf), 0, 0);
        w.set_size(120, 80);
        w.ack_last_and_commit();
        f.double_roundtrip(id);
        surface
    }

    fn scene(f: &mut Fixture, expected: bool, check_pixels: bool) {
        let output = f.niri_output(1);
        let state = f.niri_state();
        state.niri.update_render_elements(Some(&output));
        state
            .backend
            .with_primary_renderer(|renderer| {
                let ctx = RenderCtx {
                    renderer,
                    target: RenderTarget::Output,
                    xray: None,
                };
                let elements = state.niri.render_to_vec(ctx, &output, false);
                assert_eq!(
                    state.niri.windowed_hdr_visible(&output, &elements),
                    expected
                );
                if check_pixels {
                    set_frame_blend(renderer, expected.then_some(203.), None);
                    use smithay::backend::renderer::element::{Element, Id, RenderElement};
                    use smithay::wayland::color::management::get_surface_description;
                    // Inspect the real scene's exported buffers. Both clients stay mapped
                    // across focus changes, but the safe passthrough client must swap.
                    let mut checked = [false; 2];
                    for window in state.niri.layout.windows_for_output(&output) {
                        let wl = window.toplevel().wl_surface();
                        let id = Id::from_wayland_resource(wl);
                        let elem = elements.iter().find(|e| e.id() == &id).unwrap();
                        let pq = get_surface_description(wl).0.is_some_and(|d| d.is_hdr());
                        assert_eq!(elem.underlying_storage(renderer).is_some(), pq == expected);
                        checked[pq as usize] = true;
                    }
                    assert_eq!(checked, [true, true]);
                    let pixels = render_to_vec(
                        renderer,
                        (480, 200).into(),
                        1.0.into(),
                        Transform::Normal,
                        Fourcc::Abgr2101010,
                        elements.into_iter().rev(),
                    )
                    .unwrap();
                    set_frame_blend(renderer, None, None);
                    // SDR white -> ST 2084(203 nits) = 0.5807. Client PQ is not re-encoded.
                    // On withdrawal the unfocused 1000-nit patch must also map to white.
                    let codes: &[u32] = if expected { &[594, 770] } else { &[1023] };
                    for &code in codes {
                        let n = pixels
                            .chunks_exact(4)
                            .filter(|p| {
                                let rgb = u32::from_ne_bytes((*p).try_into().unwrap());
                                [0, 10, 20]
                                    .iter()
                                    .all(|shift| ((rgb >> shift) & 1023u32).abs_diff(code) <= 2)
                            })
                            .count();
                        let min = if expected { 4000 } else { 15000 };
                        assert!(n > min, "only {n} pixels near {code}");
                    }
                }
            })
            .unwrap();
    }

    #[test]
    fn mixed_pq_follows_focus_occlusion_minimize_and_lock() {
        let config = Config::parse_mem(
            r#"
            output "headless-1" { hdr mode="auto" { windowed; }; }
            animations { off; }
            hotkey-overlay { skip-at-startup; }
        "#,
        )
        .unwrap();
        let mut f = Fixture::with_config(config);
        f.niri_state().backend.headless().add_renderer().unwrap();
        f.add_output(1, (480, 200));
        let output = f.niri_output(1);
        output.user_data().insert_if_missing(|| {
            Mutex::new(OutputHdrCaps {
                supported: true,
                max_luminance: 1207,
                ..Default::default()
            })
        });
        let id = f.add_client();
        let shm = Shm::default();
        let c = f.client(id);
        c.display.get_registry(&c.qh, shm.clone());
        f.double_roundtrip(id);
        let shm = shm.get().unwrap();
        let _white = map(&mut f, id, shm, 255);
        let surface = map(&mut f, id, shm, 192);
        let pq = f.niri().layout.focus().unwrap().id();
        let c = f.client(id);
        let manager = c.state.color_manager.clone().unwrap();
        let cm = manager.get_surface(&surface, &c.qh, ());
        let set = |c: &mut client::Client, tf, primaries| {
            let creator = manager.create_parametric_creator(&c.qh, ());
            creator.set_tf_named(tf);
            creator.set_primaries_named(primaries);
            cm.set_image_description(&creator.create(&c.qh, ()), RenderIntent::Perceptual);
        };
        set(c, TransferFunction::Gamma22, Primaries::Bt2020);
        surface.commit();
        f.double_roundtrip(id);
        scene(&mut f, false, false); // SDR with a wide gamut
        set(f.client(id), TransferFunction::St2084Pq, Primaries::Srgb);
        surface.commit();
        f.double_roundtrip(id);
        scene(&mut f, false, false); // wrong container primaries for numeric passthrough
        set(f.client(id), TransferFunction::St2084Pq, Primaries::Bt2020);
        f.double_roundtrip(id);
        scene(&mut f, false, false); // pending description must not trigger
        surface.commit();
        f.double_roundtrip(id);
        scene(&mut f, true, true);
        assert!(!f.niri().output_blend_description(&output).is_hdr());
        // The headless backend has no VBlank. Inject the successful flip and
        // verify the client is *still* not asked to produce PQ in a window.
        f.niri()
            .output_state
            .get_mut(&output)
            .unwrap()
            .hdr_scanout_active = true;
        assert!(f.niri().output_blend_description(&output).is_hdr());
        f.client(id).probe_surface_preferred(&surface);
        f.double_roundtrip(id);
        assert_eq!(f.client(id).state.info_tf, Some(TransferFunction::Srgb));

        let layer = f.client(id).create_layer(None, Layer::Overlay, "cover");
        let cover = layer.surface.clone();
        layer.set_configure_props(LayerConfigureProps {
            size: Some((480, 200)),
            ..Default::default()
        });
        layer.commit();
        f.roundtrip(id);
        let layer = f.client(id).layer(&cover);
        let black = layer
            .spbm
            .create_u32_rgba_buffer(0, 0, 0, u32::MAX, &layer.qh, ());
        layer.surface.attach(Some(&black), 0, 0);
        layer.set_size(480, 200);
        layer.ack_last_and_commit();
        f.double_roundtrip(id);
        assert_eq!(f.niri().layout.focus().unwrap().id(), pq);
        scene(&mut f, false, false);
        cover.attach(None, 0, 0);
        cover.commit();
        f.double_roundtrip(id);
        scene(&mut f, true, false);
        f.niri().layout.focus_left();
        f.double_roundtrip(id);
        scene(&mut f, false, true);
        let pq = f.niri().find_window_by_id(pq).unwrap();
        f.niri().layout.activate_window(&pq);
        f.double_roundtrip(id);
        scene(&mut f, true, false);
        assert!(f.niri().layout.minimize_window(&pq));
        f.double_roundtrip(id);
        scene(&mut f, false, false);
        f.niri()
            .layout
            .restore_window(Some(&pq), None, ActivateWindow::Yes)
            .unwrap();
        f.double_roundtrip(id);
        scene(&mut f, true, false);
        cm.unset_image_description();
        surface.commit();
        f.double_roundtrip(id);
        scene(&mut f, false, false);
        set(f.client(id), TransferFunction::St2084Pq, Primaries::Bt2020);
        surface.commit();
        f.double_roundtrip(id);
        scene(&mut f, true, false);
        let c = f.client(id);
        let _lock = c
            .state
            .session_lock_manager
            .as_ref()
            .unwrap()
            .lock(&c.qh, ());
        f.double_roundtrip(id);
        scene(&mut f, false, false);
    }
}
