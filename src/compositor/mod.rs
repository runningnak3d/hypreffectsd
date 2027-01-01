// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! The compositor seam.
//!
//! The engine (overlay, capture, mesh, shaders, timelines, the socket
//! API) knows nothing about Hyprland. Everything a compositor is asked
//! to do for an effect goes through [`Compositor`]: which window is
//! focused and where, closing it and proving it closed, parking it in
//! the silo, handing focus around, keeping the placeholder invisible,
//! and the events it volunteers (view changes, window maps, config
//! reloads) in the daemon's own vocabulary.
//!
//! There is exactly one implementation today ([`hypr::Hyprland`]). The
//! point of the seam is that a second one is an added file, not a
//! rewrite — and that the engine cannot quietly grow a dependency on
//! the first: `nothing_outside_the_adapter_names_the_compositor` fails
//! the build if any other module says `hypr::` or shells out to
//! `hyprctl`.
//!
//! What this does not buy: a compositor that offers no way for an
//! outside process to learn window geometry or close by address gives
//! the effects nothing to close. Each action declares the
//! [Capabilities] it needs in `capabilities()`, and a compositor
//! without them refuses the action instead of faking it.

pub(crate) mod hypr;

use std::os::unix::net::UnixStream;

use crate::api::Rect;

/// A mapped window, as far as the effects care.
#[derive(Debug, Clone)]
pub struct WindowInfo {
    /// The compositor's handle for it — opaque to the engine.
    pub address: String,
    /// Workspace name as the compositor reports it (`"6"`,
    /// `"special:storm"`…).
    pub workspace: String,
    /// Read by the float/unfloat actions when they land; kept so an
    /// adapter cannot quietly drop it meanwhile.
    #[allow(dead_code)]
    pub floating: bool,
    pub rect: Rect,
    pub class: String,
    pub title: String,
}

/// The output the user is looking at.
#[derive(Debug, Clone)]
pub struct OutputInfo {
    pub name: String,
    /// Geometry in the compositor's global layout.
    pub rect: Rect,
}

/// What the compositor volunteers, in the daemon's vocabulary. The
/// adapter translates its own event stream into these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The user is now looking at this workspace.
    ViewChanged { workspace: String },
    /// A window mapped on this workspace (a resident placeholder must
    /// yield its tile).
    WindowOpened { workspace: String },
    /// The workspace went away.
    WorkspaceGone { workspace: String },
    /// The compositor reloaded its configuration; anything registered
    /// only at runtime (the placeholder's chrome rule) is gone.
    ConfigReloaded,
    /// A window changed between tiled and floating — on Hyprland, the
    /// first thing that happens when a tiled window is grabbed.
    FloatingChanged { address: String },
}

/// What a compositor can do for the effects. An action names the flags
/// it needs; the daemon refuses an action the current compositor cannot
/// back, rather than half-running it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Capabilities {
    /// Window rules registered at runtime, re-asserted after reloads —
    /// what keeps the tile-holding placeholder invisible.
    pub placeholder_rules: bool,
    /// Windows listed with addresses, classes and geometry.
    pub window_geometry: bool,
    /// Close a window by address and confirm it is gone.
    pub close_by_address: bool,
    /// Move a window to another workspace without following it (the silo).
    pub park_window: bool,
    /// Hand focus to a neighbour in a direction (the close chain's
    /// verified refocus).
    pub directional_focus: bool,
    /// A view-change / window-map / reload event stream.
    pub events: bool,
    /// Hide a window in place and give it back exactly as it was — the
    /// primitive every morph action stands on.
    pub hide_window: bool,
    /// float/unfloat and tile swaps by address.
    pub morph_actions: bool,
}

pub trait Compositor {
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities;

