// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `morph` — the `WinWin` effect: a window's capture glides from where
//! the window was to where the compositor just put it, while the real
//! window stays hidden underneath. The first and, for now, only morph
//! effect (`glide`); cloth is the plan.

use std::time::Duration;

use super::Animation;
use crate::gpu::DrawOp;

pub struct MorphAnim {
    texture: wgpu::Texture,
    /// [x, y, w, h] in buffer pixels.
    from: [f32; 4],
    to: [f32; 4],
    duration: Duration,
}

impl MorphAnim {
    pub fn new(texture: wgpu::Texture, from: [f32; 4], to: [f32; 4], duration: Duration) -> Self {
        Self { texture, from, to, duration }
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
        ops.push(DrawOp::Texture {
            texture: &self.texture,
            rect: self.rect_at(p),
            alpha: 1.0,
        });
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
