// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: Apache-2.0
//
// Build-time port of hyprimate's workspace rotation
// (`resources/hyprimate/rotation.frag`, Apache-2.0; see the README
// there). No hand translation of the fragment stage: the GLSL is
// shimmed into the form naga's front end takes, compiled, validated,
// written back as WGSL — and the vertex stage, eight lines of
// arithmetic in hyprimate's `rotation.vert`, is appended in WGSL,
// reading the same uniform block.
//
//! Output: `OUT_DIR/rotation.wgsl`, included by `src/gpu.rs`.

use std::path::Path;

use naga::back::wgsl::WriterFlags;
use naga::valid::{Capabilities, ValidationFlags};

/// The uniform block, three vec4s: the screen and the travel in the
/// first, the gap's style, blur and the wallpaper flag in the second,
/// the gap's colour in the third.
const DEFS: &str = r#"
layout(binding = 0, std140) uniform HxUniforms {
    vec4 hx_a;
    vec4 hx_b;
    vec4 hx_c;
};
#define hypr_target_size hx_a.xy
#define hypr_direction hx_a.z
#define hypr_progress hx_a.w
#define gap_fill_style int(hx_b.x)
#define gap_fill_blur hx_b.y
#define hypr_workspace_same_wallpaper (hx_b.z > 0.5)
#define gap_fill_color hx_c
layout(binding = 1) uniform texture2D sourceImage;
layout(binding = 2) uniform texture2D destinationImage;
layout(binding = 3) uniform texture2D sourceWall;
layout(binding = 4) uniform texture2D destinationWall;
layout(binding = 5) uniform sampler sourceImage_sampler;
layout(binding = 6) uniform sampler destinationImage_sampler;
layout(binding = 7) uniform sampler sourceWall_sampler;
layout(binding = 8) uniform sampler destinationWall_sampler;
"#;

/// The vertex stage, after `rotation.vert`: the full-screen triangle
/// with `hypr_uv`, and the two angles the fragment stage inverts —
/// with one turn. GL's clip space (wgpu's too) is y-up: hyprimate's
/// `p * 2.0 - 1.0` puts `hypr_uv.y = 0` at the bottom of its FBO, and
/// Hyprland's blit turns the picture over on the way to the screen.
/// This daemon draws straight to the swapchain from y-down capture
/// textures, so the turn is done here: the top-left-origin picture the
/// geometry describes (a prism whose axis is below the screen), upright.
/// `{block}` is the uniform block's instance name in the emitted WGSL.
const VERTEX: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) rotation_source_cos_sin: vec2<f32>,
    @location(1) @interpolate(flat) rotation_destination_cos_sin: vec2<f32>,
    @location(2) hypr_uv: vec2<f32>,
};
@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    var p = array<vec2<f32>, 3>(vec2<f32>(0.0, 0.0), vec2<f32>(2.0, 0.0), vec2<f32>(0.0, 2.0));
    let hx_a = {block}.hx_a;
    let width = hx_a.x;
    let radius = 2.0 * width;
    let step = 2.0 * atan(width / (2.0 * radius));
    let sign_direction = select(1.0, -1.0, hx_a.z < 0.0);
    let source_angle = -sign_direction * step * hx_a.w;
    let destination_angle = sign_direction * step * (1.0 - hx_a.w);
    var o: VsOut;
    let ndc = vec2<f32>(p[i].x * 2.0 - 1.0, 1.0 - p[i].y * 2.0);
    o.pos = vec4<f32>(ndc, 0.0, 1.0);
    o.hypr_uv = p[i];
    o.rotation_source_cos_sin = vec2<f32>(cos(source_angle), sin(source_angle));
    o.rotation_destination_cos_sin = vec2<f32>(cos(destination_angle), sin(destination_angle));
    return o;
}
"#;

