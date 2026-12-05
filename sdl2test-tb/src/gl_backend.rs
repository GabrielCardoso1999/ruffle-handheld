use std::any::Any;
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use bytemuck::{Pod, Zeroable};
use glow::HasContext;
use ruffle_core::swf::{self, BlendMode, Color, GradientInterpolation, GradientSpread, Twips};
use ruffle_render::backend::{
    BitmapCacheEntry, Context3D, Context3DProfile, PixelBenderOutput, PixelBenderTarget,
    RenderBackend, ShapeHandle, ShapeHandleImpl, ViewportDimensions,
};
use ruffle_render::bitmap::{
    Bitmap, BitmapFormat, BitmapHandle, BitmapHandleImpl, BitmapSource, PixelRegion, PixelSnapping,
    RgbaBufRead, SyncHandle,
};
use ruffle_render::commands::{Command, CommandHandler, CommandList, RenderBlendMode};
use ruffle_render::error::Error as BitmapError;
use ruffle_render::filters::{DisplacementMapFilterMode, Filter};
use ruffle_render::matrix::Matrix;
use ruffle_render::quality::StageQuality;
use ruffle_render::shape_utils::{DistilledShape, GradientType};
use ruffle_render::tessellator::{
    Gradient as TessGradient, ShapeTessellator, Vertex as TessVertex,
};
use ruffle_render::transform::Transform;

const COLOR_VERTEX_GLSL: &str = include_str!("../shaders/color.vert");
const COLOR_FRAGMENT_GLSL: &str = include_str!("../shaders/color.frag");
const TEXTURE_VERTEX_GLSL: &str = include_str!("../shaders/texture.vert");
const GRADIENT_FRAGMENT_GLSL: &str = include_str!("../shaders/gradient.frag");
const BITMAP_FRAGMENT_GLSL: &str = include_str!("../shaders/bitmap.frag");
const BLEND_FRAGMENT_GLSL: &str = include_str!("../shaders/blend.frag");
const FILTER_COMMON_VERTEX_GLSL: &str = include_str!("../shaders/filter_common.vert");
const FILTER_BLUR_VERTEX_GLSL: &str = include_str!("../shaders/filter_blur.vert");
const FILTER_BLUR_FRAGMENT_GLSL: &str = include_str!("../shaders/filter_blur.frag");
const FILTER_GLOW_VERTEX_GLSL: &str = include_str!("../shaders/filter_glow.vert");
const FILTER_GLOW_FRAGMENT_GLSL: &str = include_str!("../shaders/filter_glow.frag");
const FILTER_COLOR_MATRIX_FRAGMENT_GLSL: &str = include_str!("../shaders/filter_color_matrix.frag");
const FILTER_BEVEL_VERTEX_GLSL: &str = include_str!("../shaders/filter_bevel.vert");
const FILTER_BEVEL_FRAGMENT_GLSL: &str = include_str!("../shaders/filter_bevel.frag");
const FILTER_DISPLACEMENT_MAP_VERTEX_GLSL: &str =
    include_str!("../shaders/filter_displacement_map.vert");
const FILTER_DISPLACEMENT_MAP_FRAGMENT_GLSL: &str =
    include_str!("../shaders/filter_displacement_map.frag");
