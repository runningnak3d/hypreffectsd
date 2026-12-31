// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: Apache-2.0
//
// The drag cloth, ported from hyprimate (JustinBacher/hyprimate,
// Apache-2.0): its Move model — `effects/wasm-cloth/simulation.cpp`
// and the movement phase of `src/window/cloth/ClothFlutter.cpp` — and
// the sheet projection of `src/window/shared/SheetFrame.cpp`. Changes
// here: Rust; solved inline with no worker ring and no display
// latency (hyprimate's worker solves on another thread and the display
// trails it by four ticks); no springiness pocket (hyprimate's default
// is 0); the solver's contact code stayed home (see solver.rs).

//! A dragged window as hyprimate's cloth: a curtain on a rod. Begin it
//! at the window's geometry, tell it where the window is each frame
//! (`update_movement`), step it by the frame's time (`advance`), read
//! the sheet (`project`). Half a second after the window last moved
//! the sheet returns to flat over 0.18 s, and the model goes inactive.

pub mod simd;
pub mod solver;
pub mod stepper;

pub use solver::{Point, GRID, TRIANGLES, VERTICES};
pub use stepper::{MovementParams, Stepper, Target, WinBox, STEP};

use solver::{rest_grid, triangle_corners, Grid};

/// hyprimate's fixed half of the pleat phase (ClothFlutter.cpp).
const BASE_SEED: u64 = 0xC107_4F1A_77E2;
/// A frame gap no animation can play through.
pub const STALL: f64 = 0.25;
/// The return to flat, in seconds.
pub const FALLBACK_LENGTH: f64 = 0.18;
/// Quiet this long, and the sheet returns to flat.
pub const SETTLE_QUIET: f64 = 0.5;
/// Solver ticks solved per frame at most: the two a 60 Hz frame owes.
const MAX_STEPS_PER_FRAME: f64 = 2.0;

pub type Vec3 = stepper::Vec3;

/// splitmix64 step.
pub fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut mixed = *state;
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    mixed ^ (mixed >> 31)
}

/// Uniform in [0, 1) from a splitmix64 stream: the top 53 bits.
pub fn unit_draw(state: &mut u64) -> f64 {
    (splitmix64(state) >> 11) as f64 * f64::from_bits(0x3CA0_0000_0000_0000) // 2^-53
}

/// The pleats' phase for a drag: fixed, wandering by `variation`.
pub fn phase_for(seed: u64, variation: f64) -> f64 {
    let mut fixed = BASE_SEED;
    let mut random = seed;
    2.0 * std::f64::consts::PI * ((unit_draw(&mut fixed) * (1.0 - variation)) + (unit_draw(&mut random) * variation))
}

/// The latest solved tick. Velocities carry the frame velocity, as
/// hyprimate publishes them: the rod's for the top row, the inherited
/// share for the body.
#[derive(Clone)]
struct Tick {
    time: f64,
    positions: Box<Grid>,
    velocities: Box<Grid>,
    snapshot_rigid: Vec3,
}

/// The return to flat: from the displayed pose, with its velocity.
struct Fallback {
    positions: Box<Grid>,
    velocities: Box<Grid>,
    time: f64,
}

pub struct DragCloth {
    params: MovementParams,
    stepper: Option<Stepper>,
    fallback: Option<Fallback>,
    target: WinBox,
    previous_box: WinBox,
    t: f64,
    last_motion: f64,
    settling: bool,
    /// Quiet this long and the sheet returns to flat.
    settle_after: f64,
    rigid_velocity: Vec3,
    tick: Tick,
    active: bool,
}

fn lerp3(a: Vec3, b: Vec3, f: f64) -> Vec3 {
    [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]
}

impl DragCloth {
    /// A move beginning at `capture`: the sheet flat there, at rest.
    pub fn begin(params: MovementParams, seed: u64, capture: WinBox) -> DragCloth {
        let params = params.sanitized();
        let rest = rest_grid();
        let phase = phase_for(seed, params.variation);
        let stepper = Stepper::new(&rest, &rest, capture, &params, phase);
        DragCloth {
            params,
            stepper: Some(stepper),
            fallback: None,
            target: capture,
            previous_box: capture,
            t: 0.0,
            last_motion: 0.0,
            settling: false,
            settle_after: SETTLE_QUIET,
            rigid_velocity: [0.0; 3],
            tick: Tick { time: 0.0, positions: Box::new(rest), velocities: Box::new(rest), snapshot_rigid: [0.0; 3] },
            active: true,
        }
    }

