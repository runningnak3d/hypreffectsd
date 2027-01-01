# Ported from hyprimate

The drag cloth is a port of [hyprimate](https://github.com/JustinBacher/hyprimate)
by Justin Bacher — Apache-2.0, see `LICENSE` here — at commit `8ab8c68`:

- `src/window/cloth/ClothSolver.cpp`, `ClothSolver.hpp`, `ClothCommon.hpp`
  → `src/anim/dragcloth/solver.rs`: the 57×57 sheet, 120 Hz ticks in
  eight XPBD substeps, hinges, stretch and the ropes to the pins, in
  hyprimate's constraint order.
- `src/window/cloth/ClothMovementStep.{hpp,cpp}` → `stepper.rs`: the
  curtain on its rod, the lag, the pleats, gravity, the settling.
- `effects/wasm-cloth/simulation.cpp` and the movement phase of
  `src/window/cloth/ClothFlutter.cpp` → `mod.rs`: begin, update,
  advance, the return to flat after half a second of quiet.
- `src/window/shared/SheetFrame.cpp` (`project_normalized_sheet`) →
  `mod.rs`: the perspective, area-weighted normals, the back copy of
  every vertex, triangles back to front.
- `effects/wasm-cloth/cloth.{vert,frag}` → `shaders/dragcloth.wgsl`:
  the lighting and its quantized ramp.

What changed: Rust; the hinge and stretch passes run eight-wide on AVX2
(`simd.rs`, tested against the scalar passes); solved inline with no
worker ring and no display latency (hyprimate's worker solves on another
thread and its display trails by four ticks); no springiness pocket
(hyprimate's default is 0); no obstacle or backing contact (a dragged
window never collides with anything); the settle time is a parameter.

`hyprimate` itself stays installed on this machine as a plugin; this
daemon never loads it.

## The rotation

`rotation.frag` is hyprimate's workspace rotation
(`shaders/rotation/rotation.frag`), copied unchanged; its vertex stage
(`rotation.vert`, eight lines) is ported by hand into the WGSL
`build/rotation.rs` appends. The shader's live-layer composition
(`gap_fill_style == 3`: a scene over its wallpaper and window layers)
needs layer captures this daemon does not take; `build/rotation.rs`
cuts those functions out with anchored edits and fills the gap with
the two views' own edges (style 0) or a colour (style 1).
