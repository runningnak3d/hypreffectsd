precision highp float;
precision highp sampler3D;
// Shared by every smoke pass. Positions are logical pixels from the window centre.
uniform sampler3D u_noise;
float noise3(vec3 p) { return texture(u_noise, (p + .5) / 32.0).r; }

// Previous fluid coordinates: resizing changes the domain without stretching detached
// wisps or throwing away their velocity and density.


vec2 previousUV(vec2 uv, vec2 shift) { return (uv - .5) * p02.xy + .5 + shift; }

// Opening and closing (see SmokeFrame): how far the body is the travelling head, its velocity,
// the window point conversion is ordered from, entering-edge streams, and the style-wide
// density and variation.



// Static order in which the material unravels: rim first in movement, or outward
// from p10.zw in a close. A fixed material point does not feed or drain the fluid.
float conversionPhase(vec2 luv, float s, float seed) {
    vec2 c = clamp(luv, 0.0, 1.0) - .5;
    float edge = smoothstep(.2, .98, 2.0 * max(abs(c.x), abs(c.y)));
    float broad = .62 * noise3(vec3(luv * 2.6, seed * 31.0)) +
        .38 * noise3(vec3(luv * 7.3, seed * 31.0 + 7.0));
    float threshold = .7 - .36 * edge;
    float reach = clamp(length(clamp(luv, 0.0, 1.0) - p10.zw) / 1.1, 0.0, 1.0);
    threshold = mix(threshold, .3 + .55 * reach, p09.z);
    threshold = clamp(threshold + .5 * (broad - .5), .25, .9);
    return s <= 0.0 ? 0.0 : smoothstep(threshold - .25, threshold + .07, s);
}

// Signed distance to the window rectangle and its outward direction.
float rectDistance(vec2 rel, vec2 halfsize, out vec2 outward) {
    vec2 q = abs(rel) - halfsize;
    if (max(q.x, q.y) > 0.0) {
        outward = normalize(max(q, 0.0)) * sign(rel);
    } else {
        outward = q.x > q.y ? vec2(sign(rel.x), 0.0) : vec2(0.0, sign(rel.y));
    }
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0);
}

// The smoke body (see SmokeBody): half extents, corner radius, inertial offset and stretch,
// plus how far it has contracted. At p07.w zero it is exactly the window rectangle.



// Window-relative point to the body's own unstretched frame. The trailing side elongates
// much more than the leading side, giving a moving body a compressed front and drawn-out tail.
vec2 bodyLocal(vec2 rel) {
    vec2 p = rel - p06.zw;
    float s = length(p07.xy);
    if (s < 1e-4) {
        return p;
    }
    vec2 dir = p07.xy / s;
    vec2 side = vec2(-dir.y, dir.x);
    float along = dot(p, dir);
    along /= along < 0.0 ? 1.0 + 1.1 * s : 1.0 + .2 * s;
    return along * dir + dot(p, side) * (1.0 + .3 * s) * side;
}
// Texture coordinate of the contracted window at a window-relative point.
vec2 bodyUV(vec2 rel) { return bodyLocal(rel) / (2.0 * p06.xy) + .5; }
// Exact signed distance to the body's rounded rectangle, in its own frame.
float bodyLocalDistance(vec2 q) {
    vec2 outward;
    float r = min(p07.z, min(p06.xy.x, p06.xy.y));
    return rectDistance(q, p06.xy - r, outward) - r;
}
float bodyDistance(vec2 rel) { return bodyLocalDistance(bodyLocal(rel)); }
// Size against which body turbulence is measured.
float bodyScale() { return max(2.0 * min(p06.xy.x, p06.xy.y), 48.0); }


bool finiteWake() { return p14.z > 0.0 && p09.y <= 0.0; }
// The detached wake feathers over the last quarter of its reach in logical pixels. Its
// envelope doesn't rotate when the window turns: only the attached shell uses the stretch.
float trailReach(vec2 rel, float sd, float scale) {
    if (sd <= .3 * scale) {
        return 1.0;
    }
    float distance = bodyLocalDistance(rel - p06.zw);
    float wake = 1.0 - smoothstep(.75, 1.0, distance / p14.z);
    float fringe = 1.0 - smoothstep(.3 * scale, .55 * scale, sd);
    return max(wake, fringe);
}