    // -- queries ----------------------------------------------------------
    fn focused_window(&self) -> Result<WindowInfo, String>;
    fn window_by_address(&self, address: &str) -> Result<WindowInfo, String>;
    /// The focused window, for callers that ask every frame (a drag
    /// following the hand). Cheap by construction: no process spawned.
    fn poll_focused_window(&self) -> Result<Option<WindowInfo>, String>;
    /// Layer surfaces above the windows that are bars: thin strips
    /// across `output` (a panel, a dock bar), in global logical pixels.
    /// A capture of a window under one of them holds the bar's pixels,
    /// so the caller fills the strip from the window's own rows and
    /// keeps its sheet from covering the bar.
    fn bars(&self, output: &Rect) -> Result<Vec<Rect>, String>;
    /// Where the window is mapped right now (`None` = not mapped).
    fn window_workspace(&self, address: &str) -> Option<String>;
    fn view_workspace(&self) -> Result<String, String>;
    /// Does any *real* window still live on this workspace? Placeholders
    /// do not count.
    fn workspace_has_real_windows(&self, ws: &str) -> bool;
    /// The newest mapped window of `class` (placeholder discovery).
    fn newest_window_by_class(&self, class: &str) -> Option<WindowInfo>;
    fn focused_output(&self) -> Option<OutputInfo>;
    /// Where the pointer is, in the compositor's global logical
    /// coordinates, if it will say.
    fn pointer(&self) -> Option<[f32; 2]>;
    /// The workspaces of the focused output, in the compositor's own
    /// order (by id): the faces of the cube.
    fn workspace_ring(&self) -> Result<Vec<(i64, String)>, String>;
    /// The colour the compositor paints under everything — before any
    /// wallpaper or layer: what a workspace rotation shows where no
    /// wall covers, and the wall itself where nothing else is known.
    /// RGBA 0..1; `None` when it will not say.
    fn background_color(&self) -> Option<[f32; 4]>;

    /// Every mapped window on the workspace, in the compositor's own
    /// order. For finding the window under a point of one of the
    /// cube's faces.
    fn windows_on_workspace(&self, ws: &str) -> Result<Vec<WindowInfo>, String>;

    // -- actions ----------------------------------------------------------
    /// Close the window at `address` — that window, whatever is
    /// focused. The caller confirms it against a fresh query: the
    /// compositor may answer `ok` and do nothing.
    fn close_window(&self, address: &str) -> Result<(), String>;
    fn focus_workspace(&self, ws: &str) -> Result<(), String>;
    /// `up` / `down` / `left` / `right`.
    fn focus_direction(&self, dir: &str) -> Result<(), String>;
    /// Move a window to `workspace`. The close chain's silo teleport
    /// and the unhide were built and verified on what the Hyprland
    /// adapter does here — see its note — and depend on it; new callers
    /// that mean "this window, and the view stays" want
    /// [`move_window_silent`](Self::move_window_silent).
    fn move_window(&self, address: &str, workspace: &str) -> Result<(), String>;
    /// Move the window at `address` — that one, whatever is active — to
    /// `workspace`, with the view staying where it is.
    fn move_window_silent(&self, address: &str, workspace: &str) -> Result<(), String>;
    /// Move the window at `address` by `dx`/`dy` logical pixels.
    fn nudge_window(&self, address: &str, dx: i32, dy: i32) -> Result<(), String>;
    /// Register every rule the daemon needs at runtime — the
    /// placeholder's invisibility, the hidden-window rule — and keep
    /// them registered after the compositor wipes runtime state.
    fn register_runtime_rules(&self) -> Result<(), String>;

