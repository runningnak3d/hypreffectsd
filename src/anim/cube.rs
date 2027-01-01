// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `cube` — the interactive cube: the monitor's workspaces as the faces
//! of a prism around a vertical axis, turned by the hand. The old
//! Compiz cube. Less an animation the daemon plays than a mode it hosts:
//! [`CubeCore`] is the state, shared (`Rc<RefCell<_>>`, like the drag
//! cloth's) between the animation that draws it and the daemon, which
//! feeds it the pointer and the scenes and does the workspace switch
//! when the cube comes back flat.
//!
//! The look is hyprimate's cube's — its focal length (`FOCAL`), the
//! bluish light on a face, the colours of its caps, `zoom` and `tilt` as
//! parameters. hyprimate's cube is a quarter turn between two faces on
//! a timer; the ring of every workspace and the grab are this daemon's
//! own (`shaders/cube.wgsl` has the geometry).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::Animation;
use crate::gpu::{CubeDraw, CubeUniforms, CUBE_MAX_FACES, DrawOp};

/// hyprimate's `SOLID_FOCAL`: the distance, in half-heights, at which a
/// face front-on fills the screen.
pub const FOCAL: f32 = 3.4;

const TAU: f32 = std::f32::consts::TAU;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubeParams {
    /// How far back the camera goes when the cube is up, 0..1.
    pub zoom: f32,
    /// How far a vertical drag may tilt it, in degrees.
    pub tilt_deg: f32,
    /// Pixels of a horizontal drag that turn the cube one face.
    pub px_per_face: f32,
    /// The zoom out, and back in.
    pub enter_ms: u64,
    /// The turn to a face once the hand lets go.
    pub snap_ms: u64,
    /// How long the cube stays flat on the new face after the switch:
    /// the compositor's own workspace animation plays underneath.
    pub hold_ms: u64,
    /// Seconds without input before the cube lets go by itself. Long:
    /// the wheel keeps the cube up to be looked at between notches.
    pub idle_s: u64,
}

impl Default for CubeParams {
    fn default() -> Self {
        CubeParams {
            zoom: 0.5,
            tilt_deg: 30.0,
            px_per_face: 360.0,
            enter_ms: 350,
            snap_ms: 300,
            hold_ms: 250,
            idle_s: 30,
        }
    }
}

/// How far the hand must move, px, before it is a drag and not a click.
const CLICK_SLACK: f32 = 6.0;

/// A face: a workspace and its scene, when it has been captured.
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
    Snapping { from_yaw: f32, to_yaw: f32, from_pitch: f32, t0: Instant, leave: bool },
    /// Zooming back in to the face it chose.
    Leaving { t0: Instant },
    /// Flat on its chosen face, waiting for the daemon to switch.
    Settled,
    /// Flat, switched, letting the compositor's own animation finish.
    Holding { until: Instant },
    Done,
}

