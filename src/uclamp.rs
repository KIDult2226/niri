// SPDX-License-Identifier: GPL-3.0-or-later
//! Frame-budget utilization-clamp hints and short LPM bias notifications.
//!
//! While niri is rendering an interactive frame (queued redraw or ongoing
//! animation), the compositor thread raises its own util_clamp.min so EAS and
//! schedutil keep the UI off the lowest small-core OPPs. When a rendered frame
//! is near or over its refresh budget, or a DRM vblank sequence is missed, the
//! floor steps up to the risk level and holds there for a few subsequent
//! rendered frames so the next frame does not start before the hint is applied.
//! When frames stop, the active floor is held for a short trailing window to
//! absorb 120 Hz frame gaps, then reset to 0.
//!
//! The same active window sends a datagram to the optional y900-lpm-bias root
//! helper, which holds a 10 us /dev/cpu_dma_latency constraint for a short
//! trailing window (blocking cpu-sleep-0 deep exit while frames are flowing,
//! releasing as soon as the screen becomes static).

use std::mem::size_of;
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::time::{Duration, Instant};

use tracing::debug;

const SCHED_FLAG_KEEP_POLICY: u64 = 0x08;
const SCHED_FLAG_KEEP_PARAMS: u64 = 0x10;
const SCHED_FLAG_UTIL_CLAMP_MIN: u64 = 0x20;
const SCHED_FLAG_UTIL_CLAMP_MAX: u64 = 0x40;
const SCHED_CAPACITY_SCALE: u32 = 1024;

const DEFAULT_ACTIVE_MIN: u32 = 300;
const DEFAULT_RISK_MIN: u32 = 400;
const LPM_SOCKET_PATH: &str = "/run/y900-lpm-bias/sock";
const LPM_SEND_INTERVAL: Duration = Duration::from_millis(4);
const INTERACTION_SEND_INTERVAL: Duration = Duration::from_millis(40);
/// Keep the active clamp across short gaps between 120 Hz scroll frames.
const ACTIVE_HOLD: Duration = Duration::from_millis(32);
/// Keep the risk floor for this many rendered frames after an over-budget
/// frame or a missed vblank.
const RISK_HOLD_FRAMES: u8 = 4;

#[repr(C)]
struct SchedAttr {
    size: u32,
    sched_policy: u32,
    sched_flags: u64,
    sched_nice: i32,
    sched_priority: u32,
    sched_runtime: u64,
    sched_deadline: u64,
    sched_period: u64,
    sched_util_min: u32,
    sched_util_max: u32,
}

fn env_u32(name: &str, default: u32) -> u32 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|v| *v <= SCHED_CAPACITY_SCALE)
        .unwrap_or(default)
}

/// Set the calling thread's util_clamp.min without changing policy or params.
pub fn set_uclamp_min(value: u32) -> bool {
    let attr = SchedAttr {
        size: size_of::<SchedAttr>() as u32,
        sched_policy: 0,
        sched_flags: SCHED_FLAG_KEEP_POLICY
            | SCHED_FLAG_KEEP_PARAMS
            | SCHED_FLAG_UTIL_CLAMP_MIN
            | SCHED_FLAG_UTIL_CLAMP_MAX,
        sched_nice: 0,
        sched_priority: 0,
        sched_runtime: 0,
        sched_deadline: 0,
        sched_period: 0,
        sched_util_min: value.min(SCHED_CAPACITY_SCALE),
        sched_util_max: SCHED_CAPACITY_SCALE,
    };
    // SAFETY: attr points to a valid sched_attr layout matching the kernel ABI.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_sched_setattr,
            0 as libc::pid_t,
            &attr as *const SchedAttr,
            0u32,
        )
    };
    if ret == 0 {
        true
    } else {
        debug!(
            "sched_setattr util_clamp.min={} failed: {}",
            value,
            std::io::Error::last_os_error()
        );
        false
    }
}

