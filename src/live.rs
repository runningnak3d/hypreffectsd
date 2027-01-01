// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Live faces. Brian, 2027-01-01, verbatim: "Is it possible to have
//! the screen updating when dragging / cube / whatever?"
//!
//! A face was a snapshot, taken as the cube was raised and frozen for
//! as long as it was up — because a capture of a workspace *with its
//! desktop* has the overlay in it, and the overlay is what shows the
//! cube. Hyprland's workspace capture source (`protocols/
//! hyprland-workspace-image-capture-source-v1.xml`) has a second mode,
//! `windows_only`: the workspace's windows and their decorations on a
//! transparent ground, and no layer-shell surface at all. The overlay
//! is a layer-shell surface. So a face can be captured while the cube
//! is up.
//!
//! Each face on screen keeps a session in that mode and asks it for a
//! frame now and then. A frame's `damage` says what changed since the
//! last; what did not change costs nothing but the asking, and a face
//! that keeps still is asked less and less often. What changed is
//! written into a texture of the face's own — its live layer — and the
//! cube's shader lays it over the snapshot the face was raised with,
//! which keeps what the live layer does not have: the wallpaper.
//!
//! What this does not do: a window that moves or closes leaves what
//! was under it at raise time showing until the cube lands, because
//! the wallpaper under a window is nowhere to be captured from. And a
//! close asked for in cube space composites the face's live layer into
//! the picture the effect plays on, and sets the live layer aside
//! until the effect is over (`wayland::OverlayState::live_tick`).
//!
//! The same for a dragged window (`LiveWindow`). The drag hides the
//! window and shows a cloth carrying a picture of it; a video on it
//! froze. Brian, verbatim: "can you fix it so that the video plays
//! while being dragged (even with the cloth effect -- or any other
//! effect)?" The cloth's picture becomes a texture of its own, seeded
//! with the capture, and `hyprland_toplevel_export` frames of the
//! window are written into it, whole, thirty times a second.
//!
//! (The first version asked the compositor to hold each copy until the
//! window had changed — the protocol's `ignore_damage` flag, and
//! elegant. His journal: "drag: live — over, 0 frame(s)", seven
//! seconds of a drag to one frame. A window hidden under a cloth is
//! not one the compositor sees changing. So: no waiting.)

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::shm::raw::RawPool;
use wayland_client::protocol::wl_shm;
use wayland_client::{Connection, Proxy, QueueHandle, WEnum};

use super::ext_protocols::copy::ext_image_copy_capture_frame_v1::{self as frame, ExtImageCopyCaptureFrameV1};
use super::ext_protocols::copy::ext_image_copy_capture_manager_v1::Options as CopyOptions;
use super::ext_protocols::copy::ext_image_copy_capture_session_v1::{self as session, ExtImageCopyCaptureSessionV1};
use super::ext_protocols::source::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use super::ext_protocols::ws_source::hyprland_workspace_image_capture_source_manager_v1::CaptureMode;
use super::toplevel_export::hyprland_toplevel_export_frame_v1::{self as tex_frame, HyprlandToplevelExportFrameV1};
use super::{CaptureBufferData, CaptureManagerData, OverlayState};
use crate::gpu::DrawOp;

/// How long before another try after a frame failed.
const RETRY: Duration = Duration::from_millis(250);

/// A frame that has not come back in this long is given up on: a copy
/// should land within a frame or two. (The first live drag stalled on
/// a flag that was never cleared for the next frame — this is the net
/// under that class of mistake, for the faces too.)
const FRAME_STALL: Duration = Duration::from_millis(500);

/// How often a face that is changing is asked for a frame.
const FAST: Duration = Duration::from_millis(33);

/// How seldom a face that keeps still is asked, once it has backed off.
const SLOW: Duration = Duration::from_millis(400);

/// A face's session outlives its leaving the screen by this long.
const LINGER: Duration = Duration::from_millis(1500);

/// Every face's live layer: one session a workspace that is on screen.
#[derive(Default)]
pub(crate) struct LiveFaces {
    by_ws: HashMap<String, LiveFace>,
    /// Workspaces whose session failed: not asked again this cube.
    failed: HashSet<String>,
}

impl LiveFaces {
    /// The cube is over: every session goes.
    pub(crate) fn clear(&mut self) {
        self.by_ws.clear();
        self.failed.clear();
    }

    /// A workspace is gone: so is its session.
    pub(crate) fn drop_ws(&mut self, ws: &str) {
        self.by_ws.remove(ws);
    }
}

