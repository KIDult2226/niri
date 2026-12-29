use std::cmp::max;
use std::iter::{once, zip};
use std::rc::Rc;
use std::sync::LazyLock;

use anyhow::{ensure, Context as _};
use smithay::backend::allocator::Fourcc;
use smithay::backend::egl::get_proc_address;
use smithay::backend::renderer::gles::{ffi, link_program, GlesError, GlesRenderer, GlesTexture};
use smithay::backend::renderer::{ContextId, Renderer as _, Texture as _};
use smithay::gpu_span_location;
use smithay::utils::{Buffer, Rectangle, Size};

/// Logical output pixels per quantized blur ROI tile.
///
/// The grid is fixed in output coordinates so small layer moves within the same
/// tiles can reuse the previously rendered pixels. Power of two keeps the
/// logical tile edges exact in f64.
pub(crate) const BLUR_ROI_TILE: f64 = 64.0;

/// Opt-out switch for A/B testing (`NIRI_BLUR_ROI=0` restores full passes).
pub(crate) fn blur_roi_enabled() -> bool {
    static ENABLED: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("NIRI_BLUR_ROI").is_none_or(|v| v != "0"));
    *ENABLED
}

#[derive(Debug, Clone, PartialEq)]
struct BlurPassScissors {
    /// Scissor for each down pass, in execution order (destination levels 1..=passes).
    down: Vec<Rectangle<i32, Buffer>>,
    /// Scissor for each up pass, in execution order (destination levels passes-1..=0).
    up: Vec<Rectangle<i32, Buffer>>,
}

fn map_axis_1d(
    dst_start: i32,
    dst_end: i32,
    src_size: i32,
    dst_size: i32,
    delta_texels: f64,
) -> Option<(i32, i32)> {
    if dst_start >= dst_end || src_size <= 0 || dst_size <= 0 || !delta_texels.is_finite() {
        return None;
    }

    // Pixel centers in source texel coordinates (texel i is centered at i).
    let min = (dst_start as f64 + 0.5) * src_size as f64 / dst_size as f64 - 0.5 - delta_texels;
    let max = (dst_end as f64 - 0.5) * src_size as f64 / dst_size as f64 - 0.5 + delta_texels;

    // Bilinear taps use floor(coord) and floor(coord)+1. Keep a one-texel guard
    // for floating point/u32->f32 uniform rounding on either side.
    let lo = (min.floor() as i64 - 1).clamp(0, (src_size - 1) as i64) as i32;
    let hi = (max.floor() as i64 + 2).clamp(1, src_size as i64) as i32;
    if lo >= hi {
        // Degenerate interval: conservatively use the full axis.
        Some((0, src_size))
    } else {
        Some((lo, hi))
    }
}

fn map_rect_to_source(
    rect: Rectangle<i32, Buffer>,
    src_size: (i32, i32),
    dst_size: (i32, i32),
    delta: (f64, f64),
) -> Option<Rectangle<i32, Buffer>> {
    let (x0, x1) = map_axis_1d(
        rect.loc.x,
        rect.loc.x + rect.size.w,
        src_size.0,
        dst_size.0,
        delta.0,
    )?;
    let (y0, y1) = map_axis_1d(
        rect.loc.y,
        rect.loc.y + rect.size.h,
        src_size.1,
        dst_size.1,
        delta.1,
    )?;
    Some(Rectangle::new(
        (x0, y0).into(),
        Size::from((x1 - x0, y1 - y0)),
    ))
}

fn union_rect(a: Rectangle<i32, Buffer>, b: Rectangle<i32, Buffer>) -> Rectangle<i32, Buffer> {
    let x0 = a.loc.x.min(b.loc.x);
    let y0 = a.loc.y.min(b.loc.y);
    let x1 = (a.loc.x + a.size.w).max(b.loc.x + b.size.w);
    let y1 = (a.loc.y + a.size.h).max(b.loc.y + b.size.h);
    Rectangle::new((x0, y0).into(), Size::from((x1 - x0, y1 - y0)))
}

