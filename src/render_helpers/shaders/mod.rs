use std::cell::RefCell;

use glam::Mat3;
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesRenderer, GlesTexProgram, Uniform, UniformName, UniformType,
    UniformValue,
};

use super::renderer::NiriRenderer;
use super::shader_element::ShaderProgram;
use crate::render_helpers::blur::BlurProgram;

pub struct Shaders {
    pub texture_hdr: Option<GlesTexProgram>,
    pub texture_hdr_to_sdr: Option<GlesTexProgram>,
    pub border: Option<ShaderProgram>,
    pub shadow: Option<ShaderProgram>,
    pub clipped_surface: Option<GlesTexProgram>,
    /// `clipped_surface` with the `niri_blend` stage replaced by the identity. Same pixels
    /// wherever the frame blend state makes that stage a numeric no-op; picked per draw.
    pub clipped_surface_identity: Option<GlesTexProgram>,
    pub postprocess_and_clip: Option<GlesTexProgram>,
    /// `postprocess_and_clip` with the `niri_blend` stage replaced by the identity, for draws
    /// whose content is already in the frame blend space or plain SDR content on an SDR
    /// frame, i.e. where every blend input is zero.
    pub postprocess_and_clip_identity: Option<GlesTexProgram>,
    pub resize: Option<ShaderProgram>,
    pub genie: Option<ShaderProgram>,
    pub open_morph: Option<ShaderProgram>,
    pub screen_rotation: Option<ShaderProgram>,
    pub color_lut: Option<ShaderProgram>,
    pub gradient_fade: Option<GlesTexProgram>,
    pub blur: Option<BlurProgram>,
    pub custom_resize: RefCell<Option<ShaderProgram>>,
    pub custom_close: RefCell<Option<ShaderProgram>>,
    pub custom_open: RefCell<Option<ShaderProgram>>,
}

/// Uniform declarations for the client gamma ramp applied by `hdr.frag`.
pub fn gamma_uniform_names() -> Vec<UniformName<'static>> {
    use crate::render_helpers::blend::GAMMA_LUT_POINTS;

    let mut names = Vec::with_capacity(GAMMA_LUT_POINTS + 1);
    names.push(UniformName::new("niri_gamma_active", UniformType::_1f));
    for i in 0..GAMMA_LUT_POINTS {
        names.push(UniformName::new(
            format!("niri_gamma_lut[{i}]"),
            UniformType::_3f,
        ));
    }
    names
}

#[derive(Debug, Clone, Copy)]
pub enum ProgramType {
    Border,
    Shadow,
    Resize,
    Close,
    Open,
    Genie,
    OpenMorph,
    ScreenRotation,
    ColorLut,
}

