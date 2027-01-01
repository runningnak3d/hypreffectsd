# Architecture

**For people who want to change hypreffectsd.** The README tells the
story effect by effect; this is the map: what lives where, how the
pieces fit, what every chain promises, and the traps each of them has
already sprung. Paths are from the repo root.

```
                    keybind / CLI                      ─────────────────────┐
   ┌──────────────────────────────────────────┐                          │
   │  hypreffectsd <command>   (src/main.rs)  │  JSON, one line          │
   │  a thin client — or the daemon           │  $XDG_RUNTIME_DIR/       │
   └───────────────┬──────────────────────────┘  hypreffectsd.sock       │
                   │                                                       │
   ┌───────────────▼───────────────────────────────────────────────────┐ │
   │  the daemon: one thread, one Wayland connection, one poll loop    │ │
   │  src/wayland.rs — OverlayState: the capture and chain machinery   │ │
   │                                                                   │ │
   │   capture ──► wgpu texture ──► an Animation ──► DrawOps ──► Gpu   │ │
   │   zwlr_screencopy_v1               (src/anim/)      (src/gpu.rs)  │ │
   │   hyprland_toplevel_export_v1                                     │ │
   │   ext-image-copy-capture-v1                                        │ │
   │        │                                                          │ │
   │        └──► trait Compositor (src/compositor/) ◄── hypr.rs ───────┼─┘
   │             focus, close, move, hide, rules, events    the only file
   │             in the daemon's vocabulary                 that says Hyprland
   └───────────────────────────────────────────────────────────────────┘
```

## Three ideas the whole thing rests on

1. **Ported, not re-imagined.** Every effect that comes from somewhere —
   Burn-My-Windows, hyprimate — runs *their* shader or *their* solver.
   Their GLSL is compiled at build time by naga (`build/*.rs`), never
   hand-translated; their CPU models are ported line for line with a
   test that the SIMD and scalar paths agree. An original effect is
   written in WGSL under `shaders/`.
2. **The compositor seam.** The engine knows no compositor. Everything
   a compositor is asked for goes through `trait Compositor`
   (`src/compositor/mod.rs`) with `Capabilities` saying what the current
   one can do. A test, `nothing_outside_the_adapter_names_the_compositor`,
   fails the build if any other module says `hypr::` or shells out to
   `hyprctl`.
3. **A routed action always ends where it said.** A keybind that goes
   through the daemon must never be the reason a close did not close or
   a switch did not switch. Every chain has one happy road and several
   named ways out, and every way out still does the user's action the
   plain way. The last line of that promise is the CLI itself: with the
   daemon down, `hypreffectsd workspace <t>` asks the compositor to
   focus the workspace directly.

And one style rule: **nothing is judged on a live desktop that can be
judged off it.** `preview` plays a close effect over a window without
closing it, `debugrender` renders a frame with no daemon at all, and
`tools/rig-move.sh` exercises the workspace chains on a disposable
window. Close effects kill the focused window by design; a test run
that picks the wrong window eats someone's terminal.

## The repo

