// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

// portal — the Rick-and-Morty close: a green swirling portal opens in
// the middle of the window, the window shrinks/squishes/tilts into it,
// the portal swirls alone, then elastically snaps shut.
//
// Ported from Burn-My-Windows' portal.frag (GPL-3.0-or-later,
// (c) Simon Schneegans) — same five-layer composition, adapted to the
// hypreffectsd uniform contract (rect / out_time / extra.x = duration).
//
// Kinds: 0 = portal sheet (grid over the window; everything is
// per-pixel in the fragment stage).

struct Portal {
    rect:     vec4<f32>,  // the target window: x, y, w, h (buffer px)
    out_time: vec4<f32>,  // overlay W, H, time_s, progress 0..1
    geom:     vec4<f32>,  // unused here
    params:   vec4<f32>,  // dials
    params2:  vec4<f32>,  // dials
    extra:    vec4<f32>,  // x: animation duration in seconds
};
@group(0) @binding(0) var<uniform> lv: Portal;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

// ---- noise: 2D simplex (MIT Ashima port, same as lava.wgsl) --------
fn mod289_2(v: vec2<f32>) -> vec2<f32> {
    return v - floor(v * (1.0 / 289.0)) * 289.0;
}
fn mod289_3(v: vec3<f32>) -> vec3<f32> {
    return v - floor(v * (1.0 / 289.0)) * 289.0;
}
fn permute3(v: vec3<f32>) -> vec3<f32> {
    return mod289_3(((v * 34.0) + 10.0) * v);
}
fn snoise2(v: vec2<f32>) -> f32 {
    let C = vec4<f32>(0.211324865405187, 0.366025403784439,
                      -0.577350269189626, 0.024390243902439);
    var i = floor(v + dot(v, vec2<f32>(C.y, C.y)));
    let x0 = v - i + dot(i, vec2<f32>(C.x, C.x));
    let i1 = select(vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), x0.x > x0.y);
    var x12 = x0.xyxy + vec4<f32>(C.x, C.x, C.x, C.x);
    x12 = vec4<f32>(x12.xy - i1, x12.zw);
    i = mod289_2(i);
    let pp = permute3(permute3(i.y + vec3<f32>(0.0, i1.y, 1.0))
                    + i.x + vec3<f32>(0.0, i1.x, 1.0));
    var m = max(vec3<f32>(0.5) - vec3<f32>(dot(x0, x0), dot(x12.xy, x12.xy), dot(x12.zw, x12.zw)),
                vec3<f32>(0.0));
    m = m * m;
    m = m * m;
    let x = 2.0 * fract(pp * vec3<f32>(C.w, C.w, C.w)) - 1.0;
    let hh = abs(x) - vec3<f32>(0.5);
    let ox = floor(x + vec3<f32>(0.5));
    let a0 = x - ox;
    m *= vec3<f32>(1.79284291400159) - 0.85373472095314 * (a0 * a0 + hh * hh);
    let g = vec3<f32>(
        select(-1.0, 1.0, a0.x * x0.x > 0.0),
        select(-1.0, 1.0, a0.y * x12.x > 0.0),
        select(-1.0, 1.0, a0.z * x12.z > 0.0));
    return 130.0 * dot(m, g);
}

// smoothstep that tolerates reversed edges
fn sstep(a: f32, b: f32, x: f32) -> f32 {
    let t = clamp((x - a) / (b - a), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// ---- BMW helpers (ported from common.glsl) --------------------------
fn ease_in_back(x: f32, e: f32) -> f32 {
    return x * x * ((e + 1.0) * x - e);
}
fn ease_out_back(x: f32, e: f32) -> f32 {
    let p = x - 1.0;
    return p * p * ((e + 1.0) * p + e) + 1.0;
}
fn darken(color: vec3<f32>, fac: f32) -> vec3<f32> {
    return color * (1.0 - fac);
}
fn lighten(color: vec3<f32>, fac: f32) -> vec3<f32> {
    return color + (vec3<f32>(1.0) - color) * fac;
}
// straight-alpha "over" (under first, over second)
fn alpha_over(under: vec4<f32>, over: vec4<f32>) -> vec4<f32> {
    if (over.a <= 0.0) {
        return under;
    }
    let alpha = mix(under.a, 1.0, over.a);
    return vec4<f32>(mix(under.rgb * under.a, over.rgb, over.a) / alpha, alpha);
}
// twists coords around the origin: points near the center rotate more
fn whirl(coords: vec2<f32>, warping: f32, rotation: f32) -> vec2<f32> {
    let r = 1.0 - length(coords);
    let angle = r * r * warping + rotation;
    let s = sin(angle);
    let c = cos(angle);
    return vec2<f32>(dot(coords, vec2<f32>(c, -s)), dot(coords, vec2<f32>(s, c)));
}

// ---- effect constants (seconds, matching BMW's defaults) ------------
const PORTAL_OPEN_TIME: f32 = 0.4;
const PORTAL_CLOSE_TIME: f32 = 0.4;
const WINDOW_OPEN_TIME: f32 = 0.35;
const PORTAL_WOBBLE_TIME: f32 = 0.8;
const PORTAL_WOBBLE_STRENGTH: f32 = 1.2;
const WINDOW_SCALE: f32 = 0.3;
const WINDOW_SQUISH: f32 = 1.0;
const WINDOW_TILT: f32 = -1.0;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) h:     f32,
    @location(1) theta: f32,
    @location(2) uv:    vec2<f32>,
    @location(3) aux:   vec2<f32>,
};