impl Shaders {
    fn compile(renderer: &mut GlesRenderer) -> Self {
        let _span = tracy_client::span!("Shaders::compile");

        let mut texture_hdr_uniforms = vec![
            UniformName::new("niri_hdr_pq", UniformType::_1f),
            UniformName::new("niri_ref_lum_scale", UniformType::_1f),
            UniformName::new("niri_linear", UniformType::_1f),
            UniformName::new("niri_linear_scale", UniformType::_1f),
            UniformName::new("niri_linear_to_ref", UniformType::_1f),
            UniformName::new("niri_hdr_to_sdr", UniformType::_1f),
        ];
        texture_hdr_uniforms.extend(gamma_uniform_names());
        let texture_hdr = renderer
            .compile_custom_texture_shader(
                concat!(include_str!("texture_hdr.frag"), include_str!("hdr.frag"),),
                &texture_hdr_uniforms,
            )
            .map_err(|err| {
                warn!("error compiling HDR texture shader: {err:?}");
            })
            .ok();

        let texture_hdr_to_sdr = renderer
            .compile_custom_texture_shader(
                include_str!("texture_hdr_to_sdr.frag"),
                &[UniformName::new("niri_ref_lum_scale", UniformType::_1f)],
            )
            .map_err(|err| {
                warn!("error compiling HDR-to-SDR texture shader: {err:?}");
            })
            .ok();

        let border = ShaderProgram::compile(
            renderer,
            concat!(
                include_str!("border.frag"),
                include_str!("rounding_alpha.frag")
            ),
            &[
                UniformName::new("colorspace", UniformType::_1f),
                UniformName::new("hue_interpolation", UniformType::_1f),
                UniformName::new("color_from", UniformType::_4f),
                UniformName::new("color_to", UniformType::_4f),
                UniformName::new("grad_offset", UniformType::_2f),
                UniformName::new("grad_width", UniformType::_1f),
                UniformName::new("grad_vec", UniformType::_2f),
                UniformName::new("input_to_geo", UniformType::Matrix3x3),
                UniformName::new("geo_size", UniformType::_2f),
                UniformName::new("outer_radius", UniformType::_4f),
                UniformName::new("border_width", UniformType::_1f),
            ],
            &[],
        )
        .map_err(|err| {
            warn!("error compiling border shader: {err:?}");
        })
        .ok();

        let shadow = ShaderProgram::compile(
            renderer,
            concat!(
                include_str!("shadow.frag"),
                include_str!("rounding_alpha.frag")
            ),
            &[
                UniformName::new("shadow_color", UniformType::_4f),
                UniformName::new("sigma", UniformType::_1f),
                UniformName::new("input_to_geo", UniformType::Matrix3x3),
                UniformName::new("geo_size", UniformType::_2f),
                UniformName::new("corner_radius", UniformType::_4f),
                UniformName::new("window_input_to_geo", UniformType::Matrix3x3),
                UniformName::new("window_geo_size", UniformType::_2f),
                UniformName::new("window_corner_radius", UniformType::_4f),
            ],
            &[],
        )
        .map_err(|err| {
            warn!("error compiling shadow shader: {err:?}");
        })
        .ok();

        // Both clipped shaders share the same prefix. The passthrough variants need
        // only the suffix: no colorspace conversion or gamma ramp uniforms.
        let mut clip_uniforms = texture_hdr_uniforms;
        let blend_count = clip_uniforms.len();
        clip_uniforms.extend([
            UniformName::new("niri_scale", UniformType::_1f),
            UniformName::new("geo_size", UniformType::_2f),
            UniformName::new("corner_radius", UniformType::_4f),
            UniformName::new("input_to_geo", UniformType::Matrix3x3),
        ]);
        let clipped_surface = renderer
            .compile_custom_texture_shader(
                concat!(
                    include_str!("clipped_surface.frag"),
                    include_str!("rounding_alpha.frag"),
                    include_str!("hdr.frag"),
                    "\nvec4 postprocess(vec4 color) { return color; }",
                ),
                &clip_uniforms,
            )
            .map_err(|err| {
                warn!("error compiling clipped surface shader: {err:?}");
            })
            .ok();

        // A runtime branch inside niri_blend still costs GPU time on Adreno.
        let clipped_surface_identity = renderer
            .compile_custom_texture_shader(
                concat!(
                    include_str!("clipped_surface.frag"),
                    include_str!("rounding_alpha.frag"),
                    "\nvec4 postprocess(vec4 color) { return color; }",
                    "\nvec4 niri_blend(vec4 color) { return color; }",
                ),
                &clip_uniforms[blend_count..],
            )
            .map_err(|err| {
                warn!("error compiling identity-blend clipped surface shader: {err:?}");
            })
            .ok();

        clip_uniforms.extend([
            UniformName::new("noise", UniformType::_1f),
            UniformName::new("saturation", UniformType::_1f),
            UniformName::new("bg_color", UniformType::_4f),
        ]);
        let postprocess_and_clip = renderer
            .compile_custom_texture_shader(
                concat!(
                    include_str!("clipped_surface.frag"),
                    include_str!("rounding_alpha.frag"),
                    include_str!("postprocess.frag"),
                    include_str!("hdr.frag"),
                ),
                &clip_uniforms,
            )
            .map_err(|err| {
                warn!("error compiling postprocess_and_clip shader: {err:?}");
            })
            .ok();

        // This also covers effects sampling the framebuffer in its own blend space.
        let postprocess_and_clip_identity = renderer
            .compile_custom_texture_shader(
                concat!(
                    include_str!("clipped_surface.frag"),
                    include_str!("rounding_alpha.frag"),
                    include_str!("postprocess.frag"),
                    "\nvec4 niri_blend(vec4 color) { return color; }",
                ),
                &clip_uniforms[blend_count..],
            )
            .map_err(|err| {
                warn!("error compiling identity-blend postprocess_and_clip shader: {err:?}");
            })
            .ok();

        let resize = compile_resize_program(renderer, include_str!("resize.frag"))
            .map_err(|err| {
                warn!("error compiling resize shader: {err:?}");
            })
            .ok();

        let genie = ShaderProgram::compile(
            renderer,
            include_str!("genie.frag"),
            &[
                UniformName::new("window_rect", UniformType::_4f),
                UniformName::new("target_rect", UniformType::_4f),
                UniformName::new("texture_rect", UniformType::_4f),
                UniformName::new("area_origin", UniformType::_2f),
                UniformName::new("edge", UniformType::_1f),
                UniformName::new("morph", UniformType::_1f),
            ],
            &["niri_tex"],
        )
        .map_err(|err| warn!("error compiling Genie shader; using scale: {err:?}"))
        .ok();

        let open_morph = ShaderProgram::compile(
            renderer,
            include_str!("open_morph.frag"),
            &[
                UniformName::new("window_rect", UniformType::_4f),
                UniformName::new("current_rect", UniformType::_4f),
                UniformName::new("texture_rect", UniformType::_4f),
                UniformName::new("area_origin", UniformType::_2f),
                UniformName::new("corner_radius", UniformType::_1f),
            ],
            &["niri_tex"],
        )
        .map_err(|err| warn!("error compiling open morph shader; using scale: {err:?}"))
        .ok();

        let screen_rotation = ShaderProgram::compile(
            renderer,
            include_str!("screen_rotation.frag"),
            &[
                UniformName::new("previous_uv", UniformType::_4f),
                UniformName::new("rotation", UniformType::_2f),
                UniformName::new("shape", UniformType::_4f),
                UniformName::new("backdrop", UniformType::_4f),
                UniformName::new("fullscreen", UniformType::_1f),
            ],
            &["previous", "current"],
        )
        .map_err(|err| warn!("error compiling screen rotation shader: {err:?}"))
        .ok();

        let color_lut = ShaderProgram::compile(
            renderer,
            include_str!("color_lut.frag"),
            &[
                UniformName::new("lut_size", UniformType::_1f),
                UniformName::new("lut_domain_min", UniformType::_3f),
                UniformName::new("lut_domain_max", UniformType::_3f),
            ],
            &["tex", "lut_tex"],
        )
        .map_err(|err| warn!("error compiling color LUT shader: {err:?}"))
        .ok();

        let mut gradient_fade_uniforms = vec![
            UniformName::new("cutoff", UniformType::_2f),
            UniformName::new("niri_hdr_pq", UniformType::_1f),
            UniformName::new("niri_ref_lum_scale", UniformType::_1f),
            UniformName::new("niri_linear", UniformType::_1f),
            UniformName::new("niri_linear_scale", UniformType::_1f),
            UniformName::new("niri_linear_to_ref", UniformType::_1f),
            UniformName::new("niri_hdr_to_sdr", UniformType::_1f),
        ];
        gradient_fade_uniforms.extend(gamma_uniform_names());
        let gradient_fade = renderer
            .compile_custom_texture_shader(
                concat!(include_str!("gradient_fade.frag"), include_str!("hdr.frag")),
                &gradient_fade_uniforms,
            )
            .map_err(|err| {
                warn!("error compiling gradient fade shader: {err:?}");
            })
            .ok();

        let blur = BlurProgram::compile(renderer)
            .map_err(|err| {
                warn!("error compiling blur shaders: {err:?}");
            })
            .ok();

        Self {
            texture_hdr,
            texture_hdr_to_sdr,
            border,
            shadow,
            clipped_surface,
            clipped_surface_identity,
            postprocess_and_clip,
            postprocess_and_clip_identity,
            resize,
            genie,
            open_morph,
            screen_rotation,
            color_lut,
            gradient_fade,
            blur,
            custom_resize: RefCell::new(None),
            custom_close: RefCell::new(None),
            custom_open: RefCell::new(None),
        }
    }

