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
//!   closing window. Same names and order in every effect, so their
//!   offsets are the same too; each effect module still carries its own
//!   constants and those are what get used.
//! - **the effect's own**: BMW's defaults from its schema, set once at
//!   construction. This is where hypreffectsd's options would go.
//! - **the host's two** (`hx_rect`, `hx_out`), every frame: the window
//!   rect in buffer pixels for the vertex stage, and overlay size, time
//!   and progress.
//!
//! Coordinates: BMW's GNOME `iTexCoord` is the window texture coordinate
//! from the top-left, y down — the same as the host's grid `uv` — so the
//! vertex stage in `build/bmw.rs` hands it over unchanged, and "bottom
//! to top", the portal's whirl and the sample itself all see the window
//! exactly as they do on GNOME.

use std::time::Duration;

use super::Animation;
use crate::bmw;
use crate::gpu::{DrawOp, EffectId, EffectUniforms};

/// Where the common uniforms sit in one effect's block.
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
}

/// The window as far as an effect is told about it.
#[derive(Debug, Clone, Copy)]
pub struct Subject {
    /// Buffer pixels: x, y, w, h.
    pub rect: [f32; 4],
    /// Overlay buffer size.
    pub buffer: [f32; 2],
    pub fullscreen: bool,
}

pub struct EffectAnim {
    texture: wgpu::Texture,
    subject: Subject,
    duration: Duration,
    effect: EffectId,
    common: Common,
    uniforms: EffectUniforms,
}

impl EffectAnim {
    /// `fire` — BMW's Fire, at BMW's defaults: five-step gradient from
    /// transparent brown through orange and yellow to white, scale 1,
    /// movement 0.5, 3D noise and random colour off, closing top to
    /// bottom (its `*-bottom-to-top` both false).
    pub fn fire(texture: wgpu::Texture, subject: Subject, duration: Duration, seed: f32) -> Self {
        use bmw::fire as f;
        let mut this = Self::new(
            texture,
            subject,
            duration,
            bmw::FIRE,
            Common {
                for_opening: f::U_FOR_OPENING,
                is_fullscreen: f::U_IS_FULLSCREEN,
                progress: f::U_PROGRESS,
                duration: f::U_DURATION,
                size: f::U_SIZE,
                padding: f::U_PADDING,
                layer: f::U_LAYER,
                layer_size: f::U_LAYER_SIZE,
                tex_rect: f::U_TEX_RECT,
                hx_rect: f::HX_RECT,
                hx_out: f::HX_OUT,
            },
        );
        let u = &mut this.uniforms;
        u.set1(f::U_3_D_NOISE, 0.0);
        u.set1(f::U_SCALE, 1.0);
        u.set1(f::U_MOVEMENT_SPEED, 0.5);
        u.set4(f::U_GRADIENT_1, rgba(76.0, 51.0, 25.0, 0.0));
        u.set4(f::U_GRADIENT_2, rgba(180.0, 55.0, 30.0, 0.7));
        u.set4(f::U_GRADIENT_3, rgba(255.0, 76.0, 38.0, 0.9));
        u.set4(f::U_GRADIENT_4, rgba(255.0, 166.0, 25.0, 1.0));
        u.set4(f::U_GRADIENT_5, rgba(255.0, 255.0, 255.0, 1.0));
        u.set1(f::U_RANDOM_COLOR, 0.0);
        u.set1(f::U_SEED, seed);
        u.set1(f::U_CLOSING_BOTTOM_TO_TOP, 0.0);
        u.set1(f::U_OPENING_BOTTOM_TO_TOP, 0.0);
        this
    }

    /// `portal` — BMW's Portal, at BMW's defaults: the green
    /// `rgb(121, 233, 24)`, rotation 0.3, whirling 1, details 15. On
    /// BMW's own timeline, in seconds: the portal opens over 0.4 s, the
    /// window is sucked in over 0.35 s, the portal holds, and it closes
    /// over the last 0.4 s of the duration.
    pub fn portal(texture: wgpu::Texture, subject: Subject, duration: Duration, seed: [f32; 2]) -> Self {
        use bmw::portal as p;
        let mut this = Self::new(
            texture,
            subject,
            duration,
            bmw::PORTAL,
            Common {
                for_opening: p::U_FOR_OPENING,
                is_fullscreen: p::U_IS_FULLSCREEN,
                progress: p::U_PROGRESS,
                duration: p::U_DURATION,
                size: p::U_SIZE,
                padding: p::U_PADDING,
                layer: p::U_LAYER,
                layer_size: p::U_LAYER_SIZE,
                tex_rect: p::U_TEX_RECT,
                hx_rect: p::HX_RECT,
                hx_out: p::HX_OUT,
            },
        );
        let u = &mut this.uniforms;
        u.set2(p::U_SEED, seed);
        u.set3(p::U_COLOR, [121.0 / 255.0, 233.0 / 255.0, 24.0 / 255.0]);
        u.set1(p::U_ROTATION_SPEED, 0.3);
        u.set1(p::U_WHIRLING, 1.0);
        u.set1(p::U_DETAILS, 15.0);
        this
    }

