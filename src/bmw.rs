// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The library effects, as ported at build time from `resources/bmw/`
//! (Burn-My-Windows' shaders, GPL-3.0-or-later) — see `build/bmw.rs`.
//! Generated into `OUT_DIR/bmw.rs`: `EFFECTS`, `effect()`, `id_of()`,
//! one `EffectId` constant per effect, and one module per effect with a
//! byte-offset constant per uniform in its block.

include!(concat!(env!("OUT_DIR"), "/bmw.rs"));
