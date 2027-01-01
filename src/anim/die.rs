// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The solids behind the cube: dice. Brian's model, verbatim
//! (2027-01-01): "By pentagon, I mean like a 5 sided dice, or 4 or 6,
//! etc." — one workspace to a face, and the hand turns any face to the
//! front, top and bottom included. A prism could not: its ends were
//! the solid's, not workspaces, and "we lost the ability to move from
//! face to face."
//!
//! Each face carries its workspace full-size, in the middle: a
//! rectangle of the screen's shape, centred where the perpendicular
//! from the solid's centre meets the face — so that when the face is
//! front the rectangle *is* the screen, pixel for pixel, at the camera
//! distance `apothem + FOCAL`. The rest of the face is the die's
//! colour. The solid is scaled until the tightest face holds its
//! rectangle; the others have more room than they need.
//!
//! By count: two a card; three and four a tetrahedron (three with a
//! dark base — no solid has three faces); five a square pyramid; six
//! the cube; seven, nine, ten and eleven prisms of five, seven, eight
//! and nine sides, their ends faces too; eight an octahedron; twelve a
//! dodecahedron. The dice that exist are the dice.
//!
//! A solid is given by its vertices alone. Its faces are the planes
//! through three of them that every other vertex lies behind — true
//! of a face of any convex solid, and of nothing else — with their
//! vertices ordered around the outward normal. The faces are listed
//! sides first (around, from the front), then the top, then the
//! bottom, so the first face of every die is front and upright at the
//! identity, and the last is the one pointing most down.

use std::f32::consts::{PI, TAU};

/// The most vertices a face's outline has: a nonagon's ends have nine,
/// and none of the solids here goes further.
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
    pub faces: Vec<DieFace>,
}

