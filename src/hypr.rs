// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Hyprland integration — the exact `hyprctl eval` invocations verified
//! live on Hyprland 0.57 (the Lua bridge: `hl.dispatch(hl.dsp...)`).
//!
//! Verified by side effect on this machine:
//! - `hl.dsp.window.move({ address, workspace })` — silent teleport,
//!   works for focused and non-focused windows, special workspaces
//!   named `special:<name>` included. UNRELIABLE: the bridge answers
//!   `ok` even when it drops the dispatch — callers MUST verify the
//!   window actually moved (`window_workspace`) and retry.
//! - `hl.dsp.window.close({ address })` — kill by address (defaults to
//!   the focused window if the table has no known key — always pass an
//!   address). Observed reliable, but verify anyway.
//! - `hl.dsp.focus({ workspace })` — focus a workspace
//!
//! Note: `hl.dsp` exposes only a curated set (no plain dispatch names);
//! `hyprctl eval` prints `ok` on success and swallows return values.
//! Other address-targeted bridge calls (`window.set_prop`,
//! `window.fullscreen_state`, `exec_cmd`) are INERT on this build —
//! `ok` with no effect. Do not build on them.

use std::process::Command;

use serde_json::Value;

use crate::ghost::GHOST_APP_ID;
use crate::api::Rect;

/// A mapped window, as far as the storm cares.
#[derive(Debug, Clone)]
pub struct WindowInfo {
    pub address: String,
    /// Workspace name as Hyprland reports it (`"6"`, `"special:storm"`…).
    pub workspace: String,
    #[allow(dead_code)] // used by M4 restore-fidelity
    pub floating: bool,
    pub rect: Rect,
    pub class: String,
}

