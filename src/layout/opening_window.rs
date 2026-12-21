use std::collections::HashMap;
use std::rc::Rc;

use anyhow::Context as _;
use glam::{Mat3, Vec2};
use smithay::backend::renderer::element::utils::{
    Relocate, RelocateRenderElement, RescaleRenderElement,
};
use smithay::backend::renderer::element::{Element as _, Kind, RenderElement};
use smithay::backend::renderer::gles::{GlesRenderer, Uniform};
use smithay::backend::renderer::Texture;
use smithay::utils::{Logical, Point, Rectangle, Scale, Size};

use crate::animation::Animation;
use crate::niri_render_elements;
use crate::render_helpers::offscreen::{OffscreenBuffer, OffscreenData, OffscreenRenderElement};
use crate::render_helpers::shader_element::ShaderRenderElement;
use crate::render_helpers::shaders::{mat3_uniform, ProgramType, Shaders};

#[derive(Debug)]
pub struct OpenAnimation {
    anim: Animation,
    random_seed: f32,
    buffer: OffscreenBuffer,
    origin: Option<Point<f64, Logical>>,
    icon_size: f64,
}

niri_render_elements! {
    OpeningWindowRenderElement => {
        Offscreen = RelocateRenderElement<RescaleRenderElement<OffscreenRenderElement>>,
        Shader = ShaderRenderElement,
    }
}

impl OpenAnimation {
    pub fn new(anim: Animation, origin: Option<Point<f64, Logical>>) -> Self {
        Self::new_with_icon_size(anim, origin, 48.0)
    }

    pub fn new_with_icon_size(
        anim: Animation,
        origin: Option<Point<f64, Logical>>,
        icon_size: f64,
    ) -> Self {
        Self {
            anim,
            random_seed: fastrand::f32(),
            buffer: OffscreenBuffer::default(),
            origin,
            icon_size: if icon_size.is_finite() && icon_size > 0. {
                icon_size
            } else {
                48.0
            },
        }
    }

    pub fn is_done(&self) -> bool {
        self.anim.is_done()
    }

