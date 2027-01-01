// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Build-time shader gate: every WGSL file in shaders/ is parsed and
//! validated with the same naga the runtime uses. A bad shader fails
//! the BUILD — include_str! alone would happily embed it and the
//! daemon would only die (or render nothing) when the pipeline is
//! created at runtime.

#[path = "build/bmw.rs"]
mod bmw;
#[path = "build/smoke.rs"]
mod smoke;
#[path = "build/rotation.rs"]
mod rotation;

fn main() {
    // The Burn-My-Windows port: OUT_DIR/bmw.rs + one WGSL module per
    // effect, compiled from the vendored GLSL (see build/bmw.rs).
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    bmw::build(&out_dir);
    smoke::build(&out_dir);
    rotation::build(&out_dir);

    println!("cargo:rerun-if-changed=shaders");

    let dir = std::path::Path::new("shaders");
    let entries = std::fs::read_dir(dir).expect("missing shaders/ directory");
    let mut checked = 0;
    for entry in entries {
        let path = entry.expect("shader dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("wgsl") {
            continue;
        }
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        let module = naga::front::wgsl::parse_str(&source).unwrap_or_else(|e| {
            panic!("{} parse error: {}", path.display(), e.emit_to_string(&source))
        });
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        );
        validator
            .validate(&module)
            .unwrap_or_else(|e| panic!("{} validation error: {e}", path.display()));
        println!("cargo:rerun-if-changed={}", path.display());
        checked += 1;
    }
    if checked == 0 {
        panic!("no .wgsl shaders found in shaders/");
    }
}
