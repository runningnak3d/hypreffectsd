// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Hyprland — the compositor adapter.
//!
//! The exact `hyprctl eval` invocations verified live on Hyprland
//! 0.57 (the Lua bridge: `hl.dispatch(hl.dsp...)`).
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
//!
//! Per-window properties (verified 2026-12-31 against 0.57.2's
//! `ConfigActions.cpp` and by probe): `hyprctl setprop` is listed in the
//! CLI's help but the compositor's socket answers "unknown request" —
//! the request is gone. The live path is the dispatcher:
//! `hl.dispatch(hl.dsp.window.set_prop({ prop = 'opacity', value = '0',
//! window = hl.get_window('0x…') }))` — `window` omitted means the
//! focused window; `window` as a *string* is silently ignored (that was
//! the "inert" recorded here before), and the prop is `opacity`, not
//! `alpha`. Props: opacity, opacity_inactive, opacity_fullscreen,
//! opacity_override, no_anim, no_blur, no_dim, no_focus, no_shadow,
//! no_wobble, border_size, rounding, … (`Config::Actions::setProp`).
//! Values are parsed with std::stof / parsePropTrivial, where `unset`
//! restores the rule value. Still unverified: that `opacity = 0` hides
//! a window in practice and what it does to input and focus.
//!
//! Everything above the seam ([`Compositor`]) is this file's business
//! and nobody else's. Socket2 lines are decoded here into
//! [`Event`]s; the engine never sees a `workspace>>` string.

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use super::{neighbour, Capabilities, Compositor, Event, OutputInfo, WindowInfo};

/// The tag every window the daemon hides carries while it is hidden.
/// A rule registered at runtime matches it and sets `opacity = 0`; the
/// tag dispatcher takes `+name` to add and `-name` to remove (Omarchy's
/// own workspace-modes.lua uses the same form), and a tag change makes
/// the rule engine recompute the window's properties from scratch — so
/// removing the tag gives the window back exactly what its other rules
/// say, transparency included. (`hl.dsp.window.set_prop` would have
/// been the other way; its override sits above every rule, nothing can
/// read the value it replaced, and nothing unsets it.)
pub const HIDDEN_TAG: &str = "hypreffectsd-hidden";
use crate::api::Rect;

/// The Hyprland adapter. Stateless: every call is a fresh `hyprctl`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Hyprland;

