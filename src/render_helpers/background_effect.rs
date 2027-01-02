use std::sync::{Arc, Mutex};

use niri_config::CornerRadius;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::utils::{Logical, Point, Rectangle, Scale, Size};
use smithay::wayland::compositor::{with_states, SurfaceData};
use wayland_server::protocol::wl_surface::WlSurface;

use crate::handlers::background_effect::get_cached_blur_region;
use crate::niri_render_elements;
use crate::render_helpers::blur::{blur_roi_enabled, BlurOptions, BLUR_ROI_TILE};
use crate::render_helpers::damage::ExtraDamage;
use crate::render_helpers::framebuffer_effect::{FramebufferEffect, FramebufferEffectElement};
use crate::render_helpers::xray::{XrayElement, XrayPos};
use crate::render_helpers::{RenderCtx, RenderTarget};
use crate::utils::region::TransformedRegion;
use crate::utils::surface_geo;

#[derive(Debug)]
pub struct BackgroundEffect {
    // Output, screen capture and screencast have independent damage histories.
    targets: [Option<Box<TargetState>>; RenderTarget::COUNT],
    corner_radius: CornerRadius,
    blur_config: niri_config::Blur,
    options: Options,
}

#[derive(Debug)]
struct TargetState {
    framebuffer: FramebufferEffect,
    damage: ExtraDamage,
    params: RenderParams,
    blur: Option<BlurOptions>,
    xray: Option<(Point<f64, Logical>, f64)>,
    /// Quantized blur ROI tiles whose cached pixels are valid.
    ///
    /// Recapture when this changes: scissoring only writes this ROI into the
    /// full-size blur texture, so moving outside it must not reuse stale pixels.
    roi: Option<Rectangle<f64, Logical>>,
    noise: f32,
    saturation: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Options {
    pub blur: bool,
    pub xray: bool,
    pub noise: Option<f64>,
    pub saturation: Option<f64>,
}

impl Options {
    fn is_visible(&self) -> bool {
        self.xray
            || self.blur
            || self.noise.is_some_and(|x| x > 0.)
            || self.saturation.is_some_and(|x| x != 1.)
    }
}

/// Render-time parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderParams {
    /// Geometry of the background effect.
    pub geometry: Rectangle<f64, Logical>,
    /// Effect subregion, will be clipped to `geometry`.
    ///
    /// `subregion.iter()` should return `geometry`-relative rectangles.
    pub subregion: Option<TransformedRegion>,
    /// Geometry and radius for clipping in the same coordinate space as `geometry`.
    pub clip: Option<(Rectangle<f64, Logical>, CornerRadius)>,
    /// Scale to use for rounding to physical pixels.
    pub scale: f64,
}

impl RenderParams {
    fn draw_bounds(&self) -> Rectangle<f64, Logical> {
        // Capture covers the whole geometry. Only the final draw is masked.
        self.subregion
            .as_ref()
            .and_then(|region| {
                region
                    .iter()
                    .map(|(a, b)| Rectangle::from_extremities(a, b))
                    .reduce(|a, b| a.merge(b))
                    .and_then(|bounds| bounds.intersection(self.geometry))
            })
            .unwrap_or(self.geometry)
    }

    fn fit_clip_radius(&mut self) {
        if let Some((geo, radius)) = &mut self.clip {
            // HACK: increase radius to avoid slight bleed on rounded corners.
            *radius = radius.expanded_by(1.);

            *radius = radius.fit_to(geo.size.w as f32, geo.size.h as f32);
        }
    }
}

/// Compact non-fullscreen popouts keep their full surface size as the cached
/// blur effect geometry and ROI so animating a blur region inside them reuses
/// the existing backdrop texture instead of reallocating and re-blurring.
const COMPACT_BLUR_SURFACE_MAX_AREA: f64 = 750_000.0;
const COMPACT_BLUR_SURFACE_MAX_WIDTH: f64 = 1200.0;
const COMPACT_BLUR_SURFACE_MAX_HEIGHT: f64 = 820.0;

fn keeps_full_surface_blur_cache(
    surface_geometry: Rectangle<f64, Logical>,
    bounds: Rectangle<f64, Logical>,
) -> bool {
    let surface_area = surface_geometry.size.w * surface_geometry.size.h;
    let bounds_area = bounds.size.w * bounds.size.h;
    surface_area <= bounds_area * 2.0
        || (surface_area <= COMPACT_BLUR_SURFACE_MAX_AREA
            && surface_geometry.size.w < COMPACT_BLUR_SURFACE_MAX_WIDTH
            && surface_geometry.size.h < COMPACT_BLUR_SURFACE_MAX_HEIGHT)
}

