// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Wayland session: layer-shell overlay surface + the multiplexed event
//! loop (wayland socket ⇄ API socket ⇄ animation/capture deadlines).
//!
//! One `run_session` call covers one compositor connection. Hyprland
//! restarts kill the connection; `main` re-enters `run_session` until a
//! `Shutdown` request, which is what makes the daemon survive reloads.
//!
//! M1 adds: `zwlr_screencopy_v1` → SHM pool → wgpu texture (`capture`),
//! and the `ghost` animation (play the capture back at its rect).

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::Read as _;
use std::num::NonZeroU32;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::rc::Rc;

use polling::{Event, Events, Poller};
use serde_json::json;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, Region};
use smithay_client_toolkit::delegate_registry;
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::registry_handlers;
use smithay_client_toolkit::shm::{raw::RawPool, Shm, ShmHandler};
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::globals::GlobalList;
use wayland_client::event_created_child;
use wayland_client::WEnum;
use wayland_client::protocol::{
    wl_buffer, wl_output, wl_pointer::{self, WlPointer}, wl_seat::{self, WlSeat}, wl_shm, wl_surface,
};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::shell::client::{
    xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use crate::ghost::{GhostDecoMgrData, GhostWindow, GhostWmData, SheetPixels, GHOST_APP_ID, SHEET_APP_ID};

use crate::anim::flash::FlashAnim;
use crate::anim::ghost::GhostAnim;
use crate::anim::effect;
use crate::anim::drag::{DragAnim, Picture, Shared as SharedCloth};
use crate::anim::dragcloth::{DragCloth, MovementParams, WinBox};
use crate::anim::morph::{draw_order, MorphAnim, Part, SheetAnim};
use crate::anim::tornado::{TornadoAnim, TornadoParams};
use crate::anim::Animation;
use crate::anim::cube::{CubeAnim, CubeCore, Face, SharedCube, Stage};
use crate::api::{self, Rect};
use crate::gpu::{self, Capture, DrawOp, Gpu};
use crate::compositor::{wait_for_window, Compositor, Event as CompositorEvent, WindowInfo};

/// The hidden workspace storm-closed windows wait in.
const SILO_WS: &str = "special:storm";
/// Open flow: move the real window back this long before the end (the
/// ghost raster is complete by then; the swap is invisible).
const UNHIDE_LEAD: Duration = Duration::from_millis(250);

/// Poller keys.
const TOK_WAYLAND: usize = 0;
const TOK_API: usize = 1;
const TOK_CLIENT: usize = 2;
const TOK_EVENTS: usize = 3;

/// The overlay's layer-shell namespace — the one surface above the
/// windows that is ours.
pub const OVERLAY_NAMESPACE: &str = "hypreffectsd";

/// Two presents closer together than this are one frame shown twice —
/// and, under FIFO, a queue filling. The loop skips them.
const MIN_PRESENT: Duration = Duration::from_millis(12);

/// `HYPREFFECTSD_FRAME_TRACE=1`: one journal line per present.
static FRAME_TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// How often the drag watch asks the compositor where the focused
/// window is — the latency with which a drag is noticed.
const DRAG_POLL: Duration = Duration::from_millis(16);
/// …and for a tiled window: grabbing one floats it, which is an event
/// (`changefloatingmode`), so the slow poll only has to keep watch.
const DRAG_POLL_TILED: Duration = Duration::from_millis(50);
/// The window has to move under the pointer this many polls running to
/// count as a drag: one jump is a keyboard move or an animation, not a
/// hand.
const DRAG_MOVING_POLLS: u8 = 2;
/// The pointer this far from its grab point means the button is up.
const DRAG_RELEASE_PX: i32 = 8;
/// A sheet flat and still for this long is released, pointer or no
/// pointer motion.
const DRAG_HOLD_SECS: f64 = 1.5;

/// The focused window's last place, to notice a drag.
struct DragWatch {
    address: String,
    rect: Rect,
    floating: bool,
    /// Consecutive polls in which the window moved, pointer on it.
    moving: u8,
    poll: Duration,
    last: Instant,
}

/// The drag chain. No key of its own: SUPER+left button is the
/// compositor's own drag, and the daemon watches for it — a focused
/// window that moves with the pointer on it — then captures the
/// window, hides it under the sheet, and tells the sheet where the
/// window is each frame until it holds still.
enum Drag {
    /// Watching the focused window. `None`: nothing watched yet, or
    /// stood down while something else runs.
    Watch(Option<DragWatch>),
    /// Capturing the dragged window; the cloth follows when it lands.
    Capturing,
    /// The cloth follows the hidden window. `held` keeps the animation's
    /// answer socket open — nobody reads it.
    Following {
        address: String,
        tex_id: u64,
        cloth: SharedCloth,
        /// Where the pointer holds the window, from its corner.
        grab: [f32; 2],
        _held: UnixStream,
    },
}

impl Drag {
    fn name(&self) -> &'static str {
        match self {
            Drag::Watch(_) => "watch",
            Drag::Capturing => "capturing",
            Drag::Following { .. } => "following",
        }
    }
}

/// The idle color: fully transparent, zero GPU work.
const TRANSPARENT: [f32; 4] = [0.0, 0.0, 0.0, 0.0];

/// Give up on a capture if the compositor hasn't answered by then.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a move-and-follow's sheet waits for its own frame and the
/// destination's scene before the chain gives up on it (the view still
/// switches).
const HOLD_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long to wait, after the window moved, for Hyprland to tell us of
/// a workspace the move itself created before deciding it has no scene.
const HOLD_SETTLE: Duration = Duration::from_millis(150);

/// Close-chain pacing. The ghost's split animates the target into a new
/// tile; closes issued mid-layout-animation silently no-op (observed 0/3
/// landings at ~120 ms), so the chain waits this long before its first
/// compositor query.
const CHAIN_SETTLE: Duration = Duration::from_millis(300);
/// One compositor query per chain tick, at most this often.
const CHAIN_TICK: Duration = Duration::from_millis(100);
/// Give up on the placeholder tiling after this and close without it.
const CHAIN_GHOST_GIVE_UP: Duration = Duration::from_millis(1200);
/// Without a placeholder there is nothing to refocus against. If the
/// target is not the focused window by this long after losing it, the
/// storm is cancelled rather than a neighbour closed.
const CHAIN_FOCUS_GRACE: Duration = Duration::from_millis(600);
/// A second close this long after an unanswered first one.
const CHAIN_RESEND: Duration = Duration::from_millis(400);
/// How long a target gets to die after the close before the storm is
/// cancelled. An emulator stopping a game takes seconds.
const CHAIN_CLOSE_GRACE: Duration = Duration::from_secs(2);

/// How often the loop wakes while a chain is pending; the chains
/// rate-limit their compositor queries themselves.
const CHAIN_WAKE: Duration = Duration::from_millis(16);
/// Morph-chain pacing: one compositor query per tick, at most this often.
const MORPH_TICK: Duration = Duration::from_millis(30);
/// The window's rect must hold still this many polls to count as settled.
const MORPH_STABLE_POLLS: u8 = 3;
/// …or this long, whichever comes first — a layout that never settles
/// must not keep a window hidden forever.
const MORPH_SETTLE_MAX: Duration = Duration::from_millis(1200);
/// The glide's default duration.
const DEFAULT_MORPH_MS: u64 = 300;
/// A hidden window outlives its whole action by this long → the
/// watchdog reveals it, whatever the chain thinks it is doing.
const HIDE_GRACE: Duration = Duration::from_secs(4);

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
    /// The compositor's event stream (none if it has none — the overlay
    /// then does not scope to workspaces).
    pub events: Option<UnixStream>,
    /// Partial line from `events` (lines are \n-delimited and a read may
    /// end mid-line).
    event_buf: String,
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
            events: None,
            event_buf: String::new(),
            client: None,
            buf: Vec::with_capacity(1024),
            eof: false,
            client_registered: false,
        }
    }
}

/// A stored capture: GPU texture + the logical rect it came from.
struct TextureEntry {
    tex: Capture,
    rect: Rect,
}

/// hyprland-toplevel-export-v1 (vendored in `protocols/`, from
/// hyprwm/hyprland-protocols): a window's own pixels, wherever the
/// window is and whatever covers it. A screencopy of a region is a
/// picture of the screen there — of a window in motion, a smear.
mod toplevel_export {
    // As wayland-scanner's docs shape it: the low-level interfaces in
    // `__interfaces`, the objects beside them, the core protocol in
    // scope for both. (The XML is trimmed of its v2 request, which
    // imports zwlr_foreign_toplevel_management_v1: this daemon binds
    // version 1 and captures by Hyprland's own handle.)
    #![allow(unused_imports, redundant_imports, clippy::single_component_path_imports)]
    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client;
        use wayland_client::protocol::__interfaces::*;
        use wayland_backend;
        wayland_scanner::generate_interfaces!("protocols/hyprland-toplevel-export-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("protocols/hyprland-toplevel-export-v1.xml");
}

use toplevel_export::hyprland_toplevel_export_frame_v1::HyprlandToplevelExportFrameV1;
use toplevel_export::hyprland_toplevel_export_manager_v1::HyprlandToplevelExportManagerV1;

/// The staging `ext-*` protocols a workspace capture is made of, each
/// vendored under `protocols/` from wayland-protocols and generated
/// by wayland-scanner — all with the same scanner, so their interface
/// constants agree with each other's. Hyprland's own
/// `hyprland-workspace-image-capture-source-v1` names a workspace as an
/// `ext_workspace_handle_v1` and hands back an `ext_image_capture_
/// source_v1`; `ext-image-copy-capture-v1` turns a source into pixels.
/// One module per protocol: the generator brings its own helpers.
mod ext_protocols {
    /// One protocol: its low-level interfaces, its objects, and the
    /// protocols it imports re-exported where the generated code
    /// looks for them (`super::`).
    macro_rules! protocol {
        ($name:ident, $xml:literal, imports: [$(( $module_path:path, $lower:path, $upper:path )),* $(,)?]) => {
            pub mod $name {
                #![allow(unused_imports, redundant_imports, clippy::single_component_path_imports, non_upper_case_globals)]
                use wayland_client;
                use wayland_client::protocol::*;
                $( pub use $module_path; )*
                pub mod __interfaces {
                    #![allow(unused_imports, non_upper_case_globals)]
                    use wayland_client;
                    use wayland_client::protocol::__interfaces::*;
                    use wayland_backend;
                    // An imported protocol's interface comes in both
                    // forms the generator emits: the upper-case
                    // `Interface` for the message tables, the lower-case
                    // `wl_interface` for the C tables.
                    $( pub use $lower; )*
                    $( pub use $upper; )*
                    wayland_scanner::generate_interfaces!($xml);
                }
                use self::__interfaces::*;
                wayland_scanner::generate_client_code!($xml);
            }
        };
    }
    protocol!(source, "protocols/ext-image-capture-source-v1.xml", imports: []);
    protocol!(
        copy,
        "protocols/ext-image-copy-capture-v1.xml",
        imports: [(
            crate::wayland::ext_protocols::source::ext_image_capture_source_v1,
            crate::wayland::ext_protocols::source::__interfaces::ext_image_capture_source_v1_interface,
            crate::wayland::ext_protocols::source::__interfaces::EXT_IMAGE_CAPTURE_SOURCE_V1_INTERFACE
        )]
    );
    protocol!(workspace, "protocols/ext-workspace-v1.xml", imports: []);
    protocol!(
        ws_source,
        "protocols/hyprland-workspace-image-capture-source-v1.xml",
        imports: [
            (
                crate::wayland::ext_protocols::source::ext_image_capture_source_v1,
                crate::wayland::ext_protocols::source::__interfaces::ext_image_capture_source_v1_interface,
                crate::wayland::ext_protocols::source::__interfaces::EXT_IMAGE_CAPTURE_SOURCE_V1_INTERFACE
            ),
            (
                crate::wayland::ext_protocols::workspace::ext_workspace_handle_v1,
                crate::wayland::ext_protocols::workspace::__interfaces::ext_workspace_handle_v1_interface,
                crate::wayland::ext_protocols::workspace::__interfaces::EXT_WORKSPACE_HANDLE_V1_INTERFACE
            ),
        ]
    );
}

/// The faces on screen, live: a child of this module, for its protocols.
#[path = "live.rs"]
mod live;

use ext_protocols::copy::ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1;
use ext_protocols::source::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use ext_protocols::ws_source::hyprland_workspace_image_capture_source_manager_v1::{self as ws_source, HyprlandWorkspaceImageCaptureSourceManagerV1};
use ext_protocols::copy::ext_image_copy_capture_manager_v1::Options as CopyOptions;
use ext_protocols::copy::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1;
use ext_protocols::copy::ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1;
use ext_protocols::workspace::ext_workspace_handle_v1::ExtWorkspaceHandleV1;
use ext_protocols::workspace::ext_workspace_manager_v1::ExtWorkspaceManagerV1;

/// A capture frame in flight: the compositor's two ways of handing over
/// pixels.
enum CaptureFrame {
    /// A region of the output (zwlr_screencopy): what is on screen there.
    Screencopy(ZwlrScreencopyFrameV1),
    /// One window's own surface (hyprland_toplevel_export).
    Toplevel(HyprlandToplevelExportFrameV1),
    /// A workspace's own scene (ext-image-copy-capture on one of
    /// Hyprland's workspace sources): what is on it, whether or not it
    /// is the one on screen, and without the overlay in it.
    Workspace(ExtImageCopyCaptureSessionV1, Option<ExtImageCopyCaptureFrameV1>),
}

impl CaptureFrame {
    fn copy(&self, buffer: &wl_buffer::WlBuffer) {
        match self {
            CaptureFrame::Screencopy(frame) => frame.copy(buffer),
            CaptureFrame::Toplevel(frame) => frame.copy(buffer, 1),
            // A session takes its buffer through `attach_buffer` instead.
            CaptureFrame::Workspace(..) => {}
        }
    }
    fn destroy(&self) {
        match self {
            CaptureFrame::Screencopy(frame) => frame.destroy(),
            CaptureFrame::Toplevel(frame) => frame.destroy(),
            CaptureFrame::Workspace(session, frame) => {
                if let Some(frame) = frame {
                    frame.destroy();
                }
                session.destroy();
            }
        }
    }
}

/// What a capture frame says, whichever protocol said it.
#[derive(Debug)]
enum FrameEvent {
    Buffer { format: WEnum<wl_shm::Format>, width: u32, height: u32, stride: u32 },
    BufferDone,
    /// An ext-image-copy-capture session has said its size and format:
    /// the buffer is the client's to make, and the frame to ask for.
    SessionReady { format: wl_shm::Format, width: u32, height: u32 },
    Flags { y_invert: bool },
    Ready,
    Failed,
    Damage,
    LinuxDmabuf,
}

/// A capture in flight.
struct PendingCapture {
    frame: CaptureFrame,
    /// (format, width, height, stride) from the `buffer` event.
    shm: Option<(wl_shm::Format, u32, u32, u32)>,
    y_invert: bool,
    copied: bool,
    buffer: Option<wl_buffer::WlBuffer>,
    /// The window's own pixels: nothing on screen is in them, so no
    /// bar to smear out either.
    toplevel: bool,
    /// The (pre-clipped) logical rect the ghost should draw at.
    rect: Rect,
    notify: UnixStream,
    tex_id: u64,
    started: Instant,
}

/// A window the storm has hidden in `special:storm`.
#[derive(Debug, Clone)]
struct SiloEntry {
    address: String,
    /// Workspace to restore to on open (name as Hyprland reports it).
    workspace: String,
    /// Capture rect (logical px) — where the ghost and the restored
    /// window live.
    rect: api::Rect,
    tex_id: u64,
    #[allow(dead_code)] // silo-age ordering lands with M4
    when: Instant,
}

/// What to do once the pending capture lands.
enum AfterCapture {
    /// Storm at screen center: the window liquefies into the bottom
    /// portal and is killed at the end. (SUPER+Q.)
    Close {
        address: String,
        class: String,
        workspace: String,
        rect: Rect,
        duration: Duration,
        effect: Option<String>,
    },
    /// Silo the window, storm it, keep it hidden (storm-minimize).
    Stash { address: String, workspace: String, duration: Duration },
    /// The drag cloth takes the window's place (see `begin_drag`).
    Drag { address: String, rect: Rect },
    /// The old view leaves the screen (see `begin_workspace`). With
    /// `source`, this capture is the destination's scene for an effect
    /// that needs it, and `source` is the old view's texture.
    Workspace {
        target: String,
        from: String,
        effect: String,
        source: Option<u64>,
        /// A move-and-follow on its first pass: the window that goes to
        /// the destination under the sheet, and its title (the sheet
        /// wears it, so the bar's title does not blink).
        moving: Option<(String, String)>,
    },
    /// Play a close effect over the window and leave it alone.
    Preview { effect: String, duration: Duration },
    /// A face's scene for a cube being raised (`CubePlan`).
    CubeFace { index: usize },
    /// A morph action: hide the windows, let the compositor move them,
    /// glide their captures to the new places, reveal them. One
    /// capture per window, in order.
    Morph(Box<MorphPlan>),
}

/// What to do when the running animation completes.
enum AnimAfter {
    /// Drop the silo record + capture texture (close and open flows —
    /// close kills under the sheet at the start, open moves the window
    /// back near the end; both leave only cleanup for the end).
    Drop { address: String, tex_id: u64 },
    /// A morph ends: reveal every window it hid, then drop the captures.
    Reveal { parts: Vec<(String, u64)> },
}

/// A cube being raised. Every face's scene is captured before the
/// first frame — the overlay is in a workspace capture whenever it is
/// opaque — and then the cube starts and the pointer is taken.
struct CubePlan {
    faces: Vec<Face>,
    /// The ring index of the workspace the cube is entered on.
    current: usize,
    drag: bool,
    /// Ring indexes still to capture, in order; `capturing` is the one
    /// in flight.
    todo: VecDeque<usize>,
    capturing: Option<usize>,
    notify: UnixStream,
}

/// A close asked for in cube space, working on one face. The face is a
/// capture — a picture — so the window's close is really dispatched at
/// once, by address, and unseen: the overlay is opaque, and the
/// workspace it is on is not on screen unless it is the view's. What
/// the hand sees is drawn here instead, into a texture the cube shows
/// in the capture's place: the effect on the face, then the surviving
/// windows gliding to the tiles the compositor reflowed them into.
///
/// What the face shows after is composed from what is in hand — the
/// face cannot be captured again while the overlay is opaque over it.
/// A survivor keeps its old pixels, fitted to its new tile (what the
/// compositor itself shows while an app redraws after a resize); the
/// closed window's tile, where nothing refilled it, is the compositor's
/// background colour. The real scene is what the cube lands on.
struct FaceClose {
    /// The face's workspace.
    ws: String,
    /// The window being closed.
    target: String,
    /// The workspace's windows as they were: their tiles are erased
    /// before the glide, and their pixels are what glides.
    before: Vec<WindowInfo>,
    /// The face as it was.
    base: wgpu::Texture,
    /// What the face shows meanwhile — and once this is over, for the
    /// reflow leaves the survivors where the compositor put them.
    scratch: wgpu::Texture,
    /// However long its effect runs, the face moves on after this.
    limit: Instant,
    stage: CloseStage,
}

enum CloseStage {
    /// The close effect, over the face as it was.
    Effect { anim: Box<dyn Animation>, started: Instant },
    /// `holes`: the face with every old tile erased to the compositor's
    /// background. Each survivor's old pixels glide `from` its old tile
    /// `to` its new one (buffer px).
    Reflow { t0: Instant, holes: wgpu::Texture, moves: Vec<Gliding> },
}

struct Gliding {
    crop: wgpu::Texture,
    from: [f32; 4],
    to: [f32; 4],
}

/// The glide from the old tiles to the reflowed ones.
const REFLOW_MS: f32 = 260.0;

impl FaceClose {
    /// This frame's image of the face, into `ops` (`full`: the whole
    /// buffer, buffer px). False when the stage is over.
    fn paint<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, full: [f32; 4], now: Instant) -> bool {
        match &mut self.stage {
            CloseStage::Effect { anim, started } => {
                ops.push(DrawOp::Texture { texture: &self.base, rect: full, alpha: 1.0 });
                anim.frame(ops, now.duration_since(*started)) && now < self.limit
            }
            CloseStage::Reflow { t0, holes, moves } => {
                let t = (now.duration_since(*t0).as_secs_f32() * 1000.0 / REFLOW_MS).min(1.0);
                let e = 1.0 - (1.0 - t).powi(3);
                ops.push(DrawOp::Texture { texture: holes, rect: full, alpha: 1.0 });
                for m in moves {
                    let rect = std::array::from_fn(|i| m.from[i] + (m.to[i] - m.from[i]) * e);
                    ops.push(DrawOp::Texture { texture: &m.crop, rect, alpha: 1.0 });
                }
                t < 1.0
            }
        }
    }
}

/// A rect in buffer px, as the overlay's ops take it.
fn rect_px(r: &Rect, scale: f32) -> [f32; 4] {
    [r.x as f32 * scale, r.y as f32 * scale, r.w as f32 * scale, r.h as f32 * scale]
}

/// The part of a rect that is on the output, buffer px — whole pixels,
/// and `None` when none of it is.
fn clip_px(r: &Rect, scale: f32, bw: u32, bh: u32) -> Option<[u32; 4]> {
    let x0 = ((r.x as f32) * scale).floor().max(0.0) as u32;
    let y0 = ((r.y as f32) * scale).floor().max(0.0) as u32;
    let x1 = (((r.x + r.w as i32) as f32) * scale).ceil().clamp(0.0, bw as f32) as u32;
    let y1 = (((r.y + r.h as i32) as f32) * scale).ceil().clamp(0.0, bh as f32) as u32;
    (x1 > x0 && y1 > y0).then(|| [x0, y0, x1 - x0, y1 - y0])
}

/// A move-and-follow in its holding stage. The sheet — a window of the
/// daemon's on the old workspace, showing the old view — goes up first;
/// once its first frame is presented the window leaves under it, and the
/// destination's scene is captured without the sheet in it (it is not
/// that workspace's window). The transition replaces the sheet when the
/// capture lands; `abandon_move_hold` is every other way out, and it
/// still switches.
struct MoveHold {
    target: String,
    from: String,
    effect: String,
    /// The window that moves.
    address: String,
    /// The old view's texture (capture A), and its rows for the sheet.
    old_tex: u64,
    /// The old view's rows for the sheet: the band between the bars,
    /// `old_w`×`old_h` buffer px, shown `sheet_y` logical px from the
    /// output's top.
    old_rows: Vec<u8>,
    old_w: i32,
    old_h: i32,
    sheet_y: i32,
    /// The sheet's frame was presented where it belongs.
    sheet_up: bool,
    /// How many times the sheet has been nudged toward its place.
    nudges: u32,
    /// The window has left under the sheet (at `moved_at`).
    moved: bool,
    moved_at: Instant,
    /// Slide or rotate has been decided.
    decided: bool,
    notify: UnixStream,
    deadline: Instant,
}

/// Per-session overlay state (also the sctk dispatch target).
pub(crate) struct OverlayState {
    registry_state: RegistryState,
    output_state: OutputState,
    shm: Shm,
    screencopy: Option<ZwlrScreencopyManagerV1>,
    /// Hyprland's toplevel export, when the compositor speaks it.
    toplevel_export: Option<HyprlandToplevelExportManagerV1>,
    /// The staging capture protocols, when the compositor speaks them:
    /// a workspace's own scene, whatever is on screen.
    ws_source_manager: Option<HyprlandWorkspaceImageCaptureSourceManagerV1>,
    copy_capture_manager: Option<ExtImageCopyCaptureManagerV1>,
    /// Kept alive: the handles are the list.
    #[allow(dead_code)]
    ext_workspace_manager: Option<ExtWorkspaceManagerV1>,
    /// Every workspace the compositor told us of, by display name.
    ext_workspaces: Vec<(ExtWorkspaceHandleV1, Option<String>)>,
    /// A move-and-follow in its holding stage (see `MoveHold`).
    move_hold: Option<MoveHold>,
    /// That stage's sheet: a window of the daemon's own, apart from the
    /// placeholders.
    sheet: Option<GhostWindow>,
    /// The interactive cube: its state while it is up, and a plan while
    /// its faces are being captured.
    cube: Option<SharedCube>,
    cube_plan: Option<CubePlan>,
    /// A close playing on a face, per face (`FaceClose`); empty unless
    /// a cube is up.
    face_closes: Vec<FaceClose>,
    /// When the hand's doings were last logged, while it drags: the
    /// journal is the only witness to a drag that does not turn.
    hand_log: Option<Instant>,
    /// The faces on screen, live (`live.rs`): a session a workspace.
    live: live::LiveFaces,
    /// Whether this cube's faces are kept live at all (`[cube] live`).
    live_enabled: bool,
    /// The dragged window, live (`live.rs`): while a drag is showing a
    /// cloth.
    drag_live: Option<live::LiveWindow>,
    /// The pointer, when the compositor offered a seat. It is listened
    /// to only while `pointer_held`: the overlay's input region is empty
    /// otherwise, so clicks fall through to the desktop.
    pointer: Option<WlPointer>,
    conn: Connection,
    /// The two input regions the overlay switches between: nothing at
    /// all, and the whole surface.
    region_none: Region,
    region_all: Option<Region>,
    pointer_held: bool,
    /// Where the pointer was at its last motion, surface px.
    pointer_last: Option<(f32, f32)>,
    /// Wheel notches since the pointer's last frame event.
    wheel: (f32, f32),
    /// What the capture session in flight has said of its buffer.
    capture_session_size: Option<(u32, u32)>,
    capture_session_format: Option<wl_shm::Format>,
    surface: wl_surface::WlSurface,
    /// Raw `wl_display` pointer for wgpu surface creation.
    display_ptr: *mut std::ffi::c_void,
    qh: QueueHandle<OverlayState>,