// Full attachment through the rounded body's core, feathering to ordinary world-space flow.
float dragAttachment(vec2 rel) {
    float feather = max(.18 * bodyScale(), 4.0);
    return 1.0 - smoothstep(-feather, feather, bodyDistance(rel));
}
float dragRetention(vec2 rel, vec2 displacement) {
    float destination = dragAttachment(rel) * p08.xyz.z;
    float source = dragAttachment(rel + p08.xyz.xy - displacement) * p08.xyz.z;
    return 1.0 - max(source - destination, 0.0);
}

// Content resolves only inside the growing head and where live smoke has gathered.
// The last part of the clock settles any remaining thin pockets into the exact surface.
float openingMaterial(vec2 rel, vec2 luv, float dye, float smoke, float seed, float extent) {
    if (smoke <= 0.0) {
        return 1.0;
    }
    float progress = 1.0 - smoke;
    vec2 farthest = max(p10.zw, 1.0 - p10.zw);
    float reach = clamp(length(luv - p10.zw) / length(farthest), 0.0, 1.0);
    float grain = .68 * noise3(vec3(luv * 4.0, seed * 31.0)) +
                  .32 * noise3(vec3(luv * 13.0, seed * 31.0 + 7.0));
    float arrival = .50 * reach * reach + .12 * grain;
    float body = 1.0 - smoothstep(-.06, .07, bodyDistance(rel) / extent + .1 * (grain - .5));
    float contact = smoothstep(.025, .30, dye) * body;
    return smoothstep(arrival, arrival + .31, progress) *
        mix(contact, 1.0, smoothstep(.70, 1.0, progress));
}

// The smoke body's dense core: the body shape with a boundary that boils with two octaves of
// noise travelling with the body, so no straight window edge survives in the smoke.
float bodyMask(vec2 rel, float t, float seed, float grow) {
    vec2 q = bodyLocal(rel);
    float scale = bodyScale();
    float shortest = min(p06.xy.x, p06.xy.y);
    float rounding = mix(.45 * shortest, max(p07.z, .2 * shortest), p07.w);
    vec2 outward;
    float sd = rectDistance(q, p06.xy - rounding, outward) - rounding;
    float broad = noise3(vec3(q / scale * 1.9, t * .4 + seed * 5.0)) - .5;
    float fine = noise3(vec3(q / scale * 5.3 + 3.0, t * .9 + seed * 3.0)) - .5;
    float d = sd + (broad * .7 + fine * .3) * scale - grow * scale;
    return 1.0 - smoothstep(-.16 * scale, .02 * scale, d);
}

// Local edge motion exists even when a centred resize has no translation. Keep it
// separate from the incompressible velocity solve, which would cancel this dilation.
vec2 resizeVelocity(vec2 rel) {
    return (rel - p06.zw) * p02.zw * (1.0 - p09.y);
}

// Transport of the density alone, outside the incompressible flow: the pressure solve cancels
// any flow converging on a point, so smoke gathering into the head is moved directly. Opening
// draws loose smoke into the growing head; closing pulls the unravelled window after it while
// it travels, so the remainder trails behind the leading mass.
vec2 gatherDrift(vec2 rel, vec2 halfsize) {
    float resizeReach = 1.0 - smoothstep(0.0, .8 * bodyScale(), bodyDistance(rel));
    vec2 resizing = resizeVelocity(rel) * resizeReach;
    if (p09.w <= 0.0 && p13.z <= 0.0) {
        return resizing;
    }
    vec2 fromHead = rel - p06.zw;
    float distance = length(fromHead);
    vec2 toHead = -fromHead / max(distance, 1.0);
    float scale = bodyScale();
    float sd = bodyDistance(rel);
    // Gathered smoke collects in a loose envelope round the head rather than packing into it.
    float outside = smoothstep(.1 * scale, .6 * scale, sd);
    float extent = max(2.0 * min(halfsize.x, halfsize.y), 48.0);
    float reach = 1.0 - smoothstep(1.2 * extent, 2.8 * extent, distance);
    vec2 drift = p09.w * reach * (toHead * outside * scale * 1.8 * min(distance / scale, 2.0) +
        p10.xy * .7 * smoothstep(0.0, .3 * scale, sd));
    drift += p13.z * outside * toHead * scale * (1.2 + 1.5 * min(sd / scale, 1.5));
    return drift + resizing;
}

