//! Fullscreen steady-state lava pool — the look-dev rig for the melt
//! effect's centerpiece. Progress is pinned at the molten steady state
//! (post-form, pre-cool-down) while real time drives the flow, crust
//! drift and bubbles, so the pool can be judged and tuned in place.

use std::time::Duration;

use crate::anim::Animation;
use crate::gpu::{DrawOp, StormStyle, StormUniforms};
use wgpu::Texture;

/// Renders the lava pool fullscreen for `duration`.
pub struct PoolAnim {
    duration: Duration,
    pool_w: f32,
    pool_h: f32,
    texture: Texture,
}

impl PoolAnim {
    pub fn new(duration: Duration, w: f32, h: f32, texture: Texture) -> Self {
        Self {
            duration,
            pool_w: w,
            pool_h: h,
            texture,
        }
    }
}

impl Animation for PoolAnim {
    fn duration(&self) -> Duration {
        self.duration
    }

    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, elapsed: Duration) -> bool {
        let t = elapsed.as_secs_f32();
        // Steady molten state: past formation, before cool-down.
        let p = 0.55_f32;
        let uniforms = StormUniforms {
            // A shifted "window" rect: the fill formula then puts the
            // pool surface near the top of the screen and the bottom
            // well past it — most of the screen becomes lava lake.
            rect: [0.0, -self.pool_h * 0.55, self.pool_w, self.pool_h * 1.5],
            out_time: [self.pool_w, self.pool_h * 1.5, t, p],
            geom: [self.pool_w * 0.5, 0.0, self.pool_w * 0.55, self.pool_h * 1.5 + 40.0],
            params: [0.8, 1.0, 0.5, 1.0],
            params2: [1.0, 1.0, 0.0, 0.0],
            // extra.x = 1 → pool-only: lava.wgsl mutes the melting
            // sheet and flames.
            extra: [1.0, 0.0, 0.0, 0.0],
        };
        ops.push(DrawOp::Tornado {
            texture: &self.texture,
            uniforms: Box::new(uniforms),
            style: StormStyle::Lava,
            cloth: &[],
        });
        elapsed < self.duration
    }

    fn animated(&self) -> bool {
        true
    }
}
