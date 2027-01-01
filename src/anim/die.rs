// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The solids behind the cube: the dice, a workspace to a face.
//!
//! Brian's, in order. "a cube can hold 6 workspaces or an octagon hold
//! 8"; "By pentagon, I mean like a 5 sided dice, or 4 or 6, etc.";
//! "that still isn't a true septagon. Can you create a true 3D object
//! with each of the workspaces on the faces (morphed to fit the
//! face)?"; of an N-sided drum, whose ends carried nothing: "it is
//! still just a carousel"; "we are down to just 3 for a true pyramid",
//! then four, "to make it easier"; and at last, whole: "I was thinking
//! if there were 6 windows open, each face would be the same (think
//! soccer ball)."
//!
//! So: the dice that exist, whose faces are identical — the d4, the d6,
//! the d8, the d10, the d12 — a workspace to a face. No solid has an
//! odd number of identical faces, so 3, 5, 7, 9 and 11 take the die
//! above them, and the faces left over are nobody's. Two are a card.
//! (Between came drums, every side the screen and nothing on the ends,
//! and pyramids, a differently shaped face apiece. The first sentence
//! he wrote was a die; the word "dice" was in the third.)
//!
//! What lets any face hold a screen is the morph (`DieFace::place` and
//! `body`, the shader's `image_place`): the image is stretched radially
//! out to the face's outline — along every ray from the image's
//! centre, the rectangle's edge is at one radius and the polygon's at
//! another — whole and uncropped, a pentagon costing what a triangle
//! does. "It is OK if the real screen doesn't fit", he said. The one
//! place it must fit is the instant the cube leaves the real screen and
//! lands on it: there the face's outline relaxes toward its image
//! rectangle (`DieFace::landing_outline`) until, flat, it is the
//! screen, pixel for pixel.
//!
//! A die is given by its vertices alone. Its faces are the planes
//! through three of them that every other vertex lies behind — true of
//! a face of any convex solid and of nothing else — with their vertices
//! ordered around the outward normal, and listed around from the front
//! (then the top, then the bottom): the first face of every die is
//! front and upright at the identity. Each face carries its workspace
//! as an image (`DieFace`). While the cube is up the camera sits over a
//! corner of the die (`Die::corner`), and a die is scaled until, seen
//! from there at the camera's nearest, it is whole in view (`fit`).

use std::f32::consts::{PI, TAU};

/// The screen's depth from the camera, in half-heights: where a die is
/// scaled to fit the view from.
use crate::anim::cube::FOCAL;


/// The most vertices a face's outline has: a dodecahedron's pentagon.
pub const MAX_VERTICES: usize = 8;

/// The most vertices a face is drawn with: its outline, and the image
/// rectangle's four corners inserted while the cube lands on it.
pub const MAX_DRAWN_VERTICES: usize = MAX_VERTICES + 4;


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

/// A face of the solid.
#[derive(Clone, Debug, PartialEq)]
pub struct DieFace {
    /// The outline, body coordinates: convex, counter-clockwise seen
    /// from outside, in the plane `normal · p = apothem`.
    pub outline: Vec<V3>,
    /// The image: its centre, and its half-axes — `up` a unit long
    /// (the screen's half-height), `right` the aspect long. The image
    /// is stretched radially out to the outline from here.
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
    #[cfg(test)]
    pub fn contains(&self, p: V3) -> bool {
        inside(&self.outline, p, self.normal, 1e-4)
    }

    /// Where a point of the face is in the image — the face as drawn,
    /// with the outline `outline`: `x` across, `y` up, -1..1 inside.
    /// What the shader's fragment finds; the inverse of [`Self::body`].
    pub fn place(&self, p: V3, outline: &[V3]) -> V2 {
        let at = self.local(p);
        scale2(at, rect_radius(at) / polygon_radius(outline, self, at).max(1e-6))
    }

    /// The body point of a place in the image, the image being morphed
    /// to fit `outline`: a place on the image's edge is the point of
    /// the outline on its ray from the centre. (The shader does this
    /// itself; the tests ask for it.)
    #[cfg(test)]
    pub fn body(&self, at: V2, outline: &[V3]) -> V3 {
        self.to_body(scale2(at, polygon_radius(outline, self, at) / rect_radius(at)))
    }

    /// The point at `x` across the image and `y` up it, on the face as
    /// it is.
    #[cfg(test)]
    pub fn image_point(&self, x: f32, y: f32) -> V3 {
        self.body([x, y], &self.outline)
    }

