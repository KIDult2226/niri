use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub struct SpringParams {
    pub damping: f64,
    pub mass: f64,
    pub stiffness: f64,
    pub epsilon: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub from: f64,
    pub to: f64,
    pub initial_velocity: f64,
    pub params: SpringParams,
}

impl SpringParams {
    pub fn new(damping_ratio: f64, stiffness: f64, epsilon: f64) -> Self {
        let damping_ratio = damping_ratio.max(0.);
        let stiffness = stiffness.max(0.);
        let epsilon = epsilon.max(0.);

        let mass = 1.;
        let critical_damping = 2. * (mass * stiffness).sqrt();
        let damping = damping_ratio * critical_damping;

        Self {
            damping,
            mass,
            stiffness,
            epsilon,
        }
    }
}

impl Spring {
    pub fn value_at(&self, t: Duration) -> f64 {
        self.oscillate(t.as_secs_f64())
    }

    /// Returns the spring velocity (first derivative of `value_at`) at a given time, in
    /// value units per second.
    pub fn velocity_at(&self, t: Duration) -> f64 {
        self.velocity(t.as_secs_f64())
    }

    // Based on libadwaita (LGPL-2.1-or-later):
    // https://gitlab.gnome.org/GNOME/libadwaita/-/blob/1.4.4/src/adw-spring-animation.c,
    // which itself is based on (MIT):
    // https://github.com/robb/RBBAnimation/blob/master/RBBAnimation/RBBSpringAnimation.m
    /// Computes and returns the duration until the spring is at rest.
    pub fn duration(&self) -> Duration {
        const DELTA: f64 = 0.001;

        let beta = self.params.damping / (2. * self.params.mass);

        if beta.abs() <= f64::EPSILON || beta < 0. {
            return Duration::MAX;
        }

        if (self.to - self.from).abs() <= f64::EPSILON {
            return Duration::ZERO;
        }

        let omega0 = (self.params.stiffness / self.params.mass).sqrt();

        // As first ansatz for the overdamped solution,
        // and general estimation for the oscillating ones
        // we take the value of the envelope when it's < epsilon.
        let mut x0 = -self.params.epsilon.ln() / beta;

        // f64::EPSILON is too small for this specific comparison, so we use
        // f32::EPSILON even though it's doubles.
        if (beta - omega0).abs() <= f64::from(f32::EPSILON) || beta < omega0 {
            return Duration::from_secs_f64(x0);
        }

        // Since the overdamped solution decays way slower than the envelope
        // we need to use the value of the oscillation itself.
        // Newton's root finding method is a good candidate in this particular case:
        // https://en.wikipedia.org/wiki/Newton%27s_method
        let mut y0 = self.oscillate(x0);
        let m = (self.oscillate(x0 + DELTA) - y0) / DELTA;

        let mut x1 = (self.to - y0 + m * x0) / m;
        let mut y1 = self.oscillate(x1);

        let mut i = 0;
        while (self.to - y1).abs() > self.params.epsilon {
            if i > 1000 {
                return Duration::ZERO;
            }

            x0 = x1;
            y0 = y1;

            let m = (self.oscillate(x0 + DELTA) - y0) / DELTA;

            x1 = (self.to - y0 + m * x0) / m;
            y1 = self.oscillate(x1);

            // Overdamped springs have some numerical stability issues...
            if !y1.is_finite() {
                return Duration::from_secs_f64(x0);
            }

            i += 1;
        }

        Duration::from_secs_f64(x1)
    }

    /// Computes and returns the duration until the spring reaches its target position.
    pub fn clamped_duration(&self) -> Option<Duration> {
        let beta = self.params.damping / (2. * self.params.mass);

        if beta.abs() <= f64::EPSILON || beta < 0. {
            return Some(Duration::MAX);
        }

        if (self.to - self.from).abs() <= f64::EPSILON {
            return Some(Duration::ZERO);
        }

        // The first frame is not that important and we avoid finding the trivial 0 for in-place
        // animations.
        let mut i = 1u16;
        let mut y = self.oscillate(f64::from(i) / 1000.);

        while (self.to - self.from > f64::EPSILON && self.to - y > self.params.epsilon)
            || (self.from - self.to > f64::EPSILON && y - self.to > self.params.epsilon)
        {
            if i > 3000 {
                return None;
            }

            i += 1;
            y = self.oscillate(f64::from(i) / 1000.);
        }

        Some(Duration::from_millis(u64::from(i)))
    }

