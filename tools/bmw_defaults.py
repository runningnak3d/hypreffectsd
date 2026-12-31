#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Brian Rook
#
# SPDX-License-Identifier: GPL-3.0-or-later
"""Generate src/anim/bmw_defaults.rs from resources/bmw/defaults.json.

defaults.json is read out of Burn-My-Windows' schema and effect JS (see
the README there). This turns it into the static table the daemon sets
library uniforms from: Val for literals, Def::Random for Math.random()
seeds (seeded per component at run time), Def::Host for values that
depend on the window, the stage or the pointer (the host computes them).

    python3 tools/bmw_defaults.py
"""
import json
import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = os.path.join(ROOT, "resources", "bmw", "defaults.json")
OUT = os.path.join(ROOT, "src", "anim", "bmw_defaults.rs")

LAYERED_OR_TEXTURE = {
    # keep in step with resources/bmw/skip.txt
    "aperture-panels", "morph", "wormhole", "broken-glass", "matrix",
    "paint-brush", "snap", "trex",
}


def val(v, ty):
    if isinstance(v, bool):
        return f"Val::B({'true' if v else 'false'})"
    if isinstance(v, (int, float)):
        return f"Val::F({float(v)!r})"
    if isinstance(v, list):
        n = len(v)
        assert n in (2, 3, 4), v
        return f"Val::V{n}([{', '.join(repr(float(x)) for x in v)}])"
    raise ValueError(v)


def main():
    d = json.load(open(SRC))
    lines = [
        "// @generated from resources/bmw/defaults.json by tools/bmw_defaults.py — do not edit.",
        "// SPDX-FileCopyrightText: 2026 Brian Rook",
        "//",
        "// SPDX-License-Identifier: GPL-3.0-or-later",
        "",
        "//! BMW's own defaults for every ported effect, read out of its schema",
        "//! and effect JS: the uniform values its JavaScript would set at the",
        "//! start of an animation when the user has changed nothing.",
        "//! `Def::Random` is a Math.random() seed, drawn per component at run",
        "//! time; `Def::Host` is a value that depends on the window, the stage",
        "//! or the pointer, which `EffectAnim::port` computes.",
        "",
        "use super::{Def, EffectDefaults, Val};",
        "",
        "pub static DEFAULTS: &[EffectDefaults] = &[",
    ]
    n = 0
    for nick in sorted(d):
        if nick in LAYERED_OR_TEXTURE:
            continue
        e = d[nick]
        sx, sy = e["actor_scale"]
        lines.append(f"    EffectDefaults {{")
        lines.append(f"        nick: {json.dumps(nick)},")
        lines.append(f"        animation_ms: {e['animation_time_ms']},")
        lines.append(f"        actor_scale: [{float(sx)!r}, {float(sy)!r}],")
        lines.append("        uniforms: &[")
        for u in e["uniforms"]:
            v = u["default"]
            if v is None:
                continue  # a texture sampler; those effects are skipped
            if v == "RANDOM":
                lines.append(f"            ({json.dumps(u['name'])}, Def::Random),")
            elif v == "RUNTIME":
                lines.append(f"            ({json.dumps(u['name'])}, Def::Host),")
            else:
                lines.append(f"            ({json.dumps(u['name'])}, Def::Val({val(v, u['type'])})),")
        lines.append("        ],")
        lines.append("    },")
        n += 1
    lines.append("];")
    open(OUT, "w").write("\n".join(lines) + "\n")
    print(f"wrote {OUT}: {n} effects")


if __name__ == "__main__":
    sys.exit(main())
