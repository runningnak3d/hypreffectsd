// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! wgpu device + presentation surface for the overlay.
//!
//! M0 rendered full-screen clear colors (flash). M1 adds:
//! - `DrawOp` frames: clear + textured draws in one pass,
//! - the `ghost` pipeline (fullscreen triangle, rect-cropped texture
//!   sample), and
//! - `upload_texture` for screencopy SHM pixels (handles the 256-byte
//!   row alignment wgpu demands).
//!
//! The tornado module (M2) adds its own pipeline on the same device.

use std::env;
use std::ffi::c_void;
use std::ptr::NonNull;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt as _;
use raw_window_handle::{
    DisplayHandle, HasDisplayHandle, RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle,
    WaylandWindowHandle,
};

const GHOST_SHADER: &str = include_str!("../shaders/ghost.wgsl");
pub(crate) const TORNADO_SHADER: &str = include_str!("../shaders/tornado.wgsl");
pub const LAVA_SHADER: &str = include_str!("../shaders/lava.wgsl");
pub const TIDAL_SHADER: &str = include_str!("../shaders/tidal.wgsl");
pub const MORPH_SHADER: &str = include_str!("../shaders/morph.wgsl");
const DRAGCLOTH_SHADER: &str = include_str!("../shaders/dragcloth.wgsl");

/// The drag cloth's sheet: `anim::dragcloth::VERTICES` points, each
/// with a normal, each twice (front and back).
pub const DRAGCLOTH_VERTEX_FLOATS: usize = 5;
pub const DRAGCLOTH_VERTICES: usize = 2 * crate::anim::dragcloth::VERTICES;
pub const DRAGCLOTH_INDICES: usize = 3 * crate::anim::dragcloth::TRIANGLES;

pub mod smoke;

/// Draw slots per frame (uniform ring + dynamic offsets).
pub(crate) const MAX_DRAWS: usize = 8;
/// One uniform ring slot, in bytes: a multiple of
/// min_uniform_buffer_offset_alignment (256) that fits the largest
/// uniform block any pipeline binds — the storm's six vec4s, and the
/// library effects' std140 block (one vec4 per uniform, see
/// `EffectUniforms`).
pub(crate) const UNIFORM_SLOT: usize = 512;

/// Which window-replacement mesh the storm draws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StormStyle {
    /// Flat window quad with genie shrink (stash/open).
    Flat,
    /// Shatter grid: fragments spiral into the funnel.
    Pieces,
    /// Liquid genie: the window bends, narrows and ripples into the
    /// drain portal (macOS genie reference).
    #[allow(dead_code)] // alternative style
    Genie,
    /// CPU cloth simulation streamed through a storage buffer: the
    /// window is fabric, sucked into the vortex (hyprimate cloth look).
    Cloth,
    /// Lava: a pool forms under the window, flames lick the neighbors,
    /// the window sinks in and melts row by row. The overlay clears
    /// when the pool cools — other windows were only ever "burned" by
    /// overlay pixels, so everything restores perfectly.
    Lava,
    /// Tidal: a breaking wave sweeps across the window from the
    /// monitor's far edge, drowning the content in foam, then drains.
    Tidal,
    /// Morph cloth: a window's capture travels from rect A to rect B
    /// like fabric picked up by its leading edge (morph.wgsl).
    MorphCloth,
}

/// One frame's work. Colors are premultiplied at clear time; textures
/// are sampled with straight alpha and premultiplied in the shader.
pub enum DrawOp<'a> {
    Clear([f32; 4]),
    /// Draw a captured texture at `rect` = [x, y, w, h] in buffer pixels.
    Texture { texture: &'a wgpu::Texture, rect: [f32; 4], alpha: f32 },
    /// The 3D storm: parametric mesh + window texture + per-frame state.
    /// `cloth` carries the CPU-simulated sheet positions ([x, y, z, w]
    /// per grid point) when `style` is Cloth.
    Tornado {
        texture: &'a wgpu::Texture,
        uniforms: Box<StormUniforms>,
        style: StormStyle,
        cloth: &'a [[f32; 4]],
    },
    /// A library effect: the window grid drawn through that effect's
    /// pipeline (fragment work only; the vertex stage maps the grid to
    /// the rect), with the std140 uniform block filled in by the effect's
    /// Rust side from the slot table build.rs generates beside the shader.
    Effect {
        texture: &'a wgpu::Texture,
        uniforms: &'a EffectUniforms,
        effect: EffectId,
    },
    /// The drag cloth (`anim::dragcloth`): the capture on a solved
    /// sheet. `vertices` is x, y, nx, ny, nz per vertex; `indices` are
    /// triangles back to front into it.
    Cloth {
        texture: &'a wgpu::Texture,
        uniforms: ClothUniforms,
        vertices: &'a [f32],
        indices: &'a [u16],
    },
    /// hyprimate's smoke: run the solver for this frame (before the
    /// overlay's pass), then composite it over the overlay.
    Smoke {
        texture: &'a wgpu::Texture,
        uniforms: Box<SmokeUniforms>,
        frame: SmokeOp,
    },
    /// hyprimate's rotation: the old view (source) out, the new
    /// (destination) in, over `wall` — the compositor's own background.
    /// `band` is the strip between the bars, in buffer px from the top
    /// (`y0..y1`); outside it the real bars show through.
    Rotation {
        source: &'a wgpu::Texture,
        destination: &'a wgpu::Texture,
        wall: &'a wgpu::Texture,
        uniforms: RotationUniforms,
        band: Option<(u32, u32)>,
    },
    /// The interactive cube: the workspaces on the faces of a die
    /// (`shaders/cube.wgsl`, `anim/die.rs`), one draw, the bars' band
    /// left alone.
    Cube(CubeDraw<'a>),
}

/// hyprimate's workspace rotation: the old view swings out as the new
/// swings in, both as walls of one prism (see `build/rotation.rs`).
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct RotationUniforms {
    /// The screen (buffer px), the direction (+1/−1), the progress 0..1.
    pub hx_a: [f32; 4],
    /// The gap's style (0: the views' edges bridge it; 1: a colour),
    /// its blur, whether both sides share a wallpaper, spare.
    pub hx_b: [f32; 4],
    /// The gap's colour.
    pub hx_c: [f32; 4],
}

/// The most workspaces a cube has: one binding in the shader's texture
/// array, and a device limit (`max_binding_array_elements_per_shader_stage`).
pub const CUBE_MAX_WORKSPACES: usize = 12;

/// The most faces a die is drawn with, in the block: a dodecahedron
/// with its corners cut off is twelve decagons and twenty seams. Only
/// the faces that carry a workspace take a texture.
pub const CUBE_MAX_FACES: usize = 32;

/// The most vertices a die's face is drawn with — the one number, so
/// the block and the outlines cannot disagree.
pub const CUBE_MAX_VERTICES: usize = crate::anim::die::MAX_DRAWN_VERTICES;

/// One face of the die, as `shaders/cube.wgsl` takes it (body
/// coordinates; see `anim::die::DieFace`).
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct FaceUniforms {
    /// The image's centre; its texture in the array (-1: none).
    pub centre: [f32; 4],
    /// The image's half-width vector; the outline's vertex count.
    pub right: [f32; 4],
    /// The image's half-height vector; 1 in `w` when the scene is not
    /// captured yet.
    pub up: [f32; 4],
    /// The outward normal; the plane's distance from the centre.
    pub normal: [f32; 4],
    /// A vertex in xyz, as the face is drawn this frame
    /// (`CubeCore::uniforms`); w spare.
    pub outline: [[f32; 4]; CUBE_MAX_VERTICES],
}

/// The cube's uniform block (`shaders/cube.wgsl`): the view, the
/// frame, the band, and the die — one entry a face.
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct CubeUniforms {
    /// The orientation's x, y, z; the camera's distance.
    pub view: [f32; 4],
    /// The orientation's w; spare; the band's aspect; the faces'
    /// brightness.
    pub frame: [f32; 4],
    /// The camera's corner view (`CubeCore::seat`): a quaternion, its
    /// vector and its scalar.
    pub seat: [f32; 4],
    /// The band's share of the surface's height, its centre in clip
    /// space, and the rows of a capture a face shows.
    pub band: [f32; 4],
    /// How many faces the block holds; the rest spare.
    pub count: [f32; 4],
    pub faces: [FaceUniforms; CUBE_MAX_FACES],
}

/// How many bytes the cube's block takes.
pub const CUBE_UNIFORM_SIZE: u64 = (16 * (5 + CUBE_MAX_FACES * (4 + CUBE_MAX_VERTICES))) as u64;

/// The vertices a face is drawn with: its outline as triangles about
/// the image's centre in a triangle list, three a triangle — one an
/// edge of the outline — for an outline of up to
/// [`CUBE_MAX_VERTICES`]. The shader's mapping is mirrored, and pinned,
/// in the tests below.
pub const CUBE_FAN_VERTICES: u32 = (3 * CUBE_MAX_VERTICES) as u32;

/// The cube's pipeline and bind groups. The faces are a binding array,
/// which wgpu keeps in a bind group of its own; the view and the
/// sampler sit in another, around a uniform block of the cube's own
/// (a group may not mix an array with a dynamically offset buffer).
#[derive(Clone)]
struct CubeAssets {
    pipe: wgpu::RenderPipeline,
    view: wgpu::BindGroup,
    faces_layout: wgpu::BindGroupLayout,
}

/// One frame of the cube: a texture per workspace in ring order
/// (`None`: blank) — the die's first faces are the workspaces', in that
/// order — the block (whose `count` says how many faces the solid has;
/// the shader counts instances from it), and the band between the bars
/// it is drawn in.
pub struct CubeDraw<'a> {
    pub faces: Vec<Option<&'a wgpu::Texture>>,
    /// The faces far to near: one draw a face, the nearest last. A
    /// solid whose landing face is relaxing into the screen is not
    /// convex, and there is no depth buffer.
    pub order: Vec<u32>,
    pub uniforms: Box<CubeUniforms>,
    pub band: Option<(u32, u32)>,
}

/// The smoke solver's uniform block: the model's twenty-two vec4s
/// (`p00`…`p21`), then the window's rect and the fluid domain's rect,
/// in buffer pixels.
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct SmokeUniforms {
    pub p: [[f32; 4]; 22],
    pub hx_rect: [f32; 4],
    pub hx_domain: [f32; 4],
}

/// Where the drag cloth's window is, and how it is lit.
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct ClothUniforms {
    /// The window: x, y, w, h in buffer pixels.
    pub window: [f32; 4],
    /// Overlay w, h; shadow strength (shading); highlight (shine).
    pub buffer: [f32; 4],
    /// Up to two bars (x, y, w, h in buffer pixels; h = 0: none) the
    /// sheet stays under, as the real window would.
    pub bar_a: [f32; 4],
    pub bar_b: [f32; 4],
}

/// hyprimate's smoke: the solver's frame (see `gpu::smoke`).
#[derive(Clone, Copy)]
pub struct SmokeOp {
    /// One frame's ask of the solver: [`smoke::STEP_PRIME`], [`smoke::STEP_RUN`] or [`smoke::STEP_KEEP`].
    pub step: u8,
    /// The grid, in cells.
    pub width: u32,
    pub height: u32,
}

/// Which library effect a `DrawOp::Effect` draws — an index into
/// `crate::bmw::EFFECTS`, the table build.rs generates from the
/// vendored Burn-My-Windows shaders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectId(pub u8);

/// The uniform block of a library effect, as raw f32s. Members sit at
/// the byte offsets build.rs read off the compiled module — naga's
/// block layout is tight (f32 at 4, vec2 at 8, vec4 at 16), not
/// OpenGL's std140. The host's own uniforms lead every block at fixed
/// offsets: the window rect `[x, y, w, h]` in buffer pixels at 0 and
/// `[overlay W, H, time_s, progress]` at 16, which the vertex stage
/// reads to place the grid; the library's follow at 32, one constant per
/// uniform in `crate::bmw`. Fills one `UNIFORM_SLOT`.
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub struct EffectUniforms(pub [f32; UNIFORM_SLOT / 4]);