const NUM_VERTEX_ATTRIBUTES: u32 = 2;
const MAX_GRADIENT_COLORS: usize = 15;
// Keep distinct filter sizes without redefining their storage on every frame.
const MAX_SCRATCH_TEXTURES: usize = 256;
const MAX_SCRATCH_TEXTURE_BYTES: usize = 32 * 1024 * 1024;
// Driver render-target storage is additional to the texture's RGBA bytes.
const MAX_COLOR_TARGET_FBOS: usize = 128;
const MAX_RETAINED_SCRATCH_TEXTURE_BYTES: usize = 32 * 1024 * 1024;
const DOWNSAMPLED_BLUR_THRESHOLD: f32 = 32.0;
const LARGE_BLUR_PIXEL_THRESHOLD: u64 = 1280 * 720;
const VERY_LARGE_BLUR_PIXEL_THRESHOLD: u64 = 1920 * 1080;
const LARGE_BLUR_STRENGTH_THRESHOLD: f32 = 16.0;
const BLUR_WORKLOAD_DOWNSAMPLE_2X: f64 = 2_000_000.0;
const BLUR_WORKLOAD_DOWNSAMPLE_4X: f64 = 8_000_000.0;
const MAX_BLUR_DOWNSAMPLE_FACTOR: u32 = 4;
const MAX_REUSABLE_PBOS: usize = 8;
const MAX_REUSABLE_PBO_BYTES: usize = 32 * 1024 * 1024;
const MAX_PENDING_READBACKS: usize = 8;
const MAX_PENDING_READBACK_BYTES: usize = 64 * 1024 * 1024;
const READBACK_WAIT_SLICE_NS: i32 = 1_000_000;
const MAX_UPLOAD_PBOS: usize = 3;
const MAX_UPLOAD_PBO_BYTES: usize = 16 * 1024 * 1024;
// One budget for reusable storage, excluding live textures and pending reads.
const MAX_IDLE_GPU_CACHE_BYTES: usize = 48 * 1024 * 1024;
const DIRECT_RGBA_UPLOAD_MAX_BYTES: usize = 64 * 1024;
const MAX_STENCIL_POOL_ENTRIES: usize = 16;
const MAX_STENCIL_POOL_BYTES: usize = 64 * 1024 * 1024;
const STENCIL_BUCKET_SIZE: i32 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MaskState {
    NoMask,
    DrawMaskStencil,
    DrawMaskedContent,
    ClearMaskStencil,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct Vertex {
    position: [f32; 2],
    color: u32,
}

impl From<TessVertex> for Vertex {
    fn from(vertex: TessVertex) -> Self {
        Self {
            position: [vertex.x, vertex.y],
            color: u32::from_le_bytes([
                vertex.color.r,
                vertex.color.g,
                vertex.color.b,
                vertex.color.a,
            ]),
        }
    }
}

pub struct GlRenderBackend {
    gl: Arc<glow::Context>,

    quality: StageQuality,
    force_quality: StageQuality,

    color_program: ShaderProgram,
    bitmap_program: ShaderProgram,
    gradient_program: ShaderProgram,
    filter_blur_program: FilterProgram,
    filter_glow_program: FilterProgram,
    filter_color_matrix_program: FilterProgram,
    filter_bevel_program: FilterProgram,
    filter_displacement_map_program: FilterProgram,

    shape_tessellator: ShapeTessellator,

    color_quad_draws: Vec<Draw>,
    bitmap_quad_draws: Vec<Draw>,
    filter_common_quad: FilterQuad,
    filter_blur_quad: FilterQuad,
    filter_glow_quad: FilterQuad,
    filter_bevel_quad: FilterQuad,
    filter_displacement_quad: FilterQuad,

    mask_state: MaskState,
    num_masks: u32,
    mask_state_dirty: bool,
    is_transparent: bool,

    active_program: *const ShaderProgram,
    blend_modes: Vec<RenderBlendMode>,
    mult_color: Option<[f32; 4]>,
    add_color: Option<[f32; 4]>,
    active_gradient: *const Gradient,
    active_bitmap_draw: *const BitmapDraw,

    renderbuffer_width: i32,
    renderbuffer_height: i32,
    view_matrix: [[f32; 4]; 4],

    viewport_scale_factor: f64,
    max_texture_size: u32,

    offscreen_fbo: glow::Framebuffer,
    offscreen_stencil_rbo: glow::Renderbuffer,
    offscreen_stencil_size: (i32, i32),
    stencil_buffer_pool: Vec<StencilBuffer>,
    active_texture_2d: Cell<Option<glow::Texture>>,
    active_vertex_array: Cell<Option<glow::VertexArray>>,
    pending_readbacks: HashMap<u64, PendingReadback>,
    deferred_readbacks: HashMap<glow::Texture, Vec<Weak<Mutex<GlReadbackState>>>>,
    eager_readback: bool,
    readbacks_deferred: u64,
    readbacks_resolved: u64,
    readbacks_preserved: u64,
    readbacks_cancelled: u64,
    last_cache_trim: Instant,
    cache_bytes_evicted: u64,
    reusable_readback_pbos: Vec<ReadbackPbo>,
    upload_pbos: Vec<UploadPbo>,
    texture_resources: Vec<TextureResource>,
    profiled_meshes: Vec<Weak<Mesh>>,
    scratch_texture_pool: Vec<ScratchTexture>,
    validated_color_targets: HashSet<glow::Texture>,
    color_target_fbos: HashMap<glow::Texture, (glow::Framebuffer, u64)>,
    color_target_use_counter: u64,
    profiled_submits: Option<u64>,
    filter_vertex_data: HashMap<glow::Buffer, Vec<u8>>,
    released_cache_textures: Arc<Mutex<Vec<ScratchTexture>>>,
    next_readback_id: u64,
}

// These should match the uniform names in the shaders.
const NUM_UNIFORMS: usize = 14;
const UNIFORM_NAMES: [&str; NUM_UNIFORMS] = [
    "world_matrix",
    "view_matrix",
    "mult_color",
    "add_color",
    "u_matrix",
    "u_gradient_type",
    "u_ratios",
    "u_colors",
    "u_repeat_mode",
    "u_focal_point",
    "u_interpolation",
    "u_texture",
    "u_blend_mode",
    "u_destination",
];

enum ShaderUniform {
    WorldMatrix = 0,
    ViewMatrix,
    MultColor,
    AddColor,
    TextureMatrix,
    GradientType,
    GradientRatios,
    GradientColors,
    GradientRepeatMode,
    GradientFocalPoint,
    GradientInterpolation,
    BitmapTexture,
    DestinationBlend,
    DestinationTexture,
}

struct ShaderProgram {
    program: glow::Program,
    uniforms: [Option<glow::UniformLocation>; NUM_UNIFORMS],
    vertex_position_location: u32,
    vertex_color_location: u32,
    num_vertex_attributes: u32,
    destination_blend: Cell<i32>,
}

impl ShaderProgram {
    fn new(
        gl: &glow::Context,
        vertex_shader: &glow::Shader,
        fragment_shader: &glow::Shader,
    ) -> Result<Self, GlError> {
        unsafe {
            let program = gl
                .create_program()
                .map_err(|_| GlError::UnableToCreateProgram)?;
            gl.attach_shader(program, *vertex_shader);
            gl.attach_shader(program, *fragment_shader);
            gl.link_program(program);

            if !gl.get_program_link_status(program) {
                let msg = format!(
                    "Error linking shader program: {:?}",
                    gl.get_program_info_log(program)
                );
                log::error!("{msg}");
                return Err(GlError::LinkingShaderProgram(msg));
            }

            let mut uniforms: [Option<glow::UniformLocation>; NUM_UNIFORMS] = Default::default();
            for i in 0..NUM_UNIFORMS {
                uniforms[i] = gl.get_uniform_location(program, UNIFORM_NAMES[i]);
            }

            let vertex_position_location = gl
                .get_attrib_location(program, "position")
                .unwrap_or(0xffff_ffff);
            let vertex_color_location = gl
                .get_attrib_location(program, "color")
                .unwrap_or(0xffff_ffff);
            let num_vertex_attributes = if vertex_position_location != 0xffff_ffff {
                1
            } else {
                0
            } + if vertex_color_location != 0xffff_ffff {
                1
            } else {
                0
            };

            Ok(ShaderProgram {
                program,
                uniforms,
                vertex_position_location,
                vertex_color_location,
                num_vertex_attributes,
                destination_blend: Cell::new(0),
            })
        }
    }

    fn set_destination_blend(&self, gl: &glow::Context, mode: i32) {
        if self.destination_blend.replace(mode) != mode {
            self.uniform1i(gl, ShaderUniform::DestinationBlend, mode);
        }
    }

    fn uniform1f(&self, gl: &glow::Context, uniform: ShaderUniform, value: f32) {
        unsafe {
            gl.uniform_1_f32(self.uniforms[uniform as usize].as_ref(), value);
        }
    }

    fn uniform1fv(&self, gl: &glow::Context, uniform: ShaderUniform, values: &[f32]) {
        unsafe {
            gl.uniform_1_f32_slice(self.uniforms[uniform as usize].as_ref(), values);
        }
    }

    fn uniform1i(&self, gl: &glow::Context, uniform: ShaderUniform, value: i32) {
        unsafe {
            gl.uniform_1_i32(self.uniforms[uniform as usize].as_ref(), value);
        }
    }

    fn uniform4fv(&self, gl: &glow::Context, uniform: ShaderUniform, values: &[f32]) {
        unsafe {
            gl.uniform_4_f32_slice(self.uniforms[uniform as usize].as_ref(), values);
        }
    }

    fn uniform_matrix3fv(
        &self,
        gl: &glow::Context,
        uniform: ShaderUniform,
        values: &[[f32; 3]; 3],
    ) {
        unsafe {
            gl.uniform_matrix_3_f32_slice(
                self.uniforms[uniform as usize].as_ref(),
                false,
                bytemuck::cast_slice(values),
            );
        }
    }

    fn uniform_matrix4fv(
        &self,
        gl: &glow::Context,
        uniform: ShaderUniform,
        values: &[[f32; 4]; 4],
    ) {
        unsafe {
            gl.uniform_matrix_4_f32_slice(
                self.uniforms[uniform as usize].as_ref(),
                false,
                bytemuck::cast_slice(values),
            );
        }
    }
}

struct FilterProgram {
    program: glow::Program,
    uniforms: HashMap<&'static str, Option<glow::UniformLocation>>,
    attributes: HashMap<&'static str, u32>,
}

impl FilterProgram {
    fn new(
        gl: &glow::Context,
        vertex_shader: &glow::Shader,
        fragment_shader: &glow::Shader,
        uniform_names: &[&'static str],
        attribute_names: &[&'static str],
    ) -> Result<Self, GlError> {
        unsafe {
            let program = gl
                .create_program()
                .map_err(|_| GlError::UnableToCreateProgram)?;
            gl.attach_shader(program, *vertex_shader);
            gl.attach_shader(program, *fragment_shader);
            gl.link_program(program);

            if !gl.get_program_link_status(program) {
                let msg = format!(
                    "Error linking filter shader program: {:?}",
                    gl.get_program_info_log(program)
                );
                log::error!("{msg}");
                return Err(GlError::LinkingShaderProgram(msg));
            }

            let uniforms = uniform_names
                .iter()
                .map(|name| (*name, gl.get_uniform_location(program, name)))
                .collect();
            let attributes = attribute_names
                .iter()
                .filter_map(|name| {
                    gl.get_attrib_location(program, name)
                        .map(|loc| (*name, loc))
                })
                .collect();

            Ok(Self {
                program,
                uniforms,
                attributes,
            })
        }
    }

    fn uniform(&self, name: &'static str) -> Option<&glow::UniformLocation> {
        self.uniforms.get(name).and_then(Option::as_ref)
    }

    fn attribute(&self, name: &'static str) -> Option<u32> {
        self.attributes.get(name).copied()
    }
}

struct FilterQuad {
    vao: glow::VertexArray,
    vertex_buffer: glow::Buffer,
}

#[derive(thiserror::Error, Debug)]
pub enum GlError {
    #[error("Couldn't create GL context")]
    CantCreateGLContext,

    #[error("Couldn't create frame buffer")]
    UnableToCreateFrameBuffer,

    #[error("Couldn't create program")]
    UnableToCreateProgram,

    #[error("Couldn't create texture")]
    UnableToCreateTexture,

    #[error("Couldn't compile shader")]
    UnableToCreateShader,

    #[error("Couldn't create render buffer")]
    UnableToCreateRenderBuffer,

    #[error("Couldn't create vertex array object")]
    UnableToCreateVAO,

    #[error("Couldn't create buffer")]
    UnableToCreateBuffer,

    #[error("Couldn't link shader program: {0}")]
    LinkingShaderProgram(String),

    #[error("GL Error in {0}")]
    GLError(String),
}

impl From<GlError> for BitmapError {
    fn from(e: GlError) -> Self {
        BitmapError::Unimplemented(format!("{}", e).into())
    }
}

#[derive(Clone, Debug)]
struct RegistryData {
    gl: Arc<glow::Context>,
    texture: glow::Texture,
    width: Cell<u32>,
    height: Cell<u32>,
    original_width: Cell<u32>,
    original_height: Cell<u32>,
    min_filter: Cell<i32>,
    mag_filter: Cell<i32>,
    wrap_s: Cell<i32>,
    wrap_t: Cell<i32>,
    recycle_pool: Option<Weak<Mutex<Vec<ScratchTexture>>>>,
}

impl Drop for RegistryData {
    fn drop(&mut self) {
        if let Some(pool) = self.recycle_pool.as_ref().and_then(Weak::upgrade) {
            if let Ok(mut released) = pool.lock() {
                released.push(ScratchTexture {
                    texture: self.texture,
                    width: self.width.get(),
                    height: self.height.get(),
                });
                return;
            }
        }
        unsafe {
            self.gl.delete_texture(self.texture);
        }
    }
}

impl BitmapHandleImpl for RegistryData {}

impl RegistryData {
    fn new(
        gl: Arc<glow::Context>,
        texture: glow::Texture,
        width: u32,
        height: u32,
        original_width: u32,
        original_height: u32,
        recycle_pool: Option<Weak<Mutex<Vec<ScratchTexture>>>>,
    ) -> Self {
        Self {
            gl,
            texture,
            width: Cell::new(width),
            height: Cell::new(height),
            original_width: Cell::new(original_width),
            original_height: Cell::new(original_height),
            min_filter: Cell::new(i32::MIN),
            mag_filter: Cell::new(i32::MIN),
            wrap_s: Cell::new(i32::MIN),
            wrap_t: Cell::new(i32::MIN),
            recycle_pool,
        }
    }
}

fn as_registry_data(handle: &BitmapHandle) -> &RegistryData {
    <dyn Any>::downcast_ref(&*handle.0).expect("Bitmap handle must be RegistryData")
}

#[derive(Clone, Debug)]
struct Gradient {
    matrix: [[f32; 3]; 3],
    gradient_type: i32,
    ratios: [f32; MAX_GRADIENT_COLORS],
    colors: [[f32; 4]; MAX_GRADIENT_COLORS],
    repeat_mode: i32,
    focal_point: f32,
    interpolation: GradientInterpolation,
}

impl Gradient {
    fn new(gradient: TessGradient, matrix: [[f32; 3]; 3]) -> Self {
        let num_colors = gradient.records.len().min(MAX_GRADIENT_COLORS);
        let mut ratios = [0.0; MAX_GRADIENT_COLORS];
        let mut colors = [[0.0; 4]; MAX_GRADIENT_COLORS];
        for i in 0..num_colors {
            let record = &gradient.records[i];
            let mut color = [
                f32::from(record.color.r) / 255.0,
                f32::from(record.color.g) / 255.0,
                f32::from(record.color.b) / 255.0,
                f32::from(record.color.a) / 255.0,
            ];
            match gradient.interpolation {
                GradientInterpolation::Rgb => {}
                GradientInterpolation::LinearRgb => srgb_to_linear(&mut color),
            }

            colors[i] = color;
            ratios[i] = f32::from(record.ratio) / 255.0;
        }

        for i in num_colors..MAX_GRADIENT_COLORS {
            ratios[i] = ratios[i - 1];
            colors[i] = colors[i - 1];
        }

        Self {
            matrix,
            gradient_type: match gradient.gradient_type {
                GradientType::Linear => 0,
                GradientType::Radial => 1,
                GradientType::Focal => 2,
            },
            ratios,
            colors,
            repeat_mode: match gradient.repeat_mode {
                GradientSpread::Pad => 0,
                GradientSpread::Repeat => 1,
                GradientSpread::Reflect => 2,
            },
            focal_point: gradient.focal_point.to_f32().clamp(-0.98, 0.98),
            interpolation: gradient.interpolation,
        }
    }
}

#[derive(Clone, Debug)]
struct BitmapDraw {
    matrix: [[f32; 3]; 3],
    handle: Option<BitmapHandle>,
    is_repeating: bool,
    is_smoothed: bool,
}

struct Mesh {
    storage_bytes: usize,
    gl: Arc<glow::Context>,
    draws: Vec<Draw>,
}

impl std::fmt::Debug for Mesh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mesh").field("draws", &self.draws).finish()
    }
}

impl Drop for Mesh {
    fn drop(&mut self) {
        unsafe {
            for draw in &self.draws {
                self.gl.delete_vertex_array(draw.vao);
                if let Some(vb) = draw.vertex_buffer {
                    self.gl.delete_buffer(vb);
                }
                self.gl.delete_buffer(draw.index_buffer);
            }
        }
    }
}

impl ShapeHandleImpl for Mesh {}

fn as_mesh(handle: &ShapeHandle) -> &Mesh {
    <dyn Any>::downcast_ref(&*handle.0).expect("Shape handle must be a Mesh")
}

#[derive(Debug)]
struct Draw {
    bounds: [f32; 4],
    draw_type: DrawType,
    vao: glow::VertexArray,
    vertex_buffer: Option<glow::Buffer>,
    index_buffer: glow::Buffer,
    num_indices: i32,
    num_mask_indices: i32,
}

#[derive(Debug)]
enum DrawType {
    Color,
    Gradient(Box<Gradient>),
    Bitmap(BitmapDraw),
}

#[derive(Debug)]
struct ReadbackPbo {
    buffer: glow::Buffer,
    size_bytes: usize,
}

#[derive(Debug)]
struct UploadPbo {
    buffer: glow::Buffer,
    size_bytes: usize,
    fence: Option<glow::Fence>,
}

#[derive(Debug)]
struct TextureResource {
    texture: glow::Texture,
    recyclable: bool,
    weak: Weak<RegistryData>,
}

#[derive(Debug)]
struct PendingReadback {
    pbo: glow::Buffer,
    size_bytes: usize,
    fence: glow::Fence,
    width: u32,
    height: u32,
    token: Arc<()>,
}

#[derive(Debug)]
struct StencilBuffer {
    renderbuffer: glow::Renderbuffer,
    width: i32,
    height: i32,
}

#[derive(Clone, Copy, Debug)]
enum GlTarget {
    DefaultFramebuffer,
    Texture(glow::Texture),
}

#[derive(Clone, Copy, Debug)]
struct GlSurface {
    target: GlTarget,
    width: i32,
    height: i32,
    clear_color: Option<[f32; 4]>,
    y_flip: bool,
    use_stencil: bool,
}

#[derive(Debug)]
struct GlSurfaceState {
    renderbuffer_width: i32,
    renderbuffer_height: i32,
    view_matrix: [[f32; 4]; 4],
    blend_modes: Vec<RenderBlendMode>,
}

#[derive(Debug)]
struct ScratchTexture {
    texture: glow::Texture,
    width: u32,
    height: u32,
}

#[derive(Debug, Default)]
struct GlReadbackState {
    deferred: Option<(BitmapHandle, PixelRegion)>,
    readback_id: Option<u64>,
    width: u32,
    original_width: u32,
    original_height: u32,
    _token: Option<Arc<()>>,
    fallback_pixel_data: Option<Vec<u8>>,
}

#[derive(Debug)]
struct GlSyncHandle(Arc<Mutex<GlReadbackState>>);

impl SyncHandle for GlSyncHandle {}

impl GlRenderBackend {
    pub unsafe fn new(
        gl: glow::Context,
        width: u32,
        height: u32,
        quality: StageQuality,
    ) -> Result<Self, BitmapError> {
        let gl = Arc::new(gl);
        unsafe {
            gl.enable(glow::BLEND);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
        }

        let max_texture_size =
            unsafe { gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) }.max(1) as u32;

        let color_vertex = Self::compile_shader(&gl, glow::VERTEX_SHADER, COLOR_VERTEX_GLSL)?;
        let texture_vertex = Self::compile_shader(&gl, glow::VERTEX_SHADER, TEXTURE_VERTEX_GLSL)?;
        let color_fragment = Self::compile_draw_fragment(&gl, COLOR_FRAGMENT_GLSL)?;
        let bitmap_fragment =
            Self::compile_draw_fragment(&gl, BITMAP_FRAGMENT_GLSL)?;
        let gradient_fragment =
            Self::compile_draw_fragment(&gl, GRADIENT_FRAGMENT_GLSL)?;
        let filter_common_vertex =
            Self::compile_shader(&gl, glow::VERTEX_SHADER, FILTER_COMMON_VERTEX_GLSL)?;
        let filter_blur_vertex =
            Self::compile_shader(&gl, glow::VERTEX_SHADER, FILTER_BLUR_VERTEX_GLSL)?;
        let filter_glow_vertex =
            Self::compile_shader(&gl, glow::VERTEX_SHADER, FILTER_GLOW_VERTEX_GLSL)?;
        let filter_bevel_vertex =
            Self::compile_shader(&gl, glow::VERTEX_SHADER, FILTER_BEVEL_VERTEX_GLSL)?;
        let filter_displacement_vertex = Self::compile_shader(
            &gl,
            glow::VERTEX_SHADER,
            FILTER_DISPLACEMENT_MAP_VERTEX_GLSL,
        )?;
        let filter_blur_fragment =
            Self::compile_shader(&gl, glow::FRAGMENT_SHADER, FILTER_BLUR_FRAGMENT_GLSL)?;
        let filter_glow_fragment =
            Self::compile_shader(&gl, glow::FRAGMENT_SHADER, FILTER_GLOW_FRAGMENT_GLSL)?;
        let filter_color_matrix_fragment = Self::compile_shader(
            &gl,
            glow::FRAGMENT_SHADER,
            FILTER_COLOR_MATRIX_FRAGMENT_GLSL,
        )?;
        let filter_bevel_fragment =
            Self::compile_shader(&gl, glow::FRAGMENT_SHADER, FILTER_BEVEL_FRAGMENT_GLSL)?;
        let filter_displacement_fragment = Self::compile_shader(
            &gl,
            glow::FRAGMENT_SHADER,
            FILTER_DISPLACEMENT_MAP_FRAGMENT_GLSL,
        )?;

        let color_program = ShaderProgram::new(&gl, &color_vertex, &color_fragment)?;
        let bitmap_program = ShaderProgram::new(&gl, &texture_vertex, &bitmap_fragment)?;
        let gradient_program = ShaderProgram::new(&gl, &texture_vertex, &gradient_fragment)?;
        let filter_blur_program = FilterProgram::new(
            &gl,
            &filter_blur_vertex,
            &filter_blur_fragment,
            &[
                "texture_sampler",
                "dir_x",
                "dir_y",
                "full_size",
                "m",
                "m2",
                "first_weight",
                "last_offset",
                "last_weight",
            ],
            &["position", "uv"],
        )?;
        let filter_glow_program = FilterProgram::new(
            &gl,
            &filter_glow_vertex,
            &filter_glow_fragment,
            &[
                "source_texture",
                "blur_texture",
                "glow_color",
                "strength",
                "inner",
                "knockout",
                "composite_source",
            ],
            &["position", "source_uv", "blur_uv"],
        )?;
        let filter_color_matrix_program = FilterProgram::new(
            &gl,
            &filter_common_vertex,
            &filter_color_matrix_fragment,
            &["texture_sampler", "color_matrix"],
            &["position", "uv"],
        )?;
        let filter_bevel_program = FilterProgram::new(
            &gl,
            &filter_bevel_vertex,
            &filter_bevel_fragment,
            &[
                "source_texture",
                "blur_texture",
                "highlight_color",
                "shadow_color",
                "strength",
                "bevel_type",
                "knockout",
                "composite_source",
            ],
            &["position", "source_uv", "blur_uv_left", "blur_uv_right"],
        )?;
        let filter_displacement_map_program = FilterProgram::new(
            &gl,
            &filter_displacement_vertex,
            &filter_displacement_fragment,
            &[
                "source_texture",
                "map_texture",
                "filter_color",
                "components_packed",
                "mode",
                "scale_x",
                "scale_y",
                "source_width",
                "source_height",
                "map_width",
                "map_height",
                "offset_x",
                "offset_y",
                "viewscale_x",
                "viewscale_y",
            ],
            &["position", "uv"],
        )?;

        unsafe {
            gl.delete_shader(color_vertex);
            gl.delete_shader(texture_vertex);
            gl.delete_shader(color_fragment);
            gl.delete_shader(bitmap_fragment);
            gl.delete_shader(gradient_fragment);
            gl.delete_shader(filter_common_vertex);
            gl.delete_shader(filter_blur_vertex);
            gl.delete_shader(filter_glow_vertex);
            gl.delete_shader(filter_bevel_vertex);
            gl.delete_shader(filter_displacement_vertex);
            gl.delete_shader(filter_blur_fragment);
            gl.delete_shader(filter_glow_fragment);
            gl.delete_shader(filter_color_matrix_fragment);
            gl.delete_shader(filter_bevel_fragment);
            gl.delete_shader(filter_displacement_fragment);
        }

        let filter_common_quad = Self::build_filter_quad(
            &gl,
            &filter_color_matrix_program,
            &[("position", 2, 16, 0), ("uv", 2, 16, 8)],
        )?;
        let filter_blur_quad = Self::build_filter_quad(
            &gl,
            &filter_blur_program,
            &[("position", 2, 16, 0), ("uv", 2, 16, 8)],
        )?;
        let filter_glow_quad = Self::build_filter_quad(
            &gl,
            &filter_glow_program,
            &[
                ("position", 2, 24, 0),
                ("source_uv", 2, 24, 8),
                ("blur_uv", 2, 24, 16),
            ],
        )?;
        let filter_bevel_quad = Self::build_filter_quad(
            &gl,
            &filter_bevel_program,
            &[
                ("position", 2, 32, 0),
                ("source_uv", 2, 32, 8),
                ("blur_uv_left", 2, 32, 16),
                ("blur_uv_right", 2, 32, 24),
            ],
        )?;
        let filter_displacement_quad = Self::build_filter_quad(
            &gl,
            &filter_displacement_map_program,
            &[("position", 2, 16, 0), ("uv", 2, 16, 8)],
        )?;

        let offscreen_fbo = unsafe {
            gl.create_framebuffer()
                .map_err(|_| GlError::UnableToCreateFrameBuffer)?
        };
        let offscreen_stencil_rbo = unsafe {
            gl.create_renderbuffer().map_err(|_| {
                BitmapError::Unimplemented("Unable to create offscreen stencil buffer".into())
            })?
        };

        let mut renderer = Self {
            gl,
            quality: quality,
            force_quality: quality,
            color_program,
            gradient_program,
            bitmap_program,
            filter_blur_program,
            filter_glow_program,
            filter_color_matrix_program,
            filter_bevel_program,
            filter_displacement_map_program,
            shape_tessellator: ShapeTessellator::new(),
            color_quad_draws: vec![],
            bitmap_quad_draws: vec![],
            filter_common_quad,
            filter_blur_quad,
            filter_glow_quad,
            filter_bevel_quad,
            filter_displacement_quad,
            renderbuffer_width: 1,
            renderbuffer_height: 1,
            view_matrix: [[0.0; 4]; 4],
            mask_state: MaskState::NoMask,
            num_masks: 0,
            mask_state_dirty: true,
            is_transparent: false,
            active_program: std::ptr::null(),
            blend_modes: vec![],
            mult_color: None,
            add_color: None,
            active_gradient: std::ptr::null(),
            active_bitmap_draw: std::ptr::null(),
            viewport_scale_factor: 1.0,
            max_texture_size,
            offscreen_fbo,
            offscreen_stencil_rbo,
            offscreen_stencil_size: (0, 0),
            stencil_buffer_pool: Vec::new(),
            active_texture_2d: Cell::new(None),
            active_vertex_array: Cell::new(None),
            pending_readbacks: HashMap::new(),
            deferred_readbacks: HashMap::new(),
            eager_readback: std::env::var_os("TRIMUI_EAGER_READBACK").is_some(),
            readbacks_deferred: 0,
            readbacks_resolved: 0,
            readbacks_preserved: 0,
            readbacks_cancelled: 0,
            last_cache_trim: Instant::now(),
            cache_bytes_evicted: 0,
            reusable_readback_pbos: Vec::new(),
            upload_pbos: Vec::new(),
            texture_resources: Vec::new(),
            profiled_meshes: Vec::new(),
            scratch_texture_pool: Vec::new(),
            validated_color_targets: HashSet::new(),
            color_target_fbos: HashMap::new(),
            color_target_use_counter: 0,
            profiled_submits: std::env::var_os("TRIMUI_PROFILE_FRAME").map(|_| 0),
            filter_vertex_data: HashMap::new(),
            released_cache_textures: Arc::new(Mutex::new(Vec::new())),
            next_readback_id: 1,
        };

        unsafe {
            renderer.gl.use_program(Some(renderer.bitmap_program.program));
        }
        renderer.bitmap_program.uniform1i(&renderer.gl, ShaderUniform::BitmapTexture, 0);
        for program in [&renderer.color_program, &renderer.bitmap_program, &renderer.gradient_program] {
            unsafe { renderer.gl.use_program(Some(program.program)); }
            program.uniform1i(&renderer.gl, ShaderUniform::DestinationTexture, 1);
        }
        unsafe {
            renderer.gl.use_program(None);
        }

        renderer.push_blend_mode(RenderBlendMode::Builtin(BlendMode::Normal));

        let mut color_quad_draws = renderer.build_quad_mesh(&renderer.color_program)?;
        let mut bitmap_quad_draws = renderer.build_quad_mesh(&renderer.bitmap_program)?;
        renderer.color_quad_draws.append(&mut color_quad_draws);
        renderer.bitmap_quad_draws.append(&mut bitmap_quad_draws);

        renderer.set_viewport_dimensions(ViewportDimensions {
            width: width.max(1),
            height: height.max(1),
            scale_factor: 1.0,
        });

        Ok(renderer)
    }

    fn supports_filter(filter: &Filter) -> bool {
        matches!(
            filter,
            Filter::BlurFilter(_)
                | Filter::GlowFilter(_)
                | Filter::DropShadowFilter(_)
                | Filter::ColorMatrixFilter(_)
                | Filter::BevelFilter(_)
                | Filter::DisplacementMapFilter(_)
        )
    }

    fn texture_scale(&self) -> f32 {
        match self.quality {
            StageQuality::Low => 0.5,
            StageQuality::Medium => 0.75,
            _ => 1.0,
        }
    }

    fn ensure_texture_size_supported(&self, width: u32, height: u32) -> Result<(), BitmapError> {
        if width > self.max_texture_size || height > self.max_texture_size {
            Err(BitmapError::TooLarge)
        } else {
            Ok(())
        }
    }

    fn build_quad_mesh(&self, program: &ShaderProgram) -> Result<Vec<Draw>, GlError> {
        let vao = self.create_vertex_array()?;

        let vertex_buffer = unsafe {
            self.gl
                .create_buffer()
                .map_err(|_| GlError::UnableToCreateBuffer)?
        };
        unsafe {
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertex_buffer));
            self.gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck::cast_slice(&[
                    Vertex {
                        position: [0.0, 0.0],
                        color: 0xffff_ffff,
                    },
                    Vertex {
                        position: [1.0, 0.0],
                        color: 0xffff_ffff,
                    },
                    Vertex {
                        position: [1.0, 1.0],
                        color: 0xffff_ffff,
                    },
                    Vertex {
                        position: [0.0, 1.0],
                        color: 0xffff_ffff,
                    },
                ]),
                glow::STATIC_DRAW,
            );
        }

        let index_buffer = unsafe {
            self.gl
                .create_buffer()
                .map_err(|_| GlError::UnableToCreateBuffer)?
        };
        unsafe {
            self.gl
                .bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(index_buffer));
            self.gl.buffer_data_u8_slice(
                glow::ELEMENT_ARRAY_BUFFER,
                bytemuck::cast_slice(&[0u32, 1, 2, 3]),
                glow::STATIC_DRAW,
            );
        }

        if program.vertex_position_location != 0xffff_ffff {
            unsafe {
                self.gl.vertex_attrib_pointer_f32(
                    program.vertex_position_location,
                    2,
                    glow::FLOAT,
                    false,
                    12,
                    0,
                );
                self.gl
                    .enable_vertex_attrib_array(program.vertex_position_location);
            }
        }

        if program.vertex_color_location != 0xffff_ffff {
            unsafe {
                self.gl.vertex_attrib_pointer_f32(
                    program.vertex_color_location,
                    4,
                    glow::UNSIGNED_BYTE,
                    true,
                    12,
                    8,
                );
                self.gl
                    .enable_vertex_attrib_array(program.vertex_color_location);
            }
        }

        self.bind_vertex_array(None);
        for i in program.num_vertex_attributes..NUM_VERTEX_ATTRIBUTES {
            unsafe {
                self.gl.disable_vertex_attrib_array(i);
            }
        }

        let draws = vec![Draw {
            bounds: [0.0, 0.0, 1.0, 1.0],
            draw_type: DrawType::Bitmap(BitmapDraw {
                matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                handle: None,
                is_smoothed: true,
                is_repeating: false,
            }),
            vao,
            vertex_buffer: Some(vertex_buffer),
            index_buffer,
            num_indices: 4,
            num_mask_indices: 4,
        }];

        Ok(draws)
    }

    fn compile_draw_fragment(gl: &glow::Context, source: &str) -> Result<glow::Shader, GlError> {
        let (declarations, main) = source.split_once("void main()").expect("draw shader main");
        Self::compile_shader(gl, glow::FRAGMENT_SHADER,
            &format!("{declarations}\n{BLEND_FRAGMENT_GLSL}\nvoid main(){main}"))
    }

    fn compile_shader(
        gl: &glow::Context,
        shader_type: u32,
        glsl_src: &str,
    ) -> Result<glow::Shader, GlError> {
        unsafe {
            let shader = gl
                .create_shader(shader_type)
                .map_err(|_| GlError::UnableToCreateShader)?;
            gl.shader_source(shader, glsl_src);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                let log = gl.get_shader_info_log(shader);
                log::error!("{log}");
            }
            Ok(shader)
        }
    }

    fn build_filter_quad(
        gl: &glow::Context,
        program: &FilterProgram,
        attributes: &[(&'static str, i32, i32, i32)],
    ) -> Result<FilterQuad, GlError> {
        unsafe {
            let vao = gl
                .create_vertex_array()
                .map_err(|_| GlError::UnableToCreateVAO)?;
            let vertex_buffer = gl
                .create_buffer()
                .map_err(|_| GlError::UnableToCreateBuffer)?;

            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertex_buffer));
            let buffer_size = attributes.iter().map(|(_, _, stride, _)| *stride).max().unwrap_or(0) * 4;
            gl.buffer_data_size(glow::ARRAY_BUFFER, buffer_size, glow::DYNAMIC_DRAW);
            for (name, size, stride, offset) in attributes {
                if let Some(location) = program.attribute(name) {
                    gl.vertex_attrib_pointer_f32(
                        location,
                        *size,
                        glow::FLOAT,
                        false,
                        *stride,
                        *offset,
                    );
                    gl.enable_vertex_attrib_array(location);
                }
            }
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);

            Ok(FilterQuad { vao, vertex_buffer })
        }
    }

    fn bind_texture_unit(&self, unit: u32, texture: glow::Texture) {
        unsafe {
            self.gl.active_texture(glow::TEXTURE0 + unit);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        }
        if unit == 0 {
            self.active_texture_2d.set(Some(texture));
        }
    }

    fn set_filter_texture_parameters(
        &self,
        unit: u32,
        texture: glow::Texture,
        filter: i32,
        wrap: i32,
    ) {
        self.bind_texture_unit(unit, texture);
        unsafe {
            self.gl
                .tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter);
            self.gl
                .tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter);
            self.gl
                .tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, wrap);
            self.gl
                .tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, wrap);
        }
    }

    fn create_filter_texture(&mut self, width: u32, height: u32) -> Result<glow::Texture, BitmapError> {
        self.ensure_texture_size_supported(width, height)?;

        let texture = unsafe {
            self.gl
                .create_texture()
                .map_err(|_| BitmapError::Unimplemented("Unable to create filter texture".into()))?
        };
        self.discard_color_target(texture);
        self.bind_texture_unit(0, texture);
        unsafe {
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                None,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
        }
        Ok(texture)
    }

    fn acquire_scratch_texture(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<ScratchTexture, BitmapError> {
        // A nearby size still requires glTexImage2D, which discards storage and
        // can stall the GPU. Retain exact dimensions, with oldest entries first.
        if let Some(index) = self
            .scratch_texture_pool
            .iter()
            .position(|texture| texture.width == width && texture.height == height)
        {
            return Ok(self.scratch_texture_pool.remove(index));
        }

        Ok(ScratchTexture {
            texture: self.create_filter_texture(width, height)?,
            width,
            height,
        })
    }

    fn wait_for_upload_pbo(&self, pbo: &mut UploadPbo) -> Result<(), BitmapError> {
        if let Some(fence) = pbo.fence.take() {
            loop {
                let status = unsafe {
                    self.gl.client_wait_sync(fence, glow::SYNC_FLUSH_COMMANDS_BIT, READBACK_WAIT_SLICE_NS)
                };
                if status == glow::ALREADY_SIGNALED || status == glow::CONDITION_SATISFIED {
                    break;
                }
                if status == glow::WAIT_FAILED {
                    unsafe {
                        self.gl.delete_sync(fence);
                        self.gl.delete_buffer(pbo.buffer);
                    }
                    return Err(BitmapError::Unimplemented("Upload PBO wait failed".into()));
                }
                std::thread::yield_now();
            }
            unsafe {
                self.gl.delete_sync(fence);
            }
        }
        Ok(())
    }

    fn acquire_upload_pbo(&mut self) -> Result<UploadPbo, BitmapError> {
        if let Some(index) = self.upload_pbos.iter().position(|pbo| {
            pbo.fence.map_or(true, |fence| {
                let status = unsafe { self.gl.client_wait_sync(fence, 0, 0) };
                status == glow::ALREADY_SIGNALED || status == glow::CONDITION_SATISFIED
            })
        }) {
            let mut pbo = self.upload_pbos.swap_remove(index);
            self.wait_for_upload_pbo(&mut pbo)?;
            return Ok(pbo);
        }

        if self.upload_pbos.len() < MAX_UPLOAD_PBOS {
            let buffer = unsafe {
                self.gl.create_buffer().map_err(|_| {
                    BitmapError::Unimplemented("Unable to create pixel unpack buffer".into())
                })?
            };
            return Ok(UploadPbo {
                buffer,
                size_bytes: 0,
                fence: None,
            });
        }

        let mut pbo = self.upload_pbos.swap_remove(0);
        self.wait_for_upload_pbo(&mut pbo)?;
        Ok(pbo)
    }

    fn upload_bitmap_pbo(
        &mut self,
        bitmap: &Bitmap<'_>,
        texture_width: u32,
        texture_height: u32,
        region: PixelRegion,
        allocate: bool,
    ) -> Result<(), BitmapError> {
        let mut pbo = match self.acquire_upload_pbo() {
            Ok(pbo) => pbo,
            Err(error) => return Err(error),
        };
        let byte_len = rgba_texture_bytes(region.width(), region.height());
        unsafe {
            if allocate {
                self.gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
                self.gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    texture_width as i32,
                    texture_height as i32,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    None,
                );
            }
            self.gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, Some(pbo.buffer));
            if pbo.size_bytes < byte_len || oversized_upload_pbo(pbo.size_bytes, byte_len) {
                self.gl.buffer_data_size(glow::PIXEL_UNPACK_BUFFER, byte_len as i32, glow::STREAM_DRAW);
                pbo.size_bytes = byte_len;
            }
            let ptr = self.gl.map_buffer_range(
                glow::PIXEL_UNPACK_BUFFER,
                0,
                byte_len as i32,
                glow::MAP_WRITE_BIT | glow::MAP_INVALIDATE_BUFFER_BIT,
            );
            if ptr.is_null() {
                self.gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
                self.gl.delete_buffer(pbo.buffer);
                return Err(BitmapError::Unimplemented("Failed to map upload PBO".into()));
            }
            let upload_slice = std::slice::from_raw_parts_mut(ptr, byte_len);
            write_bitmap_rgba_region_to_slice(
                upload_slice,
                bitmap,
                texture_width,
                texture_height,
                region,
            );
            self.gl.unmap_buffer(glow::PIXEL_UNPACK_BUFFER);
            self.gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                region.x_min as i32,
                region.y_min as i32,
                region.width() as i32,
                region.height() as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::BufferOffset(0),
            );
            pbo.fence = match self.gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0) {
                Ok(fence) => Some(fence),
                Err(error) => {
                    self.gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
                    self.gl.delete_buffer(pbo.buffer);
                    return Err(BitmapError::Unimplemented(error.into()));
                }
            };
            self.gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
        }
        self.upload_pbos.push(pbo);
        Ok(())
    }

    fn upload_bitmap_region(
        &mut self,
        bitmap: &Bitmap<'_>,
        texture_width: u32,
        texture_height: u32,
        region: PixelRegion,
        allocate: bool,
    ) -> Result<(), BitmapError> {
        if !allocate
            && bitmap.format() == BitmapFormat::Rgba
            && bitmap.width() == texture_width
            && bitmap.height() == texture_height
            && rgba_texture_bytes(region.width(), region.height()) <= DIRECT_RGBA_UPLOAD_MAX_BYTES
        {
            unsafe {
                self.gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, bitmap.width() as i32);
                self.gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, region.x_min as i32);
                self.gl.pixel_store_i32(glow::UNPACK_SKIP_ROWS, region.y_min as i32);
                self.gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    region.x_min as i32,
                    region.y_min as i32,
                    region.width() as i32,
                    region.height() as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(bitmap.data()),
                );
                self.gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
                self.gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, 0);
                self.gl.pixel_store_i32(glow::UNPACK_SKIP_ROWS, 0);
            }
            return Ok(());
        }
        self.upload_bitmap_pbo(
            bitmap,
            texture_width,
            texture_height,
            region,
            allocate,
        )
    }

    fn release_scratch_texture(&mut self, texture: ScratchTexture) {
        if rgba_texture_bytes(texture.width, texture.height) > MAX_RETAINED_SCRATCH_TEXTURE_BYTES {
            self.discard_color_target(texture.texture);
            unsafe {
                self.gl.delete_texture(texture.texture);
            }
            return;
        }

        self.scratch_texture_pool.push(texture);
        while self.scratch_texture_pool.len() > MAX_SCRATCH_TEXTURES
            || scratch_texture_pool_bytes(&self.scratch_texture_pool) > MAX_SCRATCH_TEXTURE_BYTES
        {
            let evicted = self.scratch_texture_pool.remove(0);
            self.discard_color_target(evicted.texture);
            unsafe {
                self.gl.delete_texture(evicted.texture);
            }
        }
    }

    fn common_filter_vertices() -> [f32; 16] {
        [
            0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 0.0, 1.0,
        ]
    }

    fn common_filter_vertices_for_source(
        source_dimensions: (u32, u32),
        source_point: (u32, u32),
        source_size: (u32, u32),
    ) -> [f32; 16] {
        let source_width = source_dimensions.0.max(1) as f32;
        let source_height = source_dimensions.1.max(1) as f32;
        let left = source_point.0 as f32 / source_width;
        let top = source_point.1 as f32 / source_height;
        let right = (source_point.0 + source_size.0) as f32 / source_width;
        let bottom = (source_point.1 + source_size.1) as f32 / source_height;

        [
            0.0, 0.0, left, top, 1.0, 0.0, right, top, 1.0, 1.0, right, bottom, 0.0, 1.0, left,
            bottom,
        ]
    }

    fn glow_filter_vertices(offset: (f32, f32), width: u32, height: u32) -> [f32; 24] {
        let dx = if width == 0 {
            0.0
        } else {
            offset.0 / width as f32
        };
        let dy = if height == 0 {
            0.0
        } else {
            offset.1 / height as f32
        };
        [
            0.0,
            0.0,
            0.0,
            0.0,
            0.0 + dx,
            0.0 + dy,
            1.0,
            0.0,
            1.0,
            0.0,
            1.0 + dx,
            0.0 + dy,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0 + dx,
            1.0 + dy,
            0.0,
            1.0,
            0.0,
            1.0,
            0.0 + dx,
            1.0 + dy,
        ]
    }

    fn bevel_filter_vertices(offset: (f32, f32), width: u32, height: u32) -> [f32; 32] {
        let dx = if width == 0 {
            0.0
        } else {
            offset.0 / width as f32
        };
        let dy = if height == 0 {
            0.0
        } else {
            offset.1 / height as f32
        };
        [
            0.0,
            0.0,
            0.0,
            0.0,
            0.0 + dx,
            0.0 + dy,
            0.0 - dx,
            0.0 - dy,
            1.0,
            0.0,
            1.0,
            0.0,
            1.0 + dx,
            0.0 + dy,
            1.0 - dx,
            0.0 - dy,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0 + dx,
            1.0 + dy,
            1.0 - dx,
            1.0 - dy,
            0.0,
            1.0,
            0.0,
            1.0,
            0.0 + dx,
            1.0 + dy,
            0.0 - dx,
            1.0 - dy,
        ]
    }

    fn normalized_rgba(color: Color) -> [f32; 4] {
        [
            f32::from(color.r) / 255.0,
            f32::from(color.g) / 255.0,
            f32::from(color.b) / 255.0,
            f32::from(color.a) / 255.0,
        ]
    }

    fn premultiplied_rgba(color: Color) -> [f32; 4] {
        let mut color = Self::normalized_rgba(color);
        color[0] *= color[3];
        color[1] *= color[3];
        color[2] *= color[3];
        color
    }

    fn identity_color_matrix() -> [f32; 20] {
        [
            1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0,
        ]
    }

    fn pick_two_textures_excluding(
        textures: &[glow::Texture],
        excluded: &[glow::Texture],
    ) -> (glow::Texture, glow::Texture) {
        let mut picked = textures
            .iter()
            .copied()
            .filter(|texture| !excluded.iter().any(|excluded| excluded == texture));
        (
            picked.next().expect("missing first scratch texture"),
            picked.next().expect("missing second scratch texture"),
        )
    }

    fn pick_output_texture(
        destination: glow::Texture,
        textures: &[glow::Texture],
        excluded: &[glow::Texture],
    ) -> glow::Texture {
        if !excluded
            .iter()
            .any(|excluded_texture| *excluded_texture == destination)
        {
            return destination;
        }

        textures
            .iter()
            .copied()
            .find(|texture| {
                !excluded
                    .iter()
                    .any(|excluded_texture| excluded_texture == texture)
            })
            .expect("missing output texture")
    }

    fn ensure_filter_scratch_textures(
        &mut self,
        textures: &mut Vec<ScratchTexture>,
        width: u32,
        height: u32,
        count: usize,
    ) -> Result<(), BitmapError> {
        while textures.len() < count {
            textures.push(self.acquire_scratch_texture(width, height)?);
        }

        Ok(())
    }

    fn discard_color_target(&mut self, texture: glow::Texture) {
        self.validated_color_targets.remove(&texture);
        if let Some((fbo, _)) = self.color_target_fbos.remove(&texture) {
            unsafe {
                self.gl.delete_framebuffer(fbo);
            }
        }
    }

    fn bind_color_target(&mut self, texture: glow::Texture) -> Result<(), BitmapError> {
        self.preserve_deferred_readbacks(texture);
        self.color_target_use_counter = self.color_target_use_counter.saturating_add(1);
        if let Some((fbo, last_use)) = self.color_target_fbos.get_mut(&texture) {
            *last_use = self.color_target_use_counter;
            unsafe {
                self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(*fbo));
            }
        } else {
            if self.color_target_fbos.len() >= MAX_COLOR_TARGET_FBOS {
                let oldest = self.color_target_fbos.iter()
                    .min_by_key(|(_, (_, last_use))| *last_use)
                    .map(|(texture, _)| *texture);
                if let Some(oldest) = oldest {
                    // Evict only the framebuffer; its texture pixels stay alive.
                    self.discard_color_target(oldest);
                }
            }
            let fbo = unsafe { self.gl.create_framebuffer() }.map_err(|_| {
                BitmapError::Unimplemented("Unable to create color framebuffer".into())
            })?;
            unsafe {
                self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                self.gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D, Some(texture), 0,
                );
            }
            self.color_target_fbos.insert(texture, (fbo, self.color_target_use_counter));
        }
        let result = self.validate_color_target(texture);
        if result.is_err() {
            unsafe { self.gl.bind_framebuffer(glow::FRAMEBUFFER, None); }
        }
        result
    }

    fn update_filter_vertices(&mut self, buffer: glow::Buffer, vertices: &[u8]) {
        // Each filter owns a fixed quad VBO. Rewriting identical data while its
        // previous draw is still in flight introduces avoidable driver waits.
        let cached = self.filter_vertex_data.entry(buffer).or_default();
        if cached.as_slice() != vertices {
            unsafe {
                self.gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, vertices);
            }
            cached.clear();
            cached.extend_from_slice(vertices);
        }
    }

    // This certificate applies to a framebuffer with one 2D level-zero
    // color attachment and no stencil attachment. Storage changes and texture
    // deletion invalidate it; changes to pixel contents do not.
    fn validate_color_target(&mut self, texture: glow::Texture) -> Result<(), BitmapError> {
        if self.validated_color_targets.contains(&texture) {
            return Ok(());
        }
        let status = unsafe { self.gl.check_framebuffer_status(glow::FRAMEBUFFER) };
        if status != glow::FRAMEBUFFER_COMPLETE {
            return Err(BitmapError::Unimplemented(
                format!("Filter framebuffer not complete: {status:#x}").into(),
            ));
        }
        self.validated_color_targets.insert(texture);
        Ok(())
    }

    fn render_filter_to_texture_region<F>(
        &mut self,
        target_texture: glow::Texture,
        viewport_origin: (u32, u32),
        viewport_size: (u32, u32),
        program: glow::Program,
        quad_vao: glow::VertexArray,
        quad_vertex_buffer: glow::Buffer,
        vertex_data: &[u8],
        configure: F,
    ) -> Result<(), BitmapError>
    where
        F: FnOnce(&mut Self) -> Result<(), BitmapError>,
    {
        let saved_width = self.renderbuffer_width;
        let saved_height = self.renderbuffer_height;

        self.bind_color_target(target_texture)?;
        unsafe {
            self.gl.viewport(
                viewport_origin.0 as i32,
                viewport_origin.1 as i32,
                viewport_size.0 as i32,
                viewport_size.1 as i32,
            );
            self.gl.disable(glow::STENCIL_TEST);
            self.gl.disable(glow::BLEND);
            self.gl.color_mask(true, true, true, true);
            self.gl.use_program(Some(program));
            self.gl.bind_vertex_array(Some(quad_vao));
            self.gl
                .bind_buffer(glow::ARRAY_BUFFER, Some(quad_vertex_buffer));
            self.update_filter_vertices(quad_vertex_buffer, vertex_data);
        }

        let result = (|| {
            self.validate_color_target(target_texture)?;

            configure(self)?;

            unsafe {
                self.gl.draw_arrays(glow::TRIANGLE_FAN, 0, 4);
            }

            Ok(())
        })();

        unsafe {
            self.gl.bind_vertex_array(None);
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.viewport(0, 0, saved_width, saved_height);
            self.gl.use_program(None);
            self.gl.enable(glow::BLEND);
            self.gl.active_texture(glow::TEXTURE0);
        }
        self.active_vertex_array.set(None);

        if let Some(blend_mode) = self.blend_modes.last().cloned() {
            self.apply_blend_mode(blend_mode);
        }
        self.active_program = std::ptr::null();
        self.active_texture_2d.set(None);
        self.mask_state_dirty = true;

        result
    }

    fn with_filter_fbo<F>(&mut self, f: F) -> Result<(), BitmapError>
    where
        F: FnOnce(&mut Self) -> Result<(), BitmapError>,
    {
        let saved_width = self.renderbuffer_width;
        let saved_height = self.renderbuffer_height;

        unsafe {
            self.gl.disable(glow::STENCIL_TEST);
            self.gl.disable(glow::BLEND);
            self.gl.color_mask(true, true, true, true);
        }

        let result = f(self);

        unsafe {
            self.gl.bind_vertex_array(None);
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.viewport(0, 0, saved_width, saved_height);
            self.gl.use_program(None);
            self.gl.enable(glow::BLEND);
            self.gl.active_texture(glow::TEXTURE0);
        }
        self.active_vertex_array.set(None);

        if let Some(blend_mode) = self.blend_modes.last().cloned() {
            self.apply_blend_mode(blend_mode);
        }
        self.active_program = std::ptr::null();
        self.active_texture_2d.set(None);
        self.mask_state_dirty = true;

        result
    }

    fn render_filter_pass<F>(
        &mut self,
        target_texture: glow::Texture,
        viewport_origin: (u32, u32),
        viewport_size: (u32, u32),
        program: glow::Program,
        quad_vao: glow::VertexArray,
        quad_vertex_buffer: glow::Buffer,
        vertex_data: &[u8],
        configure: F,
    ) -> Result<(), BitmapError>
    where
        F: FnOnce(&mut Self) -> Result<(), BitmapError>,
    {
        self.bind_color_target(target_texture)?;
        unsafe {
            self.gl.viewport(
                viewport_origin.0 as i32,
                viewport_origin.1 as i32,
                viewport_size.0 as i32,
                viewport_size.1 as i32,
            );
            self.gl.use_program(Some(program));
            self.gl.bind_vertex_array(Some(quad_vao));
            self.gl
                .bind_buffer(glow::ARRAY_BUFFER, Some(quad_vertex_buffer));
            self.update_filter_vertices(quad_vertex_buffer, vertex_data);
        }

        configure(self)?;

        unsafe {
            self.gl.draw_arrays(glow::TRIANGLE_FAN, 0, 4);
        }

        Ok(())
    }

    fn render_filter_to_texture<F>(
        &mut self,
        target_texture: glow::Texture,
        width: u32,
        height: u32,
        program: glow::Program,
        quad_vao: glow::VertexArray,
        quad_vertex_buffer: glow::Buffer,
        vertex_data: &[u8],
        configure: F,
    ) -> Result<(), BitmapError>
    where
        F: FnOnce(&mut Self) -> Result<(), BitmapError>,
    {
        self.render_filter_to_texture_region(
            target_texture,
            (0, 0),
            (width, height),
            program,
            quad_vao,
            quad_vertex_buffer,
            vertex_data,
            configure,
        )
    }

    fn blit_texture_region(
        &mut self,
        source_texture: glow::Texture,
        source_dimensions: (u32, u32),
        source_point: (u32, u32),
        source_size: (u32, u32),
        destination_texture: glow::Texture,
        destination_dimensions: (u32, u32),
        dest_point: (i32, i32),
    ) -> Result<bool, BitmapError> {
        let mut src_x = source_point.0;
        let mut src_y = source_point.1;
        let mut copy_width = source_size
            .0
            .min(source_dimensions.0.saturating_sub(source_point.0));
        let mut copy_height = source_size
            .1
            .min(source_dimensions.1.saturating_sub(source_point.1));

        if copy_width == 0 || copy_height == 0 {
            return Ok(false);
        }

        let mut dst_x = dest_point.0;
        let mut dst_y = dest_point.1;

        if dst_x < 0 {
            let offset = dst_x.unsigned_abs();
            if offset >= copy_width {
                return Ok(false);
            }
            src_x += offset;
            copy_width -= offset;
            dst_x = 0;
        }

        if dst_y < 0 {
            let offset = dst_y.unsigned_abs();
            if offset >= copy_height {
                return Ok(false);
            }
            src_y += offset;
            copy_height -= offset;
            dst_y = 0;
        }

        let dst_x = dst_x as u32;
        let dst_y = dst_y as u32;

        copy_width = copy_width.min(destination_dimensions.0.saturating_sub(dst_x));
        copy_height = copy_height.min(destination_dimensions.1.saturating_sub(dst_y));

        if copy_width == 0 || copy_height == 0 {
            return Ok(false);
        }

        let texture_sampler = self
            .filter_color_matrix_program
            .uniform("texture_sampler")
            .cloned();
        let color_matrix = self
            .filter_color_matrix_program
            .uniform("color_matrix")
            .cloned();
        let program = self.filter_color_matrix_program.program;
        let quad = (
            self.filter_common_quad.vao,
            self.filter_common_quad.vertex_buffer,
        );
        let vertices = Self::common_filter_vertices_for_source(
            source_dimensions,
            (src_x, src_y),
            (copy_width, copy_height),
        );

        self.render_filter_to_texture_region(
            destination_texture,
            (dst_x, dst_y),
            (copy_width, copy_height),
            program,
            quad.0,
            quad.1,
            bytemuck::cast_slice(&vertices),
            |backend| {
                backend.set_filter_texture_parameters(
                    0,
                    source_texture,
                    glow::LINEAR as i32,
                    glow::CLAMP_TO_EDGE as i32,
                );
                unsafe {
                    backend.gl.uniform_1_i32(texture_sampler.as_ref(), 0);
                    backend
                        .gl
                        .uniform_1_f32_slice(color_matrix.as_ref(), &Self::identity_color_matrix());
                }
                Ok(())
            },
        )?;

        Ok(true)
    }

    fn blur_texture(
        &mut self,
        source_texture: glow::Texture,
        width: u32,
        height: u32,
        scratch_a: glow::Texture,
        scratch_b: glow::Texture,
        filter: &swf::BlurFilter,
    ) -> Result<glow::Texture, BitmapError> {
        let downsample = Self::blur_downsample_factor(width, height, filter);
        if downsample > 1 {
            return self.blur_texture_downsampled(
                source_texture,
                width,
                height,
                scratch_a,
                scratch_b,
                filter,
                downsample,
            );
        }

        self.blur_texture_passes(source_texture, width, height, scratch_a, scratch_b, filter, 1.0)
    }

    fn blur_downsample_factor(width: u32, height: u32, filter: &swf::BlurFilter) -> u32 {
        if width <= 2 || height <= 2 {
            return 1;
        }

        let strength = filter.blur_x.to_f32().max(filter.blur_y.to_f32());
        let mut factor = if strength >= DOWNSAMPLED_BLUR_THRESHOLD * 3.0 {
            MAX_BLUR_DOWNSAMPLE_FACTOR
        } else if strength >= DOWNSAMPLED_BLUR_THRESHOLD {
            2
        } else {
            1
        };
        let pixels = width as u64 * height as u64;
        let workload = pixels as f64
            * strength as f64
            * filter.num_passes().max(1) as f64;
        if workload >= BLUR_WORKLOAD_DOWNSAMPLE_4X {
            factor = factor.max(MAX_BLUR_DOWNSAMPLE_FACTOR);
        } else if workload >= BLUR_WORKLOAD_DOWNSAMPLE_2X {
            factor = factor.max(2);
        }
        if strength >= LARGE_BLUR_STRENGTH_THRESHOLD {
            if pixels >= VERY_LARGE_BLUR_PIXEL_THRESHOLD {
                factor = factor.max(MAX_BLUR_DOWNSAMPLE_FACTOR);
            } else if pixels >= LARGE_BLUR_PIXEL_THRESHOLD {
                factor = factor.max(2);
            }
        }

        while factor > 1 && (width < factor * 2 || height < factor * 2) {
            factor /= 2;
        }

        factor
    }

    fn blur_texture_downsampled(
        &mut self,
        source_texture: glow::Texture,
        width: u32,
        height: u32,
        scratch_a: glow::Texture,
        _scratch_b: glow::Texture,
        filter: &swf::BlurFilter,
        downsample: u32,
    ) -> Result<glow::Texture, BitmapError> {
        let small_width = ((width + downsample - 1) / downsample).max(1);
        let small_height = ((height + downsample - 1) / downsample).max(1);
        let small_a = self.acquire_scratch_texture(small_width, small_height)?;
        let small_b = match self.acquire_scratch_texture(small_width, small_height) {
            Ok(texture) => texture,
            Err(error) => {
                self.release_scratch_texture(small_a);
                return Err(error);
            }
        };
        let small_a_texture = small_a.texture;
        let small_b_texture = small_b.texture;

        let result = (|| {
            // The copy helper preserves pixel dimensions; use a full-UV pass
            // with the destination viewport to resample the entire image.
            self.run_color_matrix_filter(
                source_texture,
                small_a_texture,
                small_width,
                small_height,
                &swf::ColorMatrixFilter::default(),
            )?;

            let blurred = self.blur_texture_passes(
                small_a_texture,
                small_width,
                small_height,
                small_b_texture,
                small_a_texture,
                filter,
                downsample as f32,
            )?;

            self.run_color_matrix_filter(
                blurred,
                scratch_a,
                width,
                height,
                &swf::ColorMatrixFilter::default(),
            )?;

            Ok(scratch_a)
        })();

        self.release_scratch_texture(small_a);
        self.release_scratch_texture(small_b);

        result
    }

    fn blur_texture_passes(
        &mut self,
        source_texture: glow::Texture,
        width: u32,
        height: u32,
        scratch_a: glow::Texture,
        scratch_b: glow::Texture,
        filter: &swf::BlurFilter,
        blur_scale: f32,
    ) -> Result<glow::Texture, BitmapError> {
        let texture_sampler = self.filter_blur_program.uniform("texture_sampler").cloned();
        let dir_x = self.filter_blur_program.uniform("dir_x").cloned();
        let dir_y = self.filter_blur_program.uniform("dir_y").cloned();
        let full_size = self.filter_blur_program.uniform("full_size").cloned();
        let m = self.filter_blur_program.uniform("m").cloned();
        let m2 = self.filter_blur_program.uniform("m2").cloned();
        let first_weight = self.filter_blur_program.uniform("first_weight").cloned();
        let last_offset = self.filter_blur_program.uniform("last_offset").cloned();
        let last_weight = self.filter_blur_program.uniform("last_weight").cloned();
        let program = self.filter_blur_program.program;
        let quad = (
            self.filter_blur_quad.vao,
            self.filter_blur_quad.vertex_buffer,
        );
        let vertices = Self::common_filter_vertices();
        let mut current = source_texture;
        let mut destination = scratch_a;
        let mut alternate = scratch_b;
        let mut changed = false;

        self.with_filter_fbo(|backend| {
            for _ in 0..(filter.num_passes() as usize) {
                for horizontal in [true, false] {
                    let strength = if horizontal {
                        filter.blur_x.to_f32()
                    } else {
                        filter.blur_y.to_f32()
                    };
                    let kernel_size = (strength / blur_scale).min(255.0);
                    if kernel_size <= 1.0 {
                        continue;
                    }

                    let radius = (kernel_size - 1.0) / 2.0;
                    let m_value = radius.ceil() - 1.0;
                    let alpha = ((radius - m_value) * 255.0).floor() / 255.0;
                    let last_offset_value = 1.0 / ((1.0 / alpha) + 1.0);
                    let last_weight_value = alpha + 1.0;
                    let direction = if horizontal {
                        (1.0 / width as f32, 0.0)
                    } else {
                        (0.0, 1.0 / height as f32)
                    };

                    backend.render_filter_pass(
                        destination,
                        (0, 0),
                        (width, height),
                        program,
                        quad.0,
                        quad.1,
                        bytemuck::cast_slice(&vertices),
                        |b| {
                            b.set_filter_texture_parameters(
                                0,
                                current,
                                glow::LINEAR as i32,
                                glow::CLAMP_TO_EDGE as i32,
                            );
                            unsafe {
                                b.gl.uniform_1_i32(texture_sampler.as_ref(), 0);
                                b.gl.uniform_1_f32(dir_x.as_ref(), direction.0);
                                b.gl.uniform_1_f32(dir_y.as_ref(), direction.1);
                                b.gl.uniform_1_f32(full_size.as_ref(), kernel_size);
                                b.gl.uniform_1_f32(m.as_ref(), m_value);
                                b.gl.uniform_1_f32(m2.as_ref(), m_value * 2.0);
                                b.gl.uniform_1_f32(first_weight.as_ref(), alpha);
                                b.gl.uniform_1_f32(last_offset.as_ref(), last_offset_value);
                                b.gl.uniform_1_f32(last_weight.as_ref(), last_weight_value);
                            }
                            Ok(())
                        },
                    )?;

                    changed = true;
                    current = destination;
                    std::mem::swap(&mut destination, &mut alternate);
                }
            }
            Ok(())
        })?;

        Ok(if changed { current } else { source_texture })
    }

    fn run_color_matrix_filter(
        &mut self,
        source_texture: glow::Texture,
        destination_texture: glow::Texture,
        width: u32,
        height: u32,
        filter: &swf::ColorMatrixFilter,
    ) -> Result<(), BitmapError> {
        let texture_sampler = self
            .filter_color_matrix_program
            .uniform("texture_sampler")
            .cloned();
        let color_matrix = self
            .filter_color_matrix_program
            .uniform("color_matrix")
            .cloned();
        let program = self.filter_color_matrix_program.program;
        let quad = (
            self.filter_common_quad.vao,
            self.filter_common_quad.vertex_buffer,
        );
        let vertices = Self::common_filter_vertices();

        self.render_filter_to_texture(
            destination_texture,
            width,
            height,
            program,
            quad.0,
            quad.1,
            bytemuck::cast_slice(&vertices),
            |backend| {
                backend.set_filter_texture_parameters(
                    0,
                    source_texture,
                    glow::LINEAR as i32,
                    glow::CLAMP_TO_EDGE as i32,
                );
                unsafe {
                    backend.gl.uniform_1_i32(texture_sampler.as_ref(), 0);
                    backend
                        .gl
                        .uniform_1_f32_slice(color_matrix.as_ref(), &filter.matrix);
                }
                Ok(())
            },
        )
    }

    fn run_glow_filter(
        &mut self,
        source_texture: glow::Texture,
        destination_texture: glow::Texture,
        width: u32,
        height: u32,
        scratch_a: glow::Texture,
        scratch_b: glow::Texture,
        filter: &swf::GlowFilter,
        offset: (f32, f32),
    ) -> Result<(), BitmapError> {
        let blurred_texture = self.blur_texture(
            source_texture,
            width,
            height,
            scratch_a,
            scratch_b,
            &filter.inner_blur_filter(),
        )?;
        let source_uniform = self.filter_glow_program.uniform("source_texture").cloned();
        let blur_uniform = self.filter_glow_program.uniform("blur_texture").cloned();
        let glow_color = self.filter_glow_program.uniform("glow_color").cloned();
        let strength = self.filter_glow_program.uniform("strength").cloned();
        let inner = self.filter_glow_program.uniform("inner").cloned();
        let knockout = self.filter_glow_program.uniform("knockout").cloned();
        let composite_source = self
            .filter_glow_program
            .uniform("composite_source")
            .cloned();
        let program = self.filter_glow_program.program;
        let quad = (
            self.filter_glow_quad.vao,
            self.filter_glow_quad.vertex_buffer,
        );
        let vertices = Self::glow_filter_vertices(offset, width, height);
        let color = Self::normalized_rgba(filter.color);

        self.render_filter_to_texture(
            destination_texture,
            width,
            height,
            program,
            quad.0,
            quad.1,
            bytemuck::cast_slice(&vertices),
            |backend| {
                backend.set_filter_texture_parameters(
                    0,
                    source_texture,
                    glow::NEAREST as i32,
                    glow::CLAMP_TO_EDGE as i32,
                );
                backend.set_filter_texture_parameters(
                    1,
                    blurred_texture,
                    glow::NEAREST as i32,
                    glow::CLAMP_TO_EDGE as i32,
                );
                unsafe {
                    backend.gl.uniform_1_i32(source_uniform.as_ref(), 0);
                    backend.gl.uniform_1_i32(blur_uniform.as_ref(), 1);
                    backend.gl.uniform_4_f32_slice(glow_color.as_ref(), &color);
                    backend
                        .gl
                        .uniform_1_f32(strength.as_ref(), filter.strength.to_f32());
                    backend
                        .gl
                        .uniform_1_i32(inner.as_ref(), if filter.is_inner() { 1 } else { 0 });
                    backend
                        .gl
                        .uniform_1_i32(knockout.as_ref(), if filter.is_knockout() { 1 } else { 0 });
                    backend.gl.uniform_1_i32(
                        composite_source.as_ref(),
                        if filter.composite_source() { 1 } else { 0 },
                    );
                }
                Ok(())
            },
        )
    }

    fn run_bevel_filter(
        &mut self,
        source_texture: glow::Texture,
        destination_texture: glow::Texture,
        width: u32,
        height: u32,
        scratch_a: glow::Texture,
        scratch_b: glow::Texture,
        filter: &swf::BevelFilter,
    ) -> Result<(), BitmapError> {
        let blurred_texture = self.blur_texture(
            source_texture,
            width,
            height,
            scratch_a,
            scratch_b,
            &filter.inner_blur_filter(),
        )?;
        let source_uniform = self.filter_bevel_program.uniform("source_texture").cloned();
        let blur_uniform = self.filter_bevel_program.uniform("blur_texture").cloned();
        let highlight_color = self
            .filter_bevel_program
            .uniform("highlight_color")
            .cloned();
        let shadow_color = self.filter_bevel_program.uniform("shadow_color").cloned();
        let strength = self.filter_bevel_program.uniform("strength").cloned();
        let bevel_type = self.filter_bevel_program.uniform("bevel_type").cloned();
        let knockout = self.filter_bevel_program.uniform("knockout").cloned();
        let composite_source = self
            .filter_bevel_program
            .uniform("composite_source")
            .cloned();
        let program = self.filter_bevel_program.program;
        let quad = (
            self.filter_bevel_quad.vao,
            self.filter_bevel_quad.vertex_buffer,
        );
        let distance = filter.distance.to_f32();
        let angle = filter.angle.to_f32();
        let vertices = Self::bevel_filter_vertices(
            (angle.cos() * distance, angle.sin() * distance),
            width,
            height,
        );
        let highlight = Self::premultiplied_rgba(filter.highlight_color);
        let shadow = Self::premultiplied_rgba(filter.shadow_color);

        self.render_filter_to_texture(
            destination_texture,
            width,
            height,
            program,
            quad.0,
            quad.1,
            bytemuck::cast_slice(&vertices),
            |backend| {
                backend.set_filter_texture_parameters(
                    0,
                    source_texture,
                    glow::NEAREST as i32,
                    glow::CLAMP_TO_EDGE as i32,
                );
                backend.set_filter_texture_parameters(
                    1,
                    blurred_texture,
                    glow::NEAREST as i32,
                    glow::CLAMP_TO_EDGE as i32,
                );
                unsafe {
                    backend.gl.uniform_1_i32(source_uniform.as_ref(), 0);
                    backend.gl.uniform_1_i32(blur_uniform.as_ref(), 1);
                    backend
                        .gl
                        .uniform_4_f32_slice(highlight_color.as_ref(), &highlight);
                    backend
                        .gl
                        .uniform_4_f32_slice(shadow_color.as_ref(), &shadow);
                    backend
                        .gl
                        .uniform_1_f32(strength.as_ref(), filter.strength.to_f32());
                    backend.gl.uniform_1_i32(
                        bevel_type.as_ref(),
                        if filter.is_on_top() {
                            2
                        } else if filter.is_inner() {
                            1
                        } else {
                            0
                        },
                    );
                    backend
                        .gl
                        .uniform_1_i32(knockout.as_ref(), if filter.is_knockout() { 1 } else { 0 });
                    backend.gl.uniform_1_i32(composite_source.as_ref(), 1);
                }
                Ok(())
            },
        )
    }

    fn run_displacement_map_filter(
        &mut self,
        source_texture: glow::Texture,
        destination_texture: glow::Texture,
        width: u32,
        height: u32,
        filter: &ruffle_render::filters::DisplacementMapFilter,
    ) -> Result<bool, BitmapError> {
        let map_handle = match &filter.map_bitmap {
            Some(handle) => handle,
            None => return Ok(false),
        };
        let map = as_registry_data(map_handle);
        let source_uniform = self
            .filter_displacement_map_program
            .uniform("source_texture")
            .cloned();
        let map_uniform = self
            .filter_displacement_map_program
            .uniform("map_texture")
            .cloned();
        let filter_color = self
            .filter_displacement_map_program
            .uniform("filter_color")
            .cloned();
        let components_packed = self
            .filter_displacement_map_program
            .uniform("components_packed")
            .cloned();
        let mode = self
            .filter_displacement_map_program
            .uniform("mode")
            .cloned();
        let scale_x = self
            .filter_displacement_map_program
            .uniform("scale_x")
            .cloned();
        let scale_y = self
            .filter_displacement_map_program
            .uniform("scale_y")
            .cloned();
        let source_width = self
            .filter_displacement_map_program
            .uniform("source_width")
            .cloned();
        let source_height = self
            .filter_displacement_map_program
            .uniform("source_height")
            .cloned();
        let map_width = self
            .filter_displacement_map_program
            .uniform("map_width")
            .cloned();
        let map_height = self
            .filter_displacement_map_program
            .uniform("map_height")
            .cloned();
        let offset_x = self
            .filter_displacement_map_program
            .uniform("offset_x")
            .cloned();
        let offset_y = self
            .filter_displacement_map_program
            .uniform("offset_y")
            .cloned();
        let viewscale_x = self
            .filter_displacement_map_program
            .uniform("viewscale_x")
            .cloned();
        let viewscale_y = self
            .filter_displacement_map_program
            .uniform("viewscale_y")
            .cloned();
        let program = self.filter_displacement_map_program.program;
        let quad = (
            self.filter_displacement_quad.vao,
            self.filter_displacement_quad.vertex_buffer,
        );
        let vertices = Self::common_filter_vertices();
        let color = Self::normalized_rgba(filter.color);

        self.render_filter_to_texture(
            destination_texture,
            width,
            height,
            program,
            quad.0,
            quad.1,
            bytemuck::cast_slice(&vertices),
            |backend| {
                backend.set_filter_texture_parameters(
                    0,
                    source_texture,
                    glow::LINEAR as i32,
                    glow::CLAMP_TO_EDGE as i32,
                );
                backend.set_filter_texture_parameters(
                    1,
                    map.texture,
                    glow::NEAREST as i32,
                    glow::CLAMP_TO_EDGE as i32,
                );
                unsafe {
                    backend.gl.uniform_1_i32(source_uniform.as_ref(), 0);
                    backend.gl.uniform_1_i32(map_uniform.as_ref(), 1);
                    backend
                        .gl
                        .uniform_4_f32_slice(filter_color.as_ref(), &color);
                    backend.gl.uniform_1_u32(
                        components_packed.as_ref(),
                        ((filter.component_x as u32) << 8) | (filter.component_y as u32),
                    );
                    backend.gl.uniform_1_u32(
                        mode.as_ref(),
                        match filter.mode {
                            DisplacementMapFilterMode::Wrap => 0,
                            DisplacementMapFilterMode::Clamp => 1,
                            DisplacementMapFilterMode::Ignore => 2,
                            DisplacementMapFilterMode::Color => 3,
                        },
                    );
                    backend.gl.uniform_1_f32(scale_x.as_ref(), filter.scale_x);
                    backend.gl.uniform_1_f32(scale_y.as_ref(), filter.scale_y);
                    backend
                        .gl
                        .uniform_1_f32(source_width.as_ref(), width as f32);
                    backend
                        .gl
                        .uniform_1_f32(source_height.as_ref(), height as f32);
                    backend
                        .gl
                        .uniform_1_f32(map_width.as_ref(), map.width.get() as f32);
                    backend
                        .gl
                        .uniform_1_f32(map_height.as_ref(), map.height.get() as f32);
                    backend
                        .gl
                        .uniform_1_f32(offset_x.as_ref(), filter.map_point.0 as f32);
                    backend
                        .gl
                        .uniform_1_f32(offset_y.as_ref(), filter.map_point.1 as f32);
                    backend
                        .gl
                        .uniform_1_f32(viewscale_x.as_ref(), filter.viewscale_x);
                    backend
                        .gl
                        .uniform_1_f32(viewscale_y.as_ref(), filter.viewscale_y);
                }
                Ok(())
            },
        )?;

        Ok(true)
    }

    fn blit_texture(
        &mut self,
        source_texture: glow::Texture,
        destination_texture: glow::Texture,
        width: u32,
        height: u32,
    ) -> Result<(), BitmapError> {
        self.run_color_matrix_filter(
            source_texture,
            destination_texture,
            width,
            height,
            &swf::ColorMatrixFilter {
                matrix: Self::identity_color_matrix(),
            },
        )
    }

    fn apply_cache_entry_filters(
        &mut self,
        destination_texture: glow::Texture,
        width: u32,
        height: u32,
        filters: &[Filter],
    ) -> Result<(), BitmapError> {
        let mut temp_textures = Vec::new();
        let mut current = destination_texture;
        let mut result = Ok(());

        for filter in filters {
            if filter.impotent() {
                continue;
            }

            let step_result = match filter {
                Filter::BlurFilter(filter) => (|| {
                    let scratch_count = if current == destination_texture { 2 } else { 3 };
                    self.ensure_filter_scratch_textures(
                        &mut temp_textures,
                        width,
                        height,
                        scratch_count,
                    )?;
                    let temp_handles: Vec<_> =
                        temp_textures.iter().map(|texture| texture.texture).collect();
                    let (scratch_a, scratch_b) =
                        Self::pick_two_textures_excluding(&temp_handles, &[current]);
                    self.blur_texture(current, width, height, scratch_a, scratch_b, filter)
                        .map(|next| {
                            current = next;
                        })
                })(),
                Filter::GlowFilter(filter) => (|| {
                    self.ensure_filter_scratch_textures(&mut temp_textures, width, height, 3)?;
                    let temp_handles: Vec<_> =
                        temp_textures.iter().map(|texture| texture.texture).collect();
                    let (scratch_a, scratch_b) =
                        Self::pick_two_textures_excluding(&temp_handles, &[current]);
                    let output = Self::pick_output_texture(
                        destination_texture,
                        &temp_handles,
                        &[current, scratch_a, scratch_b],
                    );
                    self.run_glow_filter(
                        current,
                        output,
                        width,
                        height,
                        scratch_a,
                        scratch_b,
                        filter,
                        (0.0, 0.0),
                    )
                    .map(|_| {
                        current = output;
                    })
                })(),
                Filter::DropShadowFilter(filter) => (|| {
                    self.ensure_filter_scratch_textures(&mut temp_textures, width, height, 3)?;
                    let temp_handles: Vec<_> =
                        temp_textures.iter().map(|texture| texture.texture).collect();
                    let (scratch_a, scratch_b) =
                        Self::pick_two_textures_excluding(&temp_handles, &[current]);
                    let output = Self::pick_output_texture(
                        destination_texture,
                        &temp_handles,
                        &[current, scratch_a, scratch_b],
                    );
                    let distance = filter.distance.to_f32();
                    let angle = filter.angle.to_f32();
                    let glow_filter = filter.inner_glow_filter();
                    self.run_glow_filter(
                        current,
                        output,
                        width,
                        height,
                        scratch_a,
                        scratch_b,
                        &glow_filter,
                        (-angle.cos() * distance, -angle.sin() * distance),
                    )
                    .map(|_| {
                        current = output;
                    })
                })(),
                Filter::ColorMatrixFilter(filter) => (|| {
                    self.ensure_filter_scratch_textures(&mut temp_textures, width, height, 1)?;
                    let temp_handles: Vec<_> =
                        temp_textures.iter().map(|texture| texture.texture).collect();
                    let output =
                        Self::pick_output_texture(destination_texture, &temp_handles, &[current]);
                    self.run_color_matrix_filter(current, output, width, height, filter)
                        .map(|_| {
                            current = output;
                        })
                })(),
                Filter::BevelFilter(filter) => (|| {
                    self.ensure_filter_scratch_textures(&mut temp_textures, width, height, 3)?;
                    let temp_handles: Vec<_> =
                        temp_textures.iter().map(|texture| texture.texture).collect();
                    let (scratch_a, scratch_b) =
                        Self::pick_two_textures_excluding(&temp_handles, &[current]);
                    let output = Self::pick_output_texture(
                        destination_texture,
                        &temp_handles,
                        &[current, scratch_a, scratch_b],
                    );
                    self.run_bevel_filter(
                        current, output, width, height, scratch_a, scratch_b, filter,
                    )
                    .map(|_| {
                        current = output;
                    })
                })(),
                Filter::DisplacementMapFilter(filter) => (|| {
                    self.ensure_filter_scratch_textures(&mut temp_textures, width, height, 1)?;
                    let temp_handles: Vec<_> =
                        temp_textures.iter().map(|texture| texture.texture).collect();
                    let output =
                        Self::pick_output_texture(destination_texture, &temp_handles, &[current]);
                    self.run_displacement_map_filter(current, output, width, height, filter)
                        .map(|applied| {
                            if applied {
                                current = output;
                            }
                        })
                })(),
                unsupported => {
                    log::warn!("Unsupported cache filter on glow backend: {unsupported:?}");
                    Ok(())
                }
            };
            if let Err(error) = step_result {
                result = Err(error);
                break;
            }
        }

        if result.is_ok() && current != destination_texture {
            result = self.blit_texture(current, destination_texture, width, height);
        }

        for texture in temp_textures {
            self.release_scratch_texture(texture);
        }
        self.active_texture_2d.set(None);

        result
    }

    fn register_shape_internal(
        &mut self,
        shape: DistilledShape,
        bitmap_source: &dyn BitmapSource,
    ) -> Result<Mesh, GlError> {
        use ruffle_render::tessellator::DrawType as TessDrawType;

        let lyon_mesh = self
            .shape_tessellator
            .tessellate_shape(shape, bitmap_source);

        let mut storage_bytes = 0;
        let mut draws = Vec::with_capacity(lyon_mesh.draws.len());
        for draw in lyon_mesh.draws {
            let num_indices = draw.indices.len() as i32;
            let num_mask_indices = draw.mask_index_count as i32;

            let vao = self.create_vertex_array()?;
            let vertex_buffer = unsafe {
                self.gl
                    .create_buffer()
                    .map_err(|_| GlError::UnableToCreateBuffer)?
            };
            unsafe {
                self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertex_buffer));
            }

            let vertices: Vec<_> = draw.vertices.into_iter().map(Vertex::from).collect();
            let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
            for vertex in &vertices {
                bounds[0] = bounds[0].min(vertex.position[0]);
                bounds[1] = bounds[1].min(vertex.position[1]);
                bounds[2] = bounds[2].max(vertex.position[0]);
                bounds[3] = bounds[3].max(vertex.position[1]);
            }
            storage_bytes += vertices.len() * std::mem::size_of::<Vertex>()
                + draw.indices.len() * std::mem::size_of::<u32>();
            unsafe {
                self.gl.buffer_data_u8_slice(
                    glow::ARRAY_BUFFER,
                    bytemuck::cast_slice(&vertices),
                    glow::STATIC_DRAW,
                );
            }

            let index_buffer = unsafe {
                self.gl
                    .create_buffer()
                    .map_err(|_| GlError::UnableToCreateBuffer)?
            };
            unsafe {
                self.gl
                    .bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(index_buffer));
                self.gl.buffer_data_u8_slice(
                    glow::ELEMENT_ARRAY_BUFFER,
                    bytemuck::cast_slice(&draw.indices),
                    glow::STATIC_DRAW,
                );
            }

            let program = match draw.draw_type {
                TessDrawType::Color => &self.color_program,
                TessDrawType::Gradient { .. } => &self.gradient_program,
                TessDrawType::Bitmap(_) => &self.bitmap_program,
            };

            if program.vertex_position_location != 0xffff_ffff {
                unsafe {
                    self.gl.vertex_attrib_pointer_f32(
                        program.vertex_position_location,
                        2,
                        glow::FLOAT,
                        false,
                        12,
                        0,
                    );
                    self.gl
                        .enable_vertex_attrib_array(program.vertex_position_location);
                }
            }

            if program.vertex_color_location != 0xffff_ffff {
                unsafe {
                    self.gl.vertex_attrib_pointer_f32(
                        program.vertex_color_location,
                        4,
                        glow::UNSIGNED_BYTE,
                        true,
                        12,
                        8,
                    );
                    self.gl
                        .enable_vertex_attrib_array(program.vertex_color_location);
                }
            }

            let num_vertex_attributes = program.num_vertex_attributes;

            draws.push(match draw.draw_type {
                TessDrawType::Color => Draw {
                    bounds,
                    draw_type: DrawType::Color,
                    vao,
                    vertex_buffer: Some(vertex_buffer),
                    index_buffer,
                    num_indices,
                    num_mask_indices,
                },
                TessDrawType::Gradient { matrix, gradient } => Draw {
                    bounds,
                    draw_type: DrawType::Gradient(Box::new(Gradient::new(
                        lyon_mesh.gradients[gradient].clone(),
                        matrix,
                    ))),
                    vao,
                    vertex_buffer: Some(vertex_buffer),
                    index_buffer,
                    num_indices,
                    num_mask_indices,
                },
                TessDrawType::Bitmap(bitmap) => Draw {
                    bounds,
                    draw_type: DrawType::Bitmap(BitmapDraw {
                        matrix: bitmap.matrix,
                        handle: bitmap_source.bitmap_handle(bitmap.bitmap_id, self),
                        is_smoothed: bitmap.is_smoothed,
                        is_repeating: bitmap.is_repeating,
                    }),
                    vao,
                    vertex_buffer: Some(vertex_buffer),
                    index_buffer,
                    num_indices,
                    num_mask_indices,
                },
            });

            self.bind_vertex_array(None);

            for i in num_vertex_attributes..NUM_VERTEX_ATTRIBUTES {
                unsafe {
                    self.gl.disable_vertex_attrib_array(i);
                }
            }
        }

        Ok(Mesh {
            storage_bytes,
            gl: self.gl.clone(),
            draws,
        })
    }

    fn create_vertex_array(&self) -> Result<glow::VertexArray, GlError> {
        unsafe {
            let vao = self
                .gl
                .create_vertex_array()
                .map_err(|_| GlError::UnableToCreateVAO)?;
            self.bind_vertex_array(Some(vao));
            Ok(vao)
        }
    }

    fn bind_vertex_array(&self, vao: Option<glow::VertexArray>) {
        if self.active_vertex_array.get() != vao {
            unsafe {
                self.gl.bind_vertex_array(vao);
            }
            self.active_vertex_array.set(vao);
        }
    }

    fn bind_texture_2d(&self, texture: glow::Texture) {
        if self.active_texture_2d.get() != Some(texture) {
            unsafe {
                self.gl.active_texture(glow::TEXTURE0);
                self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            }
            self.active_texture_2d.set(Some(texture));
        }
    }

    fn set_texture_parameters(&self, entry: &RegistryData, filter: i32, wrap: i32) {
        unsafe {
            if entry.mag_filter.get() != filter {
                self.gl
                    .tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter);
                entry.mag_filter.set(filter);
            }
            if entry.min_filter.get() != filter {
                self.gl
                    .tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter);
                entry.min_filter.set(filter);
            }
            if entry.wrap_s.get() != wrap {
                self.gl
                    .tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, wrap);
                entry.wrap_s.set(wrap);
            }
            if entry.wrap_t.get() != wrap {
                self.gl
                    .tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, wrap);
                entry.wrap_t.set(wrap);
            }
        }
    }

    fn set_stencil_state(&mut self) {
        if self.mask_state_dirty {
            unsafe {
                match self.mask_state {
                    MaskState::NoMask => {
                        self.gl.disable(glow::STENCIL_TEST);
                        self.gl.color_mask(true, true, true, true);
                    }
                    MaskState::DrawMaskStencil => {
                        self.gl.enable(glow::STENCIL_TEST);
                        self.gl
                            .stencil_func(glow::EQUAL, (self.num_masks - 1) as i32, 0xff);
                        self.gl.stencil_op(glow::KEEP, glow::KEEP, glow::INCR);
                        self.gl.color_mask(false, false, false, false);
                    }
                    MaskState::DrawMaskedContent => {
                        self.gl.enable(glow::STENCIL_TEST);
                        self.gl
                            .stencil_func(glow::EQUAL, self.num_masks as i32, 0xff);
                        self.gl.stencil_op(glow::KEEP, glow::KEEP, glow::KEEP);
                        self.gl.color_mask(true, true, true, true);
                    }
                    MaskState::ClearMaskStencil => {
                        self.gl.enable(glow::STENCIL_TEST);
                        self.gl
                            .stencil_func(glow::EQUAL, self.num_masks as i32, 0xff);
                        self.gl.stencil_op(glow::KEEP, glow::KEEP, glow::DECR);
                        self.gl.color_mask(false, false, false, false);
                    }
                }
            }
            self.mask_state_dirty = false;
        }
    }

    fn apply_blend_mode(&mut self, mode: RenderBlendMode) {
        let (blend_op, src_rgb, dst_rgb) = match mode {
            RenderBlendMode::Builtin(BlendMode::Normal) => {
                (glow::FUNC_ADD, glow::ONE, glow::ONE_MINUS_SRC_ALPHA)
            }
            RenderBlendMode::Builtin(BlendMode::Add) => (glow::FUNC_ADD, glow::ONE, glow::ONE),
            // For premultiplied colors, Screen is S + D - S * D.
            // Black effect backgrounds contribute zero instead of hiding the scene.
            RenderBlendMode::Builtin(BlendMode::Screen) => {
                (glow::FUNC_ADD, glow::ONE, glow::ONE_MINUS_SRC_COLOR)
            }
            RenderBlendMode::Builtin(BlendMode::Subtract) => {
                (glow::FUNC_REVERSE_SUBTRACT, glow::ONE, glow::ONE)
            }
            _ => (glow::FUNC_ADD, glow::ONE, glow::ONE_MINUS_SRC_ALPHA),
        };
        unsafe {
            self.gl.blend_equation_separate(blend_op, glow::FUNC_ADD);
            self.gl
                .blend_func_separate(src_rgb, dst_rgb, glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
        }
    }

    // These values match the shared fragment shader's u_blend_mode.
    fn destination_blend_mode(&self) -> i32 {
        match self.blend_modes.last() {
            Some(RenderBlendMode::Builtin(BlendMode::Lighten)) => 1,
            Some(RenderBlendMode::Builtin(BlendMode::Overlay)) => 2,
            _ => 0,
        }
    }

    fn prepare_destination_blend(
        &mut self,
        world: &[[f32; 4]; 4],
        bounds: [f32; 4],
    ) -> Option<ScratchTexture> {
        if self.destination_blend_mode() == 0
            || matches!(self.mask_state, MaskState::DrawMaskStencil | MaskState::ClearMaskStencil)
        {
            return None;
        }

        let mut min = [f32::INFINITY; 2];
        let mut max = [f32::NEG_INFINITY; 2];
        for x in [bounds[0], bounds[2]] {
            for y in [bounds[1], bounds[3]] {
                let wx = world[0][0] * x + world[1][0] * y + world[3][0];
                let wy = world[0][1] * x + world[1][1] * y + world[3][1];
                for axis in 0..2 {
                    let clip = self.view_matrix[0][axis] * wx
                        + self.view_matrix[1][axis] * wy + self.view_matrix[3][axis];
                    let size = if axis == 0 { self.renderbuffer_width } else { self.renderbuffer_height };
                    let pixel = (clip + 1.0) * 0.5 * size as f32;
                    min[axis] = min[axis].min(pixel);
                    max[axis] = max[axis].max(pixel);
                }
            }
        }
        if !min.into_iter().chain(max).all(f32::is_finite) {
            return None;
        }
        // Include rasterization edges, and copy only the geometry's screen bounds.
        let x = (min[0].floor() as i32).saturating_sub(1).clamp(0, self.renderbuffer_width);
        let y = (min[1].floor() as i32).saturating_sub(1).clamp(0, self.renderbuffer_height);
        let right = (max[0].ceil() as i32).saturating_add(1).clamp(0, self.renderbuffer_width);
        let top = (max[1].ceil() as i32).saturating_add(1).clamp(0, self.renderbuffer_height);
        if right <= x || top <= y { return None; }
        // Full surface storage makes the snapshot reusable across moving sprites;
        // only the affected rectangle is transferred, entirely within the GPU.
        let snapshot = match self.acquire_scratch_texture(
            self.renderbuffer_width as u32, self.renderbuffer_height as u32,
        ) {
            Ok(snapshot) => snapshot,
            Err(error) => { log::error!("Unable to snapshot blend backdrop: {error}"); return None; }
        };
        self.bind_texture_unit(1, snapshot.texture);
        unsafe {
            self.gl.copy_tex_sub_image_2d(glow::TEXTURE_2D, 0, x, y, x, y, right - x, top - y);
            self.gl.active_texture(glow::TEXTURE0);
        }
        Some(snapshot)
    }

    fn commands_use_stencil(commands: &CommandList) -> bool {
        commands.commands.iter().any(|command| match command {
            Command::PushMask
            | Command::ActivateMask
            | Command::DeactivateMask
            | Command::PopMask => true,
            Command::Blend(commands, _) => Self::commands_use_stencil(commands),
            Command::RenderAlphaMask { maskee_commands, mask_commands } => {
                Self::commands_use_stencil(maskee_commands)
                    || Self::commands_use_stencil(mask_commands)
            }
            _ => false,
        })
    }

    fn screen_surface(&self, clear: Color, use_stencil: bool) -> GlSurface {
        GlSurface {
            target: GlTarget::DefaultFramebuffer,
            width: self.renderbuffer_width.max(1),
            height: self.renderbuffer_height.max(1),
            clear_color: Some(if self.is_transparent {
                [0.0, 0.0, 0.0, 0.0]
            } else {
                Self::normalized_rgba(clear)
            }),
            y_flip: true,
            use_stencil,
        }
    }

    fn texture_surface(
        &self,
        texture: glow::Texture,
        width: u32,
        height: u32,
        clear_color: Option<Color>,
        use_stencil: bool,
    ) -> GlSurface {
        GlSurface {
            target: GlTarget::Texture(texture),
            width: width.max(1) as i32,
            height: height.max(1) as i32,
            clear_color: clear_color.map(Self::normalized_rgba),
            y_flip: false,
            use_stencil,
        }
    }

    fn surface_view_matrix(surface: GlSurface) -> [[f32; 4]; 4] {
        let width = surface.width.max(1) as f32;
        let height = surface.height.max(1) as f32;
        if surface.y_flip {
            [
                [1.0 / (width / 2.0), 0.0, 0.0, 0.0],
                [0.0, -1.0 / (height / 2.0), 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [-1.0, 1.0, 0.0, 1.0],
            ]
        } else {
            [
                [1.0 / (width / 2.0), 0.0, 0.0, 0.0],
                [0.0, 1.0 / (height / 2.0), 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [-1.0, -1.0, 0.0, 1.0],
            ]
        }
    }

    fn save_surface_state(&mut self) -> GlSurfaceState {
        GlSurfaceState {
            renderbuffer_width: self.renderbuffer_width,
            renderbuffer_height: self.renderbuffer_height,
            view_matrix: self.view_matrix,
            blend_modes: std::mem::take(&mut self.blend_modes),
        }
    }

    fn restore_surface_state(&mut self, state: GlSurfaceState) {
        self.renderbuffer_width = state.renderbuffer_width;
        self.renderbuffer_height = state.renderbuffer_height;
        self.view_matrix = state.view_matrix;

        unsafe {
            self.gl
                .viewport(0, 0, self.renderbuffer_width, self.renderbuffer_height);
        }

        self.active_program = std::ptr::null();
        self.mask_state = MaskState::NoMask;
        self.num_masks = 0;
        self.mask_state_dirty = true;
        self.mult_color = None;
        self.add_color = None;
        self.blend_modes = state.blend_modes;
        if let Some(blend_mode) = self.blend_modes.last().cloned() {
            self.apply_blend_mode(blend_mode);
        } else {
            self.push_blend_mode(RenderBlendMode::Builtin(BlendMode::Normal));
        }
    }

    fn reset_render_state(&mut self) {
        self.active_program = std::ptr::null();
        self.mask_state = MaskState::NoMask;
        self.num_masks = 0;
        self.mask_state_dirty = true;
        self.mult_color = None;
        self.add_color = None;
        self.active_gradient = std::ptr::null();
        self.active_bitmap_draw = std::ptr::null();
        self.blend_modes.clear();
        self.push_blend_mode(RenderBlendMode::Builtin(BlendMode::Normal));
        self.set_stencil_state();
    }

    fn bind_surface_target(&mut self, surface: GlSurface) -> Result<(), BitmapError> {
        match surface.target {
            GlTarget::DefaultFramebuffer => unsafe {
                self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            },
            GlTarget::Texture(texture) => {
                self.preserve_deferred_readbacks(texture);
                if surface.use_stencil {
                    self.ensure_offscreen_stencil(surface.width, surface.height);
                }
                if surface.use_stencil {
                    unsafe {
                        self.gl
                            .bind_framebuffer(glow::FRAMEBUFFER, Some(self.offscreen_fbo));
                        self.gl.framebuffer_texture_2d(
                            glow::FRAMEBUFFER,
                            glow::COLOR_ATTACHMENT0,
                            glow::TEXTURE_2D,
                            Some(texture),
                            0,
                        );
                        self.gl.framebuffer_renderbuffer(
                            glow::FRAMEBUFFER,
                            glow::STENCIL_ATTACHMENT,
                            glow::RENDERBUFFER,
                            if surface.use_stencil {
                                Some(self.offscreen_stencil_rbo)
                            } else {
                                None
                            },
                        );
                    }
                } else {
                    self.bind_color_target(texture)?;
                }

                let validation = if surface.use_stencil {
                    let status = unsafe { self.gl.check_framebuffer_status(glow::FRAMEBUFFER) };
                    if status == glow::FRAMEBUFFER_COMPLETE {
                        Ok(())
                    } else {
                        Err(BitmapError::Unimplemented(
                            format!("Framebuffer not complete: {status:#x}").into(),
                        ))
                    }
                } else {
                    self.validate_color_target(texture)
                };
                if let Err(error) = validation {
                    self.unbind_surface_target(surface);
                    return Err(error);
                }
            }
        }

        self.renderbuffer_width = surface.width.max(1);
        self.renderbuffer_height = surface.height.max(1);
        self.view_matrix = Self::surface_view_matrix(surface);

        unsafe {
            self.gl
                .viewport(0, 0, self.renderbuffer_width, self.renderbuffer_height);
        }

        self.reset_render_state();

        unsafe {
            let mut clear_bits = 0;
            if let Some(clear) = surface.clear_color {
                self.gl.clear_color(clear[0], clear[1], clear[2], clear[3]);
                clear_bits |= glow::COLOR_BUFFER_BIT;
            }
            if surface.use_stencil {
                // Stencil is temporary mask state, even when BitmapData.draw
                // preserves the destination's color pixels.
                self.gl.stencil_mask(0xff);
                self.gl.clear_stencil(0);
                clear_bits |= glow::STENCIL_BUFFER_BIT;
            }
            if clear_bits != 0 {
                self.gl.clear(clear_bits);
            }
        }

        Ok(())
    }

    // Keep the color attachment: the next offscreen draw installs its own
    // target. Detaching here adds a driver synchronization point after each pass.
    fn unbind_surface_target(&mut self, surface: GlSurface) {
        match surface.target {
            GlTarget::DefaultFramebuffer => unsafe {
                self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            },
            GlTarget::Texture(_) => unsafe {
                if surface.use_stencil {
                    self.gl.framebuffer_renderbuffer(
                        glow::FRAMEBUFFER,
                        glow::STENCIL_ATTACHMENT,
                        glow::RENDERBUFFER,
                        None,
                    );
                }
                self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            },
        }
    }

    fn render_commands_to_surface(
        &mut self,
        surface: GlSurface,
        commands: CommandList,
    ) -> Result<(), BitmapError> {
        let saved_state = self.save_surface_state();
        let result = (|| {
            self.bind_surface_target(surface)?;
            commands.execute(self);
            Ok(())
        })();
        self.unbind_surface_target(surface);
        self.restore_surface_state(saved_state);
        result
    }

    fn render_to_screen(&mut self, clear: Color, commands: CommandList) -> Result<(), BitmapError> {
        let use_stencil = Self::commands_use_stencil(&commands);
        self.render_commands_to_surface(self.screen_surface(clear, use_stencil), commands)
    }

    fn render_to_texture(
        &mut self,
        texture: glow::Texture,
        width: u32,
        height: u32,
        clear_color: Option<Color>,
        commands: CommandList,
    ) -> Result<(), BitmapError> {
        let use_stencil = Self::commands_use_stencil(&commands);
        self.render_commands_to_surface(
            self.texture_surface(texture, width, height, clear_color, use_stencil),
            commands,
        )
    }

    fn render_to_texture_scaled(
        &mut self,
        texture: glow::Texture,
        logical_width: u32,
        logical_height: u32,
        texture_width: u32,
        texture_height: u32,
        clear_color: Option<Color>,
        commands: CommandList,
    ) -> Result<(), BitmapError> {
        let use_stencil = Self::commands_use_stencil(&commands);
        let surface = self.texture_surface(texture, texture_width, texture_height, clear_color, use_stencil);
        let saved_state = self.save_surface_state();
        let result = (|| {
            self.bind_surface_target(surface)?;
            self.view_matrix = Self::surface_view_matrix(GlSurface {
                target: GlTarget::Texture(texture),
                width: logical_width.max(1) as i32,
                height: logical_height.max(1) as i32,
                clear_color: None,
                y_flip: false,
                use_stencil,
            });
            self.active_program = std::ptr::null();
            commands.execute(self);
            Ok(())
        })();
        self.unbind_surface_target(surface);
        self.restore_surface_state(saved_state);
        result
    }

    fn push_blend_mode(&mut self, blend: RenderBlendMode) {
        if !same_blend_mode(self.blend_modes.last(), &blend) {
            self.apply_blend_mode(blend.clone());
        }
        self.blend_modes.push(blend);
    }

    fn pop_blend_mode(&mut self) {
        let old = self.blend_modes.pop();
        let current = self
            .blend_modes
            .last()
            .unwrap_or(&RenderBlendMode::Builtin(BlendMode::Normal));
        if !same_blend_mode(old.as_ref(), current) {
            self.apply_blend_mode(current.clone());
        }
    }

    fn delete_pending_readback(&self, pending: PendingReadback) {
        unsafe {
            self.gl.delete_sync(pending.fence);
            self.gl.delete_buffer(pending.pbo);
        }
    }

    fn ensure_offscreen_stencil(&mut self, width: i32, height: i32) {
        let width = ((width.max(1) + STENCIL_BUCKET_SIZE - 1) / STENCIL_BUCKET_SIZE)
            * STENCIL_BUCKET_SIZE;
        let height = ((height.max(1) + STENCIL_BUCKET_SIZE - 1) / STENCIL_BUCKET_SIZE)
            * STENCIL_BUCKET_SIZE;
        if self.offscreen_stencil_size == (width, height) {
            return;
        }

        if let Some(index) = self
            .stencil_buffer_pool
            .iter()
            .position(|buffer| (buffer.width, buffer.height) == (width, height))
        {
            let replacement = self.stencil_buffer_pool.swap_remove(index);
            if self.offscreen_stencil_size != (0, 0) {
                self.stencil_buffer_pool.push(StencilBuffer {
                    renderbuffer: self.offscreen_stencil_rbo,
                    width: self.offscreen_stencil_size.0,
                    height: self.offscreen_stencil_size.1,
                });
            } else {
                unsafe {
                    self.gl.delete_renderbuffer(self.offscreen_stencil_rbo);
                }
            }
            self.offscreen_stencil_rbo = replacement.renderbuffer;
            self.offscreen_stencil_size = (width, height);
            return;
        }

        let new_renderbuffer = unsafe { self.gl.create_renderbuffer().ok() };
        if let Some(new_renderbuffer) = new_renderbuffer {
            unsafe {
                self.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(new_renderbuffer));
                self.gl.renderbuffer_storage(glow::RENDERBUFFER, glow::STENCIL_INDEX8, width, height);
                self.gl.bind_renderbuffer(glow::RENDERBUFFER, None);
            }
            if self.offscreen_stencil_size != (0, 0) {
                self.stencil_buffer_pool.push(StencilBuffer {
                    renderbuffer: self.offscreen_stencil_rbo,
                    width: self.offscreen_stencil_size.0,
                    height: self.offscreen_stencil_size.1,
                });
            } else {
                unsafe {
                    self.gl.delete_renderbuffer(self.offscreen_stencil_rbo);
                }
            }
            self.offscreen_stencil_rbo = new_renderbuffer;
        } else {
            unsafe {
                self.gl.bind_renderbuffer(glow::RENDERBUFFER, Some(self.offscreen_stencil_rbo));
                self.gl.renderbuffer_storage(glow::RENDERBUFFER, glow::STENCIL_INDEX8, width, height);
                self.gl.bind_renderbuffer(glow::RENDERBUFFER, None);
            }
        }

        while self.stencil_buffer_pool.len() > MAX_STENCIL_POOL_ENTRIES
            || stencil_buffer_pool_bytes(&self.stencil_buffer_pool) > MAX_STENCIL_POOL_BYTES
        {
            let index = self.stencil_buffer_pool
                .iter()
                .enumerate()
                .max_by_key(|(_, buffer)| buffer.width.saturating_mul(buffer.height))
                .map(|(index, _)| index)
                .unwrap_or(0);
            let evicted = self.stencil_buffer_pool.swap_remove(index);
            unsafe {
                self.gl.delete_renderbuffer(evicted.renderbuffer);
            }
        }

        self.offscreen_stencil_size = (width, height);
    }

    fn acquire_readback_pbo(&mut self, size_bytes: usize) -> Result<ReadbackPbo, BitmapError> {
        let index = self
            .reusable_readback_pbos
            .iter()
            .enumerate()
            .filter(|(_, pbo)| pbo.size_bytes >= size_bytes)
            .min_by_key(|(_, pbo)| pbo.size_bytes)
            .map(|(index, _)| index);

        if let Some(index) = index {
            Ok(self.reusable_readback_pbos.swap_remove(index))
        } else {
            let buffer = unsafe {
                self.gl.create_buffer().map_err(|_| {
                    BitmapError::Unimplemented("Unable to create pixel pack buffer".into())
                })?
            };
            Ok(ReadbackPbo {
                buffer,
                size_bytes: 0,
            })
        }
    }

    fn recycle_readback_pbo(&mut self, buffer: glow::Buffer, size_bytes: usize) {
        self.reusable_readback_pbos
            .push(ReadbackPbo { buffer, size_bytes });
        while self.reusable_readback_pbos.len() > MAX_REUSABLE_PBOS
            || readback_pbo_pool_bytes(&self.reusable_readback_pbos) > MAX_REUSABLE_PBO_BYTES
        {
            let idx = self
                .reusable_readback_pbos
                .iter()
                .enumerate()
                .max_by_key(|(_, pbo)| pbo.size_bytes)
                .map(|(i, _)| i)
                .unwrap_or(0);
            let evicted = self.reusable_readback_pbos.swap_remove(idx);
            unsafe {
                self.gl.delete_buffer(evicted.buffer);
            }
        }
    }

    fn collect_released_resources(&mut self) {
        let validated_targets = &mut self.validated_color_targets;
        let color_fbos = &mut self.color_target_fbos;
        let gl = &self.gl;
        self.texture_resources.retain(|resource| {
            if resource.weak.strong_count() == 0 {
                // A cache texture's storage remains alive in the release queue.
                // Keep its certificate until pool eviction or storage redefinition.
                if !resource.recyclable {
                    validated_targets.remove(&resource.texture);
                    if let Some((fbo, _)) = color_fbos.remove(&resource.texture) {
                        unsafe { gl.delete_framebuffer(fbo); }
                    }
                }
                false
            } else {
                true
            }
        });
        let released = {
            let mut queue = self.released_cache_textures.lock().unwrap();
            std::mem::take(&mut *queue)
        };
        for texture in released {
            self.release_scratch_texture(texture);
        }
        if self.texture_resources.capacity() > self.texture_resources.len() * 4 {
            self.texture_resources.shrink_to_fit();
        }
        self.maintain_gpu_caches();
    }

    fn idle_gpu_cache_bytes(&self) -> usize {
        scratch_texture_pool_bytes(&self.scratch_texture_pool)
            + stencil_buffer_pool_bytes(&self.stencil_buffer_pool)
            + readback_pbo_pool_bytes(&self.reusable_readback_pbos)
            + self.upload_pbos.iter().map(|pbo| pbo.size_bytes).sum::<usize>()
    }

    fn maintain_gpu_caches(&mut self) {
        if self.last_cache_trim.elapsed() < Duration::from_secs(2) { return; }
        self.last_cache_trim = Instant::now();
        self.trim_gpu_caches();
    }

    /// Never wait for a buffer just to reclaim it. In-flight upload storage may
    /// exceed the idle budget temporarily; the next poll reclaims it once ready.
    fn trim_gpu_caches(&mut self) {
        loop {
            let upload_bytes: usize = self.upload_pbos.iter().map(|p| p.size_bytes).sum();
            let total = self.idle_gpu_cache_bytes();
            if total <= MAX_IDLE_GPU_CACHE_BYTES && upload_bytes <= MAX_UPLOAD_PBO_BYTES { break; }
            let upload = self.upload_pbos.iter().enumerate().filter(|(_, pbo)| {
                pbo.fence.is_none_or(|fence| {
                    let status = unsafe { self.gl.client_wait_sync(fence, 0, 0) };
                    status == glow::ALREADY_SIGNALED || status == glow::CONDITION_SATISFIED
                })
            }).max_by_key(|(_, pbo)| pbo.size_bytes).map(|(i, pbo)| (pbo.size_bytes, 0, i));
            if total <= MAX_IDLE_GPU_CACHE_BYTES && upload.is_none() { break; }
            let mut candidates = Vec::with_capacity(4);
            if let Some(candidate) = upload { candidates.push(candidate); }
            if upload_bytes <= MAX_UPLOAD_PBO_BYTES || upload.is_none() {
                if let Some((i, pbo)) = self.reusable_readback_pbos.iter().enumerate().max_by_key(|(_, p)| p.size_bytes) {
                    candidates.push((pbo.size_bytes, 1, i));
                }
                if let Some((i, buffer)) = self.stencil_buffer_pool.iter().enumerate().max_by_key(|(_, b)| b.width as usize * b.height as usize) {
                    candidates.push((buffer.width as usize * buffer.height as usize, 2, i));
                }
                // Scratch entries are kept oldest first; preserve frequently reused sizes.
                if let Some(texture) = self.scratch_texture_pool.first() {
                    candidates.push((rgba_texture_bytes(texture.width, texture.height), 3, 0));
                }
            }
            let Some((bytes, kind, index)) = candidates.into_iter().max_by_key(|entry| entry.0) else { break; };
            if bytes == 0 { break; }
            unsafe {
                match kind {
                    0 => {
                        let pbo = self.upload_pbos.swap_remove(index);
                        if let Some(fence) = pbo.fence { self.gl.delete_sync(fence); }
                        self.gl.delete_buffer(pbo.buffer);
                    }
                    1 => self.gl.delete_buffer(self.reusable_readback_pbos.swap_remove(index).buffer),
                    2 => self.gl.delete_renderbuffer(self.stencil_buffer_pool.swap_remove(index).renderbuffer),
                    _ => {
                        let texture = self.scratch_texture_pool.remove(index);
                        self.discard_color_target(texture.texture);
                        self.gl.delete_texture(texture.texture);
                        self.active_texture_2d.set(None);
                    }
                }
            }
            self.cache_bytes_evicted += bytes as u64;
        }
    }

    fn collect_orphaned_readbacks(&mut self) {
        let cancelled = &mut self.readbacks_cancelled;
        self.deferred_readbacks.retain(|_, handles| {
            handles.retain(|handle| {
                if handle.strong_count() == 0 {
                    *cancelled += 1;
                    false
                } else {
                    true
                }
            });
            !handles.is_empty()
        });
        let stale_ids: Vec<_> = self
            .pending_readbacks
            .iter()
            .filter_map(|(id, pending)| (Arc::strong_count(&pending.token) == 1).then_some(*id))
            .collect();

        for id in stale_ids {
            if let Some(pending) = self.pending_readbacks.remove(&id) {
                self.delete_pending_readback(pending);
            }
        }
    }

    fn bitmap_readback_handle(
        &mut self,
        handle: BitmapHandle,
        bounds: PixelRegion,
        original_width: u32,
        original_height: u32,
    ) -> Box<dyn SyncHandle> {
        let texture = as_registry_data(&handle).texture;
        let mut state = GlReadbackState {
            deferred: Some((handle, bounds)),
            width: bounds.width(),
            original_width,
            original_height,
            ..Default::default()
        };
        if self.eager_readback {
            self.submit_readback(&mut state);
        }
        let state = Arc::new(Mutex::new(state));
        if !self.eager_readback {
            self.readbacks_deferred += 1;
            self.deferred_readbacks.entry(texture).or_default().push(Arc::downgrade(&state));
        }
        Box::new(GlSyncHandle(state))
    }

    fn submit_readback(&mut self, state: &mut GlReadbackState) {
        let Some((handle, bounds)) = state.deferred.take() else { return; };
        if bounds.width() == 0 || bounds.height() == 0 {
            state.fallback_pixel_data = Some(Vec::new());
            return;
        }
        match self.enqueue_async_readback(as_registry_data(&handle).texture, bounds) {
            Ok((id, width, token)) => {
                state.readback_id = Some(id);
                state.width = width;
                state._token = Some(token);
            }
            Err(error) => {
                log::warn!("Falling back to synchronous readback: {error}");
                state.fallback_pixel_data = Some(self.read_texture_pixels(&handle, bounds));
            }
        }
    }

    /// A live sync handle describes pixels at the time it was created. Capture
    /// those pixels before any later draw, filter, or CPU upload changes them.
    /// Dropped handles have no observer and need no transfer or snapshot.
    fn preserve_deferred_readbacks(&mut self, texture: glow::Texture) {
        if let Some(handles) = self.deferred_readbacks.remove(&texture) {
            for handle in handles {
                if let Some(state) = handle.upgrade() {
                    self.readbacks_preserved += 1;
                    self.submit_readback(&mut state.lock().unwrap());
                } else {
                    self.readbacks_cancelled += 1;
                }
            }
        }
    }

    fn enqueue_async_readback(
        &mut self,
        texture: glow::Texture,
        bounds: PixelRegion,
    ) -> Result<(u64, u32, Arc<()>), BitmapError> {
        let byte_len = (bounds.width() * bounds.height() * 4) as usize;
        let pending_bytes: usize = self.pending_readbacks.values().map(|pending| pending.size_bytes).sum();
        if self.pending_readbacks.len() >= MAX_PENDING_READBACKS
            || pending_bytes.saturating_add(byte_len) > MAX_PENDING_READBACK_BYTES
        {
            return Err(BitmapError::Unimplemented("Too many pending pixel readbacks".into()));
        }
        let mut readback_pbo = self.acquire_readback_pbo(byte_len)?;
        if pending_bytes.saturating_add(readback_pbo.size_bytes.max(byte_len)) > MAX_PENDING_READBACK_BYTES {
            self.recycle_readback_pbo(readback_pbo.buffer, readback_pbo.size_bytes);
            return Err(BitmapError::Unimplemented("Pending pixel readback memory limit exceeded".into()));
        }

        unsafe {
            self.gl
                .bind_buffer(glow::PIXEL_PACK_BUFFER, Some(readback_pbo.buffer));
            if readback_pbo.size_bytes < byte_len {
                self.gl.buffer_data_size(
                    glow::PIXEL_PACK_BUFFER,
                    byte_len as i32,
                    glow::STREAM_READ,
                );
                readback_pbo.size_bytes = byte_len;
            }

            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(self.offscreen_fbo));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );

            let status = self.gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                self.gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    None,
                    0,
                );
                self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                self.gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                self.gl.delete_buffer(readback_pbo.buffer);
                return Err(BitmapError::Unimplemented(
                    format!("Framebuffer not complete for async pixel readback: {status:#x}")
                        .into(),
                ));
            }

            self.gl.read_pixels(
                bounds.x_min as i32,
                bounds.y_min as i32,
                bounds.width() as i32,
                bounds.height() as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::BufferOffset(0),
            );
            let fence = match self.gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0) {
                Ok(fence) => fence,
                Err(e) => {
                    self.gl.framebuffer_texture_2d(
                        glow::FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::TEXTURE_2D,
                        None,
                        0,
                    );
                    self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                    self.gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                    self.gl.delete_buffer(readback_pbo.buffer);
                    return Err(BitmapError::Unimplemented(e.into()));
                }
            };

            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                None,
                0,
            );
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);

            let readback_id = self.next_readback_id;
            self.next_readback_id += 1;
            let token = Arc::new(());
            self.pending_readbacks.insert(
                readback_id,
                PendingReadback {
                    pbo: readback_pbo.buffer,
                    size_bytes: readback_pbo.size_bytes,
                    fence,
                    width: bounds.width(),
                    height: bounds.height(),
                    token: token.clone(),
                },
            );
            Ok((readback_id, bounds.width(), token))
        }
    }

    fn resolve_async_readback(
        &mut self,
        readback_id: u64,
        original_width: u32,
        original_height: u32,
        with_rgba: RgbaBufRead,
    ) -> Result<(), BitmapError> {
        let pending = self
            .pending_readbacks
            .remove(&readback_id)
            .ok_or_else(|| BitmapError::Unimplemented("Missing async readback".into()))?;

        let byte_len = (pending.width * pending.height * 4) as usize;
        unsafe {
            loop {
                let wait_result = self.gl.client_wait_sync(
                    pending.fence,
                    glow::SYNC_FLUSH_COMMANDS_BIT,
                    READBACK_WAIT_SLICE_NS,
                );
                if wait_result == glow::ALREADY_SIGNALED || wait_result == glow::CONDITION_SATISFIED {
                    break;
                }
                if wait_result == glow::WAIT_FAILED {
                    self.delete_pending_readback(pending);
                    return Err(BitmapError::Unimplemented(
                        "Async readback wait failed".into(),
                    ));
                }
                std::thread::yield_now();
            }

            self.gl
                .bind_buffer(glow::PIXEL_PACK_BUFFER, Some(pending.pbo));
            let ptr = self.gl.map_buffer_range(
                glow::PIXEL_PACK_BUFFER,
                0,
                byte_len.max(1) as i32,
                glow::MAP_READ_BIT,
            );
            if ptr.is_null() {
                self.gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                self.delete_pending_readback(pending);
                return Err(BitmapError::Unimplemented(
                    "Failed to map async readback buffer".into(),
                ));
            }

            let data = std::slice::from_raw_parts(ptr, byte_len);
            if original_width != 0
                && original_height != 0
                && (original_width != pending.width || original_height != pending.height)
            {
                let upscaled = resize_readback_rgba(
                    data,
                    pending.width,
                    pending.height,
                    original_width,
                    original_height,
                );
                with_rgba(&upscaled, original_width * 4);
            } else {
                with_rgba(data, pending.width * 4);
            }
            self.gl.unmap_buffer(glow::PIXEL_PACK_BUFFER);
            self.gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            self.gl.delete_sync(pending.fence);
        }

        self.recycle_readback_pbo(pending.pbo, pending.size_bytes);
        Ok(())
    }

    /// Read pixels from a texture region by attaching it to the offscreen FBO.
    fn read_texture_pixels(&self, handle: &BitmapHandle, mut bounds: PixelRegion) -> Vec<u8> {
        let entry = as_registry_data(handle);
        bounds.clamp(entry.width.get(), entry.height.get());
        if bounds.width() == 0 || bounds.height() == 0 {
            return Vec::new();
        }

        let pixel_count = (bounds.width() * bounds.height()) as usize;
        let mut pixel_data = vec![0u8; pixel_count * 4];

        unsafe {
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(self.offscreen_fbo));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(entry.texture),
                0,
            );

            let status = self.gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status == glow::FRAMEBUFFER_COMPLETE {
                self.gl.read_pixels(
                    bounds.x_min as i32,
                    bounds.y_min as i32,
                    bounds.width() as i32,
                    bounds.height() as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(&mut pixel_data),
                );
            } else {
                log::error!("Framebuffer not complete for pixel readback: {:#x}", status);
            }

            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                None,
                0,
            );
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }

        pixel_data
    }

    fn draw_quad<const MODE: u32, const COUNT: i32>(&mut self, color: Color, matrix: Matrix) {
        let world_matrix = [
            [matrix.a, matrix.b, 0.0, 0.0],
            [matrix.c, matrix.d, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [
                matrix.tx.to_pixels() as f32,
                matrix.ty.to_pixels() as f32,
                0.0,
                1.0,
            ],
        ];

        let mult_color = [
            color.r as f32 / 255.0,
            color.g as f32 / 255.0,
            color.b as f32 / 255.0,
            color.a as f32 / 255.0,
        ];
        let add_color = [0.0; 4];

        self.set_stencil_state();
        let backdrop = self.prepare_destination_blend(&world_matrix, [0.0, 0.0, 1.0, 1.0]);

        let program = &self.color_program;

        if !std::ptr::eq(program, self.active_program) {
            unsafe {
                self.gl.use_program(Some(program.program));
            }
            self.active_program = program as *const ShaderProgram;
            program.uniform_matrix4fv(&self.gl, ShaderUniform::ViewMatrix, &self.view_matrix);
            self.mult_color = None;
            self.add_color = None;
        }

        self.color_program
            .uniform_matrix4fv(&self.gl, ShaderUniform::WorldMatrix, &world_matrix);
        program.set_destination_blend(&self.gl, backdrop.as_ref().map_or(0, |_| self.destination_blend_mode()));
        if Some(mult_color) != self.mult_color {
            self.color_program
                .uniform4fv(&self.gl, ShaderUniform::MultColor, &mult_color);
            self.mult_color = Some(mult_color);
        }
        if Some(add_color) != self.add_color {
            self.color_program
                .uniform4fv(&self.gl, ShaderUniform::AddColor, &add_color);
            self.add_color = Some(add_color);
        }

        let quad = &self.color_quad_draws;
        self.bind_vertex_array(Some(quad[0].vao));

        let count = if COUNT < 0 {
            quad[0].num_indices
        } else {
            COUNT
        };
        unsafe {
            self.gl.draw_elements(MODE, count, glow::UNSIGNED_INT, 0);
        }
        if let Some(backdrop) = backdrop { self.release_scratch_texture(backdrop); }
    }
}

