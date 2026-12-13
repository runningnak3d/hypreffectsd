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
use raw_window_handle::{
    DisplayHandle, HasDisplayHandle, RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle,
    WaylandWindowHandle,
};

const GHOST_SHADER: &str = include_str!("../shaders/ghost.wgsl");

/// Draw slots per frame (uniform ring + dynamic offsets).
const MAX_DRAWS: usize = 8;
/// min_uniform_buffer_offset_alignment safe stride.
const UNIFORM_SLOT: usize = 256;

/// One frame's work. Colors are premultiplied at clear time; textures
/// are sampled with straight alpha and premultiplied in the shader.
pub enum DrawOp<'a> {
    Clear([f32; 4]),
    /// Draw a captured texture at `rect` = [x, y, w, h] in buffer pixels.
    Texture { texture: &'a wgpu::Texture, rect: [f32; 4], alpha: f32 },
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

    ghost_pipeline: wgpu::RenderPipeline,
    ghost_layout: wgpu::BindGroupLayout,
    uniforms: wgpu::Buffer,
    sampler: wgpu::Sampler,
}

/// A captured window texture, ready for animation modules to reference.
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

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("stormd"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        default_queue: wgpu::QueueDescriptor { label: Some("stormd") },
        ..Default::default()
    }))
    .map_err(|e| format!("wgpu device request failed: {e}"))?;

    let caps = surface.get_capabilities(&adapter);
    if caps.formats.is_empty() {
        return Err("surface reports no usable formats".into());
    }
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
        label: Some("stormd-ghost-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<GhostUniforms>()
                        as u64),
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
        label: Some("stormd-ghost-shader"),
        source: wgpu::ShaderSource::Wgsl(GHOST_SHADER.into()),
    });

    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("stormd-ghost-pipeline-layout"),
        bind_group_layouts: &[Some(&ghost_layout)],
        immediate_size: 0,
    });

    let ghost_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("stormd-ghost-pipeline"),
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
        label: Some("stormd-ghost-uniforms"),
        size: (UNIFORM_SLOT * MAX_DRAWS) as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("stormd-ghost-sampler"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        ..Default::default()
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
        ghost_pipeline,
        ghost_layout,
        uniforms,
        sampler,
    })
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
            present_mode: wgpu::PresentMode::Fifo,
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

        // Clear color: the first Clear op wins, else transparent.
        // Premultiplied for the PreMultiplied composite mode.
        let clear = ops
            .iter()
            .find_map(|op| match op {
                DrawOp::Clear(c) => Some(premultiply(*c)),
                DrawOp::Texture { .. } => None,
            })
            .map(|c| wgpu::Color {
                r: c[0] as f64,
                g: c[1] as f64,
                b: c[2] as f64,
                a: c[3] as f64,
            })
            .unwrap_or(wgpu::Color::TRANSPARENT);

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("stormd-frame"),
        });

        let mut slot = 0usize;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("stormd-pass"),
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
                                label: Some("stormd-ghost-bind"),
                                layout: &self.ghost_layout,
                                entries: &[
                                    wgpu::BindGroupEntry {
                                        binding: 0,
                                        resource: wgpu::BindingResource::Buffer(
                                            wgpu::BufferBinding {
                                                buffer: &self.uniforms,
                                                offset: 0,
                                                size: wgpu::BufferSize::new(
                                                    std::mem::size_of::<GhostUniforms>() as u64,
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
                                ],
                            },
                        );
                        pass.set_pipeline(&self.ghost_pipeline);
                        pass.set_bind_group(0, &bind_group, &[(slot * UNIFORM_SLOT) as u32]);
                        pass.draw(0..3, 0..1);
                        slot += 1;
                    }
                }
            }
        }

        self.queue.submit(Some(encoder.finish()));
        self.queue.present(texture);
        Ok(())
    }

    /// Upload tightly-packed BGRA8 `pixels` (w*h*4) as a sampled texture.
    /// Handles wgpu's 256-byte row alignment via a staging buffer.
    pub fn upload_texture(&mut self, width: u32, height: u32, pixels: &[u8]) -> wgpu::Texture {
        assert_eq!(pixels.len(), (width * height * 4) as usize, "pixel buffer size mismatch");
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("stormd-capture"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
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
            label: Some("stormd-capture-staging"),
            size: padded_len as u64,
            usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&staging, 0, &staging_data);

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("stormd-upload"),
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
// instance down first). All stormd GPU work is single-threaded.
unsafe impl Send for DisplayHolder {}
unsafe impl Sync for DisplayHolder {}

impl HasDisplayHandle for DisplayHolder {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, raw_window_handle::HandleError> {
        // SAFETY: borrow_raw is sound here because the returned
        // DisplayHandle borrows `self`, which keeps the raw handle alive.
        Ok(unsafe { DisplayHandle::borrow_raw(self.0) })
    }
}