    gpu: Option<Gpu>,
    /// Layer-configure size in surface-local coordinates.
    width: u32,
    height: u32,
    /// Integer buffer scale (wl_surface.set_buffer_scale). Fractional
    /// scaling (viewporter) is future work; Brian's output is scale 1.
    scale: i32,

    /// The overlay's output (same one the layer surface lives on).
    output: Option<wl_output::WlOutput>,
    output_name: Option<String>,
    /// The overlay output's geometry in global layout coords.
    output_rect: Option<Rect>,

    anim: Option<Box<dyn Animation>>,
    anim_start: Instant,
    /// Client awaiting the "done" reply for the running animation.
    notify: Option<UnixStream>,

    /// SHM pool for screencopy captures (lazily created, reused).
    pool: Option<RawPool>,
    textures: HashMap<u64, TextureEntry>,
    next_tex_id: u64,
    pending: Option<PendingCapture>,

    /// Windows hidden in `special:storm` (ordered; last = newest).
    silo: Vec<SiloEntry>,
    /// Chain: capture just finished → silo + storm this window.
    after_capture: Option<AfterCapture>,
    /// Chain: animation just finished → drop the silo record + tex.
    after_anim: Option<AnimAfter>,
    /// The workspace the user is looking at (socket2 `workspace>>`
    /// events). The overlay is scoped: a storm bound to workspace X
    /// only draws while the view is on X.
    view_ws: Option<String>,
    /// The workspace the running storm belongs to (set when the anim
    /// starts, cleared when it ends).
    storm_ws: Option<String>,
    /// The storm's workspace has no windows left — closing a
    /// workspace's last window auto-switches the view, and the pour is
    /// the transition itself, so the overlay keeps playing through
    /// that specific switch.
    storm_ws_emptied: bool,
    /// The idle (transparent) frame failed to restore — retry every
    /// poll tick until it sticks. A frozen overlay (stale storm frame
    /// stuck on screen for minutes) is the alternative; never allow it.
    restore_pending: bool,
    /// Open flow: move the real window back at this moment (the ghost
    /// raster is ~complete by then, so the swap is seamless).
    pending_unhide: Option<(Instant, SiloEntry)>,
    /// Timing probe for the close/stash chain (debug).
    chain_started: Option<Instant>,

    layer_closed: bool,
    shutdown: bool,
    /// xdg_wm_base for the ghost placeholder toplevel.
    wm_base: Option<XdgWmBase>,
    /// xdg-decoration manager: ghosts request NoDecoration so the
    /// transparent placeholder draws no border.
    deco_mgr: Option<ZxdgDecorationManagerV1>,
    /// wl_compositor (stored so the ghost can create its surface). Not
    /// the desktop compositor — that is `compositor`, the adapter.
    wl_compositor: Option<CompositorState>,
    /// All ghost placeholders: the close chain's active ghost (the one
    /// non-resident) + residents holding emptied workspaces open.
    ghosts: Vec<GhostWindow>,
    /// The ghost-close chain: map ghost → wait tiled → kill target.
    close_chain: Option<CloseChain>,
    /// Set when wgpu init failed inside a configure callback, so
    /// `run_session` can abort the session cleanly.
    gpu_error: Option<String>,
    /// The one place the engine may talk to the compositor from. Chosen
    /// by `main`; everything here goes through the trait.
    compositor: Box<dyn Compositor>,
    /// The close list's previous pick, so `random` does not repeat it
    /// and `cycle` knows where it is.
    close_last: Option<usize>,
    /// The morph lists' previous picks: `[float, swap]`.
    morph_last: [Option<usize>; 2],
    /// The workspace list's previous pick.
    workspace_last: Option<usize>,
    /// When the last workspace transition began: a switch asked for
    /// while one is young gets no transition of its own (the scroll
    /// wheel asks many times a second).
    workspace_started: Option<Instant>,
    /// The running morph chain, if any (see `tick_morph_chain`).
    morph: Option<MorphChain>,
    /// The drag watch / chain (see `Drag`).
    drag: Drag,
    /// When the overlay last presented a frame; the loop never
    /// presents twice inside one frame interval (see `MIN_PRESENT`).
    last_present: Option<Instant>,
    /// Every window this daemon is hiding, and since when. The ledger
    /// behind the failsafe: nothing leaves it without a reveal, and
    /// `hidden_watchdog` reveals anything that outlives its action.
    hidden: Vec<(String, Instant)>,
}

/// What a morph asks the compositor to do with the hidden windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MorphAction {
    ToggleFloat,
    Swap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MorphPhase {
    Hide,
    Dispatch,
    /// Polling every window's rect until they all stop moving.
    Settle,
    /// The glide plays; the anim's end reveals.
    Anim,
}

/// One window of a morph chain: its capture at rect A (buffer px), and
/// what the settle poll has seen of its rect.
struct ChainPart {
    address: String,
    tex_id: u64,
    rect_a: [f32; 4],
    last_rect: Option<Rect>,
    stable: u8,
}

/// Morph chain state (see `execute_morph`).
struct MorphChain {
    parts: Vec<ChainPart>,
    /// With `Swap`, the first part swaps with the second.
    action: MorphAction,
    /// The config table this action picks its effect from.
    list: &'static str,
    duration: Duration,
    started: Instant,
    last: Instant,
    phase: MorphPhase,
    settle_since: Option<Instant>,
}

/// A morph as planned from the request: who moves, how, and — as the
/// captures land — what they looked like.
pub struct MorphPlan {
    /// The windows, target first. With `Swap`, exactly two.
    windows: Vec<crate::compositor::WindowInfo>,
    action: MorphAction,
    duration: Duration,
    list: &'static str,
    /// Captures so far: (address, tex id, rect in buffer px), in
    /// `windows` order.
    captured: Vec<(String, u64, [f32; 4])>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChainPhase {
    /// Waiting for the placeholder to map and tile.
    AwaitGhost,
    /// No placeholder: the target must be the focused window before any
    /// close goes out.
    AwaitFocus,
    /// The close is out; watching for the death.
    CloseSent,
}

/// Ghost-close chain state (see execute_close).
struct CloseChain {
    address: String,
    class: String,
    /// The target's post-split rect (for direction-based refocus).
    rect: Rect,
    started: Instant,
    /// Last compositor query (rate-limited to one per CHAIN_TICK).
    last: Instant,
    phase: ChainPhase,
    /// When the close was dispatched.
    close_at: Option<Instant>,
    /// One re-dispatch is allowed, for a first one the bridge may have
    /// dropped without a trace.
    resent: bool,
    /// The sheet's age when the hold began: while the target is still
    /// alive, the pour is paused where it was, not restarted.
    hold_elapsed: Option<Duration>,
    /// Since when the chain has been waiting for the target to be the
    /// focused window (no placeholder).
    focus_wait: Option<Instant>,
}

impl OverlayState {
    fn new(
        compositor: Box<dyn Compositor>,
        globals: &GlobalList,
        qh: &QueueHandle<Self>,
        surface: wl_surface::WlSurface,
        display_ptr: *mut std::ffi::c_void,
        conn: Connection,
        region_none: Region,
    ) -> Self {
        let shm = Shm::bind(globals, qh).expect("wl_shm unavailable");
        let wm_base = match globals.bind(qh, 1..=5, GhostWmData) {
            Ok(w) => Some(w),
            Err(e) => {
                log::warn!("xdg_wm_base unavailable: {e} — ghost placeholder disabled");
                None
            }
        };
        let deco_mgr = match globals.bind(qh, 1..=1, GhostDecoMgrData) {
            Ok(d) => Some(d),
            Err(e) => {
                log::warn!("xdg-decoration unavailable: {e} — ghosts will show borders");
                None
            }
        };
        let screencopy = match globals.bind(qh, 1..=3, CaptureManagerData) {
            Ok(m) => {
                log::info!("screencopy manager bound");
                Some(m)
            }
            Err(e) => {
                log::warn!("zwlr_screencopy_v1 unavailable: {e} — capture disabled");
                None
            }
        };
        let toplevel_export = match globals.bind(qh, 1..=1, CaptureManagerData) {
            Ok(m) => {
                log::info!("hyprland_toplevel_export_v1 bound — windows captured as themselves");
                Some(m)
            }
            Err(e) => {
                log::warn!("hyprland_toplevel_export_v1 unavailable: {e} — captures are screen copies");
                None
            }
        };
        // A workspace's own scene (ext-image-copy-capture over one of
        // Hyprland's workspace sources), for transitions that need the
        // destination before the switch.
        let ws_source_manager = globals.bind(qh, 1..=1, CaptureManagerData).ok();
        let copy_capture_manager = globals.bind(qh, 1..=1, CaptureManagerData).ok();
        let ext_workspace_manager: Option<ExtWorkspaceManagerV1> =
            globals.bind(qh, 1..=1, ExtWorkspaceData).ok();
        if let (Some(m), Some(_), Some(_)) = (&ext_workspace_manager, &ws_source_manager, &copy_capture_manager) {
            log::info!("ext workspace capture bound — a workspace's scene, on screen or not");
            m.commit();
        } else {
            log::info!("ext workspace capture unavailable — transitions have the old view only");
        }
        let view_ws = compositor.view_workspace().ok();
        Self {
            compositor,
            close_last: None,
            morph_last: [None; 2],
            workspace_last: None,
            workspace_started: None,
            morph: None,
            drag: Drag::Watch(None),
            hidden: Vec::new(),
            last_present: None,
            registry_state: RegistryState::new(globals),
            output_state: OutputState::new(globals, qh),
            shm,
            screencopy,
            toplevel_export,
            ws_source_manager,
            copy_capture_manager,
            ext_workspace_manager,
            ext_workspaces: Vec::new(),
            move_hold: None,
            sheet: None,
            cube: None,
            cube_plan: None,
            face_closes: Vec::new(),
            hand_log: None,
            live: live::LiveFaces::default(),
            live_enabled: false,
            drag_live: None,
            pointer: None,
            conn,
            region_none,
            region_all: None,
            pointer_held: false,
            pointer_last: None,
            wheel: (0.0, 0.0),
            capture_session_size: None,
            capture_session_format: None,
            surface,
            display_ptr,
            qh: qh.clone(),
            gpu: None,
            width: 0,
            height: 0,
            scale: 1,
            output: None,
            output_name: None,
            output_rect: None,
            anim: None,
            anim_start: Instant::now(),
            notify: None,
            pool: None,
            textures: HashMap::new(),
            next_tex_id: 1,
            pending: None,
            silo: Vec::new(),
            after_capture: None,
            after_anim: None,
            view_ws,
            storm_ws: None,
            storm_ws_emptied: false,
            restore_pending: false,
            pending_unhide: None,
            chain_started: None,
            wm_base,
            deco_mgr,
            wl_compositor: None,
            ghosts: Vec::new(),
            close_chain: None,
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

    /// The 1x1 transparent texture for animations that never capture
    /// (the lava pool ignores its texture binding).
    fn dummy_texture(&self) -> wgpu::Texture {
        self.gpu
            .as_ref()
            .expect("dummy texture requires gpu")
            .dummy_tex()
            .clone()
    }

    fn capture_deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|p| p.started + CAPTURE_TIMEOUT)
    }

    /// Should the running storm draw right now? The overlay is scoped
    /// to the storm's workspace: hidden while the user is looking
    /// elsewhere, visible when they return — and it keeps playing
    /// through the auto-switch that happens when the storm's workspace
    /// just emptied (closing its last window: the pour IS the
    /// transition). Anything unknown fails open (draw).
    fn storm_visible(&self) -> bool {
        match (&self.storm_ws, &self.view_ws) {
            (Some(sws), Some(vws)) => sws == vws || self.storm_ws_emptied,
            _ => true,
        }
    }

    /// View moved (socket2 `workspace>>NAME`). Re-evaluate whether the
    /// storm's workspace has emptied since — that check decides hidden
    /// vs keep-playing on the next rendered frame.
    fn on_view_change(&mut self, ws: String) {
        self.view_ws = Some(ws.clone());
        if self.storm_ws.is_some() {
            self.storm_ws_emptied = !self.compositor.workspace_has_real_windows(
                self.storm_ws.as_deref().unwrap_or_default(),
            );
            log::debug!(
                "view -> {}; storm ws {}, emptied={}",
                self.view_ws.as_deref().unwrap_or_default(),
                self.storm_ws.as_deref().unwrap_or_default(),
                self.storm_ws_emptied
            );
        }
        // Residents only matter while the view is on their workspace
        // (they exist to prevent the empty-workspace bounce). Once the
        // view is elsewhere, release them — the workspace becomes
        // truly empty and Hyprland cleans it up naturally. We own the
        // surfaces, so no bridge call is needed.
        loop {
            let Some(i) = self
                .ghosts
                .iter()
                .position(|g| g.resident && g.workspace.as_deref() != Some(ws.as_str()))
            else {
                break;
            };
            let mut g = self.ghosts.remove(i);
            log::info!("releasing resident ghost on {}", g.workspace.as_deref().unwrap_or("?"));
            g.destroy();
        }
    }