    #[cfg(test)]
    pub fn active(&self) -> bool {
        self.active
    }
    /// The material the sheet is made of.
    pub fn params(&self) -> MovementParams {
        self.params
    }
    /// How long the window holds still before the sheet returns to
    /// flat.
    pub fn settle(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64(self.settle_after)
    }
    /// How long the window holds still before the sheet returns to
    /// flat (hyprimate: 0.5 s).
    pub fn set_settle(&mut self, quiet: std::time::Duration) {
        self.settle_after = quiet.as_secs_f64().max(0.0);
    }

    /// The window the sheet is attached to: where it last was told the
    /// window is.
    pub fn window(&self) -> WinBox {
        self.target
    }

    /// How long the window has held still, in seconds.
    pub fn quiet(&self) -> f64 {
        self.t - self.last_motion
    }

    fn reset(&mut self) {
        self.active = false;
        self.stepper = None;
        self.fallback = None;
    }

    /// The window's geometry this frame. Motion during the return to
    /// flat starts a new move from the displayed pose.
    pub fn update_movement(&mut self, capture: WinBox) {
        if !self.active {
            return;
        }
        if !capture.finite() {
            self.reset();
            return;
        }
        if capture == self.target {
            return;
        }
        let old = self.target;
        if self.fallback.is_some() && self.settling {
            let (start, velocity) = self.sample_vertices();
            self.stepper = Some(Stepper::new(&start, &velocity, old, &self.params, phase_for(BASE_SEED, self.params.variation)));
            self.fallback = None;
            self.t = 0.0;
            self.last_motion = 0.0;
            self.settling = false;
            self.rigid_velocity = [0.0; 3];
        }
        self.last_motion = self.t;
        self.target = capture;
    }

    /// One frame. Returns whether the move is still active.
    pub fn advance(&mut self, elapsed: f64) -> bool {
        if !self.active {
            return false;
        }
        if !elapsed.is_finite() || !(0.0..=STALL).contains(&elapsed) {
            self.reset();
            return false;
        }
        if elapsed > 0.0 {
            let (old, now) = (self.previous_box, self.target);
            self.rigid_velocity = [(now.x - old.x) / elapsed / now.w, -(now.y - old.y) / elapsed / now.h, 0.0];
            self.previous_box = now;
        }
        if let Some(fallback) = &mut self.fallback {
            fallback.time += elapsed;
            if fallback.time >= FALLBACK_LENGTH {
                self.reset();
            }
            return self.active;
        }
        if elapsed > 0.0 {
            self.t += elapsed;
            let Some(stepper) = self.stepper.as_mut() else {
                self.reset();
                return false;
            };
            let mut target = Target { time: self.t, box_: self.target };
            let previous = stepper.previous();
            let horizon = stepper.time() + (MAX_STEPS_PER_FRAME * STEP);
            if horizon < target.time - 1e-10 && target.time > previous.time {
                let fraction = (horizon - previous.time) / (target.time - previous.time);
                let (p, t) = (previous.box_, target.box_);
                target = Target {
                    time: horizon,
                    box_: WinBox {
                        x: p.x + fraction * (t.x - p.x),
                        y: p.y + fraction * (t.y - p.y),
                        w: p.w + fraction * (t.w - p.w),
                        h: p.h + fraction * (t.h - p.h),
                    },
                };
            }
            let params = self.params;
            let tick = &mut self.tick;
            stepper.advance_to(target, &params, |time, positions, velocities, rigid, inherited| {
                tick.time = time;
                tick.snapshot_rigid = rigid;
                for v in 0..VERTICES {
                    let frame = if v < GRID { rigid } else { inherited };
                    let p = velocities[v];
                    tick.positions[v] = positions[v];
                    tick.velocities[v] = Point::new(
                        p.x + frame[0] as f32,
                        p.y + frame[1] as f32,
                        p.z + frame[2] as f32,
                    );
                }
                true
            });
        }
        self.settling = self.t - self.last_motion >= self.settle_after;
        if self.settling && self.fallback.is_none() {
            self.start_fallback();
        }
        self.active
    }

