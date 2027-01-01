// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Unix-socket JSON API + CLI client.
//!
//! Socket: `$XDG_RUNTIME_DIR/hypreffectsd.sock` (override: `HYPREFFECTSD_SOCKET`).
//!
//! Requests (one JSON object, newline-terminated):
//!   {"cmd":"flash","color":"red","duration_ms":600}
//!   {"cmd":"stop"}
//!   {"cmd":"status"}
//!   {"cmd":"shutdown"}
//!
//! Responses (one JSON object per reply):
//!   {"ok":true,"event":"done"}          flash completed (reply waits for it)
//!   {"ok":true,"event":"superseded"}    this flash was replaced by a newer one
//!   {"ok":false,"error":"..."}          request failed
//!
//! The `flash` shape anticipates the full protocol from the spec
//! (`{"cmd":"play","anim":"tornado","rect":{...},"tex":<id>,...}`) —
//! capture textures + rects arrive with M1/M2.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

/// Default flash duration (matches the spec's example animation length).
pub const DEFAULT_DURATION_MS: u64 = 600;
/// The genie close is a showpiece — ~2 s so the corkscrew reads. Work
/// mode can pass an explicit duration per command (ms). Library effects
/// default to their upstream schema's animation time instead.
pub const DEFAULT_CLOSE_DURATION_MS: u64 = 2000;

/// Hard cap so a bad client can't pin the overlay forever.
pub const MAX_DURATION_MS: u64 = 60_000;

pub fn socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("HYPREFFECTSD_SOCKET") {
        return PathBuf::from(p);
    }
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(dir).join("hypreffectsd.sock")
}

