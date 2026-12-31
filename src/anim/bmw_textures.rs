// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The images Burn-My-Windows' effects sample besides the window — a
//! font atlas, a brush, a claw map… — embedded from
//! `resources/bmw/img/` (upstream's `resources/img/`, GPL-3.0-or-later
//! © Simon Schneegans, see `resources/bmw/README.md`). Decoded once per
//! effect on first use.

/// Effect → PNG bytes. One image per effect; the effects pick variety
/// out of a single atlas.
pub static IMAGES: &[(&str, &[u8])] = &[
    ("broken-glass", include_bytes!("../../resources/bmw/img/shards.png")),
    ("matrix", include_bytes!("../../resources/bmw/img/matrixFont.png")),
    ("paint-brush", include_bytes!("../../resources/bmw/img/brush.png")),
    ("snap", include_bytes!("../../resources/bmw/img/dust.png")),
    ("trex", include_bytes!("../../resources/bmw/img/claws.png")),
];

pub fn png(nick: &str) -> Option<&'static [u8]> {
    IMAGES.iter().find(|(n, _)| *n == nick).map(|(_, b)| *b)
}


/// Decode an effect's image to RGBA8 rows, top row first — the same
/// orientation as the window capture.
/// RGBA8 rows, top row first, and the size.
pub type Decoded = (Vec<u8>, [u32; 2]);

pub fn decode(nick: &str) -> Option<Result<Decoded, String>> {
    let bytes = png(nick)?;
    Some(
        image::load_from_memory(bytes)
            .map(|img| {
                let rgba = img.to_rgba8();
                let size = [rgba.width(), rgba.height()];
                (rgba.into_raw(), size)
            })
            .map_err(|e| format!("{nick}: image decode: {e}")),
    )
}