// Divergence-free turbulence: curl of two octaves of evolving value noise.
vec2 curlNoise(vec3 p) {
    const float e = .07;
    float dx = noise3(p + vec3(e, 0, 0)) - noise3(p - vec3(e, 0, 0));
    float dy = noise3(p + vec3(0, e, 0)) - noise3(p - vec3(0, e, 0));
    return vec2(dy, -dx) / (2.0 * e);
}

// Window-coloured smoke density: premultiplied colour in rgb, density in alpha, plus its
// density-weighted age. The window feeds it where its material turns to smoke and absorbs it
// where it condenses; loose smoke ages and thins away over its lifetime.
uniform lowp sampler2D u_velocity_field, u_dye, u_window, u_predicted, u_age, u_predicted_age;




layout(location = 0) out vec4 frag;
layout(location = 1) out vec4 aged;

vec4 windowAt(vec2 luv) {
    return hypr_sample_source(u_window, clamp(luv, 0.0, 1.0));
}
// Scattered window colour: content survives as broad patches rather than a crisp copy.
vec4 materialAt(vec2 luv, float spread) {
    vec2 r = spread * vec2(1.0, p03.xy.x / max(p03.xy.y, 1.0));
    return windowAt(luv) * .36 + windowAt(luv + vec2(r.x, r.y * .3)) * .16 +
        windowAt(luv - vec2(r.x, r.y * .3)) * .16 + windowAt(luv + vec2(-r.x * .3, r.y)) * .16 +
        windowAt(luv - vec2(-r.x * .3, r.y)) * .16;
}