impl EffectUniforms {
    pub const fn new() -> Self {
        Self([0.0; UNIFORM_SLOT / 4])
    }
    pub fn set1(&mut self, offset: usize, x: f32) {
        self.0[offset / 4] = x;
    }
    pub fn set2(&mut self, offset: usize, v: [f32; 2]) {
        self.0[offset / 4..offset / 4 + 2].copy_from_slice(&v);
    }
    pub fn set4(&mut self, offset: usize, v: [f32; 4]) {
        self.0[offset / 4..offset / 4 + 4].copy_from_slice(&v);
    }
}

/// GPU-pushed uniforms for the ghost pipeline.
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct GhostUniforms {
    /// rect x,y,w,h in buffer pixels.
    rect: [f32; 4],
    /// overlay w,h, global alpha, unused.
    overlay: [f32; 4],
}

/// GPU-pushed state for the tornado (genie geometry + tuning), 128 B.
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct StormUniforms {
    /// window rect x,y,w,h in buffer pixels.
    pub rect: [f32; 4],
    /// overlay W, H, time_s, progress.
    pub out_time: [f32; 4],
    /// axis_x, mouth_y, r_mouth, drain_y.
    pub geom: [f32; 4],
    /// twist, turbulence, darkness, feed.
    pub params: [f32; 4],
    /// bands, width, horizon, rim_glow.
    pub params2: [f32; 4],
    /// shadow pass: [shadow_dy_px, shadow_on, 0, 0].
    pub extra: [f32; 4],
}

/// The GPU context for one wayland session's overlay surface.
pub struct Gpu {
    #[allow(dead_code)] // kept alive: device must outlive the configured surface
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    format: wgpu::TextureFormat,
    alpha_mode: wgpu::CompositeAlphaMode,
    width: u32,
    height: u32,
    configured: bool,
    /// Chosen once from the surface's capabilities (see `create_gpu`).
    present_mode: wgpu::PresentMode,

    ghost_pipeline: wgpu::RenderPipeline,
    ghost_layout: wgpu::BindGroupLayout,
    uniforms: wgpu::Buffer,
    sampler: wgpu::Sampler,

    /// Tornado bind layout: ghost entries + the cloth point storage
    /// the vertex stage reads when style == Cloth.
    tornado_layout: wgpu::BindGroupLayout,
    cloth_buf: wgpu::Buffer,
    /// 1x1 transparent texture for effects that never sample their
    /// capture (the lava pool ignores it).
    pub dummy_tex: wgpu::Texture,

    /// Lazily-built storm assets (shared across tornado animations —
    /// the parametric mesh never changes, animation lives in uniforms).
    tornado: Option<TornadoAssets>,
    /// Library-effect pipelines, built on first use on the storm layout
    /// and kept for the session.
    effect_pipes: std::collections::HashMap<EffectId, wgpu::RenderPipeline>,
    /// The images library effects sample besides the window (their font
    /// atlas, brush…), decoded on first use.
    effect_images: std::collections::HashMap<EffectId, wgpu::Texture>,
    /// The drag cloth's pipeline and its two buffers, written every
    /// frame, built on first use.
    cloth: Option<ClothAssets>,
    /// The smoke solver's textures and pipelines, at one grid size.
    smoke: Option<smoke::Sim>,
    /// The rotation's pipeline and layout, built on first use.
    rotation: Option<(wgpu::RenderPipeline, wgpu::BindGroupLayout)>,
    /// The cube's pipeline and layout, built on first use; the 1×1 black
    /// texture a face with no capture yet shows.
    cube: Option<CubeAssets>,
    cube_buffer: Option<wgpu::Buffer>,
    blank: Option<(wgpu::Texture, wgpu::TextureView)>,
}

struct ClothAssets {
    pipe: wgpu::RenderPipeline,
    vertex: wgpu::Buffer,
    index: wgpu::Buffer,
}

/// A captured window texture, ready for animation modules to reference.
#[derive(Clone)]
pub struct Capture {
    pub texture: wgpu::Texture,
    pub size: [u32; 2],
}

/// SAFETY: `display_ptr` / `surface_ptr` must be valid `wl_display` /
/// `wl_surface` pointers (libwayland-interop compatible, which the
/// wayland-client sys backend provides) that remain valid for the
/// lifetime of the returned `Gpu`.
pub unsafe fn create_gpu(
    display_ptr: *mut c_void,
    surface_ptr: *mut c_void,
) -> Result<Gpu, String> {
    let display_handle = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(display_ptr).ok_or("null wl_display pointer")?,
    ));
    let window_handle = RawWindowHandle::Wayland(WaylandWindowHandle::new(
        NonNull::new(surface_ptr).ok_or("null wl_surface pointer")?,
    ));

    let backends = backends_from_env();
    let mut descriptor = wgpu::InstanceDescriptor::new_with_display_handle(Box::new(
        DisplayHolder(display_handle),
    ));
    descriptor.backends = backends;
    let instance = wgpu::Instance::new(descriptor);

    let surface = unsafe {
        instance
            .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(display_handle),
                raw_window_handle: window_handle,
            })
            .map_err(|e| format!("wgpu surface creation failed: {e}"))?
    };

    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower, // bias to the iGPU Hyprland runs on
        compatible_surface: Some(&surface),
        ..Default::default()
    }))
    .map_err(|e| format!("no wgpu adapter (backends {backends:?}): {e}"))?;

    let info = adapter.get_info();
    log::info!("wgpu adapter: {} ({:?})", info.name, info.backend);

    let (required_features, required_limits) = cube_requirements(&adapter);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("hypreffectsd"),
        // The cube binds an array of twelve textures and indexes it per
        // face: device features, and the shader says so too.
        required_features,
        required_limits,
        default_queue: wgpu::QueueDescriptor { label: Some("hypreffectsd") },
        ..Default::default()
    }))
    .map_err(|e| format!("wgpu device request failed: {e}"))?;
    if device.features().contains(wgpu::Features::TEXTURE_BINDING_ARRAY)
        && device.limits().max_binding_array_elements_per_shader_stage >= CUBE_MAX_WORKSPACES as u32
    {
        log::info!("texture arrays: the cube can be drawn");
    } else {
        log::warn!("no texture arrays on this device: the cube is refused");
    }
    // Validation problems must log, not kill the daemon (wgpu's default
    // handler panics).
    let error_handler: std::sync::Arc<dyn wgpu::UncapturedErrorHandler> =
        std::sync::Arc::new(|e| log::error!("wgpu error: {e}"));
    device.on_uncaptured_error(error_handler);

    let caps = surface.get_capabilities(&adapter);
    if caps.formats.is_empty() {
        return Err("surface reports no usable formats".into());
    }
    // How to present. FIFO queues every frame and makes the next
    // acquire BLOCK when the queue is full — and its releases are the
    // compositor's to send: on this Hyprland a burst of presents at an
    // animation's start (a supersede's blank, frame 0, then a loop
    // render per event, seven in 40 ms) sat a full second waiting, and
    // a 500 ms morph was over when it returned ("cloth doesn't work at
    // all"). Mailbox never blocks: a queued frame nobody has shown yet
    // is replaced by the newer one, so the screen always gets the
    // latest frame and the swapchain cannot fill. FIFO is the fallback.
    let present_mode = [
        wgpu::PresentMode::Mailbox,
        wgpu::PresentMode::Immediate,
        wgpu::PresentMode::Fifo,
    ]
    .into_iter()
    .find(|m| caps.present_modes.contains(m))
    .unwrap_or(wgpu::PresentMode::Fifo);
    log::info!(
        "present mode {present_mode:?} (compositor offers {:?})",
        caps.present_modes
    );
    // Non-sRGB format: clear colors are written as sRGB-encoded values
    // directly; captures upload raw BGRA bytes.
    let preferred = [wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureFormat::Rgba8Unorm];
    let format = preferred
        .iter()
        .find(|f| caps.formats.contains(f))
        .copied()
        .unwrap_or(caps.formats[0]);
    let alpha_mode = pick_alpha_mode(&caps.alpha_modes);
    log::info!("surface format {format:?}, alpha mode {alpha_mode:?}");

    let ghost_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("hypreffectsd-ghost-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                // Ghost samples in the fragment stage; the tornado vertex
                // stage also reads the uniform (funnel math).
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    // The whole slot: every pipeline binds the full ring
                    // stride and uses what its own struct needs of it.
                    min_binding_size: wgpu::BufferSize::new(
                        UNIFORM_SLOT as u64,
                    ),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("hypreffectsd-ghost-shader"),
        source: wgpu::ShaderSource::Wgsl(GHOST_SHADER.into()),
    });

    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("hypreffectsd-ghost-pipeline-layout"),
        bind_group_layouts: &[Some(&ghost_layout)],
        immediate_size: 0,
    });

    let ghost_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("hypreffectsd-ghost-pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hypreffectsd-ghost-uniforms"),
        size: (UNIFORM_SLOT * MAX_DRAWS) as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("hypreffectsd-ghost-sampler"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        ..Default::default()
    });

    // Cloth point storage: (GCOLS+1)*(GROWS+1) points, vec4 each.
    let cloth_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hypreffectsd-cloth-points"),
        size: (29 * 21 * 16) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let tornado_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("hypreffectsd-tornado-bind-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(
                        UNIFORM_SLOT as u64,
                    ),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(16),
                },
                count: None,
            },
            // A library effect's own image (font atlas, brush…), bound
            // only by those that sample one.
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    });

    let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("hypreffectsd-dummy-tex"),
        size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2),
    });
    Ok(Gpu {
        adapter,
        device,
        queue,
        surface,
        format,
        alpha_mode,
        width: 0,
        height: 0,
        configured: false,
        present_mode,
        ghost_pipeline,
        ghost_layout,
        uniforms,
        sampler,
        tornado_layout,
        cloth_buf,
        dummy_tex,
        tornado: None,
        effect_pipes: std::collections::HashMap::new(),
        effect_images: std::collections::HashMap::new(),
        cloth: None,
        smoke: None,
        rotation: None,
        cube: None,
        cube_buffer: None,
        blank: None,
    })
}

/// What the cube asks of a device: the features it needs, and the one
/// limit that is the cube's own — as far as the adapter goes.
fn cube_requirements(adapter: &wgpu::Adapter) -> (wgpu::Features, wgpu::Limits) {
    (
        // The cube binds an array of twelve textures and indexes it per
        // face: device features, and the shader says so too.
        adapter.features()
            & (wgpu::Features::TEXTURE_BINDING_ARRAY | wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING),
        // … and the cube's twelve textures are a device *limit*, which
        // defaults to none.
        wgpu::Limits {
            max_binding_array_elements_per_shader_stage: adapter
                .limits()
                .max_binding_array_elements_per_shader_stage
                .min(CUBE_MAX_WORKSPACES as u32),
            ..wgpu::Limits::default()
        },
    )
}

/// The cube's two layouts, its pipeline, its uniform buffer and its
/// view group: everything the cube asks a device for, asked without a
/// surface. `Gpu::cube_assets` keeps them; the test below asks a
/// headless device for the same — so a pipeline that will not validate
/// fails there, not on a screen. (On 2027-01-01 a second texture array
/// in the shader made this layout ask for twenty-four binding-array
/// elements where the limit is twelve; every frame after it said
/// "RenderPipeline … is invalid", and the cube was dead for an
/// afternoon. Nothing had asked a device before he did.)
fn cube_pipeline(
    device: &wgpu::Device,
    sampler: &wgpu::Sampler,
    format: wgpu::TextureFormat,
) -> (CubeAssets, wgpu::Buffer) {
    let view_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("hypreffectsd-cube-view-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(CUBE_UNIFORM_SIZE),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let faces_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("hypreffectsd-cube-faces-layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: std::num::NonZeroU32::new(CUBE_MAX_WORKSPACES as u32),
        }],
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("hypreffectsd-cube-shader"),
        source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/cube.wgsl").into()),
    });
    // Two groups, and one binding array of twelve in the fragment
    // stage: `max_binding_array_elements_per_shader_stage` counts every
    // array a stage reads, and twelve is the default.
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("hypreffectsd-cube-pipeline-layout"),
        bind_group_layouts: &[Some(&view_layout), Some(&faces_layout)],
        immediate_size: 0,
    });
    let pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("hypreffectsd-cube-pipe"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hypreffectsd-cube-uniforms"),
        size: CUBE_UNIFORM_SIZE,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let view = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("hypreffectsd-cube-view"),
        layout: &view_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (CubeAssets { pipe, view, faces_layout }, uniforms)
}