    /// Returns the spring velocity at a given time in seconds.
    fn velocity(&self, t: f64) -> f64 {
        let b = self.params.damping;
        let m = self.params.mass;
        let k = self.params.stiffness;
        let v0 = self.initial_velocity;

        let beta = b / (2. * m);
        let omega0 = (k / m).sqrt();

        let x0 = self.from - self.to;
        let envelope = (-beta * t).exp();

        // Derivative of the corresponding oscillate() branch.
        // f64::EPSILON is too small here, same as in oscillate().
        if (beta - omega0).abs() <= f64::from(f32::EPSILON) {
            // Critically damped:
            // x(t) = e^(-beta t) * (x0 + (beta x0 + v0) * t)
            let b_term = beta * x0 + v0;
            envelope * (b_term - beta * (x0 + b_term * t))
        } else if beta < omega0 {
            // Underdamped:
            // x(t) = e^(-beta t) * (x0 cos(w1 t) + C sin(w1 t)), C = (beta x0 + v0) / w1
            let omega1 = ((omega0 * omega0) - (beta * beta)).sqrt();
            let c = (beta * x0 + v0) / omega1;
            envelope
                * ((-beta * x0 + c * omega1) * (omega1 * t).cos()
                    + (-beta * c - x0 * omega1) * (omega1 * t).sin())
        } else {
            // Overdamped:
            // x(t) = e^(-beta t) * (x0 cosh(w2 t) + C sinh(w2 t)), C = (beta x0 + v0) / w2
            let omega2 = ((beta * beta) - (omega0 * omega0)).sqrt();
            let c = (beta * x0 + v0) / omega2;
            envelope
                * ((-beta * x0 + c * omega2) * (omega2 * t).cosh()
                    + (-beta * c + x0 * omega2) * (omega2 * t).sinh())
        }
    }

    /// Returns the spring position at a given time in seconds.
    fn oscillate(&self, t: f64) -> f64 {
        let b = self.params.damping;
        let m = self.params.mass;
        let k = self.params.stiffness;
        let v0 = self.initial_velocity;

        let beta = b / (2. * m);
        let omega0 = (k / m).sqrt();

        let x0 = self.from - self.to;

        let envelope = (-beta * t).exp();

        // Solutions of the form C1*e^(lambda1*x) + C2*e^(lambda2*x)
        // for the differential equation m*ẍ+b*ẋ+kx = 0

        // f64::EPSILON is too small for this specific comparison, so we use
        // f32::EPSILON even though it's doubles.
        if (beta - omega0).abs() <= f64::from(f32::EPSILON) {
            // Critically damped.
            self.to + envelope * (x0 + (beta * x0 + v0) * t)
        } else if beta < omega0 {
            // Underdamped.
            let omega1 = ((omega0 * omega0) - (beta * beta)).sqrt();

            self.to
                + envelope
                    * (x0 * (omega1 * t).cos() + ((beta * x0 + v0) / omega1) * (omega1 * t).sin())
        } else {
            // Overdamped.
            let omega2 = ((beta * beta) - (omega0 * omega0)).sqrt();

            self.to
                + envelope
                    * (x0 * (omega2 * t).cosh() + ((beta * x0 + v0) / omega2) * (omega2 * t).sinh())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overdamped_spring_equal_from_to_nan() {
        let spring = Spring {
            from: 0.,
            to: 0.,
            initial_velocity: 0.,
            params: SpringParams::new(1.15, 850., 0.0001),
        };
        let _ = spring.duration();
        let _ = spring.clamped_duration();
        let _ = spring.value_at(Duration::ZERO);
    }

    #[test]
    fn overdamped_spring_duration_panic() {
        let spring = Spring {
            from: 0.,
            to: 1.,
            initial_velocity: 0.,
            params: SpringParams::new(6., 1200., 0.0001),
        };
        let _ = spring.duration();
        let _ = spring.clamped_duration();
        let _ = spring.value_at(Duration::ZERO);
    }

    #[test]
    fn velocity_at_matches_finite_difference() {
        let springs = [
            Spring {
                from: 0.,
                to: 1.,
                initial_velocity: 3.5,
                params: SpringParams::new(0.65, 600., 0.0001),
            },
            Spring {
                from: 1.,
                to: 0.,
                initial_velocity: -2.,
                params: SpringParams::new(1., 400., 0.0001),
            },
            Spring {
                from: 0.25,
                to: -0.5,
                initial_velocity: 1.25,
                params: SpringParams::new(1.6, 300., 0.0001),
            },
        ];

        for spring in springs {
            for ms in [0u64, 4, 16, 64, 160, 400] {
                let t = Duration::from_millis(ms);
                let eps = Duration::from_micros(1);
                let dt = eps.as_secs_f64();
                let tv = t + eps;
                let finite = if t.is_zero() {
                    (spring.value_at(tv) - spring.value_at(t)) / dt
                } else {
                    (spring.value_at(tv) - spring.value_at(t - eps)) / (2. * dt)
                };
                let analytic = spring.velocity_at(t);
                assert!(
                    (analytic - finite).abs() < 1e-3,
                    "damping={} t={ms}ms analytic={analytic} finite={finite}",
                    spring.params.damping
                );
            }
            // At t = 0 the velocity is exactly the initial velocity.
            assert!((spring.velocity_at(Duration::ZERO) - spring.initial_velocity).abs() < 1e-9);
        }
    }
}