impl Drop for GlRenderBackend {
    fn drop(&mut self) {
        let pending = std::mem::take(&mut self.pending_readbacks);
        for (_, pending) in pending {
            self.delete_pending_readback(pending);
        }
        for pbo in std::mem::take(&mut self.reusable_readback_pbos) {
            unsafe {
                self.gl.delete_buffer(pbo.buffer);
            }
        }
        for pbo in std::mem::take(&mut self.upload_pbos) {
            unsafe {
                if let Some(fence) = pbo.fence {
                    self.gl.delete_sync(fence);
                }
                self.gl.delete_buffer(pbo.buffer);
            }
        }

        for (_, (fbo, _)) in std::mem::take(&mut self.color_target_fbos) {
            unsafe {
                self.gl.delete_framebuffer(fbo);
            }
        }
        let released = {
            let mut queue = self.released_cache_textures.lock().unwrap();
            std::mem::take(&mut *queue)
        };
        for texture in released {
            unsafe {
                self.gl.delete_texture(texture.texture);
            }
        }
        for scratch in std::mem::take(&mut self.scratch_texture_pool) {
            unsafe {
                self.gl.delete_texture(scratch.texture);
            }
        }
        for stencil in std::mem::take(&mut self.stencil_buffer_pool) {
            unsafe {
                self.gl.delete_renderbuffer(stencil.renderbuffer);
            }
        }

        unsafe {
            self.gl.delete_vertex_array(self.color_quad_draws[0].vao);
            if let Some(vb) = self.color_quad_draws[0].vertex_buffer {
                self.gl.delete_buffer(vb);
            }
            self.gl.delete_buffer(self.color_quad_draws[0].index_buffer);
            self.gl.delete_vertex_array(self.bitmap_quad_draws[0].vao);
            if let Some(vb) = self.bitmap_quad_draws[0].vertex_buffer {
                self.gl.delete_buffer(vb);
            }
            self.gl
                .delete_buffer(self.bitmap_quad_draws[0].index_buffer);
            self.gl.delete_program(self.color_program.program);
            self.gl.delete_program(self.bitmap_program.program);
            self.gl.delete_program(self.gradient_program.program);
            self.gl.delete_program(self.filter_blur_program.program);
            self.gl.delete_program(self.filter_glow_program.program);
            self.gl
                .delete_program(self.filter_color_matrix_program.program);
            self.gl.delete_program(self.filter_bevel_program.program);
            self.gl
                .delete_program(self.filter_displacement_map_program.program);
            self.gl.delete_vertex_array(self.filter_common_quad.vao);
            self.gl.delete_buffer(self.filter_common_quad.vertex_buffer);
            self.gl.delete_vertex_array(self.filter_blur_quad.vao);
            self.gl.delete_buffer(self.filter_blur_quad.vertex_buffer);
            self.gl.delete_vertex_array(self.filter_glow_quad.vao);
            self.gl.delete_buffer(self.filter_glow_quad.vertex_buffer);
            self.gl.delete_vertex_array(self.filter_bevel_quad.vao);
            self.gl.delete_buffer(self.filter_bevel_quad.vertex_buffer);
            self.gl
                .delete_vertex_array(self.filter_displacement_quad.vao);
            self.gl
                .delete_buffer(self.filter_displacement_quad.vertex_buffer);
            self.gl.delete_renderbuffer(self.offscreen_stencil_rbo);
            self.gl.delete_framebuffer(self.offscreen_fbo);
        }
    }
}