    /// Render whatever the active animation wants right now (transparent
    /// when idle). One commit per dirty frame, nothing else.
    fn render_current_frame(&mut self) -> Result<(), String> {
        if self.gpu.is_none() {
            return Err("overlay GPU not ready".into());
        }
        let (w, h) = self.buffer_size();
        // A close working on a face draws that face first, into its own
        // texture — before the cube's frame collects the faces to show.
        if !self.face_closes.is_empty() {
            self.paint_face_closes();
        }
        // The faces on screen, as they are now — and a dragged window
        // on its cloth.
        if self.cube.is_some() && self.live_enabled {
            self.live_tick();
        }
        if self.drag_live.is_some() {
            self.drag_live_tick();
        }
        let mut ops: Vec<DrawOp> = Vec::new();
        let visible = self.storm_visible();
        self.anim
            .as_mut()
            .map(|a| {
                if visible {
                    a.frame(&mut ops, self.anim_start.elapsed())
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if ops.is_empty() {
            ops.push(DrawOp::Clear(TRANSPARENT));
        }
        let n_ops = ops.len();
        let gpu = self.gpu.as_mut().expect("gpu presence checked above");
        self.last_present = Some(Instant::now());
        let r = match gpu.render(&ops) {
            Ok(()) => Ok(()),
            // Surface lost its swapchain (scale/size change): reconfigure
            // and try once more before giving up.
            Err(gpu::RenderError::Reconfigure) => {
                gpu.resize(w, h);
                gpu.render(&ops).map_err(|e| format!("render retry failed: {e:?}"))
            }
            Err(e) => Err(format!("render failed: {e:?}")),
        };
        if *FRAME_TRACE.get_or_init(|| std::env::var_os("HYPREFFECTSD_FRAME_TRACE").is_some()) {
            log::info!(
                "frame trace: anim={} visible={visible} ops={n_ops} elapsed={:?} storm_ws={:?} view_ws={:?} res={r:?}",
                self.anim.as_ref().map(|_| "some").unwrap_or("none"),
                self.anim_start.elapsed(),
                self.storm_ws,
                self.view_ws
            );
        }
        r
    }

    /// Start a new animation, superseding any running one (its waiting
    /// client is answered and released). On rejection the client is
    /// answered here.
    fn begin_anim(
        &mut self,
        anim: Box<dyn Animation>,
        notify: UnixStream,
    ) -> Result<(), String> {
        if self.anim.is_some() {
            // A superseded lifecycle chain still completes its tail:
            // un-hide an open, drop the record.
            self.run_pending_unhide();
            let storm_ws = self.storm_ws.clone();
            self.run_after_anim(storm_ws);
            // No blank in between: frame 0 below is the next thing on
            // screen, and every extra present is one more frame for
            // the compositor to release before the swapchain frees.
            let old = self.end_anim(false);
            if let Some(s) = old {
                api::respond(&s, &api::ok_response("superseded"));
            }
        }
        self.anim = Some(anim);
        self.anim_start = Instant::now();
        match self.render_current_frame() {
            Ok(()) => {
                self.notify = Some(notify);
                Ok(())
            }
            Err(e) => {
                self.anim = None;
                if self.render_current_frame().is_err() {
                    self.restore_pending = true;
                }
                api::respond(&notify, &api::err_response(&e));
                Err(e)
            }
        }
    }

    /// Cancel the animation, restore the transparent idle frame and
    /// return the client that was waiting for "done". Any lifecycle
    /// tail (unhide / silo cleanup) executes here.
    // -- ghost placeholder -------------------------------------------------

    /// xdg_surface.configure for a ghost: ack and attach the
    /// transparent buffer (the pool memory is kernel-zeroed).
    pub(crate) fn ghost_configure(&mut self, xdg: &XdgSurface, serial: u32, qh: &QueueHandle<Self>) {
        if self.sheet.as_ref().is_some_and(|s| &s.xdg == xdg) {
            self.sheet_configure(serial, qh);
            return;
        }
        let Some(g) = self.ghosts.iter_mut().find(|g| &g.xdg == xdg) else { return };
        g.configure(serial, &self.shm, qh);
        if g.mapped {
            log::debug!("ghost mapped ({}x{})", g.width.max(320), g.height.max(320));
        }
    }

    pub(crate) fn ghost_resize(&mut self, toplevel: &XdgToplevel, width: i32, height: i32) {
        // The sheet is its own size: the capture's.
        if self.sheet.as_ref().is_some_and(|s| &s.toplevel == toplevel) {
            return;
        }
        if let Some(g) = self.ghosts.iter_mut().find(|g| &g.toplevel == toplevel) {
            g.width = width;
            g.height = height;
        }
    }

    pub(crate) fn ghost_closed(&mut self, toplevel: &XdgToplevel) {
        if self.sheet.as_ref().is_some_and(|s| &s.toplevel == toplevel) {
            self.sheet = None;
            self.abandon_move_hold("the compositor closed it");
            return;
        }
        // Tear our side down fully so the surface cannot linger.
        if let Some(i) = self.ghosts.iter().position(|g| &g.toplevel == toplevel) {
            let mut g = self.ghosts.remove(i);
            log::warn!(
                "ghost on {} was closed by the compositor",
                g.workspace.as_deref().unwrap_or("?")
            );
            g.destroy();
        }
    }

    /// Map the ghost placeholder next to the dying target.
    fn map_ghost(&mut self, qh: &QueueHandle<Self>) -> Result<(), String> {
        let Some(wm) = self.wm_base.as_ref() else {
            return Err("xdg_wm_base not bound".into());
        };
        let Some(comp) = self.wl_compositor.as_ref() else {
            return Err("wl_compositor not bound".into());
        };
        let g = GhostWindow::map(comp, wm, self.deco_mgr.as_ref(), qh, GHOST_APP_ID)
            .map_err(|e| format!("ghost map: {e}"))?;
        self.ghosts.push(g);
        Ok(())
    }

    /// Tear the ACTIVE (non-resident) ghost down (unmap + release the
    /// tile).
    fn destroy_ghost(&mut self) {
        if let Some(i) = self.ghosts.iter().position(|g| !g.resident) {
            let mut g = self.ghosts.remove(i);
            g.destroy();
        }
    }

    /// Advance the close chain. Three phases, one compositor query per
    /// tick, nothing blocking:
    ///
    /// 1. `AwaitGhost` — the placeholder maps and tiles (≥300 ms: its
    ///    split animates the target into a new tile, and closes issued
    ///    mid-layout-animation silently no-op — observed 0/3 landings at
    ///    ~120 ms). Then focus is handed back to the target and the close
    ///    goes out. If the ghost never tiles, or the handoff fails and it
    ///    is torn down, the chain degrades to `AwaitFocus`.
    /// 2. `AwaitFocus` — no ghost. THE CRITICAL STEP: the compositor's
    ///    close acts on the FOCUSED window (verified empirically — a
    ///    fired close with the ghost focused killed the ghost instead,
    ///    releasing the tile and bouncing the view). So the target must
    ///    be the focused window — checked by class on a fresh query —
    ///    before anything is dispatched. If it is not within the grace
    ///    period, the storm is cancelled; a neighbour is never closed.
    /// 3. `CloseSent` — the close is out and the usual 200 ms wait saw the
    ///    window still alive. The chain watches, one query per tick, and
    ///    the pour is PAUSED where it was meanwhile. On its death Hyprland
    ///    refocuses within the workspace — the ghost is the only candidate
    ///    and takes focus — the view never moves, and the pour resumes.
    ///    Slow closers get a grace period: an emulator stopping a game
    ///    takes seconds, and the old 2 × 200 ms blocking wait read that as
    ///    "survived", cancelled the effect and queued a second close into
    ///    the app (rpcs3, twice, Dec 30). One re-dispatch covers a first
    ///    one the bridge may have dropped. Windows that die within the
    ///    usual wait never reach this phase — their close is exactly what
    ///    it was before.
    fn tick_close_chain(&mut self) {
        // While the target lingers, the pour stays paused where it was:
        // re-pin time on every tick, before the query rate limit below.
        if let Some(held) = self
            .close_chain
            .as_ref()
            .filter(|c| c.phase == ChainPhase::CloseSent)
            .and_then(|c| c.hold_elapsed)
        {
            self.anim_start = Instant::now() - held;
        }
        let Some(chain) = self.close_chain.as_mut() else { return };
        if chain.last.elapsed() < CHAIN_TICK {
            return;
        }
        chain.last = Instant::now();
        let address = chain.address.clone();
        let class = chain.class.clone();
        let target_rect = chain.rect;
        let age = chain.started.elapsed();
        let phase = chain.phase;
        let focus_wait = chain.focus_wait.map(|t| t.elapsed());

        // -- 3. the close is out: watch for the death ----------------------
        if phase == ChainPhase::CloseSent {
            let Some(close_at) = self.close_chain.as_ref().and_then(|c| c.close_at) else {
                return;
            };
            if self.compositor.window_by_address(&address).is_err() {
                self.finish_close_chain();
                return;
            }
            let waited = close_at.elapsed();
            if waited >= CHAIN_CLOSE_GRACE {
                log::error!(
                    "close: {address} still present {} ms after the close; cancelling storm",
                    waited.as_millis()
                );
                self.cancel_close_chain(format!("could not close {address}"));
                return;
            }
            if !self.close_chain.as_ref().is_some_and(|c| c.resent)
                && waited >= CHAIN_RESEND
            {
                log::warn!(
                    "close: no answer from {address} {} ms after the close; dispatching again",
                    waited.as_millis()
                );
                let _ = self.compositor.close_window(&address);
                if let Some(c) = self.close_chain.as_mut() {
                    c.resent = true;
                }
            }
            return;
        }

        // The settle wait is for the ghost's split animating the target
        // into its new tile; a chain that never had a ghost has no layout
        // animation to wait out.
        if age < CHAIN_SETTLE && phase == ChainPhase::AwaitGhost {
            return;
        }

        // -- 1. with a ghost: wait for it to tile, hand focus back ----------
        if phase == ChainPhase::AwaitGhost {
            let mapped = self.ghosts.iter().any(|g| !g.resident && g.mapped);
            let storm_ws = self.storm_ws.clone();
            let resident_addrs: Vec<String> = self
                .ghosts
                .iter()
                .filter(|g| g.resident)
                .filter_map(|g| g.address.clone())
                .collect();
            let ghost_on_ws = if mapped {
                self.compositor.newest_window_by_class(GHOST_APP_ID).filter(|w| {
                    !resident_addrs.contains(&w.address)
                        && Some(&w.workspace) == storm_ws.as_ref()
                })
            } else {
                None
            };
            if let Some(w) = ghost_on_ws {
                if let Some(g) = self
                    .ghosts
                    .iter_mut()
                    .find(|g| !g.resident && g.mapped)
                {
                    g.address = Some(w.address.clone());
                }
                log::info!("close: ghost {} holds the tile; vanishing target", w.address);
                // Hand focus BACK to the target — it is adjacent by
                // construction (the ghost split its tile) — and verify the
                // handoff before killing anything.
                let dir = direction_between(&w.rect, &target_rect);
                let _ = self.compositor.focus_direction(&dir);
                if self.target_is_focused(&class) {
                    self.dispatch_close(&address);
                    return;
                }
                log::warn!("close: could not refocus target; destroying ghost");
                self.destroy_ghost();
                self.enter_await_focus();
                return;
            }
            if age > CHAIN_GHOST_GIVE_UP {
                log::warn!("close: ghost never tiled; closing under the sheet without it");
                self.destroy_ghost();
                self.enter_await_focus();
            }
            return;
        }

        // -- 2. no ghost: the target must be focused, then close ------------
        if self.target_is_focused(&class) {
            self.dispatch_close(&address);
            return;
        }
        if focus_wait.is_some_and(|w| w >= CHAIN_FOCUS_GRACE) {
            log::error!(
                "close: {address} is not the focused window {} ms after the placeholder went away; cancelling storm — nothing unverified gets closed",
                focus_wait.map(|w| w.as_millis()).unwrap_or(0)
            );
            self.cancel_close_chain(format!("could not focus {address} to close it"));
        }
    }

    /// Is the target — by class — the focused window right now? A fresh
    /// query every time: this is the gate every close dispatch passes
    /// through, because the compositor's close acts on focus.
    fn target_is_focused(&self, class: &str) -> bool {
        self.compositor
            .focused_window()
            .map(|f| f.class == class)
            .unwrap_or(false)
    }

    /// Dispatch the close. The usual wait (10 × 20 ms, blocking — safe,
    /// the sheet covers the window) is the whole story for a window that
    /// dies on time; one that is still there after it moves the chain to
    /// watching, with the pour paused where it is.
    fn dispatch_close(&mut self, address: &str) {
        let _ = self.compositor.close_window(address);
        if wait_for_window(self.compositor.as_ref(), address, None) {
            self.finish_close_chain();
            return;
        }
        log::warn!(
            "close: {address} still present 200 ms after the close; pausing the pour and watching"
        );
        if let Some(c) = self.close_chain.as_mut() {
            c.phase = ChainPhase::CloseSent;
            c.close_at = Some(Instant::now());
            c.hold_elapsed = Some(self.anim_start.elapsed());
            c.last = Instant::now();
        }
    }

    /// No placeholder to refocus against any more: verify focus on the
    /// target directly on the next ticks.
    fn enter_await_focus(&mut self) {
        if let Some(c) = self.close_chain.as_mut() {
            c.phase = ChainPhase::AwaitFocus;
            c.focus_wait = Some(Instant::now());
            c.last = Instant::now();
        }
    }

    /// The target is dead. Aftercare: make sure the view is on the storm's
    /// workspace (the refocus fallback bounces on empty — rare now that
    /// the ghost takes focus, but verified anyway), then the chain is done.
    fn finish_close_chain(&mut self) {
        let storm_ws = self.storm_ws.clone();
        if let Some(ws) = &storm_ws
            && self.compositor.view_workspace().ok().as_deref() != Some(ws.as_str())
        {
            for _ in 0..3 {
                let _ = self.compositor.focus_workspace(ws);
                std::thread::sleep(Duration::from_millis(30));
                if self.compositor.view_workspace().ok().as_deref() == Some(ws.as_str()) {
                    break;
                }
            }
        }
        self.close_chain = None;
    }

    /// The close could not happen (or not verifiably): the storm is
    /// cancelled and the client told. The window stays put.
    fn cancel_close_chain(&mut self, why: String) {
        self.close_chain = None;
        let notify = self.stop_anim();
        if let Some(s) = notify {
            api::respond(&s, &api::err_response(&why));
        }
    }

    fn stop_anim(&mut self) -> Option<UnixStream> {
        self.end_anim(true)
    }

    /// End the animation and run its tail, drawing the idle frame
    /// unless `clear` is false — for a supersede, where the caller
    /// draws the next frame itself and a blank nobody would see is one
    // more present for the swapchain to absorb.
    fn end_anim(&mut self, clear: bool) -> Option<UnixStream> {
        self.anim = None;
        // Whatever showed it, the cloth is gone: so is its live window.
        self.drag_live_end();
        // A cube that was up is over, however it ended: the pointer goes
        // back before anything else is drawn.
        if self.cube.is_some() {
            self.cube = None;
            // Their closes are already real: what they were drawing was
            // the picture of them. Their live sessions go with them.
            self.face_closes.clear();
            self.live.clear();
            log::info!("cube: down");
        }
        if self.pointer_held {
            self.set_pointer_grab(false);
        }
        let storm_ws = self.storm_ws.take();
        self.storm_ws_emptied = false;
        self.run_pending_unhide();
        // A morph ends by revealing the window it hid. That has to land
        // before the overlay clears, or the desktop flashes through the
        // gap between the glide's last frame and the real window.
        if matches!(self.after_anim, Some(AnimAfter::Reveal { .. })) {
            self.run_after_anim(storm_ws.clone());
        }
        if clear && self.gpu.is_some() {
            match self.render_current_frame() {
                Ok(()) => self.restore_pending = false,
                // Swapchain Timeout under burst load: keep the overlay's
                // converge-to-transparent promise by retrying every tick
                // (the compositor needs a few vsyncs to release buffers).
                Err(e) => {
                    log::error!("restoring idle frame failed ({e}); retrying each tick");
                    self.restore_pending = true;
                }
            }
        }
        self.run_after_anim(storm_ws);
        self.notify.take()
    }

    // -- capture ----------------------------------------------------------

    /// Begin capturing `rect` (or the focused window) into a texture.
    /// Takes ownership of the client stream until the capture completes;
    /// on rejection the client is answered here.
    fn begin_capture(&mut self, rect: Option<Rect>, notify: UnixStream) -> Result<(), String> {
        // A cube up would be in the capture: it comes down first.
        if self.cube.is_some() {
            drop(self.stop_anim());
        }
        let reject = |notify: &UnixStream, e: String| -> Result<(), String> {
            api::respond(notify, &api::err_response(&e));
            Err(e)
        };
        let Some(manager) = self.screencopy.as_ref() else {
            return reject(&notify, "screencopy unavailable on this compositor".into());
        };
        let Some(output) = self.output.clone() else {
            return reject(&notify, "no output to capture".into());
        };
        if self.pending.is_some() {
            api::respond(&notify, &api::err_response("busy: capture already in progress"));
            return Ok(());
        }
        if self.gpu.is_none() {
            return reject(&notify, "overlay GPU not ready".into());
        }

        let requested = match rect {
            Some(r) => r,
            None => match self.compositor.focused_window().map(|w| w.rect) {
                Ok(r) => r,
                Err(e) => return reject(&notify, e),
            },
        };
        let Some(bounds) = self.output_rect else {
            return reject(&notify, "unknown output geometry".into());
        };
        let Some(clipped) = requested.intersect(&bounds) else {
            return reject(&notify, format!("rect {requested:?} is outside output {bounds:?}"));
        };

        let tex_id = self.next_tex_id;
        self.next_tex_id += 1;
        let frame = manager.capture_output_region(
            0, // overlay_cursor: keep the cursor out of captures
            &output,
            clipped.x,
            clipped.y,
            clipped.w as i32,
            clipped.h as i32,
            &self.qh,
            CaptureFrameData,
        );
        log::info!("capturing tex#{tex_id} rect {clipped:?}");
        self.pending = Some(PendingCapture {
            frame: CaptureFrame::Screencopy(frame),
            shm: None,
            y_invert: false,
            copied: false,
            buffer: None,
            toplevel: false,
            rect: clipped,
            notify,
            tex_id,
            started: Instant::now(),
        });
        Ok(())
    }

    /// Begin capturing one window's own surface (`rect` is where the
    /// window is, for the record). Not a screen copy: a window in
    /// motion comes out sharp, and nothing covering it is in the image.
    fn begin_toplevel_capture(&mut self, address: &str, rect: Rect, notify: UnixStream) -> Result<(), String> {
        let reject = |notify: &UnixStream, e: String| -> Result<(), String> {
            api::respond(notify, &api::err_response(&e));
            Err(e)
        };
        let Some(manager) = self.toplevel_export.as_ref() else {
            return reject(&notify, "toplevel export unavailable on this compositor".into());
        };
        if self.pending.is_some() {
            api::respond(&notify, &api::err_response("busy: capture already in progress"));
            return Ok(());
        }
        if self.gpu.is_none() {
            return reject(&notify, "overlay GPU not ready".into());
        }
        // The protocol takes Hyprland's own view handle: the low 32 bits
        // of the window's address (ViewQuery.cpp: `handle`).
        let handle = u64::from_str_radix(address.trim_start_matches("0x"), 16)
            .ok()
            .map(|a| (a & 0xFFFF_FFFF) as u32)
            .filter(|h| *h != 0)
            .ok_or_else(|| format!("{address:?} is not a window address"))?;
        let tex_id = self.next_tex_id;
        self.next_tex_id += 1;
        let frame = manager.capture_toplevel(0, handle, &self.qh, CaptureFrameData);
        log::info!("capturing tex#{tex_id}: the toplevel {address} at {rect:?}");
        self.pending = Some(PendingCapture {
            frame: CaptureFrame::Toplevel(frame),
            shm: None,
            y_invert: false,
            copied: false,
            buffer: None,
            toplevel: true,
            rect,
            notify,
            tex_id,
            started: Instant::now(),
        });
        Ok(())
    }

    /// Begin capturing a workspace's own scene — its windows on their
    /// background, as the compositor would show it, whether or not it
    /// is on screen, and with nothing of the overlay in it. `name` is
    /// the compositor's display name for it (`"3"`, `"special:…"`).
    fn begin_workspace_capture(&mut self, name: &str, notify: UnixStream) -> Result<(), String> {
        // A cube up would be in the capture: it comes down first.
        if self.cube.is_some() {
            drop(self.stop_anim());
        }
        let reject = |notify: &UnixStream, e: String| -> Result<(), String> {
            api::respond(notify, &api::err_response(&e));
            Err(e)
        };
        let (Some(source_manager), Some(copy_manager)) = (self.ws_source_manager.as_ref(), self.copy_capture_manager.as_ref()) else {
            return reject(&notify, "workspace capture unavailable on this compositor".into());
        };
        if self.pending.is_some() {
            // An error, not an answered Ok: callers read Ok as "this
            // capture is pending now" and chain onto it.
            return reject(&notify, "busy: capture already in progress".into());
        }
        if self.gpu.is_none() {
            return reject(&notify, "overlay GPU not ready".into());
        }
        let Some((handle, _)) = self.ext_workspaces.iter().find(|(_, n)| n.as_deref() == Some(name)) else {
            return reject(&notify, format!("no workspace named {name:?} to capture"));
        };
        let tex_id = self.next_tex_id;
        self.next_tex_id += 1;
        self.capture_session_size = None;
        self.capture_session_format = None;
        // "everything": the windows on the workspace's own background.
        let source = source_manager.create_source(handle, ws_source::CaptureMode::Everything, &self.qh, CaptureManagerData);
        let session = copy_manager.create_session(&source, CopyOptions::empty(), &self.qh, CaptureFrameData);
        log::info!("capturing tex#{tex_id}: workspace {name}");
        self.pending = Some(PendingCapture {
            frame: CaptureFrame::Workspace(session, None),
            shm: None,
            y_invert: false,
            copied: false,
            buffer: None,
            toplevel: true,
            rect: self.output_rect.unwrap_or(Rect { x: 0, y: 0, w: 0, h: 0 }),
            notify,
            tex_id,
            started: Instant::now(),
        });
        Ok(())
    }

    /// Capture frame events land here (via CaptureFrameData).
    fn on_capture_event(&mut self, event: FrameEvent, qh: &QueueHandle<Self>) {
        let Some(pending) = self.pending.as_mut() else { return };
        match event {
            FrameEvent::Buffer { format, width, height, stride } => {
                match format.into_result() {
                    Ok(format) => pending.shm = Some((format, width, height, stride)),
                    Err(e) => log::warn!("capture announced unknown shm format: {e}"),
                }
            }
            FrameEvent::BufferDone => {
                let Some((format, width, height, stride)) = pending.shm else {
                    self.fail_capture("compositor offered no wl_shm buffer format");
                    return;
                };
                if pending.copied {
                    return;
                }
                if let Err(e) = self.copy_capture(format, width, height, stride, qh) {
                    self.fail_capture(&format!("copy setup failed: {e}"));
                }
            }
            FrameEvent::Flags { y_invert } => {
                pending.y_invert = y_invert;
            }
            FrameEvent::Ready => {
                if let Err(e) = self.finish_capture(qh) {
                    self.fail_capture(&format!("upload failed: {e}"));
                }
            }
            FrameEvent::Failed => {
                self.fail_capture("compositor reported capture failure");
            }
            FrameEvent::SessionReady { format, width, height } => {
                if pending.copied {
                    return;
                }
                if let Err(e) = self.copy_session(format, width, height, qh) {
                    self.fail_capture(&format!("copy setup failed: {e}"));
                }
            }
            // Plain copies: damage is irrelevant; dmabuf is announced
            // and we use shm.
            FrameEvent::Damage | FrameEvent::LinuxDmabuf => {}
        }
    }

    /// An ext-image-copy-capture session is ready: make the buffer it
    /// asked for, hand it over, and ask for the frame.
    fn copy_session(&mut self, format: wl_shm::Format, width: u32, height: u32, qh: &QueueHandle<Self>) -> Result<(), String> {
        if width == 0 || height == 0 {
            return Err("session announced an empty buffer".into());
        }
        let stride = width * 4;
        let pool_len = (stride * height) as usize;
        if self.pool.is_none() {
            let pool = RawPool::new(pool_len.max(1024 * 1024), &self.shm).map_err(|e| format!("pool: {e}"))?;
            self.pool = Some(pool);
        }
        self.pool
            .as_mut()
            .expect("pool present")
            .resize(pool_len)
            .map_err(|e| format!("pool resize: {e}"))?;
        let pool = self.pool.as_mut().expect("pool present");
        let buffer = pool.create_buffer(0, width as i32, height as i32, stride as i32, format, CaptureBufferData, qh);
        let pending = self.pending.as_mut().ok_or("no capture pending")?;
        let CaptureFrame::Workspace(session, frame_slot) = &mut pending.frame else {
            return Err("not a workspace capture".into());
        };
        let frame = session.create_frame(qh, CaptureFrameData);
        frame.attach_buffer(&buffer);
        frame.damage_buffer(0, 0, width as i32, height as i32);
        frame.capture();
        *frame_slot = Some(frame);
        pending.buffer = Some(buffer);
        pending.shm = Some((format, width, height, stride));
        pending.copied = true;
        Ok(())
    }

    /// BufferDone: allocate the buffer the compositor asked for and copy.
    fn copy_capture(
        &mut self,
        format: wl_shm::Format,
        width: u32,
        height: u32,
        stride: u32,
        qh: &QueueHandle<Self>,
    ) -> Result<(), String> {
        // Pool setup, direct field access (must not hold `pending`).
        let pool_len = (stride * height) as usize;
        if self.pool.is_none() {
            let pool = RawPool::new(pool_len.max(1024 * 1024), &self.shm)
                .map_err(|e| format!("pool: {e}"))?;
            self.pool = Some(pool);
        }
        self.pool
            .as_mut()
            .expect("pool present")
            .resize(pool_len)
            .map_err(|e| format!("pool resize: {e}"))?;

        // `self.pending` and `self.pool` are disjoint fields.
        let Some(pending) = self.pending.as_mut() else { return Ok(()) };
        if pending.copied {
            return Ok(());
        }
        let pool = self.pool.as_mut().expect("pool present");
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            format,
            CaptureBufferData,
            qh,
        );
        pending.frame.copy(&buffer);
        pending.buffer = Some(buffer);
        pending.copied = true;
        Ok(())
    }

    /// Ready: read the SHM pixels, upload, store, answer the client.
    fn finish_capture(&mut self, qh: &QueueHandle<Self>) -> Result<(), String> {
        let Some(mut pending) = self.pending.take() else { return Ok(()) };
        let Some((format, width, height, stride)) = pending.shm else {
            return Err("no shm format announced".into());
        };
        let _ = format; // both Argb8888/Xrgb8888 are byte-compatible with Bgra8Unorm
        if !pending.copied {
            return Err("ready before copy".into());
        }

        // Gather tight BGRA rows, honoring stride and y_invert. The
        // screencopy buffer is XRGB (alpha byte is garbage) — force it
        // opaque or every texture-driven alpha term dies.
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        {
            let Some(pool) = self.pool.as_mut() else {
                return Err("capture pool missing".into());
            };
            let mmap = pool.mmap();
            let src: &[u8] = &mmap[..(stride * height) as usize];
            for row in 0..height as usize {
                let src_row = if pending.y_invert { height as usize - 1 - row } else { row };
                let from = src_row * stride as usize;
                let to = row * width as usize * 4;
                pixels[to..to + width as usize * 4]
                    .copy_from_slice(&src[from..from + width as usize * 4]);
                for px in pixels[to..to + width as usize * 4].chunks_exact_mut(4) {
                    px[3] = 0xff;
                }
            }
        }

        // Strips a bar covers hold the bar's pixels, not the window's:
        // fill them from the nearest row the window does show. (A
        // toplevel capture has no screen in it; nothing to fill.)
        if !pending.toplevel {
            let output = self.output_rect.unwrap_or(pending.rect);
            if let Ok(bars) = self.compositor.bars(&output) {
                smear_bars(&mut pixels, width, height, pending.rect, self.scale, &bars);
            }
        }
        let texture = {
            let gpu = self.gpu.as_mut().ok_or("overlay GPU not ready")?;
            gpu.upload_texture(width, height, &pixels)
        };
        log::info!(
            "captured tex#{} {}x{} (y_invert={})",
            pending.tex_id,
            width,
            height,
            pending.y_invert
        );
        let entry = TextureEntry {
            tex: Capture { texture, size: [width, height] },
            rect: pending.rect,
        };
        self.textures.insert(pending.tex_id, entry);
        if let Some(t0) = self.chain_started {
            log::debug!("chain: capture landed {} ms in", t0.elapsed().as_millis());
        }

        // A lifecycle chain (close/stash) takes the capture from here;
        // the client's `done` comes at the end of the storm instead.
        let chained = self.after_capture.take();
        match chained {
            Some(AfterCapture::Close {
                address,
                class,
                workspace,
                rect,
                duration,
                effect,
            }) => {
                if let Err(e) =
                    self.execute_close(&pending, address, class, workspace, rect, duration, effect, qh)
                {
                    log::warn!("close chain failed: {e}");
                }
            }
            Some(AfterCapture::Stash { address, workspace, duration }) => {
                if let Err(e) = self.execute_stash(&pending, address, workspace, duration) {
                    log::warn!("stash chain failed: {e}");
                }
            }
            Some(AfterCapture::Preview { effect, duration }) => {
                if let Err(e) = self.execute_preview(&pending, &effect, duration) {
                    log::warn!("preview rejected: {e}");
                }
            }
            Some(AfterCapture::Morph(mut plan)) => {
                let scale = self.scale as f32;
                let rect_px = [
                    pending.rect.x as f32 * scale,
                    pending.rect.y as f32 * scale,
                    pending.rect.w as f32 * scale,
                    pending.rect.h as f32 * scale,
                ];
                let index = plan.captured.len();
                plan.captured.push((plan.windows[index].address.clone(), pending.tex_id, rect_px));
                if plan.captured.len() < plan.windows.len() {
                    // The next window's capture; the ones that landed
                    // stay in the plan.
                    let next = plan.windows[plan.captured.len()].clone();
                    let stream = pending.notify.try_clone().map_err(|e| format!("notify clone: {e}"))?;
                    self.after_capture = None;
                    // Only a capture really in flight may carry the
                    // plan on; a rejected one has answered the client.
                    let started = self.begin_capture(Some(next.rect), stream).is_ok() && self.pending.is_some();
                    if started {
                        self.after_capture = Some(AfterCapture::Morph(plan));
                    } else {
                        log::warn!("morph: the next capture did not start; dropping the ones that landed");
                        for (_, tex_id, _) in &plan.captured {
                            self.textures.remove(tex_id);
                        }
                    }
                } else if let Err(e) = self.execute_morph(&pending, *plan) {
                    log::warn!("morph rejected: {e}");
                }
            }
            Some(AfterCapture::Drag { address, rect }) => {
                if let Err(e) = self.begin_drag(&pending, &address, rect) {
                    log::info!("drag: {e}");
                    self.textures.remove(&pending.tex_id);
                    self.drag = Drag::Watch(None);
                }
            }
            Some(AfterCapture::Workspace { target, from, effect, source, moving }) => {
                if let Err(e) = self.begin_workspace(&pending, &target, &from, &effect, source, moving) {
                    log::warn!("workspace: {e}");
                    self.textures.remove(&pending.tex_id);
                    // A sheet put up for the move comes down: the view
                    // is about to switch the plain way.
                    self.drop_sheet();
                    // A routed switch switches, whatever became of its
                    // transition.
                    if let Err(e2) = self.compositor.focus_workspace(&target) {
                        api::respond(&pending.notify, &api::err_response(&e2));
                    } else {
                        api::respond(&pending.notify, &api::ok_response("switched"));
                    }
                }
            }
            Some(AfterCapture::CubeFace { index }) => {
                if let Some(mut plan) = self.cube_plan.take() {
                    let scene = self.textures.get(&pending.tex_id).map(|e| e.tex.texture.clone());
                    // The record goes now: the face holds the texture.
                    self.textures.remove(&pending.tex_id);
                    plan.capturing = None;
                    match scene {
                        Some(tex) => {
                            if let Some(face) = plan.faces.get_mut(index) {
                                face.texture = Some(tex);
                            }
                            self.cube_next(plan);
                        }
                        None => {
                            log::warn!("cube: face {} captured, and its texture is gone", index);
                            api::respond(&plan.notify, &api::err_response("a face's capture is gone"));
                        }
                    }
                }
            }
            None => {
                api::respond(&pending.notify,
                    &api::captured_response(pending.tex_id, [width, height], &pending.rect));
            }
        }
        pending.frame.destroy();
        if let Some(b) = pending.buffer.take() {
            b.destroy();
        }
        Ok(())
    }

    /// Abort the pending capture, answering the waiting client.
    fn fail_capture(&mut self, why: &str) {
        let Some(mut pending) = self.pending.take() else { return };
        log::warn!("capture tex#{} failed: {why}", pending.tex_id);
        api::respond(&pending.notify, &api::err_response(&format!("capture failed: {why}")));
        pending.frame.destroy();
        if let Some(b) = pending.buffer.take() {
            b.destroy();
        }
        self.after_capture = None;
        // A cube being raised: the face in flight stays blank and the
        // rest are captured, or the cube starts with what it has.
        if let Some(mut plan) = self.cube_plan.take() {
            if let Some(index) = plan.capturing.take() {
                log::info!("cube: face {} has no scene; it stays blank", plan.faces[index].ws);
            }
            self.cube_next(plan);
        }
        // A move-and-follow's sheet, waiting on this capture: abandoned,
        // and the view still follows the window.
        if self.move_hold.is_some() {
            self.abandon_move_hold("the destination's scene did not capture");
        }
    }

    // -- lifecycle chains (close / stash / open) --------------------------

    /// Execute the action queued for the moment an animation ends.
    /// `storm_ws` is the workspace the storm played on (captured before
    /// stop_anim cleared it) — if that workspace now holds no real
    /// window, the ghost STAYS as a resident: the workspace never
    /// empties, so Hyprland never bounces the view to a previous one
    /// (close must never change the workspace). The resident is
    /// released the moment a window opens there again.
    fn run_after_anim(&mut self, storm_ws: Option<String>) {
        let Some(after) = self.after_anim.take() else { return };
        match after {
            AnimAfter::Reveal { parts } => {
                for (address, tex_id) in &parts {
                    self.reveal_hidden(address);
                    self.textures.remove(tex_id);
                }
            }
            AnimAfter::Drop { address, tex_id } => {
                log::info!("lifecycle: dropped {address} from storm");
                self.textures.remove(&tex_id);
                self.silo.retain(|s| s.address != address);
                // Resident decision for the active ghost.
                let idx = self.ghosts.iter().position(|g| !g.resident);
                if let Some(i) = idx {
                    let keep = match &storm_ws {
                        Some(ws) => {
                            self.ghosts[i].workspace = Some(ws.clone());
                            self.ghosts[i].mapped
                                && !self.compositor.workspace_has_real_windows(ws)
                        }
                        None => false,
                    };
                    if keep {
                        self.ghosts[i].resident = true;
                        log::info!(
                            "ghost resident on {} — workspace held open",
                            storm_ws.as_deref().unwrap_or("?")
                        );
                    } else {
                        let mut g = self.ghosts.remove(i);
                        g.destroy();
                    }
                }
            }
        }
    }

    /// Release any resident ghost holding `ws` open (a window just
    /// opened there, or the workspace went away).
    fn release_resident(&mut self, ws: &str) {
        let Some(i) = self
            .ghosts
            .iter()
            .position(|g| g.resident && g.workspace.as_deref() == Some(ws))
        else {
            return;
        };
        let mut g = self.ghosts.remove(i);
        log::info!("releasing resident ghost on {ws}");
        g.destroy();
    }

    /// Open flow: the ghost raster is complete — swap the real window
    /// back in underneath.
    fn run_pending_unhide(&mut self) {
        let due = self
            .pending_unhide
            .as_ref()
            .is_some_and(|(when, _)| *when <= Instant::now());
        if !due {
            return;
        }
        let Some((_, entry)) = self.pending_unhide.take() else { return };
        // The bridge can drop a move silently — verify the window
        // landed back on its workspace, retrying. On total failure the
        // window is stranded in the silo (another `hypreffectsd open` can
        // still retrieve it), so log loudly and carry on.
        let mut back = false;
        for _ in 0..3 {
            if self.compositor.move_window(&entry.address, &entry.workspace).is_ok()
                && wait_for_window(self.compositor.as_ref(), &entry.address, Some(&entry.workspace))
            {
                back = true;
                break;
            }
            log::warn!("unhide move for {} did not land; retrying", entry.address);
        }
        if !back {
            log::warn!("unhide {} failed; window stranded in the silo", entry.address);
        }
    }

    /// SUPER+Q: the drain portal opens at the bottom of the screen and
    /// the window — as cloth — is sucked into it. Called from
    /// finish_capture with the pending capture taken out. The client is
    /// answered here on any rejection.
    ///
    /// Ordering is the whole trick: the cloth's FIRST frame is
    /// presented before anything else — at rest the cloth sheet is a
    /// pixel-identical copy of the window — and only then does the
    /// window die underneath it. Closing immediately (rather than
    /// teleporting to the silo and killing at the storm's end) is what
    /// makes the vanish RELIABLE: the compositor's Lua bridge sometimes
    /// answers `ok` while silently dropping a `window.move`, and a
    /// flaked teleport leaves the original fully tiled right next to
    /// the pouring cloth — exactly the "the original window stays"
    /// bug. Close is verified against a fresh clients query, with a
    /// retry, and the storm is cancelled if the window survives — it
    /// is never poured while visible. The close fade and the tile
    /// reflow both play underneath the opaque sheet, so the layout is
    /// already healed wherever the drain reveals it.
    fn execute_close(
        &mut self,
        pending: &PendingCapture,
        address: String,
        class: String,
        workspace: String,
        rect: Rect,
        duration: Duration,
        effect: Option<String>,
        qh: &QueueHandle<Self>,
    ) -> Result<(), String> {
        let texture = match self.textures.get(&pending.tex_id) {
            Some(e) => e.tex.texture.clone(),
            None => {
                let e = "capture tex missing";
                api::respond(&pending.notify, &api::err_response(e));
                return Err(e.into());
            }
        };
        let scale = self.scale as f32;
        let rect_px = [
            pending.rect.x as f32 * scale,
            pending.rect.y as f32 * scale,
            pending.rect.w as f32 * scale,
            pending.rect.h as f32 * scale,
        ];
        let buffer = self.buffer_size();
        let buffer_px = [buffer.0 as f32, buffer.1 as f32];
        // Where the pointer is, for the effects that start there.
        let pointer = self.compositor.pointer().map(|[x, y]| [x * scale, y * scale]);
        let subject = crate::anim::effect::Subject {
            rect: rect_px,
            buffer: buffer_px,
            fullscreen: false,
            pointer,
            scale,
        };
        let anim = crate::anim::close_effect(texture, subject, duration, effect.as_deref());
        // 1. Cloth at rest on the overlay (begin_anim answers the
        //    client itself on failure; the window is untouched).
        match self.begin_anim(anim, pending.notify.try_clone().map_err(|e| format!("notify clone: {e}"))?) {
            Ok(()) => {}
            Err(e) => return Err(e),
        }
        // The storm is scoped to the target window's workspace: hidden
        // if the view goes elsewhere (and re-shown when it returns) —
        // unless that workspace has emptied, in which case the view's
        // auto-switch is part of the close and the pour keeps playing.
        self.storm_ws = Some(workspace);
        self.storm_ws_emptied = false;
        // 2. Hold the tile: map the ghost while the identical sheet
        //    covers the target (dwindle splits the focused tile, so it
        //    lands inside the old rect — invisible), then the chain
        //    kills the target and the ghost inherits the exact
        //    footprint: nothing reflows until the storm ends. Any
        //    failure falls back to the proven kill-under-sheet.
        // 2b. No placeholder available (xdg_wm_base missing): the chain
        // closes under the sheet without one — the target still has to
        // be the focused window, checked on the chain's own ticks.
        let phase = if self.map_ghost(qh).is_ok() {
            ChainPhase::AwaitGhost
        } else {
            log::warn!("close: ghost unavailable; closing under the sheet without it");
            ChainPhase::AwaitFocus
        };
        self.close_chain = Some(CloseChain {
            address: address.clone(),
            class,
            rect,
            started: Instant::now(),
            last: Instant::now(),
            phase,
            close_at: None,
            resent: false,
            hold_elapsed: None,
            focus_wait: (phase == ChainPhase::AwaitFocus).then(Instant::now),
        });
        self.after_anim = Some(AnimAfter::Drop { address: address.clone(), tex_id: pending.tex_id });
        Ok(())
    }

    /// Reveal a window this daemon hid, and take it off the ledger.
    /// An address not on the ledger was never hidden — nothing to do,
    /// whatever a chain's record says about it.
    fn reveal_hidden(&mut self, address: &str) {
        if !self.hidden.iter().any(|(a, _)| a == address) {
            return;
        }
        if let Err(e) = self.compositor.reveal_window(address) {
            log::error!("reveal {address}: {e} — it stays on the ledger for the watchdog");
            return;
        }
        let was = self.hidden.len();
        self.hidden.retain(|(a, _)| a != address);
        if self.hidden.len() != was {
            log::info!("morph: revealed {address}");
        }
    }

    /// Morph: capture every window → sheets → hide → dispatch → settle
    /// → glide → reveal. The sheets (the captures at rect A) go up
    /// first, exactly as a close does; the chain then runs on its own
    /// ticks.
    fn execute_morph(&mut self, pending: &PendingCapture, plan: MorphPlan) -> Result<(), String> {
        let mut chain_parts = Vec::new();
        for ((_, tex_id, rect_a), window) in plan.captured.iter().zip(&plan.windows) {
            chain_parts.push(ChainPart {
                address: window.address.clone(),
                tex_id: *tex_id,
                rect_a: *rect_a,
                last_rect: None,
                stable: 0,
            });
        }
        // The sheets hold rect A until the glide replaces them. Their
        // own duration is only a backstop: longer than the whole chain.
        let mut parts = Vec::new();
        for i in draw_order(chain_parts.len()) {
            let Some(texture) = self.textures.get(&chain_parts[i].tex_id).map(|e| e.tex.texture.clone()) else {
                let e = "capture tex missing";
                api::respond(&pending.notify, &api::err_response(e));
                return Err(e.into());
            };
            parts.push(Part { texture, from: chain_parts[i].rect_a, to: chain_parts[i].rect_a });
        }
        let hold = plan.duration + MORPH_SETTLE_MAX + HIDE_GRACE;
        let sheet = Box::new(SheetAnim { parts, duration: hold });
        let notify = pending.notify.try_clone().map_err(|e| format!("notify clone: {e}"))?;
        self.begin_anim(sheet, notify)?;
        // The storm is scoped to the target window's workspace, as a
        // close's is: hidden if the view goes elsewhere.
        self.storm_ws = Some(plan.windows[0].workspace.clone());
        self.storm_ws_emptied = false;
        self.morph = Some(MorphChain {
            parts: chain_parts,
            action: plan.action,
            list: plan.list,
            duration: plan.duration,
            started: Instant::now(),
            last: Instant::now(),
            phase: MorphPhase::Hide,
            settle_since: None,
        });
        Ok(())
    }

    /// Advance the morph chain, one compositor query per tick. Every
    /// exit that can leave a window hidden goes through `reveal_hidden`
    /// or leaves the window on the ledger for the watchdog.
    fn tick_morph_chain(&mut self) {
        // Copy what the tick needs out of the chain, so `self` can be
        // mutated freely below (hides, dispatches, anim changes).
        let (phase, settle_since, chain_started, addresses): (MorphPhase, Option<Instant>, Instant, Vec<String>) = {
            let Some(chain) = self.morph.as_mut() else { return };
            if chain.last.elapsed() < MORPH_TICK {
                return;
            }
            chain.last = Instant::now();
            (
                chain.phase,
                chain.settle_since,
                chain.started,
                chain.parts.iter().map(|p| p.address.clone()).collect(),
            )
        };

        match phase {
            MorphPhase::Hide => {
                // One window per tick: each hide is a compositor round
                // trip, and a still sheet covers every window meanwhile.
                let next = self
                    .morph
                    .as_ref()
                    .expect("chain present")
                    .parts
                    .iter()
                    .enumerate()
                    .find(|(_, p)| !self.hidden.iter().any(|(a, _)| *a == p.address))
                    .map(|(i, _)| i);
                let Some(index) = next else {
                    self.morph.as_mut().expect("chain present").phase = MorphPhase::Dispatch;
                    return;
                };
                let address = self.morph.as_ref().expect("chain present").parts[index].address.clone();
                match self.compositor.hide_window(&address) {
                    Ok(()) => {
                        self.hidden.push((address.clone(), Instant::now()));
                        log::info!("morph: hid {address}");
                    }
                    Err(e) => {
                        log::warn!("morph: could not hide {address}: {e}");
                        self.cancel_morph(format!("could not hide {address}: {e}"));
                    }
                }
            }
            MorphPhase::Dispatch => {
                let action = self.morph.as_ref().expect("chain present").action.clone();
                let result = match (&action, addresses.first(), addresses.get(1)) {
                    (MorphAction::ToggleFloat, Some(a), _) => self.compositor.toggle_float(a),
                    (MorphAction::Swap, Some(a), Some(b)) => self.compositor.swap_windows(a, b),
                    _ => Err("a swap needs two windows".into()),
                };
                match result {
                    Ok(()) => {
                        log::info!("morph: dispatched {action:?} on {}; waiting for the rects to settle", addresses.join(", "));
                        let c = self.morph.as_mut().expect("chain present");
                        c.phase = MorphPhase::Settle;
                        c.settle_since = Some(Instant::now());
                    }
                    Err(e) => {
                        log::warn!("morph: {action:?} on {} failed: {e}", addresses.join(", "));
                        self.cancel_morph(format!("{action:?}: {e}"));
                    }
                }
            }
            MorphPhase::Settle => {
                let since = settle_since.unwrap_or(chain_started);
                let n_parts = self.morph.as_ref().map_or(0, |c| c.parts.len());
                let mut all_settled = true;
                for i in 0..n_parts {
                    let address = self.morph.as_ref().expect("chain present").parts[i].address.clone();
                    match self.compositor.window_by_address(&address) {
                        Err(_) => {
                            // Gone — closed under the sheet. Nothing to reveal
                            // for it; the others still get theirs.
                            log::warn!("morph: {address} vanished while hidden");
                            self.hidden.retain(|(a, _)| a != &address);
                            let gone = self.morph.as_mut().expect("chain present").parts.remove(i);
                            self.textures.remove(&gone.tex_id);
                            // Its sheet stays up with the others' until
                            // the glide replaces them; a frame of it
                            // more is not worth a redraw here.
                            if self.morph.as_ref().is_some_and(|c| c.parts.is_empty()) {
                                self.morph = None;
                                self.after_anim = None;
                                let notify = self.stop_anim();
                                if let Some(s) = notify {
                                    api::respond(&s, &api::ok_response("vanished"));
                                }
                            }
                            return;
                        }
                        Ok(w) => {
                            let c = &mut self.morph.as_mut().expect("chain present").parts[i];
                            if c.last_rect == Some(w.rect) {
                                c.stable += 1;
                            } else {
                                c.stable = 0;
                            }
                            c.last_rect = Some(w.rect);
                            if c.stable < MORPH_STABLE_POLLS {
                                all_settled = false;
                            }
                        }
                    }
                }
                if all_settled || since.elapsed() >= MORPH_SETTLE_MAX {
                    let parts: Vec<(String, u64, [f32; 4], Rect)> = self
                        .morph
                        .as_ref()
                        .expect("chain present")
                        .parts
                        .iter()
                        .map(|p| (p.address.clone(), p.tex_id, p.rect_a, p.last_rect.unwrap_or(Rect { x: 0, y: 0, w: 0, h: 0 })))
                        .collect();
                    let list = self.morph.as_ref().expect("chain present").list;
                    let duration = self.morph.as_ref().expect("chain present").duration;
                    self.morph.as_mut().expect("chain present").phase = MorphPhase::Anim;
                    self.start_glide(parts, duration, list);
                }
            }
            MorphPhase::Anim => {}
        }
    }

    /// The glide: every capture from rect A to rect B over the
    /// duration, revealing at its end.
    fn start_glide(&mut self, parts: Vec<(String, u64, [f32; 4], Rect)>, duration: Duration, list: &'static str) {
        let chain_age = self.morph.as_ref().map(|c| c.started.elapsed());
        let scale = self.scale as f32;
        let mut anim_parts = Vec::new();
        let mut after = Vec::new();
        let mut log_parts = Vec::new();
        for i in draw_order(parts.len()) {
            let (address, tex_id, from, rect_b) = &parts[i];
            let Some(texture) = self.textures.get(tex_id).map(|e| e.tex.texture.clone()) else {
                self.cancel_morph("capture tex missing".into());
                return;
            };
            let to = [
                rect_b.x as f32 * scale,
                rect_b.y as f32 * scale,
                rect_b.w as f32 * scale,
                rect_b.h as f32 * scale,
            ];
            log_parts.push(format!("{address} {from:?} -> {to:?}"));
            anim_parts.push(Part { texture, from: *from, to });
            after.push((address.clone(), *tex_id));
        }
        let Some(notify) = self.notify.take() else {
            log::warn!("morph: the sheet ended before the glide could start (chain ran {:#?} in)", chain_age);
            self.cancel_morph("the sheet ended before the glide could start".into());
            return;
        };
        // Which morph effect: the action's list decides, as a close's
        // does — and like a close, it remembers its last pick.
        let slot = usize::from(list != "float");
        let effect = pick_morph_effect(list, self.morph_last[slot]);
        log::info!(
            "morph: {} over {} ms: {}",
            effect.name, duration.as_millis(), log_parts.join("; ")
        );
        self.morph_last[slot] = Some(effect.index);
        self.after_anim = None;
        // The glide is the same storm as its sheet: same workspace.
        // begin_anim clears it along with the sheet; this puts it back.
        let storm_ws = self.storm_ws.clone();
        let buffer = [self.buffer_size().0 as f32, self.buffer_size().1 as f32];
        let anim = Box::new(MorphAnim::new(anim_parts, buffer, duration, effect.effect));
        if let Err(e) = self.begin_anim(anim, notify) {
            self.cancel_morph(format!("glide rejected: {e}"));
            return;
        }
        self.storm_ws = storm_ws;
        self.after_anim = Some(AnimAfter::Reveal { parts: after });
        // The chain is over: the glide's end reveals. Left in place, the
        // record held the drag watch down for good after the first morph
        // (and kept the loop waking at the chain's beat forever).
        self.morph = None;
    }

    /// The chain cannot go on: reveal whatever it hid, clear the
    /// overlay, tell the client.
    fn cancel_morph(&mut self, why: String) {
        let addresses: Vec<String> = self.morph.take().map(|c| c.parts.into_iter().map(|p| p.address).collect()).unwrap_or_default();
        for a in &addresses {
            self.reveal_hidden(a);
        }
        self.after_anim = None;
        let notify = self.stop_anim();
        if let Some(s) = notify {
            api::respond(&s, &api::err_response(&why));
        }
    }

    /// The failsafe's failsafe: a window hidden longer than any action
    /// takes gets revealed, whatever the chain thinks it is doing.
    fn hidden_watchdog(&mut self) {
        let dragged: Option<String> = match &self.drag {
            Drag::Following { address, .. } => Some(address.clone()),
            _ => None,
        };
        let overdue: Vec<String> = self
            .hidden
            .iter()
            .filter(|(a, since)| {
                Some(a) != dragged.as_ref() && since.elapsed() > HIDE_GRACE + MORPH_SETTLE_MAX + Duration::from_secs(1)
            })
            .map(|(a, _)| a.clone())
            .collect();
        for a in overdue {
            log::error!("watchdog: {a} has been hidden too long; revealing");
            if self.morph.as_ref().is_some_and(|c| c.parts.iter().any(|p| p.address == a)) {
                self.morph = None;
                self.after_anim = None;
                let notify = self.stop_anim();
                if let Some(s) = notify {
                    api::respond(&s, &api::err_response("the morph stalled; window revealed"));
                }
            }
            self.reveal_hidden(&a);
        }
    }

    /// The drag watch: a focused window that moves with the pointer on
    /// it is being dragged — capture it where it is now.
    fn tick_drag_watch(&mut self) {
        if !matches!(self.drag, Drag::Watch(_)) {
            return;
        }
        // Stood down while anything else runs: a capture, a chain, an
        // animation (our own included).
        if self.anim.is_some() || self.pending.is_some() || self.morph.is_some() || self.close_chain.is_some() {
            self.drag = Drag::Watch(None);
            return;
        }
        let due = match &self.drag {
            Drag::Watch(Some(w)) => w.last.elapsed() >= w.poll,
            _ => true,
        };
        if !due {
            return;
        }
        let win = match self.compositor.poll_focused_window() {
            Ok(Some(w)) => w,
            Ok(None) => {
                self.drag = Drag::Watch(None);
                return;
            }
            Err(e) => {
                log::debug!("drag watch: {e}");
                self.drag = Drag::Watch(None);
                return;
            }
        };
        let now = Instant::now();
        if crate::ghost::is_ours(&win.class) || self.hidden.iter().any(|(a, _)| *a == win.address) {
            self.drag = Drag::Watch(None);
            return;
        }
        let poll = if win.floating { DRAG_POLL } else { DRAG_POLL_TILED };
        // Checked at the top: this is a `Watch`.
        let mut watch = None;
        if let Drag::Watch(seen) = std::mem::replace(&mut self.drag, Drag::Watch(None)) {
            watch = seen.filter(|w| w.address == win.address);
        }
        let Some(mut w) = watch else {
            self.drag = Drag::Watch(Some(DragWatch {
                address: win.address,
                rect: win.rect,
                floating: win.floating,
                moving: 0,
                poll,
                last: now,
            }));
            return;
        };
        w.last = now;
        w.floating = win.floating;
        w.poll = poll;
        // Position only: a resize is not a drag.
        let moved = w.rect.x != win.rect.x || w.rect.y != win.rect.y;
        w.rect = win.rect;
        // Only a floating window moves under a hand — a tiled one
        // floats first, and that is an event of its own.
        if !moved || !win.floating {
            w.moving = 0;
            self.drag = Drag::Watch(Some(w));
            return;
        }
        // The pointer has to be on the window: a drag is a hand on it.
        let on = self.compositor.pointer().is_some_and(|[px, py]| {
            px >= win.rect.x as f32 && px < (win.rect.x + win.rect.w as i32) as f32 && py >= win.rect.y as f32 && py < (win.rect.y + win.rect.h as i32) as f32
        });
        w.moving = if on { w.moving.saturating_add(1) } else { 0 };
        if w.moving < DRAG_MOVING_POLLS {
            self.drag = Drag::Watch(Some(w));
            return;
        }
        // One overlay: a window dragged off this output is not ours.
        if let Some(bounds) = self.output_rect && win.rect.intersect(&bounds).is_none() {
            self.drag = Drag::Watch(Some(w));
            return;
        }
        let (address, rect) = (win.address.clone(), win.rect);
        log::info!("drag: {} moving under the pointer; capturing", win.class);
        match UnixStream::pair() {
            Ok((notify, _)) => {
                let started = self.begin_toplevel_capture(&address, rect, notify).is_ok() && self.pending.is_some();
                if started {
                    self.after_capture = Some(AfterCapture::Drag { address, rect });
                    self.drag = Drag::Capturing;
                } else {
                    self.drag = Drag::Watch(None);
                }
            }
            Err(e) => log::warn!("drag: no answer socket: {e}"),
        }
    }

    /// The capture landed. The sheet takes the window's place, the
    /// window hides, and from here the chain feeds the sheet the
    /// window's place each frame. `held` keeps the animation's answer
    /// socket open — nobody reads it.
    fn begin_drag(&mut self, pending: &PendingCapture, address: &str, trigger: Rect) -> Result<(), String> {
        let capture = self.textures.get(&pending.tex_id).map(|e| e.tex.clone()).ok_or("capture tex missing")?;
        let texture = capture.texture.clone();
        let win = self
            .compositor
            .poll_focused_window()
            .ok()
            .flatten()
            .filter(|w| w.address == address)
            .or_else(|| self.compositor.window_by_address(address).ok())
            .ok_or("the window is gone")?;
        // It stopped moving while the capture ran: a click, not a drag.
        if win.rect.x == trigger.x && win.rect.y == trigger.y {
            return Err("the window stopped; nothing to follow".into());
        }
        if self.anim.is_some() || self.morph.is_some() || self.close_chain.is_some() {
            return Err("something else is running".into());
        }
        let cfg = crate::config::Config::load().unwrap_or_else(|e| {
            log::warn!("config: {e}; using the defaults");
            crate::config::Config::default()
        });
        let list = crate::config::Config::effective_list(&cfg.drag, crate::anim::drag::DRAG_EFFECTS);
        if !list.iter().any(|e| e == "cloth") {
            return Err("the [drag] list has no cloth".into());
        }
        let c = cfg.cloth;
        let params = MovementParams {
            strength: c.strength,
            flutter: c.flutter,
            shading: c.shading,
            variation: c.variation,
            shine: c.shine,
            gravity: c.gravity,
        };
        let box_ = WinBox { x: win.rect.x as f64, y: win.rect.y as f64, w: win.rect.w as f64, h: win.rect.h as f64 };
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.subsec_nanos() as u64) ^ d.as_secs().wrapping_mul(0x9E37_79B9_7F4A_7C15))
            .unwrap_or(0);
        let mut cloth = DragCloth::begin(params, seed, box_);
        cloth.set_settle(Duration::from_millis(c.settle_ms));
        let cloth: SharedCloth = std::rc::Rc::new(std::cell::RefCell::new(cloth));
        let (bw, bh) = self.buffer_size();
        let bars = self.sheet_bars();
        // The cloth's picture is the window as it is now, if the
        // compositor will keep it coming (`live.rs`): a texture of the
        // window's own, seeded with the capture, that its live frames
        // are written into. A video keeps playing on the cloth.
        let picture: Picture = Rc::new(RefCell::new(texture));
        if c.live {
            self.drag_live_begin(address, &capture, picture.clone());
        }
        let anim = Box::new(DragAnim::new(
            picture,
            cloth.clone(),
            c.shading,
            c.shine,
            self.scale as f32,
            [bw as f32, bh as f32],
            bars,
        ));
        let (notify, held) = UnixStream::pair().map_err(|e| format!("answer socket: {e}"))?;
        let grab = self
            .compositor
            .pointer()
            .map(|[px, py]| [px - win.rect.x as f32, py - win.rect.y as f32])
            .unwrap_or([f32::NAN; 2]);
        self.begin_anim(anim, notify)?;
        self.storm_ws = Some(win.workspace.clone());
        self.storm_ws_emptied = false;
        // Hide the real window; the sheet stands in for it.
        match self.compositor.hide_window(address) {
            Ok(()) => self.hidden.push((address.to_string(), Instant::now())),
            Err(e) => {
                let _ = self.stop_anim();
                return Err(format!("could not hide {address}: {e}"));
            }
        }
        log::info!(
            "drag: cloth on {address} ({}) at {:?}, settle {} ms",
            win.class, win.rect, c.settle_ms
        );
        self.drag = Drag::Following { address: address.to_string(), tex_id: pending.tex_id, cloth, grab, _held: held };
        Ok(())
    }

