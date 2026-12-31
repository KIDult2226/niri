use std::collections::HashMap;
use std::rc::Rc;

use anyhow::Context as _;
use glam::{Mat3, Vec2};
use niri_config::BlockOutFrom;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::utils::{
    Relocate, RelocateRenderElement, RescaleRenderElement,
};
use smithay::backend::renderer::element::{Kind, RenderElement};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture, Uniform};
use smithay::backend::renderer::Texture;
use smithay::utils::{Logical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::compositor::{Blocker, BlockerState};

use super::TouchCloseState;
use crate::animation::Animation;
use crate::niri_render_elements;
use crate::render_helpers::primary_gpu_texture::PrimaryGpuTextureRenderElement;
use crate::render_helpers::shader_element::ShaderRenderElement;
use crate::render_helpers::shaders::{mat3_uniform, ProgramType, Shaders};
use crate::render_helpers::snapshot::RenderSnapshot;
use crate::render_helpers::texture::{TextureBuffer, TextureRenderElement};
use crate::render_helpers::{render_to_encompassing_texture, RenderCtx, RenderTarget};
use crate::utils::transaction::TransactionBlocker;

#[derive(Debug)]
pub struct ClosingWindow {
    /// Contents of the window.
    buffer: TextureBuffer<GlesTexture>,

    /// Contents that are not blocked out, but the background is blocked out.
    ///
    /// If `None` then the background doesn't have any blocked-out surfaces, and normal `buffer`
    /// can be used instead.
    buffer_with_blocked_out_bg: Option<TextureBuffer<GlesTexture>>,

    /// Blocked-out contents and their buffer offset, or `None` when hidden.
    blocked_out_buffer: Option<(TextureBuffer<GlesTexture>, Point<f64, Logical>)>,

    /// Where the window should be blocked out from.
    block_out_from: Option<BlockOutFrom>,

    /// Size of the window geometry.
    geo_size: Size<f64, Logical>,

    /// Position in the workspace.
    pos: Point<f64, Logical>,

    /// How much the texture should be offset.
    buffer_offset: Point<f64, Logical>,

    /// How much the texture with blocked-out bg should be offset.
    buffer_with_blocked_out_bg_offset: Point<f64, Logical>,

    /// The closing animation.
    anim_state: AnimationState,

    /// Snapshot of a live touch-close gesture (progress, pinch flag, finger pivot & offset)
    /// so the closing animation continues seamlessly without flashing or jumping.
    touch_close: TouchCloseState,

    /// Launch point captured when the window opened, in output-local logical coordinates.
    open_origin: Option<Point<f64, Logical>>,

    /// Logical size of the launch icon in pixels.
    icon_size: f64,

    /// Random seed for the shader.
    random_seed: f32,
}

niri_render_elements! {
    ClosingWindowRenderElement => {
        Texture = RelocateRenderElement<RescaleRenderElement<PrimaryGpuTextureRenderElement>>,
        Shader = ShaderRenderElement,
    }
}

#[derive(Debug)]
enum AnimationState {
    Waiting {
        /// Blocker for a transaction before starting the animation.
        blocker: TransactionBlocker,
        anim: Animation,
    },
    Animating(Animation),
}

impl AnimationState {
    pub fn new(blocker: TransactionBlocker, anim: Animation) -> Self {
        if blocker.state() == BlockerState::Pending {
            Self::Waiting { blocker, anim }
        } else {
            // This actually doesn't normally happen because the window is removed only after the
            // closing animation is created. Though, it does happen with disable-transactions debug
            // flag.
            Self::Animating(anim)
        }
    }
}

impl ClosingWindow {
    pub fn new<E: RenderElement<GlesRenderer>>(
        renderer: &mut GlesRenderer,
        snapshot: RenderSnapshot<E, E>,
        scale: Scale<f64>,
        geo_size: Size<f64, Logical>,
        pos: Point<f64, Logical>,
        blocker: TransactionBlocker,
        anim: Animation,
        open_origin: Option<Point<f64, Logical>>,
    ) -> anyhow::Result<Self> {
        Self::new_with_progress(
            renderer,
            snapshot,
            scale,
            geo_size,
            pos,
            blocker,
            anim,
            open_origin,
            TouchCloseState::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_progress<E: RenderElement<GlesRenderer>>(
        renderer: &mut GlesRenderer,
        snapshot: RenderSnapshot<E, E>,
        scale: Scale<f64>,
        geo_size: Size<f64, Logical>,
        pos: Point<f64, Logical>,
        blocker: TransactionBlocker,
        anim: Animation,
        open_origin: Option<Point<f64, Logical>>,
        mut touch_close: TouchCloseState,
    ) -> anyhow::Result<Self> {
        touch_close.progress = touch_close.progress.clamp(0., 0.99);
        let _span = tracy_client::span!("ClosingWindow::new");

        let mut render_to_texture = |elements: Vec<E>| -> anyhow::Result<_> {
            let (texture, _sync_point, geo) = render_to_encompassing_texture(
                renderer,
                scale,
                Transform::Normal,
                Fourcc::Abgr8888,
                &elements,
            )
            .context("error rendering to texture")?;

            let buffer = TextureBuffer::from_texture(
                renderer,
                texture,
                scale,
                Transform::Normal,
                Vec::new(),
            );

            let offset = geo.loc.to_f64().to_logical(scale);

            Ok((buffer, offset))
        };

        let (buffer, buffer_offset) =
            render_to_texture(snapshot.contents).context("error rendering contents")?;
        let (buffer_with_blocked_out_bg, buffer_with_blocked_out_bg_offset) =
            if let Some(contents) = snapshot.contents_with_blocked_out_bg {
                let (buffer, offset) = render_to_texture(contents)
                    .context("error rendering contents with blocked-out bg")?;
                (Some(buffer), offset)
            } else {
                (None, Point::default())
            };
        // Both block-out targets include screencasts.
        let blocked_out_buffer = (!RenderTarget::Screencast.should_hide(snapshot.block_out_from))
            .then(|| render_to_texture(snapshot.blocked_out_contents))
            .transpose()
            .context("error rendering blocked-out contents")?;

        Ok(Self {
            buffer,
            buffer_with_blocked_out_bg,
            blocked_out_buffer,
            block_out_from: snapshot.block_out_from,
            geo_size,
            pos,
            buffer_offset,
            buffer_with_blocked_out_bg_offset,
            anim_state: AnimationState::new(blocker, anim),
            touch_close,
            random_seed: fastrand::f32(),
            open_origin,
            icon_size: 48.0,
        })
    }

    pub fn set_icon_size(&mut self, icon_size: f64) {
        if icon_size.is_finite() && icon_size > 0. {
            self.icon_size = icon_size;
        }
    }

    pub fn advance_animations(&mut self) {
        match &mut self.anim_state {
            AnimationState::Waiting { blocker, anim } => {
                if blocker.state() != BlockerState::Pending {
                    let anim = anim.restarted(self.touch_close.progress, 1., 0.);
                    self.anim_state = AnimationState::Animating(anim);
                }
            }
            AnimationState::Animating(_anim) => (),
        }
    }

    pub fn are_animations_ongoing(&self) -> bool {
        match &self.anim_state {
            AnimationState::Waiting { .. } => true,
            AnimationState::Animating(anim) => !anim.is_done(),
        }
    }

    pub fn render(
        &self,
        ctx: RenderCtx<GlesRenderer>,
        view_rect: Rectangle<f64, Logical>,
        scale: Scale<f64>,
    ) -> Option<ClosingWindowRenderElement> {
        let (buffer, offset) = if ctx.target.should_block_out(self.block_out_from) {
            let (buffer, offset) = self.blocked_out_buffer.as_ref()?;
            (buffer, *offset)
        } else if ctx.target != RenderTarget::Output && self.buffer_with_blocked_out_bg.is_some() {
            (
                self.buffer_with_blocked_out_bg.as_ref().unwrap(),
                self.buffer_with_blocked_out_bg_offset,
            )
        } else {
            (&self.buffer, self.buffer_offset)
        };

        let anim = match &self.anim_state {
            AnimationState::Waiting { .. } => {
                let p = self.touch_close.progress.clamp(0., 1.);
                let (alpha, scale_factor, pivot, extra_offset) = if self.touch_close.pinch && p > 0.
                {
                    (
                        (1. - 0.16 * p * p).clamp(0.84, 1.) as f32,
                        (1. - 0.74 * p).max(0.24),
                        Point::from((
                            self.geo_size.w * self.touch_close.pivot_frac.x,
                            self.geo_size.h * self.touch_close.pivot_frac.y,
                        )),
                        self.touch_close.offset,
                    )
                } else if p > 0. {
                    (
                        (1. - 0.85 * p).max(0.08) as f32,
                        1. - 0.28 * p,
                        self.geo_size.to_point().downscale(2.),
                        Point::from((0., 48. * p)),
                    )
                } else {
                    (
                        1.,
                        1.,
                        self.geo_size.to_point().downscale(2.),
                        Point::from((0., 0.)),
                    )
                };
                let elem = TextureRenderElement::from_texture_buffer(
                    buffer.clone(),
                    Point::from((0., 0.)),
                    alpha,
                    None,
                    None,
                    Kind::Unspecified,
                );

                let elem = PrimaryGpuTextureRenderElement(elem);
                let elem = RescaleRenderElement::from_element(
                    elem,
                    (pivot - offset).to_physical_precise_round(scale),
                    scale_factor,
                );

                let mut location = self.pos + offset + extra_offset;
                location.x -= view_rect.loc.x;
                let elem = RelocateRenderElement::from_element(
                    elem,
                    location.to_physical_precise_round(scale),
                    Relocate::Relative,
                );

                return Some(elem.into());
            }
            AnimationState::Animating(anim) => anim,
        };

        let progress = anim.value();
        let clamped_progress = anim.clamped_value().clamp(0., 1.);

        if self.touch_close.pinch && self.touch_close.progress > 0. {
            let p0 = self.touch_close.progress.clamp(0., 0.99);
            let t = ((clamped_progress - p0) / (1. - p0).max(0.01)).clamp(0., 1.);
            let e = super::open_morph::emphasized(t);
            let start_scale = (1. - 0.74 * p0).max(0.24);
            let end_scale = 0.06;
            let scale_factor = start_scale + (end_scale - start_scale) * e;
            let start_alpha = (1. - 0.16 * p0 * p0).clamp(0.84, 1.);
            let alpha = (start_alpha * (1. - e * e)).clamp(0., 1.) as f32;

            let elem = TextureRenderElement::from_texture_buffer(
                buffer.clone(),
                Point::from((0., 0.)),
                alpha,
                None,
                None,
                Kind::Unspecified,
            );
            let elem = PrimaryGpuTextureRenderElement(elem);
            let pivot = Point::from((
                self.geo_size.w * self.touch_close.pivot_frac.x,
                self.geo_size.h * self.touch_close.pivot_frac.y,
            ));
            let elem = RescaleRenderElement::from_element(
                elem,
                (pivot - offset).to_physical_precise_round(scale),
                scale_factor,
            );

            let mut location = self.pos + offset + self.touch_close.offset;
            location.x -= view_rect.loc.x;
            let elem = RelocateRenderElement::from_element(
                elem,
                location.to_physical_precise_round(scale),
                Relocate::Relative,
            );
            return Some(elem.into());
        }

        if Shaders::get(ctx.renderer)
            .program(ProgramType::Close)
            .is_some()
        {
            let area_loc = Vec2::new(view_rect.loc.x as f32, view_rect.loc.y as f32);
            let area_size = Vec2::new(view_rect.size.w as f32, view_rect.size.h as f32);

            // Round to physical pixels relative to the view position. This is similar to what
            // happens when rendering normal windows.
            let relative = self.pos - view_rect.loc;
            let pos = view_rect.loc + relative.to_physical_precise_round(scale).to_logical(scale);

            let geo_loc = Vec2::new(pos.x as f32, pos.y as f32);
            let geo_size = Vec2::new(self.geo_size.w as f32, self.geo_size.h as f32);

            let input_to_geo = Mat3::from_scale(area_size / geo_size)
                * Mat3::from_translation((area_loc - geo_loc) / area_size);

            let tex_scale = self.buffer.texture_scale();
            let tex_scale = Vec2::new(tex_scale.x as f32, tex_scale.y as f32);
            let tex_loc = Vec2::new(offset.x as f32, offset.y as f32);
            let tex_size = self.buffer.texture().size();
            let tex_size = Vec2::new(tex_size.w as f32, tex_size.h as f32) / tex_scale;

            let geo_to_tex =
                Mat3::from_translation(-tex_loc / tex_size) * Mat3::from_scale(geo_size / tex_size);

            let elem = ShaderRenderElement::new(
                ProgramType::Close,
                view_rect.size,
                None,
                scale.x as f32,
                1.,
                Rc::new([
                    mat3_uniform("niri_input_to_geo", input_to_geo),
                    Uniform::new("niri_geo_size", geo_size.to_array()),
                    mat3_uniform("niri_geo_to_tex", geo_to_tex),
                    Uniform::new("niri_progress", progress as f32),
                    Uniform::new("niri_clamped_progress", clamped_progress as f32),
                    Uniform::new("niri_random_seed", self.random_seed),
                ]),
                HashMap::from([(String::from("niri_tex"), buffer.texture().clone())]),
                Kind::Unspecified,
            )
            .with_location(Point::from((0., 0.)));
            return Some(elem.into());
        }

        let (morph_t, _) = anim.morph_progress();
        if let Some(elem) =
            self.render_origin(ctx.renderer, view_rect, scale, buffer, offset, morph_t)
        {
            return Some(elem.into());
        }

        let e = super::open_morph::emphasized(morph_t);
        let elem = TextureRenderElement::from_texture_buffer(
            buffer.clone(),
            Point::from((0., 0.)),
            (1. - morph_t) as f32,
            None,
            None,
            Kind::Unspecified,
        );

        let elem = PrimaryGpuTextureRenderElement(elem);

        let center = self.geo_size.to_point().downscale(2.);
        let elem = RescaleRenderElement::from_element(
            elem,
            (center - offset).to_physical_precise_round(scale),
            (1. - 0.2 * e).max(0.),
        );

        let mut location = self.pos + offset;
        location.x -= view_rect.loc.x;
        let elem = RelocateRenderElement::from_element(
            elem,
            location.to_physical_precise_round(scale),
            Relocate::Relative,
        );

        Some(elem.into())
    }

    /// Close counterpart of the opening dispatch: an exterior launch origin folds
    /// back through the same genie funnel, an interior one uses the container
    /// transform in reverse.
    fn render_origin(
        &self,
        renderer: &mut GlesRenderer,
        view_rect: Rectangle<f64, Logical>,
        scale: Scale<f64>,
        buffer: &TextureBuffer<GlesTexture>,
        buffer_offset: Point<f64, Logical>,
        progress: f64,
    ) -> Option<ShaderRenderElement> {
        let window = Rectangle::new(self.pos - view_rect.loc, self.geo_size);
        let genie = Shaders::get(renderer).program(ProgramType::Genie).is_some();

        if let super::open_morph::LaunchStyle::Genie(face) =
            super::open_morph::launch_style(window, self.open_origin, genie)
        {
            if let Some(elem) =
                self.render_genie_origin(window, scale, buffer, buffer_offset, progress, face)
            {
                return Some(elem);
            }
        }

        if Shaders::get(renderer)
            .program(ProgramType::OpenMorph)
            .is_some()
        {
            return self.render_morph_origin(window, scale, buffer, buffer_offset, progress);
        }

        None
    }

    /// Fold the closing snapshot back through `face` into the icon at the launch
    /// origin. Mirrors `OpenAnimation::render_genie`: the shape only depends on
    /// `morph`, which runs 0 (window) -> 1 (icon) here and 1 -> 0 when opening.
    fn render_genie_origin(
        &self,
        window: Rectangle<f64, Logical>,
        scale: Scale<f64>,
        buffer: &TextureBuffer<GlesTexture>,
        buffer_offset: Point<f64, Logical>,
        progress: f64,
        face: super::open_morph::LaunchFace,
    ) -> Option<ShaderRenderElement> {
        let origin = self.open_origin?;
        let icon_size = self.icon_size;
        let icon = Rectangle::new(
            Point::from((origin.x - icon_size / 2., origin.y - icon_size / 2.)),
            Size::from((icon_size, icon_size)),
        );

        let texture = buffer.texture();
        let texture_size = buffer.logical_size();
        let texture_rect = [
            (buffer_offset.x / self.geo_size.w) as f32,
            (buffer_offset.y / self.geo_size.h) as f32,
            (texture_size.w / self.geo_size.w) as f32,
            (texture_size.h / self.geo_size.h) as f32,
        ];
        let uniform_rect = |r: Rectangle<f64, Logical>| {
            [
                r.loc.x as f32,
                r.loc.y as f32,
                r.size.w as f32,
                r.size.h as f32,
            ]
        };

        let mut area = window.merge(icon);
        let pad = Point::from((
            buffer_offset
                .x
                .abs()
                .max((buffer_offset.x + texture_size.w - self.geo_size.w).abs())
                / self.geo_size.w
                * area.size.w,
            buffer_offset
                .y
                .abs()
                .max((buffer_offset.y + texture_size.h - self.geo_size.h).abs())
                / self.geo_size.h
                * area.size.h,
        ));
        area.loc -= pad;
        area.size.w += 2. * pad.x;
        area.size.h += 2. * pad.y;
        let area = area
            .to_physical_precise_up::<f64, i32>(scale.x)
            .to_f64()
            .to_logical(scale.x);

        let morph = progress.clamp(0., 1.);
        Some(
            ShaderRenderElement::new(
                ProgramType::Genie,
                area.size,
                None,
                scale.x as f32,
                super::open_morph::genie_alpha(morph),
                Rc::new([
                    Uniform::new("window_rect", uniform_rect(window)),
                    Uniform::new("target_rect", uniform_rect(icon)),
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

    /// Container transform in reverse: stretch the window snapshot back into an
    /// icon-sized rect at the launch origin.
    fn render_morph_origin(
        &self,
        window: Rectangle<f64, Logical>,
        scale: Scale<f64>,
        buffer: &TextureBuffer<GlesTexture>,
        buffer_offset: Point<f64, Logical>,
        progress: f64,
    ) -> Option<ShaderRenderElement> {
        let origin = self.open_origin?;
        let p = progress.clamp(0., 1.);
        let icon_size = self.icon_size;
        let icon = Rectangle::new(
            Point::from((origin.x - icon_size / 2., origin.y - icon_size / 2.)),
            Size::from((icon_size, icon_size)),
        );

        let texture = buffer.texture();
        let texture_size = buffer.logical_size();
        let texture_rect = [
            (buffer_offset.x / self.geo_size.w) as f32,
            (buffer_offset.y / self.geo_size.h) as f32,
            (texture_size.w / self.geo_size.w) as f32,
            (texture_size.h / self.geo_size.h) as f32,
        ];
        let uniform_rect = |r: Rectangle<f64, Logical>| {
            [
                r.loc.x as f32,
                r.loc.y as f32,
                r.size.w as f32,
                r.size.h as f32,
            ]
        };

        // Closing uses the symmetric forward AOSP morph from window -> icon,
        // matching opening's curve, timing, corner radius, and fade.
        let current = super::open_morph::morph_rect_with_bounce(window, icon, p, 1.0);
        let mut area = window.merge(icon).merge(current);
        let pad = Point::from((
            buffer_offset
                .x
                .abs()
                .max((buffer_offset.x + texture_size.w - self.geo_size.w).abs())
                / self.geo_size.w
                * area.size.w,
            buffer_offset
                .y
                .abs()
                .max((buffer_offset.y + texture_size.h - self.geo_size.h).abs())
                / self.geo_size.h
                * area.size.h,
        ));
        area.loc -= pad;
        area.size.w += 2. * pad.x;
        area.size.h += 2. * pad.y;
        let area = area
            .to_physical_precise_up::<f64, i32>(scale.x)
            .to_f64()
            .to_logical(scale.x);
        let alpha = ((1. - p) / 0.08).clamp(0., 1.) as f32;
        let corner_radius = super::open_morph::closing_corner_radius(p);
        Some(
            ShaderRenderElement::new(
                ProgramType::OpenMorph,
                area.size,
                None,
                scale.x as f32,
                alpha,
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
