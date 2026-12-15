# hypreffectsd

**A GPU animation overlay daemon for Hyprland.** A transparent fullscreen
overlay lives above your desktop; a Wayland client captures windows with
screencopy and replays their pixels through WGSL shaders. Windows don't
close — they are **sucked into a tornado, corkscrewing into a drain**
while a invisible ghost placeholder holds their tile so the layout never
moves.

```
SUPER+Q  →  capture → cloth sheet (pixel-identical) → ghost placeholder
         →  target dies under the sheet → pour: the sheet corkscrews
            around the funnel into the drain → ghost released (or it
            stays resident, invisibly holding an emptied workspace)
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

## Install

```sh
git clone https://github.com/runningnak3d/hypreffectsd
cd hypreffectsd
cargo build --release
cp packaging/hypreffectsd.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now hypreffectsd
```

Bind a key in your Hyprland config (Omarchy Lua style):

```lua
o.bind("SUPER + Q", "Effect close",
       "~/Work/hypreffectsd/target/release/hypreffectsd close")
```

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
hypreffectsd stash                 # storm it, but keep it in a hidden silo
hypreffectsd open                  # reverse storm: materialize it back
hypreffectsd flash 200 0x55aad8    # simple color flash
hypreffectsd capture 100 100 800 600
hypreffectsd status | jq
```

JSON shapes (newline-delimited, one request per connection):

```json
{"Close": {"duration_ms": 2000}}
{"Flash": {"duration_ms": 200, "color": [0.33, 0.67, 0.85]}}
```

Replies: `{"event": "done"}` at animation end, `{"event": "superseded"}`
if another animation replaced this one, or `{"error": "..."}`.

---

## Writing shaders

Everything visual is WGSL in [`shaders/`](shaders/). The daemon loads
`shaders/tornado.wgsl` (the storm family) and `shaders/ghost.wgsl`
(plain textured quads) at startup; naga parses and validates them —
`cargo test` fails with an exact byte span on any syntax error, so
shader mistakes never reach the GPU.

### The model

One static mesh, forever. All shape and motion live in the **vertex
shader**, driven by a single uniform block:

```wgsl
struct Storm {
    rect:     vec4<f32>,  // the target window: x, y, w, h (buffer px)
    out_time: vec4<f32>,  // overlay W, H, time_s, progress 0..1
    geom:     vec4<f32>,  // axis_x, mouth_y, r_mouth, drain_y
    params:   vec4<f32>,  // twist, turbulence, darkness, feed
    params2:  vec4<f32>,  // bands, width, horizon, rim_glow
    extra:    vec4<f32>,  // effect-specific scratch (shadow pass, …)
};
```

Each mesh vertex carries:

```wgsl
@location(0) h:     f32,          // 0 = drain, 1 = mouth
@location(1) theta: f32,          // angle around the funnel axis
@location(2) kind:  f32,          // which piece am I?
@location(3) uv:    vec2<f32>,    // capture-texture coordinates
@location(4) aux:   vec2<f32>,    // per-piece payload (seed, delay, …)
```

The mesh is built once (`build_storm_mesh` in `src/gpu.rs`) into six
*pieces* — ranges of the index buffer. A draw selects a piece by index
range; the vertex shader switches on `kind`:

| kind | piece | what it is |
|------|-------|------------|
| 0 | window quad | flat capture playback (24×16 grid) |
| 1 | funnel tube | the tornado body (110×26 θ×h rings) |
| 2 | streamers | helical strips of the window's pixels |
| 3 | drain debris | billboards orbiting the mouth |
| 4 | deconstruct | the window shatters into 14×10 pieces |
| 5 | genie | the close pour: structured rows → wrap |

### The camera

Everything projects through one helper — a screen-aligned perspective
camera pinned at `CAM_D` pixels out of the screen:

```wgsl
fn to_clip(p: vec3<f32>) -> vec4<f32>
```

`z = 0` maps 1:1 onto overlay pixels, so screen-space geometry
(rects, the drain) and 3D geometry (the funnel, wrapped ribbons) share
one coordinate system. Anything with `z != 0` gets real perspective.

### Adding an effect style

A "style" is a pipeline choice + mesh piece + shader branches. To add
one (say, lava):

1. **Mesh piece** — push vertices into `build_storm_mesh` with your
   `kind` id and vertex payload (`uv` = capture coordinates, `aux` =
   per-vertex constants, `h`/`theta` = funnel coordinates if you want
   them). Record the index range as a `StormPiece`.
2. **Style enum** — add a variant to `StormStyle` (`src/gpu.rs`) and a
   pipeline bound to your piece's index range. Same shader, same
   uniform layout — only the entry point differs.
3. **Vertex branch** — `if (kind < 6.5) { … }` in the storm `vs`:
   compute per-vertex position from `uniforms`, `uv`, and `aux`.
   Output `out.pos = to_clip(world)` plus whatever `out.h`/`out.aux`
   the fragment stage needs.
4. **Fragment branch** — sample the capture with `in.uv`, shade, and
   return **premultiplied alpha** (`vec4(color * a, a)` — the overlay
   surface is premultiplied).
5. **Animate** — everything is a function of `st.out_time.z` (time)
   and `st.out_time.w` (progress 0→1). Noise comes from the genie
   hash/fbm helpers at the top of the file.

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
- **Ghost discipline.** The compositor's close/signal act on the
  *focused* window regardless of any address. Every kill in the chain
  is therefore preceded by a verified direction-refocus and followed by
  an existence check; failures retry, degrade, and finally cancel with
  an error rather than claiming a false success.
- **Residents.** A ghost holding an emptied workspace is left mapped
  until a window opens there (`openwindow` via socket2) or the view
  moves on. It is invisible by rule (`no_blur`, `no_shadow`,
  `border_size 0`, `rounding 0`) and requests client-side decorations.

---

## Status & roadmap

- [x] overlay, capture, tornado, close/stash/open lifecycle
- [x] genie corkscrew close (resident ghost hold, workspace scoping)
- [x] invisible placeholders (CSD + chrome rules)
- [ ] **lava** — a pool under the window that it melts into, flames
      licking neighboring windows (the ghost architecture exists for
      exactly this: effects that temporarily touch other windows)
- [ ] genie-open — new windows materialize with the reverse storm
- [ ] multi-output, dmabuf zero-copy capture
- [ ] a focus/address plugin so closes never depend on compositor focus

The genie math descends from [hyprimate](https://github.com/hyprland-community/hyprimate)'s
genie effect (S-snake axis, concave taper, pixel streamers) — ported to
WGSL and then mutated beyond recognition.
