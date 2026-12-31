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
