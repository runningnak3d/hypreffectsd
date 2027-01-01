# hypreffectsd

**A GPU animation overlay daemon for Hyprland.** A transparent fullscreen
overlay lives above your desktop; a Wayland client captures windows with
screencopy and replays their pixels through WGSL shaders. Windows don't
close — they are **sucked into a tornado, corkscrewing into a drain**,
**melt into a pool of lava** while flames lick off the crust, **washed
away by a tidal wave** crashing in from the monitor's far edge, or
**shrunk into a swirling green portal** — while an invisible ghost
placeholder holds their tile so the layout never moves.

| the tornado | the lava melt |
|---|---|
| ![the tornado close: the window corkscrews into a funnel drain while streamers swirl](docs/tornado.gif) | ![the lava melt close: the window drips and is pulled down into the pool in long sheets while flames rise off the crust](docs/melt.gif) |
| **the portal** (Burn-My-Windows' own) | **fire** (Burn-My-Windows' own) |
| ![the portal close: the window is sucked toward its centre, then a green swirling portal holds alone and closes](docs/portal.gif) | ![the fire close: a burn front sweeps down the window, the flames cool to embers and fade](docs/fire.gif) |
| the tidal wave | the cloth morph (float / swap) |
| ![the tidal close: a breaking wave sweeps across the window and drains](docs/tidal.gif) | ![the cloth morph: a window travels from one half of the screen to the other like fabric picked up by its leading edge](docs/morph-cloth.gif) |

Every GIF but the tornado is rendered by the headless rig
(`debugrender`) on its procedural dark window — live uniforms, true
colours, real-time pacing — so a README never shows a frame the
desktop would not.

**Want to help, or just to know how it is put together?**
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) is the map: where
everything lives, the one loop, the compositor seam, every action
chain with its promises and its ways out, the build-time shader
pipeline, and how to test without anyone's desktop.

```
SUPER+Q       →  capture → cloth sheet (pixel-identical) → ghost placeholder
                 → target dies under the sheet → pour: the sheet corkscrews
                 around the funnel into the drain → ghost released (or it
                 stays resident, invisibly holding an emptied workspace)

SUPER+CTRL+Q  →  the same close, but lava: a crusty pool forms at the
                 window's bottom edge, the window chars and liquefies
                 into it behind a climbing melt line, flames rise off
                 the crust, the pool drains away
```

Works today on Hyprland 0.57. The overlay layer (layer-shell +
screencopy) is wlroots-family portable; the window choreography uses
Hyprland's Lua bridge.

---

## How it works

One daemon, one Wayland connection, one wgpu surface, one thread.

**The overlay.** A `zwlr_layer_shell_v1` surface on the top layer —
fullscreen, transparent, zero keyboard interactivity, empty input
region. wgpu (Vulkan) renders to it. When idle the daemon renders one
transparent frame and blocks: **zero CPU/GPU between animations.**
Animated frames are paced by a 16ms poll tick.

**Capture.** `zwlr_screencopy_v1` copies a rect (a window, or the whole
output) into a kernel-zeroed SHM pool, which uploads to a wgpu texture.
That texture *is* the window — the overlay's first frame is a
pixel-identical copy drawn at the window's exact rect, so the handoff
from "real window" to "animation" is invisible.

**The close flow** (SUPER+Q, or `close` on the socket):

1. **Capture** the focused window → present the cloth sheet: a
   pixel-identical ghost of the window at its exact rect.
2. **Map the ghost placeholder** — a transparent toplevel owned by
   hypreffectsd itself. Dwindle splits the focused tile, so the ghost
   lands *inside* the old rect, invisible under the sheet. The ghost
   requests client-side decorations and carries a window rule
   (`no_blur`, `no_shadow`, `border_size 0`, `rounding 0`) — it is
   completely invisible.
3. **Vanish the target.** Focus is handed back to the target (verified
   by class — the compositor's close dispatcher ignores addresses and
   acts on the focused window), then it is closed. On its death the
   compositor's refocus lands on the ghost: **the tile geometry never
   changes, the view never moves, and no neighbor flows in.**
4. **The pour.** The sheet drains into a funnel at the bottom of the
   screen — bottom rows first, the whole sheet corkscrewing, the
   content winding around the funnel in helical loops, accelerating
   into the throat.
5. **The endgame.** If other windows remain, the ghost releases and the
   reflow happens once, as the finale. If the workspace is now empty,
   the ghost **stays as a resident**: it holds the workspace open so
   Hyprland never bounces the view away. You end on your empty
   wallpapered workspace; the resident releases itself the moment a
   window opens there, or when you switch away.

**Workspace scoping.** The daemon subscribes to Hyprland's event socket
(`socket2`). Storms are bound to their target workspace: if you switch
away mid-pour, the overlay hides (renders clear); switch back and it
resumes within one tick.

**Ghost-focused close, and why.** The compositor's Lua bridge ignores
addresses on `close`/`signal` — they act on the *focused* window. The
close chain therefore always direction-refocuses the target (the ghost
is adjacent by construction), verifies focus by class, closes, and
verifies the death — retrying, degrading (destroy ghost →
kill-under-sheet), and finally cancelling with an error rather than
claiming a false success.

---

## The lava melt

