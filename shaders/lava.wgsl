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

// screen-aligned perspective: z = 0 maps 1:1 to overlay pixels
fn to_clip(p: vec3<f32>) -> vec4<f32> {
    let w = lv.out_time.x;
    let h = lv.out_time.y;
    let persp = CAM_D / (CAM_D - p.z);
    let nx = (p.x - w * 0.5) / (w * 0.5) * persp;
    let ny = -(p.y - h * 0.5) / (h * 0.5) * persp;
    return vec4<f32>(nx, ny, 0.0, 1.0);
}

// The PUDDLE SURFACE: stays a shallow puddle near the bottom of the
// window — it deepens slightly as it drinks the melt, but it never
// stops being a puddle.
fn pool_surface_y(p: f32) -> f32 {
    return lv.rect.y + lv.rect.w * (0.92 - 0.22 * sstep(0.10, 0.75, p));
}

fn pool_surface(x: f32, p: f32, t: f32) -> f32 {
    return pool_surface_y(p)
        + sin(x * 0.02 + t * 2.2) * 5.0
        + (fbm(vec2<f32>(x * 0.01, t * 0.6)) - 0.5) * 10.0;
}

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

    if (kind < 0.5) {
        // PUDDLE: a lava lake at the bottom of the melting window's
        // own rect. It FILLS UP as the window liquefies into it — the
        // surface climbs from 85% of the window height to 15% — and
        // sinks away at cool-down.
        let rect = lv.rect;
        let surface = pool_surface_y(p);
        let bottom = rect.y + rect.w + 8.0;
        let form_gate = sstep(0.02, 0.18, p) * (1.0 - cool);
        let x = rect.x - 14.0 + uv.x * (rect.z + 28.0);
        let wave = (sin(uv.x * 11.0 + t * 2.4) + sin(uv.x * 19.0 - t * 3.3) * 0.5)
                 * 6.0 * (1.0 - uv.y);
        let y = surface + uv.y * (bottom - surface) + wave;
        out.pos = to_clip(vec3<f32>(x, y, 0.0));
        out.h = sstep(0.10, 0.75, p);
        return out;
    }

    if (kind < 1.5) {
        // MELTING SHEET — no front, no line, no climb. The whole
        // window simply COLLAPSES downward into the puddle: bottom
        // rows liquefy and flow in first, top rows trail behind, and
        // the content compresses into the shrinking band above the
        // lava. Like a sheet of ice sliding into water.
        // out.h = local liquefaction (0 = solid, 1 = merged).
        let rect = lv.rect;
        let surf = pool_surface_y(p);
        let row_y = rect.y + uv.y * rect.w;

        // liquefaction wave: bottom rows lead, top rows trail.
        let mp = sstep(0.10, 0.90, p);
        let rel = (row_y - rect.y) / rect.w;
        let m = clamp(mp * 1.3 - (1.0 - rel) * 0.3, 0.0, 1.0);

        // collapse toward the puddle surface (slightly past it — the
        // pool fragment paints over the submerged rows).
        let y = row_y + m * m * (surf + 6.0 - row_y);
        let wob = sin(row_y * 0.02 + t * 4.5 + uv.x * 6.0) * 5.0 * m;

        out.pos = to_clip(vec3<f32>(rect.x + uv.x * rect.z + wob, y, 0.0));
        out.h = m;
        return out;
    }

    if (kind < 2.5) {
        // FLAMES: billboards rising off the puddle surface, flickering;
        // die down at cool-down.
        let rect = lv.rect;
        let phase = aux.x;
        let frac = aux.y;
        let flame_h = lv.params2.y;
        let life = fract(t * (0.45 + frac * 0.45) + phase);
        let surf = pool_surface(rect.x + rect.z * 0.5, p, t);
        let cx = rect.x + (frac - 0.5) * rect.z * 0.92;
        let rise = life * (70.0 + frac * 150.0) * flame_h;
        let drift = sin(t * (1.2 + frac * 1.5) + phase) * 14.0 * life;
        let size = (9.0 + frac * 20.0) * (0.35 + life * 1.1) * (1.25 - life);
        out.pos = to_clip(vec3<f32>(
            cx + drift + uv.x * size,
            surf - rise - uv.y * size * 1.35,
            0.0,
        ));
        out.aux = vec2<f32>(kind, life);
        out.h = frac;
        return out;
    }

    // kind >= 2.5 reserved; every path must return the declared type.
    return out;
}

