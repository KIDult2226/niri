use std::fmt;
use std::sync::Mutex;

use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::desktop::utils::bbox_from_surface_tree;
use smithay::desktop::{PopupKind, PopupManager};
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size};
use smithay::wayland::compositor::with_states;
use wayland_server::protocol::wl_surface::WlSurface;

use crate::animation::{Animation, Clock};
use crate::render_helpers::blend::BlendSurfaceRenderElement;
use crate::render_helpers::renderer::NiriRenderer;

fn motion_config() -> niri_config::Animation {
    niri_config::animations::PopupAnim::default().0
}

#[derive(Debug)]
struct RectAnims {
    x: Animation,
    y: Animation,
    w: Animation,
    h: Animation,
}

impl RectAnims {
    fn all_done(&self) -> bool {
        self.x.is_done() && self.y.is_done() && self.w.is_done() && self.h.is_done()
    }
}

#[derive(Debug)]
struct PopupState {
    /// Popup geometry relative to its root surface, in logical coordinates.
    target: Option<Rectangle<f64, Logical>>,
    current: Rectangle<f64, Logical>,
    anims: Option<RectAnims>,
    config: niri_config::Animation,
    clock: Clock,
}

impl PopupState {
    fn new(clock: Clock) -> Self {
        Self {
            target: None,
            current: Rectangle::default(),
            anims: None,
            config: motion_config(),
            clock,
        }
    }

    fn set_clock_config(&mut self, clock: Clock, config: niri_config::Animation) {
        self.clock = clock;
        self.config = config;
    }

    fn sample(&mut self) -> Rectangle<f64, Logical> {
        let Some(anims) = self.anims.as_mut() else {
            return self.current;
        };

        if anims.all_done() {
            let target = self.target.unwrap_or(self.current);
            self.anims = None;
            self.current = target;
            return target;
        }

        let rect = Rectangle::new(
            Point::new(anims.x.value(), anims.y.value()),
            Size::from((anims.w.value().max(0.), anims.h.value().max(0.))),
        );
        self.current = rect;
        rect
    }

    fn update(&mut self, target: Rectangle<f64, Logical>) -> Rectangle<f64, Logical> {
        let previous = self.target.replace(target);
        let Some(previous) = previous else {
            self.current = target;
            return target;
        };

        if previous == target {
            return self.sample();
        }

        let current = self.sample();
        // A surface without a mapped buffer has no meaningful size yet. Snap
        // instead of tweening out of a zero-sized rect on the first frame.
        if self.clock.should_complete_instantly()
            || current == target
            || target.size.w <= 0.
            || target.size.h <= 0.
            || current.size.w <= 0.
            || current.size.h <= 0.
        {
            self.anims = None;
            self.current = target;
            return target;
        }

        let config = self.config.clone();
        let clock = self.clock.clone();
        self.anims = Some(RectAnims {
            x: Animation::new(clock.clone(), current.loc.x, target.loc.x, 0., config),
            y: Animation::new(clock.clone(), current.loc.y, target.loc.y, 0., config),
            w: Animation::new(clock.clone(), current.size.w, target.size.w, 0., config),
            h: Animation::new(clock.clone(), current.size.h, target.size.h, 0., config),
        });
        self.sample()
    }

    fn is_animating(&mut self) -> bool {
        if self.anims.is_none() {
            return false;
        }
        let _ = self.sample();
        self.anims.is_some()
    }
}

/// Called when a popup is committed so its animation shares niri's animation
/// clock and therefore its slowdown/off settings.
pub fn ensure_popup(popup: &PopupKind, clock: Clock, config: niri_config::Animation) {
    with_states(popup.wl_surface(), |states| {
        let state = states
            .data_map
            .get_or_insert(|| Mutex::new(PopupState::new(clock.clone())));
        state.lock().unwrap().set_clock_config(clock, config);
    });
}

