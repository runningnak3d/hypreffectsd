// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Build-time port of the Burn-My-Windows shaders vendored under
//! `resources/bmw/` (GPL-3.0-or-later, © Simon Schneegans; the upstream
//! commit is in `resources/bmw/UPSTREAM_SHA`). No hand translation:
//! each `<nick>.frag`, with `common.glsl` prepended, is
//!
//! 1. resolved to its GNOME variant (`#if defined(KWIN)` … evaluated
//!    with nothing defined — the only variant whose window uniforms are
//!    real uniforms and whose `#include`s are absent),
//! 2. shimmed into the Vulkan-flavoured GLSL naga's front end takes:
//!    a `#version`, the two varyings, every plain `uniform` collected
//!    into one binding-0 block (bools as floats behind a `#define`),
//!    the sampler split into a texture at binding 1 and a sampler at
//!    binding 2 — the host's existing bind-group layout,
//! 3. compiled by `naga::front::glsl`, validated, and written back out
//!    as WGSL with the host's vertex stage appended,
//! 4. re-parsed by `naga::front::wgsl` — the runtime's own parser — and
//!    validated again, so a module that only the GLSL path likes fails
//!    the build here rather than at pipeline creation,
//! 5. laid out: naga's block layout is tight (std430-like: f32 at 4,
//!    vec2 at 8, vec4 at 16 — NOT OpenGL std140), so the member offsets
//!    are read from the compiled module and emitted as constants.
//!
//! Output: `OUT_DIR/bmw.rs` — the effect table (`EFFECTS`, `effect()`)
//! and one module per effect with a byte-offset constant per uniform —
//! and `OUT_DIR/bmw_<nick>.wgsl`.
//!
//! The host's own uniforms lead every block at fixed offsets: the
//! window rect `[x, y, w, h]` in buffer pixels at 0, and
//! `[overlay W, H, time_s, progress]` at 16. The vertex stage reads
//! those; the library's uniforms follow at 32.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use naga::back::wgsl::WriterFlags;
use naga::valid::{Capabilities, ValidationFlags};

/// Bytes in a uniform ring slot; must match `gpu::UNIFORM_SLOT`.
const UNIFORM_SLOT: usize = 512;

#[derive(Debug, Clone)]
struct Member {
    /// As written in GLSL (`uProgress`), or `uProgress_impl` for bools.
    glsl_name: String,
    glsl_type: String,
    /// Constant name in the generated module (`U_PROGRESS`).
    const_name: String,
}