@fragment
fn fs(in: VOut, @builtin(front_facing) ff: bool) -> @location(0) vec4<f32> {
    let t = lv.out_time.z;
    let p = lv.out_time.w;
    let cool = sstep(0.78, 0.98, p);
    let kind = in.aux.x;

    if (kind < 0.5) {
        // BUBBLING LAVA (volcano reference): high-contrast molten base,
        // dark crust rafts with glowing cracks between them, and
        // blisters that swell, POP with a flash, and fade.
        let flow_speed = lv.params.y;
        let crust_amt = lv.params.z;
        let px = in.uv * vec2<f32>(6.0, 1.5);

        // molten base: slow viscous flow, strong contrast
        let flow = fbm(px + vec2<f32>(t * 0.22 * flow_speed, t * 0.08));
        let flow2 = fbm(px * 2.2 - vec2<f32>(t * 0.35 * flow_speed, t * 0.04));
        let heat = clamp(flow * 0.85 + flow2 * 0.6, 0.0, 1.0);

        // crust rafts: dark plates drifting on the melt
        let crust_n = fbm(px * 0.85 + vec2<f32>(t * 0.03, 0.0));
        let crust = sstep(0.56, 0.80, crust_n) * crust_amt;
        // glowing cracks at the plate edges (where the crust thins)
        let cracks = crust * (1.0 - sstep(0.72, 0.86, crust_n));

        // base colors: deep red -> orange -> yellow, high contrast
        let deep = vec3<f32>(0.42, 0.02, 0.0);
        let mid = vec3<f32>(1.0, 0.30, 0.02);
        let hot = vec3<f32>(1.0, 0.85, 0.35);
        var col = mix(deep, mid, heat);
        col = mix(col, hot, pow(heat, 2.5));
        // crust rafts
        col = mix(col, vec3<f32>(0.10, 0.05, 0.045), crust * 0.92);
        // emissive cracks between plates
        col += vec3<f32>(1.0, 0.5, 0.08) * cracks * 0.9;

        // BUBBLES: 6 slots — each drifts slowly, swells as a dark
        // blister, POPS at ~70% of its cycle with a bright flash that
        // fades. Positions live in PIXEL space (physical sizes).
        var dark = 0.0;
        var pop_glow = 0.0;
        let pool_w = lv.rect.z + 28.0;
        let pool_h = 250.0;
        for (var i = 0; i < 6; i = i + 1) {
            let fi = f32(i);
            let seed = fi * 7.31 + 3.7;
            let bx = (fract(sin(seed) * 43758.55) * 0.86 + 0.07)
                   * pool_w + t * 8.0 * fract(seed * 1.7);
            let by = (0.30 + fract(sin(seed * 2.1) * 999.7) * 0.45) * pool_h;
            let fpos = vec2<f32>(in.uv.x * pool_w, (1.0 - in.uv.y) * pool_h);
            let d = length((vec2<f32>(bx, by) - fpos) / vec2<f32>(pool_w / pool_h, 1.0));
            let life = fract(t * (0.09 + fract(seed * 3.3) * 0.10) + fi * 0.37);
            let swell = sstep(0.04, 0.70, life) * (1.0 - sstep(0.70, 0.78, life));
            let r = 0.07 + swell * 0.10;   // 18-43 px (normalized to pool_h)
            // dark blister
            dark = max(dark, (1.0 - sstep(r * 0.3, r, d)) * swell);
            // pop flash: bright burst + small ring, fading
            let pop = sstep(0.70, 0.78, life) * (1.0 - sstep(0.78, 1.0, life));
            pop_glow = max(pop_glow,
                ((1.0 - sstep(0.0, r * 1.7, d)) * 0.85
                 + (1.0 - sstep(r * 0.8, r * 1.8, d)) * 0.5) * pop);
        }
        col = mix(col, vec3<f32>(0.13, 0.04, 0.02), dark * 0.85);
        col += vec3<f32>(1.0, 0.92, 0.55) * pop_glow * 0.9;

        // waterline glow
        col += vec3<f32>(1.0, 0.6, 0.12) * (1.0 - in.uv.y) * 0.65;
        // fed by the melt: brighter while the window is dissolving
        let feeding = sstep(0.10, 0.60, p) * (1.0 - sstep(0.70, 0.90, p));
        col *= 1.0 + feeding * 0.35;
        // cool-down: crusts over and dims out
        col = mix(col, vec3<f32>(0.05, 0.045, 0.05), cool * 0.9);
        col *= (1.0 - cool * 0.55);
        let edge = sstep(0.5, 0.42, abs(in.uv.x - 0.5));
        let a = edge * in.h * (1.0 - cool * 0.4);
        return vec4<f32>(col * a, a);
    }

    if (kind < 1.5) {
        // Melt shading by LOCAL melt amount m (in.h):
        //   m 0.0-0.25  scorch — content darkens and chars
        //   m 0.25-0.6  molten — lava glow takes over the pixels
        //   m 0.6-1.0   burn away — alpha erodes with molten noise;
        //               embers outlast the alpha a little
        let m = clamp(in.h, 0.0, 1.0);
        let smp = textureSampleLevel(tex, samp, in.uv, 0.0);
        let sizzle = fbm(in.uv * 11.0 + vec2<f32>(t * 2.4, t * 0.7));
        var col = vec3<f32>(smp.rgb);
        col = mix(col, col * vec3<f32>(0.5, 0.25, 0.1), sstep(0.05, 0.35, m));
        let lava_col = mix(vec3<f32>(1.0, 0.32, 0.02), vec3<f32>(1.0, 0.85, 0.3), sizzle);
        col = mix(col, lava_col * (0.85 + 0.8 * sizzle), sstep(0.3, 0.7, m));
        col += vec3<f32>(1.0, 0.65, 0.15) * sstep(0.15, 0.45, m)
             * (1.0 - sstep(0.6, 0.9, m)) * sizzle * 0.8;
        let dis = sstep(0.62, 1.0, m) * sstep(0.4, 0.85, sizzle);
        let a = clamp(smp.a * (1.0 - dis), 0.0, 1.0);
        let ember = dis * sstep(0.5, 0.9, sizzle);
        let aa = clamp(a + ember * 0.5, 0.0, 1.0);
        var out_col = col * aa;
        out_col += vec3<f32>(1.0, 0.45, 0.1) * ember * aa * 0.6;
        return vec4<f32>(out_col, aa);
    }

    if (kind < 2.5) {
        // Flame billboard: white-yellow core -> orange -> red, fading
        // in fast and out late, flickering with noise; dies at cool.
        let life = in.aux.y;
        let d = length(in.uv * 2.0 - vec2<f32>(1.0));
        let flicker = fbm(vec2<f32>(in.uv.x * 5.0 + in.aux.x * 17.0, in.uv.y * 3.0 + t * 2.6));
        let body = sstep(1.0, 0.10, d + flicker * 0.30);
        let heat = clamp((1.0 - d) * (1.25 - life * 0.75), 0.0, 1.5);
        var col = mix(vec3<f32>(0.85, 0.10, 0.0), vec3<f32>(1.0, 0.55, 0.05), heat);
        col = mix(col, vec3<f32>(1.0, 0.95, 0.55), pow(heat, 3.0));
        let fade = sstep(0.0, 0.10, life) * (1.0 - sstep(0.55, 1.0, life));
        let a = clamp(body * fade * (1.0 - cool), 0.0, 1.0);
        return vec4<f32>(col * a, a);
    }

    // kind >= 2.5 reserved; every path must return.
    return vec4<f32>(0.0);
}
