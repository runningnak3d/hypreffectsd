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
//! The solid has `n` sides around a vertical axis and a top and a
//! bottom. Up to six workspaces make a cube — four around, the fifth on
//! top, the sixth underneath — and the hand can roll it onto either;
//! more make a seven-, eight-, nine- or ten-sided prism. The camera
//! orbits the centre: `yaw` around the axis (unbounded — the hand can
//! wind it round; side `k` is front at `k · step`), `pitch` above or
//! below it (±90°: the top or the bottom front-on).
//!
//! The hand: a drag locks to the axis it first really moved in, so a
//! spin does not wander upward; the wheel turns one side and the cube
//! stays up; a single click never commits — a drag's release snaps to
//! the nearest face and stays — and a double-click is what selects the
//! face in front.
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

/// hyprimate's `SOLID_FOCAL`: the distance, in half-heights, at which a
/// face front-on fills the screen.
pub const FOCAL: f32 = 3.4;

const TAU: f32 = std::f32::consts::TAU;
const HALF: f32 = std::f32::consts::FRAC_PI_2;

/// How far the hand must move, px, before it is a drag and not a click.
const CLICK_SLACK: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubeParams {
    /// How far back the camera goes when the cube is up, 0..1.
    pub zoom: f32,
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
    /// The index in `faces` of the workspace the cube was entered on.
    pub current: usize,
    pub yaw: f32,
    /// Radians, ±90°: positive looks down on the top.
    pub pitch: f32,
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
    /// The workspace to switch to once flat, when it is not the one the
    /// cube came from; the daemon takes it once.
    switch_to: Option<String>,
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

fn ease_out_cubic(u: f32) -> f32 {
    1.0 - (1.0 - u).powi(3)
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
        // Up to six workspaces are a cube's worth: four around, the
        // rest on top and underneath. More make a prism of that many
        // sides, with nothing on its caps.
        let sides = if faces.len() <= 6 { faces.len().min(4) } else { faces.len() };
        // Flat on the workspace the cube was entered on: a side front-on,
        // or rolled onto the top or the bottom.
        let (yaw, pitch) = match current {
            i if i < sides => (i as f32 * TAU / sides.max(1) as f32, 0.0),
            i if i == sides => (0.0, HALF),
            _ => (0.0, -HALF),
        };
        CubeCore {
            faces,
            sides,
            current,
            yaw,
            pitch,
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
            switch_to: None,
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
    /// half-heights further back.
    pub fn dist(&self) -> f32 {
        let (c, s) = (self.pitch.cos(), self.pitch.sin());
        let radius = self.apothem() * c * c + s * s;
        radius + FOCAL + self.out * (1.0 + 2.4 * self.params.zoom)
    }

    /// The index of the top face, when a workspace sits on it.
    pub fn top(&self) -> Option<usize> {
        (self.sides < self.faces.len()).then_some(self.sides)
    }

    /// The index of the bottom face, when a workspace sits under it.
    pub fn bottom(&self) -> Option<usize> {
        (self.sides + 1 < self.faces.len()).then_some(self.sides + 1)
    }

    /// The face a yaw and a pitch put in front: a cap past 45° of roll,
    /// else the nearest side.
    pub fn face_index(&self, yaw: f32, pitch: f32) -> Option<usize> {
        if pitch > HALF / 2.0 {
            self.top()
        } else if pitch < -HALF / 2.0 {
            self.bottom()
        } else {
            Some((yaw / self.step()).round() as i64).map(|k| k.rem_euclid(self.sides as i64) as usize)
        }
    }

    /// Where the cube would come to rest from where it is: the nearest
    /// side, or — past 45° of roll — the top or the bottom, at the yaw
    /// where its image is upright. A cap with no workspace on it is not
    /// a resting place: the cube rolls back to a side.
    pub fn target(&self) -> Target {
        let step = self.step();
        let cap = if self.pitch > HALF / 2.0 {
            self.top().map(|i| (i, HALF))
        } else if self.pitch < -HALF / 2.0 {
            self.bottom().map(|i| (i, -HALF))
        } else {
            None
        };
        if let Some((face, pitch)) = cap {
            // The image on a cap is upright at a whole turn from home.
            return Target { yaw: (self.yaw / TAU).round() * TAU, pitch, face: Some(face) };
        }
        let yaw = (self.yaw / step).round() * step;
        Target { yaw, pitch: 0.0, face: self.face_index(yaw, 0.0) }
    }

    /// Where it is going: a turn in flight keeps its destination, so a
    /// click mid-turn means the face the wheel chose, not the one it
    /// half left.
    fn destination(&self) -> Target {
        match self.stage {
            Stage::Snapping { to_yaw, to_pitch, .. } => {
                Target { yaw: to_yaw, pitch: to_pitch, face: self.face_index(to_yaw, to_pitch) }
            }
            _ => self.target(),
        }
    }

    fn hand_may_turn(&self) -> bool {
        matches!(self.stage, Stage::Entering { .. } | Stage::Up)
    }

    /// A button went down on the cube. During a wheel's turn too: the
    /// hand may take over from where the wheel was going.
    pub fn press(&mut self, now: Instant) {
        self.last_event = now;
        if self.stage == Stage::Up || matches!(self.stage, Stage::Snapping { .. }) {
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
        }
        if !self.hand_may_turn() {
            return;
        }
        self.travelled += dx.abs() + dy.abs();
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
                let per_px = HALF / self.params.px_per_face;
                self.pitch = (self.pitch + dy * per_px).clamp(-HALF, HALF);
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
    /// double-click, the idle exit and a second `cube` all take.
    pub fn let_go(&mut self, now: Instant) {
        self.last_event = now;
        self.holding = false;
        if self.hand_may_turn() || matches!(self.stage, Stage::Snapping { leave: false, .. }) {
            let target = self.destination();
            self.snap_to(target, now, true);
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
            Stage::Entering { .. } | Stage::Up if self.pitch.abs() > HALF / 2.0 => ((self.yaw / TAU).round() * TAU, 0.0),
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
            from_pitch: self.pitch,
            to_pitch: target.pitch,
            t0: now,
            leave,
        };
    }

    /// The workspace to switch to, once flat; taken once.
    pub fn take_switch(&mut self) -> Option<String> {
        self.switch_to.take()
    }

    /// The daemon has done the switch (or there was nothing to do).
    pub fn switched(&mut self, now: Instant) {
        if self.stage == Stage::Settled {
            self.stage = Stage::Holding { until: now + Duration::from_millis(self.params.hold_ms) };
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
                let e = ease_out_cubic(u);
                self.yaw = from_yaw + (to_yaw - from_yaw) * e;
                self.pitch = from_pitch + (to_pitch - from_pitch) * e;
                if u >= 1.0 {
                    self.yaw = to_yaw;
                    self.pitch = to_pitch;
                    self.stage = if leave { Stage::Leaving { t0: now } } else { Stage::Up };
                }
            }
            Stage::Leaving { t0 } => {
                let u = frac(now.duration_since(t0), self.params.enter_ms);
                self.out = 1.0 - ease_in_out(u);
                if u >= 1.0 {
                    self.out = 0.0;
                    self.stage = Stage::Settled;
                    self.switch_to = match self.face_index(self.yaw, self.pitch) {
                        // A blank face is no workspace to switch to.
                        Some(i) if i != self.current => Some(self.faces[i].ws.clone()),
                        _ => None,
                    };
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

    /// The block the shader takes (`shaders/cube.wgsl`).
    pub fn uniforms(&self) -> CubeUniforms {
        let sides = self.sides;
        let step = self.step();
        // The band's share of the surface's height, its centre in clip
        // space (y up), and the rows of a full-output capture a face
        // shows.
        let (scale_y, center, uv0, uv1) = match self.band {
            Some((y0, y1)) => {
                let h = self.size[1] as f32;
                let (y0, y1) = (y0 as f32, y1 as f32);
                ((y1 - y0) / h, (h - y0 - y1) / h, y0 / h, y1 / h)
            }
            None => (1.0, 0.0, 0.0, 1.0),
        };
        let mut slices = [[0.0f32; 4]; CUBE_MAX_FACES];
        for (i, slice) in slices.iter_mut().enumerate() {
            *slice = [
                i as f32 * step,
                if i < sides && self.faces[i].texture.is_none() { 1.0 } else { 0.0 },
                0.0,
                0.0,
            ];
        }
        CubeUniforms {
            view: [self.yaw, self.pitch, self.dist(), self.aspect],
            params: [sides as f32, step, scale_y, center],
            crop: [uv0, uv1, self.top().map_or(0.0, |_| 1.0), self.bottom().map_or(0.0, |_| 1.0)],
            slices,
        }
    }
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

    #[test]
    fn up_to_six_workspaces_are_a_cube_and_its_caps() {
        let c = core(6);
        assert_eq!(c.sides, 4, "four around");
        assert_eq!(c.top(), Some(4), "the fifth on top");
        assert_eq!(c.bottom(), Some(5), "the sixth underneath");
        let c = core(5);
        assert_eq!((c.sides, c.top(), c.bottom()), (4, Some(4), None));
        let c = core(3);
        assert_eq!((c.sides, c.top(), c.bottom()), (3, None, None), "three are a triangle with nothing on its caps");
    }

    #[test]
    fn more_than_six_are_a_prism_of_that_many_sides() {
        for n in 7..=10 {
            let c = core(n);
            assert_eq!(c.sides, n);
            assert_eq!((c.top(), c.bottom()), (None, None), "{n} workspaces all around");
        }
    }

    #[test]
    fn the_sides_in_front_wrap_both_ways() {
        let c = core(5);
        let step = c.step();
        assert_eq!(c.face_index(-0.4 * step, 0.0), Some(0), "less than half a side away is still the side");
        assert_eq!(c.face_index(-0.6 * step, 0.0), Some(3), "just past the halfway is the last one");
        assert_eq!(c.face_index(7.3 * step, 0.0), Some(3), "wound round past the ring: seven sides on is three");
    }

    #[test]
    fn a_drag_locks_to_the_axis_the_hand_first_moved_in() {
        let mut c = core(4);
        c.stage = Stage::Up;
        let now = Instant::now();
        c.press(now);
        c.motion(20.0, 3.0, now);
        assert_eq!(c.axis, Some(Axis::Horizontal));
        let pitch = c.pitch;
        // A long spin with a drifting hand: no roll.
        for _ in 0..20 {
            c.motion(30.0, 4.0, now);
        }
        assert_eq!(c.pitch, pitch, "a spin does not wander upward");
        assert!(c.yaw < 0.0, "and it turned");
    }

    #[test]
    fn a_vertical_drag_rolls_onto_the_top_and_stops_at_it() {
        let mut c = core(6);
        c.stage = Stage::Up;
        let now = Instant::now();
        c.press(now);
        c.motion(2.0, 20.0, now);
        assert_eq!(c.axis, Some(Axis::Vertical));
        c.motion(0.0, 5000.0, now);
        assert!((c.pitch - HALF).abs() < 1e-5, "a quarter turn, front-on to the top");
        assert_eq!(c.face_index(c.yaw, c.pitch), Some(4), "the workspace on top");
        c.motion(0.0, -5000.0, now);
        assert!((c.pitch + HALF).abs() < 1e-5, "and under, to the bottom");
        assert_eq!(c.face_index(c.yaw, c.pitch), Some(5));
    }

    #[test]
    fn a_drag_right_brings_the_left_neighbour_in() {
        let mut c = core(4);
        c.stage = Stage::Up;
        c.press(Instant::now());
        c.motion(360.0, 0.0, Instant::now());
        assert_eq!(c.face_index(c.yaw, 0.0), Some(3), "one side's worth of a pull to the right is the neighbour on the left");
    }

    #[test]
    fn a_drags_release_snaps_to_the_nearest_face_and_stays_up() {
        let mut c = core(4);
        c.stage = Stage::Up;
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
        let mut c = core(4);
        c.stage = Stage::Up;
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
        let mut c = core(4);
        c.stage = Stage::Up;
        let now = Instant::now();
        c.press(now);
        c.release(now);
        c.press(now + Duration::from_millis(900));
        c.release(now + Duration::from_millis(950));
        assert_eq!(c.stage, Stage::Up);
    }

    #[test]
    fn the_wheel_steps_from_the_side_it_rests_on_and_stays_up() {
        let mut c = core(4);
        c.stage = Stage::Up;
        let now = Instant::now();
        c.wheel(true, now);
        let Stage::Snapping { to_yaw, leave, .. } = c.stage else { panic!("not snapping") };
        assert!((to_yaw - c.step()).abs() < 1e-4, "wheel down is the next workspace");
        assert!(!leave, "and the cube stays up for the next notch, or a click");
    }

    #[test]
    fn the_wheel_does_not_take_the_cube_out_of_the_hand() {
        let mut c = core(4);
        c.stage = Stage::Up;
        let now = Instant::now();
        c.press(now);
        c.wheel(true, now);
        assert!(c.holding, "the button is still down, and the cube still in the hand");
    }

    #[test]
    fn a_flick_of_the_wheel_is_not_eaten_by_the_snap() {
        let mut c = core(4);
        c.stage = Stage::Up;
        let now = Instant::now();
        c.wheel(true, now);
        c.wheel(true, now + Duration::from_millis(40));
        let Stage::Snapping { to_yaw, .. } = c.stage else { panic!("not snapping") };
        assert!((to_yaw - 2.0 * c.step()).abs() < 1e-4, "two notches in flight are two sides");
    }

    #[test]
    fn a_click_mid_turn_means_the_side_the_wheel_chose() {
        let mut c = core(4);
        c.stage = Stage::Up;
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
        let mut c = core(4);
        c.stage = Stage::Up;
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
        let mut c = core(6);
        c.stage = Stage::Up;
        c.yaw = 0.3 * c.step();
        c.pitch = 1.0;
        let t = c.target();
        assert_eq!(t.face, Some(4));
        assert!((t.pitch - HALF).abs() < 1e-5);
        assert!(t.yaw.abs() < 1e-4, "where the top's image is upright");
        c.pitch = -1.0;
        assert_eq!(c.target().face, Some(5), "and under, the bottom");
    }

    #[test]
    fn a_cap_with_no_workspace_is_no_resting_place() {
        let mut c = core(4);
        c.stage = Stage::Up;
        c.pitch = 1.2;
        let t = c.target();
        assert_eq!(t.face, Some(0), "the cube rolls back to a side");
        assert_eq!(t.pitch, 0.0);
    }

    #[test]
    fn the_wheel_from_a_cap_comes_back_to_the_ring() {
        let mut c = core(6);
        c.stage = Stage::Up;
        c.pitch = HALF;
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
        c.pitch = HALF;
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
        assert_eq!((c.uniforms().crop[2], c.uniforms().crop[3]), (1.0, 0.0), "the fifth is on top only");
    }

    #[test]
    fn entered_on_the_workspace_on_top_the_cube_starts_rolled_onto_it() {
        let c = CubeCore::new(faces(6), 4, CubeParams::default(), 1.6, None, [1920, 1200], false, Instant::now());
        assert!((c.pitch - HALF).abs() < 1e-5);
        assert_eq!(c.face_index(c.yaw, c.pitch), Some(4));
    }

    #[test]
    fn a_leaving_cube_lands_and_holds() {
        let mut c = core(4);
        c.stage = Stage::Leaving { t0: Instant::now() };
        let later = Instant::now() + Duration::from_millis(1000);
        assert!(c.advance(later));
        assert_eq!(c.stage, Stage::Settled);
        assert_eq!(c.take_switch(), None, "the face it came from needs no switch");
        c.switched(later);
        assert!(matches!(c.stage, Stage::Holding { .. }));
        assert!(!c.advance(later + Duration::from_millis(400)));
        assert_eq!(c.stage, Stage::Done);
    }

    #[test]
    fn a_leaving_cube_on_the_top_switches_to_the_workspace_there() {
        let mut c = core(6);
        c.yaw = 0.0;
        c.pitch = HALF;
        c.stage = Stage::Leaving { t0: Instant::now() };
        c.advance(Instant::now() + Duration::from_millis(1000));
        assert_eq!(c.take_switch().as_deref(), Some("5"), "the fifth workspace, on top");
    }
}