impl Gpu {
    /// Build (once) the rotation's pipeline and its layout (the host's
    /// block at 0, four textures, four samplers — see `build/rotation.rs`).
    fn rotation_assets(&mut self) -> (wgpu::RenderPipeline, wgpu::BindGroupLayout) {
        if let Some((pipe, layout)) = &self.rotation {
            return (pipe.clone(), layout.clone());
        }
        let texture = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let sampler = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hypreffectsd-rotation-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(48),
                    },
                    count: None,
                },
                texture(1),
                texture(2),
                texture(3),
                texture(4),
                sampler(5),
                sampler(6),
                sampler(7),
                sampler(8),
            ],
        });
        let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hypreffectsd-rotation-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!(concat!(env!("OUT_DIR"), "/rotation.wgsl")).into()),
        });
        let pipeline_layout = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hypreffectsd-rotation-pipeline-layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipe = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hypreffectsd-rotation-pipe"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: self.format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        self.rotation = Some((pipe.clone(), layout.clone()));
        (pipe, layout)
    }

    /// Build (once) the cube's pipeline and bind groups: the block and
    /// the sampler in one group, a fixed array of twelve textures in
    /// the other — wgpu keeps a binding array in a group of its own.
    /// See `shaders/cube.wgsl`.
    fn cube_assets(&mut self) -> CubeAssets {
        if let Some(assets) = &self.cube {
            return assets.clone();
        }
        let (assets, uniforms) = cube_pipeline(&self.device, &self.sampler, self.format);
        self.cube = Some(assets.clone());
        self.cube_buffer = Some(uniforms);
        assets
    }

    /// The cube's uniform buffer, for the frame's write.
    fn cube_uniforms(&self) -> wgpu::Buffer {
        self.cube_buffer.clone().expect("cube assets are built before the first cube frame")
    }

    /// Whether this device can draw the cube (its array of textures is
    /// a device feature; a compositor's GPU driver may not offer it).
    pub fn cube_capable(&self) -> bool {
        self.device.features().contains(wgpu::Features::TEXTURE_BINDING_ARRAY)
            && self.device.limits().max_binding_array_elements_per_shader_stage >= CUBE_MAX_WORKSPACES as u32
    }

    /// The 1×1 black texture a blank face shows, made once.
    fn blank_view(&mut self) -> wgpu::TextureView {
        if let Some((_, view)) = &self.blank {
            return view.clone();
        }
        let texture = self.upload_texture(1, 1, &[0, 0, 0, 0xff]);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.blank = Some((texture, view.clone()));
        view
    }

    /// Write a region of a known-stride BGRA buffer into a texture —
    /// a live face's damage, straight from the shared memory it was
    /// captured into (`live.rs`). `region` is [x, y, w, h] buffer px;
    /// `stride` is bytes a row of the buffer.
    pub fn write_region(&mut self, texture: &wgpu::Texture, region: [u32; 4], stride: u32, bytes: &[u8]) {
        let [x, y, width, height] = region;
        let offset = (y as usize * stride as usize + x as usize * 4) as u64;
        self.queue.write_texture(
            texture.as_image_copy(),
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset,
                bytes_per_row: Some(stride),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
    }

    /// Build (once) the drag cloth's pipeline and buffers.
    fn cloth_assets(&mut self) -> &ClothAssets {
        if self.cloth.is_none() {
            let vertex = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hypreffectsd-cloth-verts"),
                size: (DRAGCLOTH_VERTICES * DRAGCLOTH_VERTEX_FLOATS * 4) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let index = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hypreffectsd-cloth-idx"),
                size: (DRAGCLOTH_INDICES * 2) as u64,
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let shader = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("hypreffectsd-dragcloth-shader"),
                source: wgpu::ShaderSource::Wgsl(DRAGCLOTH_SHADER.into()),
            });
            let layout = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("hypreffectsd-dragcloth-layout"),
                bind_group_layouts: &[Some(&self.ghost_layout)],
                immediate_size: 0,
            });
            let stride = (DRAGCLOTH_VERTEX_FLOATS * 4) as u64;
            let pipe = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("hypreffectsd-dragcloth-pipe"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: stride,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x3],
                    })],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: self.format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                // Two-sided: the sheet's triangles flip when it folds.
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });
            self.cloth = Some(ClothAssets { pipe, vertex, index });
        }
        self.cloth.as_ref().expect("cloth assets built")
    }
}

/// Per-vertex data for the storm: parametric, computed into world space
/// by the vertex shader every frame.
///
/// - `h`: height along the funnel (0 = drain, 1 = mouth)
/// - `theta`: base angle around the axis (streamers add helix in-shader)
/// - `kind`: 0 window quad, 1 funnel tube, 2 streamer strip, 3 debris
/// - `uv`: texture/grid coordinates (meaning depends on kind)
/// - `aux`: kind-dependent extras (debris phase/fraction, streamer seed)
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct StormVertex {
    h: f32,
    theta: f32,
    kind: f32,
    uv: [f32; 2],
    aux: [f32; 2],
}

/// Index ranges into the shared storm mesh, in painter's order.
pub struct StormPiece {
    pub first_index: u32,
    pub count: u32,
}

pub(crate) const STORM_ATTRS: [wgpu::VertexAttribute; 5] = [
    wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32, offset: 0, shader_location: 0 },
    wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32, offset: 4, shader_location: 1 },
    wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32, offset: 8, shader_location: 2 },
    wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 12, shader_location: 3 },
    wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 20, shader_location: 4 },
];

pub(crate) const STORM_VBL: wgpu::VertexBufferLayout = wgpu::VertexBufferLayout {
    array_stride: std::mem::size_of::<StormVertex>() as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &STORM_ATTRS,
};

pub struct TornadoAssets {
    vertex: wgpu::Buffer,
    index: wgpu::Buffer,
    pub window: StormPiece,
    pub debris: StormPiece,
    pub tube: StormPiece,
    pub streamers: StormPiece,
    pub pieces: StormPiece,
    pub genie: StormPiece,
    pub pool: StormPiece,
    pub lavasheet: StormPiece,
    pub flames: StormPiece,
    pub tidalsheet: StormPiece,
    pub tidalspray: StormPiece,
    pub lavadrips: StormPiece,
    /// lava.wgsl pipeline: the melt effect's own module.
    pub lava_pipe: wgpu::RenderPipeline,
    /// tidal.wgsl pipeline: the wave effect's own module.
    pub tidal_pipe: wgpu::RenderPipeline,
    /// morph.wgsl pipeline: the cloth morph on the tidal sheet's grid.
    pub morph_pipe: wgpu::RenderPipeline,
    pipe_none: wgpu::RenderPipeline,
    /// cull front → the far side of the tube (drawn dim, behind).
    pipe_back: wgpu::RenderPipeline,
    /// cull back → the near side.
    pipe_front: wgpu::RenderPipeline,
    /// The storm pipeline layout: library effects build their pipelines
    /// on it too (same bind group: uniforms, texture, sampler, cloth).
    pipe_layout: wgpu::PipelineLayout,
}

/// Deterministic LCG — no rand dependency needed for debris scatter.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 11
    }
    fn unit(&mut self) -> f32 {
        (self.next() % (1 << 24)) as f32 / (1 << 24) as f32
    }
}

