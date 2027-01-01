// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `cube` — the interactive cube: the monitor's workspaces on the faces
//! of a die, turned by the hand. The old Compiz cube. Less an animation
//! the daemon plays than a mode it hosts: [`CubeCore`] is the state,
//! shared (`Rc<RefCell<_>>`, like the drag cloth's) between the
//! animation that draws it and the daemon, which feeds it the pointer
//! and the scenes and does the workspace switch when the cube comes
//! back flat.
//!
//! The solid is a die with its corners cut off (`anim::die`), the
//! soccer-ball family: a workspace to each of its big faces, all the
//! same polygon — hexagons, octagons, decagons — and the little faces
//! where the corners were as seams; the hand turns any face to the
//! front. Its orientation
//! is one quaternion, `q`; a face is front when the solid is at that
//! face's rest rotation, and the snap from wherever the hand left it is
//! the shortest way there.
//!
//! The hand: a drag is a trackball — it turns the solid about the
//! axis across the hand's motion in the screen; the wheel goes one
//! workspace on and the cube stays up; a single click never commits —
//! a drag's release snaps to the nearest face and stays — and a
//! double-click is what selects the face in front.
//!
//! Each face is its workspace's image stretched to fit it, whole
//! (`anim::die`: the morph); and the one place the image must fit
//! exactly is the instant the cube leaves the real screen and the
//! instant it lands on it, since the overlay is opaque. So the face
//! the cube is entering from or landing on is drawn with its outline
//! relaxed toward its image rectangle (`landing`, `drawn`) until, flat,
//! it is the screen, pixel for pixel — from a triangle as from a side.
//! The pick (`CubeCore::pick`) is a ray against the very triangles the
//! shader rasterizes, culled by the same test, so the two agree.
//!
//! While the cube is up the camera sits over a cut corner of the die
//! (`seat`, `view`): as a die on a table, the face it would land on and
//! its identical neighbours around it, the seam between them at the
//! middle. Viewed square-on, a cube is a rectangle with a lid. The corner
//! is the camera's, not the die's — the hand turns the die under a
//! camera that stays — and it gives way as the cube comes in.
//!
//! A window closed in cube space ([`CubeCore::pick`] finds it) can
//! empty its workspace, and the workspace goes: the solid re-forms
//! around what is left ([`CubeCore::workspace_gone`]) — it recedes and
//! fades, is re-made, and comes back with the same workspace in front.
//!
//! The look is hyprimate's cube's — its focal length (`FOCAL`), the
//! bluish light on a face, the colours of its caps, `zoom` as a
//! parameter. hyprimate's cube is a quarter turn between two faces on
//! a timer; the dice and the grab are this daemon's own.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use bytemuck::Zeroable;

use super::die::{die_for, Die, Quat};
use super::Animation;
use crate::gpu::{CubeDraw, CubeUniforms, CUBE_MAX_FACES, DrawOp, FaceUniforms};

/// hyprimate's `SOLID_FOCAL`: the distance, in half-heights, at which
/// a face front-on fills the screen.
pub const FOCAL: f32 = 3.4;

const HALF: f32 = std::f32::consts::FRAC_PI_2;

/// How far the hand must move, px, before it is a drag and not a click.
const CLICK_SLACK: f32 = 6.0;

/// Half of a re-form: the solid recedes and fades, then is back.
const REFORM_HALF_MS: u64 = 200;

/// How far the solid recedes to re-form, in half-heights.
const REFORM_RECEDE: f32 = 3.2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubeParams {
    /// How far back the camera goes when the cube is up, 0..1.
    pub zoom: f32,
    /// How far toward the corner of the die the camera sits while the
    /// cube is up, 0..1: 1 over the corner — as a die on a table, the
    /// face it would land on and its neighbours around it — and none
    /// flat, where the face is the screen. (Viewed square-on, a cube is
    /// a rectangle with a lid and a tetrahedron a lone triangle.)
    pub corner: f32,
    /// Pixels of a drag that turn the solid a quarter turn.
    pub px_per_face: f32,
    /// The zoom out, and back in.
    pub enter_ms: u64,
    /// The turn to a face once the hand lets go, or the wheel steps.
    pub snap_ms: u64,
    /// How long the cube stays flat on the new face after the switch:
    /// the compositor's own workspace animation plays underneath.
    pub hold_ms: u64,
    /// Seconds without input before the cube selects the face in front
    /// by itself. Long: the wheel keeps the cube up to be looked at
    /// between notches.
    pub idle_s: u64,
    /// Two clicks closer together than this select the face in front.
    pub double_click_ms: u64,
    /// While the cube is up, the faces on screen show their windows as
    /// they are now (`live.rs`).
    pub live: bool,
}

impl Default for CubeParams {
    fn default() -> Self {
        CubeParams {
            zoom: 0.5,
            corner: 1.0,
            px_per_face: 360.0,
            enter_ms: 350,
            snap_ms: 300,
            hold_ms: 250,
            idle_s: 30,
            double_click_ms: 400,
            live: true,
        }
    }
}

