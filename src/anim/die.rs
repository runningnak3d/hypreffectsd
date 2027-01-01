// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The solids behind the cube. Brian's model, from the first request
//! to the last: "a cube can hold 6 workspaces or an octagon hold 8" —
//! the *sides* are the workspaces. Seven workspaces are "a true
//! septagon": seven sides, each a workspace exactly. (Two readings of
//! "dice" put every workspace on a different-shaped face of a solid —
//! a tetrahedron, a pyramid — and for seven that made a five-sided
//! drum wearing a heptagon's job. Out.)
//!
//! So: an N-gon drum for N workspaces, its N side faces each the
//! screen's own shape, exactly, so that when a side is front at the
//! camera distance `apothem + FOCAL` it *is* the screen, pixel for
//! pixel — the flat state the cube enters from and leaves to. The
//! drum's ends are the solid's own: the shader draws them from the
//! sides' corners, in the die's colour, and no workspace is on them.
//! Six workspaces are the cube he named: four sides, and the fifth
//! and sixth on its top and bottom — a square cap holding a wide
//! screen, which the shader stretches to fill while the cube is up and
//! relaxes to the screen as it lands. Two are a card.
//!
//! A solid is given by its vertices alone. Its faces are the planes
//! through three of them that every other vertex lies behind — true
//! of a face of any convex solid, and of nothing else — with their
//! vertices ordered around the outward normal. The faces are listed
//! around from the front, then the top, then the bottom, so the first
//! face of every die is front and upright at the identity.

use std::f32::consts::{PI, TAU};

use crate::gpu::CUBE_MAX_FACES;

/// The most vertices a face's outline has: a drum's sides are quads,
/// and a dodecagonal drum's ends would have twelve.
pub const MAX_VERTICES: usize = 10;

type V3 = [f32; 3];

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale(a: V3, s: f32) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn length(a: V3) -> f32 {
    dot(a, a).sqrt()
}

fn normalize(a: V3) -> V3 {
    let l = length(a);
    if l < 1e-9 {
        return [0.0; 3];
    }
    scale(a, 1.0 / l)
}

/// A rotation, as a quaternion: the solid's orientation, and the
/// shortest turns between its faces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    pub v: [f32; 3],
    pub w: f32,
}

impl Quat {
    pub const IDENTITY: Quat = Quat { v: [0.0; 3], w: 1.0 };

    pub fn from_axis_angle(axis: V3, rad: f32) -> Quat {
        let (s, c) = (rad * 0.5).sin_cos();
        Quat { v: [axis[0] * s, axis[1] * s, axis[2] * s], w: c }
    }

    /// This rotation, then `b`: `b` applied to what this one produced.
    pub fn then(self, b: Quat) -> Quat {
        Quat {
            v: add(add(scale(self.v, b.w), scale(b.v, self.w)), cross(b.v, self.v)),
            w: b.w * self.w - dot(b.v, self.v),
        }
    }

    pub fn conj(self) -> Quat {
        Quat { v: [-self.v[0], -self.v[1], -self.v[2]], w: self.w }
    }

    pub fn dot(a: Quat, b: Quat) -> f32 {
        a.w * b.w + dot(a.v, b.v)
    }

    /// Where `p` lands under this rotation.
    pub fn rotate(self, p: V3) -> V3 {
        let t = scale(cross(self.v, p), 2.0);
        add(add(p, scale(t, self.w)), cross(self.v, t))
    }

    /// How far this rotation turns, radians.
    pub fn angle(self) -> f32 {
        2.0 * self.w.abs().clamp(0.0, 1.0).acos()
    }

    pub fn normalized(self) -> Quat {
        let l = (self.w * self.w + dot(self.v, self.v)).sqrt();
        if l < 1e-9 {
            return Quat::IDENTITY;
        }
        Quat { v: scale(self.v, 1.0 / l), w: self.w / l }
    }