    fn start_fallback(&mut self) {
        let (positions, mut velocities) = self.sample_vertices();
        let rigid = self.rigid_velocity;
        for v in velocities.iter_mut() {
            *v = Point::new(v.x - rigid[0] as f32, v.y - rigid[1] as f32, v.z - rigid[2] as f32);
        }
        self.fallback = Some(Fallback { positions, velocities, time: 0.0 });
    }

    /// The displayed pose: positions relative to the box, velocities.
    pub fn sample_vertices(&self) -> (Box<Grid>, Box<Grid>) {
        let rest = rest_grid();
        let zero: Box<Grid> = Box::new([Point::ZERO; VERTICES]);
        if !self.active {
            return (Box::new(rest), zero);
        }
        if let Some(fallback) = &self.fallback {
            let progress = (fallback.time / FALLBACK_LENGTH).clamp(0.0, 1.0);
            let progress_squared = progress * progress;
            let progress_cubed = progress_squared * progress;
            let mut positions = zero.clone();
            let mut velocities = zero.clone();
            for v in 0..VERTICES {
                let s = fallback.positions[v];
                let speed = fallback.velocities[v];
                let r = rest[v];
                let sp: Vec3 = [s.x as f64, s.y as f64, s.z as f64];
                let rp: Vec3 = [r.x as f64, r.y as f64, r.z as f64];
                let vlf = [speed.x as f64, speed.y as f64, speed.z as f64];
                let (position, velocity): (Vec3, Vec3) = if v < GRID {
                    let f = progress_squared * (3.0 - 2.0 * progress);
                    (
                        lerp3(sp, rp, f),
                        std::array::from_fn(|k| (rp[k] - sp[k]) * 6.0 * progress * (1.0 - progress) / FALLBACK_LENGTH),
                    )
                } else {
                    (
                        std::array::from_fn(|k| {
                            sp[k] * ((2.0 * progress_cubed) - (3.0 * progress_squared) + 1.0)
                                + vlf[k] * ((progress_cubed - (2.0 * progress_squared) + progress) * FALLBACK_LENGTH)
                                + rp[k] * ((-2.0 * progress_cubed) + (3.0 * progress_squared))
                        }),
                        std::array::from_fn(|k| {
                            sp[k] * (((6.0 * progress_squared) - (6.0 * progress)) / FALLBACK_LENGTH)
                                + vlf[k] * ((3.0 * progress_squared) - (4.0 * progress) + 1.0)
                                + rp[k] * (((-6.0 * progress_squared) + (6.0 * progress)) / FALLBACK_LENGTH)
                        }),
                    )
                };
                positions[v] = Point::new(position[0] as f32, position[1] as f32, position[2] as f32);
                velocities[v] = Point::new(
                    (velocity[0] + self.rigid_velocity[0]) as f32,
                    (velocity[1] + self.rigid_velocity[1]) as f32,
                    (velocity[2] + self.rigid_velocity[2]) as f32,
                );
            }
            return (positions, velocities);
        }
        let mut velocities = zero;
        for v in 0..VERTICES {
            let p = self.tick.velocities[v];
            let frame = self.tick.snapshot_rigid;
            velocities[v] = Point::new(
                p.x + (self.rigid_velocity[0] - frame[0]) as f32,
                p.y + (self.rigid_velocity[1] - frame[1]) as f32,
                p.z + (self.rigid_velocity[2] - frame[2]) as f32,
            );
        }
        (self.tick.positions.clone(), velocities)
    }

    /// True once the sheet has gone back to flat and the window can be
    /// shown again.
    pub fn finished(&self) -> bool {
        !self.active
    }
}

/// The projected sheet, ready for the GPU: `vertices` holds, per
/// vertex, x and y in sheet units (x in [-0.5, 0.5] across the window,
/// y from -0.5 at the rod to 0.5 at the hem) and a normal; every vertex
/// appears twice, front and back. `indices` are triangles back to front.
#[derive(Clone, Debug, PartialEq)]
pub struct Sheet {
    pub vertices: Vec<f32>,
    pub indices: Vec<u16>,
}