fn same_blend_mode(first: Option<&RenderBlendMode>, second: &RenderBlendMode) -> bool {
    match (first, second) {
        (Some(RenderBlendMode::Builtin(old)), RenderBlendMode::Builtin(new)) => old == new,
        _ => false,
    }
}

fn srgb_to_linear(color: &mut [f32; 4]) {
    for n in &mut color[..3] {
        *n = if *n <= 0.04045 {
            *n / 12.92
        } else {
            f32::powf((*n + 0.055) / 1.055, 2.4)
        };
    }
}

fn rgba_texture_bytes(width: u32, height: u32) -> usize {
    width as usize * height as usize * 4
}

fn scratch_texture_pool_bytes(pool: &[ScratchTexture]) -> usize {
    pool.iter()
        .map(|texture| rgba_texture_bytes(texture.width, texture.height))
        .sum()
}

fn readback_pbo_pool_bytes(pool: &[ReadbackPbo]) -> usize {
    pool.iter().map(|pbo| pbo.size_bytes).sum()
}

fn oversized_upload_pbo(capacity: usize, required: usize) -> bool {
    capacity > required.saturating_mul(4).max(1024 * 1024)
}

fn stencil_buffer_pool_bytes(pool: &[StencilBuffer]) -> usize {
    pool.iter()
        .map(|buffer| buffer.width.max(0) as usize * buffer.height.max(0) as usize)
        .sum()
}