    fn new(
        texture: wgpu::Texture,
        subject: Subject,
        duration: Duration,
        effect: EffectId,
        common: Common,
    ) -> Self {
        let mut uniforms = EffectUniforms::new();
        // The common ones, as BMW's Shader.js sets them for a closing
        // window that is neither fullscreen nor maximised and has no
        // server-side frame (padding 0). The layer/tex-rect pair
        // describes the whole texture.
        uniforms.set1(common.for_opening, 0.0);
        uniforms.set1(common.is_fullscreen, subject.fullscreen as u8 as f32);
        uniforms.set1(common.duration, duration.as_secs_f32());
        uniforms.set2(common.size, [subject.rect[2], subject.rect[3]]);
        uniforms.set1(common.padding, 0.0);
        uniforms.set1(common.layer, 0.0);
        uniforms.set2(common.layer_size, [subject.rect[2], subject.rect[3]]);
        uniforms.set4(common.tex_rect, [0.0, 0.0, 1.0, 1.0]);
        Self {
            texture,
            subject,
            duration,
            effect,
            common,
            uniforms,
        }
    }

}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> [f32; 4] {
    [r / 255.0, g / 255.0, b / 255.0, a]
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
        ops.push(DrawOp::Effect {
            texture: &self.texture,
            uniforms: u,
            effect: self.effect,
        });
        true
    }
}

/// BMW's own default animation time for an effect, from its schema
/// (`fire-animation-time`, `portal-animation-time`), when the client
/// sends none.
pub fn default_duration_ms(name: &str) -> Option<u64> {
    match name {
        "fire" => Some(1500),
        "portal" => Some(1250),
        _ => None,
    }
}

/// A per-run seed in [0, 1): BMW draws `uSeed` from Math.random() for
/// every animation, and pins it to 0 only in its test mode. The nanosecond
/// clock is plenty.
pub fn seed() -> f32 {
    use std::time::UNIX_EPOCH;
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.subsec_micros() as f32) / 1_000_000.0)
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The common uniforms must be the same bytes in every ported
    /// effect: they are what `Common` assumes when it fills them once.
    #[test]
    fn common_uniforms_sit_at_the_same_offsets_in_every_effect() {
        fn common(
            for_opening: usize, is_fullscreen: usize, progress: usize, duration: usize, size: usize,
            padding: usize, layer: usize, layer_size: usize, tex_rect: usize, hx_rect: usize,
            hx_out: usize,
        ) -> [usize; 11] {
            [for_opening, is_fullscreen, progress, duration, size, padding, layer, layer_size, tex_rect, hx_rect, hx_out]
        }
        use bmw::fire as f;
        use bmw::portal as p;
        let fire = common(f::U_FOR_OPENING, f::U_IS_FULLSCREEN, f::U_PROGRESS, f::U_DURATION, f::U_SIZE, f::U_PADDING, f::U_LAYER, f::U_LAYER_SIZE, f::U_TEX_RECT, f::HX_RECT, f::HX_OUT);
        let portal = common(p::U_FOR_OPENING, p::U_IS_FULLSCREEN, p::U_PROGRESS, p::U_DURATION, p::U_SIZE, p::U_PADDING, p::U_LAYER, p::U_LAYER_SIZE, p::U_TEX_RECT, p::HX_RECT, p::HX_OUT);
        assert_eq!(fire, portal, "common uniforms moved between fire and portal");
        assert_eq!(bmw::EFFECTS.len(), 2, "a new library effect needs its constructor here");
        assert!(bmw::fire::SIZE <= crate::gpu::UNIFORM_SLOT);
        assert!(bmw::portal::SIZE <= crate::gpu::UNIFORM_SLOT);
    }
}
