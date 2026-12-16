// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

// ghost — draw a captured window texture inside its rect.
//
// One fullscreen triangle; the fragment shader crops to `rect` (buffer
// pixels) and samples the capture with explicit LOD 0 (1:1 pixel
// mapping, no derivatives — safe in non-uniform flow). Output is
// premultiplied for the PreMultiplied composite mode.

struct Uni {
    rect: vec4<f32>,    // x, y, w, h in buffer pixels
    overlay: vec4<f32>, // overlay_w, overlay_h, alpha, unused
};

@group(0) @binding(0) var<uniform> uni: Uni;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

struct VSOut {
    @builtin(position) pos: vec4<f32>,
};

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VSOut {
    var p = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var out: VSOut;
    out.pos = vec4<f32>(p[i], 0.0, 1.0);
    return out;
}

@fragment
fn fs(in: VSOut) -> @location(0) vec4<f32> {
    let r = uni.rect;
    let p = in.pos.xy;
    if (p.x < r.x || p.y < r.y || p.x >= r.x + r.z || p.y >= r.y + r.w) {
        return vec4<f32>(0.0);
    }
    let uv = (p - r.xy) / r.zw;
    let c = textureSampleLevel(tex, samp, uv, 0.0);
    let a = c.a * uni.overlay.z;
    return vec4<f32>(c.rgb * a, a);
}
