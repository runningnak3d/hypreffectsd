// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! `smoke` — hyprimate's smoke as a close effect: the window breaks
//! down from its rim into a swirling mass at a random point, which
//! contracts and thins away (1600 ms, then 0.6 s of residual). The
//! model (`model.rs`, ported) steps at 1/240 s; the solver
//! (`gpu::smoke`) runs hyprimate's seven passes over a grid beside the
//! window; the composite draws the capture where it is not yet smoke,
//! so the close chain's kill under it is invisible, as with any other
//! effect.

pub mod model;

use std::time::Duration;

use super::Animation;
use crate::gpu::{DrawOp, SmokeOp, SmokeUniforms};

/// hyprimate's Close length (`effects/wasm-smoke/README.md`: "1600 ms
/// for Close"), in ms.
pub const DEFAULT_CLOSE_MS: u64 = 1600;

/// A smoke close over one window.
pub struct SmokeAnim {
    texture: wgpu::Texture,
    model: model::Smoke,
    history: model::FluidHistory,
    /// The window's size, logical px: what the model's scale is.
    size: model::V2,
    params: model::SmokeParams,
    transit_turbulence: f64,
    /// The window's rect in buffer pixels.
    rect: [f32; 4],
    last: Option<Duration>,
    /// The close's own length; the residual (0.6 s) follows it.
    duration: Duration,
}

impl SmokeAnim {
    /// A close: `rect` is the window in buffer pixels, `scale` logical
    /// to buffer; `cfg` the material.
    pub fn close(
        texture: wgpu::Texture,
        rect: [f32; 4],
        scale: f32,
        duration: Duration,
        seed: u64,
        cfg: &crate::config::SmokeParamsConfig,
    ) -> Self {
        let size = model::V2::new((rect[2] / scale) as f64, (rect[3] / scale) as f64);
        let params = model::SmokeParams {
            strength: cfg.strength,
            turbulence: cfg.turbulence,
            trail: cfg.trail,
            reform: cfg.reform,
            settle_speed: cfg.settle_speed,
            mass: cfg.mass,
            roundness: cfg.roundness,
            density: cfg.density,
            variation: cfg.variation,
            ..model::SmokeParams::default()
        };
        let mut model = model::Smoke::default();
        model.seed(seed);
        model.begin(model::Transition::Close, duration.as_secs_f64(), size, model::SmokeRoute::default());
        SmokeAnim {
            texture,
            model,
            history: model::FluidHistory::default(),
            size,
            params,
            transit_turbulence: cfg.turbulence,
            rect,
            last: None,
            duration,
        }
    }

    #[cfg(test)]
    pub fn model(&self) -> &model::Smoke {
        &self.model
    }
}

impl Animation for SmokeAnim {
    /// The close, then the residual, then a margin: the model ends
    /// itself (`closed()`), and this only bounds it.
    fn duration(&self) -> Duration {
        self.duration + Duration::from_millis(1200)
    }

