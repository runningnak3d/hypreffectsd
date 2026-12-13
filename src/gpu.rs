//! wgpu device + presentation surface for the overlay.
//!
//! M0 renders full-screen clear colors only (flash), so there is no
//! pipeline yet — the render pass just uses `LoadOp::Clear`. The tornado
//! module (M2) adds the pipeline + shader passes on top of this device.

use std::env;
use std::ffi::c_void;
use std::ptr::NonNull;

use raw_window_handle::{
    DisplayHandle, HasDisplayHandle, RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle,
    WaylandWindowHandle,
};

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
}

/// SAFETY: `display_ptr` / `surface_ptr` must be valid `wl_display` /
/// `wl_surface` pointers (libwayland-interop compatible, which the
/// wayland-client rs backend provides via `ObjectId::as_ptr`) that remain
/// valid for the lifetime of the returned `Gpu`.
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
    // directly (M0 has no shader math that would need linear space).
    let preferred = [wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureFormat::Rgba8Unorm];
    let format = preferred
        .iter()
        .find(|f| caps.formats.contains(f))
        .copied()
        .unwrap_or(caps.formats[0]);
    let alpha_mode = pick_alpha_mode(&caps.alpha_modes);
    log::info!("surface format {format:?}, alpha mode {alpha_mode:?}");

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
    })
}

/// Outcome of an acquire+present attempt.
#[derive(Debug)]
pub enum RenderError {
    /// Swapchain no longer matches the surface — reconfigure and retry once.
    Reconfigure,
    /// Hard failure (timeout, validation, OOM…) — log and report.
    Failed(#[allow(dead_code)] String),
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

    /// Present one full-screen frame filled with `premul_rgba`
    /// (premultiplied straight-alpha, sRGB-encoded 0..1).
    ///
    /// The Vulkan/GL WSI attaches + commits the wl_surface itself on
    /// `present()` and damages the full buffer, so a commit here only ever
    /// happens for a dirty frame — idle costs nothing.
    pub fn render_clear(&mut self, premul_rgba: [f32; 4]) -> Result<(), RenderError> {
        assert!(self.configured, "render_clear before resize/configure");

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

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("stormd-frame"),
        });
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("stormd-clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: premul_rgba[0] as f64,
                            g: premul_rgba[1] as f64,
                            b: premul_rgba[2] as f64,
                            a: premul_rgba[3] as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
        }
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(texture);
        Ok(())
    }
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
