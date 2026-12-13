//! Wayland session: layer-shell overlay surface + the multiplexed event
//! loop (wayland socket ⇄ API socket ⇄ animation deadlines).
//!
//! One `run_session` call covers one compositor connection. Hyprland
//! restarts kill the connection; `main` re-enters `run_session` until a
//! `Shutdown` request, which is what makes the daemon survive reloads.

use std::io::Read as _;
use std::num::NonZeroU32;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::Command;
use std::time::{Duration, Instant};

use polling::{Event, Events, Poller};
use serde_json::json;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::delegate_registry;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::registry_handlers;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::protocol::{wl_output, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};

use crate::anim::flash::FlashAnim;
use crate::anim::Animation;
use crate::api;
use crate::gpu::{self, Gpu};

/// Poller keys.
const TOK_WAYLAND: usize = 0;
const TOK_API: usize = 1;
const TOK_CLIENT: usize = 2;

/// The idle color: fully transparent, zero GPU work.
const TRANSPARENT: [f32; 4] = [0.0, 0.0, 0.0, 0.0];

/// Why a wayland session ended. The daemon reconnects on anything but
/// [`LoopExit::Shutdown`].
#[derive(Debug)]
pub enum LoopExit {
    Shutdown,
    LayerClosed,
}

/// State that survives wayland reconnects (owned by `main`).
pub struct Core {
    pub listener: UnixListener,
    /// Client whose request is still being read.
    client: Option<UnixStream>,
    /// Accumulated request bytes for `client`.
    buf: Vec<u8>,
    /// `client` hit EOF (request = whatever is buffered).
    eof: bool,
    /// `client` has an active poller registration (re-armable via modify).
    client_registered: bool,
}

impl Core {
    pub fn new(listener: UnixListener) -> Self {
        Self {
            listener,
            client: None,
            buf: Vec::with_capacity(1024),
            eof: false,
            client_registered: false,
        }
    }
}

/// Per-session overlay state (also the sctk dispatch target).
struct OverlayState {
    registry_state: RegistryState,
    output_state: OutputState,
    surface: wl_surface::WlSurface,
    /// Raw `wl_display` pointer for wgpu surface creation.
    display_ptr: *mut std::ffi::c_void,

    gpu: Option<Gpu>,
    /// Layer-configure size in surface-local coordinates.
    width: u32,
    height: u32,
    /// Integer buffer scale (wl_surface.set_buffer_scale). Fractional
    /// scaling (viewporter) is future work; Brian's output is scale 1.
    scale: i32,

    anim: Option<Box<dyn Animation>>,
    anim_start: Instant,
    /// Client awaiting the "done" reply for the running animation.
    notify: Option<UnixStream>,

    output_name: Option<String>,
    layer_closed: bool,
    shutdown: bool,
    /// Set when wgpu init failed inside a configure callback, so
    /// `run_session` can abort the session cleanly.
    gpu_error: Option<String>,
}

impl OverlayState {
    fn new(
        globals: &wayland_client::globals::GlobalList,
        qh: &QueueHandle<Self>,
        surface: wl_surface::WlSurface,
        display_ptr: *mut std::ffi::c_void,
    ) -> Self {
        Self {
            registry_state: RegistryState::new(globals),
            output_state: OutputState::new(globals, qh),
            surface,
            display_ptr,
            gpu: None,
            width: 0,
            height: 0,
            scale: 1,
            anim: None,
            anim_start: Instant::now(),
            notify: None,
            output_name: None,
            layer_closed: false,
            shutdown: false,
            gpu_error: None,
        }
    }

    fn gpu_error(&self) -> Option<String> {
        self.gpu_error.clone()
    }

    fn set_gpu_error(&mut self, e: String) {
        self.gpu_error = Some(e);
    }

    fn buffer_size(&self) -> (u32, u32) {
        (
            (self.width as i32 * self.scale).max(1) as u32,
            (self.height as i32 * self.scale).max(1) as u32,
        )
    }

    fn anim_deadline(&self) -> Option<Instant> {
        self.anim.as_ref().map(|a| self.anim_start + a.duration())
    }