    // We can't depend on view_rect here, because the result of window opening can be snapshot and
    // then rendered elsewhere.
    pub fn render(
        &self,
        renderer: &mut GlesRenderer,
        elements: &[impl RenderElement<GlesRenderer>],
        geo_size: Size<f64, Logical>,
        location: Point<f64, Logical>,
        scale: Scale<f64>,
        alpha: f32,
    ) -> anyhow::Result<(OpeningWindowRenderElement, OffscreenData)> {
        let progress = self.anim.value();
        let clamped_progress = self.anim.clamped_value().clamp(0., 1.);

        let (elem, _sync_point, mut data) = self
            .buffer
            .render(renderer, scale, elements)
            .context("error rendering to offscreen buffer")?;

        if Shaders::get(renderer).program(ProgramType::Open).is_some() {
            // OffscreenBuffer renders with Transform::Normal and the scale that we passed, so we
            // can assume that below.
            let offset = elem.offset();
            let texture = elem.texture();
            let texture_size = elem.logical_size();

            let mut area = Rectangle::new(location + offset, texture_size);

            // Expand the area a bit to allow for more varied effects.
            let mut target_size = area.size.upscale(1.5);
            target_size.w = f64::max(area.size.w + 1000., target_size.w);
            target_size.h = f64::max(area.size.h + 1000., target_size.h);
            let diff = (target_size.to_point() - area.size.to_point()).downscale(2.);
            let diff = diff.to_physical_precise_round(scale).to_logical(scale);
            area.loc -= diff;
            area.size += diff.upscale(2.).to_size();

            let area_loc = Vec2::new(area.loc.x as f32, area.loc.y as f32);
            let area_size = Vec2::new(area.size.w as f32, area.size.h as f32);

            let geo_loc = Vec2::new(location.x as f32, location.y as f32);
            // The shader anchors inside `coords_geo`, and launch origins are
            // recorded in output coordinates, so put the origin in the window's
            // own space before normalizing by the geometry size.
            let window_rect = Rectangle::new(location, geo_size);
            let origin = self
                .origin
                .map(|origin| super::open_morph::window_relative_origin(origin, window_rect))
                .unwrap_or_else(|| geo_size.to_point().downscale(2.));
            let geo_size = Vec2::new(geo_size.w as f32, geo_size.h as f32);
            let origin_normalized =
                Vec2::new(origin.x as f32 / geo_size.x, origin.y as f32 / geo_size.y);

            let input_to_geo = Mat3::from_scale(area_size / geo_size)
                * Mat3::from_translation((area_loc - geo_loc) / area_size);

            let tex_scale = Vec2::new(scale.x as f32, scale.y as f32);
            let tex_loc = Vec2::new(offset.x as f32, offset.y as f32);
            let tex_size = Vec2::new(texture.width() as f32, texture.height() as f32) / tex_scale;

            let geo_to_tex =
                Mat3::from_translation(-tex_loc / tex_size) * Mat3::from_scale(geo_size / tex_size);

            let elem = ShaderRenderElement::new(
                ProgramType::Open,
                area.size,
                None,
                scale.x as f32,
                alpha,
                Rc::new([
                    mat3_uniform("niri_input_to_geo", input_to_geo),
                    Uniform::new("niri_geo_size", geo_size.to_array()),
                    mat3_uniform("niri_geo_to_tex", geo_to_tex),
                    Uniform::new("niri_progress", progress as f32),
                    Uniform::new("niri_clamped_progress", clamped_progress as f32),
                    Uniform::new("niri_random_seed", self.random_seed),
                    Uniform::new("niri_open_origin", origin_normalized.to_array()),
                ]),
                HashMap::from([(String::from("niri_tex"), texture.clone())]),
                Kind::Unspecified,
            )
            .with_location(area.loc);

            // We're drawing the shader, not the offscreen itself.
            data.id = elem.id().clone();

            return Ok((elem.into(), data));
        }

        let (morph_t, bounce_scale) = self.anim.morph_progress();
        let window_rect = Rectangle::new(location, geo_size);
        let genie_available = Shaders::get(renderer).program(ProgramType::Genie).is_some();

        // Outside origins (Dock icons, bar buttons) fold through the genie
        // funnel. It keeps the sheet narrow where it crosses the Dock, while the
        // container transform has already covered most of the window height a
        // couple of frames into a 150 ms transition and spills over the Dock.
        if let super::open_morph::LaunchStyle::Genie(face) =
            super::open_morph::launch_style(window_rect, self.origin, genie_available)
        {
            if let Some(elem) =
                self.render_genie(&elem, location, geo_size, scale, alpha, morph_t, face)
            {
                data.id = elem.id().clone();
                return Ok((elem.into(), data));
            }
        }

        if self.origin.is_some()
            && Shaders::get(renderer)
                .program(ProgramType::OpenMorph)
                .is_some()
        {
            if let Some(elem) = self.render_morph(
                &elem,
                location,
                geo_size,
                scale,
                alpha,
                morph_t,
                bounce_scale,
            ) {
                data.id = elem.id().clone();
                return Ok((elem.into(), data));
            }
        }

        let e = super::open_morph::emphasized(morph_t);
        let elem = elem.with_alpha(morph_t as f32 * alpha);

        let center = self
            .origin
            .map(|origin| origin - location)
            .unwrap_or_else(|| geo_size.to_point().downscale(2.));
        let elem = RescaleRenderElement::from_element(
            elem,
            center.to_physical_precise_round(scale),
            ((0.8 + 0.2 * e) * bounce_scale).max(0.),
        );

        let elem = RelocateRenderElement::from_element(
            elem,
            location.to_physical_precise_round(scale),
            Relocate::Relative,
        );

        Ok((elem.into(), data))
    }

