use std::collections::VecDeque;
use std::time::Duration;

/// Time window used for velocity estimation.
const HISTORY_LIMIT: Duration = Duration::from_millis(100);
/// A pause longer than this clears the velocity history: after holding still, an
/// old flick must not leak into the next motion or release.
const STALL_TIMEOUT: Duration = Duration::from_millis(40);
const DECELERATION_TOUCHPAD: f64 = 0.997;

#[derive(Debug)]
pub struct SwipeTracker {
    history: VecDeque<Event>,
    pos: f64,
}

#[derive(Debug, Clone, Copy)]
struct Event {
    delta: f64,
    timestamp: Duration,
}

impl SwipeTracker {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            history: VecDeque::new(),
            pos: 0.,
        }
    }

    /// Pushes a new reading into the tracker.
    pub fn push(&mut self, delta: f64, timestamp: Duration) {
        // For the events that we care about, timestamps should always increase
        // monotonically.
        if let Some(last) = self.history.back() {
            if timestamp < last.timestamp {
                trace!(
                    "ignoring event with timestamp {timestamp:?} earlier than last {:?}",
                    last.timestamp
                );
                return;
            }

            // A pause longer than ~40 ms breaks the velocity sample chain. Keep the
            // accumulated position, but drop the old samples so a release after a
            // hold has zero velocity instead of inheriting the pre-pause flick.
            if timestamp.saturating_sub(last.timestamp) > STALL_TIMEOUT {
                self.history.clear();
            }
        }

        self.history.push_back(Event { delta, timestamp });
        self.pos += delta;

        self.trim_history();
    }

    /// Returns the current gesture position.
    pub fn pos(&self) -> f64 {
        self.pos
    }

    /// Computes the current gesture velocity, treating a pause longer than 40 ms
    /// since the last sample as stopped.
    pub fn velocity_at(&self, now: Duration) -> f64 {
        if let Some(last) = self.history.back() {
            if now.saturating_sub(last.timestamp) > STALL_TIMEOUT {
                return 0.;
            }
        }
        self.velocity()
    }

    /// Computes the current gesture velocity.
    ///
    /// Uses a quadratic least-squares fit (LSQ2) over the recent ~100 ms of
    /// cumulative position samples, taking the derivative at the latest sample.
    /// Falls back to the linear/impulse slope when there are too few samples or
    /// the fit is singular. This runs allocation-free because it is called on
    /// gesture update/end paths.
    pub fn velocity(&self) -> f64 {
        if self.history.len() < 2 {
            return 0.;
        }

        // First pass: count coalesced position samples and their mean timestamp.
        let mut count = 0usize;
        let mut sum_t = 0.;
        for_each_sample(&self.history, |t, _x| {
            count += 1;
            sum_t += t;
        });

        if count < 2 {
            return 0.;
        }
        let mean = sum_t / count as f64;
        let t_last = self.history.back().unwrap().timestamp.as_secs_f64() * 1000.;

        // Second pass: centered moments for the linear/quadratic least-squares fit.
        let mut s0 = 0.;
        let mut s1 = 0.;
        let mut s2 = 0.;
        let mut s3 = 0.;
        let mut s4 = 0.;
        let mut t0 = 0.;
        let mut t1 = 0.;
        let mut t2 = 0.;

        for_each_sample(&self.history, |t, x| {
            let u = t - mean;
            let u2 = u * u;
            s0 += 1.;
            s1 += u;
            s2 += u2;
            s3 += u2 * u;
            s4 += u2 * u2;
            t0 += x;
            t1 += u * x;
            t2 += u2 * x;
        });

        if count == 2 {
            let denom = s0 * s2 - s1 * s1;
            if denom <= 0. || !denom.is_finite() {
                return 0.;
            }
            let slope_per_ms = (s0 * t1 - s1 * t0) / denom;
            let velocity = slope_per_ms * 1000.;
            return if velocity.is_finite() { velocity } else { 0. };
        }

        // Solve the 3x3 normal equations [c, b, a] for x = a*u^2 + b*u + c.
        let mut m = [[s0, s1, s2, t0], [s1, s2, s3, t1], [s2, s3, s4, t2]];
        let mut singular = false;
        for col in 0..3 {
            let mut pivot_row = col;
            let mut pivot_abs = m[col][col].abs();
            for row in (col + 1)..3 {
                let abs = m[row][col].abs();
                if abs > pivot_abs {
                    pivot_abs = abs;
                    pivot_row = row;
                }
            }
            if !pivot_abs.is_finite() || pivot_abs < 1e-12 {
                singular = true;
                break;
            }
            if pivot_row != col {
                m.swap(col, pivot_row);
            }

            let pivot = m[col][col];
            for row in (col + 1)..3 {
                let factor = m[row][col] / pivot;
                for c in col..4 {
                    m[row][c] -= factor * m[col][c];
                }
            }
        }

        if !singular {
            let a = m[2][3] / m[2][2];
            let b = (m[1][3] - m[1][2] * a) / m[1][1];
            let velocity = (b + 2. * a * (t_last - mean)) * 1000.;
            if velocity.is_finite() {
                return velocity;
            }
        }

        // Singular quadratic system: fall back to the linear slope over the window.
        let denom = s0 * s2 - s1 * s1;
        if denom <= 0. || !denom.is_finite() {
            return 0.;
        }
        let slope_per_ms = (s0 * t1 - s1 * t0) / denom;
        let velocity = slope_per_ms * 1000.;
        if velocity.is_finite() {
            velocity
        } else {
            0.
        }
    }

    /// Computes the gesture end position after decelerating to a halt.
    pub fn projected_end_pos(&self) -> f64 {
        let vel = self.velocity();
        self.pos - vel / (1000. * DECELERATION_TOUCHPAD.ln())
    }

    fn trim_history(&mut self) {
        let Some(&Event { timestamp, .. }) = self.history.back() else {
            return;
        };

        while let Some(first) = self.history.front() {
            if timestamp <= first.timestamp + HISTORY_LIMIT {
                break;
            }

            let _ = self.history.pop_front();
        }
    }
}

