// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: Apache-2.0
//
// The cloth solver, ported from hyprimate (JustinBacher/hyprimate,
// Apache-2.0): `src/window/cloth/ClothSolver.cpp`, `ClothSolver.hpp`,
// `ClothCommon.hpp` and the mesh topology of
// `src/window/shared/SheetFrame.{hpp,cpp}`. Changes here: Rust; the
// hinge and stretch passes run eight-wide on AVX2 (`simd.rs`; the
// scalar passes below are the reference and the fallback); and no
// obstacle or backing contact — a dragged window never collides with
// anything, so the contact code did not come along.

//! One sheet of cloth: a 57×57 point grid (hyprimate's resolution),
//! solved at 120 Hz in eight XPBD substeps. Every pass keeps
//! hyprimate's constraint order, so the folds fall where its do.

use std::collections::BinaryHeap;
use std::cmp::Reverse;
use std::sync::OnceLock;

use super::simd;

pub const CELLS: usize = 56;
pub const GRID: usize = CELLS + 1;
pub const VERTICES: usize = GRID * GRID;
pub const TRIANGLES: usize = CELLS * CELLS * 2;
const SUBSTEPS: usize = 8;
/// One solver tick, in seconds.
pub const TICK: f32 = 1.0 / 120.0;
const DT: f32 = TICK / SUBSTEPS as f32;
const INV_STEP_SQ: f32 = 1.0 / (DT * DT);
pub(super) const EDGE_ALPHA: f32 = 4e-6 * INV_STEP_SQ;
pub(super) const BEND_ALPHA: f32 = 1.2 * INV_STEP_SQ;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Point {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

pub type Grid = [Point; VERTICES];

impl Point {
    pub const ZERO: Point = Point { x: 0.0, y: 0.0, z: 0.0 };

    #[inline(always)]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Point { x, y, z }
    }
    #[inline(always)]
    pub fn add(self, o: Self) -> Self {
        Point::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
    #[inline(always)]
    pub fn sub(self, o: Self) -> Self {
        Point::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
    #[inline(always)]
    pub fn scale(self, s: f32) -> Self {
        Point::new(self.x * s, self.y * s, self.z * s)
    }
    #[inline(always)]
    pub fn div(self, s: f32) -> Self {
        Point::new(self.x / s, self.y / s, self.z / s)
    }
    #[inline(always)]
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    #[inline(always)]
    pub fn cross(self, o: Self) -> Self {
        Point::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }
    #[inline(always)]
    pub fn length_squared(self) -> f32 {
        self.dot(self)
    }
    #[cfg(test)]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

/// A vertex of the sheet, in the solver's units (x in window widths,
/// y in window heights, z towards the viewer).
#[inline(always)]
pub const fn index(column: usize, row: usize) -> usize {
    row * GRID + column
}

/// The resting sheet: x in [-0.5, 0.5] around the window's centre,
/// y from 0 at the top edge to -1 at the hem, z = 0.
pub fn rest_grid() -> Grid {
    let mut out = [Point::ZERO; VERTICES];
    for row in 0..GRID {
        for column in 0..GRID {
            out[index(column, row)] = Point::new(
                (column as f64 / CELLS as f64 - 0.5) as f32,
                (-(row as f64) / CELLS as f64) as f32,
                0.0,
            );
        }
    }
    out
}

/// Grid corners of triangle `t`: two per cell, the diagonal from a
/// cell's top-right corner to its bottom-left (SheetFrame.cpp).
pub fn triangle_corners(t: usize) -> [usize; 3] {
    let cell = t / 2;
    let col = cell % CELLS;
    let row = cell / CELLS;
    if t & 1 == 0 {
        [index(col, row), index(col, row + 1), index(col + 1, row)]
    } else {
        [index(col + 1, row), index(col, row + 1), index(col + 1, row + 1)]
    }
}

// -- angle ----------------------------------------------------------------

pub(super) const PI: f32 = std::f32::consts::PI;
const C3: f32 = 1.0 / 6.0;
const C5: f32 = 3.0 / 40.0;
const C7: f32 = 5.0 / 112.0;
const C9: f32 = 35.0 / 1152.0;
const C11: f32 = 63.0 / 2816.0;

/// acos(c) as 2·asin(sqrt((1 − |c|)/2)) by series, signed by which way
/// the two faces turn about `edge`.
#[inline(always)]
pub fn angle(edge: Point, left: Point, right: Point, product: f32) -> f32 {
    let cosine = left.dot(right) / product.sqrt();
    let abs_cosine = cosine.abs().min(1.0);
    let s = (1.0 - abs_cosine) * 0.5;
    let series = 1.0 + s * (C3 + s * (C5 + s * (C7 + s * (C9 + s * C11))));
    let magnitude = (2.0 * s.sqrt()) * series;
    let sign = if right.cross(left).dot(edge) < 0.0 { -1.0 } else { 1.0 };
    sign * if cosine < 0.0 { PI - magnitude } else { magnitude }
}

// -- constraints ------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct Edge {
    pub low: u16,
    pub high: u16,
    pub rest: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Hinge {
    pub low: u16,
    pub high: u16,
    pub left: u16,
    pub right: u16,
    pub rest: f32,
}

#[derive(Clone, Copy)]
struct Attachment {
    pin: u16,
    vertex: u16,
    range: f32,
}

#[derive(Clone, Copy, Default)]
pub struct StepSettings {
    /// Signed on Y; the rest sheet extends along negative Y.
    pub gravity: f32,
    /// Linear velocity damping per second.
    pub damping: f32,
    /// Dynamic vertex speed limit; zero disables.
    pub speed_cap: f32,
}

pub struct Solver {
    pub positions: Box<Grid>,
    pub velocities: Box<Grid>,
    previous: Box<Grid>,
    pub inverse_masses: Box<[f32; VERTICES]>,
    /// Exclusive ends of each conflict-free level, into `edges` /
    /// `hinges`; a level's constraints touch no common vertex.
    edge_ends: Vec<usize>,
    hinge_ends: Vec<usize>,
    edges: Vec<Edge>,
    hinges: Vec<Hinge>,
    attachments: Vec<Attachment>,
    /// Tests: the scalar passes even where the eight-wide ones would run.
    scalar: bool,
}

#[derive(Clone, Copy)]
struct HalfEdge {
    low: u16,
    high: u16,
    tip: u16,
}

/// Order constraints into conflict-free levels (hyprimate's
/// make_batches): every constraint lands after all earlier ones that
/// share a vertex with it; ties keep input order. Returns the
/// exclusive end of each level.
fn make_levels<T, const N: usize>(items: Vec<T>, vertices: impl Fn(&T) -> [u16; N]) -> (Vec<T>, Vec<usize>) {
    let mut next_level = [0usize; VERTICES];
    let mut levels = Vec::with_capacity(items.len());
    let mut counts: Vec<usize> = Vec::new();
    for item in &items {
        let vs = vertices(item);
        let mut level = 0;
        for &v in &vs {
            level = level.max(next_level[v as usize]);
        }
        for &v in &vs {
            next_level[v as usize] = level + 1;
        }
        if level == counts.len() {
            counts.push(1);
        } else {
            counts[level] += 1;
        }
        levels.push(level);
    }
    // The counts become write cursors at each level's start; after
    // placement each cursor sits at its level's exclusive end.
    let mut cursors = Vec::with_capacity(counts.len());
    let mut offset = 0;
    for count in &counts {
        cursors.push(offset);
        offset += count;
    }
    let mut placed: Vec<Option<T>> = (0..offset).map(|_| None).collect();
    for (item, level) in items.into_iter().zip(levels) {
        placed[cursors[level]] = Some(item);
        cursors[level] += 1;
    }
    (
        placed.into_iter().map(|s| s.expect("every constraint placed")).collect(),
        cursors,
    )
}

/// Every dynamic vertex is tied to its nearest pin by a rope of its
/// rest distance along the fabric (multi-source shortest paths over the
/// constraint edges): the cloth can fold and swing, never stretch past
/// its reach from the rod.
fn make_attachments(edges: &[Edge], w: &[f32; VERTICES]) -> Vec<Attachment> {
    let mut graph: Vec<Vec<(u16, f32)>> = vec![Vec::new(); VERTICES];
    for e in edges {
        graph[e.low as usize].push((e.high, e.rest));
        graph[e.high as usize].push((e.low, e.rest));
    }
    let mut pin = [0u16; VERTICES];
    let mut distance = [f32::INFINITY; VERTICES];
    let mut todo = BinaryHeap::new();
    for i in 0..VERTICES {
        if w[i] == 0.0 {
            pin[i] = i as u16;
            distance[i] = 0.0;
            todo.push(Reverse((0f32.to_bits(), i as u16)));
        }
    }
    while let Some(Reverse((bits, vertex))) = todo.pop() {
        let d = f32::from_bits(bits);
        if d != distance[vertex as usize] {
            continue;
        }
        for &(neighbor, length) in &graph[vertex as usize] {
            let through = d + length;
            if through < distance[neighbor as usize] {
                distance[neighbor as usize] = through;
                // Tied to the pin the path started from — not to the
                // vertex it arrived from. (The first version tied every
                // vertex to its predecessor: nothing was ever tied to
                // the rod, and a sheet at rest sagged under gravity.)
                pin[neighbor as usize] = pin[vertex as usize];
                todo.push(Reverse((through.to_bits(), neighbor)));
            }
        }
    }
    (0..VERTICES)
        .filter(|&i| w[i] != 0.0 && distance[i].is_finite())
        .map(|i| Attachment { pin: pin[i], vertex: i as u16, range: distance[i] })
        .collect()
}

/// The built constraints: edges and hinges in level order with each
/// level's exclusive end, then the ropes.
type Constraints = (Vec<Edge>, Vec<usize>, Vec<Hinge>, Vec<usize>, Vec<Attachment>);

fn build_constraints(rest: &Grid, w: &[f32; VERTICES]) -> Constraints {
    let mut half_edges: Vec<HalfEdge> = Vec::with_capacity(TRIANGLES * 3);
    for t in 0..TRIANGLES {
        let c = triangle_corners(t);
        let c = [c[0] as u16, c[1] as u16, c[2] as u16];
        for j in 0..3 {
            let a = c[j];
            let b = c[(j + 1) % 3];
            half_edges.push(HalfEdge { low: a.min(b), high: a.max(b), tip: c[(j + 2) % 3] });
        }
    }
    half_edges.sort_by_key(|h| (h.low, h.high));
    let rp = |i: u16| rest[i as usize];
    let mut edges: Vec<Edge> = Vec::with_capacity(CELLS * 4 + TRIANGLES * 3 / 2 + CELLS * CELLS);
    let mut hinges: Vec<Hinge> = Vec::new();
    let add_edge = |edges: &mut Vec<Edge>, a: u16, b: u16, length: f32| {
        if w[a as usize] > 0.0 || w[b as usize] > 0.0 {
            edges.push(Edge { low: a, high: b, rest: length });
        }
    };
    let mut i = 0;
    while i < half_edges.len() {
        let first = half_edges[i];
        i += 1;
        let origin = rp(first.low);
        let edge = rp(first.high).sub(origin);
        let length = edge.length_squared().sqrt();
        add_edge(&mut edges, first.low, first.high, length);
        if i == half_edges.len() || half_edges[i].low != first.low || half_edges[i].high != first.high {
            continue;
        }
        let second = half_edges[i];
        i += 1;
        let delta = (first.high - first.low) as usize;
        // Orient the hinge by vertex index, independent of sort ties.
        let left = first.tip.min(second.tip);
        let right = first.tip.max(second.tip);
        // A down-left cell diagonal is braced by the other one too.
        if delta == GRID - 1 {
            let d = rp(left).sub(rp(right));
            add_edge(&mut edges, left, right, d.length_squared().sqrt());
        }
        if w[left as usize] > 0.0 || w[right as usize] > 0.0 {
            let lv = rp(left).sub(origin);
            let rv = rp(right).sub(origin);
            let ln = lv.cross(lv.sub(edge));
            let rn = rv.sub(edge).cross(rv);
            let product = ln.length_squared() * rn.length_squared();
            let rest_angle = if product > 0.0 { angle(edge, ln, rn, product) } else { 0.0 };
            hinges.push(Hinge { low: first.low, high: first.high, left, right, rest: rest_angle });
        }
    }
    let attachments = make_attachments(&edges, w);
    // Define the serial order before leveling: the second diagonal
    // follows its cell.
    edges.sort_by_key(|e| {
        let other = (e.high - e.low) as usize == GRID + 1;
        let o = if other { 1 } else { 0 };
        (e.low + o, e.low + o, e.high - o, !other)
    });
    hinges.sort_by_key(|h| (h.low.min(h.high).min(h.left).min(h.right), h.low, h.high));
    let (edges, edge_ends) = make_levels(edges, |e: &Edge| [e.low, e.high]);
    let (hinges, hinge_ends) = make_levels(hinges, |h: &Hinge| [h.low, h.high, h.left, h.right]);
    (edges, edge_ends, hinges, hinge_ends, attachments)
}



fn avx2() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::arch::is_x86_feature_detected!("avx2"))
}

impl Solver {
    /// `rest` is the flat sheet; `start` and `velocity` the pose to
    /// continue from. A vertex with inverse mass 0 is pinned: it moves
    /// only with the velocity it is assigned.
    pub fn new(rest: &Grid, start: &Grid, velocity: &Grid, inverse_masses: &[f32; VERTICES]) -> Solver {
        let inverse_masses = Box::new(*inverse_masses);
        let (edges, edge_ends, hinges, hinge_ends, attachments) = build_constraints(rest, &inverse_masses);
        Solver {
            positions: Box::new(*start),
            velocities: Box::new(*velocity),
            previous: Box::new([Point::ZERO; VERTICES]),
            inverse_masses,
            edge_ends,
            hinge_ends,
            edges,
            hinges,
            attachments,
            scalar: false,
        }
    }

    /// Tests: a vertex's rope, if it has one.
    #[cfg(test)]
    pub(crate) fn rope(&self, vertex: usize) -> Option<(usize, f32)> {
        self.attachments.iter().find(|a| a.vertex as usize == vertex).map(|a| (a.pin as usize, a.range))
    }

    /// Tests: the constraint sets and their level ends.
    #[cfg(test)]
    pub(crate) fn constraints(&self) -> (&[Edge], &[usize], &[Hinge], &[usize], usize) {
        (&self.edges, &self.edge_ends, &self.hinges, &self.hinge_ends, self.attachments.len())
    }

    /// Run the scalar constraint passes regardless of the CPU (tests).
    #[cfg(test)]
    pub fn force_scalar(&mut self, on: bool) {
        self.scalar = on;
    }

    /// One tick: eight substeps of integrate, hinges, stretch, ropes.
    pub fn step(&mut self, settings: &StepSettings) {
        let damping = (1.0 - settings.damping * DT).max(0.0);
        let gravity = settings.gravity * DT;
        for _ in 0..SUBSTEPS {
            for i in 0..VERTICES {
                let w = self.inverse_masses[i];
                if w > 0.0 {
                    self.velocities[i].y += gravity;
                    self.velocities[i] = self.velocities[i].scale(damping);
                }
                self.previous[i] = self.positions[i];
                self.positions[i] = self.positions[i].add(self.velocities[i].scale(DT));
            }
            self.solve_hinges();
            self.solve_edges();
            self.solve_attachments();
            for i in 0..VERTICES {
                if self.inverse_masses[i] == 0.0 {
                    continue;
                }
                self.velocities[i] = self.positions[i].sub(self.previous[i]).div(DT);
            }
        }
        if settings.speed_cap > 0.0 {
            let cap_squared = settings.speed_cap * settings.speed_cap;
            for i in 0..VERTICES {
                if self.inverse_masses[i] > 0.0 {
                    let speed_squared = self.velocities[i].length_squared();
                    if speed_squared > cap_squared {
                        self.velocities[i] = self.velocities[i].scale((cap_squared / speed_squared).sqrt());
                    }
                }
            }
        }
    }

    /// Bending: one soft XPBD projection per hinge.
    fn solve_hinges(&mut self) {
        if avx2() && !self.scalar {
            simd::hinges(&mut self.positions, &self.inverse_masses, &self.hinges, &self.hinge_ends);
        } else {
            for i in 0..self.hinges.len() {
                let hinge = self.hinges[i];
                let w = *self.inverse_masses;
                hinge_scalar(&mut self.positions, &w, &hinge);
            }
        }
    }

    /// Stretch: every edge back to its rest length, nearly rigid.
    fn solve_edges(&mut self) {
        if avx2() && !self.scalar {
            simd::edges(&mut self.positions, &self.inverse_masses, &self.edges, &self.edge_ends);
        } else {
            for i in 0..self.edges.len() {
                let edge = self.edges[i];
                let w = *self.inverse_masses;
                edge_scalar(&mut self.positions, &w, &edge);
            }
        }
    }

    /// Ropes: a vertex never further from its pin than its rest reach.
    fn solve_attachments(&mut self) {
        let p = &mut self.positions;
        for rope in &self.attachments {
            let anchor = p[rope.pin as usize];
            let position = &mut p[rope.vertex as usize];
            let delta = position.sub(anchor);
            let squared = delta.length_squared();
            if squared > rope.range * rope.range {
                *position = anchor.add(delta.scale(rope.range).div(squared.sqrt()));
            }
        }
    }
}

/// One hinge, the scalar way (also each SIMD level's tail): the
/// dihedral angle's gradient, one soft XPBD projection.
pub(super) fn hinge_scalar(p: &mut Grid, w: &[f32; VERTICES], hinge: &Hinge) {
    let (low, high, left, right) = (hinge.low, hinge.high, hinge.left, hinge.right);
    let edge = p[high as usize].sub(p[low as usize]);
    let left_tip = p[left as usize].sub(p[high as usize]);
    let right_tip = p[right as usize].sub(p[high as usize]);
    let mut left_normal = p[left as usize].sub(p[low as usize]).cross(left_tip);
    let mut right_normal = right_tip.cross(p[right as usize].sub(p[low as usize]));
    let left_area = left_normal.length_squared();
    let right_area = right_normal.length_squared();
    let area_product = left_area * right_area;
    let length = edge.length_squared().sqrt();
    if length < 1e-6 || area_product < 1e-24 {
        return;
    }
    let mut bend = angle(edge, left_normal, right_normal, area_product) - hinge.rest;
    if bend > PI {
        bend -= 2.0 * PI;
    } else if bend < -PI {
        bend += 2.0 * PI;
    }
    if bend == 0.0 {
        return;
    }
    left_normal = left_normal.div(left_area);
    right_normal = right_normal.div(right_area);
    let left_grad = left_normal.scale(length);
    let right_grad = right_normal.scale(length);
    let low_grad = left_normal
        .scale(left_tip.dot(edge))
        .add(right_normal.scale(right_tip.dot(edge)))
        .div(length);
    let high_grad = Point::ZERO.sub(low_grad).sub(left_grad).sub(right_grad);
    let (wl, wh, wle, wr) = (
        w[low as usize],
        w[high as usize],
        w[left as usize],
        w[right as usize],
    );
    // One XPBD projection per substep: the multiplier always starts
    // at zero.
    let scale = -bend
        / (wl * low_grad.length_squared()
            + wh * high_grad.length_squared()
            + wle * left_grad.length_squared()
            + wr * right_grad.length_squared()
            + BEND_ALPHA);
    p[low as usize] = p[low as usize].add(low_grad.scale(scale * wl));
    p[high as usize] = p[high as usize].add(high_grad.scale(scale * wh));
    p[left as usize] = p[left as usize].add(left_grad.scale(scale * wle));
    p[right as usize] = p[right as usize].add(right_grad.scale(scale * wr));
}

/// One edge, the scalar way (also each SIMD level's tail).
pub(super) fn edge_scalar(p: &mut Grid, w: &[f32; VERTICES], edge: &Edge) {
    let (low, high) = (edge.low as usize, edge.high as usize);
    let delta = p[high].sub(p[low]);
    let length = delta.length_squared().sqrt();
    let denominator = length * (w[low] + w[high] + EDGE_ALPHA);
    if denominator >= 1e-12 {
        let correction = delta.scale(length - edge.rest).div(denominator);
        p[low] = p[low].add(correction.scale(w[low]));
        p[high] = p[high].sub(correction.scale(w[high]));
    }
}