The second close style (`lava` on the socket, SUPER+CTRL+Q in Omarchy).
Same capture/ghost/lifecycle machinery as the pour, different
shader — `shaders/lava.wgsl`, three pieces painted in painter's order:

1. **The pool** — a shallow (~48px) crusty lava lake at the *closing
   window's own* bottom edge: worley crust plates over molten flow,
   blisters that swell and pop, fed-brightness while the melt pours in.
2. **The melt** — a line that climbs the window from the pool surface
   to the top edge. A narrow conversion band rides the line: content
   dims, chars to ember red, **droops** (the source span compresses, so
   features slide down and stretch — never mirror), and breaks up with
   noise. Rows below the line are gone; above the band the window is
   intact. At any instant only ~10% of the window is in transition.
3. **The flames** — 48 squat tongues rooted in the crust, evenly
   slotted across the pool: white-hot core → orange → red tip, spine
   licking sideways with height, per-flame lean, ember sparks breaking
   off near the tips. Constrained to the closing window's rect.

At the end the crust roasts over, dims, and drains below the window
edge. There is a pool-only look-dev mode — `hypreffectsd puddle` —
that pins the pool at steady state fullscreen (well, bottom-strip) so
you can tune the crust without melting a window every time.

---

## The tidal wave

The third close style (`tidal` on the socket). A breaking wave sweeps
horizontally across the closing window: a curling crest with a ragged
white foam band, the content behind it refracting through the water,
tinting blue-teal and dissolving, then the whole body drains off the
bottom edge. Spray droplets arc ahead of the crest.

**Direction rule** — the wave enters from the monitor edge *farther*
from the closing window and crashes onto the near edge:

- lone window: the gaps tie, so the entry side is a coin flip
- two windows 50/50: the left window's wave comes from the right
  (and vice versa) — it washes in from the neighbor's side
- many windows: it enters at the far monitor edge and sweeps across
  the row toward the crowded near edge

No layout detection needed: `gap_left = rect.x`,
`gap_right = W - (rect.x + rect.w)` and the shader picks the wider
one — the geometry *is* the neighbor logic.

---

## The portal