    /// The bars the drag sheet stays under, up to two, in buffer pixels.
    fn sheet_bars(&self) -> [[f32; 4]; 2] {
        let mut out = [[0.0; 4]; 2];
        let Some(output) = self.output_rect else { return out };
        let Ok(bars) = self.compositor.bars(&output) else { return out };
        let s = self.scale as f32;
        for (slot, bar) in out.iter_mut().zip(bars) {
            *slot = [bar.x as f32 * s, bar.y as f32 * s, bar.w as f32 * s, bar.h as f32 * s];
        }
        out
    }

    /// Following: the sheet is told where the window is; when the
    /// window goes away, changes size, or the sheet is flat, the drag
    /// ends and the window comes back.
    fn tick_drag_follow(&mut self) {
        let (address, cloth, grab) = match &self.drag {
            Drag::Following { address, cloth, grab, .. } => (address.clone(), cloth.clone(), *grab),
            _ => return,
        };
        // The chain owns the window while this runs: the ledger's clock
        // restarts every tick, so the watchdog times from the end.
        if let Some(entry) = self.hidden.iter_mut().find(|(a, _)| *a == address) {
            entry.1 = Instant::now();
        }
        if self.anim.is_none() {
            self.end_drag("the sheet ended");
            return;
        }
        let win = match self.compositor.poll_focused_window() {
            Ok(Some(w)) if w.address == address => w,
            Ok(_) | Err(_) => match self.compositor.window_by_address(&address) {
                Ok(w) => w,
                Err(_) => {
                    self.end_drag("the window is gone");
                    return;
                }
            },
        };
        if let Some(bounds) = self.output_rect && win.rect.intersect(&bounds).is_none() {
            self.end_drag("the window left this output");
            return;
        }
        // A window that was tiled before the grab goes back to its tile
        // when the button comes up: the drag is over.
        if !win.floating {
            self.end_drag("tiled again — released");
            return;
        }
        // While the button is held, the window keeps the pointer at one
        // offset from its corner. The pointer leaving that offset is the
        // release — whatever the compositor has or has not done since.
        if let Some([px, py]) = self.compositor.pointer() {
            let off = px - win.rect.x as f32 - grab[0];
            let off_y = py - win.rect.y as f32 - grab[1];
            if off.abs() > DRAG_RELEASE_PX as f32 || off_y.abs() > DRAG_RELEASE_PX as f32 {
                self.end_drag("released — the pointer left its grab point");
                return;
            }
        }
        let box_ = WinBox { x: win.rect.x as f64, y: win.rect.y as f64, w: win.rect.w as f64, h: win.rect.h as f64 };
        let mut cloth = cloth.borrow_mut();
        let was = cloth.window();
        if (win.rect.w as f64 - was.w).abs() > 0.5 || (win.rect.h as f64 - was.h).abs() > 0.5 {
            // A resize under way: the sheet stretches with the window (the
            // capture cannot be retaken while the window hides).
            log::info!("drag: {} resized to {}×{}; the sheet follows", win.class, win.rect.w, win.rect.h);
        }
        if cloth.finished() {
            // The sheet went flat and stayed; the drag may not be over
            // (a hand can hold still). Begin again from flat at the
            // window's place, so motion resumes without a capture.
            let (params, settle) = (cloth.params(), cloth.settle());
            *cloth = DragCloth::begin(params, 0, box_);
            cloth.set_settle(settle);
        }
        let quiet = cloth.quiet();
        cloth.update_movement(box_);
        drop(cloth);
        // Flat, and nothing for a while: call it released, in case the
        // pointer never moves again.
        if quiet > DRAG_HOLD_SECS {
            self.end_drag("flat and still — released");
        }
    }

