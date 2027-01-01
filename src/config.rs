// SPDX-FileCopyrightText: 2026 Brian Rook
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Per-action effect lists — the user's half of the effect system.
//!
//! `~/.config/hypreffectsd/config.toml`. An action's `effects` is what it
//! picks from and `pick` says how; an explicit effect on the socket
//! (`hypreffectsd lava`, `{"Close": {"effect": "fire"}}`) always wins
//! over the list. Read on every request: it is a few hundred bytes, and
//! "always fresh" beats a reload command and a file watcher.
//!
//! ```toml
//! [close]
//! effects = ["genie", "lava", "tidal", "portal", "fire"]
//! pick = "random"        # random | cycle | first
//! duration_ms = 2000     # optional; the effect's own default otherwise
//! ```
//!
//! A missing file is the default: every effect a close can run, picked
//! at random without repeating the previous one. An effect the daemon
//! does not have is dropped with a warning; an empty list after that is
//! the default list. The table for an action the daemon cannot do yet
//! (`open`, `float`, …) is read and kept, nothing more.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// How an action picks from its list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Pick {
    /// Uniform at random, never the previous pick twice when the list
    /// has more than one entry.
    #[default]
    Random,
    /// Round robin.
    Cycle,
    /// The first entry, every time.
    First,
}

/// One action's list.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ActionList {
    /// Effect names as the socket API spells them. Empty = the default
    /// list for the action.
    #[serde(default)]
    pub effects: Vec<String>,
    #[serde(default)]
    pub pick: Pick,
    /// Applied when the request carries no duration of its own.
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

impl Default for ActionList {
    fn default() -> Self {
        Self { effects: Vec::new(), pick: Pick::Random, duration_ms: None }
    }
}

/// The whole file. Tables for actions the daemon cannot do yet are
/// accepted so the file can be written ahead of the code.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub close: ActionList,
    pub float: ActionList,
    pub swap: ActionList,
    /// Dragging a window (no key of its own: SUPER+left button, the
    /// compositor's own drag, watched by the daemon).
    pub drag: ActionList,
    /// The cloth's material, at hyprimate's defaults.
    pub cloth: ClothParams,
    /// The smoke's material, at hyprimate's defaults.
    pub smoke: SmokeParamsConfig,
    /// The workspace rotation's gap, at hyprimate's defaults.
    pub rotation: RotationParams,
    /// The interactive cube.
    pub cube: CubeParamsConfig,
    /// A workspace switch (routed: the keybinds call `hypreffectsd
    /// workspace …`). Empty = slide.
    pub workspace: ActionList,
}

/// hyprimate's smoke parameters for a close, with its defaults
/// (`wasm-smoke/effect.json`: the `cfg_*` set a close uses).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct SmokeParamsConfig {
    /// Turbulence of the close itself (hyprimate: `cfg_transit_turbulence`).
    pub turbulence: f64,
    /// How far a moving window turns to smoke; a close leaves it at rest.
    pub strength: f64,
    /// How long shed smoke stays (hyprimate: `cfg_trail`).
    pub trail: f64,
    /// How quickly loose smoke reforms (hyprimate: `cfg_reform`).
    pub reform: f64,
    pub settle_speed: f64,
    /// Size of the contracted mass, 0..1 (hyprimate: `cfg_mass`).
    pub mass: f64,
    pub roundness: f64,
    /// Dye density, 0.25..2 (hyprimate: `cfg_density`).
    pub density: f64,
    /// How far the seeded pattern wanders between closes (0: none).
    pub variation: f64,
}

impl Default for SmokeParamsConfig {
    fn default() -> Self {
        SmokeParamsConfig {
            turbulence: 0.65,
            strength: 0.85,
            trail: 0.65,
            reform: 0.48,
            settle_speed: 1.0,
            mass: 0.45,
            roundness: 0.7,
            density: 1.0,
            variation: 0.5,
        }
    }
}

/// What fills the gap between the rotation's walls (hyprimate:
/// `gap_fill_style`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GapFill {
    /// The outgoing side's background stands still; a different
    /// incoming one rotates in with its windows.
    Still,
    /// The incoming background stretches across.
    Morph,
    /// Blurred, enlarged copies of both backgrounds, blended.
    Wallpaper,
    /// A flat colour.
    Background,
}

impl GapFill {
    /// The shader's `gap_fill_style`.
    pub fn style(self) -> i32 {
        match self {
            GapFill::Morph => 0,
            GapFill::Background => 1,
            GapFill::Wallpaper => 2,
            GapFill::Still => 3,
        }
    }
}

