// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `tornado` — M2: the storm. A real 3D funnel over the overlay:
//! perspective camera, parametric tube mesh along genie's S-snake axis,
//! helical window-content streamers, drain debris billboards, and the
//! captured window itself shrinking into the mouth.
//!
//! Geometry is parametric: vertices carry (h, θ, kind, uv, aux) and the
//! vertex shader computes world position every frame — live turbulence,
//! form and collapse fall out of uniforms, the mesh never changes.

use std::time::Duration;

use crate::anim::cloth::ClothSim;
use crate::gpu::{DrawOp, StormUniforms};

use super::Animation;

/// Tuning knobs (spec: twist/width/darkness/feed/turbulence/bands +
/// genie's horizon/rim_glow/tip_depth).
#[derive(Debug, Clone, Copy)]
pub struct TornadoParams {
    pub twist: f32,
    pub bands: f32,
    pub darkness: f32,
    pub feed: f32,
    pub turbulence: f32,
    pub width: f32,
    pub horizon: f32,
    pub rim_glow: f32,
    pub tip_depth: f32,
}

impl Default for TornadoParams {
    fn default() -> Self {
        Self {
            twist: 1.0,
            bands: 3.0,
            darkness: 1.0,
            feed: 1.0,
            turbulence: 1.0,
            width: 1.0,
            horizon: 1.0,
            rim_glow: 0.6,
            tip_depth: 24.0,
        }
    }
}

pub struct TornadoAnim {
    texture: wgpu::Texture,
    /// Window rect in buffer pixels (the capture's rect, scaled).
    rect: [f32; 4],
    /// Overlay buffer size.
    buffer: [f32; 2],
    params: TornadoParams,
    duration: Duration,
    /// Reversed timeline (open): the shader state runs p → 1-p, so the
    /// storm is born at the drain, grows up, and the window
    /// materializes as the feed phase unwinds.
    reverse: bool,
    /// Screen-center storm (close): mouth up top-center, drain at
    /// bottom-center — the window gets sucked INTO the tornado instead
    /// of the storm hugging the window.
    centered: bool,
    style: crate::gpu::StormStyle,
    /// CPU cloth sim (Cloth style): state + per-frame positions.
    cloth: Option<ClothSim>,
    last_elapsed: Option<Duration>,
}

impl TornadoAnim {
    fn with_style(
        texture: wgpu::Texture,
        rect: [f32; 4],
        buffer: [f32; 2],
        params: TornadoParams,
        duration: Duration,
        centered: bool,
        style: crate::gpu::StormStyle,
    ) -> Self {
        Self {
            texture,
            rect,
            buffer,
            params,
            duration,
            reverse: false,
            centered,
            style,
            cloth: None,
            last_elapsed: None,
        }
    }

    /// Close style: CPU cloth sim — the window is fabric, sucked into
    /// the bottom portal (hyprimate cloth look, tornado edition).
    #[allow(dead_code)] // genie() kept as an alternative style
    pub fn cloth(
        texture: wgpu::Texture,
        rect: [f32; 4],
        buffer: [f32; 2],
        params: TornadoParams,
        duration: Duration,
    ) -> Self {
        let mut this = Self::with_style(texture, rect, buffer, params, duration, true,
            crate::gpu::StormStyle::Cloth);
        let drain = [this.buffer[0] * 0.5,
                     this.buffer[1] * 0.985 - this.params.tip_depth];
        let mouth_r = (this.buffer[0] / 12.0).max(110.0) * this.params.width;
        this.cloth = Some(ClothSim::new(this.rect, drain, mouth_r));
        this
    }

    pub fn new(
        texture: wgpu::Texture,
        rect: [f32; 4],
        buffer: [f32; 2],
        params: TornadoParams,
        duration: Duration,
    ) -> Self {
        Self::with_style(texture, rect, buffer, params, duration, false, crate::gpu::StormStyle::Flat)
    }

    /// Close style: lava. A pool forms beneath the window, flames rise,
    /// the window sinks in and melts row by row; the pool crusts over
    /// and cools at the end.
    pub fn lava(
        texture: wgpu::Texture,
        rect: [f32; 4],
        buffer: [f32; 2],
        params: TornadoParams,
        duration: Duration,
    ) -> Self {
        Self::with_style(texture, rect, buffer, params, duration, true, crate::gpu::StormStyle::Lava)
    }