    pub fn get_from_frame<'a>(frame: &'a mut GlesFrame<'_, '_>) -> &'a Self {
        let data = frame.egl_context().user_data();
        data.get()
            .expect("shaders::init() must be called when creating the renderer")
    }

    pub fn get(renderer: &mut impl NiriRenderer) -> &Self {
        let renderer = renderer.as_gles_renderer();
        let data = renderer.egl_context().user_data();
        data.get()
            .expect("shaders::init() must be called when creating the renderer")
    }

    pub fn replace_custom_resize_program(
        &self,
        program: Option<ShaderProgram>,
    ) -> Option<ShaderProgram> {
        self.custom_resize.replace(program)
    }

    pub fn replace_custom_close_program(
        &self,
        program: Option<ShaderProgram>,
    ) -> Option<ShaderProgram> {
        self.custom_close.replace(program)
    }

    pub fn replace_custom_open_program(
        &self,
        program: Option<ShaderProgram>,
    ) -> Option<ShaderProgram> {
        self.custom_open.replace(program)
    }

    pub fn program(&self, program: ProgramType) -> Option<ShaderProgram> {
        match program {
            ProgramType::Border => self.border.clone(),
            ProgramType::Shadow => self.shadow.clone(),
            ProgramType::Resize => self
                .custom_resize
                .borrow()
                .clone()
                .or_else(|| self.resize.clone()),
            ProgramType::Close => self.custom_close.borrow().clone(),
            ProgramType::Open => self.custom_open.borrow().clone(),
            ProgramType::Genie => self.genie.clone(),
            ProgramType::OpenMorph => self.open_morph.clone(),
            ProgramType::ScreenRotation => self.screen_rotation.clone(),
            ProgramType::ColorLut => self.color_lut.clone(),
        }
    }
}

