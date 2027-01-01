// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! hypreffectsd — compositor-independent animation overlay daemon (M0 skeleton).
//!
//! One binary, two roles (hyprctl-style):
//!   hypreffectsd daemon                 run the daemon (foreground; systemd unit
//!                                 handles Restart=on-failure in production)
//!   hypreffectsd flash <color> [ms]     flash the overlay over the API
//!   hypreffectsd status | stop | shutdown
//!
//! M0 deliverable: `hypreffectsd flash red` paints the screen red briefly.
//! M1 adds window capture, M2 the tornado, M3 the hyprland lifecycle.

mod anim;
mod api;
mod bmw;
mod debugrender;
mod ghost;
mod smoke;
mod gpu;
mod compositor;
mod config;

use compositor::Compositor as _;

/// The composition root names the compositor adapter exactly once.
fn adapter() -> compositor::hypr::Hyprland {
    compositor::hypr::Hyprland
}
mod wayland;

use std::path::PathBuf;
use std::process::ExitCode;

use serde_json::json;

const HELP: &str = "\
hypreffectsd {version} — animation overlay daemon

USAGE:
  hypreffectsd [daemon]              run the daemon (foreground)
  hypreffectsd flash <color> [ms]    flash the overlay; waits for completion
  hypreffectsd capture [x y w h]     capture the focused window (or a rect) to
                               a texture; prints the tex id
  hypreffectsd ghost <tex> [ms]      draw a capture back at its rect; waits
  hypreffectsd release <tex>         free a captured texture
  hypreffectsd status                daemon state
  hypreffectsd stop                  cancel the running animation
  hypreffectsd shutdown              stop the daemon

COLORS:
  red green blue white black yellow cyan magenta orange purple pink gray
  transparent | #rgb #rgba #rrggbb #rrggbbaa | [r,g,b(,a)]  (0..1)

ENV:
  HYPREFFECTSD_SOCKET   socket path (default $XDG_RUNTIME_DIR/hypreffectsd.sock)
  WGPU_BACKEND    vulkan | gl     (default: vulkan, gl fallback)
  RUST_LOG        log filter      (default: info)
";