    /// The drag ends: the window comes back under the sheet's last
    /// frame, then the overlay clears.
    fn end_drag(&mut self, why: &str) {
        self.drag_live_end();
        if let Drag::Following { address, tex_id, .. } = std::mem::replace(&mut self.drag, Drag::Watch(None)) {
            log::info!("drag: {why}: {address}");
            self.after_anim = Some(AnimAfter::Reveal { parts: vec![(address, tex_id)] });
            drop(self.stop_anim());
        }
    }

    /// The capture of the view has landed: it goes up as a sheet, the
    /// switch happens under it, and the sheet leaves the screen.
    #[allow(clippy::too_many_arguments)]
    fn begin_workspace(
        &mut self,
        pending: &PendingCapture,
        target: &str,
        from: &str,
        effect: &str,
        source: Option<u64>,
        moving: Option<(String, String)>,
    ) -> Result<(), String> {
        let texture = self
            .textures
            .get(&pending.tex_id)
            .map(|e| e.tex.texture.clone())
            .ok_or("capture tex missing")?;
        // A move-and-follow, first pass: the old view goes up as a sheet
        // — a window of the daemon's on the old workspace, showing it,
        // window in it — and the chain waits for the sheet's first frame
        // (`sheet_presented` → `continue_move_hold`). Then the window
        // leaves under the sheet: the reflow it leaves behind is never on
        // screen, the old workspace never empties (no bounce), and the
        // destination's capture cannot see the sheet (it is not that
        // workspace's window).
        if let (Some((address, title)), None) = (moving, source) {
            let Some((_, width, height, stride)) = pending.shm else {
                return Err("the old view's rows are gone".into());
            };
            // The sheet is the band between the bars, not the whole
            // output: a floating window is fitted into the work area
            // (DefaultFloatingAlgorithm, `new_float_force_onscreen`), so
            // a full-height one lands a bar's height too high; sized to
            // the band, the fit is a no-op and it lands exactly.
            let (top, bottom) = self.bar_band().unwrap_or((0, (height / self.scale as u32) as i32));
            let (y0, y1) = ((top * self.scale).max(0) as u32, (bottom * self.scale).clamp(0, height as i32) as u32);
            let Some(old_rows) = self.capture_rows(width, stride, y0, y1) else {
                return Err("the old view's rows are gone".into());
            };
            let notify = pending.notify.try_clone().map_err(|e| format!("notify clone: {e}"))?;
            self.move_hold = Some(MoveHold {
                target: target.to_string(),
                from: from.to_string(),
                effect: effect.to_string(),
                address,
                old_tex: pending.tex_id,
                old_rows,
                old_w: width as i32,
                old_h: (y1 - y0) as i32,
                sheet_y: top,
                sheet_up: false,
                nudges: 0,
                moved: false,
                moved_at: Instant::now(),
                decided: false,
                notify,
                deadline: Instant::now() + HOLD_TIMEOUT,
            });
            log::info!("workspace: {from} → {target} with a window: sheet going up over tex#{}", pending.tex_id);
            self.map_sheet(&title)?;
            return Ok(());
        }
        let notify = pending.notify.try_clone().map_err(|e| format!("notify clone: {e}"))?;
        self.begin_workspace_from(texture, pending.tex_id, target, from, effect, source, notify)
    }

    /// Start the transition over `texture` (`tex_id`: the capture it came
    /// from; its record goes when the animation ends), with the old view
    /// in `source` when a second capture came between.
    #[allow(clippy::too_many_arguments)]
    fn begin_workspace_from(
        &mut self,
        texture: wgpu::Texture,
        tex_id: u64,
        target: &str,
        from: &str,
        effect: &str,
        source: Option<u64>,
        notify: UnixStream,
    ) -> Result<(), String> {
        let (bw, bh) = self.buffer_size();
        let rect = [0.0, 0.0, bw as f32, bh as f32];
        // The direction, where the target says it; else learned after
        // the switch.
        let dir = Arc::new(AtomicI32::new(workspace_direction(target, from, None)));
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.subsec_nanos() as u64) ^ d.as_secs().wrapping_mul(0x9E37_79B9_7F4A_7C15))
            .unwrap_or(1);

        // A rotation needs the destination before the switch: a second
        // capture, of that workspace's own scene. The first capture (the
        // old view) waits in `source`.
        if effect == "rotation" && source.is_none() {
            let destination = workspace_target_name(target, from);
            let capturable = destination.as_deref().is_some_and(|name| {
                self.ext_workspaces.iter().any(|(_, n)| n.as_deref() == Some(name)) && self.ws_source_manager.is_some()
            });
            if let (Some(name), true) = (destination, capturable) {
                let notify = notify.try_clone().map_err(|e| format!("notify clone: {e}"))?;
                let plan = AfterCapture::Workspace {
                    target: target.to_string(),
                    from: from.to_string(),
                    effect: effect.to_string(),
                    source: Some(tex_id),
                    moving: None,
                };
                if self.begin_workspace_capture(&name, notify).is_ok() && self.pending.is_some() {
                    self.after_capture = Some(plan);
                    return Ok(());
                }
                log::info!("workspace: the destination's scene did not capture; sliding instead");
            } else {
                log::info!("workspace: {target} has no scene to capture yet; sliding instead");
            }
        }

