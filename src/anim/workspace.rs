// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `workspace` — the routed workspace transition: the keybind calls
//! `hypreffectsd workspace <target>`; the daemon captures the view,
//! puts the capture up as a sheet, switches under it, and the sheet
//! leaves — sliding out the way it came (toward a higher workspace
//! number, the old view exits left, as a compositor's own slide goes) or,
//! when the direction is not known, fading. The new workspace is live
//! underneath from the first frame.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::Animation;
use crate::gpu::DrawOp;

/// Every workspace effect, by the name the config and the socket use.
pub const WORKSPACE_EFFECTS: &[&str] = &["slide", "smoke"];

/// The slide's default length.
pub const DEFAULT_SLIDE_MS: u64 = 350;

/// The old view leaving the screen.
pub struct SlideAnim {
    texture: wgpu::Texture,
    /// The screen, in buffer pixels.
    rect: [f32; 4],
    /// +1: the view travels right (the old view exits left); −1: the
    /// other way; 0: not known — fade. Set once the switch has told
    /// the chain where it went.
    dir: Arc<AtomicI32>,
    duration: Duration,
}

impl SlideAnim {
    pub fn new(texture: wgpu::Texture, rect: [f32; 4], dir: Arc<AtomicI32>, duration: Duration) -> Self {
        SlideAnim { texture, rect, dir, duration }
    }
}

/// Ease in out, cubic: leaves and arrives at rest.
pub fn ease(p: f32) -> f32 {
    if p < 0.5 {
        4.0 * p * p * p
    } else {
        let q = -2.0 * p + 2.0;
        1.0 - q * q * q / 2.0
    }
}

/// Where the old view is at progress `p`, for a direction.
pub fn rect_at(rect: [f32; 4], dir: i32, p: f32) -> ([f32; 4], f32) {
    let e = ease(p.clamp(0.0, 1.0));
    if dir == 0 {
        (rect, 1.0 - e)
    } else {
        ([rect[0] - dir as f32 * e * rect[2], rect[1], rect[2], rect[3]], 1.0)
    }
}

impl Animation for SlideAnim {
    fn duration(&self) -> Duration {
        self.duration
    }

    fn animated(&self) -> bool {
        true
    }

    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, elapsed: Duration) -> bool {
        let p = (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        let (rect, alpha) = rect_at(self.rect, self.dir.load(Ordering::Relaxed), p);
        ops.push(DrawOp::Clear([0.0; 4]));
        if alpha > 0.0 {
            ops.push(DrawOp::Texture { texture: &self.texture, rect, alpha });
        }
        p < 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: [f32; 4] = [0.0, 0.0, 1920.0, 1200.0];

    #[test]
    fn the_old_view_leaves_the_way_it_came() {
        assert_eq!(rect_at(SCREEN, 1, 0.0), (SCREEN, 1.0), "frame 0 is the view");
        assert_eq!(rect_at(SCREEN, 1, 1.0).0, [-1920.0, 0.0, 1920.0, 1200.0], "to a higher workspace: exits left");
        assert_eq!(rect_at(SCREEN, -1, 1.0).0, [1920.0, 0.0, 1920.0, 1200.0], "to a lower one: exits right");
        let mid = rect_at(SCREEN, 1, 0.5).0[0];
        assert_eq!(mid, -960.0, "the midpoint is the midpoint");
        // Monotone, at rest at both ends.
        let mut prev = 0.0f32;
        for i in 1..20 {
            let x = rect_at(SCREEN, 1, i as f32 / 20.0).0[0];
            assert!(x <= prev);
            prev = x;
        }
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
    }

    #[test]
    fn an_unknown_direction_fades_in_place() {
        let (rect, alpha) = rect_at(SCREEN, 0, 0.5);
        assert_eq!(rect, SCREEN);
        assert_eq!(alpha, 0.5);
        assert_eq!(rect_at(SCREEN, 0, 1.0).1, 0.0);
    }
}