/// Build the parametric storm mesh. Topology is static forever; all
/// shape and animation live in uniforms inside the vertex shader.
// Every block ends by advancing `first`, including the last one — a block
// that was last-in-file when written and skipped that line made the next
// piece added after it begin where it began (three times). The final
// advance is unread today; storm_mesh_pieces_partition is the guard.
#[allow(unused_assignments)]
pub(crate) fn build_storm_mesh() -> (Vec<StormVertex>, Vec<u32>, [StormPiece; 12]) {
    let mut verts: Vec<StormVertex> = Vec::new();
    let mut idx: Vec<u32> = Vec::new();
    let mut first = idx.len() as u32;
    let window_piece;
    let debris_piece;
    let tube_piece;
    let streamers_piece;
    let pieces_piece;
    let genie_piece;
    let pool_piece;
    let lavasheet_piece;
    let flames_piece;
    let tidalsheet_piece;
    let tidalspray_piece;
    let lavadrips_piece;

    // -- window quad grid (kind 0): uv = capture coordinates ------------
    {
        const SUB_W: u32 = 24;
        const SUB_H: u32 = 16;
        let base = verts.len() as u32;
        for j in 0..=SUB_H {
            for i in 0..=SUB_W {
                verts.push(StormVertex {
                    h: 0.0,
                    theta: 0.0,
                    kind: 0.0,
                    uv: [i as f32 / SUB_W as f32, j as f32 / SUB_H as f32],
                    aux: [0.0; 2],
                });
            }
        }
        for j in 0..SUB_H {
            for i in 0..SUB_W {
                let v = base + j * (SUB_W + 1) + i;
                idx.extend_from_slice(&[v, v + 1, v + SUB_W + 1, v + SUB_W + 1, v + 1, v + SUB_W + 2]);
            }
        }
        window_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        first = idx.len() as u32;
    }

    // -- drain debris billboards (kind 3) --------------------------------
    {
        const N: u32 = 240;
        let base = verts.len() as u32;
        let mut rng = Lcg(0x5eed_cafe_f00d_0001);
        for _i in 0..N {
            let phase = rng.unit() * std::f32::consts::TAU;
            let frac = rng.unit();
            // four corner vertices per billboard
            for (cx, cy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                verts.push(StormVertex {
                    h: 0.0,
                    theta: 0.0,
                    kind: 3.0,
                    uv: [cx, cy],
                    aux: [phase, frac],
                });
            }
        }
        for i in 0..N {
            let v = base + i * 4;
            idx.extend_from_slice(&[v, v + 1, v + 2, v + 2, v + 1, v + 3]);
        }
        debris_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        first = idx.len() as u32;
    }

    // -- funnel tube (kind 1): rings drain→mouth, wrapped in θ -----------
    {
        const SEG_T: u32 = 110;
        const SEG_R: u32 = 26;
        let base = verts.len() as u32;
        for j in 0..=SEG_T {
            let h = j as f32 / SEG_T as f32;
            for i in 0..SEG_R {
                let theta = i as f32 / SEG_R as f32 * std::f32::consts::TAU;
                verts.push(StormVertex {
                    h,
                    theta,
                    kind: 1.0,
                    uv: [theta / std::f32::consts::TAU, h],
                    aux: [0.0; 2],
                });
            }
        }
        for j in 0..SEG_T {
            for i in 0..SEG_R {
                let v = base + j * SEG_R + i;
                let vn = base + j * SEG_R + (i + 1) % SEG_R;
                let vu = v + SEG_R;
                let vun = vn + SEG_R;
                idx.extend_from_slice(&[v, vu, vn, vn, vu, vun]);
            }
        }
        tube_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        first = idx.len() as u32;
    }

    // -- helical window-content streamers (kind 2) -----------------------
    {
        const STRIPS: u32 = 16;
        const SEG: u32 = 50;
        let base = verts.len() as u32;
        let mut rng = Lcg(0xabcd_1234_5678_9eff);
        for s in 0..STRIPS {
            let seed = rng.unit();
            let theta0 = seed * std::f32::consts::TAU;
            let helix_turns = 1.5 + seed * 1.5;
            let row = base + s * (SEG + 1) * 2;
            for i in 0..=SEG {
                // h: 1 at the mouth (born from the window) → 0 at the drain
                let h = 1.0 - i as f32 / SEG as f32;
                let theta = theta0 + (1.0 - h) * helix_turns * std::f32::consts::TAU;
                for w in [-1.0f32, 1.0] {
                    verts.push(StormVertex {
                        h,
                        theta,
                        kind: 2.0,
                        uv: [h, w],
                        aux: [seed, w],
                    });
                }
            }
            for i in 0..SEG {
                let v = row + i * 2;
                idx.extend_from_slice(&[v, v + 1, v + 2, v + 2, v + 1, v + 3]);
            }
        }
        streamers_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        first = idx.len() as u32;
    }

    // -- deconstruct pieces (kind 4): the window shatters into a grid ----
    // Unit-uv fragments: each vertex carries its corner uv (texture patch),
    // h = its departure delay (bottom rows leave first), theta = its
    // impact angle on the funnel, aux.x = per-piece seed. The vertex
    // shader flies each piece along a spiral into the funnel.
    {
        const PCOLS: u32 = 14;
        const PROWS: u32 = 10;
        let base = verts.len() as u32;
        let mut rng = Lcg(0x1337_c0de_5702_7001);
        for pj in 0..PROWS {
            for pi in 0..PCOLS {
                let seed = rng.unit();
                let theta_e = rng.unit() * std::f32::consts::TAU;
                // bottom rows (pj high) depart first: delay d near 0
                let d = 1.0 - (pj as f32 + 0.5) / PROWS as f32;
                let corners = [
                    [pi as f32 / PCOLS as f32, pj as f32 / PROWS as f32],
                    [(pi + 1) as f32 / PCOLS as f32, pj as f32 / PROWS as f32],
                    [pi as f32 / PCOLS as f32, (pj + 1) as f32 / PROWS as f32],
                    [(pi + 1) as f32 / PCOLS as f32, (pj + 1) as f32 / PROWS as f32],
                ];
                for uv in corners {
                    verts.push(StormVertex { h: d, theta: theta_e, kind: 4.0, uv, aux: [seed, 0.0] });
                }
            }
        }
        for pj in 0..PROWS {
            for pi in 0..PCOLS {
                let v = base + (pj * PCOLS + pi) * 4;
                idx.extend_from_slice(&[v, v + 1, v + 2, v + 2, v + 1, v + 3]);
            }
        }
        pieces_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        first = idx.len() as u32;
    }

    // -- genie grid (kind 5): the window liquefies into the drain ------
    // Fine grid over unit window uv; the vertex shader bends each row
    // toward the drain with genie row-staggering (bottom rows first),
    // neck narrowing, and ripple waves. No per-vertex data needed.
    {
        const GCOLS: u32 = 36;
        const GROWS: u32 = 20;
        let base = verts.len() as u32;
        for j in 0..=GROWS {
            for i in 0..=GCOLS {
                verts.push(StormVertex {
                    h: 0.0,
                    theta: 0.0,
                    kind: 5.0,
                    uv: [i as f32 / GCOLS as f32, j as f32 / GROWS as f32],
                    aux: [0.0; 2],
                });
            }
        }
        for j in 0..GROWS {
            for i in 0..GCOLS {
                let v = base + j * (GCOLS + 1) + i;
                idx.extend_from_slice(&[v, v + 1, v + GCOLS + 1, v + GCOLS + 1, v + 1, v + GCOLS + 2]);
            }
        }
        genie_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        // Advance `first` — see the note on the flames block. This block
        // was once the last in the file and skipped it; when the lava pool
        // was added after it, the pool's range began at the genie grid.
        first = idx.len() as u32;
    }

    // -- lava pool band (kind 6): grid across the pool rect -------------
    {
        const PCOLS: u32 = 24;
        const PROWS: u32 = 6;
        let base = verts.len() as u32;
        for j in 0..=PROWS {
            for i in 0..=PCOLS {
                verts.push(StormVertex {
                    h: 0.0,
                    theta: 0.0,
                    kind: 0.0, // lava.wgsl: pool
                    uv: [i as f32 / PCOLS as f32, j as f32 / PROWS as f32],
                    aux: [0.0; 2],
                });
            }
        }
        for j in 0..PROWS {
            for i in 0..PCOLS {
                let v = base + j * (PCOLS + 1) + i;
                idx.extend_from_slice(&[v, v + 1, v + PCOLS + 1, v + PCOLS + 1, v + 1, v + PCOLS + 2]);
            }
        }
        pool_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        first = idx.len() as u32;
    }

    // -- lava sheet (kind 7): the window grid, melting into the pool ----
    {
        const LCOLS: u32 = 36;
        const LROWS: u32 = 20;
        let base = verts.len() as u32;
        for j in 0..=LROWS {
            for i in 0..=LCOLS {
                verts.push(StormVertex {
                    h: 0.0,
                    theta: 0.0,
                    kind: 1.0, // lava.wgsl: melting sheet
                    uv: [i as f32 / LCOLS as f32, j as f32 / LROWS as f32],
                    aux: [0.0; 2],
                });
            }
        }
        for j in 0..LROWS {
            for i in 0..LCOLS {
                let v = base + j * (LCOLS + 1) + i;
                idx.extend_from_slice(&[v, v + 1, v + LCOLS + 1, v + LCOLS + 1, v + 1, v + LCOLS + 2]);
            }
        }
        lavasheet_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        first = idx.len() as u32;
    }

    // -- lava flames (kind 8): tongues of fire off the pool -----------
    {
        // FEW, FAT, SPREAD — cigarette-lighter spikes read wrong;
        // lava tongues are squat and well separated.
        const N: u32 = 48;
        let base = verts.len() as u32;
        let mut rng = Lcg(0x1aba_cafe_5001_0001);
        for i in 0..N {
            // evenly staggered slots around the life cycle AND the
            // width of the pool (frac still carries per-flame randoms)
            let phase = ((i as f32 + rng.unit()) / N as f32) * std::f32::consts::TAU;
            let frac = rng.unit();
            for (cx, cy) in [(-1.0f32, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                verts.push(StormVertex {
                    h: 0.0,
                    theta: 0.0,
                    kind: 2.0, // lava.wgsl: flame billboard
                    uv: [cx, cy],
                    aux: [phase, frac],
                });
            }
        }
        for i in 0..N {
            let v = base + i * 4;
            idx.extend_from_slice(&[v, v + 1, v + 2, v + 2, v + 1, v + 3]);
        }
        flames_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        // Every block must advance `first`: the next piece computes its
        // range from it. Three blocks that were last-in-file when they
        // were written skipped this line, and each piece later added
        // after them began where they begin (genie→pool, flames→tidal
        // sheet, tidal spray→lava drips). The visible one: the portal
        // draws the tidal sheet through a vertex stage that ignores
        // `kind`, so it rendered the 48 flame billboards (uv corners ±1)
        // as a sheet covering the screen from the origin to the window's
        // bottom-right corner. storm_mesh_pieces_partition guards all of
        // them now.
        first = idx.len() as u32;
    }

    // -- tidal sheet (tidal kind 0): grid over the window; the water --
    // body + the drowned capture. Fine grid: the crest curl shears rows.
    {
        const TCOLS: u32 = 48;
        const TROWS: u32 = 24;
        let base = verts.len() as u32;
        for j in 0..=TROWS {
            for i in 0..=TCOLS {
                verts.push(StormVertex {
                    h: 0.0,
                    theta: 0.0,
                    kind: 0.0, // tidal.wgsl: wave sheet
                    uv: [i as f32 / TCOLS as f32, j as f32 / TROWS as f32],
                    aux: [0.0; 2],
                });
            }
        }
        for j in 0..TROWS {
            for i in 0..TCOLS {
                let v = base + j * (TCOLS + 1) + i;
                idx.extend_from_slice(&[v, v + 1, v + TCOLS + 1, v + TCOLS + 1, v + 1, v + TCOLS + 2]);
            }
        }
        tidalsheet_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        first = idx.len() as u32;
    }

    // -- tidal spray (tidal kind 1): droplets flung ahead of the crest -
    {
        const N: u32 = 90;
        let base = verts.len() as u32;
        let mut rng = Lcg(0x5ea_1a7e_0001_0001);
        for _i in 0..N {
            let phase = rng.unit() * std::f32::consts::TAU;
            let frac = rng.unit();
            for (cx, cy) in [(-1.0f32, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                verts.push(StormVertex {
                    h: 0.0,
                    theta: 0.0,
                    kind: 1.0, // tidal.wgsl: spray droplet
                    uv: [cx, cy],
                    aux: [phase, frac],
                });
            }
        }
        for i in 0..N {
            let v = base + i * 4;
            idx.extend_from_slice(&[v, v + 1, v + 2, v + 2, v + 1, v + 3]);
        }
        tidalspray_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        // Advance `first` — see the note on the flames block. The lava
        // drips were added after this block and inherited its start.
        first = idx.len() as u32;
    }

    // -- lava drips (lava kind 3): molten droplets falling from the ----
    // melt line into the pool (Doom-style per-column melt leads).
    {
        const N: u32 = 60;
        let base = verts.len() as u32;
        let mut rng = Lcg(0xd315f00d_0001_0001);
        for _i in 0..N {
            let phase = rng.unit() * std::f32::consts::TAU;
            let frac = rng.unit();
            for (cx, cy) in [(-1.0f32, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                verts.push(StormVertex {
                    h: 0.0,
                    theta: 0.0,
                    kind: 3.0, // lava.wgsl: falling drip
                    uv: [cx, cy],
                    aux: [phase, frac],
                });
            }
        }
        for i in 0..N {
            let v = base + i * 4;
            idx.extend_from_slice(&[v, v + 1, v + 2, v + 2, v + 1, v + 3]);
        }
        lavadrips_piece = StormPiece { first_index: first, count: idx.len() as u32 - first };
        // Last in the file today — advance anyway, so the next block
        // added after this one cannot inherit a stale start.
        first = idx.len() as u32;
    }

    (verts, idx, [window_piece, debris_piece, tube_piece, streamers_piece, pieces_piece, genie_piece, pool_piece, lavasheet_piece, flames_piece, tidalsheet_piece, tidalspray_piece, lavadrips_piece])
}

impl Gpu {
    /// Accessor for animations that need a texture handle.
    pub fn dummy_tex(&self) -> &wgpu::Texture {
        &self.dummy_tex
    }

    /// Build (once) the storm mesh + pipelines.
    fn tornado_assets(&mut self) -> &TornadoAssets {
        if self.tornado.is_none() {
            let (verts, idx, pieces) = build_storm_mesh();
            let vertex = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hypreffectsd-tornado-verts"),
                size: (verts.len() as u64) * std::mem::size_of::<StormVertex>() as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(
                &vertex,
                0,
                bytemuck::cast_slice(&verts),
            );
            let index = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("hypreffectsd-tornado-idx"),
                size: (idx.len() as u64) * 4,
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&index, 0, bytemuck::cast_slice(&idx));

            let shader = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("hypreffectsd-tornado-shader"),
                source: wgpu::ShaderSource::Wgsl(TORNADO_SHADER.into()),
            });
            let layout =
                self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("hypreffectsd-tornado-layout"),
                    bind_group_layouts: &[Some(&self.tornado_layout)],
                    immediate_size: 0,
                });
            let make_with = |module: &wgpu::ShaderModule,
                             label: &'static str,
                             cull_mode: Option<wgpu::Face>|
             -> wgpu::RenderPipeline {
                self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(label),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module,
                        entry_point: Some("vs"),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        buffers: &[Some(STORM_VBL)],
                    },
                    fragment: Some(wgpu::FragmentState {
                        module,
                        entry_point: Some("fs"),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: self.format,
                            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                    }),
                    primitive: wgpu::PrimitiveState {
                        cull_mode,
                        ..Default::default()
                    },
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    multiview_mask: None,
                    cache: None,
                })
            };
            let pipe_none = make_with(&shader, "hypreffectsd-tornado-pipe", None);
            let pipe_back = make_with(&shader, "hypreffectsd-tornado-pipe-back", Some(wgpu::Face::Front));
            let pipe_front = make_with(&shader, "hypreffectsd-tornado-pipe-front", Some(wgpu::Face::Back));
            let lava_shader = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("hypreffectsd-lava-shader"),
                source: wgpu::ShaderSource::Wgsl(LAVA_SHADER.into()),
            });
            let lava_pipe = make_with(&lava_shader, "hypreffectsd-lava-pipe", None);
            let tidal_shader = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("hypreffectsd-tidal-shader"),
                source: wgpu::ShaderSource::Wgsl(TIDAL_SHADER.into()),
            });
            let tidal_pipe = make_with(&tidal_shader, "hypreffectsd-tidal-pipe", None);
            let morph_shader = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("hypreffectsd-morph-shader"),
                source: wgpu::ShaderSource::Wgsl(MORPH_SHADER.into()),
            });
            let morph_pipe = make_with(&morph_shader, "hypreffectsd-morph-pipe", None);
            let [window, debris, tube, streamers, pieces, genie, pool, lavasheet, flames, tidalsheet, tidalspray, lavadrips] = pieces;
            log::info!(
                "storm mesh: verts={} idx={} window={:?} debris={:?} tube={:?} streamers={:?}",
                verts.len(),
                idx.len(),
                (window.first_index, window.count),
                (debris.first_index, debris.count),
                (tube.first_index, tube.count),
                (streamers.first_index, streamers.count),
            );
            self.tornado = Some(TornadoAssets {
                vertex,
                index,
                window,
                debris,
                tube,
                streamers,
                pieces,
                genie,
                pool,
                lavasheet,
                flames,
                tidalsheet,
                tidalspray,
                lavadrips,
                lava_pipe,
                tidal_pipe,
                morph_pipe,
                pipe_none,
                pipe_back,
                pipe_front,
                pipe_layout: layout,
            });
        }
        self.tornado.as_ref().expect("tornado assets built")
    }

    /// The pipeline for a library effect, built on first use. Same
    /// bind group and vertex layout as the storm; the module carries
    /// `vs` (the host's grid mapping) and `fs` (the ported shader).
    fn effect_pipeline(&mut self, effect: EffectId) -> wgpu::RenderPipeline {
        if let Some(p) = self.effect_pipes.get(&effect) {
            return p.clone();
        }
        self.tornado_assets();
        let layout = self.tornado.as_ref().expect("tornado assets built").pipe_layout.clone();
        let (name, source, size, image) = crate::bmw::effect(effect)
            .unwrap_or_else(|| panic!("unknown library effect {:?}", effect.0));
        log::info!("library effect {name}: pipeline on the storm layout, {size} B uniform block");
        if image.is_some() && !self.effect_images.contains_key(&effect) {
            match crate::anim::bmw_textures::decode(name) {
                Some(Ok((rgba, [w, h]))) => {
                    let tex = self.device.create_texture_with_data(
                        &self.queue,
                        &wgpu::TextureDescriptor {
                            label: Some(std::format!("hypreffectsd-bmw-{name}-image").leak()),
                            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba8Unorm,
                            usage: wgpu::TextureUsages::TEXTURE_BINDING,
                            view_formats: &[],
                            texture_binding_view_dimension: None,
                        },
                        wgpu::util::TextureDataOrder::LayerMajor,
                        &rgba,
                    );
                    log::info!("library effect {name}: image {w}x{h}");
                    self.effect_images.insert(effect, tex);
                }
                Some(Err(e)) => log::error!("{e}"),
                None => {}
            }
        }
        let shader = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(std::format!("hypreffectsd-bmw-{name}-shader").leak()),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipe = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(std::format!("hypreffectsd-bmw-{name}-pipe").leak()),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(STORM_VBL)],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: self.format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        self.effect_pipes.insert(effect, pipe.clone());
        pipe
    }
}