pub fn init(renderer: &mut GlesRenderer) {
    let shaders = Shaders::compile(renderer);
    let data = renderer.egl_context().user_data();
    if !data.insert_if_missing(|| shaders) {
        error!("shaders were already compiled");
    }
}

fn compile_resize_program(
    renderer: &mut GlesRenderer,
    src: &str,
) -> Result<ShaderProgram, GlesError> {
    let mut program = include_str!("resize_prelude.frag").to_string();
    program.push_str(src);
    program.push_str(include_str!("resize_epilogue.frag"));
    program.push_str(include_str!("rounding_alpha.frag"));

    ShaderProgram::compile(
        renderer,
        &program,
        &[
            UniformName::new("niri_input_to_curr_geo", UniformType::Matrix3x3),
            UniformName::new("niri_curr_geo_to_prev_geo", UniformType::Matrix3x3),
            UniformName::new("niri_curr_geo_to_next_geo", UniformType::Matrix3x3),
            UniformName::new("niri_curr_geo_size", UniformType::_2f),
            UniformName::new("niri_geo_to_tex_prev", UniformType::Matrix3x3),
            UniformName::new("niri_geo_to_tex_next", UniformType::Matrix3x3),
            UniformName::new("niri_progress", UniformType::_1f),
            UniformName::new("niri_clamped_progress", UniformType::_1f),
            UniformName::new("niri_corner_radius", UniformType::_4f),
            UniformName::new("niri_clip_to_geometry", UniformType::_1f),
        ],
        &["niri_tex_prev", "niri_tex_next"],
    )
}