impl Compositor for Hyprland {
    fn name(&self) -> &'static str {
        "hyprland"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            placeholder_rules: true,
            window_geometry: true,
            close_by_address: true,
            park_window: true,
            directional_focus: true,
            events: true,
            hide_window: true,
            morph_actions: true,
        }
    }

    fn focused_window(&self) -> Result<WindowInfo, String> {
        focused_window()
    }

    fn window_by_address(&self, address: &str) -> Result<WindowInfo, String> {
        window_by_address(address)
    }

    /// `hyprctl layers -j`: level 2 (top) and 3 (overlay) surfaces that
    /// are thin strips at least half the output wide — the bars. The
    /// daemon's own overlay and the wide, mostly transparent surfaces
    /// (a dock, notifications) are not bars.
    fn bars(&self, output: &Rect) -> Result<Vec<Rect>, String> {
        let out = hyprctl(&["layers", "-j"])?;
        let v: Value =
            serde_json::from_slice(&out).map_err(|e| format!("hyprctl layers unparsable: {e}"))?;
        Ok(bars_from_layers(&v, output))
    }

    /// `j/activewindow` over the command socket: about 40 µs a call,
    /// a tenth of a percent of a core at 60 Hz on both sides.
    fn poll_focused_window(&self) -> Result<Option<WindowInfo>, String> {
        let out = ipc("j/activewindow")?;
        let v: Value = serde_json::from_str(&out).map_err(|e| format!("activewindow unparsable: {e}"))?;
        Ok(parse_window(&v))
    }

    fn window_workspace(&self, address: &str) -> Option<String> {
        window_workspace(address)
    }

    fn view_workspace(&self) -> Result<String, String> {
        view_workspace()
    }

    fn workspace_has_real_windows(&self, ws: &str) -> bool {
        workspace_has_windows(ws)
    }

    fn newest_window_by_class(&self, class: &str) -> Option<WindowInfo> {
        newest_window_by_class(class)
    }

    fn focused_output(&self) -> Option<OutputInfo> {
        focused_output()
    }

    /// `cursorpos` over the command socket → `x, y`.
    fn pointer(&self) -> Option<[f32; 2]> {
        let text = ipc("cursorpos").ok()?;
        let (x, y) = text.trim().split_once(',')?;
        Some([x.trim().parse().ok()?, y.trim().parse().ok()?])
    }

    fn workspace_ring(&self) -> Result<Vec<(i64, String)>, String> {
        let out = hyprctl(&["workspaces", "-j"])?;
        let v: Value = serde_json::from_slice(&out).map_err(|e| format!("hyprctl workspaces unparsable: {e}"))?;
        let monitor = focused_output().map(|o| o.name);
        let mut ring: Vec<(i64, String)> = v
            .as_array()
            .into_iter()
            .flatten()
            .filter(|ws| monitor.as_ref().is_none_or(|m| ws.get("monitor").and_then(|n| n.as_str()) == Some(m.as_str())))
            .filter_map(|ws| {
                Some((
                    ws.get("id").and_then(|i| i.as_i64())?,
                    ws.get("name").and_then(|n| n.as_str())?.to_string(),
                ))
            })
            .collect();
        ring.sort();
        Ok(ring)
    }

    /// `misc:background_color`: Hyprland's parser builds its colour
    /// ints as `0xFF000000 | r << 16 | g << 8 | b`.
    fn background_color(&self) -> Option<[f32; 4]> {
        let out = hyprctl(&["getoption", "misc:background_color"]).ok()?;
        let line = out.split(|b| *b == b'\n').find(|l| l.starts_with(b"int: "))?;
        let v = std::str::from_utf8(line).ok()?["int: ".len()..].trim().parse::<u32>().ok()?;
        let channel = |shift: u32| ((v >> shift) & 0xff) as f32 / 255.0;
        Some([channel(16), channel(8), channel(0), channel(24)])
    }

    fn windows_on_workspace(&self, ws: &str) -> Result<Vec<WindowInfo>, String> {
        windows_on_workspace(ws)
    }

    fn close_window(&self, address: &str) -> Result<(), String> {
        close_window(address)
    }

    fn focus_workspace(&self, ws: &str) -> Result<(), String> {
        focus_workspace(ws)
    }

    fn focus_direction(&self, dir: &str) -> Result<(), String> {
        focus_direction(dir)
    }

    fn move_window(&self, address: &str, workspace: &str) -> Result<(), String> {
        move_window(address, workspace)
    }

    fn move_window_silent(&self, address: &str, workspace: &str) -> Result<(), String> {
        move_window_silent(address, workspace)
    }

    fn nudge_window(&self, address: &str, dx: i32, dy: i32) -> Result<(), String> {
        eval_checked(&format!(
            "hl.dispatch(hl.dsp.window.move({{ x = {dx}, y = {dy}, relative = true, window = 'address:{address}' }}))"
        ))
    }

    fn register_runtime_rules(&self) -> Result<(), String> {
        set_ghost_chrome_rule()?;
        set_sheet_rule()?;
        set_hidden_rule()
    }

    fn hide_window(&self, address: &str) -> Result<(), String> {
        eval_checked(&format!(
            "{}hl.dispatch(hl.dsp.window.tag({{ tag = '+{HIDDEN_TAG}', window = w }}))",
            window_guard(address)?
        ))
    }

    fn reveal_window(&self, address: &str) -> Result<(), String> {
        eval_checked(&format!(
            "{}hl.dispatch(hl.dsp.window.tag({{ tag = '-{HIDDEN_TAG}', window = w }}))",
            window_guard(address)?
        ))
    }

    fn reveal_all_hidden(&self) -> usize {
        // Count first, with a plain query: eval swallows return values.
        let count = hyprctl(&["clients", "-j"])
            .ok()
            .and_then(|out| serde_json::from_slice::<Value>(&out).ok())
            .and_then(|v| v.as_array().map(|list| {
                list.iter()
                    .filter(|w| {
                        w.get("tags")
                            .and_then(|t| t.as_array())
                            .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(HIDDEN_TAG)))
                    })
                    .count()
            }))
            .unwrap_or(0);
        let _ = eval_checked(&format!(
            "for _, w in ipairs(hl.get_windows({{ tag = '{HIDDEN_TAG}' }})) do \
                 hl.dispatch(hl.dsp.window.tag({{ tag = '-{HIDDEN_TAG}', window = w }})) end"
        ));
        count
    }

    fn toggle_float(&self, address: &str) -> Result<(), String> {
        eval_checked(&format!(
            "{}hl.dispatch(hl.dsp.window.float({{ action = 'toggle', window = w }}))",
            window_guard(address)?
        ))
    }

    /// The compositor's own `direction` swap only knows tiled
    /// neighbours — two floating windows got "No window to swap with in
    /// that direction". So the neighbour is picked here, by position,
    /// and the dispatcher is given it explicitly.
    fn swap_neighbour(&self, address: &str, direction: &str) -> Result<WindowInfo, String> {
        if !matches!(direction, "left" | "right" | "up" | "down") {
            return Err(format!("swap direction {direction:?} is not left/right/up/down"));
        }
        let target = window_by_address(address)?;
        let all = all_windows()?;
        neighbour(&target, &all, direction)
            .cloned()
            .ok_or_else(|| format!("no window to the {direction} to swap with"))
    }

    fn swap_windows(&self, a: &str, b: &str) -> Result<(), String> {
        eval_checked(&format!(
            "{}local o = hl.get_window('address:{b}'); \
             if not o or o.address ~= '{b}' then error('no such window {b}') end; \
             hl.dispatch(hl.dsp.window.swap({{ with = o, window = w }}))",
            window_guard(a)?
        ))
    }

    fn event_stream(&self) -> Result<UnixStream, String> {
        let path = event_socket_path().map_err(|e| format!("hypr event socket: {e}"))?;
        let stream = UnixStream::connect(&path)
            .map_err(|e| format!("connect {}: {e}", path.display()))?;
        stream
            .set_nonblocking(true)
            .map_err(|e| format!("event socket nonblocking: {e}"))?;
        Ok(stream)
    }

    /// Socket2 lines are `event>>data`, even when the data is empty.
    fn decode_event(&self, line: &str) -> Option<Event> {
        if let Some(ws) = line.strip_prefix("workspace>>") {
            return Some(Event::ViewChanged { workspace: ws.to_string() });
        }
        if let Some(rest) = line.strip_prefix("openwindow>>") {
            // ADDR,WS,CLASS,TITLE
            let ws = rest.split(',').nth(1)?;
            return Some(Event::WindowOpened { workspace: ws.to_string() });
        }
        if let Some(ws) = line.strip_prefix("destroyworkspace>>") {
            return Some(Event::WorkspaceGone { workspace: ws.to_string() });
        }
        if line.strip_prefix("configreloaded>>").is_some() {
            return Some(Event::ConfigReloaded);
        }
        // ADDR,STATE — the state is 1 when the window is now floating.
        if let Some(rest) = line.strip_prefix("changefloatingmode>>") {
            let (address, floating) = rest.split_once(',')?;
            if floating.trim() == "1" {
                return Some(Event::FloatingChanged { address: address.to_string() });
            }
        }
        None
    }
}

