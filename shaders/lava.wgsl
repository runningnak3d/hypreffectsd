// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

// lava — the melt effect.
//
// A pool of lava forms at the bottom of the screen beneath the target
// window; flames rise off it and lick over the neighboring windows
// (they are only ever burned by overlay pixels — everything restores
// the instant the overlay clears); the window melts into the pool
// bottom-up: a molten front climbs the window, everything below it
// sags like heated taffy, stretches into drips and burns away.
// Finally the pool crusts over, cools, and sinks out of view.
//
// Kinds: 0 = pool band, 1 = melting window sheet, 2 = flame billboards.
//
// Uniforms share the storm layout (six vec4s) so both effects reuse
// one bind group layout; the field names here describe lava semantics.
//
// Everything outputs premultiplied alpha.

struct Lava {
    rect:     vec4<f32>,  // melting window: x, y, w, h (buffer px)
    out_time: vec4<f32>,  // overlay W, H, time_s, progress 0..1
    geom:     vec4<f32>,  // pool: cx, surface_y, half_w, bottom_y
    params:   vec4<f32>,  // x: flame turbulence, y: flow speed,
                          // z: crust amount, w: melt rate
    params2:  vec4<f32>,  // x: spread, y: flame height, z: ember rate,
                          // w: cool
    extra:    vec4<f32>,  // reserved
};

@group(0) @binding(0) var<uniform> lv: Lava;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

const CAM_D: f32 = 2200.0;

// ---- noise (same hash family as the tornado) -------------------------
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

// 2D simplex noise — WGSL port of the MIT-licensed Ashima Arts
// implementation (Ian McEwan, ashima/webgl-noise; the same noise
// Burn-My-Windows' fractal variants derive from). Smoother than the
// value-noise fbm above: used where the melt needs silk not speckle.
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
// 3 octaves with Ashima's lacunarity/gain — output roughly -1..1
fn snoise2_fractal(p: vec2<f32>) -> f32 {
    var f = 0.5333333 * snoise2(p);
    f += 0.2666667 * snoise2(p * 2.04 + vec2<f32>(11.3, 7.1));
    f += 0.1333333 * snoise2(p * 4.16 + vec2<f32>(4.7, 19.2));
    return f;
}

// worley F2 - F1 in pixels: ~0 at plate boundaries (cracks), larger
// inside a crust plate. Feature points drift slowly with t (viscous).
fn worley_f2f1(px: f32, py: f32, cell: f32, t: f32) -> f32 {
    let gx = floor(px / cell);
    let gy = floor(py / cell);
    var b1 = 1e9;
    var b2 = 1e9;
    for (var j = -1; j <= 1; j = j + 1) {
        for (var i = -1; i <= 1; i = i + 1) {
            let cx = gx + f32(i);
            let cy = gy + f32(j);
            let hx = fract(sin(cx * 127.1 + cy * 311.7 + t * 0.05) * 43758.55);
            let hy = fract(sin(cx * 269.5 + cy * 183.3) * 43758.55);
            let ptx = cx + 0.5 + (hx - 0.5) * 0.75;
            let pty = cy + 0.5 + (hy - 0.5) * 0.75;
            let d = distance(vec2<f32>(px / cell, py / cell), vec2<f32>(ptx, pty));
            if (d < b1) {
                b2 = b1;
                b1 = d;
            } else if (d < b2) {
                b2 = d;
            }
        }
    }
    return (b2 - b1) * cell;
}

// screen-aligned perspective: z = 0 maps 1:1 to overlay pixels
fn to_clip(p: vec3<f32>) -> vec4<f32> {
    let w = lv.out_time.x;
    let h = lv.out_time.y;
    let persp = CAM_D / (CAM_D - p.z);
    let nx = (p.x - w * 0.5) / (w * 0.5) * persp;
    let ny = -(p.y - h * 0.5) / (h * 0.5) * persp;
    return vec4<f32>(nx, ny, 0.0, 1.0);
}

// Puddle height in buffer px: a SHALLOW lake — ~48px, not a
// screen-filling flood.
const POOL_H: f32 = 48.0;

