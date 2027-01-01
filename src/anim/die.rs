// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The solids behind the cube: true polyhedra, a workspace to a face.
//!
//! Brian's, in order. "a cube can hold 6 workspaces or an octagon hold
//! 8"; "By pentagon, I mean like a 5 sided dice, or 4 or 6, etc.";
//! "that still isn't a true septagon. Can you create a true 3D object
//! with each of the workspaces on the faces (morphed to fit the
//! face)?"; and of an N-sided drum, whose ends carried nothing: "it is
//! still just a carousel" — "we are down to just 3 for a true
//! pyramid", then four, "to make it easier".
//!
//! So: every face is a workspace, and a face need not be a rectangle.
//! Four are a tetrahedron — the pyramid of three sides and a base. Six
//! are the cube. Any other count is a pyramid with that many faces:
//! five a square pyramid, seven a hexagonal one, three a tetrahedron
//! standing on a base that is the solid's own. Two are a card. (The
//! octahedron and the dodecahedron were here for eight and twelve;
//! "a LOT of math … especially things like a dodecahedron", he said,
//! and the same ray meets a pentagon as meets a triangle, but a
//! pyramid reads at a glance.)
//!
//! What lets a triangle hold a screen is the morph (`DieFace::place`
//! and `body`, the shader's `image_place`): the image is stretched
//! radially out to the face's outline — along every ray from the
//! image's centre, the rectangle's edge is at one radius and the
//! polygon's at another — whole and uncropped. "It is OK if the real
//! screen doesn't fit", he said. The one place it must fit is the
//! instant the cube leaves the real screen and lands on it: there the
//! face's outline relaxes toward its image rectangle
//! (`DieFace::landing_outline`) until, flat, it is the screen, pixel
//! for pixel.
//!
//! A solid is given by its vertices alone. Its faces are the planes
//! through three of them that every other vertex lies behind — true
//! of a face of any convex solid, and of nothing else — with their
//! vertices ordered around the outward normal. The faces are listed
//! slanted sides first (around from the front), then upward faces,
//! then downward ones, so the first face is front and upright at the
//! identity and a pyramid's base is its last. The cube is the cube;
//! any other solid is scaled until its furthest face reaches no
//! further than [`REACH`], so the whole solid is in view while the
//! cube is up, at any zoom.

use std::f32::consts::{PI, TAU};


/// The most vertices a face's outline has: the base of the pyramid of
/// twelve faces is a hendecagon.
pub const MAX_VERTICES: usize = 12;

/// The most vertices a face is drawn with: its outline, and the image
/// rectangle's four corners inserted while the cube lands on it.
pub const MAX_DRAWN_VERTICES: usize = MAX_VERTICES + 4;

/// How far a pyramid's furthest face may reach beyond its image's
/// centre, in the screen's half-heights: the screen's own reach and a
/// quarter. While the cube is up the camera is at least a half-height
/// further back than the screen's depth (`CubeCore::dist`), so from its
/// nearest that is still just inside the top of the view — the whole
/// solid in view at any zoom, and as large as that allows.
pub const REACH: f32 = 1.25;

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
    /// Every face, a workspace in order, slanted sides first, a base
    /// last — and for three workspaces a fourth, the pyramid's base,
    /// that is nobody's.
    pub faces: Vec<DieFace>,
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

/// What the pyramid of `m` sides is called.
fn pyramid(m: usize) -> &'static str {
    match m {
        4 => "square pyramid",
        6 => "hexagonal pyramid",
        7 => "heptagonal pyramid",
        8 => "octagonal pyramid",
        9 => "nonagonal pyramid",
        10 => "decagonal pyramid",
        _ => "hendecagonal pyramid",
    }
}

