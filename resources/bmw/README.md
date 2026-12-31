# Vendored Burn-My-Windows shaders

These files are copied unchanged from
[Burn-My-Windows](https://github.com/Schneegans/Burn-My-Windows)
by Simon Schneegans — `resources/shaders/` there — at the commit recorded
in `UPSTREAM_SHA`. License: GPL-3.0-or-later, © Simon Schneegans. The
host is GPL-3.0-or-later as well (since `014259e`).

They are not edited here. `build/bmw.rs` compiles them at build time:
each `<nick>.frag` with `common.glsl` prepended is resolved to its GNOME
variant, shimmed into the Vulkan-flavoured GLSL naga's front end takes
(one binding-0 uniform block, the sampler split into a texture and a
sampler on the host's existing bind-group layout), parsed, validated,
written back out as WGSL with the host's vertex stage appended, and
re-parsed with naga's WGSL front end so the runtime's own parser agrees.
The member offsets of the uniform block come from the compiled module —
naga's block layout is tight, not OpenGL's std140 — and are emitted as
constants next to each effect (`crate::bmw::<nick>::U_*`).

To add an effect: copy its `.frag` here, add a constructor in
`src/anim/effect.rs` that fills its uniforms (BMW's defaults are in its
`schemas/*-profile.gschema.xml`), and name it in `execute_close`. To
update: refresh the files, update `UPSTREAM_SHA`, run `cargo test`.
