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

// Semi-Lagrangian velocity advection plus the forces that give smoke its self-directed motion.
uniform lowp sampler2D u_velocity_field, u_dye, u_age;


layout(location = 0) out vec4 frag;

float vorticity(vec2 uv, vec2 texel) {
    float r = texture(u_velocity_field, uv + vec2(texel.x, 0)).y;
    float l = texture(u_velocity_field, uv - vec2(texel.x, 0)).y;
    float t = texture(u_velocity_field, uv + vec2(0, texel.y)).x;
    float b = texture(u_velocity_field, uv - vec2(0, texel.y)).x;
    return .5 * ((r - l) - (t - b));
}

void main() {
    vec2 texel = 1.0 / p00.xy;
    vec2 uv = gl_FragCoord.xy * texel;
    // Reproject the old field before advecting: world-anchored smoke survives both
    // translation and changing domain extents.
    vec2 p = previousUV(uv, p01.xy);
    vec2 v = texture(u_velocity_field, p - p12.x * texture(u_velocity_field, p).xy / p01.zw).xy;
    vec2 inbounds = step(vec2(0.0), p) * step(p, vec2(1.0));
    v *= inbounds.x * inbounds.y;

    vec2 w = (uv - .5) * p00.zw + p05.zw;
    vec2 world = w + p05.xy;
    vec2 rel = w - p03.zw;
    float extent = max(2.0 * min(p03.xy.x, p03.xy.y), 48.0);
    float scale = bodyScale();
    vec2 q = bodyLocal(rel);
    vec2 outward;
    float radius = min(p07.z, min(p06.xy.x, p06.xy.y));
    float sd = rectDistance(q, p06.xy - radius, outward) - radius;
    // The body moves with the window, or during opening and closing with its head.
    vec2 bodyVelocity = mix(p04.xy, p10.xy, p09.y);
    vec2 localVelocity = bodyVelocity + resizeVelocity(rel);
    float speed = length(localVelocity);
    float moving = smoothstep(30.0, 700.0, speed);
    float surge = smoothstep(80.0, 900.0, length(p04.xy - p04.zw));
    vec2 heading = speed > .001 ? localVelocity / speed : vec2(0.0);
    float density = texture(u_dye, p).a;
    // A travelling mass: the moving window's contracted body or an opening/closing head.
    float massed = max(p07.w, p09.y);

    // The dense core travels with its body. A massed body holds together as one volume with
    // its own rolling circulation; its outer rear layer lags, so motion peels it away.
    float body = bodyMask(rel, p12.y, p12.z, .06 + .14 * p12.w);
    float interior = bodyMask(rel, p12.y, p12.z, -.1) * massed * (1.0 - p13.w);
    float rear = clamp(dot(q / max(p06.xy, vec2(1.0)), -heading), 0.0, 1.0);
    float follow = body * (1.0 - .9 * moving * rear * (1.0 - interior)) * (1.0 - p13.w);
    vec2 circulation = curlNoise(vec3(q / scale * 1.7, p12.y * .55 + p12.z * 4.0)) *
        scale * (.5 + 1.1 * p14.x) * (1.0 + .8 * surge) * massed;
    v = mix(v, bodyVelocity + circulation, 1.0 - exp(-p12.x * (6.0 * follow + 18.0 * interior)));
    // Loose smoke, outside the body and away from an opening or closing head, and how many
    // lifetimes it has aged since leaving the body (see dye.frag).
    float loose = (1.0 - body) * (1.0 - p09.y) * smoothstep(.004, .06, density);
    float life = clamp(texture(u_age, p).r / max(density, 1e-3) / max(p15.x, .05), 0.0, 1.5);
    float rolling = smoothstep(.06, .4, life);
    float shredding = smoothstep(.35, .85, life);
    // Fresh smoke near the mass is still carried by its momentum, which lags the window, so
    // a stop or a turn leaves it coasting on the old heading rather than braking with the window.
    float near = 1.0 - smoothstep(.15 * scale, 1.2 * scale, sd);
    v = mix(v, .7 * p04.zw, 1.0 - exp(-p12.x * 3.0 * loose * (1.0 - rolling) * near * p07.w));
    // Only air and smoke around the body feel the window's motion directly. Smoke that has
    // drifted away keeps its own motion however the window is moved.
    float vicinity = 1.0 - smoothstep(.3 * scale, 1.6 * scale, sd);
    // While the body contracts or expands, the material it is drawing in moves with that
    // deformation, so freshly unravelled content joins the mass rather than being left
    // behind. Only that fresh material follows, across a ragged band rather than the window's
    // outline, so neither detached smoke nor a straight edge is dragged along with the window.
    vec2 unused;
    float ragged = (noise3(vec3(world / extent * 3.1, p12.y * .5 + p12.z * 15.0)) - .5) * .3 * extent;
    float region = 1.0 - smoothstep(-.1 * extent, .1 * extent, rectDistance(rel, p03.xy, unused) + ragged);
    float fresh = (1.0 - smoothstep(.02, .12, life)) * smoothstep(.004, .06, density);
    float deforming = region * fresh * smoothstep(.1, .8, abs(p08.w)) * (1.0 - p13.w);
    vec2 squeeze = -(rel - p06.zw) * p08.w;
    v = mix(v, p04.xy + squeeze, 1.0 - exp(-p12.x * 16.0 * deforming));

    // Cohesion draws loose smoke into the body along curling paths; condensed smoke settles.
    // A travelling mass also keeps the smoke just outside its front and flanks attached.
    float outside = smoothstep(0.0, .06 * scale, sd);
    vec2 inward = -outward;
    float handed = noise3(vec3(rel / extent * .9, p12.z * 9.0 + p12.y * .15)) * 2.0 - 1.0;
    vec2 swirl = vec2(-inward.y, inward.x) * handed;
    float pull = p13.z * outside * scale * (3.0 + 3.0 * min(sd / scale, 1.5));
    float shell = massed * outside * (1.0 - smoothstep(.2 * scale, .55 * scale, sd)) *
        (1.0 - .85 * rear) * (1.0 - p13.w) * (1.0 - .8 * p09.x);
    v += p12.x * (pull * (inward + .45 * swirl) + shell * scale * 5.0 * (inward + .6 * swirl));
    v *= exp(-p12.x * 4.0 * p13.z * (1.0 - outside));

    // Closing: the unravelled window streams after its head, pulled toward it while carrying
    // on with its momentum, so the remainder of the window trails behind the leading mass.
    vec2 fromHead = rel - p06.zw;
    float headDistance = length(fromHead);
    if (p09.w > 0.0) {
        vec2 toHead = -fromHead / max(headDistance, 1.0);
        float reach = outside * (1.0 - smoothstep(1.2 * extent, 2.6 * extent, headDistance));
        vec2 target = p10.xy * .8 + toHead * scale * 3.0 * min(headDistance / scale, 1.6);
        v = mix(v, target, 1.0 - exp(-p12.x * 5.0 * p09.w * reach * min(density * 4.0, 1.0)));
    }

    // Opening from an edge: streams leave the edge inward at staggered speeds.
    if (p15.y > 0.0) {
        vec2 side = vec2(-p11.zw.y, p11.zw.x);
        vec2 fromEdge = rel - p11.xy;
        float depth = -dot(fromEdge, p11.zw);
        float along = dot(fromEdge, side);
        float spread = abs(side.x) * p03.xy.x + abs(side.y) * p03.xy.y;
        float band = (1.0 - smoothstep(.2 * scale, 1.5 * scale, abs(depth))) *
            (1.0 - smoothstep(.6 * spread, 1.3 * spread, abs(along)));
        float pace = .5 + noise3(vec3(along / scale * 1.3, p12.z * 11.0, p12.y * .7));
        v += p12.x * p15.y * band * scale * 6.0 * pace * (-p11.zw + .3 * side * (pace - 1.0));
    }

    // The air turns round the head: a gentle, gusty current, strongest a little outside the
    // mass, with a slight inflow and lift, that wraps tendrils round it before they escape.
    if (p15.w != 0.0) {
        float core = .7 * scale;
        float profile = 2.0 * headDistance * core / (headDistance * headDistance + core * core);
        vec2 radial = fromHead / max(headDistance, 1.0);
        float gust = 1.0 + .6 * (1.0 + p16.y) *
            (noise3(vec3(world / extent * 1.3, p12.y * .45 + p12.z * 17.0)) - .5);
        v += p12.x * p15.w * scale * 5.0 * profile * gust *
            (vec2(-radial.y, radial.x) - .3 * radial + vec2(0.0, -.15));
    }

    // Settling: where the noise puffs out, the reforming body's rim throws off rising, curling
    // wisps that leave it; elsewhere, smoke within reach is drawn back in along curling paths
    // and condenses into the window. Smoke beyond that reach is left to dissipate.
    if (p09.x > 0.0) {
        float puffs = smoothstep(.45, .75,
            noise3(vec3(q / scale * 2.6, p12.y * 1.4 + p12.z * 5.0)));
        float rim = smoothstep(-.08 * scale, .02 * scale, sd) *
            (1.0 - smoothstep(.15 * scale, .8 * scale, sd));
        v += p12.x * p09.x * rim * puffs * scale * 4.0 *
            (outward + vec2(0.0, -.7) + .9 * swirl);
        float reach = outside * (1.0 - smoothstep(.4 * scale, 1.4 * scale, sd)) * (1.0 - puffs);
        v += p12.x * p09.x * reach * scale * (2.5 + 2.0 * min(sd / scale, 1.0)) *
            (inward + .7 * swirl);
    }

    // Broad slow folds plus small fast eddies anchored to the screen; dispersal, and near the
    // body motion and acceleration, stir them harder.
    vec2 broad = curlNoise(vec3(world / extent * 1.4, p12.y * .3 + p12.z * 13.0));
    vec2 fine = curlNoise(vec3(world / extent * 4.6 + 19.0, p12.y * 1.1 + p12.z * 7.0));
    float stir = p14.x * extent * (.7 + (1.0 * moving + 1.2 * surge) * vicinity + 2.2 * p13.w);
    v += p12.x * stir * (broad * .8 + fine * .55) * (.35 + .65 * min(density * 2.0, 1.0));
    // Shed smoke breaks into smaller curling tendrils as it falls behind a travelling mass;
    // the freshest smoke holds together a little longer.
    vec2 tendrils = curlNoise(vec3(world / extent * 9.0 + 41.0, p12.y * 1.8 + p12.z * 3.0));
    v += p12.x * p14.x * extent * 8.0 * max(moving * massed * vicinity, p09.x) * (1.0 - body) *
        tendrils * min(density * 3.0, 1.0) * mix(1.0, .4 + .6 * rolling, loose);
    // Behind a travelling mass the shed layer is kicked sideways at irregular intervals, so
    // the wake meanders and rolls up into curls instead of trailing as straight streaks.
    if (massed > 0.0 && speed > 1.0) {
        vec2 side = vec2(-heading.y, heading.x);
        float behind = smoothstep(.2, .9, dot(normalize(q + vec2(1e-4)), -heading));
        float zone = smoothstep(0.0, .1 * scale, sd) * (1.0 - smoothstep(.4 * scale, 2.0 * scale, sd));
        float kick = noise3(vec3(world / extent * 2.2, p12.y * 1.6 + p12.z * 9.0)) * 2.0 - 1.0;
        float thickness = p09.y <= 0.0 ? p14.w : 1.0;
        v += p12.x * side * kick * speed * 6.0 * zone * behind * moving * massed * thickness;
    }
    // Loose smoke develops motion of its own as it ages, whatever the window does. Shortly
    // after leaving the body it is wound up into eddies; the flow carries those eddies with
    // the smoke, so the wake rolls up into curls and smaller masses that keep circulating
    // wherever they drift. Clumps keep spinning in the sense they already turn, and older
    // smoke stretches and shreds into fine tendrils.
    float omega = vorticity(p, texel);
    vec2 slope = vec2(texture(u_dye, p + vec2(texel.x, 0)).a - texture(u_dye, p - vec2(texel.x, 0)).a,
        texture(u_dye, p + vec2(0, texel.y)).a - texture(u_dye, p - vec2(0, texel.y)).a);
    float seeded = noise3(vec3(world / extent * 1.7, p12.z * 29.0 + p12.y * .25)) * 2.0 - 1.0;
    float spin = clamp(.6 * seeded - omega / 25.0, -1.0, 1.0);
    float vigour = (.5 + p14.x) * extent * loose;
    v += p12.x * vigour * 22.0 * rolling * (1.0 - .5 * shredding) * spin * vec2(-slope.y, slope.x);
    float windup = smoothstep(.03, .15, life) * (1.0 - smoothstep(.3, .55, life));
    vec2 roll = curlNoise(vec3(world / extent * 2.8 + 23.0, p12.y * .9 + p12.z * 11.0));
    vec2 shred = curlNoise(vec3(world / extent * 8.0 + 57.0, p12.y * 2.0 + p12.z * 5.0));
    v += p12.x * vigour * (roll * 7.0 * windup + shred * 2.5 * shredding) * min(density * 3.0, 1.0);
    // Ageing smoke lifts and rolls over as it loosens.
    v.y -= p12.x * extent * .35 * loose * rolling * min(density, 1.0);

    // Smoke is lighter than air, and dissipating smoke breaks apart from its body.
    v.y -= p12.x * extent * min(density, 1.5) * (.15 + .9 * p13.w);
    v += p12.x * p13.w * (1.0 - p09.w) * extent * .6 * normalize(fromHead + vec2(.001)) *
        (1.0 - .5 * outside);

    // Vorticity confinement restores the curls numerical diffusion removes; loosened smoke
    // keeps more of its small-scale circulation.
    vec2 gradient = vec2(abs(vorticity(p + vec2(texel.x, 0), texel)) -
            abs(vorticity(p - vec2(texel.x, 0), texel)),
        abs(vorticity(p + vec2(0, texel.y), texel)) - abs(vorticity(p - vec2(0, texel.y), texel)));
    gradient /= length(gradient) + 1e-4;
    v += p12.x * 14.0 * (.4 + p14.x) * (1.0 + .5 * loose * rolling) *
        vec2(gradient.y, -gradient.x) * omega;

    // Still air around a travelling mass holds back what it disturbs. Wake smoke instead
    // carries the momentum it left the body with, overshooting a window that stops or turns,
    // and its own currents slow only gradually as it ages while the forces above keep it moving.
    float air = .6 + 4.5 * moving * vicinity * (1.0 - body) * (1.0 - p13.w);
    v *= exp(-p12.x * mix(air, .5 + .9 * life, loose));
    vec2 border = smoothstep(vec2(0.0), 4.0 * texel, uv) * smoothstep(vec2(0.0), 4.0 * texel, 1.0 - uv);
    frag = vec4(v * border.x * border.y, 0.0, 1.0);
}
