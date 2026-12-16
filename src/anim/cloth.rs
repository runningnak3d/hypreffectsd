// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Cloth simulation for the genie close: the captured window becomes a
//! sheet of fabric that the drain portal sucks into the vortex.
//!
//! Verlet integration over a point grid (one point per mesh corner),
//! structural spring constraints, three forces:
//! - a vortex field around the drain (radial pull + tangential swirl),
//!   ramping in with the storm's form phase,
//! - light gravity (the cloth sags before the vortex dominates),
//! - a swallow wave: late in the animation the absorb radius expands
//!   until the portal has swallowed the whole sheet.
//!
//! Points inside the absorb radius spiral into the portal mouth and
//! fade (`w` → 1). The render side reads `pts` as `array<ClothPoint>`
//! in the vertex stage; the cloth IS the window.


#[derive(Debug, Clone)]
pub struct ClothSim {
    /// Per-point state streamed to the GPU: x, y (screen px), z, absorb.
    pub pts: Vec<[f32; 4]>,
    /// Verlet previous positions (x, y).
    prev: Vec<[f32; 2]>,
    /// Structural constraints: (a, b, rest length).
    constraints: Vec<(u32, u32, f32)>,
    /// Window rect in buffer px (the cloth's rest shape).
    rect: [f32; 4],
    /// Drain mouth center (buffer px).
    drain: [f32; 2],
    /// Mouth radius (the portal's swallow throat).
    mouth_r: f32,
    /// Absorb radius: points closer than this are being swallowed.
    absorb_r: f32,
    /// Swirl direction (+1 / -1).
    dir: f32,
}

impl ClothSim {
    pub fn new(rect: [f32; 4], drain: [f32; 2], mouth_r: f32) -> Self {
        let cols = 29; // 28 cols + 1 — matches the genie grid mesh
        let rows = 21;
        let mut pts = Vec::with_capacity(cols * rows);
        for j in 0..rows {
            for i in 0..cols {
                let u = i as f32 / (cols as f32 - 1.0);
                let v = j as f32 / (rows as f32 - 1.0);
                pts.push([
                    rect[0] + u * rect[2],
                    rect[1] + v * rect[3],
                    0.0,
                    0.0,
                ]);
            }
        }
        let prev = pts.iter().map(|p| [p[0], p[1]]).collect();

        // Structural constraints: right + down neighbors.
        let mut constraints = Vec::with_capacity(cols * rows * 2);
        for j in 0..rows {
            for i in 0..cols {
                let a = (j * cols + i) as u32;
                if i + 1 < cols {
                    let b = a + 1;
                    let d = dist(pts[a as usize], pts[b as usize]);
                    constraints.push((a, b, d));
                }
                if j + 1 < rows {
                    let b = a + cols as u32;
                    let d = dist(pts[a as usize], pts[b as usize]);
                    constraints.push((a, b, d));
                }
            }
        }

        let mut sim = Self {
            pts,
            prev,
            constraints,
            rect,
            drain,
            mouth_r,
            absorb_r: mouth_r * 0.55,
            dir: 1.0,
        };
        sim.flutter(4.0);
        sim
    }

    /// Kick every point with a small random velocity — the cloth
    /// flutters from frame one instead of sitting motionless until the
    /// vortex grabs it.
    pub fn flutter(&mut self, amp: f32) {
        let mut seed: u64 = 0xa11ce_0dd;
        for i in 0..self.prev.len() {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let r1 = ((seed >> 11) % (1 << 20)) as f32 / (1 << 20) as f32 - 0.5;
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let r2 = ((seed >> 11) % (1 << 20)) as f32 / (1 << 20) as f32 - 0.5;
            self.prev[i][0] -= r1 * 2.0 * amp;
            self.prev[i][1] -= r2 * 2.0 * amp;
        }
    }

