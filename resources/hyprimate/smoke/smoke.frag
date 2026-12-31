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
    vec2 p = rel - p18.zw;
    float s = length(p19.xy);
    if (s < 1e-4) {
        return p;
    }
    vec2 dir = p19.xy / s;
    vec2 side = vec2(-dir.y, dir.x);
    float along = dot(p, dir);
    along /= along < 0.0 ? 1.0 + 1.1 * s : 1.0 + .2 * s;
    return along * dir + dot(p, side) * (1.0 + .3 * s) * side;
}
// Texture coordinate of the contracted window at a window-relative point.
vec2 bodyUV(vec2 rel) { return bodyLocal(rel) / (2.0 * p18.xy) + .5; }
// Exact signed distance to the body's rounded rectangle, in its own frame.
float bodyLocalDistance(vec2 q) {
    vec2 outward;
    float r = min(p19.z, min(p18.xy.x, p18.xy.y));
    return rectDistance(q, p18.xy - r, outward) - r;
}
float bodyDistance(vec2 rel) { return bodyLocalDistance(bodyLocal(rel)); }
// Size against which body turbulence is measured.
float bodyScale() { return max(2.0 * min(p18.xy.x, p18.xy.y), 48.0); }


bool finiteWake() { return p14.z > 0.0 && p09.y <= 0.0; }
// The detached wake feathers over the last quarter of its reach in logical pixels. Its
// envelope doesn't rotate when the window turns: only the attached shell uses the stretch.
float trailReach(vec2 rel, float sd, float scale) {
    if (sd <= .3 * scale) {
        return 1.0;
    }
    float distance = bodyLocalDistance(rel - p18.zw);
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
    float destination = dragAttachment(rel) * vec3(p21.zw, p08.z).z;
    float source = dragAttachment(rel + vec3(p21.zw, p08.z).xy - displacement) * vec3(p21.zw, p08.z).z;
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
    float shortest = min(p18.xy.x, p18.xy.y);
    float rounding = mix(.45 * shortest, max(p19.z, .2 * shortest), p07.w);
    vec2 outward;
    float sd = rectDistance(q, p18.xy - rounding, outward) - rounding;
    float broad = noise3(vec3(q / scale * 1.9, t * .4 + seed * 5.0)) - .5;
    float fine = noise3(vec3(q / scale * 5.3 + 3.0, t * .9 + seed * 3.0)) - .5;
    float d = sd + (broad * .7 + fine * .3) * scale - grow * scale;
    return 1.0 - smoothstep(-.16 * scale, .02 * scale, d);
}

