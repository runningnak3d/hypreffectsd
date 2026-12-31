// @generated from resources/bmw/defaults.json by tools/bmw_defaults.py — do not edit.
// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! BMW's own defaults for every ported effect, read out of its schema
//! and effect JS: the uniform values its JavaScript would set at the
//! start of an animation when the user has changed nothing.
//! `Def::Random` is a Math.random() seed, drawn per component at run
//! time; `Def::Host` is a value that depends on the window, the stage
//! or the pointer, which `EffectAnim::port` computes.

use super::{Def, EffectDefaults, Val};

pub static DEFAULTS: &[EffectDefaults] = &[
    EffectDefaults {
        nick: "apparition",
        animation_ms: 300,
        actor_scale: [2.0, 2.0],
        uniforms: &[
            ("uSeed", Def::Random),
            ("uShake", Def::Val(Val::F(3.0))),
            ("uTwirl", Def::Val(Val::F(5.0))),
            ("uSuction", Def::Val(Val::F(0.75))),
            ("uRandomness", Def::Val(Val::F(0.5))),
        ],
    },
    EffectDefaults {
        nick: "aura-glow",
        animation_ms: 750,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uSpeed", Def::Val(Val::F(2.5))),
            ("uRandomColor", Def::Val(Val::B(false))),
            ("uStartHue", Def::Val(Val::F(0.0))),
            ("uSaturation", Def::Val(Val::F(0.75))),
            ("uEdgeSize", Def::Val(Val::F(0.75))),
            ("uEdgeHardness", Def::Val(Val::F(0.25))),
            ("uBlur", Def::Val(Val::F(15.0))),
            ("uSeed", Def::Random),
        ],
    },
    EffectDefaults {
        nick: "broken-glass",
        animation_ms: 1000,
        actor_scale: [2.0, 2.0],
        uniforms: &[
            ("uSeed", Def::Random),
            ("uEpicenter", Def::Val(Val::V2([0.5, 0.5]))),
            ("uShardShape", Def::Val(Val::F(0.0))),
            ("uShardScale", Def::Val(Val::F(1.0))),
            ("uBlowForce", Def::Val(Val::F(0.5))),
            ("uGravity", Def::Val(Val::F(-1.0))),
        ],
    },
    EffectDefaults {
        nick: "doom",
        animation_ms: 1000,
        actor_scale: [1.0, 2.0],
        uniforms: &[
            ("uActorScale", Def::Host),
            ("uHorizontalScale", Def::Val(Val::F(10.0))),
            ("uVerticalScale", Def::Val(Val::F(10.0))),
            ("uPixelSize", Def::Val(Val::F(10.0))),
        ],
    },
    EffectDefaults {
        nick: "energize-a",
        animation_ms: 2000,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uColor", Def::Val(Val::V3([1.0, 0.7843, 0.1961]))),
            ("uScale", Def::Val(Val::F(1.0))),
        ],
    },
    EffectDefaults {
        nick: "energize-b",
        animation_ms: 1000,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uColor", Def::Val(Val::V3([0.6275, 0.7059, 1.0]))),
            ("uScale", Def::Val(Val::F(1.0))),
        ],
    },
    EffectDefaults {
        nick: "fire",
        animation_ms: 1500,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uGradient1", Def::Val(Val::V4([0.298, 0.2, 0.098, 0.0]))),
            ("uGradient2", Def::Val(Val::V4([0.7059, 0.2157, 0.1176, 0.7]))),
            ("uGradient3", Def::Val(Val::V4([1.0, 0.298, 0.149, 0.9]))),
            ("uGradient4", Def::Val(Val::V4([1.0, 0.651, 0.098, 1.0]))),
            ("uGradient5", Def::Val(Val::V4([1.0, 1.0, 1.0, 1.0]))),
            ("u3DNoise", Def::Val(Val::B(false))),
            ("uRandomColor", Def::Val(Val::B(false))),
            ("uSeed", Def::Random),
            ("uScale", Def::Val(Val::F(1.0))),
            ("uMovementSpeed", Def::Val(Val::F(0.5))),
            ("uClosingBottomToTop", Def::Val(Val::B(false))),
            ("uOpeningBottomToTop", Def::Val(Val::B(false))),
        ],
    },
    EffectDefaults {
        nick: "focus",
        animation_ms: 500,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uBlurAmount", Def::Val(Val::F(50.0))),
            ("uBlurQuality", Def::Val(Val::F(3.0))),
        ],
    },
    EffectDefaults {
        nick: "glide",
        animation_ms: 250,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uScale", Def::Val(Val::F(0.95))),
            ("uSquish", Def::Val(Val::F(0.15))),
            ("uTilt", Def::Val(Val::F(-0.3))),
            ("uShift", Def::Val(Val::F(-0.05))),
        ],
    },
    EffectDefaults {
        nick: "glitch",
        animation_ms: 750,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uSeed", Def::Random),
            ("uColor", Def::Val(Val::V4([0.3922, 0.6275, 1.0, 1.0]))),
            ("uScale", Def::Val(Val::F(1.0))),
            ("uStrength", Def::Val(Val::F(2.0))),
            ("uSpeed", Def::Val(Val::F(2.0))),
        ],
    },
    EffectDefaults {
        nick: "hexagon",
        animation_ms: 1500,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uAdditiveBlending", Def::Val(Val::B(true))),
            ("uSeed", Def::Random),
            ("uScale", Def::Val(Val::F(3.0))),
            ("uLineWidth", Def::Val(Val::F(2.0))),
            ("uGlowColor", Def::Val(Val::V4([0.0784, 0.3137, 1.0, 0.5]))),
            ("uLineColor", Def::Val(Val::V4([0.7843, 1.0, 1.0, 0.5]))),
        ],
    },
    EffectDefaults {
        nick: "incinerate",
        animation_ms: 2000,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uSeed", Def::Random),
            ("uStartPos", Def::Host),
            ("uColor", Def::Val(Val::V3([1.0, 0.7059, 0.498]))),
            ("uScale", Def::Val(Val::F(1.0))),
            ("uTurbulence", Def::Val(Val::F(0.3))),
        ],
    },
    EffectDefaults {
        nick: "materialize",
        animation_ms: 250,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uColor", Def::Val(Val::V4([0.2078, 0.5176, 0.8941, 0.85]))),
            ("uStartScale", Def::Val(Val::F(0.6))),
            ("uSteps", Def::Val(Val::F(4.0))),
        ],
    },
    EffectDefaults {
        nick: "matrix",
        animation_ms: 1500,
        actor_scale: [1.0, 1.25],
        uniforms: &[
            ("uTrailColor", Def::Val(Val::V3([0.098, 1.0, 0.349]))),
            ("uTipColor", Def::Val(Val::V3([1.0, 1.0, 1.0]))),
            ("uLetterSize", Def::Val(Val::F(20.0))),
            ("uRandomness", Def::Val(Val::F(1.0))),
            ("uOverShoot", Def::Val(Val::F(0.25))),
        ],
    },
    EffectDefaults {
        nick: "mushroom",
        animation_ms: 1500,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uStarColor0", Def::Val(Val::V4([0.9137, 0.9765, 0.0039, 1.0]))),
            ("uStarColor1", Def::Val(Val::V4([0.9137, 0.9765, 0.0039, 1.0]))),
            ("uStarColor2", Def::Val(Val::V4([0.3569, 1.0, 0.0039, 1.0]))),
            ("uStarColor3", Def::Val(Val::V4([0.3569, 1.0, 0.0039, 1.0]))),
            ("uStarColor4", Def::Val(Val::V4([0.0, 0.9412, 0.9255, 1.0]))),
            ("uStarColor5", Def::Val(Val::V4([0.0, 0.9412, 0.9255, 1.0]))),
            ("uScaleStyle", Def::Val(Val::F(1.0))),
            ("uSparkCount", Def::Val(Val::F(4.0))),
            ("uSparkColor", Def::Val(Val::V4([1.0, 1.0, 1.0, 1.0]))),
            ("uSparkRotation", Def::Val(Val::F(0.3))),
            ("uRaysColor", Def::Val(Val::V4([1.0, 1.0, 1.0, 1.0]))),
            ("uRingCount", Def::Val(Val::F(3.0))),
            ("uRingRotation", Def::Val(Val::F(1.33))),
            ("uStarCount", Def::Val(Val::F(5.0))),
            ("uSeed", Def::Random),
        ],
    },
    EffectDefaults {
        nick: "paint-brush",
        animation_ms: 1000,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uBrushSize", Def::Val(Val::F(3.0))),
        ],
    },
    EffectDefaults {
        nick: "pixel-wheel",
        animation_ms: 300,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uPixelSize", Def::Val(Val::F(10.0))),
            ("uSpokeCount", Def::Val(Val::F(12.0))),
        ],
    },
    EffectDefaults {
        nick: "pixel-wipe",
        animation_ms: 1000,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uPixelSize", Def::Val(Val::F(10.0))),
            ("uStartPos", Def::Host),
        ],
    },
    EffectDefaults {
        nick: "pixelate",
        animation_ms: 500,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uNoise", Def::Val(Val::F(40.0))),
            ("uPixelSize", Def::Val(Val::F(10.0))),
        ],
    },
    EffectDefaults {
        nick: "portal",
        animation_ms: 1250,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uSeed", Def::Random),
            ("uColor", Def::Val(Val::V3([0.4745, 0.9137, 0.0941]))),
            ("uDetails", Def::Val(Val::F(15.0))),
            ("uRotationSpeed", Def::Val(Val::F(0.3))),
            ("uWhirling", Def::Val(Val::F(1.0))),
        ],
    },
    EffectDefaults {
        nick: "rgbwarp",
        animation_ms: 750,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uBrightness", Def::Val(Val::F(1.0))),
            ("uSpeedR", Def::Val(Val::F(1.0))),
            ("uSpeedG", Def::Val(Val::F(0.9))),
            ("uSpeedB", Def::Val(Val::F(0.8))),
        ],
    },
    EffectDefaults {
        nick: "shredder",
        animation_ms: 600,
        actor_scale: [1.0, 2.5],
        uniforms: &[
            ("uStrips", Def::Val(Val::F(20.0))),
            ("uRandomness", Def::Val(Val::F(0.7))),
            ("uActorScale", Def::Val(Val::F(2.5))),
            ("uRoughEdges", Def::Val(Val::B(true))),
        ],
    },
    EffectDefaults {
        nick: "snap",
        animation_ms: 1500,
        actor_scale: [1.2, 1.2],
        uniforms: &[
            ("uDustColor", Def::Val(Val::V4([0.1961, 0.1569, 0.1373, 1.0]))),
            ("uSeed", Def::Random),
            ("uDustScale", Def::Val(Val::F(3.0))),
        ],
    },
    EffectDefaults {
        nick: "team-rocket",
        animation_ms: 1500,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uAnimationSplit", Def::Val(Val::F(0.5))),
            ("uHorizontalSparklePosition", Def::Val(Val::F(0.0))),
            ("uVerticalSparklePosition", Def::Val(Val::F(0.5))),
            ("uWindowRotation", Def::Val(Val::B(true))),
            ("uSparkleRot", Def::Val(Val::F(0.33))),
            ("uSparkleSize", Def::Val(Val::F(0.75))),
            ("uSeed", Def::Random),
        ],
    },
    EffectDefaults {
        nick: "trex",
        animation_ms: 1000,
        actor_scale: [1.075, 1.075],
        uniforms: &[
            ("uFlashColor", Def::Val(Val::V4([0.6667, 0.0, 0.0, 1.0]))),
            ("uSeed", Def::Random),
            ("uClawSize", Def::Val(Val::F(1.0))),
            ("uNumClaws", Def::Val(Val::F(5.0))),
            ("uWarpIntensity", Def::Val(Val::F(0.15))),
        ],
    },
    EffectDefaults {
        nick: "tv",
        animation_ms: 400,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uColor", Def::Val(Val::V4([1.0, 1.0, 1.0, 1.0]))),
            ("uScaling", Def::Val(Val::F(0.5))),
            ("uGlowingLine", Def::Val(Val::B(false))),
        ],
    },
    EffectDefaults {
        nick: "tv-glitch",
        animation_ms: 750,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uSeed", Def::Random),
            ("uColor", Def::Val(Val::V4([0.3922, 0.6275, 1.0, 1.0]))),
            ("uScale", Def::Val(Val::F(1.0))),
            ("uStrength", Def::Val(Val::F(2.0))),
            ("uSpeed", Def::Val(Val::F(2.0))),
        ],
    },
    EffectDefaults {
        nick: "venetian-blinds",
        animation_ms: 700,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uSlats", Def::Val(Val::F(9.0))),
            ("uDelay", Def::Val(Val::F(0.4))),
            ("uPerspective", Def::Val(Val::B(false))),
            ("uPullUp", Def::Val(Val::B(false))),
        ],
    },
    EffectDefaults {
        nick: "wisps",
        animation_ms: 1500,
        actor_scale: [1.0, 1.0],
        uniforms: &[
            ("uColor1", Def::Val(Val::V3([1.0, 0.3922, 0.7843]))),
            ("uColor2", Def::Val(Val::V3([0.3922, 0.3922, 1.0]))),
            ("uColor3", Def::Val(Val::V3([0.3922, 0.7843, 1.0]))),
            ("uSeed", Def::Random),
            ("uScale", Def::Val(Val::F(1.0))),
        ],
    },
];