/// Bounds of the fixed tile grid covering the actual blur subregion.
///
/// Used both as the scissor ROI for intermediate blur passes and as part of
/// the framebuffer capture cache key. Quantizing to a fixed grid lets small
/// moves inside the same tiles keep using the already rendered texture pixels;
/// any move to different tiles invalidates and recaptures.
pub(crate) fn blur_roi_bounds(params: &RenderParams) -> Option<Rectangle<f64, Logical>> {
    if !blur_roi_enabled() {
        return None;
    }

    let subregion = params.subregion.as_ref()?;
    if subregion.rects.is_empty() {
        return None;
    }

    let bounds = params.draw_bounds();
    let geometry = params.geometry;
    if !(bounds.loc.x.is_finite()
        && bounds.loc.y.is_finite()
        && bounds.size.w.is_finite()
        && bounds.size.h.is_finite()
        && geometry.loc.x.is_finite()
        && geometry.loc.y.is_finite()
        && geometry.size.w.is_finite()
        && geometry.size.h.is_finite())
        || bounds.size.w <= 0.
        || bounds.size.h <= 0.
        || geometry.size.w <= 0.
        || geometry.size.h <= 0.
    {
        return None;
    }

    // Compact surfaces (keyboard card, popup envelope) keep their full size
    // as cache bounds, so animating the subregion inside them never changes
    // the capture key or re-blurs the same backdrop.
    if keeps_full_surface_blur_cache(geometry, bounds) {
        return Some(geometry);
    }

    let xs = ((bounds.loc.x / BLUR_ROI_TILE).floor() * BLUR_ROI_TILE).max(geometry.loc.x);
    let ys = ((bounds.loc.y / BLUR_ROI_TILE).floor() * BLUR_ROI_TILE).max(geometry.loc.y);
    let xe = (((bounds.loc.x + bounds.size.w) / BLUR_ROI_TILE).ceil() * BLUR_ROI_TILE)
        .min(geometry.loc.x + geometry.size.w);
    let ye = (((bounds.loc.y + bounds.size.h) / BLUR_ROI_TILE).ceil() * BLUR_ROI_TILE)
        .min(geometry.loc.y + geometry.size.h);
    if !(xs.is_finite() && ys.is_finite() && xe.is_finite() && ye.is_finite())
        || xe <= xs
        || ye <= ys
    {
        return None;
    }

    Some(Rectangle::new(
        (xs, ys).into(),
        Size::from((xe - xs, ye - ys)),
    ))
}

niri_render_elements! {
    BackgroundEffectElement => {
        FramebufferEffect = FramebufferEffectElement,
        Xray = XrayElement,
        ExtraDamage = ExtraDamage,
    }
}

impl BackgroundEffect {
    pub fn new() -> Self {
        Self {
            targets: Default::default(),
            corner_radius: CornerRadius::default(),
            blur_config: niri_config::Blur::default(),
            options: Options::default(),
        }
    }

    pub fn update_config(&mut self, config: niri_config::Blur) {
        self.blur_config = config;
    }

    pub fn update_render_elements(
        &mut self,
        corner_radius: CornerRadius,
        effect: niri_config::BackgroundEffect,
        has_blur_region: bool,
    ) {
        // If the surface explicitly requests a blur region, default blur to true.
        let blur = if has_blur_region {
            effect.blur != Some(false)
        } else {
            effect.blur == Some(true)
        };

        let mut options = Options {
            blur,
            xray: effect.xray == Some(true),
            noise: effect.noise,
            saturation: effect.saturation,
        };

        // If we have some background effect but xray wasn't explicitly set, default it to true
        // since it's cheaper.
        if options.is_visible() && effect.xray.is_none() {
            options.xray = true;
        }

        self.options = options;
        self.corner_radius = corner_radius;
    }

    pub fn is_visible(&self) -> bool {
        self.options.is_visible()
    }