fn main() -> ExitCode {
    // Daemons should say something on startup without extra env config.
    if std::env::var("RUST_LOG").is_err() {
        // SAFETY: single-threaded at this point (env_logger not yet built).
        unsafe { std::env::set_var("RUST_LOG", "info") };
    }
    env_logger::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("daemon") => daemon(),
        Some("flash") if args.len() >= 2 => {
            // Colors may be names ("red"), hex ("#ff8800"), or JSON
            // arrays ("[0.2,0.4,0.9,0.5]") — pass arrays through as JSON.
            let color: serde_json::Value =
                serde_json::from_str(&args[1]).unwrap_or_else(|_| json!(args[1]));
            let mut req = json!({"cmd": "flash", "color": color});
            if let Some(ms) = args.get(2).and_then(|s| s.parse::<u64>().ok()) {
                req["duration_ms"] = json!(ms);
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some("flash") => {
            eprintln!("usage: hypreffectsd flash <color> [duration_ms]");
            ExitCode::FAILURE
        }
        Some("capture") => {
            let mut req = json!({"cmd": "capture"});
            if args.len() == 2 && args[1] == "toplevel" {
                req["toplevel"] = json!(true);
                return ExitCode::from(api::run_client(&req) as u8);
            }
            if args.len() == 3 && args[1] == "workspace" {
                req["workspace"] = json!(args[2]);
                return ExitCode::from(api::run_client(&req) as u8);
            }
            if args.len() == 5 {
                let nums: Result<Vec<i64>, _> = args[1..5].iter().map(|s| s.parse::<i64>()).collect();
                match nums {
                    Ok(n) if n[2] > 0 && n[3] > 0 => {
                        req["rect"] = json!({"x": n[0], "y": n[1], "w": n[2], "h": n[3]});
                    }
                    _ => {
                        eprintln!("usage: hypreffectsd capture [x y w h]");
                        return ExitCode::FAILURE;
                    }
                }
            } else if args.len() != 1 {
                eprintln!("usage: hypreffectsd capture [x y w h]");
                return ExitCode::FAILURE;
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some("ghost") if args.len() >= 2 => {
            let tex = match args[1].parse::<u64>() {
                Ok(t) => t,
                Err(_) => {
                    eprintln!("usage: hypreffectsd ghost <tex> [ms]");
                    return ExitCode::FAILURE;
                }
            };
            let mut req = json!({"cmd": "play", "anim": "ghost", "tex": tex});
            if let Some(ms) = args.get(2).and_then(|s| s.parse::<u64>().ok()) {
                req["duration_ms"] = json!(ms);
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some("ghost") => {
            eprintln!("usage: hypreffectsd ghost <tex> [ms]");
            ExitCode::FAILURE
        }
        Some("tornado") if args.len() >= 2 => match args[1].parse::<u64>() {
            Ok(tex) => {
                let mut req = json!({"cmd": "play", "anim": "tornado", "tex": tex});
                if let Some(ms) = args.get(2).and_then(|s| s.parse::<u64>().ok()) {
                    req["duration_ms"] = json!(ms);
                }
                ExitCode::from(api::run_client(&req) as u8)
            }
            Err(_) => {
                eprintln!("usage: hypreffectsd tornado <tex> [ms]");
                ExitCode::FAILURE
            }
        },
        Some("tornado") => {
            eprintln!("usage: hypreffectsd tornado <tex> [ms]");
            ExitCode::FAILURE
        }
        Some("close") => {
            let mut req = json!({"cmd": "close"});
            if let Some(ms) = args.get(1).and_then(|s| s.parse::<u64>().ok()) {
                req["duration_ms"] = json!(ms);
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some("puddle") => {
            let mut req = json!({"cmd": "puddle"});
            if let Some(ms) = args.get(1).and_then(|s| s.parse::<u64>().ok()) {
                req["duration_ms"] = json!(ms);
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some("lava") => {
            let mut req = json!({"cmd": "close", "effect": "lava"});
            if let Some(ms) = args.get(1).and_then(|s| s.parse::<u64>().ok()) {
                req["duration_ms"] = json!(ms);
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some("tidal") => {
            let mut req = json!({"cmd": "close", "effect": "tidal"});
            if let Some(ms) = args.get(1).and_then(|s| s.parse::<u64>().ok()) {
                req["duration_ms"] = json!(ms);
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some("config") => match args.get(1).map(String::as_str) {
            Some("init") => {
                let path = config::Config::path();
                if path.exists() {
                    println!("{} exists; left alone", path.display());
                    return ExitCode::SUCCESS;
                }
                if let Some(dir) = path.parent()
                    && let Err(e) = std::fs::create_dir_all(dir)
                {
                    eprintln!("hypreffectsd: cannot create {}: {e}", dir.display());
                    return ExitCode::FAILURE;
                }
                match std::fs::write(&path, config::Config::template(&crate::anim::close_effects(), crate::anim::morph::MORPH_EFFECTS)) {
                    Ok(()) => println!("wrote {}", path.display()),
                    Err(e) => {
                        eprintln!("hypreffectsd: cannot write {}: {e}", path.display());
                        return ExitCode::FAILURE;
                    }
                }
                ExitCode::SUCCESS
            }
            Some("print") => {
                let path = config::Config::path();
                match config::Config::load() {
                    Ok(c) => {
                        let text = std::fs::read_to_string(&path).unwrap_or_else(|_| "# (no file — these are the defaults)
".into());
                        print!("{text}");
                        println!("# effective close list: {:?}", config::Config::effective_list(&c.close, &crate::anim::close_effects()));
                    }
                    Err(e) => eprintln!("hypreffectsd: {e}"),
                }
                ExitCode::SUCCESS
            }
            _ => {
                eprintln!("usage: hypreffectsd config init | print");
                ExitCode::FAILURE
            }
        },
        Some("preview") => {
            let usage = "usage: hypreffectsd preview <effect> [ms]  — play a close effect over the focused window without closing it";
            let Some(effect) = args.get(1) else {
                eprintln!("{usage}");
                return ExitCode::FAILURE;
            };
            let mut req = json!({"cmd": "preview", "effect": effect});
            if let Some(ms) = args.get(2).and_then(|s| s.parse::<u64>().ok()) {
                req["duration_ms"] = json!(ms);
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some(cmd @ ("portal" | "fire")) => {
            let mut req = json!({"cmd": "close", "effect": cmd});
            if let Some(ms) = args.get(1).and_then(|s| s.parse::<u64>().ok()) {
                req["duration_ms"] = json!(ms);
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some(cmd @ ("float" | "swap")) => {
            let mut req = json!({"cmd": cmd});
            if cmd == "swap" {
                let Some(dir) = args.get(1) else {
                    eprintln!("usage: hypreffectsd swap <left|right|up|down> [ms]");
                    return ExitCode::FAILURE;
                };
                req["direction"] = json!(dir);
            }
            let ms_at = if cmd == "swap" { 2 } else { 1 };
            if let Some(ms) = args.get(ms_at).and_then(|s| s.parse::<u64>().ok()) {
                req["duration_ms"] = json!(ms);
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some("workspace") => {
            // Routed: the keybind asks the daemon to switch. A routed
            // keybind must still switch when the daemon is down, or
            // when it cannot (a compositor without the effect): one
            // try, then the compositor's own focus.
            // `--move`: the focused window goes to the destination and
            // the view follows (SUPER+SHIFT+N).
            let (follow, rest) = match args.get(1).map(String::as_str) {
                Some("--move") => (true, &args[2..]),
                _ => (false, &args[1..]),
            };
            let Some(target) = rest.first() else {
                eprintln!("usage: hypreffectsd workspace [--move] <m+1|m-1|previous_per_monitor|N|name>");
                return ExitCode::FAILURE;
            };
            let mut req = json!({"cmd": "workspace", "target": target});
            if follow {
                req["move"] = json!(true);
            }
            if let Some(code) = api::try_client(&req) {
                return ExitCode::from(code as u8);
            }
            eprintln!("hypreffectsd: not running — switching the plain way");
            if follow {
                // The window goes first, as the bind means it to.
                if let Ok(w) = adapter().focused_window() {
                    let _ = adapter().move_window_silent(&w.address, target);
                }
            }
            let ok = adapter().focus_workspace(target).is_ok();
            ExitCode::from(!ok as u8)
        }
        Some("cube") => {
            // The interactive cube: the pointer turns it. `--drag` is the
            // mouse-bind form — the press that ran this command is
            // already holding the cube.
            let req = json!({"cmd": "cube", "drag": args.get(1).map(String::as_str) == Some("--drag")});
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some("reveal-all") => {
            // Needs no daemon: this is the failsafe a dead daemon's
            // unit runs.
            let n = adapter().reveal_all_hidden();
            println!("revealed {n} hidden window(s)");
            ExitCode::SUCCESS
        }
        Some("stash") => {
            let mut req = json!({"cmd": "stash"});
            if let Some(ms) = args.get(1).and_then(|s| s.parse::<u64>().ok()) {
                req["duration_ms"] = json!(ms);
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some("open") => {
            let mut req = json!({"cmd": "open"});
            if let Some(addr) = args.get(1) {
                if addr.starts_with("0x") {
                    req["address"] = json!(addr);
                } else if let Ok(ms) = addr.parse::<u64>() {
                    req["duration_ms"] = json!(ms);
                }
            }
            ExitCode::from(api::run_client(&req) as u8)
        }
        Some("release") if args.len() == 2 => match args[1].parse::<u64>() {
            Ok(t) => ExitCode::from(api::run_client(&json!({"cmd": "release", "tex": t})) as u8),
            Err(_) => {
                eprintln!("usage: hypreffectsd release <tex>");
                ExitCode::FAILURE
            }
        },
        Some("status") => ExitCode::from(api::run_client(&json!({"cmd": "status"})) as u8),
        Some("stop") => ExitCode::from(api::run_client(&json!({"cmd": "stop"})) as u8),
        Some("shutdown") => ExitCode::from(api::run_client(&json!({"cmd": "shutdown"})) as u8),
        Some("debugrender") => {
            // debugrender <style> <progress> <time_s> <duration> <out.ppm>
            // Offline single-frame shader render — no daemon, no overlay,
            // no windows. The shader look-dev rig.
            let usage = "usage: hypreffectsd debugrender <style> <progress 0..1> <time_s> <duration_s> <out.ppm>\nstyles: lava | lava-only | tidal | portal | genie";
            let (style, progress, t, d, out) = match (args.get(1), args.get(2), args.get(3), args.get(4), args.get(5)) {
                (Some(s), Some(pr), Some(ti), Some(du), Some(o)) => {
                    let (pr, ti, du) = match (pr.parse::<f32>(), ti.parse::<f32>(), du.parse::<f32>()) {
                        (Ok(pr), Ok(ti), Ok(du)) => (pr, ti, du),
                        _ => { eprintln!("{usage}"); return ExitCode::FAILURE; }
                    };
                    (s.clone(), pr, ti, du, PathBuf::from(o))
                }
                _ => { eprintln!("{usage}"); return ExitCode::FAILURE; }
            };
            ExitCode::from(debugrender::run(&style, progress, t, d, &out) as u8)
        }
        Some("-h" | "--help" | "help") => {
            print!("{}", HELP.replace("{version}", env!("CARGO_PKG_VERSION")));
            ExitCode::SUCCESS
        }
        Some("--version" | "version") => {
            println!("hypreffectsd {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("hypreffectsd: unknown command {other:?}\n\n{}", HELP.replace("{version}", env!("CARGO_PKG_VERSION")));
            ExitCode::FAILURE
        }
    }
}

/// The daemon: bind the API socket, then loop wayland sessions until a
/// Shutdown request. A dead compositor connection (hyprland restart,
/// session end) is retried with a short backoff.
fn daemon() -> ExitCode {
    let path = api::socket_path();
    let listener = match api::bind_socket(&path) {
        Ok(l) => l,
        Err(e) => {
            log::error!("cannot bind {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
    };
    log::info!("hypreffectsd {} listening on {}", env!("CARGO_PKG_VERSION"), path.display());

    loop {
        let session_listener = match listener.try_clone() {
            Ok(l) => l,
            Err(e) => {
                log::error!("cannot clone listener: {e}");
                return ExitCode::FAILURE;
            }
        };
        // The composition root: the one place outside the adapter that
        // names it. Everything below talks to the Compositor trait.
        match wayland::run_session(session_listener, Box::new(adapter())) {
            Ok(wayland::LoopExit::Shutdown) => break,
            Ok(reason) => {
                log::warn!("wayland session ended ({reason:?}); reconnecting in 1 s");
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            Err(e) => {
                log::error!("wayland session failed: {e}; reconnecting in 1 s");
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
    }

    let _ = std::fs::remove_file(&path);
    log::info!("hypreffectsd stopped");
    ExitCode::SUCCESS
}