    /// Close style: storm at screen center, window liquefies into the
    /// bottom portal (macOS genie reference). Kept as an alternative.
    #[allow(dead_code)]
    pub fn genie(
        texture: wgpu::Texture,
        rect: [f32; 4],
        buffer: [f32; 2],
        params: TornadoParams,
        duration: Duration,
    ) -> Self {
        Self::with_style(texture, rect, buffer, params, duration, true, crate::gpu::StormStyle::Genie)
    }

    /// Close style, shatter variant: fragments fly into the funnel
    /// (alternative to genie — Brian picks).
    #[allow(dead_code)]
    pub fn centered_pieces(
        texture: wgpu::Texture,
        rect: [f32; 4],
        buffer: [f32; 2],
        params: TornadoParams,
        duration: Duration,
    ) -> Self {
        Self::with_style(texture, rect, buffer, params, duration, true, crate::gpu::StormStyle::Pieces)
    }

    /// Close style: tidal wave — a crest sweeps across the window from
    /// the monitor's far edge (the shader picks the side), drowning
    /// the content in foam, then drains off the bottom.
    pub fn tidal(
        texture: wgpu::Texture,
        rect: [f32; 4],
        buffer: [f32; 2],
        params: TornadoParams,
        duration: Duration,
    ) -> Self {
        Self::with_style(texture, rect, buffer, params, duration, false, crate::gpu::StormStyle::Tidal)
    }

    /// Close style: portal — a swirling green portal opens in the
    /// window's center and the window shrinks into it.
    pub fn portal(
        texture: wgpu::Texture,
        rect: [f32; 4],
        buffer: [f32; 2],
        params: TornadoParams,
        duration: Duration,
    ) -> Self {
        Self::with_style(texture, rect, buffer, params, duration, false, crate::gpu::StormStyle::Portal)
    }

    pub fn reversed(
        texture: wgpu::Texture,
        rect: [f32; 4],
        buffer: [f32; 2],
        params: TornadoParams,
        duration: Duration,
    ) -> Self {
        Self::with_style(texture, rect, buffer, params, duration, true, crate::gpu::StormStyle::Flat)
            .reverse_timeline()
    }

    fn reverse_timeline(mut self) -> Self {
        self.reverse = true;
        self
    }

    /// Storm geometry. Window-local by default; `centered` puts the
    /// storm on the screen center (close style) so the window gets
    /// sucked INTO the tornado.
    ///
    /// Shared with the headless renderer, so its frames carry the same
    /// geometry and dials the live overlay would — including `geom`,
    /// which every sheet style positions its pool or wave with.
    pub(crate) fn uniforms(&self, time_s: f32, progress: f32) -> StormUniforms {
        let (w, h) = (self.buffer[0], self.buffer[1]);
        let (axis_x, mouth_y, drain_y, r_mouth) = if self.style == crate::gpu::StormStyle::Lava {
            // Lava pool geometry: a SHALLOW puddle at the bottom of
            // the window's own rect (per-window targeting) — ~48px
            // tall, window width plus a small overhang. The melting
            // window collapses down INTO it.
            let win_cx = self.rect[0] + self.rect[2] * 0.5;
            let half_w = self.rect[2] * 0.5 + 20.0;
            (
                win_cx,
                self.rect[1] + self.rect[3] - 48.0,
                self.rect[1] + self.rect[3] + 8.0,
                half_w,
            )
        } else if self.centered {
            // Bottom-portal proportions (Brian spec): a drain opens at
            // the bottom sixth of the screen and sucks the window in.
            // M4 per-window targeting: the portal opens BENEATH THE
            // WINDOW — horizontally aligned with the window's center,
            // clamped so the mouth stays mostly on screen — instead of
            // always screen-center. The pour is physically local: the
            // window falls into the mouth that opened under it.
            let win_cx = self.rect[0] + self.rect[2] * 0.5;
            let r_mouth = (w / 12.0).max(110.0) * self.params.width;
            let axis_x = win_cx.clamp(r_mouth * 0.5, w - r_mouth * 0.5);
            (
                axis_x,
                h * (5.0 / 6.0),
                h * 0.985 - self.params.tip_depth,
                r_mouth,
            )
        } else {
            let axis_x = self.rect[0] + self.rect[2] * 0.5;
            let r_mouth = (self.rect[2] * 0.55).max(140.0) * self.params.width;
            let drain_y = (self.rect[1] + self.rect[3] - self.params.tip_depth).min(h - 6.0);
            let cap = (drain_y - 120.0).max(4.0);
            let mouth_y = (self.rect[1] - r_mouth * 0.35).clamp(4.0, cap);
            (axis_x, mouth_y, drain_y, r_mouth)
        };
        StormUniforms {
            rect: self.rect,
            out_time: [w, h, time_s, progress],
            geom: [axis_x, mouth_y, r_mouth, drain_y],
            params: [
                self.params.twist,
                self.params.turbulence,
                self.params.darkness,
                self.params.feed,
            ],
            params2: [
                self.params.bands,
                self.params.width,
                self.params.horizon,
                self.params.rim_glow,
            ],
            // the portal reads the animation duration from extra.x —
            // its elastic open/close pacing is in seconds
            extra: if self.style == crate::gpu::StormStyle::Portal {
                [self.duration.as_secs_f32(), 0.0, 0.0, 0.0]
            } else {
                [0.0; 4]
            },
        }
    }

