// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

// cube — the monitor's workspaces on the faces of a solid, turned by the
// hand: the interactive cube (docs/ARCHITECTURE.md, "The cube"). The
// geometry is original; the look is hyprimate's cube's — its focal
// length (3.4), the bluish light on a face, the colours of its caps.
//
// The solid: `n` faces around a vertical axis (a cube's four, an
// octagon's eight …), and a top and a bottom. Its shape is made from
// how many workspaces it carries: six are a cube — four around, the
// fifth on top, the sixth underneath, and the hand can roll it onto
// either — and any other count is a prism with exactly that many
// sides, each one workspace. The camera orbits the centre on a sphere:
// `yaw` around the axis, `pitch` above or below it, and further back
// while a workspace goes and the solid re-forms around what is left,
// every face fading to the black it stands against.
//
// One instanced draw: instances 0..n are the sides, n..2n the top's
// wedges, 2n..3n the bottom's, and the one after them the black
// full-screen background the solid stands against. A convex solid with
// its back faces culled in the vertex stage needs no depth buffer.
//
// Units: a side face's half-height is 1 and its half-width is the
// screen's aspect, so a side front-on at `dist` = `apothem + FOCAL` is
// the screen, pixel for pixel — and so is the middle band of a cap when
// it is front-on at `dist` = `1 + FOCAL`. Those are the flat states the
// cube enters from and leaves to. A cap's footprint is wider than the
// band (the solid is as deep as it is wide), so the rest of a cap is
// its plain colour.

enable wgpu_binding_array;

struct Uni {
    // yaw, pitch, dist, aspect (w/h)
    view: vec4<f32>,
    // n, step (the angle between sides), scale_y, center — the band's
    // share of the surface's height and its centre in clip space, for
    // a surface where the bars' rows are left alone.
    params: vec4<f32>,
    // uv0, uv1 — the rows of a capture a face shows (the band's); then
    // whether the top and the bottom carry a workspace at all.
    crop: vec4<f32>,
    // one per face: angle (the sides'), kind (0 an image, 1 blank), and
    // how bright the face is — 1, or fading while the solid re-forms;
    // the caps take theirs from their own index
    slices: array<vec4<f32>, 12>,
};
@group(0) @binding(0) var<uniform> uni: Uni;
@group(0) @binding(1) var samp: sampler;
// The faces are a binding array, which lives in a bind group of its own:
// the n sides, then the top, then the bottom.
@group(1) @binding(0) var faces: binding_array<texture_2d<f32>, 12>;

struct VSOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) face: u32,
    // 0 an image, 1 a blank side, 2 the top, 3 the bottom, 4 the background
    @location(2) @interpolate(flat) kind: u32,
    @location(3) light: f32,
    // A cap point's place on the footprint: where on the cap it is.
    @location(4) at: vec2<f32>,
};

// hyprimate's SOLID_FOCAL: the distance, in half-heights, at which a
// face front-on fills the screen.
const FOCAL: f32 = 3.4;

fn rot_x(p: vec3<f32>, a: f32) -> vec3<f32> {
    let c = cos(a);
    let s = sin(a);
    return vec3<f32>(p.x, c * p.y - s * p.z, s * p.y + c * p.z);
}

fn rot_y(p: vec3<f32>, a: f32) -> vec3<f32> {
    let c = cos(a);
    let s = sin(a);
    return vec3<f32>(c * p.x + s * p.z, p.y, -s * p.x + c * p.z);
}

// World → the camera's frame. Around the axis first; the pitch is about
// the camera's own right axis, so the solid rolls toward the viewer
// however it is turned — and at ±90° the top or the bottom is front.
fn to_view(p: vec3<f32>, yaw: f32, pitch: f32) -> vec3<f32> {
    return rot_x(rot_y(p, -yaw), pitch);
}

fn gone() -> VSOut {
    var o: VSOut;
    o.pos = vec4<f32>(3.0, 3.0, 0.0, 1.0);
    o.uv = vec2<f32>(0.0);
    o.face = 0u;
    o.kind = 0u;
    o.light = 0.0;
    o.at = vec2<f32>(0.0);
    return o;
}

fn project(v: vec3<f32>, dist: f32, aspect: f32, scale_y: f32, center: f32) -> vec4<f32> {
    let depth = max(dist - v.z, 0.05);
    let ndc = vec2<f32>(FOCAL / aspect * v.x / depth, FOCAL * v.y / depth);
    // y is up in clip space and down in a capture; the band's rows are
    // a slice of the surface.
    return vec4<f32>(ndc.x, center + scale_y * ndc.y, 0.0, 1.0);
}