pub fn build(out_dir: &Path) {
    let dir = Path::new("resources/bmw");
    println!("cargo:rerun-if-changed={}", dir.display());
    println!("cargo:rerun-if-changed=build/bmw.rs");
    let common = std::fs::read_to_string(dir.join("common.glsl")).expect("resources/bmw/common.glsl");
    let common = resolve_conditionals(&common, "common.glsl");

    let mut frags: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("resources/bmw directory")
        .filter_map(|e| {
            let p = e.expect("bmw dir entry").path();
            (p.extension().and_then(|x| x.to_str()) == Some("frag")).then_some(p)
        })
        .collect();
    frags.sort();
    assert!(!frags.is_empty(), "no .frag effects under resources/bmw/");

    let mut table = String::new();
    let mut modules = String::new();
    let mut ids = String::new();
    for (id, frag) in frags.iter().enumerate() {
        let nick = frag.file_stem().and_then(|s| s.to_str()).unwrap().to_string();
        let src = std::fs::read_to_string(frag).unwrap_or_else(|e| panic!("read {}: {e}", frag.display()));
        let src = resolve_conditionals(&src, &nick);

        // -- 2. the shim ----------------------------------------------------
        let (body, members) = collect(&[(&common, "common.glsl"), (&src, &nick)]);
        let mut glsl = String::new();
        glsl.push_str("#version 450\n");
        glsl.push_str("layout(location = 0) in vec4 cogl_tex_coord_in[1];\n");
        glsl.push_str("layout(location = 0) out vec4 cogl_color_out;\n");
        glsl.push_str("layout(binding = 0, std140) uniform HxUniforms {\n");
        glsl.push_str("  vec4 hx_rect;\n  vec4 hx_out;\n");
        for m in &members {
            let _ = writeln!(glsl, "  {} {};", m.glsl_type, m.glsl_name);
        }
        glsl.push_str("};\n");
        for m in &members {
            if let Some(orig) = m.glsl_name.strip_suffix("_impl") {
                let _ = writeln!(glsl, "#define {orig} ({} > 0.5)", m.glsl_name);
            }
        }
        glsl.push_str("layout(binding = 1) uniform texture2D uTexture;\n");
        glsl.push_str("layout(binding = 2) uniform sampler uTexture_sampler;\n");
        glsl.push_str(&body);

        // -- 3. compile + write back ----------------------------------------
        let module = naga::front::glsl::Frontend::default()
            .parse(&naga::front::glsl::Options::from(naga::ShaderStage::Fragment), &glsl)
            .unwrap_or_else(|e| panic!("resources/bmw/{nick}.frag: {}", e.emit_to_string(&glsl)));
        let mut validator = naga::valid::Validator::new(ValidationFlags::all(), Capabilities::empty());
        let info = validator
            .validate(&module)
            .unwrap_or_else(|e| panic!("resources/bmw/{nick}.frag: validation error: {e}"));
        let offsets = member_offsets(&module, &members, &nick);
        let mut wgsl = naga::back::wgsl::write_string(&module, &info, WriterFlags::EXPLICIT_TYPES)
            .unwrap_or_else(|e| panic!("{nick}: wgsl export: {e:?}"));

        // The fragment entry is the effect's `main`; the host's pipeline
        // looks for `fs`. The block instance has no GLSL name — naga
        // invents one — so find it rather than assume it.
        let block_instance = {
            let re = regex_literal_var(&wgsl);
            re.unwrap_or_else(|| panic!("{nick}: no uniform block instance in the emitted WGSL"))
        };
        if !wgsl.contains("fn main(") {
            panic!("{nick}: emitted WGSL has no `fn main(`");
        }
        wgsl = wgsl.replacen("fn main(", "fn fs(", 1);
        wgsl.push_str(&vertex_stage(&block_instance));

        // -- 4. the runtime's own parser agrees ------------------------------
        let reparsed = naga::front::wgsl::parse_str(&wgsl)
            .unwrap_or_else(|e| panic!("{nick}: generated WGSL does not parse: {}", e.emit_to_string(&wgsl)));
        naga::valid::Validator::new(ValidationFlags::all(), Capabilities::empty())
            .validate(&reparsed)
            .unwrap_or_else(|e| panic!("{nick}: generated WGSL does not validate: {e}"));

        let wgsl_path = out_dir.join(format!("bmw_{nick}.wgsl"));
        std::fs::write(&wgsl_path, &wgsl).unwrap_or_else(|e| panic!("write {}: {e}", wgsl_path.display()));

        // -- 5. the slot table ----------------------------------------------
        let size = offsets.iter().map(|(off, _, size)| off + size).max().unwrap_or(0);
        let size = size.div_ceil(16) * 16;
        assert!(size <= UNIFORM_SLOT, "{nick}: uniform block is {size} B, over the {UNIFORM_SLOT} B slot");
        writeln!(modules, "/// `{nick}` — `{nick}.frag` + common.glsl, as ported at build time.\npub mod {} {{", ident(&nick)).unwrap();
        writeln!(modules, "    /// Bytes the block occupies (rounded to 16).\n    pub const SIZE: usize = {size};").unwrap();
        writeln!(modules, "    pub const HX_RECT: usize = 0;\n    pub const HX_OUT: usize = 16;").unwrap();
        // offsets[0..2] are the host's hx_rect / hx_out.
        for (m, (off, _, _)) in members.iter().zip(offsets.iter().skip(2)) {
            writeln!(modules, "    pub const {}: usize = {};", m.const_name, off).unwrap();
        }
        writeln!(modules, "}}").unwrap();
        writeln!(
            table,
            "    Effect {{ name: {:?}, source: include_str!({:?}), size: {}::SIZE }},",
            nick,
            wgsl_path.display().to_string(),
            ident(&nick)
        )
        .unwrap();
        writeln!(ids, "pub const {}: crate::gpu::EffectId = crate::gpu::EffectId({});", screaming(&nick), id).unwrap();
    }

    let code = format!(
        "// @generated from resources/bmw/ by build/bmw.rs — do not edit.\n\
        /// A ported library effect: its name on the socket API and its WGSL.\n\
        pub struct Effect {{ pub name: &'static str, pub source: &'static str, /// Bytes of uniform block the shader binds.\n    pub size: usize }}\n\
        /// Every ported effect, in file order; `EffectId(n)` indexes this.\n\
        pub static EFFECTS: &[Effect] = &[\n{table}];\n\
        /// The effect behind an id: its name, its WGSL, its block size.\n\
        pub fn effect(id: crate::gpu::EffectId) -> Option<(&'static str, &'static str, usize)> {{\n\
            EFFECTS.get(id.0 as usize).map(|e| (e.name, e.source, e.size))\n\
        }}\n\
        /// The id of the effect called `name`, if it was ported.\n\
        pub fn id_of(name: &str) -> Option<crate::gpu::EffectId> {{\n\
            EFFECTS.iter().position(|e| e.name == name).map(|i| crate::gpu::EffectId(i as u8))\n\
        }}\n\
        {ids}\n\
        {modules}\n"
    );
    std::fs::write(out_dir.join("bmw.rs"), code).unwrap();
}

