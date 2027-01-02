#!/usr/bin/env python3
"""Turn ui/tokens.toml into tokens.css. Python 3 stdlib only; nothing is installed, nothing runs.

    scripts/gen-tokens-css.py            print the sheet
    scripts/gen-tokens-css.py --check    the drift and contrast check (exit 1 on either)
    scripts/gen-tokens-css.py --write    write every copy the tree has a folder for

The palette has ONE source, `ui/tokens.toml`. Every `tokens.css` in reach is this file's output, so
a hand-edit to a sheet is a mistake `--check` finds. A target whose folder is not in the tree is
skipped and said.
"""

from __future__ import annotations

import difflib
import os
import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
TOKENS = ROOT / "ui" / "tokens.toml"

# The order the sheet groups the names in. A name tokens.toml declares and this list does not is
# refused rather than dropped: a token a page asks for that the sheet never declared renders black.
NEUTRALS = ["bg", "card", "fg", "dim", "line", "code"]
STATES = ["good", "bad", "live", "idle", "odd"]
SYNTAX = ["keyword", "string", "number", "type", "comment"]

HEADER = """/* web-ui-look tokens: 5 neutrals + code ground, 5 state colours, syntax.
   Tints are color-mix of a state colour, never a new hex. */
/* Generated from ui/tokens.toml by scripts/gen-tokens-css.py. Do not hand-edit. */
"""

# Every syntax colour clears this on the code ground and on both diff bands, in both themes.
MIN_CONTRAST = 4.5


def load(path: Path = TOKENS) -> dict:
    with path.open("rb") as handle:
        doc = tomllib.load(handle)
    for theme in ("light", "dark"):
        if theme not in doc:
            raise SystemExit(f"tokens.toml: no [{theme}] table")
        missing = [k for k in NEUTRALS + STATES + SYNTAX if k not in doc[theme]]
        if missing:
            raise SystemExit(f"tokens.toml [{theme}]: missing {', '.join(missing)}")
        for key in NEUTRALS + STATES + SYNTAX:
            value = doc[theme][key]
            if not is_hex(value):
                raise SystemExit(f"tokens.toml [{theme}] {key} = {value!r} is not #rgb or #rrggbb")
    for tint in doc.get("tint", []):
        for field in ("name", "state", "ground", "at"):
            if field not in tint:
                raise SystemExit(f"tokens.toml [[tint]]: no {field}")
        for field in ("state", "ground"):
            if tint[field] not in doc["light"] or tint[field] not in doc["dark"]:
                raise SystemExit(f"tokens.toml [[tint]] {tint['name']}: {field}={tint[field]!r} is not a colour")
    names = set(doc["light"]) | {t["name"] for t in doc.get("tint", [])}
    for pair in doc.get("check", []):
        for field in ("text", "ground"):
            if field not in pair:
                raise SystemExit(f"tokens.toml [[check]]: no {field}")
        if pair["text"] not in names:
            raise SystemExit(f"tokens.toml [[check]]: text={pair['text']!r} is no colour or tint")
        if pair["ground"] not in names:
            raise SystemExit(f"tokens.toml [[check]]: ground={pair['ground']!r} is no colour or tint")
    return doc


def is_hex(value: str) -> bool:
    if not isinstance(value, str) or value[0] != "#" or len(value) not in (4, 7):
        return False
    return all(c in "0123456789abcdefABCDEF" for c in value[1:])


def rgb(value: str) -> tuple[int, int, int]:
    hex_digits = value[1:]
    if len(hex_digits) == 3:
        hex_digits = "".join(c * 2 for c in hex_digits)
    return tuple(int(hex_digits[i : i + 2], 16) for i in (0, 2, 4))  # type: ignore[return-value]


def mix(state: str, ground: str, at: int) -> str:
    """`color-mix(in srgb, state at%, ground)`, as the browser computes it: a plain lerp of the
    gamma-encoded channels. This is what the sheet asks for at run time, so the check below and the
    page agree on what a band's colour is."""
    a, b = rgb(state), rgb(ground)
    return "#%02x%02x%02x" % tuple(
        round(a[i] * at / 100 + b[i] * (100 - at) / 100) for i in range(3)
    )