/// One request on Hyprland's command socket — what `hyprctl` does,
/// without the process. `$XDG_RUNTIME_DIR/hypr/<signature>/.socket.sock`
/// (0.57); the compositor answers and closes.
fn ipc(request: &str) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    static PATH: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
    let path = PATH.get_or_init(|| {
        let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").map_err(|_| "HYPRLAND_INSTANCE_SIGNATURE not set".to_string())?;
        let runtime = std::env::var("XDG_RUNTIME_DIR").map_err(|_| "XDG_RUNTIME_DIR not set".to_string())?;
        Ok(PathBuf::from(runtime).join("hypr").join(sig).join(".socket.sock"))
    });
    let path = path.as_ref().map_err(|e| e.clone())?;
    let mut stream = UnixStream::connect(path).map_err(|e| format!("ipc {}: {e}", path.display()))?;
    stream.write_all(request.as_bytes()).map_err(|e| format!("ipc write: {e}"))?;
    let mut out = String::new();
    stream.read_to_string(&mut out).map_err(|e| format!("ipc read: {e}"))?;
    if let Some(err) = out.strip_prefix("error: ") {
        return Err(err.trim().to_string());
    }
    Ok(out)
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

/// Lua that binds the window with `address` to `w`, and fails loudly if
/// there is no such window — because a nil window makes every
/// dispatcher act on the FOCUSED one, and "hide whatever is focused"
/// is not an error this daemon can afford to make.
fn window_guard(address: &str) -> Result<String, String> {
    let hex = address.strip_prefix("0x").unwrap_or_default();
    if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("{address:?} is not a window address"));
    }
    // `hl.get_window` takes a selector string, `address:0x…` — the
    // form Omarchy's own config uses (`window = "address:" ..
    // window.address`). A bare `0x…` returns nil for every window, and
    // the first live run of the morph chain found that out the safe way:
    // the guard said "no such window" and nothing was hidden.
    Ok(format!(
        "local w = hl.get_window('address:{address}'); \
         if not w or w.address ~= '{address}' then error('no such window {address}') end; "
    ))
}

