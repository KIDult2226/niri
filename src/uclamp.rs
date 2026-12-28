// SPDX-License-Identifier: GPL-3.0-or-later
//! Frame-budget utilization-clamp hints and short LPM bias notifications.
//!
//! While niri is rendering an interactive frame (queued redraw or ongoing
//! animation), the compositor thread raises its own util_clamp.min so EAS and
//! schedutil keep the UI off the lowest small-core OPPs. When the frame is
//! near or over its refresh budget the floor steps up once more. When no
//! redraw or animation remains, the clamp is reset to 0 immediately.
//!
//! The same active window sends a datagram to the optional y900-lpm-bias root
//! helper, which holds a 10 us /dev/cpu_dma_latency constraint for a short
//! trailing window (blocking cpu-sleep-0 deep exit while frames are flowing,
//! releasing as soon as the screen becomes static).

use std::mem::size_of;
use std::os::unix::net::UnixDatagram;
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
    last_lpm_send: Option<Instant>,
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
            last_lpm_send: None,
            lpm_enabled,
            lpm_socket: UnixDatagram::unbound().ok(),
        }
    }

    pub fn update(&mut self, active: bool, over_budget: bool) {
        let target = clamp_target(active, over_budget, self.active_min, self.risk_min);
        if target != self.current_min {
            if set_uclamp_min(target) {
                debug!(target, "frame uclamp.min updated");
                self.current_min = target;
            }
        }
        if active {
            self.notify_lpm_bias();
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
}

impl Default for FrameHint {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_levels() {
        assert_eq!(clamp_target(false, false, 300, 400), 0);
        assert_eq!(clamp_target(false, true, 300, 400), 0);
        assert_eq!(clamp_target(true, false, 300, 400), 300);
        assert_eq!(clamp_target(true, true, 300, 400), 400);
    }
}
