---
name: web-ui-look
description: The house look and method for our web pages - letichat, the artifactd viewer, ui-vetting, merge-queue, package, branch and run pages - modelled on cci-local, the look the operator loves
when_to_use: designing, restyling or reviewing any web page or diff view; briefing an agent on UI work; the operator says a page looks off, "not terribly visual" or "like cci-local"
keywords: ui, design, theme, palette, colours, diff, css, tokens, layout, reflow, playwright, screenshots, letichat, dashboard
---
# The web UI look

Reference: cci-local on arangodb1 (http://192.168.1.164:8811/, source ~/Projects/cci-local-rs). The operator, 12-30: "I LOVE its color theme for the diffs and code", "our colors and theme language in general is off". The arangodb session on arangodb1 (arangodb-claude), which built it, described its method; the rules below are that method. Never copy its code or markup: write ours fresh ("dont use the code as-is, revibe").

## Palette

The tokens, as CSS (light and dark):

```css
/* web-ui-look tokens: 5 neutrals + code ground, 5 state colours, syntax.
   Tints are color-mix of a state colour, never a new hex. */
:root {
  color-scheme: light dark;
  --bg: #f5f6f8; --card: #fff; --fg: #1c2024; --dim: #5c6470; --line: #dfe3e8; --code: #f7f8fa;
  --good: #1a7f37; --bad: #c62828; --live: #1259b5; --idle: #646c78; --odd: #8a5a00;
  --keyword: #0b4fa3; --string: #6f4500; --number: #6a35a6; --type: #0a5a6e; --comment: #565e69;
  --add-bg: color-mix(in srgb, var(--good) 12%, var(--code));
  --del-bg: color-mix(in srgb, var(--bad) 12%, var(--code));
  --live-bg: color-mix(in srgb, var(--live) 12%, var(--card));
  --line-strong: color-mix(in srgb, var(--fg) 24%, var(--line));
  --sel: color-mix(in srgb, var(--live) 18%, var(--card));
  --font: 14px/1.5 system-ui, sans-serif;
  --mono: 12.5px/1.5 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  --h1: 20px; --h2: 15px; --radius: 8px;
}
@media (prefers-color-scheme: dark) {
  :root:not([data-theme="light"]) {
    --bg: #111418; --card: #1a1e23; --fg: #e4e7eb; --dim: #9ba4b0; --line: #2d333b; --code: #14171b;
    --good: #4cc261; --bad: #ff7b72; --live: #6cb0ff; --idle: #929ba7; --odd: #e0a93b;
    --keyword: #8fbcff; --string: #e5bd7c; --number: #cbacf7; --type: #86cfdd; --comment: #a3acb8;
  }
}
:root[data-theme="dark"] {
  --bg: #111418; --card: #1a1e23; --fg: #e4e7eb; --dim: #9ba4b0; --line: #2d333b; --code: #14171b;
  --good: #4cc261; --bad: #ff7b72; --live: #6cb0ff; --idle: #929ba7; --odd: #e0a93b;
  --keyword: #8fbcff; --string: #e5bd7c; --number: #cbacf7; --type: #86cfdd; --comment: #a3acb8;
}
```

They are five neutrals (`--bg --card --fg --dim --line`) plus `--code`, five state colours (`--good --bad --live --idle --odd`), five syntax colours. Light and dark; dark via `prefers-color-scheme` and `data-theme`.

- A tint is `color-mix` of a state colour at 11-13% over its ground. Never invent a new hex.
- Diff bands: `--add-bg`, `--del-bg`. Muted, not saturated; strings are amber so they never drown on the green band.
- Every syntax colour is >= 4.5:1 on plain, added and removed lines, in both themes, measured on the rendered page.

## Rules

- 14px/1.5 system-ui, mono 12.5px, h1 20, h2 15. Dense rows, one line per item where it fits.
- One card style: card ground, 1px `--line`, radius 8, no shadows for depth.
- Colour means state or link. Nothing else gets colour.
- State is always icon + word + colour (a check and "success" in green), never colour alone.
- Filled only for failure, dashed for running, a pill only for the object's own state. No chip for a raw id - show a name, or fold several into one "3 waits" link.
- Numbers right-aligned, `font-variant-numeric: tabular-nums`.
- Order: problems first, then running, waiting, done. Group what belongs together (runs per commit, not plain time order).
- Every view has its own address; Back restores the scroll place. Every name in a list is a link, or none is.
- Counts say what they count ("parts 1 2 3", not a bare "0" that reads as "0 tests"); nothing for a single item.

## Page shapes that work

- Runs list: a card per subject (branch / package / queue row): status mark, name, sha + subject, "Changes: N commits", one line per attempt (status, kind, counts, started, duration), "Show N more".
- Run page: header card (status pill, sha, started, took, Changes link), progress bar, counts, filter box + "only with a problem", a table per group: status, name link, parts chips, duration right.
- Job/step page: breadcrumbs, title, status pill, duration, artifacts links; left the steps (check, name, duration, note), right the log: Start / End / Next error / Wrap, byte window, whole file, ANSI kept, errors in `--bad`, a floating "Go to the end".
- Changes page: left the commit list ("All changes" first, then each commit with +N -M) and the file list (status letter, middle-ellipsis path, +N -M); right a header card (range, counts, Previous/Next, Side by side, Ignore white space, key hints n/p, j/k) and one card per file: path, +N -M, up/down; hunks headed "Line N <enclosing function>"; two line-number columns; highlighting in a worker; long unchanged runs folded.

## Before building: the brief

Every page brief names:
1. The person's task on this page, in one sentence.
2. Its ugly cases: long names, a huge log, empty, 60 items, phone, a running state, a failed state.
3. The list order and the phone layout - ASK the operator before building. What he corrects is meaning (order, labels), not looks.
4. "Green tests alone are not enough": the pictures are judged.

## Checks

1. Playwright in the official container, version pinned; the real server on fixture data with fixed clocks.
2. Reference shots desktop + phone, light + dark (maxDiffPixels ~40), extra looks at 390, 600, 720, 900, 1440 and phone landscape. The operator uses an unfolded foldable: 600-900 is a primary width.
3. Fail on console errors and on sideways page scroll.
4. A vision look at the pictures: order, alignment, cut-off text, what the eye hits first.
5. The same on real data.
6. UI changes ship only after the operator's OK on the ui-vetting page (before / after / diff).

