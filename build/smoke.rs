// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: Apache-2.0
//
// Build-time port of hyprimate's smoke solver passes, vendored under
// `resources/hyprimate/smoke/` (JustinBacher/hyprimate, Apache-2.0;
// the staged `wasm-smoke` package at commit `8ab8c68`). No hand
// translation: each pass is shimmed into the Vulkan-flavoured GLSL
// naga's front end takes, compiled, validated, written back as WGSL
// with the host's vertex stage appended, and re-parsed with naga's
// WGSL front end — as `build/bmw.rs` does for Burn-My-Windows.
//
// The shim per pass:
//
// - the twenty-two `vec4`s the CPU model packs (`p00`…`p21`,
//   `simulation.cpp: pack()`), one binding-0 block with the host's two
//   — the window's rect and the fluid domain's, in buffer pixels —
//   after them: every pass shares one layout, 24 × 16 bytes;
// - each `sampler2D` / `sampler3D` split into a texture and a sampler
//   of its own (textures at bindings 1…, samplers right after), and
//   every `texture(name, …)` rewritten to the split form;
// - the host builtins the package leaves to its runtime:
//   `hypr_sample_source(u_window, uv)` is a sample of the capture, and
//   `hypr_physical_window_uv()` is the fragment's place in the window;
// - the composite pass draws over the overlay and stops at the
//   domain's edge (the package is drawn over the domain's quad).

//! Output: `OUT_DIR/smoke.rs` — the pass table — and one WGSL module
//! per pass, `OUT_DIR/smoke_<pass>.wgsl`.

use std::fmt::Write as _;
use std::path::Path;

use naga::back::wgsl::WriterFlags;
use naga::valid::{Capabilities, ValidationFlags};

/// The passes in the order the package runs them (effect.json).
const PASSES: [(&str, usize); 7] = [
    ("velocity", 1),
    ("divergence", 1),
    ("pressure", 1),
    ("project", 1),
    ("advect", 2),
    ("dye", 2),
    ("smoke", 1),
];

/// The full-screen triangle every pass runs on.
const VERTEX: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
};
@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    var o: VsOut;
    o.pos = vec4<f32>(p[i], 0.0, 1.0);
    return o;
}
"#;

/// A texture the pass samples: GLSL name, whether it is 3D.
#[derive(Debug, Clone)]
struct Texture {
    name: String,
    is_3d: bool,
}

/// One pass, compiled.
struct Compiled {
    name: &'static str,
    targets: usize,
    textures: Vec<Texture>,
    wgsl: String,
}

pub fn build(out_dir: &Path) {
    let mut modules: Vec<Compiled> = Vec::new();
    for (name, targets) in PASSES {
        let path = Path::new("resources/hyprimate/smoke").join(format!("{name}.frag"));
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        println!("cargo:rerun-if-changed={}", path.display());
        let (body, textures) = shim(&src, name);
        let mut glsl = String::new();
        glsl.push_str("#version 450\n");
        glsl.push_str("layout(binding = 0, std140) uniform HxUniforms {\n");
        for i in 0..22 {
            let _ = writeln!(glsl, "  vec4 p{i:02};");
        }
        glsl.push_str("  vec4 hx_rect;\n  vec4 hx_domain;\n};\n");
        for (i, t) in textures.iter().enumerate() {
            let _ = writeln!(glsl, "layout(binding = {}) uniform texture{} {};", 1 + i, if t.is_3d { "3D" } else { "2D" }, t.name);
        }
        for (i, t) in textures.iter().enumerate() {
            let _ = writeln!(glsl, "layout(binding = {}) uniform sampler {}_sampler;", 1 + textures.len() + i, t.name);
        }
        glsl.push_str(
            "vec2 hypr_physical_window_uv() { return (gl_FragCoord.xy - hx_rect.xy) / hx_rect.zw; }\n",
        );
        glsl.push_str(&body);
        if std::env::var_os("HYPREFFECTSD_DUMP_GLSL").is_some() {
            let _ = std::fs::write(format!("/tmp/opencode/smoke_{name}.glsl"), &glsl);
        }

        let module = match naga::front::glsl::Frontend::default()
            .parse(&naga::front::glsl::Options::from(naga::ShaderStage::Fragment), &glsl)
        {
            Ok(m) => m,
            Err(e) => panic!("smoke {name}: {}", e.emit_to_string(&glsl)),
        };
        let mut validator = naga::valid::Validator::new(ValidationFlags::all(), Capabilities::empty());
        let info = match validator.validate(&module) {
            Ok(i) => i,
            Err(e) => panic!("smoke {name}: validation error: {e}"),
        };
        let mut wgsl = match naga::back::wgsl::write_string(&module, &info, WriterFlags::EXPLICIT_TYPES) {
            Ok(w) => w,
            Err(e) => panic!("smoke {name}: wgsl export: {e:?}"),
        };
        wgsl = wgsl.replacen("fn main(", "fn fs(", 1);
        // The fragment entry is `fs`; the vertex stage is the host's.
        wgsl.push_str(VERTEX);
        let re = naga::front::wgsl::parse_str(&wgsl)
            .unwrap_or_else(|e| panic!("smoke {name}: the runtime's parser rejects the emitted WGSL: {e}"));
        validator.validate(&re).unwrap_or_else(|e| panic!("smoke {name}: re-validation: {e}"));
        std::fs::write(out_dir.join(format!("smoke_{name}.wgsl")), &wgsl).expect("write smoke module");
        modules.push(Compiled { name, targets, textures, wgsl });
    }

    // The block: 24 vec4s, naga lays them out at 16-byte strides as
    // std140 does; assert what the host assumes.
    let mut rs = String::new();
    writeln!(rs, "// @generated by build/smoke.rs — do not edit.").unwrap();
    writeln!(rs, "/// One solver pass, compiled from hyprimate's GLSL.").unwrap();
    writeln!(rs, "pub struct Pass {{ pub name: &'static str, pub targets: usize, pub textures: &'static [(&'static str, bool)], pub wgsl: &'static str }}").unwrap();
    writeln!(rs, "/// The passes in the order the package runs them; the last is the composite.").unwrap();
    writeln!(rs, "pub const PASSES: &[Pass] = &[").unwrap();
    for m in &modules {
        let textures = m.textures.iter().map(|t| format!("(\"{}\", {})", t.name, t.is_3d)).collect::<Vec<_>>().join(", ");
        writeln!(rs, "    Pass {{ name: {:?}, targets: {}, textures: &[{}], wgsl: include_str!(concat!(env!(\"OUT_DIR\"), \"/smoke_{}.wgsl\")) }},", m.name, m.targets, textures, m.name).unwrap();
    }
    writeln!(rs, "];").unwrap();
    writeln!(rs, "/// Bytes of the uniform block: 22 model vec4s, the window rect, the domain rect.").unwrap();
    writeln!(rs, "pub const UNIFORM_BYTES: usize = 24 * 16;").unwrap();
    writeln!(rs, "/// Where the host's two vec4s sit in the block.").unwrap();
    writeln!(rs, "pub const HX_RECT: usize = 22 * 16;").unwrap();
    writeln!(rs, "pub const HX_DOMAIN: usize = 23 * 16;").unwrap();
    std::fs::write(out_dir.join("smoke.rs"), rs).expect("write smoke.rs");
}

