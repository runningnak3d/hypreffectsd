//! Animation modules. Architecture (per the stormd spec):
//!
//! ```text
//! anim/   animation modules (trait: given texture+rect+params, render
//!         N frames; tornado is module #1 — M2)
//! ```
//!
//! M0 shipped the trait plus `flash` (clear colors). M1 adds `ghost`:
//! a captured window texture drawn back at its rect — the M1 test
//! "flash the captured image back on the overlay".

pub mod flash;
pub mod ghost;

use std::time::Duration;

use crate::gpu::DrawOp;

/// A running animation over the overlay.
///
/// An animation owns everything it needs to draw (flash: a color;
/// ghost: the captured texture handle). Each `frame` pushes draw ops
/// for the current point in time and returns `false` when finished.
pub trait Animation {
    fn duration(&self) -> Duration;

    fn frame<'a>(&'a mut self, ops: &mut Vec<DrawOp<'a>>, elapsed: Duration) -> bool;
}