fn yuv_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let y = y as i32 - 16;
    let cb = cb as i32 - 128;
    let cr = cr as i32 - 128;
    let gray = y * 76309;
    let r = (gray + cr * 104597 + 32768) >> 16;
    let g = (gray + cr * -53279 + cb * -25675 + 32768) >> 16;
    let b = (gray + cb * 132201 + 32768) >> 16;
    [r.clamp(0, 255) as u8, g.clamp(0, 255) as u8, b.clamp(0, 255) as u8]
}

fn resize_readback_rgba(src: &[u8], src_width: u32, src_height: u32, dst_width: u32, dst_height: u32) -> Vec<u8> {
    let mut dst = vec![0; rgba_texture_bytes(dst_width, dst_height)];
    if src_width == 0 || src_height == 0 || dst_width == 0 || dst_height == 0 {
        return dst;
    }
    let src_stride = src_width as usize * 4;
    let dst_stride = dst_width as usize * 4;
    // X coordinates are the same on every row. Compute divisions once per
    // column rather than once per pixel, retaining exact nearest-neighbor rules.
    let columns: Vec<usize> = if src_width != dst_width {
        (0..dst_width)
            .map(|x| ((x as u64 * src_width as u64) / dst_width as u64) as usize * 4)
            .collect()
    } else {
        Vec::new()
    };
    // Mapped readback buffers can be uncached. Read each source row in bulk
    // before expanding it, rather than repeatedly loading individual pixels
    // from GPU memory. This uses only one source row of temporary storage.
    let mut cached_row = if src_width < dst_width {
        vec![0; src_stride]
    } else {
        Vec::new()
    };
    let mut previous_src_y = None;
    for y in 0..dst_height as usize {
        let src_y = (y as u64 * src_height as u64 / dst_height as u64) as usize;
        let dst_start = y * dst_stride;
        if previous_src_y == Some(src_y) {
            // Upscaling repeats rows. Reuse the expanded CPU row instead of
            // reading the same mapped GPU buffer again.
            dst.copy_within(dst_start - dst_stride..dst_start, dst_start);
            continue;
        }
        let src_row = &src[src_y * src_stride..(src_y + 1) * src_stride];
        let src_row = if !cached_row.is_empty() {
            cached_row.copy_from_slice(src_row);
            cached_row.as_slice()
        } else {
            src_row
        };
        let dst_row = &mut dst[dst_start..dst_start + dst_stride];
        if src_width == dst_width {
            dst_row.copy_from_slice(src_row);
        } else {
            for (pixel, &offset) in dst_row.chunks_exact_mut(4).zip(&columns) {
                pixel.copy_from_slice(&src_row[offset..offset + 4]);
            }
        }
        previous_src_y = Some(src_y);
    }
    dst
}