/// The cube's state. The yaw is unbounded — the hand can wind it round —
/// and face `k` is in front at `yaw = k · step`.
pub struct CubeCore {
    pub faces: Vec<Face>,
    /// The ring index of the workspace the cube was entered on.
    pub current: usize,
    pub yaw: f32,
    /// Radians; positive looks down on the top cap.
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
    pub stage: Stage,
    pub last_event: Instant,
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
        let yaw = current as f32 * TAU / faces.len().max(1) as f32;
        CubeCore {
            faces,
            current,
            yaw,
            pitch: 0.0,
            out: 0.0,
            aspect,
            band,
            size,
            params,
            holding,
            travelled: 0.0,
            stage: Stage::Entering { t0: now },
            last_event: now,
            switch_to: None,
        }
    }

    pub fn n(&self) -> usize {
        self.faces.len()
    }

    /// The angle between faces.
    pub fn step(&self) -> f32 {
        TAU / self.n().max(1) as f32
    }

    /// The prism's apothem: where its faces meet.
    pub fn apothem(&self) -> f32 {
        self.aspect / (self.step() * 0.5).tan()
    }

    /// The camera's distance. Flat, it is `apothem + FOCAL` — where a
    /// face front-on is the screen pixel for pixel; the cube is
    /// `1 + 2.4·zoom` half-heights further back.
    pub fn dist(&self) -> f32 {
        self.apothem() + FOCAL + self.out * (1.0 + 2.4 * self.params.zoom)
    }

    /// Which face a yaw puts in front.
    pub fn face_at(&self, yaw: f32) -> usize {
        let k = (yaw / self.step()).round() as i64;
        k.rem_euclid(self.n() as i64) as usize
    }

    /// The workspace in front at a yaw.
    pub fn ws_at(&self, yaw: f32) -> &str {
        &self.faces[self.face_at(yaw)].ws
    }

    fn tilt_max(&self) -> f32 {
        self.params.tilt_deg.to_radians()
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
        // The front face follows the hand: pulled right, it is the
        // neighbour on the left that comes in, so the yaw falls.
        self.yaw -= dx / self.params.px_per_face * self.step();
        let per_px = self.tilt_max() / (self.params.px_per_face * 1.5);
        self.pitch = (self.pitch + dy * per_px).clamp(-self.tilt_max(), self.tilt_max());
    }

    /// The hand let go. From rest, or while still zooming out: to the
    /// nearest face, and back in. While a wheel's turn is in flight:
    /// finish the turn, then back in — a click is how the wheel's ride
    /// ends.
    pub fn release(&mut self, now: Instant) {
        self.last_event = now;
        self.holding = false;
        match self.stage {
            Stage::Entering { .. } | Stage::Up => {
                let step = self.step();
                self.snap_to((self.yaw / step).round() * step, now, true);
            }
            Stage::Snapping { .. } => {
                let Stage::Snapping { ref mut leave, .. } = self.stage else { unreachable!() };
                *leave = true;
            }
            _ => {}
        }
    }

    /// The wheel: one face on (`next`) or back, and the cube stays up —
    /// notch after notch — until a click lets it go. A notch that lands
    /// while a turn is still in flight carries on from where that turn
    /// was going, so a quick flick of the wheel is not eaten by the
    /// snap.
    pub fn wheel(&mut self, next: bool, now: Instant) {
        self.last_event = now;
        let step = self.step();
        let base = match self.stage {
            Stage::Entering { .. } | Stage::Up => (self.yaw / step).round() * step,
            Stage::Snapping { to_yaw, leave: false, .. } => to_yaw,
            _ => return,
        };
        // The wheel ends a drag: the button's release then lets go.
        self.holding = false;
        self.snap_to(if next { base + step } else { base - step }, now, false);
    }

    fn snap_to(&mut self, to_yaw: f32, now: Instant, leave: bool) {
        self.stage = Stage::Snapping { from_yaw: self.yaw, to_yaw, from_pitch: self.pitch, t0: now, leave };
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
            Stage::Snapping { from_yaw, to_yaw, from_pitch, t0, leave } => {
                let u = frac(now.duration_since(t0), self.params.snap_ms);
                let e = ease_out_cubic(u);
                self.yaw = from_yaw + (to_yaw - from_yaw) * e;
                self.pitch = from_pitch * (1.0 - e);
                if u >= 1.0 {
                    self.yaw = to_yaw;
                    self.pitch = 0.0;
                    self.stage = if leave { Stage::Leaving { t0: now } } else { Stage::Up };
                }
            }
            Stage::Leaving { t0 } => {
                let u = frac(now.duration_since(t0), self.params.enter_ms);
                self.out = 1.0 - ease_in_out(u);
                if u >= 1.0 {
                    self.out = 0.0;
                    self.stage = Stage::Settled;
                    let ws = self.ws_at(self.yaw).to_string();
                    self.switch_to = (ws != self.faces[self.current].ws).then_some(ws);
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
        let n = self.n();
        let step = self.step();
        // The band's share of the surface's height, its centre in clip
        // space (y up), and the rows of a full-output capture it shows.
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
            *slice = [i as f32 * step, if i < n && self.faces[i].texture.is_none() { 1.0 } else { 0.0 }, 0.0, 0.0];
        }
        CubeUniforms {
            view: [self.yaw, self.pitch, self.dist(), self.aspect],
            params: [n as f32, step, scale_y, center],
            crop: [uv0, uv1, 0.0, 0.0],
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

    fn core(n: usize, yaw: f32) -> CubeCore {
        let faces = (1..=n as i64)
            .map(|id| Face { id, ws: id.to_string(), texture: None })
            .collect();
        let mut c = CubeCore::new(faces, 0, CubeParams::default(), 1.6, None, [1920, 1200], false, Instant::now());
        c.yaw = yaw;
        c
    }

    #[test]
    fn the_face_in_front_wraps_both_ways() {
        let c = core(5, 0.0);
        let step = c.step();
        assert_eq!(c.face_at(-0.4 * step), 0, "less than half a face away is still the face");
        assert_eq!(c.face_at(-0.6 * step), 4, "just past the halfway is the last one");
        assert_eq!(c.face_at(3.4 * step), 3);
        assert_eq!(c.face_at(3.6 * step), 4);
        assert_eq!(c.face_at(-1.0 * step), 4, "a whole face back is the last one, not out of range");
        assert_eq!(c.face_at(7.3 * step), 2, "wound round past the ring");
    }

    #[test]
    fn a_drag_right_brings_the_left_neighbour_in() {
        let mut c = core(4, 0.0);
        c.holding = true;
        c.stage = Stage::Up;
        c.motion(360.0, 0.0, Instant::now());
        assert_eq!(c.face_at(c.yaw), 3, "one face's worth of a pull to the right is the neighbour on the left");
        c.motion(-720.0, 0.0, Instant::now());
        assert_eq!(c.face_at(c.yaw), 1, "two faces back the other way");
    }

    #[test]
    fn the_tilt_is_bounded() {
        let mut c = core(4, 0.0);
        c.holding = true;
        c.stage = Stage::Up;
        c.motion(0.0, 5000.0, Instant::now());
        assert!((c.pitch - c.tilt_max()).abs() < 1e-5);
        c.motion(0.0, -5000.0, Instant::now());
        assert!((c.pitch + c.tilt_max()).abs() < 1e-5);
    }

    #[test]
    fn letting_go_snaps_to_the_nearest_face_and_leaves() {
        let mut c = core(4, 0.0);
        c.holding = true;
        c.stage = Stage::Up;
        let now = Instant::now();
        c.motion(150.0, 0.0, now);
        assert!(matches!(c.stage, Stage::Up), "a drag alone does not snap");
        c.release(now);
        let Stage::Snapping { to_yaw, leave, .. } = c.stage else { panic!("not snapping") };
        assert!(leave);
        assert!((to_yaw - 0.0).abs() < 1e-4 * c.step(), "a small pull returns to the face it came from");
    }

    #[test]
    fn the_wheel_steps_from_the_face_it_rests_on_and_stays_up() {
        let mut c = core(4, 0.0);
        c.stage = Stage::Up;
        let now = Instant::now();
        c.wheel(true, now);
        let Stage::Snapping { to_yaw, leave, .. } = c.stage else { panic!("not snapping") };
        assert!((to_yaw - c.step()).abs() < 1e-4, "wheel down is the next workspace");
        assert!(!leave, "and the cube stays up for the next notch, or a click");
    }

    #[test]
    fn a_flick_of_the_wheel_is_not_eaten_by_the_snap() {
        let mut c = core(4, 0.0);
        c.stage = Stage::Up;
        let now = Instant::now();
        c.wheel(true, now);
        c.wheel(true, now + Duration::from_millis(40));
        let Stage::Snapping { to_yaw, .. } = c.stage else { panic!("not snapping") };
        assert!((to_yaw - 2.0 * c.step()).abs() < 1e-4, "two notches in flight are two faces");
    }

    #[test]
    fn the_hand_takes_over_from_a_wheel_in_flight_once_it_moves() {
        let mut c = core(4, 0.0);
        c.stage = Stage::Up;
        let now = Instant::now();
        c.wheel(true, now);
        c.press(now + Duration::from_millis(20));
        // A jitter is a click, not a drag: the turn goes on.
        c.motion(2.0, 1.0, now + Duration::from_millis(30));
        assert!(matches!(c.stage, Stage::Snapping { leave: false, .. }), "a jitter leaves the wheel's turn alone");
        // A real move is the hand's: the turn is abandoned where it is.
        c.motion(10.0, 0.0, now + Duration::from_millis(40));
        assert_eq!(c.stage, Stage::Up);
        assert!(c.holding);
        let before = c.yaw;
        c.motion(40.0, 0.0, now + Duration::from_millis(60));
        assert!(c.yaw < before, "and the drag turns it from there");
        c.release(now + Duration::from_millis(80));
        assert!(matches!(c.stage, Stage::Snapping { leave: true, .. }));
    }

    #[test]
    fn the_idle_is_long_enough_to_look_between_notches() {
        assert!(CubeParams::default().idle_s >= 30, "the wheel keeps the cube up to be looked at");
    }

    #[test]
    fn a_click_ends_the_wheels_ride() {
        let mut c = core(4, 0.0);
        c.stage = Stage::Up;
        let now = Instant::now();
        c.wheel(true, now);
        c.press(now + Duration::from_millis(50));
        c.release(now + Duration::from_millis(80));
        let Stage::Snapping { to_yaw, leave, .. } = c.stage else { panic!("not snapping") };
        assert!(leave, "the turn finishes, and then the cube goes back in");
        assert!((to_yaw - c.step()).abs() < 1e-4, "on the face the wheel chose");
        // The turn lands; the cube leaves.
        assert!(c.advance(now + Duration::from_millis(400)));
        assert!(matches!(c.stage, Stage::Leaving { .. }));
        assert!(c.advance(now + Duration::from_millis(900)));
        assert_eq!(c.stage, Stage::Settled);
        assert_eq!(c.take_switch().as_deref(), Some("2"), "the next workspace");
    }

    #[test]
    fn the_flat_state_is_the_screen() {
        // A face front-on, flat: the depth to it is FOCAL, and the
        // shader's clip x for the face's half-width is
        // FOCAL/aspect · aspect / depth — one. That is the whole
        // seamless entry and exit.
        let mut c = core(4, 0.0);
        let depth = c.dist() - c.apothem();
        assert!((depth - FOCAL).abs() < 1e-4);
        assert!((FOCAL / c.aspect * c.aspect / depth - 1.0).abs() < 1e-4);
        c.out = 1.0;
        assert!(c.dist() > c.apothem() + FOCAL + 1.0, "and zoomed out it is well back");
    }

    #[test]
    fn the_band_is_a_slice_of_the_surface() {
        let faces = (1..=4).map(|id| Face { id, ws: id.to_string(), texture: None }).collect();
        let c = CubeCore::new(faces, 0, CubeParams::default(), 1920.0 / 1140.0, Some((30, 1170)), [1920, 1200], false, Instant::now());
        let u = c.uniforms();
        assert!((u.params[2] - 0.95).abs() < 1e-5, "the band's share of the height");
        assert!((u.params[3] - 0.0).abs() < 1e-5, "a band between equal bars is centred");
        assert!((u.crop[0] - 0.025).abs() < 1e-5);
        assert!((u.crop[1] - 0.975).abs() < 1e-5);
        assert_eq!(u.slices[3][0], 3.0 * c.step());
        assert_eq!(u.slices[0][1], 1.0, "a face with no scene yet is blank");
        assert_eq!(u.slices[5][1], 0.0, "beyond the ring, nothing");
    }

    #[test]
    fn a_leaving_cube_lands_and_holds() {
        let mut c = core(4, 0.0);
        c.stage = Stage::Leaving { t0: Instant::now() };
        let later = Instant::now() + Duration::from_millis(1000);
        assert!(c.advance(later));
        assert_eq!(c.stage, Stage::Settled);
        assert_eq!(c.take_switch(), None, "the face it came from needs no switch");
        c.switched(later);
        assert!(matches!(c.stage, Stage::Holding { .. }));
        assert!(c.advance(later));
        assert!(!c.advance(later + Duration::from_millis(400)));
        assert_eq!(c.stage, Stage::Done);
    }
}