    /// Render whatever the active animation wants right now (transparent
    /// when idle). One commit per dirty frame, nothing else.
    fn render_current_frame(&mut self) -> Result<(), String> {
        if self.gpu.is_none() {
            return Err("overlay GPU not ready".into());
        }
        let color =
            self.anim.as_mut().and_then(|a| a.frame(self.anim_start.elapsed())).unwrap_or(TRANSPARENT);
        let premul = gpu::premultiply(color);
        let (w, h) = self.buffer_size();
        let gpu = self.gpu.as_mut().expect("gpu presence checked above");
        match gpu.render_clear(premul) {
            Ok(()) => Ok(()),
            // Surface lost its swapchain (scale/size change): reconfigure
            // and try once more before giving up.
            Err(gpu::RenderError::Reconfigure) => {
                gpu.resize(w, h);
                gpu.render_clear(premul).map_err(|e| format!("render retry failed: {e:?}"))
            }
            Err(e) => Err(format!("render failed: {e:?}")),
        }
    }

    /// Start a new animation, superseding any running one (its waiting
    /// client is answered and released).
    fn begin_flash(&mut self, color: [f32; 4], duration: Duration) -> Result<(), String> {
        if self.anim.is_some() {
            let old = self.stop_anim();
            if let Some(s) = old {
                api::respond(&s, &api::ok_response("superseded"));
            }
        }
        self.anim = Some(Box::new(FlashAnim::new(color, duration)));
        self.anim_start = Instant::now();
        self.render_current_frame()
    }

    /// Cancel the animation, restore the transparent idle frame and
    /// return the client that was waiting for "done".
    fn stop_anim(&mut self) -> Option<UnixStream> {
        self.anim = None;
        if self.gpu.is_some() && let Err(e) = self.render_current_frame() {
            log::error!("restoring idle frame failed: {e}");
        }
        self.notify.take()
    }
}