/// Iterates cumulative position samples in the history with timestamps in
/// milliseconds, coalescing events that share a timestamp so a burst at the
/// same instant does not create a zero-duration jump in the fit.
fn for_each_sample(history: &VecDeque<Event>, mut f: impl FnMut(f64, f64)) {
    let mut pos = 0.;
    let mut current: Option<(f64, f64)> = None;

    for event in history {
        pos += event.delta;
        let t_ms = event.timestamp.as_secs_f64() * 1000.;
        match &mut current {
            Some((cur_t, cur_pos)) if (t_ms - *cur_t).abs() <= f64::EPSILON => {
                *cur_pos = pos;
            }
            Some(_) => {
                let (cur_t, cur_pos) = current.take().unwrap();
                f(cur_t, cur_pos);
                current = Some((t_ms, pos));
            }
            None => current = Some((t_ms, pos)),
        }
    }

    if let Some((cur_t, cur_pos)) = current {
        f(cur_t, cur_pos);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(t: u64) -> Duration {
        Duration::from_millis(t)
    }

    #[test]
    fn constant_velocity_lsq2() {
        let mut tracker = SwipeTracker::new();
        // 100 px/s = 0.1 px/ms; 10 px per 100 ms or 1.6 per 16 ms.
        let mut pos = 0.;
        for i in 0..6u64 {
            let next = pos + 1.6;
            tracker.push(next - pos, ms(i * 16));
            pos = next;
        }
        let vel = tracker.velocity();
        assert!((vel - 100.).abs() < 1e-6, "vel={vel}");
    }

    #[test]
    fn quadratic_motion_uses_latest_derivative() {
        let mut tracker = SwipeTracker::new();
        // x(t) = 1000 * t^2 px (t in seconds), at t=0.064 v=2000*0.064=128 px/s
        let f = |t_ms: f64| 1000. * (t_ms / 1000.).powi(2);
        let mut prev = f(0.);
        for i in 1..=4u64 {
            let t = (i * 16) as f64;
            let x = f(t);
            tracker.push(x - prev, ms(i * 16));
            prev = x;
        }
        let vel = tracker.velocity();
        let expected = 2000. * 0.064;
        assert!(
            (vel - expected).abs() < 1e-3,
            "vel={vel} expected={expected}"
        );
    }

    #[test]
    fn pause_longer_than_40ms_clears_velocity() {
        let mut tracker = SwipeTracker::new();
        tracker.push(10., ms(0));
        tracker.push(10., ms(16));
        tracker.push(10., ms(32));
        assert!(tracker.velocity() > 0.);

        // Release after holding still for 50 ms: idle time is recorded as a zero
        // delta at a later timestamp. Velocity must be zero, not the old flick.
        tracker.push(0., ms(82));
        assert_eq!(tracker.velocity(), 0.);
        assert_eq!(tracker.projected_end_pos(), tracker.pos());
    }

    #[test]
    fn old_samples_trim_to_100ms_window() {
        let mut tracker = SwipeTracker::new();
        // Move very fast, then keep moving slowly after >100 ms.
        for i in 0..6u64 {
            tracker.push(100., ms(i * 16));
        }
        // 160 ms later, slow steady movement.
        let mut t = 160;
        for _ in 0..8 {
            tracker.push(0.5, ms(t));
            t += 16;
        }
        let vel = tracker.velocity();
        // 0.5 px / 16 ms = 31.25 px/s.
        assert!((vel - 31.25).abs() < 1e-3, "vel={vel}");
        assert!(
            tracker.history.back().unwrap().timestamp - tracker.history.front().unwrap().timestamp
                <= HISTORY_LIMIT + Duration::from_millis(16)
        );
    }

    #[test]
    fn velocity_at_zeroes_after_40ms_pause() {
        let mut tracker = SwipeTracker::new();
        tracker.push(10., ms(0));
        tracker.push(10., ms(16));
        tracker.push(10., ms(32));
        assert!(tracker.velocity_at(ms(48)) > 0.);
        assert_eq!(tracker.velocity_at(ms(73)), 0.);
    }

    #[test]
    fn non_monotonic_timestamp_is_ignored() {
        let mut tracker = SwipeTracker::new();
        tracker.push(1., ms(10));
        tracker.push(100., ms(5));
        assert_eq!(tracker.pos(), 1.);
        assert_eq!(tracker.velocity(), 0.);
    }
}
