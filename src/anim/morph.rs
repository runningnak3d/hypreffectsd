// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `morph` — the `WinWin` effects: a window's capture travels from where
//! the window was to where the compositor just put it, while the real
//! window stays hidden underneath. Two so far: `glide`, the capture
//! moved and stretched on an ease; `cloth` (`shaders/morph.wgsl`), the
//! sheet picked up by its leading edge with a wave running through it.

use std::time::Duration;

use super::Animation;
use crate::gpu::{DrawOp, StormStyle, StormUniforms};

/// Every morph effect, by the name the config and the socket use.
pub const MORPH_EFFECTS: &[&str] = &["glide", "cloth"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MorphEffect {
    #[default]
    Glide,
    Cloth,
}

impl MorphEffect {
    pub fn by_name(name: &str) -> Option<Self> {
        match name {
            "glide" => Some(Self::Glide),
            "cloth" => Some(Self::Cloth),
            _ => None,
        }
    }
}

pub struct MorphAnim {
    texture: wgpu::Texture,
    /// [x, y, w, h] in buffer pixels.
    from: [f32; 4],
    to: [f32; 4],
    buffer: [f32; 2],
    duration: Duration,
    effect: MorphEffect,
}

impl MorphAnim {
    pub fn new(
        texture: wgpu::Texture,
        from: [f32; 4],
        to: [f32; 4],
        buffer: [f32; 2],
        duration: Duration,
        effect: MorphEffect,
    ) -> Self {
        Self { texture, from, to, buffer, duration, effect }
    }

    /// Where the sheet is at progress `p`.
    fn rect_at(&self, p: f32) -> [f32; 4] {
        glide(self.from, self.to, p)
    }
}

/// `from` to `to` along an ease-in-out cubic: leaves and arrives
/// without a jump in speed.
fn glide(from: [f32; 4], to: [f32; 4], p: f32) -> [f32; 4] {
    let e = if p < 0.5 {
        4.0 * p * p * p
    } else {
        1.0 - (-2.0 * p + 2.0).powi(3) / 2.0
    };
    let mut r = [0.0; 4];
    for i in 0..4 {
        r[i] = from[i] + (to[i] - from[i]) * e;
    }
    r
}

impl Animation for MorphAnim {
    fn duration(&self) -> Duration {
        self.duration
    }

    fn animated(&self) -> bool {
        true
    }

    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, elapsed: Duration) -> bool {
        let p = (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        if p >= 1.0 {
            return false;
        }
        ops.push(DrawOp::Clear([0.0; 4]));
        match self.effect {
            MorphEffect::Glide => ops.push(DrawOp::Texture {
                texture: &self.texture,
                rect: self.rect_at(p),
                alpha: 1.0,
            }),
            MorphEffect::Cloth => ops.push(DrawOp::Tornado {
                texture: &self.texture,
                uniforms: Box::new(StormUniforms {
                    rect: self.from,
                    out_time: [self.buffer[0], self.buffer[1], elapsed.as_secs_f32(), p],
                    geom: self.to,
                    // lag, lift (px toward the viewer), ripple (px across)
                    params: [0.45, 70.0, 12.0, 0.0],
                    params2: [0.0; 4],
                    extra: [0.0; 4],
                }),
                style: StormStyle::MorphCloth,
                cloth: &[],
            }),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glide_leaves_from_and_arrives_at_to() {
        let from = [10.0, 20.0, 300.0, 200.0];
        let to = [110.0, 220.0, 600.0, 400.0];
        assert_eq!(glide(from, to, 0.0), from);
        assert_eq!(glide(from, to, 1.0), to);
        assert_eq!(glide(from, to, 0.5), [60.0, 120.0, 450.0, 300.0], "the midpoint is the midpoint");
        // Monotone: every coordinate moves one way only.
        let mut prev = glide(from, to, 0.0);
        for i in 1..20 {
            let r = glide(from, to, i as f32 / 20.0);
            for k in 0..4 {
                assert!(r[k] >= prev[k]);
            }
            prev = r;
        }
    }
}