// The PUDDLE SURFACE: stays a shallow puddle near the bottom of the
// window — it deepens slightly as it drinks the melt, but it never
// stops being a puddle.
fn pool_surface_y(p: f32) -> f32 {
    return lv.rect.y + lv.rect.w - POOL_H + 8.0 * sstep(0.10, 0.75, p);
}

// The pool's top edge is rendered by the PUDDLE vertex branch with the
// wave built there — flames must reference that same wave (they do, in
// the flame branch) or the crust moves under fixed roots and gaps open.

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) h: f32,           // kind 1: local melt; kind 0: form gate
    @location(1) theta: f32,       // unused here
    @location(2) uv: vec2<f32>,
    @location(3) aux: vec2<f32>,   // x: kind, y: kind payload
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
    let cool = sstep(0.78, 0.98, p);

    var out: VOut;
    out.theta = theta;
    out.uv = uv;
    // the fragment stage branches on aux.x = kind — the mesh only
    // carries kind in the vertex attribute (flames overwrite aux
    // below with (kind, life)).
    out.aux = vec2<f32>(kind, aux.y);

    if (kind < 0.5) {
        // PUDDLE: a lava lake at the bottom of the melting window's
        // own rect. It FILLS UP as the window liquefies into it — the
        // surface climbs from 85% of the window height to 15% — and
        // sinks away at cool-down.
        let rect = lv.rect;
        let surface = pool_surface_y(p);
        let bottom = surface + POOL_H;
        let form_gate = sstep(0.02, 0.18, p) * (1.0 - cool);
        let x = rect.x - 14.0 + uv.x * (rect.z + 28.0);
        let wave = (sin(uv.x * 11.0 + t * 2.4) + sin(uv.x * 19.0 - t * 3.3) * 0.5)
                 * 5.0 * (1.0 - uv.y);
        // cool-down sink: the crusted lake slides below the window edge
        let y = surface + uv.y * POOL_H + wave + cool * cool * 70.0;
        out.pos = to_clip(vec3<f32>(x, y, 0.0));
        out.h = sstep(0.10, 0.75, p);
        return out;
    }

    if (kind < 1.5) {
        // MELTING SHEET — a melt LINE climbs the window from the pool
        // surface to the top edge. Rows below it are gone (collapsed
        // onto the line; the fragment stage takes their alpha to 0).
        // A narrow conversion band just above the line scorches ->
        // glows molten -> sags into the line as it arrives. Above the
        // band the window is intact and untouched. At any moment only
        // ~band-height of the window is bright — no flame wall.
        // out.h = local melt (0 = solid, 1 = melted/gone).
        let rect = lv.rect;
        let surf = pool_surface_y(p);
        let row_y = rect.y + uv.y * rect.w;
        let rel = (row_y - rect.y) / rect.w;        // 0 = top, 1 = bottom

        // the line starts at the pool surface and climbs to the top
        // edge between p 0.10 and 0.88.
        let rel_surf = clamp((surf - rect.y) / rect.w, 0.0, 1.0);
        let mp = sstep(0.10, 0.88, p);
        // per-column front: the line is irregular, some columns lead
        // per-column melt lead: simplex (silk, no grid artifacts)
        // makes some columns melt ahead of others — the ragged drip line
        let front_wobble = snoise2(vec2<f32>(uv.x * 5.0, t * 0.3)) * 0.028;
        let line = mix(rel_surf, 0.0, mp) + front_wobble;
        let band = 0.10;                            // conversion band (rel units)

        // local melt: 0 above the band (intact), ramping 0->1 through
        // the band, 1 at/below the line (melted).
        let m = clamp((rel - line) / band + 1.0, 0.0, 1.0);

        // drip columns: sparse heavy streaks that sag deeper
        let drip = sstep(0.72, 0.95, sin(uv.x * 43.0 + 1.7) * sin(uv.x * 11.0 - 0.6));
        let m2 = m * m;
        let wob = sin(row_y * 0.02 + t * 4.5 + uv.x * 6.0) * 5.0 * m;

        // liquefaction: rows sink toward the pool, drip columns lead;
        // the content DROOPS — compress the source span so features
        // slide down and stretch (an offset here would MIRROR the text)
        let sag = clamp(m2 * (1.0 + drip * 0.6), 0.0, 1.0);
        out.pos = to_clip(vec3<f32>(rect.x + uv.x * rect.z + wob, mix(row_y, surf, sag), 0.0));
        out.uv = vec2<f32>(uv.x, uv.y * (1.0 - m2 * 0.3));
        out.h = m;
        return out;
    }

    if (kind < 2.5) {
        // FLAMES: tongues of fire licking off the puddle surface.
        // Tall billboards rooted in the lava: wide at the root,
        // thinning to a tip; they grow fast, burn, and tip out. The
        // whole tongue sways and the tip licks further.
        let rect = lv.rect;
        let phase = aux.x;
        let frac = aux.y;
        let flame_h = lv.params2.y;
        let life = fract(t * (0.5 + frac * 0.5) + phase);
        // stratified slots: evenly spread across the pool + small jitter
        // (centered on the WINDOW CENTER, not rect.x — the missing
        // center term put flames half-a-window to the left)
        let slot = fract(phase * 0.15915494);
        let cx = rect.x + rect.z * 0.5
               + (slot - 0.5) * rect.z * 0.94
               + (frac - 0.5) * 22.0;
        // life envelope: quick birth, long burn, tip-out
        let env = sstep(0.0, 0.15, life) * (1.0 - sstep(0.62, 0.98, life));
        // squat tongues: ~2:1 to 3:1 height:width, never spikes
        let h_px = (40.0 + pow(frac, 1.4) * 85.0) * flame_h * env;
        let w_px = 26.0 + frac * 34.0;
        // v: 0 at the root (in the lava), 1 at the tip
        let v = uv.y * 0.5 + 0.5;
        // root sways a little; the tip licks much further
        let sway = sin(t * (1.6 + frac * 1.8) + phase) * (5.0 + 18.0 * v * v);
        // the root rides the SAME wave the pool's top edge renders
        // with, evaluated at this flame's own x — otherwise the crust
        // moves under a fixed root and the background shows through
        // the gap (6px submersion keeps the base in the molten seam)
        let pool_uv = (cx - rect.x + 14.0) / (rect.z + 28.0);
        let surface_wave = (sin(pool_uv * 11.0 + t * 2.4)
                          + sin(pool_uv * 19.0 - t * 3.3) * 0.5) * 5.0;
        let root_y = pool_surface_y(p) + surface_wave + 6.0;
        out.pos = to_clip(vec3<f32>(
            cx + sway + uv.x * w_px,
            root_y - v * h_px,
            0.0,
        ));
        out.aux = vec2<f32>(kind, life);
        out.h = frac;
        return out;
    }

    if (kind < 3.5) {
        // FALLING DRIPS — molten droplets detach from the melt line in
        // the heavy-drip columns and fall into the pool, glowing on the
        // way down and dying as they hit the surface.
        let rect = lv.rect;
        let phase = aux.x;
        let frac = aux.y;
        let surf = pool_surface_y(p);
        let env = sstep(0.12, 0.30, p) * (1.0 - sstep(0.66, 0.90, p));
        let life = fract(t * (0.35 + frac * 0.35) + phase);
        let x = rect.x + frac * rect.z;
        // the melt line's height at this column (matches the sheet)
        let rel_surf = clamp((surf - rect.y) / rect.w, 0.0, 1.0);
        let mp = sstep(0.10, 0.88, p);
        let lead = snoise2(vec2<f32>(frac * 5.0, t * 0.3)) * 0.028;
        let line = clamp(mix(rel_surf, 0.0, mp) + lead, 0.0, 1.0);
        let y_line = rect.y + line * rect.w;
        // fall from the line down to the pool surface
        let fall = sstep(0.0, 0.55, life);
        let y = y_line + fall * (surf - y_line);
        let size = 4.0 + frac * 6.0;
        out.pos = to_clip(vec3<f32>(x + uv.x * size, y + uv.y * size, 0.0));
        out.aux = vec2<f32>(kind, life);
        out.h = frac;
        return out;
    }

    // kind >= 3.5 reserved; every path must return the declared type.
    return out;
}