/// Bind the API socket, refusing to run twice and cleaning up stale
/// sockets from a dead daemon.
pub fn bind_socket(path: &Path) -> std::io::Result<UnixListener> {
    if path.exists() {
        if UnixStream::connect(path).is_ok() {
            return Err(std::io::Error::other(format!(
                "hypreffectsd is already running (socket {} answers)",
                path.display()
            )));
        }
        // Stale socket from a dead daemon — remove and rebind.
        let _ = std::fs::remove_file(path);
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    UnixListener::bind(path)
}

// ---------------------------------------------------------------------------
// Protocol types
// ---------------------------------------------------------------------------

/// The M1 test: "flash the captured image back on the overlay".
pub const GHOST_ANIM: &str = "ghost";

/// M2: the storm.
pub const TORNADO_ANIM: &str = "tornado";

/// A rectangle in overlay-output coordinates (logical pixels).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// Tornado tuning; every field optional, unspecified = default.
/// All values are unitless multipliers except `tip_depth` (px).
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct TornadoParams {
    pub twist: Option<f32>,
    pub bands: Option<f32>,
    pub darkness: Option<f32>,
    pub feed: Option<f32>,
    pub turbulence: Option<f32>,
    pub width: Option<f32>,
    pub horizon: Option<f32>,
    pub rim_glow: Option<f32>,
    pub tip_depth: Option<f32>,
}

impl Rect {
    /// Intersection with `other`; None when empty.
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = (self.x + self.w as i32).min(other.x + other.w as i32);
        let y2 = (self.y + self.h as i32).min(other.y + other.h as i32);
        if x2 <= x1 || y2 <= y1 {
            None
        } else {
            Some(Rect { x: x1, y: y1, w: (x2 - x1) as u32, h: (y2 - y1) as u32 })
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    /// Fill the overlay with a color for a duration, then return to
    /// transparent idle.
    Flash {
        color: ColorSpec,
        #[serde(default = "default_duration_ms")]
        duration_ms: u64,
    },
    /// Capture screen pixels into a texture.
    /// Default rect: the focused window (`hyprctl activewindow`).
    /// `toplevel`: the focused window's own surface instead of the
    /// screen where it is (hyprland_toplevel_export_v1).
    Capture {
        #[serde(default)]
        rect: Option<Rect>,
        #[serde(default)]
        toplevel: bool,
        /// A workspace's own scene, by display name, on screen or not.
        #[serde(default)]
        workspace: Option<String>,
    },
    /// Play an animation over the overlay. M2 supports `anim: "ghost"`
    /// and `anim: "tornado"` (a capture is required as source material).
    Play {
        anim: String,
        #[serde(default)]
        tex: Option<u64>,
        /// Override the draw rect; default is the capture's own rect.
        #[serde(default)]
        rect: Option<Rect>,
        /// 0 = per-animation default (ghost 600 ms, tornado 1200 ms).
        #[serde(default)]
        duration_ms: u64,
        #[serde(default)]
        params: Option<TornadoParams>,
    },
    /// Fullscreen steady-state lava pool (the look-dev rig for the
    /// melt effect: no window, no melting, just the pool to tune).
    Puddle {
        /// How long the pool stays up.
        #[serde(default = "default_puddle_duration_ms")]
        duration_ms: u64,
    },
    /// Play a close effect over the focused window WITHOUT closing it:
    /// the same capture, the same effect, and the window untouched
    /// underneath. For judging an effect before binding it.
    Preview {
        effect: String,
        /// None = the effect's own default.
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    /// A workspace switch, routed through the daemon: capture the view,
    /// switch under the sheet, animate the old view out. `target` is
    /// what the keybind would have focused (`m+1`, `m-1`,
    /// `previous_per_monitor`, a number, a name).
    Workspace {
        target: String,
        /// A move-and-follow (`workspace --move`): the focused window
        /// goes to the destination first, under the old view's sheet.
        #[serde(default, rename = "move")]
        follow: bool,
    },
    /// The interactive cube (`cube`): the workspaces as the faces of a
    /// prism, turned by the pointer. `drag`: a button is already down
    /// on it — the keybind was the press. Asked again while up, the
    /// cube lets go where it is.
    Cube {
        #[serde(default)]
        drag: bool,
    },
    /// Morph: float/unfloat the focused window under a glide.
    Float {
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    /// Morph: swap the focused window with its neighbour in a direction.
    Swap {
        direction: String,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    /// Cancel any running animation.
    Stop,
    /// Storm-close: capture the focused window, teleport it to the
    /// hidden silo, play the tornado over the ghost, kill it at the end.
    /// This is the SUPER+Q flow.
    Close {
        /// None = the effect's own default (the genie morph needs room
        /// to read; library effects carry the animation time their
        /// upstream schema defaults to).
        #[serde(default)]
        duration_ms: Option<u64>,
        /// Which close effect: "genie" (tornado corkscrew, default),
        /// "lava", "tidal", or a library effect by name ("fire",
        /// "portal").
        #[serde(default)]
        effect: Option<String>,
    },
    /// Storm-stash: like close but the window survives, hidden in the
    /// silo, ready for `open`.
    Stash {
        #[serde(default = "default_duration_ms")]
        duration_ms: u64,
    },
    /// Reverse storm: materialize the most recently stashed window (or
    /// `address`) back onto its workspace and drop the silo record.
    Open {
        #[serde(default)]
        address: Option<String>,
        #[serde(default = "default_duration_ms")]
        duration_ms: u64,
    },
    /// Free a captured texture.
    Release { tex: u64 },
    /// Daemon info.
    Status,
    /// Stop the daemon (mainly for tests / manual lifecycle control).
    Shutdown,
}

fn default_duration_ms() -> u64 {
    DEFAULT_DURATION_MS
}

fn default_puddle_duration_ms() -> u64 {
    20000
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ColorSpec {
    /// [r, g, b, a] — 0..1
    Rgba([f32; 4]),
    /// [r, g, b] — 0..1
    Rgb([f32; 3]),
    /// name | #hex
    Named(String),
}

impl ColorSpec {
    pub fn resolve(&self) -> Result<[f32; 4], String> {
        match self {
            ColorSpec::Rgba([r, g, b, a]) => Ok([clamp(*r), clamp(*g), clamp(*b), clamp(*a)]),
            ColorSpec::Rgb([r, g, b]) => Ok([clamp(*r), clamp(*g), clamp(*b), 1.0]),
            ColorSpec::Named(s) => resolve_named(s),
        }
    }
}

fn clamp(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

fn resolve_named(s: &str) -> Result<[f32; 4], String> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        return resolve_hex(hex);
    }
    match s.to_ascii_lowercase().as_str() {
        "red" => Ok([1.0, 0.0, 0.0, 1.0]),
        "green" => Ok([0.0, 1.0, 0.0, 1.0]),
        "blue" => Ok([0.0, 0.0, 1.0, 1.0]),
        "white" => Ok([1.0, 1.0, 1.0, 1.0]),
        "black" => Ok([0.0, 0.0, 0.0, 1.0]),
        "yellow" => Ok([1.0, 1.0, 0.0, 1.0]),
        "cyan" => Ok([0.0, 1.0, 1.0, 1.0]),
        "magenta" => Ok([1.0, 0.0, 1.0, 1.0]),
        "orange" => Ok([1.0, 0.55, 0.0, 1.0]),
        "purple" => Ok([0.5, 0.0, 0.5, 1.0]),
        "pink" => Ok([1.0, 0.41, 0.71, 1.0]),
        "gray" | "grey" => Ok([0.5, 0.5, 0.5, 1.0]),
        "transparent" => Ok([0.0, 0.0, 0.0, 0.0]),
        other => Err(format!(
            "unknown color {other:?} — use a name, #hex, or [r,g,b(,a)] array"
        )),
    }
}

fn resolve_hex(hex: &str) -> Result<[f32; 4], String> {
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("bad hex color #{hex}"));
    }
    let byte = |n: &str| -> Result<f32, String> {
        u8::from_str_radix(n, 16)
            .map(|v| v as f32 / 255.0)
            .map_err(|_| format!("bad hex color #{hex}"))
    };
    // #rgb #rgba #rrggbb #rrggbbaa — short forms duplicate each nibble.
    let parts: Vec<String> = if hex.len() <= 4 {
        hex.chars().map(|c| c.to_string().repeat(2)).collect()
    } else {
        (0..hex.len()).step_by(2).take_while(|&i| i + 2 <= hex.len()).map(|i| hex[i..i + 2].to_string()).collect()
    };
    match parts.len() {
        3 => Ok([byte(&parts[0])?, byte(&parts[1])?, byte(&parts[2])?, 1.0]),
        4 => Ok([byte(&parts[0])?, byte(&parts[1])?, byte(&parts[2])?, byte(&parts[3])?]),
        _ => Err(format!("unsupported hex color #{hex} (use #rgb, #rgba, #rrggbb, #rrggbbaa)")),
    }
}

// ---------------------------------------------------------------------------
// Response helpers
// ---------------------------------------------------------------------------

pub fn ok_response(event: &str) -> String {
    json!({ "ok": true, "event": event }).to_string()
}

pub fn done_response() -> String {
    ok_response("done")
}

pub fn err_response(error: &str) -> String {
    json!({ "ok": false, "error": error }).to_string()
}

/// Response to a successful capture.
pub fn captured_response(tex: u64, size: [u32; 2], rect: &Rect) -> String {
    json!({
        "ok": true,
        "event": "captured",
        "tex": tex,
        "size": size,
        "rect": { "x": rect.x, "y": rect.y, "w": rect.w, "h": rect.h },
    })
    .to_string()
}

/// Write one JSON response line to a client.
pub fn respond(stream: &UnixStream, line: &str) {
    // Responses can arrive long after the request; restore blocking mode.
    let _ = stream.set_nonblocking(false);
    let mut out = line.as_bytes().to_vec();
    out.push(b'\n');
    // `&UnixStream` implements Write.
    let mut sink = stream;
    let _ = sink.write_all(&out).and_then(|_| sink.flush());
}

// ---------------------------------------------------------------------------
// CLI client
// ---------------------------------------------------------------------------

/// Send a request to the daemon and print its reply. Returns a process
/// exit code. `flash` blocks until the animation completes.
/// One attempt, for a request that has a fallback outside the daemon
/// (a routed workspace switch must still switch when the daemon is
/// down): `None` when nobody is listening.
pub fn try_client(request: &serde_json::Value) -> Option<i32> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path).ok()?;
    stream.write_all(request.to_string().as_bytes()).ok()?;
    stream.write_all(b"\n").ok()?;
    stream.flush().ok()?;
    let mut reader = std::io::BufReader::new(stream);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).ok()?;
    let reply: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let ok = reply.get("ok").and_then(|b| b.as_bool()).unwrap_or(false);
    if !ok && let Some(e) = reply.get("error").and_then(|e| e.as_str()) {
        eprintln!("hypreffectsd: {e}");
    }
    Some(i32::from(!ok))
}