pub fn build(out_dir: &Path) {
    let path = Path::new("resources/hyprimate/rotation.frag");
    println!("cargo:rerun-if-changed={}", path.display());
    let src = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));

    // Cut the live-layer composition: it samples three layer captures
    // per side that this daemon does not take. Every cut is anchored to
    // exact text, so a change upstream fails the build rather than
    // slipping by.
    let mut body = src;
    let cut = |s: &mut String, start: &str, end: &str| {
        let a = s.find(start).unwrap_or_else(|| panic!("rotation.frag: `{start}` moved"));
        let b = s.find(end).unwrap_or_else(|| panic!("rotation.frag: `{end}` moved"));
        assert!(b > a, "rotation.frag: {start} after {end}");
        s.replace_range(a..b, "");
    };
    // The live-layer composition: `coverage_at` … `scene_coverage` …
    // `still_scene` end just before `vec3 scene_rgb`, `compose_still`
    // just before `vec3 content_rgb`. It reads three layer captures a
    // side (`sourceBottom`, `sourceWindows`, the shell) that a client
    // outside the compositor cannot take. Where a background layer
    // covers the screen — Omarchy's owed draws the wallpaper there —
    // coverage is 1 everywhere and `still_scene` is the scene itself,
    // so the walls keep hyprimate's other branch. The gap's
    // `still_gap()`, the outgoing background standing still, reads the
    // wall alone and stays.
    cut(&mut body, "float coverage_at(", "vec3 scene_rgb(");
    cut(&mut body, "vec4 compose_still(", "vec3 content_rgb(");
    let style3_a = "        if (gap_fill_style == 3) {\n            color = compose_still(local, p, use_b);\n        } else {\n            color = vec4(content_rgb(local, use_b), 1.0);\n        }\n";
    assert!(body.contains(style3_a), "rotation.frag: the style-3 branch in the walls moved");
    body = body.replacen(style3_a, "        color = vec4(content_rgb(local, use_b), 1.0);\n", 1);

    // The inputs: the varyings (given locations) and the uniforms (the block above).
    for (old, new) in [
        (
            "flat in vec2 rotation_source_cos_sin;",
            "layout(location = 0) flat in vec2 rotation_source_cos_sin;",
        ),
        (
            "flat in vec2 rotation_destination_cos_sin;",
            "layout(location = 1) flat in vec2 rotation_destination_cos_sin;",
        ),
        (
            "layout(location = 0) out vec4 color;",
            "layout(location = 2) in vec2 hypr_uv;\nlayout(location = 0) out vec4 color;",
        ),
    ] {
        assert!(body.contains(old), "rotation.frag: `{old}` moved");
        body = body.replacen(old, new, 1);
    }
    // naga's front end neither needs nor takes precision statements
    // nor precision qualifiers on parameters.
    body = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("precision "))
        .map(|l| l.replace("highp sampler2D", "sampler2D"))
        .collect::<Vec<_>>()
        .join("\n");
    // naga's front end has no opaque-typed parameters: a function that
    // took a combined sampler takes the texture and its sampler, and
    // recombines them at the use.
    for (old, new) in [
        ("vec4 wall(sampler2D image, vec2 p, float radius) {", "vec4 wall(texture2D image, sampler image_sampler, vec2 p, float radius) {"),
        (
            "    if (radius <= 0.0) return textureLod(image, q, 0.0);",
            "    if (radius <= 0.0) return textureLod(sampler2D(image, image_sampler), q, 0.0);",
        ),
        ("    vec4 sum = textureLod(image, q, 0.0) * 4.0;", "    vec4 sum = textureLod(sampler2D(image, image_sampler), q, 0.0) * 4.0;"),
        ("            sum += textureLod(image, clamp(q + offset, vec2(0.0), vec2(1.0)), 0.0);", "            sum += textureLod(sampler2D(image, image_sampler), clamp(q + offset, vec2(0.0), vec2(1.0)), 0.0);"),
        ("vec3 scene_rgb(sampler2D image, vec2 local) {", "vec3 scene_rgb(texture2D image, sampler image_sampler, vec2 local) {"),
        ("    return textureLod(image, uv(local), 0.0).rgb;", "    return textureLod(sampler2D(image, image_sampler), uv(local), 0.0).rgb;"),
        ("    if (use_b) return scene_rgb(destinationImage, local);", "    if (use_b) return scene_rgb(destinationImage, destinationImage_sampler, local);"),
        ("    return scene_rgb(sourceImage, local);", "    return scene_rgb(sourceImage, sourceImage_sampler, local);"),
        // `still_wall` comes after `scene_rgb` and repeats its line.
        ("vec3 still_wall(sampler2D image, vec2 p) {", "vec3 still_wall(texture2D image, sampler image_sampler, vec2 p) {"),
        ("    return textureLod(image, uv(p), 0.0).rgb;", "    return textureLod(sampler2D(image, image_sampler), uv(p), 0.0).rgb;"),
        (
            "vec4 still_gap() {\n    return vec4(still_wall(sourceWall, hypr_uv * hypr_target_size), 1.0);",
            "vec4 still_gap() {\n    return vec4(still_wall(sourceWall, sourceWall_sampler, hypr_uv * hypr_target_size), 1.0);",
        ),
        ("        color = vec4(mix(wall(sourceWall, expanded_a, gap_fill_blur * fade_a).rgb,", "        color = vec4(mix(wall(sourceWall, sourceWall_sampler, expanded_a, gap_fill_blur * fade_a).rgb,"),
        ("                         wall(destinationWall, expanded_b, gap_fill_blur * fade_b).rgb, mix_amount), 1.0);", "                         wall(destinationWall, destinationWall_sampler, expanded_b, gap_fill_blur * fade_b).rgb, mix_amount), 1.0);"),
    ] {
        assert!(body.contains(old), "rotation.frag: `{old}` moved");
        body = body.replacen(old, new, 1);
    }
    // naga's front end takes the combined sampler form.
    for name in ["sourceImage", "destinationImage", "sourceWall", "destinationWall"] {
        body = body
            .lines()
            .map(|l| {
                if l.contains("sampler2D(") {
                    l.to_string()
                } else {
                    l.replace(&format!("textureLod({name},"), &format!("textureLod(sampler2D({name}, {name}_sampler),"))
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
    }

    let glsl = format!("#version 450\n{DEFS}\n{body}");
    if std::env::var_os("HYPREFFECTSD_DUMP_GLSL").is_some() {
        let _ = std::fs::write("/tmp/opencode/rotation.glsl", &glsl);
    }
    let module = match naga::front::glsl::Frontend::default()
        .parse(&naga::front::glsl::Options::from(naga::ShaderStage::Fragment), &glsl)
    {
        Ok(m) => m,
        Err(e) => panic!("rotation: {}", e.emit_to_string(&glsl)),
    };
    let mut validator = naga::valid::Validator::new(ValidationFlags::all(), Capabilities::empty());
    let info = validator.validate(&module).unwrap_or_else(|e| panic!("rotation: validation error: {e}"));
    let mut wgsl = naga::back::wgsl::write_string(&module, &info, WriterFlags::EXPLICIT_TYPES)
        .unwrap_or_else(|e| panic!("rotation: wgsl export: {e:?}"));
    wgsl = wgsl.replacen("fn main(", "fn fs(", 1);
    // The block instance's name is naga's to invent; the vertex stage
    // reads the same block, so find it rather than assume it.
    let block = wgsl
        .match_indices("var<uniform> ")
        .next()
        .map(|(i, _)| wgsl[i + "var<uniform> ".len()..].split(':').next().unwrap_or("").trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| panic!("rotation: no uniform block instance in the emitted WGSL"));
    wgsl.push_str(&VERTEX.replace("{block}", &block));
    let re = naga::front::wgsl::parse_str(&wgsl)
        .unwrap_or_else(|e| panic!("rotation: the runtime's parser rejects the emitted WGSL: {e}"));
    validator.validate(&re).unwrap_or_else(|e| panic!("rotation: re-validation: {e}"));
    std::fs::write(out_dir.join("rotation.wgsl"), &wgsl).expect("write rotation module");
}
