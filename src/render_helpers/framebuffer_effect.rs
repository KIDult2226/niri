use std::cell::RefCell;
use std::sync::{LazyLock, Once};

use glam::{Mat3, Vec2};
use niri_config::CornerRadius;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::{Element, Id, RenderElement};
use smithay::backend::renderer::gles::{
    ffi, Capability, GlesError, GlesFrame, GlesRenderer, GlesTexture, Uniform,
};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Frame as _, FrameContext, Offscreen, Texture as _};
use smithay::gpu_span_location;
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform};

use crate::backend::tty::{TtyFrame, TtyRenderer, TtyRendererError};
use crate::render_helpers::background_effect::{blur_roi_bounds, RenderParams};
use crate::render_helpers::blend::FrameBlendState;
use crate::render_helpers::blur::{blur_roi_enabled, blur_source_roi, Blur, BlurOptions};
use crate::render_helpers::renderer::AsGlesFrame as _;
use crate::render_helpers::screen_rotation::RotationFrame;
use crate::render_helpers::shaders::{mat3_uniform, Shaders};
use crate::utils::region::TransformedRegion;

fn half_res_live_blur(scale: f32) -> bool {
    static OVERRIDE: LazyLock<Option<bool>> =
        LazyLock::new(|| match std::env::var("NIRI_HALF_RES_LIVE_BLUR") {
            Ok(value) if value == "0" => Some(false),
            Ok(value) if value == "1" => Some(true),
            _ => None,
        });
    OVERRIDE.unwrap_or(scale > 1.0)
}

#[derive(Debug)]
pub struct FramebufferEffect {
    id: Id,
    commit: CommitCounter,
}

#[derive(Debug)]
pub struct FramebufferEffectElement {
    id: Id,
    commit: CommitCounter,
    geometry: Rectangle<f64, Logical>,
    clip_geo: Rectangle<f64, Logical>,
    corner_radius: CornerRadius,
    subregion: Option<TransformedRegion>,
    /// Quantized logical output rect of the blur ROI, if scissoring is eligible.
    roi_tiles: Option<Rectangle<f64, Logical>>,
    scale: f32,
    blur_options: Option<BlurOptions>,
    noise: f32,
    saturation: f32,
    pub(super) rotation: Option<RotationFrame>,
}

#[derive(Debug)]
struct Inner {
    framebuffer: Option<GlesTexture>,
    blur: Option<Blur>,
    intermediate: Option<GlesTexture>,
    /// Reusable storage for subregion-filtered damage rects.
    subregion_damage: Vec<Rectangle<i32, Physical>>,
}

impl FramebufferEffect {
    pub fn new() -> Self {
        Self {
            id: Id::new(),
            commit: CommitCounter::default(),
        }
    }

    pub fn damage(&mut self) {
        self.commit.increment();
    }

    pub fn render(
        &self,
        ns: Option<usize>,
        params: RenderParams,
        blur_options: Option<BlurOptions>,
        noise: f32,
        saturation: f32,
    ) -> FramebufferEffectElement {
        let (clip_geo, corner_radius) = params
            .clip
            .unwrap_or((params.geometry, CornerRadius::default()));
        let roi_tiles = blur_roi_bounds(&params);

        let mut id = self.id.clone();
        if let Some(ns) = ns {
            id = id.namespaced(ns);
        }

        FramebufferEffectElement {
            id,
            commit: self.commit,
            geometry: params.geometry,
            clip_geo,
            corner_radius,
            subregion: params.subregion,
            roi_tiles,
            scale: params.scale as f32,
            blur_options,
            noise,
            saturation,
            rotation: None,
        }
    }
}

