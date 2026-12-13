# stormd

A compositor-independent **animation overlay daemon** for Hyprland (and
any wlroots-style Wayland compositor with layer-shell + screencopy).

A transparent fullscreen GPU-rendered overlay lives on the focused
output. An API (unix socket, JSON) drives animations over it — the plan
is that a window's own pixels (captured via screencopy) become the
source material: **windows don't close, they dissolve into a storm.**

Status: **M2 — tornado** (per the spec in
`~/.opencode/storm-engine-spec.md`).

- [x] M0 wayland connect → layer-shell surface (top layer, fullscreen,
      keyboard-free) on the focused output → wgpu on that surface →
      transparent idle frame → unix-socket API → `flash` animation.
      **Zero CPU/GPU between animations** (blocking poll, no commits
      when idle; verified 0 CPU ticks while idle).
- [x] M1 **capture**: `zwlr_screencopy_v1` → SHM pool → wgpu texture.
      `capture` grabs the focused window (or any rect); `ghost` plays
      the pixels back pixel-perfect at their rect (verified live:
      screencopy → texture → overlay, crop-diff ≈ 0), then transparent.
- [x] M2 **tornado**: a real 3D storm over the overlay — perspective
      camera, parametric funnel mesh (genie's S-snake axis + concave
      taper), the window's own pixels streaming down as helical
      streamers, drain debris, form/feed/collapse lifecycle, ~60 fps
      while animated, transparent idle after.
- [x] M3 **lifecycle**: SUPER+Q storms the focused window away —
      capture → teleport to a hidden silo workspace → tornado over the
      ghost → kill on completion. `stash`/`open` pair for the reverse:
      the storm keeps the window hidden; a reversed tornado
      materializes it back onto its workspace. Verified with real
      SUPER+Q keypresses (ydotool).
- [ ] M4 move-storm, workspace transitions, more modules.

## Quick start

```sh
cargo build --release
./target/release/stormd daemon &        # the daemon (foreground process)
./target/release/stormd flash red       # M0 deliverable: screen flashes red
./target/release/stormd status
./target/release/stormd shutdown
```

`flash` waits until the animation completes (its reply is
`{"event":"done"}`), so scripts can sequence on it.

## CLI

```
stormd [daemon]              run the daemon (foreground)
stormd close [ms]            SUPER+Q flow: storm-close the focused window
stormd stash [ms]            storm-minimize the focused window (kept hidden)
stormd open [ms] [0xADDR]    reverse-storm: materialize the last stash
stormd flash <color> [ms]    flash the overlay; waits for completion
stormd capture [x y w h]     capture the focused window (or rect) → tex id
stormd ghost <tex> [ms]      draw a capture back at its rect; waits
stormd tornado <tex> [ms]    the 3D storm eats the capture; waits
stormd release <tex>         free a captured texture
stormd status                daemon state (textures + silo)
stormd stop                  cancel the running animation
stormd shutdown              stop the daemon
```

The SUPER+Q binding lives in `~/.config/hypr/bindings.lua`
(`o.bind("SUPER + Q", "Storm close (stormd)", ".../stormd close")`).
The daemon must be running — systemd user unit in `packaging/`.

Colors: names (`red green blue white black yellow cyan magenta orange
purple pink gray transparent`), `#rgb`/`#rrggbb`/`#rrggbbaa`, or
`[r,g,b(,a)]` (0..1, sRGB).

## Protocol

Socket: `$XDG_RUNTIME_DIR/stormd.sock` (override `STORMD_SOCKET`).
One JSON object per request/response, newline-terminated.

```jsonc
{"cmd":"flash","color":"red","duration_ms":600}   // reply: done (after it finishes)
{"cmd":"close","duration_ms":600}                 // storm-close focused: silo → tornado → kill
{"cmd":"stash","duration_ms":600}                 // storm-minimize: silo → tornado → keep
{"cmd":"open","duration_ms":600,"address":"0x.."} // reverse tornado → unhide (default: last stash)
{"cmd":"capture"}                                 // focused window → captured{tex,size,rect}
{"cmd":"capture","rect":{"x":0,"y":0,"w":400,"h":300}}
{"cmd":"play","anim":"ghost","tex":1,"duration_ms":800}  // reply: done
{"cmd":"play","anim":"tornado","tex":1,"duration_ms":1200}
{"cmd":"play","anim":"tornado","tex":1,
 "params":{"twist":1.2,"darkness":1.1,"turbulence":1.4}} // all optional
{"cmd":"release","tex":1}                         // reply: released
{"cmd":"stop"}                                    // reply: done (or idle)
{"cmd":"status"}                                  // version/output/overlay/textures/silo/…
{"cmd":"shutdown"}                                // reply: shutdown
```