impl Gpu {
    /// (Re)configure the swapchain for a buffer size in *buffer* pixels.
    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if self.configured && width == self.width && height == self.height {
            return;
        }
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: self.format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width,
            height,
            present_mode: self.present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode: self.alpha_mode,
            view_formats: vec![self.format],
        };
        self.surface.configure(&self.device, &config);
        self.width = width;
        self.height = height;
        self.configured = true;
    }

    /// Present one frame built from `ops`.
    ///
    /// The Vulkan/GL WSI attaches + commits the wl_surface itself on
    /// `present()` and damages the full buffer, so a commit here only
    /// ever happens for a dirty frame — idle costs nothing.
    pub fn render(&mut self, ops: &[DrawOp<'_>]) -> Result<(), RenderError> {
        assert!(self.configured, "render before resize/configure");

        let texture = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => t,
            // Usable, but the surface changed under us — the next resize()
            // call will reconfigure.
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                return Err(RenderError::Reconfigure);
            }
            other => return Err(RenderError::Failed(format!("{other:?}"))),
        };
        let view = texture.texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.render_into(view, ops)?;
        self.queue.present(texture);
        Ok(())
    }

    /// Render `ops` into a texture instead of the surface: a cube face,
    /// while a close plays on it (`wayland::FaceClose`). The texture
    /// must be in the captures' format, which is the surface's here —
    /// every pipeline is built for that one, and the cube's binding
    /// array already holds textures of it.
    pub fn render_to_texture(
        &mut self,
        target: &wgpu::Texture,
        ops: &[DrawOp<'_>],
    ) -> Result<(), RenderError> {
        if self.format != wgpu::TextureFormat::Bgra8Unorm {
            return Err(RenderError::Failed("an offscreen face needs the captures' format".into()));
        }
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        self.render_into(view, ops)
    }

    /// A texture to render into and then sample — the captures' format,
    /// the size given. It can be copied from too, so it can stand as a
    /// face's scene for the next close on that face.
    pub fn new_target(&mut self, width: u32, height: u32) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hypreffectsd-face"),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2),
        })
    }

    /// The region `rect` = [x, y, w, h] of `src`, buffer px, as a
    /// texture of its own — a window's pixels out of a face's scene.
    /// A copy, not a draw: the texture pipeline maps a whole texture to
    /// a rect by the overlay's size, and would fit it to any smaller
    /// target instead of clipping it.
    pub fn crop(&mut self, src: &wgpu::Texture, rect: [u32; 4]) -> Option<wgpu::Texture> {
        let [x, y, w, h] = rect;
        if w == 0 || h == 0 {
            return None;
        }
        let part = self.new_target(w, h);
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hypreffectsd-crop"),
        });
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: src,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &part,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: 0, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit(Some(encoder.finish()));
        Some(part)
    }

    /// The body of a frame: everything but acquiring the surface's
    /// texture and presenting it.
    fn render_into(&mut self, view: wgpu::TextureView, ops: &[DrawOp<'_>]) -> Result<(), RenderError> {
        // Clear color: the first Clear op wins, else transparent.
        // Premultiplied for the PreMultiplied composite mode.
        let clear = ops
            .iter()
            .find_map(|op| match op {
                DrawOp::Clear(c) => Some(premultiply(*c)),
                DrawOp::Texture { .. }
                | DrawOp::Tornado { .. }
                | DrawOp::Effect { .. }
                | DrawOp::Cloth { .. }
                | DrawOp::Smoke { .. }
                | DrawOp::Rotation { .. }
                | DrawOp::Cube(_) => None,
            })            .map(|c| wgpu::Color {
                r: c[0] as f64,
                g: c[1] as f64,
                b: c[2] as f64,
                a: c[3] as f64,
            })
            .unwrap_or(wgpu::Color::TRANSPARENT);

        // The smoke's solver runs before the overlay's pass: its passes
        // render into their own textures.
        let smoke_frame: Option<smoke::Frame<'_>> = ops.iter().find_map(|op| match op {
            DrawOp::Smoke { texture, uniforms, frame } => Some(smoke::Frame {
                texture,
                uniforms: uniforms.as_ref(),
                width: frame.width,
                height: frame.height,
                step: frame.step,
            }),
            _ => None,
        });
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hypreffectsd-frame"),
        });
        if let Some(frame) = &smoke_frame {
            self.smoke_step(&mut encoder, frame);
        }

        let mut slot = 0usize;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("hypreffectsd-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });

            for op in ops {
                match op {
                    DrawOp::Clear(_) => {
                        // Already applied as the pass load color.
                    }
                    DrawOp::Texture { texture, rect, alpha } => {
                        if slot >= MAX_DRAWS {
                            log::warn!("more than {MAX_DRAWS} texture draws in a frame; dropping");
                            continue;
                        }
                        let uniforms = GhostUniforms {
                            rect: *rect,
                            overlay: [self.width as f32, self.height as f32, *alpha, 0.0],
                        };
                        self.queue.write_buffer(
                            &self.uniforms,
                            (slot * UNIFORM_SLOT) as u64,
                            bytemuck::bytes_of(&uniforms),
                        );
                        let bind_group = self.device.create_bind_group(
                            &wgpu::BindGroupDescriptor {
                                label: Some("hypreffectsd-ghost-bind"),
                                layout: &self.ghost_layout,
                                entries: &[
                                    wgpu::BindGroupEntry {
                                        binding: 0,
                                        resource: wgpu::BindingResource::Buffer(
                                            wgpu::BufferBinding {
                                                buffer: &self.uniforms,
                                                offset: 0,
                                                size: wgpu::BufferSize::new(
                                                    UNIFORM_SLOT as u64,
                                                ), // the whole slot; the dynamic offset positions it
                                            },
                                        ),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 1,
                                        resource: wgpu::BindingResource::TextureView(
                                            &texture.create_view(
                                                &wgpu::TextureViewDescriptor::default(),
                                            ),
                                        ),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 2,
                                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                                    },
                                ],
                            },
                        );
                        pass.set_pipeline(&self.ghost_pipeline);
                        pass.set_bind_group(0, &bind_group, &[(slot * UNIFORM_SLOT) as u32]);
                        pass.draw(0..3, 0..1);
                        slot += 1;
                    }
                    DrawOp::Cloth { texture, uniforms, vertices, indices } => {
                        if slot >= MAX_DRAWS {
                            log::warn!("more than {MAX_DRAWS} draws in a frame; dropping the cloth");
                            continue;
                        }
                        if vertices.len() != DRAGCLOTH_VERTICES * DRAGCLOTH_VERTEX_FLOATS {
                            log::warn!(
                                "cloth vertex buffer has {} floats, expected {}",
                                vertices.len(),
                                DRAGCLOTH_VERTICES * DRAGCLOTH_VERTEX_FLOATS
                            );
                            continue;
                        }
                        let (pipe, vertex, index) = {
                            let assets = self.cloth_assets();
                            (assets.pipe.clone(), assets.vertex.clone(), assets.index.clone())
                        };
                        self.queue.write_buffer(
                            &self.uniforms,
                            (slot * UNIFORM_SLOT) as u64,
                            bytemuck::bytes_of(uniforms),
                        );
                        self.queue.write_buffer(&vertex, 0, bytemuck::cast_slice(vertices));
                        self.queue.write_buffer(&index, 0, bytemuck::cast_slice(indices));
                        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some("hypreffectsd-cloth-bind"),
                            layout: &self.ghost_layout,
                            entries: &[
                                wgpu::BindGroupEntry {
                                    binding: 0,
                                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                        buffer: &self.uniforms,
                                        offset: 0,
                                        size: wgpu::BufferSize::new(UNIFORM_SLOT as u64),
                                    }),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 1,
                                    resource: wgpu::BindingResource::TextureView(
                                        &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                                    ),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 2,
                                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                                },
                            ],
                        });
                        pass.set_pipeline(&pipe);
                        pass.set_bind_group(0, &bind_group, &[(slot * UNIFORM_SLOT) as u32]);
                        pass.set_vertex_buffer(0, vertex.slice(..));
                        pass.set_index_buffer(index.slice(..), wgpu::IndexFormat::Uint16);
                        pass.draw_indexed(0..(indices.len() as u32), 0, 0..1);
                        slot += 1;
                    }
                    DrawOp::Rotation { source, destination, wall, uniforms, band } => {
                        let (pipe, layout) = self.rotation_assets();
                        let view = |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor::default());
                        let (source_view, destination_view, wall_view) = (view(source), view(destination), view(wall));
                        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some("hypreffectsd-rotation-bind"),
                            layout: &layout,
                            entries: &[
                                wgpu::BindGroupEntry {
                                    binding: 0,
                                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                        buffer: &self.uniforms,
                                        offset: 0,
                                        size: wgpu::BufferSize::new(48),
                                    }),
                                },
                                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&source_view) },
                                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&destination_view) },
                                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&wall_view) },
                                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&wall_view) },
                                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                            ],
                        });
                        self.queue
                            .write_buffer(&self.uniforms, (slot * UNIFORM_SLOT) as u64, bytemuck::bytes_of(uniforms));
                        pass.set_pipeline(&pipe);
                        pass.set_bind_group(0, &bind_group, &[(slot * UNIFORM_SLOT) as u32]);
                        // hyprimate's `keep_overlays_static`: the bars
                        // are the compositor's own, live, underneath.
                        if let Some((y0, y1)) = *band {
                            pass.set_scissor_rect(0, y0, self.width, y1.saturating_sub(y0));
                        }
                        pass.draw(0..3, 0..1);
                        if band.is_some() {
                            pass.set_scissor_rect(0, 0, self.width, self.height);
                        }
                        slot += 1;
                    }
                    DrawOp::Cube(cube) => {
                        let CubeAssets { pipe, view, faces_layout } = self.cube_assets();
                        let blank = self.blank_view();
                        let views: Vec<wgpu::TextureView> = (0..CUBE_MAX_WORKSPACES)
                            .map(|i| {
                                cube.faces
                                    .get(i)
                                    .and_then(|t| *t)
                                    .map_or_else(|| blank.clone(), |t| t.create_view(&wgpu::TextureViewDescriptor::default()))
                            })
                            .collect();
                        let views: Vec<&wgpu::TextureView> = views.iter().collect();
                        let faces = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some("hypreffectsd-cube-faces"),
                            layout: &faces_layout,
                            entries: &[wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureViewArray(&views),
                            }],
                        });
                        self.queue.write_buffer(&self.cube_uniforms(), 0, bytemuck::bytes_of(cube.uniforms.as_ref()));
                        pass.set_pipeline(&pipe);
                        pass.set_bind_group(0, &view, &[]);
                        pass.set_bind_group(1, &faces, &[]);
                        // The bars stay the compositor's own, live, underneath.
                        if let Some((y0, y1)) = cube.band {
                            pass.set_scissor_rect(0, y0, self.width, y1.saturating_sub(y0));
                        }
                        // The shader counts instances from the block's
                        // `count` — the die's faces — not from the
                        // textures: the two disagreed once, and the
                        // background instances (opaque, full-screen) drew
                        // over every face.
                        let n = (cube.uniforms.count[0] as u32).max(1);
                        // The background is the instance after the faces,
                        // so it goes down first; then a face a draw, far
                        // to near — the order the core worked out, so a
                        // landing face relaxing into the screen (which
                        // makes the solid non-convex) goes down last.
                        let fan = 0..CUBE_FAN_VERTICES;
                        pass.draw(fan.clone(), n..n + 1);
                        if cube.order.is_empty() {
                            pass.draw(fan.clone(), 0..n);
                        } else {
                            for &face in &cube.order {
                                pass.draw(fan.clone(), face..face + 1);
                            }
                        }
                        if cube.band.is_some() {
                            pass.set_scissor_rect(0, 0, self.width, self.height);
                        }
                    }
                    DrawOp::Smoke { .. } => {
                        // The composite; the solver ran before this pass.
                        if let Some(frame) = &smoke_frame {
                            self.smoke_composite(&mut pass, frame);
                        }
                    }
                    DrawOp::Tornado { texture, uniforms, style, cloth } => {
                        // Ensure built (short mutable borrow), then shared.
                        self.tornado_assets();
                        let assets = self.tornado.as_ref().expect("tornado assets built");
                        log::debug!(
                            "storm uniforms: rect={:?} out_time={:?} geom={:?} params={:?} params2={:?}",
                            uniforms.rect, uniforms.out_time, uniforms.geom, uniforms.params,
                            uniforms.params2
                        );
                        // Storm uniforms use one ring slot (128B < 256B stride).
                        let storm_slot = slot.max(0) % MAX_DRAWS;
                        self.queue.write_buffer(
                            &self.uniforms,
                            (storm_slot * UNIFORM_SLOT) as u64,
                            bytemuck::bytes_of(&**uniforms),
                        );
                        // Cloth sheet positions for the vertex stage.
                        self.queue.write_buffer(&self.cloth_buf, 0, bytemuck::cast_slice(cloth));
                        let bind_group = self.device.create_bind_group(
                            &wgpu::BindGroupDescriptor {
                                label: Some("hypreffectsd-tornado-bind"),
                                layout: &self.tornado_layout,
                                entries: &[
                                    wgpu::BindGroupEntry {
                                        binding: 0,
                                        resource: wgpu::BindingResource::Buffer(
                                            wgpu::BufferBinding {
                                                buffer: &self.uniforms,
                                                offset: 0,
                                                size: wgpu::BufferSize::new(
                                                    UNIFORM_SLOT as u64,
                                                ),
                                            },
                                        ),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 1,
                                        resource: wgpu::BindingResource::TextureView(
                                            &texture.create_view(
                                                &wgpu::TextureViewDescriptor::default(),
                                            ),
                                        ),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 2,
                                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 3,
                                        resource: wgpu::BindingResource::Buffer(
                                            wgpu::BufferBinding {
                                                buffer: &self.cloth_buf,
                                                offset: 0,
                                                size: None,
                                            },
                                        ),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 4,
                                        resource: wgpu::BindingResource::TextureView(
                                            &self.dummy_tex.create_view(&wgpu::TextureViewDescriptor::default()),
                                        ),
                                    },
                                ],
                            },
                        );
                        let dyn_off = [(storm_slot * UNIFORM_SLOT) as u32];
                        pass.set_vertex_buffer(0, assets.vertex.slice(..));
                        pass.set_index_buffer(assets.index.slice(..), wgpu::IndexFormat::Uint32);
                        pass.set_bind_group(0, &bind_group, &dyn_off);
                        // Painter's order: window raster → drain debris →
                        // tube far side → tube near side → streamers.
                        pass.set_pipeline(&assets.pipe_none);
                        match style {
                            StormStyle::Flat => {
                                pass.draw_indexed(
                                    assets.window.first_index
                                        ..assets.window.first_index + assets.window.count,
                                    0, 0..1,
                                );
                            }
                            StormStyle::Pieces => {
                                pass.draw_indexed(
                                    assets.pieces.first_index
                                        ..assets.pieces.first_index + assets.pieces.count,
                                    0, 0..1,
                                );
                            }
                            StormStyle::Genie | StormStyle::Cloth => {
                                // Both render the genie grid topology;
                                // Cloth's positions come from the
                                // storage buffer.
                                pass.draw_indexed(
                                    assets.genie.first_index
                                        ..assets.genie.first_index + assets.genie.count,
                                    0, 0..1,
                                );
                            }
                            StormStyle::Lava => {
                                // The melt effect has its own shader
                                // module (lava.wgsl). Pool beneath,
                                // melting sheet above, flames over
                                // everything — painter's order does
                                // the layering.
                                pass.set_pipeline(&assets.lava_pipe);
                                pass.draw_indexed(
                                    assets.lavasheet.first_index
                                        ..assets.lavasheet.first_index + assets.lavasheet.count,
                                    0, 0..1,
                                );
                                pass.draw_indexed(
                                    assets.pool.first_index
                                        ..assets.pool.first_index + assets.pool.count,
                                    0, 0..1,
                                );
                                pass.draw_indexed(
                                    assets.flames.first_index
                                        ..assets.flames.first_index + assets.flames.count,
                                    0, 0..1,
                                );
                                pass.draw_indexed(
                                    assets.lavadrips.first_index
                                        ..assets.lavadrips.first_index + assets.lavadrips.count,
                                    0, 0..1,
                                );
                            }
                            StormStyle::MorphCloth => {
                                // The cloth morph (morph.wgsl): the
                                // tidal sheet's grid, warped in the vertex
                                // stage from rect A to rect B.
                                pass.set_pipeline(&assets.morph_pipe);
                                pass.draw_indexed(
                                    assets.tidalsheet.first_index
                                        ..assets.tidalsheet.first_index + assets.tidalsheet.count,
                                    0, 0..1,
                                );
                            }
                            StormStyle::Tidal => {
                                // The wave (tidal.wgsl): sheet with the
                                // drowned capture, then spray droplets
                                // over it — painter's order again.
                                pass.set_pipeline(&assets.tidal_pipe);
                                pass.draw_indexed(
                                    assets.tidalsheet.first_index
                                        ..assets.tidalsheet.first_index + assets.tidalsheet.count,
                                    0, 0..1,
                                );
                                pass.draw_indexed(
                                    assets.tidalspray.first_index
                                        ..assets.tidalspray.first_index + assets.tidalspray.count,
                                    0, 0..1,
                                );
                            }
                        }
                        // Lava draws only its own pieces (pool, sheet,
                        // flames) — the funnel machinery stays home.
                        if !matches!(*style, StormStyle::Lava | StormStyle::Tidal | StormStyle::MorphCloth) {
                            pass.draw_indexed(
                                assets.debris.first_index..assets.debris.first_index + assets.debris.count,
                                0, 0..1,
                            );
                            // Pieces arrive behind the near-side tube.
                            if *style == StormStyle::Pieces {
                                pass.set_pipeline(&assets.pipe_none);
                                pass.draw_indexed(
                                    assets.pieces.first_index
                                        ..assets.pieces.first_index + assets.pieces.count,
                                    0, 0..1,
                                );
                            }
                            pass.set_pipeline(&assets.pipe_back);
                            pass.draw_indexed(
                                assets.tube.first_index..assets.tube.first_index + assets.tube.count,
                                0, 0..1,
                            );
                            pass.set_pipeline(&assets.pipe_front);
                            pass.draw_indexed(
                                assets.tube.first_index..assets.tube.first_index + assets.tube.count,
                                0, 0..1,
                            );
                        }
                        // Lava and Tidal draw only their own pieces —
                        // the funnel machinery stays home (the
                        // streamers read as giant rings around the
                        // pool mouth).
                        if !matches!(*style, StormStyle::Lava | StormStyle::Tidal | StormStyle::MorphCloth) {
                            pass.set_pipeline(&assets.pipe_none);
                            pass.draw_indexed(
                                assets.streamers.first_index
                                    ..assets.streamers.first_index + assets.streamers.count,
                                0, 0..1,
                            );
                        }
                        slot += 1;
                    }
                    DrawOp::Effect { texture, uniforms, effect } => {
                        let pipe = self.effect_pipeline(*effect);
                        self.tornado_assets();
                        let assets = self.tornado.as_ref().expect("tornado assets built");
                        // The effect's own image, if it samples one; the
                        // dummy otherwise, so binding 4 is never empty.
                        let image_view = match self.effect_images.get(effect) {
                            Some(t) => t.create_view(&wgpu::TextureViewDescriptor::default()),
                            None => self.dummy_tex.create_view(&wgpu::TextureViewDescriptor::default()),
                        };
                        let effect_slot = slot % MAX_DRAWS;
                        self.queue.write_buffer(
                            &self.uniforms,
                            (effect_slot * UNIFORM_SLOT) as u64,
                            bytemuck::bytes_of(*uniforms),
                        );
                        let bind_group = self.device.create_bind_group(
                            &wgpu::BindGroupDescriptor {
                                label: Some("hypreffectsd-effect-bind"),
                                layout: &self.tornado_layout,
                                entries: &[
                                    wgpu::BindGroupEntry {
                                        binding: 0,
                                        resource: wgpu::BindingResource::Buffer(
                                            wgpu::BufferBinding {
                                                buffer: &self.uniforms,
                                                offset: 0,
                                                size: wgpu::BufferSize::new(UNIFORM_SLOT as u64),
                                            },
                                        ),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 1,
                                        resource: wgpu::BindingResource::TextureView(
                                            &texture.create_view(
                                                &wgpu::TextureViewDescriptor::default(),
                                            ),
                                        ),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 2,
                                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 3,
                                        resource: wgpu::BindingResource::Buffer(
                                            wgpu::BufferBinding {
                                                buffer: &self.cloth_buf,
                                                offset: 0,
                                                size: None,
                                            },
                                        ),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 4,
                                        resource: wgpu::BindingResource::TextureView(&image_view),
                                    },
                                ],
                            },
                        );
                        let dyn_off = [(effect_slot * UNIFORM_SLOT) as u32];
                        pass.set_vertex_buffer(0, assets.vertex.slice(..));
                        pass.set_index_buffer(assets.index.slice(..), wgpu::IndexFormat::Uint32);
                        pass.set_bind_group(0, &bind_group, &dyn_off);
                        pass.set_pipeline(&pipe);
                        // The window grid — the tidal sheet's 48×24 grid,
                        // which carries plain 0..1 uv and nothing else.
                        pass.draw_indexed(
                            assets.tidalsheet.first_index
                                ..assets.tidalsheet.first_index + assets.tidalsheet.count,
                            0, 0..1,
                        );
                        slot += 1;
                    }
                }
            }
        }

        self.queue.submit(Some(encoder.finish()));
        Ok(())
    }

    /// A 1×1 texture of one colour (BGRA): a background with nothing
    /// in it.
    pub fn solid_texture(&mut self, bgra: [u8; 4]) -> wgpu::Texture {
        self.upload_texture(1, 1, &bgra)
    }

    /// Upload tightly-packed BGRA8 `pixels` (w*h*4) as a sampled texture.
    /// Handles wgpu's 256-byte row alignment via a staging buffer.
    pub fn upload_texture(&mut self, width: u32, height: u32, pixels: &[u8]) -> wgpu::Texture {
        assert_eq!(pixels.len(), (width * height * 4) as usize, "pixel buffer size mismatch");
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hypreffectsd-capture"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            // COPY_SRC: a face's scene is cropped into windows when a
            // close plays on it in cube space (`Gpu::crop`).
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2),
        });

        let bytes_per_row = padded_bytes_per_row(width);
        let padded_len = (bytes_per_row * (height.max(1) - 1) + width * 4) as usize;
        let mut staging_data = vec![0u8; padded_len];
        for row in 0..height as usize {
            let src = row * width as usize * 4;
            let dst = row * bytes_per_row as usize;
            staging_data[dst..dst + width as usize * 4]
                .copy_from_slice(&pixels[src..src + width as usize * 4]);
        }

        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hypreffectsd-capture-staging"),
            size: padded_len as u64,
            usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&staging, 0, &staging_data);

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hypreffectsd-upload"),
        });
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            texture.as_image_copy(),
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.queue.submit(Some(encoder.finish()));
        texture
    }
}