def contrast(one: str, other: str) -> float:
    def channel(c: int) -> float:
        s = c / 255
        return s / 12.92 if s <= 0.03928 else ((s + 0.055) / 1.055) ** 2.4

    def luminance(value: str) -> float:
        r, g, b = (channel(c) for c in rgb(value))
        return 0.2126 * r + 0.7152 * g + 0.0722 * b

    a, b = luminance(one), luminance(other)
    hi, lo = max(a, b), min(a, b)
    return (hi + 0.05) / (lo + 0.05)


def theme_lines(values: dict, indent: str) -> list[str]:
    """One theme's colours, in the sheet's three groups. A viewer that wraps them reads them as the
    three lists they are, which is the point of putting a group on one line."""
    return [
        indent + " ".join(f"--{k}: {values[k]};" for k in group) for group in (NEUTRALS, STATES, SYNTAX)
    ]


def tint_at(tint: dict, theme: str) -> int:
    """How much of the state colour a band takes in this theme. `at_dark` exists because the dark
    code ground is nearly black and the same hex reads as mud there: the same percentage is not the
    same band."""
    if theme == "dark" and "at_dark" in tint:
        return tint["at_dark"]
    return tint["at"]


def tint_decl(tint: dict, at: int, indent: str) -> str:
    line = (
        f"{indent}--{tint['name']}: color-mix(in srgb, var(--{tint['state']}) "
        f"{at}%, var(--{tint['ground']}));"
    )
    if "note" in tint:
        line += f" /* {tint['note']} */"
    return line


def tint_lines(tints: list, indent: str) -> list[str]:
    """The tints on `:root`, in the light amount. A custom property resolves its `var()` against the
    element's own computed values and every theme block here targets that same element, so one
    declaration follows the theme - except where `at_dark` says the amount itself changes, and then
    the dark blocks re-declare it."""
    return [tint_decl(tint, tint_at(tint, "light"), indent) for tint in tints]


def tint_dark_lines(tints: list, indent: str) -> list[str]:
    # The note belongs to the declaration, once - the dark block only changes the amount.
    return [
        tint_decl({k: v for k, v in tint.items() if k != "note"}, tint_at(tint, "dark"), indent)
        for tint in tints
        if "at_dark" in tint
    ]


def sheet(doc: dict) -> str:
    tints = doc.get("tint", [])
    type_ = doc.get("type", {})
    light, dark = doc["light"], doc["dark"]
    out = [HEADER.rstrip("\n"), ":root {", "  color-scheme: light dark;"]
    out += theme_lines(light, "  ")
    out += tint_lines(tints, "  ")
    out.append(f"  --font: {type_.get('font')};")
    out.append(f"  --mono: {type_.get('mono')};")
    out.append(f"  --h1: {type_.get('h1')}; --h2: {type_.get('h2')}; --radius: {type_.get('radius')};")
    out += ["}", "@media (prefers-color-scheme: dark) {", '  :root:not([data-theme="light"]) {']
    out += theme_lines(dark, "    ")
    out += tint_dark_lines(tints, "    ")
    out += ["  }", "}", ':root[data-theme="dark"] {']
    out += theme_lines(dark, "  ")
    out += tint_dark_lines(tints, "  ")
    out += ["}", ""]
    return "\n".join(out)


def ground_colour(values: dict, tints: list, name: str, theme: str) -> str:
    """The hex a ground has in this theme: a colour, or a tint mixed the way the sheet declares it."""
    if name in values:
        return values[name]
    for tint in tints:
        if tint["name"] == name:
            return mix(values[tint["state"]], values[tint["ground"]], tint_at(tint, theme))
    raise SystemExit(f"tokens.toml: no colour or tint named {name!r}")


