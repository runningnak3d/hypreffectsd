// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Animation modules. Architecture (per the hypreffectsd spec):
//!
//! ```text
//! anim/   animation modules (trait: given texture+rect+params, render
//!         N frames; tornado is module #1 — M2)
//! ```
//!
//! M0 shipped the trait plus `flash` (clear colors). M1 adds `ghost`:
//! a captured window texture drawn back at its rect — the M1 test
//! "flash the captured image back on the overlay".

pub mod cloth;
pub mod effect;
pub mod flash;
pub mod pool;
pub mod ghost;
pub mod tornado;

use std::time::Duration;

use crate::gpu::DrawOp;
use effect::{EffectAnim, Subject};
use tornado::{TornadoAnim, TornadoParams};

/// Every effect a close (or a preview) can run, by the name the socket
/// API uses for it. `genie` is the default close.
pub const CLOSE_EFFECTS: &[&str] = &["genie", "lava", "tidal", "portal", "fire"];

/// Build a close effect by name. Unknown names get the default genie —
/// the socket API's callers pass user input, and a typo should still
/// close the window.
pub fn close_effect(
    texture: wgpu::Texture,
    rect_px: [f32; 4],
    buffer_px: [f32; 2],
    duration: Duration,
    effect: Option<&str>,
) -> Box<dyn Animation> {
    let defaults = TornadoParams::default();
    match effect {
        Some("lava") => Box::new(TornadoAnim::lava(texture, rect_px, buffer_px, defaults, duration)),
        Some("tidal") => Box::new(TornadoAnim::tidal(texture, rect_px, buffer_px, defaults, duration)),
        // Library effects: BMW's shaders, compiled at build time.
        Some("portal") => Box::new(EffectAnim::portal(
            texture,
            Subject { rect: rect_px, buffer: buffer_px, fullscreen: false },
            duration,
            [effect::seed(), effect::seed()],
        )),
        Some("fire") => Box::new(EffectAnim::fire(
            texture,
            Subject { rect: rect_px, buffer: buffer_px, fullscreen: false },
            duration,
            effect::seed(),
        )),
        _ => Box::new(TornadoAnim::cloth(texture, rect_px, buffer_px, defaults, duration)),
    }
}

/// A running animation over the overlay.
///
/// An animation owns everything it needs to draw (flash: a color;
/// ghost/tornado: the captured texture handle). Each `frame` pushes
/// draw ops for the current point in time and returns `false` when
/// finished.
pub trait Animation {
    fn duration(&self) -> Duration;

    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, elapsed: Duration) -> bool;

    /// Whether the animation needs per-frame redraws (vsync-paced via
    /// wayland frame callbacks). Static pieces (flash, ghost) render
    /// only on their start/end edges.
    fn animated(&self) -> bool {
        false
    }
}