/// The popup surface-tree bounds relative to its root element, with no
/// render-location offset. Using the surface tree rather than popup.geometry()
/// keeps xdg window geometry offsets, shadows and input-method popups (whose
/// parent geometry is the window, not the popup) correct.
pub fn popup_content_rect(
    surface: &WlSurface,
    surface_loc: Point<f64, Logical>,
) -> Rectangle<f64, Logical> {
    let bbox = bbox_from_surface_tree(surface, (0, 0)).to_f64();
    Rectangle::new(surface_loc + bbox.loc, bbox.size)
}

/// Advances the popup's geometry animation to `target` and returns its current
/// rectangle in root-surface coordinates.
pub fn update_popup_rect(
    surface: &WlSurface,
    target: Rectangle<f64, Logical>,
) -> Rectangle<f64, Logical> {
    with_states(surface, |states| {
        let state = states
            .data_map
            .get_or_insert(|| Mutex::new(PopupState::new(Clock::default())));
        state.lock().unwrap().update(target)
    })
}

pub fn any_popup_animating(surface: &WlSurface) -> bool {
    PopupManager::popups_for_surface(surface).any(|(popup, _)| {
        with_states(popup.wl_surface(), |states| {
            states
                .data_map
                .get::<Mutex<PopupState>>()
                .is_some_and(|state| state.lock().unwrap().is_animating())
        })
    })
}

/// Maps one surface-tree element from the popup's target rectangle to its
/// interpolated rectangle. Content is stretched only while the size animates;
/// the client surface itself is never laid out or re-rendered.
pub struct PopupRenderElement<R: NiriRenderer> {
    inner: BlendSurfaceRenderElement<R>,
    target: Rectangle<f64, Logical>,
    current: Rectangle<f64, Logical>,
}

impl<R: NiriRenderer> PopupRenderElement<R> {
    pub fn new(
        inner: BlendSurfaceRenderElement<R>,
        target: Rectangle<f64, Logical>,
        current: Rectangle<f64, Logical>,
    ) -> Self {
        Self {
            inner,
            target,
            current,
        }
    }

    fn is_transformed(&self) -> bool {
        self.target != self.current
    }

    fn scale_rect(
        &self,
        rect: Rectangle<i32, Physical>,
        scale: Scale<f64>,
    ) -> Rectangle<i32, Physical> {
        let target: Rectangle<i32, Physical> = self.target.to_physical_precise_round(scale);
        let current: Rectangle<i32, Physical> = self.current.to_physical_precise_round(scale);
        if target.size.w <= 0 || target.size.h <= 0 {
            return rect;
        }
        let sx = current.size.w as f64 / target.size.w as f64;
        let sy = current.size.h as f64 / target.size.h as f64;
        let loc = Point::new(
            (rect.loc.x as f64 * sx).round() as i32,
            (rect.loc.y as f64 * sy).round() as i32,
        );
        let size = Size::from((
            (rect.size.w as f64 * sx).round().max(0.) as i32,
            (rect.size.h as f64 * sy).round().max(0.) as i32,
        ));
        Rectangle::new(loc, size)
    }

    fn map_rect(
        &self,
        rect: Rectangle<i32, Physical>,
        scale: Scale<f64>,
    ) -> Rectangle<i32, Physical> {
        let target: Rectangle<i32, Physical> = self.target.to_physical_precise_round(scale);
        let current: Rectangle<i32, Physical> = self.current.to_physical_precise_round(scale);
        if target.size.w <= 0 || target.size.h <= 0 || current.size.w <= 0 || current.size.h <= 0 {
            return current;
        }

        let sx = current.size.w as f64 / target.size.w as f64;
        let sy = current.size.h as f64 / target.size.h as f64;
        let loc = Point::new(
            current.loc.x + ((rect.loc.x - target.loc.x) as f64 * sx).round() as i32,
            current.loc.y + ((rect.loc.y - target.loc.y) as f64 * sy).round() as i32,
        );
        let size = Size::from((
            (rect.size.w as f64 * sx).round().max(0.) as i32,
            (rect.size.h as f64 * sy).round().max(0.) as i32,
        ));
        Rectangle::new(loc, size)
    }
}