    pub fn render(
        &mut self,
        ctx: RenderCtx<GlesRenderer>,
        ns: Option<usize>,
        mut params: RenderParams,
        xray_pos: XrayPos,
        push: &mut dyn FnMut(BackgroundEffectElement),
    ) {
        if !self.is_visible() {
            return;
        }

        if let Some(clip) = &mut params.clip {
            clip.1 = self.corner_radius;
        }
        params.fit_clip_radius();

        // Use noise/saturation from options, falling back to blur defaults if blurred, and
        // to no effect if not blurred.
        let blur = self.options.blur && !self.blur_config.off;
        let blur_options = blur.then_some(BlurOptions::from(self.blur_config));
        let noise = if blur { self.blur_config.noise } else { 0. };
        let noise = self.options.noise.unwrap_or(noise) as f32;
        let saturation = if blur {
            self.blur_config.saturation
        } else {
            1.
        };
        let saturation = self.options.saturation.unwrap_or(saturation) as f32;

        let position = self
            .options
            .xray
            .then_some((xray_pos.pos_in_backdrop, xray_pos.zoom));
        let roi_tiles = if !self.options.xray && blur_options.is_some() {
            blur_roi_bounds(&params)
        } else {
            None
        };
        let state = self.targets[ctx.target as usize].get_or_insert_with(|| {
            Box::new(TargetState {
                framebuffer: FramebufferEffect::new(),
                damage: ExtraDamage::new().render(params.draw_bounds()),
                params: params.clone(),
                blur: blur_options,
                xray: position,
                roi: roi_tiles,
                noise,
                saturation,
            })
        });
        // Smithay tracks changes below the effect. Do not invalidate the
        // framebuffer texture for changes to the client's mask or final shader.
        // The scissored blur texture is only valid inside the quantized ROI,
        // so moving to different ROI tiles must recapture.
        let recapture = state.params.geometry != params.geometry
            || state.params.scale != params.scale
            || state.blur != blur_options
            || state.xray.is_some() != position.is_some()
            || state.roi != roi_tiles;
        if recapture {
            state.framebuffer.damage();
            state.blur = blur_options;
        }
        if recapture
            || state.params != params
            || state.xray != position
            || state.noise != noise
            || state.saturation != saturation
        {
            state.damage.damage_all();
            state.damage = state.damage.render(params.draw_bounds());
            state.params = params.clone();
            state.xray = position;
            state.noise = noise;
            state.saturation = saturation;
            state.roi = roi_tiles;
        }

        if self.options.xray {
            let Some(xray) = ctx.xray else {
                return;
            };

            push(state.damage.clone().into());
            xray.render(
                ctx,
                params,
                xray_pos,
                blur,
                noise,
                saturation,
                &mut |elem| push(elem.into()),
            );
        } else {
            // In front-to-back order the extra damage must precede the effect.
            push(state.damage.clone().into());
            let elem = state
                .framebuffer
                .render(ns, params, blur_options, noise, saturation);
            push(elem.into());
        }
    }
}

