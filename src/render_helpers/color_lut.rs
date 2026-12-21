use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use anyhow::Context as _;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{
    ffi, GlesError, GlesFrame, GlesRenderer, GlesTexture, Uniform,
};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{
    ContextId, Frame as _, FrameContext as _, Offscreen, Renderer as _,
};
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer, Logical, Physical, Rectangle, Scale, Size, Transform};

use super::renderer::AsGlesFrame as _;
use super::shader_element::ShaderRenderElement;
use super::shaders::ProgramType;
use crate::backend::tty::{TtyFrame, TtyRenderer, TtyRendererError};
use crate::color_lut::ColorLut;

#[derive(Debug, Clone)]
pub struct ColorLutGpu {
    pub texture: GlesTexture,
    pub size: u32,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
}

#[derive(Debug)]
struct ScratchTexture {
    texture: GlesTexture,
    context_id: ContextId<GlesTexture>,
    requested_format: Fourcc,
    size: Size<i32, Buffer>,
}

fn format_is_8bit(format: Fourcc) -> bool {
    matches!(
        format,
        Fourcc::Argb8888 | Fourcc::Abgr8888 | Fourcc::Xrgb8888 | Fourcc::Xbgr8888
    )
}

/// Picks a filterable, FBO-renderable scratch format preserving the scan-out channel
/// precision. The surface format itself cannot be used blindly: e.g. msm's 10-bit SDR
/// scan-out is AR30 (`Argb2101010`), which Smithay's GLES `create_buffer` does not map,
/// while `Abgr2101010` is the equivalent GL `RGB10_A2` texture.
fn scratch_format_candidates(surface_format: Fourcc) -> &'static [Fourcc] {
    match surface_format {
        Fourcc::Argb2101010 | Fourcc::Abgr2101010 | Fourcc::Xrgb2101010 | Fourcc::Xbgr2101010 => {
            &[Fourcc::Abgr2101010, Fourcc::Abgr16161616f, Fourcc::Abgr8888]
        }
        Fourcc::Argb16161616f
        | Fourcc::Abgr16161616f
        | Fourcc::Xrgb16161616f
        | Fourcc::Xbgr16161616f => &[Fourcc::Abgr16161616f, Fourcc::Abgr2101010, Fourcc::Abgr8888],
        _ => &[Fourcc::Abgr8888],
    }
}

#[derive(Debug, Default)]
pub struct ColorLutScratch {
    inner: Option<ScratchTexture>,
}

#[derive(Debug, Default)]
pub struct ColorLutCache {
    loaded_path: Option<String>,
    parsed: Option<ColorLut>,
    gpu: Option<(ContextId<GlesTexture>, ColorLutGpu)>,
}

impl ColorLutCache {
    /// Synchronizes the cache with the requested LUT path and uploads a texture if needed.
    /// Returns true when the effective LUT changed.
    pub fn sync(&mut self, renderer: &mut GlesRenderer, path: Option<&str>) -> bool {
        let mut changed = false;
        let path_changed = match (path, &self.loaded_path) {
            (None, None) => false,
            (Some(a), Some(b)) => a != b,
            _ => true,
        };
        if path_changed {
            self.loaded_path = path.map(str::to_owned);
            self.parsed = None;
            self.gpu = None;
            changed = true;

            if let Some(path) = path {
                match ColorLut::load(std::path::Path::new(path)) {
                    Ok(lut) => self.parsed = Some(lut),
                    Err(err) => warn!("{err:#}"),
                }
            }
        }

        let context_id = renderer.context_id();
        let needs_upload = self.gpu.as_ref().is_none_or(|(id, _)| *id != context_id);
        if needs_upload {
            if let Some(lut) = self.parsed.clone() {
                match upload_color_lut(renderer, &lut) {
                    Ok(gpu) => {
                        self.gpu = Some((context_id, gpu));
                        changed = true;
                    }
                    Err(err) => {
                        warn!("error uploading color LUT: {err:#}");
                        // Avoid retrying the same broken texture every frame.
                        self.parsed = None;
                    }
                }
            }
        }

        changed
    }