/// A face's live session, and what it keeps.
struct LiveFace {
    /// Kept: a session does not outlive its source.
    _source: ExtImageCaptureSourceV1,
    session: ExtImageCopyCaptureSessionV1,
    /// What the session has said about its buffer.
    size: Option<(u32, u32)>,
    argb: bool,
    /// Once the session has said all it opens with: ready for frames.
    info: Option<(u32, u32)>,
    pool: Option<RawPool>,
    buffer: Option<wayland_client::protocol::wl_buffer::WlBuffer>,
    stride: u32,
    /// The frame in flight; a session has one at a time — and when it
    /// was asked for, for the net.
    frame: Option<ExtImageCopyCaptureFrameV1>,
    asked: Option<Instant>,
    /// What the compositor says changed in it.
    damage: Vec<(i32, i32, i32, i32)>,
    /// The workspace's windows as they are now, transparent elsewhere:
    /// the live layer, straight from the capture.
    layer: Option<wgpu::Texture>,
    /// What the layer goes over: the face as it was when this session
    /// took it — the capture it was raised with, or the face a close
    /// left behind.
    scene: Option<wgpu::Texture>,
    /// The layer laid over the scene, twice over: one is the face's
    /// picture while the other is being made. (`out[front]` is the
    /// face's.)
    out: [Option<wgpu::Texture>; 2],
    front: usize,
    /// The next frame is the buffer's first: all of it is wanted.
    whole: bool,
    last: Instant,
    period: Duration,
    hidden_since: Option<Instant>,
    /// Whether a close was painting this face at the last tick: when
    /// it stops, the face has a new picture for the layer to go over.
    was_closing: bool,
    failures: u8,
    frames: u64,
}

impl LiveFace {
    fn new(source: ExtImageCaptureSourceV1, session: ExtImageCopyCaptureSessionV1) -> Self {
        LiveFace {
            _source: source,
            session,
            size: None,
            argb: false,
            info: None,
            pool: None,
            buffer: None,
            stride: 0,
            frame: None,
            asked: None,
            damage: Vec::new(),
            layer: None,
            scene: None,
            out: [None, None],
            front: 0,
            whole: true,
            last: Instant::now() - SLOW,
            period: SLOW,
            hidden_since: None,
            was_closing: false,
            failures: 0,
            frames: 0,
        }
    }

    /// Whether the frame in flight has taken too long.
    fn stalled(&self, now: Instant) -> bool {
        self.frame.is_some() && self.asked.is_some_and(|t| now.duration_since(t) > FRAME_STALL)
    }

    /// The picture the cube draws for this face right now.
    fn picture(&self) -> Option<&wgpu::Texture> {
        self.out[self.front].as_ref()
    }
}

/// UserData: a live session, and the workspace it watches.
pub(crate) struct LiveSessionData(pub String);

/// UserData: a live frame, and the workspace it belongs to.
pub(crate) struct LiveFrameData(pub String);

impl Dispatch2<ExtImageCopyCaptureSessionV1, OverlayState> for LiveSessionData {
    fn event(
        &self,
        state: &mut OverlayState,
        _proxy: &ExtImageCopyCaptureSessionV1,
        event: <ExtImageCopyCaptureSessionV1 as Proxy>::Event,
        _conn: &Connection,
        qh: &QueueHandle<OverlayState>,
    ) {
        use session::Event as E;
        let ws = self.0.as_str();
        match event {
            E::BufferSize { width, height } => {
                if let Some(f) = state.live.by_ws.get_mut(ws) {
                    f.size = Some((width, height));
                }
            }
            E::ShmFormat { format } => {
                // The live layer is windows on nothing: it needs an
                // alpha channel to say where it has none.
                if let Ok(wl_shm::Format::Argb8888) = format.into_result()
                    && let Some(f) = state.live.by_ws.get_mut(ws)
                {
                    f.argb = true;
                }
            }
            E::Done => state.live_opened(ws, qh),
            E::Stopped => state.live_fail(ws, "the compositor stopped the session"),
            _ => {}
        }
    }
}

impl Dispatch2<ExtImageCopyCaptureFrameV1, OverlayState> for LiveFrameData {
    fn event(
        &self,
        state: &mut OverlayState,
        _proxy: &ExtImageCopyCaptureFrameV1,
        event: <ExtImageCopyCaptureFrameV1 as Proxy>::Event,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayState>,
    ) {
        use frame::Event as E;
        let ws = self.0.as_str();
        match event {
            E::Damage { x, y, width, height } => {
                if let Some(f) = state.live.by_ws.get_mut(ws) {
                    f.damage.push((x, y, width, height));
                }
            }
            E::Ready => state.live_frame_ready(ws),
            E::Failed { reason } => state.live_fail(ws, &format!("a frame failed ({reason:?})")),
            _ => {}
        }
    }
}

