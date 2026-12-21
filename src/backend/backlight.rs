//! Save and restore the panel backlight across SDR <-> HDR transitions.
//!
//! Some panels (notably the SM8750 tablet panels driven through ktz8866/ktz8869) change
//! their backlight level when the connector switches to HDR signalling. Entering HDR
//! snapshots the current SDR brightness and leaving HDR restores it. Outputs without a
//! backlight device (external DisplayPort monitors) are a no-op.

use std::fs;
use std::path::{Path, PathBuf};

use tracing::warn;

/// Backlight save/restore state for one output.
#[derive(Debug, Default)]
pub struct BacklightController {
    brightness: Option<PathBuf>,
    saved: Option<u32>,
}

impl BacklightController {
    /// Discovers the backlight device for `connector`.
    ///
    /// `class_drm` and `class_backlight` are the sysfs roots (`/sys/class/drm` and
    /// `/sys/class/backlight` in production) so the lookup is testable against a fake tree.
    pub fn discover(class_drm: &Path, class_backlight: &Path, connector: &str) -> Self {
        let brightness = connector_backlight(class_drm, connector)
            .or_else(|| {
                is_internal_connector(connector)
                    .then(|| largest_backlight(class_backlight))
                    .flatten()
            })
            .map(|dir| dir.join("brightness"))
            .filter(|path| path.exists());

        Self {
            brightness,
            saved: None,
        }
    }

    /// Whether an output backlight was found.
    pub fn is_available(&self) -> bool {
        self.brightness.is_some()
    }

    /// Snapshots the current brightness when entering HDR. Repeated calls keep the first
    /// snapshot, so an already-saved value is never overwritten mid-transition.
    pub fn enter_hdr(&mut self) {
        if self.saved.is_some() {
            return;
        }

        let Some(path) = &self.brightness else {
            return;
        };

        match read_brightness(path) {
            Ok(value) => self.saved = Some(value),
            Err(err) => warn!("error reading backlight brightness for HDR: {err}"),
        }
    }

    /// Restores the brightness saved on entering HDR, if any.
    pub fn exit_hdr(&mut self) {
        let Some(value) = self.saved.take() else {
            return;
        };

        let Some(path) = &self.brightness else {
            return;
        };

        // Some panels switch transfer functions without changing the backlight.
        // A redundant sysfs write can require privileges and retrigger hardware.
        if read_brightness(path).is_ok_and(|current| current == value) {
            return;
        }

        if let Err(err) = fs::write(path, value.to_string()) {
            warn!("error restoring backlight brightness after HDR: {err}");
        }
    }
}

fn connector_backlight(class_drm: &Path, connector: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(class_drm).ok()?;

    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let matches = name == connector || name.ends_with(&format!("-{connector}"));
        if !matches {
            continue;
        }

        let link = entry.path().join("backlight");
        if link.exists() {
            return Some(link);
        }
    }

    None
}

fn is_internal_connector(connector: &str) -> bool {
    ["eDP", "LVDS", "DSI"]
        .iter()
        .any(|prefix| connector.starts_with(prefix))
}

fn largest_backlight(class_backlight: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(class_backlight).ok()?;
    let mut best: Option<(u32, PathBuf)> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let max = fs::read_to_string(path.join("max_brightness"))
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .unwrap_or(0);

        match &best {
            Some((best_max, _)) if *best_max >= max => (),
            _ => best = Some((max, path)),
        }
    }

    best.map(|(_, path)| path)
}

