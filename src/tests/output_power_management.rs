use smithay::reexports::wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_v1;

use super::client::ClientId;
use super::*;

fn bind_power(f: &mut Fixture, id: ClientId, name: &str) {
    let output = f.client(id).output(name);
    f.client(id).get_output_power(&output);
    f.roundtrip(id);
}

#[test]
fn global_is_advertised_and_tracks_host_monitor_power() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.roundtrip(id);

    assert!(
        f.client(id).state.output_power_manager.is_some(),
        "zwlr_output_power_manager_v1 was not advertised"
    );

    bind_power(&mut f, id, "headless-1");
    assert_eq!(f.client(id).state.output_powers[0].modes, [true]);

    let state = f.niri_state();
    state.niri.deactivate_monitors(&mut state.backend);
    f.roundtrip(id);
    assert_eq!(f.client(id).state.output_powers[0].modes, [true, false]);

    let state = f.niri_state();
    state.niri.activate_monitors(&mut state.backend);
    f.roundtrip(id);
    assert_eq!(
        f.client(id).state.output_powers[0].modes,
        [true, false, true]
    );
}

#[test]
fn set_mode_controls_monitor_power_for_every_client() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let first = f.add_client();
    let second = f.add_client();
    f.roundtrip(first);
    f.roundtrip(second);
    bind_power(&mut f, first, "headless-1");
    bind_power(&mut f, second, "headless-1");

    let power = &mut f.client(first).state.output_powers[0];
    power.control.set_mode(zwlr_output_power_v1::Mode::Off);
    f.double_roundtrip(first);
    f.roundtrip(second);

    assert!(!f.niri().monitors_active);
    assert_eq!(f.client(first).state.output_powers[0].modes, [true, false]);
    assert_eq!(f.client(second).state.output_powers[0].modes, [true, false]);

    let power = &mut f.client(second).state.output_powers[0];
    power.control.set_mode(zwlr_output_power_v1::Mode::On);
    f.double_roundtrip(second);
    f.roundtrip(first);

    assert!(f.niri().monitors_active);
    assert_eq!(
        f.client(first).state.output_powers[0].modes,
        [true, false, true]
    );
    assert_eq!(
        f.client(second).state.output_powers[0].modes,
        [true, false, true]
    );
}

#[test]
fn output_removal_fails_its_power_control() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    f.roundtrip(id);
    bind_power(&mut f, id, "headless-1");

    let output = f.niri_output(1);
    f.niri().remove_output(&output);
    f.double_roundtrip(id);

    assert!(f.client(id).state.output_powers[0].failed);
}
