// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Library effects: the Burn-My-Windows port. A fragment-only effect
//! over the window grid — the shader is BMW's own, compiled at build
//! time into WGSL (`build/bmw.rs`), never re-authored — and this module
//! fills its uniform block from the slot table generated beside it.
//!
//! Three groups of uniforms:
//!
//! - **the library's common ones** (`common.glsl`): `uProgress` linear
//!   over the duration, `uDuration` in seconds, `uSize` the window in
//!   pixels, `uForOpening` / `uIsFullscreen` / `uPadding` / `uLayer` /
//!   `uLayerSize` / `uTexRect` at the values BMW passes for an ordinary
//!   closing window. Same names and order in every effect, so the same
//!   offsets too (`bmw::COMMON`).
//! - **the effect's own**: BMW's defaults, read from its schema into
//!   `bmw_defaults.rs`. Seeds are drawn per run; the few values that
//!   depend on the window, the stage or the pointer are computed here.
//! - **the host's three** (`hx_rect`, `hx_out`, `hx_quad`), every frame:
//!   the window rect in buffer pixels, overlay size / time / progress,
//!   and the quad the grid is drawn over — the window, or the window
//!   scaled about its centre by the effect's actor scale (an effect
//!   that paints beyond the window gets a larger quad and its texture
//!   stretched to fill it, exactly as BMW scales the window actor).
//!
//! Coordinates: BMW's GNOME `iTexCoord` is the window texture coordinate
//! from the top-left, y down — the same as the host's grid `uv` — so the
//! vertex stage in `build/bmw.rs` hands it over unchanged.

use std::time::Duration;

use super::Animation;
use crate::bmw;
use crate::gpu::{DrawOp, EffectId, EffectUniforms};

/// Where the common uniforms sit in the block. The same names in the
/// same order in every effect, so the same offsets too.
#[derive(Debug, Clone, Copy)]
struct Common {
    for_opening: usize,
    is_fullscreen: usize,
    progress: usize,
    duration: usize,
    size: usize,
    padding: usize,
    layer: usize,
    layer_size: usize,
    tex_rect: usize,
    hx_rect: usize,
    hx_out: usize,
    hx_quad: usize,
}

impl Common {
    fn from_build() -> Self {
        let [for_opening, is_fullscreen, progress, duration, size, padding, layer, layer_size, tex_rect] =
            bmw::COMMON;
        Self {
            for_opening,
            is_fullscreen,
            progress,
            duration,
            size,
            padding,
            layer,
            layer_size,
            tex_rect,
            hx_rect: bmw::HX_RECT,
            hx_out: bmw::HX_OUT,
            hx_quad: bmw::HX_QUAD,
        }
    }
}

/// The window as far as an effect is told about it.
#[derive(Debug, Clone, Copy)]
pub struct Subject {
    /// Buffer pixels: x, y, w, h.
    pub rect: [f32; 4],
    /// Overlay buffer size.
    pub buffer: [f32; 2],
    pub fullscreen: bool,
    /// The pointer in buffer pixels, for the effects that start where
    /// it is (Incinerate, Pixel Wipe).
    pub pointer: Option<[f32; 2]>,
    /// Buffer pixels per logical pixel: the effects that think in the
    /// window's own size (smoke).
    pub scale: f32,
}

/// A uniform's value, for setting by name.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Val {
    F(f32),
    B(bool),
    V2([f32; 2]),
    V3([f32; 3]),
    V4([f32; 4]),
}

/// A default as BMW would set it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Def {
    Val(Val),
    /// A `Math.random()` seed: every component drawn per run.
    Random,
    /// Depends on the window, the stage or the pointer; `port` computes
    /// it.
    Host,
}

/// One effect's defaults (generated: `bmw_defaults.rs`).
pub struct EffectDefaults {
    pub nick: &'static str,
    pub animation_ms: u64,
    /// What BMW scales the window actor by, around its centre.
    pub actor_scale: [f32; 2],
    pub uniforms: &'static [(&'static str, Def)],
}

impl EffectUniforms {
    /// Set the uniform called `name` (GLSL spelling, `uProgress`). The
    /// value's width decides how many floats are written. `false` if the
    /// effect has no such uniform.
    pub fn set_named(&mut self, slots: &[(&str, usize, u8)], name: &str, v: Val) -> bool {
        let Some(&(_, off, width)) = slots.iter().find(|(n, _, _)| *n == name) else {
            return false;
        };
        let (value, w): ([f32; 4], u8) = match v {
            Val::F(x) => ([x, 0.0, 0.0, 0.0], 1),
            Val::B(b) => ([b as u8 as f32, 0.0, 0.0, 0.0], 1),
            Val::V2(x) => ([x[0], x[1], 0.0, 0.0], 2),
            Val::V3(x) => ([x[0], x[1], x[2], 0.0], 3),
            Val::V4(x) => (x, 4),
        };
        // A value wider than its slot would spill into the next uniform.
        let written = w.min(width);
        for (i, x) in value.iter().take(written as usize).enumerate() {
            self.0[off / 4 + i] = *x;
        }
        written == w
    }
}

