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
//! Two host adaptations are applied to the resolved GNOME prelude, each
//! anchored to exact text so a change upstream fails the build rather
//! than slipping by: `getInputColor` maps the quad's coordinate to the
//! window's (transparent outside it — effects that draw beyond the
//! window are given a larger quad), and `setOutputColor` premultiplies,
//! because BMW's pipeline premultiplies in its blend equation and the
//! host's blend expects it done.
//!
//! Output: `OUT_DIR/bmw.rs` — the effect table (`EFFECTS`, `effect()`,
//! `id_of()`), one `EffectId` per effect, and one module per effect with
//! a byte-offset constant per uniform plus a `SLOTS` name→offset table
//! for setting by name at runtime — and `OUT_DIR/bmw_<nick>.wgsl`.
//!
//! The host's own uniforms lead every block at fixed offsets: the
//! window rect `[x, y, w, h]` in buffer pixels at 0, `[overlay W, H,
//! time_s, progress]` at 16, and the quad rect `[x, y, w, h]` (the
//! window, or larger for an effect that draws beyond it) at 32. The
//! vertex stage reads those; the library's uniforms follow at 48.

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

    // Effects the shim cannot carry yet, each with its reason — a second
    // texture, a uniform the slot table cannot describe. Everything not
    // listed MUST compile: a new upstream effect fails the build until it
    // is either ported or classified here.
    let skip_path = dir.join("skip.txt");
    println!("cargo:rerun-if-changed={}", skip_path.display());
    let skip: std::collections::HashMap<String, String> = std::fs::read_to_string(&skip_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.is_empty() || l.starts_with('#') { return None; }
            let (nick, reason) = l.split_once(char::is_whitespace)?;
            Some((nick.to_string(), reason.trim().to_string()))
        })
        .collect();
    for nick in skip.keys() {
        assert!(frags.iter().any(|f| f.file_stem().and_then(|s| s.to_str()) == Some(nick)),
            "skip.txt names {nick:?} but resources/bmw/{nick}.frag does not exist");
    }
    let frags: Vec<PathBuf> = frags
        .into_iter()
        .filter(|f| !skip.contains_key(f.file_stem().and_then(|s| s.to_str()).unwrap_or("")))
        .collect();

    let mut table = String::new();
    let mut modules = String::new();
    let mut slots_arms = String::new();
    let mut common_offsets: Option<[usize; 9]> = None;
    let mut errors: Vec<String> = Vec::new();
    for frag in frags.iter() {
        let nick = frag.file_stem().and_then(|s| s.to_str()).unwrap().to_string();
        let src = std::fs::read_to_string(frag).unwrap_or_else(|e| panic!("read {}: {e}", frag.display()));
        let src = resolve_conditionals(&src, &nick);

        // -- 2. the shim ----------------------------------------------------
        let (body, members, samplers) = collect(&[(&common, "common.glsl"), (&src, &nick)]);
        // Effects with a texture of their own (a font atlas, a brush…):
        // the image is bound at 4, sampled with the window's sampler.
        let textures: Vec<&str> = samplers.iter().skip(1).map(String::as_str).collect();
        let mut glsl = String::new();
        glsl.push_str("#version 450\n");
        glsl.push_str("layout(location = 0) in vec4 cogl_tex_coord_in[1];\n");
        glsl.push_str("layout(location = 0) out vec4 cogl_color_out;\n");
        glsl.push_str("layout(binding = 0, std140) uniform HxUniforms {\n");
        glsl.push_str("  vec4 hx_rect;\n  vec4 hx_out;\n  vec4 hx_quad;\n");
        for m in &members {
            let _ = writeln!(glsl, "  {} {};", m.glsl_type, m.glsl_name);
        }
        glsl.push_str("};\n");
        for m in &members {
            if let Some(orig) = m.glsl_name.strip_suffix("_impl") {
                let _ = writeln!(glsl, "#define {orig} ({} > 0.5)", m.glsl_name);
            }
        }
        let _ = writeln!(glsl, "layout(binding = 1) uniform texture2D {};", samplers[0]);
        glsl.push_str("layout(binding = 2) uniform sampler uTexture_sampler;\n");
        for (i, t) in textures.iter().enumerate() {
            let _ = writeln!(glsl, "layout(binding = {}) uniform texture2D {t};", 4 + i as u32);
        }
        glsl.push_str(&body);

        // -- 3. compile + write back ----------------------------------------
        let module = match naga::front::glsl::Frontend::default()
            .parse(&naga::front::glsl::Options::from(naga::ShaderStage::Fragment), &glsl)
        {
            Ok(m) => m,
            Err(e) => {
                errors.push(format!("{nick}: {}", e.emit_to_string(&glsl)));
                continue;
            }
        };
        let mut validator = naga::valid::Validator::new(ValidationFlags::all(), Capabilities::empty());
        let info = match validator.validate(&module) {
            Ok(i) => i,
            Err(e) => {
                errors.push(format!("{nick}: validation error: {e}"));
                continue;
            }
        };
        let offsets = member_offsets(&module, &members, &nick);
        let mut wgsl = match naga::back::wgsl::write_string(&module, &info, WriterFlags::EXPLICIT_TYPES) {
            Ok(w) => w,
            Err(e) => {
                errors.push(format!("{nick}: wgsl export: {e:?}"));
                continue;
            }
        };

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
        match naga::front::wgsl::parse_str(&wgsl)
            .map_err(|e| format!("generated WGSL does not parse: {}", e.emit_to_string(&wgsl)))
            .and_then(|m| {
                naga::valid::Validator::new(ValidationFlags::all(), Capabilities::empty())
                    .validate(&m)
                    .map(|_| m)
                    .map_err(|e| format!("generated WGSL does not validate: {e}"))
            }) {
            Ok(_) => {}
            Err(e) => {
                errors.push(format!("{nick}: {e}"));
                continue;
            }
        }

        let wgsl_path = out_dir.join(format!("bmw_{nick}.wgsl"));
        std::fs::write(&wgsl_path, &wgsl).unwrap_or_else(|e| panic!("write {}: {e}", wgsl_path.display()));

        // -- 5. the slot table ----------------------------------------------
        let size = offsets.iter().map(|(off, _, size)| off + size).max().unwrap_or(0);
        let size = size.div_ceil(16) * 16;
        assert!(size <= UNIFORM_SLOT, "{nick}: uniform block is {size} B, over the {UNIFORM_SLOT} B slot");
        writeln!(modules, "/// `{nick}` — `{nick}.frag` + common.glsl, as ported at build time.\n#[allow(dead_code)]\npub mod {} {{", ident(&nick)).unwrap();
        writeln!(modules, "    /// Bytes the block occupies (rounded to 16).\n    pub const SIZE: usize = {size};").unwrap();
        writeln!(
            modules,
            "    pub const HX_RECT: usize = 0;\n    pub const HX_OUT: usize = 16;\n    pub const HX_QUAD: usize = 32;"
        )
        .unwrap();
        for (m, (off, _, _)) in members.iter().zip(offsets.iter().skip(3)) {
            writeln!(modules, "    pub const {}: usize = {};", m.const_name, off).unwrap();
        }
        // The common uniforms: the same names in the same order in every
        // effect, so their offsets must agree; checked here, emitted once.
        // offsets[0..3] are the host's; the nine common ones follow.
        let this_common = [
            offsets[3].0, offsets[4].0, offsets[5].0, offsets[6].0, offsets[7].0,
            offsets[8].0, offsets[9].0, offsets[10].0, offsets[11].0,
        ];
        if let Some(c) = common_offsets {
            assert_eq!(c, this_common, "{nick}: the common uniforms sit at different offsets than in another effect");
        } else {
            common_offsets = Some(this_common);
        }
        writeln!(slots_arms, "    {}::SLOTS,", ident(&nick)).unwrap();
        // Name → byte offset and width (floats), for setting by name at
        // runtime. The width is what keeps a vec2 seed out of its
        // neighbour's slot.
        writeln!(modules, "    /// GLSL name → byte offset and width in floats, library uniforms only.\n    pub const SLOTS: &[(&str, usize, u8)] = &[").unwrap();
        for (m, (off, _, size)) in members.iter().zip(offsets.iter().skip(3)) {
            writeln!(modules, "        ({:?}, {}, {}),", m.glsl_name.trim_end_matches("_impl"), off, size / 4).unwrap();
        }
        writeln!(modules, "    ];").unwrap();
        writeln!(modules, "}}").unwrap();
        let image = textures.first().copied();
        writeln!(
            table,
            "    Effect {{ name: {:?}, source: include_str!({:?}), size: {}::SIZE, image: {:?} }},",
            nick,
            wgsl_path.display().to_string(),
            ident(&nick),
            image
        )
        .unwrap();
    }

    assert!(
        errors.is_empty(),
        "resources/bmw: {} effect(s) do not port — fix the shim or classify them in skip.txt:\n  {}",
        errors.len(),
        errors.join("\n  ")
    );
    let common_list: String = common_offsets
        .expect("at least one effect")
        .iter()
        .map(|o| o.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let code = format!(
        "// @generated from resources/bmw/ by build/bmw.rs — do not edit.\n\
        /// A ported library effect: its name on the socket API and its WGSL.\n\
        /// `image`: the GLSL name of a second sampler the effect samples — its
\
        /// own texture, bound at 4 — or None.
\
        pub struct Effect {{ pub name: &'static str, pub source: &'static str, pub size: usize, pub image: Option<&'static str> }}
\
        /// Every ported effect, in file order; `EffectId(n)` indexes this.\n\
        pub static EFFECTS: &[Effect] = &[\n{table}];\n\
        /// The effect behind an id: its name, its WGSL, its block size.\n\
        pub fn effect(id: crate::gpu::EffectId) -> Option<(&'static str, &'static str, usize, Option<&'static str>)> {{
\
            EFFECTS.get(id.0 as usize).map(|e| (e.name, e.source, e.size, e.image))
\
        }}\n\
        /// The id of the effect called `name`, if it was ported.\n\
        pub fn id_of(name: &str) -> Option<crate::gpu::EffectId> {{\n\
            EFFECTS.iter().position(|e| e.name == name).map(|i| crate::gpu::EffectId(i as u8))\n\
        }}\n\
        /// Where the library's common uniforms sit — the same in every\n\
        /// effect, checked at build time: uForOpening, uIsFullscreen,\n\
        /// uProgress, uDuration, uSize, uPadding, uLayer, uLayerSize, uTexRect.\n\
        pub const COMMON: [usize; 9] = [{common_list}];\n\
        /// The host's three: window rect, overlay/time/progress, quad.\n\
        pub const HX_RECT: usize = 0;\n\
        pub const HX_OUT: usize = 16;\n\
        pub const HX_QUAD: usize = 32;\n\
        /// Per effect (by id): GLSL name → byte offset and width of its own uniforms.\n\
        pub static SLOTS: &[&[(&str, usize, u8)]] = &[\n{slots_arms}    ];\n\
        /// The slots of the effect behind an id.\n\
        pub fn slots(id: crate::gpu::EffectId) -> &'static [(&'static str, usize, u8)] {{\n\
            SLOTS[id.0 as usize]\n\
        }}\n\
        {modules}\n"
    );
    std::fs::write(out_dir.join("bmw.rs"), code).unwrap();
}