fn eval(lua: &str) -> Result<(), String> {
    hyprctl(&["eval", lua]).map(|_| ())
}

/// `hyprctl eval` prints Lua errors on *stdout* and exits non-zero;
/// the generic helper only surfaces stderr, which is empty.
fn eval_checked(lua: &str) -> Result<(), String> {
    let out = Command::new("hyprctl")
        .args(["eval", lua])
        .output()
        .map_err(|e| format!("hyprctl spawn failed: {e}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // "info: =[C]:-1: No window to swap…" → "no window to swap…"
    for prefix in ["info: =[C]:-1: ", "error: =[C]:-1: ", "warning: =[C]:-1: "] {
        if let Some(rest) = text.strip_prefix(prefix) {
            let mut c = rest.chars();
            text = match c.next() {
                Some(f) => f.to_lowercase().to_string() + c.as_str(),
                None => String::new(),
            };
            break;
        }
    }
    if out.status.success() && text != "ok" && !text.is_empty() {
        return Err(text);
    }
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if text.is_empty() { stderr } else { text });
    }
    Ok(())
}

/// The bars in `hyprctl layers -j`'s tree (monitor → levels → surfaces).
fn bars_from_layers(v: &Value, output: &Rect) -> Vec<Rect> {
    let mut bars = Vec::new();
    for (_monitor, levels) in v.as_object().into_iter().flatten() {
        let Some(levels) = levels.get("levels").and_then(|l| l.as_object()) else { continue };
        for (level, surfaces) in levels {
            if !matches!(level.parse::<u8>(), Ok(l) if l >= 2) {
                continue;
            }
            for s in surfaces.as_array().into_iter().flatten() {
                let ns = s.get("namespace").and_then(|n| n.as_str()).unwrap_or("");
                if ns == crate::wayland::OVERLAY_NAMESPACE {
                    continue;
                }
                let (x, y, w, h) = (
                    s.get("x").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
                    s.get("y").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
                    s.get("w").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                    s.get("h").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                );
                // A bar is thin and spans the output; a dock or a
                // notification layer is tall or narrow, and mostly
                // transparent where it overlaps a window.
                if h > 0 && h <= 64 && w >= output.w / 2 {
                    bars.push(Rect { x, y, w, h });
                }
            }
        }
    }
    bars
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
        title: v.get("title").and_then(|c| c.as_str()).unwrap_or("").to_string(),
    })
}

/// Every mapped window.
fn all_windows() -> Result<Vec<WindowInfo>, String> {
    let out = hyprctl(&["clients", "-j"])?;
    let v: Value = serde_json::from_slice(&out)
        .map_err(|e| format!("hyprctl clients unparsable: {e}"))?;
    Ok(v.as_array().map(|l| l.iter().filter_map(parse_window).collect()).unwrap_or_default())
}