/// Perspective with the eye 3 sheet units in front, area-weighted
/// normals, and a back copy of every vertex so a fold shows its other
/// face (SheetFrame.cpp, `project_normalized_sheet`).
#[cfg(test)]
pub fn project(world: &Grid) -> Sheet {
    let mut sheet = Sheet { vertices: Vec::new(), indices: Vec::new() };
    project_into(world, &mut sheet);
    sheet
}

/// `project` into a reused sheet, so a frame allocates nothing.
pub fn project_into(world: &Grid, sheet: &mut Sheet) {
    // y down, rod at -0.5.
    let flipped: Grid = std::array::from_fn(|i| {
        let p = world[i];
        Point::new(p.x, -p.y - 0.5, p.z)
    });
    let mut normals = [Point::ZERO; VERTICES];
    let mut depths = [0f64; TRIANGLES];
    for (t, depth) in depths.iter_mut().enumerate() {
        let c = triangle_corners(t);
        let (a, b, c3) = (flipped[c[0]], flipped[c[1]], flipped[c[2]]);
        let normal = b.sub(a).cross(c3.sub(a));
        for &v in &c {
            normals[v] = normals[v].add(normal);
        }
        *depth = (a.z + b.z + c3.z) as f64 / 3.0;
    }
    let mut projected = [(0f32, 0f32); VERTICES];
    let mut vertices = std::mem::take(&mut sheet.vertices);
    vertices.clear();
    vertices.reserve(VERTICES * 10);
    for i in 0..VERTICES {
        let p = flipped[i];
        let d = (3.0 - p.z as f64).max(0.75);
        let (x, y) = ((p.x as f64 * 3.0 / d) as f32, (p.y as f64 * 3.0 / d) as f32);
        projected[i] = (x, y);
        let n = normals[i];
        vertices.extend_from_slice(&[x, y, n.x, n.y, n.z]);
    }
    for i in 0..VERTICES {
        let (x, y) = projected[i];
        let n = normals[i];
        vertices.extend_from_slice(&[x, y, -n.x, -n.y, -n.z]);
    }
    // Back to front by mean depth, the triangle index as tie-break:
    // one u64 key per triangle (an orderable float), then a plain sort.
    let key = |t: usize| {
        let bits = (depths[t] as f32).to_bits();
        let ordered = (bits ^ 0x8000_0000).wrapping_sub(bits >> 31) as u64;
        (ordered << 16) | t as u64
    };
    let mut order: Vec<u64> = (0..TRIANGLES).map(key).collect();
    order.sort_unstable();
    let back_facing = |c: &[usize; 3]| -> bool {
        let (a, b, c3) = (projected[c[0]], projected[c[1]], projected[c[2]]);
        (b.0 - a.0) * (c3.1 - a.1) - (b.1 - a.1) * (c3.0 - a.0) < 0.0
    };
    let mut indices = std::mem::take(&mut sheet.indices);
    indices.clear();
    indices.reserve(TRIANGLES * 3);
    for key in order {
        let corners = triangle_corners((key & 0xffff) as usize);
        let offset = if back_facing(&corners) { VERTICES as u16 } else { 0 };
        for v in corners {
            indices.push(v as u16 + offset);
        }
    }
    sheet.vertices = vertices;
    sheet.indices = indices;
}

#[cfg(test)]
mod tests {
    use super::*;
    use solver::{index, CELLS};

    const WINDOW: WinBox = WinBox { x: 100.0, y: 50.0, w: 1000.0, h: 700.0 };

    fn motion_at(pose: &Grid, row: usize, box_: WinBox) -> f64 {
        let mut sum = 0.0;
        for column in 0..GRID {
            let v = pose[index(column, row)];
            let dx = (v.x as f64 - (column as f64 / CELLS as f64 - 0.5)) * box_.w;
            let dy = (v.y as f64 + (row as f64 / CELLS as f64)) * box_.h;
            let dz2 = v.z as f64 * v.z as f64 * box_.w * box_.h;
            sum += dx * dx + dy * dy + dz2;
        }
        (sum / GRID as f64).sqrt()
    }

