// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: Apache-2.0

//! hyprimate's smoke solver passes, compiled at build time from the
//! vendored GLSL (`build/smoke.rs`): the pass table, the uniform block's
//! size. The solver that runs them is `gpu::smoke`; the model that
//! drives them is `anim::smoke`.

include!(concat!(env!("OUT_DIR"), "/smoke.rs"));
