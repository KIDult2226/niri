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
    Rectangle::new(
        Point::from((cx - w * 0.5, cy - h * 0.5)),
        Size::from((w, h)),
    )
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

/// Window face a launch origin folds through.
///
/// The indices match `genie.frag`'s `to_axis()`: 0 bottom, 1 left, 2 right, 3 top.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaunchFace {
    Bottom,
    Left,
    Right,
    Top,
}

impl LaunchFace {
    pub(crate) fn shader_index(self) -> f32 {
        match self {
            Self::Bottom => 0.,
            Self::Left => 1.,
            Self::Right => 2.,
            Self::Top => 3.,
        }
    }
}

/// Launch animation to use for a window opening at `origin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaunchStyle {
    /// Fold the window out of (or back into) `LaunchFace` through the genie funnel.
    Genie(LaunchFace),
    /// Stretch an icon-sized rect at the origin into the window.
    Morph,
}

/// Pick the face a launch origin folds through, when it lies outside `window`.
///
/// The face is the axis the origin is displaced along the most, so a Dock icon
/// below the window that only just clears one side still folds down instead of
/// sliding out of the nearer side face, and a bar button well to the left of a
/// short window still folds sideways. Use the perpendicular *displacement*,
/// not the nearest edge: at a corner both faces are the same distance from the
/// origin, and for the Dock the vertical one is the one that reads right.
///
/// `nearest_outer_edge` stays the authority on whether the origin is outside at
/// all, so interior origins (app-drawer tiles, link clicks) get no face here.
pub(crate) fn launch_face(
    window: Rectangle<f64, Logical>,
    origin: Point<f64, Logical>,
) -> Option<(LaunchFace, f64)> {
    super::nearest_outer_edge(window, origin)?;

    let bottom = origin.y - (window.loc.y + window.size.h);
    let top = window.loc.y - origin.y;
    let left = window.loc.x - origin.x;
    let right = origin.x - (window.loc.x + window.size.w);

    let vertical = bottom.max(top);
    let horizontal = left.max(right);

    // Ties go to the vertical face: a dock lives on a horizontal screen edge,
    // and both overhangs are then the same tiny amount.
    let (face, gap) = if vertical >= horizontal {
        let face = if bottom >= top {
            LaunchFace::Bottom
        } else {
            LaunchFace::Top
        };
        (face, vertical)
    } else {
        let face = if left >= right {
            LaunchFace::Left
        } else {
            LaunchFace::Right
        };
        (face, horizontal)
    };

    (gap > 0.).then_some((face, gap))
}

/// Choose the launch animation for `origin` on `window`.
///
/// Outside origins get the genie funnel even though the container transform is
/// also available: at 150 ms the container transform covers most of the window
/// within two frames and its rect reaches past the window's own edge, so it
/// paints over a Dock the window does not actually cover. The funnel keeps the
/// snapshot narrow where it crosses the Dock and still starts at the clicked
/// icon. Interior origins keep the container transform, and without the Genie
/// shader everything falls back to it.
pub(crate) fn launch_style(
    window: Rectangle<f64, Logical>,
    origin: Option<Point<f64, Logical>>,
    genie_available: bool,
) -> LaunchStyle {
    if genie_available {
        if let Some((face, _gap)) = origin.and_then(|origin| launch_face(window, origin)) {
            return LaunchStyle::Genie(face);
        }
    }

    LaunchStyle::Morph
}

/// Opacity ramp shared by the opening and closing genie.
///
/// `morph` is the shader's own progress: 1 is the icon end, where the mouth has
/// swallowed the whole snapshot, and 0 is the settled window. Only the first 4%
/// fades, so the first frames of a 150 ms transition show the funnel forming
/// instead of popping into view.
pub(crate) fn genie_alpha(morph: f64) -> f32 {
    ((1. - morph.clamp(0., 1.)) / 0.04).clamp(0., 1.) as f32
}