impl OverlayState {
    /// Once a cube frame: the faces on screen get a session, and a
    /// frame when one is due; a frame that does not come back is given
    /// up on; a session whose face has left the screen goes after a
    /// while; and a face a close has finished with gives its session
    /// the picture the close left.
    pub(crate) fn live_tick(&mut self) {
        let Some(core) = self.cube.clone() else { return };
        let now = Instant::now();
        let (on_screen, pictures): (Vec<String>, HashMap<String, Option<wgpu::Texture>>) = {
            let c = core.borrow();
            let on_screen: Vec<String> =
                (0..c.faces.len()).filter(|&k| c.facing(k)).map(|k| c.faces[k].ws.clone()).collect();
            let pictures = c.faces.iter().map(|f| (f.ws.clone(), f.texture.clone())).collect();
            (on_screen, pictures)
        };
        let names: HashSet<&str> = on_screen.iter().map(String::as_str).collect();
        // A face a close is painting shows the effect, not its windows:
        // no frames are spent on it, and nothing of it is composited.
        let closing: HashSet<String> = self.face_closes.iter().map(|c| c.ws.clone()).collect();
        let mut asked = false;
        for ws in &names {
            if !self.live.by_ws.contains_key(*ws) && !self.live.failed.contains(*ws) {
                self.live_begin(ws, pictures.get(*ws).and_then(Option::as_ref));
                asked = true;
            }
        }
        let mut gone: Vec<String> = Vec::new();
        for ws in &names {
            let Some(f) = self.live.by_ws.get_mut(*ws) else { continue };
            // A close just ended on this face: its picture is new.
            let now_closing = closing.contains(*ws);
            if f.was_closing && !now_closing {
                f.scene = pictures.get(*ws).and_then(Option::as_ref).cloned();
            }
            f.was_closing = now_closing;
            if f.stalled(now) {
                // Asked for, and half a second later not back.
                if let Some(frame) = f.frame.take() {
                    frame.destroy();
                }
                f.failures += 1;
                f.last = now;
                f.period = SLOW;
                if f.failures >= 3 {
                    gone.push((*ws).to_string());
                }
                continue;
            }
            if now_closing {
                continue;
            }
            if f.info.is_some() && f.frame.is_none() && now.duration_since(f.last) >= f.period {
                self.live_ask(ws, now);
                asked = true;
            }
        }
        for ws in gone {
            self.live_fail(&ws, "three frames did not come back");
        }
        // The sessions and the frames go out with this cube frame, not
        // with the next event.
        if asked {
            let _ = self.conn.flush();
        }
        self.live.by_ws.retain(|ws, f| {
            if names.contains(ws.as_str()) {
                f.hidden_since = None;
                true
            } else {
                let since = *f.hidden_since.get_or_insert(now);
                now.duration_since(since) < LINGER
            }
        });
    }

    /// A session for a workspace's windows: `windows_only`, which has
    /// no layer-shell surface in it, the overlay included. The face's
    /// picture as it is now is what the live layer will go over.
    fn live_begin(&mut self, ws: &str, picture: Option<&wgpu::Texture>) {
        let fail = |this: &mut Self, why: &str| {
            log::info!("cube: live — {ws} stays as raised: {why}");
            this.live.failed.insert(ws.to_string());
        };
        let (Some(source_manager), Some(copy_manager)) =
            (self.ws_source_manager.as_ref(), self.copy_capture_manager.as_ref())
        else {
            return fail(self, "this compositor has no workspace capture source");
        };
        let Some((handle, _)) = self.ext_workspaces.iter().find(|(_, n)| n.as_deref() == Some(ws)) else {
            return fail(self, "the compositor lists no workspace by that name");
        };
        if self.gpu.is_none() {
            return fail(self, "the overlay has no GPU yet");
        }
        let qh = self.qh.clone();
        let source = source_manager.create_source(handle, CaptureMode::WindowsOnly, &qh, CaptureManagerData);
        let session = copy_manager.create_session(&source, CopyOptions::empty(), &qh, LiveSessionData(ws.to_string()));
        let mut face = LiveFace::new(source, session);
        face.scene = picture.cloned();
        self.live.by_ws.insert(ws.to_string(), face);
    }