    pub fn gpu(&self) -> Option<&ColorLutGpu> {
        self.gpu.as_ref().map(|(_, gpu)| gpu)
    }

    pub fn active_path(&self) -> Option<&str> {
        self.gpu.as_ref().and_then(|_| self.loaded_path.as_deref())
    }
}

fn upload_color_lut(renderer: &mut GlesRenderer, lut: &ColorLut) -> anyhow::Result<ColorLutGpu> {
    let n = lut.size;
    let width = n * n;
    let height = n;
    let size = Size::<i32, Buffer>::from((width as i32, height as i32));

    let texture = match <GlesRenderer as Offscreen<GlesTexture>>::create_buffer(
        renderer,
        Fourcc::Abgr16161616f,
        size,
    ) {
        Ok(texture) => {
            let mut pixels = Vec::with_capacity((width as usize) * (height as usize) * 4);
            for entry in &lut.data {
                pixels.push(f32_to_f16(entry[0]));
                pixels.push(f32_to_f16(entry[1]));
                pixels.push(f32_to_f16(entry[2]));
                pixels.push(0x3c00); // 1.0
            }
            let width_i = width as i32;
            let height_i = height as i32;
            let tex_id = texture.tex_id();
            renderer.with_context(|gl| unsafe {
                gl.BindTexture(ffi::TEXTURE_2D, tex_id);
                gl.TexSubImage2D(
                    ffi::TEXTURE_2D,
                    0,
                    0,
                    0,
                    width_i,
                    height_i,
                    ffi::RGBA,
                    ffi::HALF_FLOAT,
                    pixels.as_ptr() as *const _,
                );
            })?;
            texture
        }
        Err(err) => {
            warn!("16F color LUT texture unavailable ({err:?}); using 8-bit LUT texture");
            let texture = <GlesRenderer as Offscreen<GlesTexture>>::create_buffer(
                renderer,
                Fourcc::Abgr8888,
                size,
            )
            .context("error creating 8-bit LUT texture")?;
            let mut pixels = Vec::with_capacity((width as usize) * (height as usize) * 4);
            for entry in &lut.data {
                pixels.push((entry[0].clamp(0.0, 1.0) * 255.0).round() as u8);
                pixels.push((entry[1].clamp(0.0, 1.0) * 255.0).round() as u8);
                pixels.push((entry[2].clamp(0.0, 1.0) * 255.0).round() as u8);
                pixels.push(255);
            }
            let width_i = width as i32;
            let height_i = height as i32;
            let tex_id = texture.tex_id();
            renderer.with_context(|gl| unsafe {
                gl.BindTexture(ffi::TEXTURE_2D, tex_id);
                gl.TexSubImage2D(
                    ffi::TEXTURE_2D,
                    0,
                    0,
                    0,
                    width_i,
                    height_i,
                    ffi::RGBA,
                    ffi::UNSIGNED_BYTE,
                    pixels.as_ptr() as *const _,
                );
            })?;
            texture
        }
    };

    Ok(ColorLutGpu {
        texture,
        size: n,
        domain_min: lut.domain_min,
        domain_max: lut.domain_max,
    })
}

fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 0x1f {
        return sign | 0x7c00;
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign;
        }
        let mant = (mant | 0x0080_0000) >> (1 - new_exp);
        return sign | ((mant >> 13) as u16);
    }
    sign | ((new_exp as u16) << 10) | ((mant >> 13) as u16)
}

#[derive(Debug)]
pub struct ColorLutElement {
    id: Id,
    commit: CommitCounter,
    area: Rectangle<f64, Logical>,
    format: Fourcc,
    lut_size: f32,
    domain_min: [f32; 3],
    domain_max: [f32; 3],
    lut_texture: GlesTexture,
    scratch: Rc<RefCell<ColorLutScratch>>,
}