@vertex
fn vs(
    @location(0) h: f32,
    @location(1) theta: f32,
    @location(2) kind: f32,
    @location(3) uv: vec2<f32>,
    @location(4) aux: vec2<f32>,
) -> VOut {
    const CAM_D: f32 = 2200.0;
    let w = lv.out_time.x;
    let hh = lv.out_time.y;
    var out: VOut;
    out.theta = theta;
    out.uv = uv;
    out.aux = vec2<f32>(kind, aux.y);
    out.h = h;
    // the sheet spans the window rect 1:1; everything else is per-pixel
    let nx = (lv.rect.x + uv.x * lv.rect.z - w * 0.5) / (w * 0.5);
    let ny = -((lv.rect.y + uv.y * lv.rect.w) - hh * 0.5) / (hh * 0.5);
    out.pos = vec4<f32>(nx, ny, 0.0, 1.0);
    return out;
}

// elastic distortion when the window passes through the portal
fn get_portal_wobble(coords: vec2<f32>, p: f32, d: f32) -> vec2<f32> {
    let progress = p * d / WINDOW_OPEN_TIME;
    let w = clamp(1.0 - abs((progress - 1.0) / PORTAL_WOBBLE_TIME), 0.0, 1.0);
    let eased = ease_in_back(w, 1.7);
    let dist = length(coords);
    return coords * (1.0 - dist) * exp(-dist) * eased * PORTAL_WOBBLE_STRENGTH;
}

// portal scale: snaps open with overshoot, holds, snaps shut
fn get_portal_scale(p: f32, d: f32) -> f32 {
    let open_time = PORTAL_OPEN_TIME / d;
    let close_time = PORTAL_CLOSE_TIME / d;
    if (p < open_time) {
        return ease_out_back(p / open_time, 1.5);
    }
    if (p > 1.0 - close_time) {
        return ease_out_back(1.0 - (p - 1.0 + close_time) / close_time, 1.5);
    }
    return 1.0;
}

// random 2D displacement in (-0.5..0.5)^2 from two time-stable noises
fn get_random_displace(seed: vec2<f32>, scale: f32) -> vec2<f32> {
    return vec2<f32>(snoise2(seed * scale + vec2<f32>(0.0, 0.0)) - 0.5,
                     snoise2(seed * scale + vec2<f32>(7.89, 123.0)) - 0.5);
}

fn get_whirled_coords(coords: vec2<f32>, speed_mult: f32, warp_mult: f32,
                      t: f32, p: f32) -> vec2<f32> {
    let rotation = 1.6 * t * speed_mult;
    let warping = 1.0 * (6.0 + 1.5 * p) * warp_mult;
    return whirl(coords, warping, rotation);
}