    fn animated(&self) -> bool {
        true
    }

    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, elapsed: Duration) -> bool {
        let dt = self.last.map_or(0.0, |t| elapsed.saturating_sub(t).as_secs_f64());
        self.last = Some(elapsed);
        // Dying: the transit's turbulence, the default settle speed.
        let mut params = self.params;
        params.turbulence = self.transit_turbulence;
        params.settle_speed = model::SmokeParams::default().settle_speed;
        self.model.advance(dt.min(model::STALL_SECONDS), self.size, params, false);
        if self.model.closed() {
            ops.push(DrawOp::Clear([0.0; 4]));
            return false;
        }
        let f = self.model.frame(self.size);
        let (projected, staged) = model::project(&f, &self.history);
        self.history = staged;
        let b = projected.bounds;
        let hx_domain = [
            self.rect[0] + b[0] as f32,
            self.rect[1] + b[1] as f32,
            b[2] as f32,
            b[3] as f32,
        ];
        let step = match projected.step {
            model::Step::Prime => crate::gpu::smoke::STEP_PRIME,
            model::Step::Run => crate::gpu::smoke::STEP_RUN,
            model::Step::Keep => crate::gpu::smoke::STEP_KEEP,
        };
        ops.push(DrawOp::Clear([0.0; 4]));
        ops.push(DrawOp::Smoke {
            texture: &self.texture,
            uniforms: Box::new(SmokeUniforms { p: projected.p, hx_rect: self.rect, hx_domain }),
            frame: SmokeOp { step, width: projected.width, height: projected.height },
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::model::{self, Step, Transition, V2};

    const SIZE: V2 = V2 { x: 1000.0, y: 700.0 };

    fn close(seed: u64) -> model::Smoke {
        let cfg = crate::config::SmokeParamsConfig::default();
        let mut model = model::Smoke::default();
        let params = model::SmokeParams {
            strength: cfg.strength,
            turbulence: cfg.turbulence,
            trail: cfg.trail,
            reform: cfg.reform,
            settle_speed: cfg.settle_speed,
            mass: cfg.mass,
            roundness: cfg.roundness,
            density: cfg.density,
            variation: cfg.variation,
            ..model::SmokeParams::default()
        };
        model.seed(seed);
        model.begin(Transition::Close, 1.6, SIZE, Default::default());
        model.advance(0.0, SIZE, params, false);
        model.advance(0.0, SIZE, params, false);
        MODEL_PARAMS.with(|m| m.set(Some(params)));
        model
    }

    thread_local! {
        /// The params every `advance` of a test passes: the defaults' shape.
        static MODEL_PARAMS: std::cell::Cell<Option<model::SmokeParams>> = const { std::cell::Cell::new(None) };
    }

    fn params() -> model::SmokeParams {
        MODEL_PARAMS.with(|m| m.get()).unwrap_or_default()
    }

    /// A close runs its length, then the residual, and ends closed —
    /// at 60 Hz frames and at 144.
    #[test]
    fn a_close_ends_closed() {
        for hz in [60u32, 144] {
            let mut model = close(7);
            let mut frames = 0;
            while !model.closed() && frames < 10 * hz {
                model.advance(1.0 / hz as f64, SIZE, params(), false);
                frames += 1;
            }
            let seconds = frames as f64 / hz as f64;
            assert!(model.closed(), "{hz} Hz: not closed after {seconds} s");
            // 1.6 s of close, then 0.6 s of residual.
            assert!((2.1..=2.35).contains(&seconds), "{hz} Hz: closed after {seconds} s");
        }
    }

    /// The window unravels: smoke 0 → 1, presence 1 → 0, through a
    /// head that holds near the window.
    #[test]
    fn the_window_unravels() {
        let mut model = close(7);
        let first = model.frame(SIZE);
        assert_eq!(first.smoke, 0.0, "it starts as the window");
        assert_eq!(first.presence, 1.0);
        let mut smoke = Vec::new();
        let mut presence = Vec::new();
        for frame in 0..150 {
            model.advance(1.0 / 60.0, SIZE, params(), false);
            let f = model.frame(SIZE);
            smoke.push(f.smoke);
            presence.push(f.presence);
            if frame == 60 {
                let head = f.head;
                assert!(head.length() < 600.0, "head at {head:?}");
            }
        }
        assert!(smoke[59] > 0.9 && smoke[59] < 1.0 + 1e-9, "mostly smoke a second in: {}", smoke[59]);
        assert!(presence[99] < 0.1, "the window has fed the smoke by 1.7 s: {}", presence[99]);
        assert_eq!(presence[149], 0.0);
    }

    /// The grid is the package's: 320 on the long side, at least 16
    /// on the other, and the domain leaves room for the wake.
    #[test]
    fn the_grid_and_domain() {
        let mut model = close(3);
        model.advance(1.0 / 60.0, SIZE, params(), false);
        let f = model.frame(SIZE);
        let (projected, history) = model::project(&f, &Default::default());
        assert_eq!(projected.step, Step::Prime);
        assert_eq!(projected.width, 320);
        // 2600×2300 domain (the 800 px margin each way): 320 × 2300/2600.
        assert_eq!(projected.height, 283);
        let domain = model::smoke_domain(SIZE, 0.0);
        assert!(domain.x > SIZE.x + 400.0 && domain.y > SIZE.y + 400.0, "{domain:?}");
        let b = projected.bounds;
        assert!((b[0] + b[2] * 0.5 - SIZE.x * 0.5).abs() < 1e-9);
        // The same frame again does not step the solver.
        let (again, _) = model::project(&f, &history);
        assert_eq!(again.step, Step::Keep);
        assert_eq!(again.dt, 0.0);
    }

    /// The packed frame carries the model's own numbers where the
    /// solver reads them (`simulation.cpp: pack`).
    #[test]
    fn the_pack_is_the_frame() {
        let mut model = close(3);
        model.advance(1.0 / 60.0, SIZE, params(), false);
        let f = model.frame(SIZE);
        let (p0, history) = model::project(&f, &Default::default());
        assert_eq!(p0.step, Step::Prime);
        assert_eq!(p0.p[12][0], 0.0, "a prime does not advance the solver");
        model.advance(1.0 / 60.0, SIZE, params(), false);
        let f = model.frame(SIZE);
        let (p1, _) = model::project(&f, &history);
        assert_eq!(p1.step, Step::Run);
        assert!((p1.dt - 1.0 / 60.0).abs() < 1e-9);
        let v = |a: [f32; 4]| a.iter().map(|x| format!("{x:.3}")).collect::<Vec<_>>().join(",");
        assert_eq!(v(p1.p[3]), "500.000,350.000,0.000,0.000");
        assert_eq!(v(p1.p[5]), format!("{:.3},{:.3},{:.3},{:.3}", f.position.x as f32, f.position.y as f32, f.offset.x as f32, f.offset.y as f32));
        assert!((p1.p[12][1] - f.time as f32).abs() < 1e-6);
        assert!((p1.p[12][3] - f.smoke as f32).abs() < 1e-6);
        assert!((p1.p[13][1] - f.presence as f32).abs() < 1e-6);
    }

    /// Two seeds unravel from two places.
    #[test]
    fn seeds_differ() {
        let mut a = close(1);
        let mut b = close(2);
        a.advance(1.0 / 60.0, SIZE, Default::default(), false);
        b.advance(1.0 / 60.0, SIZE, Default::default(), false);
        assert_ne!(a.frame(SIZE).origin_uv, b.frame(SIZE).origin_uv);
    }
}