#[cfg(test)]
fn write_bitmap_rgba_region(
    dst: &mut Vec<u8>,
    bitmap: &Bitmap<'_>,
    dst_width: u32,
    dst_height: u32,
    region: PixelRegion,
) {
    let byte_len = rgba_texture_bytes(region.width(), region.height());
    dst.clear();
    dst.resize(byte_len, 0);
    write_bitmap_rgba_region_to_slice(dst, bitmap, dst_width, dst_height, region);
}

fn write_bitmap_rgba_region_to_slice(
    dst: &mut [u8],
    bitmap: &Bitmap<'_>,
    dst_width: u32,
    dst_height: u32,
    region: PixelRegion,
) {
    let byte_len = rgba_texture_bytes(region.width(), region.height());
    debug_assert_eq!(dst.len(), byte_len);
    if byte_len == 0 || bitmap.width() == 0 || bitmap.height() == 0 {
        return;
    }

    let src = bitmap.data();
    let src_width = bitmap.width();
    let src_height = bitmap.height();
    let luma_len = src_width as usize * src_height as usize;
    let chroma_width = src_width.div_ceil(2);
    let chroma_len = chroma_width as usize * src_height.div_ceil(2) as usize;

    for y in region.y_min..region.y_max {
        let src_y = ((y as u64 * src_height as u64) / dst_height as u64).min(src_height as u64 - 1) as u32;
        for x in region.x_min..region.x_max {
            let src_x = ((x as u64 * src_width as u64) / dst_width as u64).min(src_width as u64 - 1) as u32;
            let src_pixel = src_y as usize * src_width as usize + src_x as usize;
            let dst_pixel = ((y - region.y_min) as usize * region.width() as usize
                + (x - region.x_min) as usize) * 4;
            match bitmap.format() {
                BitmapFormat::Rgba => {
                    dst[dst_pixel..dst_pixel + 4]
                        .copy_from_slice(&src[src_pixel * 4..src_pixel * 4 + 4]);
                }
                BitmapFormat::Rgb => {
                    dst[dst_pixel..dst_pixel + 3]
                        .copy_from_slice(&src[src_pixel * 3..src_pixel * 3 + 3]);
                    dst[dst_pixel + 3] = 255;
                }
                BitmapFormat::Yuv420p | BitmapFormat::Yuva420p => {
                    let chroma_pixel = (src_y / 2) as usize * chroma_width as usize + (src_x / 2) as usize;
                    let rgb = yuv_to_rgb(
                        src[src_pixel],
                        src[luma_len + chroma_pixel],
                        src[luma_len + chroma_len + chroma_pixel],
                    );
                    let alpha = if bitmap.format() == BitmapFormat::Yuva420p {
                        src[luma_len + chroma_len * 2 + src_pixel]
                    } else {
                        255
                    };
                    dst[dst_pixel] = rgb[0].min(alpha);
                    dst[dst_pixel + 1] = rgb[1].min(alpha);
                    dst[dst_pixel + 2] = rgb[2].min(alpha);
                    dst[dst_pixel + 3] = alpha;
                }
            }
        }
    }
}

