# stormd

A compositor-independent **animation overlay daemon** for Hyprland (and
any wlroots-style Wayland compositor with layer-shell + screencopy).

A transparent fullscreen GPU-rendered overlay lives on the focused
output. An API (unix socket, JSON) drives animations over it — the plan
is that a window's own pixels (captured via screencopy) become the
source material: **windows don't close, they dissolve into a storm.**

Status: **M0 — skeleton daemon** (per the spec in
`~/.opencode/storm-engine-spec.md`).

- [x] M0 wayland connect → layer-shell surface (top layer, fullscreen,
      keyboard-free) on the focused output → wgpu on that surface →
      transparent idle frame → unix-socket API → `flash` animation.
      **Zero CPU/GPU between animations** (blocking poll, no commits
      when idle; verified 0 CPU ticks while idle).
- [ ] M1 screencopy a window region → GPU texture; flash the capture back.
- [ ] M2 tornado module (port `genie.frag` storm math into a wgpu
      fragment shader; source = captured window texture).
- [ ] M3 hyprland lifecycle: hidden-workspace handoff, SUPER+Q wrapper,
      open (reverse) module.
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
stormd flash <color> [ms]    flash the overlay; waits for completion
stormd status                daemon state
stormd stop                  cancel the running animation
stormd shutdown              stop the daemon
```

Colors: names (`red green blue white black yellow cyan magenta orange
purple pink gray transparent`), `#rgb`/`#rrggbb`/`#rrggbbaa`, or
`[r,g,b(,a)]` (0..1, sRGB).

## Protocol

Socket: `$XDG_RUNTIME_DIR/stormd.sock` (override `STORMD_SOCKET`).
One JSON object per request/response, newline-terminated.

```jsonc
{"cmd":"flash","color":"red","duration_ms":600}   // reply: done (after it finishes)
{"cmd":"stop"}                                    // reply: done (or idle)
{"cmd":"status"}                                  // reply: version/output/overlay/anim
{"cmd":"shutdown"}                                // reply: shutdown
```

A running flash replaced by a newer one replies `{"event":"superseded"}`.

The `flash` shape anticipates the full play protocol
(`{"cmd":"play","anim":"tornado","rect":{...},"tex":<id>,...}`) —
capture textures and rects arrive with M1/M2.

## Architecture

```
stormd (daemon, single-threaded event loop)
├── src/wayland.rs  layer-shell surface (sctk 0.21) + poll loop:
│                   wayland socket ⇄ API socket ⇄ animation deadline
├── src/gpu.rs      wgpu (RADV/Vulkan, GL fallback) on the wl_surface;
│                   clear-only passes in M0, pipeline in M2
├── src/anim/       Animation trait + flash module (tornado = M2)
├── src/api.rs      JSON protocol, socket lifecycle, CLI client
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
the binary.

## Known M0 limitations

- Integer buffer scale only (`wl_surface.set_buffer_scale`); fractional
  scaling via viewporter is future work. Fine on scale-1 outputs (this
  machine: eDP-1 1920×1200 @ 1).
- One client connection at a time (concurrent clients get a `busy`
  error). The API thread model may change with M2.
- `flash` caps duration at 60 s.
