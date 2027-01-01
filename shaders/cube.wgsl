// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

// cube — the monitor's workspaces on the sides of a solid, turned by
// the hand: the interactive cube (docs/ARCHITECTURE.md, "The cube").
// The geometry is original (`anim/die.rs`), and the look is
// hyprimate's cube's: its focal length (3.4), the bluish light on a
// face, the colours of its caps.
//
// The solid is an N-gon drum for N workspaces — "a cube can hold 6
// workspaces or an octagon hold 8": the sides are the workspaces —
// and six are the cube: four sides, the fifth and sixth on its top and
// bottom. Every side carries its workspace exactly: a rectangle of
// the screen's shape is the whole side, so that a side front-on at
// `dist` = `apothem + FOCAL` is the screen, pixel for pixel — the flat
// state the cube enters from and leaves to. A drum's ends are the
// solid's own, drawn here from the sides' corners in the die's colour;
// the cube's ends are faces, a square cap holding a wide screen, and
// while the cube is up the image is stretched to fill the cap —
// morphed to fit the face — and relaxes to the screen, pixel for
// pixel, as it lands.
//
// A face is turned to the front by the rotation that takes its image's
// right to the screen's right, its up to up, and its normal to the
// viewer (`anim/die.rs`: `rest`); the solid's orientation is one
// quaternion, and the hand turns it about the screen's own axes.
//
// While the cube is up the camera has a seat above the solid: viewed
// edge-on, a solid of screen-shaped sides is a rectangle, and only the
// top says what shape it is. The seat rises with the zoom (`out`: 0
// flat, so every face is still the screen) — and the solid recedes and
// fades to the black it stands against while a workspace goes and it
// re-forms around what is left.
//
// One instanced draw: an instance a face — its outline as a triangle
// fan in a triangle list, three vertices a triangle (twenty-four a
// face, for an outline of up to ten) — then, for a drum, an instance a
// wedge of its ends (three vertices a wedge), and one after them all
// for the black full-screen background the solid stands against,
// drawn first. A convex solid with its back faces culled in the vertex
// stage needs no depth buffer.

enable wgpu_binding_array;

struct Face {
    // the image's centre; w: its texture in the array (-1: none)
    centre: vec4<f32>,
    // the image's half-width vector; w: the outline's vertex count
    right: vec4<f32>,
    // the image's half-height vector; w: 1 when the scene is not
    // captured yet
    up: vec4<f32>,
    // outward; w: the plane's distance from the solid's centre
    normal: vec4<f32>,
    outline: array<vec4<f32>, 10>,
};

struct Uni {
    // the solid's orientation (x, y, z), the camera's distance
    view: vec4<f32>,
    // the orientation's w, the camera's seat (rad), the band's aspect,
    // the faces' brightness
    frame: vec4<f32>,
    // the band's share of the surface's height, its centre in clip
    // space, and the rows of a capture a face shows
    band: vec4<f32>,
    // the faces that carry a workspace (and so are drawn from the
    // block); whether the solid is a drum, whose ends are drawn from
    // the sides; the zoom (0 flat, 1 up)
    count: vec4<f32>,
    faces: array<Face, 12>,
};
@group(0) @binding(0) var<uniform> uni: Uni;
@group(0) @binding(1) var samp: sampler;
// The faces are a binding array, which lives in a bind group of its
// own: one texture per workspace, in ring order.
@group(1) @binding(0) var faces: binding_array<texture_2d<f32>, 12>;

struct VSOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) tex: u32,
    // 0 an image, 1 a blank face, 2 no workspace, 4 the background
    @location(1) @interpolate(flat) kind: u32,
    @location(2) light: f32,
    // Where the fragment is in the face's image: -1..1 inside it.
    @location(3) at: vec2<f32>,
    // The die's colour beyond the image.
    @location(4) @interpolate(flat) trim: vec3<f32>,
    // How far the image is stretched down the face to fill it while
    // the cube is up (1: as it is).
    @location(5) @interpolate(flat) stretch: f32,
};

// hyprimate's SOLID_FOCAL: the distance, in half-heights, at which a
// face front-on fills the screen.
const FOCAL: f32 = 3.4;

fn rot_x(p: vec3<f32>, a: f32) -> vec3<f32> {
    let c = cos(a);
    let s = sin(a);
    return vec3<f32>(p.x, c * p.y - s * p.z, s * p.y + c * p.z);
}

// A quaternion's turn.
fn qrot(p: vec3<f32>, v: vec3<f32>, w: f32) -> vec3<f32> {
    let t = 2.0 * cross(v, p);
    return p + w * t + cross(v, t);
}

// Body → the camera's frame: the solid's orientation, then the seat
// about the camera's own right axis.
fn to_view(p: vec3<f32>) -> vec3<f32> {
    return rot_x(qrot(p, uni.view.xyz, uni.frame.x), uni.frame.y);
}

fn gone() -> VSOut {
    var o: VSOut;
    o.pos = vec4<f32>(3.0, 3.0, 0.0, 1.0);
    o.tex = 0u;
    o.kind = 0u;
    o.light = 0.0;
    o.at = vec2<f32>(0.0);
    o.trim = vec3<f32>(0.0);
    o.stretch = 1.0;
    return o;
}

// y is up in clip space and down in a capture; a face's image is the
// band's height, so its half-height is the band's.
fn project(v: vec3<f32>) -> vec4<f32> {
    let depth = max(uni.view.w - v.z, 0.05);
    return vec4<f32>(
        FOCAL / uni.frame.z * v.x / depth,
        uni.band.y + uni.band.x * FOCAL * v.y / depth,
        0.0,
        1.0
    );
}