fn read_brightness(path: &Path) -> std::io::Result<u32> {
    let value = fs::read_to_string(path)?;
    value.trim().parse().map_err(|err| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid brightness value {value:?}: {err}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("niri-backlight-test-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, value: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value).unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap().trim().to_string()
    }

    #[test]
    fn saves_brightness_on_enter_and_restores_on_exit() {
        let tmp = TempDir::new();
        let drm = tmp.path().join("class/drm");
        let backlight = tmp.path().join("class/backlight");
        let brightness = drm.join("card1-eDP-1/backlight/brightness");
        write(&brightness, "1234\n");

        let mut controller = BacklightController::discover(&drm, &backlight, "eDP-1");
        assert!(controller.is_available());

        controller.enter_hdr();
        assert_eq!(read(&brightness), "1234");

        // HDR changes the panel backlight; leaving restores the SDR value.
        fs::write(&brightness, "2500").unwrap();
        controller.exit_hdr();
        assert_eq!(read(&brightness), "1234");
    }

    #[test]
    fn unchanged_brightness_is_not_rewritten() {
        let tmp = TempDir::new();
        let drm = tmp.path().join("class/drm");
        let backlight = tmp.path().join("class/backlight");
        let brightness = backlight.join("panel/brightness");
        write(&brightness, "455\n");
        write(&backlight.join("panel/max_brightness"), "4095\n");
        let mut controller = BacklightController::discover(&drm, &backlight, "DSI-1");

        controller.enter_hdr();
        controller.exit_hdr();
        assert_eq!(fs::read_to_string(&brightness).unwrap(), "455\n");

        // The snapshot was consumed even though no write was necessary.
        write(&brightness, "470\n");
        controller.enter_hdr();
        write(&brightness, "800");
        controller.exit_hdr();
        assert_eq!(read(&brightness), "470");
    }

    #[test]
    fn entering_twice_keeps_the_first_snapshot() {
        let tmp = TempDir::new();
        let drm = tmp.path().join("class/drm");
        let backlight = tmp.path().join("class/backlight");
        let brightness = drm.join("card1-DP-2/backlight/brightness");
        write(&brightness, "500");

        let mut controller = BacklightController::discover(&drm, &backlight, "DP-2");
        controller.enter_hdr();
        fs::write(&brightness, "900").unwrap();
        controller.enter_hdr();

        controller.exit_hdr();
        assert_eq!(read(&brightness), "500");
    }

    #[test]
    fn exit_without_enter_is_a_noop() {
        let tmp = TempDir::new();
        let drm = tmp.path().join("class/drm");
        let backlight = tmp.path().join("class/backlight");
        let brightness = drm.join("card1-eDP-1/backlight/brightness");
        write(&brightness, "777");

        let mut controller = BacklightController::discover(&drm, &backlight, "eDP-1");
        controller.exit_hdr();
        assert_eq!(read(&brightness), "777");
    }

    #[test]
    fn no_backlight_device_is_a_noop() {
        let tmp = TempDir::new();
        let drm = tmp.path().join("class/drm");
        let backlight = tmp.path().join("class/backlight");
        fs::create_dir_all(&drm).unwrap();
        fs::create_dir_all(&backlight).unwrap();

        let mut controller = BacklightController::discover(&drm, &backlight, "DP-2");
        assert!(!controller.is_available());
        controller.enter_hdr();
        controller.exit_hdr();
    }

    #[test]
    fn internal_connector_falls_back_to_the_largest_backlight() {
        let tmp = TempDir::new();
        let drm = tmp.path().join("class/drm");
        let backlight = tmp.path().join("class/backlight");
        fs::create_dir_all(&drm).unwrap();

        write(&backlight.join("panel0/max_brightness"), "100");
        write(&backlight.join("panel0/brightness"), "10");
        write(&backlight.join("panel1/max_brightness"), "200");
        write(&backlight.join("panel1/brightness"), "20");

        let mut controller = BacklightController::discover(&drm, &backlight, "eDP-1");
        assert!(controller.is_available());

        controller.enter_hdr();
        controller.exit_hdr();
        assert_eq!(read(&backlight.join("panel1/brightness")), "20");
    }

    #[test]
    fn external_connector_does_not_use_the_internal_panel() {
        let tmp = TempDir::new();
        let drm = tmp.path().join("class/drm");
        let backlight = tmp.path().join("class/backlight");
        fs::create_dir_all(&drm).unwrap();
        write(&backlight.join("panel0/max_brightness"), "100");
        write(&backlight.join("panel0/brightness"), "10");

        let controller = BacklightController::discover(&drm, &backlight, "DP-2");
        assert!(!controller.is_available());
    }

    #[test]
    fn disappearing_brightness_file_does_not_panic() {
        let tmp = TempDir::new();
        let drm = tmp.path().join("class/drm");
        let backlight = tmp.path().join("class/backlight");
        let brightness = drm.join("card1-eDP-1/backlight/brightness");
        write(&brightness, "300");

        let mut controller = BacklightController::discover(&drm, &backlight, "eDP-1");
        controller.enter_hdr();
        fs::remove_file(&brightness).unwrap();

        // Must only warn, not panic.
        controller.exit_hdr();
    }
}