        let default_ms = crate::anim::effect::default_duration_ms(effect)
            .unwrap_or(crate::anim::workspace::DEFAULT_SLIDE_MS);
        let duration = Duration::from_millis(default_ms.min(api::MAX_DURATION_MS));
        // The old view is the first capture; a rotation's second capture
        // (this one) is the destination's scene.
        let (old_view, rotation) = match source {
            Some(old_id) => (
                self.textures.get(&old_id).map(|e| e.tex.texture.clone()).ok_or("the old view's texture is gone")?,
                Some(self.rotation_inputs(texture)?),
            ),
            None => (texture, None),
        };
        let name = if effect == "rotation" && rotation.is_none() { "slide" } else { effect };
        let anim = crate::anim::workspace_effect(name, old_view, rotation, rect, self.scale as f32, dir.clone(), duration, seed)
            .ok_or_else(|| format!("no workspace effect {name:?}"))?;
        self.begin_anim(anim, notify)?;
        // The old view's texture lives in the animation now; this
        // capture's (the destination's) goes when the animation ends.
        if let Some(id) = source {
            self.textures.remove(&id);
        }
        self.after_anim = Some(AnimAfter::Drop { address: String::new(), tex_id });
        // Not scoped to a workspace: the point is that the view leaves it.
        self.storm_ws = None;
        // The switch, under the sheet.
        self.compositor.focus_workspace(target).inspect_err(|_| {
            let _ = self.stop_anim();
        })?;
        // The view is off the old workspace (frame 0 of the transition
        // is on screen from the commit above): its sheet can go. Only
        // now — a focused workspace that empties refocuses somewhere
        // else, which is the bounce the sheet exists to prevent.
        self.drop_sheet();
        let to = self.compositor.view_workspace().ok();
        if dir.load(Ordering::Relaxed) == 0 {
            dir.store(workspace_direction(target, from, to.as_deref()), Ordering::Relaxed);
        }
        self.workspace_started = Some(Instant::now());
        log::info!(
            "workspace: {from} → {} ({target}): {name} over {} ms, dir {}",
            to.as_deref().unwrap_or("?"),
            duration.as_millis(),
            dir.load(Ordering::Relaxed)
        );
        Ok(())
    }

    /// The capture pool's rows `y0..y1`, gathered tight (the sheet takes
    /// them as they are: BGRA, `stride` apart in the pool).
    fn capture_rows(&mut self, width: u32, stride: u32, y0: u32, y1: u32) -> Option<Vec<u8>> {
        let pool = self.pool.as_mut()?;
        let mmap = pool.mmap();
        let src = mmap.get(..(stride * y1) as usize)?;
        let mut rows = vec![0u8; (width * (y1 - y0) * 4) as usize];
        for (out, row) in (y0..y1).enumerate() {
            let from = row as usize * stride as usize;
            let to = out * width as usize * 4;
            rows[to..to + width as usize * 4].copy_from_slice(&src[from..from + width as usize * 4]);
        }
        Some(rows)
    }

    /// Map the sheet on the focused workspace — the old one, since the
    /// switch has not happened — wearing the moved window's title.
    fn map_sheet(&mut self, title: &str) -> Result<(), String> {
        let Some(wm) = self.wm_base.as_ref() else {
            return Err("xdg_wm_base not bound".into());
        };
        let Some(comp) = self.wl_compositor.as_ref() else {
            return Err("wl_compositor not bound".into());
        };
        let qh = self.qh.clone();
        let mut sheet = GhostWindow::map(comp, wm, self.deco_mgr.as_ref(), &qh, SHEET_APP_ID)
            .map_err(|e| format!("sheet map: {e}"))?;
        sheet.sheet = true;
        sheet.toplevel.set_title(title.to_string());
        self.sheet = Some(sheet);
        Ok(())
    }

    /// xdg configure for the sheet: answered with the old view itself.
    fn sheet_configure(&mut self, serial: u32, qh: &QueueHandle<Self>) {
        let (Some(sheet), Some(hold)) = (self.sheet.as_mut(), self.move_hold.as_ref()) else {
            return;
        };
        sheet.configure_sheet(
            serial,
            &self.shm,
            qh,
            SheetPixels { scale: self.scale, w: hold.old_w, h: hold.old_h, rows: &hold.old_rows },
        );
    }

    /// The sheet's frame was presented. Where it belongs, the screen is
    /// covered from here on and the window can leave; elsewhere (a bar
    /// without an exclusive zone, a fit that thought otherwise), it is
    /// nudged once into place and its next frame is awaited.
    pub(crate) fn sheet_presented(&mut self) {
        let (ox, oy) = self.output_rect.map(|r| (r.x, r.y)).unwrap_or((0, 0));
        // What the hold wants, and where the sheet landed.
        let (want, nudges) = match self.move_hold.as_ref() {
            Some(h) if !h.sheet_up => ((ox, oy + h.sheet_y, h.old_w / self.scale, h.old_h / self.scale), h.nudges),
            _ => return,
        };
        let landed = self.compositor.newest_window_by_class(SHEET_APP_ID);
        let off = landed.as_ref().map(|w| (w.rect.x - want.0, w.rect.y - want.1)).unwrap_or((0, 0));
        let placed = landed.as_ref().is_none_or(|_| off.0.abs() <= 1 && off.1.abs() <= 1);
        let Some(w) = landed.filter(|_| !placed) else {
            match self.compositor.newest_window_by_class(SHEET_APP_ID) {
                Some(w) => log::info!(
                    "workspace: sheet presented at ({}, {}) {}×{} — the window leaves under it",
                    w.rect.x, w.rect.y, w.rect.w, w.rect.h
                ),
                None => log::info!("workspace: sheet presented (geometry unknown) — the window leaves under it"),
            }
            self.move_hold.as_mut().expect("held").sheet_up = true;
            self.continue_move_hold();
            return;
        };
        if nudges > 0 {
            log::info!(
                "workspace: sheet at ({}, {}) {}×{}, wanted ({}, {}) {}×{} — nudged once already; leaving it",
                w.rect.x, w.rect.y, w.rect.w, w.rect.h, want.0, want.1, want.2, want.3
            );
            self.move_hold.as_mut().expect("held").sheet_up = true;
            self.continue_move_hold();
            return;
        }
        log::info!(
            "workspace: sheet landed at ({}, {}) {}×{}, wanted ({}, {}) {}×{} — one nudge",
            w.rect.x, w.rect.y, w.rect.w, w.rect.h, want.0, want.1, want.2, want.3
        );
        self.move_hold.as_mut().expect("held").nudges = 1;
        match self.compositor.nudge_window(&w.address, -off.0, -off.1) {
            Ok(()) => {
                let qh = self.qh.clone();
                if let Some(sheet) = self.sheet.as_mut() {
                    sheet.request_frame(&qh);
                }
            }
            Err(e) => {
                log::warn!("workspace: the sheet could not be nudged ({e}) — leaving as it is");
                self.move_hold.as_mut().expect("held").sheet_up = true;
                self.continue_move_hold();
            }
        }
    }

    /// The sheet is up and where it belongs: the window leaves under it.
    /// What happens next waits a beat — Hyprland tells us of a workspace
    /// the move itself created a frame or two later (`decide_move_hold`).
    fn continue_move_hold(&mut self) {
        let Some(mut hold) = self.move_hold.take() else { return };
        let dest = workspace_target_name(&hold.target, &hold.from);
        match &dest {
            Some(dest) => {
                match self.compositor.move_window_silent(&hold.address, dest) {
                    Ok(()) => log::info!("workspace: the window went to {dest} under the sheet"),
                    Err(e) => log::warn!("workspace: the window did not move ({e}); switching anyway"),
                }
            }
            None => log::info!("workspace: {} names no workspace to move the window to; switching alone", hold.target),
        }
        hold.moved = true;
        hold.moved_at = Instant::now();
        self.move_hold = Some(hold);
    }

    /// The window has left under the sheet: slide or rotate. A rotation
    /// needs the destination's scene first and the sheet waits for it;
    /// anything else starts now, its frame 0 taking the sheet's place.
    /// Called every loop pass while the hold is moved and undecided — a
    /// workspace the move created is announced within the pass or the one
    /// after, and is given `HOLD_SETTLE` before it is called sceneless.
    fn decide_move_hold(&mut self) {
        let ready = self.move_hold.as_ref().is_some_and(|h| h.moved && !h.decided);
        if !ready {
            return;
        }
        let Some(hold) = self.move_hold.as_ref() else { return };
        let dest = workspace_target_name(&hold.target, &hold.from);
        let capturable = dest.as_deref().is_some_and(|name| {
            self.ext_workspaces.iter().any(|(_, n)| n.as_deref() == Some(name)) && self.ws_source_manager.is_some()
        });
        if !capturable && hold.moved_at + HOLD_SETTLE > Instant::now() {
            return;
        }
        let Some(mut hold) = self.move_hold.take() else { return };
        hold.decided = true;
        if hold.effect == "rotation" && capturable {
            let name = dest.clone().expect("capturable names it");
            let notify = match hold.notify.try_clone() {
                Ok(n) => n,
                Err(e) => {
                    log::warn!("workspace: notify clone: {e}; switching the plain way");
                    self.move_hold = Some(hold);
                    self.abandon_move_hold("the client went away");
                    return;
                }
            };
            let plan = AfterCapture::Workspace {
                target: hold.target.clone(),
                from: hold.from.clone(),
                effect: hold.effect.clone(),
                source: Some(hold.old_tex),
                moving: None,
            };
            self.move_hold = Some(hold);
            if self.begin_workspace_capture(&name, notify).is_ok() && self.pending.is_some() {
                self.after_capture = Some(plan);
                return;
            }
            log::info!("workspace: the destination's scene did not capture; sliding instead");
            self.finish_move_hold("slide");
            return;
        }
        // Every road hands the hold on (the first live run dropped it
        // here, and the chain ended in silence).
        let effect = if hold.effect == "rotation" {
            log::info!("workspace: {} has no scene to capture yet; sliding instead", hold.target);
            "slide"
        } else {
            hold.effect.as_str()
        }
        .to_string();
        self.move_hold = Some(hold);
        self.finish_move_hold(&effect);
    }

    /// End the hold without a second capture: the transition named by
    /// `effect` starts over the old view now.
    fn finish_move_hold(&mut self, effect: &str) {
        let Some(hold) = self.move_hold.take() else { return };
        let Some(texture) = self.textures.get(&hold.old_tex).map(|e| e.tex.texture.clone()) else {
            self.move_hold = Some(hold);
            self.abandon_move_hold("the old view's texture is gone");
            return;
        };
        let tex_id = hold.old_tex;
        let target = hold.target.clone();
        let from = hold.from.clone();
        let notify = match hold.notify.try_clone() {
            Ok(n) => n,
            Err(e) => {
                log::warn!("workspace: notify clone: {e}; switching the plain way");
                self.move_hold = Some(hold);
                self.abandon_move_hold("the client went away");
                return;
            }
        };
        self.move_hold = Some(hold);
        if let Err(e) = self.begin_workspace_from(texture, tex_id, &target, &from, effect, None, notify) {
            log::warn!("workspace: {e}");
            self.abandon_move_hold("the transition did not start");
        }
    }

    /// The sheet goes (the transition's frame 0 is on screen, or the
    /// chain is over) and the hold with it.
    fn drop_sheet(&mut self) {
        self.move_hold = None;
        if let Some(mut sheet) = self.sheet.take() {
            sheet.destroy();
        }
    }

    /// Every other way out of a hold: the sheet goes, and the view still
    /// follows the window — moving it first if it never left.
    fn abandon_move_hold(&mut self, why: &str) {
        let Some(hold) = self.move_hold.take() else { return };
        log::warn!("workspace: the sheet for {} — {why}; switching the plain way", hold.target);
        if let Some(mut sheet) = self.sheet.take() {
            sheet.destroy();
        }
        let moving = (!hold.moved).then_some((hold.address.clone(), String::new()));
        let _ = self.switch_plain(&hold.target, moving.as_ref());
        api::respond(&hold.notify, &api::ok_response("switched"));
    }

    // -- the cube ------------------------------------------------------------

    /// Take the pointer, or give it back: the input region becomes the
    /// whole surface or nothing, flushed ahead of the frame that
    /// commits it.
    fn set_pointer_grab(&mut self, on: bool) {
        if self.pointer_held == on {
            return;
        }
        let Some(all) = self.region_all.as_ref() else {
            log::warn!("cube: no input region to take the pointer with");
            return;
        };
        let region = if on { all.wl_region() } else { self.region_none.wl_region() };
        self.surface.set_input_region(Some(region));
        let _ = self.conn.flush();
        self.pointer_held = on;
        self.pointer_last = None;
    }

    /// A pointer event. Only the cube listens, and only while it holds
    /// the pointer: nothing else in this daemon has ever wanted input.
    fn on_pointer(&mut self, event: wl_pointer::Event) {
        const LEFT: u32 = 0x110;
        let now = Instant::now();
        let cube = self.cube.clone();
        match event {
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                let (x, y) = (surface_x as f32, surface_y as f32);
                let (dx, dy) = self.pointer_last.map_or((0.0, 0.0), |(px, py)| (x - px, y - py));
                if self.pointer_last.is_none() {
                    log::info!("cube: the pointer is on the overlay ({x:.0}, {y:.0})");
                }
                self.pointer_last = Some((x, y));
                if let Some(core) = &cube {
                    let mut c = core.borrow_mut();
                    c.motion(dx, dy, now);
                    // What the hand did and what the solid is — a few
                    // lines a drag. A drag that turns nothing leaves its
                    // reason here.
                    if (dx != 0.0 || dy != 0.0)
                        && self.hand_log.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(700))
                    {
                        self.hand_log = Some(now);
                        log::info!(
                            "cube: the hand moves ({dx:.0}, {dy:.0}) — holding {}, the solid at q=({:.3} {:.3} {:.3} {:.3}), {:?}",
                            c.holding, c.q.v[0], c.q.v[1], c.q.v[2], c.q.w, c.stage
                        );
                    }
                }
            }
            wl_pointer::Event::Button { button, state: WEnum::Value(wl_pointer::ButtonState::Pressed), .. } if button == LEFT => {
                if let Some(core) = &cube {
                    core.borrow_mut().press(now);
                    log::info!("cube: the button goes down on the cube");
                }
            }
            wl_pointer::Event::Button { button, state: WEnum::Value(wl_pointer::ButtonState::Released), .. } if button == LEFT => {
                if let Some(core) = &cube {
                    core.borrow_mut().release(now);
                    log::info!("cube: the button comes up");
                }
            }
            wl_pointer::Event::AxisDiscrete { axis: WEnum::Value(wl_pointer::Axis::HorizontalScroll), discrete, .. } => {
                self.wheel.0 += discrete as f32;
            }
            wl_pointer::Event::AxisDiscrete { discrete, .. } => self.wheel.1 += discrete as f32,
            wl_pointer::Event::Axis { value, .. } => self.wheel.1 += value as f32,
            wl_pointer::Event::Frame => {
                let (h, v) = self.wheel;
                self.wheel = (0.0, 0.0);
                // Down or right is the next workspace, as SUPER+wheel is.
                if h + v != 0.0 && let Some(core) = &cube {
                    core.borrow_mut().wheel(h + v > 0.0, now);
                }
            }
            _ => {}
        }
    }

    /// A face's capture ended, well or not: the next one, or the cube.
    fn cube_next(&mut self, mut plan: CubePlan) {
        while let Some(next) = plan.todo.pop_front() {
            let name = plan.faces[next].ws.clone();
            if self.begin_workspace_capture(&name, sink()).is_ok() && self.pending.is_some() {
                plan.capturing = Some(next);
                self.cube_plan = Some(plan);
                self.after_capture = Some(AfterCapture::CubeFace { index: next });
                return;
            }
            log::info!("cube: {} has no scene to capture; its face stays blank", name);
        }
        self.start_cube(plan);
    }

    /// Every scene there is to have: the cube goes up and takes the
    /// pointer.
    fn start_cube(&mut self, plan: CubePlan) {
        // Asked before anything is drawn: a device without the feature
        // would panic in wgpu at the first frame.
        if !self.gpu.as_ref().is_some_and(|g| g.cube_capable()) {
            log::error!("cube: this GPU's driver cannot bind an array of textures");
            api::respond(&plan.notify, &api::err_response("this GPU cannot draw the cube: no texture arrays"));
            return;
        }
        let (bw, bh) = self.buffer_size();
        let band = self.band_between_bars();
        let (y0, y1) = band.unwrap_or((0, bh));
        let aspect = bw as f32 / y1.saturating_sub(y0).max(1) as f32;
        let params: crate::anim::cube::CubeParams =
            crate::config::Config::load().map(|c| c.cube.into()).unwrap_or_default();
        self.live_enabled = params.live;
        self.live.clear();
        let (n, drag) = (plan.faces.len(), plan.drag);
        let core: SharedCube = Rc::new(RefCell::new(CubeCore::new(
            plan.faces,
            plan.current,
            params,
            aspect,
            band,
            [bw, bh],
            drag,
            Instant::now(),
        )));
        let anim = Box::new(CubeAnim::new(core.clone()));
        self.pointer_last = None;
        match self.begin_anim(anim, plan.notify) {
            Ok(()) => {
                self.cube = Some(core);
                self.set_pointer_grab(true);
                // The region rides the next commit: one frame now.
                let _ = self.render_current_frame();
                log::info!("cube: up, {n} faces, the pointer is the daemon's{}", if drag { " — a drag already holds it" } else { "" });
            }
            Err(e) => log::warn!("cube: could not start ({e})"),
        }
    }

    /// A cube up: its idle exit, and the workspace switch once it is
    /// flat on the face it chose.
    fn tick_cube(&mut self) {
        let Some(core) = self.cube.clone() else { return };
        let now = Instant::now();
        let (settled, switch) = {
            let mut c = core.borrow_mut();
            if matches!(c.stage, Stage::Up)
                && now.duration_since(c.last_event) >= Duration::from_secs(c.params.idle_s)
            {
                log::info!("cube: no hand for {} s — selecting the face in front", c.params.idle_s);
                c.let_go(now);
            }
            (c.stage == Stage::Settled, c.settled_ws())
        };
        // Flat on its face: the switch, unless the view is there
        // already — and the hold either way, or a cube that never left
        // its first face would sit there for good (it did). The view is
        // asked where it is, not told where it came from: it can have
        // moved under the cube by itself (a workspace whose last window
        // was closed in cube space takes the view elsewhere).
        if settled {
            if let Some(ws) = switch {
                let here = self.compositor.view_workspace().ok();
                if here.as_deref() != Some(ws.as_str()) {
                    match self.compositor.focus_workspace(&ws) {
                        Ok(()) => log::info!("cube: → {ws}"),
                        Err(e) => log::warn!("cube: could not switch to {ws} ({e})"),
                    }
                }
            }
            core.borrow_mut().switched(now);
        }
    }

    /// A frame of every close in flight on a face (`FaceClose`): each
    /// into its own texture, which becomes what its face shows. Runs
    /// before the cube's frame collects the faces.
    fn paint_face_closes(&mut self) {
        let now = Instant::now();
        let (bw, bh) = self.buffer_size();
        let full = [0.0, 0.0, bw as f32, bh as f32];
        let mut i = 0;
        while i < self.face_closes.len() {
            let Some(core) = self.cube.clone() else {
                // The cube is over: the real workspaces are on screen.
                self.face_closes.clear();
                return;
            };
            let ws = self.face_closes[i].ws.clone();
            let Some(index) = core.borrow().faces.iter().position(|f| f.ws == ws) else {
                // Not a face any more.
                self.face_closes.remove(i);
                continue;
            };
            let scratch = self.face_closes[i].scratch.clone();
            let mut ops: Vec<DrawOp> = Vec::new();
            let alive = self.face_closes[i].paint(&mut ops, full, now);
            let failed = self.gpu.as_mut().is_none_or(|gpu| {
                gpu.render_to_texture(&scratch, &ops).is_err()
            });
            drop(ops);
            if failed {
                log::warn!("cube close: could not draw {ws}'s face; showing it as it was");
                self.restore_face(i);
                self.face_closes.remove(i);
                continue;
            }
            core.borrow_mut().faces[index].texture = Some(scratch);
            if alive {
                i += 1;
                continue;
            }
            // The stage is over.
            if matches!(self.face_closes[i].stage, CloseStage::Effect { .. }) {
                if !self.finish_face_effect(i) {
                    self.face_closes.remove(i);
                    continue;
                }
                i += 1;
                continue;
            }
            // The glide's last frame: the texture is the face's scene
            // now, and nothing draws into it again.
            self.face_closes.remove(i);
            self.reform_if_gone(&core, &ws);
        }
    }

    /// The face's scene back to what it was before a close on it.
    fn restore_face(&mut self, i: usize) {
        let (ws, base) = (self.face_closes[i].ws.clone(), self.face_closes[i].base.clone());
        if let Some(core) = &self.cube
            && let Some(face) = core.borrow_mut().faces.iter_mut().find(|f| f.ws == ws)
        {
            face.texture = Some(base);
        }
    }

    /// The effect is over. The window had to die: if it is still there,
    /// the close was refused or dropped, and the face goes back. Else
    /// the face is rebuilt from what is in hand for the glide — every
    /// old tile erased, each survivor's old pixels cropped out — and
    /// the stage is the glide.
    fn finish_face_effect(&mut self, i: usize) -> bool {
        let (ws, target) = (self.face_closes[i].ws.clone(), self.face_closes[i].target.clone());
        if self.compositor.window_by_address(&target).is_ok() {
            log::info!("cube close: {target} did not close; {ws}'s face goes back to what it was");
            self.restore_face(i);
            return false;
        }
        let after = self.compositor.windows_on_workspace(&ws).unwrap_or_default();
        let (bw, bh) = self.buffer_size();
        let (scale, full) = (self.scale as f32, [0.0, 0.0, bw as f32, bh as f32]);
        let base = self.face_closes[i].base.clone();
        // The compositor's background, as the textures are: BGRA bytes.
        let [r, g, b, a] = self.compositor.background_color().unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let Some(gpu) = self.gpu.as_mut() else {
            self.restore_face(i);
            return false;
        };
        let solid = gpu.solid_texture([to_u8(b), to_u8(g), to_u8(r), to_u8(a)]);
        let mut ops: Vec<DrawOp> = vec![DrawOp::Texture { texture: &base, rect: full, alpha: 1.0 }];
        for w in &self.face_closes[i].before {
            ops.push(DrawOp::Texture { texture: &solid, rect: rect_px(&w.rect, scale), alpha: 1.0 });
        }
        let holes = gpu.new_target(bw, bh);
        let holed = gpu.render_to_texture(&holes, &ops).is_ok();
        drop(ops);
        if !holed {
            log::warn!("cube close: could not rebuild {ws}'s face; showing it as it was");
            self.restore_face(i);
            return false;
        }
        let mut moves = Vec::new();
        let extent = base.size();
        for w in &after {
            let Some(old) = self.face_closes[i].before.iter().find(|o| o.address == w.address) else {
                continue;
            };
            let Some(part) =
                clip_px(&old.rect, scale, extent.width, extent.height).and_then(|r| gpu.crop(&base, r))
            else {
                continue;
            };
            moves.push(Gliding { crop: part, from: rect_px(&old.rect, scale), to: rect_px(&w.rect, scale) });
        }
        log::info!(
            "cube close: {target} closed; {} window{} on {ws} join their new tiles",
            moves.len(),
            if moves.len() == 1 { "" } else { "s" }
        );
        self.face_closes[i].stage = CloseStage::Reflow { t0: Instant::now(), holes, moves };
        true
    }

    /// A workspace with nothing left on it goes, and the solid re-forms
    /// around what is left.
    fn reform_if_gone(&mut self, core: &SharedCube, ws: &str) {
        // Gone from the compositor's list, or — kept but emptied (a
        // persistent workspace) — no longer a face by the rule the cube
        // was raised by: something on it, or the view on it.
        let absent = self
            .compositor
            .workspace_ring()
            .map(|ring| !ring.iter().any(|(_, n)| n == ws))
            .unwrap_or(false);
        let emptied = !self.compositor.workspace_has_real_windows(ws)
            && self.compositor.view_workspace().ok().as_deref() != Some(ws);
        if !absent && !emptied {
            return;
        }
        let mut c = core.borrow_mut();
        let (n, shape) = (c.faces.len() - 1, crate::anim::die::die_for(c.faces.len() - 1, c.aspect).kind);
        if c.workspace_gone(ws, Instant::now()) {
            drop(c);
            self.live.drop_ws(ws);
            log::info!("cube: {ws} is gone — the solid re-forms: {n} faces, a {shape}");
        }
    }

    /// SUPER+Q in cube space: the window under the pointer, on the face
    /// it is seen on. A ray through the pixel finds the face and the
    /// point on it (`CubeCore::pick`); the compositor's own window list
    /// finds the window there.
    fn close_in_cube(
        &mut self,
        effect: Option<String>,
        duration: Duration,
    ) -> Result<&'static str, String> {
        if !self.compositor.capabilities().close_by_address {
            return Err("this compositor cannot close a window by address".into());
        }
        let core = self.cube.clone().ok_or("no cube is up")?;
        let c = core.borrow();
        let (bw, bh) = (c.size[0] as f32, c.size[1] as f32);
        // Where the pointer is on the overlay: the last motion, or —
        // none since the cube took it — the compositor's own word.
        let scale = self.scale as f32;
        let point = self.pointer_last.or_else(|| {
            let origin = self.output_rect?;
            self.compositor
                .pointer()
                .map(|[gx, gy]| ((gx - origin.x as f32) * scale, (gy - origin.y as f32) * scale))
        });
        let Some(pick) = point.and_then(|(x, y)| c.pick(x, y)) else {
            log::info!("cube close: no workspace under the pointer");
            return Ok("nothing-under-pointer");
        };
        let face = &c.faces[pick.face];
        let (ws, base, live) = (face.ws.clone(), face.texture.clone(), face.live.clone());
        let Some(base) = base else {
            log::info!("cube close: {ws}'s face has no scene to close on");
            return Ok("nothing-under-pointer");
        };
        drop(c);
        let full = [0.0, 0.0, bw, bh];
        // The point on the workspace, in the compositor's logical px.
        let (px, py) = (pick.u * bw / scale, pick.v * bh / scale);
        let windows = self.compositor.windows_on_workspace(&ws)?;
        let over = |r: &Rect| {
            px >= r.x as f32 && px < (r.x + r.w as i32) as f32 && py >= r.y as f32 && py < (r.y + r.h as i32) as f32
        };
        let mut under: Vec<&WindowInfo> = windows.iter().filter(|w| over(&w.rect)).collect();
        // Floating windows are above tiled ones; among a kind, the
        // compositor's first is its topmost.
        under.sort_by_key(|w| !w.floating);
        let Some(win) = under.first() else {
            log::info!("cube close: no window under the pointer on {ws}");
            return Ok("nothing-under-pointer");
        };
        if crate::ghost::is_ours(&win.class) || win.class == SHEET_APP_ID {
            log::info!("cube close: only a placeholder is under the pointer on {ws}");
            return Ok("nothing-to-close");
        }
        if self.face_closes.iter().any(|f| f.ws == ws) {
            return Err("busy: that face is still closing a window".into());
        }
        // Bounded by the capture's own size, read back from it: a copy
        // past a texture's edge is a panic, and the capture's size is
        // the compositor's to round.
        let extent = base.size();
        let Some(part) = clip_px(&win.rect, scale, extent.width, extent.height) else {
            return Err("that window is not on this output".into());
        };
        let Some(gpu) = self.gpu.as_mut() else {
            return Err("overlay GPU not ready".into());
        };
        // A live face: the effect plays on what is on it now — its live
        // layer, its windows as they are, laid over the scene it was
        // raised with.
        let base = match live {
            Some(live) => {
                let now = gpu.new_target(bw as u32, bh as u32);
                let ops = [
                    DrawOp::Texture { texture: &base, rect: full, alpha: 1.0 },
                    DrawOp::Texture { texture: &live, rect: full, alpha: 1.0 },
                ];
                if gpu.render_to_texture(&now, &ops).is_ok() {
                    now
                } else {
                    log::warn!("cube close: could not lay {ws}'s live layer down; closing on the scene it was raised with");
                    base
                }
            }
            None => base,
        };
        let Some(window) = gpu.crop(&base, part) else {
            return Err("could not crop the window out of its face".into());
        };
        let scratch = gpu.new_target(bw as u32, bh as u32);
        let subject = effect::Subject {
            rect: part.map(|v| v as f32),
            buffer: [bw, bh],
            fullscreen: false,
            // Where the effect starts, for the ones that start there:
            // the point on the face is the point on the screen.
            pointer: Some([pick.u * bw, pick.v * bh]),
            scale,
        };
        let anim = crate::anim::close_effect(window, subject, duration, effect.as_deref());
        let (address, class) = (win.address.clone(), win.class.clone());
        let before = windows.clone();
        // The real close, now — and checked when the effect is over:
        // the compositor may answer `ok` and do nothing.
        self.compositor.close_window(&address)?;
        let started = Instant::now();
        self.face_closes.push(FaceClose {
            ws: ws.clone(),
            target: address.clone(),
            before,
            base,
            scratch,
            limit: started + duration + Duration::from_secs(2),
            stage: CloseStage::Effect { anim, started },
        });
        log::info!("cube close: {address} ({class}) on {ws}, under the pointer — closing; the effect plays on the face");
        Ok("cube-close")
    }

    /// What the rotation needs besides the old view: the destination's
    /// scene, the compositor's own background as the wall behind both,
    /// the configured gap, and the strip between the bars (hyprimate's
    /// `keep_overlays_static`: the real bars show through it).
    fn rotation_inputs(&mut self, destination: wgpu::Texture) -> Result<crate::anim::RotationInputs, String> {
        let params = crate::config::Config::load().map(|c| c.rotation).unwrap_or_default();
        let [r, g, b, a] = self.compositor.background_color().unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let wall = self
            .gpu
            .as_mut()
            .ok_or("overlay GPU not ready")?
            // The textures are BGRA.
            .solid_texture([to_u8(b), to_u8(g), to_u8(r), to_u8(a)]);
        Ok(crate::anim::RotationInputs { destination, wall, params, band: self.band_between_bars() })
    }

    /// The strip between the bars, in buffer px from the top (`y0..y1`):
    /// [`bar_band`] in the output's pixels.
    fn band_between_bars(&self) -> Option<(u32, u32)> {
        let (_, bh) = self.buffer_size();
        let s = self.scale;
        self.bar_band()
            .map(|(top, bottom)| ((top * s).max(0) as u32, (bottom * s).clamp(0, bh as i32) as u32))
            .filter(|(y0, y1)| y1 > y0)
    }

    /// The strip between the bars, in logical px from the output's top
    /// (`y0..y1`): a bar on the top edge is where it starts, one on the
    /// bottom edge where it ends. `None` when the compositor will not
    /// say — the whole output is the band then, at the callers.
    fn bar_band(&self) -> Option<(i32, i32)> {
        let output = self.output_rect?;
        let bars = self.compositor.bars(&output).ok()?;
        let (_, bh) = self.buffer_size();
        let top = bars
            .iter()
            .filter(|bar| bar.y <= output.y)
            .map(|bar| (bar.y + bar.h as i32 - output.y).max(0))
            .fold(0, i32::max);
        let bottom = bars
            .iter()
            .filter(|bar| bar.y + bar.h as i32 >= output.h as i32)
            .map(|bar| (bar.y - output.y).max(0).min(bh as i32 / self.scale.max(1)))
            .fold(bh as i32 / self.scale.max(1), i32::min);
        (bottom > top).then_some((top, bottom))
    }

    /// The switch with no transition — every fallback's road: the
    /// window that follows (if any) goes first, silently, then the view.
    fn switch_plain(&mut self, target: &str, moving: Option<&(String, String)>) -> Result<(), String> {
        let from = self.compositor.view_workspace().unwrap_or_default();
        if let (Some((address, _)), Some(dest)) = (moving, workspace_target_name(target, &from))
            && let Err(e) = self.compositor.move_window_silent(address, &dest)
        {
            log::warn!("workspace: the window did not move ({e}); switching anyway");
        }
        self.compositor.focus_workspace(target)
    }

    /// Preview: a close effect over the window, nothing closed. The
    /// real window stays where it is under the effect and is revealed
    /// again when the overlay clears — so this needs no placeholder, no
    /// chain and no compositor action at all.
    fn execute_preview(
        &mut self,
        pending: &PendingCapture,
        effect: &str,
        duration: Duration,
    ) -> Result<(), String> {
        let texture = match self.textures.get(&pending.tex_id) {
            Some(e) => e.tex.texture.clone(),
            None => {
                let e = "capture tex missing";
                api::respond(&pending.notify, &api::err_response(e));
                return Err(e.into());
            }
        };
        let scale = self.scale as f32;
        let rect_px = [
            pending.rect.x as f32 * scale,
            pending.rect.y as f32 * scale,
            pending.rect.w as f32 * scale,
            pending.rect.h as f32 * scale,
        ];
        let buffer = self.buffer_size();
        let buffer_px = [buffer.0 as f32, buffer.1 as f32];
        if effect == "drag-cloth" {
            // The drag cloth, scripted: the window stays where it is and
            // the sheet follows a path around its resting place — out,
            // around, and back to rest — so the folds can be judged
            // without a drag. Nothing is hidden or moved.
            let cfg = crate::config::Config::load().unwrap_or_else(|e| {
                log::warn!("config: {e}; using the defaults");
                crate::config::Config::default()
            });
            let c = cfg.cloth;
            let origin = WinBox {
                x: pending.rect.x as f64,
                y: pending.rect.y as f64,
                w: pending.rect.w as f64,
                h: pending.rect.h as f64,
            };
            let mut cloth = DragCloth::begin(
                MovementParams {
                    strength: c.strength,
                    flutter: c.flutter,
                    shading: c.shading,
                    variation: c.variation,
                    shine: c.shine,
                    gravity: c.gravity,
                },
                1,
                origin,
            );
            cloth.set_settle(Duration::from_secs(3600));
            let cloth: SharedCloth = std::rc::Rc::new(std::cell::RefCell::new(cloth));
            let picture: Picture = Rc::new(RefCell::new(texture));
            let seconds = duration.as_secs_f64().max(0.001);
            let path: Box<dyn Fn(Duration) -> WinBox> = Box::new(move |t: Duration| {
                let p = (t.as_secs_f64() / seconds).clamp(0.0, 1.0);
                // Starts and ends at rest; the hand wanders in between.
                let env = (std::f64::consts::PI * p).sin();
                let tau = 2.0 * std::f64::consts::PI;
                WinBox {
                    x: origin.x + env * origin.w * 0.35 * (tau * 1.5 * p).sin(),
                    y: origin.y + env * origin.h * 0.25 * (tau * 1.0 * p).sin(),
                    w: origin.w,
                    h: origin.h,
                }
            });
            let bars = self.sheet_bars();
            let anim = Box::new(
                DragAnim::new(picture, cloth, c.shading, c.shine, self.scale as f32, buffer_px, bars)
                    .scripted(path, duration),
            );
            let notify = pending.notify.try_clone().map_err(|e| format!("notify clone: {e}"))?;
            self.begin_anim(anim, notify)?;
            self.storm_ws = self.compositor.view_workspace().ok();
            self.storm_ws_emptied = false;
            self.after_anim = Some(AnimAfter::Drop { address: String::new(), tex_id: pending.tex_id });
            return Ok(());
        }
        // A morph effect previewed: rect A is the window, rect B a
        // smaller rect down and to the right — the same DrawOp path the
        // chain uses, with nothing hidden and nothing dispatched.
        let morph = crate::anim::morph::MorphEffect::by_name(effect.trim_start_matches("morph-"))
            .filter(|_| effect.starts_with("morph-"));
        let anim: Box<dyn Animation> = match morph {
            Some(effect) => {
                let [x, y, w, h] = rect_px;
                let to = [x + w * 0.3, y + h * 0.12, w * 0.75, h * 0.75];
                Box::new(MorphAnim::new(vec![Part { texture, from: rect_px, to }], buffer_px, duration, effect))
            }
            None => {
                let pointer = self.compositor.pointer().map(|[x, y]| [x * scale, y * scale]);
                let subject = crate::anim::effect::Subject {
                    rect: rect_px,
                    buffer: buffer_px,
                    fullscreen: false,
                    pointer,
                    scale,
                };
                crate::anim::close_effect(texture, subject, duration, Some(effect))
            }
        };
        let notify = pending.notify.try_clone().map_err(|e| format!("notify clone: {e}"))?;
        self.begin_anim(anim, notify)?;
        // Scoped to the workspace the view is on, like a storm.
        self.storm_ws = self.compositor.view_workspace().ok();
        self.storm_ws_emptied = false;
        // Only the capture texture needs dropping at the end.
        self.after_anim = Some(AnimAfter::Drop { address: String::new(), tex_id: pending.tex_id });
        Ok(())
    }

    /// Storm-minimize: like close but the window survives in the silo.
    /// Ghost frame first, then the vanish (see execute_close).
    fn execute_stash(
        &mut self,
        pending: &PendingCapture,
        address: String,
        workspace: String,
        duration: Duration,
    ) -> Result<(), String> {
        let texture = match self.textures.get(&pending.tex_id) {
            Some(e) => e.tex.texture.clone(),
            None => {
                let e = "capture tex missing";
                api::respond(&pending.notify, &api::err_response(e));
                return Err(e.into());
            }
        };
        let scale = self.scale as f32;
        let rect_px = [
            pending.rect.x as f32 * scale,
            pending.rect.y as f32 * scale,
            pending.rect.w as f32 * scale,
            pending.rect.h as f32 * scale,
        ];
        let buffer = self.buffer_size();
        let anim = TornadoAnim::new(texture, rect_px, [buffer.0 as f32, buffer.1 as f32],
            TornadoParams::default(), duration);
        match self.begin_anim(Box::new(anim), pending.notify.try_clone().map_err(|e| format!("notify clone: {e}"))?) {
            Ok(()) => {}
            Err(e) => return Err(e),
        }
        // Vanish the real window under the identical cloth sheet —
        // verified (the bridge drops moves silently sometimes); on
        // failure the storm is cancelled and the window stays put.
        if !silo_verified(self.compositor.as_ref(), &address) {
            let e = format!("could not hide window {address}");
            log::warn!("stash: {e}; cancelling storm");
            let notify = self.stop_anim();
            if let Some(s) = notify {
                api::respond(&s, &api::err_response(&e));
            }
            return Err(e);
        }
        self.storm_ws = Some(workspace.clone());
        self.storm_ws_emptied = false;
        self.silo.push(SiloEntry {
            address,
            workspace,
            rect: pending.rect,
            tex_id: pending.tex_id,
            when: Instant::now(),
        });
        self.after_anim = None;
        Ok(())
    }

    /// Reverse storm: materialize a siloed window back onto its
    /// workspace. No capture — the stored texture is the source.
    fn execute_open(
        &mut self,
        address: Option<String>,
        duration: Duration,
        notify: UnixStream,
    ) -> Result<(), String> {
        let idx = match address {
            Some(a) => self.silo.iter().position(|s| s.address == a),
            None if !self.silo.is_empty() => Some(self.silo.len() - 1),
            _ => None,
        };
        let Some(idx) = idx else {
            api::respond(&notify, &api::err_response("silo is empty (stash a window first)"));
            return Ok(());
        };
        let entry = self.silo[idx].clone();
        let Some(stored) = self.textures.get(&entry.tex_id) else {
            api::respond(&notify, &api::err_response("siloed capture texture is gone"));
            return Ok(());
        };
        let scale = self.scale as f32;
        let rect_px = [
            entry.rect.x as f32 * scale,
            entry.rect.y as f32 * scale,
            entry.rect.w as f32 * scale,
            entry.rect.h as f32 * scale,
        ];
        let buffer = self.buffer_size();
        let anim = TornadoAnim::reversed(stored.tex.texture.clone(), rect_px,
            [buffer.0 as f32, buffer.1 as f32], TornadoParams::default(), duration);
        // The real window returns just before the storm finishes; the
        // ghost raster is complete underneath it by then.
        let unhide_at = Instant::now() + duration.saturating_sub(UNHIDE_LEAD);
        self.pending_unhide = Some((unhide_at, entry.clone()));
        self.after_anim = Some(AnimAfter::Drop {
            address: entry.address.clone(),
            tex_id: entry.tex_id,
        });
        let ws = entry.workspace.clone();
        let started = self.begin_anim(Box::new(anim), notify);
        if started.is_ok() {
            self.storm_ws = Some(ws);
            self.storm_ws_emptied = false;
        }
        started
    }
}

/// Dominant-axis direction from rect `from`'s center to `to`'s — for
/// direction-based focus (the ghost and the target are adjacent by
/// construction).
fn direction_between(from: &Rect, to: &Rect) -> &'static str {
    let fc = (from.x + from.w as i32 / 2, from.y + from.h as i32 / 2);
    let tc = (to.x + to.w as i32 / 2, to.y + to.h as i32 / 2);
    let dx = tc.0 - fc.0;
    let dy = tc.1 - fc.1;
    if dx.abs() >= dy.abs() {
        if dx > 0 { "right" } else { "left" }
    } else if dy > 0 {
        "down"
    } else {
        "up"
    }
}

/// Vanish the window into the silo — verified, with one retry. The
/// compositor's Lua bridge sometimes drops a `window.move` silently
/// while still answering `ok`; an unverified vanish is what left the
/// original window fully tiled next to the pouring cloth.
fn silo_verified(compositor: &dyn Compositor, address: &str) -> bool {
    for _ in 0..3 {
        if compositor.move_window(address, SILO_WS).is_ok()
            && wait_for_window(compositor, address, Some(SILO_WS))
        {
            return true;
        }
        log::warn!("silo move for {address} did not land; retrying");
    }
    false
}