def check_contrast(doc: dict) -> list[str]:
    """Every syntax colour on every ground code is drawn on, then the pairs `[[check]]` names, per
    theme. A state colour is not judged as text: it is drawn as a word on the card ground."""
    tints = doc.get("tint", [])
    grounds = doc.get("contrast", {}).get("syntax_grounds", ["code", "add-bg", "del-bg"])
    problems = []
    for theme in ("light", "dark"):
        values = doc[theme]
        for name in SYNTAX:
            worst = None
            detail = []
            for ground in grounds:
                ratio = contrast(values[name], ground_colour(values, tints, ground, theme))
                detail.append(f"{ground}={ratio:.2f}")
                if worst is None or ratio < worst[1]:
                    worst = (ground, ratio)
            print(f"  {theme:5} {name:8} {values[name]}  {'  '.join(detail)}")
            if worst[1] < MIN_CONTRAST:
                problems.append(
                    f"{theme}: {name} ({values[name]}) is {worst[1]:.2f}:1 on the {worst[0]} "
                    f"ground, under {MIN_CONTRAST}"
                )
        for pair in doc.get("check", []):
            ground = ground_colour(values, tints, pair["ground"], theme)
            ratio = contrast(ground_colour(values, tints, pair["text"], theme), ground)
            why = pair.get("why", "")
            print(f"  {theme:5} {pair['text']:8} on {pair['ground']:11} = {ratio:.2f}  {why}")
            if ratio < MIN_CONTRAST:
                problems.append(
                    f"{theme}: {pair['text']} is {ratio:.2f}:1 on {pair['ground']} "
                    f"({why}), under {MIN_CONTRAST}"
                )
    return problems


def targets(doc: dict) -> list[tuple[str, Path | None]]:
    """Every copy the config names, as `(label, path)`. `${VAR}` is expanded, and a target whose
    variable is unset has no path: a box without that folder has no copy of the sheet, and the
    sheet is generated where the folder is, never invented where it is not."""
    listed = doc.get("copy", {}).get("targets", ["ui/tokens.css"])
    out: list[tuple[str, Path | None]] = []
    for entry in listed:
        expanded = os.path.expandvars(entry)
        if "$" in expanded:
            name = expanded[expanded.index("$") + 1 :].lstrip("{").split("}")[0].split("/")[0]
            out.append((f"{entry} - this box has no ${name}", None))
            continue
        path = Path(expanded)
        if not path.is_absolute():
            path = ROOT / path
        try:
            label = str(path.relative_to(ROOT))
        except ValueError:
            label = str(path)
        out.append((label, path))
    return out


def main(argv: list[str]) -> int:
    mode = argv[0] if argv else "--print"
    if mode not in ("--print", "--check", "--write"):
        print(f"usage: {Path(sys.argv[0]).name} [--print|--check|--write]", file=sys.stderr)
        return 2
    doc = load()
    text = sheet(doc)
    if mode == "--print":
        sys.stdout.write(text)
        return 0

    print(f"contrast, every syntax colour >= {MIN_CONTRAST}:1 on every ground code is drawn on:")
    problems = check_contrast(doc)

    print("copies:")
    for label, path in targets(doc):
        if path is None:
            print(f"  skipped: {label}")
            continue
        if not path.parent.is_dir():
            print(f"  skipped, no folder for it: {label}")
            continue
        current = path.read_text() if path.exists() else None
        if current == text:
            print(f"  up to date: {label}")
            continue
        if mode == "--write":
            path.write_text(text)
            print(f"  wrote: {label}")
            continue
        # A copy outside the repository is reported and not gated: this repository cannot make a
        # branch carry somebody else's file, and a gate that went red for a folder it does not own
        # would be a gate nobody can fix from the branch.
        inside = True
        try:
            path.relative_to(ROOT)
        except ValueError:
            inside = False
        if not inside:
            print(f"  drift, outside the repository and not gating: {label}")
            continue
        problems.append(f"{label} is not what ui/tokens.toml says")
        for line in difflib.unified_diff(
            (current or "").splitlines(), text.splitlines(),
            fromfile=f"{label} (on disk)", tofile="generated", lineterm="",
        ):
            print(line)

    if problems:
        print("\n".join(f"NOT GREEN: {p}" for p in problems), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:] or ["--print"]))
