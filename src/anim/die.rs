// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The solids behind the cube: the soccer-ball family, a workspace to a
//! big face.
//!
//! Brian's, in order. "a cube can hold 6 workspaces or an octagon hold
//! 8"; "By pentagon, I mean like a 5 sided dice, or 4 or 6, etc.";
//! "that still isn't a true septagon. Can you create a true 3D object
//! with each of the workspaces on the faces (morphed to fit the
//! face)?"; of an N-sided drum, whose ends carried nothing: "it is
//! still just a carousel"; "we are down to just 3 for a true pyramid";
//! "I was thinking if there were 6 windows open, each face would be the
//! same (think soccer ball)"; and of the dice that made: "still
//! triangles when it could be octagons."
//!
//! At last, whole: a soccer ball is an icosahedron with its corners cut
//! off. So a workspace to each big face of a die with every corner cut
//! a third of the way along its edges (`truncate`): a tetrahedron cut
//! so is four hexagons, a cube six octagons, an octahedron eight
//! hexagons, a dodecahedron twelve decagons; the little faces where the
//! corners were are the seams, the die's colour and nobody's. Where the
//! count falls between — 3, 5, 7, 9, 10, 11 — it takes the solid above
//! it, and the big faces left over are nobody's too. Two are a card.
//! (Between came drums, pyramids and the plain dice. Each next step was
//! confirmed in one question; the fourth misreading was where asking
//! should have begun.)
//!
//! What lets a hexagon hold a screen is the morph (`DieFace::place` and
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
//! A die is given by its parent's vertices alone: cut, centred, and its
//! faces are the planes through three of them that every other vertex
//! lies behind, listed big faces first — around from the front, then
//! the top, then the bottom — and the seams after them all. Each face
//! carries its workspace as an image (`DieFace`). While the cube is up
//! the camera sits over a cut corner of the die (`Die::corner`), and a
//! die is scaled until, seen from there at the camera's nearest, it is
//! whole in view (`fit`).
//!
use std::f32::consts::{PI, TAU};

/// The screen's depth from the camera, in half-heights: where a die is
/// scaled to fit the view from.
use crate::anim::cube::FOCAL;


/// The most vertices a face's outline has: a cut dodecahedron's decagon.
pub const MAX_VERTICES: usize = 10;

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

/// The soccer-ball die with `big` big faces, for a count one comes in:
/// its name, and its vertices — a die with every corner cut off a
/// third of the way along its edges, centred on the origin, its main
/// axis upright.
fn die_kind(big: usize) -> (&'static str, Vec<V3>) {
    match big {
        4 => ("truncated tetrahedron", truncate(&tetrahedron())),
        6 => ("truncated cube", truncate(&cube())),
        8 => ("truncated octahedron", truncate(&octahedron())),
        _ => ("truncated dodecahedron", truncate(&dodecahedron())),
    }
}