    /// The outline as the cube draws this face while it leaves from it
    /// or lands on it (`morph`: 0 the face, 1 flat). Every point of
    /// the outline slides out along its ray from the image's centre
    /// toward the image rectangle's edge, and the rectangle's corners
    /// are inserted where their rays cross the outline — so that flat,
    /// the outline is the image rectangle: the screen, pixel for
    /// pixel, from whatever the face is. (The cube leaves from the
    /// real screen and lands on it; a face that did not become the
    /// screen would flash.) The face stays in its plane, in front of
    /// every other, and is drawn last: it swells over its neighbours,
    /// which do not move.
    pub fn landing_outline(&self, morph: f32) -> Vec<V3> {
        if morph <= 0.0 {
            return self.outline.clone();
        }
        let n = self.outline.len();
        const CORNERS: [V2; 4] = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
        let mut drawn = Vec::with_capacity(n + CORNERS.len());
        for i in 0..n {
            let (a, b) = (self.local(self.outline[i]), self.local(self.outline[(i + 1) % n]));
            drawn.push(self.slid(self.outline[i], morph));
            // The corners whose rays from the centre cross this edge,
            // in order along it: a point of the edge, sliding to its
            // corner.
            let mut crossing: Vec<(f32, V2)> = CORNERS
                .iter()
                .filter_map(|c| edge_param(a, b, *c).filter(|s| 1e-3 < *s && *s < 1.0 - 1e-3).map(|s| (s, *c)))
                .collect();
            crossing.sort_by(|x, y| x.0.total_cmp(&y.0));
            for (_, c) in crossing {
                let on_outline = scale2(c, polygon_radius(&self.outline, self, c));
                drawn.push(self.slid(self.to_body(on_outline), morph));
            }
        }
        drawn
    }

    /// A point of the face's plane, `morph` of the way from where it
    /// is to the image rectangle's edge along its ray from the centre.
    fn slid(&self, p: V3, morph: f32) -> V3 {
        let at = self.local(p);
        let edge = self.to_body(scale2(at, rect_radius(at)));
        add(scale(p, 1.0 - morph), scale(edge, morph))
    }

    /// A body point of the face in the image's units: across by the
    /// half-width, up by the half-height.
    fn local(&self, p: V3) -> V2 {
        let d = sub(p, self.centre);
        [dot(d, normalize(self.right)) / length(self.right), dot(d, normalize(self.up))]
    }

    /// The body point of a place in the image's units.
    fn to_body(&self, at: V2) -> V3 {
        let (r, u) = (normalize(self.right), normalize(self.up));
        add(self.centre, add(scale(r, at[0] * length(self.right)), scale(u, at[1])))
    }
}

/// Where the ray from the origin through `c` meets the edge from `a`
/// to `b`: its fraction along the edge, if it does, ahead of the
/// origin.
fn edge_param(a: V2, b: V2, c: V2) -> Option<f32> {
    let e = sub2(b, a);
    let den = cross2(c, e);
    if den.abs() < 1e-7 {
        return None;
    }
    let t = cross2(a, e) / den;
    let s = cross2(a, c) / den;
    (t > 0.0 && (-1e-4..=1.0 + 1e-4).contains(&s)).then_some(s)
}

type V2 = [f32; 2];

fn scale2(a: V2, s: f32) -> V2 {
    [a[0] * s, a[1] * s]
}

fn sub2(a: V2, b: V2) -> V2 {
    [a[0] - b[0], a[1] - b[1]]
}

fn cross2(a: V2, b: V2) -> f32 {
    a[0] * b[1] - a[1] * b[0]
}

/// Where the image rectangle's edge meets the ray from its centre
/// through `at`, in the image's units (±1 to the edge either way): the
/// first of the two bounds the ray reaches.
pub fn rect_radius(at: V2) -> f32 {
    1.0 / at[0].abs().max(at[1].abs()).max(1e-6)
}