    // -- morph actions ----------------------------------------------------
    /// Hide `address` without touching its geometry. Reversible by
    /// [`Compositor::reveal_window`] *by construction*: the window is
    /// given a tag that a rule of ours matches, and losing the tag
    /// gives it back exactly the properties its other rules say —
    /// never a value the daemon guessed.
    fn hide_window(&self, address: &str) -> Result<(), String>;
    fn reveal_window(&self, address: &str) -> Result<(), String>;
    /// Reveal every window this daemon ever hid. The failsafe: run at
    /// startup, on shutdown, and whenever a hide outlives its action.
    /// Returns how many it found.
    fn reveal_all_hidden(&self) -> usize;
    /// Toggle the window's floating state. Its geometry settles
    /// afterwards; the caller polls for that.
    fn toggle_float(&self, address: &str) -> Result<(), String>;
    /// The window a swap in `direction` acts on: the nearest one by
    /// position, so it means the same thing for floating windows as
    /// for tiled ones — and a caller can capture it first.
    fn swap_neighbour(&self, address: &str, direction: &str) -> Result<WindowInfo, String>;
    /// Swap two windows — both by address, whichever is focused.
    fn swap_windows(&self, a: &str, b: &str) -> Result<(), String>;

    // -- events -----------------------------------------------------------
    /// A non-blocking stream of `line`-delimited events, or `Err` if the
    /// compositor has none (`Capabilities::events` is false then).
    fn event_stream(&self) -> Result<UnixStream, String>;
    /// One line from the stream, as an [`Event`]. `None` for anything
    /// the daemon does not care about.
    fn decode_event(&self, line: &str) -> Option<Event>;
}

/// The window nearest to `target` in `direction`, among `others`:
/// its centre must be on that side of the target's, and mostly so — a
/// window to the right and a little below beats one far below. For a
/// tiled layout this is the tiling neighbour.
pub fn neighbour<'a>(
    target: &WindowInfo,
    others: impl IntoIterator<Item = &'a WindowInfo>,
    direction: &str,
) -> Option<&'a WindowInfo> {
    let (dx, dy) = match direction {
        "left" => (-1.0, 0.0),
        "right" => (1.0, 0.0),
        "up" => (0.0, -1.0),
        "down" => (0.0, 1.0),
        _ => return None,
    };
    let centre = |r: &Rect| (r.x as f64 + r.w as f64 / 2.0, r.y as f64 + r.h as f64 / 2.0);
    let (tx, ty) = centre(&target.rect);
    let mut best: Option<(&WindowInfo, f64)> = None;
    for w in others {
        if w.workspace != target.workspace || w.address == target.address {
            continue;
        }
        let (wx, wy) = centre(&w.rect);
        let along = (wx - tx) * dx + (wy - ty) * dy;
        if along <= 0.0 {
            continue;
        }
        let across = (wx - tx).abs() * dy.abs() + (wy - ty).abs() * dx.abs();
        let score = along + 2.0 * across;
        if best.is_none_or(|(_, s)| score < s) {
            best = Some((w, score));
        }
    }
    best.map(|(w, _)| w)
}