fn scaled_region(
    region: PixelRegion,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> PixelRegion {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return PixelRegion::for_whole_size(0, 0);
    }

    let scale_floor = |value: u32, src: u32, dst: u32| -> u32 {
        ((value as u64 * dst as u64) / src as u64) as u32
    };
    let scale_ceil = |value: u32, src: u32, dst: u32| -> u32 {
        (((value as u64 * dst as u64) + src.saturating_sub(1) as u64) / src as u64) as u32
    };

    PixelRegion {
        x_min: scale_floor(region.x_min, src_w, dst_w).min(dst_w),
        y_min: scale_floor(region.y_min, src_h, dst_h).min(dst_h),
        x_max: scale_ceil(region.x_max, src_w, dst_w).min(dst_w),
        y_max: scale_ceil(region.y_max, src_h, dst_h).min(dst_h),
    }
}

fn scaled_point_i32(point: (i32, i32), src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (i32, i32) {
    fn scale(value: i32, src: u32, dst: u32) -> i32 {
        if src == 0 || dst == 0 {
            return 0;
        }

        if value >= 0 {
            ((value as u64 * dst as u64) / src as u64).min(i32::MAX as u64) as i32
        } else {
            let abs = value.unsigned_abs() as u64;
            let scaled = ((abs * dst as u64) + src.saturating_sub(1) as u64) / src as u64;
            -(scaled.min(i32::MAX as u64) as i32)
        }
    }

    (
        scale(point.0, src_w, dst_w),
        scale(point.1, src_h, dst_h),
    )
}

impl RenderBackend for GlRenderBackend {
    fn render_offscreen(
        &mut self,
        handle: BitmapHandle,
        commands: CommandList,
        _quality: StageQuality,
        bounds: PixelRegion,
    ) -> Option<Box<dyn SyncHandle>> {
        self.collect_orphaned_readbacks();
        self.collect_released_resources();

        let entry = as_registry_data(&handle);
        let texture = entry.texture;
        let tex_width = entry.width.get();
        let tex_height = entry.height.get();
        let orig_width = entry.original_width.get();
        let orig_height = entry.original_height.get();

        let render_result = if orig_width != tex_width || orig_height != tex_height {
            self.render_to_texture_scaled(
                texture,
                orig_width,
                orig_height,
                tex_width,
                tex_height,
                None,
                commands,
            )
        } else {
            self.render_to_texture(texture, tex_width, tex_height, None, commands)
        };

        if let Err(error) = render_result {
            log::warn!("Failed to render offscreen texture on glow backend: {error}");
            return None;
        }

        let mut clamped_bounds = bounds;
        clamped_bounds.clamp(orig_width, orig_height);
        let orig_bounds_width = clamped_bounds.width();
        let orig_bounds_height = clamped_bounds.height();

        clamped_bounds = scaled_region(
            clamped_bounds,
            orig_width,
            orig_height,
            tex_width,
            tex_height,
        );
        Some(self.bitmap_readback_handle(
            handle, clamped_bounds, orig_bounds_width, orig_bounds_height,
        ))
    }

    fn is_offscreen_supported(&self) -> bool {
        true
    }

    fn is_filter_supported(&self, filter: &Filter) -> bool {
        Self::supports_filter(filter)
    }

    fn apply_filter(
        &mut self,
        source: BitmapHandle,
        source_point: (u32, u32),
        source_size: (u32, u32),
        destination: BitmapHandle,
        dest_point: (i32, i32),
        filter: Filter,
    ) -> Option<Box<dyn SyncHandle>> {
        if !Self::supports_filter(&filter) {
            return None;
        }

        self.collect_orphaned_readbacks();
        self.collect_released_resources();

        let original_dest_point = dest_point;
        let source_entry = as_registry_data(&source);
        let destination_entry = as_registry_data(&destination);
        let source_dimensions = (source_entry.width.get(), source_entry.height.get());
        let source_logical_dimensions = (
            source_entry.original_width.get(),
            source_entry.original_height.get(),
        );
        let destination_dimensions = (
            destination_entry.width.get(),
            destination_entry.height.get(),
        );
        let destination_logical_dimensions = (
            destination_entry.original_width.get(),
            destination_entry.original_height.get(),
        );

        let mut logical_source_region =
            PixelRegion::for_region(source_point.0, source_point.1, source_size.0, source_size.1);
        logical_source_region.clamp(source_logical_dimensions.0, source_logical_dimensions.1);
        let mut logical_dirty_source_region =
            PixelRegion::for_whole_size(source_logical_dimensions.0, source_logical_dimensions.1);
        let mut logical_dest_region =
            PixelRegion::for_whole_size(destination_logical_dimensions.0, destination_logical_dimensions.1);
        logical_dest_region.clamp_with_intersection(
            original_dest_point,
            (source_point.0 as i32, source_point.1 as i32),
            (source_size.0 as i32, source_size.1 as i32),
            &mut logical_dirty_source_region,
        );
        if logical_dest_region.width() == 0 || logical_dest_region.height() == 0 {
            return None;
        }
        let source_region = scaled_region(
            logical_source_region,
            source_logical_dimensions.0,
            source_logical_dimensions.1,
            source_dimensions.0,
            source_dimensions.1,
        );
        let filtered_width = source_region.width();
        let filtered_height = source_region.height();

        if filtered_width == 0 || filtered_height == 0 {
            return None;
        }

        let dest_point = scaled_point_i32(
            dest_point,
            destination_logical_dimensions.0,
            destination_logical_dimensions.1,
            destination_dimensions.0,
            destination_dimensions.1,
        );

        let working_texture = match self.acquire_scratch_texture(filtered_width, filtered_height) {
            Ok(texture) => texture,
            Err(error) => {
                log::warn!("Failed to acquire temporary texture for filter application: {error}");
                return None;
            }
        };

        let copy_result = (|| -> Result<bool, BitmapError> {
            self.blit_texture_region(
                source_entry.texture,
                source_dimensions,
                (source_region.x_min, source_region.y_min),
                (filtered_width, filtered_height),
                working_texture.texture,
                (filtered_width, filtered_height),
                (0, 0),
            )?;

            if !filter.impotent() {
                self.apply_cache_entry_filters(
                    working_texture.texture,
                    filtered_width,
                    filtered_height,
                    std::slice::from_ref(&filter),
                )?;
            }

            self.blit_texture_region(
                working_texture.texture,
                (filtered_width, filtered_height),
                (0, 0),
                (filtered_width, filtered_height),
                destination_entry.texture,
                destination_dimensions,
                dest_point,
            )
        })();

        self.release_scratch_texture(working_texture);
        self.active_texture_2d.set(None);

        let copied = match copy_result {
            Ok(copied) => copied,
            Err(error) => {
                log::warn!("Failed to apply filter on glow backend: {error}");
                return None;
            }
        };

        if !copied {
            return None;
        }

        // Core marks the whole destination GPU-dirty after applyFilter, including
        // earlier GPU writes. Its sync callback expects a whole-bitmap buffer.
        let readback_region = PixelRegion::for_whole_size(destination_dimensions.0, destination_dimensions.1);
        Some(self.bitmap_readback_handle(
            destination, readback_region, destination_logical_dimensions.0, destination_logical_dimensions.1,
        ))
    }

    fn viewport_dimensions(&self) -> ViewportDimensions {
        ViewportDimensions {
            width: self.renderbuffer_width as u32,
            height: self.renderbuffer_height as u32,
            scale_factor: self.viewport_scale_factor,
        }
    }

    fn set_viewport_dimensions(&mut self, dimensions: ViewportDimensions) {
        self.view_matrix = [
            [1.0 / (dimensions.width as f32 / 2.0), 0.0, 0.0, 0.0],
            [0.0, -1.0 / (dimensions.height as f32 / 2.0), 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0, 1.0],
        ];

        self.renderbuffer_width = dimensions.width.max(1) as i32;
        self.renderbuffer_height = dimensions.height.max(1) as i32;

        unsafe {
            self.gl
                .viewport(0, 0, self.renderbuffer_width, self.renderbuffer_height);
        }
        self.viewport_scale_factor = dimensions.scale_factor;
    }

    fn register_shape(
        &mut self,
        shape: DistilledShape,
        bitmap_source: &dyn BitmapSource,
    ) -> ShapeHandle {
        self.collect_released_resources();
        let mesh = Arc::new(match self.register_shape_internal(shape, bitmap_source) {
            Ok(mesh) => mesh,
            Err(e) => {
                log::error!("Couldn't register shape: {e:?}");
                Mesh {
                    storage_bytes: 0,
                    gl: self.gl.clone(),
                    draws: vec![],
                }
            }
        });

        if self.profiled_submits.is_some() {
            self.profiled_meshes.push(Arc::downgrade(&mesh));
        }
        ShapeHandle(mesh)
    }

    fn submit_frame(
        &mut self,
        clear: Color,
        commands: CommandList,
        cache_entries: Vec<BitmapCacheEntry>,
    ) {
        self.collect_orphaned_readbacks();
        self.collect_released_resources();

        for entry in cache_entries {
            let cache = as_registry_data(&entry.handle);
            let cache_texture = cache.texture;
            let cache_width = cache.width.get();
            let cache_height = cache.height.get();
            let cache_orig_w = cache.original_width.get();
            let cache_orig_h = cache.original_height.get();
            let render_result = if cache_orig_w != cache_width || cache_orig_h != cache_height {
                self.render_to_texture_scaled(
                    cache_texture,
                    cache_orig_w,
                    cache_orig_h,
                    cache_width,
                    cache_height,
                    Some(entry.clear),
                    entry.commands,
                )
            } else {
                self.render_to_texture(
                    cache_texture,
                    cache_width,
                    cache_height,
                    Some(entry.clear),
                    entry.commands,
                )
            };
            if let Err(error) = render_result {
                log::warn!("Failed to render cache entry on glow backend: {error}");
                continue;
            }
            if !entry.filters.is_empty() {
                let filter_result = self.apply_cache_entry_filters(
                    cache_texture,
                    cache_width,
                    cache_height,
                    &entry.filters,
                );
                if let Err(error) = filter_result {
                    log::warn!("Failed to apply cache-entry filters on glow backend: {error}");
                }
            }
        }

        let screen_result = self.render_to_screen(clear, commands);
        if let Err(error) = screen_result {
            log::warn!("Failed to render frame on glow backend: {error}");
        }
        if let Some(count) = &mut self.profiled_submits {
            *count += 1;
            if *count % 60 == 0 {
                self.profiled_meshes.retain(|mesh| mesh.strong_count() != 0);
                let mesh_bytes: usize = self.profiled_meshes.iter()
                    .filter_map(Weak::upgrade).map(|mesh| mesh.storage_bytes).sum();
                let texture_bytes: usize = self.texture_resources.iter()
                    .filter_map(|resource| resource.weak.upgrade())
                    .map(|data| data.width.get() as usize * data.height.get() as usize * 4).sum();
                let pbo_bytes: usize = self.pending_readbacks.values().map(|pbo| pbo.size_bytes).sum::<usize>()
                    + self.reusable_readback_pbos.iter().map(|pbo| pbo.size_bytes).sum::<usize>()
                    + self.upload_pbos.iter().map(|pbo| pbo.size_bytes).sum::<usize>();
                eprintln!("RESOURCEPROFILE frames={} textures={} texture_MiB={:.3} meshes={} mesh_MiB={:.3} pbo_MiB={:.3}",
                    count, self.texture_resources.len(), texture_bytes as f64 / 1048576.0,
                    self.profiled_meshes.len(), mesh_bytes as f64 / 1048576.0, pbo_bytes as f64 / 1048576.0);
                eprintln!("CACHEPROFILE frames={} scratch_count={} scratch_MiB={:.3} color_fbos={}",
                    count, self.scratch_texture_pool.len(),
                    scratch_texture_pool_bytes(&self.scratch_texture_pool) as f64 / 1048576.0,
                    self.color_target_fbos.len());
                eprintln!("READBACKPROFILE deferred={} resolved={} preserved={} cancelled={} pending={} idle_cache_MiB={:.3} evicted_MiB={:.3}",
                    self.readbacks_deferred, self.readbacks_resolved, self.readbacks_preserved,
                    self.readbacks_cancelled, self.pending_readbacks.len(),
                    self.idle_gpu_cache_bytes() as f64 / 1048576.0,
                    self.cache_bytes_evicted as f64 / 1048576.0);
            }
        }
        self.maintain_gpu_caches();
    }

    fn register_bitmap(&mut self, bitmap: Bitmap<'_>) -> Result<BitmapHandle, BitmapError> {
        self.collect_released_resources();
        let scale = self.texture_scale();
        let orig_w = bitmap.width();
        let orig_h = bitmap.height();
        let tex_width = (orig_w as f32 * scale).max(1.0) as u32;
        let tex_height = (orig_h as f32 * scale).max(1.0) as u32;

        self.ensure_texture_size_supported(tex_width, tex_height)?;

        let texture = unsafe {
            self.gl
                .create_texture()
                .map_err(|_| BitmapError::Unimplemented("Unable to create texture".into()))?
        };
        self.discard_color_target(texture);
        self.bind_texture_2d(texture);
        if let Err(error) = self.upload_bitmap_region(
            &bitmap,
            tex_width,
            tex_height,
            PixelRegion::for_whole_size(tex_width, tex_height),
            true,
        ) {
            unsafe {
                self.gl.delete_texture(texture);
            }
            self.active_texture_2d.set(None);
            return Err(error);
        }

        let entry = Arc::new(RegistryData::new(
            self.gl.clone(),
            texture,
            tex_width,
            tex_height,
            orig_w,
            orig_h,
            None,
        ));
        self.set_texture_parameters(
            entry.as_ref(),
            glow::LINEAR as i32,
            glow::CLAMP_TO_EDGE as i32,
        );
        self.texture_resources.push(TextureResource {
            texture,
            recyclable: false,
            weak: Arc::downgrade(&entry),
        });

        Ok(BitmapHandle(entry))
    }

    fn update_texture(
        &mut self,
        handle: &BitmapHandle,
        bitmap: Bitmap<'_>,
        region: PixelRegion,
    ) -> Result<(), BitmapError> {
        let entry = as_registry_data(handle);
        self.preserve_deferred_readbacks(entry.texture);
        self.bind_texture_2d(entry.texture);
        let scale = self.texture_scale();
        let orig_w = bitmap.width();
        let orig_h = bitmap.height();
        let tex_width = (orig_w as f32 * scale).max(1.0) as u32;
        let tex_height = (orig_h as f32 * scale).max(1.0) as u32;
        self.ensure_texture_size_supported(tex_width, tex_height)?;

        let physical_size_changed = tex_width != entry.width.get() || tex_height != entry.height.get();
        let logical_size_changed = orig_w != entry.original_width.get() || orig_h != entry.original_height.get();
        let upload_region = if physical_size_changed || logical_size_changed {
            PixelRegion::for_whole_size(tex_width, tex_height)
        } else {
            let mut logical_region = region;
            logical_region.clamp(orig_w, orig_h);
            scaled_region(logical_region, orig_w, orig_h, tex_width, tex_height)
        };
        if upload_region.width() == 0 || upload_region.height() == 0 {
            return Ok(());
        }

        if physical_size_changed {
            self.validated_color_targets.remove(&entry.texture);
        }
        self.upload_bitmap_region(
            &bitmap,
            tex_width,
            tex_height,
            upload_region,
            physical_size_changed,
        )?;
        entry.width.set(tex_width);
        entry.height.set(tex_height);
        entry.original_width.set(orig_w);
        entry.original_height.set(orig_h);
        Ok(())
    }

    fn create_context3d(
        &mut self,
        _profile: Context3DProfile,
    ) -> Result<Box<dyn Context3D>, BitmapError> {
        Err(BitmapError::Unimplemented("createContext3D".into()))
    }

    fn debug_info(&self) -> Cow<'static, str> {
        let quality = self.quality.to_string();
        Cow::Owned(format!("Renderer: OpenGL ES (Glow) | Quality: {quality}"))
    }

    fn name(&self) -> &'static str {
        "glow-gles"
    }

    fn set_quality(&mut self, quality: StageQuality) {
        //println!("set_quality:{}", quality);
        if self.force_quality == StageQuality::default() {
            self.quality = quality;
        }
    }

    fn compile_pixelbender_shader(
        &mut self,
        _shader: ruffle_render::pixel_bender::PixelBenderShader,
    ) -> Result<ruffle_render::pixel_bender::PixelBenderShaderHandle, BitmapError> {
        Err(BitmapError::Unimplemented(
            "compile_pixelbender_shader".into(),
        ))
    }

    fn resolve_sync_handle(
        &mut self,
        handle: Box<dyn SyncHandle>,
        with_rgba: RgbaBufRead,
    ) -> Result<(), BitmapError> {
        let handle = (handle as Box<dyn Any>)
            .downcast::<GlSyncHandle>()
            .map_err(|_| BitmapError::Unimplemented("Invalid sync handle type".into()))?;

        let mut state = std::mem::take(&mut *handle.0.lock().unwrap());
        if let Some((bitmap, _)) = &state.deferred {
            let texture = as_registry_data(bitmap).texture;
            if let Some(handles) = self.deferred_readbacks.get_mut(&texture) {
                let weak = Arc::downgrade(&handle.0);
                handles.retain(|entry| !Weak::ptr_eq(entry, &weak));
                if handles.is_empty() { self.deferred_readbacks.remove(&texture); }
            }
            self.readbacks_resolved += 1;
            self.submit_readback(&mut state);
        }
        let handle = state;
        if let Some(readback_id) = handle.readback_id {
            return self.resolve_async_readback(
                readback_id,
                handle.original_width,
                handle.original_height,
                with_rgba,
            );
        }

        let pixel_data = handle.fallback_pixel_data.unwrap_or_default();
        let raw_width = handle.width * 4;

        if pixel_data.is_empty() {
            return Ok(());
        }

        let scaled_w = raw_width / 4;
        let scaled_h = if scaled_w == 0 {
            0
        } else {
            (pixel_data.len() / 4 / scaled_w as usize) as u32
        };

        if handle.original_width != 0
            && handle.original_height != 0
            && (handle.original_width != scaled_w || handle.original_height != scaled_h)
        {
            let upscaled = resize_readback_rgba(
                &pixel_data,
                scaled_w,
                scaled_h,
                handle.original_width,
                handle.original_height,
            );
            with_rgba(&upscaled, handle.original_width * 4);
        } else {
            with_rgba(&pixel_data, raw_width);
        }

        Ok(())
    }

    fn run_pixelbender_shader(
        &mut self,
        _handle: ruffle_render::pixel_bender::PixelBenderShaderHandle,
        _arguments: &[ruffle_render::pixel_bender_support::PixelBenderShaderArgument],
        _target: &PixelBenderTarget,
    ) -> Result<PixelBenderOutput, BitmapError> {
        Err(BitmapError::Unimplemented("run_pixelbender_shader".into()))
    }

    fn create_empty_texture(
        &mut self,
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> Result<BitmapHandle, BitmapError> {
        self.collect_released_resources();
        let orig_w = width.get();
        let orig_h = height.get();
        let scale = self.texture_scale();
        let tex_width = ((orig_w as f32 * scale).max(1.0) as u32).max(1);
        let tex_height = ((orig_h as f32 * scale).max(1.0) as u32).max(1);
        self.ensure_texture_size_supported(tex_width, tex_height)?;

        // Cache handles are cleared by submit_frame before drawing. Reuse
        // released storage at exactly this size instead of creating it again.
        let texture = self.acquire_scratch_texture(tex_width, tex_height)?.texture;
        self.bind_texture_2d(texture);

        let entry = Arc::new(RegistryData::new(
            self.gl.clone(),
            texture,
            tex_width,
            tex_height,
            orig_w,
            orig_h,
            Some(Arc::downgrade(&self.released_cache_textures)),
        ));
        self.set_texture_parameters(
            entry.as_ref(),
            glow::LINEAR as i32,
            glow::CLAMP_TO_EDGE as i32,
        );
        self.texture_resources.push(TextureResource {
            texture,
            recyclable: true,
            weak: Arc::downgrade(&entry),
        });

        Ok(BitmapHandle(entry))
    }
}

