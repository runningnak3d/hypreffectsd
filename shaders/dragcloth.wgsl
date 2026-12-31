// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: Apache-2.0
//
// The drag cloth's lit sheet, after hyprimate's cloth.vert / cloth.frag
// (JustinBacher/hyprimate, Apache-2.0): area-weighted normals per
// vertex, a light from the upper left, shadows only (shine is 0 by
// default), and the same quantized ramp. Output is premultiplied for
// the overlay's blend mode.

// dragcloth — a solved sheet of the capture: 57×57 points, every
// vertex twice (front and back), triangles back to front.

struct Uni {
    box: vec4<f32>,    // the window: x, y, w, h in buffer pixels
    buffer: vec4<f32>, // overlay w, h; shading; shine
    bar_a: vec4<f32>,  // bars the sheet stays under (x, y, w, h; h = 0: none)
    bar_b: vec4<f32>,
};

@group(0) @binding(0) var<uniform> uni: Uni;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

struct VSOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) shade: f32,
};

@vertex
fn vs(@location(0) p: vec2<f32>, @location(1) n: vec3<f32>, @builtin(vertex_index) i: u32) -> VSOut {
    // The second copy of every vertex carries the flipped normal; the
    // texture coordinate comes from the grid index either way.
    let id = i % 3249u;
    var out: VSOut;
    out.uv = vec2<f32>(f32(id % 57u), f32(id / 57u)) / 56.0;

    // Sheet units to pixels: x in widths, y in heights, z in sqrt(w·h).
    let size = uni.box.zw;
    let d = sqrt(size.x * size.y);
    let nn = n * vec3<f32>(size.y * d, size.x * d, size.x * size.y);
    var shade = 0.0;
    let l = length(nn);
    if (l >= 1e-12 && uni.buffer.z > 0.0) {
        let light = normalize(vec3<f32>(-0.35, -0.55, 0.76));
        let diff = dot(nn / l, light) - light.z;
        let response = select(diff / (1.0 + light.z), diff / (1.0 - light.z), diff >= 0.0);
        let s = clamp(response * 1.8 * uni.buffer.z, -1.0, 1.0);
        shade = select(s, s * uni.buffer.w, s > 0.0);
    }
    out.shade = shade;

    // p is centered on the window, y from -0.5 at the rod down to 0.5.
    let pixel = uni.box.xy + (p + vec2<f32>(0.5, 0.5)) * size;
    let ndc = pixel / uni.buffer.xy * 2.0 - 1.0;
    out.pos = vec4<f32>(ndc.x, -ndc.y, 0.0, 1.0);
    return out;
}

fn under(p: vec2<f32>, bar: vec4<f32>) -> bool {
    return bar.w > 0.0 && p.x >= bar.x && p.x < bar.x + bar.z && p.y >= bar.y && p.y < bar.y + bar.w;
}

fn ramp(texel: f32) -> vec4<f32> {
    let shade = (texel - 128.0) / 127.0;
    let light = floor(max(shade, 0.0) * 114.75 + 0.5) / 255.0;
    let shadow = floor(max(-shade, 0.0) * 153.0 + 0.5) / 255.0;
    return vec4<f32>(vec3<f32>(light), light + shadow);
}

@fragment
fn fs(in: VSOut) -> @location(0) vec4<f32> {
    // The sheet is above everything; the window it stands for is under
    // the bars. Stay under them too.
    if (under(in.pos.xy, uni.bar_a) || under(in.pos.xy, uni.bar_b)) {
        discard;
    }
    // Raster interpolation can round a boundary uv just outside the
    // sheet; clamp to the edge as a clamp-to-edge sampler would.
    let c = textureSample(tex, samp, clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0)));
    let texel = 128.0 + in.shade * 127.0;
    let lower = floor(texel);
    let shade = mix(ramp(lower), ramp(lower + 1.0), fract(texel));
    // The window, darkened by the fold's shadow, premultiplied.
    return vec4<f32>(c.rgb * (1.0 - shade.a) * c.a, c.a);
}
