// tornado — the 3D storm (M2+).
//
// A screen-aligned perspective camera (D px out of the screen; z=0
// projects 1:1 onto overlay pixels, so the storm stays anchored to
// screen coordinates). Geometry is parametric: the vertex shader
// rebuilds the funnel from genie's math every frame — S-snake axis,
// concave taper (h^0.62), live turbulence, form/collapse lifecycle.
//
// Window-replacement styles (drawn from the shared storm mesh):
//   kind 0  flat window quad (stash/open genie shrink)
//   kind 1  funnel tube
//   kind 2  helical window-content streamers
//   kind 3  drain debris billboards
//   kind 4  deconstruct pieces (shatter grid, spiral into the funnel)
//   kind 5  genie — the window pours into the drain as a narrowing
//           curved tail (macOS genie, tornado edition)
//
// Everything outputs premultiplied alpha.

struct Storm {
    rect: vec4<f32>,     // window rect x,y,w,h (buffer px)
    out_time: vec4<f32>, // overlay W, H, time_s, progress
    geom: vec4<f32>,     // axis_x, mouth_y, r_mouth, drain_y
    params: vec4<f32>,   // twist, turbulence, darkness, feed
    params2: vec4<f32>,  // bands, width, horizon, rim_glow
    extra: vec4<f32>,    // shadow_dy, shadow_on, unused, unused
};

@group(0) @binding(0) var<uniform> st: Storm;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
// CPU cloth sim positions (kept for Cloth-style experiments):
// [x, y, z, absorb] per grid point (29x21).
@group(0) @binding(3) var<storage, read> cloth_pts: array<vec4<f32>>;

const CAM_D: f32 = 2200.0;
const STORM_DARK = vec3<f32>(0.07, 0.08, 0.115);
const STORM_LIGHT = vec3<f32>(0.24, 0.27, 0.34);

// ---- genie noise (ported verbatim) -----------------------------------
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

// smoothstep that tolerates reversed edges (genie used GLSL's de-facto
// inverted behavior; WGSL leaves smoothstep(low>high) indeterminate)
fn sstep(a: f32, b: f32, x: f32) -> f32 {
    let t = clamp((x - a) / (b - a), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// flying-cloth energy field: bright streaks where the fabric moves
fn pull_energy(uv: vec2<f32>, t: f32) -> f32 {
    let flow = fbm(vec2<f32>(uv.x * 4.0 + t * 2.2, uv.y * 5.0 - t * 3.1));
    let streak = 0.5 + 0.5 * sin(uv.y * 24.0 - t * 14.0 + uv.x * 9.0);
    return clamp(flow * 0.65 + streak * 0.5, 0.0, 1.0);
}

// ---- funnel math (genie port) -----------------------------------------
// S-snake: thin end (drain, h→0) snakes hard, mouth stays put.
fn snake(h: f32, t: f32, turb: f32, form: f32) -> f32 {
    let amp = mix(14.0, 90.0, (1.0 - h) * (1.0 - h)) * (0.4 + 0.6 * turb);
    return (sin(h * 5.5 + t * 1.3) * amp
            + fbm(vec2(h * 3.0, t * 0.9)) * 40.0 * (1.0 - h))
         * sstep(1.02, 0.2, h) * form;
}
// concave taper: wide mouth, thin rope at the drain
fn funnel_radius(h: f32, r_mouth: f32, form: f32, collapse: f32) -> f32 {
    let r = mix(7.0, r_mouth, pow(clamp(h, 0.0, 1.0), 0.62));
    return r * form * (1.0 - 0.85 * collapse);
}
// the portal swells as it feeds (the reference video's magnification)
fn mouth_r(p: f32) -> f32 {
    return st.geom.z * (1.0 + 0.45 * sstep(0.12, 0.92, p));
}
fn axis_x(h: f32, t: f32, turb: f32, form: f32) -> f32 {
    return st.geom.x + snake(h, t, turb, form);
}
fn axis_y(h: f32, collapse: f32) -> f32 {
    return mix(st.geom.w, st.geom.y, h) + collapse * h * h * 80.0;
}

// screen-aligned perspective: z=0 maps 1:1 to overlay pixels
fn to_clip(p: vec3<f32>) -> vec4<f32> {
    let w = st.out_time.x;
    let h = st.out_time.y;
    let persp = CAM_D / (CAM_D - p.z);
    let nx = (p.x - w * 0.5) / (w * 0.5) * persp;
    let ny = -(p.y - h * 0.5) / (h * 0.5) * persp;
    return vec4<f32>(nx, ny, 0.0, 1.0);
}

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) h: f32,
    @location(1) theta: f32,
    @location(2) uv: vec2<f32>,
    @location(3) aux: vec2<f32>,   // x: kind, y: kind extra
};

