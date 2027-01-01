// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The ghost placeholder — hypreffectsd's own transparent toplevel.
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
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_callback::{self, WlCallback}, wl_shm, wl_surface::WlSurface,
};
use wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{
    self as deco_ev, ZxdgToplevelDecorationV1,
};
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::Mode as DecoMode;
use wayland_protocols::xdg::shell::client::{
    xdg_surface, xdg_toplevel, xdg_wm_base, xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel,
    xdg_wm_base::XdgWmBase,
};
use wayland_client::{Connection, Proxy, QueueHandle, WEnum};

use crate::wayland::OverlayState;

pub const GHOST_APP_ID: &str = "hypreffectsd-ghost";
/// The move-and-follow's holding sheet (see `OverlayState::move_hold`):
/// a window of the daemon's on the old workspace, showing the old view.
pub const SHEET_APP_ID: &str = "hypreffectsd-sheet";

/// Whether a window of this class is the daemon's own — a placeholder
/// or a sheet: never a target, never a drag's window.
pub fn is_ours(class: &str) -> bool {
    class == GHOST_APP_ID || class == SHEET_APP_ID
}

/// A transparent toplevel that holds a tile for the duration of one
/// close animation. Lifecycle: [`map`](GhostWindow::map) → compositor
/// configure → [`configure`](GhostWindow::configure) (ack + transparent
/// buffer) → `mapped` → later dropped (proxies destroy on drop, which
/// unmaps and releases the tile — the reflow is the point).
pub struct GhostWindow {
    pub surface: WlSurface,
    pub xdg: XdgSurface,
    pub toplevel: XdgToplevel,
    /// CSD request: tells the compositor "no server-side decorations"
    /// — without this Hyprland draws a visible border around the
    /// transparent placeholder.
    pub decoration: Option<ZxdgToplevelDecorationV1>,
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
    /// A holding sheet rather than a placeholder (its own field on the
    /// state, its own class, its own rule; the close chain's "the one
    /// non-resident ghost" never sees it).
    pub sheet: bool,
    /// Requested with the sheet's buffer: `done` is its first frame.
    frame: Option<WlCallback>,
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
        decoration_mgr: Option<&ZxdgDecorationManagerV1>,
        qh: &QueueHandle<OverlayState>,
        app_id: &str,
    ) -> Result<Self, String> {
        let surface = compositor.create_surface(qh);
        let xdg = wm_base.get_xdg_surface(&surface, qh, GhostXdgData);
        let toplevel = xdg.get_toplevel(qh, GhostTopData);
        toplevel.set_app_id(app_id.to_string());
        toplevel.set_title(" ".to_string());
        // No server-side decorations: without this Hyprland draws a
        // visible border (and any bar) around the transparent ghost.
        let decoration = decoration_mgr.map(|mgr| {
            let deco = mgr.get_toplevel_decoration(&toplevel, qh, GhostDecoData);
            deco.set_mode(DecoMode::ClientSide);
            deco
        });
        surface.commit();
        Ok(Self {
            surface,
            xdg,
            toplevel,
            decoration,
            width: 0,
            height: 0,
            configured: false,
            mapped: false,
            address: None,
            resident: false,
            workspace: None,
            sheet: false,
            frame: None,
            pool: None,
            buffer: None,
        })
    }

    /// A sheet's configure (see `OverlayState::move_hold`). The first
    /// is answered with `pixels` — tight BGRA rows, `w`×`h` buffer px,
    /// `scale` to the logical pixel — at the sheet's own size, and a
    /// frame callback; the rest are only acked.
    pub fn configure_sheet(
        &mut self,
        serial: u32,
        shm: &smithay_client_toolkit::shm::Shm,
        qh: &QueueHandle<OverlayState>,
        pixels: SheetPixels<'_>,
    ) {
        let SheetPixels { scale, w, h, rows: pixels } = pixels;
        self.xdg.ack_configure(serial);
        if self.mapped {
            self.surface.commit();
            return;
        }
        let stride = w * 4;
        let pool_len = (stride * h) as usize;
        let mut pool = match RawPool::new(pool_len, shm) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("sheet pool: {e}");
                return;
            }
        };
        pool.mmap()[..pool_len].copy_from_slice(pixels);
        let buffer =
            pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, GhostBufferData, qh);
        self.surface.attach(Some(&buffer), 0, 0);
        if scale > 1 {
            self.surface.set_buffer_scale(scale);
        }
        self.surface.damage_buffer(0, 0, w, h);
        self.surface.commit();
        self.frame = Some(self.surface.frame(qh, SheetFrameData));
        self.mapped = true;
        self.width = w;
        self.height = h;
        self.buffer = Some(buffer);
        self.pool = Some(pool);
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

    /// Another frame callback (a sheet waiting for a correction to land).
    pub fn request_frame(&mut self, qh: &QueueHandle<OverlayState>) {
        self.frame = Some(self.surface.frame(qh, SheetFrameData));
    }

    /// Unmap + destroy (releases the tile — the reflow is the point).
    pub fn destroy(&mut self) {
        if let Some(d) = self.decoration.take() {
            d.destroy();
        }
        self.toplevel.destroy();
        self.xdg.destroy();
        self.surface.destroy();
        self.mapped = false;
    }
}

/// What a sheet shows: tight BGRA rows, `w`×`h` buffer px, `scale` to
/// the logical pixel.
pub struct SheetPixels<'a> {
    pub scale: i32,
    pub w: i32,
    pub h: i32,
    pub rows: &'a [u8],
}

/// Marker data: the frame callback requested with a sheet's buffer —
/// `done` means the sheet has been presented.
#[derive(Debug)]
pub struct SheetFrameData;

impl Dispatch2<WlCallback, OverlayState> for SheetFrameData {
    fn event(
        &self,
        state: &mut OverlayState,
        _proxy: &WlCallback,
        _event: wl_callback::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
        state.sheet_presented();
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

/// Decoration marker: the compositor echoes the decoration mode back —
/// already requested NoDecoration; re-assert if it proposes otherwise.
#[derive(Debug)]
pub struct GhostDecoData;impl Dispatch2<ZxdgToplevelDecorationV1, OverlayState> for GhostDecoData {
    fn event(
        &self,
        _state: &mut OverlayState,
        proxy: &ZxdgToplevelDecorationV1,
        event: <ZxdgToplevelDecorationV1 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
        if let deco_ev::Event::Configure { mode } = event {
            if mode != WEnum::Value(DecoMode::ClientSide) {
                proxy.set_mode(DecoMode::ClientSide);
            }
        }
    }
}

/// Registry + xdg_wm_base marker (ping is answered here).
#[derive(Debug)]
pub struct GhostWmData;

/// Registry marker for the decoration manager binding.
#[derive(Debug)]
pub struct GhostDecoMgrData;

impl Dispatch2<ZxdgDecorationManagerV1, OverlayState> for GhostDecoMgrData {
    fn event(
        &self,
        _state: &mut OverlayState,
        _proxy: &ZxdgDecorationManagerV1,
        _event: <ZxdgDecorationManagerV1 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
    }
}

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