// Local edge motion exists even when a centred resize has no translation. Keep it
// separate from the incompressible velocity solve, which would cancel this dilation.
vec2 resizeVelocity(vec2 rel) {
    return (rel - p18.zw) * p02.zw * (1.0 - p09.y);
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
    vec2 fromHead = rel - p18.zw;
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

// Composite the lit fluid with window material that forms from it or unravels into it.
uniform lowp sampler2D u_window, u_dye, u_velocity_field, u_age;




layout(location = 0) out vec4 frag;

vec4 windowAt(vec2 luv) {
    return hypr_sample_source(u_window, luv);
}
float dyeAt(vec2 uv) { return texture(u_dye, uv).a; }

void main() {
    vec2 local = hypr_physical_window_uv();
    bool within = all(greaterThanEqual(local, vec2(0.0))) && all(lessThan(local, vec2(1.0)));
    if (p12.w <= 0.0 && p15.z <= 0.0 && p07.w <= 0.0) {
        frag = within ? windowAt(local) : vec4(0.0);
        return;
    }
    vec2 w = (local - .5) * p20.zw;
    vec2 rel = w - p03.zw;
    // Moving material contracts into its own body; closing keeps the old solid surface anchored.
    vec2 wuv = rel / p20.zw + .5;
    float extent = max(min(p20.zw.x, p20.zw.y), 48.0);

    bool opening = p09.z < 0.0;
    if (opening && within && p12.w <= 0.0) {
        frag = windowAt(local);
        return;
    }
    vec4 solid = vec4(0.0);
    if (!opening) {
        vec2 luv = mix(bodyUV(rel), wuv, p09.y);
        float phase = conversionPhase(luv, p12.w, p12.z);
        float speed = length(p04.xy);
        vec2 heading = speed > .001 ? p04.xy / speed : vec2(0.0);
        float moving = smoothstep(30.0, 700.0, speed);
        float grain = noise3(vec3(luv * vec2(p20.zw.x / extent, p20.zw.y / extent) * 9.0,
            p12.z * 23.0));
        vec2 flow = vec2(noise3(vec3(luv * 4.0, p12.y * .5 + 2.0)),
                        noise3(vec3(luv * 4.0 + 5.0, p12.y * .5))) - .5;
        vec2 stretch = heading * moving * (.35 + grain) * .16;
        // A contracting window's outline boils like the smoke it is becoming.
        vec2 boil = vec2(noise3(vec3(luv * 3.1, p12.y * .9 + 7.0)),
                        noise3(vec3(luv * 3.1 + 11.0, p12.y * .9))) - .5;
        vec2 tuv = luv + ((flow * .09 + stretch) * phase + boil * .22 * p07.w) * phase *
            extent / p20.zw + boil * .12 * p07.w * extent / p20.zw;
        float fray = 1.0 - smoothstep(.1 + .55 * grain, .3 + .6 * grain, phase);
        vec2 aa = fwidth(tuv);
        vec2 edge = smoothstep(vec2(0.0), aa, tuv) * (1.0 - smoothstep(1.0 - aa, vec2(1.0), tuv));
        float corner = 1.0;
        if (p19.z > 0.0) {
            float sd = bodyDistance(rel);
            float width = max(fwidth(sd), 1e-3);
            corner = mix(1.0 - smoothstep(-width, width, sd), 1.0, p09.y);
        }
        solid = windowAt(clamp(tuv, vec2(.0005), vec2(.9995))) * edge.x * edge.y * corner * fray;
    }

    vec2 texel = 1.0 / p00.xy;
    vec2 guv = (w - p20.xy) / p21.xy + .5;
    float retained = 1.0;
    if (vec3(p21.zw, p08.z).z > 0.0 && p07.w > 0.0 && dot(vec3(p21.zw, p08.z).xy, vec3(p21.zw, p08.z).xy) > 0.0) {
        float attached = dragAttachment(rel) * vec3(p21.zw, p08.z).z;
        guv -= vec3(p21.zw, p08.z).xy * attached / p21.xy;
        retained = dragRetention(rel, vec3(p21.zw, p08.z).xy * attached);
    }
    vec4 dye = texture(u_dye, guv) * retained;
    vec4 smoke = vec4(0.0);
    vec2 fluid = vec2(0.0);
    float wake = 1.0;
    if (dye.a > .002 && finiteWake()) {
        wake = trailReach(rel, bodyDistance(rel), bodyScale());
    }
    if (dye.a > .002 && wake > 0.0) {
        // Density gradient gives billows a surface; marching toward the light gives
        // dense folds their own shadow.
        vec2 tap = 1.5 * texel;
        vec2 gradient = vec2(dyeAt(guv + vec2(tap.x, 0)) - dyeAt(guv - vec2(tap.x, 0)),
            dyeAt(guv + vec2(0, tap.y)) - dyeAt(guv - vec2(0, tap.y)));
        vec3 normal = normalize(vec3(-gradient * 2.2, .5));
        const vec3 light = vec3(-.38, -.72, .58);
        float diffuse = max(dot(normal, normalize(light)), 0.0);
        float occlusion = 0.0;
        for (int i = 1; i <= 6; ++i) {
            occlusion += dyeAt(guv + normalize(light.xy) * texel * float(i * i) * 1.6);
        }
        // Density thickens the smoke optically: dense folds shade and hide more of what is
        // behind them while thin smoke stays translucent.
        float thickness = .5 + .75 * p16.x;
        float shadow = exp(-occlusion * .38 * thickness);
        // Sub-grid fibres: noise smeared back along the local flow, so fast smoke breaks
        // into streaming strands and slow smoke into curdled folds.
        fluid = texture(u_velocity_field, guv).xy;
        vec2 world = w + p05.xy;
        float fibres = 0.0;
        for (int i = 0; i < 4; ++i) {
            vec2 q = (world - fluid * (.03 * float(i))) / extent * 10.0;
            fibres += noise3(vec3(q, p12.y * .35 + p12.z * 5.0));
        }
        fibres = smoothstep(.22, .78, fibres * .25);
        float thin = 1.0 - smoothstep(.15, 1.3, dye.a);
        // Ageing smoke is drawn out into ever finer strands as it thins away.
        float aged = smoothstep(.3, .9, texture(u_age, guv).r * retained / dye.a / max(p15.x, .05));
        float density = dye.a * mix(1.0, .2 + 1.6 * fibres, min(.3 + .55 * thin + .3 * aged, 1.0));
        // The fluid ends at its domain, which travels with the window. Smoke thins out across
        // a ragged, world-anchored band before that edge, so no straight cut shows however
        // quickly the domain sweeps over a wake.
        vec2 edge = min(guv, 1.0 - guv) * p21.xy;
        float band = max(.1 * min(p21.xy.x, p21.xy.y), 64.0);
        float ragged = noise3(vec3(world / extent * 2.3 + 31.0, p12.y * .3 + p12.z * 3.0)) * .7 +
            noise3(vec3(world / extent * 6.1 + 47.0, p12.y * .5 + p12.z * 7.0)) * .3;
        float reach = band * (.15 + 1.2 * ragged);
        float faded = smoothstep(reach - .3 * band, reach + .3 * band, min(edge.x, edge.y));
        density *= faded * faded;
        vec3 colour = dye.rgb / dye.a;
        float luma = dot(colour, vec3(.299, .587, .114));
        colour = mix(vec3(luma), colour, .85);
        colour = mix(colour, p17.rgb, .8 * p17.a);
        colour *= .45 + .45 * shadow + .4 * diffuse * shadow;
        float alpha = (1.0 - exp(-density * 2.3 * thickness)) * p15.z * wake;
        smoke = vec4(colour * alpha, alpha);
    }
    if (opening) {
        if (!within) {
            frag = smoke;
            return;
        }
        float formed = openingMaterial(rel, wuv, dye.a, p12.w, p12.z, extent);
        if (formed <= 0.0) {
            frag = smoke;
            return;
        }
        // Soft window colour is folded into the flowing head. Its displaced detail
        // sharpens and comes to rest at the native coordinates as the material binds.
        float loose = 1.0 - formed;
        vec2 offset = clamp(bodyUV(rel) - wuv, vec2(-.14), vec2(.14)) * .55 -
            clamp(fluid / extent, vec2(-2.0), vec2(2.0)) * .025;
        vec2 uv = wuv + offset * loose;
        vec2 spread = (.05 * loose * extent) / p20.zw;
        vec4 content = windowAt(clamp(uv, vec2(0.0), vec2(1.0)));
        if (loose > .02) {
            vec4 across = windowAt(clamp(uv + spread, vec2(0.0), vec2(1.0))) +
                windowAt(clamp(uv - spread, vec2(0.0), vec2(1.0)));
            content = mix(content, .5 * across, loose * .75);
        }
        // Resolve one material, rather than composing a second, independent window under smoke.
        frag = mix(smoke, content, formed);
        return;
    }
    frag = smoke + solid * (1.0 - smoke.a);
}
