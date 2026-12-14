//! Corner grips for touch-resizing a window's width.
//!
//! Four small rounded squares sit at the corners of the window frame: the left pair drags
//! the left edge, the right pair the right edge, so only the width follows the finger.
//! The visible grip is deliberately smaller than the area that accepts the touch, and the
//! geometry lives here so that the hit test and the renderer cannot disagree about where a
//! grip is.
//!
//! The grips are inert on their own: the input layer only *candidates* a press and takes
//! the touch over once it turns into a horizontal drag, so taps and vertical scrolls on the
//! corner keep reaching the client. See `input::touch_resize`.

use smithay::utils::{Logical, Point, Rectangle, Size};

use crate::utils::ResizeEdge;

/// Side of the visible grip square, in logical pixels.
pub const GRIP_SIZE: f64 = 10.;
/// Distance from the window corner to the visible grip square.
pub const GRIP_INSET: f64 = 5.;
/// Corner radius of the visible grip, in logical pixels.
pub const GRIP_RADIUS: f32 = 3.;
/// Side of the square that accepts the touch, centered on the grip.
pub const HIT_SIZE: f64 = 30.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeHandle {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

pub const ALL_HANDLES: [ResizeHandle; 4] = [
    ResizeHandle::TopLeft,
    ResizeHandle::TopRight,
    ResizeHandle::BottomLeft,
    ResizeHandle::BottomRight,
];

impl ResizeHandle {
    /// The edge this grip drags. Resizes through `interactive_resize_*` only ever change the
    /// width for these two edges.
    pub fn edge(self) -> ResizeEdge {
        match self {
            Self::TopLeft | Self::BottomLeft => ResizeEdge::LEFT,
            Self::TopRight | Self::BottomRight => ResizeEdge::RIGHT,
        }
    }

    /// Grip centers in tile-local coordinates.
    ///
    /// `top_inset` is the distance from the tile's top edge to the window content (the
    /// border plus any compositor-drawn titlebar). The top grips start below it so they
    /// never cover titlebar buttons, which live in the same corners.
    fn centers(
        size: Size<f64, Logical>,
        top_inset: f64,
    ) -> [(Self, Point<f64, Logical>); 4] {
        let x_inset = GRIP_INSET + GRIP_SIZE / 2.;
        let top_y = top_inset + GRIP_INSET + GRIP_SIZE / 2.;
        let bottom_y = size.h - GRIP_INSET - GRIP_SIZE / 2.;
        let left_x = x_inset;
        let right_x = size.w - x_inset;

        [
            (Self::TopLeft, Point::from((left_x, top_y))),
            (Self::TopRight, Point::from((right_x, top_y))),
            (Self::BottomLeft, Point::from((left_x, bottom_y))),
            (Self::BottomRight, Point::from((right_x, bottom_y))),
        ]
    }

    /// Visible grip rectangles in tile-local coordinates, in `ALL_HANDLES` order.
    pub fn grip_rects(
        size: Size<f64, Logical>,
        top_inset: f64,
    ) -> [(Self, Rectangle<f64, Logical>); 4] {
        Self::centers(size, top_inset).map(|(handle, center)| (handle, rect_around(center, GRIP_SIZE)))
    }

    /// Touch hit rectangle for one grip in tile-local coordinates.
    pub fn hit_rect(
        self,
        size: Size<f64, Logical>,
        top_inset: f64,
    ) -> Rectangle<f64, Logical> {
        let center = Self::centers(size, top_inset)
            .into_iter()
            .find(|(handle, _)| *handle == self)
            .expect("resize handle is in ALL_HANDLES")
            .1;
        clamp_to_tile(rect_around(center, HIT_SIZE), size, top_inset)
    }

    /// The grip whose touch area contains `pos`, if any.
    pub fn hit(
        size: Size<f64, Logical>,
        top_inset: f64,
        pos: Point<f64, Logical>,
    ) -> Option<Self> {
        Self::centers(size, top_inset)
            .into_iter()
            .find(|(_, center)| {
                clamp_to_tile(rect_around(*center, HIT_SIZE), size, top_inset).contains(pos)
            })
            .map(|(handle, _)| handle)
    }
}

fn rect_around(center: Point<f64, Logical>, side: f64) -> Rectangle<f64, Logical> {
    Rectangle::new(
        center - Point::from((side / 2., side / 2.)),
        Size::from((side, side)),
    )
}

/// Keeps a hit rectangle inside the tile and below the titlebar.
fn clamp_to_tile(
    rect: Rectangle<f64, Logical>,
    size: Size<f64, Logical>,
    top_inset: f64,
) -> Rectangle<f64, Logical> {
    let y_min = top_inset.min(size.h).max(0.);
    let x0 = rect.loc.x.max(0.);
    let y0 = rect.loc.y.max(y_min);
    let x1 = (rect.loc.x + rect.size.w).min(size.w.max(x0));
    let y1 = (rect.loc.y + rect.size.h).min(size.h.max(y0));

    Rectangle::new(
        Point::from((x0, y0)),
        Size::from(((x1 - x0).max(0.), (y1 - y0).max(0.))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(w: f64, h: f64) -> Size<f64, Logical> {
        Size::from((w, h))
    }

    fn pt(x: f64, y: f64) -> Point<f64, Logical> {
        Point::from((x, y))
    }

    fn center(rect: Rectangle<f64, Logical>) -> Point<f64, Logical> {
        pt(rect.loc.x + rect.size.w / 2., rect.loc.y + rect.size.h / 2.)
    }

    #[test]
    fn corners_map_to_the_matching_edge() {
        assert_eq!(ResizeHandle::TopLeft.edge(), ResizeEdge::LEFT);
        assert_eq!(ResizeHandle::BottomLeft.edge(), ResizeEdge::LEFT);
        assert_eq!(ResizeHandle::TopRight.edge(), ResizeEdge::RIGHT);
        assert_eq!(ResizeHandle::BottomRight.edge(), ResizeEdge::RIGHT);
    }

    #[test]
    fn hit_each_corner_at_its_center() {
        let size = size(800., 600.);
        for (handle, rect) in ResizeHandle::grip_rects(size, 0.) {
            assert_eq!(ResizeHandle::hit(size, 0., center(rect)), Some(handle));
        }
    }

    #[test]
    fn no_hit_in_the_middle_or_outside_the_tile() {
        let size = size(800., 600.);
        assert_eq!(ResizeHandle::hit(size, 0., pt(400., 300.)), None);
        assert_eq!(ResizeHandle::hit(size, 0., pt(-20., -20.)), None);
        assert_eq!(ResizeHandle::hit(size, 0., pt(820., 620.)), None);
    }

    #[test]
    fn hit_areas_stay_inside_the_tile() {
        let size = size(800., 600.);
        for (_, rect) in ALL_HANDLES.map(|h| (h, h.hit_rect(size, 0.))) {
            assert!(rect.loc.x >= 0.);
            assert!(rect.loc.y >= 0.);
            assert!(rect.loc.x + rect.size.w <= size.w);
            assert!(rect.loc.y + rect.size.h <= size.h);
        }
    }

    #[test]
    fn top_grips_never_cover_the_titlebar() {
        let size = size(800., 600.);
        let titlebar = 32.;
        for handle in [ResizeHandle::TopLeft, ResizeHandle::TopRight] {
            let rect = handle.hit_rect(size, titlebar);
            assert!(rect.loc.y >= titlebar, "{handle:?} overlaps the titlebar");
        }
        // And the visible grip is below the titlebar too.
        for (handle, rect) in ResizeHandle::grip_rects(size, titlebar) {
            if matches!(handle, ResizeHandle::TopLeft | ResizeHandle::TopRight) {
                assert!(rect.loc.y >= titlebar);
            }
        }
    }

    #[test]
    fn hit_areas_surround_their_grips() {
        // The touch area is centered on the visible grip (clamped to the tile), so a finger
        // that lands on the grip always hits it, with extra margin around the visual.
        let size = size(800., 600.);
        for handle in ALL_HANDLES {
            let hit = handle.hit_rect(size, 0.);
            let visual = ResizeHandle::grip_rects(size, 0.)
                .into_iter()
                .find(|(h, _)| *h == handle)
                .unwrap()
                .1;
            let visual_center = center(visual);
            assert!(
                hit.contains(visual_center),
                "{handle:?}: hit area {hit:?} misses visual center {visual_center:?}"
            );
            assert!(hit.size.w >= visual.size.w);
            assert!(hit.size.h >= visual.size.h);
            // Every visual corner is inside the hit area as well (clamped corners included).
            assert!(hit.contains(visual.loc));
            assert!(hit.contains(Point::from((
                visual.loc.x + visual.size.w - 1e-6,
                visual.loc.y + visual.size.h - 1e-6,
            ))));
        }
    }

    #[test]
    fn tiny_window_does_not_invert_hit_areas() {
        let size = size(20., 20.);
        for handle in ALL_HANDLES {
            let rect = handle.hit_rect(size, 0.);
            assert!(rect.size.w >= 0.);
            assert!(rect.size.h >= 0.);
        }
        // Degenerate but finite: no panic, nothing outside.
        let _ = ResizeHandle::hit(size, 0., pt(10., 10.));
    }
}