impl CommandHandler for GlRenderBackend {
    fn render_bitmap(
        &mut self,
        bitmap: BitmapHandle,
        transform: Transform,
        smoothing: bool,
        pixel_snapping: PixelSnapping,
    ) {
        self.set_stencil_state();
        let entry = as_registry_data(&bitmap);

        let mut matrix = transform.matrix;
        pixel_snapping.apply(&mut matrix);
        matrix *= Matrix::scale(
            entry.original_width.get() as f32,
            entry.original_height.get() as f32,
        );

        let world_matrix = [
            [matrix.a, matrix.b, 0.0, 0.0],
            [matrix.c, matrix.d, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [
                matrix.tx.to_pixels() as f32,
                matrix.ty.to_pixels() as f32,
                0.0,
                1.0,
            ],
        ];

        let mult_color = transform.color_transform.mult_rgba_normalized();
        let add_color = transform.color_transform.add_rgba_normalized();

        let backdrop = self.prepare_destination_blend(&world_matrix, [0.0, 0.0, 1.0, 1.0]);
        let draw = &self.bitmap_quad_draws[0];
        let bitmap_matrix = if let DrawType::Bitmap(BitmapDraw { matrix, .. }) = &draw.draw_type {
            matrix
        } else {
            unreachable!()
        };
        self.bind_vertex_array(Some(draw.vao));

        let program = &self.bitmap_program;

        if !std::ptr::eq(program, self.active_program) {
            unsafe {
                self.gl.use_program(Some(program.program));
            }
            self.active_program = program as *const ShaderProgram;
            program.uniform_matrix4fv(&self.gl, ShaderUniform::ViewMatrix, &self.view_matrix);
            self.mult_color = None;
            self.add_color = None;
        }

        program.uniform_matrix4fv(&self.gl, ShaderUniform::WorldMatrix, &world_matrix);
        program.set_destination_blend(&self.gl, backdrop.as_ref().map_or(0, |_| self.destination_blend_mode()));
        if Some(mult_color) != self.mult_color {
            program.uniform4fv(&self.gl, ShaderUniform::MultColor, &mult_color);
            self.mult_color = Some(mult_color);
        }
        if Some(add_color) != self.add_color {
            program.uniform4fv(&self.gl, ShaderUniform::AddColor, &add_color);
            self.add_color = Some(add_color);
        }

        program.uniform_matrix3fv(&self.gl, ShaderUniform::TextureMatrix, bitmap_matrix);
        self.active_bitmap_draw = std::ptr::null();

        self.bind_texture_2d(entry.texture);

        let filter = if smoothing && self.quality != StageQuality::Low {
            glow::LINEAR as i32
        } else {
            glow::NEAREST as i32
        };
        self.set_texture_parameters(entry, filter, glow::CLAMP_TO_EDGE as i32);
        unsafe {
            self.gl
                .draw_elements(glow::TRIANGLE_FAN, draw.num_indices, glow::UNSIGNED_INT, 0);
        }
        if let Some(backdrop) = backdrop { self.release_scratch_texture(backdrop); }
    }

    fn render_shape(&mut self, shape: ShapeHandle, transform: Transform) {
        let world_matrix = [
            [transform.matrix.a, transform.matrix.b, 0.0, 0.0],
            [transform.matrix.c, transform.matrix.d, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [
                transform.matrix.tx.to_pixels() as f32,
                transform.matrix.ty.to_pixels() as f32,
                0.0,
                1.0,
            ],
        ];

        let mult_color = transform.color_transform.mult_rgba_normalized();
        let add_color = transform.color_transform.add_rgba_normalized();

        self.set_stencil_state();

        let mesh = as_mesh(&shape);
        let mut initialized_programs = [false; 3];
        for draw in &mesh.draws {
            let num_indices = if self.mask_state != MaskState::DrawMaskStencil
                && self.mask_state != MaskState::ClearMaskStencil
            {
                draw.num_indices
            } else {
                draw.num_mask_indices
            };
            if num_indices == 0 {
                continue;
            }

            let backdrop = self.prepare_destination_blend(&world_matrix, draw.bounds);
            self.bind_vertex_array(Some(draw.vao));

            let (program, program_index) = match &draw.draw_type {
                DrawType::Color => (&self.color_program, 0),
                DrawType::Gradient(_) => (&self.gradient_program, 1),
                DrawType::Bitmap(_) => (&self.bitmap_program, 2),
            };

            if !std::ptr::eq(program, self.active_program) {
                unsafe {
                    self.gl.use_program(Some(program.program));
                }
                self.active_program = program as *const ShaderProgram;
                program.uniform_matrix4fv(&self.gl, ShaderUniform::ViewMatrix, &self.view_matrix);
            }

            if !initialized_programs[program_index] {
                program.uniform_matrix4fv(&self.gl, ShaderUniform::WorldMatrix, &world_matrix);
                program.uniform4fv(&self.gl, ShaderUniform::MultColor, &mult_color);
                program.uniform4fv(&self.gl, ShaderUniform::AddColor, &add_color);
                initialized_programs[program_index] = true;
            }
            program.set_destination_blend(&self.gl, backdrop.as_ref().map_or(0, |_| self.destination_blend_mode()));

            match &draw.draw_type {
                DrawType::Color => (),
                DrawType::Gradient(gradient) => {
                    let gradient_ptr = gradient.as_ref() as *const Gradient;
                    if self.active_gradient != gradient_ptr {
                        program.uniform_matrix3fv(
                            &self.gl,
                            ShaderUniform::TextureMatrix,
                            &gradient.matrix,
                        );
                        program.uniform1i(
                            &self.gl,
                            ShaderUniform::GradientType,
                            gradient.gradient_type,
                        );
                        program.uniform1fv(&self.gl, ShaderUniform::GradientRatios, &gradient.ratios);
                        program.uniform4fv(
                            &self.gl,
                            ShaderUniform::GradientColors,
                            bytemuck::cast_slice(&gradient.colors),
                        );
                        program.uniform1i(
                            &self.gl,
                            ShaderUniform::GradientRepeatMode,
                            gradient.repeat_mode,
                        );
                        program.uniform1f(
                            &self.gl,
                            ShaderUniform::GradientFocalPoint,
                            gradient.focal_point,
                        );
                        program.uniform1i(
                            &self.gl,
                            ShaderUniform::GradientInterpolation,
                            (gradient.interpolation == GradientInterpolation::LinearRgb) as i32,
                        );
                        self.active_gradient = gradient_ptr;
                    }
                }
                DrawType::Bitmap(bitmap) => {
                    let entry = match &bitmap.handle {
                        Some(handle) => as_registry_data(handle),
                        None => {
                            log::warn!("Tried to render a handleless bitmap");
                            if let Some(backdrop) = backdrop { self.release_scratch_texture(backdrop); }
                            continue;
                        }
                    };

                    let bitmap_ptr = bitmap as *const BitmapDraw;
                    if self.active_bitmap_draw != bitmap_ptr {
                        program.uniform_matrix3fv(
                            &self.gl,
                            ShaderUniform::TextureMatrix,
                            &bitmap.matrix,
                        );
                        self.active_bitmap_draw = bitmap_ptr;
                    }

                    self.bind_texture_2d(entry.texture);

                    let filter = if bitmap.is_smoothed {
                        glow::LINEAR as i32
                    } else {
                        glow::NEAREST as i32
                    };
                    let wrap = if bitmap.is_repeating {
                        glow::REPEAT as i32
                    } else {
                        glow::CLAMP_TO_EDGE as i32
                    };
                    self.set_texture_parameters(entry, filter, wrap);
                }
            }

            unsafe {
                self.gl
                    .draw_elements(glow::TRIANGLES, num_indices, glow::UNSIGNED_INT, 0);
            }
            if let Some(backdrop) = backdrop { self.release_scratch_texture(backdrop); }
        }
        self.mult_color = Some(mult_color);
        self.add_color = Some(add_color);
    }

    fn render_stage3d(&mut self, _bitmap: BitmapHandle, _transform: Transform) {
        panic!("Stage3D should not have been created on Glow backend")
    }

    fn draw_rect(&mut self, color: Color, matrix: Matrix) {
        self.draw_quad::<{ glow::TRIANGLE_FAN }, -1>(color, matrix)
    }

    fn draw_line(&mut self, color: Color, mut matrix: Matrix) {
        matrix.tx += Twips::HALF_PX;
        matrix.ty += Twips::HALF_PX;
        self.draw_quad::<{ glow::LINE_STRIP }, 2>(color, matrix)
    }

    fn draw_line_rect(&mut self, color: Color, mut matrix: Matrix) {
        matrix.tx += Twips::HALF_PX;
        matrix.ty += Twips::HALF_PX;
        self.draw_quad::<{ glow::LINE_LOOP }, -1>(color, matrix)
    }

    fn push_mask(&mut self) {
        debug_assert!(
            self.mask_state == MaskState::NoMask || self.mask_state == MaskState::DrawMaskedContent
        );
        self.num_masks += 1;
        self.mask_state = MaskState::DrawMaskStencil;
        self.mask_state_dirty = true;
    }

    fn activate_mask(&mut self) {
        debug_assert!(self.num_masks > 0 && self.mask_state == MaskState::DrawMaskStencil);
        self.mask_state = MaskState::DrawMaskedContent;
        self.mask_state_dirty = true;
    }

    fn deactivate_mask(&mut self) {
        debug_assert!(self.num_masks > 0 && self.mask_state == MaskState::DrawMaskedContent);
        self.mask_state = MaskState::ClearMaskStencil;
        self.mask_state_dirty = true;
    }

    fn pop_mask(&mut self) {
        debug_assert!(self.num_masks > 0 && self.mask_state == MaskState::ClearMaskStencil);
        self.num_masks -= 1;
        self.mask_state = if self.num_masks == 0 {
            MaskState::NoMask
        } else {
            MaskState::DrawMaskedContent
        };
        self.mask_state_dirty = true;
    }

    fn blend(&mut self, commands: CommandList, blend: RenderBlendMode) {
        self.push_blend_mode(blend);
        commands.execute(self);
        self.pop_blend_mode();
    }

    fn render_alpha_mask(&mut self, maskee_commands: CommandList, _mask_commands: CommandList) {
        maskee_commands.execute(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readback_resize_matches_nearest_neighbor_for_all_small_dimensions() {
        // Covers up/down scaling, non-integral ratios, repeated rows, equal
        // widths, empty images and arbitrary RGBA bytes (including alpha).
        for src_width in 0..=7 {
            for src_height in 0..=7 {
                let src: Vec<u8> = (0..rgba_texture_bytes(src_width, src_height))
                    .map(|i| (i * 73 + 19) as u8)
                    .collect();
                for dst_width in 0..=9 {
                    for dst_height in 0..=9 {
                        let mut expected = vec![0; rgba_texture_bytes(dst_width, dst_height)];
                        if src_width > 0 && src_height > 0 && dst_width > 0 && dst_height > 0 {
                            for y in 0..dst_height {
                                for x in 0..dst_width {
                                    let sx = x * src_width / dst_width;
                                    let sy = y * src_height / dst_height;
                                    let s = (sy * src_width + sx) as usize * 4;
                                    let d = (y * dst_width + x) as usize * 4;
                                    expected[d..d + 4].copy_from_slice(&src[s..s + 4]);
                                }
                            }
                        }
                        assert_eq!(
                            resize_readback_rgba(&src, src_width, src_height, dst_width, dst_height),
                            expected,
                            "{src_width}x{src_height} -> {dst_width}x{dst_height}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn bitmap_conversion_matches_render_bitmap_conversion() {
        let width = 3;
        let height = 3;
        let luma = vec![16, 32, 64, 96, 128, 160, 192, 224, 235];
        let chroma = vec![128, 96, 160, 128];
        for format in [BitmapFormat::Yuv420p, BitmapFormat::Yuva420p] {
            let mut data = luma.clone();
            data.extend_from_slice(&chroma);
            data.extend_from_slice(&chroma);
            if format == BitmapFormat::Yuva420p {
                data.extend_from_slice(&[255, 224, 192, 160, 128, 96, 64, 32, 0]);
            }
            let bitmap = Bitmap::new(width, height, format, data);
            let expected = bitmap.clone().to_rgba().data().to_vec();
            let mut actual = Vec::new();
            write_bitmap_rgba_region(
                &mut actual,
                &bitmap,
                width,
                height,
                PixelRegion::for_whole_size(width, height),
            );
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn bitmap_conversion_writes_only_scaled_region() {
        let bitmap = Bitmap::new(
            2,
            2,
            BitmapFormat::Rgb,
            vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255],
        );
        let mut actual = Vec::new();
        write_bitmap_rgba_region(
            &mut actual,
            &bitmap,
            4,
            4,
            PixelRegion::for_region(2, 0, 2, 2),
        );
        assert_eq!(actual, vec![0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255]);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod blend_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "../tests/support/gl_readback.rs"]
mod readback_tests;