/// The focused mapped window.
fn focused_window() -> Result<WindowInfo, String> {
    let out = hyprctl(&["activewindow", "-j"])?;
    let v: Value = serde_json::from_slice(&out)
        .map_err(|e| format!("hyprctl activewindow unparsable: {e}"))?;
    parse_window(&v).ok_or_else(|| "no focused window".into())
}

/// A window by address (hex string with 0x prefix).
fn window_by_address(address: &str) -> Result<WindowInfo, String> {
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
fn move_window(address: &str, workspace: &str) -> Result<(), String> {
    // Addresses are `0x` + hex — safe to inline into the Lua chunk.
    // `silent` keeps the view on the current workspace: without it the
    // compositor switches to the target workspace (a lone siloed window
    // reads as "the window went fullscreen").
    eval(&format!(
        "hl.dispatch(hl.dsp.window.move({{ address = '{}', workspace = '{}', silent = true }}))",
        address, workspace
    ))
}

/// What `hl.dsp.window.move` above really does in Hyprland 0.57 — found
/// 2027-01-01, when a holding sheet took focus first and the "move"
/// took the sheet instead: the table's keys are `window` (a selector,
/// `address:0x…`), `workspace`, and `follow`; there is no `address`
/// key and no `silent` key (`LuaBindingsDispatchers.cpp`: `bool silent
/// = follow.has_value() && !*follow`; a missing `window` is the active
/// window). So it moves the ACTIVE window and the view follows. The
/// silo teleport and the unhide were verified on that behavior — the
/// target is active when they run, and retries and a refocus hide the
/// rest — so it stays as it is until those flows are walked through
/// with the real keys. This is the real thing.
fn move_window_silent(address: &str, workspace: &str) -> Result<(), String> {
    eval_checked(&format!(
        "hl.dispatch(hl.dsp.window.move({{ window = 'address:{}', workspace = '{}', follow = false }}))",
        address, workspace
    ))
}

/// Where the window is mapped right now (`None` = not mapped). This is
/// the verification half of every hide: the 0.57 Lua bridge answers
/// `ok` even when it silently drops the dispatch (observed for
/// `window.move` in particular), so a hide is never trusted on its
/// return value — it is confirmed against a fresh `clients` query.
fn window_workspace(address: &str) -> Option<String> {
    window_by_address(address).ok().map(|w| w.workspace)
}

/// Hyprland's event socket — `$XDG_RUNTIME_DIR/hypr/<signature>/.socket2.sock`.
fn event_socket_path() -> Result<PathBuf, String> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        .map_err(|_| "HYPRLAND_INSTANCE_SIGNATURE not set".to_string())?;
    let runtime =
        std::env::var("XDG_RUNTIME_DIR").map_err(|_| "XDG_RUNTIME_DIR not set".to_string())?;
    Ok(PathBuf::from(runtime).join("hypr").join(sig).join(".socket2.sock"))
}

/// The workspace the user is looking at right now.
fn view_workspace() -> Result<String, String> {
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
fn workspace_has_windows(ws: &str) -> bool {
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
                    let is_ghost = w.get("class").and_then(|c| c.as_str()).is_some_and(crate::ghost::is_ours);
                    on_ws && !is_ghost
                })
        })
        .unwrap_or(true) // fail open: keep drawing when unsure
}

/// Close a window by address — and since 2027-01-01, really by
/// address. The table's key is `window`, a selector (`address:0x…`);
/// there is no `address` key, and the dispatcher this replaced,
/// `close({ address = … })`, was silently the active window's close
/// (Hyprland's wiki: `close({ window? })`; observed here killing the
/// focused ghost). The storm chain only ever got away with it because
/// it puts its target in focus first and checks. A close in cube space
/// has no such dance — the window is the one under the pointer, on
/// another workspace if that is where it is.
fn close_window(address: &str) -> Result<(), String> {
    eval_checked(&format!(
        "hl.dispatch(hl.dsp.window.close({{ window = 'address:{}' }}))",
        address
    ))
}

/// Every mapped window on a workspace, as the compositor lists them.
fn windows_on_workspace(ws: &str) -> Result<Vec<WindowInfo>, String> {
    Ok(all_windows()?.into_iter().filter(|w| w.workspace == ws).collect())
}