/// Run one wayland session: connect, map the overlay, multiplex the
/// wayland socket with the API listener until something ends the session.
pub fn run_session(
    listener: UnixListener,
    compositor: Box<dyn Compositor>,
) -> Result<LoopExit, String> {
    log::info!("compositor adapter: {}", compositor.name());
    let conn =
        Connection::connect_to_env().map_err(|e| format!("wayland connect failed: {e}"))?;
    let (globals, mut queue) =
        wayland_client::globals::registry_queue_init::<OverlayState>(&conn)
            .map_err(|e| format!("registry init failed: {e}"))?;
    let qh = queue.handle();

    let wl_compositor =
        CompositorState::bind(&globals, &qh).map_err(|_| "wl_compositor unavailable".to_string())?;
    let layer_shell = LayerShell::bind(&globals, &qh)
        .map_err(|_| "zwlr_layer_shell_v1 unavailable (not a wlroots-style compositor?)".to_string())?;

    let surface = wl_compositor.create_surface(&qh);
    // The overlay is pure visuals: empty input region so it never
    // intercepts clicks or focus, even while a storm is mid-flight.
    let no_input = Region::new(&wl_compositor).map_err(|e| format!("region: {e}"))?;
    surface.set_input_region(Some(no_input.wl_region()));
    // Sys wayland backend: raw wl_display pointer for the wgpu surface.
    let display_ptr = conn.backend().display_ptr() as *mut std::ffi::c_void;
    let mut state = OverlayState::new(compositor, &globals, &qh, surface.clone(), display_ptr, conn.clone(), no_input);
    state.wl_compositor = Some(wl_compositor.clone());
    // The pointer, for the cube and nothing else: bound now, listened
    // to only while an input region is up.
    if let Ok(seat) = globals.bind::<WlSeat, OverlayState, _>(&qh, 1..=9, SeatData) {
        state.pointer = Some(seat.get_pointer(&qh, PointerData));
    } else {
        log::info!("no wl_seat: the cube cannot be turned by the hand");
    }

    // Let output names arrive so the focused output can be matched below.
    queue.roundtrip(&mut state).map_err(|e| format!("initial roundtrip failed: {e}"))?;

    // The focused output per the compositor; fall back to the first
    // output, then to the compositor's choice.
    let focused = state.compositor.focused_output();
    let target = focused.as_ref().and_then(|focused| {
        state
            .output_state
            .outputs()
            .find(|o| state.output_state.info(o).and_then(|i| i.name).as_deref() == Some(focused.name.as_str()))
    });
    let target = match target {
        Some(o) => Some(o),
        None => state.output_state.outputs().next(),
    };
    state.output_name = target
        .as_ref()
        .and_then(|o| state.output_state.info(o).and_then(|i| i.name));
    state.output = target.clone();
    state.output_rect = focused.as_ref().map(|o| o.rect);
    log::info!(
        "overlay on output {} (compositor focus: {})",
        state.output_name.as_deref().unwrap_or("default"),
        focused.as_ref().map(|o| o.name.as_str()).unwrap_or("unknown")
    );

    // Fullscreen transparent overlay on the top layer. exclusive_zone -1
    // ignores bars/panels; keyboard interactivity stays off.
    let layer =
        layer_shell.create_layer_surface(&qh, surface, Layer::Top, Some(OVERLAY_NAMESPACE), target.as_ref());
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
    // The compositor's event stream: view-workspace changes scope the
    // overlay. The ghost placeholder must be invisible: register the
    // chrome-kill rule for its class before anything can map.
    if let Err(e) = state.compositor.register_runtime_rules() {
        log::warn!("runtime rules: {e}");
    }
    // Nothing this daemon hid in a previous life stays hidden.
    let swept = state.compositor.reveal_all_hidden();
    if swept > 0 {
        log::warn!("revealed {swept} window(s) a previous daemon left hidden");
    }
    match state.compositor.event_stream() {
        Ok(stream) => core.events = Some(stream),
        Err(e) => log::warn!("{e}; overlay will not scope to workspaces"),
    }
    let poller = Poller::new().map_err(|e| format!("poller: {e}"))?;
    // SAFETY: both fds are owned by this session (wayland connection +
    // API listener) and outlive the poller registrations.
    unsafe { poller.add(&conn.backend().poll_fd(), Event::readable(TOK_WAYLAND)) }
        .map_err(|e| format!("register wayland fd: {e}"))?;
    unsafe { poller.add(&core.listener, Event::readable(TOK_API)) }
        .map_err(|e| format!("register api fd: {e}"))?;
    if let Some(events) = core.events.as_ref() {
        unsafe { poller.add(events, Event::readable(TOK_EVENTS)) }
            .map_err(|e| format!("register compositor event fd: {e}"))?;
    }
    let mut events = Events::with_capacity(std::num::NonZeroUsize::new(8).unwrap());

    let exit = loop {
        // Dispatch whatever is queued from the last read (this also runs
        // screencopy frame events through to the capture state machine).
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
        if let Some(events) = core.events.as_ref() {
            poller
                .modify(events, Event::readable(TOK_EVENTS))
                .map_err(|e| format!("rearm compositor events: {e}"))?;
        }

        // Block until: wayland traffic, API traffic, or a deadline
        // (idle = no timeout = zero CPU).
        // Block until: wayland traffic, API traffic, or a deadline.
        // Animated pieces render at ~60fps via a 16 ms poll timeout
        // (FIFO present backpressure keeps it vsync-locked); idle has
        // no timeout at all = zero CPU.
        let animated_active =
            state.anim.as_ref().is_some_and(|a| a.animated());
        let mut timeout = state
            .anim_deadline()
            .into_iter()
            .chain(state.capture_deadline())
            .chain(state.move_hold.as_ref().map(|h| h.deadline))
            .chain(
                state
                    .move_hold
                    .as_ref()
                    .filter(|h| h.moved && !h.decided)
                    .map(|h| h.moved_at + HOLD_SETTLE),
            )
            .min()
            .map(|d| d.saturating_duration_since(Instant::now()));
        if animated_active {
            timeout = Some(timeout.unwrap_or(Duration::ZERO).min(Duration::from_millis(16)));
        }
        // A chain in flight ticks on its own cadence. The close chain
        // rode on the cloth's 16 ms frames without being told to; the
        // morph chain's sheet is still, and on its first live run the
        // loop slept until something else woke it — five seconds
        // between hide and dispatch. A pending chain is a deadline.
        // A deadline absent is no deadline: `None` here means "wake for
        // the beat", not "wake now". (The chains always have an anim's
        // deadline under them; the watch has nothing — with the old
        // `unwrap_or(ZERO)` it spun the loop at full speed.)
        let beat = |timeout: Option<Duration>, wake: Duration| Some(match timeout {
            Some(t) => t.min(wake),
            None => wake,
        });
        if state.morph.is_some() || state.close_chain.is_some() {
            timeout = beat(timeout, CHAIN_WAKE);
        }
        // The drag watch asks the compositor where the focused window
        // is on its own beat (a floating window fast, a tiled one slow).
        if let Drag::Watch(watch) = &state.drag {
            timeout = beat(timeout, watch.as_ref().map_or(DRAG_POLL_TILED, |w| w.poll));
        }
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
                TOK_EVENTS => {
                    // Compositor events, \n-delimited; a read can end
                    // mid-line, so buffer across reads.
                    let mut buf = [0u8; 4096];
                    if let Some(stream) = core.events.as_mut() {
                        match stream.read(&mut buf) {
                            Ok(0) => {}
                            Ok(n) => {
                                core.event_buf.push_str(&String::from_utf8_lossy(&buf[..n]));
                                while let Some(pos) = core.event_buf.find('\n') {
                                    let line: String = core.event_buf.drain(..=pos).collect();
                                    let Some(event) = state.compositor.decode_event(line.trim_end()) else {
                                        continue;
                                    };
                                    match event {
                                        CompositorEvent::ViewChanged { workspace } => {
                                            state.on_view_change(workspace);
                                        }
                                        // A window opened on a resident's
                                        // workspace: release the resident so
                                        // the new window takes the full space.
                                        CompositorEvent::WindowOpened { workspace } => {
                                            state.release_resident(&workspace);
                                        }
                                        CompositorEvent::WorkspaceGone { workspace } => {
                                            state.release_resident(&workspace);
                                        }
                                        // A config reload wipes EVERY
                                        // runtime-registered window rule
                                        // (Hyprland's CConfigManager::reload()
                                        // clears the rule engine and its Lua
                                        // rule map; only file-declared rules
                                        // come back). The ghost's chrome-kill
                                        // rule is runtime-only, so one reload
                                        // (an edited config, a bar plugin
                                        // rewriting its file) leaves the
                                        // placeholder visible — transparent,
                                        // but blurred and bordered. Re-register
                                        // it now. Registration is idempotent
                                        // by name and re-applies to windows
                                        // already mapped, so long-lived
                                        // resident ghosts heal too. The
                                        // hidden-window rule the morph
                                        // chain stands on goes with it.
                                        CompositorEvent::FloatingChanged { address } => {
                                            // A tiled window was grabbed: it is
                                            // floating now, and about to move.
                                            if let Drag::Watch(Some(w)) = &mut state.drag
                                                && w.address.trim_start_matches("0x") == address
                                            {
                                                w.floating = true;
                                                w.poll = DRAG_POLL;
                                                w.last = Instant::now() - DRAG_POLL;
                                            }
                                        }
                                        CompositorEvent::ConfigReloaded => {
                                            match state.compositor.register_runtime_rules() {
                                                Ok(()) => log::info!(
                                                    "config reloaded — runtime rules re-registered (ghost chrome, hidden)"
                                                ),
                                                Err(e) => log::warn!(
                                                    "ghost chrome rule after config reload: {e}"
                                                ),
                                            }
                                        }
                                    }
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                            Err(e) => log::warn!("compositor event socket read: {e}"),
                        }
                    }
                }
                _ => {}
            }
        }

        // Animated piece: render the next frame (timer-paced). Not
        // within one frame interval of the last present: begin_anim
        // and the chain ticks already drew theirs this iteration.
        if state.anim.as_ref().is_some_and(|a| a.animated())
            && state.last_present.is_none_or(|t| t.elapsed() >= MIN_PRESENT)
            && let Err(e) = state.render_current_frame()
        {
            log::warn!("frame render failed: {e}");
        }

        // Ghost-close chain: map-verify-kill (see execute_close).
        state.tick_close_chain();
        // Morph chain: hide-dispatch-settle-glide-reveal, and the
        // ledger's watchdog.
        state.tick_morph_chain();
        // Drag watch / drag chain.
        state.tick_drag_watch();
        state.tick_drag_follow();
        state.hidden_watchdog();

        // Idle-restore retry: a failed stop_anim restore means the
        // overlay is still showing a stale storm frame — retry every
        // tick until a render succeeds. Any successful render (idle or
        // a freshly started anim) converges the overlay, so the flag
        // clears.
        if state.restore_pending {
            match state.render_current_frame() {
                Ok(()) => state.restore_pending = false,
                Err(e) => log::debug!("idle-restore retry failed: {e}"),
            }
        }

        // Open flow: ghost complete — bring the real window back.
        state.run_pending_unhide();

        // Animation finished? (Its lifecycle tail runs in stop_anim.)
        if state.anim_deadline().is_some_and(|deadline| deadline <= Instant::now())
            && let Some(s) = state.stop_anim()
        {
            api::respond(&s, &api::done_response());
        }

        // A move-and-follow's sheet that nothing replaced in time — its
        // own frame never presented, or the destination's scene never
        // came — is abandoned: the view still follows the window.
        if state.move_hold.as_ref().is_some_and(|h| h.deadline <= Instant::now()) {
            state.abandon_move_hold("nothing replaced it in time");
        }
        // A sheet exists only for a hold. One without it is an orphan
        // (the first live run left one, and the old workspace's cleanup
        // carried it off): it goes now.
        if state.move_hold.is_none() && state.sheet.is_some() {
            log::warn!("workspace: a sheet with no hold — dropping it");
            state.drop_sheet();
        }
        // A move-and-follow past its move, not yet decided: this pass
        // has Hyprland's events for it.
        state.decide_move_hold();
        // A cube up: its idle exit, and the switch once it is flat.
        state.tick_cube();

        // Capture stalled?
        if state
            .capture_deadline()
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            state.fail_capture("compositor did not answer in time");
        }

        if state.shutdown {
            break LoopExit::Shutdown;
        }
        if state.layer_closed {
            break LoopExit::LayerClosed;
        }
    };

    // Answer a client that was still waiting for "done" / a capture,
    // and run any lifecycle tail (a close mid-storm still kills).
    if let Some(s) = state.stop_anim() {
        api::respond(&s, &api::err_response("daemon session ended"));
    }
    if state.pending.is_some() {
        state.fail_capture("daemon session ended");
    }
    Ok(exit)
}

/// The focused window, refusing the daemon's own placeholder, or an
/// error already sent to the client.
fn focused_real_window(state: &OverlayState, stream: &UnixStream) -> Option<crate::compositor::WindowInfo> {
    let win = match state.compositor.focused_window() {
        Ok(w) => w,
        Err(e) => {
            api::respond(stream, &api::err_response(&e));
            return None;
        }
    };
    if crate::ghost::is_ours(&win.class) {
        api::respond(stream, &api::ok_response("nothing-focused-but-the-placeholder"));
        return None;
    }
    Some(win)
}

/// A morph effect picked by name.
struct MorphPick {
    effect: crate::anim::morph::MorphEffect,
    name: &'static str,
    /// Its index into the effective list, for the next pick.
    index: usize,
}

/// Which morph effect an action's list gives this time — the same
/// `random` / `cycle` / `first` a close's list uses. An empty or
/// missing list is every morph effect; an unknown name is glide.
fn pick_morph_effect(list: &'static str, last: Option<usize>) -> MorphPick {
    let cfg = crate::config::Config::load().unwrap_or_else(|e| {
        log::warn!("config: {e}; using the defaults");
        crate::config::Config::default()
    });
    let action = match list {
        "swap" => &cfg.swap,
        _ => &cfg.float,
    };
    let (name, index): (&'static str, usize) = match cfg.choose(action, crate::anim::morph::MORPH_EFFECTS, last) {
        Ok(ch) if ch.effect == "cloth" => ("cloth", ch.index),
        Ok(ch) => ("glide", ch.index),
        Err(e) => {
            log::warn!("morph: {e}; glide");
            ("glide", 0)
        }
    };
    MorphPick { effect: crate::anim::morph::MorphEffect::by_name(name).unwrap_or_default(), name, index }
}

/// A morph's duration: the client's, else its action list's, else the
/// default glide.
fn morph_duration(action: &str, requested: Option<u64>) -> Duration {
    let from_list = crate::config::Config::load()
        .ok()
        .and_then(|c| match action {
            "float" => c.float.duration_ms,
            _ => c.swap.duration_ms,
        });
    Duration::from_millis(requested.or(from_list).unwrap_or(DEFAULT_MORPH_MS).min(api::MAX_DURATION_MS))
}

/// Capture the window — and, for a swap, the window it swaps with —
/// and hand the captures to the morph chain. Both glide: the other
/// window travels to the first one's old place at the same time,
/// instead of popping there.
fn begin_morph(
    state: &mut OverlayState,
    stream: UnixStream,
    win: crate::compositor::WindowInfo,
    action: MorphAction,
    direction: &str,
    duration: Duration,
    list: &'static str,
) {
    let mut windows = vec![win.clone()];
    if action == MorphAction::Swap {
        match state.compositor.swap_neighbour(&win.address, direction) {
            Ok(other) => windows.push(other),
            Err(e) => {
                api::respond(&stream, &api::err_response(&format!("swap {direction}: {e}")));
                return;
            }
        }
    }
    let plan = MorphPlan { windows: windows.clone(), action, duration, list, captured: Vec::new() };
    let first = windows[0].clone();
    if let Err(e) = state.begin_capture(Some(first.rect), stream) {
        log::warn!("morph rejected: {e}");
    } else {
        state.after_capture = Some(AfterCapture::Morph(Box::new(plan)));
    }
}

/// Fill the rows of a capture that a bar covers with the window's
/// nearest shown row: the top strip from the first row below the bar,
/// the bottom strip from the last row above it. `rect` is the capture
/// in logical pixels; the buffer is `scale` times that.
fn smear_bars(pixels: &mut [u8], width: u32, height: u32, rect: Rect, scale: i32, bars: &[Rect]) {
    let scale = scale.max(1) as u32;
    let row_bytes = width as usize * 4;
    for bar in bars {
        let Some(hit) = bar.intersect(&rect) else { continue };
        let top = ((hit.y - rect.y) as u32 * scale).min(height);
        let bottom = ((hit.y + hit.h as i32 - rect.y) as u32 * scale).min(height);
        if top >= bottom || row_bytes == 0 {
            continue;
        }
        // Copy from the first row below the strip when there is one,
        // else the last row above it.
        let (source, take) = if bottom < height { (bottom, true) } else if top > 0 { (top - 1, true) } else { (0, false) };
        if !take {
            continue;
        }
        let src: Vec<u8> = pixels[source as usize * row_bytes..(source as usize + 1) * row_bytes].to_vec();
        for row in top..bottom {
            let to = row as usize * row_bytes;
            pixels[to..to + row_bytes].copy_from_slice(&src);
        }
    }
}

/// The workspace a target names, where it names one: `m+1`/`m-1` from
/// the current number, a number or a name as itself. `None` when it
/// cannot be known before the switch (`previous_per_monitor`, or a
/// current workspace that is not a number).
fn workspace_target_name(target: &str, from: &str) -> Option<String> {
    let from_n = from.parse::<i64>().ok();
    match target {
        "m+1" => from_n.map(|n| (n + 1).to_string()),
        "m-1" => from_n.map(|n| (n - 1).to_string()),
        other if !other.contains(['+', '-']) && !other.is_empty() => Some(other.to_string()),
        _ => None,
    }
}

/// Which way the old view leaves: +1 toward a higher workspace number
/// (it exits left, as a compositor's own slide goes), −1 toward a
/// lower one, 0 when the numbers do not say (then the chain learns it
/// from where the switch landed, or the view fades).
fn workspace_direction(target: &str, from: &str, to: Option<&str>) -> i32 {
    let number = |s: &str| s.trim().parse::<i64>().ok();
    let from_n = from.trim_start_matches("special:").parse::<i64>().ok();
    match (target, number(target), from_n) {
        ("m+1", _, _) => 1,
        ("m-1", _, _) => -1,
        (_, Some(t), Some(f)) if to.is_none() => (t > f) as i32 - (t < f) as i32,
        (_, _, Some(f)) => to
            .and_then(|t| t.trim_start_matches("special:").parse::<i64>().ok())
            .map_or(0, |t| (t > f) as i32 - (t < f) as i32),
        _ => 0,
    }
}

/// A workspace switch, routed: capture the view, then switch under the
/// sheet. The transition is the daemon's to lose — the switch is not.
fn route_workspace(state: &mut OverlayState, stream: UnixStream, target: String, follow: bool) {
    // A move-and-follow still holding its sheet is superseded: its
    // switch happens the plain way first.
    if state.move_hold.is_some() {
        state.abandon_move_hold("superseded by another switch");
    }
    // A move-and-follow: the focused window goes to the destination
    // before the view does. Learned now, before anything moves.
    let moving = match follow {
        true => match state.compositor.focused_window() {
            Ok(w) => Some((w.address, w.title)),
            Err(e) => {
                log::warn!("workspace: no window to move ({e}); switching alone");
                None
            }
        },
        false => None,
    };
    // A transition still young: switch, and let the sheet in flight
    // stand for this one too (the scroll wheel).
    if let Some(t) = state.workspace_started
        && t.elapsed() < Duration::from_millis(250)
    {
        log::info!("workspace: {target} asked for in flight — switching without a transition");
        match state.switch_plain(&target, moving.as_ref()) {
            Ok(()) => api::respond(&stream, &api::ok_response("switched-in-flight")),
            Err(e) => api::respond(&stream, &api::err_response(&e)),
        }
        return;
    }
    // A transition in flight ends now, so the capture is of the screen.
    if state.workspace_started.is_some() && state.anim.is_some() {
        drop(state.stop_anim());
    }
    let from = match state.compositor.view_workspace() {
        Ok(w) => w,
        Err(e) => {
            // Nothing to learn the direction from; still switch.
            let _ = state.switch_plain(&target, moving.as_ref());
            api::respond(&stream, &api::err_response(&e));
            return;
        }
    };
    let Some(rect) = state.output_rect else {
        let _ = state.switch_plain(&target, moving.as_ref());
        api::respond(&stream, &api::ok_response("switched-no-output"));
        return;
    };
    let started = state.begin_capture(Some(rect), stream).is_ok() && state.pending.is_some();
    if started {
        // Which effect, picked now: a rotation asks for a second capture
        // before the first one's texture is touched.
        let cfg = crate::config::Config::load().unwrap_or_default();
        let effect = match cfg.choose(&cfg.workspace, &crate::anim::workspace_effects(), state.workspace_last) {
            Ok(ch) => {
                state.workspace_last = Some(ch.index);
                ch.effect
            }
            Err(e) => {
                log::warn!("workspace: {e}; slide");
                "slide".to_string()
            }
        };
        state.after_capture = Some(AfterCapture::Workspace { target, from, effect, source: None, moving });
    } else {
        // The client was answered; the switch still happens.
        let _ = state.switch_plain(&target, moving.as_ref());
    }
}

/// A stream nobody reads, for a capture whose replies nobody wants.
fn sink() -> UnixStream {
    UnixStream::pair().expect("socketpair").0
}

/// A close asked for while a cube is up (`OverlayState::close_in_cube`).
fn close_in_cube(state: &mut OverlayState, stream: UnixStream, effect: Option<String>, duration: Duration) {
    let reply = state.close_in_cube(effect, duration);
    log::debug!("cube close: {reply:?}");
    match reply {
        Ok(what) => api::respond(&stream, &api::ok_response(what)),
        Err(e) => api::respond(&stream, &api::err_response(&e)),
    }
}

