// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `cube` — the interactive cube: the monitor's workspaces on the faces
//! of a solid, turned by the hand. The old Compiz cube. Less an
//! animation the daemon plays than a mode it hosts: [`CubeCore`] is the
//! state, shared (`Rc<RefCell<_>>`, like the drag cloth's) between the
//! animation that draws it and the daemon, which feeds it the pointer
//! and the scenes and does the workspace switch when the cube comes
//! back flat.
//!
//! The solid's shape is *created* from how many workspaces it carries
//! (Brian's model, verbatim: "a cube can hold 6 workspaces or an octagon
//! hold 8"): six are a cube — four around a vertical axis, the fifth on
//! top, the sixth underneath — and any other count is a prism with
//! exactly that many sides, a side that has no workspace never existing
//! ([`sides_for`]). The camera orbits the centre: `yaw` around the axis
//! (unbounded — the hand can wind it round; side `k` is front at
//! `k · step`), the hand's `roll` above or below it (±90°: a cap
//! front-on) — and, while the cube is up, the camera's seat above the
//! solid (`view_pitch`), without which every prism of screen-shaped
//! faces is a rotating rectangle.
//!
//! The hand: a drag locks to the axis it first really moved in, so a
//! spin does not wander upward; the wheel turns one side and the cube
//! stays up; a single click never commits — a drag's release snaps to
//! the nearest face and stays — and a double-click is what selects the
//! face in front.
//!
//! A window closed in cube space ([`CubeCore::pick`] finds it) can
//! empty its workspace, and the workspace goes: the solid re-forms
//! around what is left ([`CubeCore::workspace_gone`]) — it recedes and
//! fades, is re-shaped, and comes back with the same workspace in
//! front.
//!
//! The look is hyprimate's cube's — its focal length (`FOCAL`), the
//! bluish light on a face, the colours of its caps, `zoom` as a
//! parameter. hyprimate's cube is a quarter turn between two faces on
//! a timer; the solid and the grab are this daemon's own
//! (`shaders/cube.wgsl` has the geometry).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::Animation;
use crate::gpu::{CubeDraw, CubeUniforms, CUBE_MAX_FACES, DrawOp};

/// hyprimate's `SOLID_FOCAL`: the distance, in half-heights, at which
/// a face front-on fills the screen.
pub const FOCAL: f32 = 3.4;

const TAU: f32 = std::f32::consts::TAU;
const HALF: f32 = std::f32::consts::FRAC_PI_2;

/// How far the hand must move, px, before it is a drag and not a click.
const CLICK_SLACK: f32 = 6.0;

/// Half of a re-form: the solid recedes and fades, then is back.
const REFORM_HALF_MS: u64 = 200;

/// How far the solid recedes to re-form, in half-heights.
const REFORM_RECEDE: f32 = 3.2;

/// The solid's shape by how many workspaces it carries: a cube's four
/// sides for six (the fifth and sixth go on its caps), and for any
/// other count a prism with exactly that many sides — two a card,
/// three a triangle, eight an octagon — one workspace to a side, never
/// a blank face to spare.
pub fn sides_for(workspaces: usize) -> usize {
    match workspaces {
        6 => 4,
        n => n.clamp(2, CUBE_MAX_FACES),
    }
}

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
    /// Pixels of a drag that turn the cube one side — or roll it from a
    /// side onto a cap, a quarter turn.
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
    pub texture: Option<wgpu::Texture>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stage {
    /// Zooming out from the flat screen; a drag may already hold it.
    Entering { t0: Instant },
    /// Up, waiting for the hand.
    Up,
    /// Turning to a face; `leave` then zooms back in.
    Snapping { from_yaw: f32, to_yaw: f32, from_pitch: f32, to_pitch: f32, t0: Instant, leave: bool },
    /// A workspace went while the cube was up. First half: the solid
    /// recedes and fades; then it is re-formed around what is left, the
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

/// Where the cube can come to rest: a yaw and a pitch, and the face
/// that puts in front — `None` when the solid is pointing at a blank.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Target {
    pub yaw: f32,
    pub pitch: f32,
    pub face: Option<usize>,
}

/// Which way a drag goes: decided by the hand's first real move.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Axis {
    Horizontal,
    Vertical,
}