impl FramebufferEffectElement {
    fn compute_uniforms(
        &self,
        crop: Rectangle<f64, Logical>,
        transform: Transform,
    ) -> [Uniform<'static>; 7] {
        let offset = crop.loc - (self.clip_geo.loc - self.geometry.loc);
        let offset = Vec2::new(offset.x as f32, offset.y as f32);
        let crop_size = Vec2::new(crop.size.w as f32, crop.size.h as f32);
        let clip_size = Vec2::new(self.clip_geo.size.w as f32, self.clip_geo.size.h as f32);

        // Our v_coords are [0, 1] inside crop. We want them to be [0, 1] inside clip_geo.
        let input_to_clip_geo =
            Mat3::from_scale(crop_size / clip_size) * Mat3::from_translation(offset / crop_size);

        // Revert the effect of the texture transform.
        let transform_mat = Mat3::from_translation(Vec2::new(0.5, 0.5))
            * transform.matrix()
            * Mat3::from_translation(Vec2::new(-0.5, -0.5));
        let input_to_clip_geo = input_to_clip_geo * transform_mat;

        let clip_geo_size = (self.clip_geo.size.w as f32, self.clip_geo.size.h as f32);

        [
            Uniform::new("niri_scale", self.scale),
            Uniform::new("geo_size", clip_geo_size),
            Uniform::new("corner_radius", <[f32; 4]>::from(self.corner_radius)),
            mat3_uniform("input_to_geo", input_to_clip_geo),
            Uniform::new("noise", self.noise),
            Uniform::new("saturation", self.saturation),
            Uniform::new("bg_color", [0f32, 0., 0., 0.]),
        ]
    }

    /// ROI in framebuffer texture pixel coordinates for the scissored blur passes.
    ///
    /// Only applies when the full or halved geometry maps exactly to
    /// the texture with Normal output transform and no screen-rotation element.
    /// Otherwise returns None and the blur runs full-size as before.
    fn capture_roi(
        &self,
        dst: Rectangle<i32, Physical>,
        clamped_dst: Rectangle<i32, Physical>,
        transform: Transform,
        texture_size: Size<i32, Buffer>,
    ) -> Option<Rectangle<i32, Buffer>> {
        if !blur_roi_enabled() || self.rotation.is_some() || self.blur_options.is_none() {
            return None;
        }
        let tiles = self.roi_tiles?;
        if transform != Transform::Normal || clamped_dst != dst {
            return None;
        }
        // HALF_RES_LIVE_BLUR halves the blur texture after `size` is computed,
        // and the ROI is only valid for the texture that the blur actually
        // samples. Accept both the full-size and the exact half-size texture;
        // anything else is a genuine geometry/scale mismatch.
        let half_w = dst.size.w / 2;
        let half_h = dst.size.h / 2;
        let full_size = texture_size.w == dst.size.w && texture_size.h == dst.size.h;
        let half_size = texture_size.w == half_w && texture_size.h == half_h;
        if !full_size && !half_size {
            return None;
        }
        let gw = self.geometry.size.w;
        let gh = self.geometry.size.h;
        if !gw.is_finite() || !gh.is_finite() || gw <= 0. || gh <= 0. {
            return None;
        }
        if !tiles.loc.x.is_finite()
            || !tiles.loc.y.is_finite()
            || !tiles.size.w.is_finite()
            || !tiles.size.h.is_finite()
            || tiles.size.w <= 0.
            || tiles.size.h <= 0.
        {
            return None;
        }
        let sx = texture_size.w as f64 / gw;
        let sy = texture_size.h as f64 / gh;
        if !sx.is_finite() || !sy.is_finite() || sx <= 0. || sy <= 0. {
            return None;
        }
        // Pad by 2 physical pixels to cover fraction rounding and the fact
        // draw filtering rounds subregion edges to nearest physical pixels.
        let x0 = ((tiles.loc.x - self.geometry.loc.x) * sx).floor() as i64 - 2;
        let y0 = ((tiles.loc.y - self.geometry.loc.y) * sy).floor() as i64 - 2;
        let x1 = ((tiles.loc.x + tiles.size.w - self.geometry.loc.x) * sx).ceil() as i64 + 2;
        let y1 = ((tiles.loc.y + tiles.size.h - self.geometry.loc.y) * sy).ceil() as i64 + 2;
        let x0 = x0.clamp(0, texture_size.w as i64) as i32;
        let y0 = y0.clamp(0, texture_size.h as i64) as i32;
        let x1 = x1.clamp(0, texture_size.w as i64) as i32;
        let y1 = y1.clamp(0, texture_size.h as i64) as i32;
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some(Rectangle::new(
            Point::new(x0, y0),
            Size::from((x1 - x0, y1 - y0)),
        ))
    }
}