/// The solid for `workspaces` workspaces: a face apiece.
pub fn die_for(workspaces: usize, aspect: f32) -> Die {
    if workspaces == 2 {
        return Die { kind: "card", faces: card(aspect) };
    }
    // A pyramid of m sides has m + 1 faces. (The octahedron and the
    // dodecahedron were here; "a LOT of math … especially things like a
    // dodecahedron", he said, and a pyramid reads at a glance.)
    let (kind, vertices) = match workspaces {
        3 | 4 => ("tetrahedron", tetrahedron()),
        5 => (pyramid(4), pyramid_vertices(4)),
        6 => ("cube", prism(4, aspect)),
        7 => (pyramid(6), pyramid_vertices(6)),
        8 => (pyramid(7), pyramid_vertices(7)),
        9 => (pyramid(8), pyramid_vertices(8)),
        10 => (pyramid(9), pyramid_vertices(9)),
        11 => (pyramid(10), pyramid_vertices(10)),
        _ => (pyramid(11), pyramid_vertices(11)),
    };
    let faces_count = workspaces + usize::from(workspaces == 3);
    // The solid's centre is its vertices' mean, and the origin.
    let centre = scale(vertices.iter().copied().fold([0.0; 3], add), 1.0 / vertices.len() as f32);
    let vertices: Vec<V3> = vertices.iter().map(|p| sub(*p, centre)).collect();
    let mut faces = hull_faces(&vertices);
    faces.sort_by(|a, b| {
        let (ka, kb) = (order_key(a.0), order_key(b.0));
        ka.0.cmp(&kb.0).then_with(|| ka.1.total_cmp(&kb.1)).then_with(|| ka.2.total_cmp(&kb.2))
    });
    faces.truncate(faces_count);
    // The cube is the cube, its sides the screen exactly. Any other
    // solid is scaled until its furthest face reaches [`REACH`], no
    // further: the whole solid is in view while the cube is up, and
    // the workspace's image is stretched onto each face, smaller than
    // the screen or not. (By area first — every face the screen's area
    // — a tetrahedron's side stood three and a third half-heights tall,
    // and its apex ran off the top of the screen. "It is OK if the
    // real screen doesn't fit", he said.)
    let s = if workspaces == 6 {
        1.0
    } else {
        REACH / faces.iter().map(|(normal, poly)| reach(poly, *normal, aspect)).fold(0.0, f32::max).max(1e-6)
    };
    Die {
        kind,
        faces: faces
            .into_iter()
            .map(|(normal, poly)| {
                let poly: Vec<V3> = poly.iter().map(|p| scale(*p, s)).collect();
                let apothem = dot(normal, poly[0]);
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

/// How far a face reaches beyond its image's centre, in the image's
/// own units — the screen's half-height either way.
fn reach(poly: &[V3], normal: V3, aspect: f32) -> f32 {
    let (up, right) = axes(normal);
    let foot = scale(normal, dot(normal, poly[0]));
    poly.iter()
        .map(|v| {
            let d = sub(*v, foot);
            dot(d, up).abs().max(dot(d, right).abs() / aspect)
        })
        .fold(0.0, f32::max)
}

/// A face's area, by its triangles from the first vertex.
#[cfg(test)]
fn area(poly: &[V3]) -> f32 {
    (1..poly.len().saturating_sub(1))
        .map(|i| length(cross(sub(poly[i], poly[0]), sub(poly[i + 1], poly[0]))) * 0.5)
        .sum()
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

/// A regular tetrahedron on its base: three sides rising to an apex.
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

/// A pyramid on a regular `m`-gon: its sides rising to an apex a
/// circumradius above the base.
fn pyramid_vertices(m: usize) -> Vec<V3> {
    let r = 3.2 / (2.0 * (PI / m as f32).sin());
    let mut v: Vec<V3> = (0..m)
        .map(|j| {
            let a = (j as f32 + 0.5) * TAU / m as f32;
            [r * a.sin(), 0.0, r * a.cos()]
        })
        .collect();
    v.push([0.0, r, 0.0]);
    v
}

/// A right prism of four sides: the cube, a half-height tall, its side
/// faces the screen's shape and its caps square.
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
        v_near(a.then(b).rotate([0.2, 0.5, -0.9]), b.rotate(a.rotate([0.2, 0.5, -0.9])), "then");
        near(Quat::slerp(Quat::IDENTITY, b, 0.5).angle(), 0.65, "half-way is half the turn");
        let flipped = Quat { v: [-b.v[0], -b.v[1], -b.v[2]], w: -b.w };
        v_near(Quat::slerp(Quat::IDENTITY, flipped, 1.0).rotate([1.0, 0.0, 0.0]), b.rotate([1.0, 0.0, 0.0]), "the other spelling of the same rotation, all the way");
    }

    #[test]
    fn every_count_is_its_solid() {
        let kinds: Vec<&str> = (2..=12).map(|n| die_for(n, 1.6).kind).collect();
        assert_eq!(
            kinds,
            [
                "card",
                "tetrahedron",
                "tetrahedron",
                "square pyramid",
                "cube",
                "hexagonal pyramid",
                "heptagonal pyramid",
                "octagonal pyramid",
                "nonagonal pyramid",
                "decagonal pyramid",
                "hendecagonal pyramid"
            ]
        );
        for n in 2..=12 {
            let d = die_for(n, 1.6);
            // A face apiece — and for three, the pyramid's base besides.
            assert_eq!(d.faces.len(), n + usize::from(n == 3), "{n} workspaces");
            assert!(d.faces.iter().all(|f| f.outline.len() <= MAX_VERTICES), "{n}: the block holds every outline");
        }
    }

    #[test]
    fn every_face_is_convex_and_holds_its_image() {
        for n in 2..=12 {
            for (i, f) in faces(n).into_iter().enumerate() {
                let what = format!("{n}/{i}");
                near(length(f.up), 1.0, &format!("{what}: the image's half-height"));
                near(length(f.right), 1.6, &format!("{what}: and half-width, the aspect"));
                near(dot(f.up, f.right), 0.0, &format!("{what}: square"));
                near(dot(f.normal, f.up), 0.0, &format!("{what}: the normal off up"));
                near(dot(f.normal, f.right), 0.0, &format!("{what}: and off right"));
                near(length(f.normal), 1.0, &format!("{what}: unit"));
                assert!(f.outline.len() >= 3, "{what}: an outline");
                for v in &f.outline {
                    near(dot(f.normal, *v), f.apothem, &format!("{what}: the outline's plane"));
                }
                // Its rest rotation takes the image to the screen.
                v_near(f.rest.rotate(f.centre), [0.0, 0.0, f.apothem], &format!("{what}: the centre front"));
                v_near(f.rest.rotate(f.right), [1.6, 0.0, 0.0], &format!("{what}: right to the right"));
                v_near(f.rest.rotate(f.up), [0.0, 1.0, 0.0], &format!("{what}: up up"));
                v_near(f.rest.rotate(f.normal), [0.0, 0.0, 1.0], &format!("{what}: facing the viewer"));
                // Convex, wound from outside, and the image's centre
                // inside it: the morph's rays all start there.
                let middle = scale(f.outline.iter().copied().fold([0.0; 3], add), 1.0 / f.outline.len() as f32);
                assert!(f.contains(middle), "{what}: wound from outside");
                assert!(f.contains(f.centre), "{what}: the image's centre is on the face");
                assert!(f.apothem > 0.0 || n == 2, "{what}: the centre is inside the solid");
            }
        }
    }

    #[test]
    fn no_face_reaches_further_than_the_screen_and_a_quarter() {
        // A pyramid is scaled until its furthest face, about its image's
        // centre, reaches exactly [`REACH`]: the whole solid in view
        // while the cube is up, at any zoom, and as large as that
        // allows — the image stretched onto faces smaller than it. The
        // cube is the cube.
        for n in [3usize, 4, 5, 7, 8, 9, 10, 11, 12] {
            let die = die_for(n, 1.6);
            let reach: Vec<f32> = die.faces.iter().map(|f| reach(&f.outline, f.normal, 1.6)).collect();
            let most = reach.iter().copied().fold(0.0, f32::max);
            near(most, REACH, &format!("{n}: the furthest face reaches the limit"));
            assert!(reach.iter().all(|r| *r <= REACH + 2e-3), "{n}: and no face further: {reach:?}");
        }
        // And from the camera's nearest while up — a half-height back
        // from the screen's depth, which no zoom goes below — the top
        // of such a face is inside the view: its apex is on screen.
        let nearest = 3.4 + 1.0;
        assert!(REACH * 3.4 / nearest < 1.0, "the apex at the top of the view, not past it");
        let cube = die_for(6, 1.6);
        near(cube.faces[0].apothem, 1.6, "the cube is not scaled");
        assert!(reach(&cube.faces[4].outline, cube.faces[4].normal, 1.6) > 1.5, "and its caps reach past the screen, as caps do");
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
                let c = f.image_point(sx, sy);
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
    }

    #[test]
    fn a_pyramid_stands_on_its_base_and_its_last_face_is_the_base() {
        // "a true pyramid": the sides rise to an apex, and the base
        // comes last in the block.
        for (n, sides, base_edges) in [(3usize, 3usize, 3usize), (4, 3, 3), (5, 4, 4), (7, 6, 6), (12, 11, 11)] {
            let d = die_for(n, 1.6);
            assert_eq!(d.faces.len(), sides + 1, "{n}: {sides} sides and a base");
            for (i, f) in d.faces[..sides].iter().enumerate() {
                assert_eq!(f.outline.len(), 3, "{n}/{i}: a side is a triangle");
                assert!(f.normal[1] > 0.0, "{n}/{i}: a side looks up and out");
                assert!(f.up[1] > 0.5, "{n}/{i}: its image's up is toward the apex");
            }
            let base = &d.faces[sides];
            assert_eq!(base.outline.len(), base_edges, "{n}: the base's edges");
            v_near(base.normal, [0.0, -1.0, 0.0], &format!("{n}: the base points down"));
        }
        // Three workspaces: the base is nobody's — and a tetrahedron's
        // base is as big as its sides.
        let three = die_for(3, 1.6);
        near(area(&three.faces[3].outline), area(&three.faces[0].outline), "the base is a face like the rest");
    }

    #[test]
    fn the_image_is_morphed_to_the_face_and_back() {
        // One rule for every face, whatever its shape: a ray from the
        // image's centre meets the rectangle's edge at one fraction
        // and the outline's at another. So a place in the image is a
        // point on the face, and a point on the face is a place in the
        // image, and the corners of the image land on the outline.
        for n in [3usize, 4, 5, 7, 8, 12] {
            for (i, f) in faces(n).into_iter().enumerate() {
                for (x, y) in [(-0.9, -0.9), (0.9, -0.9), (0.9, 0.9), (-0.9, 0.9), (0.0, 0.0), (0.5, -0.3), (-0.6, 0.7)] {
                    let p = f.image_point(x, y);
                    assert!(f.contains(p), "{n}/{i}: the image's ({x}, {y}) is on the face");
                    let back = f.place(p, &f.outline);
                    near(back[0], x, &format!("{n}/{i}: back across"));
                    near(back[1], y, &format!("{n}/{i}: back up"));
                }
                // The image's corners are the outline's: on it, not
                // inside it by any margin the winding test can see.
                for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                    let p = f.image_point(x, y);
                    assert!(f.contains(p), "{n}/{i}: corner ({x}, {y}) on the outline");
                    let back = f.place(p, &f.outline);
                    near(back[0], x, &format!("{n}/{i}: the corner's place across"));
                    near(back[1], y, &format!("{n}/{i}: the corner's place up"));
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
        assert!(l[0] < -0.5 && r[0] > 0.5, "and the screen's bottom edge runs most of the base: {l:?}, {r:?}");
        // Every edge of the screen is on the outline.
        for (x, y) in [(-1.0, 1.0), (1.0, 1.0), (-1.0, 0.3), (1.0, 0.0), (-0.5, -1.0)] {
            assert!(f.contains(f.image_point(x, y)), "the screen's ({x}, {y}) is on the outline");
        }
        // And the rows narrow toward the apex — steadily, not to a
        // point: the screen's top edge lies along the two slanted edges
        // like a roof, and only its very middle is the apex. (At 90%
        // of the way up a row is half as wide as one near the bottom.)
        let span = |y: f32| length(sub(f.image_point(-1.0, y), f.image_point(1.0, y)));
        let (top, mid, low, bottom) = (span(0.9), span(0.5), span(0.0), span(-0.9));
        assert!(top < mid && mid < low && low < bottom, "narrower all the way up: {top}, {mid}, {low}, {bottom}");
        assert!(top < 0.55 * bottom && top > 0.45 * bottom, "the top rows about half the bottom's: {top} against {bottom}");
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
        for n in [2usize, 3, 4, 5, 6, 7, 8, 12] {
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
                // At rest, the outline itself — and so the face the
                // cube is not leaving or landing on is drawn as it is.
                assert_eq!(f.landing_outline(0.0), f.outline, "{what}: at rest, itself");
                // Flat, the outline is the rectangle: its four corners
                // are among its vertices, and its area is the image's.
                for c in [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]] {
                    assert!(
                        flat.iter().any(|v| sub2(f.local(*v), c).iter().all(|d| d.abs() < 1e-3)),
                        "{what}: flat, the image's corner {c:?}"
                    );
                }
                near(area(&flat), 4.0 * 1.6, &format!("{what}: flat, the image rectangle's area"));
                // And the image on it is the screen, unmorphed.
                for (x, y) in [(-0.7, 0.4), (0.5, -0.6), (0.99, 0.99), (0.0, -1.0)] {
                    let back = f.place(f.body([x, y], &flat), &flat);
                    near(back[0], x, &format!("{what}: flat, across"));
                    near(back[1], y, &format!("{what}: flat, up"));
                }
                // Part-way, a place in the image is on the face as
                // drawn then, and found there again.
                for (x, y) in [(-0.7, 0.4), (0.5, -0.6), (0.9, 0.0)] {
                    let back = f.place(f.body([x, y], &half), &half);
                    near(back[0], x, &format!("{what}: half-way, across"));
                    near(back[1], y, &format!("{what}: half-way, up"));
                }
            }
        }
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