The fourth close style (`portal` on the socket) — **Burn-My-Windows'
own Portal, not a re-imagining of it**: their `portal.frag` is compiled
at build time (see [Library effects](#library-effects)) and runs on
their timeline. A green swirling portal snaps open in the centre of
the closing window over 0.4 s while the window is sucked into it over
0.35 s — scaled, squished, tilted and faded — then the portal swirls
alone and closes over the last 0.4 s of the duration. At the default
1250 ms the hold is just under half a second; `hypreffectsd portal
4000` gives it three. The earlier hand port (eat-from-the-edges, a
25 % portal, fraction-based pacing) is gone — Brian's verdict on this
one was "nailed it out of the park", and it kept neither the timeline
nor the detail of the original.

---

## Library effects

`resources/bmw/` holds Burn-My-Windows' shaders, copied unchanged from
upstream at the commit in `UPSTREAM_SHA` (GPL-3.0-or-later, © Simon
Schneegans). `build/bmw.rs` compiles them during `cargo build` — no
hand translation:

1. `common.glsl` + `<nick>.frag` is resolved to its GNOME variant.
2. Shimmed into the GLSL naga's front end takes: every plain uniform
   collected into **one** binding-0 block (the host's `hx_rect` /
   `hx_out` leading it at fixed offsets, bools as floats behind
   `#define`s), the sampler split into a texture at binding 1 and a
   sampler at binding 2 — which is the existing bind-group layout.
3. Parsed, validated, written back out as WGSL with the host's vertex
   stage appended, then **re-parsed by naga's WGSL front end** so a
   module only the GLSL path likes fails the build.
4. The block's member offsets — naga's layout is tight, *not* OpenGL's
   std140 — are read from the compiled module and emitted as constants
   (`crate::bmw::fire::U_SCALE` …).

**Twenty-nine of BMW's thirty-two effects run today**, at BMW's own
defaults (`resources/bmw/defaults.json` → `bmw_defaults.rs`, read out
of its schema and effect JS): Apparition, Aura Glow, Broken Glass, Doom,
Energize A/B, Fire, Focus, Glide, Glitch, Hexagon, Incinerate,
Materialize, Matrix, Mushroom, Paint Brush, Pixel Wheel/Wipe/ate,
Portal, RGB Warp, Shredder, Snap, T-Rex Attack, Team Rocket, TV, TV
Glitch, Venetian Blinds, Wisps. The three that do not are in
`resources/bmw/skip.txt` with the reason — *layered* effects that draw
the desktop behind the window with per-frame stage geometry (Aperture
Panels, Morph, Wormhole). Anything not listed there must compile; a new
upstream effect fails the build until it is ported or classified.

Five effects sample an image of their own (a font atlas, a brush, a
claw map…), embedded from `resources/bmw/img/` and decoded once on
first use; the bind-group layout has a fourth binding for it, which
every other effect fills with the dummy texture.

An effect whose actor BMW scales (Apparition ×2, Shredder ×2.5, Doom
to the floor) gets a larger quad with the window's texture stretched to
it, as BMW scales the window actor; `hx_quad` carries it. Uniform ring
slot: 512 B. `EffectAnim::port` (`src/anim/effect.rs`) fills any
effect's block by name from the generated slot table — widths included,
so a vec2 seed never lands in its neighbour's slot. Adding an effect is
its `.frag` and a line in `defaults.json`.

---

## Install

**Arch Linux, from a checkout** — `packaging/PKGBUILD` builds the git
tag `v0.2.0` (`cargo test` runs as the check), and installs the binary
to `/usr/bin/hypreffectsd` and a user unit to
`/usr/lib/systemd/user/`:

```sh
git clone https://github.com/runningnak3d/hypreffectsd
cd hypreffectsd/packaging && makepkg -si
systemctl --user enable --now hypreffectsd
```

**From source, for development:**

```sh
git clone https://github.com/runningnak3d/hypreffectsd
cd hypreffectsd
cargo build --release
cp packaging/hypreffectsd.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now hypreffectsd
```

Licensed **GPL-3.0-or-later** — see [LICENSE](LICENSE). The genie math
descends from [hyprimate](https://github.com/JustinBacher/hyprimate);
the dissolve/wave techniques draw on
[Burn-My-Windows](https://github.com/Schneegans/Burn-My-Windows)
(GPL-3.0-or-later), which keeps the whole effect pipeline
license-compatible for porting their shader math. The drag cloth is a
port of hyprimate's cloth solver, which is **Apache-2.0**; its license
and the provenance are in `resources/hyprimate/`.

Bind keys in your Hyprland config (Omarchy Lua style):

```lua
o.bind("SUPER Q", "Effect close",
       "~/Work/hypreffectsd/target/release/hypreffectsd close")
o.bind("SUPER + CTRL Q", "Effect lava close",
       "~/Work/hypreffectsd/target/release/hypreffectsd lava")
o.bind("SUPER + ALT Q", "Effect tidal close",
       "~/Work/hypreffectsd/target/release/hypreffectsd tidal")
o.bind("SUPER + SHIFT + CTRL Q", "Effect portal close",
       "~/Work/hypreffectsd/target/release/hypreffectsd portal")
```

`fire` is on the socket and the CLI (`hypreffectsd fire [ms]`) and has
no keybind — SUPER+Q does not need five of them. `hypreffectsd preview
<effect> [ms]` plays any close effect over the focused window
**without closing it** — for judging before binding.

## Morph actions: float, swap

The first actions beyond close: `float` toggles the focused window's
floating state, `swap <dir>` swaps it with a neighbour — and the
window's capture glides from where the window was to where the
compositor put it (`anim/morph.rs`, the `WinWin` shape: one window,
from → to). The real window is hidden under the glide and revealed
under its last frame. A swap moves **both** windows: the neighbour is
found by position first, captured too, hidden too, and its capture
travels to the target's old place at the same moment the target's
travels to its — neither one pops. Both get the same effect; the
target draws on top where the two cross. Two effects, picked the way a close's list picks:
`glide` (the capture moved and stretched on an ease-in-out) and
`cloth` (`shaders/morph.wgsl`: the sheet picked up by its leading
edge, a wave running front to back through it, each point lifting
toward the viewer mid-flight). `[float]` and `[swap]` tables in
`config.toml`; with none, a random pick that never repeats.

## Workspace transitions: routed

The workspace keybinds call `hypreffectsd workspace <target>` (in
`bindings.lua`: SUPER+TAB / SUPER+SHIFT+TAB / SUPER+CTRL+TAB / SUPER+
scroll, the selectors Omarchy's own binds use — `m+1`, `m-1`,
`previous_per_monitor`; and SUPER+1…0, which hand the daemon the same
workspace id Omarchy's `o.workspaces.focus` would). SUPER+SHIFT+1…0,
Omarchy's move-and-follow, call `hypreffectsd workspace --move <id>`:
the old view goes up as a sheet with the window still in it — a window
of the daemon's own on the old workspace (`hypreffectsd-sheet`), which
keeps that workspace from emptying (a focused workspace that empties
refocuses elsewhere) and is left out of the destination's capture
(Hyprland renders a workspace's scene without other workspaces'
windows). The window moves silently under the sheet, the destination's
scene is captured with the window in it, and the transition replaces
the sheet. A sheet nothing replaces within 1.5 s is abandoned and the
view switches anyway — a routed keybind always ends up where it said. The daemon
captures the view, puts the
capture up as a sheet (frame 0 is the screen, exactly), switches
*under* the sheet, and the sheet leaves: **slide**, out the way it
came — toward a higher workspace number the old view exits left, as a
compositor's own slide goes — or **smoke**, the old view dissolving.
The new workspace is live underneath from the first frame, so there
is nothing to capture on the far side and no flash to hide.

**rotation** is hyprimate's own (`resources/hyprimate/rotation.frag`,
compiled at build time like everything else): the old view swings out
as the new swings in, both walls of one prism whose axis is two
screens below it. The gap between the walls is the compositor's own
background, standing still (`still`, hyprimate's default and the
setting Brian ran); the bars stay put, as its `keep_overlays_static`
did. It needs the destination's pixels *before* the switch, and gets them
from Hyprland's workspace capture source (`ext-image-copy-capture`:
a workspace's own scene, on screen or not, without the overlay in it)
— a second capture, ~20 ms. When the destination has no scene to
capture yet (a workspace that does not exist until the switch, or
"former"), the switch slides instead. A switch
the numbers do not explain (a former workspace) fades, unless the
chain can read the direction from where the switch landed. A switch
asked for while one is young (the scroll wheel) switches without a
transition of its own.

The switch is never the transition's to lose: with the daemon down,
the command asks the compositor to focus the workspace itself; with
the daemon up and the effect refused, the daemon switches anyway.
hyprimate's own workspace rotation is turned off in `looknfeel.lua`
(two transitions on one switch would show both).

```toml
[workspace]
effects = ["rotation", "slide"]   # or "smoke"; pick = "random" to mix

[rotation]                        # hyprimate's gap_fill_style and friends
gap_fill = "still"                # or "morph", "wallpaper", "background"
gap_color = [0.0, 0.0, 0.0]       # for "background"
blur = 0.0                        # for "wallpaper", in pixels
```

On an Omarchy desktop the wallpaper is `owed`'s, a background layer;
where such a layer covers the screen the rotation's walls are the
whole scene, which is what hyprimate's `still` composes there too
(its live-layer branch reduces to the scene). Where a compositor's
own wallpaper would stand still under rotating windows in hyprimate,
it rotates with them here — that branch needs layer captures a client
outside the compositor cannot take.

## The cube: the workspaces in the hand

**`SUPER+SHIFT + left-drag`** — hold, drag, let go. The old Compiz cube,
and then some. The press puts the monitor's workspaces on the faces of
a **die** and pulls back from the screen — and the hand turns *any*
face to the front: a horizontal drag spins it (pull right and the
neighbour on the left swings in), a vertical drag rolls it, over the
top and on under. Each drag locks to the axis your hand first moved
in, so a long spin doesn't wander upward as your hand drifts, and a
release snaps the shortest way to the nearest face.

**The shape is made from the count.** *Each face the same — think
soccer ball.* A soccer ball is an icosahedron with its corners cut off;
your workspaces go on the big faces of the same cut, made to the dice: a
tetrahedron cut so is **four hexagons**, a cube **six octagons**, an
octahedron **eight hexagons**, a dodecahedron **twelve decagons**. The
little faces where the corners were are the seams — blank. Where your
count falls between (3, 5, 7, 9, 10, 11), you get the solid just above
with a big face to spare. Each face is its workspace **stretched to fit
it** (*morphed to fit the face*): whole, nothing cropped. And at the two
instants that matter — the cube leaving your screen and landing on it
— the face it is on *is* your screen, pixel for pixel. The faces are
the workspaces *with something on them* (and the one you're on, empty or
not — the cube starts flat on what's on screen); every face is a
capture of its workspace, taken as the cube is raised.

**And the faces are live.** While the cube is up, the faces on screen
show their windows as they are now — a terminal scrolling on another
workspace scrolls on its face. Hyprland's workspace capture has a mode
for *windows only*, with no layer-shell surface in it (the overlay is
one), so a face can be captured while the cube is showing it: each
face on screen keeps a session in that mode, asked for a frame often
while it is changing and seldom once it keeps still, and only what
changed is copied. The live windows go over the capture the face was
raised with, which keeps the wallpaper. `live = false` in `[cube]` for
the frozen kind. What it cannot do: a window that moves or closes
leaves what was under it at raise time showing until the cube lands —
the wallpaper under a window is nowhere to be captured from.

While the cube is up **the camera sits over a cut corner of the die**
(`corner`, 1.0 by default: all the way), as a die on a table — the
face it would land on with its identical neighbours around it, and the
seam where the corner was at the middle of the view. Viewed square-on a
cube is a rectangle with a lid; from a corner each solid reads as the
ball it is. The view gives way as the cube comes in: flat, the face is
looked at square and is the screen, pixel for pixel.

**The wheel** turns it one side and it stays up — notch after notch, a
notch that lands mid-turn carrying on from where the turn was going —
and it never takes the cube out of your hand: button down, spin the
wheel, keep dragging. **A single click never commits.** A drag's
release snaps to the nearest face and the cube stays; **a double-click
selects** the face in front, and the cube zooms back in *there* — the
switch happens under it, exactly as a routed transition's does. After a
notch you can click and drag: the hand takes over from wherever the
turn is, the moment it has really moved. A bare `hypreffectsd cube`
raises it to be dragged with a plain left button; asked again while up,
it selects the face in front, as a double-click does.

**`SUPER+Q` in cube space closes the window under the pointer**, on the
face it is on — another workspace's as readily as the screen's. The
close is real and at once (by address, and checked); what you see is
the effect playing *on the face*, and then the surviving windows
gliding into the tiles the compositor reflowed them into. A workspace
that empties goes, and **the solid re-forms** around what is left — it
recedes into the dark, comes back in its new shape, with you still
facing the same workspace. One workspace left and there is nothing to
turn: the cube lands on it. The face after a close is composed from
what was in hand (the overlay is opaque over it, so it cannot be
captured again): a survivor keeps its old pixels fitted to its new
tile, and the closed window's tile, where nothing refilled it, is the
compositor's background colour — the real scene is what you land on.

The look is hyprimate's cube's — its focal length, the bluish light on
a face, the colours of its caps, `zoom` as a parameter — but hyprimate's
cube is a quarter turn between two faces on a timer; the solid and the
grab are this daemon's own (`shaders/cube.wgsl` has the geometry). One
honest wrinkle of it: a screen is wider than it is tall, so the top
and bottom faces are the cube's square footprint with the workspace
painted 1:1 across the band the screen will be — when you roll flat
onto one, that band *is* the screen, pixel for pixel, and the dark
strips beside it show only while you look at it from an angle.

Every face is captured before the first frame — the overlay is opaque
once the cube is up, and it would be in any capture taken after — so a
cube over N workspaces takes about 35 + 30·(N−1) ms to appear.

The pointer is the daemon's only while the cube is up, and it goes back
on every road out: the double-click, a second `cube`, `stop`, thirty
seconds without a hand, the daemon dying. The switch on landing asks
the compositor where the view *is*, not where the cube came from: a
workspace whose last window you closed in cube space takes the view
elsewhere by itself.

```toml
[cube]
zoom = 0.5          # how far back the camera goes, 0..1
corner = 1.0        # how far toward the corner of the die the camera sits while it's up, 0..1
px_per_face = 360.0 # a drag this long turns it one face
enter_ms = 350      # the zoom out, and back in
snap_ms = 300       # the turn to a face once the hand lets go
hold_ms = 250       # flat on the new face while the compositor's own
                    # workspace animation finishes underneath
idle_s = 30         # no hand this long, and it selects the face in front
double_click_ms = 400 # two clicks closer than this select
live = true         # the faces on screen show their windows as they are now
```

`tools/rig-cube.sh` exercises it with the compositor moving the pointer.

## Smoke: hyprimate's, as a close

`smoke` in the `[close]` list (it is in the default one, and in
`config init`). The window breaks down from its rim into a swirling
mass at a seeded point, which contracts and thins away: 1600 ms, then
0.6 s of residual. It is **hyprimate's smoke**, ported
(`resources/hyprimate/smoke/`): a stable-fluids solver on the GPU —
velocity, divergence, 22 Jacobi iterations of pressure, projection,
advection and dye, each a pass compiled at build time from the
package's own GLSL (`build/smoke.rs`, the way BMW's shaders are) over
a grid of 320 cells on the long side of a domain the size of the
window plus its wake — and the CPU model that drives it
(`anim/smoke/model.rs`: the head, the unravel, the close's plan),
stepping at 1/240 s. The composite draws the capture where the window
is not yet smoke, so the close chain's kill under it is invisible, as
with any other effect. Every close unravels from a different place.

```toml
[smoke]             # hyprimate's material, at its defaults
turbulence = 0.65   # the close's own churning
mass = 0.45         # how much the mass contracts
density = 1.0       # 0.25..2
variation = 0.5     # 0: every close unravels from the same place
```

`hypreffectsd preview smoke` plays it over the focused window,
nothing closed.

## Drag: the cloth

SUPER+left button is Hyprland's own drag, untouched. The daemon
*watches*: a focused floating window that moves with the pointer on it
is being dragged — it is captured where it is, hidden under its sheet,
and the sheet is told where the window is every frame. The drag ends
when the pointer leaves its grab point (the button came up), when the
window is tiled again (a window that was tiled before the grab goes
back to its tile on release), or when the sheet has been flat and
still for a moment and a half; the real window comes back under the
sheet's last frame. A hand that holds still mid-drag gets a flat sheet
that picks up again on the next motion, with no second capture. No
keybind, no config change: the compositor owns the grab and the
release; the daemon only follows. A tiled window floats when grabbed,
and that is an event (`changefloatingmode`), so the watch picks it up
too.

The drag's capture is the window's own surface (`hyprland_toplevel_
export_v1`, vendored in `protocols/`), not a copy of the screen: a
window grabbed at speed comes out sharp, and nothing covering it — a
bar, another window — is in the image. Closes and morphs still copy
the screen region; for a tiled window that is the same pixels.

**And the picture on the cloth is live: a video keeps playing on it,
and the folds distort it as it plays.** The capture seeds a texture of
the cloth's own, and the same protocol keeps sending the window's
frames into it — the window as it is, thirty times a second, whole.
(The protocol can hold a copy until the window has changed, which
would cost nothing for a still one; a window hidden under the cloth is
not one the compositor sees changing — the first version got one
frame in seven seconds of a drag.) `live = false` in `[cloth]` for the
frozen kind.
(The other effects show a capture for well under a second; the drag
and the cube are the ones that last.)

The cloth is **hyprimate's**, ported (`anim/dragcloth`,
`resources/hyprimate/README.md` for what came from where): a 57×57
sheet on a rod — the window's top edge follows exactly, the body is
left `strength` of every move behind and pulled after it by springs,
pushed into pleats by its own speed, sagging under gravity, roped to
the rod so it cannot stretch past its reach. Solved at 120 Hz in eight
XPBD substeps on the CPU, eight-wide on AVX2 — about 3.5 ms of a 60 Hz
frame while a window is being dragged, nothing otherwise (the watch
costs one 40 µs IPC round trip per beat: 16 ms while a floating window
is focused, 50 ms otherwise).

```toml
[drag]              # what a drag runs — cloth is the only one
effects = ["cloth"]

[cloth]             # hyprimate's material, at its defaults
strength = 0.65     # how much of every move the body is left behind
flutter = 0.5       # billowing with speed
shading = 0.7       # shadow in the folds (0 draws it unlit)
variation = 0.5     # the pleats' phase wanders between drags
shine = 0.0         # highlighting of folds turned to the light
gravity = 1.0       # sag
settle_ms = 500     # quiet this long and the sheet returns to flat
live = true         # the cloth shows the window as it is now: a video keeps playing
```

`hypreffectsd preview drag-cloth [ms]` plays the sheet over the
focused window on a scripted path — out, around, and back to rest —
without hiding or moving anything: the way to judge and tune the folds
without a drag.

Hiding is **a tag plus a rule, by construction reversible**. The window
is tagged `hypreffectsd-hidden` (`hl.dsp.window.tag`, the same
`+name` / `-name` form Omarchy's own workspace modes use); a rule the
daemon registers at runtime matches the tag and sets `opacity = 0`.
A tag change makes the rule engine recompute the window's properties
from its rules, so removing the tag gives the window back exactly what
its other rules say — a terminal's `opacity 0.985 0.96` included. The
other road, `hl.dsp.window.set_prop`, was walked first and turned
down: its override sits above every rule, nothing can read the value it
replaced, and nothing unsets it.

Failsafes, in layers: an address that names no window is an error, never
a dispatch onto the focused one (a nil window is what every dispatcher
would act on); every hidden window sits on a ledger with a watchdog
that reveals anything that outlives its action; the daemon reveals all
on start; and the systemd unit's `ExecStopPost` runs
`hypreffectsd reveal-all` — which needs no daemon — on every stop,
failure and kill.

## Effect lists

A bare `close` picks its effect from a list in
`~/.config/hypreffectsd/config.toml` (`hypreffectsd config init`
writes one):

```toml
[close]
effects = ["genie", "portal", "fire", "wisps", "mushroom"]
pick = "random"        # random | cycle | first
# duration_ms = 2000   # optional; each effect's own default otherwise
```

`random` never repeats the previous pick while it has a choice;
`cycle` is round robin; `first` is always the first. An explicit
effect on the command (`hypreffectsd lava`) beats the list. The file
is read on every request — edit it and the next close obeys — and a
name this daemon does not have is dropped with a warning. With no
file, a close is a random pick from everything there is;
`hypreffectsd status` lists it.

Requires: a wlroots-style compositor with layer-shell +
`zwlr_screencopy_v1` (Hyprland ✓), Vulkan, and — for the window
choreography — Hyprland's `hyprctl` Lua bridge.

---

## The socket API

`$XDG_RUNTIME_DIR/hypreffectsd.sock` (override: `HYPREFFECTSD_SOCKET`).
One JSON object per request; the CLI is a thin client.

```sh
hypreffectsd close                 # storm the focused window (2000ms)
hypreffectsd close 700             # quick version
hypreffectsd lava                  # lava close: pool + melt + flames
hypreffectsd lava 3000             # slower melt — easier to read
hypreffectsd tidal                 # tidal close: the wave washes across
hypreffectsd tidal 5000            # slower wave
hypreffectsd portal                # BMW's Portal: 1250ms by default
hypreffectsd portal 4000           # a long hold — easier to judge
hypreffectsd fire                  # BMW's Fire: 1500ms by default
hypreffectsd preview fire          # Fire over the focused window; nothing is closed
hypreffectsd float [ms]            # float/unfloat the focused window under a glide
hypreffectsd swap <dir> [ms]       # swap it with its neighbour (left/right/up/down)
hypreffectsd preview morph-glide  # the morph effects over the focused window; nothing is moved
hypreffectsd preview morph-cloth  # (rect B is a stand-in: a third in from the edge)
hypreffectsd preview drag-cloth   # the drag cloth on a scripted path; nothing is dragged
hypreffectsd preview smoke        # hyprimate's smoke over the focused window; nothing is closed
hypreffectsd workspace m+1         # a workspace switch with its transition (also: m-1, previous_per_monitor, 3)
hypreffectsd workspace --move 3    # move the focused window there, and follow
hypreffectsd cube [--drag]         # the interactive cube; --drag: the press is already holding it; again: select
hypreffectsd reveal-all            # the failsafe: unhide anything this daemon hid
hypreffectsd debugrender portal 0.5 1.0 4.0 frame.ppm
                                   # offline shader frame render (look-dev rig,
                                   # PPM output — no daemon, no windows)
hypreffectsd puddle                # look-dev: steady-state pool, no window
hypreffectsd stash                 # storm it, but keep it in a hidden silo
hypreffectsd open                  # reverse storm: materialize it back
hypreffectsd flash 200 0x55aad8    # simple color flash
hypreffectsd capture 100 100 800 600
hypreffectsd status | jq
```

JSON shapes (newline-delimited, one request per connection):

```json
{"Close": {"duration_ms": 2000, "effect": "tidal"}}
{"Preview": {"effect": "fire"}}
{"Puddle": {"duration_ms": 20000}}
{"Flash": {"duration_ms": 200, "color": [0.33, 0.67, 0.85]}}
```

Replies: `{"event": "done"}` at animation end, `{"event": "superseded"}`
if another animation replaced this one, or `{"error": "..."}`.

---

## Writing shaders

Every effect family is its own WGSL file in [`shaders/`](shaders/):
`tornado.wgsl` (the corkscrew close), `lava.wgsl` (the melt),
`tidal.wgsl` (the wave), `ghost.wgsl` (plain textured quads). The
daemon loads them at startup; the build script parses and validates
each — **a shader mistake fails the build**, so shader mistakes never
reach the GPU. **The fastest way to write a new effect is to copy
`lava.wgsl`** — it is small, self-contained, and demonstrates the full
contract:

### The model

One static mesh, forever. All shape and motion live in the **vertex
shader**, driven by a single uniform block (six vec4s — the layout must
match the storm layout so effects share one bind group):

```wgsl
struct Lava {
    rect:     vec4<f32>,  // the target window: x, y, w, h (buffer px)
    out_time: vec4<f32>,  // overlay W, H, time_s, progress 0..1
    geom:     vec4<f32>,  // effect geometry (lava: pool cx, surface, half_w, bottom)
    params:   vec4<f32>,  // effect tuning dials
    params2:  vec4<f32>,  // more dials
    extra:    vec4<f32>,  // reserved
};
```

Each mesh vertex carries:

```wgsl
@location(0) h:     f32,          // piece-defined coordinate
@location(1) theta: f32,          // angle (funnel effects)
@location(2) kind:  f32,          // which piece am I?
@location(3) uv:    vec2<f32>,    // capture-texture coordinates
@location(4) aux:   vec2<f32>,    // per-piece payload (seed, phase, …)
```

The mesh is built once (`build_storm_mesh` in `src/gpu.rs`) into
*pieces* — ranges of the index buffer. A draw selects a piece by index
range; the vertex shader switches on `kind`:

| kind (lava.wgsl) | piece | what it is |
|------|-------|------------|
| 0 | pool band | the lava lake (24×6 grid, flowing fbm + worley crust, bubbles) |
| 1 | melting sheet | the window's pixels — melt line, char, droop, dissolve |
| 2 | flames | 48 fire tongues rooted in the crust (seed in `h`, `aux.x` is the kind) |

Note the discipline: `aux.x` is the **fragment stage's kind
discriminator** — the vertex stage must stamp `out.aux.x = kind` on
every branch, or a piece silently renders through another piece's
shading (this exact bug was the "flame wall"). Payload rides `aux.y`
and `h`.

### The camera

Everything projects through one helper — a screen-aligned perspective
camera pinned at `CAM_D` pixels out of the screen:

```wgsl
fn to_clip(p: vec3<f32>) -> vec4<f32>
```

`z = 0` maps 1:1 onto overlay pixels, so screen-space geometry
(rects, the pool) and 3D geometry share one coordinate system.
Anything with `z != 0` gets real perspective.

### Adding an effect style

1. **Shader file** — copy `shaders/lava.wgsl` to
   `shaders/youreffect.wgsl`. Keep the `Lava` uniform struct layout
   (six vec4s) so the existing bind group layout works; rename fields
   to your effect's semantics. Kinds are local to your file.
2. **Mesh piece** — push vertices into `build_storm_mesh` with your
   kind id and vertex payload. Record the index range as a
   `StormPiece`, add it to `TornadoAssets`.
3. **Pipeline** — `make_with(&your_shader_module, label, None)` gives
   you a pipeline on the shared layout (premultiplied blend, optional
   cull mode).
4. **Draw arm** — `StormStyle::YourEffect` draws your pieces with your
   pipeline; painter's order does the layering.
5. **Rust side** — a constructor on `TornadoAnim`
   (`with_style(..., StormStyle::YourEffect)`) and an API/CLI entry
   point.
6. **Test** — add a `your_effect_parses` test next to the others.

`cargo test` runs naga over every shader in `shaders/` — syntax and
type errors fail the build with spans before anything hits the GPU.

### The genie dials

The close pour's feel is six numbers in the kind-5 vertex branch of
`shaders/tornado.wgsl`:

| dial | default | meaning |
|------|---------|---------|
| `sstep(0.08, 0.85, eased)` | — | when the funnel wrap engages |
| `3.2 * wrap` | — | full turns around the funnel |
| `t * 2.8 * wrap` | — | live corkscrew spin |
| `pow(eased, 1.5)` | — | descent curve (higher = harder end-swallow) |
| `eased * 0.95` | — | whole-sheet pre-spin (rad, while still flat) |
| `mouth_r(p) * 0.14` | — | throat tightness |

Default close duration is 2000ms (`default_close_duration_ms` in
`src/api.rs`); pass an explicit duration for snappier closes.

---

## Architecture notes

- **One thread.** Wayland events, the API socket, capture state
  machines, and the animation tick all multiplex through one `polling`
  poller. Idle = blocking poll with no timeout.
- **Present queue.** Frames present into a swapchain ring with dynamic
  offsets; the bind groups bind explicit per-slot ranges (an unbounded
  `size: None` + dynamic offsets overruns the ring and silently drops
  every draw after the first — this bug cost a day).
- **Present cadence.** Mailbox, when the compositor offers it (this
  Hyprland does), FIFO otherwise; and the loop never presents twice
  inside 12 ms. The loop renders on every wakeup, and a layout change
  wakes it five times in 24 ms — under FIFO that burst filled the
  swapchain and the next acquire blocked for wgpu's full one-second
  timeout — longer than the morph: the sixth acquire waited a second,
  and when it returned the morph was over. The screen had held frame
  five the whole time.
- **Ghost discipline.** The compositor's close/signal act on the
  *focused* window regardless of any address. Every kill in the chain
  is therefore preceded by a verified direction-refocus and followed by
  an existence check; failures retry, degrade, and finally cancel with
  an error rather than claiming a false success.
- **Residents.** A ghost holding an emptied workspace is left mapped
  until a window opens there (`openwindow` via socket2) or the view
  moves on. It is invisible by rule (`no_blur`, `no_shadow`,
  `border_size 0`, `rounding 0`) and requests client-side decorations.
  That rule is registered at runtime, and Hyprland **wipes every
  runtime rule on config reload** — so the daemon re-registers it on
  every `configreloaded` event. Skip that, and the first edited config
  file brings the placeholder back: transparent, but blurred and
  bordered. The placeholder can also hold focus (that is how it keeps
  the tile), so `close` refuses to storm it — nothing real is focused.
- **The compositor seam.** The engine knows nothing about Hyprland.
  Everything a compositor is asked to do — focused window and its
  geometry, close-with-verify, park in the silo, hand focus around,
  keep the placeholder invisible, and the events it volunteers — goes
  through `trait Compositor` in the daemon's own vocabulary
  (`src/compositor/`), with `Capabilities` saying what a compositor can
  do and each request refusing what the current one cannot back. One
  implementation today (`compositor/hypr.rs`); a test fails the build if
  any other module says `hypr::` or shells out to `hyprctl`. A second
  compositor is an added file, not a rewrite. What the seam does not
  buy: a compositor that gives an outside process no way to learn
  window geometry or close by address gives the effects nothing to
  close.
- **The close chain never dispatches blind.** The compositor's close
  acts on the *focused* window, so every dispatch passes one gate: a
  fresh query says the focused window's class is the target's. A chain
  that cannot make that true within 600 ms cancels and closes nothing.
  A window still alive 200 ms after the close is watched for up to 2 s
  — an emulator stopping a game takes seconds — with the pour paused
  meanwhile, instead of the effect being cancelled and a second close
  queued into the app.

---

## Status & roadmap

- [x] overlay, capture, tornado, close/stash/open lifecycle
- [x] genie corkscrew close (resident ghost hold, workspace scoping)
- [x] invisible placeholders (CSD + chrome rules, re-registered on reload)
- [x] **lava** — pool + climbing melt line + flames, per-window
      confined (see the GIF at the top)
- [x] lava pool look-dev — dark crust rafts, glowing seams, blisters,
      hot upwellings (`hypreffectsd puddle` to tune it fullscreen)
- [x] **tidal** — breaking wave sweeps from the far monitor edge,
      drowning the window in foam, then drains (direction rule: enters
      from the wider gap — two windows wash in from the neighbor's
      side, per-window confined)
- [x] **library effects** — Burn-My-Windows' shaders compiled at build
      time: 29 of their 32 at their own defaults through one generic
      path; `preview` plays any effect over a window without closing it
- [x] **compositor seam** — one trait between the engine and Hyprland,
      with capabilities and a test that keeps it that way
- [x] mesh piece ranges guarded (three pieces once drew their
      neighbours through the wrong shader), close chain never dispatches
      onto an unverified window, slow closers get a grace period
- [ ] the library's last three — layered effects that draw the desktop
      behind the window (Aperture Panels, Morph, Wormhole; `skip.txt`)
- [x] per-action effect lists with `random` / `cycle` / `first`
      (`config.toml`, read per request; `config init` writes one)
- [x] hide-morph-reveal: `float` and `swap` glide a window from rect A
      to rect B while the real one hides under a tag — with a ledger,
      a watchdog, a startup sweep and an ExecStopPost failsafe
- [x] a swap glides both windows — the neighbour is captured and
      hidden with the target, and travels to its place at the same time
- [x] drag — the window is hyprimate's cloth while it is dragged; the
      compositor's own drag, watched, no keybind
- [x] smoke — hyprimate's fluid solver, as a close
- [x] workspace transitions, routed — the view leaves the screen
      (slide, smoke); the keybinds call the daemon
- [x] two morph effects — `glide` and `cloth` — picked per action
      from `[float]` / `[swap]` lists (`hypreffectsd debugrender
      morph-cloth <p> …` for the cloth's look-dev)
- [ ] workspace transitions (freeze → switch → capture → animate)
- [ ] open — new windows materialize, behind a flag and a failsafe
- [ ] lava polish — Brian's list; the melt is the real shader's since
      the mesh fix and has not been judged yet
- [ ] genie-open — new windows materialize with the reverse storm
- [ ] multi-output, dmabuf zero-copy capture
- [ ] a focus/address plugin so closes never depend on compositor focus

The genie math descends from [hyprimate](https://github.com/hyprland-community/hyprimate)'s
genie effect (S-snake axis, concave taper, pixel streamers) — ported to
WGSL and then mutated beyond recognition.