    /// The session has said its size and its formats (it says so again
    /// if they change): the buffer is made to fit, the layer is made,
    /// and the first frame is due now.
    fn live_opened(&mut self, ws: &str, qh: &QueueHandle<Self>) {
        let said = self.live.by_ws.get(ws).filter(|f| f.argb).and_then(|f| f.size);
        let Some((width, height)) = said else {
            return self.live_fail(ws, "the session said done without a size and an alpha format");
        };
        // `self.gpu` and `self.live` are disjoint fields, both borrowed below.
        let Some(gpu) = self.gpu.as_mut() else {
            return self.live_fail(ws, "the overlay has no GPU yet");
        };
        let Some(f) = self.live.by_ws.get_mut(ws) else { return };
        let fresh = f.info != Some((width, height));
        if fresh {
            let stride = width * 4;
            let len = stride as usize * height as usize;
            let pool = match f.pool.take() {
                Some(mut pool) => pool.resize(len).map(|_| pool).map_err(|e| e.to_string()),
                None => RawPool::new(len, &self.shm).map_err(|e| e.to_string()),
            };
            let Ok(pool) = pool else {
                return self.live_fail(ws, "could not make the shared-memory pool");
            };
            f.buffer = None;
            f.stride = stride;
            f.pool = Some(pool);
        }
        if f.buffer.is_none() {
            let stride = f.stride;
            f.buffer = Some(f.pool.as_mut().expect("the pool was just made").create_buffer(
                0,
                width as i32,
                height as i32,
                stride as i32,
                wl_shm::Format::Argb8888,
                CaptureBufferData,
                qh,
            ));
        }
        if fresh || f.layer.is_none() {
            f.layer = Some(gpu.new_target(width, height));
            // A new layer has nothing in it yet: the next frame is all of it.
            f.whole = true;
        }
        f.info = Some((width, height));
        f.last = Instant::now() - f.period;
        log::info!("cube: live — watching {ws}'s windows ({width}×{height})");
    }

    /// A frame, when none is in flight and one is due.
    fn live_ask(&mut self, ws: &str, now: Instant) {
        let qh = self.qh.clone();
        let Some(f) = self.live.by_ws.get_mut(ws) else { return };
        let Some((width, height)) = f.info else { return };
        let frame = f.session.create_frame(&qh, LiveFrameData(ws.to_string()));
        // A buffer's first capture is the whole buffer, the protocol
        // insists; after that the compositor updates what changed since
        // the last frame, and says what that was.
        frame.attach_buffer(f.buffer.as_ref().expect("the buffer was made with the session's info"));
        if f.whole {
            frame.damage_buffer(0, 0, width as i32, height as i32);
        }
        frame.capture();
        f.frame = Some(frame);
        f.asked = Some(now);
        f.damage.clear();
    }

    /// The frame is ready: what the compositor says changed goes into
    /// the live layer; the layer is laid over the scene into the face's
    /// next picture; and the face is asked sooner or later accordingly.
    fn live_frame_ready(&mut self, ws: &str) {
        let now = Instant::now();
        let Some(f) = self.live.by_ws.get_mut(ws) else { return };
        let Some(frame) = f.frame.take() else { return };
        frame.destroy();
        let Some((width, height)) = f.info else { return };
        let whole = std::mem::take(&mut f.whole);
        let rects: Vec<(u32, u32, u32, u32)> = if whole {
            vec![(0, 0, width, height)]
        } else {
            std::mem::take(&mut f.damage)
                .into_iter()
                .filter_map(|(x, y, w, h)| clipped(x, y, w, h, width, height))
                .collect()
        };
        if rects.is_empty() {
            // Nothing changed: ask less often, up to a point.
            f.period = (f.period * 2).min(SLOW);
            f.last = now;
            return;
        }
        let uploads = coalesce(rects, width, height);
        let regions = uploads.len();
        let closing = self.face_closes.iter().any(|c| c.ws == ws);
        let composited = {
            let Some(layer) = f.layer.as_ref() else { return };
            let stride = f.stride;
            let Some(pool) = f.pool.as_mut() else { return };
            let mmap = pool.mmap();
            let bytes: &[u8] = &mmap[..];
            let Some(gpu) = self.gpu.as_mut() else { return };
            for region in uploads {
                gpu.write_region(layer, region.into(), stride, bytes);
            }
            // A close is painting this face: the effect is its picture
            // until the close is over; the layer waits. (A face with no
            // scene has nothing for the layer to go over.)
            match (closing, f.scene.as_ref()) {
                (false, Some(scene)) => {
                    let back = 1 - f.front;
                    if f.out[back].is_none() {
                        f.out[back] = Some(gpu.new_target(width, height));
                    }
                    let target = f.out[back].as_ref().expect("made just above");
                    let full = [0.0, 0.0, width as f32, height as f32];
                    let ops = [
                        DrawOp::Texture { texture: scene, rect: full, alpha: 1.0 },
                        DrawOp::Texture { texture: layer, rect: full, alpha: 1.0 },
                    ];
                    gpu.render_to_texture(target, &ops).is_ok()
                }
                _ => false,
            }
        };
        if composited {
            f.front = 1 - f.front;
        }
        f.period = FAST;
        f.last = now;
        f.frames += 1;
        if composited && let Some(picture) = f.picture().cloned() {
            let core = self.cube.clone();
            if let Some(core) = core
                && let Some(face) = core.borrow_mut().faces.iter_mut().find(|face| face.ws == ws)
            {
                face.texture = Some(picture);
            }
        }
        if f.frames == 1 {
            log::info!("cube: live — {ws}'s windows are coming ({width}×{height})");
        }
        log::debug!("cube: live — {ws}, frame {}, {} region(s)", f.frames, regions);
    }