    /// The rotation with rows `x`, `y`, `z`: it takes the first to the
    /// screen's right, the second to its up, the third to the viewer.
    pub fn from_axes(x: V3, y: V3, z: V3) -> Quat {
        let m = [x, y, z];
        let tr = m[0][0] + m[1][1] + m[2][2];
        let q = if tr > 0.0 {
            let s = (tr + 1.0).sqrt() * 2.0;
            Quat {
                w: 0.25 * s,
                v: [(m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s],
            }
        } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
            let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
            Quat {
                w: (m[2][1] - m[1][2]) / s,
                v: [0.25 * s, (m[0][1] + m[1][0]) / s, (m[0][2] + m[2][0]) / s],
            }
        } else if m[1][1] > m[2][2] {
            let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
            Quat {
                w: (m[0][2] - m[2][0]) / s,
                v: [(m[0][1] + m[1][0]) / s, 0.25 * s, (m[1][2] + m[2][1]) / s],
            }
        } else {
            let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
            Quat {
                w: (m[1][0] - m[0][1]) / s,
                v: [(m[0][2] + m[2][0]) / s, (m[1][2] + m[2][1]) / s, 0.25 * s],
            }
        };
        q.normalized()
    }

    /// The shortest way from `a` to `b`, `t` of the way along.
    pub fn slerp(a: Quat, b: Quat, t: f32) -> Quat {
        let mut b = b;
        let mut cos = Quat::dot(a, b);
        if cos < 0.0 {
            // The other spelling of the same rotation.
            b = Quat { v: [-b.v[0], -b.v[1], -b.v[2]], w: -b.w };
            cos = -cos;
        }
        if cos > 0.9995 {
            return Quat { v: add(a.v, scale(sub(b.v, a.v), t)), w: a.w + (b.w - a.w) * t }.normalized();
        }
        let theta = cos.clamp(-1.0, 1.0).acos();
        let (s, _) = theta.sin_cos();
        let (sa, sb) = (((1.0 - t) * theta).sin() / s, (t * theta).sin() / s);
        Quat { v: add(scale(a.v, sa), scale(b.v, sb)), w: a.w * sa + b.w * sb }.normalized()
    }
}

/// One face of a die.
#[derive(Clone, Debug, PartialEq)]
pub struct DieFace {
    /// The outline, body coordinates: convex, counter-clockwise seen
    /// from outside, in the plane `normal · p = apothem`.
    pub outline: Vec<V3>,
    /// The workspace's image: its centre, and its half-axes — `up` a
    /// unit long (the screen's half-height), `right` the aspect long.
    pub centre: V3,
    pub right: V3,
    pub up: V3,
    /// Outward, unit.
    pub normal: V3,
    /// From the solid's centre to the face's plane.
    pub apothem: f32,
    /// The rotation that puts this face front, its image upright.
    pub rest: Quat,
}

impl DieFace {
    /// A point on this face: in its plane, and inside its outline (or
    /// on it, within a hair).
    pub fn contains(&self, p: V3) -> bool {
        inside(&self.outline, p, self.normal, 1e-4)
    }