    /// hyprimate's `curtain_rod_movement`: the rod stays the rod in
    /// every direction, and the hem lags more than the quarter row.
    #[test]
    fn the_rod_stays_the_rod() {
        for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
            let mut params = MovementParams::default();
            params.variation = 0.0;
            let mut cloth = DragCloth::begin(params, 7, WINDOW);
            let mut box_ = WINDOW;
            for _ in 0..24 {
                box_.x += 4.0 * dx;
                box_.y += 4.0 * dy;
                cloth.update_movement(box_);
                assert!(cloth.advance(STEP));
            }
            let (pose, _) = cloth.sample_vertices();
            let mut previous_x = f64::NEG_INFINITY;
            for column in 0..GRID {
                let v = pose[index(column, 0)];
                assert!(v.x >= -0.50001 && v.x <= 0.50001, "rod x {v:?}");
                assert!(v.x as f64 >= previous_x, "rod is ordered");
                assert!(v.y.abs() < 1e-5 && v.z.abs() < 1e-5, "rod is flat: {v:?}");
                previous_x = v.x as f64;
            }
            if dx != 0.0 {
                assert!(
                    motion_at(&pose, CELLS, box_) > motion_at(&pose, CELLS / 4, box_) + 1.0,
                    "hem {:?} vs quarter {:?}",
                    motion_at(&pose, CELLS, box_),
                    motion_at(&pose, CELLS / 4, box_)
                );
            }
        }
    }

    /// At rest the sheet returns to flat and the move ends: 0.5 s of
    /// quiet, then 0.18 s back to flat.
    #[test]
    fn it_settles_and_ends() {
        let mut params = MovementParams::default();
        params.variation = 0.0;
        let mut cloth = DragCloth::begin(params, 1, WINDOW);
        let mut box_ = WINDOW;
        for _ in 0..24 {
            box_.x += 4.0;
            cloth.update_movement(box_);
            cloth.advance(STEP);
        }
        let (moved, _) = cloth.sample_vertices();
        assert!(moved.iter().any(|p| p.z > 0.001), "a drag lifts the cloth");
        let mut frames = 0;
        while cloth.advance(1.0 / 60.0) {
            frames += 1;
            assert!(frames < 60, "the move never ended");
        }
        // (0.5 + 0.18) s at 60 Hz is 40.8 frames.
        assert!((39..=43).contains(&frames), "ended after {frames} frames");
        assert!(cloth.finished());
    }

    /// A frame gap longer than a stall ends the move at once.
    #[test]
    fn a_stall_ends_it() {
        let mut cloth = DragCloth::begin(MovementParams::default(), 1, WINDOW);
        assert!(!cloth.advance(0.3));
        assert!(cloth.finished());
    }

    /// The projected sheet: a flat sheet projects to itself, front
    /// side out, with 6272 triangles.
    #[test]
    fn a_flat_sheet_projects_flat() {
        let sheet = project(&rest_grid());
        assert_eq!(sheet.indices.len(), TRIANGLES * 3);
        for v in 0..VERTICES {
            let (x, y) = (sheet.vertices[v * 5], sheet.vertices[v * 5 + 1]);
            let (column, row) = (v % GRID, v / GRID);
            assert!((x - (column as f32 / CELLS as f32 - 0.5)).abs() < 1e-6);
            assert!((y - (row as f32 / CELLS as f32 - 0.5)).abs() < 1e-6);
            assert!(sheet.indices.iter().all(|&i| (i as usize) < 2 * VERTICES));
        }
        // The mesh's winding reads as back-facing on screen, so a flat
        // sheet draws its flipped copy — the one whose normal faces the
        // viewer — and is unlit.
        assert!(sheet.indices.iter().all(|&i| (i as usize) >= VERTICES), "a flat sheet is all one side");
        for v in VERTICES..2 * VERTICES {
            // A vertex's normal is the summed area of its triangles, in
            // sheet units: positive z for the copy that faces the viewer.
            assert!(sheet.vertices[v * 5 + 4] > 0.0, "normal faces the viewer");
        }
    }

    /// hyprimate's `deformation_stays_finite_with_bounded_stretch`.
    #[test]
    fn a_kick_stays_finite_and_bounded() {
        let mut rest = rest_grid();
        for row in 0..GRID {
            for column in 0..GRID {
                rest[index(column, row)] = Point::new(
                    column as f32 / CELLS as f32 - 0.5,
                    0.5 - row as f32 / CELLS as f32,
                    0.0,
                );
            }
        }
        let start = rest;
        let mut w = [1f32; VERTICES];
        for column in 0..GRID {
            w[index(column, 0)] = 0.0;
        }
        let velocity = {
            let mut v = [Point::ZERO; VERTICES];
            v[index(GRID / 2, GRID / 2)].z = 1.0;
            v
        };
        let mut solver = solver::Solver::new(&rest, &start, &velocity, &w);
        let settings = solver::StepSettings { gravity: -1.5, damping: 0.25, speed_cap: 3.0 };
        for _ in 0..120 {
            solver.step(&settings);
        }
        let mut maximum_edge_ratio = 0f32;
        for row in 0..GRID {
            for column in 0..GRID {
                let v = index(column, row);
                assert!(solver.positions[v].is_finite() && solver.velocities[v].is_finite());
                for (c2, r2) in [(column + 1, row), (column, row + 1)] {
                    if c2 < GRID && r2 < GRID {
                        let o = index(c2, r2);
                        let d = solver.positions[o].sub(solver.positions[v]).length_squared().sqrt();
                        let rd = rest[o].sub(rest[v]).length_squared().sqrt();
                        maximum_edge_ratio = maximum_edge_ratio.max(d / rd);
                    }
                }
            }
        }
        assert!(maximum_edge_ratio < 2.0, "max stretch {maximum_edge_ratio}");
        assert!(solver.positions[index(GRID / 2, GRID / 2)].z.abs() < 0.75);
    }

    /// hyprimate's `a_rigid_fold_relaxes_from_bending`: a right-angle
    /// fold keeps every length; only the hinges have anything to say.
    #[test]
    fn a_fold_relaxes() {
        let mut rest = rest_grid();
        for row in 0..GRID {
            for column in 0..GRID {
                rest[index(column, row)] = Point::new(
                    column as f32 / CELLS as f32 - 0.5,
                    0.5 - row as f32 / CELLS as f32,
                    0.0,
                );
            }
        }
        let mut positions = rest;
        for row in GRID / 2 + 1..GRID {
            for column in 0..GRID {
                let v = index(column, row);
                positions[v] = Point::new(positions[v].x, 0.0, -positions[v].y);
            }
        }
        let w = [1f32; VERTICES];
        let mut solver = solver::Solver::new(&rest, &positions, &[Point::ZERO; VERTICES], &w);
        solver.step(&solver::StepSettings::default());
        let fold = index(GRID / 2, GRID / 2);
        assert!(solver.positions[fold].sub(positions[fold]).length_squared() > 1e-8);
    }

    fn worst_between(a: &Grid, b: &Grid) -> f32 {
        (0..VERTICES)
            .map(|v| a[v].sub(b[v]))
            .map(|d| d.x.abs().max(d.y.abs()).max(d.z.abs()))
            .fold(0.0, f32::max)
    }

    /// The eight-wide passes and the scalar ones agree, to the float:
    /// each pass once, from the same non-trivial state.
    #[test]
    fn the_simd_passes_match_the_scalar_ones() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let mut params = MovementParams::default();
        params.variation = 0.0;
        let mut warm = DragCloth::begin(params, 3, WINDOW);
        warm.stepper.as_mut().expect("stepper").force_scalar(true);
        let mut box_ = WINDOW;
        for frame in 0..30 {
            box_.x += 9.0 * (frame as f64 / 6.0).sin().cos();
            box_.y += 5.0 * (frame as f64 / 5.0).cos();
            warm.update_movement(box_);
            warm.advance(1.0 / 120.0);
        }
        let source = warm.stepper.as_ref().expect("stepper");
        let (edges, edge_ends, hinges, hinge_ends, _) = source.constraints();
        let masses = stepper::curtain_inverse_masses();

        let start = *source.positions();
        let mut scalar_hinges = start;
        for hinge in hinges {
            solver::hinge_scalar(&mut scalar_hinges, &masses, hinge);
        }
        let mut wide_hinges = start;
        simd::hinges(&mut wide_hinges, &masses, hinges, hinge_ends);
        let hinges_worst = worst_between(&scalar_hinges, &wide_hinges);

        let mut scalar_edges = start;
        for edge in edges {
            solver::edge_scalar(&mut scalar_edges, &masses, edge);
        }
        let mut wide_edges = start;
        simd::edges(&mut wide_edges, &masses, edges, edge_ends);
        let edges_worst = worst_between(&scalar_edges, &wide_edges);
        assert!(hinges_worst < 1e-6, "hinges diverged by {hinges_worst}");
        assert!(edges_worst < 1e-6, "edges diverged by {edges_worst}");
    }

    /// Whole ticks agree for a while: a run on either pass stays close.
    #[test]
    fn a_run_on_either_pass_stays_close() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let mut params = MovementParams::default();
        params.variation = 0.0;
        let run = |scalar: bool| {
            let mut cloth = DragCloth::begin(params, 3, WINDOW);
            cloth.stepper.as_mut().expect("stepper").force_scalar(scalar);
            let mut box_ = WINDOW;
            for frame in 0..12 {
                box_.x += 9.0 * (frame as f64 / 6.0).sin().cos();
                box_.y += 5.0 * (frame as f64 / 5.0).cos();
                cloth.update_movement(box_);
                cloth.advance(1.0 / 120.0);
            }
            cloth.sample_vertices().0
        };
        let worst = worst_between(&run(false), &run(true));
        assert!(worst < 1e-4, "twelve ticks diverged by {worst}");
    }

    /// How long a tick takes; `cargo test -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn tick_cost() {
        let mut cloth = DragCloth::begin(MovementParams::default(), 3, WINDOW);
        let mut box_ = WINDOW;
        let start = std::time::Instant::now();
        let frames = 120;
        for frame in 0..frames {
            box_.x += 6.0 * (frame as f64 / 7.0).cos();
            box_.y += 4.0 * (frame as f64 / 9.0).sin();
            cloth.update_movement(box_);
            cloth.advance(1.0 / 60.0);
            let _ = project(&cloth.sample_vertices().0);
        }
        let per_frame = start.elapsed() / frames;
        eprintln!("drag cloth: {per_frame:?} per 60 Hz frame (two ticks + projection)");
    }
}

