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

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::shm::raw::RawPool;
use wayland_client::protocol::wl_shm;
use wayland_client::{Connection, Proxy, QueueHandle};

use super::ext_protocols::copy::ext_image_copy_capture_frame_v1::{self as frame, ExtImageCopyCaptureFrameV1};
use super::ext_protocols::copy::ext_image_copy_capture_manager_v1::Options as CopyOptions;
use super::ext_protocols::copy::ext_image_copy_capture_session_v1::{self as session, ExtImageCopyCaptureSessionV1};
use super::ext_protocols::source::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use super::ext_protocols::ws_source::hyprland_workspace_image_capture_source_manager_v1::CaptureMode;
use super::{CaptureBufferData, CaptureManagerData, OverlayState};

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
    /// The frame in flight; a session has one at a time.
    frame: Option<ExtImageCopyCaptureFrameV1>,
    /// What the compositor says changed in it.
    damage: Vec<(i32, i32, i32, i32)>,
    /// The workspace's windows, transparent elsewhere.
    texture: Option<wgpu::Texture>,
    /// The next frame is the buffer's first: all of it is wanted.
    whole: bool,
    last: Instant,
    period: Duration,
    hidden_since: Option<Instant>,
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
            damage: Vec::new(),
            texture: None,
            whole: true,
            last: Instant::now() - SLOW,
            period: SLOW,
            hidden_since: None,
            frames: 0,
        }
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
    /// frame when one is due; a session whose face has left the screen
    /// goes after a while; and the core learns each face's live layer —
    /// none, while a close is painting that face.
    pub(crate) fn live_tick(&mut self) {
        let Some(core) = self.cube.clone() else { return };
        let now = Instant::now();
        let on_screen: Vec<String> = {
            let c = core.borrow();
            (0..c.faces.len()).filter(|&k| c.facing(k)).map(|k| c.faces[k].ws.clone()).collect()
        };
        let names: HashSet<&str> = on_screen.iter().map(String::as_str).collect();
        // A face a close is painting shows the effect, not its windows:
        // its live layer is set aside, and no frames are spent on it.
        let closing: HashSet<String> = self.face_closes.iter().map(|c| c.ws.clone()).collect();
        let mut asked = false;
        for ws in &names {
            if !self.live.by_ws.contains_key(*ws) && !self.live.failed.contains(*ws) {
                self.live_begin(ws);
                asked = true;
            }
        }
        for ws in &names {
            if closing.contains(*ws) {
                continue;
            }
            asked |= self.live_ask(ws, now);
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
        let mut c = core.borrow_mut();
        for face in c.faces.iter_mut() {
            face.live = if closing.contains(&face.ws) {
                None
            } else {
                self.live.by_ws.get(&face.ws).and_then(|f| f.texture.clone())
            };
        }
    }

    /// A session for a workspace's windows: `windows_only`, which has
    /// no layer-shell surface in it, the overlay included.
    fn live_begin(&mut self, ws: &str) {
        let fail = |this: &mut Self, why: &str| {
            log::info!("cube: live — {ws} stays as raised: {why}");
            this.live.failed.insert(ws.to_string());
        };
        let (Some(source_manager), Some(copy_manager)) = (self.ws_source_manager.as_ref(), self.copy_capture_manager.as_ref()) else {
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
        self.live.by_ws.insert(ws.to_string(), LiveFace::new(source, session));
    }

    /// The session has said its size and its formats (it says so again
    /// if they change): the buffer is made to fit, and the first frame
    /// is due now.
    fn live_opened(&mut self, ws: &str, qh: &QueueHandle<Self>) {
        let said = self.live.by_ws.get(ws).filter(|f| f.argb).and_then(|f| f.size);
        let Some((width, height)) = said else {
            return self.live_fail(ws, "the session said done without a size and an alpha format");
        };
        // `self.shm`, `self.gpu` and `self.live` are disjoint fields,
        // all borrowed below.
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
                // (`f` and `gpu` are spent here, so the whole of self is
                // the session's to take again.)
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
        if fresh || f.texture.is_none() {
            f.texture = Some(gpu.new_target(width, height));
        }
        f.info = Some((width, height));
        f.whole = true;
        f.last = Instant::now() - f.period;
        log::info!("cube: live — watching {ws}'s windows ({width}×{height})");
    }

    /// A frame, when none is in flight and one is due. Whether one was
    /// asked for.
    fn live_ask(&mut self, ws: &str, now: Instant) -> bool {
        if !self.live.by_ws.get(ws).is_some_and(|f| f.info.is_some() && f.frame.is_none() && now.duration_since(f.last) >= f.period) {
            return false;
        }
        let qh = self.qh.clone();
        let Some(f) = self.live.by_ws.get_mut(ws) else { return false };
        let Some((width, height)) = f.info else { return false };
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
        f.damage.clear();
        true
    }

    /// The frame is ready: what the compositor says changed goes into
    /// the live layer, and the face is asked sooner or later accordingly.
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
            std::mem::take(&mut f.damage).into_iter().filter_map(|(x, y, w, h)| clipped(x, y, w, h, width, height)).collect()
        };
        if rects.is_empty() {
            // Nothing changed: ask less often, up to a point.
            f.period = (f.period * 2).min(SLOW);
            f.last = now;
            return;
        }
        let uploads = coalesce(rects, width, height);
        let regions = uploads.len();
        let Some(texture) = f.texture.as_ref() else { return };
        let stride = f.stride;
        let Some(pool) = f.pool.as_mut() else { return };
        let mmap = pool.mmap();
        let bytes: &[u8] = &mmap[..];
        let Some(gpu) = self.gpu.as_mut() else { return };
        for region in uploads {
            gpu.write_region(texture, region.into(), stride, bytes);
        }
        f.period = FAST;
        f.last = now;
        f.frames += 1;
        log::debug!("cube: live — {ws}, frame {}, {} region(s)", f.frames, regions);
    }

    /// The session is no good: it goes, and the face stays as raised.
    fn live_fail(&mut self, ws: &str, why: &str) {
        if self.live.by_ws.remove(ws).is_some() {
            log::info!("cube: live — {ws} stays as raised: {why}");
        }
        self.live.failed.insert(ws.to_string());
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
    fn a_still_face_is_asked_less_and_less_often() {
        let mut period = FAST;
        for _ in 0..10 {
            period = (period * 2).min(SLOW);
        }
        assert_eq!(period, SLOW, "and no slower than that");
        assert!(FAST.as_millis() >= 16, "fast enough to read as moving");
    }
}