impl Element for FramebufferEffectElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        // We don't use src for drawing but we can use it to figure out how we were cropped.
        let size = self.geometry.size.to_buffer(1., Transform::Normal);
        Rectangle::from_size(size)
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geometry.to_physical_precise_round(scale)
    }

    fn is_framebuffer_effect(&self) -> bool {
        true
    }

    fn framebuffer_effect_padding(&self) -> i32 {
        let Some(options) = self.blur_options else {
            return 0;
        };
        let radius = options.offset * f64::from(options.passes) * f64::from(self.scale);
        (radius.ceil() as i32).saturating_add(2)
    }
}

impl RenderElement<GlesRenderer> for FramebufferEffectElement {
    fn capture_framebuffer(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &UserDataMap,
    ) -> Result<(), GlesError> {
        let _span = tracy_client::span!("FramebufferEffectElement::capture_framebuffer");
        if self
            .rotation
            .as_ref()
            .is_some_and(|r| !r.needs_live_frame())
        {
            return Ok(());
        }
        let location = gpu_span_location!("FramebufferEffectElement::capture_framebuffer");
        frame.with_gpu_span(location, |frame| {
            let output_rect = Rectangle::from_size(frame.output_size());
            let transform = frame.transformation();

            let supports_blit = frame.capabilities().contains(&Capability::Blit);
            let mut guard = frame.renderer();

            let inner = cache
                .get_or_insert::<RefCell<Inner>, _>(|| RefCell::new(Inner::new(guard.as_mut())));
            let mut inner = inner.borrow_mut();
            let inner = &mut *inner;

            inner.intermediate = None;

            if !supports_blit {
                static WARN: Once = Once::new();
                WARN.call_once(|| {
                    warn!("non-xray background effects disabled: renderer does not support framebuffer blitting");
                });
                return Ok(());
            }

            // We want clamp-to-edge behavior for out-of-bounds pixels. However, glBlitFramebuffer
            // seems to skip out-of-bounds pixels, even though my reading of the docs suggests
            // otherwise (we use GL_LINEAR filter). So, clamp dst to the framebuffer bounds
            // ourselves.
            let clamped_dst = match dst.intersection(output_rect) {
                Some(clamped) => clamped,
                None => return Ok(()),
            };
            let full_dst = dst;
            let clamp_scale = clamped_dst.size.to_f64() / dst.size.to_f64();

            let dst = transform.transform_rect_in(clamped_dst, &output_rect.size);

            // Compute size from our geometry and scale.
            //
            // The "correct" size is always dst.size since that's the pixel region we're actually
            // blitting. However, using dst.size causes two undesirable things when zooming out for
            // the overview:
            // 1. dst.size shrinks every frame, causing a texture realloaction for every fb effect
            //    element every frame.
            // 2. The underlying blur visually expands. This is technically correct, since the
            //    underlying contents shrink, but it's not what you visually expect: you expect the
            //    blur to also shrink as the windows zoom out, to give the zooming out effect.
            //
            // Using size computed from geometry and scale solves both of those problems (even
            // though there's a bit of a cost in that zoomed-out elements still blur the entire
            // unzoomed texture size, and even though the blur ends up slightly wrong as there's two
            // layers of texture resampling, up and back down).
            //
            // Here we use src.size rather than geometry directly because src takes into account
            // cropping.
            let size = src
                .size
                .to_logical(1., Transform::Normal)
                .upscale(clamp_scale)
                .to_physical_precise_round(self.scale);
            let size = transform.transform_size(size);

            let mut size = size.to_logical(1).to_buffer(1, Transform::Normal);

            // The outermost down/up pair is also the most expensive one. For broad
            // blurs let the linear framebuffer blit downsample directly to level 1,
            // then let the final composite upscale. Keep all deeper levels at their
            // original sizes so the blur radius doesn't double. Only the intermediate
            // texture changes size: clipping, damage and rotation stay in output pixels.
            // HiDPI defaults this on; NIRI_HALF_RES_LIVE_BLUR=0/1 overrides.
            let mut blur_options = self.blur_options;
            if let Some(options) = &mut blur_options {
                if options.passes >= 3
                    && options.offset >= 1.
                    && size.w >= 8
                    && size.h >= 8
                    && half_res_live_blur(self.scale)
                {
                    size.w /= 2;
                    size.h /= 2;
                    options.passes = options.passes.min(31) - 1;
                }
            }

            // A sliding drawer changes this by a pixel a frame. Reallocating the
            // capture texture plus the blur pyramid (five textures) every frame is
            // the stall. Keep the previous size while the difference stays small;
            // the blit already scales into that texture.
            if let (Some(fb), Some(_)) = (&inner.framebuffer, blur_options) {
                let existing = fb.size();
                let close = |a: i32, b: i32| (a - b).abs() <= 32.min(b / 8);
                if close(existing.w, size.w) && close(existing.h, size.h) {
                    size = existing;
                }
            }

            // Validate ROI against the actual texture, including any size retained above.
            let capture_roi = self.capture_roi(full_dst, clamped_dst, transform, size);
            // Blit only the framebuffer region that the scissored blur will
            // actually sample. Outside this region the reusable texture may
            // contain stale pixels, which the scissored blur never reads.
            let capture_blit_roi = capture_roi
                .zip(blur_options)
                .and_then(|(roi, options)| blur_source_roi(size, options, roi));

            // Recreate framebuffer if needed.
            if inner
                .framebuffer
                .as_ref()
                .is_some_and(|fb| fb.size() != size)
            {
                inner.framebuffer = None;
            }
            let framebuffer = if let Some(fb) = &inner.framebuffer {
                fb
            } else {
                trace!("creating framebuffer texture sized {} × {}", size.w, size.h);
                let renderer = guard.as_mut();
                let texture = renderer.create_buffer(Fourcc::Abgr8888, size)?;
                inner.framebuffer.insert(texture)
            };

            // Grab the persistent blit FBO before mutably borrowing blur for texture prep.
            let reusable_blit_fbo = inner
                .blur
                .as_ref()
                .map(Blur::blit_fbo)
                .filter(|&fbo| fbo != 0);

            // Prepare blur textures.
            let mut blur = Option::zip(inner.blur.as_mut(), blur_options);
            if let Some((b, options)) = &mut blur {
                let renderer = guard.as_mut();
                if let Err(err) = b.prepare_textures(
                    |fourcc, size| renderer.create_buffer(fourcc, size),
                    framebuffer,
                    *options,
                ) {
                    warn!("error preparing blur textures: {err:?}");
                    blur = None;
                }
            }

            // We can't use renderer.with_context() as that will reset the GlesFrame binding that we
            // want to blit from.
            drop(guard);

            // Blit the framebuffer contents.
            frame.with_context(|gl| unsafe {
                while gl.GetError() != ffi::NO_ERROR {}

                let mut current_fbo = 0i32;
                gl.GetIntegerv(ffi::DRAW_FRAMEBUFFER_BINDING, &mut current_fbo as *mut _);

                // Ignore the caller's scissor; the blit has its own texture-space ROI.
                gl.Disable(ffi::SCISSOR_TEST);

                let mut temp_fbo = 0;
                let fbo = if let Some(blit_fbo) = reusable_blit_fbo {
                    blit_fbo
                } else {
                    gl.GenFramebuffers(1, &mut temp_fbo as *mut _);
                    temp_fbo
                };
                gl.BindFramebuffer(ffi::DRAW_FRAMEBUFFER, fbo);

                gl.FramebufferTexture2D(
                    ffi::DRAW_FRAMEBUFFER,
                    ffi::COLOR_ATTACHMENT0,
                    ffi::TEXTURE_2D,
                    framebuffer.tex_id(),
                    0,
                );

                // Keep the full-frame sampling grid. Cropping and rounding the source
                // endpoints shifts every sample when an odd extent is halved.
                let mut old_scissor = [0; 4];
                if let Some(roi) = capture_blit_roi {
                    gl.GetIntegerv(ffi::SCISSOR_BOX, old_scissor.as_mut_ptr());
                    gl.Scissor(roi.loc.x, roi.loc.y, roi.size.w, roi.size.h);
                    gl.Enable(ffi::SCISSOR_TEST);
                }
                gl.BlitFramebuffer(
                    dst.loc.x, dst.loc.y, dst.loc.x + dst.size.w, dst.loc.y + dst.size.h,
                    0, 0, size.w, size.h,
                    ffi::COLOR_BUFFER_BIT,
                    ffi::LINEAR,
                );

                if capture_blit_roi.is_some() {
                    let [x, y, w, h] = old_scissor;
                    gl.Scissor(x, y, w, h);
                }
                // Unbind the captured texture so it is never left pinned to the persistent FBO.
                gl.FramebufferTexture2D(
                    ffi::DRAW_FRAMEBUFFER,
                    ffi::COLOR_ATTACHMENT0,
                    ffi::TEXTURE_2D,
                    0,
                    0,
                );
                // Restore state set by GlesFrame that we just modified.
                gl.BindFramebuffer(ffi::DRAW_FRAMEBUFFER, current_fbo as u32);
                gl.Enable(ffi::SCISSOR_TEST);

                if temp_fbo != 0 {
                    gl.DeleteFramebuffers(1, &mut temp_fbo as *mut _);
                }

                if gl.GetError() != ffi::NO_ERROR {
                    Err(GlesError::BlitError)
                } else {
                    Ok(())
                }
            })??;

            // If blur is off, use the unblurred texture.
            if self.blur_options.is_none() {
                inner.intermediate = Some(framebuffer.clone());
                return Ok(());
            }

            if let Some((blur, options)) = blur {
                let mut guard = frame.renderer();
                let renderer = guard.as_mut();
                match blur.render_with_roi(renderer, framebuffer, options, capture_roi) {
                    Ok(blurred) => inner.intermediate = Some(blurred),
                    Err(err) => {
                        warn!("error rendering blur: {err:?}");
                    }
                }
            }

            Ok(())
        })
    }

    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        if let Some(rotation) = &self.rotation {
            let live = cache
                .and_then(|c| c.get::<RefCell<Inner>>())
                .and_then(|c| c.borrow().intermediate.clone());
            return rotation.draw(frame, self.geometry.size, self.scale, dst, damage, live);
        }

