// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: Apache-2.0
//
// The resumable Move integration, ported from hyprimate
// (JustinBacher/hyprimate, Apache-2.0):
// `src/window/cloth/ClothMovementStep.{hpp,cpp}` and
// `ClothCommon.hpp`. Changes here: Rust; no springiness "pocket" (the
//! top row is the rigid rod; hyprimate's default springiness is 0).

//! The window as a curtain on a rod. The rod is the window's top edge
//! and follows it exactly; the body is left `strength` of every move
//! behind, pulled after it by springs (stiffer near the rod), pushed
//! into pleats by its own speed, sagging under gravity, and roped to
//! the rod so it can never stretch past its reach. When the window
//! holds still it settles flat.

use super::solver::{index, rest_grid, Grid, Point, Solver, StepSettings, CELLS, GRID, VERTICES};

/// A window's geometry in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WinBox {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl WinBox {
    pub fn finite(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.w.is_finite()
            && self.h.is_finite()
            && self.x.abs() <= 1e9
            && self.y.abs() <= 1e9
            && self.w >= 1.0
            && self.h >= 1.0
            && self.w <= 1e7
            && self.h <= 1e7
    }
}

/// hyprimate's movement parameters, at its defaults.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MovementParams {
    /// How much of every move the body is left behind (0..1.5).
    pub strength: f64,
    /// Speed-driven billowing (0..1).
    pub flutter: f64,
    /// Shadow strength on folds (0..1).
    pub shading: f64,
    /// How much the pleat phase wanders between drags (0..1).
    pub variation: f64,
    /// Highlighting of folds turned towards the light (0..1).
    pub shine: f64,
    /// Sag (0..3).
    pub gravity: f64,
}

impl Default for MovementParams {
    fn default() -> Self {
        MovementParams {
            strength: 0.65,
            flutter: 0.5,
            shading: 0.7,
            variation: 0.5,
            shine: 0.0,
            gravity: 1.0,
        }
    }
}

impl MovementParams {
    /// hyprimate's `sanitize`: clamp every parameter to its range.
    pub fn sanitized(mut self) -> Self {
        let c = |v: f64, lo: f64, hi: f64| v.clamp(lo, hi);
        self.strength = c(self.strength, 0.0, 1.5);
        self.flutter = c(self.flutter, 0.0, 1.0);
        self.shading = c(self.shading, 0.0, 1.0);
        self.variation = c(self.variation, 0.0, 1.0);
        self.shine = c(self.shine, 0.0, 1.0);
        self.gravity = c(self.gravity, 0.0, 3.0);
        self
    }
}

/// One solver tick, in seconds.
pub const STEP: f64 = 1.0 / 120.0;
const GRAVITY: f64 = 9.81;
const CLOTH_INV_MASS: f32 = 4.0;

pub type Vec3 = [f64; 3];

/// C1 smoothstep.
pub fn smoothstep(low: f64, high: f64, value: f64) -> f64 {
    let f = ((value - low) / (high - low)).clamp(0.0, 1.0);
    f * f * (3.0 - 2.0 * f)
}

/// A sewn hem carries extra inertia without turning the panel into a
/// heavy rubber membrane.
#[inline(always)]
fn cloth_inverse_mass(row: usize) -> f32 {
    CLOTH_INV_MASS / (1.0 + 2.0 * smoothstep(0.92, 1.0, row as f64 / CELLS as f64)) as f32
}

/// The inverse masses of a curtain: the top row pinned, the hem heavier.
pub fn curtain_inverse_masses() -> Box<[f32; VERTICES]> {
    let mut w = Box::new([0f32; VERTICES]);
    for row in 0..GRID {
        for column in 0..GRID {
            w[index(column, row)] = if row == 0 { 0.0 } else { cloth_inverse_mass(row) };
        }
    }
    w
}

/// A timestamped capture target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub time: f64,
    pub box_: WinBox,
}