@vertex
fn vs(
    @location(0) h: f32,
    @location(1) theta: f32,
    @location(2) kind: f32,
    @location(3) uv: vec2<f32>,
    @location(4) aux: vec2<f32>,
) -> VOut {
    let t = st.out_time.z;
    let p = st.out_time.w;
    let form = sstep(0.02, 0.16, p);
    let collapse = sstep(0.86, 1.0, p);
    let feed_gate = sstep(0.04, 0.42, p);

    var out: VOut;
    out.h = h;
    out.theta = theta;
    out.uv = uv;
    out.aux = vec2<f32>(kind, aux.y);

    if (kind < 0.5) {
        // window quad: shrink into the mouth + wobble (genie port)
        let rect = st.rect;
        var world = vec2<f32>(rect.x + uv.x * rect.z, rect.y + uv.y * rect.w);
        let mouth = vec2<f32>(axis_x(0.5, t, st.params.y, form),
                              mix(st.geom.y, st.geom.w, 0.1));
        let shrink = 1.0 - st.params.w * feed_gate * 0.95;
        world = mouth + (world - mouth) * shrink;
        let wob = vec2<f32>(
            vnoise(world / 15.0 + vec2<f32>(0.0, t * 2.4)),
            vnoise(world / 15.0 + vec2<f32>(8.2, t * 1.9))) - vec2<f32>(0.5);
        world += wob * 26.0 * st.params.w * feed_gate * st.params.y;
        out.pos = to_clip(vec3<f32>(world, 0.0));
        return out;
    }

    if (kind < 1.5) {
        // funnel tube surface
        let r0 = funnel_radius(h, mouth_r(p), form, collapse);
        let y = axis_y(h, collapse);
        let tear = (fbm(vec2<f32>(y / 22.0 + t * 1.4, cos(theta) * 20.0)) - 0.5)
                 * r0 * 0.35 * (0.5 + 0.8 * h);
        let r = r0 + tear;
        let ax = axis_x(h, t, st.params.y, form);
        let world = vec3<f32>(ax + r * cos(theta), y, r * sin(theta));
        out.pos = to_clip(world);
        return out;
    }

    if (kind < 2.5) {
        // helical streamer strip on the column surface
        let spin = t * (1.4 + st.params.x * 0.3);
        let th = theta + spin * (0.6 + 0.8 * h);
        let r0 = funnel_radius(h, mouth_r(p), form, collapse);
        let r = r0 * 1.04 + aux.y * (5.0 + r0 * 0.05);
        let ax = axis_x(h, t, st.params.y, form);
        let y = axis_y(h, collapse);
        let world = vec3<f32>(ax + r * cos(th), y + sin(th * 2.0) * 3.0, r * sin(th));
        out.pos = to_clip(world);
        return out;
    }

    if (kind < 3.5) {
        // drain debris billboard (kind 3): orbit in 3D, screen-space
        // expand — orbit scaled to the funnel so the cloud hugs small
        // storms too.
        let phase = aux.x;
        let frac = aux.y;
        let ang = phase + t * (1.8 + frac * 1.6);
        let rm = max(mouth_r(p), 90.0);
        let rr = rm * (0.10 + frac * 0.42) * form * (1.0 - 0.65 * collapse);
        let cy = st.geom.w - rm * 0.03 - frac * rm * 0.14
               + sin(t * 2.2 + phase * 7.0) * rm * 0.03;
        let center = vec3<f32>(
            axis_x(0.0, t, st.params.y, form) + cos(ang) * rr,
            cy,
            sin(ang) * rr * 0.55,
        );
        let persp = CAM_D / (CAM_D - center.z);
        let size = clamp(rm * 0.035, 3.0, 12.0) * (0.5 + frac * 0.9) * persp;
        out.pos = to_clip(center);
        out.pos.x += uv.x * size / (st.out_time.x * 0.5);
        out.pos.y -= uv.y * size / (st.out_time.y * 0.5);
        out.uv = uv;
        return out;
    }

    if (kind < 4.5) {
        // kind 4: deconstruct pieces — fragments spiral into the
        // funnel. Each vertex: uv = texture patch corner, h =
        // departure delay (bottom rows first), theta = impact angle,
        // aux.x = seed.
        let d = h;
        let start = 0.10 + d * 0.45;
        let s = sstep(start, start + 0.22, p);
        let rect = st.rect;
        let base = vec2<f32>(rect.x + uv.x * rect.z, rect.y + uv.y * rect.w);
        let pc = (floor(uv * vec2<f32>(14.0, 10.0)) + vec2<f32>(0.5)) / vec2<f32>(14.0, 10.0);
        let off = vec2<f32>((uv.x - pc.x) * rect.z, (uv.y - pc.y) * rect.w);
        let dx0 = base.x - st.geom.x;
        let theta0 = select(0.0, 3.14159265, dx0 < 0.0);
        let r0 = abs(dx0);
        let h_e = mix(0.30, 0.72, aux.x);
        let th_e = theta;
        let r_e = funnel_radius(h_e, mouth_r(p), 1.0, 0.0) * 1.02;
        let y_e = mix(st.geom.w, st.geom.y, h_e);
        let ang = mix(theta0, th_e, s) + s * (2.0 + aux.x * 3.0) + t * 0.7 * s;
        let rr = mix(r0, r_e, s);
        let yy = mix(base.y, y_e, s * s);
        let axc = axis_x(h_e, t, st.params.y, form);
        let center = vec3<f32>(axc + rr * cos(ang), yy, rr * sin(ang));
        let tumble = aux.x * 6.2831853 + s * (9.0 + aux.x * 14.0);
        let cs = cos(tumble);
        let sn = sin(tumble);
        let off_r = vec2<f32>(off.x * cs - off.y * sn, off.x * sn + off.y * cs)
                  * (1.0 - 0.4 * s);
        out.pos = to_clip(center + vec3<f32>(off_r.x, off_r.y, 0.0));
        out.uv = uv;
        out.h = s;
        return out;
    }

    // kind 5: genie — structured rows. Bottom rows (gy near 1) bend
    // first: the window pours into the drain as a narrowing curved
    // tail, content compressing and brightening as it compresses.
    // Shadow pass: drop the whole sheet down (extra.x = dy px).
    let shadow_drop = st.extra.x * st.extra.y;
    let gy = uv.y;
    let sweep = sstep(0.12, 0.92, p);
    let spread = 0.45;
    let pull = sstep(0.0, 1.0, sweep * (1.0 + spread) + gy * spread - spread);
    let eased = pull * pull * (3.0 - 2.0 * pull);
    let rect = st.rect;

    // Row rest geometry.
    let base = vec2<f32>(rect.x + uv.x * rect.z, rect.y + uv.y * rect.w);
    let row_y = rect.y + gy * rect.w;
    let row_cx = rect.x + rect.z * 0.5;

    // The tail: rows flow toward the drain with an S-wobble.
    let wob = sin(eased * 9.0 + gy * 5.0 + t * 3.4) * 45.0 * eased;

    // Row center travels to the drain x; width narrows into the neck.
    let cx = mix(row_cx, st.geom.x, eased) + wob;
    let half_w = mix(rect.z * 0.5, mouth_r(p) * 0.14, eased) * (1.0 - 0.25 * eased);
    // Row y bends down to the drain, accelerating into the throat.
    let ty = mix(row_y, st.geom.w + 6.0, eased * eased);

    // Corner position within the narrowing row.
    let x = cx + (uv.x - 0.5) * 2.0 * half_w;
    // Ripple along the tail.
    let ripple = sin(gy * 26.0 - sweep * 20.0 + uv.x * 4.0) * 14.0 * eased * (1.0 - eased) * 4.0;

    // The whole sheet starts to CORKSCREW while still flat: rotate the
    // rows around the sheet center as the pull advances — the pour
    // reads as spinning into the drain from the first frames.
    let sheet_c = vec2<f32>(rect.x + rect.z * 0.5, rect.y + rect.w * 0.5);
    let rot = eased * 0.95;
    let rel_x = x + ripple - sheet_c.x;
    let rel_y = ty - sheet_c.y;
    let cs = cos(rot);
    let sn = sin(rot);
    let fx = sheet_c.x + rel_x * cs - rel_y * sn;
    let fty = sheet_c.y + rel_x * sn + rel_y * cs;

    // THE TWIST: as a row's pour completes it wraps around the funnel
    // axis — the sheet corkscrews into the drain like ribbon around a
    // drill bit. The wrap reuses the funnel math (radius, S-snake
    // axis), so the twist reads as one continuous vortex; rows at
    // different heights wrap at different funnel depths, forming a
    // spiral staircase into the throat. aux.y carries the wrap amount
    // to the fragment stage (far side of the wrap dims).
    let wrap = sstep(0.08, 0.85, eased);
    let h_row = mix(0.85, 0.06, pow(eased, 1.5));
    let th = (uv.x - 0.5) * 6.2831853 * (3.2 * wrap + 0.5)
           + t * 2.8 * wrap
           + 3.14159265 * wrap;
    let rr = funnel_radius(h_row, mouth_r(p), form, collapse) * (1.0 + 0.12 * wrap);
    let axc = axis_x(h_row, t, st.params.y, form);
    let yc = axis_y(h_row, collapse);
    let helix = vec3<f32>(
        axc + rr * cos(th),
        yc + sin(th * 2.0) * rr * 0.10,
        rr * sin(th));
    let flat = vec3<f32>(fx, fty + shadow_drop, eased * 40.0);
    if (kind < 5.5) {
    out.pos = to_clip(mix(flat, helix, wrap));
    out.aux = vec2<f32>(kind, wrap);
    out.uv = uv;
    out.h = pull;
    return out;
    }

    if (kind < 6.5) {
        // LAVA POOL: forms at the bottom edge (rises from below),
        // spreads as it heats, top edge waves.
        let form_gate = sstep(0.02, 0.22, p);
        let spread = 0.75 + 0.35 * sstep(0.10, 0.60, p);
        let half_w = st.geom.z * spread;
        let bottom = st.geom.w + 30.0;
        let surf = st.geom.y + (1.0 - form_gate) * 80.0;
        let local_x = (uv.x - 0.5) * 2.0 * half_w;
        let x = st.geom.x + local_x;
        let wave = (sin(uv.x * 9.0 + t * 2.2) + sin(uv.x * 17.0 - t * 3.1) * 0.5)
                 * 7.0 * form_gate * (1.0 - uv.y);
        let y = surf + uv.y * (bottom - surf) + wave;
        out.pos = to_clip(vec3<f32>(x, y, 0.0));
        out.uv = uv;
        out.h = form_gate;
        return out;
    }

    if (kind < 7.5) {
        // MELTING SHEET: the window slides down into the pool with a
        // melting wobble; fragments report their depth-into-lava via
        // out.h (0 = above the surface, 1 = deep in it).
        let rect = st.rect;
        let melt = sstep(0.12, 0.80, p);
        let bottom = st.geom.w + 30.0;
        let base = vec2<f32>(rect.x + uv.x * rect.z, rect.y + uv.y * rect.w);
        let sink = melt * (bottom - rect.y) * 1.08;
        let wobble = sin(uv.y * 12.0 + t * 5.0 + uv.x * 3.0) * 11.0 * melt;
        let x = base.x + wobble;
        let y = base.y + sink;
        let frag_y = y;
        let surf = st.geom.y;
        out.pos = to_clip(vec3<f32>(x, y, 0.0));
        out.uv = uv;
        out.h = clamp((frag_y - surf) / 240.0, 0.0, 1.0);
        out.aux = vec2<f32>(kind, frag_y);
        return out;
    }

    if (kind < 8.5) {
        // FLAMES: billboards rising off the pool, flickering. aux =
        // (phase, frac); life loops 0..1 per flame.
        let phase = aux.x;
        let frac = aux.y;
        let life = fract(t * (0.45 + frac * 0.45) + phase);
        let half_w = st.geom.z * (0.85 + 0.15 * sstep(0.10, 0.60, p));
        let cx = st.geom.x + (frac - 0.5) * 2.0 * half_w * 0.92;
        let surf = st.geom.y + sin(cx * 0.02 + t * 2.2) * 5.0;
        let rise = life * (80.0 + frac * 170.0);
        let drift = sin(t * (1.2 + frac * 1.5) + phase) * 15.0 * life;
        let size = (9.0 + frac * 20.0) * (0.35 + life * 1.1) * (1.25 - life);
        out.pos = to_clip(vec3<f32>(
            cx + drift + uv.x * size,
            surf - rise - uv.y * size * 1.35,
            0.0,
        ));
        out.uv = uv;
        out.aux = vec2<f32>(kind, life);
        out.h = frac;
        return out;
    }

    // kind >= 8.5 is reserved; unreachable in practice, but every
    // control path must return the declared type.
    return out;
}