fn ident(nick: &str) -> String {
    nick.replace('-', "_")
}

fn screaming(nick: &str) -> String {
    ident(nick).to_uppercase()
}

/// `uProgress` → `U_PROGRESS`, `u3DNoise_impl` → `U_3D_NOISE`,
/// `uClosingBottomToTop_impl` → `U_CLOSING_BOTTOM_TO_TOP`. The leading
/// `u` stays, so nothing can collide with the host's `HX_*`/`SIZE`.
fn const_name(glsl_name: &str) -> String {
    let base = glsl_name.strip_suffix("_impl").unwrap_or(glsl_name);
    let chars: Vec<char> = base.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let prev = if i > 0 { Some(chars[i - 1]) } else { None };
        let next = chars.get(i + 1).copied();
        let boundary = match prev {
            None => false,
            Some(p) => {
                (c.is_uppercase() && (p.is_lowercase() || p.is_ascii_digit()))
                    || (c.is_ascii_digit() && p.is_lowercase())
                    || (c.is_uppercase()
                        && p.is_uppercase()
                        && next.is_some_and(|n| n.is_lowercase()))
            }
        };
        if boundary {
            out.push('_');
        }
        out.push(c.to_ascii_uppercase());
    }
    out
}

/// Evaluate `#if defined(X)` / `#elif` / `#else` / `#endif` with nothing
/// defined, keeping the `#else` branches — the GNOME variant. Any other
/// condition fails the build: this resolver is deliberately too small to
/// lie.
fn resolve_conditionals(src: &str, what: &str) -> String {
    let mut out = String::with_capacity(src.len());
    // (active, a branch was taken)
    let mut stack: Vec<(bool, bool)> = Vec::new();
    for line in src.lines() {
        let t = line.trim_start();
        let parent = stack.last().is_none_or(|top| top.0);
        if let Some(cond) = t.strip_prefix("#if ") {
            let c = condition(cond, what);
            stack.push((parent && c, c));
        } else if let Some(cond) = t.strip_prefix("#ifdef ") {
            let c = condition(&format!("defined({})", cond.trim()), what);
            stack.push((parent && c, c));
        } else if let Some(cond) = t.strip_prefix("#elif ") {
            let c = condition(cond, what);
            let grand = if stack.len() >= 2 { stack[stack.len() - 2].0 } else { true };
            let top = stack.last_mut().unwrap_or_else(|| panic!("#elif without #if in {what}"));
            *top = (grand && !top.1 && c, top.1 || c);
        } else if t.starts_with("#else") {
            let grand = if stack.len() >= 2 { stack[stack.len() - 2].0 } else { true };
            let top = stack.last_mut().unwrap_or_else(|| panic!("#else without #if in {what}"));
            *top = (grand && !top.1, true);
        } else if t.starts_with("#endif") {
            stack.pop().unwrap_or_else(|| panic!("#endif without #if in {what}"));
        } else if parent {
            out.push_str(line);
            out.push('\n');
        }
    }
    assert!(stack.is_empty(), "unbalanced #if in {what}");
    out
}

/// The only conditions the resolver understands: the KWin / Plasma
/// targets, which are never defined here.
fn condition(expr: &str, what: &str) -> bool {
    let e = expr.split("//").next().unwrap_or("").trim();
    for known in ["KWIN", "KWIN_LEGACY", "PLASMA6"] {
        if e == format!("defined({known})") {
            return false;
        }
    }
    panic!("resources/bmw/{what}: unsupported conditional `{e}` — teach build/bmw.rs about it")
}

/// Strip `#include`s and plain `uniform` declarations from the two
/// sources, recording the uniforms in declaration order, and rewrite the
/// sampler use to naga's split form. Returns the shader body.
fn collect(sources: &[(&str, &str)]) -> (String, Vec<Member>) {
    let mut members: Vec<Member> = Vec::new();
    let mut body = String::new();
    for (src, what) in sources {
        for line in src.lines() {
            let t = line.trim_start();
            if t.starts_with("#include") {
                continue;
            }
            if let Some(rest) = t.strip_prefix("uniform ") {
                // Up to the `;` — a trailing comment is not part of the name.
                let rest = rest.split(';').next().unwrap_or("").trim();
                if let Some((ty, name)) = rest.split_once(' ') {
                    let name = name.trim();
                    if ty == "sampler2D" {
                        continue; // the sampler: exactly one, bound below
                    }
                    if matches!(ty, "float" | "int" | "bool" | "vec2" | "vec3" | "vec4") {
                        let glsl_name = if ty == "bool" { format!("{name}_impl") } else { name.to_string() };
                        let const_name = const_name(name);
                        members.push(Member {
                            glsl_name,
                            glsl_type: if ty == "bool" { "float".into() } else { ty.into() },
                            const_name,
                        });
                        continue;
                    }
                    // Anything else (arrays, matrices) is not something
                    // the slot table can describe yet.
                    panic!("resources/bmw/{what}: uniform {ty} {name} needs a layout rule in build/bmw.rs");
                }
            }
            let line = line
                .replace("texture2D(sampler,", "texture(sampler2D(uTexture, uTexture_sampler),")
                .replace("texture2D(uTexture,", "texture(sampler2D(uTexture, uTexture_sampler),");
            body.push_str(&line);
            body.push('\n');
        }
    }
    (body, members)
}