    /// The session is no good: it goes, and the face stays as it is.
    fn live_fail(&mut self, ws: &str, why: &str) {
        if self.live.by_ws.remove(ws).is_some() {
            log::info!("cube: live — {ws} stays as raised: {why}");
        }
        self.live.failed.insert(ws.to_string());
    }

    // ---- a dragged window, live ---------------------------------------

    /// The drag begins: the cloth's picture becomes a texture of the
    /// window's own, seeded with the capture, that its live frames are
    /// written into. If it cannot, a line in the journal says why, and
    /// the cloth keeps the capture it was given.
    pub(crate) fn drag_live_begin(&mut self, address: &str, capture: &crate::gpu::Capture, picture: crate::anim::drag::Picture) {
        let give_up = |why: &str| log::info!("drag: live — the cloth keeps the capture: {why}");
        let Some(handle) = handle_of(address) else {
            return give_up("not a window address");
        };
        if self.toplevel_export.is_none() {
            return give_up("this compositor has no toplevel export");
        }
        let Some(gpu) = self.gpu.as_mut() else {
            return give_up("the overlay has no GPU yet");
        };
        let [width, height] = capture.size;
        let live = gpu.new_target(width, height);
        let ops = [DrawOp::Texture { texture: &capture.texture, rect: [0.0, 0.0, width as f32, height as f32], alpha: 1.0 }];
        if width == 0 || height == 0 || gpu.render_to_texture(&live, &ops).is_err() {
            return give_up("could not seed the cloth's picture from the capture");
        }
        *picture.borrow_mut() = live.clone();
        self.drag_live = Some(LiveWindow::new(handle, picture));
        log::info!("drag: live — the cloth shows {address} as it is now");
        self.drag_live_ask();
    }

    /// The drag is over, however it went.
    pub(crate) fn drag_live_end(&mut self) {
        if let Some(w) = self.drag_live.take() {
            log::info!("drag: live — over, {} frame(s)", w.frames);
        }
    }

    /// Once a daemon frame while a drag is live.
    pub(crate) fn drag_live_tick(&mut self) {
        let now = Instant::now();
        let due = self.drag_live.as_ref().is_some_and(|w| w.frame.is_none() && now >= w.next);
        let stalled = self.drag_live.as_ref().is_some_and(|w| w.state.stalled(now, w.frame.is_some()));
        if stalled {
            // Asked for, and half a second later not back. Given up on:
            // the next frame is a fresh ask — twice; the third time the
            // cloth keeps what it has.
            log::info!("drag: live — a frame did not come back; asking again");
            let give_up = match self.drag_live.as_mut() {
                Some(w) => {
                    if let Some(frame) = w.frame.take() {
                        frame.destroy();
                    }
                    w.failures += 1;
                    w.next = now + RETRY;
                    w.failures >= 3
                }
                None => false,
            };
            if give_up {
                self.drag_live_drop("three frames stalled or failed");
            }
            return;
        }
        if due {
            self.drag_live_ask();
        }
    }

    /// Ask the compositor for the window as it is.
    fn drag_live_ask(&mut self) {
        let (Some(manager), Some(w)) = (self.toplevel_export.as_ref(), self.drag_live.as_mut()) else { return };
        if w.frame.is_some() {
            return;
        }
        let qh = self.qh.clone();
        w.state.begin(Instant::now());
        w.frame = Some(manager.capture_toplevel(0, w.handle, &qh, LiveWindowData));
        let _ = self.conn.flush();
    }