/// Raise the cube: every face's scene is captured first — the view by
/// screencopy, the other workspaces by their own capture, one after
/// another, while the overlay is still transparent — and then the cube
/// starts and the pointer is taken. Asked again while a cube is up, it
/// selects the face in front, as a double-click does.
fn begin_cube(state: &mut OverlayState, stream: UnixStream, drag: bool) {
    if let Some(core) = state.cube.clone() {
        core.borrow_mut().let_go(Instant::now());
        api::respond(&stream, &api::ok_response("cube-letting-go"));
        return;
    }
    if state.cube_plan.is_some() {
        api::respond(&stream, &api::err_response("busy: a cube is being raised"));
        return;
    }
    if state.anim.is_some() {
        drop(state.stop_anim());
    }
    if state.pointer.is_none() {
        api::respond(&stream, &api::err_response("no pointer: this compositor offered no seat, so the cube could not be turned"));
        return;
    }
    if state.region_all.is_none() {
        api::respond(&stream, &api::err_response("the overlay has no size yet"));
        return;
    }
    if !state.gpu.as_ref().is_some_and(|g| g.cube_capable()) {
        api::respond(&stream, &api::err_response("this GPU cannot draw the cube: no texture arrays"));
        return;
    }
    let ring = match state.compositor.workspace_ring() {
        Ok(ring) => ring,
        Err(e) => {
            api::respond(&stream, &api::err_response(&e));
            return;
        }
    };
    // The faces are the workspaces with something on them — Brian's
    // count is of windows ("there are 5 windows open, so it should be a
    // pentagon") — and the view's own, empty or not: the cube starts
    // flat on what is on screen. A workspace that is empty and kept
    // (a persistent one, one holding only a placeholder) is no face.
    let on = state.compositor.view_workspace().ok();
    let listed = ring.len();
    let ring: Vec<(i64, String)> = ring
        .into_iter()
        .filter(|(_, n)| Some(n.as_str()) == on.as_deref() || state.compositor.workspace_has_real_windows(n))
        .collect();
    if ring.len() != listed {
        log::info!("cube: {listed} workspaces on this monitor, {} with something on them — the faces", ring.len());
    }
    if ring.len() < 2 {
        api::respond(&stream, &api::err_response("the cube needs two workspaces on this monitor"));
        return;
    }
    if ring.len() > crate::gpu::CUBE_MAX_FACES {
        api::respond(
            &stream,
            &api::err_response(&format!(
                "{} workspaces is more faces than the cube has ({}); close some",
                ring.len(),
                crate::gpu::CUBE_MAX_FACES
            )),
        );
        return;
    }
    let Some(output) = state.output_rect else {
        api::respond(&stream, &api::err_response("no output to capture"));
        return;
    };
    let current = ring.iter().position(|(_, n)| Some(n.as_str()) == on.as_deref()).unwrap_or(0);
    let faces: Vec<Face> = ring.into_iter().map(|(id, ws)| Face { id, ws, texture: None, live: None }).collect();
    let todo: VecDeque<usize> = (0..faces.len()).filter(|i| *i != current).collect();
    let n = faces.len();
    let mut plan = CubePlan { faces, current, drag, todo, capturing: None, notify: stream };
    log::info!("cube: raising over {n} faces, on {}", plan.faces[current].ws);
    // The view first.
    plan.capturing = Some(current);
    state.cube_plan = Some(plan);
    let started = state.begin_capture(Some(output), sink()).is_ok() && state.pending.is_some();
    if started {
        state.after_capture = Some(AfterCapture::CubeFace { index: current });
    } else if let Some(plan) = state.cube_plan.take() {
        api::respond(&plan.notify, &api::err_response("the view did not capture"));
    }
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
                core.client_registered = false;
                return;
            }
        }
    }

    let complete = core.eof || core.buf.last() == Some(&b'\n');
    if !complete {
        return; // partial request; keep polling the client
    }

    let stream = core.client.take().expect("client present");
    core.client_registered = false;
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
            let anim = Box::new(FlashAnim::new(color, duration));
            if let Err(e) = state.begin_anim(anim, stream) {
                log::warn!("flash rejected: {e}");
            }
        }
        api::Request::Puddle { duration_ms } => {
            let duration = Duration::from_millis(duration_ms.min(api::MAX_DURATION_MS));
            let (w, h) = state.buffer_size();
            let anim = crate::anim::pool::PoolAnim::new(
                duration,
                w as f32,
                h as f32,
                state.dummy_texture(),
            );
            if let Err(e) = state.begin_anim(Box::new(anim), stream) {
                log::warn!("puddle rejected: {e}");
            }
        }
        api::Request::Workspace { target, follow } => route_workspace(state, stream, target, follow),
        api::Request::Cube { drag } => begin_cube(state, stream, drag),
        api::Request::Capture { rect, toplevel, workspace } => {
            if let Some(name) = workspace {
                if let Err(e) = state.begin_workspace_capture(&name, stream) {
                    log::warn!("workspace capture rejected: {e}");
                }
                return;
            }
            if toplevel {
                match state.compositor.focused_window() {
                    Ok(win) => {
                        if let Err(e) = state.begin_toplevel_capture(&win.address, win.rect, stream) {
                            log::warn!("toplevel capture rejected: {e}");
                        }
                    }
                    Err(e) => api::respond(&stream, &api::err_response(&e)),
                }
                return;
            }
            if let Err(e) = state.begin_capture(rect, stream) {
                log::warn!("capture rejected: {e}");
            }
        }
        api::Request::Play { anim, tex, rect, duration_ms, params } => {
            let Some(id) = tex else {
                api::respond(&stream, &api::err_response("play requires tex (capture first)"));
                return;
            };
            let Some(entry) = state.textures.get(&id) else {
                api::respond(&stream, &api::err_response(&format!("unknown tex id {id}")));
                return;
            };
            let duration = if duration_ms == 0 {
                match anim.as_str() {
                    "tornado" => Duration::from_millis(1200),
                    _ => Duration::from_millis(api::DEFAULT_DURATION_MS),
                }
            } else {
                Duration::from_millis(duration_ms.min(api::MAX_DURATION_MS))
            };
            let scale = state.scale as f32;
            let rect = rect.unwrap_or(entry.rect);
            let rect_px = [rect.x as f32 * scale, rect.y as f32 * scale,
                           rect.w as f32 * scale, rect.h as f32 * scale];
            let buffer = state.buffer_size();
            let result = match anim.as_str() {
                api::GHOST_ANIM => Ok(Box::new(GhostAnim::new(
                    entry.tex.texture.clone(),
                    rect_px,
                    duration,
                )) as Box<dyn Animation>),
                api::TORNADO_ANIM => {
                    let p = params.unwrap_or_default();
                    let p = TornadoParams {
                        twist: p.twist.unwrap_or(1.0),
                        bands: p.bands.unwrap_or(3.0),
                        darkness: p.darkness.unwrap_or(1.0),
                        feed: p.feed.unwrap_or(1.0),
                        turbulence: p.turbulence.unwrap_or(1.0),
                        width: p.width.unwrap_or(1.0),
                        horizon: p.horizon.unwrap_or(1.0),
                        rim_glow: p.rim_glow.unwrap_or(0.6),
                        tip_depth: p.tip_depth.unwrap_or(24.0),
                    };
                    Ok(Box::new(TornadoAnim::new(
                        entry.tex.texture.clone(),
                        rect_px,
                        [buffer.0 as f32, buffer.1 as f32],
                        p,
                        duration,
                    )) as Box<dyn Animation>)
                }
                other => Err(format!(
                    "unknown anim {other:?} (M3 supports \"ghost\", \"tornado\")"
                )),
            };
            match result {
                Ok(a) => {
                    if let Err(e) = state.begin_anim(a, stream) {
                        log::warn!("play rejected: {e}");
                    }
                }
                Err(e) => api::respond(&stream, &api::err_response(&e)),
            }
        }
        api::Request::Close { duration_ms, effect } => {
            // No effect named: the list decides (`config.toml`). An
            // explicit effect always beats it. A file that does not
            // parse is logged and the default used — a close must still
            // close.
            let (effect, list_ms) = match effect {
                Some(e) => (Some(e), None),
                None => {
                    let cfg = crate::config::Config::load().unwrap_or_else(|e| {
                        log::warn!("config: {e}; using the defaults");
                        crate::config::Config::default()
                    });
                    match cfg.choose(&cfg.close, &crate::anim::close_effects(), state.close_last) {
                        Ok(ch) => {
                            log::info!("close: the list picked {} ({:?})", ch.effect, cfg.close.pick);
                            state.close_last = Some(ch.index);
                            (Some(ch.effect), ch.duration_ms)
                        }
                        Err(e) => {
                            log::warn!("close: {e}");
                            (None, None)
                        }
                    }
                }
            };
            let default_ms = effect
                .as_deref()
                .and_then(effect::default_duration_ms)
                .unwrap_or(api::DEFAULT_CLOSE_DURATION_MS);
            let duration = Duration::from_millis(
                duration_ms.or(list_ms).unwrap_or(default_ms).min(api::MAX_DURATION_MS),
            );
            // In cube space the close is the window under the pointer,
            // on the face it is seen on. Not the storm chain: under the
            // overlay that found only its own ghost ("only the ghost
            // placeholder is focused"), and showed it.
            if state.cube.is_some() {
                close_in_cube(state, stream, effect, duration);
                return;
            }
            // The action names what it needs from the compositor; a
            // compositor without it is refused, not faked.
            if !state.compositor.capabilities().close_by_address {
                api::respond(&stream, &api::err_response("this compositor cannot close a window by address"));
                return;
            }
            let win = match state.compositor.focused_window() {
                Ok(w) => w,
                Err(e) => {
                    api::respond(&stream, &api::err_response(&e));
                    return;
                }
            };
            // The invisible placeholder can hold focus — by design it
            // takes the compositor's refocus when its target dies so
            // the tile never moves. A close keybind pressed then would
            // storm our own ghost: an effect over nothing, a fresh
            // ghost to hold the ghost's tile, and a confusing WARN
            // trail. Nothing real is focused, so there is nothing to
            // close.
            if crate::ghost::is_ours(&win.class) {
                log::info!("close: only the ghost placeholder is focused — nothing to close");
                api::respond(&stream, &api::ok_response("nothing-to-close"));
                return;
            }
            log::info!("close: storming {} ({})", win.address, win.class);
            match state.begin_capture(Some(win.rect), stream) {
                Ok(()) => {
                    state.chain_started = Some(Instant::now());
                    state.after_capture = Some(AfterCapture::Close {
                        address: win.address,
                        class: win.class,
                        workspace: win.workspace,
                        rect: win.rect,
                        duration,
                        effect: effect.clone(),
                    });
                }
                Err(e) => log::warn!("close rejected: {e}"),
            }
        }
        api::Request::Preview { effect, duration_ms } => {
            let morph_names = ["morph-glide", "morph-cloth", "drag-cloth"];
            if !&crate::anim::close_effects().contains(&effect.as_str()) && !morph_names.contains(&effect.as_str()) {
                api::respond(
                    &stream,
                    &api::err_response(&format!(
                        "unknown effect {effect:?} ({})",
                        &crate::anim::close_effects().join(", ")
                    )),
                );
                return;
            }
            let default_ms = match effect.as_str() {
                // A scripted drag: out, around, and back to rest.
                "drag-cloth" => 2500,
                other => effect::default_duration_ms(other).unwrap_or(api::DEFAULT_CLOSE_DURATION_MS),
            };
            let duration = Duration::from_millis(duration_ms.unwrap_or(default_ms).min(api::MAX_DURATION_MS));
            let win = match state.compositor.focused_window() {
                Ok(w) => w,
                Err(e) => {
                    api::respond(&stream, &api::err_response(&e));
                    return;
                }
            };
            if crate::ghost::is_ours(&win.class) {
                api::respond(&stream, &api::ok_response("nothing-to-preview"));
                return;
            }
            log::info!("preview: {effect} over {} ({})", win.address, win.class);
            if let Err(e) = state.begin_capture(Some(win.rect), stream) {
                log::warn!("preview rejected: {e}");
            } else {
                state.after_capture = Some(AfterCapture::Preview { effect, duration });
            }
        }
        api::Request::Float { duration_ms } => {
            if !state.compositor.capabilities().hide_window
                || !state.compositor.capabilities().morph_actions
            {
                api::respond(&stream, &api::err_response("this compositor cannot hide a window in place"));
                return;
            }
            let duration = morph_duration("float", duration_ms);
            let Some(win) = focused_real_window(state, &stream) else { return };
            log::info!("morph: floating toggle on {} ({})", win.address, win.class);
            begin_morph(state, stream, win, MorphAction::ToggleFloat, "", duration, "float");
        }
        api::Request::Swap { direction, duration_ms } => {
            if !state.compositor.capabilities().hide_window
                || !state.compositor.capabilities().morph_actions
            {
                api::respond(&stream, &api::err_response("this compositor cannot hide a window in place"));
                return;
            }
            if !matches!(direction.as_str(), "left" | "right" | "up" | "down") {
                api::respond(&stream, &api::err_response(&format!("swap direction {direction:?} is not left/right/up/down")));
                return;
            }
            let duration = morph_duration("swap", duration_ms);
            let Some(win) = focused_real_window(state, &stream) else { return };
            log::info!("morph: swap {direction} on {} ({})", win.address, win.class);
            begin_morph(state, stream, win, MorphAction::Swap, &direction, duration, "swap");
        }
        api::Request::Stash { duration_ms } => {
            let duration = Duration::from_millis(duration_ms.min(api::MAX_DURATION_MS));
            if !state.compositor.capabilities().park_window {
                api::respond(&stream, &api::err_response("this compositor cannot park a window on another workspace"));
                return;
            }
            let win = match state.compositor.focused_window() {
                Ok(w) => w,
                Err(e) => {
                    api::respond(&stream, &api::err_response(&e));
                    return;
                }
            };
            // Same guard as Close: never storm our own placeholder.
            if crate::ghost::is_ours(&win.class) {
                log::info!("stash: only the ghost placeholder is focused — nothing to stash");
                api::respond(&stream, &api::ok_response("nothing-to-stash"));
                return;
            }
            log::info!("stash: storming {} ({})", win.address, win.class);
            match state.begin_capture(Some(win.rect), stream) {
                Ok(()) => {
                    state.after_capture = Some(AfterCapture::Stash {
                        address: win.address,
                        workspace: win.workspace,
                        duration,
                    });
                }
                Err(e) => log::warn!("stash rejected: {e}"),
            }
        }
        api::Request::Open { address, duration_ms } => {
            let duration = Duration::from_millis(duration_ms.min(api::MAX_DURATION_MS));
            if let Err(e) = state.execute_open(address, duration, stream) {
                log::warn!("open rejected: {e}");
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
        api::Request::Release { tex } => {
            if state.textures.remove(&tex).is_some() {
                api::respond(&stream, &api::ok_response("released"));
            } else {
                api::respond(&stream, &api::err_response(&format!("unknown tex id {tex}")));
            }
        }
        api::Request::Status => {
            let (w, h) = state.buffer_size();
            let textures: Vec<serde_json::Value> = state
                .textures
                .iter()
                .map(|(id, e)| {
                    json!({
                        "tex": id,
                        "size": e.tex.size,
                        "rect": { "x": e.rect.x, "y": e.rect.y, "w": e.rect.w, "h": e.rect.h },
                    })
                })
                .collect();
            let body = json!({
                "ok": true,
                "event": "status",
                "version": env!("CARGO_PKG_VERSION"),
                "compositor": state.compositor.name(),
                "capabilities": state.compositor.capabilities(),
                "effects": &crate::anim::close_effects(),
                "hidden": state.hidden.iter().map(|(a, _)| a).collect::<Vec<_>>(),
                "drag": state.drag.name(),
                "cube": state.cube.is_some(),
                "pointer": state.pointer_held,
                "drag_window": match &state.drag {
                    Drag::Watch(Some(w)) => Some(w.address.clone()),
                    Drag::Following { address, .. } => Some(address.clone()),
                    _ => None,
                },
                "busy": {
                    "anim": state.anim.is_some(),
                    "capture": state.pending.is_some(),
                    "close_chain": state.close_chain.is_some(),
                    "morph": state.morph.is_some(),
                },
                "config": {
                    "path": crate::config::Config::path(),
                    "close": match crate::config::Config::load() {
                        Ok(c) => json!({
                            "effects": crate::config::Config::effective_list(&c.close, &crate::anim::close_effects()),
                            "pick": c.close.pick,
                            "duration_ms": c.close.duration_ms,
                        }),
                        Err(e) => json!({ "error": e }),
                    },
                },
                "output": state.output_name,
                "overlay": state.gpu.is_some(),
                "buffer_size": [w, h],
                "anim": if state.anim.is_some() { json!("anim") } else { json!(null) },
                "textures": textures,
                "silo": state.silo.iter().map(|s| json!({
                    "address": s.address,
                    "workspace": s.workspace,
                })).collect::<Vec<_>>(),
                "capturing": state.pending.is_some(),
            });
            api::respond(&stream, &body.to_string());
        }
        api::Request::Shutdown => {
            state.shutdown = true;
            api::respond(&stream, &api::ok_response("shutdown"));
        }
    }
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
        // The input region the cube takes is whatever the surface is now.
        if let Some(comp) = self.wl_compositor.clone() {
            match Region::new(&comp) {
                Ok(region) => {
                    region.add(0, 0, self.width as i32, self.height as i32);
                    self.region_all = Some(region);
                    if self.pointer_held {
                        self.set_pointer_grab(false);
                    }
                }
                Err(e) => log::warn!("input region: {e}"),
            }
        }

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
        // Vsync tick for animated overlays (tornado). Static pieces
        // (flash/ghost) never register callbacks and stay 2-commit idle.
        // (Frame callbacks proved unreliable under Hyprland for a
        // Vulkan-WSI overlay — the loop times animated frames instead.)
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

impl ShmHandler for OverlayState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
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

// ---------------------------------------------------------------------------
// screencopy dispatch data (the Dispatch2 bridge for capture objects)
// ---------------------------------------------------------------------------

/// UserData for the screencopy manager (it emits no events).
/// UserData: the seat. Its events are nothing to this daemon; the
/// pointer it hands out is what the cube turns by.
#[derive(Debug)]
struct SeatData;

impl Dispatch2<WlSeat, OverlayState> for SeatData {
    fn event(
        &self,
        _state: &mut OverlayState,
        _proxy: &WlSeat,
        _event: wl_seat::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
    }
}

/// UserData: the pointer, for the cube.
#[derive(Debug)]
struct PointerData;

impl Dispatch2<WlPointer, OverlayState> for PointerData {
    fn event(
        &self,
        state: &mut OverlayState,
        _proxy: &WlPointer,
        event: wl_pointer::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
        state.on_pointer(event);
    }
}

struct CaptureManagerData;

impl Dispatch2<ZwlrScreencopyManagerV1, OverlayState> for CaptureManagerData {
    fn event(
        &self,
        _state: &mut OverlayState,
        _proxy: &ZwlrScreencopyManagerV1,
        _event: <ZwlrScreencopyManagerV1 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
    }
}

/// UserData for screencopy frames; routes events into the state machine.
struct CaptureFrameData;

impl Dispatch2<ZwlrScreencopyFrameV1, OverlayState> for CaptureFrameData {
    fn event(
        &self,
        state: &mut OverlayState,
        _proxy: &ZwlrScreencopyFrameV1,
        event: <ZwlrScreencopyFrameV1 as Proxy>::Event,
        _conn: &Connection,
        qh: &QueueHandle<OverlayState>,
    ) {
        use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_frame_v1::Event as E;
        let event = match event {
            E::Buffer { format, width, height, stride } => FrameEvent::Buffer { format, width, height, stride },
            E::Flags { flags } => FrameEvent::Flags { y_invert: (u32::from(flags) & 1) != 0 },
            E::Ready { .. } => FrameEvent::Ready,
            E::Failed => FrameEvent::Failed,
            E::Damage { .. } => FrameEvent::Damage,
            E::LinuxDmabuf { .. } => FrameEvent::LinuxDmabuf,
            E::BufferDone => FrameEvent::BufferDone,
            // The generated enums are non_exhaustive.
            _ => return,
        };
        state.on_capture_event(event, qh);
    }
}

impl Dispatch2<HyprlandToplevelExportManagerV1, OverlayState> for CaptureManagerData {
    fn event(
        &self,
        _state: &mut OverlayState,
        _proxy: &HyprlandToplevelExportManagerV1,
        _event: <HyprlandToplevelExportManagerV1 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
    }
}

impl Dispatch2<HyprlandWorkspaceImageCaptureSourceManagerV1, OverlayState> for CaptureManagerData {
    fn event(
        &self,
        _state: &mut OverlayState,
        _proxy: &HyprlandWorkspaceImageCaptureSourceManagerV1,
        _event: <HyprlandWorkspaceImageCaptureSourceManagerV1 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
    }
}

impl Dispatch2<ExtImageCaptureSourceV1, OverlayState> for CaptureManagerData {
    fn event(
        &self,
        _state: &mut OverlayState,
        _proxy: &ExtImageCaptureSourceV1,
        _event: <ExtImageCaptureSourceV1 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
    }
}

impl Dispatch2<ExtImageCopyCaptureManagerV1, OverlayState> for CaptureManagerData {
    fn event(
        &self,
        _state: &mut OverlayState,
        _proxy: &ExtImageCopyCaptureManagerV1,
        _event: <ExtImageCopyCaptureManagerV1 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
    }
}

/// UserData for the workspace list and its handles.
struct ExtWorkspaceData;

impl Dispatch2<ExtWorkspaceManagerV1, OverlayState> for ExtWorkspaceData {
    // The list creates its handles: say what dispatches them, before
    // the first event arrives (the default panics — it did).
    event_created_child!(
        OverlayState,
        ExtWorkspaceManagerV1,
        [
            ext_protocols::workspace::ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE =>
                (ext_protocols::workspace::ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1, ExtWorkspaceData),
            ext_protocols::workspace::ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE =>
                (ExtWorkspaceHandleV1, ExtWorkspaceData),
        ]
    );

    fn event(
        &self,
        state: &mut OverlayState,
        _proxy: &ExtWorkspaceManagerV1,
        event: <ExtWorkspaceManagerV1 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
        use ext_protocols::workspace::ext_workspace_manager_v1::Event as E;
        if let E::Workspace { workspace } = event {
            state.ext_workspaces.push((workspace, None));
        }
    }
}

impl Dispatch2<ext_protocols::workspace::ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1, OverlayState>
    for ExtWorkspaceData
{
    fn event(
        &self,
        _state: &mut OverlayState,
        _proxy: &ext_protocols::workspace::ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1,
        _event: <ext_protocols::workspace::ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
    }
}

impl Dispatch2<ExtWorkspaceHandleV1, OverlayState> for ExtWorkspaceData {
    fn event(
        &self,
        state: &mut OverlayState,
        proxy: &ExtWorkspaceHandleV1,
        event: <ExtWorkspaceHandleV1 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
        use ext_protocols::workspace::ext_workspace_handle_v1::Event as E;
        match event {
            E::Name { name } => {
                if let Some(entry) = state.ext_workspaces.iter_mut().find(|(h, _)| h == proxy) {
                    entry.1 = Some(name);
                }
            }
            E::Removed => state.ext_workspaces.retain(|(h, _)| h != proxy),
            _ => {}
        }
    }
}

impl Dispatch2<ExtImageCopyCaptureSessionV1, OverlayState> for CaptureFrameData {
    fn event(
        &self,
        state: &mut OverlayState,
        _proxy: &ExtImageCopyCaptureSessionV1,
        event: <ExtImageCopyCaptureSessionV1 as Proxy>::Event,
        _conn: &Connection,
        qh: &QueueHandle<OverlayState>,
    ) {
        use ext_protocols::copy::ext_image_copy_capture_session_v1::Event as E;
        // The session says its size and its format before `done`; the
        // capture state keeps them until both are in.
        match event {
            E::BufferSize { width, height } => state.capture_session_size = Some((width, height)),
            E::ShmFormat { format } => {
                if let Ok(format) = format.into_result() {
                    state.capture_session_format = Some(format);
                }
            }
            E::Done => {
                if let (Some((width, height)), Some(format)) = (state.capture_session_size, state.capture_session_format) {
                    state.on_capture_event(FrameEvent::SessionReady { format, width, height }, qh);
                } else {
                    state.fail_capture("session said done without size and format");
                }
            }
            E::Stopped => state.on_capture_event(FrameEvent::Failed, qh),
            _ => {}
        }
    }
}

impl Dispatch2<ExtImageCopyCaptureFrameV1, OverlayState> for CaptureFrameData {
    fn event(
        &self,
        state: &mut OverlayState,
        _proxy: &ExtImageCopyCaptureFrameV1,
        event: <ExtImageCopyCaptureFrameV1 as Proxy>::Event,
        _conn: &Connection,
        qh: &QueueHandle<OverlayState>,
    ) {
        use ext_protocols::copy::ext_image_copy_capture_frame_v1::Event as E;
        match event {
            E::Ready => {
                if let Err(e) = state.finish_capture(qh) {
                    state.fail_capture(&format!("upload failed: {e}"));
                }
            }
            E::Failed { reason } => state.fail_capture(&format!("compositor reported capture failure ({reason:?})")),
            _ => {}
        }
    }
}

impl Dispatch2<HyprlandToplevelExportFrameV1, OverlayState> for CaptureFrameData {
    fn event(
        &self,
        state: &mut OverlayState,
        _proxy: &HyprlandToplevelExportFrameV1,
        event: <HyprlandToplevelExportFrameV1 as Proxy>::Event,
        _conn: &Connection,
        qh: &QueueHandle<OverlayState>,
    ) {
        use toplevel_export::hyprland_toplevel_export_frame_v1::Event as E;
        // A toplevel image is always upright.
        let event = match event {
            E::Buffer { format, width, height, stride } => FrameEvent::Buffer { format, width, height, stride },
            E::Flags { .. } => FrameEvent::Flags { y_invert: false },
            E::Ready { .. } => FrameEvent::Ready,
            E::Failed => FrameEvent::Failed,
            E::Damage { .. } => FrameEvent::Damage,
            E::LinuxDmabuf { .. } => FrameEvent::LinuxDmabuf,
            E::BufferDone => FrameEvent::BufferDone,
        };
        state.on_capture_event(event, qh);
    }
}

/// UserData for capture buffers (we destroy them explicitly; `release`
/// is irrelevant).
struct CaptureBufferData;

impl Dispatch2<wl_buffer::WlBuffer, OverlayState> for CaptureBufferData {
    fn event(
        &self,
        _state: &mut OverlayState,
        _proxy: &wl_buffer::WlBuffer,
        _event: <wl_buffer::WlBuffer as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
    }
}

#[cfg(test)]
mod capture_tests {
    use super::*;

    fn frame() -> (Vec<u8>, u32, u32) {
        // 4×4, row r filled with r in every byte.
        (vec![0u8; 64], 4, 4)
    }

    #[test]
    fn a_top_bar_is_filled_from_below() {
        let (mut pixels, w, h) = frame();
        for r in 0..4 {
            pixels[r * 16..(r + 1) * 16].fill(r as u8);
        }
        smear_bars(&mut pixels, w, h, Rect { x: 0, y: 0, w: 4, h: 4 }, 1, &[Rect { x: 0, y: 0, w: 4, h: 1 }]);
        assert_eq!(&pixels[..16], &pixels[16..32], "row 0 takes row 1");
        assert_eq!(pixels[32], 2, "the rest is untouched");
    }

    #[test]
    fn a_bottom_bar_is_filled_from_above() {
        let (mut pixels, w, h) = frame();
        for r in 0..4 {
            pixels[r * 16..(r + 1) * 16].fill(r as u8);
        }
        smear_bars(&mut pixels, w, h, Rect { x: 0, y: 0, w: 4, h: 4 }, 1, &[Rect { x: 0, y: 3, w: 4, h: 1 }]);
        assert_eq!(&pixels[48..], &pixels[32..48], "row 3 takes row 2");
        assert_eq!(pixels[0], 0);
    }

    #[test]
    fn a_bar_the_capture_does_not_reach_changes_nothing() {
        let (mut pixels, w, h) = frame();
        let before = pixels.clone();
        smear_bars(&mut pixels, w, h, Rect { x: 0, y: 100, w: 4, h: 4 }, 1, &[Rect { x: 0, y: 0, w: 4, h: 1 }]);
        assert_eq!(pixels, before);
    }

    #[test]
    fn scale_two_rows() {
        // An 8×8 buffer for a 4×4 logical rect at scale 2.
        let (mut pixels, _, _) = (vec![0u8; 8 * 8 * 4], 8, 8);
        for r in 0..8 {
            pixels[r * 32..(r + 1) * 32].fill(r as u8);
        }
        smear_bars(&mut pixels, 8, 8, Rect { x: 0, y: 0, w: 4, h: 4 }, 2, &[Rect { x: 0, y: 0, w: 4, h: 1 }]);
        assert_eq!(&pixels[..32], &[2u8; 32], "buffer rows 0 and 1 take row 2");
    }
}