/// A face: a workspace and its scene, when it has been captured.
#[derive(Clone)]
pub struct Face {
    /// The workspace's id — for the day a face shows its number.
    #[allow(dead_code)]
    pub id: i64,
    pub ws: String,
    /// What the cube draws for the face: its scene as it was raised —
    /// its workspace, wallpaper and all — with, while a live session
    /// has it (`live.rs`), its windows as they are now laid over it.
    pub texture: Option<wgpu::Texture>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stage {
    /// Zooming out from the flat screen; a drag may already hold it.
    Entering { t0: Instant },
    /// Up, waiting for the hand.
    Up,
    /// Turning to a face, the shortest way; `leave` then zooms back in.
    Snapping { from: Quat, to: Quat, face: usize, from_dist: f32, e: f32, t0: Instant, leave: bool },
    /// A workspace went while the cube was up. First half: the solid
    /// recedes and fades; then it is re-made around what is left, the
    /// same workspace in front; second half: back. A select asked
    /// meanwhile leaves when it is.
    Reforming { t0: Instant, swapped: bool },
    /// Zooming back in to the face it chose.
    Leaving { t0: Instant },
    /// Flat on its chosen face, waiting for the daemon to switch.
    Settled,
    /// Flat, switched, letting the compositor's own animation finish.
    Holding { until: Instant },
    Done,
}

pub struct CubeCore {
    /// Every workspace, in ring order: the die's first faces, in that
    /// order.
    pub faces: Vec<Face>,
    pub die: Die,
    /// The solid's orientation: body → view.
    pub q: Quat,
    /// The workspace the cube was raised on.
    came_from: usize,
    /// 0 flat, 1 the cube's distance.
    pub out: f32,
    /// The band's width over its height.
    pub aspect: f32,
    /// The band between the bars, buffer px from the top; `None`: the
    /// whole surface.
    pub band: Option<(u32, u32)>,
    /// The surface, buffer px.
    pub size: [u32; 2],
    pub params: CubeParams,
    /// A button is down on the cube.
    pub holding: bool,
    /// How far the hand has moved since the button went down: a click
    /// is not a drag.
    travelled: f32,
    pub stage: Stage,
    pub last_event: Instant,
    /// When the last click was, for the one after it.
    last_click: Option<Instant>,
    /// How far the solid sits back while it re-forms, in half-heights,
    /// and how bright its faces are meanwhile (1: as they are).
    recede: f32,
    dim: f32,
    /// The face a re-form leaves in front, in the new die.
    reform_front: Option<usize>,
    /// A select asked during a re-form: the cube leaves once the solid
    /// is back.
    leave_after: bool,
}

fn frac(d: Duration, ms: u64) -> f32 {
    (d.as_secs_f32() * 1000.0 / ms.max(1) as f32).min(1.0)
}

fn ease_in_out(u: f32) -> f32 {
    if u < 0.5 {
        2.0 * u * u
    } else {
        1.0 - (-2.0 * u + 2.0).powi(2) / 2.0
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// Where the ray from `o` along `d` meets the triangle `a b c`: its
/// distance in `d`s, and the point. Either winding — the faces the
/// shader culls are culled before this, by their own normals.
fn ray_triangle(o: [f32; 3], d: [f32; 3], [a, b, c]: [[f32; 3]; 3]) -> Option<(f32, [f32; 3])> {
    let (e1, e2) = (sub(b, a), sub(c, a));
    let p = cross(d, e2);
    let det = dot(e1, p);
    if det.abs() < 1e-9 {
        return None;
    }
    let inv = 1.0 / det;
    let t0 = sub(o, a);
    let u = dot(t0, p) * inv;
    let q = cross(t0, e1);
    let v = dot(d, q) * inv;
    let t = dot(e2, q) * inv;
    if u < -1e-6 || v < -1e-6 || u + v > 1.0 + 1e-6 || t <= 1e-6 {
        return None;
    }
    Some((t, add(add(scale(a, 1.0 - u - v), scale(b, u)), scale(c, v))))
}

impl CubeCore {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        faces: Vec<Face>,
        current: usize,
        params: CubeParams,
        aspect: f32,
        band: Option<(u32, u32)>,
        size: [u32; 2],
        holding: bool,
        now: Instant,
    ) -> Self {
        let die = die_for(faces.len(), aspect);
        let came_from = current.min(faces.len().saturating_sub(1));
        // Flat on the workspace the cube was raised on.
        CubeCore {
            q: die.faces[came_from].rest,
            die,
            came_from,
            faces,
            out: 0.0,
            aspect,
            band,
            size,
            params,
            holding,
            travelled: 0.0,
            stage: Stage::Entering { t0: now },
            last_event: now,
            last_click: None,
            recede: 0.0,
            dim: 1.0,
            reform_front: None,
            leave_after: false,
        }
    }

    /// How far the solid is from resting on `face`, radians.
    fn off(&self, face: usize) -> f32 {
        self.die.faces[face].rest.conj().then(self.q).angle()
    }

    /// The workspace face nearest to the front: the one whose rest
    /// orientation is fewest degrees from the solid's.
    pub fn front(&self) -> Option<usize> {
        (0..self.faces.len()).min_by(|&a, &b| self.off(a).total_cmp(&self.off(b)).then(a.cmp(&b)))
    }

    /// Where it is going: a turn in flight keeps its destination, so a
    /// click mid-turn means the face the wheel chose, not the one it
    /// half left — and a re-form ends with its own front.
    pub fn destination(&self) -> Option<usize> {
        match self.stage {
            Stage::Snapping { face, .. } => Some(face),
            Stage::Reforming { .. } => self.reform_front,
            _ => self.front(),
        }
    }

    /// The camera's distance when flat on `face`: its plane is `FOCAL`
    /// away, where its image is the screen, pixel for pixel.
    fn flat_dist(&self, face: usize) -> f32 {
        self.die.faces[face].apothem + FOCAL
    }

    /// Flat on the farthest of its faces: while the hand turns it, the
    /// camera stays here, so no face pops toward it.
    fn farthest(&self) -> f32 {
        (0..self.faces.len()).map(|f| self.flat_dist(f)).fold(0.0, f32::max)
    }

    /// The camera's distance. A die's faces are not all as far from
    /// its centre (a pyramid's base is nearer than its sides), so the
    /// distance eases to the face it lands on; the dice that are
    /// regular never move it.
    pub fn dist(&self) -> f32 {
        let z = self.out * (1.0 + 2.4 * self.params.zoom);
        match self.stage {
            Stage::Entering { .. } => {
                let b = self.flat_dist(self.came_from.min(self.faces.len().saturating_sub(1)));
                b + self.out * ((1.0 + 2.4 * self.params.zoom) + self.farthest() - b)
            }
            Stage::Up | Stage::Reforming { .. } => self.farthest() + z + self.recede,
            Stage::Snapping { face, from_dist, e, .. } => from_dist + (self.flat_dist(face) + z - from_dist) * e,
            _ => self.front().map_or(FOCAL, |f| self.flat_dist(f)) + z,
        }
    }

    /// The camera's corner view: the turn in the camera's frame, from
    /// looking at the face in front square-on to looking over the
    /// die's corner (`Die::corner`), as far out as the cube is and as
    /// far as it is told. None flat, so every face is still the screen,
    /// pixel for pixel.
    pub fn seat(&self) -> Quat {
        let (axis, angle) = self.die.corner;
        Quat::from_axis_angle(axis, angle * self.out * self.params.corner.clamp(0.0, 1.0))
    }

    /// The body's orientation to the camera's frame: the solid's own,
    /// then the camera's corner view. (The corner is the camera's, not
    /// the die's: the hand turns the die under a camera that stays.)
    pub fn view(&self) -> Quat {
        self.q.then(self.seat())
    }

    fn hand_may_turn(&self) -> bool {
        matches!(self.stage, Stage::Entering { .. } | Stage::Up)
    }

    /// A button went down on the cube. During a wheel's turn or a
    /// re-form too: the hand may hold it through, and take over after.
    pub fn press(&mut self, now: Instant) {
        self.last_event = now;
        if matches!(self.stage, Stage::Up | Stage::Snapping { .. } | Stage::Reforming { .. }) {
            self.holding = true;
            self.travelled = 0.0;
        }
    }

    /// The hand moved `dx`/`dy` surface px with a button down.
    pub fn motion(&mut self, dx: f32, dy: f32, now: Instant) {
        self.last_event = now;
        if !self.holding {
            return;
        }
        // During a wheel's turn, the hand takes over the moment it has
        // really moved — not 300 ms later, when the turn would have
        // landed. A click that only jitters is still a click: it lets
        // the turn finish on the face the wheel chose.
        if let Stage::Snapping { leave: false, .. } = self.stage {
            self.travelled += dx.abs() + dy.abs();
            if self.travelled <= CLICK_SLACK {
                return;
            }
            self.stage = Stage::Up;
        } else {
            self.travelled += dx.abs() + dy.abs();
        }
        if !self.hand_may_turn() {
            return;
        }
        // A trackball: the solid turns about the axis across the hand's
        // motion in the screen — a pull to the right about the vertical
        // (the left neighbour swings in), a pull down about the
        // horizontal (the top rolls toward the viewer), a diagonal pull
        // about the diagonal — a quarter turn for `px_per_face`
        // pixels. The prism locked a drag to one axis; a die is turned
        // every way at once. (Brian, 2027-01-01: "one workspace per
        // face works BUT can't actually rotate the object.")
        let len = (dx * dx + dy * dy).sqrt();
        if len > 0.0 {
            self.q = Quat::from_axis_angle([dy / len, dx / len, 0.0], len * HALF / self.params.px_per_face).then(self.q);
        }
    }

    /// The hand let go. A drag snaps to the nearest face and the cube
    /// stays up; a click counts toward a double-click, which selects.
    pub fn release(&mut self, now: Instant) {
        self.last_event = now;
        self.holding = false;
        if self.travelled <= CLICK_SLACK {
            self.click(now);
            return;
        }
        if matches!(self.stage, Stage::Entering { .. } | Stage::Up)
            && let Some(face) = self.front()
        {
            self.snap_to(face, now, false);
        }
    }

    fn click(&mut self, now: Instant) {
        let twice = self.last_click.is_some_and(|t| now.duration_since(t) <= Duration::from_millis(self.params.double_click_ms));
        if twice {
            self.last_click = None;
            self.let_go(now);
        } else {
            self.last_click = Some(now);
        }
    }

    /// Select the face in front: turn to it, and back in. The road the
    /// double-click, the idle exit and a second `cube` all take. Asked
    /// while the solid re-forms, it leaves as soon as the solid is back.
    pub fn let_go(&mut self, now: Instant) {
        self.last_event = now;
        self.holding = false;
        match self.stage {
            Stage::Reforming { .. } => self.leave_after = true,
            Stage::Entering { .. } | Stage::Up | Stage::Snapping { leave: false, .. } => {
                if let Some(face) = self.destination() {
                    self.snap_to(face, now, true);
                }
            }
            _ => {}
        }
    }

    /// The wheel: one workspace on (`next`) or back, the shortest way,
    /// and the cube stays up — notch after notch — with the hand still
    /// holding it if it was. A notch that lands while a turn is in
    /// flight carries on from where that turn was going.
    pub fn wheel(&mut self, next: bool, now: Instant) {
        self.last_event = now;
        let from = match self.stage {
            Stage::Entering { .. } | Stage::Up => self.front(),
            Stage::Snapping { leave: false, face, .. } => Some(face),
            _ => None,
        };
        let n = self.faces.len();
        let Some(from) = from.filter(|_| n >= 2) else { return };
        let to = (from + if next { 1 } else { n - 1 }) % n;
        self.snap_to(to, now, false);
    }

    fn snap_to(&mut self, face: usize, now: Instant, leave: bool) {
        self.stage = Stage::Snapping {
            from: self.q,
            to: self.die.faces[face].rest,
            face,
            from_dist: self.dist(),
            e: 0.0,
            t0: now,
            leave,
        };
    }

    /// The workspace on the face the cube is flat on, once it is.
    /// The daemon switches to it unless the view is there already: the
    /// view can have moved under the cube by itself (a workspace whose
    /// last window went takes the view elsewhere).
    pub fn settled_ws(&self) -> Option<String> {
        self.front().map(|i| self.faces[i].ws.clone())
    }

    /// The daemon has done the switch (or there was nothing to do).
    pub fn switched(&mut self, now: Instant) {
        if self.stage == Stage::Settled {
            self.stage = Stage::Holding { until: now + Duration::from_millis(self.params.hold_ms) };
        }
    }

    /// A workspace went while the cube was up — its last window was
    /// closed in cube space. The solid is re-made around what is left:
    /// the face goes, the die is the new count's, and the same
    /// workspace is in front when the solid is back. On the way out, or
    /// with one workspace left, it is re-aimed at once and the cube
    /// lands. False when the cube was not showing that workspace.
    pub fn workspace_gone(&mut self, ws: &str, now: Instant) -> bool {
        let Some(gone) = self.faces.iter().position(|f| f.ws == ws) else {
            return false;
        };
        let was_there = self.faces.len();
        // What was in front, if it survives; else the face that takes
        // its slot.
        let front_ws = self.destination().filter(|&i| i != gone).map(|i| self.faces[i].ws.clone());
        self.faces.remove(gone);
        self.die = die_for(self.faces.len(), self.aspect);
        let index = front_ws
            .or_else(|| self.faces.get(gone.min(self.faces.len().saturating_sub(1))).map(|f| f.ws.clone()))
            .and_then(|w| self.faces.iter().position(|f| f.ws == w))
            .unwrap_or(0);
        self.travelled = 0.0;
        let on_the_way_out = !matches!(self.stage, Stage::Entering { .. } | Stage::Up | Stage::Snapping { leave: false, .. });
        if on_the_way_out || was_there == 2 {
            // The orientation of the old die's face is nobody's now.
            self.q = self.die.faces[index].rest;
            self.reform_front = None;
            if was_there == 2 {
                // One workspace left: there is nothing to turn to.
                self.snap_to(index, now, true);
            } else if matches!(self.stage, Stage::Snapping { leave: true, .. }) {
                self.stage = Stage::Leaving { t0: now };
            }
            return true;
        }
        self.reform_front = Some(index);
        self.leave_after = false;
        self.stage = Stage::Reforming { t0: now, swapped: false };
        true
    }

    /// A frame's worth. False when the cube is over.
    pub fn advance(&mut self, now: Instant) -> bool {
        match self.stage {
            Stage::Entering { t0 } => {
                let u = frac(now.duration_since(t0), self.params.enter_ms);
                self.out = ease_in_out(u);
                if u >= 1.0 {
                    self.out = 1.0;
                    self.stage = Stage::Up;
                }
            }
            Stage::Up => {}
            Stage::Snapping { from, to, face, from_dist, t0, leave, .. } => {
                let u = frac(now.duration_since(t0), self.params.snap_ms);
                let e = 1.0 - (1.0 - u).powi(3);
                self.q = Quat::slerp(from, to, e);
                if u >= 1.0 {
                    self.q = to;
                    self.stage = if leave { Stage::Leaving { t0: now } } else { Stage::Up };
                } else {
                    self.stage = Stage::Snapping { from, to, face, from_dist, e, t0, leave };
                }
            }
            Stage::Reforming { t0, mut swapped } => {
                let u = frac(now.duration_since(t0), 2 * REFORM_HALF_MS);
                let (half, outward) = if u < 0.5 { (u * 2.0, true) } else { ((u - 0.5) * 2.0, false) };
                let e = ease_in_out(half);
                // Out: as far as it goes, and dark. Back: the other way
                // round from the same end.
                self.recede = REFORM_RECEDE * if outward { e } else { 1.0 - e };
                self.dim = if outward { 1.0 - e } else { e };
                if !swapped && u >= 0.5 {
                    // At black: the re-made die, facing the workspace
                    // that was in front.
                    if let Some(index) = self.reform_front {
                        self.q = self.die.faces[index.min(self.die.faces.len() - 1)].rest;
                    }
                    swapped = true;
                }
                if u >= 1.0 {
                    self.recede = 0.0;
                    self.dim = 1.0;
                    self.reform_front = None;
                    let leave = std::mem::take(&mut self.leave_after);
                    self.stage = Stage::Up;
                    if leave && let Some(face) = self.front() {
                        self.snap_to(face, now, true);
                    }
                } else {
                    self.stage = Stage::Reforming { t0, swapped };
                }
            }
            Stage::Leaving { t0 } => {
                let u = frac(now.duration_since(t0), self.params.enter_ms);
                self.out = 1.0 - ease_in_out(u);
                if u >= 1.0 {
                    self.out = 0.0;
                    self.stage = Stage::Settled;
                }
            }
            Stage::Settled => {}
            Stage::Holding { until } => {
                if now >= until {
                    self.stage = Stage::Done;
                }
            }
            Stage::Done => {}
        }
        self.stage != Stage::Done
    }

    /// The band's mapping, as the shader has it: its share of the
    /// surface's height, its centre in clip space, and the rows of a
    /// full-output capture a face shows.
    fn band_map(&self) -> (f32, f32, f32, f32) {
        match self.band {
            Some((y0, y1)) => {
                let h = self.size[1] as f32;
                let (y0, y1) = (y0 as f32, y1 as f32);
                ((y1 - y0) / h, (h - y0 - y1) / h, y0 / h, y1 / h)
            }
            None => (1.0, 0.0, 0.0, 1.0),
        }
    }

    /// Whether the shader shows this face: its normal, seen from the
    /// camera, points at it by more than an edge-on face's rounding. A
    /// face on screen is one to keep live.
    pub fn facing(&self, face: usize) -> bool {
        self.die
            .faces
            .get(face)
            .is_some_and(|f| self.view().rotate(f.normal)[2] > 1e-3)
    }

    /// The face under a point of the overlay, and where on it — `u`
    /// across the face's image, `v` down a full-output capture's rows
    /// (within the band). The inverse of the shader's view: a ray from
    /// the camera through the pixel, met with the triangles the shader
    /// rasterizes — each face as drawn, about its image's centre — and
    /// the nearest is the one on screen. It counts even where nothing
    /// lives on it (a base that is nobody's), for behind it the
    /// solid's inside is. For the window under the pointer, when a
    /// close is asked for in cube space.
    pub fn pick(&self, x: f32, y: f32) -> Option<Pick> {
        let (scale_y, center, uv0, uv1) = self.band_map();
        let (bw, bh) = (self.size[0] as f32, self.size[1] as f32);
        let cx = (x / bw) * 2.0 - 1.0;
        let cy = ((1.0 - y / bh) * 2.0 - 1.0 - center) / scale_y;
        let dist = self.dist();
        // The camera, and the ray toward the pixel, in the view's
        // frame — then into the body's.
        let inverse = self.view().conj();
        let origin = inverse.rotate([0.0, 0.0, dist]);
        let dir = inverse.rotate([cx * self.aspect / FOCAL, cy / FOCAL, -1.0]);
        let drawn = self.drawn();
        let mut best: Option<(f32, Option<Pick>)> = None;
        for (index, f) in self.die.faces.iter().enumerate() {
            // As the vertex stage culls: the camera is not on the
            // outward side of the face's plane.
            if dot(f.normal, sub(origin, f.centre)) <= 0.0 {
                continue;
            }
            let outline = &drawn[index];
            for k in 0..outline.len() {
                let (a, b) = (outline[k], outline[(k + 1) % outline.len()]);
                let Some((t, hit)) = ray_triangle(origin, dir, [f.centre, a, b]) else {
                    continue;
                };
                if best.is_some_and(|(nearest, _)| nearest <= t) {
                    continue;
                }
                // Where on the face's image the point is, the image
                // being morphed to fit the face as drawn — as the
                // shader's fragment finds it.
                let [lx, ly] = f.place(hit, outline);
                let pick = (lx.abs() <= 1.0 + 1e-4 && ly.abs() <= 1.0 + 1e-4 && index < self.faces.len()).then_some(Pick {
                    face: index,
                    u: ((lx + 1.0) * 0.5).clamp(0.0, 1.0),
                    v: uv0 + (1.0 - ((ly + 1.0) * 0.5).clamp(0.0, 1.0)) * (uv1 - uv0),
                });
                best = Some((t, pick));
            }
        }
        best.and_then(|(_, pick)| pick)
    }

    /// The face the cube is flat on, or going flat on: entering from
    /// it, leaving for it, settled or holding on it. Its outline
    /// relaxes into the screen (`DieFace::landing_outline`).
    fn landing(&self) -> Option<usize> {
        match self.stage {
            Stage::Entering { .. } => Some(self.came_from.min(self.die.faces.len() - 1)),
            Stage::Leaving { .. } | Stage::Settled | Stage::Holding { .. } => self.front(),
            _ => None,
        }
    }

    /// Every face's outline as the shader draws it this frame: the
    /// landing face relaxed toward its image as far as the cube is in
    /// (flat, it is the screen), the rest as they are.
    fn drawn(&self) -> Vec<Vec<[f32; 3]>> {
        self.die.drawn(self.landing(), 1.0 - self.out)
    }

    /// The faces far to near, for the frame's draw: there is no depth
    /// buffer, so the nearest goes down last. The landing face last of
    /// all — it is in its plane, in front of every other face of the
    /// solid, and swells over its neighbours as it relaxes. (One draw
    /// a face.)
    pub fn draw_order(&self) -> Vec<u32> {
        let landing = self.landing();
        let view = self.view();
        let mut order: Vec<(f32, u32)> = self
            .die
            .faces
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != landing)
            .map(|(i, f)| (self.dist() - view.rotate(f.centre)[2], i as u32))
            .collect();
        order.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        order.extend(landing.map(|i| (0.0, i as u32)));
        order.into_iter().map(|(_, i)| i).collect()
    }

    /// The block the shader takes (`shaders/cube.wgsl`).
    pub fn uniforms(&self) -> CubeUniforms {
        let (scale_y, center, uv0, uv1) = self.band_map();
        let drawn = self.drawn();
        let seat = self.seat();
        let mut block = CubeUniforms {
            view: [self.q.v[0], self.q.v[1], self.q.v[2], self.dist()],
            frame: [self.q.w, 0.0, self.aspect, self.dim],
            seat: [seat.v[0], seat.v[1], seat.v[2], seat.w],
            band: [scale_y, center, uv0, uv1],
            count: [self.die.faces.len() as f32, 0.0, 0.0, 0.0],
            faces: [FaceUniforms::zeroed(); CUBE_MAX_FACES],
        };
        for (i, f) in self.die.faces.iter().enumerate() {
            let blank = self.faces.get(i).is_none_or(|w| w.texture.is_none());
            let face = &mut block.faces[i];
            // The die's faces are the workspaces', in order; a
            // tetrahedron's base, on three, is nobody's.
            let texture = if i < self.faces.len() { i as f32 } else { -1.0 };
            face.centre = [f.centre[0], f.centre[1], f.centre[2], texture];
            face.right = [f.right[0], f.right[1], f.right[2], drawn[i].len() as f32];
            face.up = [f.up[0], f.up[1], f.up[2], if blank { 1.0 } else { 0.0 }];
            face.normal = [f.normal[0], f.normal[1], f.normal[2], f.apothem];
            for (slot, v) in face.outline.iter_mut().zip(&drawn[i]) {
                *slot = [v[0], v[1], v[2], 0.0];
            }
        }
        block
    }
}

/// A point of the overlay, on the cube: the face it is over and where
/// on that face's image (`CubeCore::pick`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pick {
    pub face: usize,
    /// 0..1 across the face's image.
    pub u: f32,
    /// Down a full-output capture's rows: within the band's `[uv0, uv1]`.
    pub v: f32,
}

