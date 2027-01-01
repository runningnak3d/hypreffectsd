// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

// cube — the monitor's workspaces on the faces of a die, turned by the
// hand: the interactive cube (docs/ARCHITECTURE.md, "The cube"). The
// geometry is original — dice (`anim/die.rs`): a tetrahedron for four
// workspaces, a pyramid for five, the cube for six, an octahedron for
// eight, prisms with working ends between — and the look is hyprimate's
// cube's: its focal length (3.4), the bluish light on a face, the
// colours of its caps.
//
// Every face carries its workspace full-size: a rectangle of the
// screen's shape, centred where the perpendicular from the solid's
// centre meets the face. The rest of the face is the die's colour. The
// solid is scaled so the tightest face holds its rectangle, and a face
// front-on at `dist` = `apothem + FOCAL` shows that rectangle as the
// screen, pixel for pixel — the flat state the cube enters from and
// leaves to. A face is turned to the front by the rotation that takes
// its image's right to the screen's right, its up to up, and its
// normal to the viewer (`anim::die.rs`: `rest`); the solid's
// orientation is one quaternion, and the hand turns it about the
// screen's own axes.
//
// While the cube is up the camera has a seat above the solid: viewed
// edge-on, every prism of screen-shaped faces is a rectangle, and only
// the top says what shape it is. The seat rises with the zoom (`out`:
// 0 flat, so every face is still the screen) — and the solid recedes
// and fades to the black it stands against while a workspace goes and
// it re-forms around what is left.
//
// A face's scene is two textures: what it was raised with — its
// workspace, wallpaper and all — and, while the cube is up, a live
// layer (`live.rs`): the workspace's windows as they are now, on a
// transparent ground, captured in a mode that has no layer-shell
// surface in it, the overlay included. The layer goes over the scene
// where it has anything; a face with no layer composites with a
// transparent 1×1 texture, and shows the scene as it was.
//
// One instanced draw: an instance a face — its outline as a triangle
// fan in a triangle list, three vertices a triangle (twenty-four a
// face, for an outline of up to ten) — and one after them for the
// black full-screen background the solid stands against, drawn first. A convex solid with its back faces culled in the vertex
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
    // how many faces the solid has
    count: vec4<f32>,
    faces: array<Face, 12>,
};
@group(0) @binding(0) var<uniform> uni: Uni;
@group(0) @binding(1) var samp: sampler;
// The faces are a binding array, which lives in a bind group of its
// own: one texture per workspace, in ring order.
@group(1) @binding(0) var faces: binding_array<texture_2d<f32>, 12>;
// The live layers, in a bind group of their own for the same reason.
@group(2) @binding(0) var live: binding_array<texture_2d<f32>, 12>;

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
    if (ii >= n) {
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
        return o;
    }
    let f = uni.faces[ii];
    let count = u32(f.right.w + 0.5);
    // The outline as a triangle fan, in a triangle list: triangle
    // `vi / 3` is (0, t + 1, t + 2) — (0, 1, 2), (0, 2, 3) … — and
    // past the outline's last there is nothing to draw.
    let t = vi / 3u;
    let c = vi % 3u;
    if (t >= count - 2u) {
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
    // no workspace (the tetrahedron's dark base).
    o.kind = select(select(0u, 1u, f.up.w > 0.5), 2u, f.centre.w < 0.0);
    o.light = light_on(to_view(f.normal.xyz)) * uni.frame.w;
    o.trim = mix(vec3<f32>(0.14, 0.17, 0.20), vec3<f32>(0.19, 0.23, 0.26), f.normal.y * 0.5 + 0.5);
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
    if (in.kind == 2u || max(abs(in.at.x), abs(in.at.y)) > 1.0) {
        // No workspace, or beyond the image: the die's colour.
        return vec4<f32>(in.trim * in.light, 1.0);
    }
    let rows = uni.band.zw;
    let uv = vec2<f32>((in.at.x + 1.0) * 0.5, rows.x + (1.0 - (in.at.y + 1.0) * 0.5) * (rows.y - rows.x));
    let scene = textureSampleLevel(faces[in.tex], samp, uv, 0.0);
    let now = textureSampleLevel(live[in.tex], samp, uv, 0.0);
    // Straight alpha: the windows where they are, the scene elsewhere.
    return vec4<f32>(mix(scene.rgb, now.rgb, now.a) * in.light, 1.0);
}