fn hyprctl(args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("hyprctl")
        .args(args)
        .output()
        .map_err(|e| format!("hyprctl spawn failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "hyprctl {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

fn eval(lua: &str) -> Result<(), String> {
    hyprctl(&["eval", lua]).map(|_| ())
}

fn parse_window(v: &Value) -> Option<WindowInfo> {
    let mapped = v.get("mapped").and_then(|m| m.as_bool())?;
    if !mapped {
        return None;
    }
    let at = v.get("at")?.as_array()?;
    let size = v.get("size")?.as_array()?;
    let x = at.first()?.as_i64()? as i32;
    let y = at.get(1)?.as_i64()? as i32;
    let w = size.first()?.as_u64()? as u32;
    let h = size.get(1)?.as_u64()? as u32;
    if w == 0 || h == 0 {
        return None;
    }
    Some(WindowInfo {
        address: v.get("address")?.as_str()?.to_string(),
        workspace: v.get("workspace")?.get("name")?.as_str()?.to_string(),
        floating: v.get("floating").and_then(|f| f.as_bool()).unwrap_or(false),
        rect: Rect { x, y, w, h },
        class: v.get("class").and_then(|c| c.as_str()).unwrap_or("").to_string(),
    })
}

/// The focused mapped window.
pub fn focused_window() -> Result<WindowInfo, String> {
    let out = hyprctl(&["activewindow", "-j"])?;
    let v: Value = serde_json::from_slice(&out)
        .map_err(|e| format!("hyprctl activewindow unparsable: {e}"))?;
    parse_window(&v).ok_or_else(|| "no focused window".into())
}

/// A window by address (hex string with 0x prefix).
pub fn window_by_address(address: &str) -> Result<WindowInfo, String> {
    let out = hyprctl(&["clients", "-j"])?;
    let v: Value = serde_json::from_slice(&out)
        .map_err(|e| format!("hyprctl clients unparsable: {e}"))?;
    v.as_array()
        .and_then(|list| {
            list.iter()
                .find(|w| w.get("address").and_then(|a| a.as_str()) == Some(address))
        })
        .and_then(parse_window)
        .ok_or_else(|| format!("window {address} not found"))
}

/// Silently teleport a window to a workspace (`"special:storm"`…).
pub fn move_window(address: &str, workspace: &str) -> Result<(), String> {
    // Addresses are `0x` + hex — safe to inline into the Lua chunk.
    // `silent` keeps the view on the current workspace: without it the
    // compositor switches to the target workspace (a lone siloed window
    // reads as "the window went fullscreen").
    eval(&format!(
        "hl.dispatch(hl.dsp.window.move({{ address = '{}', workspace = '{}', silent = true }}))",
        address, workspace
    ))
}

/// Where the window is mapped right now (`None` = not mapped). This is
/// the verification half of every hide: the 0.57 Lua bridge answers
/// `ok` even when it silently drops the dispatch (observed for
/// `window.move` in particular), so a hide is never trusted on its
/// return value — it is confirmed against a fresh `clients` query.
pub fn window_workspace(address: &str) -> Option<String> {
    window_by_address(address).ok().map(|w| w.workspace)
}

/// Hyprland's event socket — `workspace>>NAME` lines announce view
/// changes (the basis for keeping the overlay scoped to the storm's
/// workspace).
pub fn event_socket_path() -> Result<std::path::PathBuf, String> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .map_err(|_| "HYPRLAND_INSTANCE_SIGNATURE not set".to_string())?;
    let runtime =
        std::env::var("XDG_RUNTIME_DIR").map_err(|_| "XDG_RUNTIME_DIR not set".to_string())?;
    Ok(std::path::PathBuf::from(runtime)
        .join("hypr")
        .join(sig)
        .join(".socket2.sock"))
}

/// The workspace the user is looking at right now.
pub fn view_workspace() -> Result<String, String> {
    let out = hyprctl(&["activeworkspace", "-j"])?;
    let v: Value = serde_json::from_slice(&out)
        .map_err(|e| format!("hyprctl activeworkspace unparsable: {e}"))?;
    Ok(v.get("name")
        .and_then(|n| n.as_str())
        .unwrap_or_default()
        .to_string())
}

/// Does any *real* window still live on this workspace? (A workspace
/// that just emptied auto-switches the view — the overlay keeps
/// playing through that specific switch, so emptiness is load-bearing.
/// Ghost placeholders do NOT count: when only the ghost remains, the
/// workspace is effectively empty.) Fails open: keep drawing when
/// unsure.
pub fn workspace_has_windows(ws: &str) -> bool {
    let Ok(out) = hyprctl(&["clients", "-j"]) else { return true };
    let Ok(v) = serde_json::from_slice::<Value>(&out) else { return true };
    v.as_array()
        .map(|list| {
            list.iter()
                .any(|w| {
                    let on_ws = w
                        .get("workspace")
                        .and_then(|wk| wk.get("name"))
                        .and_then(|n| n.as_str())
                        == Some(ws);
                    let is_ghost = w.get("class").and_then(|c| c.as_str()) == Some(GHOST_APP_ID);
                    on_ws && !is_ghost
                })
        })
        .unwrap_or(true) // fail open: keep drawing when unsure
}

/// Close (kill) a window by address.
pub fn close_window(address: &str) -> Result<(), String> {
    eval(&format!(
        "hl.dispatch(hl.dsp.window.close({{ address = '{}' }}))",
        address
    ))
}

/// Focus a workspace (the view follows; a real window gets keyboard).
pub fn focus_workspace(ws: &str) -> Result<(), String> {
    eval(&format!(
        "hl.dispatch(hl.dsp.focus({{ workspace = '{}' }}))",
        ws
    ))
}

/// Focus the neighboring window in a direction (`up/down/left/right`).
pub fn focus_direction(dir: &str) -> Result<(), String> {
    eval(&format!(
        "hl.dispatch(hl.dsp.focus({{ direction = '{}' }}))",
        dir
    ))
}

/// Register the chrome-kill window rule for the ghost placeholder
/// class: no blur, no shadow, no border, no rounding — the resident
/// ghost must be completely invisible.
///
/// The rule lives ONLY at runtime, and Hyprland wipes every runtime
/// rule on config reload (`CConfigManager::reload()` clears the rule
/// engine and its Lua rule map; only file-declared rules come back).
/// So it is registered on every daemon (re)connect AND again on every
/// `configreloaded` event — see the socket2 loop. Registration is
/// idempotent by name and re-applies to already-mapped windows.
pub fn set_ghost_chrome_rule() -> Result<(), String> {
    eval(
        "hl.window_rule({ name = 'hypreffectsd-ghost-chrome', match = { class = 'hypreffectsd-ghost' }, \
         no_blur = true, no_shadow = true, border_size = 0, rounding = 0, enabled = true })",
    )
}

/// The newest mapped window of `class` (for ghost discovery: our own
/// placeholder carries a unique app_id; `clients -j` is map-ordered so
/// the last match is the newest).
pub fn newest_window_by_class(class: &str) -> Option<WindowInfo> {
    let out = hyprctl(&["clients", "-j"]).ok()?;
    let v: Value = serde_json::from_slice(&out).ok()?;
    v.as_array()?
        .iter()
        .filter_map(parse_window)
        .filter(|w| w.class == class)
        .next_back()
}