Tornado params (all optional, unitless multipliers unless noted):
`twist` spin speed, `bands` striation count, `darkness` column
opacity, `feed` how hard the window tears in, `turbulence` axis
bow + streak noise, `width` mouth radius factor, `horizon` drain
consumption, `rim_glow` drain lip, `tip_depth` px above the bottom
edge. duration_ms 0 = per-anim default (ghost 600, tornado 1200).

A running animation replaced by a newer one replies
`{"event":"superseded"}`; rejections are `{"ok":false,"error":…}`.

`capture` works against the overlay's output, pre-clipped to its
bounds; the compositor's screencopy delivers into a SHM pool and the
pixels upload as a `Bgra8Unorm` texture (`y_invert` honored). Captures
live in the daemon until `release`d (or the session ends).

The `flash` shape anticipates the full play protocol
(`{"cmd":"play","anim":"tornado","rect":{...},"tex":<id>,...}`) —
capture textures and rects arrive with M1/M2.

## Architecture

```
stormd (daemon, single-threaded event loop)
├── src/wayland.rs  layer-shell surface (sctk 0.21) + poll loop:
│                   wayland socket ⇄ API socket ⇄ animation/capture
│                   deadlines; screencopy capture state machine;
│                   animated pieces render on a 16ms poll timeout
│                   (FIFO present backpressure = vsync lock)
├── src/gpu.rs      wgpu (RADV/Vulkan, GL fallback) on the wl_surface;
│                   ghost pipeline; tornado pipelines + parametric
│                   storm mesh; 256B-aligned texture upload
├── src/anim/       Animation trait; flash (M0), ghost (M1),
│                   tornado (M2 — 3D funnel, streamers, debris)
├── src/api.rs      JSON protocol, socket lifecycle, CLI client
├── shaders/ghost.wgsl     fullscreen quad, rect crop + sample
├── shaders/tornado.wgsl   3D storm: screen-aligned perspective
│                   camera, genie funnel math in the vertex shader,
│                   genie shading in the fragment stage
└── src/main.rs     CLI dispatch + daemon loop (reconnects on
                    compositor loss → survives hyprland restarts)
```

State machine per animation: Idle → Play(t) → transparent idle. The
overlay commits only dirty frames — the Vulkan/GL WSI attaches and
commits inside `present()`, and the loop has no timers when idle.

## Hyprland specifics

- The overlay targets the **focused output** (`hyprctl monitors -j`,
  `focused: true`), falling back to the first output.
- Layer: `Top`, anchored fullscreen, `exclusive_zone -1` (ignores
  bars), keyboard interactivity `None` — it never steals focus.
- Hyprland restart kills the wayland connection; the daemon logs it and
  reconnects after 1 s (proven live during development).
- Test on ws 6 with a WHITE background window once M1/M2 land (dark
  terminals in occluded slots are invisible in screenshots).

## Environment / debugging

```
STORMD_SOCKET   socket path override
WGPU_BACKEND    vulkan | gl        (default: vulkan, gl fallback)
RUST_LOG        log filter         (default: info)
```

Daemon logs: adapter, output, surface format/alpha mode, session
lifecycle. Run the daemon with `RUST_LOG=debug` for more.

## systemd user unit

```sh
cp packaging/stormd.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now stormd
```

`Restart=on-failure` + the in-daemon reconnect loop = survives hyprland
restarts. Remove the unit's `ExecStart` path assumptions if you move
the binary. Logs: `journalctl --user -u stormd -f`. (Installed and
enabled on this machine as of M3.)

## Known M3 limitations

- Integer buffer scale only (`wl_surface.set_buffer_scale`); fractional
  scaling via viewporter is future work. Fine on scale-1 outputs (this
  machine: eDP-1 1920×1200 @ 1).
- One client connection at a time (concurrent clients get a `busy`
  error).
- One capture in flight at a time; captures must be on the overlay's
  output (single-monitor assumption until M4).
- Capture uses the SHM path (~9 MB memcpy for a fullscreen grab);
  dmabuf zero-copy is a future optimization.
- Animation/capture durations cap at 60 s.
- Animated frames are timer-paced (~16 ms) rather than frame-callback
  paced: Hyprland + Mesa's WSI delivered callbacks unreliably for this
  overlay (present commits race the client-queue frame request). FIFO
  backpressure keeps the timer vsync-locked in practice.
- Drain is always screen bottom-center (genie rule); per-window drain
  targeting is M4 territory.
- Silo records live in the daemon: a daemon restart orphans windows
  hidden in `special:storm` (they're still killable/recoverable via
  plain hyprctl — check `special:storm`).
- The `close` flow kills the window when the storm ends. If the daemon
  dies mid-storm, the reconnect loop's session teardown still runs the
  kill (the close completes even across a compositor hiccup).
