// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

// cube — the monitor's workspaces on the faces of a solid, turned by
// the hand: the interactive cube (docs/ARCHITECTURE.md, "The cube").
// The geometry is original (`anim/die.rs`), and the look is
// hyprimate's cube's: its focal length (3.4), the bluish light on a
// face, the colours of its caps.
//
// The solids are true polyhedra with a workspace to a face: four a
// tetrahedron — "a true pyramid" — six the cube he named, any other
// count a pyramid with that many faces. A face need not be a
// rectangle: its image is morphed to fit it (`image_place`). One ray
// from the image's centre through the fragment meets the image
// rectangle's edge and the face's outline, and the image is stretched
// by that ratio — the whole screen onto a triangle, its top narrowed
// to the apex. "It is OK if the real screen doesn't fit", he said: the
// stretch is plain, and nothing is cropped.
//
// The one place it must fit is the instant the cube leaves the real
// screen and the instant it lands on it — the overlay is opaque, and
// a face that was not the screen there would flash. So the face the
// cube is leaving or landing on is drawn with its outline relaxed
// toward its image rectangle, until flat it is the screen, pixel for
// pixel (`anim/die.rs`: `landing_outline`; the CPU writes the outline
// each face is drawn with). It stays in its plane, in front of every
// other face, and goes down last.
//
// A face is turned to the front by the rotation that takes its image's
// right to the screen's right, its up to up, and its normal to the
// viewer (`anim/die.rs`: `rest`); the solid's orientation is one
// quaternion, and the hand turns it about the screen's own axes.
//
// While the cube is up the camera has a seat above the solid: a
// pyramid seen from the horizon hides its shape. The seat rises with
// the zoom (`frame.y`, from the CPU) and is none flat, so every face
// is still the screen — and the solid recedes and fades to the black
// it stands against while a workspace goes and it re-forms around
// what is left.
//
// One instanced draw a face — its outline as triangles about its
// image's centre, three vertices a triangle — and one before them for
// the black full-screen background the solid stands against. A convex
// solid needs no depth buffer with its back faces culled in the vertex
// stage; a landing face swelling into the screen is not convex, so the
// faces are drawn far to near and that one last
// (`CubeCore::draw_order`).

enable wgpu_binding_array;

struct Face {
    // the image's centre; w: its texture in the array (-1: none)
    centre: vec4<f32>,
    // the image's half-width vector (the aspect long); w: the
    // outline's vertex count
    right: vec4<f32>,
    // the image's half-height vector (a unit); w: 1 when the scene
    // is not captured yet
    up: vec4<f32>,
    // outward; w: the plane's distance from the solid's centre
    normal: vec4<f32>,
    // xyz an outline vertex as the face is drawn this frame (the CPU
    // relaxes the one the cube is leaving or landing on); w spare
    outline: array<vec4<f32>, 12>,
};

struct Uni {
    // the solid's orientation (x, y, z), the camera's distance
    view: vec4<f32>,
    // the orientation's w, the camera's seat (rad), the band's aspect,
    // the faces' brightness
    frame: vec4<f32>,
    // the camera's corner view, a quaternion: its vector and its
    // scalar (`CubeCore::seat`)
    seat: vec4<f32>,
    // the band's share of the surface's height, its centre in clip
    // space, and the rows of a capture a face shows
    band: vec4<f32>,
    // how many faces the block holds; the rest spare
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
    // The face's own index in the block (`uni.faces`), which the
    // fragment reads its outline back by.
    @location(5) @interpolate(flat) face: u32,
};

// hyprimate's SOLID_FOCAL: the distance, in half-heights, at which a
// face front-on fills the screen.
const FOCAL: f32 = 3.4;

// A quaternion's turn.
fn qrot(p: vec3<f32>, v: vec3<f32>, w: f32) -> vec3<f32> {
    let t = 2.0 * cross(v, p);
    return p + w * t + cross(v, t);
}

// Body → the camera's frame: the solid's orientation, then the
// camera's corner view — the camera's own, so it stays put while the
// hand turns the die.
fn to_view(p: vec3<f32>) -> vec3<f32> {
    return qrot(qrot(p, uni.view.xyz, uni.frame.x), uni.seat.xyz, uni.seat.w);
}

// A point of the face in its image's units: across by the half-width,
// up by the half-height, from the image's centre.
fn local(p: vec3<f32>, f: Face) -> vec2<f32> {
    let d = p - f.centre.xyz;
    return vec2<f32>(dot(d, normalize(f.right.xyz)) / length(f.right.xyz), dot(d, normalize(f.up.xyz)));
}

// Where the image rectangle's edge meets the ray from its centre
// through `at`: the first of its two bounds the ray reaches.
fn rect_radius(at: vec2<f32>) -> f32 {
    return 1.0 / max(max(abs(at.x), abs(at.y)), 1e-6);
}