        let Some(cache) = cache else {
            return Ok(());
        };
        let Some(inner) = cache.get::<RefCell<Inner>>() else {
            return Ok(());
        };
        let mut inner = inner.borrow_mut();
        let inner = &mut *inner;

        let Some(texture) = &inner.intermediate else {
            return Ok(());
        };

        // Clamp the same way as in capture_framebuffer().
        let output_rect = Rectangle::from_size(frame.output_size());
        let clamped_dst = match dst.intersection(output_rect) {
            Some(clamped) => clamped,
            None => return Ok(()),
        };
        let clamp_offset = clamped_dst.loc - dst.loc;

        // Filter damage by subregion, reusing the stored Vec to avoid allocation.
        let filtered = &mut inner.subregion_damage;
        filtered.clear();

        if let Some(subregion) = &self.subregion {
            // Convert to subregion coordinates.
            let mut crop = src.to_logical(1., Transform::Normal, &src.size);
            crop.loc += self.geometry.loc;
            subregion.filter_damage(crop, dst, damage, filtered);
        } else {
            filtered.extend(damage.iter());
        };

        // Adjust for clamped dst.
        if clamped_dst != dst {
            let r = Rectangle::new(clamp_offset, clamped_dst.size);
            filtered.retain_mut(|d| {
                if let Some(mut crop) = d.intersection(r) {
                    crop.loc -= clamp_offset;
                    *d = crop;
                    true
                } else {
                    false
                }
            });
        }