/// Run one wayland session: connect, map the overlay, multiplex the
/// wayland socket with the API listener until something ends the session.
pub fn run_session(listener: UnixListener) -> Result<LoopExit, String> {
    let conn =
        Connection::connect_to_env().map_err(|e| format!("wayland connect failed: {e}"))?;
    let (globals, mut queue) =
        wayland_client::globals::registry_queue_init::<OverlayState>(&conn)
            .map_err(|e| format!("registry init failed: {e}"))?;
    let qh = queue.handle();

    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|_| "wl_compositor unavailable".to_string())?;
    let layer_shell = LayerShell::bind(&globals, &qh)
        .map_err(|_| "zwlr_layer_shell_v1 unavailable (not a wlroots-style compositor?)".to_string())?;

    let surface = compositor.create_surface(&qh);
    // Sys wayland backend: raw wl_display pointer for the wgpu surface.
    let display_ptr = conn.backend().display_ptr() as *mut std::ffi::c_void;
    let mut state = OverlayState::new(&globals, &qh, surface.clone(), display_ptr);

    // Let output names arrive so the focused output can be matched below.
    queue.roundtrip(&mut state).map_err(|e| format!("initial roundtrip failed: {e}"))?;

    // Focused output per hyprctl; fall back to the first output, then to
    // the compositor's choice.
    let focused = focused_output_name();
    let target = focused.as_ref().and_then(|name| {
        state
            .output_state
            .outputs()
            .find(|o| state.output_state.info(o).and_then(|i| i.name).as_deref() == Some(name))
    });
    let target = match target {
        Some(o) => Some(o),
        None => state.output_state.outputs().next(),
    };
    state.output_name = target
        .as_ref()
        .and_then(|o| state.output_state.info(o).and_then(|i| i.name));
    log::info!(
        "overlay on output {} (hyprctl focus: {})",
        state.output_name.as_deref().unwrap_or("default"),
        focused.as_deref().unwrap_or("unknown")
    );

    // Fullscreen transparent overlay on the top layer. exclusive_zone -1
    // ignores bars/panels; keyboard interactivity stays off.
    let layer =
        layer_shell.create_layer_surface(&qh, surface, Layer::Top, Some("stormd"), target.as_ref());
    layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    layer.set_exclusive_zone(-1);
    layer.set_margin(0, 0, 0, 0);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.set_size(0, 0);
    layer.commit();

    // Synchronously deliver the first configure → GPU init → idle frame.
    queue.roundtrip(&mut state).map_err(|e| format!("configure roundtrip failed: {e}"))?;
    if let Some(err) = state.gpu_error() {
        return Err(format!("overlay GPU init failed: {err}"));
    }

    // --- event loop -------------------------------------------------------
    let mut core = Core::new(listener);
    let poller = Poller::new().map_err(|e| format!("poller: {e}"))?;
    // SAFETY: both fds are owned by this session (wayland connection +
    // API listener) and outlive the poller registrations.
    unsafe { poller.add(&conn.backend().poll_fd(), Event::readable(TOK_WAYLAND)) }
        .map_err(|e| format!("register wayland fd: {e}"))?;
    unsafe { poller.add(&core.listener, Event::readable(TOK_API)) }
        .map_err(|e| format!("register api fd: {e}"))?;
    let mut events = Events::with_capacity(std::num::NonZeroUsize::new(8).unwrap());

    let exit = loop {
        // Dispatch whatever is queued from the last read.
        queue.dispatch_pending(&mut state).map_err(|e| format!("dispatch failed: {e}"))?;
        let _ = queue.flush();

        // Re-arm oneshot interests.
        poller
            .modify(conn.backend().poll_fd(), Event::readable(TOK_WAYLAND))
            .map_err(|e| format!("rearm wayland: {e}"))?;
        poller
            .modify(&core.listener, Event::readable(TOK_API))
            .map_err(|e| format!("rearm api: {e}"))?;
        if let Some(client) = core.client.as_ref().filter(|_| core.client_registered) {
            poller
                .modify(client, Event::readable(TOK_CLIENT))
                .map_err(|e| format!("rearm client: {e}"))?;
        }

        // Block until: wayland traffic, API traffic, or the animation
        // deadline (idle = no timeout = zero CPU).
        let timeout = state
            .anim_deadline()
            .map(|d| d.saturating_duration_since(Instant::now()));
        events.clear();
        poller
            .wait(&mut events, timeout)
            .map_err(|e| format!("poll failed: {e}"))?;

        for ev in events.iter() {
            match ev.key {
                TOK_WAYLAND => {
                    if let Some(guard) = queue.prepare_read() {
                        guard.read().map_err(|e| format!("wayland read failed: {e}"))?;
                    }
                    // Dispatched at the top of the next iteration.
                }
                TOK_API => match core.listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(true);
                        if core.client.is_some() {
                            api::respond(&stream, &api::err_response("busy: client already connected"));
                        } else {
                            core.buf.clear();
                            core.eof = false;
                            // Register with the poller before moving the
                            // stream into the core slot.
                            let registered =
                                unsafe { poller.add(&stream, Event::readable(TOK_CLIENT)) }.is_ok();
                            core.client_registered = registered;
                            if !registered {
                                log::error!("client poller registration failed");
                            }
                            core.client = Some(stream);
                        }
                    }
                    Err(e) => log::warn!("accept failed: {e}"),
                },
                TOK_CLIENT => handle_client(&mut core, &mut state),
                _ => {}
            }
        }

        // Animation finished?
        if state
            .anim_deadline()
            .is_some_and(|deadline| deadline <= Instant::now())
            && let Some(s) = state.stop_anim()
        {
            api::respond(&s, &api::done_response());
        }

        if state.shutdown {
            break LoopExit::Shutdown;
        }
        if state.layer_closed {
            break LoopExit::LayerClosed;
        }
    };

    // Answer a client that was still waiting for "done".
    if let Some(s) = state.stop_anim() {
        api::respond(&s, &api::err_response("daemon session ended"));
    }
    Ok(exit)
}

/// Read the connected client until its request is complete, then route it.
fn handle_client(core: &mut Core, state: &mut OverlayState) {
    let stream = core.client.as_mut().expect("client present");
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => {
                core.eof = true;
                break;
            }
            Ok(n) => core.buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) => {
                log::warn!("client read failed: {e}");
                core.client = None;
                core.buf.clear();
                core.eof = false;
                return;
            }
        }
    }

    let complete = core.eof || core.buf.last() == Some(&b'\n');
    if !complete {
        return; // partial request; keep polling the client
    }

    let stream = core.client.take().expect("client present");
    let mut line = std::mem::take(&mut core.buf);
    core.eof = false;
    while line.last() == Some(&b'\n') || line.last() == Some(&b'\r') {
        line.pop();
    }

    let request: api::Request = match serde_json::from_slice(&line) {
        Ok(r) => r,
        Err(e) => {
            api::respond(&stream, &api::err_response(&format!("bad request: {e}")));
            return;
        }
    };
    route(state, stream, request);
}