pub fn clamp_target(active: bool, over_budget: bool, active_min: u32, risk_min: u32) -> u32 {
    if !active {
        0
    } else if over_budget {
        active_min.max(risk_min).min(SCHED_CAPACITY_SCALE)
    } else {
        active_min.min(SCHED_CAPACITY_SCALE)
    }
}

pub struct FrameHint {
    current_min: u32,
    active_min: u32,
    risk_min: u32,
    risk_frames_left: u8,
    last_active: Option<Instant>,
    last_lpm_send: Option<Instant>,
    last_interaction_send: Option<Instant>,
    lpm_enabled: bool,
    lpm_socket: Option<UnixDatagram>,
}

impl FrameHint {
    pub fn new() -> Self {
        let active_min = env_u32("NIRI_FRAME_UCLAMP_ACTIVE", DEFAULT_ACTIVE_MIN);
        let risk_min = env_u32("NIRI_FRAME_UCLAMP_RISK", DEFAULT_RISK_MIN).max(active_min);
        let lpm_enabled = std::env::var_os("NIRI_LPM_BIAS").is_none_or(|v| v != "0");
        Self {
            current_min: 0,
            active_min,
            risk_min,
            risk_frames_left: 0,
            last_active: None,
            last_lpm_send: None,
            last_interaction_send: None,
            lpm_enabled,
            lpm_socket: UnixDatagram::unbound().ok(),
        }
    }

    fn is_active_held(&self, active: bool, now: Instant) -> bool {
        active
            || self.last_active.is_some_and(|last| {
                now.checked_duration_since(last)
                    .is_some_and(|elapsed| elapsed < ACTIVE_HOLD)
            })
    }

    fn level_target(&self, held: bool) -> u32 {
        if !held {
            return 0;
        }
        clamp_target(true, self.risk_frames_left > 0, self.active_min, self.risk_min)
    }

    /// Apply the clamp level for a frame that is about to be rendered.
    fn prepare_at(&mut self, active: bool, now: Instant) -> u32 {
        if active {
            self.last_active = Some(now);
        }
        let held = self.is_active_held(active, now);
        if !held {
            self.risk_frames_left = 0;
        }
        self.level_target(held)
    }

    /// Update the clamp level after rendering, optionally arming/decaying the
    /// risk hold based on the actual rendered frame.
    fn finish_at(
        &mut self,
        active: bool,
        over_budget: bool,
        rendered: bool,
        now: Instant,
    ) -> u32 {
        if rendered {
            self.last_active = Some(now);
            if over_budget {
                self.risk_frames_left = RISK_HOLD_FRAMES;
            } else if self.risk_frames_left > 0 {
                self.risk_frames_left -= 1;
            }
        }
        let held = self.is_active_held(active, now);
        if !held {
            self.risk_frames_left = 0;
        }
        self.level_target(held)
    }

    /// Expire the trailing hold once no active frame has arrived for
    /// ACTIVE_HOLD.
    fn expire_at(&mut self, now: Instant) -> u32 {
        let held = self.last_active.is_some_and(|last| {
            now.checked_duration_since(last)
                .is_some_and(|elapsed| elapsed < ACTIVE_HOLD)
        });
        if held {
            self.level_target(true)
        } else {
            self.last_active = None;
            self.risk_frames_left = 0;
            0
        }
    }

    /// A DRM vblank sequence jumped by more than one: the GPU missed frame
    /// deadline(s). Raise the risk floor now if active, and keep it armed for
    /// the next few rendered frames.
    fn note_vblank_at(&mut self, sequence_delta: u32, now: Instant) -> Option<u32> {
        if sequence_delta <= 1 {
            return None;
        }
        self.risk_frames_left = self.risk_frames_left.max(RISK_HOLD_FRAMES);
        if self.current_min != 0 && self.is_active_held(false, now) {
            Some(self.risk_min.min(SCHED_CAPACITY_SCALE))
        } else {
            None
        }
    }

    pub fn prepare(&mut self, active: bool) {
        let now = Instant::now();
        let target = self.prepare_at(active, now);
        self.apply_target(target);
        if active {
            self.notify_lpm_bias();
        }
    }