@vertex
fn vs(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VSOut {
    let n = u32(uni.params.x + 0.5);
    if (ii >= 3u * n) {
        var o: VSOut;
        let pos = select(select(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vi == 1u), vec2<f32>(-1.0, 3.0), vi == 2u);
        o.pos = vec4<f32>(pos, 0.0, 1.0);
        o.uv = vec2<f32>(0.0);
        o.face = 0u;
        o.kind = 4u;
        o.light = 0.0;
        o.at = vec2<f32>(0.0);
        return o;
    }
    let step = uni.params.y;
    let aspect = uni.view.w;
    let yaw = uni.view.x;
    let pitch = uni.view.y;
    let dist = uni.view.z;
    // The apothem: where the sides meet.
    let apothem = aspect / tan(step * 0.5);

    let which = ii % n;
    let layer = ii / n;

    // A side's outward normal and its rightward tangent.
    let angle = uni.slices[which].x;
    let normal = vec3<f32>(sin(angle), 0.0, cos(angle));
    let tangent = vec3<f32>(cos(angle), 0.0, -sin(angle));
    let up = vec3<f32>(0.0, 1.0, 0.0);

    // Corners of a side's quad, half-height 1, half-width the aspect.
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, 1.0), vec2<f32>(1.0, -1.0),
        vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, -1.0), vec2<f32>(-1.0, -1.0));

    if (layer == 0u) {
        // A side: culled when its back is to the camera.
        let n_view = to_view(normal, yaw, pitch);
        if (n_view.z <= 0.0) {
            return gone();
        }
        let c = corners[vi];
        let p = apothem * normal + c.x * aspect * tangent + c.y * up;
        let v = to_view(p, yaw, pitch);
        var o: VSOut;
        o.pos = project(v, dist, aspect, uni.params.z, uni.params.w);
        let uv0 = uni.crop.xy;
        o.uv = vec2<f32>((c.x + 1.0) * 0.5, uv0.x + (1.0 - c.y) * 0.5 * (uv0.y - uv0.x));
        o.face = which;
        o.kind = u32(uni.slices[which].y + 0.5);
        o.light = light_on(n_view) * uni.slices[which].z;
        o.at = vec2<f32>(0.0);
        return o;
    }

    // The caps: the top seen from above the solid, the base from below.
    let camera_y = dist * sin(pitch);
    let crown = layer == 1u;
    if ((crown && camera_y <= 1.0) || (!crown && camera_y >= -1.0)) {
        return gone();
    }
    // vi 0, 1, 2: the centre, this side's left corner, its right; the
    // rest degenerate. Each wedge covers the triangle above (or below)
    // one side; neighbours share an edge, so together they close it.
    if (vi > 2u) {
        return gone();
    }
    let height = select(-1.0, 1.0, crown);
    var p: vec3<f32>;
    if (vi == 0u) {
        p = vec3<f32>(0.0, height, 0.0);
    } else if (vi == 1u) {
        p = apothem * normal - aspect * tangent + height * up;
    } else {
        p = apothem * normal + aspect * tangent + height * up;
    }
    let v = to_view(p, yaw, pitch);
    var o: VSOut;
    o.pos = project(v, dist, aspect, uni.params.z, uni.params.w);
    o.uv = vec2<f32>(0.0);
    o.face = select(n + 1u, n, crown);
    o.kind = select(3u, 2u, crown);
    o.light = light_on(to_view(up * height, yaw, pitch)) * uni.slices[select(n + 1u, n, crown)].z;
    o.at = p.xz;
    return o;
}

// A key light from the camera's upper left; a face turned away falls to
// its floor but never to black.
fn light_on(n_view: vec3<f32>) -> f32 {
    let l = normalize(vec3<f32>(-0.35, 0.5, 0.8));
    return 0.58 + 0.42 * max(0.0, dot(normalize(n_view), l));
}

// A cap's pixel: the workspace, 1:1 across the band the screen will be
// flat on it — x across, and front-to-back within ±1 — and the cap's
// colour beyond it. The top's image has its top edge at the back; the
// bottom's at the front: each is upright when rolled onto.
fn cap_rgb(at: vec2<f32>, aspect: f32, face: u32, crown: bool, light: f32) -> vec3<f32> {
    let uv01 = uni.crop.xy;
    if (abs(at.y) > 1.0) {
        return select(vec3<f32>(0.14, 0.17, 0.20), vec3<f32>(0.19, 0.23, 0.26), crown) * light;
    }
    let u = (at.x + aspect) / (2.0 * aspect);
    let v = select((1.0 - at.y) * 0.5, (at.y + 1.0) * 0.5, crown);
    let uv = vec2<f32>(u, uv01.x + v * (uv01.y - uv01.x));
    return textureSampleLevel(faces[face], samp, uv, 0.0).rgb * light;
}

@fragment
fn fs(in: VSOut) -> @location(0) vec4<f32> {
    let n = u32(uni.params.x + 0.5);
    let aspect = uni.view.w;
    var rgb: vec3<f32>;
    if (in.kind == 0u) {
        rgb = textureSampleLevel(faces[in.face], samp, in.uv, 0.0).rgb * in.light;
    } else if (in.kind == 1u) {
        // A side whose scene is not captured yet: hyprimate's blank face.
        rgb = vec3<f32>(0.86, 0.95, 1.0) * (0.28 + 0.26 * in.light);
    } else if (in.kind == 2u) {
        // The top: a workspace when there is one on it, its colour otherwise.
        if (uni.crop.z > 0.5) {
            rgb = cap_rgb(in.at, aspect, n, true, in.light);
        } else {
            rgb = vec3<f32>(0.19, 0.23, 0.26) * in.light;
        }
    } else if (in.kind == 3u) {
        if (uni.crop.w > 0.5) {
            rgb = cap_rgb(in.at, aspect, n + 1u, false, in.light);
        } else {
            rgb = vec3<f32>(0.14, 0.17, 0.20) * in.light;
        }
    } else {
        rgb = vec3<f32>(0.0);
    }
    return vec4<f32>(rgb, 1.0);
}