pub struct EffectAnim {
    texture: wgpu::Texture,
    subject: Subject,
    duration: Duration,
    effect: EffectId,
    common: Common,
    uniforms: EffectUniforms,
    /// The quad the grid is drawn over, in buffer pixels.
    quad: [f32; 4],
}

impl EffectAnim {
    /// Any ported effect by name, at BMW's defaults. `None` if the name
    /// is not a ported effect (or has no defaults table — the layered
    /// ones). The caller's duration wins over BMW's animation time.
    pub fn port(name: &str, texture: wgpu::Texture, subject: Subject, duration: Option<Duration>) -> Option<Self> {
        let id = bmw::id_of(name)?;
        let defaults = defaults::DEFAULTS.iter().find(|d| d.nick == name)?;
        let duration = duration.unwrap_or_else(|| Duration::from_millis(defaults.animation_ms));
        let common = Common::from_build();
        let mut uniforms = EffectUniforms::new();

        // The common ones, as BMW's Shader.js sets them for a closing
        // window that is neither fullscreen nor maximised and has no
        // server-side frame (padding 0). uSize is the window, not the
        // scaled actor. The layer/tex-rect pair describes the whole
        // texture.
        uniforms.set1(common.for_opening, 0.0);
        uniforms.set1(common.is_fullscreen, subject.fullscreen as u8 as f32);
        uniforms.set1(common.duration, duration.as_secs_f32());
        uniforms.set2(common.size, [subject.rect[2], subject.rect[3]]);
        uniforms.set1(common.padding, 0.0);
        uniforms.set1(common.layer, 0.0);
        uniforms.set2(common.layer_size, [subject.rect[2], subject.rect[3]]);
        uniforms.set4(common.tex_rect, [0.0, 0.0, 1.0, 1.0]);

        // The quad: the window scaled about its centre, as BMW scales
        // the actor. Doom's vertical scale follows the stage.
        let [sx, mut sy] = defaults.actor_scale;
        if name == "doom" {
            sy = 2.0 * (subject.buffer[1] / subject.rect[3]).max(1.0);
        }
        let [x, y, w, h] = subject.rect;
        let quad = [x + w / 2.0 - sx * w / 2.0, y + h / 2.0 - sy * h / 2.0, sx * w, sy * h];

        // The effect's own, by name.
        let slots = bmw::slots(id);
        for (uname, def) in defaults.uniforms {
            let v = match *def {
                Def::Val(v) => v,
                Def::Random => match random_for(slots, uname) {
                    Some(v) => v,
                    None => continue,
                },
                Def::Host => match host_value(name, uname, subject, quad, sy) {
                    Some(v) => v,
                    None => continue,
                },
            };
            if !uniforms.set_named(slots, uname, v) {
                log::warn!("library effect {name}: no uniform {uname} in the compiled shader");
            }
        }

        Some(Self { texture, subject, duration, effect: id, common, uniforms, quad })
    }

}

/// What a seed is worth for a uniform: one draw per component, the
/// width read from the slot table — `uSeed` is a float in Fire and a
/// vec2 in Portal, and a vec2 written into Fire's would land in
/// `uClosingBottomToTop`'s slot.
fn random_for(slots: &[(&str, usize, u8)], name: &str) -> Option<Val> {
    let (_, _, width) = *slots.iter().find(|(n, _, _)| *n == name)?;
    Some(match width {
        1 => Val::F(seed()),
        2 => Val::V2([seed(), seed()]),
        3 => Val::V3([seed(), seed(), seed()]),
        _ => Val::V4([seed(), seed(), seed(), seed()]),
    })
}

