// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: Apache-2.0
//
// The smoke's CPU model, ported from hyprimate (JustinBacher/
// hyprimate, Apache-2.0, commit `8ab8c68`): `src/window/smoke/Smoke.cpp`,
// `SmokeTransit.cpp`, `SmokeDetail.hpp`, `Smoke.hpp` and the package
// guest `effects/wasm-smoke/simulation.cpp` (the `pack()` of a frame
// into the solver's twenty-two vec4s, the fluid history, the grid
// sizing). Changes here: Rust; `f64` where hyprimate's `Vec2` is
// double; the parameter plumbing of the host (`cfg_*`) is a struct.

//! What the solver is told every frame. The model steps at a fixed
//! 1/240 s; a frame carries the frame's scalars, the body it is
//! shaped as, and the history the solver reprojects from.

use crate::anim::dragcloth::unit_draw;

pub const STEP: f64 = 1.0 / 240.0;
pub const MAX_SPEED: f64 = 3000.0;
/// A frame gap no animation can play through (`shared/Core.hpp`).
pub const STALL_SECONDS: f64 = 0.25;
/// Time for wake smoke to finish dissipating once nothing feeds the
/// fluid, as a share of its lifetime.
const RESIDUAL_LIFETIMES: f64 = 1.15;
const CLOSE_RESIDUAL_SECONDS: f64 = 0.6;
/// The solver's long side, in cells.
pub const GRID_LONG_SIDE: f64 = 320.0;
pub const GRID_MIN: f64 = 16.0;
/// Jacobi iterations on the pressure.
pub const PRESSURE_ITERATIONS: usize = 22;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct V2 {
    pub x: f64,
    pub y: f64,
}