/// Outcome of an acquire+present attempt.
#[derive(Debug)]
pub enum RenderError {
    /// Swapchain no longer matches the surface — reconfigure and retry once.
    Reconfigure,
    /// Hard failure (timeout, validation, OOM…) — log and report.
    Failed(#[allow(dead_code)] String),
}

/// wgpu requires COPY_BYTES_PER_ROW_ALIGNMENT (256)-aligned row strides.
fn padded_bytes_per_row(width: u32) -> u32 {
    let raw = width * 4;
    raw.div_ceil(256) * 256
}

/// Straight-alpha sRGB color → premultiplied (what Wayland compositors
/// expect and what `CompositeAlphaMode::PreMultiplied` demands).
pub fn premultiply(color: [f32; 4]) -> [f32; 4] {
    [color[0] * color[3], color[1] * color[3], color[2] * color[3], color[3]]
}

fn pick_alpha_mode(modes: &[wgpu::CompositeAlphaMode]) -> wgpu::CompositeAlphaMode {
    let want = [
        wgpu::CompositeAlphaMode::PreMultiplied,
        wgpu::CompositeAlphaMode::PostMultiplied,
        wgpu::CompositeAlphaMode::Inherit,
    ];
    for m in want {
        if modes.contains(&m) {
            return m;
        }
    }
    log::warn!("no transparent alpha mode supported; overlay will be opaque");
    modes.first().copied().unwrap_or(wgpu::CompositeAlphaMode::Auto)
}

/// `WGPU_BACKEND=vulkan|gl` override, default Vulkan, GL fallback.
fn backends_from_env() -> wgpu::Backends {
    match env::var("WGPU_BACKEND").as_deref() {
        Ok("vulkan") => wgpu::Backends::VULKAN,
        Ok("gl") | Ok("gles") => wgpu::Backends::GL,
        _ => wgpu::Backends::VULKAN | wgpu::Backends::GL,
    }
}

/// Bridge for `InstanceDescriptor::display` (wgpu wants a boxed
/// `HasDisplayHandle`; we hold the raw wayland display handle).
struct DisplayHolder(RawDisplayHandle);

impl std::fmt::Debug for DisplayHolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("DisplayHolder").field(&"wayland").finish()
    }
}