/// Launch origin relative to `window`, i.e. the coordinate space of
/// `niri_open_origin`, which the custom open shader normalizes by the window
/// geometry and uses as an anchor inside `coords_geo`.
///
/// Origins arrive in output coordinates while the shader anchors inside the
/// window, so the two differ by the window's own location.
pub(crate) fn window_relative_origin(
    origin: Point<f64, Logical>,
    window: Rectangle<f64, Logical>,
) -> Point<f64, Logical> {
    origin - window.loc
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
        assert!(
            ((o_mid.size.w - icon.size.w) / (window.size.w - icon.size.w)
                - (window.size.w - c_mid.size.w) / (window.size.w - icon.size.w))
                .abs()
                < 1e-9
        );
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

    #[test]
    fn launch_face_folds_out_of_the_face_the_origin_is_displaced_along() {
        // The dock window from the 1536x1024@2.5 real-EGL probe.
        let window = rect(38.4, 30.72, 614.4, 358.4);

        let (face, gap) = launch_face(window, Point::from((345.6, 470.))).unwrap();
        assert_eq!(face, LaunchFace::Bottom);
        assert!((gap - (470. - (30.72 + 358.4))).abs() < 1e-9);

        assert_eq!(
            launch_face(window, Point::from((10., 200.))).unwrap().0,
            LaunchFace::Left
        );
        assert_eq!(
            launch_face(window, Point::from((700., 200.))).unwrap().0,
            LaunchFace::Right
        );
        assert_eq!(
            launch_face(window, Point::from((345.6, 10.))).unwrap().0,
            LaunchFace::Top
        );
    }

    #[test]
    fn launch_face_at_a_corner_follows_the_larger_displacement() {
        let window = rect(38.4, 30.72, 614.4, 358.4);

        // 20 px past the right edge, 40 px below the bottom edge: both faces are
        // the same distance from the origin, and the Dock reads as the bottom.
        let origin = Point::from((38.4 + 614.4 + 20., 30.72 + 358.4 + 40.));
        assert_eq!(launch_face(window, origin).unwrap().0, LaunchFace::Bottom);

        // Mirror: further out sideways than down, so a bar button folds sideways.
        let origin = Point::from((38.4 - 80., 30.72 + 358.4 + 20.));
        assert_eq!(launch_face(window, origin).unwrap().0, LaunchFace::Left);
    }

    #[test]
    fn launch_face_ties_go_to_the_vertical_face() {
        let window = rect(0., 0., 800., 600.);
        // 20 px past the bottom and 20 px past the left edge.
        assert_eq!(
            launch_face(window, Point::from((-20., 620.))).unwrap().0,
            LaunchFace::Bottom
        );
    }

    #[test]
    fn launch_face_ignores_origins_inside_the_window() {
        let window = rect(0., 0., 800., 600.);
        assert_eq!(launch_face(window, Point::from((400., 300.))), None);
        // Just inside every edge is still interior: no funnel.
        assert_eq!(launch_face(window, Point::from((1., 1.))), None);
    }

    #[test]
    fn launch_style_keeps_the_funnel_for_exterior_origins() {
        let window = rect(38.4, 30.72, 614.4, 358.4);
        let dock = Point::from((345.6, 470.));

        // A dock icon must not be downgraded to the container transform.
        assert_eq!(
            launch_style(window, Some(dock), true),
            LaunchStyle::Genie(LaunchFace::Bottom)
        );
        // Without the Genie shader the window still animates.
        assert_eq!(launch_style(window, Some(dock), false), LaunchStyle::Morph);
        // Interior launches keep the AOSP container transform.
        assert_eq!(
            launch_style(window, Some(Point::from((400., 200.))), true),
            LaunchStyle::Morph
        );
        assert_eq!(launch_style(window, None, true), LaunchStyle::Morph);
    }

    #[test]
    fn genie_alpha_fades_only_the_icon_end() {
        // morph 0 is the settled window, 1 is the swallowed snapshot; the ramp
        // depends on morph alone, so opening (morph = 1 - t) and closing
        // (morph = p) reach the same opacity at the same shape.
        assert_eq!(genie_alpha(0.), 1.);
        assert_eq!(genie_alpha(0.5), 1.);
        assert_eq!(genie_alpha(0.96), 1.);
        assert!((genie_alpha(0.98) - 0.5).abs() < 1e-6);
        assert_eq!(genie_alpha(1.), 0.);
        assert!(genie_alpha(0.99) < genie_alpha(0.97));
    }

    #[test]
    fn window_relative_origin_matches_the_open_shader_anchor() {
        let window = rect(100., 50., 800., 600.);

        // A dock icon below the window lands below the window's own bottom edge,
        // i.e. outside the normalized 0..1 geometry the shader works in.
        let rel = window_relative_origin(Point::from((500., 700.)), window);
        assert_eq!(rel, Point::from((400., 650.)));
        assert!(rel.y > window.size.h);

        // The fallback anchor is the window centre.
        let centre = window.loc + window.size.to_point().downscale(2.);
        assert_eq!(
            window_relative_origin(centre, window),
            window.size.to_point().downscale(2.)
        );
    }
}