@fragment
fn fs(in: VOut, @builtin(front_facing) ff: bool) -> @location(0) vec4<f32> {
    let kind = in.aux.x;
    let t = st.out_time.z;
    let p = st.out_time.w;
    let form = sstep(0.02, 0.16, p);
    let collapse = sstep(0.86, 1.0, p);
    let dim = select(1.0, 0.45, !ff); // far side of the tube reads darker

    if (kind < 0.5) {
        // window raster: genie shrink (vertex) + fragment tear/erosion
        var suv = in.uv;
        suv += (vec2<f32>(
                    vnoise(in.uv * 9.0 + vec2<f32>(0.0, t * 2.4)),
                    vnoise(in.uv * 9.0 + vec2<f32>(3.7, t * 1.9))) - vec2<f32>(0.5))
             * 0.03 * st.params.w;
        let s = textureSampleLevel(tex, samp, clamp(suv, vec2<f32>(0.001), vec2<f32>(0.999)), 0.0);
        // rows eaten from the bottom (drain side) as the feed advances
        let eaten = sstep(0.55, 1.02,
            in.uv.y * (0.6 + 0.9 * st.params.w * sstep(0.04, 0.5, p)));
        let win_a = s.a * (1.0 - eaten)
            * (1.0 - 0.35 * sstep(0.55, 1.0, p) * st.params.w);
        let a = clamp(win_a * form, 0.0, 1.0);
        return vec4<f32>(vec3<f32>(s.rgb) * a, a);
    }

    if (kind < 1.5) {
        // genie column shading over (h, θ)
        let facing = abs(sin(in.theta));
        let edge = sstep(0.0, 0.55, facing);
        let stripe = sin(cos(in.theta) * (0.05 + 0.012 * st.params2.x)
                         + in.h * 7.0 - t * (1.4 + st.params.x * 0.3));
        let billow = fbm(vec2<f32>(in.theta * 2.2 + in.h * 8.0 - t * 1.1,
                                   in.h * 6.0 - t * 2.0));
        let wisp_n = fbm(vec2<f32>(in.theta * 1.7 + t * 1.2,
                                   in.h * 9.0 - t * 2.4) + st.params.x * 3.0);
        let body_a = (0.34 + 0.62 * edge) * (0.5 + 0.5 * wisp_n);
        let dens = body_a * (0.66 + 0.2 * stripe + 0.30 * billow);
        let shade = mix(0.45, 1.0, sstep(0.0, 1.0, in.h));
        var fcol = mix(STORM_DARK, STORM_LIGHT,
                       clamp(0.25 + 0.5 * wisp_n + 0.25 * billow, 0.0, 1.0)) * shade;
        // the window's own material wraps in as bright backlit streamers
        let feed_uv = vec2<f32>(clamp(0.5 + cos(in.theta) * 0.45, 0.03, 0.97),
                                clamp(1.0 - in.h, 0.02, 0.98));
        let tint = textureSampleLevel(tex, samp, feed_uv, 0.0);
        let tint_l = max(tint.a, 0.04);
        let tint_c = vec3<f32>(tint.rgb) / tint_l;
        let streamer = sstep(0.35, 0.95, in.h) * (0.5 + 0.5 * billow);
        fcol = mix(fcol, tint_c * 1.1 + vec3<f32>(0.05),
                   0.5 * streamer * tint_l * st.params.w);
        let tip_fade = 1.0 - collapse * sstep(0.9, 1.0, in.h);
        let a = clamp(dens, 0.0, 1.0) * st.params.z * form * dim * tip_fade;
        return vec4<f32>(fcol * a, a);
    }

    if (kind < 2.5) {
        // streamer strip: window pixels flowing down, thinning as they fall
        let suv = vec2<f32>(
            clamp(0.12 + 0.76 * in.aux.x * 0.5, 0.02, 0.98),
            clamp(1.0 - in.uv.x - t * 0.05, 0.02, 0.98));
        let s = textureSampleLevel(tex, samp, suv, 0.0);
        let flicker = 0.6 + 0.4 * fbm(vec2<f32>(in.uv.x * 6.0 - t * 3.0,
                                                in.aux.x * 9.0));
        let width_edge = 1.0 - in.uv.y * in.uv.y;
        let a = clamp(s.a * st.params.w * form
                      * (1.0 - in.uv.x * 0.55) * flicker * width_edge, 0.0, 1.0)
              * (1.0 - 0.5 * sstep(0.86, 1.0, p));
        let col = vec3<f32>(s.rgb) * 1.25 + vec3<f32>(0.06);
        return vec4<f32>(col * a, a);
    }

    if (kind < 3.5) {
        // drain debris sprite
        let d = length(in.uv);
        let swirl = fbm(vec2<f32>(in.aux.y * 12.0, t * 1.5));
        let a = sstep(1.0, 0.2, d) * (0.3 + 0.55 * swirl)
              * st.params.z * form;
        let col = mix(STORM_LIGHT, STORM_DARK, 0.55)
                * (1.0 + st.params2.w * 0.6 * (0.5 + 0.5 * swirl));
        return vec4<f32>(col * a, a);
    }

    if (kind < 4.5) {
        // kind 4: deconstruct piece — its texture patch, tumbling,
        // fading as the funnel absorbs it.
        let s = in.h;
        let smp = textureSampleLevel(tex, samp, in.uv, 0.0);
        let shade = 1.0 - 0.35 * s * st.params.y;
        let fade = 1.0 - sstep(0.85, 1.0, s);
        let flicker = 0.92 + 0.08 * fbm(vec2<f32>(in.uv.y * 8.0 + in.aux.x * 5.0, t * 4.0));
        let a = clamp(smp.a * fade * flicker, 0.0, 1.0);
        return vec4<f32>(vec3<f32>(smp.rgb) * shade * a, a);
    }

    // shadow pass: flat dark silhouette of the sheet
    if (st.extra.y > 0.5) {
        return vec4<f32>(vec3<f32>(0.0, 0.0, 0.0) * 0.32, 0.32);
    }
    // kind 5: genie — the window's own pixels compressing into the
    // narrowing tail. Content brightens as it compresses (energy);
    // once the sheet wraps the funnel, the ribbon's far side dims so
    // the corkscrew reads in 3D.
    if (kind < 5.5) {
    let pull = in.h;
    let wrap = in.aux.y;
    let smp = textureSampleLevel(tex, samp, in.uv, 0.0);
    let energize = 1.0 + 0.7 * pull * (0.6 + 0.4 * fbm(in.uv * 6.0 + vec2<f32>(t * 3.0)));
    let face_dim = select(1.0, 0.55, !ff);
    let twist_dim = mix(1.0, face_dim, wrap);
    let fade = 1.0 - sstep(0.97, 1.0, pull);
    let a = clamp(smp.a * fade, 0.0, 1.0);
    return vec4<f32>(vec3<f32>(smp.rgb) * energize * twist_dim * a, a);
    }

    if (kind < 6.5) {
        // Lava surface: flowing molten noise, crust plates with
        // glowing cracks, hottest at the waterline. Fully opaque.
        let px = in.uv * vec2<f32>(7.0, 1.6);
        let flow = fbm(px + vec2<f32>(t * 0.30, t * 0.10));
        let flow2 = fbm(px * 2.4 - vec2<f32>(t * 0.45, t * 0.05));
        let heat = clamp(flow * 0.7 + flow2 * 0.5, 0.0, 1.0);
        let crust_n = fbm(px * 0.75 + vec2<f32>(t * 0.04, 0.0));
        let crust = sstep(0.55, 0.78, crust_n);
        let deep = vec3<f32>(0.30, 0.02, 0.0);
        let mid = vec3<f32>(0.95, 0.20, 0.02);
        let hot = vec3<f32>(1.0, 0.78, 0.28);
        var col = mix(deep, mid, heat);
        col = mix(col, hot, pow(heat, 3.0));
        col = mix(col, vec3<f32>(0.07, 0.04, 0.04), crust * 0.85);
        col += vec3<f32>(1.0, 0.42, 0.05) * crust * heat * 0.55;
        col += vec3<f32>(1.0, 0.55, 0.10) * (1.0 - in.uv.y) * 0.55;
        let edge = sstep(0.5, 0.42, abs(in.uv.x - 0.5));
        let a = edge * in.h;
        return vec4<f32>(col * a, a);
    }

    if (kind < 7.5) {
        // Melting window: char + lava conversion below the surface
        // line, ember sparkle at the melt line, dissolve once deep.
        let melt = clamp(in.h, 0.0, 1.0);
        let smp = textureSampleLevel(tex, samp, in.uv, 0.0);
        let sizzle = fbm(in.uv * 9.0 + vec2<f32>(t * 1.8, 0.0));
        var col = vec3<f32>(smp.rgb);
        col = mix(col, col * vec3<f32>(0.55, 0.28, 0.12), sstep(0.0, 0.45, melt) * 0.85);
        let lava_col = mix(vec3<f32>(1.0, 0.35, 0.05), vec3<f32>(1.0, 0.8, 0.25), sizzle);
        col = mix(col, lava_col * (0.9 + 0.7 * sizzle), sstep(0.45, 1.0, melt));
        col += vec3<f32>(1.0, 0.6, 0.15) * sstep(0.0, 0.35, melt) * sizzle * 0.55;
        let dis = sstep(0.55, 1.0, melt);
        let a = clamp(smp.a * (1.0 - dis * sstep(0.30, 0.75, sizzle)), 0.0, 1.0);
        let aa = clamp(a + sstep(0.25, 1.0, melt) * 0.3 * sizzle, 0.0, 1.0);
        return vec4<f32>(col * aa, aa);
    }

    if (kind < 8.5) {
        // Flame billboard: white-yellow core -> orange -> red, fading
        // in fast and out late, flickering with noise.
        let life = in.aux.y;
        let d = length(in.uv);
        let flicker = fbm(vec2<f32>(in.uv.x * 5.0 + in.aux.x * 17.0, in.uv.y * 3.0 + t * 2.6));
        let body = sstep(1.0, 0.10, d + flicker * 0.30);
        let heat = clamp((1.0 - d) * (1.25 - life * 0.75), 0.0, 1.5);
        var col = mix(vec3<f32>(0.85, 0.10, 0.0), vec3<f32>(1.0, 0.55, 0.05), heat);
        col = mix(col, vec3<f32>(1.0, 0.95, 0.55), pow(heat, 3.0));
        let fade = sstep(0.0, 0.10, life) * (1.0 - sstep(0.55, 1.0, life));
        let a = clamp(body * fade, 0.0, 1.0);
        return vec4<f32>(col * a, a);
    }

    // kind >= 8.5 reserved; every path must return.
    return vec4<f32>(0.0);
}