@vertex
fn vs(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VSOut {
    let n = u32(uni.count.x + 0.5);
    // A drum's plain ends: a wedge a side, an end at a time, after the
    // faces that carry workspaces.
    let wedges = select(0u, 2u * n, uni.count.y > 0.5);
    if (ii >= n + wedges) {
        if (vi >= 3u) {
            return gone();
        }
        var o: VSOut;
        let pos = select(select(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vi == 1u), vec2<f32>(-1.0, 3.0), vi == 2u);
        o.pos = vec4<f32>(pos, 0.0, 1.0);
        o.tex = 0u;
        o.kind = 4u;
        o.light = 0.0;
        o.at = vec2<f32>(0.0);
        o.trim = vec3<f32>(0.0);
        o.stretch = 1.0;
        return o;
    }
    if (ii >= n) {
        // A wedge of an end: the centre, and the side's two corners on
        // that end, in the outline's order.
        if (vi >= 3u) {
            return gone();
        }
        let j = ii - n;
        let bottom = j >= n;
        let side = j - select(0u, n, bottom);
        let f = uni.faces[side];
        let count = u32(f.right.w + 0.5);
        let height = select(1.0, -1.0, bottom);
        var a = 0u;
        for (var i = 0u; i < count; i = i + 1u) {
            if (f.outline[i].y * height > 0.0 && f.outline[(i + 1u) % count].y * height > 0.0) {
                a = i;
            }
        }
        let normal = vec3<f32>(0.0, height, 0.0);
        let seen = to_view(normal);
        if (seen.z <= 0.0) {
            return gone();
        }
        var p = vec3<f32>(0.0, height, 0.0);
        if (vi > 0u) {
            let v = f.outline[(a + vi - 1u) % count].xyz;
            p = vec3<f32>(v.x, height, v.z);
        }
        var o: VSOut;
        o.pos = project(to_view(p));
        o.tex = 0u;
        o.kind = 2u;
        o.light = light_on(seen) * uni.frame.w;
        o.at = vec2<f32>(0.0);
        o.trim = mix(vec3<f32>(0.14, 0.17, 0.20), vec3<f32>(0.19, 0.23, 0.26), normal.y * 0.5 + 0.5);
        o.stretch = 1.0;
        return o;
    }
    let f = uni.faces[ii];
    let count = u32(f.right.w + 0.5);
    // The outline as a triangle fan, in a triangle list: triangle
    // `vi / 3` is (0, t + 1, t + 2) — (0, 1, 2), (0, 2, 3) … — and
    // past the outline's last there is nothing to draw.
    let t = vi / 3u;
    let c = vi % 3u;
    if (t + 2u >= count) {
        return gone();
    }
    let k = select(0u, t + c, c > 0u);
    // Culled when its back is to the camera.
    if (to_view(f.normal.xyz).z <= 0.0) {
        return gone();
    }
    let p = f.outline[k].xyz;
    var o: VSOut;
    o.pos = project(to_view(p));
    // The fragment's place in the image is an affine function of its
    // place on the face, so it interpolates exactly.
    let d = p - f.centre.xyz;
    o.at = vec2<f32>(
        dot(d, f.right.xyz) / dot(f.right.xyz, f.right.xyz),
        dot(d, f.up.xyz) / dot(f.up.xyz, f.up.xyz)
    );
    o.tex = u32(max(f.centre.w, 0.0));
    // 0 an image, 1 a face whose scene is not captured, 2 a face with
    // no workspace.
    o.kind = select(select(0u, 1u, f.up.w > 0.5), 2u, f.centre.w < 0.0);
    o.light = light_on(to_view(f.normal.xyz)) * uni.frame.w;
    o.trim = mix(vec3<f32>(0.14, 0.17, 0.20), vec3<f32>(0.19, 0.23, 0.26), f.normal.y * 0.5 + 0.5);
    // The cube's cap is square and the screen is not: while the cube is
    // up the image is stretched down the cap to fill it — morphed to
    // fit the face — and relaxes to the screen as it lands (`out`).
    let cap = abs(f.normal.y) > 0.99;
    o.stretch = select(1.0, 1.0 + (uni.frame.z - 1.0) * uni.count.z, cap);
    return o;
}

// A key light from the camera's upper left; a face turned away falls to
// its floor but never to black.
fn light_on(n_view: vec3<f32>) -> f32 {
    let l = normalize(vec3<f32>(-0.35, 0.5, 0.8));
    return 0.58 + 0.42 * max(0.0, dot(normalize(n_view), l));
}

@fragment
fn fs(in: VSOut) -> @location(0) vec4<f32> {
    if (in.kind == 4u) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    if (in.kind == 1u) {
        // hyprimate's blank face.
        return vec4<f32>(vec3<f32>(0.86, 0.95, 1.0) * (0.28 + 0.26 * in.light), 1.0);
    }
    let at = vec2<f32>(in.at.x, in.at.y / in.stretch);
    if (in.kind == 2u || max(abs(at.x), abs(at.y)) > 1.0) {
        // No workspace, or beyond the image: the die's colour.
        return vec4<f32>(in.trim * in.light, 1.0);
    }
    let rows = uni.band.zw;
    let uv = vec2<f32>((at.x + 1.0) * 0.5, rows.x + (1.0 - (at.y + 1.0) * 0.5) * (rows.y - rows.x));
    return vec4<f32>(textureSampleLevel(faces[in.tex], samp, uv, 0.0).rgb * in.light, 1.0);
}