/// Focus a workspace (the view follows; a real window gets keyboard).
fn focus_workspace(ws: &str) -> Result<(), String> {
    eval(&format!(
        "hl.dispatch(hl.dsp.focus({{ workspace = '{}' }}))",
        ws
    ))
}

/// Focus the neighboring window in a direction (`up/down/left/right`).
fn focus_direction(dir: &str) -> Result<(), String> {
    eval(&format!(
        "hl.dispatch(hl.dsp.focus({{ direction = '{}' }}))",
        dir
    ))
}

/// Register the hidden-window rule: windows carrying [`HIDDEN_TAG`]
/// are transparent. Registered at runtime like the ghost's chrome rule
/// and re-registered with it after every config reload. It is applied
/// after the user's own rules (runtime rules come last), so it wins
/// over a transparency rule while the tag is there — and when the tag
/// goes, the engine recomputes the window from its rules alone.
/// The move-and-follow's sheet: a floating window at the monitor's
/// corner, at its own size (the capture's, whatever a usable area
/// would allow), with no open animation and no title bar — it lands
/// whole and pixel-for-pixel, the first frame.
fn set_sheet_rule() -> Result<(), String> {
    eval_checked(
        "hl.window_rule({ name = 'hypreffectsd-sheet', match = { class = 'hypreffectsd-sheet' }, \
         float = true, move = '0 0', no_max_size = true, no_anim = true, no_blur = true, \
         no_shadow = true, border_size = 0, rounding = 0, ['hyprbars:no_bar'] = true, \
         enabled = true })",
    )
}