/// Poll until `address` is where a flow needs it: `want = None` waits
/// for it to be unmapped (a close); `Some(ws)` waits for it to land on
/// that workspace (the silo). The compositor needs a beat to process a
/// dispatch, and its close fade keeps a window mapped briefly — give
/// both room (10 × 20 ms). Blocking here is safe: the caller has just
/// presented a pixel-identical sheet over the window, so any frames
/// missed while blocking are invisible.
pub(crate) fn wait_for_window(
    compositor: &dyn Compositor,
    address: &str,
    want: Option<&str>,
) -> bool {
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        if compositor.window_workspace(address).as_deref() == want {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    /// The engine cannot reach past the seam. Every module outside this
    /// directory is checked for the adapter's path and for a direct
    /// `hyprctl` invocation — the two ways the dependency crept in
    /// before the seam existed.
    #[test]
    fn nothing_outside_the_adapter_names_the_compositor() {
        let engine: &[(&str, &str)] = &[
            ("wayland.rs", include_str!("../wayland.rs")),
            ("api.rs", include_str!("../api.rs")),
            ("gpu.rs", include_str!("../gpu.rs")),
            ("main.rs", include_str!("../main.rs")),
            ("ghost.rs", include_str!("../ghost.rs")),
            ("debugrender.rs", include_str!("../debugrender.rs")),
            ("anim/mod.rs", include_str!("../anim/mod.rs")),
            ("anim/tornado.rs", include_str!("../anim/tornado.rs")),
            ("anim/cloth.rs", include_str!("../anim/cloth.rs")),
            ("anim/flash.rs", include_str!("../anim/flash.rs")),
            ("anim/ghost.rs", include_str!("../anim/ghost.rs")),
            ("anim/pool.rs", include_str!("../anim/pool.rs")),
            ("anim/effect.rs", include_str!("../anim/effect.rs")),
            ("anim/morph.rs", include_str!("../anim/morph.rs")),
            ("anim/bmw_defaults.rs", include_str!("../anim/bmw_defaults.rs")),
            ("anim/bmw_textures.rs", include_str!("../anim/bmw_textures.rs")),
            ("bmw.rs", include_str!("../bmw.rs")),
            ("config.rs", include_str!("../config.rs")),
        ];
        for (file, src) in engine {
            // main.rs is the composition root: it names the adapter once,
            // to construct it, and that is the whole of what it may know.
            if *file != "main.rs" {
                assert!(
                    !src.contains("hypr::") && !src.contains("compositor::hypr"),
                    "{file} reaches past the Compositor trait"
                );
            }
            assert!(
                !src.contains("\"hyprctl\""),
                "{file} shells out to hyprctl instead of asking the compositor"
            );
        }
        // main.rs is the composition root: the adapter's name appears
        // only in its `adapter()` constructor, nowhere else.
        let root = include_str!("../main.rs");
        let named: Vec<&str> = root.lines().filter(|l| l.contains("compositor::hypr")).collect();
        assert_eq!(named.len(), 2, "main.rs names the adapter only in fn adapter()");
        assert!(named.iter().all(|l| l.contains("Hyprland")), "and only as its type");
        assert_eq!(root.matches("fn adapter()").count(), 1);
    }
}

#[cfg(test)]
mod neighbour_tests {
    use super::*;

    fn w(address: &str, x: i32, y: i32, wd: u32, ht: u32) -> WindowInfo {
        WindowInfo {
            address: address.into(),
            workspace: "4".into(),
            floating: true,
            rect: Rect { x, y, w: wd, h: ht },
            class: "kitty".into(),
            title: "kitty".into(),
        }
    }

    /// Brian's first live `swap right`: two floating kitties side by
    /// side, the compositor's own direction swap knew no neighbour.
    #[test]
    fn right_is_the_window_to_the_right_however_the_windows_float() {
        let a = w("0xa", 154, 50, 941, 1116);
        let b = w("0xb", 899, 48, 950, 1120);
        assert_eq!(neighbour(&a, [&b], "right").map(|w| w.address.as_str()), Some("0xb"));
        assert_eq!(neighbour(&b, [&a], "left").map(|w| w.address.as_str()), Some("0xa"));
        assert!(neighbour(&a, [&b], "left").is_none());
        assert!(neighbour(&b, [&a], "up").is_none());
    }

    /// Mostly-right beats right-and-far-below.
    #[test]
    fn the_nearest_in_that_direction_wins() {
        let a = w("0xa", 0, 0, 400, 400);
        let below = w("0xbelow", 500, 3000, 400, 400);
        let beside = w("0xbeside", 600, 60, 400, 400);
        let all = [&below, &beside];
        assert_eq!(neighbour(&a, all, "right").map(|w| w.address.as_str()), Some("0xbeside"));
        // Below is not "right" at all once it is far enough off-axis? It
        // still is to the right — just a worse match; the nearest wins.
        assert_eq!(neighbour(&a, [&below], "right").map(|w| w.address.as_str()), Some("0xbelow"));
    }

    /// Windows on another workspace do not count.
    #[test]
    fn another_workspace_is_not_a_neighbour() {
        let mut a = w("0xa", 0, 0, 400, 400);
        let mut b = w("0xb", 500, 0, 400, 400);
        b.workspace = "9".into();
        assert!(neighbour(&a, [&b], "right").is_none());
        a.workspace = "9".into();
        assert!(neighbour(&a, [&b], "right").is_some());
    }
}
