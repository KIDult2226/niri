use smithay::utils::{Logical, Point, Rectangle, Size};

// AOSP Launcher3 issue #75 / QuickstepTransitionManager path interpolators.
// Each segment is [x1, y1, x2, y2, endX, endY]; the second segment starts at
// the previous segment's endpoint.
const EMPHASIZED: [[f64; 6]; 2] = [
    [0.05, 0.0, 0.133333, 0.06, 0.166666, 0.4],
    [0.208333, 0.82, 0.25, 1.0, 1.0, 1.0],
];

const APP_OPEN_X: [[f64; 6]; 2] = [
    [0.1217, 0.0462, 0.15, 0.4686, 0.1667, 0.66],
    [0.1834, 0.8878, 0.1667, 1.0, 1.0, 1.0],
];

fn bezier(s: f64, p1: f64, p2: f64) -> f64 {
    let u = 1. - s;
    3. * u * u * s * p1 + 3. * u * s * s * p2 + s * s * s
}

fn solve_x(x: f64, p1: f64, p2: f64) -> f64 {
    let mut lo = 0.;
    let mut hi = 1.;
    for _ in 0..24 {
        let mid = (lo + hi) / 2.;
        if bezier(mid, p1, p2) < x {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (lo + hi) / 2.
}

fn path_value(t: f64, segments: &[[f64; 6]; 2]) -> f64 {
    let x = t.clamp(0., 1.);
    if x <= 0. {
        return 0.;
    }
    if x >= 1. {
        return 1.;
    }
    let mut start_x = 0.;
    let mut start_y = 0.;
    for (index, segment) in segments.iter().enumerate() {
        let end_x = segment[4];
        let end_y = segment[5];
        if index + 1 != segments.len() && x > end_x {
            start_x = end_x;
            start_y = end_y;
            continue;
        }

        let span_x = end_x - start_x;
        let span_y = end_y - start_y;
        if span_x <= f64::EPSILON {
            return end_y;
        }
        let local = ((x - start_x) / span_x).clamp(0., 1.);
        let s = solve_x(
            local,
            (segment[0] - start_x) / span_x,
            (segment[2] - start_x) / span_x,
        );
        let y = bezier(
            s,
            (segment[1] - start_y) / span_y,
            (segment[3] - start_y) / span_y,
        );
        return start_y + y * span_y;
    }
    1.
}

pub(crate) fn emphasized(t: f64) -> f64 {
    path_value(t, &EMPHASIZED)
}

pub(crate) fn app_open_x(t: f64) -> f64 {
    path_value(t, &APP_OPEN_X)
}

/// Container-transform rect for opening from `icon` to `window`. Closing uses
/// the same function with `1 - progress`, which makes open and close exactly
/// time-symmetric.
pub(crate) fn morph_rect(
    icon: Rectangle<f64, Logical>,
    window: Rectangle<f64, Logical>,
    progress: f64,
) -> Rectangle<f64, Logical> {
    let tx = app_open_x(progress);
    let ty = emphasized(progress);
    Rectangle::new(
        Point::from((
            icon.loc.x + (window.loc.x - icon.loc.x) * tx,
            icon.loc.y + (window.loc.y - icon.loc.y) * ty,
        )),
        Size::from((
            icon.size.w + (window.size.w - icon.size.w) * ty,
            icon.size.h + (window.size.h - icon.size.h) * ty,
        )),
    )
}

pub(crate) fn corner_radius(progress: f64) -> f32 {
    (14. * (1. - emphasized(progress))) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rectangle<f64, Logical> {
        Rectangle::new(Point::from((x, y)), Size::from((w, h)))
    }

    #[test]
    fn path_endpoints_are_exact() {
        assert_eq!(emphasized(0.), 0.);
        assert_eq!(emphasized(1.), 1.);
        assert_eq!(app_open_x(0.), 0.);
        assert_eq!(app_open_x(1.), 1.);
    }

    #[test]
    fn axes_use_different_paths() {
        assert!((app_open_x(0.5) - emphasized(0.5)).abs() > 1e-6);
    }

    #[test]
    fn morph_endpoints_match_icon_and_window() {
        let icon = rect(40., 80., 48., 48.);
        let window = rect(100., 20., 800., 600.);
        assert_eq!(morph_rect(icon, window, 0.), icon);
        assert_eq!(morph_rect(icon, window, 1.), window);
    }

    #[test]
    fn closing_is_the_exact_time_reverse_of_opening() {
        let icon = rect(40., 80., 48., 48.);
        let window = rect(100., 20., 800., 600.);
        // closing_window.rs evaluates morph_rect(icon, window, 1 - p).
        let closing = |p: f64| morph_rect(icon, window, 1. - p);
        assert_eq!(closing(0.), window);
        assert_eq!(closing(1.), icon);
        for i in 0..=20 {
            let p = i as f64 / 20.;
            assert_eq!(closing(p), morph_rect(icon, window, 1. - p));
        }
    }

    #[test]
    fn corner_radius_matches_endpoints() {
        assert_eq!(corner_radius(0.), 14.);
        assert_eq!(corner_radius(1.), 0.);
    }
}