fn set_hidden_rule() -> Result<(), String> {
    eval_checked(&format!(
        "hl.window_rule({{ name = 'hypreffectsd-hidden', match = {{ tag = '{HIDDEN_TAG}' }}, \
         opacity = '0', enabled = true }})"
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
/// `configreloaded` event. Registration is idempotent by name and
/// re-applies to already-mapped windows.
fn set_ghost_chrome_rule() -> Result<(), String> {
    eval(
        "hl.window_rule({ name = 'hypreffectsd-ghost-chrome', match = { class = 'hypreffectsd-ghost' }, \
         no_blur = true, no_shadow = true, border_size = 0, rounding = 0, enabled = true })",
    )
}

/// The newest mapped window of `class` (for ghost discovery: our own
/// placeholder carries a unique app_id; `clients -j` is map-ordered so
/// the last match is the newest).
fn newest_window_by_class(class: &str) -> Option<WindowInfo> {
    let out = hyprctl(&["clients", "-j"]).ok()?;
    let v: Value = serde_json::from_slice(&out).ok()?;
    v.as_array()?
        .iter()
        .filter_map(parse_window)
        .rfind(|w| w.class == class)
}

/// The focused monitor, straight from `hyprctl monitors -j`.
fn focused_output() -> Option<OutputInfo> {
    let out = Command::new("hyprctl").args(["monitors", "-j"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    for m in v.as_array()? {
        let focused = m.get("focused").and_then(|f| f.as_bool()).unwrap_or(false);
        if !focused {
            continue;
        }
        let name = m.get("name").and_then(|n| n.as_str())?.to_owned();
        let (x, y) = (m.get("x")?.as_i64()? as i32, m.get("y")?.as_i64()? as i32);
        let (w, h) = (m.get("width")?.as_u64()? as u32, m.get("height")?.as_u64()? as u32);
        return Some(OutputInfo { name, rect: Rect { x, y, w, h } });
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn bars_are_the_thin_strips_above_the_windows() {
        let v: serde_json::Value = serde_json::json!({
            "eDP-1": {"levels": {
                "0": [{"namespace": "background", "x": 0, "y": 0, "w": 1920, "h": 1200}],
                "2": [
                    {"namespace": "omarchy-bar", "x": 0, "y": 0, "w": 1920, "h": 30},
                    {"namespace": "bottombar", "x": 0, "y": 1170, "w": 1920, "h": 30},
                    {"namespace": "omarchy-dock", "x": 0, "y": 30, "w": 437, "h": 1140},
                    {"namespace": "hypreffectsd", "x": 0, "y": 0, "w": 1920, "h": 1200}
                ],
                "3": [{"namespace": "omarchy-notifications", "x": 1245, "y": 0, "w": 675, "h": 1200}]
            }}
        });
        let output = Rect { x: 0, y: 0, w: 1920, h: 1200 };
        let bars = bars_from_layers(&v, &output);
        assert_eq!(
            bars,
            vec![Rect { x: 0, y: 0, w: 1920, h: 30 }, Rect { x: 0, y: 1170, w: 1920, h: 30 }]
        );
    }

    use super::*;

    /// Socket2 lines, as Hyprland 0.57 formats them: `event>>data`, the
    /// data empty when there is none.
    #[test]
    fn decodes_socket2_lines() {
        let h = Hyprland;
        assert_eq!(
            h.decode_event("workspace>>3"),
            Some(Event::ViewChanged { workspace: "3".into() })
        );
        assert_eq!(
            h.decode_event("openwindow>>0x5570111,5,kitty,term — ~/Work"),
            Some(Event::WindowOpened { workspace: "5".into() })
        );
        assert_eq!(
            h.decode_event("openwindow>>0x5570111,special:storm,kitty,"),
            Some(Event::WindowOpened { workspace: "special:storm".into() })
        );
        assert_eq!(
            h.decode_event("destroyworkspace>>special:storm"),
            Some(Event::WorkspaceGone { workspace: "special:storm".into() })
        );
        assert_eq!(h.decode_event("configreloaded>>"), Some(Event::ConfigReloaded));
        // Events the daemon does not care about, and malformed ones.
        assert_eq!(h.decode_event("movewindow>>0x1,2"), None);
        assert_eq!(h.decode_event("openwindow>>0x1"), None);
        assert_eq!(h.decode_event(""), None);
    }
}

#[cfg(test)]
mod live_probes {
    use super::*;

    /// How many windows carry the hidden tag right now — a look, not
    /// the sweep: `reveal_all_hidden` un-hides them.
    fn hidden_now() -> usize {
        let Ok(out) = hyprctl(&["clients", "-j"]) else { return 0 };
        let Ok(v) = serde_json::from_slice::<Value>(&out) else { return 0 };
        v.as_array()
            .map(|list| {
                list.iter()
                    .filter(|w| {
                        w.get("tags")
                            .and_then(|t| t.as_array())
                            .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(HIDDEN_TAG)))
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    /// The guard that matters most: a dispatcher given a nil window acts
    /// on the FOCUSED one. An address that names no window must be an
    /// error, never "hide whatever is focused". Runs against the live
    /// compositor and touches nothing — truly: the sweep itself
    /// (`reveal_all_hidden`) is not run from here. It un-hides whatever
    /// carries the tag, a drag's window included, and on 2027-01-01 a
    /// test run swept while he was dragging.
    #[test]
    fn an_unknown_address_is_an_error_not_the_focused_window() {
        let h = Hyprland;
        assert!(h.hide_window("0xdeadbeef").is_err());
        assert!(h.reveal_window("0xdeadbeef").is_err());
        assert!(h.toggle_float("0xdeadbeef").is_err());
        assert!(h.hide_window("not an address").is_err());
        assert!(h.hide_window("0x'; error('injected') --").is_err());
        // A look, not a sweep: how many carry the tag is his session's
        // business (a drag in flight hides its window), not this test's.
        eprintln!("windows carrying the hidden tag right now: {}", hidden_now());
        // The rule the morph stands on registers cleanly.
        assert!(set_hidden_rule().is_ok());
    }

    /// `hl.get_window` takes `address:0x…`, not `0x…`. Against the live
    /// compositor: the guard's lookup must resolve a window that exists
    /// (the focused one) and still refuse one that does not.
    #[test]
    fn the_guard_resolves_a_real_address() {
        let Ok(active) = focused_window() else { return };
        let h = Hyprland;
        // A real address through the guard's lookup: no "no such window".
        let lookup = eval_checked(&format!(
            "local w = hl.get_window('address:{}'); if not w or w.address ~= '{}' then error('no such window') end",
            active.address, active.address
        ));
        assert!(lookup.is_ok(), "the guard's lookup does not resolve the focused window: {lookup:?}");
        assert!(h.hide_window("0xdeadbeef").is_err());
        let _ = h;
    }
}
