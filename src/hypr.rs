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

/// Close (kill) a window by address.
pub fn close_window(address: &str) -> Result<(), String> {
    eval(&format!(
        "hl.dispatch(hl.dsp.window.close({{ address = '{}' }}))",
        address
    ))
}