| path | what |
|---|---|
| `src/main.rs` | the binary: `daemon` runs the session; everything else is the CLI, a thin client of the socket |
| `src/wayland.rs` | the daemon: the overlay surface, the poll loop, every capture and every action chain (`OverlayState`, ~4.7k lines — the heart) |
| `src/gpu.rs`, `src/gpu/smoke.rs` | wgpu device, the overlay surface, `DrawOp` frames, the pipelines; hyprimate's fluid solver passes |
| `src/anim/` | one module per animation family; the `Animation` trait in `mod.rs` |
| `src/anim/dragcloth/` | hyprimate's cloth solver (XPBD, 120 Hz, AVX2 with a scalar twin) |
| `src/anim/smoke/` | hyprimate's smoke: the CPU model that plans a close; the GPU side is `gpu/smoke.rs` |
| `src/compositor/` | the seam: `mod.rs` the trait and capabilities, `hypr.rs` the Hyprland adapter |
| `src/ghost.rs` | the daemon's own toplevels: the ghost placeholder, residents, the sheet |
| `src/config.rs` | `~/.config/hypreffectsd/config.toml` — per-action effect lists and the material tables |
| `src/api.rs` | the socket protocol: `Request`, replies, `run_client`/`try_client` |
| `src/debugrender.rs` | headless frame renderer (look-dev, the README's GIFs) |
| `build.rs`, `build/` | the build-time shader pipeline: `bmw.rs`, `smoke.rs`, `rotation.rs` |
| `shaders/` | the original WGSL effects — `tornado.wgsl`, `lava.wgsl`, `tidal.wgsl` — and the supporting `ghost.wgsl` (plain textured quads), `morph.wgsl`, `dragcloth.wgsl` |
| `resources/bmw/` | Burn-My-Windows' GLSL and images, vendored unchanged (`UPSTREAM_SHA`), `defaults.json`, `skip.txt` |
| `resources/hyprimate/` | hyprimate's `rotation.frag`, the smoke passes, the provenance README (Apache-2.0) |
| `protocols/` | Wayland protocol XMLs this daemon generates itself |
| `tools/` | `rig-move.sh` (the workspace-chain rig), `bmw_defaults.py` |
| `packaging/` | the systemd user unit, the Arch `PKGBUILD` |
| `docs/` | the GIFs and this file |

## The process

One thread. `main` calls `run_session` (`src/wayland.rs`); when the
compositor restarts and the connection dies, `main` re-enters it until
a `Shutdown` request — that is how the daemon survives a Hyprland
reload or restart.

Inside, a `polling` poller multiplexes four fds:

| token | fd | what wakes it |
|---|---|---|
| `TOK_WAYLAND` | the Wayland connection | configures, frame callbacks, capture events, ext-workspace handles |
| `TOK_API` | the listening socket | a client connecting |
| `TOK_CLIENT` | the current client | its request line |
| `TOK_EVENTS` | Hyprland's `socket2` | `workspace>>`, `openwindow>>`, `destroyworkspace>>`, `changefloatingmode>>`, `configreloaded>>` |

plus **deadlines**: the running animation's end, a capture's timeout
(`CAPTURE_TIMEOUT`, 2 s), a hold's backstop. Idle — no animation, no
capture, no chain — the poll has **no timeout**: zero CPU. An animated
piece renders on every wake but never twice inside `MIN_PRESENT`
(12 ms); a still piece renders once on its edges.

After the events of a pass are in, the loop runs the ticks: the close
chain, the morph chain, the drag watch, the hidden-window watchdog, a
move-and-follow waiting to be decided.

The overlay is a `zwlr_layer_shell_v1` surface on the top layer,
namespace `hypreffectsd`, fullscreen, no keyboard interactivity, an
empty input region. wgpu renders to it through Vulkan (Mailbox present
mode when offered, FIFO otherwise).

**Input** exists for one thing, the cube. The daemon binds `wl_seat`
and takes its pointer at startup but listens only while it has taken
the pointer: `set_pointer_grab` switches the surface's input region
between nothing and the whole surface (`Region`s it keeps for the
purpose, rebuilt at every configure), flushes ahead of the frame that
commits it, and every road out of a cube calls it — including `end_anim`,
however the animation ended. Nothing else in the daemon has ever wanted
a pointer event (`on_pointer` feeds the cube and nothing else).

## Capture: four kinds, one machine

An effect needs pixels it does not own. There are four sources, and
which one an effect uses is the most consequential choice it makes:

| `CaptureFrame` | protocol | what it gives | used by |
|---|---|---|---|
| `Screencopy` | `zwlr_screencopy_v1` | a rectangle of the output, everything visible in it — windows, bars, and the overlay itself when it is opaque | closes, morphs, the old view of a workspace switch |
| `Toplevel` | `hyprland_toplevel_export_v1` | one window's own surface, nothing else, sharp at speed | the drag cloth |
| `Screencopy` + `Workspace`, many | both of the above | one scene per workspace on the monitor, taken in sequence while the overlay is still transparent | the cube's faces |
| `Workspace` | `ext-image-copy-capture_v1` over `hyprland-workspace-image-capture-source-v1` | a workspace's own scene, on screen or not: its windows on the monitor's layers — and every layer surface on the monitor | the destination of a rotation |
| — (a window, not a capture) | `hypreffectsd-sheet`, the daemon's own toplevel | the old view shown *as a window* on the old workspace | the move-and-follow's hold |

All of them end the same way: rows are gathered tight from an SHM pool
honouring the stride, forced opaque, and uploaded to a wgpu texture
that lands in a table under an id (`textures: tex_id → TextureEntry`).
The **first frame of every animation is that texture drawn exactly
where the pixels came from** — that is why the handoff from "real
window" to "animation" is invisible.

A capture is a small state machine (`PendingCapture`): `begin_*` sends
the request; events (`FrameEvent`: `Buffer`, `BufferDone`, `Flags`,
`Damage`, `SessionReady`, `Ready`, `Failed`) arrive through the
dispatchers in `src/wayland.rs`; `finish_capture` uploads and then
runs `after_capture`, the tag saying what the pixels were for
(`AfterCapture`: `Close`, `Stash`, `Drag`, `Workspace`, `Preview`,
`Morph`). `fail_capture` answers the client, drops the frame, and —
for the chains that were waiting on it — takes their way out.

**The trap that rules them all:** the overlay is a layer surface on the
monitor, and a `Workspace` capture in `everything` mode renders every
layer on the monitor. So the destination's scene must be captured
*while the overlay is transparent*. A chain that needs the screen
covered during a capture cannot cover it with the overlay — it covers
it with a window on another workspace (that is the whole reason the
move-and-follow's sheet is a window; see below).

Two smaller ones: the textures are row-0-at-top and wgpu's clip space
is y-up, so a vertex stage ported verbatim from GLSL draws upside-down
(`build/rotation.rs` makes the one-line turn); and a bind group with an
unbounded `size: None` over dynamic offsets overruns the uniform ring
and silently drops every draw after the first — bind explicit
per-slot ranges.

**A binding array** (the cube's twelve textures) has four rules of its
own, each learned from a run: it is a device *feature*
(`Features::TEXTURE_BINDING_ARRAY`, asked for with the device) **and**
a device *limit* (`max_binding_array_elements_per_shader_stage`,
which defaults to none); it lives in a bind group of its own; and that
group may hold neither a dynamically offset buffer nor any uniform
buffer at all. The cube's view block is a buffer of its own in another
group. And with no depth buffer, painter's order rules: the cube's
background is the instance after its faces, so it is drawn first; then
the faces far to near, a draw each, the one landing last
(`CubeDraw::order`). A face is its outline as triangles about its
image's centre (`CUBE_FAN_VERTICES`) — from the centre, because a face
swelling into the screen is not convex — and culled when the camera is
not on the outward side of its plane: in the vertex stage, and by the
same test in `pick`, so the two cannot disagree.

## Rendering and the build-time shader pipeline

`Gpu::render(&[DrawOp])` takes a frame description — `Clear`,
`Texture` (a captured texture in a rect, a plain quad), `Tornado`,
`Effect` (a library effect's uniform slot), `Cloth` (the drag cloth's
mesh), `Smoke` (the solver's composite), `Rotation` (hyprimate's
workspace rotation, with the band between the bars left to the real
bars by scissor), `Cube` (a texture per face and the view; one
instanced draw) — and draws it all in one pass, premultiplied alpha
over the transparent surface.

Uniforms live in one ring buffer of slots; a draw writes its block into
the next free slot and binds it by dynamic offset. Meshes are built
once (`build_storm_mesh`) as index-range *pieces*; the README's
"Writing shaders" section has the contract for an original effect.

Everything that comes from elsewhere is **compiled, not translated**.
`build.rs` runs three ports and then validates every `shaders/*.wgsl`
with naga — a shader mistake fails `cargo build`, never the GPU:

| port | source | what the shim does |
|---|---|---|
| `build/bmw.rs` | `resources/bmw/*.frag` + `common.glsl` (Burn-My-Windows, GPL-3.0-or-later) | resolves each effect to its GNOME variant; collects the plain uniforms into one binding-0 block behind the host's `hx_rect`/`hx_out`/`hx_quad`; splits the sampler into texture + sampler; parses with naga's GLSL front end, writes WGSL, **re-parses with naga's WGSL front end**; emits the block's member offsets as constants (`src/bmw.rs`) so `EffectAnim` can fill any effect's block by name |
| `build/smoke.rs` | `resources/hyprimate/smoke/*.frag` (Apache-2.0) | the seven stable-fluids passes into WGSL; the CPU model is `src/anim/smoke/model.rs` |
| `build/rotation.rs` | `resources/hyprimate/rotation.frag` | the host's uniforms as one block of three vec4s behind hyprimate's own names, opaque-typed parameters split into texture + sampler, precision statements dropped (naga rejects them), the live-layer composition cut out (it samples layer captures a client outside the compositor cannot take), the eight-line vertex stage appended in WGSL — with the y turn |

Twenty-nine of BMW's thirty-two effects run through one generic path at
BMW's own defaults; the three that do not are *layered* effects (they
draw the desktop behind the window) and sit in `resources/bmw/skip.txt`
with the reason. A new upstream effect fails the build until it is
ported or classified.

## Animations and the effect lists

`trait Animation` (`src/anim/mod.rs`) is small: `duration()`,
`frame(&mut Vec<DrawOp>, elapsed) -> bool` (false = done), and
`animated()` (false for a piece that needs no per-frame redraw). Only
one runs at a time; `begin_anim` supersedes the running one with no
blank between — frame 0 of the next is on screen before the old one's
last frame leaves — and answers the old one's client "superseded".

| family | module | shader / solver |
|---|---|---|
| the close: tornado pour, lava, tidal | `anim/tornado.rs` (+ `pool.rs`, `flash.rs`) | `shaders/tornado.wgsl`, `lava.wgsl`, `tidal.wgsl` |
| library effects (portal, fire, 27 more) | `anim/effect.rs`, `bmw_textures.rs`, `bmw_defaults.rs` | BMW's, compiled at build time |
| smoke | `anim/smoke/`, `gpu/smoke.rs` | hyprimate's passes + model |
| morph: glide, cloth | `anim/morph.rs` | `shaders/morph.wgsl` |
| drag cloth | `anim/drag.rs`, `anim/dragcloth/` | `shaders/dragcloth.wgsl`, the XPBD solver |
| workspace: slide, smoke, rotation | `anim/workspace.rs` | the rotation is hyprimate's |
| the cube | `anim/cube.rs`, `anim/die.rs`, `live.rs` | `shaders/cube.wgsl` — the soccer-ball family, a die with its corners cut off: a workspace to each big face, morphed to fit it, seen from a cut corner; live faces; hyprimate's look |

Which effect an action runs is the user's half (`src/config.rs`): each
action has an `effects` list and a `pick` — `random` (never the
previous one twice), `cycle`, `first` — and an optional
`duration_ms`. Tables: `[close]`, `[float]`, `[swap]`, `[drag]`,
`[workspace]` for the lists; `[cloth]`, `[smoke]`, `[rotation]` for the
materials, at the originals' defaults; `[cube]` for the cube. The file is read on every
request — edit it and the next action obeys. An explicit effect on the
command (`hypreffectsd lava`) beats the list.

## The compositor seam

`trait Compositor` is the daemon's vocabulary: the focused window and
its geometry, windows by address or class, the bars above the windows,
where the view is, the monitor's own background colour, the workspaces
of the focused monitor (the cube's faces), closing and proving it,
parking a window, moving one (silently, by address —
`move_window_silent`), nudging one, focusing a workspace or a
direction, hiding windows, and the runtime rules. `Capabilities`
(`placeholder_rules`, `window_geometry`, `close_by_address`,
`park_window`, `directional_focus`, `events`, `hide_window`,
`morph_actions`) say what a compositor can do; a request that needs
one the current compositor lacks is refused with a reason, never faked.

`src/compositor/hypr.rs` is the one implementation. It speaks two
channels: `hyprctl` — **Lua only** in Hyprland 0.57, there is no
`hyprctl dispatch <name> <args>` any more — for anything that changes
state, and Hyprland's command socket (`j/activewindow`, `cursorpos`)
for the two queries that run every frame, because a `hyprctl` process
per frame is a percent of a core and a socket read is microseconds.
Events arrive on `socket2` and are decoded into the daemon's
`CompositorEvent` (`ViewChanged`, `WindowOpened`, `WorkspaceGone`,
`FloatingChanged`, `ConfigReloaded`).

Two adapter facts that have bitten, kept here because they will again:

- `hl.dsp.window.move` reads `window` (a selector, `address:0x…`),
  `workspace` and `follow` — nothing else. There is no `silent` key:
  silent is `follow = false`. There is no `address` key: a missing
  `window` is the **active window**. `move_window_silent` is the real
  thing. `move_window` deliberately keeps its older, accidental
  semantics (the active window, following) because the close chain's
  silo teleport and the unhide were verified on that behaviour and
  depend on it; its note in the adapter says so. Walking those two
  through the real keys and retiring it is an open item.
- A table's unread keys fail silently: `pcall(hl.dsp.window.move, {
  address = …, silent = true })` builds "ok". Prove a key is read with
  a bogus *value*, never by the absence of an error.

Runtime rules (`hl.window_rule`) are registered by the adapter and
wiped by Hyprland on every config reload; the daemon re-registers them
on `configreloaded`.

## The daemon's own windows (`src/ghost.rs`)

Three roles, all xdg toplevels the daemon maps itself, all with
client-side decorations and a chrome-killing rule:

| app id | role |
|---|---|
| `hypreffectsd-ghost` | the **placeholder**: a transparent tile that takes a closing window's place so the layout never moves while the effect plays; a **resident** is one left mapped on an emptied workspace so the view does not bounce away |
| `hypreffectsd-sheet` | the move-and-follow's **sheet**: the old view's pixels as a real window on the old workspace |

Rules, by name so they are idempotent: `hypreffectsd-ghost-chrome`
(no blur, no shadow, no border, no rounding), `hypreffectsd-sheet`
(float, `move 0 0`, no animation, no max size, `hyprbars:no_bar` —
Omarchy's bars give floating windows a title bar otherwise),
`hypreffectsd-hidden` (a tag the morph and drag chains set, `opacity
0`).

A rule `move` is monitor-relative, and Hyprland then fits a floating
window into the work area — a full-output window lands a bar's height
too high. The sheet is therefore sized to the band between the bars
(`bar_band()`), which makes the fit a no-op, and its landed geometry
is checked against the expected one and nudged once if it is ever off.

## The action chains

Each is a small state machine in `OverlayState`, driven by capture
events, compositor events and the loop's ticks, with one happy road and
named ways out.

### Close (and preview)

`close [ms]`, or an explicit effect; `preview` is the same without the
kill.

1. **Capture** the focused window's rect (screencopy) and put the
   capture up as the sheet — frame 0 is the window, pixel for pixel.
2. **Map the ghost placeholder.** Dwindle splits the focused tile, so
   it lands inside the old rect, invisible under the sheet.
3. **Vanish the target.** The compositor's close acts on the *focused*
   window, so the chain direction-refocuses the target, **verifies by
   class** that the focus is on it, closes, and verifies the death:
   `ChainPhase::{AwaitGhost, AwaitFocus, CloseSent}`, with
   `CHAIN_FOCUS_GRACE` (600 ms) to make the focus true and
   `CHAIN_CLOSE_GRACE` (2 s) for a slow app to actually die — the pour
   pauses meanwhile rather than a second close being queued into it.
   Failures retry, degrade (destroy the ghost, kill under the sheet),
   and finally cancel with an error rather than a false success.
4. **The effect** runs over the sheet.
5. **Endgame.** Windows remain → the ghost is released and the reflow
   happens once, at the end. The workspace is empty → the ghost stays
   as a **resident** until a window opens there (`openwindow`) or the
   view moves on. A resident can hold focus, which is why `close`
   refuses to storm anything of the daemon's own.

`stash` is the close chain with the kill replaced by a teleport to
`special:storm` (verified); `open` is the reverse storm that brings a
stashed window home (`pending_unhide`).

### Morph: float and swap

`float` toggles the focused window's floating state; `swap <dir>`
swaps it with a neighbour. Both are **hide → dispatch → settle →
animate → reveal** (`MorphPhase`):

1. Capture each window that will move (a swap: both), at its rect.
2. **Hide** it: tag `hypreffectsd-hidden`, which a runtime rule turns
   into `opacity 0`. A tag is reversible by construction — removing it
   gives the window back exactly what its other rules say.
3. Let the compositor do the action; **settle** until the window's
   geometry stops moving (`MORPH_SETTLE_MAX`, 1.2 s).
4. **Animate** the capture from where the window was to where it is
   now (`glide` or `cloth`); **reveal** under the last frame.

Failsafes in layers: an address that names no window is an error, never
a dispatch onto the focused one; every hidden window is on a ledger
with a watchdog (`HIDE_GRACE`); the daemon reveals all on start; and
the unit's `ExecStopPost` runs `hypreffectsd reveal-all`, which needs
no daemon, on every stop, failure and kill.

### Drag: the cloth

No keybind. The daemon **watches** (`Drag::{Watch, Capturing,
Following}`): a focused floating window that moves with the pointer on
it is being dragged — every 16 ms while a floating window is focused,
every 50 ms otherwise, one socket read each. Then it is captured by
`toplevel export`, hidden, and the sheet is told where the window is
each frame; the cloth is hyprimate's solver (`anim/dragcloth`). The
drag ends when the pointer leaves its grab point, the window is tiled
again, the window is gone, or the sheet has been still for 1.5 s — the
real window comes back under the sheet's last frame. A tiled window
that floats when grabbed announces it (`changefloatingmode`).

### Workspace switch

`workspace <target>` — `m+1`, `m-1`, `previous_per_monitor`, a number,
a name. The keybinds call this; nothing is intercepted.

1. **Capture the view** (screencopy of the output). The new workspace
   is live underneath from frame 0, so there is nothing to capture on
   the far side.
2. Pick the effect from `[workspace]`. **slide** and **smoke** need
   only the old view: the animation starts over it (frame 0 = the
   screen) and the switch is dispatched *under* the sheet.
3. **rotation** needs the destination's pixels before the switch. If
   the destination workspace exists, its scene is captured
   (`Workspace` capture, ~20 ms) while the overlay is still
   transparent; then the rotation runs over the old and the new, and
   the switch goes under it. The direction comes from hyprimate's own
   rule — destination above source is forward, the old view exits left
   — or is read from where the switch landed.
4. A destination with no handle to capture (a workspace that does not
   exist until the switch, `previous_per_monitor`) slides instead.

Ways out, all of which still switch: the daemon down (the CLI focuses
the workspace itself, one try); the effect refused (the daemon
switches anyway); a switch asked for while one is under 250 ms old
(it switches without a transition of its own).

### Move-and-follow

`workspace --move <id>` — Omarchy's `SUPER+SHIFT+N`: move the window
*and* follow. The one chain that needs the old view **and** the new
one, with the window in both. `MoveHold`:

1. **Capture the view** with the window still in it; copy its rows
   into the **sheet**, a window of the daemon's on the old workspace,
   and wait for the sheet's first frame (a `wl_callback`).
2. The sheet is up: **move the window silently** — by address, the view
   stays. The sheet keeps the old workspace from emptying (a focused
   workspace that empties refocuses elsewhere), and it is not the
   destination's window, so the destination's capture cannot see it.
3. **Decide** on a later pass (`decide_move_hold`): a workspace the
   move just created announces itself over ext-workspace a pass or two
   later, and is given `HOLD_SETTLE` (150 ms) to do so before it is
   called sceneless. Rotation and a capturable destination → capture
   its scene (the window is in it now) and wait; anything else → the
   transition starts at once over the old view.
4. The transition's frame 0 takes the sheet's place; the view leaves
   the old workspace **before** the sheet goes (only then may that
   workspace empty).

Ways out, all of which still switch — after `HOLD_TIMEOUT` (1.5 s),
on a failed capture, on a superseding switch, if the compositor closes
the sheet, if the transition cannot start — and a sheet found without
a hold is dropped by the loop as the invariant violation it is.

### The cube

`cube`, or `cube --drag` from a mouse bind. The one piece of the daemon
that is a *mode* rather than an animation, and the only one that takes
the pointer. `CubeCore` (`anim/cube.rs`) is the state, shared
(`Rc<RefCell<_>>`) between `CubeAnim`, which draws it, and the daemon,
which feeds it.

**The solid, made from the count — the soccer-ball family** (`anim::die`).
Brian's, in order: "a cube can hold 6 workspaces or an octagon hold 8";
"By pentagon, I mean like a 5 sided dice, or 4 or 6, etc."; "that still
isn't a true septagon. Can you create a true 3D object with each of
the workspaces on the faces (morphed to fit the face)?"; of a drum:
"it is still just a carousel"; "we are down to just 3 for a true
pyramid"; "each face would be the same (think soccer ball)"; and of
the dice that made: "still triangles when it could be octagons." At
last, whole: **a soccer ball is an icosahedron with its corners cut
off.** So each workspace lies on one **big face** of a die with every
corner cut a third of the way along its edges (`truncate`): every big
face the same polygon, and the little faces where the corners were —
triangles where three edges met, squares where four — are the
**seams**, the die's colour and nobody's. A tetrahedron cut so has four
hexagons, a cube six octagons, an octahedron eight hexagons, a
dodecahedron twelve decagons. **3, 5, 7 and 9–11 take the solid above
them**, and the big faces left over are nobody's too: the last of them,
down or at the back. Two are a card. (Between came drums — every side
the screen, nothing on the ends — pyramids, a differently shaped face
apiece, and the plain dice. Each next step was confirmed in one
question; the fourth misreading was where asking should have begun.)

A die is given by its parent's vertices alone: cut, centred, and its
faces are the planes through three of them that every other vertex lies
behind — true of a face of any convex solid and of nothing else —
ordered around their outward normal. They are listed **big faces
first** — around from the front, then the top, then the bottom
(`order_key`, to a ten-thousandth and without minus zero: a normal found
through cross products carries both) — so the first face is the side
nearest the front, the ones left over are the last, and the seams come
after them all. Each face carries its workspace as an image (`DieFace`).
The block holds thirty-two faces (`CUBE_MAX_FACES`: twelve decagons and
twenty seams); the texture array twelve (`CUBE_MAX_WORKSPACES`), which
is also the most workspaces. The dodecahedron is turned with **a face
front**, its rings about the front and the back: turned "a face on top"
by a direction that was really a vertex's, a face had come to the front
by luck.

**The corner view** (`Die::corner`, `CubeCore::seat`, `CubeCore::view`).
While the cube is up the camera sits **over a cut corner** — the centre
of a seam at the first face's top-right — with the big faces around it:
the isometric cube with a dark triangle at its middle, three hexagons
around a seam on a cut tetrahedron. The corner is a rotation in the
*camera's* frame, from looking at the face in front square-on to looking
over that seam, taken in proportion as the cube rises (`out`, and
`corner`, 0..1) — so flat it is nothing and the face is the screen,
pixel for pixel. It is the camera's, not the die's: the hand turns the
die under a camera that stays. (The order of the two turns matters, and
a seat about the x-axis hid it: the same turn in the die's frame put the
camera 24° off every cube face but the front and the back.) One corner
serves every big face: where an image upright by the world leaves no
seam under the camera, the image is turned on its face by the least
turn that puts one there (`aimed`), as a die's faces are printed however
it is held; each is upright in its own view, and flat each is the
screen all the same. A die is scaled until, seen from its corner at the
camera's nearest while up — a half-height further back than the first
face's plane, which no zoom goes below, and measured as the camera
measures it, to the faces and not to the seams, which stand further out
— its widest vertex is just inside the top of the view (`fit`): whole in
view at any zoom, and as large as that allows.

**The morph.** A hexagon or an octagon cannot hold a screen — "it is
OK if the real screen doesn't fit", he said — so the image is stretched
onto the face, whole and uncropped, by one rule for every face
whatever its shape (`DieFace::place`, its inverse `DieFace::body`; the shader's
`image_place`): along a ray from the image's centre, the image
rectangle's edge is at one radius and the face's outline at another,
and the image is scaled by that ratio. The image's edge is the
outline, and the image fills the face: a screen's top edge lies along
a triangle's two slanted edges like a roof, its very middle the apex.
Nothing on a workspace's face is left the die's colour, and the pick
is the same map read backwards (`CubeCore::pick`), so a close asked
anywhere on a face is a close where the eye looks.

**Flat, the face is the screen.** The one place the image must fit
exactly is the instant the cube leaves the real screen and the instant
it lands on it: the overlay is opaque, and a face that was not the
screen there would flash. So the face the cube is entering from,
leaving for, settled or holding on (`CubeCore::landing`) is drawn with
its outline *relaxed* toward its image rectangle
(`DieFace::landing_outline`): every point of the outline slides out
along its ray from the centre toward the rectangle's edge, and the
rectangle's four corners are inserted where their rays cross the
outline — a triangle's own three vertices could only ever have become
a triangle inscribed in the screen. `CubeCore::uniforms` writes each
face's outline as drawn (the block's outline slots are a face's
vertices and four more: `MAX_DRAWN_VERTICES`), and the shader has no
geometry of its own. Flat, the outline *is* the rectangle, pixel for
pixel; the cube enters by the same map in reverse. The landing face
stays in its own plane, in front of every other face of the solid, so
it simply swells over its neighbours — which do not move — and is
drawn last (`CubeCore::draw_order`).

**Orientation.** The solid's orientation is one quaternion, `q`. Face
`k` is front at `DieFace::rest`, the rotation that takes the image's
right to the screen's right, its up to up, and its normal to the
viewer; `front()` is the face whose rest is fewest degrees from `q`
(`rest⁻¹·q`), and a snap is the shortest `slerp` there. A drag is a
trackball: it turns the solid about the axis across the hand's motion
in the screen (a quarter turn per `px_per_face`) — right about the
vertical, down about the horizontal, diagonal about the diagonal. (The
prism locked a drag to one axis; "one workspace per face works BUT
can't actually rotate the object" was that lock meeting a hand that
drags diagonally.) The wheel turns to the next workspace's face the
shortest way — never to a seam or a face that is nobody's. The camera's distance
is the farthest face's while the hand turns it — no face pops toward
the camera — and eases to the landed face's own; a die's big faces
are all as far from its centre, so among them it never moves.

The readings are in the paragraph above; what they left in the code is
this. The texture array holds twelve, and `begin_cube` refuses more.
The faces are the workspaces with something on them, and the view's
own — his count is of windows; an emptied workspace that the
compositor keeps is no face either (`reform_if_gone`).

**The corner view and the seat's place.** Landing reads `q` alone
(`front`, the snap, the re-form's aim); seeing (`pick`, the block's
`view` and `seat`, which faces are culled) reads the orientation and
the corner. Flat on a face, that face's plane is `FOCAL` from the
camera (`flat_dist`), where its image rectangle is the screen; the
distance eases to the landed face's own, and while up it is the
farthest face's.

**Live faces** (`live.rs`). The scenes are snapshots; the cube would
freeze. It does not: while it is up, each face on screen
(`CubeCore::facing`) keeps an `ext-image-copy-capture` session on
Hyprland's workspace source in its `windows_only` mode — the
workspace's windows and their decorations on a transparent ground,
and no layer-shell surface, the overlay included — so a capture can
happen with the cube showing. `live_tick`, once a cube frame, asks a
session for a frame when none is in flight and one is due: every 33 ms
while the face keeps changing, backing off to 400 ms when a frame
comes back with no damage. The frame's `damage` is what the compositor
changed since the last; it is coalesced and written (`Gpu::write_region`,
straight from the shared memory) into the face's *live layer*, a
texture of the face's own — and the daemon lays the layer over the
face's scene into one of two further textures of the face's own,
alternating, and the cube draws *that* (`live_frame_ready`). The
cube's shader still reads one array of twelve scenes, exactly as it
did before faces were live.

(Why the daemon composites rather than the shader: the first version
gave the shader a second array — the live layers, group 2 — and the
cube was dead from 13:14 that afternoon until Brian said so.
`max_binding_array_elements_per_shader_stage` counts every array a
*stage* reads, not each array; two arrays of twelve asked for
twenty-four where the limit is twelve, the pipeline layout failed
validation, every frame after it logged "RenderPipeline … is
invalid", and nothing drew. I had written that morning that each
binding-array rule costs a run, and shipped a new array without one.
So now `gpu.rs` has `the_cubes_pipeline_validates_on_this_gpu`: a
test that asks this machine's GPU, with no window, for the cube's
layouts, shader, pipeline, a full array of faces and one frame's draw
— and was shown to fail, in the journal's own words, with the
afternoon's layout in it.)

The scene under the layer is the raise-time capture, which keeps the
wallpaper the live layer cannot have. A close asked on a live face
plays its effect on the face's picture, which already has the layer
in it; nothing is composited on that face till the effect is over,
and the face the close left is what the layer goes over after. The limit is the scene's: the wallpaper under
a window is nowhere to be captured from, so a window that moves or
closes leaves what was under it at raise time showing until the cube
lands. Brian, verbatim: "Is it possible to have the screen updating
when dragging / cube / whatever?" — the daemon had been asking the
same source for `everything` all along.

**A dragged window, live** (`live.rs`: `LiveWindow`). The drag hides
the window and shows a cloth carrying a capture of it; a video on the
window froze for the length of the drag. Brian, verbatim: "can you fix
it so that the video plays while being dragged (even with the cloth
effect -- or any other effect)?" The capture seeds a texture of the
cloth's own (`drag_live_begin`, drawn into a `Gpu::new_target`), the
cloth samples that — through a shared handle, `anim::drag::Picture`,
as it reads its cloth — and `hyprland_toplevel_export` frames of the
window are written into it. The
first version had that protocol's `copy` held for damage
(`ignore_damage` cleared — "elegant", said its comment): his journal
answered "drag: live — over, 0 frame(s)", seven seconds of a drag to
one frame. A window hidden under the cloth is not one the compositor
sees changing. So `drag_live_tick` asks for the window as it is,
whenever none is in flight and a frame (33 ms) has passed, and every
frame is written whole — with `ignore_damage` set, nothing says what
changed. An XRGB frame's fourth byte is not alpha, so those rows are
repacked opaque on the way.
A frame may say `buffer` more than once and the copy is asked for on
the first only. (Should a compositor send `damage` anyway, it is
obeyed.) His journal showed what a drag of his is: mpv, resized
under the cloth again and again ("the sheet follows"). The sheet
stretches its old picture to the new size; the live picture can do
better — the next frame is the new size, so the picture becomes one
of it (`Picture` is swapped) and that frame is all of it.
Three failed frames and the cloth keeps its capture. `[cloth] live` (true). The other effects show a capture for
well under a second; the drag and the cube are the ones that last.

1. **Every scene first.** The view by screencopy, then each other
   workspace of the focused monitor (`Compositor::workspace_ring`) by
   its own capture, one after another (`CubePlan`,
   `AfterCapture::CubeFace`) — all while the overlay is still
   transparent, because the overlay is in a workspace capture whenever
   it is opaque. A face that cannot be captured stays blank.
2. **Up, and the pointer taken.** The cube zooms out from the flat
   screen (`out` 0 → 1); `set_pointer_grab(true)` and one frame.
3. **The hand.** A press holds it. A drag locks to the axis the hand
   first really moved in (`Axis`: a spin turns the yaw, a roll the
   pitch), so a long spin with a drifting hand does not wander upward.
   The wheel turns one side and the cube stays up, a notch that lands
   mid-turn carrying on from the turn's destination, and it never
   drops a held button; from a cap it comes back to the ring. A drag's
   release snaps to the nearest face (`target()`: the nearest side, or
   past 45° of roll the cap at its upright yaw) and *stays up*; a
   single click is counted toward a double-click, which — like a
   second `cube` and thirty idle seconds (`tick_cube`) — `let_go`s:
   snap to the face in front (`destination()`: a turn in flight keeps
   where it was going, so a click mid-turn means the side the wheel
   chose), then back in. A press during a wheel's turn holds the cube,
   and the hand takes over the moment it has moved past a click's
   jitter (`CLICK_SLACK`).
4. **Flat on its choice.** `Stage::Settled`: `settled_ws()` names the
   face's workspace, and `tick_cube` switches unless the compositor
   says the view is there already — asked, not assumed: closing the
   last window of the active workspace in cube space moves the view by
   itself. Then `hold_ms` for the compositor's own workspace
   animation, and the end — `end_anim` gives the pointer back before
   the idle frame.

**A close in cube space** (`close_in_cube`, from `Request::Close` while
a cube is up — SUPER+Q and its named-effect variants). The storm chain
does not run: under the opaque overlay it found only its own ghost.

1. *Where.* `CubeCore::pick(x, y)` is the inverse of the shader's
   view: a ray from the camera through the pixel, into the body's
   frame, met with every face's plane — a face's die colour beyond its
   image included, for the nearest surface is the one on screen even
   where nothing lives on it — and the nearest hit wins. It gives the
   face and `(u, v)` on its image, which is the full output's, so the
   point on the workspace is `(u·W, v·H)/scale`. The compositor's
   window list for that workspace (`windows_on_workspace`) names the
   window: floating above tiled, else the compositor's first.
2. *The close, now.* `Compositor::close_window` — by address; the
   Hyprland adapter's used to send a key the dispatcher does not read
   and closed the *focused* window, which the storm chain's focus
   dance hid — is dispatched at once and unseen: the face is a capture,
   the overlay is opaque, and the workspace is off screen unless it is
   the view's. It is not trusted: the effect's end asks for the window
   again.
3. *The effect on the face* (`FaceClose`, `CloseStage::Effect`). The
   window's pixels are cropped out of the face's capture
   (`Gpu::crop` — a copy: the texture pipeline fits a whole texture to
   its rect by the overlay's size, and would squash it into any
   smaller target), and `close_effect` is built as for the screen, the
   point of the pick as its pointer. Each frame, *before* the cube's
   own frame collects the faces (`paint_face_closes`), the face's
   capture and the effect's ops are rendered into a texture of the
   face's own (`Gpu::render_to_texture` — `render` split at the
   surface: everything but acquiring and presenting), and that texture
   is what the face shows.
4. *The glide* (`CloseStage::Reflow`). The window gone, the face is
   rebuilt from what is in hand — it cannot be captured again while the
   overlay is opaque over it: every old tile erased to the compositor's
   background (`holes`), and each survivor's old pixels cropped out
   and drawn gliding from its old tile to its new one over 260 ms. A
   window still there instead means the close was refused or dropped:
   the face goes back to what it was.
5. *The re-form.* A workspace with nothing left goes, and
   `CubeCore::workspace_gone` re-makes the solid: the face is dropped,
   `die_for` gives the new die (six → five is the cube losing its
   ends), and `Stage::Reforming` recedes
   (`recede`, 3.2 half-heights) and fades every face (`dim`, the spare
   slot of each slice in the block) to the black it stands against,
   re-aims at the workspace that was in front — wherever the new shape
   keeps it, at the nearest equivalent turn so the hand's winding is
   not unwound — and comes back. A select asked meanwhile leaves when
   it is back. On the way out, or with one workspace left, it is
   re-aimed at once and the cube lands.

The honest limit is step 4: a survivor's old pixels in its new tile is
what the compositor itself shows while an app redraws after a resize,
and the closed tile is a flat colour where nothing refilled it. Hyprland
has a layer rule, `no_screen_share`, that would leave the overlay out of
captures and let the face be captured again for real — at the price of
the cube missing from every screenshot and recording made while it is
up. Not shipped: that trade is Brian's to choose.

A cube that lands on the face it came from needs no switch, and still
ends (the first version never called `switched` on that road, and sat
there). The rigs' first runs also found: a cube up must come down
before *any* capture (`begin_capture` does), or it is in the picture.

## The socket API

`$XDG_RUNTIME_DIR/hypreffectsd.sock` (override `HYPREFFECTSD_SOCKET`),
one JSON object per connection. `Request`:

| request | CLI |
|---|---|
| `Close { duration_ms, effect }` | `close [ms]`, `lava`, `tidal`, `portal`, `fire` |
| `Preview { effect, duration }` | `preview <effect> [ms]` — nothing closed, moved or dragged |
| `Workspace { target, move }` | `workspace [--move] <target>` |
| `Cube { drag }` | `cube [--drag]` — asked again while up, it lets go |
| `Float`, `Swap { dir }` | `float`, `swap <dir>` |
| `Stash`, `Open` | `stash`, `open` |
| `Release { tex }` | `release <tex>` — drop a capture's texture |
| `Capture { rect, toplevel, workspace }` | `capture [x y w h]`, `capture toplevel`, `capture workspace <name>` |
| `Play`, `Puddle`, `Flash` | `ghost <tex>` plays a captured texture; `puddle` is the look-dev pool; `flash` |
| `Stop`, `Status`, `Shutdown` | `stop`, `status` (busy flags, hidden windows, effect list), `shutdown` |

`reveal-all` is a CLI command with no request behind it: it speaks to
the compositor directly and needs no daemon, which is what makes it
the failsafe.

Replies: `{"event":"done"}` when the animation ends,
`{"event":"superseded"}` when another replaced it, `{"error":"…"}`.
The client reads one reply and exits with its code; a keybind's
command must therefore never *wait* on the daemon for the action to
happen — the daemon does the action, and the CLI's fallback covers a
daemon that is not there.

## Building, testing, changing

```sh
cargo build --release          # compiles the ports, validates every shader
cargo test                     # unit tests, the SIMD/scalar agreement, the seam guard
./target/release/hypreffectsd daemon
./target/release/hypreffectsd preview <effect> [ms]     # judge an effect, nothing dies
./target/release/hypreffectsd debugrender <style> <p> <t> <dur> out.ppm   # no daemon
tools/rig-move.sh              # the workspace chains on a disposable window
tools/rig-cube.sh              # the cube, with the compositor moving the pointer
```

- `cargo test` is the gate for shaders and the seam; nothing reaches the
  GPU that naga has not seen.
- The **rig** (`tools/rig-move.sh`) flips the view to a scratch
  workspace for a few seconds and needs the desk's owner's leave. Its
  first unchecked run moved the wrong window: every step is verified
  in it now, and it stops at the first surprise. Extend it rather than
  testing a chain by hand on someone's desktop.
- Before any commit: `git status --short`. The repo has both a root
  `build.rs` and a directory `build/`; `git add -A build …` names the
  directory and leaves the file behind.

### Adding things

- **An original effect**: a WGSL file under `shaders/`, a mesh piece, a
  pipeline, a `DrawOp` arm, an `Animation` — the README's "Writing
  shaders" walks it on `lava.wgsl`.
- **A library effect**: its `.frag` in `resources/bmw/` and a line in
  `defaults.json`; the build fails until it compiles or is classified
  in `skip.txt`.
- **A compositor**: a new file in `src/compositor/` implementing the
  trait; nothing else changes. The protocol XMLs in `protocols/` are
  generated by `wayland-scanner` in `src/wayland.rs`'s
  `ext_protocols`, one module per XML, and are compositor-neutral
  except `hyprland-toplevel-export-v1` and
  `hyprland-workspace-image-capture-source-v1`.

## Packaging

`packaging/PKGBUILD` builds the daemon from the git tag `v<pkgver>` and
installs the binary to `/usr/bin/hypreffectsd` and a user unit to
`/usr/lib/systemd/user/hypreffectsd.service` (`ExecStart` and
`ExecStopPost` point at `/usr/bin`, not a checkout):

```sh
git clone https://github.com/runningnak3d/hypreffectsd
cd hypreffectsd/packaging && makepkg -si
systemctl --user enable --now hypreffectsd
```

The daemon needs no config file; `hypreffectsd config init` writes
one. Hyprland is the only compositor implemented, and the keybinds
that route actions through the daemon are the user's to add (the
README has the lines).