    /// The point at `x` across the image and `y` up it (-1..1 inside).
    #[cfg(test)]
    pub fn image_point(&self, x: f32, y: f32) -> V3 {
        add(self.centre, add(scale(self.right, x), scale(self.up, y)))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Die {
    pub kind: &'static str,
    /// The workspace faces, around from the front — and for the cube,
    /// its top and bottom after them.
    pub faces: Vec<DieFace>,
    /// A drum: the solid has plain ends that are no face here. The
    /// shader draws them from the sides' corners (`count.y`).
    pub ends: bool,
}

/// What the N-gon drum is called, by its sides.
fn drum(sides: usize) -> &'static str {
    match sides {
        3 => "triangular drum",
        4 => "square drum",
        5 => "pentagonal drum",
        7 => "heptagonal drum",
        8 => "octagonal drum",
        9 => "nonagonal drum",
        10 => "decagonal drum",
        11 => "hendecagonal drum",
        _ => "dodecagonal drum",
    }
}

/// The die for `workspaces` workspaces: an N-gon drum whose sides they
/// are, in ring order — except that six are the cube, its top and
/// bottom carrying the fifth and sixth.
pub fn die_for(workspaces: usize, aspect: f32) -> Die {
    if workspaces == 2 {
        return Die { kind: "card", faces: card(aspect), ends: false };
    }
    // The cube is a four-sided drum that keeps its ends as faces.
    let (kind, sides, cube) = if workspaces == 6 {
        ("cube", 4, true)
    } else {
        (drum(workspaces), workspaces.clamp(3, CUBE_MAX_FACES), false)
    };
    let vertices = prism(sides, aspect);
    // The solid's centre is its vertices' mean, and the origin.
    let centre = scale(vertices.iter().copied().fold([0.0; 3], add), 1.0 / vertices.len() as f32);
    let vertices: Vec<V3> = vertices.iter().map(|p| sub(*p, centre)).collect();
    let mut faces = hull_faces(&vertices);
    faces.sort_by(|a, b| {
        let (ka, kb) = (order_key(a.0), order_key(b.0));
        ka.0.cmp(&kb.0).then_with(|| ka.1.total_cmp(&kb.1)).then_with(|| ka.2.total_cmp(&kb.2))
    });
    // A drum keeps its sides; the ends belong to the solid alone.
    if !cube {
        faces.truncate(sides);
    }
    // How much room each face has at this size; then one scale for the
    // solid, so the tightest face's rectangle is the screen's. (A
    // drum's sides have exactly the screen's shape and none to spare,
    // so a drum is never scaled; the cube's sides hold it to the same.)
    let tight = faces.iter().map(|(n, poly)| room(poly, *n, aspect)).fold(f32::MAX, f32::min);
    let s = 1.0 / tight.max(1e-6);
    Die {
        kind,
        ends: !cube,
        faces: faces
            .into_iter()
            .map(|(normal, poly)| {
                let poly: Vec<V3> = poly.iter().map(|p| scale(*p, s)).collect();
                let apothem = dot(normal, poly[0]);
                // Upright on the face: as much of the solid's own up as
                // the face has; on a horizontal face, its top edge away
                // from where the viewer rolls in.
                let (up, right) = axes(normal);
                DieFace {
                    outline: poly,
                    centre: scale(normal, apothem),
                    right: scale(right, aspect),
                    up,
                    normal,
                    apothem,
                    rest: Quat::from_axes(right, up, normal),
                }
            })
            .collect(),
    }
}

// ---- the solids, as vertices ---------------------------------------------

/// Two faces back to back: the one solid with no inside, so its faces
/// are written out rather than found.
fn card(aspect: f32) -> Vec<DieFace> {
    let outline = vec![[-aspect, -1.0, 0.0], [aspect, -1.0, 0.0], [aspect, 1.0, 0.0], [-aspect, 1.0, 0.0]];
    let (front, back) = ([0.0, 0.0, 1.0], [0.0, 0.0, -1.0]);
    [(front, outline.clone()), (back, outline.into_iter().rev().collect())]
        .into_iter()
        .map(|(normal, outline)| {
            let (up, right) = axes(normal);
            DieFace {
                outline,
                centre: [0.0; 3],
                right: scale(right, aspect),
                up,
                normal,
                apothem: 0.0,
                rest: Quat::from_axes(right, up, normal),
            }
        })
        .collect()
}

/// A right prism of `m` sides, a half-height tall, its side faces the
/// screen's shape: each `2 · aspect` wide, so that a side front-on at
/// `apothem + FOCAL` is the screen. The ring is turned half a side so
/// that side `k` is centred on `k · step`, the first facing front.
fn prism(m: usize, aspect: f32) -> Vec<V3> {
    let radius = aspect / (PI / m as f32).sin();
    let step = TAU / m as f32;
    let mut v = Vec::new();
    for y in [1.0, -1.0] {
        for j in 0..m {
            let a = (j as f32 + 0.5) * step;
            v.push([radius * a.sin(), y, radius * a.cos()]);
        }
    }
    v
}

// ---- from vertices to faces ----------------------------------------------

/// The faces of the convex solid the vertices enclose: `(outward
/// normal, outline)` — the outline counter-clockwise seen from outside.
fn hull_faces(vertices: &[V3]) -> Vec<(V3, Vec<V3>)> {
    let n = vertices.len();
    let reach = vertices.iter().map(|v| length(*v)).fold(0.0, f32::max);
    let eps = 1e-4 * reach.max(1.0);
    let mut found: Vec<(V3, f32, Vec<usize>)> = Vec::new();
    for i in 0..n {
        for j in i + 1..n {
            for k in j + 1..n {
                let (a, b, c) = (vertices[i], vertices[j], vertices[k]);
                let edge = cross(sub(b, a), sub(c, a));
                if length(edge) < eps * reach {
                    continue;
                }
                let mut normal = normalize(edge);
                let mut d = dot(normal, a);
                // A plane through the centre is a diagonal, not a
                // face: the centre is inside.
                if d.abs() < eps {
                    continue;
                }
                if d < 0.0 {
                    normal = scale(normal, -1.0);
                    d = -d;
                }
                // Every vertex on it or behind it.
                if vertices.iter().any(|v| dot(normal, *v) > d + eps) {
                    continue;
                }
                if found.iter().any(|(m, dd, _)| dot(*m, normal) > 1.0 - 1e-4 && (*dd - d).abs() < eps) {
                    continue;
                }
                let group: Vec<usize> = (0..n).filter(|&v| (dot(normal, vertices[v]) - d).abs() < eps).collect();
                found.push((normal, d, group));
            }
        }
    }
    found
        .into_iter()
        .map(|(normal, d, group)| {
            let (up, right) = axes(normal);
            let foot = scale(normal, d);
            let mut around: Vec<(f32, V3)> = group
                .into_iter()
                .map(|v| {
                    let p = sub(vertices[v], foot);
                    (dot(p, up).atan2(dot(p, right)), vertices[v])
                })
                .collect();
            around.sort_by(|a, b| a.0.total_cmp(&b.0));
            (normal, around.into_iter().map(|(_, p)| p).collect())
        })
        .collect()
}

/// Sides first, around from the front; then the top; then the bottom.
fn order_key(normal: V3) -> (u8, f32, f32) {
    let rank = if normal[1].abs() < 0.5 {
        0
    } else if normal[1] > 0.0 {
        1
    } else {
        2
    };
    (rank, -normal[1], normal[0].atan2(normal[2]).rem_euclid(TAU))
}

/// The image's axes on a face: upright is as much of the solid's own
/// up as the face has, and on a horizontal face it is with the top
/// edge away from where the viewer rolls in; right is upright across
/// the normal.
fn axes(normal: V3) -> (V3, V3) {
    let up = if normal[1].abs() < 0.99 {
        normalize(sub([0.0, 1.0, 0.0], scale(normal, normal[1])))
    } else {
        normalize(cross(normal, [1.0, 0.0, 0.0]))
    };
    (up, cross(up, normal))
}

/// The largest screen-shaped rectangle centred on the face's foot that
/// the outline holds: its half-height.
fn room(poly: &[V3], normal: V3, aspect: f32) -> f32 {
    let foot = scale(normal, dot(normal, poly[0]));
    let (up, right) = axes(normal);
    // Strictly inside: a corner set on an edge by tolerance would
    // make every face's image overflow by that much once scaled.
    let fits = |k: f32| {
        [-1.0, 1.0].iter().all(|sx| {
            [-1.0, 1.0].iter().all(|sy| {
                inside(poly, add(foot, add(scale(right, sx * aspect * k), scale(up, sy * k))), normal, 0.0)
            })
        })
    };
    let (mut lo, mut hi) = (0.0, poly.iter().map(|p| length(sub(*p, foot))).fold(0.0, f32::max));
    for _ in 0..60 {
        let mid = 0.5 * (lo + hi);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// A point inside a convex, counter-clockwise (from outside) outline.
/// `tolerance` is relative to each edge's length: 0 to demand it
/// strictly inside, a little to accept a point set on the outline —
/// which stays set whatever the solid is scaled to.
fn inside(poly: &[V3], p: V3, normal: V3, tolerance: f32) -> bool {
    poly.iter().enumerate().all(|(i, a)| {
        let b = poly[(i + 1) % poly.len()];
        let edge = sub(b, *a);
        dot(cross(edge, sub(p, *a)), normal) >= -tolerance * length(edge)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f32, b: f32, what: &str) {
        assert!((a - b).abs() < 2e-3, "{what}: {a} vs {b}");
    }

    fn v_near(a: V3, b: V3, what: &str) {
        for i in 0..3 {
            assert!((a[i] - b[i]).abs() < 2e-3, "{what}[{i}]: {a:?} vs {b:?}");
        }
    }

    #[test]
    fn every_count_is_its_die() {
        // "A cube can hold 6 workspaces or an octagon hold 8": the sides
        // are the workspaces. (His, 2027-01-01: "that still isn't a true
        // septagon" — of a five-sided drum with windows on its ends.)
        let kinds: Vec<&str> = (2..=12).map(|n| die_for(n, 1.6).kind).collect();
        assert_eq!(
            kinds,
            [
                "card",
                "triangular drum",
                "square drum",
                "pentagonal drum",
                "cube",
                "heptagonal drum",
                "octagonal drum",
                "nonagonal drum",
                "decagonal drum",
                "hendecagonal drum",
                "dodecagonal drum"
            ]
        );
        for n in 2..=12 {
            let d = die_for(n, 1.6);
            // One entry a workspace, however many faces the solid has.
            assert_eq!(d.faces.len(), n, "{n} workspaces");
            assert_eq!(d.ends, n != 2 && n != 6, "{n}: only a drum's ends are the solid's own");
            assert!(d.faces.iter().all(|f| f.outline.len() <= MAX_VERTICES), "{n}: the block can hold every outline");
        }
    }

    #[test]
    fn a_drums_sides_are_exactly_the_screen() {
        // No margins, nothing to morph: each side's outline is the
        // image's four corners.
        for n in [3usize, 4, 5, 7, 8, 12] {
            let d = die_for(n, 1.6);
            for (i, f) in d.faces.iter().enumerate() {
                assert_eq!(f.outline.len(), 4, "{n}/{i} is a quad");
                for sx in [-1.0, 1.0] {
                    for sy in [-1.0, 1.0] {
                        let c = add(f.centre, add(scale(f.right, sx), scale(f.up, sy)));
                        assert!(f.outline.iter().any(|v| length(sub(*v, c)) < 1e-3), "{n}/{i}: image corner {c:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_sides_are_in_ring_order_from_the_front_and_the_cube_keeps_its_ends() {
        let d = die_for(7, 1.6);
        let step = TAU / 7.0;
        for (k, f) in d.faces.iter().enumerate() {
            near(f.normal[1], 0.0, "a drum's faces are all sides");
            near(f.normal[0].atan2(f.normal[2]).rem_euclid(TAU), (k as f32 * step).rem_euclid(TAU), "side k faces k · step");
            near(f.apothem, 1.6 / (step * 0.5).tan(), "a regular heptagon's apothem");
        }
        let c = die_for(6, 1.6);
        v_near(c.faces[4].normal, [0.0, 1.0, 0.0], "the cube's fifth is the top");
        v_near(c.faces[5].normal, [0.0, -1.0, 0.0], "its sixth the bottom");
        assert!(!c.ends, "and those are its ends, carried as faces");
    }

    #[test]
    fn a_drums_neighbours_are_a_side_apart() {
        let d = die_for(7, 1.6);
        let step = TAU / 7.0;
        near(d.faces[0].rest.conj().then(d.faces[1].rest).angle(), step, "side to side");
        near(d.faces[0].rest.conj().then(d.faces[6].rest).angle(), step, "and round the ring the other way");
        near(d.faces[0].rest.conj().then(d.faces[3].rest).angle(), 3.0 * step, "three on");
    }

    #[test]
    fn the_quaternion_is_a_rotation() {
        let q = Quat::from_axis_angle([0.0, 1.0, 0.0], PI / 2.0);
        v_near(q.rotate([1.0, 0.0, 0.0]), [0.0, 0.0, -1.0], "a quarter turn about up takes right to the back");
        v_near(q.rotate([0.0, 0.0, 1.0]), [1.0, 0.0, 0.0], "and the front to the right");
        near(q.angle(), PI / 2.0, "its angle");
        v_near(q.conj().rotate(q.rotate([0.3, -0.7, 1.1])), [0.3, -0.7, 1.1], "and back");
        // Rows to axes — every branch of the conversion.
        let r = Quat::from_axes([0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]);
        v_near(r.rotate([0.0, 0.0, -1.0]), [1.0, 0.0, 0.0], "the first row to the screen's right");
        v_near(r.rotate([1.0, 0.0, 0.0]), [0.0, 0.0, 1.0], "the third to the viewer");
        for axis in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] {
            for rad in [0.3, 1.9, 3.0] {
                let a = Quat::from_axis_angle(axis, rad);
                // Its matrix: where each axis lands.
                let m = [a.rotate([1.0, 0.0, 0.0]), a.rotate([0.0, 1.0, 0.0]), a.rotate([0.0, 0.0, 1.0])];
                // Rows of the matrix are the images... transpose: the
                // rotation with rows x,y,z takes x to the first axis.
                let back = Quat::from_axes([m[0][0], m[1][0], m[2][0]], [m[0][1], m[1][1], m[2][1]], [m[0][2], m[1][2], m[2][2]]);
                for p in [[0.2, 0.5, -0.9], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]] {
                    v_near(back.rotate(p), a.rotate(p), "from the matrix, back to the rotation");
                }
            }
        }
        // Composition, and the shortest way.
        let a = Quat::from_axis_angle([1.0, 0.0, 0.0], 0.4);
        let b = Quat::from_axis_angle([0.0, 0.0, 1.0], 1.3);
        v_near(a.then(b).rotate([0.2, 0.5, -0.9]), b.rotate(a.rotate([0.2, 0.5, -0.9])), "then");
        near(Quat::slerp(Quat::IDENTITY, b, 0.5).angle(), 0.65, "half-way is half the turn");
        let flipped = Quat { v: [-b.v[0], -b.v[1], -b.v[2]], w: -b.w };
        v_near(Quat::slerp(Quat::IDENTITY, flipped, 1.0).rotate([1.0, 0.0, 0.0]), b.rotate([1.0, 0.0, 0.0]), "the other sign of the same rotation, all the way");
    }

    fn dice() -> Vec<(usize, Die)> {
        (2..=12).map(|n| (n, die_for(n, 1.6))).collect()
    }

    #[test]
    fn every_face_is_the_screen_when_it_is_front() {
        for (n, die) in dice() {
            for (i, f) in die.faces.iter().enumerate() {
                let what = format!("{n}/{i}");
                near(length(f.up), 1.0, &format!("{what}: the image's half-height"));
                near(length(f.right), 1.6, &format!("{what}: and half-width, the aspect"));
                near(dot(f.up, f.right), 0.0, &format!("{what}: square"));
                near(dot(f.normal, f.up), 0.0, &format!("{what}: the normal off up"));
                near(dot(f.normal, f.right), 0.0, &format!("{what}: and off right"));
                near(length(f.normal), 1.0, &format!("{what}: unit"));
                // Its rest rotation takes the image to the screen.
                v_near(f.rest.rotate(f.centre), [0.0, 0.0, f.apothem], &format!("{what}: the centre front"));
                v_near(f.rest.rotate(f.right), [1.6, 0.0, 0.0], &format!("{what}: right to the right"));
                v_near(f.rest.rotate(f.up), [0.0, 1.0, 0.0], &format!("{what}: up up"));
                v_near(f.rest.rotate(f.normal), [0.0, 0.0, 1.0], &format!("{what}: facing the viewer"));
                // The outline is in the face's plane, and holds the image.
                assert!(f.outline.len() >= 3, "{what}: an outline");
                for v in &f.outline {
                    near(dot(f.normal, *v), f.apothem, &format!("{what}: the outline's plane"));
                }
                for sx in [-1.0, 1.0] {
                    for sy in [-1.0, 1.0] {
                        let corner = add(f.centre, add(scale(f.right, sx), scale(f.up, sy)));
                        assert!(inside(&f.outline, corner, f.normal, 1e-4), "{what}: the image's corner {corner:?} is on the face");
                    }
                }
                // Convex, and wound as promised: its own middle is
                // inside it.
                let middle = scale(f.outline.iter().copied().fold([0.0; 3], add), 1.0 / f.outline.len() as f32);
                assert!(inside(&f.outline, middle, f.normal, 1e-4), "{what}: wound from outside");
                assert!(f.apothem > 0.0 || n == 2, "{what}: the centre is inside the solid");
            }
        }
    }

    #[test]
    fn the_tightest_face_just_holds_its_image() {
        // The solid is scaled until the face with the least room holds
        // the screen: on that face an image corner lies on the outline.
        for (n, die) in dice() {
            let on_outline = |f: &DieFace| {
                [-1.0, 1.0].iter().any(|sx| {
                    [-1.0, 1.0].iter().any(|sy| {
                        let c = add(f.centre, add(scale(f.right, *sx), scale(f.up, *sy)));
                        f.outline.iter().enumerate().any(|(i, a)| {
                            let b = f.outline[(i + 1) % f.outline.len()];
                            length(cross(sub(b, *a), sub(c, *a))) < 1e-2 && dot(sub(c, *a), sub(c, b)) < 1e-3
                        })
                    })
                })
            };
            assert!(die.faces.iter().any(on_outline), "{n}: no face is tight — the solid is bigger than it needs to be");
        }
    }

    #[test]
    fn the_cubes_sides_are_nothing_but_screen() {
        // The cube he already had: four sides exactly the screen, the
        // caps the square footprint with the band across its middle.
        let die = die_for(6, 1.6);
        for i in 0..4 {
            let f = &die.faces[i];
            assert_eq!(f.outline.len(), 4, "side {i} is a quad");
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let c = add(f.centre, add(scale(f.right, sx), scale(f.up, sy)));
                assert!(f.outline.iter().any(|v| length(sub(*v, c)) < 1e-4), "side {i}'s corner {c:?}");
            }
            near(f.apothem, 1.6, "the cube's half-depth");
        }
        near(die.faces[0].normal[2], 1.0, "the first side faces the viewer");
        near(die.faces[4].apothem, 1.0, "a half-height to the top");
        v_near(die.faces[4].normal, [0.0, 1.0, 0.0], "the fifth face is the top");
        v_near(die.faces[4].up, [0.0, 0.0, -1.0], "its image with the top edge at the back");
        v_near(die.faces[5].normal, [0.0, -1.0, 0.0], "the sixth the bottom");
        v_near(die.faces[5].up, [0.0, 0.0, 1.0], "its image with the top edge at the front");
        near(length(sub(die.faces[4].outline[0], die.faces[4].outline[2])), 3.2 * 2.0f32.sqrt(), "the cap is the square footprint");
    }

    #[test]
    fn a_face_is_a_quarter_turn_from_its_neighbour_on_a_cube() {
        let die = die_for(6, 1.6);
        near(die.faces[0].rest.conj().then(die.faces[1].rest).angle(), PI / 2.0, "side to side");
        near(die.faces[0].rest.conj().then(die.faces[4].rest).angle(), PI / 2.0, "a side to the top");
        near(die.faces[0].rest.conj().then(die.faces[3].rest).angle(), PI / 2.0, "and to the other side: the short way");
        near(die.faces[0].rest.conj().then(die.faces[2].rest).angle(), PI, "and across, half a turn");
        let card = die_for(2, 1.6);
        near(card.faces[0].rest.conj().then(card.faces[1].rest).angle(), PI, "a card flips");
    }
}