    pub fn finish(&mut self, active: bool, over_budget: bool, rendered: bool) {
        let now = Instant::now();
        let target = self.finish_at(active, over_budget, rendered, now);
        self.apply_target(target);
        if active {
            self.notify_lpm_bias();
        }
    }

    pub fn expire(&mut self) {
        let now = Instant::now();
        let target = self.expire_at(now);
        self.apply_target(target);
    }

    pub fn note_vblank(&mut self, sequence_delta: u32) {
        let now = Instant::now();
        if let Some(target) = self.note_vblank_at(sequence_delta, now) {
            self.apply_target(target);
        }
    }

    /// How long until the trailing active hold expires, if a release timer is
    /// needed.
    pub fn release_in(&self) -> Option<Duration> {
        if self.current_min == 0 {
            return None;
        }
        let last = self.last_active?;
        let elapsed = Instant::now()
            .checked_duration_since(last)
            .unwrap_or(Duration::ZERO);
        Some(ACTIVE_HOLD.checked_sub(elapsed).unwrap_or(Duration::ZERO))
    }

    fn apply_target(&mut self, target: u32) {
        if target == self.current_min {
            return;
        }
        if set_uclamp_min(target) {
            debug!(target, "frame uclamp.min updated");
            self.current_min = target;
        }
    }

    fn notify_lpm_bias(&mut self) {
        if !self.lpm_enabled {
            return;
        }
        let now = Instant::now();
        if let Some(last) = self.last_lpm_send {
            if now.duration_since(last) < LPM_SEND_INTERVAL {
                return;
            }
        }
        self.last_lpm_send = Some(now);
        if let Some(sock) = &self.lpm_socket {
            let _ = sock.send_to(b"1", LPM_SOCKET_PATH);
        }
    }

    fn notify_interaction_to(&mut self, sock_path: &Path, now: Instant) {
        if !self.lpm_enabled {
            return;
        }
        if let Some(last) = self.last_interaction_send {
            if now
                .checked_duration_since(last)
                .is_some_and(|elapsed| elapsed < INTERACTION_SEND_INTERVAL)
            {
                return;
            }
        }
        self.last_interaction_send = Some(now);
        if let Some(sock) = &self.lpm_socket {
            let _ = sock.send_to(b"I", sock_path);
        }
    }

    pub fn notify_interaction(&mut self) {
        self.notify_interaction_to(Path::new(LPM_SOCKET_PATH), Instant::now());
    }
}

impl Default for FrameHint {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_hint() -> FrameHint {
        FrameHint {
            current_min: 0,
            active_min: DEFAULT_ACTIVE_MIN,
            risk_min: DEFAULT_RISK_MIN,
            risk_frames_left: 0,
            last_active: None,
            last_lpm_send: None,
            last_interaction_send: None,
            lpm_enabled: false,
            lpm_socket: None,
        }
    }

    #[test]
    fn clamp_levels() {
        assert_eq!(clamp_target(false, false, 300, 400), 0);
        assert_eq!(clamp_target(false, true, 300, 400), 0);
        assert_eq!(clamp_target(true, false, 300, 400), 300);
        assert_eq!(clamp_target(true, true, 300, 400), 400);
    }

    #[test]
    fn risk_hold_survives_prepare_and_decays_per_rendered_frame() {
        let t0 = Instant::now();
        let mut h = test_hint();
        assert_eq!(h.prepare_at(true, t0), 300);
        assert_eq!(
            h.finish_at(true, true, true, t0 + Duration::from_millis(1)),
            400
        );
        assert_eq!(h.risk_frames_left, RISK_HOLD_FRAMES);

        for i in 1..=RISK_HOLD_FRAMES {
            let t = t0 + Duration::from_millis(8 * u64::from(i));
            assert_eq!(h.prepare_at(true, t), 400, "frame {i} prepare");
            let expected = if i < RISK_HOLD_FRAMES { 400 } else { 300 };
            assert_eq!(
                h.finish_at(true, false, true, t + Duration::from_millis(1)),
                expected,
                "frame {i} finish"
            );
        }
        let t = t0 + Duration::from_millis(8 * u64::from(RISK_HOLD_FRAMES) + 2);
        assert_eq!(h.prepare_at(true, t), 300);
    }