/// The die for `workspaces` workspaces. Its first `workspaces` faces
/// carry them, in ring order; a fourth face on three workspaces is the
/// tetrahedron's dark base.
pub fn die_for(workspaces: usize, aspect: f32) -> Die {
    // Three workspaces are a tetrahedron with a dark base: no solid
    // has three faces.
    let dark = usize::from(workspaces == 3);
    let (kind, vertices) = match workspaces + dark {
        2 => return Die { kind: "card", faces: card(aspect) },
        3 | 4 => ("tetrahedron", tetrahedron()),
        5 => ("square pyramid", pyramid(4)),
        6 => ("cube", prism(4, aspect)),
        7 => ("pentagonal prism", prism(5, aspect)),
        8 => ("octahedron", octahedron()),
        9 => ("heptagonal prism", prism(7, aspect)),
        10 => ("octagonal prism", prism(8, aspect)),
        11 => ("nonagonal prism", prism(9, aspect)),
        _ => ("dodecahedron", dodecahedron()),
    };
    // The solid's centre is its vertices' mean, and the origin.
    let centre = scale(vertices.iter().copied().fold([0.0; 3], add), 1.0 / vertices.len() as f32);
    let vertices: Vec<V3> = vertices.iter().map(|p| sub(*p, centre)).collect();
    let mut faces = hull_faces(&vertices);
    faces.sort_by(|a, b| {
        let (ka, kb) = (order_key(a.0), order_key(b.0));
        ka.0.cmp(&kb.0).then_with(|| ka.1.total_cmp(&kb.1)).then_with(|| ka.2.total_cmp(&kb.2))
    });
    // How much room each face has at this size; then one scale for the
    // solid, so the tightest face's rectangle is the screen's.
    let tight = faces.iter().map(|(n, poly)| room(poly, *n, aspect)).fold(f32::MAX, f32::min);
    let s = 1.0 / tight.max(1e-6);
    Die {
        kind,
        faces: faces
            .into_iter()
            .map(|(normal, poly)| {
                let poly: Vec<V3> = poly.iter().map(|p| scale(*p, s)).collect();
                let apothem = dot(normal, poly[0]);
                let (up, right) = axes(normal);
                DieFace {
                    centre: scale(normal, apothem),
                    right: scale(right, aspect),
                    up,
                    outline: poly,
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
            DieFace { outline, centre: [0.0; 3], right: scale(right, aspect), up, normal, apothem: 0.0, rest: Quat::from_axes(right, up, normal) }
        })
        .collect()
}

fn tetrahedron() -> Vec<V3> {
    [[1.0, 1.0, 1.0], [1.0, -1.0, -1.0], [-1.0, 1.0, -1.0], [-1.0, -1.0, 1.0]].into_iter().map(|p| scale(p, 2.0)).collect()
}

fn octahedron() -> Vec<V3> {
    [[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, -1.0]]
        .into_iter()
        .map(|p| scale(p, 2.5))
        .collect()
}

fn dodecahedron() -> Vec<V3> {
    let phi = (1.0 + 5.0f32.sqrt()) / 2.0;
    let mut v: Vec<V3> = Vec::new();
    for a in [-1.0, 1.0] {
        for b in [-1.0, 1.0] {
            for c in [-1.0, 1.0] {
                v.push([a, b, c]);
            }
            v.push([0.0, a / phi, b * phi]);
            v.push([a / phi, b * phi, 0.0]);
            v.push([a * phi, 0.0, b / phi]);
        }
    }
    v
}

/// A pyramid of `m` sides, standing on its base; the side faces are
/// about the screen's shape at the nominal size.
fn pyramid(m: usize) -> Vec<V3> {
    let (base, height) = (3.2, 3.0);
    let radius = base / (2.0 * (PI / m as f32).sin());
    let step = TAU / m as f32;
    let mut v = vec![[0.0, height, 0.0]];
    for j in 0..m {
        let a = (j as f32 + 0.5) * step;
        v.push([radius * a.sin(), 0.0, radius * a.cos()]);
    }
    v
}

/// A right prism of `m` sides, its side faces the screen's shape.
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
    fn every_count_has_its_die() {
        let kinds: Vec<&str> = dice()
            .iter()
            .map(|(n, d)| {
                assert_eq!(d.faces.len(), if *n == 3 { 4 } else { *n }, "{n} workspaces");
                assert!(d.faces.iter().all(|f| f.outline.len() <= MAX_VERTICES), "{n}: the block can hold every outline");
                d.kind
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "card",
                "tetrahedron",
                "tetrahedron",
                "square pyramid",
                "cube",
                "pentagonal prism",
                "octahedron",
                "heptagonal prism",
                "octagonal prism",
                "nonagonal prism",
                "dodecahedron"
            ]
        );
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
    fn the_last_face_is_the_one_pointing_most_down() {
        // Three workspaces: the tetrahedron's base, dark, is last.
        for n in [3, 5, 7, 10] {
            let die = die_for(n, 1.6);
            let last = die.faces.last().expect("faces").normal[1];
            assert!(die.faces.iter().all(|f| f.normal[1] >= last - 1e-5), "{n}: the most-down face is last");
            if n >= 5 {
                near(last, -1.0, &format!("{n}: it is the base"));
            }
        }
        let die = die_for(7, 1.6);
        for k in 0..5 {
            let a = die.faces[k].normal;
            near(a[0].atan2(a[2]).rem_euclid(TAU), k as f32 * TAU / 5.0, "the sides in ring order, from the front");
        }
    }

    #[test]
    fn the_dice_are_regular_and_the_rest_are_not() {
        // (The "cube" is a box — 3.2 by 3.2 by 2, so that its sides
        // are the screen exactly: its caps are nearer the centre.)
        for n in [4, 8, 12] {
            let die = die_for(n, 1.6);
            let a = die.faces[0].apothem;
            assert!(die.faces.iter().all(|f| (f.apothem - a).abs() < 1e-4), "{n}: every face as far from the centre");
            let outline = die.faces[0].outline.len();
            assert!(die.faces.iter().all(|f| f.outline.len() == outline), "{n}: every face the same polygon");
        }
        let pyramid = die_for(5, 1.6);
        assert!(pyramid.faces[4].apothem < pyramid.faces[0].apothem, "the pyramid's base is nearer the centre than its sides");
        let drum = die_for(7, 1.6);
        assert!(drum.faces[5].apothem < drum.faces[0].apothem, "a prism's ends are nearer than its sides");
    }

    #[test]
    fn a_face_is_a_quarter_turn_from_its_neighbour_on_a_cube() {
        let die = die_for(6, 1.6);
        near(die.faces[0].rest.conj().then(die.faces[1].rest).angle(), PI / 2.0, "side to side");
        near(die.faces[0].rest.conj().then(die.faces[4].rest).angle(), PI / 2.0, "a side to the top");
        near(die.faces[0].rest.conj().then(die.faces[3].rest).angle(), PI / 2.0, "and to the other side: the short way");
        near(die.faces[0].rest.conj().then(die.faces[2].rest).angle(), PI, "and across, half a turn");
        let tet = die_for(4, 1.6);
        // The turn about their common edge: the supplement of the
        // tetrahedron's dihedral angle.
        near(tet.faces[0].rest.conj().then(tet.faces[3].rest).angle(), 2.0 * (1.0f32 / 3.0f32.sqrt()).acos(), "a tetrahedron's side to its base");
        let card = die_for(2, 1.6);
        near(card.faces[0].rest.conj().then(card.faces[1].rest).angle(), PI, "a card flips");
    }

    #[test]
    fn the_tetrahedrons_image_is_a_window_in_a_triangle() {
        // A triangle is narrow at its top: the image covers less of a
        // tetrahedron's face than a square's, and the face is big.
        let die = die_for(4, 1.6);
        let f = &die.faces[0];
        assert_eq!(f.outline.len(), 3);
        let side = length(sub(f.outline[0], f.outline[1]));
        assert!(side > 5.0 && side < 8.0, "the face's side {side}: scaled so the rectangle fits");
        let area = 0.25 * side * side * 3.0f32.sqrt();
        assert!(3.2 * 2.0 / area < 0.5, "the image is under half the face");
    }
}