// SAFETY: the handle is an opaque address of a live wl_display that
// outlives the wgpu instance (the wayland session owns it and tears the
// instance down first). All hypreffectsd GPU work is single-threaded.
unsafe impl Send for DisplayHolder {}
unsafe impl Sync for DisplayHolder {}

impl HasDisplayHandle for DisplayHolder {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, raw_window_handle::HandleError> {
        // SAFETY: borrow_raw is sound here because the returned
        // DisplayHandle borrows `self`, which keeps the raw handle alive.
        Ok(unsafe { DisplayHandle::borrow_raw(self.0) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn storm_mesh_shape() {
        let (verts, idx, [w, d, t, s, pc, g, _pool, _lsh, _fl, _ts, _tsp, _ldr]) = build_storm_mesh();
        println!("verts={} idx={} w={:?} d={:?} t={:?} s={:?} pc={:?} g={:?}", verts.len(), idx.len(),
            (w.first_index, w.count), (d.first_index, d.count), (t.first_index, t.count), (s.first_index, s.count), (pc.first_index, pc.count), (g.first_index, g.count));
        let max_i = idx.iter().copied().max().unwrap();
        println!("max index={} (verts={})", max_i, verts.len());
        assert!((max_i as usize) < verts.len(), "index out of vertex range!");
    }
    #[test]
    fn storm_mesh_pieces_partition() {
        // Every piece must own a disjoint, contiguous slice of the index
        // buffer, and together they must cover all of it. A piece that
        // starts where another begins gets drawn by every pipeline that
        // draws the other — see the note on the flames block.
        let (_, idx, pieces) = build_storm_mesh();
        let names = [
            "window", "debris", "tube", "streamers", "pieces", "genie", "pool", "lavasheet",
            "flames", "tidalsheet", "tidalspray", "lavadrips",
        ];
        let mut ranges: Vec<(u32, u32, &str)> = pieces
            .iter()
            .zip(names)
            .map(|(p, n)| (p.first_index, p.count, n))
            .collect();
        ranges.sort_by_key(|r| r.0);
        println!("idx={} pieces(first,count,name): {:?}", idx.len(), ranges);
        let mut cursor = 0u32;
        for (first, count, name) in ranges {
            assert!(count > 0, "{name}: empty piece");
            assert_eq!(first, cursor, "{name}: overlaps the piece before it or leaves a gap");
            cursor = first + count;
        }
        assert_eq!(cursor as usize, idx.len(), "pieces do not cover the index buffer");
    }
}

#[cfg(test)]
mod shader_tests {
    #[test]
    fn tornado_shader_parses() {
        let source = include_str!("../shaders/tornado.wgsl");
        let module = naga::front::wgsl::parse_str(source).expect("tornado.wgsl parse error");
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        );
        validator.validate(&module).expect("tornado.wgsl validation error");
        println!("tornado.wgsl OK");
    }

    #[test]
    fn cube_shader_parses() {
        let source = include_str!("../shaders/cube.wgsl");
        let module = naga::front::wgsl::parse_str(source).expect("cube.wgsl parse error");
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::TEXTURE_AND_SAMPLER_BINDING_ARRAY
                | naga::valid::Capabilities::TEXTURE_AND_SAMPLER_BINDING_ARRAY_NON_UNIFORM_INDEXING,
        );
        validator.validate(&module).expect("cube.wgsl validation error");
    }

    #[test]
    fn ghost_shader_parses() {
        let source = include_str!("../shaders/ghost.wgsl");
        let module = naga::front::wgsl::parse_str(source).expect("ghost.wgsl parse error");
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        );
        validator.validate(&module).expect("ghost.wgsl validation error");
    }

    #[test]
    fn morph_shader_parses() {
        let source = include_str!("../shaders/morph.wgsl");
        let module = naga::front::wgsl::parse_str(source).expect("morph.wgsl parse error");
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        );
        validator.validate(&module).expect("morph.wgsl validation error");
    }

    #[test]
    fn lava_shader_parses() {
        let source = include_str!("../shaders/lava.wgsl");
        let module = naga::front::wgsl::parse_str(source).expect("lava.wgsl parse error");
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        );
        validator.validate(&module).expect("lava.wgsl validation error");
        println!("lava.wgsl OK");
    }

    #[test]
    fn tidal_shader_parses() {
        let source = include_str!("../shaders/tidal.wgsl");
        let module = naga::front::wgsl::parse_str(source).expect("tidal.wgsl parse error");
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        );
        validator.validate(&module).expect("tidal.wgsl validation error");
        println!("tidal.wgsl OK");
    }

}

#[cfg(test)]
mod cube_block {
    use super::{CUBE_MAX_FACES, CUBE_MAX_WORKSPACES, CUBE_MAX_VERTICES};

    /// The shader's block is written in literals; the Rust block's is
    /// written in constants. They are one block: a slot added to one
    /// and not the other is a pipeline that will not validate — on a
    /// screen, "RenderPipeline … is invalid" every frame. (The headless
    /// GPU test catches it too, in a paragraph; this says it in a line.)
    /// The count in the shader after `after`: the size of an array.
    fn slots(shader: &str, after: &str) -> u32 {
        let at = shader.find(after).unwrap_or_else(|| panic!("the shader has no {after}"));
        let digits: String = shader[at + after.len()..].chars().take_while(char::is_ascii_digit).collect();
        digits.parse().unwrap_or_else(|_| panic!("no count after {after}"))
    }

    #[test]
    fn the_shaders_block_is_the_rust_blocks_size() {
        let shader = include_str!("../shaders/cube.wgsl");
        for (what, after, want) in [
            ("a face's outline slots", "outline: array<vec4<f32>, ", CUBE_MAX_VERTICES as u32),
            ("the faces", "faces: array<Face, ", CUBE_MAX_FACES as u32),
            ("the texture array", "binding_array<texture_2d<f32>, ", CUBE_MAX_WORKSPACES as u32),
        ] {
            assert_eq!(slots(shader, after), want, "{what}: the shader says something other than {want}");
        }
        // And the block's own vectors, before the faces: view, frame,
        // seat, band, count.
        assert_eq!(super::CUBE_UNIFORM_SIZE, 16 * (5 + CUBE_MAX_FACES * (4 + CUBE_MAX_VERTICES)) as u64);
    }
}

#[cfg(test)]
mod cube_fan {
    use super::{CUBE_FAN_VERTICES, CUBE_MAX_VERTICES};

    /// `shaders/cube.wgsl`'s mapping from a vertex of an instance to a
    /// vertex of the face's outline, mirrored: the outer `None` is a
    /// vertex gone (its triangle past the outline's last), the inner
    /// `None` the image's centre.
    fn outline_vertex(vi: u32, count: u32) -> Option<Option<usize>> {
        let (t, c) = (vi / 3, vi % 3);
        if t >= count {
            return None;
        }
        Some((c > 0).then(|| ((t + c + count - 1) % count) as usize))
    }