/// hyprimate's rotation parameters, at its defaults and the look Brian
/// ran (`gap_fill_style = "still"`, `keep_overlays_static = true`: the
/// bars stay put, which the daemon does by leaving their band to the
/// real bars).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct RotationParams {
    pub gap_fill: GapFill,
    /// The gap's colour for `background`, 0..1 (hyprimate:
    /// `gap_fill_color`, opaque).
    pub gap_color: [f64; 3],
    /// The blur for `wallpaper`, in buffer pixels (hyprimate:
    /// `gap_fill_blur`, at most 64).
    pub blur: f64,
}

impl Default for RotationParams {
    fn default() -> Self {
        RotationParams { gap_fill: GapFill::Still, gap_color: [0.0; 3], blur: 0.0 }
    }
}

/// The interactive cube: how far back, how a drag maps to a turn, and
/// its timings.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct CubeParamsConfig {
    /// How far back the camera goes when the cube is up, 0..1.
    pub zoom: f64,
    /// How far toward the corner of the die the camera sits while the
    /// cube is up, 0..1. 1 is over the corner, as a die on a table: the
    /// face it would land on and its neighbours around it. It rises
    /// with the zoom-out and gives way as it lands.
    pub corner: f64,
    /// Pixels of a drag that turn the cube one side, or roll it a
    /// quarter turn onto its top or bottom.
    pub px_per_face: f64,
    pub enter_ms: u64,
    pub snap_ms: u64,
    /// How long the cube stays flat on the new face after the switch:
    /// the compositor's own workspace animation plays underneath.
    pub hold_ms: u64,
    /// Seconds without input before the cube selects the face in front
    /// by itself — long, so the wheel can keep it up to be looked at
    /// between notches.
    pub idle_s: u64,
    /// Two clicks closer together than this, ms, select the face in
    /// front. One click never does.
    pub double_click_ms: u64,
    /// While the cube is up, the faces on screen show their windows as
    /// they are now, not as they were at raise. Only what changes is
    /// copied, and a face that keeps still is asked less and less
    /// often.
    pub live: bool,
}

impl Default for CubeParamsConfig {
    fn default() -> Self {
        let p = crate::anim::cube::CubeParams::default();
        CubeParamsConfig {
            zoom: p.zoom as f64,
            corner: p.corner as f64,
            px_per_face: p.px_per_face as f64,
            enter_ms: p.enter_ms,
            snap_ms: p.snap_ms,
            hold_ms: p.hold_ms,
            idle_s: p.idle_s,
            double_click_ms: p.double_click_ms,
            live: p.live,
        }
    }
}

impl From<CubeParamsConfig> for crate::anim::cube::CubeParams {
    fn from(c: CubeParamsConfig) -> Self {
        crate::anim::cube::CubeParams {
            zoom: c.zoom as f32,
            corner: c.corner as f32,
            px_per_face: c.px_per_face as f32,
            enter_ms: c.enter_ms,
            snap_ms: c.snap_ms,
            hold_ms: c.hold_ms,
            idle_s: c.idle_s,
            double_click_ms: c.double_click_ms,
            live: c.live,
        }
    }
}

/// hyprimate's movement parameters for the drag cloth, with its
/// defaults, plus how long the window holds still before the sheet
/// returns to flat.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct ClothParams {
    /// How much of every move the body is left behind (0..1.5).
    pub strength: f64,
    /// Speed-driven billowing (0..1).
    pub flutter: f64,
    /// Shadow strength on folds (0..1).
    pub shading: f64,
    /// How much the pleat phase wanders between drags (0..1).
    pub variation: f64,
    /// Highlighting of folds turned towards the light (0..1).
    pub shine: f64,
    /// Sag (0..3).
    pub gravity: f64,
    /// Quiet this long and the sheet returns to flat (hyprimate: 500).
    pub settle_ms: u64,
    /// The cloth shows the window as it is now, not as it was when the
    /// drag began: a video keeps playing on it. Only a change costs a
    /// frame.
    pub live: bool,
}

impl Default for ClothParams {
    fn default() -> Self {
        ClothParams {
            strength: 0.65,
            flutter: 0.5,
            shading: 0.7,
            variation: 0.5,
            shine: 0.0,
            gravity: 1.0,
            settle_ms: 500,
            live: true,
        }
    }
}

/// What an action decided to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub effect: String,
    pub duration_ms: Option<u64>,
    /// The index in the effective list, to remember for the next pick.
    pub index: usize,
}

impl Config {
    pub fn path() -> PathBuf {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"));
        base.join("hypreffectsd").join("config.toml")
    }