pub fn set_custom_resize_program(renderer: &mut GlesRenderer, src: Option<&str>) {
    let program = if let Some(src) = src {
        match compile_resize_program(renderer, src) {
            Ok(program) => Some(program),
            Err(err) => {
                warn!("error compiling custom resize shader: {err:?}");
                return;
            }
        }
    } else {
        None
    };

    if let Some(prev) = Shaders::get(renderer).replace_custom_resize_program(program) {
        if let Err(err) = prev.destroy(renderer) {
            warn!("error destroying previous custom resize shader: {err:?}");
        }
    }
}

fn compile_close_program(
    renderer: &mut GlesRenderer,
    src: &str,
) -> Result<ShaderProgram, GlesError> {
    let mut program = include_str!("close_prelude.frag").to_string();
    program.push_str(src);
    program.push_str(include_str!("close_epilogue.frag"));

    ShaderProgram::compile(
        renderer,
        &program,
        &[
            UniformName::new("niri_input_to_geo", UniformType::Matrix3x3),
            UniformName::new("niri_geo_size", UniformType::_2f),
            UniformName::new("niri_geo_to_tex", UniformType::Matrix3x3),
            UniformName::new("niri_progress", UniformType::_1f),
            UniformName::new("niri_clamped_progress", UniformType::_1f),
            UniformName::new("niri_random_seed", UniformType::_1f),
        ],
        &["niri_tex"],
    )
}

pub fn set_custom_close_program(renderer: &mut GlesRenderer, src: Option<&str>) {
    let program = if let Some(src) = src {
        match compile_close_program(renderer, src) {
            Ok(program) => Some(program),
            Err(err) => {
                warn!("error compiling custom close shader: {err:?}");
                return;
            }
        }
    } else {
        None
    };

    if let Some(prev) = Shaders::get(renderer).replace_custom_close_program(program) {
        if let Err(err) = prev.destroy(renderer) {
            warn!("error destroying previous custom close shader: {err:?}");
        }
    }
}

fn compile_open_program(
    renderer: &mut GlesRenderer,
    src: &str,
) -> Result<ShaderProgram, GlesError> {
    let mut program = include_str!("open_prelude.frag").to_string();
    program.push_str(src);
    program.push_str(include_str!("open_epilogue.frag"));

    ShaderProgram::compile(
        renderer,
        &program,
        &[
            UniformName::new("niri_input_to_geo", UniformType::Matrix3x3),
            UniformName::new("niri_geo_size", UniformType::_2f),
            UniformName::new("niri_geo_to_tex", UniformType::Matrix3x3),
            UniformName::new("niri_progress", UniformType::_1f),
            UniformName::new("niri_clamped_progress", UniformType::_1f),
            UniformName::new("niri_random_seed", UniformType::_1f),
            UniformName::new("niri_open_origin", UniformType::_2f),
        ],
        &["niri_tex"],
    )
}

pub fn set_custom_open_program(renderer: &mut GlesRenderer, src: Option<&str>) {
    let program = if let Some(src) = src {
        match compile_open_program(renderer, src) {
            Ok(program) => Some(program),
            Err(err) => {
                warn!("error compiling custom open shader: {err:?}");
                return;
            }
        }
    } else {
        None
    };

    if let Some(prev) = Shaders::get(renderer).replace_custom_open_program(program) {
        if let Err(err) = prev.destroy(renderer) {
            warn!("error destroying previous custom open shader: {err:?}");
        }
    }
}

pub fn mat3_uniform(name: &str, mat: Mat3) -> Uniform<'_> {
    Uniform::new(
        name,
        UniformValue::Matrix3x3 {
            matrices: vec![mat.to_cols_array()],
            transpose: false,
        },
    )
}