/// The values that depend on the window, the stage or the pointer.
fn host_value(effect: &str, name: &str, subject: Subject, quad: [f32; 4], sy: f32) -> Option<Val> {
    match (effect, name) {
        // Doom: the actor's vertical scale, which the shader mirrors.
        ("doom", "uActorScale") => Some(Val::F(sy)),
        // Incinerate and Pixel Wipe start where the pointer is, in the
        // quad's coordinates (y down, like iTexCoord); the centre when
        // the compositor will not say.
        (_, "uStartPos") => {
            let p = subject.pointer?;
            Some(Val::V2([
                ((p[0] - quad[0]) / quad[2]).clamp(0.0, 1.0),
                ((p[1] - quad[1]) / quad[3]).clamp(0.0, 1.0),
            ]))
        }
        _ => {
            log::warn!("library effect {effect}: no host value for {name}; leaving it zero");
            None
        }
    }
}

/// A per-run seed in [0, 1): BMW draws its seeds from Math.random()
/// for every animation. The nanosecond clock is plenty.
fn seed() -> f32 {
    use std::time::UNIX_EPOCH;
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.subsec_nanos() as f32) / 1_000_000_000.0)
        .unwrap_or(0.0)
}

impl Animation for EffectAnim {
    fn duration(&self) -> Duration {
        self.duration
    }

    fn animated(&self) -> bool {
        true
    }

    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, elapsed: Duration) -> bool {
        if elapsed >= self.duration {
            return false;
        }
        let t = elapsed.as_secs_f32();
        let p = (t / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        let u = &mut self.uniforms;
        u.set1(self.common.progress, p);
        let r = self.subject.rect;
        u.set4(self.common.hx_rect, r);
        u.set4(
            self.common.hx_out,
            [self.subject.buffer[0], self.subject.buffer[1], t, p],
        );
        u.set4(self.common.hx_quad, self.quad);
        ops.push(DrawOp::Effect {
            texture: &self.texture,
            uniforms: u,
            effect: self.effect,
        });
        true
    }
}

/// BMW's own default animation time for an effect, when the client sends
/// none.
pub fn default_duration_ms(name: &str) -> Option<u64> {
    use super::{smoke, workspace};
    if name == "slide" {
        return Some(workspace::DEFAULT_SLIDE_MS);
    }
    if name == "rotation" {
        return Some(workspace::DEFAULT_ROTATION_MS);
    }
    if name == "smoke" {
        return Some(smoke::DEFAULT_CLOSE_MS);
    }
    defaults::DEFAULTS.iter().find(|d| d.nick == name).map(|d| d.animation_ms)
}

/// The names of every ported effect, in the build's order.
pub fn library_effects() -> Vec<&'static str> {
    bmw::EFFECTS.iter().map(|e| e.name).collect()
}

#[path = "bmw_defaults.rs"]
mod defaults;

#[cfg(test)]
mod tests {
    use super::*;

    /// Every ported effect must have a defaults table, and every
    /// `Def::Random` uniform must be in the shader.
    #[test]
    fn every_ported_effect_has_its_defaults() {
        for e in bmw::EFFECTS {
            let d = defaults::DEFAULTS.iter().find(|d| d.nick == e.name)
                .unwrap_or_else(|| panic!("{} is ported but has no defaults table", e.name));
            let slots = bmw::slots(bmw::id_of(e.name).unwrap());
            for (name, def) in d.uniforms {
                assert!(slots.iter().any(|(n, _, _)| *n == *name), "{}: {} is in the table but not in the shader", e.name, name);
                let _ = def;
            }
        }
        assert_eq!(bmw::HX_QUAD, 32);
        assert_eq!(bmw::COMMON[0], 48, "the library's uniforms follow the three host ones");
        assert!(bmw::id_of("fire").is_some() && bmw::id_of("portal").is_some());
    }

    /// A seed must never spill into the next slot: Fire's uSeed is a
    /// float and sits right before uClosingBottomToTop.
    #[test]
    fn a_seed_never_spills() {
        let fire = bmw::slots(bmw::id_of("fire").unwrap());
        let seed_off = fire.iter().find(|(n, _, _)| *n == "uSeed").unwrap().1;
        let closing = fire.iter().find(|(n, _, _)| *n == "uClosingBottomToTop").unwrap().1;
        assert_eq!(fire.iter().find(|(n, _, _)| *n == "uSeed").unwrap().2, 1);
        let portal = bmw::slots(bmw::id_of("portal").unwrap());
        assert_eq!(portal.iter().find(|(n, _, _)| *n == "uSeed").unwrap().2, 2);
        let mut u = EffectUniforms::new();
        assert!(!u.set_named(fire, "uSeed", Val::V2([0.25, 0.75])), "a vec2 does not fit a float");
        assert!(!u.set_named(fire, "uNope", Val::F(1.0)));
        assert_eq!(u.0[seed_off / 4], 0.25);
        assert_eq!(u.0[closing / 4], 0.0, "the second float landed in the neighbour");
    }
}
