//! The ghost placeholder — stormd's own transparent toplevel.
//!
//! A tile that simply empties reflows: neighbors resize into the
//! vacated space while the pour is still playing. The ghost prevents
//! that. It maps while the pixel-identical cloth sheet covers the
//! target (dwindle splits the focused tile, so the ghost lands inside
//! the old rect — invisible under the sheet), and when the real window
//! dies the ghost inherits the full original footprint. Every other
//! window's geometry stays untouched for the whole animation; the
//! reflow happens exactly once, when the ghost dies at the end.
//!
//! The buffer is a kernel-zeroed memfile: born fully transparent. No
//! compositor support or Lua-bridge call is involved — mapping is our
//! own client, and `close` (the one proven dispatch) does the rest.

use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::shm::raw::RawPool;
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_shm, wl_surface::WlSurface};
use wayland_protocols::xdg::shell::client::{
    xdg_surface, xdg_toplevel, xdg_wm_base, xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel,
    xdg_wm_base::XdgWmBase,
};
use wayland_client::{Connection, Proxy, QueueHandle};

use crate::wayland::OverlayState;

pub const GHOST_APP_ID: &str = "stormd-ghost";

/// A transparent toplevel that holds a tile for the duration of one
/// close animation. Lifecycle: [`map`](GhostWindow::map) → compositor
/// configure → [`configure`](GhostWindow::configure) (ack + transparent
/// buffer) → `mapped` → later dropped (proxies destroy on drop, which
/// unmaps and releases the tile — the reflow is the point).
pub struct GhostWindow {
    pub surface: WlSurface,
    pub xdg: XdgSurface,
    pub toplevel: XdgToplevel,
    /// Configured size (xdg configure); the buffer tracks it.
    pub width: i32,
    pub height: i32,
    /// The initial no-buffer commit was answered by a configure.
    pub configured: bool,
    /// A transparent buffer was attached and committed (mapped).
    pub mapped: bool,
    /// Hyprland address of the mapped ghost (filled by discovery).
    pub address: Option<String>,
    /// Residents hold EMPTIED workspaces open until a window opens
    /// there again. Non-resident ghosts belong to the close chain.
    pub resident: bool,
    /// The workspace this ghost holds (residents only).
    pub workspace: Option<String>,
    pool: Option<RawPool>,
    buffer: Option<WlBuffer>,
}

impl GhostWindow {
    /// Create + commit the ghost. Mapping completes once the
    /// compositor answers with a configure (handled via
    /// [`configure`](GhostWindow::configure)).
    pub fn map(
        compositor: &CompositorState,
        wm_base: &XdgWmBase,
        qh: &QueueHandle<OverlayState>,
    ) -> Result<Self, String> {
        let surface = compositor.create_surface(qh);
        let xdg = wm_base.get_xdg_surface(&surface, qh, GhostXdgData);
        let toplevel = xdg.get_toplevel(qh, GhostTopData);
        toplevel.set_app_id(GHOST_APP_ID.to_string());
        toplevel.set_title("stormd ghost".to_string());
        surface.commit();
        Ok(Self {
            surface,
            xdg,
            toplevel,
            width: 0,
            height: 0,
            configured: false,
            mapped: false,
            address: None,
            resident: false,
            workspace: None,
            pool: None,
            buffer: None,
        })
    }

    /// xdg_surface.configure: ack it and attach the transparent buffer.
    /// The first configure carries unspecified size — pick something
    /// reasonable; Hyprland's tile configure follows immediately.
    pub fn configure(
        &mut self,
        serial: u32,
        shm: &smithay_client_toolkit::shm::Shm,
        qh: &QueueHandle<OverlayState>,
    ) {
        self.configured = true;
        let (w, h) = if self.width > 0 && self.height > 0 {
            (self.width, self.height)
        } else {
            (320, 320)
        };
        let stride = w * 4;
        let pool_len = ((stride * h) as usize).max(1024 * 1024);
        let mut pool = match self.pool.take() {
            Some(mut p) => {
                let _ = p.resize(pool_len);
                p
            }
            None => match RawPool::new(pool_len, shm) {
                Ok(p) => p,
                Err(e) => {
                    log::warn!("ghost pool: {e}");
                    return;
                }
            },
        };
        // Kernel-zeroed pool memory = fully transparent buffer.
        let buffer =
            pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, GhostBufferData, qh);
        self.xdg.ack_configure(serial);
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage_buffer(0, 0, w, h);
        self.surface.commit();
        self.mapped = true;
        self.buffer = Some(buffer);
        self.pool = Some(pool);
    }

    /// Unmap + destroy (releases the tile — the reflow is the point).
    pub fn destroy(&mut self) {
        self.toplevel.destroy();
        self.xdg.destroy();
        self.surface.destroy();
        self.mapped = false;
    }
}

/// Marker data for the ghost's wl_buffer (transparent, never redrawn).
#[derive(Debug)]
pub struct GhostBufferData;

impl Dispatch2<WlBuffer, OverlayState> for GhostBufferData {
    fn event(
        &self,
        _state: &mut OverlayState,
        _proxy: &WlBuffer,
        _event: <WlBuffer as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
    }
}

/// Registry + xdg_wm_base marker (ping is answered here).
#[derive(Debug)]
pub struct GhostWmData;

impl Dispatch2<XdgWmBase, OverlayState> for GhostWmData {
    fn event(
        &self,
        _state: &mut OverlayState,
        proxy: &XdgWmBase,
        event: <XdgWmBase as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            proxy.pong(serial);
        }
    }
}

/// xdg_surface marker: configure drives the ack+buffer dance.
#[derive(Debug)]
pub struct GhostXdgData;

impl Dispatch2<XdgSurface, OverlayState> for GhostXdgData {
    fn event(
        &self,
        state: &mut OverlayState,
        proxy: &XdgSurface,
        event: <XdgSurface as Proxy>::Event,
        _conn: &Connection,
        qh: &QueueHandle<OverlayState>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.ghost_configure(proxy, serial, qh);
        }
    }
}

/// xdg_toplevel marker: tile size + close events.
#[derive(Debug)]
pub struct GhostTopData;

impl Dispatch2<XdgToplevel, OverlayState> for GhostTopData {
    fn event(
        &self,
        state: &mut OverlayState,
        proxy: &XdgToplevel,
        event: <XdgToplevel as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                state.ghost_resize(proxy, width, height);
            }
            xdg_toplevel::Event::Close => {
                state.ghost_closed(proxy);
            }
            _ => {}
        }
    }
}