    #[test]
    fn every_outline_is_fanned_exactly_once() {
        for count in 3..=CUBE_MAX_VERTICES {
            let drawn: Vec<Vec<Option<usize>>> = (0..count as u32)
                .map(|t| (0..3).map(|c| outline_vertex(t * 3 + c, count as u32)).collect::<Option<_>>().expect("a triangle of the outline"))
                .collect();
            // Past the outline's last, every triangle is gone.
            assert!((count as u32..CUBE_FAN_VERTICES / 3).all(|t| (0..3).all(|c| outline_vertex(t * 3 + c, count as u32).is_none())), "an outline of {count} vertices");
            let expected: Vec<Vec<Option<usize>>> =
                (0..count).map(|t| vec![None, Some(t), Some((t + 1) % count)]).collect();
            assert_eq!(drawn, expected, "an outline of {count} vertices");
        }
    }

    #[test]
    fn a_triangle_that_runs_past_the_outline_is_wholly_gone() {
        // Not one vertex left standing: a triangle is drawn or it is
        // not, so nothing half-fans off the face.
        for count in 3..=CUBE_MAX_VERTICES {
            for tri in (0..CUBE_FAN_VERTICES).step_by(3) {
                let verts: Vec<_> = (0..3).map(|c| outline_vertex(tri + c as u32, count as u32)).collect();
                assert!(verts.iter().all(Option::is_some) || verts.iter().all(Option::is_none), "{count}: {verts:?}");
            }
        }
    }
}

#[cfg(test)]
mod cube_gpu {
    use wgpu::util::DeviceExt as _;

    use super::{backends_from_env, cube_pipeline, cube_requirements, CUBE_FAN_VERTICES, CUBE_MAX_WORKSPACES, CUBE_UNIFORM_SIZE};
    use crate::anim::cube::{CubeCore, CubeParams, Face, Stage};
    use crate::anim::die::Quat;
    use crate::gpu::CubeUniforms;

    /// A device on this machine's GPU, with what the cube asks of it.
    fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = backends_from_env();
        let instance = wgpu::Instance::new(descriptor);
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: false,
            ..Default::default()
        }))
        else {
            // A skipped test proves nothing: say so, and why.
            eprintln!("no GPU here that can draw the cube: no adapter offered; skipped");
            return None;
        };
        let (features, limits) = cube_requirements(&adapter);
        if !features.contains(wgpu::Features::TEXTURE_BINDING_ARRAY)
            || limits.max_binding_array_elements_per_shader_stage < CUBE_MAX_WORKSPACES as u32
        {
            eprintln!(
                "no GPU here that can draw the cube: binding arrays {features:?}, {} a stage where the cube needs {CUBE_MAX_WORKSPACES}; skipped",
                limits.max_binding_array_elements_per_shader_stage
            );
            return None;
        }
        let info = adapter.get_info();
        eprintln!("the cube's pipeline, on {} ({:?})", info.name, info.backend);
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("hypreffectsd-cube-test"),
            required_features: features,
            required_limits: limits,
            ..Default::default()
        }))
        .ok()
    }

    const W: u32 = 64;

    /// A cube of `n` faces, every face's scene a flat red — up (`out`
    /// 1), or flat on the face in front and on its way in (the stage
    /// settled): what the cube's own code packs for the shader, drawn
    /// once into a texture the way `render_into` draws it. From the device on, a
    /// validation error is a panic: no handler has installed a gentler
    /// one here.
    #[allow(clippy::too_many_arguments)]
    fn frame(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets: &super::CubeAssets,
        uniforms: &wgpu::Buffer,
        n: usize,
        turn: Quat,
        corner: f32,
        out: f32,
    ) -> Vec<u8> {
        let textures: Vec<wgpu::Texture> = (0..CUBE_MAX_WORKSPACES)
            .map(|_| {
                device.create_texture_with_data(
                    queue,
                    &wgpu::TextureDescriptor {
                        label: None,
                        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Bgra8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                        texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2),
                    },
                    wgpu::util::TextureDataOrder::LayerMajor,
                    // BGRA: red, opaque.
                    &[0u8, 0, 255, 255].repeat(16),
                )
            })
            .collect();
        let views: Vec<wgpu::TextureView> =
            textures.iter().map(|t| t.create_view(&wgpu::TextureViewDescriptor::default())).collect();
        let refs: Vec<&wgpu::TextureView> = views.iter().collect();
        // The faces' array, full: twelve textures, as a frame binds it.
        let faces_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hypreffectsd-cube-test-faces"),
            layout: &assets.faces_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureViewArray(&refs),
            }],
        });

        let now = std::time::Instant::now();
        let faces: Vec<Face> = (0..n)
            .map(|i| Face {
                id: i as i64,
                ws: i.to_string(),
                texture: Some(textures[i].clone()),
            })
            .collect();
        let params = CubeParams { corner, ..CubeParams::default() };
        let mut core = CubeCore::new(faces, 0, params, 1.6, None, [W, W], false, now);
        core.stage = if out < 1.0 { Stage::Settled } else { Stage::Up };
        core.out = out;
        core.q = turn.then(core.q);
        let block: CubeUniforms = core.uniforms();
        let order = core.draw_order();
        assert_eq!(block.count[0] as usize, core.die.faces.len(), "the block says how many faces it draws");
        queue.write_buffer(uniforms, 0, bytemuck::bytes_of(&block));

        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: W, height: W, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2),
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        // A row of the target is 64 × 4 = 256 bytes: already aligned.
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(W * W * 4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(&assets.pipe);
            pass.set_bind_group(0, &assets.view, &[]);
            pass.set_bind_group(1, &faces_group, &[]);
            // As `Gpu::render_into`: the background first, then the
            // faces far to near, the one landing last.
            let n = (block.count[0] as u32).max(1);
            let fan = 0..CUBE_FAN_VERTICES;
            pass.draw(fan.clone(), n..n + 1);
            for &face in &order {
                pass.draw(fan.clone(), face..face + 1);
            }
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(W * 4),
                    rows_per_image: Some(W),
                },
            },
            wgpu::Extent3d { width: W, height: W, depth_or_array_layers: 1 },
        );
        queue.submit(Some(encoder.finish()));
        let slice = readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| ());
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(std::time::Duration::from_secs(10)),
            })
            .expect("the GPU finished the frame");
        let pixels = slice.get_mapped_range().expect("mapped").to_vec();
        readback.unmap();
        pixels
    }

    /// The pixels, as (b, g, r, a).
    fn px(pixels: &[u8]) -> impl Iterator<Item = (u8, u8, u8, u8)> + '_ {
        pixels.chunks_exact(4).map(|p| (p[0], p[1], p[2], p[3]))
    }

    /// The frame as a picture in the terminal: `R` a scene, `#` the
    /// die's colour, `.` the background, a space what nothing drew.
    fn map(pixels: &[u8]) -> String {
        let mut out = String::new();
        for y in (0..W as usize).step_by(2) {
            for x in (0..W as usize).step_by(1) {
                let p = px(&pixels[y * W as usize * 4..]).nth(x).expect("a pixel");
                out.push(match p {
                    (_, _, _, 0) => ' ',
                    (b, _, r, _) if r > 120 && r > b + 60 => 'R',
                    (b, _, r, 255) if b > 12 && b > r + 4 => '#',
                    _ => '.',
                });
            }
            out.push('\n');
        }
        out
    }

    fn is_red(p: (u8, u8, u8, u8)) -> bool {
        p.2 > 120 && p.2 > p.0 + 60
    }

    /// The pixels showing a scene, and the pixels showing the die's
    /// colour (lit: bluish grey — not black, not red).
    fn counted(all: &[(u8, u8, u8, u8)]) -> (usize, usize) {
        let red = all.iter().filter(|p| is_red(**p)).count();
        let die = all.iter().filter(|p| p.3 == 255 && p.0 > 12 && p.0 > p.2 + 4 && p.2 < 90).count();
        (red, die)
    }

    /// The frame's rows of scene, top to bottom: how many pixels a
    /// row.
    fn row_widths(all: &[(u8, u8, u8, u8)]) -> Vec<usize> {
        (0..W as usize).map(|y| (0..W as usize).filter(|&x| is_red(all[y * W as usize + x])).count()).collect()
    }

    #[test]
    fn the_cubes_pipeline_validates_on_this_gpu() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU here that can draw the cube: skipped");
            return;
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("hypreffectsd-cube-test-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        // Layouts, shader, pipeline, the block's buffer, the view group.
        let (assets, uniforms) = cube_pipeline(&device, &sampler, wgpu::TextureFormat::Bgra8Unorm);
        assert_eq!(uniforms.size(), CUBE_UNIFORM_SIZE, "the block the shader takes is the block the buffer holds");

        // Every solid of the family, at rest on a face, from its corner:
        // "like a die on a table" — the face it would land on and its
        // identical neighbours around it, every big face its
        // workspace's image, and the cut corners between them in the
        // die's colour: the one it sits over at the middle of the view.
        for (n, name) in [
            (3, "a tetrahedron, cut: four hexagons, one to spare"),
            (4, "a tetrahedron, cut: four hexagons"),
            (5, "a cube, cut: six octagons, one to spare"),
            (6, "a cube, cut: six octagons"),
            (7, "an octahedron, cut: eight hexagons, one to spare"),
            (8, "an octahedron, cut: eight hexagons"),
            (9, "a dodecahedron, cut: twelve decagons, three to spare"),
            (10, "a dodecahedron, cut: twelve decagons, two to spare"),
            (11, "a dodecahedron, cut: twelve decagons, one to spare"),
            (12, "a dodecahedron, cut: twelve decagons"),
        ] {
            let up = frame(&device, &queue, &assets, &uniforms, n, Quat::IDENTITY, 1.0, 1.0);
            let all = px(&up).collect::<Vec<_>>();
            eprintln!("{name}:\n{}", map(&up));
            assert_eq!(all[0].3, 255, "{name}: the background instance went down first, opaque");
            assert!(all[0].2 < 20 && all[0].0 < 30, "{name}: and it is black, not a face: {:?}", all[0]);
            let (red, die) = counted(&all);
            let rows = row_widths(&all);
            let widest = rows.iter().max().copied().unwrap_or(0);
            assert!(red > 100 && red < W as usize * W as usize, "{name}: its big faces show their scenes ({red} red pixels)");
            assert!(die > 4 && die < red, "{name}: its cut corners show, and less of them than of the faces ({die} against {red})");
            assert!(rows[W as usize / 2] > 8, "{name}: the solid is on the axis, not swung aside: {} pixels on the middle row", rows[W as usize / 2]);
            assert!(widest < W as usize, "{name}: and whole in view: its widest row {widest} of {W}");
            // The cut corner the camera sits over: the die's colour, at
            // the middle of the view.
            let middle = all[(W as usize / 2) * W as usize + W as usize / 2];
            assert!(middle.3 == 255 && middle.0 > 12 && middle.0 > middle.2 + 4 && middle.2 < 90, "{name}: a cut corner at the middle of the view: {middle:?}");
        }

        // Flat on a face — a hexagon, an octagon, a decagon — the face is
        // the screen, pixel for pixel: every pixel of the frame. (The
        // cube leaves from the real screen and lands on it.)
        for n in [4, 6, 12] {
            let flat = frame(&device, &queue, &assets, &uniforms, n, Quat::IDENTITY, 1.0, 0.0);
            let all = px(&flat).collect::<Vec<_>>();
            let (red, die) = counted(&all);
            assert_eq!((red, die), (W as usize * W as usize, 0), "a d{n}, flat: the whole frame is the screen: {red} red, {die} the die's");
        }

        // On its way in, half-way: between the two.
        let up = frame(&device, &queue, &assets, &uniforms, 6, Quat::IDENTITY, 1.0, 1.0);
        let up_red = px(&up).filter(|p| is_red(*p)).count();
        let half = frame(&device, &queue, &assets, &uniforms, 6, Quat::IDENTITY, 1.0, 0.5);
        let all = px(&half).collect::<Vec<_>>();
        eprintln!("a cube, cut, half-way in:\n{}", map(&half));
        let (red, die) = counted(&all);
        assert!(die > 0 && die < red, "its cut corners still show, and less of them than of the faces ({die} against {red})");
        assert!(red > up_red && red < W as usize * W as usize, "between the die and the screen: {red} red pixels, from {up_red}");
    }
}