pub fn run_client(request: &serde_json::Value) -> i32 {
    let path = socket_path();
    let mut stream = None;
    // Retry ~2.5 s: the daemon may still be starting up.
    for _ in 0..25 {
        match UnixStream::connect(&path) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let Some(mut stream) = stream else {
        eprintln!("hypreffectsd: cannot connect to {} (daemon running?)", path.display());
        return 2;
    };

    if let Err(e) = stream
        .write_all(request.to_string().as_bytes())
        .and_then(|_| stream.write_all(b"\n"))
        .and_then(|_| stream.flush())
    {
        eprintln!("hypreffectsd: send failed: {e}");
        return 2;
    }
    let _ = stream.shutdown(std::net::Shutdown::Write);

    let mut resp = String::new();
    if let Err(e) = stream.read_to_string(&mut resp) {
        eprintln!("hypreffectsd: read failed: {e}");
        return 2;
    }
    let line = resp.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
    match serde_json::from_str::<serde_json::Value>(line) {
        Ok(v) if v.get("ok") == Some(&json!(true)) => {
            if let Ok(pretty) = serde_json::to_string_pretty(&v) {
                println!("{pretty}");
            }
            0
        }
        Ok(v) => {
            let err = v.get("error").and_then(|e| e.as_str()).unwrap_or("request failed");
            eprintln!("hypreffectsd: {err}");
            1
        }
        Err(_) => {
            eprintln!("hypreffectsd: unparsable daemon response: {resp:?}");
            2
        }
    }
}