    #[test]
    fn trailing_hold_spans_120hz_frame_gaps_then_releases() {
        let t0 = Instant::now();
        let mut h = test_hint();
        assert_eq!(h.prepare_at(true, t0), 300);
        assert_eq!(
            h.finish_at(true, false, true, t0 + Duration::from_millis(1)),
            300
        );
        // Last activity is at t0 + 1 ms; gaps below 32 ms stay active.
        for ms in [8u64, 16, 24, 31] {
            assert_eq!(
                h.prepare_at(false, t0 + Duration::from_millis(ms)),
                300,
                "at {ms} ms"
            );
        }
        assert_eq!(
            h.prepare_at(false, t0 + Duration::from_millis(34)),
            0
        );
    }

    #[test]
    fn missed_vblank_arms_risk_hold() {
        let t0 = Instant::now();
        let mut h = test_hint();
        assert_eq!(h.prepare_at(true, t0), 300);
        assert_eq!(
            h.finish_at(true, false, true, t0 + Duration::from_millis(1)),
            300
        );
        // A normal vblank sequence delta is ignored.
        assert_eq!(h.note_vblank_at(1, t0 + Duration::from_millis(2)), None);
        assert_eq!(h.risk_frames_left, 0);
        // Delta > 1 arms the hold for the following rendered frames.
        assert_eq!(h.note_vblank_at(2, t0 + Duration::from_millis(2)), None);
        assert_eq!(h.risk_frames_left, RISK_HOLD_FRAMES);
        assert_eq!(h.prepare_at(true, t0 + Duration::from_millis(8)), 400);

        // If the clamp is already active, raise it immediately.
        h.current_min = 300;
        assert_eq!(
            h.note_vblank_at(2, t0 + Duration::from_millis(9)),
            Some(400)
        );
    }

    #[test]
    fn expire_releases_after_active_hold() {
        let t0 = Instant::now();
        let mut h = test_hint();
        assert_eq!(h.prepare_at(true, t0), 300);
        assert_eq!(
            h.finish_at(true, false, true, t0 + Duration::from_millis(1)),
            300
        );
        assert_eq!(h.expire_at(t0 + Duration::from_millis(10)), 300);
        assert_eq!(h.expire_at(t0 + Duration::from_millis(40)), 0);
        assert_eq!(h.risk_frames_left, 0);
    }

    #[test]
    fn interaction_hint_sends_and_throttles_independently() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("niri-uclamp-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let sock_path = dir.join("sock");
        let _ = std::fs::remove_file(&sock_path);

        let receiver = UnixDatagram::bind(&sock_path).unwrap();
        receiver.set_nonblocking(true).unwrap();

        let mut h = test_hint();
        h.lpm_enabled = true;
        h.lpm_socket = Some(UnixDatagram::unbound().unwrap());

        let t0 = Instant::now();
        h.notify_interaction_to(&sock_path, t0);
        let mut buf = [0u8; 8];
        let n = receiver.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"I");

        // Within 40 ms it must be throttled.
        h.notify_interaction_to(&sock_path, t0 + Duration::from_millis(39));
        assert_eq!(
            receiver.recv(&mut buf).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );

        // At 40 ms it sends again, independent of passive LPM throttling.
        h.last_lpm_send = Some(t0 + Duration::from_millis(39));
        h.notify_interaction_to(&sock_path, t0 + Duration::from_millis(40));
        let n = receiver.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"I");

        // Disabled flag suppresses sends.
        h.lpm_enabled = false;
        h.notify_interaction_to(&sock_path, t0 + Duration::from_millis(100));
        assert_eq!(
            receiver.recv(&mut buf).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );

        drop(receiver);
        let _ = std::fs::remove_file(&sock_path);
        let _ = std::fs::remove_dir(&dir);
    }
}