/// The binding-0 block's layout as naga computed it: `(offset, name,
/// size)` per host-then-library member.
fn member_offsets(module: &naga::Module, members: &[Member], nick: &str) -> Vec<(usize, String, usize)> {
    use naga::ResourceBinding;
    let (_, gv) = module
        .global_variables
        .iter()
        .find(|(_, gv)| gv.binding == Some(ResourceBinding { group: 0, binding: 0 }))
        .unwrap_or_else(|| panic!("{nick}: no binding-0 uniform block in the compiled module"));
    let names: Vec<&str> = std::iter::once("hx_rect")
        .chain(std::iter::once("hx_out"))
        .chain(members.iter().map(|m| m.glsl_name.as_str()))
        .collect();
    match &module.types[gv.ty].inner {
        naga::TypeInner::Struct { members: sm, .. } => {
            assert_eq!(sm.len(), names.len(), "{nick}: block member count disagrees with the shim");
            sm.iter()
                .zip(&names)
                .map(|(m, want)| {
                    let got = m.name.as_deref().unwrap_or("");
                    assert_eq!(got, *want, "{nick}: block member order disagrees with the shim");
                    let size = match &module.types[m.ty].inner {
                        naga::TypeInner::Scalar(naga::Scalar { width, .. }) => *width as usize,
                        naga::TypeInner::Vector { size, scalar } => {
                            let n = match size {
                                naga::VectorSize::Bi => 2,
                                naga::VectorSize::Tri => 3,
                                naga::VectorSize::Quad => 4,
                            };
                            n * scalar.width as usize
                        }
                        other => panic!("{nick}: unexpected member type {other:?}"),
                    };
                    assert_eq!(m.offset % 4, 0, "{nick}: member {got} is not 4-byte aligned");
                    (m.offset as usize, got.to_string(), size)
                })
                .collect()
        }
        other => panic!("{nick}: binding 0 is not a block: {other:?}"),
    }
}

/// The name naga gave the block instance: the one `var<uniform>` whose
/// type is a declared struct rather than a scalar/vector.
fn regex_literal_var(wgsl: &str) -> Option<String> {
    let scalars = [
        "f32", "i32", "u32", "vec2<f32>", "vec3<f32>", "vec4<f32>", "vec2<i32>", "vec3<i32>",
        "vec4<i32>",
    ];
    for line in wgsl.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("var<uniform> ") else { continue };
        let Some((name, ty)) = rest.trim_end_matches(';').split_once(':') else { continue };
        let ty = ty.trim();
        if !scalars.contains(&ty) && !ty.starts_with("array") {
            return Some(name.trim().to_string());
        }
    }
    None
}

/// The host's vertex stage: the window grid mapped to the rect, and the
/// library's texture coordinate handed to the fragment stage as is —
/// BMW's GNOME `iTexCoord` is the texture coordinate with its origin at
/// the window's top-left, y down ("top to bottom" in its fire shader),
/// exactly the host's `uv`. (Only the KWin variant of getInputColor
/// flips y; it is not compiled here.)
fn vertex_stage(block: &str) -> String {
    format!(
        "\nstruct VOut {{ @builtin(position) pos: vec4<f32>, @location(0) cogl_tex_coord_in: vec4<f32>, }}\n\
        @vertex\n\
        fn vs(@location(0) h: f32, @location(1) theta: f32, @location(2) kind: f32, @location(3) uv: vec2<f32>, @location(4) aux: vec2<f32>) -> VOut {{\n\
        \x20   let r = {block}.hx_rect;\n\
        \x20   let o = {block}.hx_out;\n\
        \x20   let nx = (r.x + uv.x * r.z - o.x * 0.5) / (o.x * 0.5);\n\
        \x20   let ny = -((r.y + uv.y * r.w) - o.y * 0.5) / (o.y * 0.5);\n\
        \x20   var out: VOut;\n\
        \x20   out.pos = vec4<f32>(nx, ny, 0.0, 1.0);\n\
        \x20   out.cogl_tex_coord_in = vec4<f32>(uv.x, uv.y, 0.0, 1.0);\n\
        \x20   return out;\n\
        }}\n"
    )
}
