#!/bin/bash
# SPDX-FileCopyrightText: 2026 Brian Rook
#
# SPDX-License-Identifier: GPL-3.0-or-later

# The cube's rig: four runs, none of which needs a hand. The pointer is
# moved by the compositor (Hyprland's Lua `hl.dsp.cursor.move`), which
# arrives at the overlay as real motion — so the drag can be exercised
# without anyone's mouse. Run 3 turns the cube a whole face, and the
# view lands on another workspace for about two seconds; the view and
# the focus are handed back at the end. Brian's leave first, every time.
#
# Guarded like tools/rig-move.sh: every step is checked, it stops at the
# first surprise, and no command goes to a daemon that is not the one
# the rig started with. If a cube is somehow still up, `stop` takes it
# down and the pointer with it.
#
#   tools/rig-cube.sh            # from the repo root
set -u
cd "$(dirname "$0")/.."
B="$PWD/target/release/hypreffectsd"
S="${XDG_DATA_HOME:-$HOME/.local/share}/opencode-scratch/morph"
mkdir -p "$S"
lua() { hyprctl eval "$1" 2>&1 | head -1; }
pid() { systemctl --user show -p MainPID --value hypreffectsd; }
st() { "$B" status 2>/dev/null | jq -c '{cube, pointer}'; }
P0=$(pid)
FA=$(hyprctl activewindow -j | jq -r .address)   # his focused window, to hand back
CUR=$(hyprctl cursorpos)                          # and where the pointer was
ON=$(hyprctl activeworkspace -j | jq -r .name)
T0=$(date "+%Y-%m-%d %H:%M:%S")
same() { [ "$(pid)" = "$P0" ] || { echo "RIG ABORT: the daemon changed (pid $(pid), was $P0) — its log:"; journalctl --user -u hypreffectsd --since "$T0" --no-pager -o cat | tail -12 | cut -c1-160; exit 1; }; }
down() { "$B" status 2>/dev/null | jq -e '.cube' >/dev/null && { "$B" stop >/dev/null 2>&1; sleep 0.5; }; }
view() { hyprctl activeworkspace -j | jq -r .name; }

echo "he is on $ON, focused $FA ($(hyprctl activewindow -j | jq -r .class)); pid $P0"

# 1: raised by command, let go by command — the view does not move.
( "$B" cube >/dev/null 2>&1 & ); sleep 0.9; same
echo "1 up:    $(st)"; grim "$S/cube-idle.png"
"$B" cube >/dev/null; sleep 1.7; same
echo "1 down:  $(st); view $(view)"

# 2: a drag that turns it less than half a face — it snaps back.
( "$B" cube --drag >/dev/null 2>&1 & ); sleep 0.7; same
for x in 1200 1230 1260 1290 1300; do lua "hl.dispatch(hl.dsp.cursor.move({ x = $x, y = 600 }))" >/dev/null; sleep 0.05; done
grim "$S/cube-turned.png"
"$B" cube >/dev/null; sleep 1.7; same
echo "2 down:  $(st); view $(view) (was $ON)"

# 3: a drag down (the tilt) and a whole face to the left — it lands there.
( "$B" cube --drag >/dev/null 2>&1 & ); sleep 0.7; same
for y in 640 700 760 820 880 920; do lua "hl.dispatch(hl.dsp.cursor.move({ x = 1000, y = $y }))" >/dev/null; sleep 0.05; done
grim "$S/cube-tilted.png"
for x in 970 910 850 790 730 670 610; do lua "hl.dispatch(hl.dsp.cursor.move({ x = $x, y = 920 }))" >/dev/null; sleep 0.05; done
grim "$S/cube-turning.png"
"$B" cube >/dev/null; sleep 1.8; same
LANDED=$(view)
echo "3 down:  $(st); view $LANDED (was $ON)"

# 4: idle — no hand for idle_s, and it lets go by itself.
( "$B" cube >/dev/null 2>&1 & ); sleep 1.0; same
echo "4 up:    $(st) — waiting it out"
sleep 9; same
echo "4 down:  $(st)"

lua "hl.dispatch(hl.dsp.focus({ window = 'address:$FA' }))" >/dev/null
lua "hl.dispatch(hl.dsp.cursor.move({ x = ${CUR%,*}, y = ${CUR#*,} }))" >/dev/null
sleep 0.5
down
echo "restored: view $(view), focused $(hyprctl activewindow -j | jq -r .class) ($(hyprctl activewindow -j | jq -r .address)); $(st)"
echo "--- journal ---"
journalctl --user -u hypreffectsd --since "$T0" --no-pager -o short-precise |
  sed -E 's/^[^ ]+ [^ ]+ ([^ ]+) omarchy hypreffectsd\[[0-9]+\]: \[[^]]*Z +([A-Z]+) +hypreffectsd::[a-z]+\] /\1 \2 /' |
  grep -i "cube\|warn\|error\|panicked" | cut -c1-170