    /// Advance the sim by `dt` (already clamped by the caller).
    pub fn step(&mut self, dt: f32, progress: f32) {
        // Vortex ramps in with the form phase; the swallow wave expands
        // through the final quarter so the whole sheet ends absorbed.
        let strength = ramp(progress, 0.0, 0.12) * 5200.0;
        self.absorb_r = self.mouth_r * 0.55
            + ramp(progress, 0.62, 0.95) * self.rect_diag() * 1.2;
        let dt2 = dt * dt;
        let n = self.pts.len();

        for i in 0..n {
            let p = self.pts[i];
            if p[3] >= 1.0 {
                // Fully absorbed: orbit the throat.
                let ang = (i as f32 * 0.61) + self.t_phase() * 9.0;
                let r = self.mouth_r * 0.12;
                self.pts[i] = [
                    self.drain[0] + ang.cos() * r,
                    self.drain[1] + ang.sin() * r * 0.5,
                    0.0,
                    1.0,
                ];
                self.prev[i] = [self.pts[i][0], self.pts[i][1]];
                continue;
            }
            let dx = self.drain[0] - p[0];
            let dy = self.drain[1] - p[1];
            let dist = (dx * dx + dy * dy).sqrt().max(1.0);
            let (ux, uy) = (dx / dist, dy / dist);

            // Radial suction (stronger close in) + tangential swirl.
            let pull = strength * (900.0 / dist.max(90.0));
            let swirl = pull * 0.75 * self.dir;
            let ax = ux * pull - uy * swirl + 0.0;
            let ay = uy * pull + ux * swirl + 320.0; // cloth weight

            let px = self.prev[i][0];
            let py = self.prev[i][1];
            let mut nx = p[0] + (p[0] - px) * 0.985 + ax * dt2;
            let mut ny = p[1] + (p[1] - py) * 0.985 + ay * dt2;

            // Absorption: inside the throat the point spirals in and
            // its absorb factor ramps — the fragment fades it out.
            if dist < self.absorb_r {
                let rate = (dt * 5.0).min(1.0);
                let w = (p[3] + rate).min(1.0);
                let pull_in = 1.0 - rate * 0.55;
                nx = self.drain[0] + (nx - self.drain[0]) * pull_in;
                ny = self.drain[1] + (ny - self.drain[1]) * pull_in;
                self.pts[i][3] = w;
            }

            // Clamp per-step travel for stability.
            let dxs = nx - p[0];
            let dys = ny - p[1];
            let travel = (dxs * dxs + dys * dys).sqrt();
            let max_step = 60.0 * dt * 60.0;
            if travel > max_step {
                let k = max_step / travel;
                nx = p[0] + dxs * k;
                ny = p[1] + dys * k;
            }

            self.prev[i] = [p[0], p[1]];
            self.pts[i][0] = nx;
            self.pts[i][1] = ny;
        }

        // Structural constraints keep the sheet coherent while the
        // vortex drags it; absorbed points act as anchored pins that
        // drag their neighbors into the throat.
        for _ in 0..3 {
            for &(a, b, rest) in &self.constraints {
                let (ia, ib) = (a as usize, b as usize);
                let wa = self.pts[ia][3];
                let wb = self.pts[ib][3];
                let dx = self.pts[ib][0] - self.pts[ia][0];
                let dy = self.pts[ib][1] - self.pts[ia][1];
                let d = (dx * dx + dy * dy).sqrt().max(0.0001);
                let diff = (d - rest) / d * 0.5;
                if wa < 1.0 {
                    let k = if wb >= 1.0 { 1.0 } else { 0.5 };
                    self.pts[ia][0] += dx * diff * k;
                    self.pts[ia][1] += dy * diff * k;
                }
                if wb < 1.0 {
                    let k = if wa >= 1.0 { 1.0 } else { 0.5 };
                    self.pts[ib][0] -= dx * diff * k;
                    self.pts[ib][1] -= dy * diff * k;
                }
            }
        }

        // End-of-life guarantee: in the last stretch, swallow everything
        // regardless of distance.
        if progress > 0.8 {
            let rate = (dt * 6.0).min(1.0);
            for i in 0..n {
                self.pts[i][3] = (self.pts[i][3] + rate * ramp(progress, 0.8, 1.0)).min(1.0);
            }
        }
    }

    fn rect_diag(&self) -> f32 {
        let (w, h) = (self.rect[2] as f64, self.rect[3] as f64);
        ((w * w + h * h).sqrt()) as f32
    }

    fn t_phase(&self) -> f32 {
        // Cheap standing-in for sim time; monotonic per point via its
        // index keeps absorbed orbits spread.
        0.0
    }
}

fn dist(a: [f32; 4], b: [f32; 4]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    (dx * dx + dy * dy).sqrt()
}

/// 0 before `a`, smoothstep to 1 at `b`.
fn ramp(x: f32, a: f32, b: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
