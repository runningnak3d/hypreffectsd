// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

// tidal — the wave close.
//
// A breaking wave sweeps horizontally across the closing window,
// entering from the monitor edge FARTHER from the window (two windows
// side by side: the wave comes from the neighbor's side; a lone
// window: coin flip). The crest curls over ahead of its base, white
// foam rides the leading edge, the content behind the front drowns —
// refracting, tinting blue-teal, dissolving into foam — and after the
// crest exits the far edge the whole body drains off the bottom.
//
// Kinds: 0 = wave sheet (the water + the drowned capture), 1 = spray
// droplets flung ahead of the crest.
//
// The liquid helpers here (fbm refraction, pixel-space seams, flow
// streaks) are written to port back into lava.wgsl when the pool
// wants real liquid physics.

struct Tidal {
    rect:     vec4<f32>,  // the target window: x, y, w, h (buffer px)
    out_time: vec4<f32>,  // overlay W, H, time_s, progress 0..1
    geom:     vec4<f32>,  // unused here
    params:   vec4<f32>,  // dials
    params2:  vec4<f32>,  // dials
    extra:    vec4<f32>,  // reserved
};
@group(0) @binding(0) var<uniform> lv: Tidal;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

// ---- noise (same hash family as the tornado/lava) ------------------
fn hash21(p: vec2<f32>) -> f32 {
    var q = fract(p * vec2(0.3183099, 0.7153988));
    q += dot(q, q.yx + 19.19);
    return fract((q.x + q.y) * q.x);
}
fn vnoise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    var f = fract(p);
    f = f * f * (vec2<f32>(3.0) - 2.0 * f);
    return mix(mix(hash21(i), hash21(i + vec2(1.0, 0.0)), f.x),
               mix(hash21(i + vec2(0.0, 1.0)), hash21(i + vec2(1.0, 1.0)), f.x), f.y);
}
fn fbm(p: vec2<f32>) -> f32 {
    return vnoise(p) * 0.55 + vnoise(p * 2.3 + 11.0) * 0.28
         + vnoise(p * 5.1 + 29.0) * 0.17;
}

// smoothstep that tolerates reversed edges
fn sstep(a: f32, b: f32, x: f32) -> f32 {
    let t = clamp((x - a) / (b - a), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// screen-aligned perspective: z = 0 maps 1:1 to overlay pixels
const CAM_D: f32 = 2200.0;
fn to_clip(p: vec3<f32>) -> vec4<f32> {
    let w = lv.out_time.x;
    let h = lv.out_time.y;
    let persp = CAM_D / (CAM_D - p.z);
    let nx = (p.x - w * 0.5) / (w * 0.5) * persp;
    let ny = -(p.y - h * 0.5) / (h * 0.5) * persp;
    return vec4<f32>(nx, ny, 0.0, 1.0);
}

// ---- wave direction + front ----------------------------------------
// Enters from the monitor edge FARTHER from the window and sweeps
// toward the near edge (the shore it crashes onto). Near-tie = lone
// window: coin flip on the animation's start time.
// dir: -1 = travels right-to-left (entered on the right), +1 = L2R.
fn wave_dir() -> f32 {
    let gap_l = lv.rect.x;
    let gap_r = lv.out_time.x - (lv.rect.x + lv.rect.z);
    let near_tie = abs(gap_r - gap_l) < 40.0;
    let coin = fract(sin(lv.out_time.z * 0.001 + 7.7) * 43758.55) > 0.5;
    let from_right = select(gap_r > gap_l, coin, near_tie);
    return select(1.0, -1.0, from_right);
}
fn entry_x(dir: f32) -> f32 {
    return select(lv.rect.x, lv.rect.x + lv.rect.z, dir < 0.0);
}
fn exit_x(dir: f32) -> f32 {
    return select(lv.rect.x + lv.rect.z, lv.rect.x, dir < 0.0);
}

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) h:     f32,          // kind 0: material coord mu; kind 1: droplet frac
    @location(1) theta: f32,          // unused
    @location(2) uv:    vec2<f32>,    // capture/window uv (spray: +-1 billboard uv)
    @location(3) aux:   vec2<f32>,    // x: kind, y: kind payload
};