/// Propagates a desired valid output region (level 0) through the existing
/// full-size downsample/upsample pyramid. Only destination pixels needed for
/// the ROI are written by each pass; all sizes and sample coordinates stay
/// identical to the full-surface path, so pixels inside `roi` match exactly.
fn compute_scissors(
    levels: &[(i32, i32)],
    offset: f64,
    roi: Rectangle<i32, Buffer>,
) -> Option<BlurPassScissors> {
    let passes = levels.len().checked_sub(1)?;
    if passes == 0
        || !offset.is_finite()
        || offset < 0.
        || levels.iter().any(|&(w, h)| w <= 0 || h <= 0)
    {
        return None;
    }

    let level0: Rectangle<i32, Buffer> = Rectangle::from_size(Size::from(levels[0]));
    let roi0 = roi.intersection(level0)?;
    if roi0.size.w <= 0 || roi0.size.h <= 0 {
        return None;
    }

    // Source region needed at each level for the up chain to produce roi0.
    let mut up_needed = vec![roi0; levels.len()];
    for i in 0..passes {
        // Up pass writes level i sampling what is needed from source level i+1.
        up_needed[i + 1] =
            map_rect_to_source(up_needed[i], levels[i + 1], levels[i], (offset, offset))?;
    }

    // Down chain must compute U[i] for up plus source texels needed by the
    // next down pass. Level 0 is the full captured framebuffer; only levels
    // 1..=passes are written by down passes.
    let mut down_needed = vec![roi0; levels.len()];
    down_needed[passes] = up_needed[passes];
    for i in (1..passes).rev() {
        let src = levels[i];
        let dst = levels[i + 1];
        let dx = offset * src.0 as f64 / (2.0 * dst.0 as f64);
        let dy = offset * src.1 as f64 / (2.0 * dst.1 as f64);
        let needed = map_rect_to_source(down_needed[i + 1], src, dst, (dx, dy))?;
        down_needed[i] = union_rect(up_needed[i], needed);
    }

    let down = (1..=passes).map(|i| down_needed[i]).collect();
    let up = (0..passes).rev().map(|i| up_needed[i]).collect();
    Some(BlurPassScissors { down, up })
}

/// Level-0 (captured framebuffer) region needed to produce `roi` in the
/// scissored blur chain. Covers every source texel read by the first down pass
/// (including bilinear taps), so the framebuffer capture can blit only this
/// region instead of the full output.
pub(crate) fn blur_source_roi(
    base_size: Size<i32, Buffer>,
    options: BlurOptions,
    roi: Rectangle<i32, Buffer>,
) -> Option<Rectangle<i32, Buffer>> {
    let passes = options.passes.clamp(1, 31) as usize;
    if base_size.w <= 0 || base_size.h <= 0 {
        return None;
    }
    let mut levels = Vec::with_capacity(passes + 1);
    let (mut w, mut h) = (base_size.w, base_size.h);
    for _ in 0..=passes {
        levels.push((w, h));
        w = max(1, w / 2);
        h = max(1, h / 2);
    }
    let scissors = compute_scissors(&levels, options.offset, roi)?;
    let dest = scissors.down.first()?;
    let (w0, h0) = levels[0];
    let (w1, h1) = levels[1];
    if w1 <= 0 || h1 <= 0 {
        return None;
    }
    let axis = |start: i32, end: i32, src: i32, dst: i32| -> Option<(i32, i32)> {
        if end <= start || src <= 0 || dst <= 0 {
            return None;
        }
        let scale = src as f64 / dst as f64;
        let offset = 0.5 * options.offset * scale;
        let lo = (start as f64 * scale - 0.5 - offset).floor() as i64 - 2;
        let hi = ((end as f64 * scale - 0.5 + offset).floor() as i64) + 3;
        let lo = lo.clamp(0, (src - 1) as i64) as i32;
        let hi = hi.clamp(1, src as i64) as i32;
        (lo < hi).then_some((lo, hi))
    };
    let (x0, x1) = axis(
        dest.loc.x,
        dest.loc.x + dest.size.w,
        w0,
        w1,
    )?;
    let (y0, y1) = axis(
        dest.loc.y,
        dest.loc.y + dest.size.h,
        h0,
        h1,
    )?;
    Some(Rectangle::new(
        (x0, y0).into(),
        Size::from((x1 - x0, y1 - y0)),
    ))
}

use crate::render_helpers::shaders::Shaders;