impl ColorLutElement {
    pub fn new(
        id: Id,
        commit: CommitCounter,
        area: Rectangle<f64, Logical>,
        format: Fourcc,
        gpu: &ColorLutGpu,
        scratch: Rc<RefCell<ColorLutScratch>>,
    ) -> Self {
        Self {
            id,
            commit,
            area,
            format,
            lut_size: gpu.size as f32,
            domain_min: gpu.domain_min,
            domain_max: gpu.domain_max,
            lut_texture: gpu.texture.clone(),
            scratch,
        }
    }

    fn draw_gles(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        _src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        if damage.is_empty() {
            return Ok(());
        }

        let transform = frame.transformation();
        let output_size = frame.output_size();
        let fb_size = transform.transform_size(output_size);
        let fb_size_buf = fb_size.to_logical(1).to_buffer(1, Transform::Normal);

        let scratch_texture = {
            let mut guard = frame.renderer();
            let renderer = guard.as_mut();
            let context_id = renderer.context_id();
            let mut cache = self.scratch.borrow_mut();
            let needs_new = cache.inner.as_ref().is_none_or(|inner| {
                inner.context_id != context_id
                    || inner.requested_format != self.format
                    || inner.size != fb_size_buf
            });
            if needs_new {
                let mut created = None;
                let mut last_err = None;
                for &candidate in scratch_format_candidates(self.format) {
                    match <GlesRenderer as Offscreen<GlesTexture>>::create_buffer(
                        renderer,
                        candidate,
                        fb_size_buf,
                    ) {
                        Ok(texture) => {
                            created = Some((candidate, texture));
                            break;
                        }
                        Err(err) => last_err = Some((candidate, err)),
                    }
                }
                let (chosen_format, texture) = match created {
                    Some(created) => created,
                    None => {
                        return Err(last_err
                            .map(|(_, err)| err)
                            .unwrap_or(GlesError::UnsupportedPixelFormat(self.format)));
                    }
                };
                if chosen_format == Fourcc::Abgr8888 && !format_is_8bit(self.format) {
                    warn!(
                        "color LUT scratch format {:?} unavailable ({:?}); falling back to 8-bit Abgr8888",
                        self.format, last_err
                    );
                } else {
                    debug!(
                        "color LUT scratch texture created: surface={:?} scratch={:?} size={}x{}",
                        self.format, chosen_format, fb_size_buf.w, fb_size_buf.h
                    );
                }
                cache.inner = Some(ScratchTexture {
                    texture,
                    context_id,
                    requested_format: self.format,
                    size: fb_size_buf,
                });
            }
            cache.inner.as_ref().unwrap().texture.clone()
        };

        let output_rect = Rectangle::from_size(output_size);
        let fb_bounds = Rectangle::from_size(Size::<i32, Physical>::from((fb_size.w, fb_size.h)));
        let blits: Vec<Rectangle<i32, Physical>> = damage
            .iter()
            .filter_map(|rect| {
                let rect = rect.intersection(output_rect)?;
                let rect = transform.transform_rect_in(rect, &output_rect.size);
                rect.intersection(fb_bounds)
            })
            .collect();

        if !blits.is_empty() {
            let scratch_id = scratch_texture.tex_id();
            frame.with_context(|gl| unsafe {
                let mut current_fbo = 0i32;
                gl.GetIntegerv(ffi::DRAW_FRAMEBUFFER_BINDING, &mut current_fbo as *mut _);
                gl.Disable(ffi::SCISSOR_TEST);

                let mut fbo = 0;
                gl.GenFramebuffers(1, &mut fbo as *mut _);
                gl.BindFramebuffer(ffi::DRAW_FRAMEBUFFER, fbo);
                gl.FramebufferTexture2D(
                    ffi::DRAW_FRAMEBUFFER,
                    ffi::COLOR_ATTACHMENT0,
                    ffi::TEXTURE_2D,
                    scratch_id,
                    0,
                );

                for rect in &blits {
                    let x0 = rect.loc.x;
                    let y0 = rect.loc.y;
                    let x1 = x0 + rect.size.w;
                    let y1 = y0 + rect.size.h;
                    gl.BlitFramebuffer(
                        x0,
                        y0,
                        x1,
                        y1,
                        x0,
                        y0,
                        x1,
                        y1,
                        ffi::COLOR_BUFFER_BIT,
                        ffi::NEAREST,
                    );
                }

                gl.BindFramebuffer(ffi::DRAW_FRAMEBUFFER, current_fbo as u32);
                gl.Enable(ffi::SCISSOR_TEST);
                gl.DeleteFramebuffers(1, &fbo);
            })?;
        }

        let mut textures = HashMap::with_capacity(2);
        textures.insert(String::from("tex"), scratch_texture);
        textures.insert(String::from("lut_tex"), self.lut_texture.clone());
        let shader = ShaderRenderElement::new(
            ProgramType::ColorLut,
            self.area.size,
            None,
            1.0,
            1.0,
            Rc::new([
                Uniform::new("lut_size", self.lut_size),
                Uniform::new("lut_domain_min", self.domain_min),
                Uniform::new("lut_domain_max", self.domain_max),
            ]),
            textures,
            Kind::Unspecified,
        );
        RenderElement::<GlesRenderer>::draw(
            &shader,
            frame,
            shader.src(),
            dst,
            damage,
            opaque_regions,
            cache,
        )
    }
}