    /// The frame said what buffer it wants: the buffer is made to fit
    /// (the compositor's stride, not ours), and the copy is asked for —
    /// of the window as it is, not held for a change a hidden window
    /// never seems to have.
    fn drag_live_buffer(&mut self, format: WEnum<wl_shm::Format>, width: u32, height: u32, stride: u32, qh: &QueueHandle<Self>) {
        let Ok(format) = format.into_result() else {
            return self.drag_live_drop("a frame offered a format wl_shm does not know");
        };
        let Some(w) = self.drag_live.as_mut() else { return };
        // A frame may say `buffer` more than once (a type a buffer
        // each); the copy is asked for on the first, and a second ask
        // is a protocol error. True of *this* frame: the next begins
        // with nothing said.
        if !w.state.wants_buffer() {
            return;
        }
        if width == 0 || height == 0 || stride < width * 4 {
            return self.drag_live_drop("a frame offered no sensible buffer");
        }
        // A window that changed size under the cloth: the next frame is
        // the new size, so the picture becomes one of it — the sheet
        // stretches the old one until then (`tick_drag_follow`), as it
        // always did.
        let extent = w.picture.borrow().size();
        if (width, height) != (extent.width, extent.height) {
            let Some(gpu) = self.gpu.as_mut() else { return self.drag_live_drop("the overlay has no GPU yet") };
            let fresh = gpu.new_target(width, height);
            *w.picture.borrow_mut() = fresh;
            log::info!("drag: live — the window is {width}×{height} now; the picture follows");
        }
        if w.made != Some((width, height, stride)) {
            let len = stride as usize * height as usize;
            let pool = match w.pool.take() {
                Some(mut pool) => pool.resize(len).map(|_| pool).map_err(|e| e.to_string()),
                None => RawPool::new(len, &self.shm).map_err(|e| e.to_string()),
            };
            let Ok(pool) = pool else {
                return self.drag_live_drop("could not make the shared-memory pool");
            };
            w.buffer = None;
            w.made = Some((width, height, stride));
            w.pool = Some(pool);
        }
        if w.buffer.is_none() {
            w.buffer = Some(w.pool.as_mut().expect("the pool was just made").create_buffer(
                0,
                width as i32,
                height as i32,
                stride as i32,
                format,
                CaptureBufferData,
                qh,
            ));
        }
        w.state.shm = Some((format, width, height, stride));
        // `ignore_damage` set: the copy comes at once, and says nothing
        // of what changed — so every frame is all of it.
        w.frame.as_ref().expect("the frame that said this").copy(w.buffer.as_ref().expect("the buffer was just made"), 1);
        let _ = self.conn.flush();
    }

    /// The frame is ready: all of it goes into the cloth's picture, and
    /// the next is due a frame later.
    fn drag_live_ready(&mut self) {
        let now = Instant::now();
        let Some(w) = self.drag_live.as_mut() else { return };
        let Some(frame) = w.frame.take() else { return };
        frame.destroy();
        let Some((format, width, height, stride)) = w.state.shm else { return };
        // Nothing was held for damage, so nothing says what changed: a
        // damage event is not sent with `ignore_damage`. All of it, in
        // one write. (Should the compositor say anyway, it is obeyed.)
        let said: Vec<(u32, u32, u32, u32)> = std::mem::take(&mut w.state.damage)
            .into_iter()
            .filter_map(|(x, y, rw, rh)| clipped(x as i32, y as i32, rw as i32, rh as i32, width, height))
            .collect();
        let uploads = if said.is_empty() { vec![(0, 0, width, height)] } else { coalesce(said, width, height) };
        let regions = uploads.len();
        let texture = w.picture.borrow().clone();
        // An XRGB frame's fourth byte is not alpha: the rows are repacked
        // opaque on the way, into the window's own scratch.
        let opaque = format != wl_shm::Format::Argb8888;
        {
            let mmap = w.pool.as_mut().expect("the pool was made with the buffer").mmap();
            let bytes: &[u8] = &mmap[..];
            let Some(gpu) = self.gpu.as_mut() else { return };
            for (x, y, rw, rh) in uploads {
                if opaque {
                    let mut rows = std::mem::take(&mut w.scratch);
                    rows.resize(rw as usize * rh as usize * 4, 0);
                    for row in 0..rh as usize {
                        let from = (y as usize + row) * stride as usize + x as usize * 4;
                        let to = row * rw as usize * 4;
                        rows[to..to + rw as usize * 4].copy_from_slice(&bytes[from..from + rw as usize * 4]);
                        for px in rows[to..to + rw as usize * 4].chunks_exact_mut(4) {
                            px[3] = 0xff;
                        }
                    }
                    gpu.write_region(&texture, [x, y, rw, rh], rw * 4, &rows);
                    w.scratch = rows;
                } else {
                    gpu.write_region(&texture, [x, y, rw, rh], stride, bytes);
                }
            }
        }
        w.next = now + FRAME;
        w.frames += 1;
        if w.frames == 1 {
            log::info!("drag: live — the window's frames are coming ({width}×{height}, {})", if opaque { "xrgb" } else { "argb" });
        }
        log::debug!("drag: live — frame {}, {} region(s)", w.frames, regions);
    }