/// A `uniform` declaration's type and names, with any precision
/// qualifier dropped: `lowp sampler2D a, b` → (`sampler2D`, `a, b`).
fn uniform_parts(decl: &str) -> (String, String) {
    let decl = decl.trim();
    let mut it = decl.splitn(2, ' ');
    let mut ty = it.next().unwrap_or("").to_string();
    let mut names = it.next().unwrap_or("").to_string();
    if matches!(ty.as_str(), "lowp" | "mediump" | "highp") {
        let mut rest = names.splitn(2, ' ');
        ty = rest.next().unwrap_or("").to_string();
        names = rest.next().unwrap_or("").to_string();
    }
    (ty, names)
}

/// Rewrite the pass into naga's GLSL: no precision statements, the
/// samplers collected (and their uses split), the two host builtins
/// defined, and — for the composite — its entry wrapped so the pass
/// stops at the domain's edge.
fn shim(src: &str, name: &str) -> (String, Vec<Texture>) {
    let mut textures: Vec<Texture> = Vec::new();
    // Collect the samplers first: `uniform lowp sampler2D a, b;`.
    for line in src.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("uniform ") else { continue };
        let (ty, names) = uniform_parts(rest.split(';').next().unwrap_or(""));
        if matches!(ty.as_str(), "sampler2D" | "sampler3D") {
            for n in names.split(',') {
                let n = n.trim();
                if !n.is_empty() {
                    textures.push(Texture { name: n.to_string(), is_3d: ty == "sampler3D" });
                }
            }
        }
    }
    assert!(!textures.is_empty(), "smoke {name}: no samplers");
    let mut body = String::new();
    for line in src.lines() {
        let t = line.trim_start();
        if t.starts_with("precision ") {
            continue;
        }
        if let Some(rest) = t.strip_prefix("uniform ") {
            // Samplers are declared by the shim; any other uniform is
            // not something this shim lays out.
            let (ty, _) = uniform_parts(rest.split(';').next().unwrap_or(""));
            assert!(
                matches!(ty.as_str(), "sampler2D" | "sampler3D"),
                "smoke {name}: a plain uniform `{rest}` — the block is p00…p21 plus the host's"
            );
            continue;
        }
        let mut line = line.to_string();
        // naga's front end takes the combined form: the texture and
        // its sampler recombine at every use.
        for t in &textures {
            let kind = if t.is_3d { "sampler3D" } else { "sampler2D" };
            line = line.replace(
                &format!("texture({},", t.name),
                &format!("texture({kind}({}, {}_sampler),", t.name, t.name),
            );
        }
        body.push_str(&line);
        body.push('\n');
    }
    let host = "hypr_sample_source(u_window, ";
    assert!(body.contains(host) || !body.contains("hypr_sample_source"), "smoke {name}: hypr_sample_source moved");
    body = body.replace(host, "texture(sampler2D(u_window, u_window_sampler), ");
    assert!(!body.contains("hypr_sample_source"), "smoke {name}: hypr_sample_source on a texture that is not u_window");
    if name == "smoke" {
        // The package draws the composite over the fluid domain's quad;
        // this host draws it over the whole overlay and stops at the
        // domain's edge.
        assert_eq!(body.matches("void main() {").count(), 1, "smoke: main moved");
        body = body.replacen("void main() {", "void hx_composite() {", 1);
        body.push_str(
            "void main() {\n\
             \x20   vec2 p = gl_FragCoord.xy;\n\
             \x20   if (p.x < hx_domain.x || p.y < hx_domain.y || p.x >= hx_domain.x + hx_domain.z || p.y >= hx_domain.y + hx_domain.w) {\n\
             \x20       frag = vec4(0.0);\n\
             \x20       return;\n\
             \x20   }\n\
             \x20   hx_composite();\n\
             }\n",
        );
    }
    (body, textures)
}