// the five-layer portal (straight-alpha color)
fn get_portal_color(uv: vec2<f32>, t: f32, p: f32, d: f32) -> vec4<f32> {
    // the classic green
    let u_color = vec3<f32>(0.35, 0.85, 0.12);
    // per-run seed from the window position (stable within a close)
    let u_seed = vec2<f32>(fract(lv.rect.x * 0.013) * 40.0, fract(lv.rect.y * 0.017) * 40.0);

    // origin to the window center. ASPECT-CORRECT: x is scaled by the
    // window aspect so dist <= 1 is a true circle on screen (raw uv
    // coords make it an ellipse that fills wide windows).
    let aspect = lv.rect.z / lv.rect.w;
    var coords = (uv - vec2<f32>(0.5)) * 2.0 * vec2<f32>(aspect, 1.0);
    // margin for the elastic overshoot: the portal circle ends up
    // about 2/3 of the window height in diameter
    coords *= 1.5;

    // open/close scale
    let scale = get_portal_scale(p, d);
    coords /= max(scale * 0.5 + 0.5, 0.01);

    let wobble = get_portal_wobble(coords, p, d);
    // finer noise detail: sparkles are dots, not blobs
    let detail_scale = 10000.0 / (lv.rect.z + lv.rect.w) * 2.0;

    // ---- 1. background: whirled radial gradient ----------------------
    var layer_coords = get_whirled_coords(coords - wobble * 1.0, 0.25, 1.0, t, p);
    var displace = get_random_displace(layer_coords, 2.1);
    layer_coords += displace * 0.1;
    let dist = length(layer_coords);
    let alpha = select(0.0, 1.0, dist <= 1.0);
    var color = vec4<f32>(mix(darken(u_color, 0.8), darken(u_color, 0.2), pow(dist, 5.0)), alpha);
    let rand = dot(displace, displace);

    // ---- 2. first layer of whirly bands ------------------------------
    var noise = snoise2(layer_coords / detail_scale + vec2<f32>(12.3, 56.4) + u_seed);
    var layer = vec4<f32>(darken(u_color, 0.3), select(0.0, alpha, noise > 0.6));
    color = alpha_over(color, layer);

    // ---- 3. second band layer: faster, brighter ----------------------
    layer_coords = get_whirled_coords(coords - wobble * 1.5, 0.75, 0.5, t, p);
    displace = get_random_displace(layer_coords, 12.2);
    layer_coords += displace * 0.1;
    noise = snoise2(layer_coords / detail_scale * 1.3 + u_seed);
    layer = vec4<f32>(u_color, select(0.0, alpha, noise > 0.6));
    color = alpha_over(color, layer);

    color = clamp(color, vec4<f32>(0.0), vec4<f32>(1.0));

    // ---- 4. rim: a green ring hugging the portal edge, plus a soft ----
    // glow just outside it. (The old formula's alpha stayed 1 out to
    // dist ~2.1 — a fullscreen green flood.)
    let rim_d = abs(dist - 1.0);
    let rim_rand = mix(0.7, 1.25, rand);
    let rim_a = (1.0 - sstep(0.012, 0.075, rim_d)) * rim_rand;
    layer = vec4<f32>(u_color, clamp(rim_a, 0.0, 1.0));
    color = alpha_over(color, layer);
    let glow_a = (1.0 - sstep(0.05, 0.30, rim_d)) * 0.35 * rim_rand;
    color = alpha_over(color, vec4<f32>(u_color, clamp(glow_a, 0.0, 1.0)));

    // ---- 5. sparkling lights: sharp small dots inside the portal ------
    layer_coords = get_whirled_coords(coords - wobble * 1.8, 1.25, 0.0, t, p);
    noise = snoise2(layer_coords / detail_scale * 3.0 + u_seed);
    let sparkle = clamp(pow(max(noise, 0.0) * max(rand, 0.05) * 6.0, 40.0), 0.0, 1.0)
                * (1.0 - sstep(0.85, 1.0, dist));
    let sparks = lighten(u_color, 0.8) * sparkle;
    color = vec4<f32>(color.rgb + sparks, color.a);

    // fade in / out with the portal scale
    color.a *= pow(clamp(scale, 0.0, 1.0), 2.0);
    // PREMULTIPLY — the blend treats src.rgb as already multiplied by
    // alpha. Without this, zero-alpha pixels (clamped extrapolated rgb)
    // still add their color at full weight: the fullscreen green leak.
    let out = clamp(color, vec4<f32>(0.0), vec4<f32>(1.0));
    return vec4<f32>(out.rgb * out.a, out.a);
}

// the window: scaled down, squished, tilted and faded into the portal
// during the first WINDOW_OPEN_TIME seconds of the animation
fn get_window_color(uv: vec2<f32>, p: f32, d: f32) -> vec4<f32> {
    let progress = ease_in_back(clamp(p * d / WINDOW_OPEN_TIME, 0.0, 1.0), 1.2);

    var coords = uv * 2.0 - vec2<f32>(1.0);
    coords /= mix(vec2<f32>(1.0), vec2<f32>(WINDOW_SCALE), progress);
    coords.y /= mix(1.0, 1.0 - 0.2 * WINDOW_SQUISH, progress);
    coords.x /= mix(1.0, 1.0 - 0.1 * WINDOW_TILT * coords.y, progress);
    coords = coords * 0.5 + vec2<f32>(0.5);

    var o = textureSampleLevel(tex, samp, coords, 0.0);
    o.a *= clamp((1.0 - progress) * 3.0, 0.0, 1.0);
    return o;
}

@fragment
fn fs(in: VOut, @builtin(front_facing) ff: bool) -> @location(0) vec4<f32> {
    let d = max(lv.extra.x, 1.0);
    let portal = get_portal_color(in.uv, lv.out_time.z, lv.out_time.w, d);
    let window = get_window_color(in.uv, lv.out_time.w, d);
    // composite in straight alpha, output premultiplied for the blend
    let out = alpha_over(portal, window);
    return vec4<f32>(out.rgb * out.a, out.a);
}