/// Where a face's outline meets the ray from its centre through `at`
/// (the image's units): the nearest edge along it. A point of the
/// outline is its own radius — so a corner of the image lands on a
/// corner of the face.
pub fn polygon_radius(outline: &[V3], face: &DieFace, at: V2) -> f32 {
    let mut best = f32::MAX;
    for (i, a) in outline.iter().enumerate() {
        let a = face.local(*a);
        let b = face.local(outline[(i + 1) % outline.len()]);
        let e = sub2(b, a);
        let den = cross2(at, e);
        if den.abs() < 1e-7 {
            continue;
        }
        let t = cross2(a, e) / den;
        let s = cross2(a, at) / den;
        if t > 0.0 && (-1e-4..=1.0 + 1e-4).contains(&s) {
            best = best.min(t);
        }
    }
    // A ray that met no edge (rounding, dead on a corner): its own length.
    if best.is_finite() { best } else { (at[0] * at[0] + at[1] * at[1]).sqrt() }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Die {
    pub kind: &'static str,
    /// Every face, in order: around from the front, then the top, then
    /// the bottom — a workspace apiece, and where the count falls
    /// between dice, the last ones are nobody's.
    pub faces: Vec<DieFace>,
    /// Where the camera sits while the die is up: a rotation in the
    /// camera's frame — an axis and an angle — from looking at the
    /// first face square-on to looking over its top-right vertex. (A
    /// card has none.)
    pub corner: (V3, f32),
}

impl Die {
    /// Every face's outline as the cube draws it while face `landing`
    /// is `morph` of the way flat ([`DieFace::landing_outline`]): that
    /// one relaxing toward its image, the rest as they are.
    pub fn drawn(&self, landing: Option<usize>, morph: f32) -> Vec<Vec<V3>> {
        self.faces
            .iter()
            .enumerate()
            .map(|(i, f)| if Some(i) == landing { f.landing_outline(morph) } else { f.outline.clone() })
            .collect()
    }
}

/// The die with `faces` faces, for a count a die comes in: its name,
/// and its vertices, centred on the origin, its main axis upright.
fn die_kind(faces: usize) -> (&'static str, Vec<V3>) {
    match faces {
        4 => ("tetrahedron", tetrahedron()),
        6 => ("cube", cube()),
        8 => ("octahedron", octahedron()),
        10 => ("pentagonal trapezohedron", trapezohedron(5)),
        _ => ("dodecahedron", dodecahedron()),
    }
}

/// The solid for `workspaces` workspaces: a face apiece, on the dice
/// that exist.
pub fn die_for(workspaces: usize, aspect: f32) -> Die {
    if workspaces == 2 {
        return Die { kind: "card", faces: card(aspect), corner: ([1.0, 0.0, 0.0], 0.0) };
    }
    // "each face would be the same (think soccer ball)": the dice, whose
    // faces are identical — 4, 6, 8, 10, 12. No solid has an odd number
    // of identical faces, so 3, 5, 7, 9 and 11 take the die above them,
    // and the faces left over are nobody's: they come last in the block,
    // underneath.
    let count = match workspaces {
        3 | 4 => 4,
        5 | 6 => 6,
        7 | 8 => 8,
        9 | 10 => 10,
        _ => 12,
    };
    let (kind, vertices) = die_kind(count);
    // The solid's centre is its vertices' mean, and the origin.
    let centre = scale(vertices.iter().copied().fold([0.0; 3], add), 1.0 / vertices.len() as f32);
    let vertices: Vec<V3> = vertices.iter().map(|p| sub(*p, centre)).collect();
    let mut faces = hull_faces(&vertices);
    faces.sort_by(|a, b| {
        let (ka, kb) = (order_key(a.0), order_key(b.0));
        ka.0.cmp(&kb.0).then_with(|| ka.1.total_cmp(&kb.1)).then_with(|| ka.2.total_cmp(&kb.2))
    });
    // How large the die may be: whole in view from its corner, and
    // every face showing the same corner.
    let front = face_of(&faces[0], aspect);
    let (corner, aim) = corner_of(&front);
    let faces: Vec<DieFace> = faces.iter().enumerate().map(|(k, f)| aimed(face_of(f, aspect), corner.1, aim, k == 0)).collect();
    let apothem = faces.iter().map(|f| f.apothem).fold(0.0, f32::max);
    let s = fit(&vertices, &front, apothem, corner);
    Die {
        kind,
        corner,
        faces: faces
            .into_iter()
            .map(|f| DieFace {
                outline: f.outline.iter().map(|p| scale(*p, s)).collect(),
                centre: scale(f.centre, s),
                // The image is the screen, whatever size the die is.
                apothem: f.apothem * s,
                ..f
            })
            .collect(),
    }
}

/// One face of the solid from its plane: the image on it, and the
/// rotation that puts it front.
fn face_of((normal, poly): &(V3, Vec<V3>), aspect: f32) -> DieFace {
    let apothem = dot(*normal, poly[0]);
    let (up, right) = axes(*normal);
    DieFace {
        outline: poly.clone(),
        centre: scale(*normal, apothem),
        right: scale(right, aspect),
        up,
        normal: *normal,
        apothem,
        rest: Quat::from_axes(right, up, *normal),
    }
}

/// Where the camera sits while the die is up: over the vertex of the
/// first face that is its image's top-right — where a die on a table
/// shows its top and its right side too. A rotation in the camera's
/// frame: an axis and an angle, which the cube takes a share of as it
/// rises (`CubeCore::view`). And the direction the camera comes from,
/// in a face's own frame (its image's right and up, a unit across and
/// a unit up): every face of the die is given a vertex under it
/// (`aimed`).
fn corner_of(face: &DieFace) -> ((V3, f32), V2) {
    // The face front at its rest: the direction from the solid's centre
    // to that vertex.
    let top_right = |v: V3| {
        let at = face.local(v);
        at[0] + at[1]
    };
    let v = face.outline.iter().copied().max_by(|a, b| top_right(*a).total_cmp(&top_right(*b))).unwrap_or([0.0, 0.0, 1.0]);
    let v = normalize(v);
    let (r, u) = (normalize(face.right), face.up);
    let aim = [dot(v, r), dot(v, u)];
    let d = face.rest.rotate(v);
    let axis = cross(d, [0.0, 0.0, 1.0]);
    if length(axis) < 1e-6 {
        return (([1.0, 0.0, 0.0], 0.0), aim);
    }
    ((normalize(axis), d[2].clamp(-1.0, 1.0).acos()), aim)
}

/// An angle wound into (-π, π].
fn wrap(a: f32) -> f32 {
    (a + PI).rem_euclid(TAU) - PI
}

/// The face with its image turned on it by the least turn that puts
/// one of its vertices under the camera: every face of the die then
/// lies the same way under the corner view. The vertex must be of the
/// first face's kind — as far off the face's plane as the one its
/// corner was taken from (`polar`, the corner's angle): the poles of a
/// d10 sit further out than its ring, and only a pole will do where a
/// pole was. The first face (`first`) is left as it is, its image
/// upright by the world; where that leaves no such vertex under the
/// camera, another face's image is turned on it — a few degrees on a
/// dodecahedron's, half a turn on a d10's underside, as a die's faces
/// are printed however it is held. Each is upright in its own view,
/// and flat each is the screen all the same.
fn aimed(mut face: DieFace, polar: f32, aim: V2, first: bool) -> DieFace {
    if first {
        return face;
    }
    let (r, u) = (normalize(face.right), face.up);
    let target = aim[1].atan2(aim[0]);
    // The least turn of the image's frame, about the face's normal,
    // that carries a vertex of that kind round to where the camera
    // will be.
    let (delta, _) = face.outline.iter().fold((0.0, f32::MAX), |(best, least), v| {
        let v = normalize(*v);
        if (dot(v, face.normal) - polar.cos()).abs() > 2e-3 {
            return (best, least);
        }
        let d = wrap(dot(v, u).atan2(dot(v, r)) - target);
        if d.abs() < least { (d, d.abs()) } else { (best, least) }
    });
    if delta.abs() < 1e-4 {
        return face;
    }
    let (s, c) = delta.sin_cos();
    let right = add(scale(r, c), scale(u, s));
    let up = add(scale(r, -s), scale(u, c));
    face.right = scale(right, length(face.right));
    face.up = up;
    face.rest = Quat::from_axes(right, up, face.normal);
    face
}

/// How far the die may reach up the view, in half-heights, seen from
/// its corner at the camera's nearest.
const FIT: f32 = 0.95;

/// The scale of a die whose vertices are `vertices` and whose first
/// face (at any size) is `first`: as large as fits the view from its
/// corner. While the cube is up the camera is at least a half-height
/// further back than the screen's depth (`CubeCore::dist`; it never
/// goes below that, at any zoom), and from there every vertex must
/// fall inside the top of the view — so the whole die is in view at
/// any zoom, and as large as that allows. (Scaled so a face was the
/// screen's size first: a tetrahedron's apex ran off the top. "It is
/// OK if the real screen doesn't fit", he said.)
fn fit(vertices: &[V3], first: &DieFace, apothem: f32, corner: (V3, f32)) -> f32 {
    let turn = first.rest.then(Quat::from_axis_angle(corner.0, corner.1));
    vertices
        .iter()
        .filter_map(|p| {
            let v = turn.rotate(*p);
            let r = (v[0] * v[0] + v[1] * v[1]).sqrt();
            // A vertex on the view's axis itself constrains nothing:
            // whichever way its rounding falls, it is not a candidate.
            (r > 1e-4).then(|| FIT * (FOCAL + 1.0) / (FOCAL * r - FIT * (apothem - v[2])))
        })
        .filter(|s| *s > 0.0)
        .fold(f32::MAX, f32::min)
}

/// A face's area, by its triangles from the first vertex.
#[cfg(test)]
fn area(poly: &[V3]) -> f32 {
    (1..poly.len().saturating_sub(1))
        .map(|i| length(cross(sub(poly[i], poly[0]), sub(poly[i + 1], poly[0]))) * 0.5)
        .sum()
}

// ---- the dice, as vertices ------------------------------------------------

/// Two faces back to back: the one solid with no inside, so its faces
/// are written out rather than found.
fn card(aspect: f32) -> Vec<DieFace> {
    let outline = vec![[-aspect, -1.0, 0.0], [aspect, -1.0, 0.0], [aspect, 1.0, 0.0], [-aspect, 1.0, 0.0]];
    [( [0.0, 0.0, 1.0], outline.clone()), ([0.0, 0.0, -1.0], outline.into_iter().rev().collect())]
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

/// The d4: a regular tetrahedron on its base, three sides rising to an
/// apex.
fn tetrahedron() -> Vec<V3> {
    let s = 3.2;
    let r = s / 3.0f32.sqrt();
    let h = s * (2.0 / 3.0f32).sqrt();
    let mut v: Vec<V3> = (0..3)
        .map(|j| {
            let a = (j as f32 + 0.5) * TAU / 3.0;
            [r * a.sin(), 0.0, r * a.cos()]
        })
        .collect();
    v.push([0.0, h, 0.0]);
    v
}

/// The d6: a cube, a face front, a face on top.
fn cube() -> Vec<V3> {
    (0..8)
        .map(|i| [if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 }])
        .collect()
}

/// The d8: a regular octahedron, a vertex up.
fn octahedron() -> Vec<V3> {
    [[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, -1.0]]
        .into_iter()
        .map(|p| scale(p, 1.2))
        .collect()
}

/// A regular antiprism of `m` sides, its upper ring's first vertex at
/// the front.
fn antiprism(m: usize) -> Vec<V3> {
    let step = TAU / m as f32;
    let mut v: Vec<V3> = (0..m)
        .map(|j| {
            let a = j as f32 * step;
            [a.sin(), 0.5, a.cos()]
        })
        .collect();
    v.extend((0..m).map(|j| {
        let a = (j as f32 + 0.5) * step;
        [a.sin(), -0.5, a.cos()]
    }));
    v
}

/// The dual of the solid the vertices enclose: a vertex where each
/// face's plane meets its own outward normal.
fn dual_of(vertices: &[V3]) -> Vec<V3> {
    let centre = scale(vertices.iter().copied().fold([0.0; 3], add), 1.0 / vertices.len() as f32);
    let vertices: Vec<V3> = vertices.iter().map(|p| sub(*p, centre)).collect();
    hull_faces(&vertices).into_iter().map(|(normal, poly)| scale(normal, 1.0 / dot(normal, poly[0]))).collect()
}

/// The d10: the dual of the pentagonal antiprism, whose ten faces are
/// the same kite — a pentagonal trapezohedron, a pole up.
fn trapezohedron(m: usize) -> Vec<V3> {
    dual_of(&antiprism(m))
}

/// The d12: a regular dodecahedron, a face on top.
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
    // Turned so the face whose normal is (0, 1, φ) is on top.
    let n = normalize([0.0, 1.0, phi]);
    let axis = cross(n, [0.0, 1.0, 0.0]);
    let turn = Quat::from_axis_angle(normalize(axis), n[1].clamp(-1.0, 1.0).acos());
    v.iter().map(|p| turn.rotate(*p)).collect()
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

/// A point inside a convex, counter-clockwise (from outside) outline.
/// `tolerance` is relative to each edge's length: 0 to demand it
/// strictly inside, a little to accept a point set on the outline —
/// which stays set whatever the solid is scaled to.
#[cfg(test)]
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

    /// The faces of the solid for `n`, each with its image's aspect.
    fn faces(n: usize) -> Vec<DieFace> {
        die_for(n, 1.6).faces
    }

    /// The camera's direction, in the body, at rest on face `k` of a
    /// die with the cube's corner view.
    fn camera(die: &Die, k: usize) -> V3 {
        let view = die.faces[k].rest.then(Quat::from_axis_angle(die.corner.0, die.corner.1));
        view.conj().rotate([0.0, 0.0, 1.0])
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
                let m = [a.rotate([1.0, 0.0, 0.0]), a.rotate([0.0, 1.0, 0.0]), a.rotate([0.0, 0.0, 1.0])];
                let back = Quat::from_axes(
                    [m[0][0], m[1][0], m[2][0]],
                    [m[0][1], m[1][1], m[2][1]],
                    [m[0][2], m[1][2], m[2][2]],
                );
                for p in [[0.2, 0.5, -0.9], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]] {
                    v_near(back.rotate(p), a.rotate(p), "from the matrix, back to the rotation");
                }
            }
        }
        let a = Quat::from_axis_angle([1.0, 0.0, 0.0], 0.4);
        let b = Quat::from_axis_angle([0.0, 0.0, 1.0], 1.3);
        v_near(a.then(b).rotate([0.2, 0.5, -0.9]), b.rotate(a.rotate([0.2, 0.5, -0.9])), "then: itself first, the other after");
        near(Quat::slerp(Quat::IDENTITY, b, 0.5).angle(), 0.65, "half-way is half the turn");
        let flipped = Quat { v: [-b.v[0], -b.v[1], -b.v[2]], w: -b.w };
        v_near(Quat::slerp(Quat::IDENTITY, flipped, 1.0).rotate([1.0, 0.0, 0.0]), b.rotate([1.0, 0.0, 0.0]), "the other spelling of the same rotation, all the way");
    }

    #[test]
    fn every_count_is_its_die() {
        // "each face would be the same (think soccer ball)": the dice,
        // and where the count falls between them, the die above.
        let table: Vec<(&str, usize)> = (2..=12).map(|n| (die_for(n, 1.6).kind, die_for(n, 1.6).faces.len())).collect();
        assert_eq!(
            table,
            [
                ("card", 2),
                ("tetrahedron", 4),
                ("tetrahedron", 4),
                ("cube", 6),
                ("cube", 6),
                ("octahedron", 8),
                ("octahedron", 8),
                ("pentagonal trapezohedron", 10),
                ("pentagonal trapezohedron", 10),
                ("dodecahedron", 12),
                ("dodecahedron", 12)
            ]
        );
        for n in 2..=12 {
            let d = die_for(n, 1.6);
            assert!(d.faces.iter().all(|f| f.outline.len() <= MAX_VERTICES), "{n}: the block holds every outline");
            assert!(d.faces.len() <= crate::gpu::CUBE_MAX_FACES, "{n}: the texture array holds every face");
            // The first face is front and upright at its rest.
            let f = &d.faces[0];
            v_near(f.rest.rotate(f.normal), [0.0, 0.0, 1.0], "{n}: the first face faces the viewer");
            v_near(f.rest.rotate(f.up), [0.0, 1.0, 0.0], "{n}: its image upright");
            // Upright by the world: the world's own up, lying in the face.
            let world = normalize(sub([0.0, 1.0, 0.0], scale(f.normal, f.normal[1])));
            v_near(f.up, world, "{n}: and upright by the world");
        }
    }

    #[test]
    fn every_face_of_a_die_is_the_same() {
        for n in 2..=12 {
            let d = die_for(n, 1.6);
            let first = &d.faces[0];
            for (i, f) in d.faces.iter().enumerate() {
                let what = format!("{n}/{i}");
                assert_eq!(f.outline.len(), first.outline.len(), "{what}: as many corners");
                near(area(&f.outline) / area(&first.outline), 1.0, &format!("{what}: the same area"));
                near(f.apothem, first.apothem, &format!("{what}: as far from the centre"));
                // And each carries its image truly.
                near(length(f.up), 1.0, &format!("{what}: the image's half-height"));
                near(length(f.right), 1.6, &format!("{what}: and half-width, the aspect"));
                near(dot(f.up, f.right), 0.0, &format!("{what}: square"));
                near(length(f.normal), 1.0, &format!("{what}: the normal, unit"));
                for v in &f.outline {
                    near(dot(f.normal, *v), f.apothem, &format!("{what}: the outline's plane"));
                }
                v_near(f.rest.rotate(f.centre), [0.0, 0.0, f.apothem], &format!("{what}: the centre front"));
                v_near(f.rest.rotate(f.right), [1.6, 0.0, 0.0], &format!("{what}: right to the right"));
                v_near(f.rest.rotate(f.up), [0.0, 1.0, 0.0], &format!("{what}: up up"));
                v_near(f.rest.rotate(f.normal), [0.0, 0.0, 1.0], &format!("{what}: facing the viewer"));
                let middle = scale(f.outline.iter().copied().fold([0.0; 3], add), 1.0 / f.outline.len() as f32);
                assert!(f.contains(middle) && f.contains(f.centre), "{what}: convex, wound from outside, the image's centre on it");
            }
        }
    }

    #[test]
    fn the_faces_left_over_between_dice_are_nobodys_and_underneath() {
        // 3, 5, 7, 9 and 11 take the die above them: the faces after the
        // workspaces' are nobody's, and they are the ones pointing down.
        for n in [3usize, 5, 7, 9, 11] {
            let d = die_for(n, 1.6);
            assert_eq!(d.faces.len() - n, 1, "{n}: one face over");
            let (ours, spare) = d.faces.split_at(n);
            assert!(ours.iter().all(|f| f.normal[1] > spare[0].normal[1] - 1e-3), "{n}: the workspaces' faces before it");
            assert!(spare.iter().all(|f| f.normal[1] < 0.0), "{n}: the spare face points down: {:?}", spare[0].normal);
        }
    }

    #[test]
    fn a_corner_of_every_face_is_under_the_camera() {
        // "From a corner, like a die on a table": the cube's one corner
        // view puts the camera over a vertex of every face of the die,
        // each seen at rest — and from above the image's top, so the
        // face reads upright with its neighbours around it.
        let angles = [70.53f32, 54.74, 54.74, 63.43, 37.38];
        for (n, angle) in [4usize, 6, 8, 10, 12].into_iter().zip(angles) {
            let d = die_for(n, 1.6);
            assert!((d.corner.1.to_degrees() - angle).abs() < 0.05, "{n}: the corner's angle: {} vs {angle}", d.corner.1.to_degrees());
            near(length(d.corner.0), 1.0, &format!("{n}: its axis, unit"));
            for (k, f) in d.faces.iter().enumerate() {
                let cam = camera(&d, k);
                let off = f.outline.iter().map(|v| normalize(*v)).fold(f32::MAX, |b, v| b.min(dot(v, cam).clamp(-1.0, 1.0).acos()));
                near(off, 0.0, &format!("{n}/{k}: the camera is over a vertex of the face"));
                // Over the image's top, not its bottom.
                let local = f.rest.rotate(cam);
                assert!(local[1] > 0.0 && local[2] > 0.0, "{n}/{k}: from above the image's top: {local:?}");
            }
        }
        // A card has no corner: it is looked at square.
        let (_, angle) = die_for(2, 1.6).corner;
        assert_eq!(angle, 0.0);
    }

    #[test]
    fn a_die_is_whole_in_view_from_its_corner() {
        // Seen from its corner at the camera's nearest while the cube is
        // up — a half-height further back than the screen's depth, which
        // no zoom goes below — the die's widest vertex is just inside
        // the top of the view: whole at any zoom, and as large as that
        // allows. Further back (the default zoom), smaller.
        for n in 3..=12 {
            let d = die_for(n, 1.6);
            let turn = d.faces[0].rest.then(Quat::from_axis_angle(d.corner.0, d.corner.1));
            let reach = |back: f32| {
                let dist = d.faces[0].apothem + FOCAL + back;
                d.faces.iter()
                    .flat_map(|f| f.outline.iter())
                    .map(|p| {
                        let v = turn.rotate(*p);
                        FOCAL * (v[0] * v[0] + v[1] * v[1]).sqrt() / (dist - v[2])
                    })
                    .fold(0.0, f32::max)
            };
            near(reach(1.0), FIT, &format!("{n}: at the camera's nearest, as wide as the view allows"));
            assert!(reach(2.2) < FIT && reach(2.2) > FIT * 0.6, "{n}: at the default zoom, well inside: {}", reach(2.2));
        }
    }

    #[test]
    fn the_image_is_morphed_to_the_face_and_back() {
        // One rule for every face, whatever its shape: a ray from the
        // image's centre meets the rectangle's edge at one fraction
        // and the outline's at another. So a place in the image is a
        // point on the face, and a point on the face is a place in the
        // image, and the edge of the image lands on the outline.
        for n in [3usize, 4, 6, 8, 10, 12] {
            for (i, f) in faces(n).into_iter().enumerate() {
                for (x, y) in [(-0.9, -0.9), (0.9, -0.9), (0.9, 0.9), (-0.9, 0.9), (0.0, 0.0), (0.5, -0.3), (-0.6, 0.7)] {
                    let p = f.image_point(x, y);
                    assert!(f.contains(p), "{n}/{i}: the image's ({x}, {y}) is on the face");
                    let back = f.place(p, &f.outline);
                    near(back[0], x, &format!("{n}/{i}: back across"));
                    near(back[1], y, &format!("{n}/{i}: back up"));
                }
                for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0), (0.0, 1.0), (1.0, 0.0)] {
                    let p = f.image_point(x, y);
                    assert!(f.contains(p), "{n}/{i}: the image's edge ({x}, {y}) on the outline");
                    let back = f.place(p, &f.outline);
                    near(back[0], x, &format!("{n}/{i}: its place across"));
                    near(back[1], y, &format!("{n}/{i}: its place up"));
                }
            }
        }
    }

    #[test]
    fn a_triangles_apex_takes_the_top_of_the_image() {
        // The morph he asked for, seen plainly: on a triangle the top
        // and middle of the screen is the apex — the rows above narrow
        // to it — and the bottom of the screen lies along the base
        // edge, whole. The screen's own bottom corners land part-way
        // along it: a rectangle's corners are not a triangle's. "It is
        // OK if the real screen doesn't fit."
        let f = &faces(4)[0];
        let apex = f.outline.iter().copied().max_by(|a, b| a[1].total_cmp(&b[1])).expect("an outline");
        v_near(f.image_point(0.0, 1.0), apex, "the top of the screen is the apex");
        let (l, r) = (f.image_point(-1.0, -1.0), f.image_point(1.0, -1.0));
        let base_y = f.outline.iter().map(|v| v[1]).fold(f32::MAX, f32::min);
        near(l[1], base_y, "the screen's bottom-left corner is on the base edge");
        near(r[1], base_y, "and its bottom-right");
        assert!(l[0] < 0.0 && r[0] > 0.0, "on either side of the middle: {l:?}, {r:?}");
        for (x, y) in [(-1.0, 1.0), (1.0, 1.0), (-1.0, 0.3), (1.0, 0.0), (-0.5, -1.0)] {
            assert!(f.contains(f.image_point(x, y)), "the screen's ({x}, {y}) is on the outline");
        }
        let span = |y: f32| length(sub(f.image_point(-1.0, y), f.image_point(1.0, y)));
        let (top, mid, low, bottom) = (span(0.9), span(0.5), span(0.0), span(-0.9));
        assert!(top < mid && mid < low && low < bottom, "narrower all the way up: {top}, {mid}, {low}, {bottom}");
    }

    #[test]
    fn a_landing_face_relaxes_into_its_image_and_flat_is_the_screen() {
        // The cube leaves from the real screen and lands on it, and
        // the overlay is opaque: flat, the face it is on must be the
        // screen from whatever it is. Every vertex of the outline
        // slides out along its ray from the image's centre toward the
        // image rectangle's edge, and the rectangle's corners are
        // inserted where their rays cross the outline — so that flat,
        // the outline is the image rectangle. (At rest it is the
        // outline exactly: nothing inserted.)
        for n in 2..=12 {
            for (i, f) in faces(n).into_iter().enumerate() {
                let what = format!("{n}/{i}");
                let (start, half, flat) = (f.landing_outline(1e-5), f.landing_outline(0.5), f.landing_outline(1.0));
                assert_eq!(start.len(), flat.len(), "{what}: the same vertices all the way");
                assert_eq!(half.len(), flat.len(), "{what}");
                assert!((4..=MAX_DRAWN_VERTICES).contains(&flat.len()), "{what}: {} vertices", flat.len());
                for k in 0..flat.len() {
                    let (a, h, b) = (f.local(start[k]), f.local(half[k]), f.local(flat[k]));
                    near(h[0], (a[0] + b[0]) * 0.5, &format!("{what}: half-way along its ray, across"));
                    near(h[1], (a[1] + b[1]) * 0.5, &format!("{what}: half-way along its ray, up"));
                    near(b[0].abs().max(b[1].abs()), 1.0, &format!("{what}: flat, on the image's edge"));
                    assert!(b[0].abs() <= 1.0 + 1e-3 && b[1].abs() <= 1.0 + 1e-3, "{what}: flat, not past the image: {b:?}");
                    assert!(f.contains(start[k]), "{what}: it starts on the face: {a:?}");
                }
                assert_eq!(f.landing_outline(0.0), f.outline, "{what}: at rest, itself");
                for c in [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]] {
                    assert!(
                        flat.iter().any(|v| sub2(f.local(*v), c).iter().all(|d| d.abs() < 1e-3)),
                        "{what}: flat, the image's corner {c:?}"
                    );
                }
                near(area(&flat), 4.0 * 1.6, &format!("{what}: flat, the image rectangle's area"));
                for (x, y) in [(-0.7, 0.4), (0.5, -0.6), (0.99, 0.99), (0.0, -1.0)] {
                    let back = f.place(f.body([x, y], &flat), &flat);
                    near(back[0], x, &format!("{what}: flat, across"));
                    near(back[1], y, &format!("{what}: flat, up"));
                }
                for (x, y) in [(-0.7, 0.4), (0.5, -0.6), (0.9, 0.0)] {
                    let back = f.place(f.body([x, y], &half), &half);
                    near(back[0], x, &format!("{what}: half-way, across"));
                    near(back[1], y, &format!("{what}: half-way, up"));
                }
            }
        }
    }

    #[test]
    fn the_turns_between_a_cubes_faces() {
        // The shortest turn from one face's rest to another's, in
        // degrees: front, right, back, left, top, bottom. The images'
        // tops decide it as much as the faces do. From the front, a
        // quarter turn to any other face; from the back, half a turn to
        // a cap; from a side, a third of a turn to a cap.
        let die = die_for(6, 1.6);
        let table = [
            [0.0, 90.0, 180.0, 90.0, 90.0, 90.0],
            [90.0, 0.0, 90.0, 180.0, 120.0, 120.0],
            [180.0, 90.0, 0.0, 90.0, 180.0, 180.0],
            [90.0, 180.0, 90.0, 0.0, 120.0, 120.0],
            [90.0, 120.0, 180.0, 120.0, 0.0, 180.0],
            [90.0, 120.0, 180.0, 120.0, 180.0, 0.0],
        ];
        for (a, row) in table.iter().enumerate() {
            for (b, want) in row.iter().enumerate() {
                let deg = die.faces[a].rest.conj().then(die.faces[b].rest).angle().to_degrees();
                assert!((deg - want).abs() < 0.05, "{a} to {b}: {deg} against {want}");
            }
        }
        let card = die_for(2, 1.6);
        near(card.faces[0].rest.conj().then(card.faces[1].rest).angle(), PI, "a card flips");
    }
}