    /// A frame failed: a few are borne, then the cloth keeps its capture.
    fn drag_live_failed(&mut self) {
        let Some(w) = self.drag_live.as_mut() else { return };
        if let Some(frame) = w.frame.take() {
            frame.destroy();
        }
        w.failures += 1;
        if w.failures >= 3 {
            self.drag_live_drop("three frames failed");
        } else {
            w.next = Instant::now() + RETRY;
        }
    }

    fn drag_live_drop(&mut self, why: &str) {
        if let Some(w) = self.drag_live.take() {
            log::info!("drag: live — the cloth keeps what it has: {why}");
            let _ = w;
        }
    }
}

/// UserData: a dragged window's live frame.
pub(crate) struct LiveWindowData;

/// How often a dragged window is asked for a frame: thirty a second.
const FRAME: Duration = Duration::from_millis(33);

/// What is true of the frame in flight, and of nothing longer.
#[derive(Default)]
struct FrameState {
    /// What the frame said of its buffer: format, width, height, stride.
    shm: Option<(wl_shm::Format, u32, u32, u32)>,
    damage: Vec<(u32, u32, u32, u32)>,
    /// When the frame was asked for.
    asked: Option<Instant>,
}

impl FrameState {
    /// A frame is asked for. Everything it will say is the frame's own:
    /// the buffer it wants has not been said yet, whatever the last
    /// frame said. (It was here that the first live drag froze: the
    /// once-a-frame guard was never cleared for the next frame, so the
    /// second frame's buffer was refused and its copy never asked.)
    fn begin(&mut self, now: Instant) {
        self.shm = None;
        self.damage.clear();
        self.asked = Some(now);
    }

    /// Whether the frame in flight is waiting for its buffer to be said
    /// — true until the first `buffer` event, false for the rest.
    fn wants_buffer(&self) -> bool {
        self.shm.is_none()
    }

    /// Whether a frame in flight has taken too long.
    fn stalled(&self, now: Instant, in_flight: bool) -> bool {
        in_flight && self.asked.is_some_and(|t| now.duration_since(t) > FRAME_STALL)
    }
}

/// A dragged window, live: the cloth samples `picture`, and the
/// window's own frames are written into it.
pub(crate) struct LiveWindow {
    handle: u32,
    /// The cloth's picture, shared with it — swapped for one of a new
    /// size when the window changes size under the cloth.
    picture: crate::anim::drag::Picture,
    frame: Option<HyprlandToplevelExportFrameV1>,
    /// The frame in flight's own.
    state: FrameState,
    /// The width, height and stride the pool and buffer were made for.
    made: Option<(u32, u32, u32)>,
    pool: Option<RawPool>,
    buffer: Option<wayland_client::protocol::wl_buffer::WlBuffer>,
    /// When to ask for the next frame.
    next: Instant,
    failures: u8,
    frames: u64,
    /// Rows repacked on the way (an XRGB frame's alpha byte is not
    /// alpha; the cloth's picture is opaque).
    scratch: Vec<u8>,
}

impl LiveWindow {
    fn new(handle: u32, picture: crate::anim::drag::Picture) -> Self {
        LiveWindow {
            handle,
            picture,
            frame: None,
            state: FrameState::default(),
            made: None,
            pool: None,
            buffer: None,
            next: Instant::now(),
            failures: 0,
            frames: 0,
            scratch: Vec::new(),
        }
    }
}

/// The protocol takes Hyprland's own view handle: the low 32 bits of
/// the window's address (ViewQuery.cpp: `handle`).
pub(crate) fn handle_of(address: &str) -> Option<u32> {
    u64::from_str_radix(address.trim_start_matches("0x"), 16)
        .ok()
        .map(|a| (a & 0xFFFF_FFFF) as u32)
        .filter(|h| *h != 0)
}

impl Dispatch2<HyprlandToplevelExportFrameV1, OverlayState> for LiveWindowData {
    fn event(
        &self,
        state: &mut OverlayState,
        _proxy: &HyprlandToplevelExportFrameV1,
        event: <HyprlandToplevelExportFrameV1 as Proxy>::Event,
        _conn: &Connection,
        qh: &QueueHandle<OverlayState>,
    ) {
        use tex_frame::Event as E;
        match event {
            E::Buffer { format, width, height, stride } => state.drag_live_buffer(format, width, height, stride, qh),
            E::Damage { x, y, width, height } => {
                if let Some(w) = state.drag_live.as_mut() {
                    w.state.damage.push((x, y, width, height));
                }
            }
            E::Ready { .. } => state.drag_live_ready(),
            E::Failed => state.drag_live_failed(),
            _ => {}
        }
    }
}