@fragment
fn fs(in: VOut, @builtin(front_facing) ff: bool) -> @location(0) vec4<f32> {
    let t = lv.out_time.z;
    let p = lv.out_time.w;
    let cool = sstep(0.78, 0.98, p);
    let kind = in.aux.x;

    if (kind < 0.5) {
        // LAVA LAKE (volcano reference): near-black crust rafts drifting
        // on molten rock; the LIGHT lives in the thin seams between
        // plates, plus hot upwellings and popping blisters. Opaque.
        // Crusts over + sinks at cool-down.
        let rect = lv.rect;
        let pool_w = rect.z + 28.0;
        let px = in.uv.x * pool_w;
        let py = in.uv.y * POOL_H;

        // heat field: slow large upwellings — some regions run hotter
        let heat = clamp(fbm(vec2<f32>(px * 0.006 + t * 0.03, py * 0.006)) * 0.75
            + fbm(vec2<f32>(px * 0.017 - t * 0.05, py * 0.017)) * 0.5, 0.0, 1.0);

        // MELTY CRUST: sample the worley field through a slow domain
        // warp — plate boundaries wobble like viscous fluid instead of
        // reading as a polygon grid. Two drifting scales, converted to
        // PIXEL distance to the nearest seam.
        let warp = (fbm(vec2<f32>(px * 0.008 + t * 0.025, py * 0.009 - t * 0.02)) - 0.5) * 16.0;
        let wpx = px + warp;
        let wpy = py + warp * 0.6;

        // base: molten rock under everything — dark ember, hotter patches
        var col = mix(vec3<f32>(0.20, 0.025, 0.0), vec3<f32>(1.0, 0.35, 0.02), heat * heat);

        // seams OPEN AND CLOSE: a slow merge field slides across the
        // lake — where it runs high the boundaries fuse shut (rafts
        // merge into big plates; open_px must drop BELOW the typical
        // seam distance or nothing ever fuses), where it runs low the
        // cracks gape molten. That's the melt breathing.
        let merge_raw = fbm(vec2<f32>(px * 0.0035 + t * 0.02, py * 0.006 - t * 0.012));
        // push contrast: mostly fused or mostly open, rarely in between
        let merge = clamp((merge_raw - 0.5) * 2.4 + 0.5, 0.0, 1.0);
        let open_px = mix(12.0, 0.4, sstep(0.42, 0.60, merge));
        // where the lake is fused, the FINE cracks seal shut entirely —
        // only the coarse 34px seams remain, i.e. rafts merged into
        // big plates. open zones keep the full fine + coarse network.
        let fine_open = sstep(0.40, 0.58, merge);
        let e_px = min(
            worley_f2f1(wpx, wpy, 34.0, t) * 34.0,
            worley_f2f1(wpx, wpy, 17.0, t + 7.0) * 17.0 + (1.0 - fine_open) * 40.0);
        let seam_pulse = 0.7 + 0.3 * fbm(vec2<f32>(px * 0.004 - t * 0.08, py * 0.01 + t * 0.05));
        let crack = (1.0 - sstep(open_px * 0.3, open_px, e_px))
                  * sstep(0.8, 2.0, open_px + fine_open * 3.0);
        let crack_col = mix(vec3<f32>(1.0, 0.32, 0.015), vec3<f32>(1.0, 0.85, 0.3), heat * seam_pulse);
        col = mix(col, crack_col * (0.9 + 0.6 * seam_pulse), crack);

        // crust rafts: near-black; hot spots stay molten (no crust)
        let cell_id = floor(vec2<f32>(wpx / 34.0, wpy / 34.0));
        let tone = 0.75 + 0.5 * fract(sin(cell_id.x * 127.1 + cell_id.y * 311.7) * 437.5);
        let raft = vec3<f32>(0.05, 0.028, 0.025) * tone;
        let plate = sstep(open_px * 0.8, open_px + 6.0, e_px) * (1.0 - 0.6 * sstep(0.75, 0.96, heat));
        col = mix(col, raft, plate);
        // seams GLOW past the crust — the light bleeds onto the plates
        col += crack_col * crack * (0.25 + 0.35 * seam_pulse);

        // BUBBLES rise through the melt and burst at the surface line:
        // born deep, float up (pushing the crust open as they pass),
        // then pop — flash + a brief bright splash on the surface seam.
        for (var i = 0; i < 9; i = i + 1) {
            let fi = f32(i);
            let seed = fi * 7.31 + 3.7;
            let bx = (fract(sin(seed) * 43758.55) * 0.84 + 0.08) * pool_w
                   + t * 5.0 * fract(seed * 1.7);
            let deep = POOL_H * (0.55 + fract(sin(seed * 2.1) * 999.7) * 0.4);
            let life = fract(t * (0.22 + fract(seed * 3.3) * 0.2) + fi * 0.37);
            let rise = sstep(0.12, 0.62, life);
            let by = mix(deep, 2.5, rise);
            let swell = sstep(0.10, 0.55, life) * (1.0 - sstep(0.62, 0.72, life));
            let r = 0.12 + swell * 0.24;   // ~6-17 px
            let d = length(vec2<f32>(bx - px, by - py) / POOL_H);
            // molten upwelling: brightens through the crust as it rises
            let upwell = (1.0 - sstep(r * 0.35, r * 1.05, d)) * swell;
            col = mix(col, crack_col * (0.9 + 0.4 * heat), upwell * 0.65);
            // pushed-up crust rim around the blister
            let rimring = sstep(r * 0.6, r * 0.85, d) * (1.0 - sstep(r * 0.85, r * 1.15, d)) * swell;
            col *= 1.0 - rimring * 0.45;
            // burst at the surface: flash, then a splash on the seam
            let pop = sstep(0.66, 0.72, life) * (1.0 - sstep(0.72, 0.9, life));
            col += vec3<f32>(1.0, 0.7, 0.15) * (1.0 - sstep(0.0, r * 1.8, d)) * pop;
            let splash = sstep(0.72, 0.78, life) * (1.0 - sstep(0.78, 0.95, life));
            col += vec3<f32>(1.0, 0.8, 0.25)
                 * (1.0 - sstep(0.0, r * 2.2, abs(py - 2.5))) * splash * 0.7;
        }

        // waterline: the seam where the melt feeds in glows while fed
        let feeding = sstep(0.10, 0.35, p) * (1.0 - sstep(0.60, 0.85, p));
        col += vec3<f32>(1.0, 0.55, 0.1) * pow(1.0 - py / POOL_H, 2.5) * feeding * 0.9;
        // front rim: the lake's visible edge cools slightly
        col *= mix(1.0, 0.85, sstep(0.7, 1.0, py / POOL_H));
        // cool-down: crusts over to a roasted matte, dims, sinks
        // below the window edge.
        col = mix(col, vec3<f32>(0.16, 0.085, 0.07), cool * 0.92);
        col *= (1.0 - cool * 0.35);
        let a = 1.0 - cool * 0.3;
        return vec4<f32>(col * a, a);
    }

    if (kind < 1.5) {
        // Pool-only look-dev mode: the sheet is muted.
        if (lv.extra.x > 0.5) {
            return vec4<f32>(0.0);
        }
        // Melt shading by LOCAL melt m (in.h) — m sweeps 0->1 across
        // the narrow conversion band as the line passes:
        //   m 0.0-0.4   solid — content intact, slight char
        //   m 0.4-0.8   molten — scorch into glowing lava
        //   m 0.6-1.0   dissolve — pixels break up with noise and are
        //               GONE at m = 1 (nothing persists, no wall)
        let m = clamp(in.h, 0.0, 1.0);
        let smp = textureSampleLevel(tex, samp, in.uv, 0.0);
        let sizzle = fbm(in.uv * 11.0 + vec2<f32>(t * 2.4, t * 0.7));
        var col = vec3<f32>(smp.rgb);
        // heat arriving: content dims and dulls first
        col *= 1.0 - 0.22 * sstep(0.08, 0.4, m);
        // char: darken to deep ember red — gravity's work, not fire
        col = mix(col, col * vec3<f32>(0.42, 0.12, 0.05) * (0.8 + 0.5 * sizzle), sstep(0.3, 0.68, m));
        // brightness ONLY at the contact line — thin, not a band
        let hot = sstep(0.8, 0.92, m) * (1.0 - sstep(0.92, 1.0, m));
        col += vec3<f32>(1.0, 0.45, 0.08) * hot * (0.45 + 0.55 * sizzle);
        // dissolve: noise breakup, complete at the line; melted mass
        // thins out as it sinks (no brown block piling on the pool)
        let dis = max(sstep(0.6, 0.95, m) * sstep(0.3, 0.8, sizzle), sstep(0.97, 1.0, m));
        let a = clamp(smp.a * (1.0 - dis) * (1.0 - 0.45 * sstep(0.5, 0.85, m)), 0.0, 1.0);
        return vec4<f32>(col * a, a);
    }

    if (kind < 2.5) {
        // Pool-only look-dev mode: flames muted.
        if (lv.extra.x > 0.5) {
            return vec4<f32>(0.0);
        }
        // Flame tongue: v 0 at the root (in the lava), 1 at the tip.
        // The spine licks sideways with height, width thins toward the
        // tip, edges are ragged with noise. Seed = in.h (per-flame;
        // aux.x is the kind discriminator now).
        let life = in.aux.y;
        let seed = in.h * 61.0;
        let v = clamp(in.uv.y * 0.5 + 0.5, 0.0, 1.0);
        let x = in.uv.x;
        // per-flame lean: some tongues curl left, some right
        let lean = (fract(sin(seed * 1.7) * 43758.55) - 0.5) * 0.8;
        let spine = sin(life * 11.0 + seed) * 0.22 * v * v
                  + sin(t * 2.3 + seed * 2.0) * 0.12 * v
                  + lean * v * v;
        let dx = abs(x - spine);
        let width = (1.05 - v * 0.72)
                  * (1.0 - 0.22 * sin(life * 9.0 + v * 6.0 + seed));
        let rag = fbm(vec2<f32>(x * 3.0 + seed, v * 4.5 - t * 3.2)) - 0.5;
        let d = dx / max(width, 0.08) + rag * 0.4 * v;
        let body = sstep(1.0, 0.05, d);
        // heat: white-hot at the root -> orange -> deep red tip
        let heat = clamp((1.0 - v * v) * (1.3 - dx * 0.7), 0.0, 1.3);
        var col = mix(vec3<f32>(0.5, 0.06, 0.01), vec3<f32>(1.0, 0.42, 0.04), heat);
        col = mix(col, vec3<f32>(1.0, 0.88, 0.5), sstep(0.85, 1.2, heat));
        // ember sparks breaking off near the tip
        let sparks = sstep(0.65, 0.95, v)
                   * sstep(0.5, 0.8, fbm(vec2<f32>(x * 7.0 + seed, v * 6.0 + t * 4.5)));
        col += vec3<f32>(1.0, 0.5, 0.1) * sparks * 0.9;
        let fade = sstep(0.0, 0.12, life) * (1.0 - sstep(0.62, 0.98, life));
        let a = clamp(body * (0.3 + 0.55 * heat) * fade * (1.0 - cool), 0.0, 0.9);
        return vec4<f32>(col * a, a);
    }

    if (kind < 3.5) {
        // FALLING DRIP: molten droplet detached from the melt line.
        // Bright yellow-white core, orange rim; dies as it lands.
        let life = in.aux.y;
        let env = sstep(0.12, 0.30, p) * (1.0 - sstep(0.66, 0.90, p));
        let d = length(in.uv);
        let core = sstep(0.85, 0.15, d);
        let a = clamp(core * env * (1.0 - sstep(0.55, 0.75, life)) * 0.95, 0.0, 1.0);
        let col = mix(vec3<f32>(1.0, 0.42, 0.03), vec3<f32>(1.0, 0.85, 0.3), core * 0.7);
        return vec4<f32>(col * a, a);
    }

    // kind >= 3.5 reserved; every path must return.
    return vec4<f32>(0.0);
}