@vertex
fn vs(
    @location(0) h: f32,
    @location(1) theta: f32,
    @location(2) kind: f32,
    @location(3) uv: vec2<f32>,
    @location(4) aux: vec2<f32>,
) -> VOut {
    let t = lv.out_time.z;
    let p = lv.out_time.w;
    let dir = wave_dir();

    var out: VOut;
    out.theta = theta;
    out.uv = uv;
    out.aux = vec2<f32>(kind, aux.y);

    // the sweep: the crest crosses the window between p 0.04 and 0.70
    let sweep = sstep(0.04, 0.70, p);
    // then the whole body drains off the bottom edge
    let drain = sstep(0.74, 0.98, p);

    // crest position in MATERIAL coordinates (0 = entry edge, 1 = far
    // edge), wobbling per column so the leading edge is ragged
    let wob = (fbm(vec2<f32>(uv.x * 7.0, t * 0.9)) - 0.5) * 0.05;
    let mu_f = clamp(sweep + wob, 0.0, 1.0);

    if (kind < 0.5) {
        // WAVE SHEET — the water body + the drowning capture. Columns
        // ahead of the crest fold onto it (the curl); the lip leans
        // forward over its base, top rows furthest.
        let rel = uv.y;   // 0 = top row, 1 = bottom row
        let mu = select(1.0 - uv.x, uv.x, dir > 0.0);
        // fold: columns past the crest pile onto the front line
        let mu_pos = min(mu, mu_f);
        // the curl: lip leans forward, growing as the wave breaks
        let curl_env = sstep(0.10, 0.45, p) * (1.0 - sstep(0.68, 0.95, p));
        let lean = dir * lv.rect.z * 0.035 * curl_env * (1.0 - rel) * step(mu_f, mu);
        // gentle surface ripple on the covered water
        let ripple = sin(uv.x * 9.0 + t * 2.6) * 3.0 * sstep(0.0, 0.2, mu_f);

        let x = lv.rect.x + mu_pos * lv.rect.z + lean;
        let y = lv.rect.y + rel * lv.rect.w + ripple + drain * drain * 60.0 * rel;
        out.pos = to_clip(vec3<f32>(x, y, 0.0));
        out.h = mu;
        return out;
    }

    if (kind < 1.5) {
        // SPRAY — droplets flung ahead of the crest while it crosses:
        // launched along the crest line, arcing up then falling.
        let phase = aux.x;
        let frac = aux.y;
        let env = sstep(0.06, 0.28, p) * (1.0 - sstep(0.58, 0.85, p));
        let life = fract(t * (0.5 + frac * 0.5) + phase);
        let front_x = mix(entry_x(dir), exit_x(dir), sweep);
        let launch_y = lv.rect.y + lv.rect.w * (0.12 + frac * 0.45);
        let x = front_x + dir * life * (26.0 + frac * 70.0)
              + sin(life * 9.0 + phase) * 5.0;
        let y = launch_y - sin(life * 3.14159) * (18.0 + frac * 40.0)
              + life * life * 26.0 - 6.0;
        let size = 3.0 + frac * 5.0;
        out.pos = to_clip(vec3<f32>(x + uv.x * size, y + uv.y * size, 0.0));
        out.aux = vec2<f32>(kind, life);
        out.h = frac;
        return out;
    }

    // kind >= 1.5 reserved; every path must return the declared type.
    return out;
}

@fragment
fn fs(in: VOut, @builtin(front_facing) ff: bool) -> @location(0) vec4<f32> {
    let t = lv.out_time.z;
    let p = lv.out_time.w;
    let kind = in.aux.x;
    let drain = sstep(0.74, 0.98, p);

    if (kind < 0.5) {
        // WAVE SHEET. mu (in.h): 0 at the entry edge, 1 at the far
        // edge. mu_f: where the crest is now. depth = how far the
        // water has passed OVER this pixel.
        let sweep = sstep(0.04, 0.70, p);
        let wob = (fbm(vec2<f32>(in.uv.x * 7.0, t * 0.9)) - 0.5) * 0.05;
        let mu_f = clamp(sweep + wob, 0.0, 1.0);
        let depth = mu_f - in.h;

        // the capture, refracted: the water bends the window beneath
        let refr = (fbm(in.uv * vec2<f32>(9.0, 6.0) + vec2<f32>(t * 0.7, t * 0.4)) - 0.5)
                 * 0.035 * sstep(0.0, 0.25, depth);
        let uv_r = in.uv + vec2<f32>(refr, refr * 0.6);
        let smp = textureSampleLevel(tex, samp, uv_r, 0.0);

        // water body: saturated deep teal, deepening behind the crest
        let deep = mix(vec3<f32>(0.02, 0.24, 0.30), vec3<f32>(0.008, 0.09, 0.14), sstep(0.0, 0.6, depth));
        // flow streaks scrolling in the travel direction
        let flow = fbm(vec2<f32>(in.uv.x * 14.0 - t * 1.2, in.uv.y * 9.0 + t * 0.4));
        var col = deep + vec3<f32>(0.03, 0.30, 0.34) * flow * 0.7;
        // the drowned window ghosts through near the crest, dissolving
        let ghost = smp.rgb * vec3<f32>(0.55, 0.75, 0.85);
        col = mix(col, ghost, (1.0 - sstep(0.05, 0.42, depth)) * 0.9);

        // crest foam: a white band riding the leading edge, ragged,
        // spilling slightly back into the water
        let foam_n = fbm(in.uv * vec2<f32>(26.0, 10.0) + vec2<f32>(t * 1.4, 0.0));
        let foam = 1.0 - sstep(-0.01, 0.10 + foam_n * 0.06, depth);
        col = mix(col, vec3<f32>(0.92, 0.96, 1.0), foam * 0.98);

        var a = smp.a * (1.0 - sstep(0.10, 0.45, depth))     // content dissolves
              + (0.72 + 0.2 * flow) * sstep(0.0, 0.08, depth); // the water body
        // ahead of the crest: dry — nothing
        a *= sstep(-0.004, 0.004, depth);
        // drain: the body thins and is gone by the end
        a *= 1.0 - drain * 0.95;
        a = clamp(a, 0.0, 1.0);
        return vec4<f32>(col * a, a);
    }

    if (kind < 1.5) {
        // SPRAY droplet: soft white blob, fading with its life
        let life = in.aux.y;
        let env = sstep(0.06, 0.28, p) * (1.0 - sstep(0.58, 0.85, p));
        let d = length(in.uv);
        let a = sstep(1.0, 0.25, d) * (1.0 - life * 0.7) * env * (1.0 - drain) * 0.9;
        let col = mix(vec3<f32>(0.75, 0.88, 0.95), vec3<f32>(0.95, 0.98, 1.0), sstep(0.6, 0.0, d));
        return vec4<f32>(col * a, a);
    }

    // kind >= 1.5 reserved; every path must return the declared type.
    return vec4<f32>(0.0);
}