// Where the face's outline meets that ray: the nearest edge along it.
fn outline_radius(at: vec2<f32>, f: Face) -> f32 {
    let count = u32(f.right.w + 0.5);
    var best = 1e9;
    for (var i = 0u; i < count; i = i + 1u) {
        let a = local(f.outline[i].xyz, f);
        let b = local(f.outline[(i + 1u) % count].xyz, f);
        let e = b - a;
        let den = at.x * e.y - at.y * e.x;
        if (abs(den) < 1e-7) {
            continue;
        }
        let t = (a.x * e.y - a.y * e.x) / den;
        let s = (a.x * at.y - a.y * at.x) / den;
        if (t > 0.0 && s >= -1e-4 && s <= 1.0 + 1e-4) {
            best = min(best, t);
        }
    }
    // A ray that met no edge (rounding, dead on a corner): its own length.
    return select(best, length(at), best > 1e8);
}

// The one rule. Along a ray from the image's centre, the face's
// outline is at `t_p` and the image rectangle's edge at `t_r`: a
// fragment of the face shows the image `t_r / t_p` of the way out — so
// the image's edge is the outline, and the image fills the face,
// whatever its shape.
fn image_place(at: vec2<f32>, t_p: f32, t_r: f32) -> vec2<f32> {
    return at * (t_r / max(t_p, 1e-6));
}

fn gone() -> VSOut {
    var o: VSOut;
    o.pos = vec4<f32>(3.0, 3.0, 0.0, 1.0);
    o.tex = 0u;
    o.kind = 0u;
    o.light = 0.0;
    o.at = vec2<f32>(0.0);
    o.trim = vec3<f32>(0.0);
    o.face = 0u;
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
        o.face = 0u;
        return o;
    }
    let f = uni.faces[ii];
    let count = u32(f.right.w + 0.5);
    // The outline about the image's centre, a triangle each: triangle
    // `vi / 3` is (centre, k, k + 1), and past the outline's last
    // there is nothing to draw. From the centre, not a fan from a
    // corner: a face relaxing into the screen is not convex, and every
    // outline is star-shaped about its image's centre.
    let t = vi / 3u;
    let c = vi % 3u;
    if (t >= count) {
        return gone();
    }
    let k = (t + c + count - 1u) % count;
    // Culled when its back is to the camera: the camera is not on the
    // outward side of the face's plane. (The normal's direction alone
    // would do for a face square to the view; from where the camera
    // is, a face far round the side has already turned its back.) In
    // the camera's frame the camera is on its own axis, `dist` out.
    let camera = vec3<f32>(0.0, 0.0, uni.view.w);
    if (dot(to_view(f.normal.xyz), camera - to_view(f.centre.xyz)) <= 0.0) {
        return gone();
    }
    let p = select(f.centre.xyz, f.outline[k].xyz, c > 0u);
    var o: VSOut;
    o.pos = project(to_view(p));
    // The fragment's place in the image's units is an affine function
    // of its place on the face, so it interpolates exactly.
    o.at = local(p, f);
    o.tex = u32(max(f.centre.w, 0.0));
    // 0 an image, 1 a face whose scene is not captured, 2 a face with
    // no workspace.
    o.kind = select(select(0u, 1u, f.up.w > 0.5), 2u, f.centre.w < 0.0);
    o.light = light_on(to_view(f.normal.xyz)) * uni.frame.w;
    o.trim = mix(vec3<f32>(0.14, 0.17, 0.20), vec3<f32>(0.19, 0.23, 0.26), f.normal.y * 0.5 + 0.5);
    o.face = ii;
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
    if (in.kind == 2u) {
        // No workspace: the die's colour.
        return vec4<f32>(in.trim * in.light, 1.0);
    }
    // The image, morphed to fit the face as it is drawn: one ray from
    // the image's centre through the fragment, to the face's outline
    // and to the image rectangle's edge.
    let f = uni.faces[in.face];
    let at = image_place(in.at, outline_radius(in.at, f), rect_radius(in.at));
    if (max(abs(at.x), abs(at.y)) > 1.0 + 1e-3) {
        // Nowhere, on an outline star-shaped about the image's centre:
        // a rounding's guard.
        return vec4<f32>(in.trim * in.light, 1.0);
    }
    let rows = uni.band.zw;
    let uv = vec2<f32>(clamp((at.x + 1.0) * 0.5, 0.0, 1.0), rows.x + (1.0 - clamp((at.y + 1.0) * 0.5, 0.0, 1.0)) * (rows.y - rows.x));
    return vec4<f32>(textureSampleLevel(faces[in.face], samp, uv, 0.0).rgb * in.light, 1.0);
}