#[cfg(test)]
mod scratch5 {
    use super::*;
    #[test]
    #[ignore]
    fn pass_cost() {
        let mut params = MovementParams::default();
        params.variation = 0.0;
        let mut warm = DragCloth::begin(params, 3, WinBox { x: 100.0, y: 50.0, w: 1000.0, h: 700.0 });
        let mut box_ = WinBox { x: 100.0, y: 50.0, w: 1000.0, h: 700.0 };
        for frame in 0..30 {
            box_.x += 9.0 * (frame as f64 / 6.0).sin().cos();
            warm.update_movement(box_);
            warm.advance(STEP);
        }
        let source = warm.stepper.as_ref().unwrap();
        let (edges, edge_ends, hinges, hinge_ends, ropes) = source.constraints();
        let masses = stepper::curtain_inverse_masses();
        let start = *source.positions();
        let n = 200;
        let mut p = start;
        let t0 = std::time::Instant::now();
        for _ in 0..n { simd::hinges(&mut p, &masses, hinges, hinge_ends); }
        let th = t0.elapsed() / n;
        let t1 = std::time::Instant::now();
        for _ in 0..n { simd::edges(&mut p, &masses, edges, edge_ends); }
        let te = t1.elapsed() / n;
        let t2 = std::time::Instant::now();
        let sheet = project(&start);
        let tp = t2.elapsed();
        eprintln!("per substep: hinges {th:?} ({}), edges {te:?} ({}), ropes {ropes}; projection {tp:?}", hinges.len(), edges.len());
        // scalar for comparison
        let mut q = start;
        let t3 = std::time::Instant::now();
        for _ in 0..20 { for h in hinges { solver::hinge_scalar(&mut q, &masses, h); } }
        let ths = t3.elapsed() / 20;
        let t4 = std::time::Instant::now();
        for _ in 0..20 { for e in edges { solver::edge_scalar(&mut q, &masses, e); } }
        let tes = t4.elapsed() / 20;
        eprintln!("scalar per substep: hinges {ths:?}, edges {tes:?}");
    }
}