    /// MacOS-style genie: fold the window out of the icon-sized rect at the
    /// launch origin, through the face the origin is displaced along (dock,
    /// desktop edge, bar button). Interior origins use the container transform
    /// instead; see [`super::open_morph::launch_style`].
    fn render_genie(
        &self,
        elem: &OffscreenRenderElement,
        location: Point<f64, Logical>,
        geo_size: Size<f64, Logical>,
        scale: Scale<f64>,
        alpha: f32,
        progress: f64,
        face: super::open_morph::LaunchFace,
    ) -> Option<ShaderRenderElement> {
        let origin = self.origin?;
        let texture = elem.texture();
        let texture_size = elem.logical_size();
        let offset = elem.offset();

        let window = Rectangle::new(location, geo_size);
        let icon_size = self.icon_size;
        let center = origin;
        let target = Rectangle::new(
            Point::from((center.x - icon_size / 2., center.y - icon_size / 2.)),
            Size::from((icon_size, icon_size)),
        );

        let texture_rect = [
            (offset.x / geo_size.w) as f32,
            (offset.y / geo_size.h) as f32,
            (texture_size.w / geo_size.w) as f32,
            (texture_size.h / geo_size.h) as f32,
        ];

        let mut area = window.merge(target);
        let pad = Point::from((
            offset
                .x
                .abs()
                .max((offset.x + texture_size.w - geo_size.w).abs())
                / geo_size.w
                * area.size.w,
            offset
                .y
                .abs()
                .max((offset.y + texture_size.h - geo_size.h).abs())
                / geo_size.h
                * area.size.h,
        ));
        area.loc -= pad;
        area.size.w += 2. * pad.x;
        area.size.h += 2. * pad.y;
        // Match the rasterized quad to the coordinates used by the inverse map.
        let area = area
            .to_physical_precise_up::<f64, i32>(scale.x)
            .to_f64()
            .to_logical(scale.x);

        // Opening runs the funnel in reverse: morph 1 is the icon end, where the
        // mouth swallows the snapshot, and 0 is the settled window.
        let morph = 1. - progress.clamp(0., 1.);
        let fade = super::open_morph::genie_alpha(morph);
        let uniform_rect = |r: Rectangle<f64, Logical>| {
            [
                r.loc.x as f32,
                r.loc.y as f32,
                r.size.w as f32,
                r.size.h as f32,
            ]
        };

        Some(
            ShaderRenderElement::new(
                ProgramType::Genie,
                area.size,
                None,
                scale.x as f32,
                alpha * fade,
                Rc::new([
                    Uniform::new("window_rect", uniform_rect(window)),
                    Uniform::new("target_rect", uniform_rect(target)),
                    Uniform::new("texture_rect", texture_rect),
                    Uniform::new("area_origin", [area.loc.x as f32, area.loc.y as f32]),
                    Uniform::new("edge", face.shader_index()),
                    Uniform::new("morph", morph as f32),
                ]),
                HashMap::from([(String::from("niri_tex"), texture.clone())]),
                Kind::Unspecified,
            )
            .with_location(area.loc),
        )
    }

    /// Stretch the window snapshot from an icon-sized rect at the launch origin
    /// to the window's final rect. This is the container transform that makes a
    /// window visibly grow out of the clicked icon.
    fn render_morph(
        &self,
        elem: &OffscreenRenderElement,
        location: Point<f64, Logical>,
        geo_size: Size<f64, Logical>,
        scale: Scale<f64>,
        alpha: f32,
        progress: f64,
        bounce_scale: f64,
    ) -> Option<ShaderRenderElement> {
        let origin = self.origin?;
        let texture = elem.texture();
        let texture_size = elem.logical_size();
        let offset = elem.offset();

        let window = Rectangle::new(location, geo_size);
        let icon_size = self.icon_size;
        let center = origin;
        let icon = Rectangle::new(
            Point::from((center.x - icon_size / 2., center.y - icon_size / 2.)),
            Size::from((icon_size, icon_size)),
        );

        let p = progress.clamp(0., 1.);
        let current = super::open_morph::morph_rect_with_bounce(icon, window, p, bounce_scale);

        let texture_rect = [
            (offset.x / geo_size.w) as f32,
            (offset.y / geo_size.h) as f32,
            (texture_size.w / geo_size.w) as f32,
            (texture_size.h / geo_size.h) as f32,
        ];

        let mut area = icon.merge(window).merge(current);
        let pad = Point::from((
            offset
                .x
                .abs()
                .max((offset.x + texture_size.w - geo_size.w).abs())
                / geo_size.w
                * area.size.w,
            offset
                .y
                .abs()
                .max((offset.y + texture_size.h - geo_size.h).abs())
                / geo_size.h
                * area.size.h,
        ));
        area.loc -= pad;
        area.size.w += 2. * pad.x;
        area.size.h += 2. * pad.y;
        // Match the rasterized quad to the coordinates used by the inverse map.
        let area = area
            .to_physical_precise_up::<f64, i32>(scale.x)
            .to_f64()
            .to_logical(scale.x);

        // Show the icon-sized frame almost immediately instead of fading the
        // transition in at the window's final size.
        let fade = (p / 0.08).clamp(0., 1.) as f32;
        let corner_radius = super::open_morph::corner_radius(p);
        let uniform_rect = |r: Rectangle<f64, Logical>| {
            [
                r.loc.x as f32,
                r.loc.y as f32,
                r.size.w as f32,
                r.size.h as f32,
            ]
        };

        Some(
            ShaderRenderElement::new(
                ProgramType::OpenMorph,
                area.size,
                None,
                scale.x as f32,
                alpha * fade,
                Rc::new([
                    Uniform::new("window_rect", uniform_rect(window)),
                    Uniform::new("current_rect", uniform_rect(current)),
                    Uniform::new("texture_rect", texture_rect),
                    Uniform::new("area_origin", [area.loc.x as f32, area.loc.y as f32]),
                    Uniform::new("corner_radius", corner_radius),
                ]),
                HashMap::from([(String::from("niri_tex"), texture.clone())]),
                Kind::Unspecified,
            )
            .with_location(area.loc),
        )
    }
}
