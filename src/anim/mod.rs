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
pub mod cube;
pub mod die;
pub mod drag;
pub mod dragcloth;
pub mod effect;
pub mod flash;
pub mod pool;
pub mod ghost;
pub mod morph;
pub mod smoke;
pub mod workspace;
pub mod tornado;
pub mod bmw_textures;

use std::sync::atomic::AtomicI32;
use std::sync::Arc;
use std::time::Duration;

use crate::bmw;
use crate::gpu::DrawOp;
use effect::{EffectAnim, Subject};
use tornado::{TornadoAnim, TornadoParams};

/// Every effect a close (or a preview) can run, by the name the socket
/// API uses for it: the host's own three, then every ported library
/// effect. `genie` is the default close.
pub fn close_effects() -> Vec<&'static str> {
    let mut all = vec!["genie", "lava", "tidal", "smoke"];
    all.extend(effect::library_effects());
    all
}

/// The names of every workspace transition effect.
pub fn workspace_effects() -> Vec<&'static str> {
    workspace::WORKSPACE_EFFECTS.to_vec()
}

/// Build a workspace transition by name over the view at `rect` (buffer
/// pixels): the old view leaves the screen. `dir` is shared so the
/// chain can tell the slide which way the switch went once it knows;
/// `rotation` is what a rotation needs beyond the old view, when the
/// chain could capture the destination (it falls back to the slide
/// otherwise).
/// What a rotation needs beyond the old view: the destination's scene,
/// the compositor's own background as the wall behind both, the gap's
/// settings, and the strip between the bars.
pub struct RotationInputs {
    pub destination: wgpu::Texture,
    pub wall: wgpu::Texture,
    pub params: crate::config::RotationParams,
    pub band: Option<(u32, u32)>,
}

#[allow(clippy::too_many_arguments)]
pub fn workspace_effect(
    name: &str,
    texture: wgpu::Texture,
    rotation: Option<RotationInputs>,
    rect: [f32; 4],
    scale: f32,
    dir: Arc<AtomicI32>,
    duration: Duration,
    seed: u64,
) -> Option<Box<dyn Animation>> {
    match name {
        "slide" => Some(Box::new(workspace::SlideAnim::new(texture, rect, dir, duration))),
        "smoke" => {
            let cfg = crate::config::Config::load().map(|c| c.smoke).unwrap_or_default();
            Some(Box::new(smoke::SmokeAnim::close(texture, rect, scale, duration, seed, &cfg)))
        }
        "rotation" => Some(Box::new(workspace::RotationAnim::new(
            rotation?,
            texture,
            [rect[2], rect[3]],
            dir,
            duration,
        ))),
        _ => None,
    }
}

/// Build a close effect by name. Unknown names get the default genie —
/// the socket API's callers pass user input, and a typo should still
/// close the window.
pub fn close_effect(
    texture: wgpu::Texture,
    subject: Subject,
    duration: Duration,
    effect: Option<&str>,
) -> Box<dyn Animation> {
    let Subject { rect: rect_px, buffer: buffer_px, scale, .. } = subject;
    let defaults = TornadoParams::default();
    // hyprimate's smoke: a fluid solver over a grid beside the window,
    // driven by its model; its seed from the clock, so no two closes
    // unravel alike.
    if effect == Some("smoke") {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.subsec_nanos() as u64) ^ d.as_secs().wrapping_mul(0x9E37_79B9_7F4A_7C15))
            .unwrap_or(1);
        let cfg = crate::config::Config::load().unwrap_or_else(|e| {
            log::warn!("config: {e}; using the defaults");
            crate::config::Config::default()
        });
        return Box::new(smoke::SmokeAnim::close(texture, rect_px, scale, duration, seed, &cfg.smoke));
    }
    // Library effects: BMW's shaders, compiled at build time, at BMW's
    // defaults.
    if let Some(name) = effect
        && bmw::id_of(name).is_some()
        && let Some(a) = EffectAnim::port(name, texture.clone(), subject, Some(duration))
    {
        return Box::new(a);
    }
    match effect {
        Some("lava") => Box::new(TornadoAnim::lava(texture, rect_px, buffer_px, defaults, duration)),
        Some("tidal") => Box::new(TornadoAnim::tidal(texture, rect_px, buffer_px, defaults, duration)),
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