fn ident(nick: &str) -> String {
    nick.replace('-', "_")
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

/// Evaluate the preprocessor conditionals with nothing defined — the
/// GNOME variant, since `KWIN`, `KWIN_LEGACY` and `PLASMA6` are the only
/// names BMW's files test and none is defined here. Any other expression
/// fails the build: this resolver is deliberately too small to lie.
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
        } else if let Some(name) = t.strip_prefix("#ifdef ") {
            stack.push((false, false));
            let _ = name;
        } else if let Some(name) = t.strip_prefix("#ifndef ") {
            stack.push((parent, true));
            let _ = name;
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

/// The only condition forms the resolver understands. Nothing is
/// defined, so `defined(X)` is false, `!defined(X)` is true.
fn condition(expr: &str, what: &str) -> bool {
    let e = expr.split("//").next().unwrap_or("").trim();
    for known in ["KWIN", "KWIN_LEGACY", "PLASMA6", "GL_ES"] {
        if e == format!("defined({known})") {
            return false;
        }
        if e == format!("!defined({known})") {
            return true;
        }
    }
    panic!("resources/bmw/{what}: unsupported conditional `{e}` — teach build/bmw.rs about it")
}

/// Strip `#include`s and plain `uniform` declarations from the two
/// sources, recording the uniforms in declaration order, and rewrite the
/// sampler use to naga's split form. Returns the shader body and the
/// uniforms; the window's sampler is the first `sampler2D` declared
/// (the prelude's), any others are effect textures.
fn collect(sources: &[(&str, &str)]) -> (String, Vec<Member>, Vec<String>) {
    let mut members: Vec<Member> = Vec::new();
    let mut samplers: Vec<String> = Vec::new();
    for (src, _) in sources {
        for line in src.lines() {
            let t = line.trim_start();
            if let Some(rest) = t.strip_prefix("uniform sampler2D ") {
                samplers.push(rest.split(';').next().unwrap_or("").trim().to_string());
            }
        }
    }
    assert!(!samplers.is_empty(), "no sampler2D in the prelude");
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
            let mut line = line.to_string();
            for name in &samplers {
                line = line.replace(
                    &format!("texture2D({name},"),
                    &format!("texture(sampler2D({name}, uTexture_sampler),"),
                );
            }
            body.push_str(&line);
            body.push_str("\n");
        }
    }
    // Host adaptations to the resolved GNOME prelude, each anchored to
    // exact text.
    // 1. getInputColor: the quad's coordinate → the window's, transparent
    //    outside the window. (BMW's un-premultiply stays: the host's
    //    capture is opaque, so it is a no-op, and a padded quad's
    //    surroundings are alpha 0, which it skips.)
    let in_anchor = "vec4 color = texture(sampler2D(uTexture, uTexture_sampler), coords);";
    assert_eq!(body.matches(in_anchor).count(), 1, "getInputColor's sample line moved in common.glsl");
    body = body.replacen(
        in_anchor,
        "vec2 hx_pad = (hx_quad.xy - hx_rect.xy) / hx_quad.zw;\n\
         \x20 vec2 hx_wuv = (coords - hx_pad) / (1.0 - 2.0 * hx_pad);\n\
         \x20 if (any(lessThan(hx_wuv, vec2(0.0))) || any(greaterThan(hx_wuv, vec2(1.0)))) { return vec4(0.0); }\n\
         \x20 vec4 color = texture(sampler2D(uTexture, uTexture_sampler), hx_wuv);",
        1,
    );
    // 2. setOutputColor: premultiply. BMW's Shell.GLSLEffect pipeline does
    //    it in its blend equation; the host's blend expects it done.
    let out_anchor = "void setOutputColor(vec4 outColor) { cogl_color_out = outColor; }";
    assert_eq!(body.matches(out_anchor).count(), 1, "setOutputColor moved in common.glsl");
    body = body.replacen(
        out_anchor,
        "void setOutputColor(vec4 outColor) { cogl_color_out = vec4(outColor.rgb * outColor.a, outColor.a); }",
        1,
    );
    (body, members, samplers)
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
    let names: Vec<&str> = ["hx_rect", "hx_out", "hx_quad"]
        .into_iter()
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

/// The host's vertex stage: the window grid mapped to the quad (the
/// window, or a larger rect for an effect that draws beyond it), and the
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
        \x20   let r = {block}.hx_quad;\n\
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