fn render_params_for_tile(
    geometry: Rectangle<f64, Logical>,
    scale: f64,
    clip_to_geometry: bool,
    block_out: bool,
    blur_region: Option<Arc<Vec<Rectangle<i32, Logical>>>>,
    surface_geo: Rectangle<f64, Logical>,
    surface_anim_scale: Scale<f64>,
) -> Option<RenderParams> {
    // Effects not requested by the surface itself are drawn to match the geometry.
    let mut clip = true;

    let mut effect_geometry = geometry;
    let mut subregion = None;
    if let Some(rects) = blur_region {
        if rects.is_empty() {
            // Surface has a set, but empty blur region.
            return None;
        } else {
            // If the surface itself requests the effects, apply different defaults.
            clip = clip_to_geometry;

            // Use geometry-shaped blur for blocked-out windows to avoid unintentionally
            // leaking any surface shapes. We render those windows as geometry-shaped solid
            // rectangles anyway.
            if block_out {
                clip = true;
            } else {
                let mut surface_geo = surface_geo.upscale(surface_anim_scale);
                surface_geo.loc += geometry.loc;

                subregion = Some(TransformedRegion {
                    rects,
                    scale: surface_anim_scale,
                    offset: surface_geo.loc,
                });

                surface_geo = surface_geo
                    .to_physical_precise_round(scale)
                    .to_logical(scale);
                effect_geometry = surface_geo;
            }
        }
    }

    // This corner radius is reset to self.corner_radius in render().
    let clip = clip.then_some((geometry, CornerRadius::default()));

    // A client-requested blur region without geometry clipping is only visible
    // inside the subregion. Keep the effect element's geometry bounded to it so
    // damage tracking, framebuffer capture, and drawing do not cover the full
    // transparent layer (e.g. a full-screen keyboard surface).
    let effect_geometry = if clip.is_none() {
        if let Some(subregion) = &subregion {
            let bounds = subregion
                .iter()
                .map(|(a, b)| Rectangle::from_extremities(a, b))
                .reduce(|a, b| a.merge(b))?
                .intersection(effect_geometry)?;
            let bounds = bounds.intersection(effect_geometry)?;
            let surface_geometry = effect_geometry;
            // Compact surfaces keep the whole surface as the cached effect
            // geometry; subregion motion inside it then reuses the same blur
            // texture. Only large transparent surfaces shrink to quantized
            // subregion tiles.
            let bounds =
                if blur_roi_enabled() && keeps_full_surface_blur_cache(surface_geometry, bounds) {
                    surface_geometry
                } else if blur_roi_enabled() {
                let x0 = ((bounds.loc.x / BLUR_ROI_TILE).floor() * BLUR_ROI_TILE)
                    .max(surface_geometry.loc.x);
                let y0 = ((bounds.loc.y / BLUR_ROI_TILE).floor() * BLUR_ROI_TILE)
                    .max(surface_geometry.loc.y);
                let x1 = (((bounds.loc.x + bounds.size.w) / BLUR_ROI_TILE).ceil() * BLUR_ROI_TILE)
                    .min(surface_geometry.loc.x + surface_geometry.size.w);
                let y1 = (((bounds.loc.y + bounds.size.h) / BLUR_ROI_TILE).ceil() * BLUR_ROI_TILE)
                    .min(surface_geometry.loc.y + surface_geometry.size.h);
                if x0.is_finite()
                    && y0.is_finite()
                    && x1.is_finite()
                    && y1.is_finite()
                    && x1 > x0
                    && y1 > y0
                {
                    Rectangle::new((x0, y0).into(), Size::from((x1 - x0, y1 - y0)))
                } else {
                    bounds
                }
            } else {
                bounds
            };
            let bounds: Rectangle<i32, smithay::utils::Physical> =
                bounds.to_physical_precise_up(scale);
            let bounds = bounds
                .to_f64()
                .to_logical(scale)
                .intersection(surface_geometry)?;
            bounds
        } else {
            effect_geometry
        }
    } else {
        effect_geometry
    };

    Some(RenderParams {
        geometry: effect_geometry,
        subregion,
        clip,
        scale,
    })
}

/// Per-surface background effect stored in its data map.
struct SurfaceBackgroundEffect(Mutex<BackgroundEffect>);

impl SurfaceBackgroundEffect {
    fn get(states: &SurfaceData) -> &Self {
        states
            .data_map
            .get_or_insert(|| SurfaceBackgroundEffect(Mutex::new(BackgroundEffect::new())))
    }
}

pub fn render_for_tile(
    ctx: RenderCtx<GlesRenderer>,
    ns: Option<usize>,
    geometry: Rectangle<f64, Logical>,
    scale: f64,
    clip_to_geometry: bool,
    surface: &WlSurface,
    surface_off: Point<f64, Logical>,
    surface_anim_scale: Scale<f64>,
    blur_config: niri_config::Blur,
    radius: CornerRadius,
    effect: niri_config::BackgroundEffect,
    should_block_out: bool,
    xray_pos: XrayPos,
    push: &mut dyn FnMut(BackgroundEffectElement),
) {
    with_states(surface, |states| {
        let background_effect = SurfaceBackgroundEffect::get(states);
        let mut background_effect = background_effect.0.lock().unwrap();

        let blur_region = get_cached_blur_region(states);
        let has_blur_region = blur_region.as_ref().is_some_and(|r| !r.is_empty());

        background_effect.update_config(blur_config);
        background_effect.update_render_elements(radius, effect, has_blur_region);

        if !background_effect.is_visible() {
            return;
        }

        let mut surface_geo = surface_geo(states).unwrap_or_default().to_f64();
        surface_geo.loc += surface_off;

        let Some(params) = render_params_for_tile(
            geometry,
            scale,
            clip_to_geometry,
            should_block_out,
            blur_region,
            surface_geo,
            surface_anim_scale,
        ) else {
            return;
        };

        let xray_pos = xray_pos.offset(params.geometry.loc - geometry.loc);
        background_effect.render(ctx, ns, params, xray_pos, push);
    });
}

#[cfg(test)]
mod regression;