void main() {
    vec2 texel = 1.0 / p00.xy;
    vec2 uv = gl_FragCoord.xy * texel;
    vec2 rel = (uv - .5) * p00.zw + p05.zw - p03.zw;
    // MacCormack correction of the predicted transport, limited to the departure cell's
    // range so filaments stay crisp without ringing. The velocity is already scrolled.
    vec2 v = texture(u_velocity_field, uv).xy + gatherDrift(rel, p03.xy);
    vec2 displacement = p12.x * v;
    float retained = 1.0;
    if (p08.xyz.z > 0.0 && p07.w > 0.0 && dot(p08.xyz.xy, p08.xyz.xy) > 0.0) {
        float attached = dragAttachment(rel) * p08.xyz.z;
        displacement = mix(displacement, p08.xyz.xy, attached);
        retained = dragRetention(rel, displacement);
    }
    vec2 source = previousUV(uv, p01.xy) - displacement / p01.zw;
    vec4 predicted = texture(u_predicted, uv);
    vec4 dye = predicted + .5 * (texture(u_dye, previousUV(uv, p01.xy)) -
        texture(u_predicted, uv + displacement / p00.zw));
    ivec2 base = ivec2(floor(source * p00.xy - .5));
    ivec2 last = ivec2(p00.xy) - 1;
    vec4 a = texelFetch(u_dye, clamp(base, ivec2(0), last), 0);
    vec4 b = texelFetch(u_dye, clamp(base + ivec2(1, 0), ivec2(0), last), 0);
    vec4 c = texelFetch(u_dye, clamp(base + ivec2(0, 1), ivec2(0), last), 0);
    vec4 d = texelFetch(u_dye, clamp(base + ivec2(1, 1), ivec2(0), last), 0);
    dye = clamp(dye, min(min(a, b), min(c, d)), max(max(a, b), max(c, d)));
    // The age is carried by the same scheme, so the ratio of the two is the age of whatever
    // smoke arrived here, including each fragment that has split off from older smoke.
    float ageMass = texture(u_predicted_age, uv).r + .5 * (texture(u_age, previousUV(uv, p01.xy)).r -
        texture(u_predicted_age, uv + displacement / p00.zw).r);
    float ageA = texelFetch(u_age, clamp(base, ivec2(0), last), 0).r;
    float ageB = texelFetch(u_age, clamp(base + ivec2(1, 0), ivec2(0), last), 0).r;
    float ageC = texelFetch(u_age, clamp(base + ivec2(0, 1), ivec2(0), last), 0).r;
    float ageD = texelFetch(u_age, clamp(base + ivec2(1, 1), ivec2(0), last), 0).r;
    ageMass = clamp(ageMass, min(min(ageA, ageB), min(ageC, ageD)), max(max(ageA, ageB), max(ageC, ageD)));
    vec2 inbounds = step(vec2(0.0), source) * step(source, vec2(1.0));
    dye *= inbounds.x * inbounds.y * retained;
    float lifetime = max(p15.x, .05);
    float age = clamp(ageMass * inbounds.x * inbounds.y * retained / max(dye.a, 1e-4), 0.0, 1.6 * lifetime);

    vec2 w = (uv - .5) * p00.zw + p05.zw;
    vec2 wuv = rel / (2.0 * p03.xy) + .5;
    // Window content mapped onto the body: the moving window contracts into it, and a head
    // carries a scattered miniature of the window's colours.
    vec2 q = bodyLocal(rel);
    vec2 buv = q / (2.0 * p06.xy) + .5;
    // Material coordinates: the contracting moving window, or the window itself while a
    // head gathers it up or condenses into it.
    vec2 luv = mix(buv, wuv, p09.y);
    float extent = max(2.0 * min(p03.xy.x, p03.xy.y), 48.0);
    float scale = bodyScale();
    float sd = bodyLocalDistance(q);
    vec2 unused;
    float material = mix(sd, rectDistance(rel, p03.xy, unused), p09.y);
    // Moving material turns to smoke, and condensing material absorbs it, inside a ragged
    // outline that belongs to the material, so the smoke never inherits the window's
    // straight edges.
    float fray = .65 * noise3(vec3(luv * 4.3, p12.z * 17.0)) + .35 * noise3(vec3(luv * 11.0 + 5.0, p12.z * 23.0)) - .5;
    material += fray * .5 * scale * (1.0 - p09.y);
    float cell = p00.zw.x * texel.x;
    float inside = 1.0 - smoothstep(-cell, cell, material);
    float body = bodyMask(rel, p12.y, p12.z, .06 + .14 * p12.w);
    float core = bodyMask(rel, p12.y, p12.z, 0.0);
    bool opening = p09.z < 0.0;
    float formed = opening ? openingMaterial(rel, wuv, dye.a, p12.w, p12.z, extent) : 0.0;
    float phase = opening ? 1.0 - formed : conversionPhase(luv, p12.w, p12.z);
    float massed = max(p07.w, p09.y);

    // Smoke ages from the moment it leaves the body; the body, and an opening or closing
    // head, hold the age of what they carry.
    age = min(age + p12.x * (1.0 - body) * (1.0 - p09.y), 1.6 * lifetime);
    float life = age / lifetime;
    // Fresh wake smoke is dense and lasts; ageing smoke thins ever faster and breaks up in
    // patches, its thinnest wisps first; smoke past its lifetime is gone promptly. Opening
    // and closing heads keep their steady thinning. The attached mass thins slowly and
    // condensing window material reabsorbs the smoke over it.
    float patches = noise3(vec3((w + p05.xy) / extent * 3.4, p12.y * .6 + p12.z * 9.0));
    float ageing = ((.8 + 7.5 * life * life) * (1.0 + .4 * smoothstep(.2, .7, life) * (patches - .4)) +
        4.0 * (1.0 - smoothstep(.04, .5, dye.a)) * smoothstep(.3, .8, life) +
        16.0 * smoothstep(.85, 1.1, life)) / lifetime;
    float wake = mix(ageing, mix(2.6, .55, p14.y) * (1.0 + .6 * p07.w), p09.y);
    float decay = mix(wake, .25, body * (1.0 - p13.w)) +
        2.4 * p13.w * (.1 + 2.6 * patches * patches);
    float reach = finiteWake() ? trailReach(rel, sd, scale) : 1.0;
    // Drain detached dye outside the reach at a rate per second, not by reapplying the
    // screen-space feather each step. The composite applies that feather to opacity.
    decay += 36.0 * (1.0 - reach);
    // Keep the forming front fed. Only the tightly bound interior takes dye out of circulation.
    float bound = smoothstep(.60, 1.0, formed);
    decay += (opening ? 4.0 * bound : 10.0 * (1.0 - phase)) *
        inside * (.25 + p13.z + .3 * p09.x);
    // Gathering compresses smoke; beyond the body's own density the excess thins away so a
    // gathered head stays billowy instead of packing into an opaque ball.
    float full = (.55 + .6 * massed) * (.6 + .5 * p16.x);
    decay += 2.5 * p09.y * max(dye.a - 1.3 * full, 0.0);
    // Smoke drifting toward the domain edge thins out across a ragged band instead of
    // meeting a straight cut.
    vec2 edgeDistance = min(uv, 1.0 - uv);
    float ragged = noise3(vec3((w + p05.xy) / extent * 2.6, p12.y * .3 + p12.z * 3.0));
    decay += 9.0 * (1.0 - smoothstep(.015, .04 + .06 * ragged, min(edgeDistance.x, edgeDistance.y)));
    dye *= exp(-p12.x * decay);
    // Density present before any new smoke is added: it alone carries the accumulated age.
    float carried = dye.a;

    // Material that has just unravelled becomes smoke where it stood, in its own colours.
    vec2 drift = (vec2(noise3(vec3(luv * 3.0, p12.y * .4 + 3.0)),
                      noise3(vec3(luv * 3.0 + 9.0, p12.y * .4))) - .5) * .05;
    if (!opening) {
        float previous = conversionPhase(luv, p13.x, p12.z);
        dye += materialAt(luv, .012) * max(phase - previous, 0.0) * inside * 1.7 * (1.0 - .4 * massed);
    }
    // While it remains smoke, the body is kept full: denser the further it has contracted and
    // the higher the density setting, with slow seeded variations through its volume. Only
    // the deep interior of a massed body is refilled, so its wake comes from what peels off
    // the surface rather than from a continuous stream of new material.
    float feed = mix(core, bodyMask(rel, p12.y, p12.z, -.14), p07.w);
    float sustain = feed * mix(phase, 1.0, p09.y * p12.w) * p13.y *
        (1.0 - p13.w);
    if (opening) {
        sustain = max(feed, .65 * body) * (1.0 - bound * inside) * p13.y *
            (1.0 - smoothstep(.87, 1.0, 1.0 - p12.w));
    }
    // Seeded density variation; a head also carries layered folds so it never fills evenly.
    vec2 folded = q / scale;
    float folds = .65 * noise3(vec3(folded * 1.8, p12.y * .3 + p12.z * 21.0)) +
        .35 * noise3(vec3(folded * 4.4 + 7.0, p12.y * .7 + p12.z * 13.0)) - .5;
    float clumping = max(1.0 + (.6 * p16.y + 1.1 * p09.y) * folds, .15);
    float deficit = max(full * clumping * sustain - dye.a, 0.0);
    // Faster openings still gather a head instead of running the reveal before dye can arrive.
    float recharge = opening ? p12.x * 8.0 + 2.7 * max(p13.x - p12.w, 0.0)
                             : p12.x * 5.0;
    dye += materialAt(mix(luv + drift * phase, clamp(buv, 0.0, 1.0), p09.y), .03 + .08 * p09.y) *
        deficit * (1.0 - exp(-recharge));

    // A travelling mass sheds clumps of itself from its rear and flanks at irregular places
    // and times; once outside the body they carry its momentum away as the wake. Shedding
    // only tops smoke up to the body's density, so repeated passes never pile it up.
    vec2 bodyVelocity = mix(p04.xy, p10.xy, p09.y) + resizeVelocity(rel);
    float speed = length(bodyVelocity);
    if (massed > 0.0 && speed > 1.0) {
        vec2 heading = bodyVelocity / speed;
        float rear = dot(q / max(p06.xy, vec2(1.0)), -heading);
        float edge = .3 * scale;
        float aperture = 1.0;
        if (p09.y <= 0.0 && p14.w != 1.0) {
            vec2 side = vec2(-heading.y, heading.x);
            float across = abs(dot(q, side));
            float spread = dot(abs(side), p06.xy);
            if (p14.w < 1.0) {
                // Narrow the rear cross-section without disturbing the body that feeds it.
                float width = (spread + edge) * p14.w;
                aperture = 1.0 - smoothstep(width, width + .15 * scale * p14.w, across);
            } else {
                // Widen the shedding aperture and its outer layer, still only around the shell.
                float width = spread + edge;
                aperture = 1.0 - smoothstep(width, width + .15 * scale, across / p14.w);
                edge *= mix(1.0, p14.w, smoothstep(.15 * spread, .85 * spread, across));
            }
        }
        float band = aperture * smoothstep(-.12 * scale, .02 * scale, sd) *
            (1.0 - smoothstep(.05 * scale, edge, sd)) * smoothstep(-.2, .6, rear);
        float puffs = smoothstep(.5 - .1 * p16.y, .8,
            noise3(vec3(q / scale * 3.2, p12.y * 2.3 + p12.z * 7.0)));
        float shed = reach * band * puffs * massed * mix(phase, 1.0, p09.y) * p13.y *
            smoothstep(40.0, 600.0, speed);
        dye += materialAt(clamp(buv, 0.0, 1.0), .05) * shed * p14.y * p12.x * 9.0 *
            clamp(1.0 - dye.a / full, 0.0, 1.0);
    }
    // A settling body's rim, the last part to condense, keeps fizzing off wisps of itself.
    if (p09.x > 0.0) {
        float rim = smoothstep(-.25 * scale, -.03 * scale, sd) * (1.0 - smoothstep(0.0, .12 * scale, sd));
        float puffs = smoothstep(.45, .75, noise3(vec3(q / scale * 2.6, p12.y * 1.4 + p12.z * 5.0)));
        dye += materialAt(clamp(luv, 0.0, 1.0), .04) * rim * puffs * max(phase, .6 * p09.x) *
            p13.y * p09.x * p14.y * p12.x * 28.0 * clamp(1.0 - dye.a / full, 0.0, 1.0);
    }

    // Opening from an edge: wisps of smoke appear along the screen edge where the head
    // gathers, at staggered places and times, carrying the colours of the window's matching
    // band; the edge flow then carries them in.
    if (p15.y > 0.0) {
        vec2 side = vec2(-p11.zw.y, p11.zw.x);
        vec2 fromEdge = rel - p11.xy;
        float depth = -dot(fromEdge, p11.zw);
        float along = dot(fromEdge, side);
        float spread = abs(side.x) * p03.xy.x + abs(side.y) * p03.xy.y;
        float band = smoothstep(-.1 * scale, .05 * scale, depth) *
            (1.0 - smoothstep(.15 * scale, .6 * scale, depth)) *
            (1.0 - smoothstep(.5 * spread, 1.1 * spread, abs(along)));
        float streams = smoothstep(.5 - .1 * p16.y, .78,
            noise3(vec3(along / scale * 2.4, depth / scale * .8 - p12.y * 1.5, p12.z * 13.0)));
        float depthHalf = abs(p11.zw.x) * p03.xy.x + abs(p11.zw.y) * p03.xy.y;
        vec2 facing = side * clamp(dot(rel, side), -spread, spread) + p11.zw * .9 * depthHalf;
        vec2 band_uv = facing / (2.0 * p03.xy) + .5;
        dye += materialAt(band_uv, .06) * band * streams * p15.y * p12.x * 14.0;
    }
    vec2 border = smoothstep(vec2(0.0), 6.0 * texel, uv) * smoothstep(vec2(0.0), 6.0 * texel, 1.0 - uv);
    frag = min(dye * border.x * border.y, vec4(3.0));
    // New smoke is age zero, so it dilutes the age of what was already here but never
    // restarts it.
    aged = vec4(age * carried / max(dye.a, 1e-4) * frag.a, 0.0, 0.0, 1.0);
}
