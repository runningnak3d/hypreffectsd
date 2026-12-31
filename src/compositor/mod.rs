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

    // -- actions ----------------------------------------------------------
    fn close_window(&self, address: &str) -> Result<(), String>;
    fn focus_workspace(&self, ws: &str) -> Result<(), String>;
    /// `up` / `down` / `left` / `right`.
    fn focus_direction(&self, dir: &str) -> Result<(), String>;
    fn move_window(&self, address: &str, workspace: &str) -> Result<(), String>;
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
    /// Swap the window with its neighbour in `direction`.
    fn swap_window(&self, address: &str, direction: &str) -> Result<(), String>;

    // -- events -----------------------------------------------------------
    /// A non-blocking stream of `line`-delimited events, or `Err` if the
    /// compositor has none (`Capabilities::events` is false then).
    fn event_stream(&self) -> Result<UnixStream, String>;
    /// One line from the stream, as an [`Event`]. `None` for anything
    /// the daemon does not care about.
    fn decode_event(&self, line: &str) -> Option<Event>;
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
