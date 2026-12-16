// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `flash` — M0's proof-of-life animation: fill the overlay with one
//! color for a duration, then hand the overlay back to transparent idle.

use std::time::Duration;

use crate::gpu::DrawOp;

use super::Animation;

pub struct FlashAnim {
    color: [f32; 4],
    duration: Duration,
}

impl FlashAnim {
    pub fn new(color: [f32; 4], duration: Duration) -> Self {
        Self { color, duration }
    }
}

impl Animation for FlashAnim {
    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, elapsed: Duration) -> bool {
        if elapsed < self.duration {
            ops.push(DrawOp::Clear(self.color));
            true
        } else {
            false
        }
    }

    fn duration(&self) -> Duration {
        self.duration
    }
}