pub struct CubeCore {
    /// Every workspace, in ring order: the sides first, then the top,
    /// then the bottom.
    pub faces: Vec<Face>,
    /// How many of `faces` are sides; the one after them is the top,
    /// the one after that the bottom.
    pub sides: usize,
    pub yaw: f32,
    /// The hand's roll, radians ±90° — where the solid can land:
    /// positive onto the top. What it is *seen* at is
    /// [`view_pitch`](Self::view_pitch).
    pub roll: f32,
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
    /// The hand's motion since the press, by axis, and the axis it
    /// locked to.
    moved: (f32, f32),
    axis: Option<Axis>,
    pub stage: Stage,
    pub last_event: Instant,
    /// When the last click was, for the one after it.
    last_click: Option<Instant>,
    /// How far the solid sits back while it re-forms, in half-heights,
    /// and how bright its faces are meanwhile (1: as they are).
    recede: f32,
    dim: f32,
    /// Where a re-form leaves the solid: the workspace that was in
    /// front, in the new shape.
    reform_aim: Option<Target>,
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
        let sides = sides_for(faces.len());
        // Flat on the workspace the cube was raised on: a side
        // front-on, or rolled onto the top or the bottom.
        let aim = resting_place(current.min(faces.len().saturating_sub(1)), sides, TAU / sides.max(1) as f32);
        CubeCore {
            faces,
            sides,
            yaw: aim.yaw,
            roll: aim.pitch,
            out: 0.0,
            aspect,
            band,
            size,
            params,
            holding,
            travelled: 0.0,
            moved: (0.0, 0.0),
            axis: None,
            stage: Stage::Entering { t0: now },
            last_event: now,
            last_click: None,
            recede: 0.0,
            dim: 1.0,
            reform_aim: None,
            leave_after: false,
        }
    }

    /// The angle between sides.
    pub fn step(&self) -> f32 {
        TAU / self.sides.max(1) as f32
    }

    /// The apothem: where the sides meet.
    pub fn apothem(&self) -> f32 {
        self.aspect / (self.step() * 0.5).tan()
    }

    /// The camera's distance. Flat on a side, the depth to it is
    /// `FOCAL` — where a side front-on is the screen pixel for pixel;
    /// flat on a cap, the depth to the cap is `FOCAL` too (the cap is a
    /// half-height from the centre), so the orbit's radius eases from
    /// the apothem to 1 as it rolls. The cube is `1 + 2.4·zoom`
    /// half-heights further back — and `recede` more while it re-forms.
    pub fn dist(&self) -> f32 {
        let (c, s) = (self.roll.cos(), self.roll.sin());
        let radius = self.apothem() * c * c + s * s;
        radius + FOCAL + self.out * (1.0 + 2.4 * self.params.zoom) + self.recede
    }

    /// The pitch the solid is *seen* at: the hand's roll, and — while
    /// the cube is up — the camera's seat above it. The seat rises with
    /// the zoom (`out`: 0 is flat, so every face is still the screen,
    /// pixel for pixel) and gives way as the hand rolls onto a cap:
    /// front-on is front-on.
    pub fn view_pitch(&self) -> f32 {
        self.roll + self.params.tilt_deg.to_radians() * self.out * self.roll.cos().max(0.0)
    }

    /// The index of the top face, when a workspace sits on it.
    pub fn top(&self) -> Option<usize> {
        (self.sides < self.faces.len()).then_some(self.sides)
    }

    /// The index of the bottom face, when a workspace sits under it.
    pub fn bottom(&self) -> Option<usize> {
        (self.sides + 1 < self.faces.len()).then_some(self.sides + 1)
    }

    /// How far the hand may roll it: a quarter turn onto a cap when
    /// the solid has ends at all; a card (two faces back to back) has
    /// none, and only spins.
    fn roll_limit(&self) -> f32 {
        if self.sides < 3 {
            0.0
        } else {
            HALF
        }
    }

    /// The face a yaw and a pitch put in front: a cap past 45° of roll,
    /// else the nearest side — `None` when that side is blank.
    pub fn face_index(&self, yaw: f32, pitch: f32) -> Option<usize> {
        if pitch > HALF / 2.0 {
            self.top()
        } else if pitch < -HALF / 2.0 {
            self.bottom()
        } else {
            self.side((yaw / self.step()).round() as i64)
        }
    }

    /// The workspace on the `k`-th side (either way round the ring),
    /// when there is one.
    fn side(&self, k: i64) -> Option<usize> {
        match k.rem_euclid(self.sides as i64) as usize {
            i if i < self.sides && i < self.faces.len() => Some(i),
            _ => None,
        }
    }

    /// The yaw of the nearest side that carries a workspace: the nearest
    /// one first, then out both ways, so a blank side is never where
    /// the cube comes to rest. The yaw keeps winding the way it was
    /// going (`k` is not taken round the ring).
    fn nearest_lived_yaw(&self, yaw: f32) -> f32 {
        let step = self.step();
        let k0 = (yaw / step).round() as i64;
        for d in 0..=self.sides as i64 {
            for k in [k0 + d, k0 - d] {
                if self.side(k).is_some() {
                    return k as f32 * step;
                }
            }
        }
        yaw
    }

    /// Where the cube would come to rest from where it is: the nearest
    /// side, or — past 45° of roll — the top or the bottom, at the yaw
    /// where its image is upright. A cap with no workspace on it is not
    /// a resting place: the cube rolls back to a side.
    pub fn target(&self) -> Target {
        let cap = if self.roll > HALF / 2.0 {
            self.top().map(|i| (i, HALF))
        } else if self.roll < -HALF / 2.0 {
            self.bottom().map(|i| (i, -HALF))
        } else {
            None
        };
        if let Some((face, pitch)) = cap {
            // The image on a cap is upright at a whole turn from home.
            return Target { yaw: (self.yaw / TAU).round() * TAU, pitch, face: Some(face) };
        }
        let yaw = self.nearest_lived_yaw(self.yaw);
        Target { yaw, pitch: 0.0, face: self.face_index(yaw, 0.0) }
    }

    /// Where it is going: a turn in flight keeps its destination, so a
    /// click mid-turn means the face the wheel chose, not the one it
    /// half left — and a re-form ends with its own workspace in front.
    fn destination(&self) -> Target {
        match self.stage {
            Stage::Snapping { to_yaw, to_pitch, .. } => {
                Target { yaw: to_yaw, pitch: to_pitch, face: self.face_index(to_yaw, to_pitch) }
            }
            Stage::Reforming { .. } => self.reform_aim.unwrap_or_else(|| self.target()),
            _ => self.target(),
        }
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
            self.moved = (0.0, 0.0);
            self.axis = None;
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
        self.moved.0 += dx;
        self.moved.1 += dy;
        // The drag is a spin or a roll, by which way the hand first
        // really moved; it stays that for the press.
        if self.axis.is_none() {
            let (mx, my) = (self.moved.0.abs(), self.moved.1.abs());
            if mx.max(my) > CLICK_SLACK {
                self.axis = Some(if mx >= my { Axis::Horizontal } else { Axis::Vertical });
            }
        }
        match self.axis {
            // The front face follows the hand: pulled right, it is the
            // neighbour on the left that comes in, so the yaw falls.
            Some(Axis::Horizontal) => self.yaw -= dx / self.params.px_per_face * self.step(),
            // Pulled down, the top rolls toward the viewer.
            Some(Axis::Vertical) => {
                let limit = self.roll_limit();
                let per_px = HALF / self.params.px_per_face;
                self.roll = (self.roll + dy * per_px).clamp(-limit, limit);
            }
            None => {}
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
        if matches!(self.stage, Stage::Entering { .. } | Stage::Up) {
            let target = self.target();
            self.snap_to(target, now, false);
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
                let target = self.destination();
                self.snap_to(target, now, true);
            }
            _ => {}
        }
    }

    /// The wheel: one side on (`next`) or back, and the cube stays up —
    /// notch after notch — with the hand still holding it if it was. A
    /// notch that lands while a turn is in flight carries on from where
    /// that turn was going; from a cap, it comes back to the ring.
    pub fn wheel(&mut self, next: bool, now: Instant) {
        self.last_event = now;
        let step = self.step();
        let (base, base_pitch) = match self.stage {
            Stage::Entering { .. } | Stage::Up if self.roll.abs() > HALF / 2.0 => ((self.yaw / TAU).round() * TAU, 0.0),
            Stage::Entering { .. } | Stage::Up => ((self.yaw / step).round() * step, 0.0),
            Stage::Snapping { to_yaw, to_pitch, leave: false, .. } => (to_yaw, to_pitch),
            _ => return,
        };
        let yaw = if next { base + step } else { base - step };
        let target = Target { yaw, pitch: base_pitch, face: self.face_index(yaw, base_pitch) };
        self.snap_to(target, now, false);
    }

    fn snap_to(&mut self, target: Target, now: Instant, leave: bool) {
        self.stage = Stage::Snapping {
            from_yaw: self.yaw,
            to_yaw: target.yaw,
            from_pitch: self.roll,
            to_pitch: target.pitch,
            t0: now,
            leave,
        };
    }

    /// The workspace on the face the cube is flat on, once it is —
    /// `None` on a blank. The daemon switches to it unless the view is
    /// there already: the view can have moved under the cube by itself
    /// (a workspace whose last window went takes the view elsewhere).
    pub fn settled_ws(&self) -> Option<String> {
        self.face_index(self.yaw, self.roll).map(|i| self.faces[i].ws.clone())
    }

    /// The daemon has done the switch (or there was nothing to do).
    pub fn switched(&mut self, now: Instant) {
        if self.stage == Stage::Settled {
            self.stage = Stage::Holding { until: now + Duration::from_millis(self.params.hold_ms) };
        }
    }

    /// A workspace went while the cube was up — its last window was
    /// closed in cube space. The solid re-forms around what is left:
    /// the face goes, the shape is the new count's, and the same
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
        let front = self
            .destination()
            .face
            .filter(|&i| i != gone)
            .map(|i| self.faces[i].ws.clone());
        self.faces.remove(gone);
        self.sides = sides_for(self.faces.len());
        let step = self.step();
        let index = front
            .or_else(|| self.faces.get(gone.min(self.faces.len().saturating_sub(1))).map(|f| f.ws.clone()))
            .and_then(|w| self.faces.iter().position(|f| f.ws == w))
            .unwrap_or(0);
        let mut aim = resting_place(index, self.sides, step);
        aim.face = Some(index);
        self.axis = None;
        self.moved = (0.0, 0.0);
        let on_the_way_out = !matches!(self.stage, Stage::Entering { .. } | Stage::Up | Stage::Snapping { leave: false, .. });
        if on_the_way_out || was_there == 2 {
            aim.yaw = nearest_turn(self.yaw, aim.yaw);
            self.yaw = aim.yaw;
            self.roll = aim.pitch;
            self.reform_aim = None;
            if was_there == 2 {
                // One workspace left: there is nothing to turn to.
                self.snap_to(aim, now, true);
            }
            return true;
        }
        self.reform_aim = Some(aim);
        self.leave_after = false;
        self.stage = Stage::Reforming { t0: now, swapped: false };
        true
    }

    /// The middle of a re-form, at black: the re-formed solid faces
    /// the workspace it was facing.
    fn reform_swap(&mut self) {
        if let Some(aim) = self.reform_aim.take() {
            self.yaw = nearest_turn(self.yaw, aim.yaw);
            self.roll = aim.pitch;
        }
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
            Stage::Snapping { from_yaw, to_yaw, from_pitch, to_pitch, t0, leave } => {
                let u = frac(now.duration_since(t0), self.params.snap_ms);
                let e = 1.0 - (1.0 - u).powi(3);
                self.yaw = from_yaw + (to_yaw - from_yaw) * e;
                self.roll = from_pitch + (to_pitch - from_pitch) * e;
                if u >= 1.0 {
                    self.yaw = to_yaw;
                    self.roll = to_pitch;
                    self.stage = if leave { Stage::Leaving { t0: now } } else { Stage::Up };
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
                    self.reform_swap();
                    swapped = true;
                }
                if u >= 1.0 {
                    self.recede = 0.0;
                    self.dim = 1.0;
                    self.reform_aim = None;
                    let leave = std::mem::take(&mut self.leave_after);
                    self.stage = Stage::Up;
                    if leave {
                        let target = self.target();
                        self.snap_to(target, now, true);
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

    /// The face under a point of the overlay, and where on it — `u`
    /// across the face's image, `v` down a full-output capture's rows
    /// (within the band). The inverse of the shader's projection: a ray
    /// from the camera through the pixel, met with the solid's front
    /// faces, the nearest first. For the window under the pointer, when
    /// a close is asked for in cube space.
    pub fn pick(&self, x: f32, y: f32) -> Option<Pick> {
        type V = [f32; 3];
        let dot = |a: V, b: V| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let (scale_y, center, uv0, uv1) = self.band_map();
        let (bw, bh) = (self.size[0] as f32, self.size[1] as f32);
        let cx = (x / bw) * 2.0 - 1.0;
        let cy = ((1.0 - y / bh) * 2.0 - 1.0 - center) / scale_y;
        // In the camera's frame: from the camera toward the pixel, per
        // unit of depth.
        let aspect = self.aspect;
        let origin_v: V = [0.0, 0.0, self.dist()];
        let dir_v: V = [cx * aspect / FOCAL, cy / FOCAL, -1.0];
        // Into the world: the inverse of the shader's view turn.
        let view = self.view_pitch();
        let (c, s) = (view.cos(), -view.sin());
        let unpitch = |v: V| -> V { [v[0], c * v[1] - s * v[2], s * v[1] + c * v[2]] };
        let (c, s) = (self.yaw.cos(), self.yaw.sin());
        let unyaw = |v: V| -> V { [c * v[0] + s * v[2], v[1], -s * v[0] + c * v[2]] };
        let origin = unyaw(unpitch(origin_v));
        let dir = unyaw(unpitch(dir_v));
        let step = self.step();
        let apothem = self.apothem();
        // The nearest surface the ray meets is the one on screen — and
        // it counts as a surface even where nothing lives on it (a cap's
        // strip beside its band, a blank side): behind it the solid's
        // inside is, and a face seen from inside is nobody's.
        let mut best: Option<(f32, Option<Pick>)> = None;
        let consider = |best: &mut Option<(f32, Option<Pick>)>, t: f32, pick: Option<Pick>| {
            if t > 0.0 && best.is_none_or(|(tb, _)| t < tb) {
                *best = Some((t, pick));
            }
        };
        for k in 0..self.sides {
            let (sin, cos) = ((k as f32 * step).sin(), (k as f32 * step).cos());
            let normal: V = [sin, 0.0, cos];
            let tangent: V = [cos, 0.0, -sin];
            let facing = dot(normal, dir);
            if facing >= 0.0 {
                continue;
            }
            let t = (apothem - dot(normal, origin)) / facing;
            let h: V = [origin[0] + t * dir[0], origin[1] + t * dir[1], origin[2] + t * dir[2]];
            let (lx, ly) = (dot(h, tangent), h[1]);
            if lx.abs() > aspect || ly.abs() > 1.0 {
                continue;
            }
            let pick = self.side(k as i64).map(|face| Pick {
                face,
                u: (lx / aspect + 1.0) * 0.5,
                v: uv0 + (1.0 - ly) * 0.5 * (uv1 - uv0),
            });
            consider(&mut best, t, pick);
        }
        // The caps: hit when the ray meets their plane from the side the
        // camera is on, inside the footprint — and only the middle band
        // carries a workspace.
        for (crown, height) in [(true, 1.0), (false, -1.0)] {
            if dir[1] == 0.0 || (crown && dir[1] >= 0.0) || (!crown && dir[1] <= 0.0) {
                continue;
            }
            let t = (height - origin[1]) / dir[1];
            let h: V = [origin[0] + t * dir[0], height, origin[2] + t * dir[2]];
            let inside = (0..self.sides).all(|k| {
                let a = k as f32 * step;
                h[0] * a.sin() + h[2] * a.cos() <= apothem + 1e-4
            });
            if !inside {
                continue;
            }
            let pick = if h[2].abs() <= 1.0 {
                let face = if crown { self.top() } else { self.bottom() };
                let v_face = if crown { (h[2] + 1.0) * 0.5 } else { (1.0 - h[2]) * 0.5 };
                face.map(|face| Pick { face, u: (h[0] + aspect) / (2.0 * aspect), v: uv0 + v_face * (uv1 - uv0) })
            } else {
                None
            };
            consider(&mut best, t, pick);
        }
        best.and_then(|(_, pick)| pick)
    }

    /// The block the shader takes (`shaders/cube.wgsl`).
    pub fn uniforms(&self) -> CubeUniforms {
        let sides = self.sides;
        let step = self.step();
        // The band's share of the surface's height, its centre in clip
        // space (y up), and the rows of a full-output capture a face
        // shows.
        let (scale_y, center, uv0, uv1) = self.band_map();
        let mut slices = [[0.0f32; 4]; CUBE_MAX_FACES];
        for (i, slice) in slices.iter_mut().enumerate() {
            *slice = [
                i as f32 * step,
                // A side with no workspace, or whose scene is not
                // captured yet, is blank.
                if i < sides && self.faces.get(i).is_none_or(|f| f.texture.is_none()) { 1.0 } else { 0.0 },
                // Every face — the caps too, by their index — is this
                // bright: 1, or fading while the solid re-forms.
                self.dim,
                0.0,
            ];
        }
        CubeUniforms {
            view: [self.yaw, self.view_pitch(), self.dist(), self.aspect],
            params: [sides as f32, step, scale_y, center],
            crop: [uv0, uv1, self.top().map_or(0.0, |_| 1.0), self.bottom().map_or(0.0, |_| 1.0)],
            slices,
        }
    }
}

/// Where face `index` is front-on: side `k` at `k · step`, the top
/// looked down on, the bottom looked up at — each with its image
/// upright.
fn resting_place(index: usize, sides: usize, step: f32) -> Target {
    if index < sides {
        Target { yaw: index as f32 * step, pitch: 0.0, face: Some(index) }
    } else if index == sides {
        Target { yaw: 0.0, pitch: HALF, face: Some(index) }
    } else {
        Target { yaw: 0.0, pitch: -HALF, face: Some(index) }
    }
}

/// The angle equivalent to `to` that is nearest `from`: a re-form does
/// not unwind the hand's turns.
fn nearest_turn(from: f32, to: f32) -> f32 {
    to + TAU * ((from - to) / TAU).round()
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
            (core.uniforms(), core.faces.iter().map(|f| f.texture.clone()).collect(), core.band)
        };
        // The shader's texture array is the sides, the top, the bottom.
        self.textures = textures;
        ops.push(DrawOp::Clear([0.0; 4]));
        ops.push(DrawOp::Cube(CubeDraw {
            faces: self.textures.iter().map(|t| t.as_ref()).collect(),
            uniforms,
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
        assert!((a - b).abs() < 1e-4, "{what}: {a} vs {b}");
    }

    #[test]
    fn the_shape_is_created_from_the_count() {
        // "a cube can hold 6 workspaces or an octagon hold 8": six are
        // a cube, every other count a prism of exactly that many sides.
        assert_eq!(sides_for(2), 2, "two: a card");
        assert_eq!(sides_for(3), 3);
        assert_eq!(sides_for(4), 4);
        assert_eq!(sides_for(5), 5, "five: a pentagon, not a cube with a face to spare");
        assert_eq!(sides_for(6), 4, "six: the cube — four sides, a top, a bottom");
        assert_eq!(sides_for(7), 7);
        assert_eq!(sides_for(8), 8, "an octagon");
        assert_eq!(sides_for(12), 12);
    }

    #[test]
    fn six_are_a_cube_and_only_six_wears_caps() {
        let c = core(6);
        assert_eq!(c.sides, 4, "four around");
        assert_eq!(c.top(), Some(4), "the fifth on top");
        assert_eq!(c.bottom(), Some(5), "the sixth underneath");
        for n in [2, 3, 4, 5, 7, 8] {
            let c = core(n);
            assert_eq!(c.sides, n, "{n} workspaces, {n} sides");
            assert_eq!((c.top(), c.bottom()), (None, None), "{n}: every face is a side");
            // And every side is a workspace: none blank.
            assert!((0..c.sides).all(|k| c.side(k as i64) == Some(k)));
        }
    }

    #[test]
    fn the_sides_in_front_wrap_both_ways() {
        let c = core(5);
        let step = c.step();
        assert_eq!(c.face_index(-0.4 * step, 0.0), Some(0), "less than half a side away is still the side");
        assert_eq!(c.face_index(-0.6 * step, 0.0), Some(4), "just past the halfway is the last one");
        assert_eq!(c.face_index(7.3 * step, 0.0), Some(2), "wound round past the ring: seven sides on is two");
    }

    #[test]
    fn a_drag_locks_to_the_axis_the_hand_first_moved_in() {
        let mut c = up(4);
        let now = Instant::now();
        c.press(now);
        c.motion(20.0, 3.0, now);
        assert_eq!(c.axis, Some(Axis::Horizontal));
        let pitch = c.roll;
        // A long spin with a drifting hand: no roll.
        for _ in 0..20 {
            c.motion(30.0, 4.0, now);
        }
        assert_eq!(c.roll, pitch, "a spin does not wander upward");
        assert!(c.yaw < 0.0, "and it turned");
    }

    #[test]
    fn a_vertical_drag_rolls_onto_the_top_and_stops_at_it() {
        let mut c = up(6);
        let now = Instant::now();
        c.press(now);
        c.motion(2.0, 20.0, now);
        assert_eq!(c.axis, Some(Axis::Vertical));
        c.motion(0.0, 5000.0, now);
        assert!((c.roll - HALF).abs() < 1e-5, "a quarter turn, front-on to the top");
        assert_eq!(c.face_index(c.yaw, c.roll), Some(4), "the workspace on top");
        c.motion(0.0, -5000.0, now);
        assert!((c.roll + HALF).abs() < 1e-5, "and under, to the bottom");
        assert_eq!(c.face_index(c.yaw, c.roll), Some(5));
    }

    #[test]
    fn the_camera_sits_above_the_solid_while_it_is_up() {
        // Brian, 2027-01-01: "there are 5 windows open, so it should be
        // a pentagon. It is still a rotating rectangle / cube." The
        // solid had five sides; from edge-on a prism of screen-shaped
        // faces is a rectangle, its neighbours foreshortened to slivers.
        let mut c = up(5);
        let tilt = c.params.tilt_deg.to_radians();
        assert!(tilt > 0.2 && tilt < 0.6, "a seat that shows the top without drowning the faces");
        assert!((c.view_pitch() - tilt).abs() < 1e-5, "at rest: the seat, so the top says the shape");
        // Flat, there is no seat: the face is the screen.
        c.out = 0.0;
        assert!(c.view_pitch().abs() < 1e-6);
        // Rolling onto a cap, the seat gives way.
        c.out = 1.0;
        c.roll = HALF;
        assert!((c.view_pitch() - HALF).abs() < 1e-5, "front-on is front-on");
        c.roll = HALF / 2.0;
        let cos = std::f32::consts::FRAC_1_SQRT_2;
        assert!((c.view_pitch() - (HALF / 2.0 + tilt * cos)).abs() < 1e-4, "and eases out with the roll");
        // The landing is the roll's business, not the seat's: at rest
        // the solid is on a side, however high the camera sits.
        c.roll = 0.0;
        assert_eq!(c.face_index(c.yaw, c.roll), Some(0));
    }

    #[test]
    fn a_card_only_spins() {
        // Two workspaces: two faces back to back. There is nothing to
        // roll onto, and the face the wheel turns to is the other one.
        let mut c = up(2);
        let now = Instant::now();
        c.press(now);
        c.motion(2.0, 20.0, now);
        c.motion(0.0, 5000.0, now);
        assert_eq!(c.roll, 0.0, "a card has no top to roll onto");
        c.release(now);
        c.wheel(true, now);
        let Stage::Snapping { to_yaw, .. } = c.stage else { panic!("not snapping") };
        near(to_yaw, std::f32::consts::PI, "half a turn");
        assert_eq!(c.face_index(to_yaw, 0.0), Some(1), "the other face");
        assert!(c.apothem().abs() < 1e-4, "and the two faces are one plane");
    }

    #[test]
    fn a_drag_right_brings_the_left_neighbour_in() {
        let mut c = up(4);
        c.press(Instant::now());
        c.motion(360.0, 0.0, Instant::now());
        assert_eq!(c.face_index(c.yaw, 0.0), Some(3), "one side's worth of a pull to the right is the neighbour on the left");
    }

    #[test]
    fn a_drags_release_snaps_to_the_nearest_face_and_stays_up() {
        let mut c = up(4);
        let now = Instant::now();
        c.press(now);
        c.motion(150.0, 0.0, now);
        assert!(matches!(c.stage, Stage::Up), "a drag alone does not snap");
        c.release(now);
        let Stage::Snapping { to_yaw, leave, .. } = c.stage else { panic!("not snapping") };
        assert!(!leave, "the cube stays up: a single release never selects");
        assert!((to_yaw - 0.0).abs() < 1e-4 * c.step(), "a small pull returns to the face it came from");
    }

    #[test]
    fn a_double_click_selects_the_face_in_front() {
        let mut c = up(4);
        let now = Instant::now();
        // One click: nothing.
        c.press(now);
        c.release(now);
        assert_eq!(c.stage, Stage::Up, "a single click does not select");
        // The second, soon after: it goes back in.
        c.press(now + Duration::from_millis(120));
        c.release(now + Duration::from_millis(150));
        assert!(matches!(c.stage, Stage::Snapping { leave: true, .. }), "a double-click selects");
    }

    #[test]
    fn two_clicks_too_far_apart_are_two_clicks() {
        let mut c = up(4);
        let now = Instant::now();
        c.press(now);
        c.release(now);
        c.press(now + Duration::from_millis(900));
        c.release(now + Duration::from_millis(950));
        assert_eq!(c.stage, Stage::Up);
    }

    #[test]
    fn the_wheel_steps_from_the_side_it_rests_on_and_stays_up() {
        let mut c = up(4);
        let now = Instant::now();
        c.wheel(true, now);
        let Stage::Snapping { to_yaw, leave, .. } = c.stage else { panic!("not snapping") };
        assert!((to_yaw - c.step()).abs() < 1e-4, "wheel down is the next workspace");
        assert!(!leave, "and the cube stays up for the next notch, or a click");
    }

    #[test]
    fn the_wheel_does_not_take_the_cube_out_of_the_hand() {
        let mut c = up(4);
        let now = Instant::now();
        c.press(now);
        c.wheel(true, now);
        assert!(c.holding, "the button is still down, and the cube still in the hand");
    }

    #[test]
    fn a_flick_of_the_wheel_is_not_eaten_by_the_snap() {
        let mut c = up(4);
        let now = Instant::now();
        c.wheel(true, now);
        c.wheel(true, now + Duration::from_millis(40));
        let Stage::Snapping { to_yaw, .. } = c.stage else { panic!("not snapping") };
        assert!((to_yaw - 2.0 * c.step()).abs() < 1e-4, "two notches in flight are two sides");
    }

    #[test]
    fn a_click_mid_turn_means_the_side_the_wheel_chose() {
        let mut c = up(4);
        let now = Instant::now();
        c.wheel(true, now);
        // A double-click while the turn is barely under way.
        c.press(now + Duration::from_millis(20));
        c.release(now + Duration::from_millis(25));
        c.press(now + Duration::from_millis(120));
        c.release(now + Duration::from_millis(150));
        let Stage::Snapping { to_yaw, leave, .. } = c.stage else { panic!("not snapping") };
        assert!(leave);
        assert!((to_yaw - c.step()).abs() < 1e-4, "not the side it had barely left");
    }

    #[test]
    fn the_hand_takes_over_from_a_wheel_in_flight_once_it_moves() {
        let mut c = up(4);
        let now = Instant::now();
        c.wheel(true, now);
        c.press(now + Duration::from_millis(20));
        c.motion(2.0, 1.0, now + Duration::from_millis(30));
        assert!(matches!(c.stage, Stage::Snapping { leave: false, .. }), "a jitter leaves the wheel's turn alone");
        c.motion(10.0, 0.0, now + Duration::from_millis(40));
        assert_eq!(c.stage, Stage::Up, "a real move is the hand's");
        assert!(c.holding);
        let before = c.yaw;
        c.motion(40.0, 0.0, now + Duration::from_millis(60));
        assert!(c.yaw < before, "and the drag turns it from there");
    }

    #[test]
    fn rolled_past_the_middle_the_resting_place_is_the_cap() {
        let mut c = up(6);
        c.yaw = 0.3 * c.step();
        c.roll = 1.0;
        let t = c.target();
        assert_eq!(t.face, Some(4));
        assert!((t.pitch - HALF).abs() < 1e-5);
        assert!(t.yaw.abs() < 1e-4, "where the top's image is upright");
        c.roll = -1.0;
        assert_eq!(c.target().face, Some(5), "and under, the bottom");
    }

    #[test]
    fn a_cap_with_no_workspace_is_no_resting_place() {
        let mut c = up(8);
        c.roll = 1.2;
        let t = c.target();
        assert_eq!(t.face, Some(0), "the solid rolls back to a side");
        assert_eq!(t.pitch, 0.0);
    }

    #[test]
    fn the_wheel_from_a_cap_comes_back_to_the_ring() {
        let mut c = up(6);
        c.roll = HALF;
        c.wheel(false, Instant::now());
        let Stage::Snapping { to_yaw, to_pitch, .. } = c.stage else { panic!("not snapping") };
        assert_eq!(to_pitch, 0.0);
        assert!((to_yaw + c.step()).abs() < 1e-4, "one side back from the side the cap was upright on");
        assert_eq!(c.face_index(to_yaw, 0.0), Some(3));
    }

    #[test]
    fn the_flat_states_are_the_screen() {
        // A side front-on, flat: the depth to it is FOCAL, and the
        // shader's clip x for the side's half-width is
        // FOCAL/aspect · aspect / depth — one.
        let c = core(4);
        assert!((c.dist() - c.apothem() - FOCAL).abs() < 1e-4);
        assert!((FOCAL / c.aspect * c.aspect / FOCAL - 1.0).abs() < 1e-4);
        // A cap front-on: the depth to it is FOCAL too — the cap is a
        // half-height from the centre — so its band is the screen.
        let mut c = core(6);
        c.roll = HALF;
        assert!((c.dist() - 1.0 - FOCAL).abs() < 1e-4);
    }

    #[test]
    fn the_band_is_a_slice_of_the_surface() {
        let c = CubeCore::new(faces(4), 0, CubeParams::default(), 1920.0 / 1140.0, Some((30, 1170)), [1920, 1200], false, Instant::now());
        let u = c.uniforms();
        assert!((u.params[2] - 0.95).abs() < 1e-5, "the band's share of the height");
        assert!((u.params[3] - 0.0).abs() < 1e-5, "a band between equal bars is centred");
        assert!((u.crop[0] - 0.025).abs() < 1e-5);
        assert!((u.crop[1] - 0.975).abs() < 1e-5);
        assert_eq!(u.slices[3][0], 3.0 * c.step());
        assert_eq!(u.slices[0][1], 1.0, "a side with no scene yet is blank");
        assert_eq!(u.slices[5][1], 0.0, "beyond the sides, nothing");
        assert_eq!((u.crop[2], u.crop[3]), (0.0, 0.0), "four workspaces: nothing on the caps");
    }

    #[test]
    fn the_caps_say_whether_they_carry_a_workspace() {
        let c = CubeCore::new(faces(6), 0, CubeParams::default(), 1.6, None, [1920, 1200], false, Instant::now());
        assert_eq!((c.uniforms().crop[2], c.uniforms().crop[3]), (1.0, 1.0));
        let c = CubeCore::new(faces(5), 0, CubeParams::default(), 1.6, None, [1920, 1200], false, Instant::now());
        assert_eq!((c.uniforms().crop[2], c.uniforms().crop[3]), (0.0, 0.0), "five are a pentagon: nothing on its ends");
    }

    #[test]
    fn entered_on_the_workspace_on_top_the_cube_starts_rolled_onto_it() {
        let c = CubeCore::new(faces(6), 4, CubeParams::default(), 1.6, None, [1920, 1200], false, Instant::now());
        assert!((c.roll - HALF).abs() < 1e-5);
        assert_eq!(c.face_index(c.yaw, c.roll), Some(4));
    }

    #[test]
    fn a_leaving_cube_lands_and_holds() {
        let mut c = core(4);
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
        let mut c = core(6);
        c.yaw = 0.0;
        c.roll = HALF;
        c.stage = Stage::Leaving { t0: Instant::now() };
        c.advance(Instant::now() + Duration::from_millis(1000));
        assert_eq!(c.settled_ws().as_deref(), Some("5"), "the fifth workspace, on top");
    }

    // ---- the shape re-forms around what is left -----------------------

    #[test]
    fn a_workspace_gone_re_forms_the_solid_around_what_is_left() {
        let mut c = up(6);
        c.yaw = 2.0 * c.step();
        let now = Instant::now();
        assert!(c.workspace_gone("6", now), "the sixth, from under");
        assert_eq!(c.faces.len(), 5);
        assert_eq!(c.sides, 5, "five left: a pentagon, not a cube with a blank");
        let Stage::Reforming { swapped, .. } = c.stage else { panic!("not re-forming") };
        assert!(!swapped);
        // Half-way, at black: the same workspace is in front.
        c.advance(now + Duration::from_millis(199));
        assert!(matches!(c.stage, Stage::Reforming { swapped: false, .. }), "not yet: still going out");
        assert!(c.dim > 0.0, "and still partly there");
        c.advance(now + Duration::from_millis(201));
        assert!(matches!(c.stage, Stage::Reforming { swapped: true, .. }), "swapped at the half");
        assert!(c.dim.abs() < 1e-4, "faded out at the swap");
        assert!((c.recede - REFORM_RECEDE).abs() < 1e-3, "and as far back as it goes");
        c.advance(now + Duration::from_millis(300));
        assert!(c.dim > 0.0 && c.recede < REFORM_RECEDE, "coming back: brightening as it nears");
        assert_eq!(c.face_index(c.yaw, c.roll).map(|i| c.faces[i].ws.clone()).as_deref(), Some("3"));
        assert!((c.roll).abs() < 1e-5);
        // Back: the shape is the new one's, bright, and the hand may
        // turn it again.
        c.advance(now + Duration::from_millis(500));
        assert_eq!(c.stage, Stage::Up);
        assert_eq!(c.dim, 1.0);
        assert_eq!(c.recede, 0.0);
        assert_eq!(c.face_index(c.yaw, c.roll).map(|i| c.faces[i].ws.clone()).as_deref(), Some("3"), "still in front");
        assert!((c.dist() - c.apothem() - FOCAL - (1.0 + 2.4 * c.params.zoom)).abs() < 1e-4, "the cube's distance again");
    }

    #[test]
    fn the_workspace_in_front_is_still_in_front_whatever_shape_comes() {
        // Seven are a heptagon; close one, and six are the cube — the
        // face in front moves from a side to wherever the cube keeps
        // it, and the hand's turns are not unwound.
        let mut c = up(7);
        c.yaw = -(c.step() * 9.3);
        let front = c.face_index(c.yaw, c.roll).unwrap();
        let ws = c.faces[front].ws.clone();
        let now = Instant::now();
        c.workspace_gone("1", now);
        c.advance(now + Duration::from_millis(250));
        assert_eq!(c.sides, 4, "six are a cube");
        assert_eq!(c.face_index(c.yaw, c.roll).map(|i| c.faces[i].ws.clone()).as_deref(), Some(ws.as_str()), "still in front");
        // It was the sixth side of seven; six are a cube, and the sixth
        // place is its top — so that is where it is now, upright.
        assert!((c.roll - HALF).abs() < 1e-5, "on the top");
        near(c.yaw.rem_euclid(TAU), 0.0, "upright");
        assert!(c.yaw < -TAU / 2.0, "and still wound the way the hand left it, not unwound to zero");
    }

    #[test]
    fn when_the_front_one_goes_its_neighbour_takes_the_slot() {
        let mut c = up(5);
        c.yaw = 2.0 * c.step();
        let now = Instant::now();
        c.workspace_gone("3", now);
        c.advance(now + Duration::from_millis(500));
        assert_eq!(c.stage, Stage::Up);
        assert_eq!(c.sides, 4);
        assert_eq!(c.face_index(c.yaw, c.roll).map(|i| c.faces[i].ws.clone()).as_deref(), Some("4"), "the one after it");
    }

    #[test]
    fn with_one_workspace_left_the_cube_lands_on_it() {
        let mut c = up(2);
        let now = Instant::now();
        c.workspace_gone("2", now);
        assert!(matches!(c.stage, Stage::Snapping { leave: true, .. }), "nothing left to turn to: back in");
        assert_eq!(c.sides, 2, "the shape of one is not asked for");
        c.advance(now + Duration::from_millis(1000));
        assert!(matches!(c.stage, Stage::Leaving { .. }), "the turn lands, and back in");
        c.advance(now + Duration::from_millis(2000));
        assert_eq!(c.stage, Stage::Settled);
        assert_eq!(c.settled_ws().as_deref(), Some("1"));
    }

    #[test]
    fn a_workspace_gone_on_the_way_out_is_re_aimed_at_once() {
        // The cube is leaving for workspace 3 when 3 goes: it lands on
        // the face that took its slot, not on whatever index 3 is now.
        let mut c = up(5);
        c.yaw = 2.0 * c.step();
        c.roll = 0.0;
        c.out = 0.2;
        c.stage = Stage::Leaving { t0: Instant::now() };
        c.workspace_gone("3", Instant::now());
        assert!(matches!(c.stage, Stage::Leaving { .. }), "no re-form mid-flight: re-aimed where it is");
        assert_eq!(c.settled_ws().as_deref(), Some("4"));
    }

    #[test]
    fn a_select_during_a_re_form_leaves_once_the_solid_is_back() {
        let mut c = up(6);
        let now = Instant::now();
        c.workspace_gone("2", now);
        c.press(now + Duration::from_millis(30));
        c.motion(300.0, 0.0, now + Duration::from_millis(40));
        assert!(c.yaw.abs() < 1e-5, "the hand cannot turn a solid that is re-forming");
        c.let_go(now + Duration::from_millis(60));
        assert!(matches!(c.stage, Stage::Reforming { .. }), "not yet");
        c.advance(now + Duration::from_millis(500));
        assert!(matches!(c.stage, Stage::Snapping { leave: true, .. }), "then it leaves");
    }

    #[test]
    fn a_workspace_that_is_not_a_face_is_nobody() {
        let mut c = up(4);
        assert!(!c.workspace_gone("9", Instant::now()));
        assert_eq!(c.faces.len(), 4);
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
        assert!(u.slices.iter().all(|s| (s[2] - c.dim).abs() < 1e-6), "sides and caps alike");
        assert!(u.view[2] > c.apothem() + FOCAL + 1.0, "and the camera is further back");
    }

    // ---- the pick: the inverse of the shader's projection -------------

    /// The shader's forward projection of a world point: `to_view`
    /// (`rot_x(rot_y(p, -yaw), pitch)`), then `project` — at the pitch
    /// the core says it is seen at, seat and all.
    fn project(c: &CubeCore, p: [f32; 3]) -> (f32, f32) {
        let rot_y = |p: [f32; 3], a: f32| -> [f32; 3] {
            let (cs, s) = (a.cos(), a.sin());
            [cs * p[0] + s * p[2], p[1], -s * p[0] + cs * p[2]]
        };
        let rot_x = |p: [f32; 3], a: f32| -> [f32; 3] {
            let (cs, s) = (a.cos(), a.sin());
            [p[0], cs * p[1] - s * p[2], s * p[1] + cs * p[2]]
        };
        let v = rot_x(rot_y(p, -c.yaw), c.view_pitch());
        let depth = (c.dist() - v[2]).max(0.05);
        let (scale_y, center, _, _) = c.band_map();
        let ndc_x = FOCAL / c.aspect * v[0] / depth;
        let ndc_y = FOCAL * v[1] / depth;
        let clip_y = center + scale_y * ndc_y;
        ((ndc_x + 1.0) * 0.5 * c.size[0] as f32, (1.0 - clip_y) * 0.5 * c.size[1] as f32)
    }

    fn side_point(c: &CubeCore, k: usize, cx: f32, cy: f32) -> [f32; 3] {
        let a = k as f32 * c.step();
        let (sin, cos) = (a.sin(), a.cos());
        let normal = [sin, 0.0, cos];
        let tangent = [cos, 0.0, -sin];
        let ap = c.apothem();
        [ap * normal[0] + cx * c.aspect * tangent[0], cy, ap * normal[2] + cx * c.aspect * tangent[2]]
    }

    #[test]
    fn the_pick_is_the_inverse_of_the_projection_on_a_side() {
        let mut c = up(5);
        c.yaw = 0.31;
        c.roll = 0.22;
        let (uv0, uv1) = (0.025, 0.975);
        c.band = Some((30, 1170));
        for (cx, cy) in [(-0.8, 0.7), (0.0, 0.0), (0.7, -0.6), (-0.3, -0.85)] {
            let p = side_point(&c, 0, cx, cy);
            let (x, y) = project(&c, p);
            let pick = c.pick(x, y).unwrap_or_else(|| panic!("nothing under ({x:.1}, {y:.1})"));
            assert_eq!(pick.face, 0, "the front face, from inside it");
            near(pick.u, (cx + 1.0) * 0.5, "across");
            near(pick.v, uv0 + (1.0 - cy) * 0.5 * (uv1 - uv0), "down the capture's rows");
        }
    }

    #[test]
    fn the_pick_tells_the_side_the_hand_sees() {
        let mut c = up(4);
        // Turned a little past side 0 toward side 3 (the yaw falls as
        // the hand pulls right): both are on screen.
        c.yaw = -0.25 * c.step();
        c.roll = 0.3;
        let (x0, y0) = project(&c, side_point(&c, 0, 0.5, 0.0));
        assert_eq!(c.pick(x0, y0).unwrap().face, 0);
        let (x3, y3) = project(&c, side_point(&c, 3, -0.5, 0.0));
        assert_eq!(c.pick(x3, y3).unwrap().face, 3, "the neighbour, come in on the right");
        // Off the solid — a corner of the screen — is nobody.
        assert!(c.pick(2.0, 2.0).is_none());
    }

    #[test]
    fn the_pick_is_the_inverse_of_the_projection_on_a_cap() {
        let mut c = up(6);
        c.yaw = 0.4;
        c.roll = 1.25;
        for (x, z) in [(0.0, 0.0), (0.8 * c.aspect, -0.7), (-0.9 * c.aspect, 0.6)] {
            let (sx, sy) = project(&c, [x, 1.0, z]);
            let pick = c.pick(sx, sy).unwrap_or_else(|| panic!("nothing under ({sx:.1}, {sy:.1})"));
            assert_eq!(pick.face, 4, "the top");
            near(pick.u, (x + c.aspect) / (2.0 * c.aspect), "across");
            // As `cap_rgb` maps it: the top's image has its top edge at
            // the back (z = −1), so v = (z + 1)/2.
            near(pick.v, (z + 1.0) * 0.5, "front-to-back, its top edge at the back");
        }
        // Beyond the band the cap is only its colour: no workspace —
        // and not, either, whichever side that pixel looks through the
        // cap into. The cube's footprint is deeper than the band (a
        // screen is wider than it is tall), so there is such a strip.
        let strip = 0.5 * (c.aspect + 1.0);
        assert!(strip > 1.0 && strip < c.aspect, "on the cap, past the band");
        let (bx, by) = project(&c, [0.0, 1.0, strip]);
        assert!(c.pick(bx, by).is_none(), "the strip beside the band carries no workspace");
    }

    #[test]
    fn the_pick_reads_the_bottom_the_same_way() {
        let mut c = up(6);
        c.yaw = -0.2;
        c.roll = -1.3;
        let (x, z) = (0.5 * c.aspect, 0.4);
        let (sx, sy) = project(&c, [x, -1.0, z]);
        let pick = c.pick(sx, sy).unwrap();
        assert_eq!(pick.face, 5, "the bottom");
        near(pick.u, (x + c.aspect) / (2.0 * c.aspect), "across");
        // The bottom's has its top edge at the front (z = +1).
        near(pick.v, (1.0 - z) * 0.5, "its top edge at the front");
    }

    #[test]
    fn a_prism_without_a_workspace_on_its_ends_picks_nothing_there() {
        // Eight, rolled to look at the top: the end is the solid's
        // colour, and nothing to close lives on it.
        let mut c = up(8);
        c.roll = 1.4;
        let (sx, sy) = project(&c, [0.0, 1.0, 0.0]);
        assert!(c.pick(sx, sy).is_none());
    }
}