        if filtered.is_empty() {
            return Ok(());
        }
        let damage = &filtered[..];

        // Adjust src proportionally to the dst clamping.
        let src_loc = src.loc.to_logical(1., Transform::Normal, &src.size);
        let dst_to_src = src.size / dst.size.to_f64();
        let crop = Rectangle::new(
            src_loc + clamp_offset.to_f64().upscale(dst_to_src).to_logical(1.),
            clamped_dst.size.to_f64().upscale(dst_to_src).to_logical(1.),
        );

        // The sampled framebuffer is already in the frame blend space, even for HDR.
        let transform = frame.transformation();
        let shaders = Shaders::get_from_frame(frame);
        let base;
        let converted;
        let (program, uniforms): (_, &[_]) = if let Some(full) = &shaders.postprocess_and_clip {
            base = self.compute_uniforms(crop, transform);
            if let Some(identity) = &shaders.postprocess_and_clip_identity {
                (Some(identity.clone()), &base)
            } else {
                let program = full.clone();
                converted = base
                    .into_iter()
                    .chain(FrameBlendState::uniforms_for_blend_space(frame))
                    .collect::<Vec<_>>();
                (Some(program), &converted)
            }
        } else {
            (None, &[])
        };

        frame.render_texture_from_to(
            texture,
            Rectangle::from_size(texture.size().to_f64()),
            clamped_dst,
            damage,
            &[],
            // The intermediate texture has the same transform as the frame.
            frame.transformation().invert(),
            1.,
            program.as_ref(),
            uniforms,
        )
    }
}

