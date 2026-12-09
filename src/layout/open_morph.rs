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
    from: Rectangle<f64, Logical>,
    to: Rectangle<f64, Logical>,
    progress: f64,
) -> Rectangle<f64, Logical> {
    let p = progress.clamp(0., 1.);
    let tx = app_open_x(p);
    let ty = emphasized(p);
    let from_cx = from.loc.x + from.size.w * 0.5;
    let from_cy = from.loc.y + from.size.h * 0.5;
    let to_cx = to.loc.x + to.size.w * 0.5;
    let to_cy = to.loc.y + to.size.h * 0.5;
    let cx = from_cx + (to_cx - from_cx) * tx;
    let cy = from_cy + (to_cy - from_cy) * ty;
    let w = from.size.w + (to.size.w - from.size.w) * ty;
    let h = from.size.h + (to.size.h - from.size.h) * ty;
    Rectangle::new(Point::from((cx - w * 0.5, cy - h * 0.5)), Size::from((w, h)))
}

pub(crate) fn morph_rect_with_bounce(
    from: Rectangle<f64, Logical>,
    to: Rectangle<f64, Logical>,
    progress: f64,
    bounce_scale: f64,
) -> Rectangle<f64, Logical> {
    let mut rect = morph_rect(from, to, progress);
    if (bounce_scale - 1.).abs() > 1e-6 {
        let cx = rect.loc.x + rect.size.w * 0.5;
        let cy = rect.loc.y + rect.size.h * 0.5;
        rect.size.w = (rect.size.w * bounce_scale).max(1.);
        rect.size.h = (rect.size.h * bounce_scale).max(1.);
        rect.loc.x = cx - rect.size.w * 0.5;
        rect.loc.y = cy - rect.size.h * 0.5;
    }
    rect
}

pub(crate) fn corner_radius(progress: f64) -> f32 {
    (14. * (1. - emphasized(progress))) as f32
}

pub(crate) fn closing_corner_radius(progress: f64) -> f32 {
    (14. * emphasized(progress)) as f32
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
        assert_eq!(morph_rect(window, icon, 0.), window);
        assert_eq!(morph_rect(window, icon, 1.), icon);
    }

    #[test]
    fn morph_interpolates_center_and_size_cleanly() {
        let icon = rect(900., 1020., 48., 48.);
        let window = rect(12., 12., 940., 1000.);
        let p = 0.25;
        let current = morph_rect(icon, window, p);
        let cur_cx = current.loc.x + current.size.w * 0.5;
        let cur_cy = current.loc.y + current.size.h * 0.5;
        let icon_cx = icon.loc.x + icon.size.w * 0.5;
        let icon_cy = icon.loc.y + icon.size.h * 0.5;
        let win_cx = window.loc.x + window.size.w * 0.5;
        let win_cy = window.loc.y + window.size.h * 0.5;
        let expected_cx = icon_cx + (win_cx - icon_cx) * app_open_x(p);
        let expected_cy = icon_cy + (win_cy - icon_cy) * emphasized(p);
        assert!((cur_cx - expected_cx).abs() < 1e-9);
        assert!((cur_cy - expected_cy).abs() < 1e-9);
    }

    #[test]
    fn open_and_close_use_symmetric_forward_aosp_morph() {
        let icon = rect(40., 80., 48., 48.);
        let window = rect(100., 20., 800., 600.);
        let open = |p: f64| morph_rect(icon, window, p);
        let close = |p: f64| morph_rect(window, icon, p);
        assert_eq!(open(0.), icon);
        assert_eq!(open(1.), window);
        assert_eq!(close(0.), window);
        assert_eq!(close(1.), icon);
        // Same ease-out spatial curve in opposite direction:
        // half-way through, close has covered the same normalized fraction from window->icon
        // as open covered from icon->window.
        let o_mid = open(0.5);
        let c_mid = close(0.5);
        assert!(((o_mid.size.w - icon.size.w) / (window.size.w - icon.size.w)
            - (window.size.w - c_mid.size.w) / (window.size.w - icon.size.w))
            .abs()
            < 1e-9);
    }

    #[test]
    fn emphasized_is_continuous_across_segment_boundary() {
        assert!((emphasized(0.166666) - 0.4).abs() < 1e-3);
        assert!((emphasized(0.17) - 0.4).abs() < 0.05);
        assert!(emphasized(0.17) >= emphasized(0.166666));
    }

    #[test]
    fn bounce_scales_around_center_and_settles() {
        let icon = rect(40., 80., 48., 48.);
        let window = rect(100., 20., 800., 600.);
        let b = morph_rect_with_bounce(icon, window, 1.0, 1.05);
        assert!((b.size.w - window.size.w * 1.05).abs() < 1e-9);
        let win_cx = window.loc.x + window.size.w * 0.5;
        let b_cx = b.loc.x + b.size.w * 0.5;
        assert!((b_cx - win_cx).abs() < 1e-9);
        assert_eq!(morph_rect_with_bounce(icon, window, 1.0, 1.0), window);
    }

    #[test]
    fn corner_radius_matches_endpoints() {
        assert_eq!(corner_radius(0.), 14.);
        assert_eq!(corner_radius(1.), 0.);
        assert_eq!(closing_corner_radius(0.), 0.);
        assert_eq!(closing_corner_radius(1.), 14.);
    }
}