/// The solid for `workspaces` workspaces: the soccer-ball family.
///
/// Brian's model, said whole at last: "each face would be the same
/// (think soccer ball)" — and a soccer ball is an icosahedron with its
/// corners cut off. So each workspace lies on one big face, every big
/// face the same polygon, and the little faces where the corners were
/// are the seams: the die's colour, and nobody's. A tetrahedron cut so
/// has four hexagons, a cube six octagons, an octahedron eight
/// hexagons, a dodecahedron twelve decagons. Where the count falls
/// between — 3, 5, 7, 9, 10, 11 — it takes the solid above it, and the
/// big faces left over are nobody's too: the last of them, underneath.
/// Two are a card.
pub fn die_for(workspaces: usize, aspect: f32) -> Die {
    if workspaces == 2 {
        return Die { kind: "card", faces: card(aspect), corner: ([1.0, 0.0, 0.0], 0.0) };
    }
    let big = match workspaces {
        3 | 4 => 4,
        5 | 6 => 6,
        7 | 8 => 8,
        _ => 12,
    };
    let (kind, vertices) = die_kind(big);
    // The solid's centre is its vertices' mean, and the origin.
    let centre = scale(vertices.iter().copied().fold([0.0; 3], add), 1.0 / vertices.len() as f32);
    let vertices: Vec<V3> = vertices.iter().map(|p| sub(*p, centre)).collect();
    let mut faces = hull_faces(&vertices);
    // The big faces first — around from the front, then the top, then
    // the bottom, so the ones left over are the last and underneath —
    // then the seams.
    let fewest = faces.iter().map(|(_, poly)| poly.len()).min().unwrap_or(0);
    let key = |(normal, poly): &(V3, Vec<V3>)| {
        let (rank, around, front, up) = order_key(*normal);
        (usize::from(poly.len() == fewest), rank, around, front, up)
    };
    faces.sort_by(|a, b| {
        let (ka, kb) = (key(a), key(b));
        ka.0.cmp(&kb.0)
            .then_with(|| ka.1.cmp(&kb.1))
            .then_with(|| ka.2.total_cmp(&kb.2))
            .then_with(|| ka.3.total_cmp(&kb.3))
            .then_with(|| ka.4.total_cmp(&kb.4))
    });
    let raw: Vec<DieFace> = faces.iter().map(|f| face_of(f, aspect)).collect();
    let (seams, bigs): (Vec<usize>, Vec<usize>) =
        (0..raw.len()).partition(|&k| raw[k].outline.len() == fewest);
    // The corner: over a cut corner, the big faces around it — and
    // every big face lying the same way under it.
    let (corner, aim) = corner_of(&raw[0], seams.iter().map(|&s| &raw[s]).collect());
    let faces: Vec<DieFace> = bigs
        .iter()
        .map(|&k| {
            let seams: Vec<&DieFace> = seams.iter().map(|&s| &raw[s]).filter(|s| meet(&raw[k], s)).collect();
            aimed(raw[k].clone(), corner.1, aim, seams, k == 0)
        })
        .chain(seams.iter().map(|&s| raw[s].clone()))
        .collect();
    // How large the die may be: whole in view from its corner. The
    // camera's distance is measured to the faces that carry workspaces
    // (`CubeCore::farthest`), all as far as the first: to that, not to
    // the seams, which stand further out.
    let s = fit(&vertices, &raw[0], raw[0].apothem, corner);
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

/// Whether two faces meet: a vertex of one is a vertex of the other.
fn meet(a: &DieFace, b: &DieFace) -> bool {
    a.outline.iter().any(|v| b.outline.iter().any(|w| length(sub(*v, *w)) < 1e-4))
}

/// Where the camera sits while the die is up: over a cut corner of the
/// first face — the centre of the seam it meets that lies toward the
/// image's top-right, where a die on a table shows its top and its
/// right side too — with the big faces around it. A rotation in the
/// camera's frame: an axis and an angle, which the cube takes a share
/// of as it rises (`CubeCore::view`). And the direction the camera
/// comes from, in a face's own frame (its image's right and up): every
/// big face of the die is given a seam under it (`aimed`).
fn corner_of(face: &DieFace, seams: Vec<&DieFace>) -> ((V3, f32), V2) {
    // The face front at its rest: the direction from the solid's centre
    // to that seam's centre.
    let (r, u) = (normalize(face.right), face.up);
    let top_right = |s: &DieFace| {
        let c = normalize(s.centre);
        dot(c, r) + dot(c, u)
    };
    let seam = seams.iter().copied().filter(|s| meet(face, s)).max_by(|a, b| top_right(a).total_cmp(&top_right(b))).expect("a seam at the face's corner");
    let c = normalize(seam.centre);
    let aim = [dot(c, r), dot(c, u)];
    let d = face.rest.rotate(c);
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
/// one of the seams it meets (`seams`) under the camera, where the
/// first face's seam will be (`aim`, and `polar`: the corner's angle,
/// which a seam of another face matches — the solids here are the same
/// at every corner). Every big face of the die then lies the same way
/// under the corner view. The first face (`first`) is left as it is,
/// its image upright by the world; where that leaves no seam in the
/// camera's place on another face, its image is turned on it, as a
/// die's faces are printed however it is held. Each is upright in its
/// own view, and flat each is the screen all the same.
fn aimed(mut face: DieFace, polar: f32, aim: V2, seams: Vec<&DieFace>, first: bool) -> DieFace {
    if first {
        return face;
    }
    let (r, u) = (normalize(face.right), face.up);
    let target = aim[1].atan2(aim[0]);
    // The least turn of the image's frame, about the face's normal,
    // that carries a seam's centre round to where the camera will be.
    let (delta, _) = seams.iter().fold((0.0, f32::MAX), |(best, least), s| {
        let c = normalize(s.centre);
        if (dot(c, face.normal) - polar.cos()).abs() > 2e-3 {
            return (best, least);
        }
        let d = wrap(dot(c, u).atan2(dot(c, r)) - target);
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
/// face (at any size) is `first`, its plane `apothem` from the centre:
/// as large as fits the view from its corner. While the cube is up the
/// camera is at least a half-height further back than the first face's
/// plane (`CubeCore::dist`, measured to the faces that carry
/// workspaces; it never goes below that, at any zoom), and from there
/// every vertex must fall inside the top of the view — so the whole
/// die is in view at any zoom, and as large as that allows. (Scaled so a face was the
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

// ---- the solids, as vertices ----------------------------------------------

/// Two faces back to back: the one solid with no inside, so its faces
/// are written out rather than found.
fn card(aspect: f32) -> Vec<DieFace> {
    let outline = vec![[-aspect, -1.0, 0.0], [aspect, -1.0, 0.0], [aspect, 1.0, 0.0], [-aspect, 1.0, 0.0]];
    [([0.0, 0.0, 1.0], outline.clone()), ([0.0, 0.0, -1.0], outline.into_iter().rev().collect())]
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

/// A regular tetrahedron on its base, three sides rising to an apex.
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

/// A cube, a face front, a face on top.
fn cube() -> Vec<V3> {
    (0..8)
        .map(|i| [if i & 1 == 0 { -1.0 } else { 1.0 }, if i & 2 == 0 { -1.0 } else { 1.0 }, if i & 4 == 0 { -1.0 } else { 1.0 }])
        .collect()
}

/// A regular octahedron, a vertex up.
fn octahedron() -> Vec<V3> {
    [[1.0, 0.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, -1.0]]
        .into_iter()
        .map(|p| scale(p, 1.2))
        .collect()
}

/// A regular dodecahedron, a face front: the face whose normal is
/// (0, φ, 1) turned to the viewer, the ten others in rings about the
/// front and the back. (Its face normals are (0, ±φ, ±1) and their
/// kin — not (0, ±1, ±φ), which are directions of its vertices: a turn
/// by one of those had put a face at the front by luck.)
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
    // Turned about x, by the angle of (φ, 1), so that face is at the
    // front.
    let turn = Quat::from_axis_angle([1.0, 0.0, 0.0], phi.atan());
    v.iter().map(|p| turn.rotate(*p)).collect()
}

/// A die with every corner cut off a third of the way along its
/// edges: where a corner was, a small face — a triangle, where three
/// edges meet at a corner; a square, where four — and each of the
/// die's own faces with twice as many corners as it had. (An edge is
/// two vertices as near as any two are.)
fn truncate(vertices: &[V3]) -> Vec<V3> {
    let near = |a: V3, b: V3| length(sub(a, b));
    let edge = (0..vertices.len())
        .flat_map(|i| (i + 1..vertices.len()).map(move |j| near(vertices[i], vertices[j])))
        .fold(f32::MAX, f32::min);
    let mut out = Vec::new();
    for (i, a) in vertices.iter().enumerate() {
        for b in vertices.iter().skip(i + 1) {
            if (near(*a, *b) - edge).abs() < 1e-3 * edge {
                out.push(add(*a, scale(sub(*b, *a), 1.0 / 3.0)));
                out.push(add(*b, scale(sub(*a, *b), 1.0 / 3.0)));
            }
        }
    }
    out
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
/// Where two faces lie the same way round, the nearer the front comes
/// first. To a ten-thousandth, and no minus zero: a normal is found
/// through cross products, it carries a rounding in its last places,
/// and a zero that is sometimes negative — which sorts below a
/// positive one, and put a cube's right-hand face before its front one.
fn order_key(normal: V3) -> (u8, f32, f32, f32) {
    let rank = if normal[1].abs() < 0.5 {
        0
    } else if normal[1] > 0.0 {
        1
    } else {
        2
    };
    let even = |a: f32| {
        let r = (a * 1e4).round();
        if r == 0.0 { 0.0 } else { r }
    };
    let around = normal[0].atan2(normal[2]).rem_euclid(TAU);
    let around = if around > TAU - 1e-3 { 0.0 } else { around };
    (rank, even(around), even(-normal[2]), even(-normal[1]))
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

    /// The faces of a die that are the seams — the fewest corners, the
    /// ones where a corner was cut off — and the big faces that carry
    /// the workspaces.
    fn split(die: &Die) -> (Vec<usize>, Vec<usize>) {
        let fewest = die.faces.iter().map(|f| f.outline.len()).min().unwrap_or(0);
        (0..die.faces.len()).partition(|&k| die.faces[k].outline.len() == fewest)
    }

    #[test]
    fn every_count_is_its_die() {
        // "each face would be the same (think soccer ball)": a die with
        // its corners cut off, a workspace to a big face; between, the
        // solid above with a big face to spare. (Name, faces, big, seams.)
        let table: Vec<(&str, usize, usize, usize)> = (2..=12)
            .map(|n| {
                let d = die_for(n, 1.6);
                if n == 2 {
                    return ("card", 2, 2, 0);
                }
                let (seams, bigs) = split(&d);
                (d.kind, d.faces.len(), bigs.len(), seams.len())
            })
            .collect();
        assert_eq!(
            table,
            [
                ("card", 2, 2, 0),
                ("truncated tetrahedron", 8, 4, 4),
                ("truncated tetrahedron", 8, 4, 4),
                ("truncated cube", 14, 6, 8),
                ("truncated cube", 14, 6, 8),
                ("truncated octahedron", 14, 8, 6),
                ("truncated octahedron", 14, 8, 6),
                ("truncated dodecahedron", 32, 12, 20),
                ("truncated dodecahedron", 32, 12, 20),
                ("truncated dodecahedron", 32, 12, 20),
                ("truncated dodecahedron", 32, 12, 20)
            ]
        );
        for n in 2..=12 {
            let d = die_for(n, 1.6);
            assert!(d.faces.iter().all(|f| f.outline.len() <= MAX_VERTICES), "{n}: the block holds every outline");
            assert!(d.faces.len() <= crate::gpu::CUBE_MAX_FACES, "{n}: the block holds every face");
            // The first face is the side nearest the front, front and
            // upright at its rest.
            let f = &d.faces[0];
            if n > 2 {
                let rank = |k: usize| if d.faces[k].normal[1].abs() < 0.5 { 0 } else if d.faces[k].normal[1] > 0.0 { 1 } else { 2 };
                assert!(d.faces.iter().enumerate().take_while(|(k, _)| d.faces[*k].outline.len() == f.outline.len()).all(|(k, g)| rank(k) != rank(0) || g.normal[2] <= f.normal[2] + 1e-4), "{n}: no face of its rank nearer the front than the first");
            }
            v_near(f.rest.rotate(f.normal), [0.0, 0.0, 1.0], "{n}: the first face faces the viewer");
            v_near(f.rest.rotate(f.up), [0.0, 1.0, 0.0], "{n}: its image upright");
            // Upright by the world: the world's own up, lying in the face.
            let world = normalize(sub([0.0, 1.0, 0.0], scale(f.normal, f.normal[1])));
            v_near(f.up, world, "{n}: and upright by the world");
        }
    }

    #[test]
    fn the_big_faces_are_all_the_same_and_so_are_the_seams() {
        // A corner cut off a third of the way along each of its edges:
        // each of the die's faces with twice the corners it had, and a
        // small face where each corner was — a triangle where three edges
        // met, a square where four. The big faces are all the same, the
        // seams all the same, and a seam is the smaller.
        for (n, corners, seam) in [(3usize, 6, 3), (5, 8, 3), (7, 6, 4), (9, 10, 3)] {
            for m in [n, n + 1] {
                let d = die_for(m, 1.6);
                let (seams, bigs) = split(&d);
                assert!(bigs.iter().all(|&k| d.faces[k].outline.len() == corners), "{m}: big faces of {corners} corners");
                assert!(seams.iter().all(|&k| d.faces[k].outline.len() == seam), "{m}: seams of {seam}");
                assert!(seams[0] > bigs[bigs.len() - 1], "{m}: the seams come after the big faces");
                let same = |a: usize, b: usize| {
                    near(area(&d.faces[a].outline), area(&d.faces[b].outline), &format!("{m}: faces {a} and {b}: the same area"));
                    near(d.faces[a].apothem, d.faces[b].apothem, &format!("{m}: faces {a} and {b}: as far from the centre"));
                };
                for &k in &bigs[1..] {
                    same(bigs[0], k);
                }
                for &k in &seams[1..] {
                    same(seams[0], k);
                }
                assert!(area(&d.faces[seams[0]].outline) < 0.5 * area(&d.faces[bigs[0]].outline), "{m}: a seam is the smaller");
                // And each face carries an image truly.
                for (i, f) in d.faces.iter().enumerate() {
                    let what = format!("{m}/{i}");
                    near(length(f.up), 1.0, &format!("{what}: the image's half-height"));
                    near(length(f.right), 1.6, &format!("{what}: and half-width, the aspect"));
                    for v in &f.outline {
                        near(dot(f.normal, *v), f.apothem, &format!("{what}: the outline's plane"));
                    }
                    v_near(f.rest.rotate(f.normal), [0.0, 0.0, 1.0], &format!("{what}: facing the viewer at its rest"));
                    v_near(f.rest.rotate(f.up), [0.0, 1.0, 0.0], &format!("{what}: its image upright"));
                    let middle = scale(f.outline.iter().copied().fold([0.0; 3], add), 1.0 / f.outline.len() as f32);
                    assert!(f.contains(middle) && f.contains(f.centre), "{what}: convex, wound from outside, the image's centre on it");
                }
            }
        }
    }

    #[test]
    fn the_faces_left_over_are_nobodys_and_underneath() {
        // 3, 5, 7 and 9, 10, 11 take the solid above them: the big faces
        // after the workspaces' are nobody's — the last of the big faces,
        // down or at the back — and the seams are nobody's after them.
        for (n, big) in [(3usize, 4), (5, 6), (7, 8), (9, 12), (10, 12), (11, 12)] {
            let d = die_for(n, 1.6);
            let (seams, bigs) = split(&d);
            assert_eq!(bigs.len(), big, "{n}: a die of {big}");
            let (_, spare) = bigs.split_at(n);
            assert!(spare.iter().all(|&k| d.faces[k].normal[1] < 0.0 || d.faces[k].normal[2] < 0.0), "{n}: the spare faces point down or back");
            assert!(seams.iter().all(|&k| k > *bigs.last().unwrap()), "{n}: and the seams last of all");
        }
    }

    #[test]
    fn the_camera_is_over_a_cut_corner_of_every_big_face() {
        // "From a corner, like a die on a table": the cube's one corner
        // view puts the camera over a seam — a cut corner — that the face
        // meets, for every big face of the die at rest, and from above
        // the image's top, so the face reads upright with its
        // neighbours around it.
        let angles = [70.53f32, 54.74, 54.74, 37.38];
        for (n, angle) in [4usize, 6, 8, 12].into_iter().zip(angles) {
            let d = die_for(n, 1.6);
            let (seams, bigs) = split(&d);
            assert!((d.corner.1.to_degrees() - angle).abs() < 0.05, "{n}: the corner's angle: {} vs {angle}", d.corner.1.to_degrees());
            near(length(d.corner.0), 1.0, &format!("{n}: its axis, unit"));
            for &k in &bigs {
                let f = &d.faces[k];
                let cam = camera(&d, k);
                let off = seams
                    .iter()
                    .filter(|&&s| meet(f, &d.faces[s]))
                    .map(|&s| normalize(d.faces[s].centre))
                    .fold(f32::MAX, |b, c| b.min(dot(c, cam).clamp(-1.0, 1.0).acos()));
                near(off, 0.0, &format!("{n}/{k}: the camera is over a seam the face meets"));
                // From above the image's top.
                let local = f.rest.rotate(cam);
                assert!(local[0] > -1e-3 && local[1] > 0.0 && local[2] > 0.0, "{n}/{k}: {local:?}");
            }
        }
        // A card has no corner: it is looked at square.
        let (_, angle) = die_for(2, 1.6).corner;
        assert_eq!(angle, 0.0);
    }

    #[test]
    fn a_die_is_whole_in_view_from_its_corner() {
        // Seen from its corner at the camera's nearest while the cube is
        // up — a half-height further back than the first face's plane,
        // which no zoom goes below — the die's widest vertex is just
        // inside the top of the view: whole at any zoom, and as large as
        // that allows. Further back (the default zoom), smaller.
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
        for n in [3usize, 4, 6, 8, 12] {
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
    fn a_cut_faces_edges_take_the_edges_of_the_screen() {
        // The morph on a cut face, seen plainly: a tetrahedron's side
        // with its corners cut off is a hexagon with a flat top and
        // bottom. The top of the screen is its top edge, a side of the
        // screen a side corner, and the screen's own corners land
        // part-way up the slanted edges: a rectangle's corners are not a
        // hexagon's. "It is OK if the real screen doesn't fit."
        let f = &faces(4)[0];
        let y = |p: V3| f.local(p)[1];
        let top = f.outline.iter().map(|v| y(*v)).fold(f32::MIN, f32::max);
        near(y(f.image_point(0.0, 1.0)), top, "the top of the screen is the hexagon's top edge");
        near(y(f.image_point(0.0, -1.0)), -top, "and its bottom the bottom edge");
        for x in [1.0, -1.0] {
            near(y(f.image_point(x, 0.0)), 0.0, "a side of the screen is a side corner of the hexagon");
            for s in [1.0, -1.0] {
                let at = y(f.image_point(x, s));
                assert!((0.4 * top..0.6 * top).contains(&at.abs()), "the screen's corner ({x}, {s}) part-way up a slanted edge: {at} against a top of {top}");
            }
        }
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
        for n in 3..=12 {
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