fn route(state: &mut OverlayState, stream: UnixStream, request: api::Request) {
    match request {
        api::Request::Flash { color, duration_ms } => {
            let color = match color.resolve() {
                Ok(c) => c,
                Err(e) => {
                    api::respond(&stream, &api::err_response(&e));
                    return;
                }
            };
            let duration = Duration::from_millis(duration_ms.min(api::MAX_DURATION_MS));
            match state.begin_flash(color, duration) {
                Ok(()) => {
                    // This client gets its reply when the flash completes.
                    state.notify = Some(stream);
                }
                Err(e) => api::respond(&stream, &api::err_response(&e)),
            }
        }
        api::Request::Stop => {
            // Cancel the animation: its waiting client learns the flash
            // ended ("done"), the requester learns the stop happened.
            if let Some(notify) = state.stop_anim() {
                api::respond(&notify, &api::done_response());
                api::respond(&stream, &api::done_response());
            } else {
                api::respond(&stream, &api::ok_response("idle"));
            }
        }
        api::Request::Status => {
            let (w, h) = state.buffer_size();
            let body = json!({
                "ok": true,
                "event": "status",
                "version": env!("CARGO_PKG_VERSION"),
                "output": state.output_name,
                "overlay": state.gpu.is_some(),
                "buffer_size": [w, h],
                "anim": if state.anim.is_some() { json!("flash") } else { json!(null) },
            });
            api::respond(&stream, &body.to_string());
        }
        api::Request::Shutdown => {
            state.shutdown = true;
            api::respond(&stream, &api::ok_response("shutdown"));
        }
    }
}

/// Brian's focused output, straight from the compositor of record.
fn focused_output_name() -> Option<String> {
    let out = Command::new("hyprctl").args(["monitors", "-j"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.as_array()?
        .iter()
        .find(|m| m.get("focused").and_then(|f| f.as_bool()).unwrap_or(false))
        .and_then(|m| m.get("name").and_then(|n| n.as_str()).map(str::to_owned))
}

// ---------------------------------------------------------------------------
// sctk handler impls
// ---------------------------------------------------------------------------

impl LayerShellHandler for OverlayState {
    fn closed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
    ) {
        log::warn!("overlay closed by compositor");
        self.layer_closed = true;
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        // Anchored fullscreen: the compositor always assigns the output
        // size; guard against zero anyway.
        self.width = NonZeroU32::new(configure.new_size.0).map_or(1, NonZeroU32::get);
        self.height = NonZeroU32::new(configure.new_size.1).map_or(1, NonZeroU32::get);

        if self.gpu.is_none() {
            // SAFETY: display_ptr + the wl_surface outlive the session;
            // see gpu::create_gpu.
            let gpu = unsafe {
                gpu::create_gpu(self.display_ptr, self.surface.id().as_ptr() as *mut _)
            };
            match gpu {
                Ok(g) => self.gpu = Some(g),
                Err(e) => {
                    log::error!("wgpu init failed: {e}");
                    self.set_gpu_error(e);
                    return;
                }
            }
        }

        let (w, h) = self.buffer_size();
        if let Some(g) = self.gpu.as_mut() {
            g.resize(w, h);
        }

        // Map the surface as a harmless transparent overlay right away.
        if let Err(e) = self.render_current_frame() {
            log::error!("initial render failed: {e}");
        }
    }
}

impl CompositorHandler for OverlayState {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if new_factor == self.scale {
            return;
        }
        self.scale = new_factor;
        // Must precede the swapchain reconfigure so the WSI allocates
        // scale× buffers.
        self.surface.set_buffer_scale(new_factor);
        let (w, h) = self.buffer_size();
        if let Some(g) = self.gpu.as_mut() {
            g.resize(w, h);
        }
        if let Err(e) = self.render_current_frame() {
            log::warn!("re-render after scale change failed: {e}");
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        // M0 renders only on explicit animation edges (start/end), never
        // per-frame — no frame callbacks needed.
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for OverlayState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
        // The layer surface close event follows; handled there.
    }
}

delegate_registry!(OverlayState);

impl ProvidesRegistryState for OverlayState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

smithay_client_toolkit::delegate_dispatch2!(OverlayState);