#[derive(Debug)]
pub struct Blur {
    program: BlurProgram,
    /// Context ID of the renderer that created the program and the textures.
    renderer_context_id: ContextId<GlesTexture>,
    /// Output texture followed by intermediate textures, large to small.
    ///
    /// Created lazily and stored here to avoid recreating blur textures frequently.
    textures: Vec<GlesTexture>,
    /// Reused across passes. Zero until the first render on this context.
    fbo: u32,
    vbo: u32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct BlurOptions {
    pub passes: u8,
    pub offset: f64,
}

impl From<niri_config::Blur> for BlurOptions {
    fn from(config: niri_config::Blur) -> Self {
        Self {
            passes: config.passes,
            offset: config.offset,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BlurProgram(Rc<BlurProgramInner>);

#[derive(Debug)]
struct BlurProgramInner {
    down: BlurProgramInternal,
    up: BlurProgramInternal,
}

#[derive(Debug)]
struct BlurProgramInternal {
    program: ffi::types::GLuint,
    uniform_tex: ffi::types::GLint,
    uniform_half_pixel: ffi::types::GLint,
    uniform_offset: ffi::types::GLint,
    attrib_vert: ffi::types::GLint,
}

unsafe fn compile_program(gl: &ffi::Gles2, src: &str) -> Result<BlurProgramInternal, GlesError> {
    let program = unsafe { link_program(gl, include_str!("shaders/blur.vert"), src)? };

    let vert = c"vert";
    let tex = c"tex";
    let half_pixel = c"half_pixel";
    let offset = c"offset";

    Ok(BlurProgramInternal {
        program,
        uniform_tex: gl.GetUniformLocation(program, tex.as_ptr()),
        uniform_half_pixel: gl.GetUniformLocation(program, half_pixel.as_ptr()),
        uniform_offset: gl.GetUniformLocation(program, offset.as_ptr()),
        attrib_vert: gl.GetAttribLocation(program, vert.as_ptr()),
    })
}

impl BlurProgram {
    pub fn compile(renderer: &mut GlesRenderer) -> anyhow::Result<Self> {
        renderer
            .with_context(move |gl| unsafe {
                let down = compile_program(gl, include_str!("shaders/blur_down.frag"))
                    .context("error compiling blur_down shader")?;
                let up = compile_program(gl, include_str!("shaders/blur_up.frag"))
                    .context("error compiling blur_up shader")?;
                Ok(Self(Rc::new(BlurProgramInner { down, up })))
            })
            .context("error making GL context current")?
    }

    pub fn destroy(self, renderer: &mut GlesRenderer) -> Result<(), GlesError> {
        renderer.with_context(move |gl| unsafe {
            gl.DeleteProgram(self.0.down.program);
            gl.DeleteProgram(self.0.up.program);
        })
    }
}

fn invalidate_color_attachment() {
    type Invalidate = unsafe extern "C" fn(ffi::types::GLenum, i32, *const ffi::types::GLenum);
    static FP: std::sync::OnceLock<Option<Invalidate>> = std::sync::OnceLock::new();
    let fp = FP.get_or_init(|| {
        for name in ["glInvalidateFramebuffer", "glDiscardFramebufferEXT"] {
            let ptr = unsafe { get_proc_address(name) };
            if !ptr.is_null() {
                return Some(unsafe { std::mem::transmute(ptr) });
            }
        }
        None
    });
    if let Some(fp) = *fp {
        let attachment = ffi::COLOR_ATTACHMENT0;
        unsafe { fp(ffi::FRAMEBUFFER, 1, &attachment) };
    }
}

impl Blur {
    pub fn new(renderer: &mut GlesRenderer) -> Option<Self> {
        let program = Shaders::get(renderer).blur.clone()?;
        Some(Self {
            program,
            renderer_context_id: renderer.context_id(),
            textures: Vec::new(),
            fbo: 0,
            vbo: 0,
        })
    }

    pub fn context_id(&self) -> ContextId<GlesTexture> {
        self.renderer_context_id.clone()
    }

    /// One FBO and one static quad for every down/up pass. Creating them per frame
    /// showed up as five texture rebuilds plus driver allocation on a sliding drawer.
    fn ensure_draw_objects(&mut self, gl: &ffi::Gles2) {
        unsafe {
            if self.fbo == 0 {
                gl.GenFramebuffers(1, &mut self.fbo);
            }
            if self.vbo == 0 {
                let vertices: [f32; 12] =
                    [0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0];
                gl.GenBuffers(1, &mut self.vbo);
                gl.BindBuffer(ffi::ARRAY_BUFFER, self.vbo);
                gl.BufferData(
                    ffi::ARRAY_BUFFER,
                    (vertices.len() * std::mem::size_of::<f32>()) as isize,
                    vertices.as_ptr().cast(),
                    ffi::STATIC_DRAW,
                );
                gl.BindBuffer(ffi::ARRAY_BUFFER, 0);
            }
        }
    }

    pub fn prepare_textures(
        &mut self,
        mut create_texture: impl FnMut(Fourcc, Size<i32, Buffer>) -> Result<GlesTexture, GlesError>,
        source: &GlesTexture,
        options: BlurOptions,
    ) -> anyhow::Result<()> {
        let _span = tracy_client::span!("Blur::prepare_textures");

        let passes = options.passes.clamp(1, 31) as usize;
        let size = source.size();

        if let Some(output) = self.textures.first_mut() {
            let old_size = output.size();
            if old_size != size {
                trace!(
                    "recreating textures: output size changed from {} × {} to {} × {}",
                    old_size.w,
                    old_size.h,
                    size.w,
                    size.h
                );
                self.textures.clear();
            } else if !output.is_unique_reference() {
                debug!("recreating textures: not unique",);
                // We only need to recreate the output texture here, but this case shouldn't really
                // happen anyway, and this is simpler.
                self.textures.clear();
            }
        }

        // Create any missing textures.
        let mut w = size.w;
        let mut h = size.h;
        for i in 0..=passes {
            let size = Size::new(w, h);
            w = max(1, w / 2);
            h = max(1, h / 2);

            if self.textures.len() > i {
                // This texture already exists.
                continue;
            }

            // debug!("creating texture for step {i} sized {w} × {h}");

            let texture: GlesTexture =
                create_texture(Fourcc::Abgr8888, size).context("error creating texture")?;
            self.textures.push(texture);
        }

        // Drop any no longer needed textures.
        self.textures.drain(passes + 1..);

        Ok(())
    }

    pub fn render(
        &mut self,
        renderer: &mut GlesRenderer,
        source: &GlesTexture,
        options: BlurOptions,
    ) -> anyhow::Result<GlesTexture> {
        self.render_with_roi(renderer, source, options, None)
    }

    pub(crate) fn render_with_roi(
        &mut self,
        renderer: &mut GlesRenderer,
        source: &GlesTexture,
        options: BlurOptions,
        roi: Option<Rectangle<i32, Buffer>>,
    ) -> anyhow::Result<GlesTexture> {
        let _span = tracy_client::span!("Blur::render");
        trace!("rendering blur");

        ensure!(
            renderer.context_id() == self.renderer_context_id,
            "wrong renderer"
        );

        let passes = options.passes.clamp(1, 31) as usize;
        let size = source.size();

        ensure!(
            self.textures.len() == passes + 1,
            "wrong textures len: expected {}, got {}",
            passes + 1,
            self.textures.len()
        );

        let output = &mut self.textures[0];
        ensure!(
            output.size() == size,
            "wrong output texture size: expected {size:?}, got {:?}",
            output.size()
        );

        ensure!(
            output.is_unique_reference(),
            "output texture has a non-unique reference"
        );

        let scissors = roi.and_then(|roi| {
            let levels: Vec<(i32, i32)> = self
                .textures
                .iter()
                .map(|texture| {
                    let size = texture.size();
                    (size.w, size.h)
                })
                .collect();
            compute_scissors(&levels, options.offset, roi)
        });

        renderer.with_profiled_context(gpu_span_location!("Blur::render"), |gl| unsafe {
            while gl.GetError() != ffi::NO_ERROR {}

            gl.Disable(ffi::BLEND);
            gl.Disable(ffi::SCISSOR_TEST);

            gl.ActiveTexture(ffi::TEXTURE0);

            self.ensure_draw_objects(gl);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, self.fbo);
            gl.BindBuffer(ffi::ARRAY_BUFFER, self.vbo);

            let program = &self.program.0.down;
            gl.UseProgram(program.program);
            gl.Uniform1i(program.uniform_tex, 0);
            gl.Uniform1f(program.uniform_offset, options.offset as f32);
            gl.EnableVertexAttribArray(program.attrib_vert as u32);
            gl.VertexAttribPointer(
                program.attrib_vert as u32,
                2,
                ffi::FLOAT,
                ffi::FALSE,
                0,
                std::ptr::null(),
            );

            let src = once(source).chain(&self.textures[1..]);
            let dst = &self.textures[1..];
            for (k, (src, dst)) in zip(src, dst).enumerate() {
                let dst_size = dst.size();
                let w = dst_size.w;
                let h = dst_size.h;
                gl.Viewport(0, 0, w, h);
                if let Some(scissors) = scissors.as_ref() {
                    let r = &scissors.down[k];
                    gl.Enable(ffi::SCISSOR_TEST);
                    gl.Scissor(r.loc.x, r.loc.y, r.size.w, r.size.h);
                }

                // During downsampling, half_pixel is half of the destination pixel.
                gl.Uniform2f(program.uniform_half_pixel, 0.5 / w as f32, 0.5 / h as f32);

                let src = src.tex_id();
                let dst = dst.tex_id();

                trace!("drawing down {src} to {dst}");
                gl.FramebufferTexture2D(
                    ffi::FRAMEBUFFER,
                    ffi::COLOR_ATTACHMENT0,
                    ffi::TEXTURE_2D,
                    dst,
                    0,
                );

                gl.BindTexture(ffi::TEXTURE_2D, src);
                gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as i32);
                gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as i32);
                gl.TexParameteri(
                    ffi::TEXTURE_2D,
                    ffi::TEXTURE_WRAP_S,
                    ffi::CLAMP_TO_EDGE as i32,
                );
                gl.TexParameteri(
                    ffi::TEXTURE_2D,
                    ffi::TEXTURE_WRAP_T,
                    ffi::CLAMP_TO_EDGE as i32,
                );

                gl.DrawArrays(ffi::TRIANGLES, 0, 6);
                invalidate_color_attachment();
            }

            gl.DisableVertexAttribArray(program.attrib_vert as u32);

            // Up
            let program = &self.program.0.up;
            gl.UseProgram(program.program);
            gl.Uniform1i(program.uniform_tex, 0);
            gl.Uniform1f(program.uniform_offset, options.offset as f32);
            gl.EnableVertexAttribArray(program.attrib_vert as u32);
            gl.BindBuffer(ffi::ARRAY_BUFFER, self.vbo);
            gl.VertexAttribPointer(
                program.attrib_vert as u32,
                2,
                ffi::FLOAT,
                ffi::FALSE,
                0,
                std::ptr::null(),
            );

            let src = self.textures.iter().rev();
            let dst = self.textures.iter().rev().skip(1);
            for (k, (src, dst)) in zip(src, dst).enumerate() {
                let dst_size = dst.size();
                let w = dst_size.w;
                let h = dst_size.h;
                gl.Viewport(0, 0, w, h);
                if let Some(scissors) = scissors.as_ref() {
                    let r = &scissors.up[k];
                    gl.Enable(ffi::SCISSOR_TEST);
                    gl.Scissor(r.loc.x, r.loc.y, r.size.w, r.size.h);
                }

                // During upsampling, half_pixel is half of the source pixel.
                let src_size = src.size();
                let src_w = src_size.w as f32;
                let src_h = src_size.h as f32;
                gl.Uniform2f(program.uniform_half_pixel, 0.5 / src_w, 0.5 / src_h);

                let src = src.tex_id();
                let dst = dst.tex_id();

                trace!("drawing up {src} to {dst}");
                gl.FramebufferTexture2D(
                    ffi::FRAMEBUFFER,
                    ffi::COLOR_ATTACHMENT0,
                    ffi::TEXTURE_2D,
                    dst,
                    0,
                );

                gl.BindTexture(ffi::TEXTURE_2D, src);
                gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as i32);
                gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as i32);
                gl.TexParameteri(
                    ffi::TEXTURE_2D,
                    ffi::TEXTURE_WRAP_S,
                    ffi::CLAMP_TO_EDGE as i32,
                );
                gl.TexParameteri(
                    ffi::TEXTURE_2D,
                    ffi::TEXTURE_WRAP_T,
                    ffi::CLAMP_TO_EDGE as i32,
                );

                gl.DrawArrays(ffi::TRIANGLES, 0, 6);
                invalidate_color_attachment();
            }

            gl.DisableVertexAttribArray(program.attrib_vert as u32);
            gl.BindBuffer(ffi::ARRAY_BUFFER, 0);

            gl.Disable(ffi::SCISSOR_TEST);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, 0);
        })?;

        Ok(self.textures[0].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pyramid(size: (i32, i32), passes: usize) -> Vec<(i32, i32)> {
        let mut levels = Vec::with_capacity(passes + 1);
        let (mut w, mut h) = size;
        for _ in 0..=passes {
            levels.push((w, h));
            w = max(1, w / 2);
            h = max(1, h / 2);
        }
        levels
    }

    fn check_axis(
        dst_start: i32,
        dst_end: i32,
        src_size: i32,
        dst_size: i32,
        delta: f64,
        factors: &[f64],
        valid_start: i32,
        valid_end: i32,
        what: &str,
    ) {
        let valid_end = valid_end.min(src_size);
        assert!(valid_start >= 0 && valid_end <= src_size && valid_start < valid_end);
        for d in dst_start..dst_end {
            let base = (d as f64 + 0.5) * src_size as f64 / dst_size as f64 - 0.5;
            for &factor in factors {
                let coord = base + factor * delta;
                let floor = coord.floor() as i64;
                let taps = [floor, floor + 1];
                for tap in taps {
                    let tap = tap.clamp(0, (src_size - 1) as i64) as i32;
                    assert!(
                        tap >= valid_start && tap < valid_end,
                        "{what}: dst {d} coord {coord} taps texel {tap} outside [{valid_start}, {valid_end}) src {src_size} dst {dst_size} delta {delta}"
                    );
                }
            }
        }
    }

    fn check_samples(
        dst_rect: Rectangle<i32, Buffer>,
        src: (i32, i32),
        dst: (i32, i32),
        delta: (f64, f64),
        factors: &[f64],
        valid: Rectangle<i32, Buffer>,
        what: &str,
    ) {
        check_axis(
            dst_rect.loc.x,
            dst_rect.loc.x + dst_rect.size.w,
            src.0,
            dst.0,
            delta.0,
            factors,
            valid.loc.x,
            valid.loc.x + valid.size.w,
            &format!("{what} x"),
        );
        check_axis(
            dst_rect.loc.y,
            dst_rect.loc.y + dst_rect.size.h,
            src.1,
            dst.1,
            delta.1,
            factors,
            valid.loc.y,
            valid.loc.y + valid.size.h,
            &format!("{what} y"),
        );
    }

    fn assert_rect_within(rect: Rectangle<i32, Buffer>, level: (i32, i32), what: &str) {
        assert!(
            rect.loc.x >= 0
                && rect.loc.y >= 0
                && rect.size.w > 0
                && rect.size.h > 0
                && rect.loc.x + rect.size.w <= level.0
                && rect.loc.y + rect.size.h <= level.1,
            "{what}: rect {rect:?} outside level {level:?}"
        );
    }

    fn check_case(size: (i32, i32), passes: usize, offset: f64, roi: Rectangle<i32, Buffer>) {
        let levels = pyramid(size, passes);
        let scissors = compute_scissors(&levels, offset, roi)
            .unwrap_or_else(|| panic!("no scissors for {size:?} p{passes} o{offset} roi{roi:?}"));
        assert_eq!(scissors.down.len(), passes);
        assert_eq!(scissors.up.len(), passes);

        let full0 = Rectangle::from_size(Size::from(levels[0]));
        let roi0 = roi
            .intersection(full0)
            .expect("test ROI must intersect level 0");
        assert_eq!(scissors.up[passes - 1], roi0);

        for (k, r) in scissors.down.iter().enumerate() {
            assert_rect_within(*r, levels[k + 1], "down");
        }
        for (k, r) in scissors.up.iter().enumerate() {
            let dst_level = passes - 1 - k;
            assert_rect_within(*r, levels[dst_level], "up");
        }

        let down_factors = [-1., 0., 1.];
        let up_factors = [-1., -0.5, 0., 0.5, 1.];
        for k in 0..passes {
            let src_level = k;
            let dst_level = k + 1;
            let valid = if k == 0 { full0 } else { scissors.down[k - 1] };
            let src = (levels[src_level].0 as f64, levels[src_level].1 as f64);
            let dst = (levels[dst_level].0 as f64, levels[dst_level].1 as f64);
            let delta = (0.5 * offset * src.0 / dst.0, 0.5 * offset * src.1 / dst.1);
            check_samples(
                scissors.down[k],
                levels[src_level],
                levels[dst_level],
                delta,
                &down_factors,
                valid,
                &format!("down k{k} size{size:?} p{passes} o{offset}"),
            );
        }
        for k in 0..passes {
            let dst_level = passes - 1 - k;
            let src_level = passes - k;
            let valid = if k == 0 {
                scissors.down[passes - 1]
            } else {
                scissors.up[k - 1]
            };
            check_samples(
                scissors.up[k],
                levels[src_level],
                levels[dst_level],
                (offset, offset),
                &up_factors,
                valid,
                &format!("up k{k} size{size:?} p{passes} o{offset}"),
            );
        }
    }

    #[test]
    fn compute_scissors_covers_all_sampling_taps_for_odd_and_large_levels() {
        let large = (3840, 2559);
        for &offset in &[0., 1.5, 3., 5.4] {
            for &(x, y, w, h) in &[
                (0, 0, 1, 1),
                (120, 300, 180, 120),
                (1201, 701, 400, 300),
                (3779, 2558, 1, 1),
                (0, 1200, 3840, 8),
            ] {
                let roi = Rectangle::new((x, y).into(), Size::from((w, h)));
                check_case(large, 3, offset, roi);
            }
        }

        // A small ROI must actually shrink every pass, not degrade to full size.
        let levels = pyramid(large, 3);
        let roi = Rectangle::new((1600, 1000).into(), Size::from((64, 64)));
        let scissors = compute_scissors(&levels, 3.0, roi).unwrap();
        assert!(scissors.down.iter().enumerate().all(|(k, r)| {
            let full_area = levels[k + 1].0 as i64 * levels[k + 1].1 as i64;
            (r.size.w as i64 * r.size.h as i64) * 8 < full_area
        }));
        assert!(scissors.up.iter().enumerate().all(|(k, r)| {
            let level = levels[3 - 1 - k];
            let full_area = level.0 as i64 * level.1 as i64;
            (r.size.w as i64 * r.size.h as i64) * 8 < full_area
        }));

        for &(size, passes, offset) in &[
            ((513, 127), 3, 3.6),
            ((513, 127), 5, 1.25),
            ((33, 17), 4, 2.25),
            ((7, 5), 4, 1.0),
            ((2, 1), 3, 3.0),
            ((1, 1), 3, 1.0),
        ] {
            let levels = pyramid(size, passes);
            for &offset in &[offset, 0.5, 8.25] {
                let rois = [
                    Rectangle::new((0, 0).into(), Size::from(size)),
                    Rectangle::new((size.0 / 3, size.1 / 4).into(), Size::from((1, 1))),
                    Rectangle::new(
                        ((size.0 - 1).max(0), (size.1 - 1).max(0)).into(),
                        Size::from((1, 1)),
                    ),
                ];
                for roi in rois {
                    if let Some(roi) = roi.intersection(Rectangle::from_size(Size::from(levels[0])))
                    {
                        if size.0 * size.1 <= 64 && roi.size.w * roi.size.h > 1000 {
                            continue;
                        }
                        check_case(size, passes, offset, roi);
                    }
                }
            }
        }
    }

    #[test]
    fn blur_source_roi_covers_first_down_pass_taps() {
        for &(size, passes, offset) in &[
            ((1920, 1279), 2, 3.6),
            ((3840, 2559), 3, 3.0),
            ((960, 640), 2, 1.25),
            ((513, 127), 3, 3.6),
        ] {
            let roi = Rectangle::new(
                (size.0 / 5, size.1 / 3).into(),
                Size::from((size.0 / 3, size.1 / 4)),
            );
            let options = BlurOptions {
                passes: passes as u8,
                offset,
            };
            let source = blur_source_roi(Size::from(size), options, roi)
                .unwrap_or_else(|| panic!("no source ROI for {size:?} p{passes} o{offset}"));
            let levels = pyramid(size, passes);
            let scissors = compute_scissors(&levels, offset, roi).unwrap();
            let delta = (
                0.5 * offset * levels[0].0 as f64 / levels[1].0 as f64,
                0.5 * offset * levels[0].1 as f64 / levels[1].1 as f64,
            );
            check_samples(
                scissors.down[0],
                levels[0],
                levels[1],
                delta,
                &[-1., 0., 1.],
                source,
                &format!("capture source size{size:?} p{passes} o{offset}"),
            );
            assert!(source.size.w * source.size.h < size.0 * size.1);
        }
    }

    #[test]
    fn compute_scissors_rejects_unusable_inputs() {
        let levels = pyramid((33, 17), 3);
        let roi = Rectangle::new((4, 4).into(), Size::from((10, 8)));
        assert!(compute_scissors(&levels, 3., roi).is_some());
        assert!(compute_scissors(&levels[..1], 3., roi).is_none());
        assert!(compute_scissors(&[], 3., roi).is_none());
        assert!(compute_scissors(&levels, -1., roi).is_none());
        assert!(compute_scissors(&levels, f64::NAN, roi).is_none());
        assert!(compute_scissors(&levels, f64::INFINITY, roi).is_none());
        assert!(compute_scissors(
            &levels,
            3.,
            Rectangle::new((100, 100).into(), Size::from((4, 4)))
        )
        .is_none());
        assert!(compute_scissors(
            &levels,
            3.,
            Rectangle::new((4, 4).into(), Size::from((0, 4)))
        )
        .is_none());
        assert!(compute_scissors(&[(0, 5), (0, 5)], 3., roi).is_none());
    }

    use smithay::backend::renderer::{
        Bind as _, Color32F, ExportMem as _, Frame as _, Offscreen as _,
    };
    use smithay::utils::{Physical, Transform};

    use crate::backend::Headless;
    use crate::render_helpers::create_texture;

    fn fill_pattern(
        renderer: &mut GlesRenderer,
        texture: &mut GlesTexture,
        size: Size<i32, Physical>,
        phase: u32,
    ) {
        let mut target = renderer.bind(texture).unwrap();
        let mut frame = renderer
            .render(&mut target, size, Transform::Normal)
            .unwrap();
        let p = (phase % 4) as f32;
        let c = [
            Color32F::new(0.85, 0.1 + 0.15 * p, 0.1, 1.),
            Color32F::new(0.1, 0.75, 0.1 + 0.15 * p, 1.),
            Color32F::new(0.1 + 0.1 * p, 0.15, 0.8, 1.),
            Color32F::new(0.7, 0.7 - 0.1 * p, 0.2, 1.),
            Color32F::new(0.2, 0.6, 0.65, 1.),
            Color32F::new(0.8, 0.3, 0.6, 1.),
        ];
        let rect = |x: i32, y: i32, w: i32, h: i32| {
            Rectangle::<i32, Physical>::new((x, y).into(), Size::from((w.max(1), h.max(1))))
        };
        let w = size.w;
        let h = size.h;
        let bands = [
            rect(0, 0, w / 3, h),
            rect(w / 3, 0, w / 3, h),
            rect(2 * w / 3, 0, w - 2 * w / 3, h),
            rect(0, h / 4, w, h / 5),
            rect(w / 7, h / 2, w / 4, h / 6),
            rect(2 * w / 5, 3 * h / 7, w / 5, h / 5),
        ];
        frame
            .clear(
                Color32F::new(0.05, 0.1, 0.15, 1.),
                &[Rectangle::from_size(size)],
            )
            .unwrap();
        for (r, color) in bands.into_iter().zip(c) {
            frame.clear(color, &[r]).unwrap();
        }
        let _ = frame.finish().unwrap();
    }

    fn snapshot(
        renderer: &mut GlesRenderer,
        texture: &GlesTexture,
        rect: Rectangle<i32, Buffer>,
    ) -> Vec<u8> {
        let map = renderer
            .copy_texture(texture, rect, Fourcc::Abgr8888)
            .unwrap();
        renderer.map_texture(&map).unwrap().to_vec()
    }

    #[test]
    fn scissored_blur_matches_full_on_odd_sizes_and_restores_gl_state() {
        let mut headless = Headless::new();
        headless.add_renderer().unwrap();
        headless.with_primary_renderer(|renderer| {
            for &(w, h) in &[(513, 127), (385, 147), (64, 33)] {
                let size: Size<i32, Physical> = (w, h).into();
                let format = Fourcc::Abgr8888;
                let mut source = create_texture(renderer, size, format).unwrap();
                let options = BlurOptions {
                    passes: 3,
                    offset: 3.6,
                };
                let roi = Rectangle::<i32, Buffer>::new(
                    (w / 7, h / 5).into(),
                    Size::from((w / 3, h / 2)),
                );

                let mut full_blur = Blur::new(renderer).unwrap();
                let mut roi_blur = Blur::new(renderer).unwrap();
                fill_pattern(renderer, &mut source, size, 2);
                full_blur
                    .prepare_textures(
                        |fourcc, size| renderer.create_buffer(fourcc, size),
                        &source,
                        options,
                    )
                    .unwrap();
                let full_out = full_blur.render(renderer, &source, options).unwrap();
                let full_pixels = snapshot(renderer, &full_out, roi);
                drop(full_out);

                roi_blur
                    .prepare_textures(
                        |fourcc, size| renderer.create_buffer(fourcc, size),
                        &source,
                        options,
                    )
                    .unwrap();

                // Leave different content in the cached textures outside the next ROI.
                fill_pattern(renderer, &mut source, size, 1);
                let seed_roi = Rectangle::<i32, Buffer>::new(
                    ((w - w / 3).max(0), (h - h / 2).max(0)).into(),
                    Size::from((w / 4, h / 3)),
                );
                let seed = roi_blur
                    .render_with_roi(renderer, &source, options, Some(seed_roi))
                    .unwrap();
                drop(seed);

                fill_pattern(renderer, &mut source, size, 2);
                // Simulate a caller with the scissor test enabled, as GlesFrame does.
                renderer
                    .with_context(|gl| unsafe {
                        gl.Enable(ffi::SCISSOR_TEST);
                        gl.Scissor(0, 0, w, h);
                    })
                    .unwrap();
                let out = roi_blur
                    .render_with_roi(renderer, &source, options, Some(roi))
                    .unwrap();
                let (scissor, error, framebuffer) = renderer
                    .with_context(|gl| unsafe {
                        let scissor = gl.IsEnabled(ffi::SCISSOR_TEST);
                        let mut framebuffer = 0i32;
                        gl.GetIntegerv(ffi::DRAW_FRAMEBUFFER_BINDING, &mut framebuffer as *mut _);
                        let error = gl.GetError();
                        (scissor, error, framebuffer)
                    })
                    .unwrap();
                assert_eq!(scissor, 0, "scissor test leaked after blur {w}x{h}");
                assert_eq!(error, ffi::NO_ERROR, "GL error after blur {w}x{h}");
                assert_eq!(framebuffer, 0, "framebuffer not restored for {w}x{h}");

                let pixels = snapshot(renderer, &out, roi);
                drop(out);
                assert_eq!(pixels.len(), full_pixels.len());
                if let Some(pos) = full_pixels
                    .iter()
                    .zip(pixels.iter())
                    .position(|(a, b)| a != b)
                {
                    panic!(
                        "scissored blur differs on {w}x{h} at byte {pos}: full {} roi {}",
                        full_pixels[pos], pixels[pos]
                    );
                }
            }
        });
    }
}
