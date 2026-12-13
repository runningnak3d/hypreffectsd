//! Animation modules. Architecture (per the stormd spec):
//!
//! ```text
//! anim/   animation modules (trait: given texture+rect+params, render
//!         N frames; tornado is module #1 — M2)
//! ```
//!
//! M0 ships the trait plus the trivial `flash` module used to prove the
//! whole pipeline (wayland → wgpu surface → overlay → API).

pub mod flash;

use std::time::Duration;

/// A running animation over the overlay.
///
/// M0 renders full-screen clear colors, so the contract is deliberately
/// narrow. The tornado module (M2) will extend this with the captured
/// window texture + target rect as constructor inputs and a per-frame
/// draw that is more than a clear.
pub trait Animation {
    /// Current frame's color (straight alpha, sRGB 0..1).
    /// `None` means the animation has finished.
    fn frame(&mut self, elapsed: Duration) -> Option<[f32; 4]>;

    /// Total duration; the daemon tears the overlay down (transparent
    /// frame) once `elapsed` passes this.
    fn duration(&self) -> Duration;
}