impl Element for ColorLutElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size(self.area.size.to_buffer(1., Transform::Normal))
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area.to_physical_precise_round(scale)
    }
}

impl RenderElement<GlesRenderer> for ColorLutElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        self.draw_gles(frame, src, dst, damage, opaque_regions, cache)
    }
}

impl<'render> RenderElement<TtyRenderer<'render>> for ColorLutElement {
    fn draw(
        &self,
        frame: &mut TtyFrame<'_, '_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        cache: Option<&UserDataMap>,
    ) -> Result<(), TtyRendererError<'render>> {
        let frame = frame.as_gles_frame();
        self.draw_gles(frame, src, dst, damage, opaque_regions, cache)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use smithay::backend::renderer::{
        Bind as _, Color32F, ExportMem as _, Frame as _, Renderer as _,
    };
    use smithay::utils::Size;

    use super::*;
    use crate::backend::Headless;
    use crate::render_helpers::copy_framebuffer;

    fn swap_lut() -> ColorLut {
        let mut data = Vec::new();
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    data.push([b as f32, g as f32, r as f32]);
                }
            }
        }
        ColorLut {
            size: 2,
            domain_min: [0.0; 3],
            domain_max: [1.0; 3],
            data,
        }
    }

    fn identity_lut(size: u32) -> ColorLut {
        let mut data = Vec::with_capacity((size as usize).pow(3));
        let denom = (size - 1) as f32;
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    data.push([r as f32 / denom, g as f32 / denom, b as f32 / denom]);
                }
            }
        }
        ColorLut {
            size,
            domain_min: [0.0; 3],
            domain_max: [1.0; 3],
            data,
        }
    }

    fn render_test_scene(
        renderer: &mut GlesRenderer,
        transform: Transform,
        gpu: Option<&ColorLutGpu>,
    ) -> Vec<u8> {
        let mode_size = Size::<i32, Physical>::from((64, 32));
        let format = Fourcc::Abgr8888;
        let mut texture = <GlesRenderer as Offscreen<GlesTexture>>::create_buffer(
            renderer,
            format,
            mode_size.to_logical(1).to_buffer(1, Transform::Normal),
        )
        .unwrap();
        let mut target = renderer.bind(&mut texture).unwrap();
        let out_size = transform.transform_size(mode_size);
        let out_rect = Rectangle::from_size(out_size);

        let mut frame = renderer.render(&mut target, mode_size, transform).unwrap();
        let top = Rectangle::new((0, 0).into(), Size::from((out_size.w, out_size.h / 2)));
        let bottom = Rectangle::new(
            (0, out_size.h / 2).into(),
            Size::from((out_size.w, out_size.h / 2)),
        );
        frame
            .clear(Color32F::new(0.2, 0.4, 0.6, 1.0), &[top])
            .unwrap();
        frame
            .clear(Color32F::new(0.9, 0.1, 0.3, 1.0), &[bottom])
            .unwrap();

        if let Some(gpu) = gpu {
            let scratch = Rc::new(RefCell::new(ColorLutScratch::default()));
            let element = ColorLutElement::new(
                Id::new(),
                CommitCounter::from(1),
                Rectangle::from_size(Size::<f64, Logical>::from((
                    out_size.w as f64,
                    out_size.h as f64,
                ))),
                format,
                gpu,
                scratch,
            );
            RenderElement::<GlesRenderer>::draw(
                &element,
                &mut frame,
                element.src(),
                out_rect,
                &[out_rect],
                &[],
                None,
            )
            .unwrap();
        }
        let _ = frame.finish().unwrap();
        let map = copy_framebuffer(renderer, &target, format).unwrap();
        let pixels = renderer.map_texture(&map).unwrap().to_vec();
        pixels
    }

    #[test]
    fn color_lut_identity_matches_scene_for_all_transforms() {
        let mut headless = Headless::new();
        headless.add_renderer().unwrap();
        headless.with_primary_renderer(|renderer| {
            let lut = identity_lut(17);
            let gpu = upload_color_lut(renderer, &lut).unwrap();
            for transform in [
                Transform::Normal,
                Transform::_90,
                Transform::_180,
                Transform::_270,
                Transform::Flipped,
                Transform::Flipped90,
                Transform::Flipped180,
                Transform::Flipped270,
            ] {
                let raw = render_test_scene(renderer, transform, None);
                let filtered = render_test_scene(renderer, transform, Some(&gpu));
                assert_eq!(raw.len(), filtered.len());
                let max_diff = raw
                    .iter()
                    .zip(&filtered)
                    .map(|(&a, &b)| (a as i32 - b as i32).abs())
                    .max()
                    .unwrap();
                assert!(
                    max_diff <= 2,
                    "identity LUT changed pixels under {transform:?}: max diff {max_diff}"
                );
            }
        });
    }

    fn render_mask_for_damage(renderer: &mut GlesRenderer, transform: Transform) -> Vec<u8> {
        let mode_size = Size::<i32, Physical>::from((64, 32));
        let format = Fourcc::Abgr8888;
        let mut texture = <GlesRenderer as Offscreen<GlesTexture>>::create_buffer(
            renderer,
            format,
            mode_size.to_logical(1).to_buffer(1, Transform::Normal),
        )
        .unwrap();
        let mut target = renderer.bind(&mut texture).unwrap();
        let out_size = transform.transform_size(mode_size);
        let out_rect = Rectangle::from_size(out_size);
        let top = Rectangle::new((0, 0).into(), Size::from((out_size.w, out_size.h / 2)));
        let mut frame = renderer.render(&mut target, mode_size, transform).unwrap();
        frame
            .clear(Color32F::new(0.0, 0.0, 0.0, 1.0), &[out_rect])
            .unwrap();
        frame
            .clear(Color32F::new(1.0, 1.0, 1.0, 1.0), &[top])
            .unwrap();
        let _ = frame.finish().unwrap();
        let map = copy_framebuffer(renderer, &target, format).unwrap();
        renderer.map_texture(&map).unwrap().to_vec()
    }

    fn render_solid_scene(
        renderer: &mut GlesRenderer,
        transform: Transform,
        gpu_and_damage: Option<(&ColorLutGpu, Rectangle<i32, Physical>)>,
    ) -> Vec<u8> {
        let mode_size = Size::<i32, Physical>::from((64, 32));
        let format = Fourcc::Abgr8888;
        let mut texture = <GlesRenderer as Offscreen<GlesTexture>>::create_buffer(
            renderer,
            format,
            mode_size.to_logical(1).to_buffer(1, Transform::Normal),
        )
        .unwrap();
        let mut target = renderer.bind(&mut texture).unwrap();
        let out_size = transform.transform_size(mode_size);
        let out_rect = Rectangle::from_size(out_size);
        let mut frame = renderer.render(&mut target, mode_size, transform).unwrap();
        frame
            .clear(Color32F::new(0.2, 0.4, 0.6, 1.0), &[out_rect])
            .unwrap();
        if let Some((gpu, damage)) = gpu_and_damage {
            let element = ColorLutElement::new(
                Id::new(),
                CommitCounter::from(1),
                Rectangle::from_size(Size::<f64, Logical>::from((
                    out_size.w as f64,
                    out_size.h as f64,
                ))),
                format,
                gpu,
                Rc::new(RefCell::new(ColorLutScratch::default())),
            );
            RenderElement::<GlesRenderer>::draw(
                &element,
                &mut frame,
                element.src(),
                out_rect,
                &[damage],
                &[],
                None,
            )
            .unwrap();
        }
        let _ = frame.finish().unwrap();
        let map = copy_framebuffer(renderer, &target, format).unwrap();
        renderer.map_texture(&map).unwrap().to_vec()
    }

    #[test]
    fn color_lut_partial_damage_matches_transform_for_all_transforms() {
        let mut headless = Headless::new();
        headless.add_renderer().unwrap();
        headless.with_primary_renderer(|renderer| {
            let gpu = upload_color_lut(renderer, &swap_lut()).unwrap();
            let mode_size = Size::<i32, Physical>::from((64, 32));
            for transform in [
                Transform::Normal,
                Transform::_90,
                Transform::_180,
                Transform::_270,
                Transform::Flipped,
                Transform::Flipped90,
                Transform::Flipped180,
                Transform::Flipped270,
            ] {
                let out_size = transform.transform_size(mode_size);
                let out_rect = Rectangle::from_size(out_size);
                let top = Rectangle::new(
                    (0, 0).into(),
                    Size::from((out_size.w, out_size.h / 2)),
                );

                let raw = render_solid_scene(renderer, transform, None);
                let full = render_solid_scene(renderer, transform, Some((&gpu, out_rect)));
                let partial = render_solid_scene(renderer, transform, Some((&gpu, top)));
                let mask = render_mask_for_damage(renderer, transform);

                let pixels = (mode_size.w * mode_size.h) as usize;
                let mut inside = 0usize;
                let mut outside = 0usize;
                for i in 0..pixels {
                    let p = i * 4;
                    let expected = if mask[p] > 127 {
                        inside += 1;
                        &full[p..p + 3]
                    } else {
                        outside += 1;
                        &raw[p..p + 3]
                    };
                    for c in 0..3 {
                        assert!(
                            (partial[p + c] as i32 - expected[c] as i32).abs() <= 2,
                            "transform {transform:?}, pixel {i}, channel {c}: partial={:?} expected={:?}",
                            &partial[p..p + 3],
                            expected
                        );
                    }
                }
                assert!(
                    inside > 0 && outside > 0,
                    "transform {transform:?}: mask inside={inside}, outside={outside}"
                );
            }
        });
    }

    fn decode_rgb10_a2_r(bytes: &[u8], pixel_index: usize) -> i32 {
        let i = pixel_index * 4;
        let word = u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        (word & 0x3ff) as i32
    }

    fn render_rgb10_scene(
        renderer: &mut GlesRenderer,
        format: Fourcc,
        element_format: Option<Fourcc>,
        gpu: Option<&ColorLutGpu>,
    ) -> Vec<u8> {
        let size = Size::<i32, Physical>::from((32, 8));
        let mut texture = <GlesRenderer as Offscreen<GlesTexture>>::create_buffer(
            renderer,
            format,
            size.to_logical(1).to_buffer(1, Transform::Normal),
        )
        .unwrap();
        let mut target = renderer.bind(&mut texture).unwrap();
        let element = gpu.map(|gpu| {
            let scratch = Rc::new(RefCell::new(ColorLutScratch::default()));
            ColorLutElement::new(
                Id::new(),
                CommitCounter::from(1),
                Rectangle::from_size(Size::<f64, Logical>::from((32.0, 8.0))),
                element_format.unwrap(),
                gpu,
                scratch,
            )
        });
        let mut frame = renderer
            .render(&mut target, size, Transform::Normal)
            .unwrap();
        let full = Rectangle::from_size(size);
        let left = Rectangle::new((0, 0).into(), Size::from((16, 8)));
        let right = Rectangle::new((16, 0).into(), Size::from((16, 8)));
        frame
            .clear(
                Color32F::new(512.0 / 1023.0, 512.0 / 1023.0, 512.0 / 1023.0, 1.0),
                &[left],
            )
            .unwrap();
        frame
            .clear(
                Color32F::new(515.0 / 1023.0, 515.0 / 1023.0, 515.0 / 1023.0, 1.0),
                &[right],
            )
            .unwrap();
        if let Some(element) = &element {
            RenderElement::<GlesRenderer>::draw(
                element,
                &mut frame,
                element.src(),
                full,
                &[full],
                &[],
                None,
            )
            .unwrap();
        }
        let _ = frame.finish().unwrap();
        let map = copy_framebuffer(renderer, &target, format).unwrap();
        renderer.map_texture(&map).unwrap().to_vec()
    }

    #[test]
    fn color_lut_scratch_preserves_10bit_precision() {
        let mut headless = Headless::new();
        headless.add_renderer().unwrap();
        headless.with_primary_renderer(|renderer| {
      let format = Fourcc::Abgr2101010;
      let identity = identity_lut(17);
      let gpu = upload_color_lut(renderer, &identity).unwrap();
      let raw = render_rgb10_scene(renderer, format, None, None);
      let filtered = render_rgb10_scene(
       renderer,
       format,
       Some(Fourcc::Argb2101010),
       Some(&gpu),
      );
      let left_pixel = 4 * 32 + 8;
      let right_pixel = 4 * 32 + 24;
      let raw_left = decode_rgb10_a2_r(&raw, left_pixel);
      let raw_right = decode_rgb10_a2_r(&raw, right_pixel);
      let filtered_left = decode_rgb10_a2_r(&filtered, left_pixel);
      let filtered_right = decode_rgb10_a2_r(&filtered, right_pixel);
      assert!(
       (raw_left - 512).abs() <= 1 && (raw_right - 515).abs() <= 1,
       "fixture raw codes: left={raw_left} right={raw_right}"
      );
      assert!(
       (filtered_left - raw_left).abs() <= 2,
       "left code changed: raw={raw_left} filtered={filtered_left}"
      );
      assert!(
       (filtered_right - raw_right).abs() <= 2,
       "right code changed: raw={raw_right} filtered={filtered_right}"
      );
      assert!(
       (filtered_right - filtered_left).abs() >= 2,
       "10-bit codes collapsed (8-bit scratch?): raw={raw_left}/{raw_right} filtered={filtered_left}/{filtered_right}"
      );
     });
    }

    #[test]
    fn color_lut_partial_damage_only_changes_damaged_region() {
        let mut headless = Headless::new();
        headless.add_renderer().unwrap();
        headless.with_primary_renderer(|renderer| {
            let size = Size::<i32, Physical>::from((64, 64));
            let format = Fourcc::Abgr8888;
            let mut texture = <GlesRenderer as Offscreen<GlesTexture>>::create_buffer(
                renderer,
                format,
                size.to_logical(1).to_buffer(1, Transform::Normal),
            )
            .unwrap();
            let mut target = renderer.bind(&mut texture).unwrap();
            let lut = swap_lut();
            let gpu = upload_color_lut(renderer, &lut).unwrap();
            let element = ColorLutElement::new(
                Id::new(),
                CommitCounter::from(1),
                Rectangle::from_size(Size::<f64, Logical>::from((64.0, 64.0))),
                format,
                &gpu,
                Rc::new(RefCell::new(ColorLutScratch::default())),
            );

            let mut frame = renderer
                .render(&mut target, size, Transform::Normal)
                .unwrap();
            let full = Rectangle::from_size(size);
            let top = Rectangle::new((0, 0).into(), Size::from((64, 32)));
            frame
                .clear(Color32F::new(0.2, 0.4, 0.6, 1.0), &[full])
                .unwrap();
            RenderElement::<GlesRenderer>::draw(
                &element,
                &mut frame,
                element.src(),
                full,
                &[top],
                &[],
                None,
            )
            .unwrap();
            let _ = frame.finish().unwrap();

            let map = copy_framebuffer(renderer, &target, format).unwrap();
            let pixels = renderer.map_texture(&map).unwrap();
            let pixel = |x: usize, y: usize| {
                let i = (y * 64 + x) * 4;
                [pixels[i], pixels[i + 1], pixels[i + 2]]
            };
            let filtered = pixel(32, 16);
            let untouched = pixel(32, 48);
            assert!(
                (filtered[0] as i32 - 153).abs() <= 2,
                "filtered={filtered:?}"
            );
            assert!(
                (filtered[1] as i32 - 102).abs() <= 2,
                "filtered={filtered:?}"
            );
            assert!(
                (filtered[2] as i32 - 51).abs() <= 2,
                "filtered={filtered:?}"
            );
            assert!(
                (untouched[0] as i32 - 51).abs() <= 2,
                "untouched={untouched:?}"
            );
            assert!(
                (untouched[1] as i32 - 102).abs() <= 2,
                "untouched={untouched:?}"
            );
            assert!(
                (untouched[2] as i32 - 153).abs() <= 2,
                "untouched={untouched:?}"
            );
        });
    }

    #[test]
    fn color_lut_element_maps_composited_pixels() {
        let mut headless = Headless::new();
        headless.add_renderer().unwrap();
        headless.with_primary_renderer(|renderer| {
            let size = Size::<i32, Physical>::from((64, 64));
            let format = Fourcc::Abgr8888;
            let mut texture = <GlesRenderer as Offscreen<GlesTexture>>::create_buffer(
                renderer,
                format,
                size.to_logical(1).to_buffer(1, Transform::Normal),
            )
            .unwrap();
            let mut target = renderer.bind(&mut texture).unwrap();

            let lut = swap_lut();
            let gpu = upload_color_lut(renderer, &lut).unwrap();
            let scratch = Rc::new(RefCell::new(ColorLutScratch::default()));
            let element = ColorLutElement::new(
                Id::new(),
                CommitCounter::from(1),
                Rectangle::from_size(Size::<f64, Logical>::from((64.0, 64.0))),
                format,
                &gpu,
                scratch,
            );

            let mut frame = renderer
                .render(&mut target, size, Transform::Normal)
                .unwrap();
            let rects = [
                Rectangle::from_size(Size::from((64, 32))),
                Rectangle::new((0, 32).into(), Size::from((64, 32))),
            ];
            frame
                .clear(Color32F::new(0.2, 0.4, 0.6, 1.0), &[rects[0]])
                .unwrap();
            frame
                .clear(Color32F::new(1.0, 0.0, 0.0, 1.0), &[rects[1]])
                .unwrap();
            let full = Rectangle::from_size(size);
            RenderElement::<GlesRenderer>::draw(
                &element,
                &mut frame,
                element.src(),
                full,
                &[full],
                &[],
                None,
            )
            .unwrap();
            let _ = frame.finish().unwrap();

            let map = copy_framebuffer(renderer, &target, format).unwrap();
            let pixels = renderer.map_texture(&map).unwrap();
            let pixel = |x: usize, y: usize| {
                let i = (y * 64 + x) * 4;
                [pixels[i], pixels[i + 1], pixels[i + 2]]
            };
            let top = pixel(32, 16);
            let bottom = pixel(32, 48);
            assert!((top[0] as i32 - 153).abs() <= 2, "top={top:?}");
            assert!((top[1] as i32 - 102).abs() <= 2, "top={top:?}");
            assert!((top[2] as i32 - 51).abs() <= 2, "top={top:?}");
            assert!((bottom[0] as i32 - 0).abs() <= 2, "bottom={bottom:?}");
            assert!((bottom[1] as i32 - 0).abs() <= 2, "bottom={bottom:?}");
            assert!((bottom[2] as i32 - 255).abs() <= 2, "bottom={bottom:?}");
        });
    }
}