impl<'render> RenderElement<TtyRenderer<'render>> for FramebufferEffectElement {
    fn capture_framebuffer(
        &self,
        frame: &mut TtyFrame<'_, '_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        cache: &UserDataMap,
    ) -> Result<(), TtyRendererError<'render>> {
        let gles_frame = frame.as_gles_frame();
        RenderElement::<GlesRenderer>::capture_framebuffer(&self, gles_frame, src, dst, cache)?;
        Ok(())
    }

    fn draw(
        &self,
        frame: &mut TtyFrame<'_, '_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), TtyRendererError<'render>> {
        let gles_frame = frame.as_gles_frame();
        RenderElement::<GlesRenderer>::draw(
            &self,
            gles_frame,
            src,
            dst,
            damage,
            opaque_regions,
            cache,
        )?;
        Ok(())
    }
}

impl Inner {
    fn new(renderer: &mut GlesRenderer) -> Self {
        Inner {
            framebuffer: None,
            blur: Blur::new(renderer),
            intermediate: None,
            subregion_damage: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use smithay::backend::renderer::{
        Bind as _, Color32F, ExportMem as _, Frame as _, Renderer as _,
    };

    use super::*;
    use crate::backend::Headless;
    use crate::render_helpers::{copy_framebuffer, create_texture};

    #[test]
    fn egl_live_blur_tracks_changes_after_capture_at_fractional_scale() {
        let mut headless = Headless::new();
        headless.add_renderer().unwrap();
        headless.with_primary_renderer(|renderer| {
            let size = (513, 127).into();
            let full = Rectangle::from_size(size);
            let format = Fourcc::Abgr8888;
            let mut texture = create_texture(renderer, size, format).unwrap();
            let mut target = renderer.bind(&mut texture).unwrap();
            let cache = UserDataMap::new();
            let scale = 2.5;
            let fx = FramebufferEffect::new().render(
                None,
                RenderParams {
                    geometry: full.to_f64().to_logical(scale),
                    scale,
                    clip: None,
                    subregion: None,
                },
                Some(BlurOptions {
                    passes: 3,
                    offset: 3.6,
                }),
                0.,
                1.,
            );

            // Reuse both the framebuffer and the blur chain across a screenshot.
            let samples = [144, 368].map(|edge| {
                let mut frame = renderer
                    .render(&mut target, size, Transform::Normal)
                    .unwrap();
                let left = Rectangle::from_size((edge, size.h).into());
                frame.clear(Color32F::new(0., 0., 1., 1.), &[full]).unwrap();
                frame.clear(Color32F::new(1., 0., 0., 1.), &[left]).unwrap();
                RenderElement::<GlesRenderer>::capture_framebuffer(
                    &fx,
                    &mut frame,
                    fx.src(),
                    full,
                    &cache,
                )
                .unwrap();
                RenderElement::<GlesRenderer>::draw(
                    &fx,
                    &mut frame,
                    fx.src(),
                    full,
                    &[full],
                    &[],
                    Some(&cache),
                )
                .unwrap();
                let _ = frame.finish().unwrap();
                let map = copy_framebuffer(renderer, &target, format).unwrap();
                let pixels = renderer.map_texture(&map).unwrap();
                let red = |x: i32| pixels[((size.h / 2 * size.w + x) * 4) as usize];
                [red(0), red(edge), red(size.w / 2), red(size.w - 1)]
            });
            drop(target);
            for [left, edge, _, right] in samples {
                assert!(left > 250 && right < 5, "wrapped edges: {left}, {right}");
                assert!((80..180).contains(&edge), "missing blur: {edge}");
            }
            assert_eq!(samples.map(|row| row[2]), [0, 255]);
        });
    }

    #[test]
    fn capture_roi_only_applies_to_normal_unclipped_exact_fit() {
        use std::sync::Arc;

        let scale = 3.0;
        let geometry = Rectangle::new((0., 0.).into(), Size::from((1280., 853.)));
        let subregion = Some(TransformedRegion {
            rects: Arc::new(vec![
                Rectangle::new((300, 200).into(), Size::from((90, 60))),
                Rectangle::new((500, 380).into(), Size::from((100, 70))),
            ]),
            scale: Scale::from(1.),
            offset: geometry.loc,
        });
        let params = RenderParams {
            geometry,
            subregion,
            clip: None,
            scale,
        };
        let blur = Some(BlurOptions {
            passes: 3,
            offset: 3.,
        });
        let elem = FramebufferEffect::new().render(None, params.clone(), blur, 0., 1.);
        let dst = geometry.to_physical_precise_round(scale);
        assert_eq!(dst.size, Size::from((3840, 2559)));
        let tex_size: Size<i32, Buffer> = Size::from((3840, 2559));
        // Tiles for [300..600) × [200..450) at 64 logical px are
        // [256..640) × [192..512), scaled 3× and padded 2 physical px.
        let expected = Rectangle::new((766, 574).into(), Size::from((1156, 964)));
        let enabled_expected = blur_roi_enabled().then_some(expected);
        assert_eq!(
            elem.capture_roi(dst, dst, Transform::Normal, tex_size),
            enabled_expected
        );

        // NIRI_HALF_RES_LIVE_BLUR=1 halves the blur texture before capture_roi
        // is called. The ROI must stay in the half-res texture's coordinates.
        let half_tex: Size<i32, Buffer> = Size::from((dst.size.w / 2, dst.size.h / 2));
        let half_expected = Rectangle::new((382, 285).into(), Size::from((580, 485)));
        assert_eq!(
            elem.capture_roi(dst, dst, Transform::Normal, half_tex),
            blur_roi_enabled().then_some(half_expected)
        );

        for transform in [
            Transform::_90,
            Transform::_180,
            Transform::_270,
            Transform::Flipped,
            Transform::Flipped90,
            Transform::Flipped180,
            Transform::Flipped270,
        ] {
            assert!(
                elem.capture_roi(dst, dst, transform, tex_size).is_none(),
                "rotated/flipped transform {transform:?} must fall back"
            );
        }

        let clamped = Rectangle::new(dst.loc, Size::from((dst.size.w - 1, dst.size.h)));
        assert!(
            elem.capture_roi(dst, clamped, Transform::Normal, tex_size)
                .is_none(),
            "partially clamped dst must fall back"
        );
        assert!(
            elem.capture_roi(dst, dst, Transform::Normal, Size::from((3840, 2558)))
                .is_none(),
            "mismatched texture size must fall back"
        );
        assert!(
            elem.capture_roi(
                Rectangle::from_size(Size::from((3840, 2558))),
                Rectangle::from_size(Size::from((3840, 2558))),
                Transform::Normal,
                tex_size,
            )
            .is_none(),
            "fractional geometry scale mismatch must fall back"
        );

        let no_blur = FramebufferEffect::new().render(None, params.clone(), None, 0., 1.);
        assert!(no_blur
            .capture_roi(dst, dst, Transform::Normal, tex_size)
            .is_none());

        let no_subregion = RenderParams {
            subregion: None,
            ..params.clone()
        };
        let no_sub_elem = FramebufferEffect::new().render(None, no_subregion, blur, 0., 1.);
        assert!(no_sub_elem
            .capture_roi(dst, dst, Transform::Normal, tex_size)
            .is_none());

        // An arbitrary/clipped final draw region does not change the captured ROI.
        let clip_rect = Rectangle::new((260.5, 160.25).into(), Size::from((430.75, 340.5)));
        let clipped = RenderParams {
            clip: Some((clip_rect, CornerRadius::default())),
            ..params
        };
        let clipped_elem = FramebufferEffect::new().render(None, clipped, blur, 0., 1.);
        assert_eq!(
            clipped_elem.capture_roi(dst, dst, Transform::Normal, tex_size),
            enabled_expected
        );
    }
}