/// The resumable integration: no threads, no clock. It owns the solver
/// and steps it to each target at the fixed 1/120 s cadence.
pub struct Stepper {
    /// The pose the move started from: its offsets from rest decay as
    /// the move continues.
    start: Box<Grid>,
    rest: Box<Grid>,
    solver: Solver,
    settings: StepSettings,
    pleats: [f64; GRID],
    previous: Target,
    box_: WinBox,
    phase: f64,
    time: f64,
    last_motion: f64,
    /// The rod's velocity, in sheet units per second.
    pub rigid_velocity: Vec3,
    /// What the body inherits of the rod's velocity: `1 − strength`.
    pub publish_velocity: Vec3,
}

impl Stepper {
    pub fn new(
        start: &Grid,
        velocity: &Grid,
        window: WinBox,
        _params: &MovementParams,
        phase: f64,
    ) -> Stepper {
        let rest = rest_grid();
        let solver = Solver::new(&rest, start, velocity, &curtain_inverse_masses());
        let mut pleats = [0f64; GRID];
        for (column, pleat) in pleats.iter_mut().enumerate() {
            *pleat = ((8.0 * std::f64::consts::PI * column as f64 / CELLS as f64) + phase).sin();
        }
        Stepper {
            start: Box::new(*start),
            rest: Box::new(rest),
            solver,
            settings: StepSettings { speed_cap: 20.0, ..Default::default() },
            pleats,
            previous: Target { time: 0.0, box_: window },
            box_: window,
            phase,
            time: 0.0,
            last_motion: 0.0,
            rigid_velocity: [0.0; 3],
            publish_velocity: [0.0; 3],
        }
    }

    /// Tests: the scalar passes even where the eight-wide ones would run.
    #[cfg(test)]
    pub fn force_scalar(&mut self, on: bool) {
        self.solver.force_scalar(on);
    }

    #[cfg(test)]
    pub(crate) fn rope(&self, vertex: usize) -> Option<(usize, f32)> {
        self.solver.rope(vertex)
    }

    #[cfg(test)]
    pub(crate) fn constraints(
        &self,
    ) -> (&[super::solver::Edge], &[usize], &[super::solver::Hinge], &[usize], usize) {
        self.solver.constraints()
    }

    #[cfg(test)]
    pub fn positions(&self) -> &Grid {
        &self.solver.positions
    }
    #[cfg(test)]
    pub fn velocities(&self) -> &Grid {
        &self.solver.velocities
    }
    pub fn time(&self) -> f64 {
        self.time
    }
    /// The last target a call completed; the next call blends its box
    /// from here.
    pub fn previous(&self) -> Target {
        self.previous
    }