/// The cube's state, shared between its animation and the daemon.
pub type SharedCube = Rc<RefCell<CubeCore>>;

/// The animation that draws a [`CubeCore`] and ends when it is done. The
/// scenes are copied out of the shared state each frame (a `wgpu::Texture`
/// is an `Arc` inside): a `RefCell` guard is too short-lived to let a
/// `DrawOp` borrow through it.
pub struct CubeAnim {
    pub core: SharedCube,
    textures: Vec<Option<wgpu::Texture>>,
}

impl CubeAnim {
    pub fn new(core: SharedCube) -> Self {
        let textures = core.borrow().faces.iter().map(|f| f.texture.clone()).collect();
        CubeAnim { core, textures }
    }
}

impl Animation for CubeAnim {
    /// The loop ends a piece when its deadline passes; the cube's is
    /// now, once it is done, and an hour off until then.
    fn duration(&self) -> Duration {
        if self.core.borrow().stage == Stage::Done {
            Duration::ZERO
        } else {
            Duration::from_secs(3600)
        }
    }

    fn animated(&self) -> bool {
        true
    }

    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, _elapsed: Duration) -> bool {
        let (uniforms, textures, band) = {
            let mut core = self.core.borrow_mut();
            if !core.advance(Instant::now()) {
                return false;
            }
            (
                core.uniforms(),
                core.faces.iter().map(|f| f.texture.clone()).collect(),
                core.band,
            )
        };
        // The shader's texture array is one texture a workspace, in
        // ring order. The block is a few kilobytes — a die's worth of
        // faces — and boxed, so the frame's list of ops stays small.
        self.textures = textures;
        ops.push(DrawOp::Clear([0.0; 4]));
        ops.push(DrawOp::Cube(CubeDraw {
            faces: self.textures.iter().map(|t| t.as_ref()).collect(),
            order: self.core.borrow().draw_order(),
            uniforms: Box::new(uniforms),
            band,
        }));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn faces(n: usize) -> Vec<Face> {
        (1..=n as i64).map(|id| Face { id, ws: id.to_string(), texture: None }).collect()
    }

    fn core(n: usize) -> CubeCore {
        CubeCore::new(faces(n), 0, CubeParams::default(), 1.6, None, [1920, 1200], false, Instant::now())
    }

    fn up(n: usize) -> CubeCore {
        let mut c = core(n);
        c.stage = Stage::Up;
        c.out = 1.0;
        c
    }

    fn near(a: f32, b: f32, what: &str) {
        assert!((a - b).abs() < 1e-3, "{what}: {a} vs {b}");
    }

    fn length_of(a: [f32; 3]) -> f32 {
        dot(a, a).sqrt()
    }

    /// An outline's area, by its triangles from the first vertex.
    fn area_of(poly: &[[f32; 3]]) -> f32 {
        (1..poly.len().saturating_sub(1)).map(|i| length_of(cross(sub(poly[i], poly[0]), sub(poly[i + 1], poly[0]))) * 0.5).sum()
    }

    /// The shader's forward projection of a body point: the solid's
    /// orientation, then the corner view, then `project` — at the
    /// camera's distance and the band's mapping.
    fn project(c: &CubeCore, p: [f32; 3]) -> (f32, f32) {
        let v = c.view().rotate(p);
        let depth = (c.dist() - v[2]).max(0.05);
        let (scale_y, center, _, _) = c.band_map();
        let ndc_x = FOCAL / c.aspect * v[0] / depth;
        let clip_y = center + scale_y * FOCAL * v[1] / depth;
        ((ndc_x + 1.0) * 0.5 * c.size[0] as f32, (1.0 - clip_y) * 0.5 * c.size[1] as f32)
    }

    /// Whether the shader would draw face `k` at all: the camera is
    /// on the outward side of its plane.
    fn faces_camera(c: &CubeCore, k: usize) -> bool {
        let f = &c.die.faces[k];
        let camera = c.view().conj().rotate([0.0, 0.0, c.dist()]);
        dot(f.normal, sub(camera, f.centre)) > 1e-3
    }

    // ---- the solid and its states ---------------------------------------

    #[test]
    fn every_count_is_its_die_and_starts_flat_on_its_own() {
        // "each face would be the same (think soccer ball)": a die with its
        // corners cut off — (faces, big faces that carry workspaces).
        let table: Vec<(&str, usize, usize)> = (2..=12)
            .map(|n| {
                let c = core(n);
                let big = if n == 2 { 2 } else { c.die.faces.iter().filter(|f| f.outline.len() >= 6).count() };
                (c.die.kind, c.die.faces.len(), big)
            })
            .collect();
        assert_eq!(
            table,
            [
                ("card", 2, 2),
                ("truncated tetrahedron", 8, 4),
                ("truncated tetrahedron", 8, 4),
                ("truncated cube", 14, 6),
                ("truncated cube", 14, 6),
                ("truncated octahedron", 14, 8),
                ("truncated octahedron", 14, 8),
                ("truncated dodecahedron", 32, 12),
                ("truncated dodecahedron", 32, 12),
                ("truncated dodecahedron", 32, 12),
                ("truncated dodecahedron", 32, 12)
            ]
        );
        for n in 2..=12 {
            let c = core(n);
            // The workspaces are the first faces, a big one apiece; what
            // is left — big faces to spare, and the seams — is nobody's.
            if n > 2 {
                assert!(c.die.faces.iter().take(n).all(|f| f.outline.len() >= 6), "{n}: a workspace to a big face");
            }
            assert_eq!(c.front(), Some(0), "{n}: flat on the workspace it was raised on");
            assert_eq!(c.q, c.die.faces[0].rest);
            near(c.dist(), c.die.faces[0].apothem + FOCAL, "{n}: the face a FOCAL away");
            assert_eq!(c.seat(), Quat::IDENTITY, "{n}: no corner view flat");
            assert!(matches!(c.stage, Stage::Entering { .. }));
        }
    }

    #[test]
    fn entered_on_the_fifth_it_starts_on_that_side() {
        let c = CubeCore::new(faces(5), 4, CubeParams::default(), 1.6, None, [1920, 1200], false, Instant::now());
        assert_eq!(c.front(), Some(4));
        assert_eq!(c.q, c.die.faces[4].rest);
    }

    #[test]
    fn the_faces_on_screen_are_the_ones_that_face_the_camera() {
        // Which faces to keep live (`live.rs`): at rest on a side, from
        // the corner — the front, the right and the top, as a die on a
        // table; never the back or the bottom.
        // (The box's side normals carry rounding in the third decimal
        // of the seventh: an edge-on face reads a hair positive unless
        // "facing" asks for more than that.)
        let c = up(6);
        let seen: Vec<bool> = (0..6).map(|k| c.facing(k)).collect();
        assert_eq!(seen, [true, true, false, false, true, false], "the front, the right and the top, from the corner");
        assert!(!c.facing(14), "no such face is on screen");
        // Turned over the top: the top is coming to the front and still
        // shows, and a face that showed before has gone.
        let mut c = up(6);
        c.q = Quat::from_axis_angle([1.0, 0.0, 0.0], 1.0).then(c.die.faces[0].rest);
        assert!(c.facing(4), "the top, coming to the front");
        assert!((0..6).any(|k| seen[k] && !c.facing(k)), "and one that showed before has gone");
    }

    #[test]
    fn the_camera_sits_over_a_corner_of_the_die_while_the_cube_is_up() {
        // "From a corner, like a die on a table": while the cube is up
        // the camera sits over a cut corner of the die — the face in
        // front with its neighbours around it. The corner is the
        // camera's, not the die's: the hand turns the die under a camera
        // that stays. And it gives way as the cube comes in, until flat
        // the face is looked at square and is the screen.
        let unit = |v: [f32; 3]| scale(v, 1.0 / length_of(v));
        for n in [4usize, 6, 8, 10, 12] {
            let mut c = up(n);
            let f = &c.die.faces[0];
            // The camera's direction, in the body: over the centre of a
            // seam — a cut corner — that the face in front meets.
            let cam = c.view().conj().rotate([0.0, 0.0, 1.0]);
            let seams: Vec<_> = c.die.faces.iter().filter(|s| s.outline.len() < f.outline.len()).collect();
            let off = seams.iter().map(|s| unit(s.centre)).fold(f32::MAX, |b, c| b.min(dot(c, cam).clamp(-1.0, 1.0).acos()));
            assert!(off < 1e-3, "{n}: over a cut corner of the face in front: {off}");
            let mut turned = up(n);
            turned.q = Quat::from_axis_angle([0.3, 0.5, 0.8], 0.9).then(turned.q);
            assert_eq!(turned.seat(), c.seat(), "{n}: the corner view does not turn with the die");
            c.out = 0.0;
            assert_eq!(c.seat(), Quat::IDENTITY, "{n}: flat, the face is looked at square, and is the screen");
            c.out = 0.5;
            near(c.seat().angle() * 2.0, up(n).seat().angle(), "{n}: half-way in, half the corner");
            let mut less = up(n);
            less.params.corner = 0.0;
            assert_eq!(less.seat(), Quat::IDENTITY, "{n}: no corner asked for, none sat at");
        }
        // A card has no corner: it is looked at square.
        assert_eq!(up(2).seat(), Quat::IDENTITY);
    }

    #[test]
    fn the_flat_state_is_the_screen_on_every_face() {
        // Resting on any face, flat, the shader puts the face's image
        // on the screen: its centre at the screen's, its edges and its
        // corners at the screen's — from a triangle as from a side.
        // (To a hundredth of a pixel: a dodecagon's corners are
        // computed through tangents of fifteen degrees.)
        for n in [3usize, 4, 5, 6, 7, 8, 12] {
            let mut c = up(n);
            for k in 0..n {
                c.q = c.die.faces[k].rest;
                c.out = 0.0;
                c.stage = Stage::Settled;
                assert_eq!(c.front(), Some(k), "{n}/{k}");
                let f = &c.die.faces[k];
                near(c.dist() - f.apothem, FOCAL, &format!("{n}/{k}: the plane a FOCAL away"));
                let (x, y) = project(&c, f.centre);
                near(x, 960.0, &format!("{n}/{k}: the image's centre, across"));
                near(y, 600.0, &format!("{n}/{k}: the image's centre, down"));
                // The face as drawn flat is its image rectangle.
                let drawn = c.drawn();
                for (x, y) in [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0), (1.0, 1.0), (-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0)] {
                    let (sx, sy) = project(&c, f.body([x, y], &drawn[k]));
                    assert!((sx - (x + 1.0) * 960.0).abs() < 0.05, "{n}/{k}: the image's ({x}, {y}) at the screen's, across: {sx}");
                    assert!((sy - (1.0 - (y + 1.0) * 0.5) * 1200.0).abs() < 0.05, "{n}/{k}: the image's ({x}, {y}) at the screen's, down: {sy}");
                }
                c.out = 1.0;
                c.stage = Stage::Up;
            }
        }
    }

    #[test]
    fn a_drag_already_holding_turns_from_its_first_real_motion() {
        // The bind's drag: the button went down before the cube was
        // up, so the core is born holding it, and the motions turn the
        // solid from the first — no press needed.
        let now = Instant::now();
        let mut c = CubeCore::new(faces(6), 0, CubeParams::default(), 1.6, None, [1920, 1200], true, now);
        assert!(c.holding && matches!(c.stage, Stage::Entering { .. }));
        c.advance(now + Duration::from_secs(2));
        assert_eq!(c.stage, Stage::Up);
        let rest = c.q;
        c.motion(4.0, 1.0, now + Duration::from_secs(2));
        assert_ne!(c.q, rest, "a real move turns it: {:?} → {:?}", rest, c.q);
        c.motion(40.0, 0.0, now + Duration::from_secs(2));
        // A pull to the right is the left neighbour's way.
        assert!(c.off(3) < 1.5, "toward the left neighbour: off(3) = {}", c.off(3));
        c.motion(200.0, 0.0, now + Duration::from_secs(3));
        assert!(c.off(0) > 0.9 && c.off(3) < 0.9, "and on: the left neighbour coming in");
    }

    #[test]
    fn a_drag_is_a_trackball() {
        let mut c = up(6);
        let now = Instant::now();
        c.press(now);
        // Straight across: the top stays where it was (a turn about the
        // vertical leaves the vertical alone), and the front face turns.
        let front = c.q.rotate(c.die.faces[0].normal);
        let top = c.q.rotate(c.die.faces[4].normal);
        c.motion(20.0, 0.5, now);
        for _ in 0..20 {
            c.motion(30.0, 0.0, now);
        }
        // (The hand's first touch had a hair of down in it, and a
        // trackball is honest about that: a fraction of a degree.)
        assert!(length_of(sub(c.q.rotate(c.die.faces[4].normal), top)) < 0.01, "a spin does not roll: {top:?} → {:?}", c.q.rotate(c.die.faces[4].normal));
        let now_front = c.q.rotate(c.die.faces[0].normal);
        assert!(dot(front, now_front) < 0.0, "and it turned past a right angle: {front:?} → {now_front:?}");
        // Straight down: only the top comes toward the viewer.
        let mut c = up(6);
        c.press(now);
        let side = c.q.rotate(c.die.faces[3].normal);
        for _ in 0..12 {
            c.motion(0.0, 30.0, now);
        }
        assert!(length_of(sub(c.q.rotate(c.die.faces[3].normal), side)) < 1e-4, "a roll does not spin");
        assert_eq!(c.front(), Some(4), "onto the top");
        // Diagonal: both at once. About the screen's diagonal the top
        // and the left neighbour come forward together — their shared
        // edge swinging toward the viewer — and the face it started on
        // goes back.
        let mut c = up(6);
        c.press(now);
        for _ in 0..9 {
            c.motion(20.0, 20.0, now);
        }
        // (`off` is the whole turn back to a face's rest — the tilt and
        // the twist about its normal together — so a face reads further
        // off than its normal alone is from facing the camera.)
        let (top, left) = (c.off(4), c.off(3));
        assert!(top < 1.3 && left < 1.3, "both have come forward from a right angle: top {top}, left {left}");
        assert!(c.off(0) > 1.0, "and the face it started on has gone back: {}", c.off(0));
        assert!((top - left).abs() < 1e-4, "by the same amount: it is one turn, not a spin then a roll");
    }

    #[test]
    fn a_drag_right_brings_the_left_neighbour_in() {
        let mut c = up(6);
        c.press(Instant::now());
        c.motion(360.0, 0.0, Instant::now());
        assert_eq!(c.front(), Some(3), "a quarter turn to the right is the neighbour on the left");
        near(c.off(3), 0.0, "exactly on it");
    }

    #[test]
    fn a_vertical_drag_rolls_onto_the_top_and_on_under() {
        let mut c = up(6);
        let now = Instant::now();
        c.press(now);
        c.motion(0.0, 20.0, now);
        c.motion(0.0, 340.0, now);
        assert_eq!(c.front(), Some(4), "a quarter turn down: the top");
        // A hair past the half turn: exactly on its edge, the top and
        // the bottom are equally near, and the tie is the lower face's.
        c.motion(0.0, 370.0, now);
        assert_eq!(c.front(), Some(5), "another: under, the bottom");
        // And back up to the top.
        c.motion(0.0, -370.0, now);
        assert_eq!(c.front(), Some(4));
    }

    #[test]
    fn a_drag_release_snaps_to_the_nearest_face_and_stays_up() {
        let mut c = up(6);
        let now = Instant::now();
        c.press(now);
        c.motion(150.0, 0.0, now);
        assert_eq!(c.stage, Stage::Up, "a drag alone does not snap");
        c.release(now);
        let Stage::Snapping { face, leave, .. } = c.stage else { panic!("not snapping") };
        assert!(!leave, "the cube stays up: a single release never selects");
        assert_eq!(face, 0, "a small pull returns to the face it came from");
        c.advance(now + Duration::from_millis(400));
        assert_eq!(c.front(), Some(0));
        assert_eq!(c.q, c.die.faces[0].rest, "settled exactly on it");
        assert_eq!(c.stage, Stage::Up);
    }

    #[test]
    fn a_drag_past_the_half_snaps_on_to_the_next_face() {
        let mut c = up(6);
        let now = Instant::now();
        c.press(now);
        c.motion(200.0, 0.0, now);
        c.release(now);
        let Stage::Snapping { face, .. } = c.stage else { panic!("not snapping") };
        assert_eq!(face, 3, "fifty degrees is more than half a turn: on to the neighbour");
    }

    #[test]
    fn a_double_click_selects_the_face_in_front() {
        let mut c = up(6);
        let now = Instant::now();
        c.press(now);
        c.release(now);
        assert_eq!(c.stage, Stage::Up, "a single click does not select");
        c.press(now + Duration::from_millis(120));
        c.release(now + Duration::from_millis(150));
        assert!(matches!(c.stage, Stage::Snapping { leave: true, face: 0, .. }), "a double-click selects");
    }

    #[test]
    fn two_clicks_too_far_apart_are_two_clicks() {
        let mut c = up(6);
        let now = Instant::now();
        c.press(now);
        c.release(now);
        c.press(now + Duration::from_millis(900));
        c.release(now + Duration::from_millis(950));
        assert_eq!(c.stage, Stage::Up);
    }

    #[test]
    fn the_wheel_steps_one_workspace_and_stays_up() {
        let mut c = up(6);
        let now = Instant::now();
        c.wheel(true, now);
        let Stage::Snapping { face, leave, .. } = c.stage else { panic!("not snapping") };
        assert!(!leave, "the cube stays up for the next notch, or a click");
        assert_eq!(face, 1, "wheel down is the next workspace");
        c.advance(now + Duration::from_millis(400));
        assert_eq!(c.front(), Some(1));
        c.wheel(false, now + Duration::from_millis(500));
        c.advance(now + Duration::from_millis(900));
        assert_eq!(c.front(), Some(0), "and back");
        c.wheel(false, now + Duration::from_millis(1000));
        c.advance(now + Duration::from_millis(1400));
        assert_eq!(c.front(), Some(5), "round the ring: under, the bottom");
    }

    #[test]
    fn the_wheel_does_not_take_the_cube_out_of_the_hand() {
        let mut c = up(6);
        let now = Instant::now();
        c.press(now);
        c.wheel(true, now);
        assert!(c.holding, "the button is still down, and the cube still in the hand");
    }

    #[test]
    fn a_flick_of_the_wheel_is_not_eaten_by_the_snap() {
        let mut c = up(6);
        let now = Instant::now();
        c.wheel(true, now);
        c.wheel(true, now + Duration::from_millis(40));
        let Stage::Snapping { face, .. } = c.stage else { panic!("not snapping") };
        assert_eq!(face, 2, "two notches in flight are two workspaces on");
    }

    #[test]
    fn a_click_mid_turn_means_the_side_the_wheel_chose() {
        let mut c = up(6);
        let now = Instant::now();
        c.wheel(true, now);
        c.press(now + Duration::from_millis(20));
        c.release(now + Duration::from_millis(25));
        c.press(now + Duration::from_millis(120));
        c.release(now + Duration::from_millis(150));
        let Stage::Snapping { face, leave, .. } = c.stage else { panic!("not snapping") };
        assert!(leave);
        assert_eq!(face, 1, "not the side it had barely left");
    }

    #[test]
    fn the_hand_takes_over_from_a_wheel_in_flight_once_it_moves() {
        let mut c = up(6);
        let now = Instant::now();
        c.wheel(true, now);
        c.press(now + Duration::from_millis(20));
        c.motion(2.0, 1.0, now + Duration::from_millis(30));
        assert!(matches!(c.stage, Stage::Snapping { leave: false, .. }), "a jitter leaves the wheel's turn alone");
        c.motion(10.0, 0.0, now + Duration::from_millis(40));
        assert_eq!(c.stage, Stage::Up, "a real move is the hand's");
        assert!(c.holding);
        // A pull to the right is the left neighbour's way (the front
        // face follows the hand) — the other way from the wheel's next
        // — and it starts from wherever the wheel had got to.
        let (left, next) = (c.off(3), c.off(1));
        c.motion(40.0, 0.0, now + Duration::from_millis(60));
        assert!(c.off(3) < left && c.off(1) > next, "and the drag turns it the drag's way: {} → {}, {} → {}", left, c.off(3), next, c.off(1));
    }

    #[test]
    fn a_leaving_cube_lands_and_holds() {
        let mut c = core(6);
        c.stage = Stage::Leaving { t0: Instant::now() };
        let later = Instant::now() + Duration::from_millis(1000);
        assert!(c.advance(later));
        assert_eq!(c.stage, Stage::Settled);
        assert_eq!(c.settled_ws().as_deref(), Some("1"), "the face it came from");
        c.switched(later);
        assert!(matches!(c.stage, Stage::Holding { .. }));
        assert!(!c.advance(later + Duration::from_millis(400)));
        assert_eq!(c.stage, Stage::Done);
    }

    #[test]
    fn a_leaving_cube_on_the_top_lands_on_the_workspace_there() {
        let mut c = up(6);
        let now = Instant::now();
        c.wheel(true, now);
        c.wheel(true, now);
        c.wheel(true, now);
        c.wheel(true, now);
        c.advance(now + Duration::from_millis(400));
        assert_eq!(c.front(), Some(4), "four notches round: the top");
        c.let_go(now + Duration::from_millis(500));
        c.advance(now + Duration::from_millis(900));
        assert!(matches!(c.stage, Stage::Leaving { .. }));
        c.advance(now + Duration::from_millis(2000));
        assert_eq!(c.settled_ws().as_deref(), Some("5"), "the fifth workspace, on top");
    }

    // ---- the solid re-forms around what is left --------------------------

    #[test]
    fn a_workspace_gone_re_makes_the_solid_around_what_is_left() {
        let mut c = up(6);
        c.q = c.die.faces[2].rest;
        let now = Instant::now();
        assert!(c.workspace_gone("6", now), "the sixth, from under");
        assert_eq!(c.faces.len(), 5);
        assert_eq!(c.die.kind, "truncated cube", "six to five: the same solid, with a big face to spare");
        let Stage::Reforming { swapped, .. } = c.stage else { panic!("not re-forming") };
        assert!(!swapped);
        c.advance(now + Duration::from_millis(199));
        assert!(c.dim > 0.0, "still going out");
        c.advance(now + Duration::from_millis(201));
        assert!(matches!(c.stage, Stage::Reforming { swapped: true, .. }), "swapped at the half");
        assert!(c.dim.abs() < 1e-4, "faded out at the swap");
        assert!((c.recede - REFORM_RECEDE).abs() < 1e-3, "and as far back as it goes");
        assert_eq!(c.front().map(|i| c.faces[i].ws.clone()).as_deref(), Some("3"), "the same workspace in front, on its new face");
        c.advance(now + Duration::from_millis(500));
        assert_eq!(c.stage, Stage::Up);
        assert_eq!((c.dim, c.recede), (1.0, 0.0));
        near(c.off(2), 0.0, "resting exactly on it");
    }

    #[test]
    fn the_workspace_in_front_is_still_in_front_whatever_solid_comes() {
        // Seven are a prism; close one, and six are the cube — the face
        // in front moves from a side to wherever the cube keeps it.
        let mut c = up(7);
        c.q = c.die.faces[5].rest;
        let ws = c.faces[5].ws.clone();
        let now = Instant::now();
        c.workspace_gone("1", now);
        c.advance(now + Duration::from_millis(250));
        assert_eq!(c.die.kind, "truncated cube");
        assert_eq!(c.front().map(|i| c.faces[i].ws.clone()).as_deref(), Some(ws.as_str()), "still in front");
    }

    #[test]
    fn when_the_front_one_goes_its_neighbour_takes_the_slot() {
        let mut c = up(5);
        c.q = c.die.faces[2].rest;
        let now = Instant::now();
        c.workspace_gone("3", now);
        c.advance(now + Duration::from_millis(500));
        assert_eq!(c.stage, Stage::Up);
        assert_eq!(c.die.kind, "truncated tetrahedron");
        assert_eq!(c.front().map(|i| c.faces[i].ws.clone()).as_deref(), Some("4"), "the one after it");
    }

    #[test]
    fn with_one_workspace_left_the_cube_lands_on_it() {
        let mut c = up(2);
        let now = Instant::now();
        c.workspace_gone("2", now);
        assert!(matches!(c.stage, Stage::Snapping { leave: true, face: 0, .. }), "nothing left to turn to: back in");
        c.advance(now + Duration::from_millis(1000));
        assert!(matches!(c.stage, Stage::Leaving { .. }), "the turn lands, and back in");
        c.advance(now + Duration::from_millis(2000));
        assert_eq!(c.stage, Stage::Settled);
        assert_eq!(c.settled_ws().as_deref(), Some("1"));
    }

    #[test]
    fn a_workspace_gone_on_the_way_out_is_re_aimed_at_once() {
        // Leaving for workspace 3 when 3 goes: it lands on the face
        // that took its slot, not on whatever index 3 is now.
        let mut c = up(5);
        c.wheel(true, Instant::now());
        c.wheel(true, Instant::now());
        let now = Instant::now() + Duration::from_millis(500);
        c.let_go(now);
        assert!(matches!(c.stage, Stage::Snapping { leave: true, face: 2, .. }));
        c.workspace_gone("3", now);
        assert!(matches!(c.stage, Stage::Leaving { .. }), "no re-form mid-flight: re-aimed and on its way in");
        assert_eq!(c.settled_ws().as_deref(), Some("4"));
        c.advance(now + Duration::from_millis(1000));
        assert_eq!(c.settled_ws().as_deref(), Some("4"), "and still, once flat");
    }

    #[test]
    fn a_select_during_a_re_form_leaves_once_the_solid_is_back() {
        let mut c = up(6);
        let now = Instant::now();
        c.workspace_gone("2", now);
        c.press(now + Duration::from_millis(30));
        c.motion(300.0, 0.0, now + Duration::from_millis(40));
        assert_eq!(c.front(), Some(0), "the hand cannot turn a solid that is re-forming");
        c.let_go(now + Duration::from_millis(60));
        assert!(matches!(c.stage, Stage::Reforming { .. }), "not yet");
        c.advance(now + Duration::from_millis(500));
        assert!(matches!(c.stage, Stage::Snapping { leave: true, .. }), "then it leaves");
    }

    #[test]
    fn a_workspace_that_is_not_a_face_is_nobody() {
        let mut c = up(6);
        assert!(!c.workspace_gone("9", Instant::now()));
        assert_eq!(c.faces.len(), 6);
        assert_eq!(c.stage, Stage::Up);
    }

    #[test]
    fn the_re_form_dims_every_face_in_the_block() {
        let mut c = up(5);
        let now = Instant::now();
        c.workspace_gone("5", now);
        c.advance(now + Duration::from_millis(100));
        assert!(c.dim > 0.0 && c.dim < 1.0);
        let u = c.uniforms();
        near(u.frame[3], c.dim, "the block's brightness");
        assert!(u.view[3] > c.farthest() + 1.0, "and the camera is further back");
    }

    // ---- the block -------------------------------------------------------

    #[test]
    fn the_block_says_what_the_shader_needs() {
        let c = up(6);
        let u = c.uniforms();
        assert_eq!(u.count[0], 14.0, "six faces and eight seams: fourteen instances");
        near(u.view[3], c.dist(), "the distance");
        near(u.frame[0], c.q.w, "the orientation's w");
        assert_eq!(u.seat, [c.seat().v[0], c.seat().v[1], c.seat().v[2], c.seat().w], "the corner view");
        near(u.frame[2], c.aspect, "the aspect");
        for (i, f) in c.die.faces.iter().enumerate() {
            let slot = &u.faces[i];
            assert_eq!(slot.centre[3], if i < c.faces.len() { i as f32 } else { -1.0 }, "face {i}'s workspace, or none");
            assert_eq!(slot.right[3], f.outline.len() as f32, "its outline's count");
            assert_eq!(slot.normal[3], f.apothem);
            assert_eq!(slot.up[3], 1.0, "no scene captured yet: blank");
            for k in 0..f.outline.len() {
                near(slot.outline[k][0], f.outline[k][0], "an outline vertex");
            }
        }
        assert_eq!(u.faces[6].centre[3], -1.0, "the first seam carries no workspace");
        assert_eq!(u.faces[14].centre[3], 0.0, "no fifteenth face: zeroed");
    }

    #[test]
    fn three_workspaces_are_a_cut_tetrahedron_with_a_hexagon_to_spare() {
        // A tetrahedron with its corners cut off: four hexagons and four
        // seams. Three workspaces take three hexagons; the fourth is
        // nobody's, as the seams are, and the wheel never lands on them.
        let mut c = up(3);
        let u = c.uniforms();
        assert_eq!(u.count[0], 8.0, "four hexagons and four seams");
        assert_eq!((0..3).map(|i| u.faces[i].centre[3]).collect::<Vec<_>>(), [0.0, 1.0, 2.0], "three hexagons carry the workspaces");
        assert_eq!(u.faces[3].centre[3], -1.0, "the fourth is nobody's");
        assert!((4..8).all(|i| u.faces[i].centre[3] == -1.0), "and so are the seams");
        assert_eq!(c.front(), Some(0));
        for step in 1..=3 {
            c.wheel(true, Instant::now());
            let Stage::Snapping { face, .. } = c.stage else { panic!("not snapping") };
            assert_eq!(face, step % 3, "step {step}: round the three, and never the fourth");
            c.advance(Instant::now() + Duration::from_millis(1000));
            c.stage = Stage::Up;
        }
    }

    #[test]
    fn the_blocks_outlines_are_the_ones_the_shader_draws() {
        // Up: the solid as it is. On its way in: the face it is landing
        // on between itself and the screen, in the block as the core
        // worked it out — and nothing else moved.
        let c = up(4);
        let u = c.uniforms();
        assert_eq!((u.count[1], u.count[2], u.count[3]), (0.0, 0.0, 0.0), "the rest of the count is spare");
        for (i, f) in c.die.faces.iter().enumerate() {
            assert_eq!(u.faces[i].right[3] as usize, f.outline.len(), "face {i}'s count");
            for k in 0..f.outline.len() {
                assert_eq!(&u.faces[i].outline[k][..3], &f.outline[k][..3], "face {i}'s vertex {k}");
            }
        }
        let mut c = up(4);
        c.q = c.die.faces[1].rest;
        c.out = 0.5;
        c.stage = Stage::Leaving { t0: Instant::now() };
        let u = c.uniforms();
        let drawn = c.drawn();
        let landing = c.front().expect("a face in front");
        for (i, f) in c.die.faces.iter().enumerate() {
            assert_eq!(u.faces[i].right[3] as usize, drawn[i].len(), "face {i}'s count");
            assert_eq!(u.faces[i].outline[..drawn[i].len()].iter().map(|s| [s[0], s[1], s[2]]).collect::<Vec<_>>(), drawn[i], "face {i}'s outline, as drawn");
            if i != landing {
                assert_eq!(drawn[i], f.outline, "face {i} does not move");
            }
        }
        assert!(drawn[landing].len() > c.die.faces[landing].outline.len(), "the landing face has gained the screen's corners");
        assert_ne!(drawn[landing], c.die.faces[landing].outline, "and moved");
        assert_eq!(c.draw_order().last(), Some(&(landing as u32)), "and it goes down last");
    }

    #[test]
    fn the_pick_is_the_inverse_of_the_view_on_every_face_in_sight() {
        let mut c = up(6);
        c.band = Some((30, 1170));
        // Turned as a hand leaves it: a spin and a roll.
        c.q = Quat::from_axis_angle([1.0, 0.0, 0.0], 0.35).then(Quat::from_axis_angle([0.0, 1.0, 0.0], 0.6)).then(c.die.faces[0].rest);
        let (uv0, uv1) = (0.025, 0.975);
        let in_sight: Vec<usize> = (0..6).filter(|&k| faces_camera(&c, k)).collect();
        assert!(in_sight.len() >= 2, "the face in front and a neighbour or two: {in_sight:?}");
        for &k in &in_sight {
            for (lx, ly) in [(0.3, -0.2), (-0.4, 0.5), (0.0, 0.0), (0.9, 0.9)] {
                // A place in the workspace's image, on the face as it
                // is drawn — the cap's square, stretched, included.
                let (sx, sy) = project(&c, c.die.faces[k].body([lx, ly], &c.die.faces[k].outline));
                let pick = c.pick(sx, sy).unwrap_or_else(|| panic!("nothing under ({sx:.0}, {sy:.0}) on face {k}"));
                assert_eq!(pick.face, k, "from inside face {k}");
                near(pick.u, (lx + 1.0) * 0.5, "across");
                near(pick.v, uv0 + (1.0 - (ly + 1.0) * 0.5) * (uv1 - uv0), "down the capture's rows");
            }
        }
    }

    #[test]
    fn the_pick_knows_what_is_in_front() {
        let mut c = up(6);
        // Turned a little: one neighbour has swung round the back, another
        // is still in view. (The first turn that does both.)
        let mut turned = None;
        for step in 1..20 {
            c.q = Quat::from_axis_angle([0.0, 1.0, 0.0], step as f32 * 0.1).then(c.die.faces[0].rest);
            if (1..4).any(|k| !faces_camera(&c, k)) && (1..4).any(|k| faces_camera(&c, k)) {
                turned = Some(step);
                break;
            }
        }
        turned.expect("some turn leaves one neighbour round the back and another in view");
        let away = (1..4).find(|&k| !faces_camera(&c, k)).unwrap();
        let (x, y) = project(&c, c.die.faces[away].body([0.0, 0.0], &c.die.faces[away].outline));
        // Where it would be, the solid's inside is — and what is on
        // screen there is a face that faces the camera, if anything.
        if let Some(pick) = c.pick(x, y) {
            assert!(pick.face != away && faces_camera(&c, pick.face), "never a face that is turned away: {:?}", pick.face);
        }
        // A corner of the screen, past the solid: nothing.
        assert!(c.pick(4.0, 4.0).is_none());
    }

    #[test]
    fn the_image_fills_its_face_to_the_corners() {
        // "morphed to fit the face": the cap is a square and the screen
        // that fills it is not — and no corner of the cap is left the
        // die's colour, or nobody's to close.
        let mut c = up(6);
        c.q = c.die.faces[4].rest;
        let top = c.die.faces[4].clone();
        for corner in &top.outline {
            // A point just inside the corner.
            let p = add(top.centre, scale(sub(*corner, top.centre), 0.98));
            let (x, y) = project(&c, p);
            let pick = c.pick(x, y).unwrap_or_else(|| panic!("the cap's corner {corner:?} is nobody's"));
            assert_eq!(pick.face, 4);
            let [lx, ly] = top.place(p, &top.outline);
            near(pick.u, (lx + 1.0) * 0.5, "across, where the eye looks");
            near(pick.v, 1.0 - (ly + 1.0) * 0.5, "and down");
            assert!(((2.0 * pick.u - 1.0).abs()).max((2.0 * pick.v - 1.0).abs()) > 0.97, "at the image's edge: {}, {}", pick.u, pick.v);
        }
        // A corner of the screen, past the solid: nothing.
        assert!(c.pick(4.0, 4.0).is_none());
    }

    #[test]
    fn a_click_on_the_cubes_top_face_lands_where_the_eye_looks() {
        // The cut cube's top face is an octagon as wide as it is tall, and
        // the screen that fills it is not: while the cube is up the image
        // fills the face, and a click seven-eighths of the way down the
        // face's midline — beyond the band the screen would be — is a
        // click on the workspace, seven-eighths of the way down the
        // screen. Flat, the face is the screen: its last row is the
        // workspace's.
        let mut c = up(6);
        c.q = c.die.faces[4].rest;
        let top = c.die.faces[4].clone();
        // The square's half-side: its furthest reach along the image's up.
        let half = top.outline.iter().map(|v| dot(sub(*v, top.centre), top.up).abs()).fold(0.0, f32::max);
        let point = add(top.centre, scale(top.up, -0.875 * half));
        let (x, y) = project(&c, point);
        let pick = c.pick(x, y).expect("the top face's image fills it");
        assert_eq!(pick.face, 4);
        near(pick.u, 0.5, "the middle, across");
        near(pick.v, 1.0 - (1.0 - 0.875) * 0.5, "seven-eighths of the way down the screen");
        c.out = 0.0;
        c.stage = Stage::Settled;
        let pick = c.pick(960.0, 1199.0).expect("flat, the top face is the screen");
        assert_eq!(pick.face, 4);
        near(pick.v, 1199.0 / 1200.0, "and its last row the screen's");
    }

    #[test]
    fn the_pick_on_a_pyramids_base_a_base_that_is_nobodys_and_a_card() {
        // The base of a pyramid carries the last workspace: it is
        // somebody's, like any face.
        let mut p = up(5);
        p.q = p.die.faces[4].rest;
        let f = &p.die.faces[4];
        let (x, y) = project(&p, f.body([0.5, -0.5], &f.outline));
        let pick = p.pick(x, y).expect("the base");
        assert_eq!(pick.face, 4);
        near(pick.u, 0.75, "across its image");
        near(pick.v, 0.75, "and down it");
        // Three workspaces: the base is the solid's own, and nobody's
        // to close.
        let mut t = up(3);
        t.q = t.die.faces[3].rest;
        let f = &t.die.faces[3];
        let (x, y) = project(&t, f.body([0.2, 0.1], &f.outline));
        assert!(t.pick(x, y).is_none(), "the base carries nothing to close");
        // A card, from the back.
        let mut card = up(2);
        card.q = card.die.faces[1].rest;
        let f = &card.die.faces[1];
        let (x, y) = project(&card, f.body([-0.5, 0.5], &f.outline));
        let pick = card.pick(x, y).expect("the card's other side");
        assert_eq!(pick.face, 1);
        near(pick.u, 0.25, "upright from the back too");
    }

    #[test]
    fn flat_on_a_triangle_the_whole_screen_is_the_workspace() {
        // A triangle cannot hold a screen — "it is OK if the real
        // screen doesn't fit" — but the cube lands on the real screen,
        // so flat, the face it lands on is the screen. A click in a
        // screen corner, far outside the triangle the face is, is a
        // click on the workspace, at that corner.
        let mut c = up(4);
        c.out = 0.0;
        c.stage = Stage::Settled;
        let (uv0, uv1) = (0.0, 1.0);
        let f = &c.die.faces[0];
        // The screen's corner, on the face as drawn, is off the face
        // as it is.
        assert!(!f.contains(f.body([0.99, 0.99], &c.drawn()[0])), "a triangle does not hold the screen");
        for (x, y) in [(2.0, 2.0), (1918.0, 2.0), (2.0, 1198.0), (1918.0, 1198.0), (960.0, 600.0), (100.0, 900.0), (1900.0, 1100.0)] {
            let pick = c.pick(x, y).unwrap_or_else(|| panic!("nothing under ({x}, {y})"));
            assert_eq!(pick.face, 0, "({x}, {y})");
            near(pick.u, x / 1920.0, &format!("({x}, {y}): across"));
            near(pick.v, uv0 + (y / 1200.0) * (uv1 - uv0), &format!("({x}, {y}): down"));
        }
    }

    #[test]
    fn the_cube_enters_from_the_screen_and_leaves_on_to_it() {
        // The overlay is opaque, and the cube leaves from the real
        // screen and lands on it: at either end the face it is on is
        // drawn as the screen, from whatever it is, and in between as
        // something between the two.
        let mut c = core(4);
        assert!(matches!(c.stage, Stage::Entering { .. }) && c.out == 0.0, "raised flat");
        let f = &c.die.faces[0];
        let drawn = c.drawn();
        assert!(drawn[0].len() > f.outline.len(), "the triangle, flat, has the screen's corners");
        near(area_of(&drawn[0]), 4.0 * c.aspect, "its first frame is the screen");
        for (i, d) in drawn.iter().enumerate().skip(1) {
            assert_eq!(d, &c.die.faces[i].outline, "and no other face moves");
        }
        assert_eq!(c.draw_order().last(), Some(&0), "in front of them all, and down last");
        c.out = 1.0;
        assert_eq!(c.drawn()[0], c.die.faces[0].outline, "up, the face is itself");
        // A turn, and in: on its way to the face it chose.
        c.stage = Stage::Up;
        c.wheel(true, Instant::now());
        c.let_go(Instant::now());
        assert!(matches!(c.stage, Stage::Snapping { leave: true, face: 1, .. }), "for the next face, and in");
        c.advance(Instant::now() + Duration::from_millis(1000));
        assert!(matches!(c.stage, Stage::Leaving { .. }), "the turn landed: on its way in");
        c.out = 0.5;
        let drawn = c.drawn();
        assert!(drawn[1].len() > c.die.faces[1].outline.len(), "that face is between itself and the screen");
        assert_ne!(drawn[1], c.die.faces[1].outline);
        for i in (0..c.die.faces.len()).filter(|i| *i != 1) {
            assert_eq!(drawn[i], c.die.faces[i].outline, "face {i} does not move");
        }
        assert_eq!(c.draw_order().last(), Some(&1), "and it goes down last");
        c.out = 0.0;
        c.stage = Stage::Settled;
        near(area_of(&c.drawn()[1]), 4.0 * c.aspect, "flat: the screen it lands on");
    }

    #[test]
    fn the_pick_is_the_inverse_of_the_view_on_every_solid_on_its_way_in() {
        // Pyramids on their way in: a ray met with the very triangles
        // the shader rasterizes — each face about its image's centre,
        // the landing one swollen toward the screen. A point of a face
        // is that face's, unless the swelling one has come in front of
        // it.
        for n in [3usize, 4, 5, 7] {
            let mut c = up(n);
            c.band = Some((30, 1170));
            c.q = c.die.faces[0].rest;
            c.out = 0.5;
            c.stage = Stage::Leaving { t0: Instant::now() };
            let (uv0, uv1) = (0.025, 0.975);
            let drawn = c.drawn();
            assert_eq!(c.landing(), Some(0));
            for (k, d) in drawn.iter().enumerate() {
                if k >= n || !faces_camera(&c, k) {
                    continue;
                }
                for (lx, ly) in [(0.3, -0.2), (-0.4, 0.5), (0.0, 0.0)] {
                    let (sx, sy) = project(&c, c.die.faces[k].body([lx, ly], d));
                    let pick = c.pick(sx, sy).unwrap_or_else(|| panic!("{n}: nothing under ({sx:.0}, {sy:.0}) on face {k}"));
                    if k == 0 || pick.face == k {
                        assert_eq!(pick.face, k, "{n}: face {k}'s ({lx}, {ly})");
                        near(pick.u, (lx + 1.0) * 0.5, &format!("{n}/{k}: across"));
                        near(pick.v, uv0 + (1.0 - (ly + 1.0) * 0.5) * (uv1 - uv0), &format!("{n}/{k}: down"));
                    } else {
                        assert_eq!(pick.face, 0, "{n}: face {k}'s ({lx}, {ly}) is behind the face swelling into the screen — not face {}", pick.face);
                    }
                }
            }
        }
    }
}
