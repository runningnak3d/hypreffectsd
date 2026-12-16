// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `ghost` — M1's capture test: draw a captured window texture back at
//! its rect, pixel-faithful. The window's frozen image floats over the
//! desktop; when the animation ends the overlay goes transparent again.

use std::time::Duration;

use crate::gpu::DrawOp;

use super::Animation;

pub struct GhostAnim {
    texture: wgpu::Texture,
    /// [x, y, w, h] in buffer pixels.
    rect: [f32; 4],
    duration: Duration,
}

impl GhostAnim {
    pub fn new(texture: wgpu::Texture, rect: [f32; 4], duration: Duration) -> Self {
        Self { texture, rect, duration }
    }
}

impl Animation for GhostAnim {
    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, elapsed: Duration) -> bool {
        if elapsed >= self.duration {
            return false;
        }
        ops.push(DrawOp::Clear([0.0; 4]));
        ops.push(DrawOp::Texture {
            texture: &self.texture,
            rect: self.rect,
            alpha: 1.0,
        });
        true
    }

    fn duration(&self) -> Duration {
        self.duration
    }
}