/// A damage rectangle kept to what is on the buffer, and dropped when
/// nothing of it is.
fn clipped(x: i32, y: i32, w: i32, h: i32, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    let (x0, y0) = (x.max(0) as u32, y.max(0) as u32);
    let (x1, y1) = ((x + w).max(0) as u32, (y + h).max(0) as u32);
    let (x1, y1) = (x1.min(width), y1.min(height));
    (x1 > x0 && y1 > y0).then(|| (x0, y0, x1 - x0, y1 - y0))
}

/// Damage comes as many small rectangles; one write of their bounds is
/// cheaper than many — up to twice the area, past which they go as they
/// came.
fn coalesce(rects: Vec<(u32, u32, u32, u32)>, width: u32, height: u32) -> Vec<(u32, u32, u32, u32)> {
    if rects.len() <= 1 {
        return rects;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (width, height, 0, 0);
    let mut area = 0u64;
    for &(x, y, w, h) in &rects {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x + w);
        y1 = y1.max(y + h);
        area += w as u64 * h as u64;
    }
    let bounds = ((x1 - x0) as u64) * ((y1 - y0) as u64);
    if bounds <= 2 * area {
        vec![(x0, y0, x1 - x0, y1 - y0)]
    } else {
        rects
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_is_kept_to_the_buffer() {
        assert_eq!(clipped(-10, -10, 30, 30, 100, 100), Some((0, 0, 20, 20)));
        assert_eq!(clipped(90, 90, 30, 30, 100, 100), Some((90, 90, 10, 10)));
        assert_eq!(clipped(100, 0, 30, 30, 100, 100), None, "past the edge");
        assert_eq!(clipped(0, 0, 0, 30, 100, 100), None, "empty");
    }

    #[test]
    fn damage_is_coalesced_when_it_is_worth_it() {
        // A window repainting as a hundred strips: their bounds.
        let strips: Vec<_> = (0..100).map(|i| (10, i, 80, 1)).collect();
        assert_eq!(coalesce(strips, 100, 100), vec![(10, 0, 80, 100)]);
        // Two far corners: as they came.
        assert_eq!(coalesce(vec![(0, 0, 5, 5), (95, 95, 5, 5)], 100, 100), vec![(0, 0, 5, 5), (95, 95, 5, 5)]);
        assert_eq!(coalesce(vec![(3, 4, 5, 6)], 100, 100), vec![(3, 4, 5, 6)]);
    }

    #[test]
    fn every_frame_wants_its_buffer_said_once() {
        // The first live drag froze on this: the once-a-frame guard was
        // never cleared for the next frame, so the second frame's buffer
        // was refused and its copy never asked for — "over, 1 frame(s)".
        let mut state = FrameState::default();
        let now = Instant::now();
        assert!(state.wants_buffer(), "a frame begins with nothing said");
        state.begin(now);
        assert!(state.wants_buffer());
        state.shm = Some((wl_shm::Format::Argb8888, 10, 10, 40));
        assert!(!state.wants_buffer(), "a second buffer event for the same frame is refused");
        state.begin(now + FRAME);
        assert!(state.wants_buffer(), "and the next frame's first is the first again");
        // The net under that class of mistake.
        assert!(!state.stalled(now + FRAME, false), "no frame in flight is not a stall");
        assert!(!state.stalled(now + FRAME + FRAME_STALL / 2, true), "a while in flight is not yet");
        assert!(state.stalled(now + FRAME + FRAME_STALL + Duration::from_millis(1), true), "past half a second in flight is");
    }

    #[test]
    fn a_window_address_is_its_views_handle() {
        // ViewQuery.cpp: the low 32 bits of the address.
        assert_eq!(handle_of("0x5628aded6310"), Some(0xaded6310));
        assert_eq!(handle_of(""), None, "nothing is no address");
        assert_eq!(handle_of("0x555500000000"), None, "and neither is what has zero for its handle");
        assert_eq!(handle_of("not an address"), None);
        assert_eq!(handle_of("0x100000000"), None, "a handle of zero is no window's");
    }

    #[test]
    fn a_still_face_is_asked_less_and_less_often() {
        let mut period = FAST;
        for _ in 0..10 {
            period = (period * 2).min(SLOW);
        }
        assert_eq!(period, SLOW, "and no slower than that");
        assert!(FAST.as_millis() >= 16, "fast enough to read as moving");
    }
}