    /// Shadow-pass uniforms: the same sheet dropped `dy` px down, drawn
    /// as a dark silhouette by the fragment stage.
    fn shadow_uniforms(&self, time_s: f32, progress: f32, dy: f32) -> StormUniforms {
        let mut u = self.uniforms(time_s, progress);
        u.extra = [dy, 1.0, 0.0, 0.0];
        u
    }
}

impl Animation for TornadoAnim {
    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, elapsed: Duration) -> bool {
        if elapsed >= self.duration {
            return false;
        }
        let raw = (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        let progress = if self.reverse { 1.0 - raw } else { raw };
        // Cloth: advance the sim with the frame's real delta (two
        // half-steps keep the verlet stable at any frame rate).
        if let Some(sim) = self.cloth.as_mut() {
            let dt = match self.last_elapsed {
                Some(prev) => elapsed.saturating_sub(prev).as_secs_f32().min(1.0 / 30.0),
                None => 1.0 / 60.0,
            };
            sim.step(dt * 0.5, progress);
            sim.step(dt * 0.5, progress);
            let p0 = sim.pts[0];
            let pmid = sim.pts[609 / 2];
            log::debug!(
                "cloth frame: p={:.2} dt={:.4} pt0=({:.0},{:.0},{:.1}) pmid=({:.0},{:.0},{:.1})",
                progress,
                dt,
                p0[0],
                p0[1],
                p0[3],
                pmid[0],
                pmid[1],
                pmid[3]
            );
        }
        self.last_elapsed = Some(elapsed);
        let uniforms = self.uniforms(elapsed.as_secs_f32(), progress);
        ops.push(DrawOp::Clear([0.0; 4]));
        // Cloth style: a dark silhouette pass dropped 16px below the
        // sheet — the shadow is what makes the fabric read on any
        // background (white window over white neighbor included).
        if self.style == crate::gpu::StormStyle::Cloth && self.cloth.is_some() {
            ops.push(DrawOp::Tornado {
                texture: &self.texture,
                uniforms: Box::new(
                    self.shadow_uniforms(elapsed.as_secs_f32(), progress, 16.0),
                ),
                style: self.style,
                cloth: self.cloth.as_ref().map(|c| c.pts.as_slice()).unwrap_or(&[]),
            });
        }
        ops.push(DrawOp::Tornado {
            texture: &self.texture,
            uniforms: Box::new(uniforms),
            style: self.style,
            cloth: self.cloth.as_ref().map(|c| c.pts.as_slice()).unwrap_or(&[]),
        });
        true
    }

    fn duration(&self) -> Duration {
        self.duration
    }

    fn animated(&self) -> bool {
        true
    }
}