impl<R: NiriRenderer> Element for PopupRenderElement<R>
where
    BlendSurfaceRenderElement<R>: Element,
{
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.inner.src()
    }

    fn transform(&self) -> smithay::utils::Transform {
        self.inner.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        let rect = self.inner.geometry(scale);
        if self.is_transformed() {
            self.map_rect(rect, scale)
        } else {
            rect
        }
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        let damage = self.inner.damage_since(scale, commit);
        if !self.is_transformed() {
            return damage;
        }
        damage
            .into_iter()
            .map(|rect| self.scale_rect(rect, scale))
            .collect()
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        let regions = self.inner.opaque_regions(scale);
        if !self.is_transformed() {
            return regions;
        }
        regions
            .into_iter()
            .map(|rect| self.scale_rect(rect, scale))
            .collect()
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }

    fn is_framebuffer_effect(&self) -> bool {
        self.inner.is_framebuffer_effect()
    }
}

impl<R> RenderElement<R> for PopupRenderElement<R>
where
    R: NiriRenderer,
    BlendSurfaceRenderElement<R>: RenderElement<R>,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), R::Error> {
        self.inner
            .draw(frame, src, dst, damage, opaque_regions, cache)
    }

    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        if self.is_transformed() {
            None
        } else {
            self.inner.underlying_storage(renderer)
        }
    }

    fn capture_framebuffer(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &UserDataMap,
    ) -> Result<(), R::Error> {
        self.inner.capture_framebuffer(frame, src, dst, cache)
    }
}

impl<R: NiriRenderer> fmt::Debug for PopupRenderElement<R>
where
    BlendSurfaceRenderElement<R>: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PopupRenderElement")
            .field("target", &self.target)
            .field("current", &self.current)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Rectangle<f64, Logical> {
        Rectangle::new(Point::new(x, y), Size::from((w, h)))
    }

    #[test]
    fn popup_geometry_animates_and_retargets_from_current() {
        let mut clock = Clock::with_time(Duration::ZERO);
        let mut state = PopupState::new(clock.clone());
        let a = rect(0., 0., 120., 40.);
        let b = rect(40., 20., 240., 60.);
        let c = rect(100., 80., 160., 30.);

        assert_eq!(state.update(a), a);
        assert!(!state.is_animating());

        clock.set_unadjusted(Duration::from_millis(90));
        assert_eq!(state.update(b), a);
        assert!(state.is_animating());

        clock.set_unadjusted(Duration::from_millis(180));
        let mid = state.update(b);
        // 90 ms into 180 ms ease-out-cubic: 1 - 0.5^3 = 0.875.
        assert!((mid.loc.x - 35.).abs() < 1e-6, "{mid:?}");
        assert!((mid.loc.y - 17.5).abs() < 1e-6, "{mid:?}");
        assert!((mid.size.w - 225.).abs() < 1e-6, "{mid:?}");
        assert!((mid.size.h - 57.5).abs() < 1e-6, "{mid:?}");
        assert!(state.is_animating());

        // A new target starts from the interpolated rectangle, not from the old target.
        assert_eq!(state.update(c), mid);

        clock.set_unadjusted(Duration::from_millis(360));
        assert_eq!(state.update(c), c);
        assert!(!state.is_animating());
    }

    #[test]
    fn popup_geometry_snaps_when_animations_complete_instantly() {
        let mut clock = Clock::with_time(Duration::ZERO);
        let mut state = PopupState::new(clock.clone());
        let a = rect(0., 0., 120., 40.);
        let b = rect(40., 20., 240., 60.);

        assert_eq!(state.update(a), a);
        clock.set_complete_instantly(true);
        clock.set_unadjusted(Duration::from_millis(10));
        assert_eq!(state.update(b), b);
        assert!(!state.is_animating());
    }
}
