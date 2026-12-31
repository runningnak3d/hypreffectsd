# hyprimate's smoke — the seven solver passes

Copied unchanged from the staged `wasm-smoke` package of
[hyprimate](https://github.com/JustinBacher/hyprimate) (commit `8ab8c68`,
`effects/wasm-smoke/stage.py` output — the common prelude inlined into
each pass, the uniforms named `p00`…`p21`). Apache-2.0; the license is
one directory up. `build/smoke.rs` compiles them at build time with
naga, as `build/bmw.rs` does for Burn-My-Windows: no hand translation.

The CPU side they are driven from — `src/window/smoke/Smoke.cpp`,
`SmokeTransit.cpp` and the package guest `effects/wasm-smoke/simulation.cpp`
(`pack()`, the grid sizing, the fluid history) — is ported to
`src/anim/smoke/`. The noise volume is the same xorshift32 stream
(`stage.py`, `SmokeMaterial::initialize`).