    /// The file, or the default when there is none. A file that does not
    /// parse is an error the caller logs — never a silent default.
    pub fn load() -> Result<Config, String> {
        let path = Self::path();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        toml::from_str::<Config>(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The file as `config init` writes it: every effect the daemon has,
    /// with the comments that explain it.
    pub fn template(available: &[&str], morph: &[&str]) -> String {
        let list = available
            .iter()
            .map(|e| format!("\"{e}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let morph = morph
            .iter()
            .map(|e| format!("\"{e}\""))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "# hypreffectsd — effect lists per action.\n\
            # Read on every request; edit freely. An explicit effect on the\n\
            # command (`hypreffectsd lava`) always beats the list.\n\n\
            [close]\n\
            # What a bare `hypreffectsd close` (SUPER+Q) picks from.\n\
            effects = [{list}]\n\n\
            # random — never the same one twice in a row\n\
            # cycle — round robin\n\
            # first  — always the first in the list\n\
            pick = \"random\"\n\n\
            # Optional: a duration for every effect here, in ms. Leave it out\n\
            # and each effect takes its own default (genie 2000, fire 1500,\n\
            # portal 1250 …).\n\
            # duration_ms = 2000\n\n\
            [float]\n\
            # SUPER+T: the window glides (or travels as cloth) from its old\n\
            # rect to the new one while the real one hides.\n\
            effects = [{morph}]\n\
            pick = \"random\"\n\n\
            [swap]\n\
            # SUPER+SHIFT+arrows: the same, to the neighbour's place.\n\
            effects = [{morph}]\n\
            pick = \"random\"\n\n\
            [drag]\n\
            # SUPER+left button: the window becomes cloth while it is dragged\n\
            # (the compositor's own drag; the daemon watches and follows).\n\
            effects = [\"cloth\"]\n\n\
            [cloth]\n\
            # hyprimate's material, at its defaults. strength: how much of\n\
            # every move the body is left behind. flutter: billowing with\n\
            # speed. shading: shadow in the folds (0 draws it unlit).\n\
            strength = 0.65\n\
            flutter = 0.5\n\
            shading = 0.7\n\
            variation = 0.5\n\
            shine = 0.0\n\
            gravity = 1.0\n\
            # Quiet this long (ms) and the sheet returns to flat. live:\n\
            # the cloth shows the window as it is now — a video keeps\n\
            # playing on it.\n\
            settle_ms = 500\n\
            live = true\n\n\
            [smoke]\n\
            # hyprimate's smoke, as a close (put \"smoke\" in [close]). The\n\
            # window breaks down from its rim into a swirling mass that\n\
            # thins away. turbulence: the close's own churning. mass:\n\
            # how much the mass contracts. density: 0.25..2. variation:\n\
            # 0 makes every close unravel from the same place.\n\
            turbulence = 0.65\n\
            strength = 0.85\n\
            trail = 0.65\n\
            reform = 0.48\n\
            settle_speed = 1.0\n\
            mass = 0.45\n\
            roundness = 0.7\n\
            density = 1.0\n\
            variation = 0.5\n\n\
            [workspace]\n\
            # A workspace switch: the old view leaves the screen — slide\n\
            # (out the way it came), smoke (dissolves), or rotation (the\n\
            # old view swings out as the new swings in). Routed: the\n\
            # keybinds call \"hypreffectsd workspace …\".\n\
            effects = [\"slide\"]\n\
            pick = \"random\"\n\n\
            [rotation]\n\
            # hyprimate's gap_fill_style and friends, for the rotation.\n\
            gap_fill = \"still\"\n\
            gap_color = [0.0, 0.0, 0.0]\n\
            blur = 0.0\n\n\
            [cube]\n\
            # The interactive cube (SUPER+SHIFT+left drag): the workspaces\n\
            # on the big faces of a die with its corners cut off, as a\n\
            # soccer ball is — four hexagons, six octagons, eight\n\
            # hexagons, twelve decagons, and between them the solid above\n\
            # with a face to spare; the little faces where the corners\n\
            # were are blank — each big face its workspace stretched to\n\
            # fit it, any face turnable to the front. SUPER+Q in cube space closes the window\n\
            # under the pointer, on its face, and a workspace that\n\
            # empties goes: the solid re-forms around what is left. The\n\
            # faces are the workspaces with something on them (and the\n\
            # one you are on). zoom: how far back the camera goes, 0..1.\n\
            # corner: how far toward the cut corner of the die the camera\n\
            # sits while the cube is up, 0..1 — over the corner, as a die\n\
            # on a table, the face it would land on and its neighbours\n\
            # around it; square-on, a cube is a rectangle with a lid.\n\
            # px_per_face: a drag that long turns it one face. The wheel\n\
            # steps and the cube stays up; a drag's release snaps to the\n\
            # nearest face and stays; a double-click selects. idle_s:\n\
            # seconds without input before it selects the face in front\n\
            # by itself. live: while the cube is up, the faces on screen\n\
            # show their windows as they are now; only what changes is\n\
            # copied.\n\
            zoom = 0.5\n\
            corner = 1.0\n\
            px_per_face = 360.0\n\
            enter_ms = 350\n\
            snap_ms = 300\n\
            hold_ms = 250\n\
            idle_s = 30\n\
            double_click_ms = 400\n\
            live = true\n"
        )
    }

    /// The list an action actually picks from: its configured names
    /// minus the ones this daemon cannot run, or everything it can when
    /// nothing is configured (or nothing survives).
    pub fn effective_list(action: &ActionList, available: &[&str]) -> Vec<String> {
        if action.effects.is_empty() {
            return available.iter().map(|s| s.to_string()).collect();
        }
        let kept: Vec<String> = action
            .effects
            .iter()
            .filter(|n| {
                let known = available.contains(&n.as_str());
                if !known {
                    log::warn!("config: unknown effect {n:?} in the list; skipping it ({})", available.join(", "));
                }
                known
            })
            .cloned()
            .collect();
        if kept.is_empty() {
            log::warn!("config: the list has no effect this daemon can run; using all of them");
            return available.iter().map(|s| s.to_string()).collect();
        }
        kept
    }

    /// Pick for `action` among `available` (the effects the daemon can
    /// run for it), remembering `last` (the previous index into the
    /// effective list).
    pub fn choose(&self, action: &ActionList, available: &[&str], last: Option<usize>) -> Result<Choice, String> {
        let effective = Self::effective_list(action, available);
        let n = effective.len();
        if n == 0 {
            return Err("no effects available".into());
        }
        let index = match (action.pick, last) {
            (Pick::First, _) => 0,
            (Pick::Cycle, Some(l)) => (l + 1) % n,
            (Pick::Cycle, None) => 0,
            // Random, without the previous one when there is a choice.
            (Pick::Random, Some(l)) if n > 1 => {
                let r = draw() % (n - 1);
                if r >= l % n { r + 1 } else { r }
            }
            (Pick::Random, _) => draw() % n,
        };
        Ok(Choice { effect: effective[index].clone(), duration_ms: action.duration_ms, index })
    }
}

/// A per-call random number from the nanosecond clock — the same source
/// the library effects seed from. Not a PRNG; a dice roll is all this is.
fn draw() -> usize {
    use std::time::UNIX_EPOCH;
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.subsec_nanos() as usize) ^ (d.as_secs() as usize * 2654435761))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: &[&str] = &["genie", "lava", "tidal", "portal", "fire"];

    #[test]
    fn a_missing_file_is_the_default() {
        // The default list is empty, which means "everything", picked
        // at random.
        let c = Config::default();
        let ch = c.choose(&c.close, ALL, None).unwrap();
        assert!(ALL.contains(&ch.effect.as_str()));
    }

    #[test]
    fn the_file_parses_and_unknown_names_are_dropped() {
        let c: Config = toml::from_str(
            r#"
            [close]
            effects = ["portal", "teleport", "fire"]
            pick = "cycle"
            duration_ms = 2500
        "#,
        )
        .unwrap();
        let a = chatty(&c);
        assert_eq!(a.pick, Pick::Cycle);
        let first = c.choose(&a, ALL, None).unwrap();
        assert_eq!(first.effect, "portal");
        assert_eq!(first.duration_ms, Some(2500));
        let second = c.choose(&a, ALL, Some(first.index)).unwrap();
        assert_eq!(second.effect, "fire");
        let third = c.choose(&a, ALL, Some(second.index)).unwrap();
        assert_eq!(third.effect, "portal");
    }

    #[test]
    fn random_never_repeats_while_it_has_a_choice() {
        let c: Config = toml::from_str(r#"[close]
            effects = ["a", "b"]
            pick = "random""#)
        .unwrap();
        let a = chatty(&c);
        // Both names are "unknown" to ALL, so this exercises the
        // fallback list; use a matching availability instead.
        let ab = &["a", "b"];
        for l in 0..2 {
            for _ in 0..50 {
                let ch = c.choose(&a, ab, Some(l)).unwrap();
                assert_ne!(ch.index, l, "random repeated the previous pick");
            }
        }
    }

    #[test]
    fn first_is_first() {
        let c: Config = toml::from_str(r#"[close]
            effects = ["fire", "genie"]
            pick = "first""#)
        .unwrap();
        let a = chatty(&c);
        assert_eq!(c.choose(&a, ALL, Some(1)).unwrap().effect, "fire");
    }

    #[test]
    fn a_broken_file_is_an_error_not_a_default() {
        assert!(toml::from_str::<Config>("[close]\neffects = [").is_err());
    }

    #[test]
    fn the_template_parses() {
        let t = Config::template(ALL, &["glide", "cloth"]);
        let c: Config = toml::from_str(&t).unwrap();
        assert_eq!(c.close.effects.len(), ALL.len());
        assert_eq!(c.close.pick, Pick::Random);
    }

    fn chatty(c: &Config) -> ActionList {
        c.close.clone()
    }
}
