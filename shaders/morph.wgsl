// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

// morph — the `WinWin` effects: a window's capture travels from rect A
// (lv.rect) to rect B (lv.geom) while the real window hides under it.
//
// Kinds: the grid carries plain 0..1 uv; the vertex stage decides.
//
// cloth: the sheet moves like fabric picked up by its leading edge.
// The edge nearest the destination leaves first; every point behind it
// follows on a delay proportional to how far back it sits, so a wave
// runs front to back through the sheet. Mid-flight each point lifts
// toward the viewer (z) and ripples across the travel direction; the
// fabric is a touch brighter where it is in motion. With no travel
// (a resize in place) the wave runs from the far edge inward instead.

struct Morph {
    rect:     vec4<f32>,  // A: x, y, w, h (buffer px)
    out_time: vec4<f32>,  // overlay W, H, time_s, progress 0..1
    geom:     vec4<f32>,  // B: x, y, w, h (buffer px)
    params:   vec4<f32>,  // lag, lift_px, ripple_px, unused
    params2:  vec4<f32>,
    extra:    vec4<f32>,
};
@group(0) @binding(0) var<uniform> lv: Morph;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

const CAM_D: f32 = 2200.0;

fn to_clip(p: vec3<f32>) -> vec4<f32> {
    let w = lv.out_time.x;
    let h = lv.out_time.y;
    let persp = CAM_D / (CAM_D + p.z);
    let nx = (p.x - w * 0.5) / (w * 0.5) * persp;
    let ny = -(p.y - h * 0.5) / (h * 0.5) * persp;
    return vec4<f32>(nx, ny, p.z / CAM_D, 1.0);
}

fn sstep(a: f32, b: f32, x: f32) -> f32 {
    let t = clamp((x - a) / (b - a), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) h:     f32,
    @location(1) theta: f32,
    @location(2) uv:    vec2<f32>,
    @location(3) aux:   vec2<f32>,  // x: the point's local progress
};

@vertex
fn vs(
    @location(0) h: f32,
    @location(1) theta: f32,
    @location(2) kind: f32,
    @location(3) uv: vec2<f32>,
    @location(4) aux: vec2<f32>,
) -> VOut {
    let p = lv.out_time.w;
    let a = lv.rect;
    let b = lv.geom;
    let pa = a.xy + uv * a.zw;
    let pb = b.xy + uv * b.zw;
    let ca = a.xy + a.zw * 0.5;
    let cb = b.xy + b.zw * 0.5;

    // The direction of travel; with none, "forward" is +x.
    let travel = cb - ca;
    let dist = length(travel);
    var n = select(vec2<f32>(1.0, 0.0), travel / max(dist, 1e-3), dist > 0.5);

    // How far back this point sits from the leading edge, 0..1.
    var span = abs(n.x * a.z) + abs(n.y * a.w);
    var lag = clamp(0.5 - dot(pa - ca, n) / max(span, 1.0), 0.0, 1.0);
    if dist <= 0.5 {
        // No travel: the wave runs in from the far edge in x.
        span = a.z;
        lag = select(uv.x, 1.0 - uv.x, uv.x > 0.5);
        lag = clamp(lag * 2.0, 0.0, 1.0) * 0.5;
    }

    // Local progress: the leading edge leaves at p=0, the trailing edge
    // when p = lag·k/(1+k); everyone has arrived by p=1.
    let k = lv.params.x;
    var lp = clamp(((1.0 + k) * p - k * lag), 0.0, 1.0);
    let e = sstep(0.0, 1.0, lp);

    var pos = mix(pa, pb, e);
    // Lift and ripple, both peaking mid-flight for each point.
    let mid = sin(3.14159265 * lp);
    let perp = vec2<f32>(-n.y, n.x);
    let across = dot(uv - vec2<f32>(0.5), perp) * 2.0;
    let ripple = sin(lp * 9.0 + across * 3.0 + uv.x * 2.0) * mid;
    let xy = pos + perp * ripple * lv.params.z;
    let z = mid * lv.params.y * (0.6 + 0.4 * (1.0 - abs(across)));

    var out: VOut;
    out.pos = to_clip(vec3<f32>(xy, z));
    out.h = h;
    out.theta = theta;
    out.uv = uv;
    out.aux = vec2<f32>(lp, 0.0);
    return out;
}

@fragment
fn fs(in: VOut, @builtin(front_facing) ff: bool) -> @location(0) vec4<f32> {
    var o = textureSampleLevel(tex, samp, in.uv, 0.0);
    // Fabric in motion catches the light a little; the trailing edge,
    // still waiting, is a touch dimmer so the wave reads.
    let mid = sin(3.14159265 * in.aux.x);
    let shade = 1.0 + 0.12 * mid - 0.10 * (1.0 - sstep(0.0, 0.25, in.aux.x)) * step(0.0001, lv.out_time.w);
    let rgb = clamp(o.rgb * shade, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb * o.a, o.a);
}