    /// Steps while `time + STEP` fits within `target.time`, the box
    /// blending linearly from the previous target. After each solved
    /// tick `publish(time, positions, velocities, rigid, inherited)`
    /// is called; returning false from it ends the call.
    pub fn advance_to(
        &mut self,
        target: Target,
        movement: &MovementParams,
        mut publish: impl FnMut(f64, &Grid, &Grid, Vec3, Vec3) -> bool,
    ) {
        self.settings.gravity = (-(GRAVITY * movement.gravity)) as f32;
        while self.time + STEP <= target.time + 1e-10 {
            let next_time = self.time + STEP;
            let span = target.time - self.previous.time;
            let blend = if span > 0.0 { ((next_time - self.previous.time) / span).clamp(0.0, 1.0) } else { 1.0 };
            let (p, t) = (self.previous.box_, target.box_);
            let next = WinBox {
                x: p.x + blend * (t.x - p.x),
                y: p.y + blend * (t.y - p.y),
                w: p.w + blend * (t.w - p.w),
                h: p.h + blend * (t.h - p.h),
            };
            let (delta_x, delta_y) = (next.x - self.box_.x, next.y - self.box_.y);
            self.rigid_velocity = [delta_x / STEP / next.w, -delta_y / STEP / next.h, 0.0];
            let gain = movement.strength.min(1.5);
            self.publish_velocity = [
                (1.0 - gain) * delta_x / STEP / next.w,
                -(1.0 - gain) * delta_y / STEP / next.h,
                0.0,
            ];
            let speed = delta_x.hypot(delta_y) / STEP / next.w.min(next.h);
            if speed > 1e-5 || (next.w - self.box_.w).abs() + (next.h - self.box_.h).abs() > 1e-5 {
                self.last_motion = next_time;
            }
            let quiet = next_time - self.last_motion;
            let settle = smoothstep(0.05, 0.5, quiet);
            let inherited = (-6.0 * next_time).exp();
            let old_depth = (self.box_.w * self.box_.h).sqrt();
            let new_depth = (next.w * next.h).sqrt();
            self.settings.damping = (2.0 + 9.0 * settle) as f32;
            let gust = (self.phase + next_time * 7.0).sin();
            let b = self.box_;
            for j in 0..GRID {
                let down = j as f64 / CELLS as f64;
                let response = (cloth_inverse_mass(j) / CLOTH_INV_MASS) as f64;
                let spring = 4.0 + (30.0 * (1.0 - down) * (1.0 - down)) + (120.0 * settle);
                let drive = speed.min(3.0) * movement.strength;
                // Alternating pressure excites long folds instead of
                // inflating the whole sheet forward.
                let pressure_base = (16.0 + (8.0 * movement.flutter * gust)) * (0.3 + (0.7 * down));
                for i in 0..GRID {
                    let v = index(i, j);
                    let position = self.solver.positions[v];
                    let mut velocity = self.solver.velocities[v];
                    if j != 0 {
                        // Stay where you were in the world, less the
                        // share of the move the body inherits.
                        let px = (b.x + (b.w / 2.0) + (position.x as f64 * b.w) - next.x - (next.w / 2.0)
                            + ((1.0 - gain) * delta_x))
                            / next.w;
                        let py = ((gain * delta_y) + (position.y as f64 * b.h)) / next.h;
                        let pz = position.z as f64 * old_depth / new_depth;
                        self.solver.positions[v] =
                            Point::new(px as f32, py as f32, pz as f32);
                        velocity = Point::new(
                            (velocity.x as f64 * b.w / next.w) as f32,
                            (velocity.y as f64 * b.h / next.h) as f32,
                            (velocity.z as f64 * old_depth / new_depth) as f32,
                        );
                    }
                    let rest = self.rest[v];
                    let start = self.start[v];
                    let desired = Point::new(
                        (rest.x as f64 + (start.x as f64 - rest.x as f64) * inherited) as f32,
                        (rest.y as f64 + (start.y as f64 - rest.y as f64) * inherited) as f32,
                        (rest.z as f64 + (start.z as f64 - rest.z as f64) * inherited) as f32,
                    );
                    if j == 0 {
                        let pos_x = desired.x;
                        velocity = Point::new((pos_x - position.x) / super::solver::TICK, 0.0, 0.0);
                    } else {
                        let pull = (spring * response * STEP) as f32;
                        velocity = velocity.add(desired.sub(position).scale(pull));
                        // Flutter: the pleats' pressure, scaled by speed.
                        let pressure = self.pleats[i] * pressure_base;
                        velocity.z += (response * drive * pressure * STEP) as f32;
                    }
                    self.solver.velocities[v] = velocity;
                }
            }
            self.solver.step(&self.settings);
            // Preserve the solved pose and velocity together to retain
            // upward folds.
            self.box_ = next;
            self.time = next_time;
            if !publish(
                next_time,
                &self.solver.positions,
                &self.solver.velocities,
                self.rigid_velocity,
                self.publish_velocity,
            ) {
                return;
            }
        }
        self.previous = target;
    }
}
