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
//! The solid is a die (`anim::die`): one face a workspace, and the hand
//! turns any face to the front — top, bottom, anywhere. Its
//! orientation is one quaternion, `q`; a face is front when the solid
//! is at that face's rest rotation, and the snap from wherever the hand
//! left it is the shortest way there.
//!
//! The hand: a drag turns the solid about the screen's own axes, and
//! locks to the axis it first really moved in; the wheel goes one
//! workspace on and the cube stays up; a single click never commits —
//! a drag's release snaps to the nearest face and stays — and a
//! double-click is what selects the face in front.
//!
//! While the cube is up the camera has a seat above the solid
//! (`seat`): viewed edge-on, every prism of screen-shaped faces is a
//! rotating rectangle, and only the top says what shape it is.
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
    /// How far above the solid the camera sits while the cube is up,
    /// in degrees. Viewed edge-on, every prism of screen-shaped faces
    /// is a rectangle: the neighbours sit at a steep angle and
    /// foreshorten to slivers, and only the top says pentagon, cube or
    /// octagon.
    pub tilt_deg: f32,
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
            tilt_deg: 20.0,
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

    /// The camera's seat above the solid, radians: none flat, so every
    /// face is still the screen, pixel for pixel.
    pub fn seat(&self) -> f32 {
        self.params.tilt_deg.to_radians() * self.out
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
            .is_some_and(|f| Quat::from_axis_angle([1.0, 0.0, 0.0], self.seat()).then(self.q).rotate(f.normal)[2] > 1e-3)
    }

    /// The face under a point of the overlay, and where on it — `u`
    /// across the face's image, `v` down a full-output capture's rows
    /// (within the band). The inverse of the shader's view: a ray from
    /// the camera through the pixel, met with every face's plane, and
    /// the nearest point of the solid is the one on screen — it counts
    /// even where nothing lives on it (a face's die colour beyond its
    /// image), for behind it the solid's inside is. For the window
    /// under the pointer, when a close is asked for in cube space.
    pub fn pick(&self, x: f32, y: f32) -> Option<Pick> {
        let (scale_y, center, uv0, uv1) = self.band_map();
        let (bw, bh) = (self.size[0] as f32, self.size[1] as f32);
        let cx = (x / bw) * 2.0 - 1.0;
        let cy = ((1.0 - y / bh) * 2.0 - 1.0 - center) / scale_y;
        let dist = self.dist();
        // The camera, and the ray toward the pixel, in the view's
        // frame — then into the body's.
        let inverse = Quat::from_axis_angle([1.0, 0.0, 0.0], self.seat()).then(self.q).conj();
        let origin = inverse.rotate([0.0, 0.0, dist]);
        let dir = inverse.rotate([cx * self.aspect / FOCAL, cy / FOCAL, -1.0]);
        let mut best: Option<(f32, Option<Pick>)> = None;
        for (index, f) in self.die.faces.iter().enumerate() {
            let facing = dot(f.normal, dir);
            if facing >= 0.0 {
                continue;
            }
            let t = (f.apothem - dot(f.normal, origin)) / facing;
            let hit = add(origin, scale(dir, t));
            if t <= 0.0 || !f.contains(hit) {
                continue;
            }
            let d = sub(hit, f.centre);
            let lx = dot(d, f.right) / dot(f.right, f.right);
            // A cube's cap shows its image stretched down the face while
            // the cube is up (`stretch`, the shader's): where the point
            // is in the image is where it is on the screen.
            let stretch = if f.normal[1].abs() > 0.99 { 1.0 + (self.aspect - 1.0) * self.out } else { 1.0 };
            let ly = dot(d, f.up) / dot(f.up, f.up) / stretch;
            let pick = (lx.abs() <= 1.0 && ly.abs() <= 1.0 && index < self.faces.len()).then_some(Pick {
                face: index,
                u: (lx + 1.0) * 0.5,
                v: uv0 + (1.0 - (ly + 1.0) * 0.5) * (uv1 - uv0),
            });
            if best.is_none_or(|(tb, _)| t < tb) {
                best = Some((t, pick));
            }
        }
        best.and_then(|(_, pick)| pick)
    }

    /// The block the shader takes (`shaders/cube.wgsl`).
    pub fn uniforms(&self) -> CubeUniforms {
        let (scale_y, center, uv0, uv1) = self.band_map();
        let mut block = CubeUniforms {
            view: [self.q.v[0], self.q.v[1], self.q.v[2], self.dist()],
            frame: [self.q.w, self.seat(), self.aspect, self.dim],
            band: [scale_y, center, uv0, uv1],
            count: [self.die.faces.len() as f32, f32::from(self.die.ends), self.out, 0.0],
            faces: [FaceUniforms::zeroed(); CUBE_MAX_FACES],
        };
        for (i, f) in self.die.faces.iter().enumerate() {
            let blank = self.faces.get(i).is_none_or(|w| w.texture.is_none());
            let face = &mut block.faces[i];
            // The die's faces are the workspaces', in order; a fourth
            // face on three workspaces is the tetrahedron's dark base.
            let texture = if i < self.faces.len() { i as f32 } else { -1.0 };
            face.centre = [f.centre[0], f.centre[1], f.centre[2], texture];
            face.right = [f.right[0], f.right[1], f.right[2], f.outline.len() as f32];
            face.up = [f.up[0], f.up[1], f.up[2], if blank { 1.0 } else { 0.0 }];
            face.normal = [f.normal[0], f.normal[1], f.normal[2], f.apothem];
            for (slot, v) in face.outline.iter_mut().zip(f.outline.iter()) {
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

    /// The shader's forward projection of a body point: the solid's
    /// orientation, then the seat, then `project` — at the camera's
    /// distance and the band's mapping.
    fn project(c: &CubeCore, p: [f32; 3]) -> (f32, f32) {
        let v = Quat::from_axis_angle([1.0, 0.0, 0.0], c.seat()).then(c.q).rotate(p);
        let depth = (c.dist() - v[2]).max(0.05);
        let (scale_y, center, _, _) = c.band_map();
        let ndc_x = FOCAL / c.aspect * v[0] / depth;
        let clip_y = center + scale_y * FOCAL * v[1] / depth;
        ((ndc_x + 1.0) * 0.5 * c.size[0] as f32, (1.0 - clip_y) * 0.5 * c.size[1] as f32)
    }

    /// Whether the shader would draw face `k` at all: its normal faces
    /// the camera.
    fn faces_camera(c: &CubeCore, k: usize) -> bool {
        let v = Quat::from_axis_angle([1.0, 0.0, 0.0], c.seat()).then(c.q).rotate(c.die.faces[k].normal);
        v[2] > 0.0
    }

    // ---- the solid and its states ---------------------------------------

    #[test]
    fn every_count_is_its_die_and_starts_flat_on_its_own() {
        for n in 2..=12 {
            let c = core(n);
            assert_eq!(c.die.faces.len(), n, "{n} workspaces, {n} faces carrying them");
            assert_eq!(c.front(), Some(0), "{n}: flat on the workspace it was raised on");
            assert_eq!(c.q, c.die.faces[0].rest);
            near(c.dist(), c.die.faces[0].apothem + FOCAL, "{n}: the face a FOCAL away");
            assert_eq!(c.seat(), 0.0, "{n}: no seat flat");
            assert!(matches!(c.stage, Stage::Entering { .. }));
        }
        // "A cube can hold 6 workspaces or an octagon hold 8": the sides.
        assert_eq!(core(5).die.kind, "pentagonal drum");
        assert_eq!(core(7).die.kind, "heptagonal drum", "a true septagon");
        assert_eq!(core(8).die.kind, "octagonal drum");
    }

    #[test]
    fn entered_on_the_fifth_it_starts_on_that_side() {
        let c = CubeCore::new(faces(5), 4, CubeParams::default(), 1.6, None, [1920, 1200], false, Instant::now());
        assert_eq!(c.front(), Some(4));
        assert_eq!(c.q, c.die.faces[4].rest);
    }

    #[test]
    fn the_faces_on_screen_are_the_ones_that_face_the_camera() {
        // Which faces to keep live (`live.rs`): at rest on a side, the
        // front and — from the seat — the top; never the back or the
        // bottom.
        // (The box's side normals carry rounding in the third decimal
        // of the seventh: an edge-on face reads a hair positive unless
        // "facing" asks for more than that.)
        let c = up(6);
        let seen: Vec<bool> = (0..6).map(|k| c.facing(k)).collect();
        assert_eq!(seen, [true, false, false, false, true, false], "the front and the top, from the seat");
        assert!(!c.facing(6), "no such face is on screen");
        // Turned over the top, the top is front and the front's face
        // still shows; the back does not.
        let mut c = up(6);
        c.q = Quat::from_axis_angle([1.0, 0.0, 0.0], 1.0).then(c.die.faces[0].rest);
        assert!(c.facing(4) && c.facing(0) && !c.facing(2));
    }

    #[test]
    fn the_camera_sits_above_the_solid_while_it_is_up() {
        // Brian, 2027-01-01: "there are 5 windows open, so it should be
        // a pentagon. It is still a rotating rectangle / cube." The
        // solid had five sides; from edge-on a prism of screen-shaped
        // faces is a rectangle, its neighbours foreshortened to slivers.
        let mut c = up(6);
        let tilt = c.params.tilt_deg.to_radians();
        assert!(tilt > 0.2 && tilt < 0.6, "a seat that shows the top without drowning the faces");
        near(c.seat(), tilt, "at rest: the seat, so the top says the shape");
        c.out = 0.0;
        assert_eq!(c.seat(), 0.0, "flat, there is no seat: the face is the screen");
    }

    #[test]
    fn the_flat_state_is_the_screen_on_every_face() {
        // Resting on any face, flat, the shader puts the face's image
        // on the screen: its centre at the screen's, its edges at the
        // screen's.
        for n in [4usize, 5, 7, 8, 12] {
            let mut c = up(n);
            for k in 0..n {
                c.q = c.die.faces[k].rest;
                assert_eq!(c.front(), Some(k), "{n}/{k}");
                c.out = 0.0;
                c.stage = Stage::Settled;
                let f = &c.die.faces[k];
                near(c.dist() - f.apothem, FOCAL, &format!("{n}/{k}: the plane a FOCAL away"));
                let (x, y) = project(&c, f.centre);
                near(x, 960.0, &format!("{n}/{k}: the image's centre, across"));
                near(y, 600.0, &format!("{n}/{k}: the image's centre, down"));
                // (To a hundredth of a pixel: a dodecagon's corners are
                // computed through tangents of fifteen degrees.)
                let (x, _) = project(&c, f.image_point(1.0, 0.0));
                assert!((x - 1920.0).abs() < 0.01, "{n}/{k}: its right edge at the screen's: {x}");
                let (_, y) = project(&c, f.image_point(0.0, 1.0));
                assert!((y - 0.0).abs() < 0.01, "{n}/{k}: its top edge at the screen's: {y}");
                c.out = 1.0;
                c.stage = Stage::Up;
            }
        }
    }

    // ---- the hand ---------------------------------------------------------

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
        assert_eq!(c.die.kind, "pentagonal drum", "five sides for five: the cube loses its ends");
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
        assert_eq!(c.die.kind, "cube");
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
        assert_eq!(c.die.kind, "square drum");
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
        assert_eq!(u.count[0], 6.0, "six faces, six instances");
        near(u.view[3], c.dist(), "the distance");
        near(u.frame[0], c.q.w, "the orientation's w");
        near(u.frame[1], c.seat(), "the seat");
        near(u.frame[2], c.aspect, "the aspect");
        for (i, f) in c.die.faces.iter().enumerate() {
            let slot = &u.faces[i];
            assert_eq!(slot.centre[3], i as f32, "face {i} shows workspace {i}");
            assert_eq!(slot.right[3], f.outline.len() as f32, "its outline's count");
            assert_eq!(slot.normal[3], f.apothem);
            assert_eq!(slot.up[3], 1.0, "no scene captured yet: blank");
            for k in 0..f.outline.len() {
                near(slot.outline[k][0], f.outline[k][0], "an outline vertex");
            }
        }
        assert_eq!(u.faces[6].centre[3], 0.0, "no seventh face: zeroed");
    }

    #[test]
    fn three_workspaces_are_a_triangular_drum() {
        let mut c = up(3);
        let u = c.uniforms();
        assert_eq!(u.count[0], 3.0, "three sides carry them");
        assert_eq!(u.count[1], 1.0, "and the block says the ends are the solid's own");
        assert_eq!(c.front(), Some(0));
        c.wheel(true, Instant::now());
        let Stage::Snapping { face, .. } = c.stage else { panic!("not snapping") };
        assert_eq!(face, 1);
    }

    #[test]
    fn the_block_tells_a_drum_from_the_cube() {
        let mut c = up(7);
        c.out = 0.6;
        let u = c.uniforms();
        assert_eq!((u.count[0], u.count[1], u.count[2]), (7.0, 1.0, 0.6), "seven faces, a drum, the zoom for the caps' stretch");
        let u = up(6).uniforms();
        assert_eq!((u.count[0], u.count[1]), (6.0, 0.0), "the cube: six faces, its ends among them");
        let u = up(2).uniforms();
        assert_eq!((u.count[0], u.count[1]), (2.0, 0.0), "a card has no ends");
    }

    // ---- the pick: the inverse of the shader's view ----------------------

    #[test]
    fn the_pick_is_the_inverse_of_the_view_on_every_face_in_sight() {
        let mut c = up(6);
        c.band = Some((30, 1170));
        // Turned as a hand leaves it: a spin and a roll.
        c.q = Quat::from_axis_angle([1.0, 0.0, 0.0], 0.35).then(Quat::from_axis_angle([0.0, 1.0, 0.0], 0.6)).then(c.die.faces[0].rest);
        let (uv0, uv1) = (0.025, 0.975);
        let in_sight: Vec<usize> = (0..6).filter(|&k| faces_camera(&c, k)).collect();
        assert!(in_sight.contains(&0) && in_sight.contains(&3) && in_sight.contains(&4), "the front, the left neighbour, the top: {in_sight:?}");
        assert!(!in_sight.contains(&1), "the right neighbour swung out");
        for &k in &in_sight {
            // A cap's image is stretched down the face while the cube is
            // up, so its `v` runs through the capture's rows over the
            // whole stretched height.
            let stretch = if c.die.faces[k].normal[1].abs() > 0.99 { 1.0 + (c.aspect - 1.0) * c.out } else { 1.0 };
            for (lx, ly) in [(0.3, -0.2), (-0.4, 0.5), (0.0, 0.0)] {
                let (sx, sy) = project(&c, c.die.faces[k].image_point(lx, ly));
                let pick = c.pick(sx, sy).unwrap_or_else(|| panic!("nothing under ({sx:.0}, {sy:.0}) on face {k}"));
                assert_eq!(pick.face, k, "from inside face {k}");
                near(pick.u, (lx + 1.0) * 0.5, "across");
                near(pick.v, uv0 + (1.0 - (ly / stretch + 1.0) * 0.5) * (uv1 - uv0), "down the capture's rows");
            }
        }
    }

    #[test]
    fn the_pick_knows_what_is_in_front() {
        let mut c = up(6);
        c.q = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.6).then(c.die.faces[0].rest);
        assert!(!faces_camera(&c, 1), "the right neighbour is round the back");
        let (x, y) = project(&c, c.die.faces[1].image_point(0.0, 0.0));
        // Where it would be, the solid's inside is — and what is on
        // screen there is a face that faces the camera, if anything.
        if let Some(pick) = c.pick(x, y) {
            assert!(pick.face != 1 && faces_camera(&c, pick.face), "never a face that is turned away: {:?}", pick.face);
        }
        // A corner of the screen, past the solid: nothing.
        assert!(c.pick(4.0, 4.0).is_none());
    }

    #[test]
    fn the_pick_beyond_the_stretch_is_nobody() {
        // The stretch rides the zoom, as the seat does: part-way up, the
        // cap's image fills part of the cap, and the strip beyond it is
        // still the die's colour — and nobody's to close.
        let mut c = up(6);
        c.out = 0.8;
        c.q = c.die.faces[0].rest;
        let top = &c.die.faces[4];
        let stretch = 1.0 + (c.aspect - 1.0) * c.out;
        assert!(stretch < c.aspect, "not yet the whole cap");
        let within = top.image_point(0.0, -0.96 * stretch);
        let beyond = top.image_point(0.0, -1.04 * stretch);
        assert!(top.contains(beyond), "still on the cap");
        let (x, y) = project(&c, within);
        assert_eq!(c.pick(x, y).map(|p| p.face), Some(4), "inside the stretched image");
        let (x, y) = project(&c, beyond);
        assert!(c.pick(x, y).is_none(), "beyond it");
        // A corner of the screen, past the solid: nothing.
        assert!(c.pick(4.0, 4.0).is_none());
    }

    #[test]
    fn a_click_on_the_cubes_stretched_cap_lands_where_the_eye_looks() {
        // While the cube is up the cap's image fills the square it sits
        // in; a click in the strip that is only image because of the
        // stretch is a click on the workspace, at the stretched place.
        let mut c = up(6);
        c.q = c.die.faces[4].rest;
        let top = &c.die.faces[4];
        assert!((1.0 + (c.aspect - 1.0) * c.out - c.aspect).abs() < 1e-5, "stretched by the aspect while up");
        // 70% of the way down the cap's half-depth: outside the band
        // (|ly| = 1.12), inside the image once stretched (0.7).
        let point = top.image_point(0.0, -0.7 * c.aspect);
        let (x, y) = project(&c, point);
        let pick = c.pick(x, y).expect("the stretched image is the workspace");
        assert_eq!(pick.face, 4);
        near(pick.v, (1.0 - (-0.7 + 1.0) * 0.5), "70% of the way down the capture's band");
        // Flat, there is no stretch: the same body point is the die's
        // colour beyond the band, and nobody's.
        c.out = 0.0;
        let (x, y) = project(&c, point);
        assert!(c.pick(x, y).is_none(), "flat, the band is the screen and the strip is the cap");
    }

    #[test]
    fn the_pick_on_a_drums_last_side_and_a_card() {
        let mut p = up(5);
        p.q = p.die.faces[4].rest;
        let (x, y) = project(&p, p.die.faces[4].image_point(0.5, -0.5));
        let pick = p.pick(x, y).expect("the fifth side");
        assert_eq!(pick.face, 4);
        near(pick.u, 0.75, "across its image");
        // A drum's ends are nobody's: tipped to look at the top end, the
        // middle of it is over no workspace.
        let mut d = up(7);
        d.params.tilt_deg = 0.0;
        d.q = Quat::from_axis_angle([1.0, 0.0, 0.0], 1.0).then(d.die.faces[0].rest);
        let (x, y) = project(&d, [0.0, 1.0, 0.0]);
        assert!(d.pick(x, y).is_none(), "the end carries nothing to close");
        let mut card = up(2);
        card.q = card.die.faces[1].rest;
        let (x, y) = project(&card, card.die.faces[1].image_point(-0.5, 0.5));
        let pick = card.pick(x, y).expect("the card's other side");
        assert_eq!(pick.face, 1);
        near(pick.u, 0.25, "upright from the back too");
    }
}
