#!/bin/bash
# SPDX-FileCopyrightText: 2026 Brian Rook
#
# SPDX-License-Identifier: GPL-3.0-or-later

# The move-and-follow rig: a disposable kitty on a scratch workspace, the
# chain driven by command, the view put back. For shaking a workspace
# chain down without anyone's hands — and without anyone's windows.
#
# It flips the view to the scratch workspace for about four seconds:
# Brian's leave first, every time (the handoff's rule for working on his
# desktop). Nothing of his is touched: the chain runs only on the
# verified dummy, and his focused window is handed back at the end.
#
# Hyprland 0.57 speaks Lua only — there is no `hyprctl dispatch <name>
# <args>`; `hyprctl eval` wraps its argument in `return`, so one
# statement, no trailing `; return …`. The first version of this script
# used the dead form, its setup failed in silence, it did not check, and
# the chain ran on Brian's focused terminal three times (2027-01-01).
# Every step is verified now and the script stops at the first surprise.
#
#   tools/rig-move.sh            # from the repo root
set -u
cd "$(dirname "$0")/.."
B="$PWD/target/release/hypreffectsd"
S="${XDG_DATA_HOME:-$HOME/.local/share}/opencode-scratch/morph"
SCRATCH=9
DEST=10
mkdir -p "$S"
lua() { hyprctl eval "$1" 2>&1 | head -1; }

ON=$(hyprctl activeworkspace -j | jq -r .name)
FA=$(hyprctl activewindow -j | jq -r .address)      # the focused window, to hand back
T0=$(date "+%Y-%m-%d %H:%M:%S")
fail() {
  echo "RIG ABORT: $*"
  [ -n "${ADDR:-}" ] && lua "hl.dispatch(hl.dsp.window.close({ window = 'address:$ADDR' }))" >/dev/null
  lua "hl.dispatch(hl.dsp.focus({ window = 'address:$FA' }))" >/dev/null
  exit 1
}

echo "he is on $ON, focused $FA ($(hyprctl activewindow -j | jq -r .class))"
[ "$(lua "hl.exec_cmd('kitty --class hypreffectsd-test --override background=#0f1014', { workspace = '$SCRATCH silent' })")" = "ok" ] || fail "spawn"
ADDR=""
for _ in $(seq 1 30); do
  ADDR=$(hyprctl clients -j | jq -r '.[] | select(.class=="hypreffectsd-test") | .address' | head -1)
  [ -n "$ADDR" ] && break
  sleep 0.1
done
[ -n "$ADDR" ] || fail "the dummy never mapped"
where() { hyprctl clients -j | jq -r --arg a "$ADDR" '.[] | select(.address==$a) | .workspace.name'; }
echo "dummy $ADDR on $(where)"
[ "$(where)" = "$SCRATCH" ] || fail "the dummy is not on $SCRATCH"
focused_is_dummy() { [ "$(hyprctl activewindow -j | jq -r .address)" = "$ADDR" ]; }

lua "hl.dispatch(hl.dsp.focus({ window = 'address:$ADDR' }))" >/dev/null
sleep 0.6
[ "$(hyprctl activeworkspace -j | jq -r .name)" = "$SCRATCH" ] || fail "the view did not go to $SCRATCH"
focused_is_dummy || fail "the dummy is not focused ($(hyprctl activewindow -j | jq -r .class) is)"
echo "view $SCRATCH, the dummy focused — running the chain"

run() { # label, target, first frame number
  ( "$B" workspace --move "$2" >/dev/null 2>&1 & )
  for i in 0 1 2 3 4 5; do grim "$S/rig$((i + $3)).png"; sleep 0.03; done
  sleep 1.0
  echo "after $1 → $2: view $(hyprctl activeworkspace -j | jq -r .name); dummy on $(where)"
  focused_is_dummy || fail "focus is not on the dummy"
}
run "$SCRATCH" "$DEST" 1       # a workspace that does not exist yet
run "$DEST" "$SCRATCH" 7       # back: the one it left was emptied and destroyed
run "$SCRATCH" "$DEST" 13      # once more

lua "hl.dispatch(hl.dsp.window.close({ window = 'address:$ADDR' }))" >/dev/null
sleep 0.4
lua "hl.dispatch(hl.dsp.focus({ window = 'address:$FA' }))" >/dev/null
sleep 0.6
echo "restored: view $(hyprctl activeworkspace -j | jq -r .name), focused $(hyprctl activewindow -j | jq -r .class) ($(hyprctl activewindow -j | jq -r .address)); dummies $(hyprctl clients -j | jq '[.[] | select(.class=="hypreffectsd-test")] | length'), sheets $(hyprctl clients -j | jq '[.[] | select(.class=="hypreffectsd-sheet")] | length'); workspaces $(hyprctl workspaces -j | jq -c '[.[].id]'); status $("$B" status | jq -c '{busy, hidden}')"
echo "--- journal ---"
journalctl --user -u hypreffectsd --since "$T0" --no-pager -o short-precise |
  sed -E 's/^[^ ]+ [^ ]+ ([^ ]+) omarchy hypreffectsd\[[0-9]+\]: \[[^]]*Z +([A-Z]+) +hypreffectsd::[a-z]+\] /\1 \2 /' |
  grep -v "bound\|wgpu\|present mode\|surface format" | cut -c1-180