impl V2 {
    pub const ZERO: V2 = V2 { x: 0.0, y: 0.0 };
    pub fn new(x: f64, y: f64) -> Self {
        V2 { x, y }
    }
    pub fn add(self, o: Self) -> Self {
        V2 { x: self.x + o.x, y: self.y + o.y }
    }
    pub fn sub(self, o: Self) -> Self {
        V2 { x: self.x - o.x, y: self.y - o.y }
    }
    pub fn mul(self, s: f64) -> Self {
        V2 { x: self.x * s, y: self.y * s }
    }
    pub fn dot(self, o: Self) -> f64 {
        self.x * o.x + self.y * o.y
    }
    pub fn length(self) -> f64 {
        self.x.hypot(self.y)
    }
    pub fn limit(self, maximum: f64) -> Self {
        let m = self.length();
        if m > maximum {
            self.mul(maximum / m)
        } else {
            self
        }
    }
    #[allow(dead_code)] // `drive`'s guard, for the move effect to come
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

pub fn blend(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

pub fn blend2(a: V2, b: V2, t: f64) -> V2 {
    V2 { x: blend(a.x, b.x, t), y: blend(a.y, b.y, t) }
}

fn safe_size(size: V2) -> V2 {
    V2 {
        x: if size.x.is_finite() { size.x.clamp(1.0, 32768.0) } else { 1.0 },
        y: if size.y.is_finite() { size.y.clamp(1.0, 32768.0) } else { 1.0 },
    }
}

/// C1 smoothstep.
pub fn smoothstep(lo: f64, hi: f64, v: f64) -> f64 {
    let f = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
    f * f * (3.0 - 2.0 * f)
}

/// Fully contracted body: roundness evens out the proportions at
/// constant area and rounds the corners; size scales both axes.
fn contracted(window: V2, mass_size: f64, roundness: f64) -> (V2, f64) {
    let scale = mass_size.clamp(0.05, 1.0);
    let round = roundness.clamp(0.0, 1.0);
    let scaled = window.mul(scale);
    let even = (scaled.x * scaled.y).sqrt();
    let half = V2 { x: blend(scaled.x, even, round), y: blend(scaled.y, even, round) };
    (half, blend(0.12, 1.0, round) * half.x.min(half.y))
}

/// The fluid domain: the window plus a margin on every side for the
/// wake — automatic, or long enough for a trail of `trail_length`.
pub fn smoke_domain(size: V2, trail_length: f64) -> V2 {
    let auto_margin = (0.85 * size.x.max(size.y)).clamp(200.0, 800.0);
    let margin = if trail_length > 0.0 {
        auto_margin.max(trail_length + 64.0 + 0.6 * auto_margin)
    } else {
        auto_margin
    };
    V2::new(size.x + 2.0 * margin, size.y + 2.0 * margin)
}

/// Half extents before stretching, corner radius, the inertial offset
/// of the centre, and the stretch along the travel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SmokeBody {
    pub half: V2,
    pub radius: f64,
    pub offset: V2,
    pub stretch: V2,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SmokeRoute {
    /// false: inside the window.
    pub edge: bool,
    /// Unit, from the window toward the screen edge.
    pub direction: V2,
    /// Capture centre to that edge along `direction`, logical px.
    pub reach: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SmokeFrame {
    pub size: V2,
    /// Smoothed window velocity, px/s.
    pub velocity: V2,
    /// Slower-responding velocity: the body's inertia and delayed stretch.
    pub lag: V2,
    /// Body offset from the window centre while a layout move settles.
    pub carry: V2,
    /// Window translation so far; anchors the fluid to the world.
    pub position: V2,
    /// Fluid domain centre from the window centre: room for the wake.
    pub offset: V2,
    pub time: f64,
    pub seed: f64,
    /// Material coordinate: 0 exact source, 1 entirely smoke.
    pub smoke: f64,
    /// Window material still feeding the smoke body.
    pub presence: f64,
    pub turbulence: f64,
    pub trail: f64,
    /// Seconds after wake smoke leaves the body.
    pub life: f64,
    pub trail_length: f64,
    pub trail_thickness: f64,
    /// Opening: strength of loose streams converging on the window.
    pub gather: f64,
    /// Pull of loose smoke back into the window rectangle.
    pub cohesion: f64,
    /// Closing: outward breakup and accelerated decay.
    pub dispersal: f64,
    /// Residual smoke visibility once nothing feeds the fluid.
    pub fade: f64,
    /// 0 resting window shape, 1 fully contracted moving body.
    pub mass: f64,
    /// Active attachment weight, fades back to free smoke on release.
    pub drag_follow: f64,
    /// Body shrink rate in 1/s; negative while expanding.
    pub contraction: f64,
    /// Reforming after motion: strength of wisps peeling off the body.
    pub settle: f64,
    pub mass_size: f64,
    pub mass_roundness: f64,
    /// 0 movement body, 1 head body.
    pub transit: f64,
    pub head: V2,
    /// px/s; the body's flow follows it.
    pub head_velocity: V2,
    /// Slower head velocity: the head's delayed stretch.
    pub head_lag: V2,
    pub head_half: V2,
    pub head_radius: f64,
    /// Window point where the opening forms or the close unravels first.
    pub origin_uv: V2,
    /// Negative for opening and its wake; positive orders the close.
    pub order: f64,
    /// Pull of unravelled window material after the head.
    pub attract: f64,
    /// Signed strength of the circulation around the head.
    pub wind: f64,
    /// Entering smoke streams in across the screen edge here.
    pub edge_point: V2,
    /// Unit, from the window toward that edge; zero for none.
    pub edge_dir: V2,
    /// 0xAARRGGBB.
    pub color: u32,
    pub density: f64,
    pub variation: f64,
    pub close_source_body: Option<SmokeBody>,
}

impl Default for SmokeFrame {
    fn default() -> Self {
        SmokeFrame {
            size: V2::ZERO,
            velocity: V2::ZERO,
            lag: V2::ZERO,
            carry: V2::ZERO,
            position: V2::ZERO,
            offset: V2::ZERO,
            time: 0.0,
            seed: 0.0,
            smoke: 0.0,
            presence: 1.0,
            turbulence: 0.65,
            trail: 0.65,
            life: 0.94,
            trail_length: 0.0,
            trail_thickness: 1.0,
            gather: 0.0,
            cohesion: 0.0,
            dispersal: 0.0,
            fade: 0.0,
            mass: 0.0,
            drag_follow: 0.0,
            contraction: 0.0,
            settle: 0.0,
            mass_size: 0.45,
            mass_roundness: 0.7,
            transit: 0.0,
            head: V2::ZERO,
            head_velocity: V2::ZERO,
            head_lag: V2::ZERO,
            head_half: V2::ZERO,
            head_radius: 0.0,
            origin_uv: V2::ZERO,
            order: 0.0,
            attract: 0.0,
            wind: 0.0,
            edge_point: V2::ZERO,
            edge_dir: V2::ZERO,
            color: 0,
            density: 1.0,
            variation: 0.5,
            close_source_body: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SmokeParams {
    pub strength: f64,
    pub turbulence: f64,
    pub trail: f64,
    pub trail_length: f64,
    /// Seconds; zero derives the lifetime from the trail amount.
    pub trail_lifetime: f64,
    pub trail_thickness: f64,
    pub reform: f64,
    pub settle_speed: f64,
    pub mass: f64,
    pub roundness: f64,
    /// 0xAARRGGBB.
    pub color: u32,
    pub density: f64,
    pub variation: f64,
    pub drag_follow: f64,
}

impl Default for SmokeParams {
    fn default() -> Self {
        SmokeParams {
            strength: 0.85,
            turbulence: 0.65,
            trail: 0.65,
            trail_length: 0.0,
            trail_lifetime: 0.0,
            trail_thickness: 1.0,
            reform: 0.48,
            settle_speed: 1.0,
            mass: 0.45,
            roundness: 0.7,
            color: 0,
            density: 1.0,
            variation: 0.5,
            drag_follow: 0.0,
        }
    }
}

fn safe_param(value: f64, fallback: f64, lo: f64, hi: f64) -> f64 {
    if value.is_finite() {
        value.clamp(lo, hi)
    } else {
        fallback
    }
}

/// The smoke body for a frame (`Smoke.cpp: smoke_body`).
pub fn smoke_body(frame: &SmokeFrame) -> SmokeBody {
    let size = safe_size(frame.size);
    let window = V2 { x: size.x * 0.5, y: size.y * 0.5 };
    let mass = smoothstep(0.0, 1.0, frame.mass.clamp(0.0, 1.0));
    let (target_half, target_corner) = contracted(window, frame.mass_size, frame.mass_roundness);
    let mut body = SmokeBody {
        half: blend2(window, target_half, mass),
        radius: target_corner * mass,
        offset: V2::ZERO,
        stretch: V2::ZERO,
    };
    // Free motion lags during acceleration and runs on while braking. A
    // grabbed body follows the window directly; its detached smoke still
    // has inertia.
    let limit = 0.35 * window.x.min(window.y);
    body.offset = frame.lag.sub(frame.velocity).mul(0.1).limit(limit).mul(mass * (1.0 - frame.drag_follow));
    let speed = frame.lag.length();
    if speed > 1e-6 {
        body.stretch = frame.lag.mul(0.5 * smoothstep(60.0, 1600.0, speed) * mass / speed);
    }
    let transit = frame.transit.clamp(0.0, 1.0);
    if transit > 0.0 {
        let half = V2 { x: frame.head_half.x.max(1.0), y: frame.head_half.y.max(1.0) };
        body.half = blend2(body.half, half, transit);
        body.radius = blend(body.radius, frame.head_radius.min(half.x.min(half.y)), transit);
        body.offset = blend2(body.offset, frame.head, transit);
        let head_speed = frame.head_lag.length();
        let stretch = if head_speed > 1e-6 {
            frame.head_lag.mul(0.45 * smoothstep(60.0, 1400.0, head_speed) / head_speed)
        } else {
            V2::ZERO
        };
        body.stretch = blend2(body.stretch, stretch, transit);
    }
    body
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transition {
    Open,
    Close,
}

/// The model (`Smoke.cpp`, `SmokeTransit.cpp`).
#[derive(Clone, Debug)]
pub struct Smoke {
    frame: SmokeFrame,
    params: SmokeParams,
    route: SmokeRoute,
    layout_pending: V2,
    pending: V2,
    /// Accumulated half-extent travel, including centred resizes.
    resize_pending: f64,
    carry_velocity: V2,
    /// Recent path of the window, weighted like the wake it leaves;
    /// centres the domain.
    trail: V2,
    rng: u64,
    /// Raw per-window seed; variation scales how far it moves the noise.
    seed: f64,
    draw: [f64; 6],
    /// Head at the start of a transition interrupting another.
    from_head: V2,
    from_half: V2,
    from_radius: f64,
    from_transit: f64,
    accumulator: f64,
    motion_smoke: f64,
    motion_speed: f64,
    elapsed: f64,
    duration: f64,
    start_smoke: f64,
    start_presence: f64,
    residual: f64,
    opening: bool,
    closing: bool,
    closed: bool,
}

impl Default for Smoke {
    fn default() -> Self {
        Smoke {
            frame: SmokeFrame::default(),
            params: SmokeParams::default(),
            route: SmokeRoute::default(),
            layout_pending: V2::ZERO,
            pending: V2::ZERO,
            resize_pending: 0.0,
            carry_velocity: V2::ZERO,
            trail: V2::ZERO,
            rng: 1,
            seed: 0.0,
            draw: [0.5; 6],
            from_head: V2::ZERO,
            from_half: V2::ZERO,
            from_radius: 0.0,
            from_transit: 0.0,
            accumulator: 0.0,
            motion_smoke: 0.0,
            motion_speed: 0.0,
            elapsed: 0.0,
            duration: 1.0,
            start_smoke: 0.0,
            start_presence: 1.0,
            residual: 0.0,
            opening: false,
            closing: false,
            closed: false,
        }
    }
}

impl Smoke {
    pub fn seed(&mut self, value: u64) {
        self.rng = value;
        self.seed = unit_draw(&mut self.rng);
        self.frame.seed = self.seed * self.params.variation;
    }

    /// For the move and open effects to come; a close only begins.
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        *self = Smoke::default();
    }

    /// The window moved by `translation` (centre), `size_change` in extents.
    #[allow(dead_code)]
    pub fn drive(&mut self, translation: V2, layout_animated: bool, size_change: V2) {
        if !translation.is_finite() || !size_change.is_finite() || self.closed {
            return;
        }
        self.pending = self.pending.add(translation);
        self.resize_pending += 0.5 * size_change.length();
        if layout_animated {
            self.layout_pending = self.layout_pending.add(translation);
        }
    }

    #[allow(dead_code)]
    pub fn stop_motion(&mut self) {
        self.pending = V2::ZERO;
        self.layout_pending = V2::ZERO;
        self.resize_pending = 0.0;
        self.frame.velocity = V2::ZERO;
        self.motion_speed = 0.0;
    }

    pub fn active(&self) -> bool {
        !self.closed
            && (self.opening
                || self.closing
                || self.frame.smoke > 0.0
                || self.frame.mass > 0.0
                || self.residual > 0.0
                || self.frame.carry.length() > 0.0
                || self.frame.velocity.length() > 0.0
                || self.frame.lag.length() > 0.0
                || self.pending.length() > 0.0
                || self.resize_pending > 0.0)
    }

    #[allow(dead_code)]
    pub fn opening(&self) -> bool {
        self.opening
    }
    #[allow(dead_code)]
    pub fn closing(&self) -> bool {
        self.closing
    }
    pub fn closed(&self) -> bool {
        self.closed
    }

    pub fn frame(&self, size: V2) -> SmokeFrame {
        let mut result = self.frame.clone();
        result.size = safe_size(size);
        // Attenuate visible layout carry, not the underlying spring state.
        result.carry = result.carry.mul(1.0 - result.drag_follow);
        // The window is drawn where it is now, including translation the
        // fixed substeps have not consumed yet: anchoring the fluid there
        // keeps world-fixed smoke still on screen.
        result.position = self.frame.position.add(self.pending);
        result
    }

    /// The fluid domain's place in logical pixels, relative to the
    /// window's top-left.
    #[allow(dead_code)]
    pub fn bounds(&self, size: V2) -> [f64; 4] {
        let size = safe_size(size);
        let domain = smoke_domain(size, self.frame.trail_length);
        [
            (size.x - domain.x) * 0.5 + self.frame.offset.x,
            (size.y - domain.y) * 0.5 + self.frame.offset.y,
            domain.x,
            domain.y,
        ]
    }

    pub fn begin(&mut self, direction: Transition, duration: f64, size: V2, route: SmokeRoute) {
        self.frame.size = safe_size(size);
        if direction != Transition::Close || self.frame.transit >= 1.0 {
            self.frame.close_source_body = None;
        } else if self.frame.close_source_body.is_none() {
            self.frame.close_source_body = Some(smoke_body(&self.frame));
        }
        self.frame.drag_follow = 0.0;
        self.frame.trail_length = 0.0;
        self.frame.trail_thickness = 1.0;
        self.duration = if duration.is_finite() && duration > 0.0 {
            duration
        } else if direction == Transition::Open {
            1.4
        } else {
            1.6
        };
        self.elapsed = 0.0;
        if direction == Transition::Open && (!self.active() || self.closed) {
            self.frame.smoke = 1.0;
            self.frame.presence = 0.0;
            self.frame.transit = 0.0;
            self.frame.order = -0.8;
        }
        self.start_smoke = self.frame.smoke;
        self.start_presence = self.frame.presence;
        // An interrupted transition hands its head over to the new one.
        self.from_transit = self.frame.transit;
        self.from_head = self.frame.head;
        self.from_half = self.frame.head_half;
        self.from_radius = self.frame.head_radius;
        let d = route.direction.length();
        self.route = if !route.edge || d <= 0.5 || !route.reach.is_finite() {
            SmokeRoute::default()
        } else {
            SmokeRoute { edge: true, direction: route.direction.mul(1.0 / d), reach: route.reach.max(0.0) }
        };
        for draw in self.draw.iter_mut() {
            *draw = unit_draw(&mut self.rng);
        }
        self.opening = direction == Transition::Open;
        self.closing = direction == Transition::Close;
        self.closed = false;
    }

    pub fn advance(&mut self, elapsed: f64, size: V2, params: SmokeParams, pointer_drag: bool) {
        let p = &mut self.params;
        *p = SmokeParams {
            strength: safe_param(params.strength, 0.85, 0.0, 1.5),
            turbulence: safe_param(params.turbulence, 0.65, 0.0, 1.0),
            trail: safe_param(params.trail, 0.65, 0.0, 1.0),
            reform: safe_param(params.reform, 0.48, 0.02, 10.0),
            settle_speed: safe_param(params.settle_speed, 1.0, 0.1, 2.0),
            mass: safe_param(params.mass, 0.45, 0.05, 1.0),
            roundness: safe_param(params.roundness, 0.7, 0.0, 1.0),
            color: params.color,
            density: safe_param(params.density, 1.0, 0.0, 4.0),
            variation: safe_param(params.variation, 0.5, 0.0, 1.0),
            trail_length: params.trail_length,
            trail_lifetime: params.trail_lifetime,
            trail_thickness: params.trail_thickness,
            drag_follow: params.drag_follow,
        };
        let params = *p;
        let f = &mut self.frame;
        f.size = safe_size(size);
        f.turbulence = params.turbulence;
        f.trail = params.trail;
        let transition = self.opening || self.closing;
        let legacy_life = 0.55 + 0.6 * params.trail;
        f.life = if !transition && params.trail_lifetime > 0.0 {
            safe_param(params.trail_lifetime, legacy_life, 0.1, 4.0)
        } else {
            legacy_life
        };
        f.trail_length = if transition { 0.0 } else { safe_param(params.trail_length, 0.0, 0.0, 2400.0) };
        f.trail_thickness = if transition { 1.0 } else { safe_param(params.trail_thickness, 1.0, 0.25, 2.5) };
        f.mass_size = params.mass;
        f.mass_roundness = params.roundness;
        f.color = params.color;
        f.density = params.density;
        f.variation = params.variation;
        // Noise fields move away from a shared pattern only as far as
        // variation allows.
        f.seed = self.seed * params.variation;
        let drag_follow = safe_param(params.drag_follow, 0.0, 0.0, 1.0);
        let follow_drag = drag_follow > 0.0 && pointer_drag && !transition && !self.closed;
        self.frame.drag_follow = if follow_drag { drag_follow } else { self.frame.drag_follow.min(drag_follow) };
        if follow_drag && drag_follow == 1.0 {
            self.frame.carry = V2::ZERO;
            self.carry_velocity = V2::ZERO;
            self.layout_pending = V2::ZERO;
        }
        if !elapsed.is_finite() || elapsed <= 0.0 || self.closed {
            return;
        }
        let max_carry = self.frame.size.x.max(self.frame.size.y) * 0.6;
        self.frame.carry = self.frame.carry.sub(self.layout_pending).limit(max_carry);
        self.layout_pending = V2::ZERO;
        let reform = params.reform / params.settle_speed;
        self.accumulator += elapsed.min(STALL_SECONDS);
        while self.accumulator + 1e-10 >= STEP {
            if !follow_drag {
                self.frame.drag_follow = (self.frame.drag_follow - drag_follow * (STEP / 0.12)).max(0.0);
            }
            let delta = self.pending.mul(STEP / self.accumulator);
            let resize_delta = self.resize_pending * STEP / self.accumulator;
            self.resize_pending = (self.resize_pending - resize_delta).max(0.0);
            self.pending = self.pending.sub(delta);
            if self.pending.length() < 1e-9 {
                self.pending = V2::ZERO;
            }
            if self.resize_pending < 1e-9 {
                self.resize_pending = 0.0;
            }
            self.accumulator = (self.accumulator - STEP).max(0.0);
            let target = delta.mul(1.0 / STEP).limit(MAX_SPEED);
            let velocity_blend = 1.0 - (-STEP / 0.09).exp();
            self.frame.velocity = self.frame.velocity.add(target.sub(self.frame.velocity).mul(velocity_blend));
            let speed = self.frame.velocity.length();
            let deformation_speed = if resize_delta > 0.0 {
                speed.hypot((resize_delta / STEP).min(MAX_SPEED))
            } else {
                speed
            };
            self.motion_speed = blend(self.motion_speed, deformation_speed, 1.0 - (-STEP / 0.12).exp());
            let motion_target = smoothstep(20.0, 260.0, self.motion_speed * params.strength);
            let motion_tau = if motion_target > self.motion_smoke { 0.16 } else { reform };
            self.motion_smoke = blend(self.motion_smoke, motion_target, 1.0 - (-STEP / motion_tau).exp());
            if motion_target == 0.0 && self.motion_smoke < 0.001 {
                self.motion_smoke = 0.0;
            }
            if self.frame.velocity.length() < 0.01 && target.length() < 0.01 {
                self.frame.velocity = V2::ZERO;
            }
            // The body responds to velocity changes later than the window does.
            self.frame.lag =
                self.frame.lag.add(self.frame.velocity.sub(self.frame.lag).mul(1.0 - (-STEP / 0.28).exp()));
            if self.frame.lag.length() < 0.01 && self.frame.velocity.length() == 0.0 {
                self.frame.lag = V2::ZERO;
            }
            // The window contracts into its moving body ahead of unravelling,
            // and expands back slightly ahead of condensing so content
            // reforms at full size.
            let before = smoke_body(&self.frame);
            let mass_tau = if motion_target > self.frame.mass { 0.12 } else { 0.75 * reform };
            self.frame.mass = blend(self.frame.mass, motion_target, 1.0 - (-STEP / mass_tau).exp());
            if motion_target == 0.0 && self.frame.mass < 0.001 {
                self.frame.mass = 0.0;
            }
            // A critically damped return avoids an abrupt jump when a layout
            // animation stops.
            const OMEGA: f64 = 9.0;
            let temp = self.carry_velocity.add(self.frame.carry.mul(OMEGA)).mul(STEP);
            let damping = (-OMEGA * STEP).exp();
            self.frame.carry = self.frame.carry.add(temp).mul(damping);
            self.carry_velocity = self.carry_velocity.sub(temp.mul(OMEGA)).mul(damping);
            if self.frame.carry.length() < 0.001 && self.carry_velocity.length() < 0.001 {
                self.frame.carry = V2::ZERO;
                self.carry_velocity = V2::ZERO;
            }
            self.frame.position = self.frame.position.add(delta);
            // The wake lies along the path the window has just travelled.
            // Centre the fluid domain between the window and the recent path.
            let margin = 0.5 * (smoke_domain(self.frame.size, 0.0).x - self.frame.size.x);
            self.trail = blend2(self.trail, self.frame.position, 1.0 - (-STEP / (0.35 * self.frame.life)).exp());
            self.frame.offset = self.trail.sub(self.frame.position).limit(0.6 * margin);
            self.frame.time += STEP;
            self.frame.settle = 0.0;
            if self.opening || self.closing {
                self.elapsed = (self.elapsed + STEP).min(self.duration);
                let progress = self.elapsed / self.duration;
                self.plan_transit(progress);
                if self.opening && progress >= 1.0 {
                    self.opening = false;
                }
            } else {
                self.frame.smoke = self.motion_smoke;
                self.frame.presence = 1.0;
                self.frame.transit = 0.0;
                self.frame.attract = 0.0;
                self.frame.wind = 0.0;
                self.frame.gather = 0.0;
                self.frame.dispersal = 0.0;
                // The opening wake stays outside the formed surface until it
                // dwindles or movement takes ownership of the same field.
                if self.motion_smoke > 0.0 || self.frame.mass > 0.0 || self.residual <= 0.0 {
                    self.frame.order = 0.0;
                }
                self.frame.edge_dir = V2::ZERO;
                // Only opening gathers loose smoke from afar.
                self.frame.cohesion = blend(self.frame.cohesion, 0.0, 1.0 - (-STEP / 0.12).exp());
                // Smoke still unreformed once the motion has eased off sheds
                // as wisps.
                self.frame.settle = self.motion_smoke * (1.0 - motion_target);
            }
            if !self.closing {
                self.frame.smoke = self.frame.smoke.max(self.motion_smoke);
            }
            let after = smoke_body(&self.frame);
            let extent = after.half.length();
            // Only the movement body squeezes the material; a head grows on
            // its own.
            self.frame.contraction = if extent > 0.0 && self.frame.transit <= 0.0 {
                (before.half.length() - extent) / (STEP * extent)
            } else {
                0.0
            };
            let residual = if self.closing { CLOSE_RESIDUAL_SECONDS } else { RESIDUAL_LIFETIMES * self.frame.life };
            let feeding = self.opening || (self.frame.smoke > 0.002 && self.frame.presence > 0.002);
            self.residual = if feeding { residual } else { (self.residual - STEP).max(0.0) };
            // Ageing thins the wake on its own; the shared fade only removes
            // the last traces.
            self.frame.fade = if feeding { 1.0 } else { smoothstep(0.0, 0.45, self.residual / residual) };
            if self.closing && self.elapsed >= self.duration && self.residual <= 0.0 {
                self.closing = false;
                self.closed = true;
                self.frame.presence = 0.0;
                self.frame.smoke = 1.0;
                self.frame.fade = 0.0;
                break;
            }
        }
    }

    /// Where the transition's head is at `progress` (`SmokeTransit.cpp`).
    #[allow(unused_assignments)] // every branch assigns, as upstream
    fn plan_transit(&mut self, progress: f64) {
        let p = progress.clamp(0.0, 1.0);
        let variation = self.params.variation;
        let size = self.frame.size;
        let window = V2 { x: size.x * 0.5, y: size.y * 0.5 };
        let shortest = window.x.min(window.y);
        let (mass_half, _) = contracted(window, self.params.mass, self.params.roundness);
        let tiny = 3.0f64.max(0.02 * shortest);
        let centred = |draw: f64| 2.0 * draw - 1.0;
        let draw = self.draw;
        // A random point well inside the window; the centre without variation.
        let inside = V2 {
            x: centred(draw[0]) * (window.x - 0.6 * mass_half.x).max(0.0) * variation,
            y: centred(draw[1]) * (window.y - 0.6 * mass_half.y).max(0.0) * variation,
        };
        // Slow, seeded drift of a head that is otherwise holding its place.
        let wander = V2 {
            x: (self.elapsed * 1.1 + 6.28 * draw[2] * variation).sin(),
            y: (self.elapsed * 0.8 + 6.28 * draw[3] * variation).cos(),
        };
        let spin = if draw[4] < 0.5 * variation { -1.0 } else { 1.0 };
        let mut head = V2::ZERO;
        let mut half = V2::ZERO;
        let mut radius = 0.0;
        let mut transit = 1.0;
        let mut smoke = 1.0;
        let mut presence = 1.0;
        let mut cohesion = 0.0;
        let mut follow = 0.0; // how far the fluid domain travels with the head
        let f = &mut self.frame;
        f.attract = 0.0;
        f.wind = 0.0;
        f.gather = 0.0;
        f.dispersal = 0.0;
        f.order = 0.0;
        f.edge_point = V2::ZERO;
        f.edge_dir = V2::ZERO;
        let d = self.route.direction;
        let side = V2 { x: -d.y, y: d.x };
        let span = side.x.abs() * window.x + side.y.abs() * window.y;
        let depth = d.x.abs() * window.x + d.y.abs() * window.y;
        let along = centred(draw[0]) * 0.75 * span * variation;
        let uv = |point: V2| V2 {
            x: (point.x / size.x + 0.5).clamp(0.0, 1.0),
            y: (point.y / size.y + 0.5).clamp(0.0, 1.0),
        };
        if self.opening && !self.route.edge {
            // Gather a visible head before its density starts resolving
            // into the window.
            let grow = smoothstep(0.0, 0.6, p);
            let fill = smoothstep(0.30, 0.94, p);
            half = blend2(blend2(V2 { x: tiny, y: tiny }, mass_half, grow), window, fill);
            radius = half.x.min(half.y) * (1.0 - smoothstep(0.5, 0.95, p));
            head = blend2(inside, V2::ZERO, fill).add(wander.mul(0.05 * shortest * (1.0 - fill)));
            transit = 1.0 - smoothstep(0.9, 1.0, p);
            smoke = blend(self.start_smoke, 0.0, ((p - 0.35) / 0.65).clamp(0.0, 1.0));
            presence = blend(self.start_presence, 1.0, smoothstep(0.0, 0.40, p));
            cohesion = 1.0;
            f.order = -0.8;
            f.origin_uv = uv(inside);
            f.wind = spin * 0.55 * smoothstep(0.0, 0.15, p) * (1.0 - smoothstep(0.62, 0.99, p));
        } else if self.opening {
            // Streams start along the screen edge, gather into a head that
            // travels in along a slight bow, then the head fills out into
            // the window from its arrival side.
            let entry = d.mul(self.route.reach).add(side.mul(along));
            f.edge_point = entry;
            f.edge_dir = d;
            f.gather = smoothstep(0.0, 0.05, p) * (1.0 - smoothstep(0.15, 0.42, p));
            let travel = smoothstep(0.1, 0.6, p);
            let bow = centred(draw[1]) * 0.18 * self.route.reach.min(900.0) * variation;
            head = blend2(entry, V2::ZERO, travel).add(side.mul((std::f64::consts::PI * travel).sin() * bow));
            let fill = smoothstep(0.46, 0.94, p);
            half = blend2(blend2(mass_half.mul(0.5), mass_half, smoothstep(0.05, 0.5, p)), window, fill);
            radius = half.x.min(half.y) * (1.0 - smoothstep(0.6, 0.95, p));
            transit = 1.0 - smoothstep(0.9, 1.0, p);
            smoke = blend(self.start_smoke, 0.0, ((p - 0.42) / 0.58).clamp(0.0, 1.0));
            presence = blend(self.start_presence, 1.0, smoothstep(0.0, 0.32, p));
            cohesion = 1.0;
            follow = 1.0 - smoothstep(0.45, 0.85, p);
            f.order = -0.8;
            f.origin_uv = uv(d.mul(0.9 * depth).add(side.mul(along)));
            f.wind = (if bow < 0.0 { -spin } else { spin })
                * 0.5
                * smoothstep(0.2, 0.45, p)
                * (1.0 - smoothstep(0.72, 0.99, p));
        } else if !self.route.edge {
            // The window breaks down from its rim into a swirling mass at a
            // random point, which contracts and thins away.
            half = blend2(
                blend2(mass_half.mul(0.3), mass_half, smoothstep(0.0, 0.4, p)),
                mass_half.mul(0.12),
                smoothstep(0.55, 1.0, p),
            );
            radius = half.x.min(half.y);
            head = inside.add(wander.mul(0.04 * shortest));
            smoke = blend(self.start_smoke, 1.0, smoothstep(0.0, 0.6, p));
            presence = blend(self.start_presence, 0.0, smoothstep(0.55, 1.0, p));
            f.attract = smoothstep(0.0, 0.2, p) * (1.0 - 0.5 * smoothstep(0.8, 1.0, p));
            f.wind = spin * 0.9 * smoothstep(0.1, 0.4, p) * (1.0 - 0.6 * smoothstep(0.7, 1.0, p));
            f.dispersal = 0.8 * smoothstep(0.65, 1.0, p);
            f.origin_uv = uv(inside);
        } else {
            // A head gathers on the side opposite the exit, facing away from
            // it. It rears back round a loop to face the exit, pauses, then
            // leaves through the edge with the rest of the window converting
            // behind it and pulled along after it.
            let mut turn = if d.x.abs() > 0.5 { V2 { x: 0.0, y: -1.0 } } else if along > 1e-6 { side.mul(-1.0) } else { side };
            if draw[5] < 0.5 * variation {
                turn = turn.mul(-1.0);
            }
            let origin = d.mul(-0.82 * depth).add(side.mul(along));
            let loop_ = 20.0f64.max(span.min(depth) * (0.45 + 0.12 * centred(draw[2]) * variation));
            let back = -0.3 * loop_ * smoothstep(0.0, 0.2, p);
            let angle = (-0.5 * std::f64::consts::PI) - (std::f64::consts::PI * smoothstep(0.18, 0.5, p));
            let depart = ((p - 0.44) / 0.56).clamp(0.0, 1.0);
            let exit = self.route.reach + 1.2 * mass_half.x.max(mass_half.y) + 40.0;
            let distance = (exit - origin.dot(d) - back) * depart.powf(1.7);
            let serpent = loop_
                * 0.35
                * (depart * 2.0 * std::f64::consts::PI * 1.2 + 6.28 * draw[3] * variation).sin()
                * (1.0 - depart)
                * smoothstep(0.0, 0.15, depart)
                * (0.4 + 0.6 * variation);
            head = origin.add(
                d.mul(back + loop_ * angle.cos() + distance)
                    .add(turn.mul(loop_ + loop_ * angle.sin() + serpent)),
            );
            half = blend2(
                blend2(V2 { x: tiny, y: tiny }, mass_half.mul(0.6), smoothstep(0.0, 0.22, p)),
                mass_half,
                smoothstep(0.44, 0.7, p),
            );
            radius = half.x.min(half.y);
            smoke = blend(self.start_smoke, 1.0, smoothstep(0.03, 0.78, p));
            presence = blend(self.start_presence, 0.0, smoothstep(0.8, 1.0, p));
            follow = smoothstep(0.4, 0.75, p);
            f.attract = smoothstep(0.06, 0.25, p) * (1.0 - smoothstep(0.9, 1.0, p));
            // The air turns with the head's loop: the sense of rotation
            // from D toward turn.
            let sense = if (d.x * turn.y - d.y * turn.x) > 0.0 { -1.0 } else { 1.0 };
            f.wind = sense
                * (0.9 + 0.3 * centred(draw[4]) * variation)
                * smoothstep(0.1, 0.3, p)
                * (1.0 - smoothstep(0.6, 1.0, p));
            f.dispersal = 0.7 * smoothstep(0.85, 1.0, p);
            f.order = 1.0;
            f.origin_uv = uv(origin);
        }
        // A transition interrupting another continues from where its head was.
        let handover = if self.from_transit > 0.01 { smoothstep(0.0, 0.2, p) } else { 1.0 };
        head = blend2(self.from_head, head, handover);
        half = blend2(self.from_half, half, handover);
        radius = blend(self.from_radius, radius, handover);
        transit = blend(self.from_transit, transit, smoothstep(0.0, 0.08, p));
        if self.frame.close_source_body.is_some() && transit >= 1.0 {
            self.frame.close_source_body = None;
        }
        let velocity = if self.frame.transit > 0.0 || self.from_transit > 0.01 {
            head.sub(self.frame.head).mul(1.0 / STEP).limit(2.0 * MAX_SPEED)
        } else {
            V2::ZERO
        };
        self.frame.head_velocity = blend2(self.frame.head_velocity, velocity, 1.0 - (-STEP / 0.03).exp());
        self.frame.head_lag = blend2(self.frame.head_lag, self.frame.head_velocity, 1.0 - (-STEP / 0.2).exp());
        self.frame.head = head;
        self.frame.head_half = half;
        self.frame.head_radius = radius;
        self.frame.transit = transit;
        self.frame.smoke = smoke;
        self.frame.presence = presence;
        self.frame.cohesion = blend(self.frame.cohesion, cohesion, 1.0 - (-STEP / 0.12).exp());
        self.frame.offset = self.frame.offset.add(head.mul(follow * transit));
    }
}

/// What the solver was last told (`simulation.cpp: FluidHistory`).
#[derive(Clone, Debug, Default)]
pub struct FluidHistory {
    pub frame: SmokeFrame,
    pub domain: V2,
    pub centre: V2,
    pub resize_rate: V2,
    pub width: u32,
    pub height: u32,
    pub primed: bool,
}

/// What a frame asks of the solver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// First frame: clear the fields.
    Prime,
    /// Run the solver by `dt`.
    Run,
    /// The clock did not move: draw, solve nothing.
    Keep,
}

/// A frame as the solver takes it (`simulation.cpp: project_frame` + `pack`).
#[derive(Clone, Debug)]
pub struct Projected {
    pub step: Step,
    pub width: u32,
    pub height: u32,
    /// Seconds the solver advances by (`p12.x`).
    #[allow(dead_code)]
    pub dt: f64,
    /// The fluid domain's rect relative to the window's top-left, logical px.
    pub bounds: [f64; 4],
    /// `p00`…`p21`.
    pub p: [[f32; 4]; 22],
}

fn store(h: &mut FluidHistory, f: &SmokeFrame, d: V2, rate: V2, width: u32, height: u32) {
    h.frame = f.clone();
    h.domain = d;
    h.centre = V2 { x: f.position.x + f.offset.x, y: f.position.y + f.offset.y };
    h.resize_rate = rate;
    h.width = width;
    h.height = height;
    h.primed = true;
}

#[allow(clippy::too_many_arguments)] // the package's own signature
fn pack(
    f: &SmokeFrame,
    old: &FluidHistory,
    presented: &FluidHistory,
    dt: f64,
    shift: V2,
    rate: V2,
    domain_now: V2,
    width: u32,
    height: u32,
) -> [[f32; 4]; 22] {
    let body = smoke_body(f);
    let composite_body = f.close_source_body.unwrap_or(body);
    let drag = if old.primed {
        V2 { x: f.position.x - old.frame.position.x, y: f.position.y - old.frame.position.y }
    } else {
        V2::ZERO
    };
    let tint = f.color;
    let v = |a: f64, b: f64, c: f64, d: f64| [a as f32, b as f32, c as f32, d as f32];
    let dx = |domain: f64, old: f64| domain / old.max(1.0);
    [
        v(width as f64, height as f64, domain_now.x, domain_now.y),
        v(shift.x, shift.y, old.domain.x, old.domain.y),
        v(dx(domain_now.x, old.domain.x), dx(domain_now.y, old.domain.y), rate.x, rate.y),
        v(f.size.x * 0.5, f.size.y * 0.5, f.carry.x, f.carry.y),
        v(f.velocity.x, f.velocity.y, f.lag.x, f.lag.y),
        v(f.position.x, f.position.y, f.offset.x, f.offset.y),
        v(body.half.x, body.half.y, body.offset.x, body.offset.y),
        v(body.stretch.x, body.stretch.y, body.radius, f.mass),
        v(drag.x, drag.y, f.drag_follow, f.contraction),
        v(f.settle, f.transit, f.order, f.attract),
        v(f.head_velocity.x, f.head_velocity.y, f.origin_uv.x, f.origin_uv.y),
        v(f.edge_point.x, f.edge_point.y, f.edge_dir.x, f.edge_dir.y),
        v(dt, f.time, f.seed, f.smoke),
        v(old.frame.smoke, f.presence, f.cohesion, f.dispersal),
        v(f.turbulence, f.trail, f.trail_length, f.trail_thickness),
        v(f.life.max(0.05), f.gather, f.fade, f.wind),
        v(f.density, f.variation, 0.0, 0.0),
        v(
            ((tint >> 16) & 255) as f64 / 255.0,
            ((tint >> 8) & 255) as f64 / 255.0,
            (tint & 255) as f64 / 255.0,
            ((tint >> 24) & 255) as f64 / 255.0,
        ),
        v(composite_body.half.x, composite_body.half.y, composite_body.offset.x, composite_body.offset.y),
        v(composite_body.stretch.x, composite_body.stretch.y, composite_body.radius, 0.0),
        v(presented.centre.x - f.position.x, presented.centre.y - f.position.y, f.size.x, f.size.y),
        v(
            presented.domain.x,
            presented.domain.y,
            f.position.x - presented.frame.position.x,
            f.position.y - presented.frame.position.y,
        ),
    ]
}

/// Project a frame for the solver (`simulation.cpp: project_frame`):
/// returns what to do and the history to present from.
pub fn project(f: &SmokeFrame, acknowledged: &FluidHistory) -> (Projected, FluidHistory) {
    let d = smoke_domain(f.size, f.trail_length);
    let first = !acknowledged.primed;
    let positive = !first && f.time > acknowledged.frame.time;
    let step = if first {
        Step::Prime
    } else if positive {
        Step::Run
    } else {
        Step::Keep
    };
    let dt = if positive { (f.time - acknowledged.frame.time).min(0.05) } else { 0.0 };
    let mut shift = V2::ZERO;
    let mut rate = acknowledged.resize_rate;
    if acknowledged.primed {
        let centre = V2 { x: f.position.x + f.offset.x, y: f.position.y + f.offset.y };
        shift = V2 {
            x: (centre.x - acknowledged.centre.x) / acknowledged.domain.x,
            y: (centre.y - acknowledged.centre.y) / acknowledged.domain.y,
        };
        let elapsed = f.time - acknowledged.frame.time;
        if positive && elapsed > 0.0 {
            let blend_rate = 1.0 - (-dt / 0.09).exp();
            let update = |now: f64, before: f64, old: f64| {
                let target = ((now - before) / (before * elapsed)).clamp(-6.0, 6.0);
                old + (target - old) * blend_rate
            };
            rate = V2 { x: update(f.size.x, acknowledged.frame.size.x, rate.x), y: update(f.size.y, acknowledged.frame.size.y, rate.y) };
        }
    }
    let (width, height) = if acknowledged.primed {
        (acknowledged.width, acknowledged.height)
    } else {
        let wide = d.x >= d.y;
        let ratio = if wide { d.y / d.x } else { d.x / d.y };
        let short_side = (GRID_LONG_SIDE * ratio).round().max(GRID_MIN) as u32;
        if wide { (GRID_LONG_SIDE as u32, short_side) } else { (short_side, GRID_LONG_SIDE as u32) }
    };
    let mut staged = acknowledged.clone();
    if matches!(step, Step::Prime | Step::Run) {
        store(&mut staged, f, d, rate, width, height);
    }
    let p = pack(f, acknowledged, &staged, dt, shift, rate, d, width, height);
    let bounds = [
        (f.size.x - d.x) * 0.5 + f.offset.x,
        (f.size.y - d.y) * 0.5 + f.offset.y,
        d.x,
        d.y,
    ];
    (
        Projected { step, width, height, dt, bounds, p },
        staged,
    )
}
