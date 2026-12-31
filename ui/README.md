# The web look: tokens, the page shapes, and the browser checks

One palette, several pages. The pages that will use this are the branch / package / merge-queue /
gate / step / stack / ledger pages (`~/letibot-build/design/package-diffs-cci-look.md`), and they
all read the same tokens and the same three renderers.

| file | what it is |
|---|---|
| `ui/tokens.toml` | **the palette's one source** - 5 neutrals + code ground, 5 state colours, 5 syntax colours, the tints, the type scale, and the list of copies |
| `scripts/gen-tokens-css.py` | the sheet generator: `--print`, `--write`, `--check` (drift + contrast, with the numbers printed) |
| `ui/tokens.css` | generated. Never hand-edited. `skills/web-ui-look/tokens.css` is the same bytes once that skill is in the tree |
| `ui/theme.js` | the theme choice: OS by default, `data-theme` when flipped, remembered in `window.name` (a data doc when the host offers one) because the artifactd viewer frame forbids `sessionStorage` |
| `ui/preview.html` | the token sheet: swatches, the state marks, every syntax colour on every ground it is drawn on, and a diff card so the first pictures show the shape |
| `tests/web/` | the Playwright checks: reference shots desktop + phone × light + dark, the extra looks (390 / 600 / 720 / 900 / 1280 / 1440 + phone landscape) in both themes, and the two rules that are not pictures - no console errors, no sideways page scroll |
| `tests/web/probe.mjs` | the same two rules measured without docker, for a seat that has chromium but no container: `node tests/web/probe.mjs <url> [w] [h] [-] [out.png]`. Not the gate - it names the elements that stick past the right edge, and with an output path it writes a full-page picture |

## Changing the palette

Edit `ui/tokens.toml`, then:

```sh
python3 scripts/gen-tokens-css.py --write    # rewrite every copy the tree has a folder for
python3 scripts/gen-tokens-css.py --check    # what CI says: drift + contrast, exit non-zero on either
```

`--check` prints every syntax colour on every ground code is drawn on - the code ground, the two
line bands, the two word marks - and refuses anything under 4.5:1. `[[check]]` in `tokens.toml`
names the text-on-ground pairs beyond those (`--dim` on `--sel`, and the rest), measured the same
way. A tint takes `at_dark` when the same percentage in the dark theme is not the same band. State
colours are printed and not judged - they are drawn as a word on a card, never as text on a band.

A copy is written where its folder is: `skills/web-ui-look/tokens.css` once that skill is in the
tree, and `${HANDS_OFF}/skills/web-ui-look/tokens.css` for the skills repo. A copy outside the
repository is reported and never gates, because a branch cannot carry a file the repository does
not own.

To have the queue enforce it, the line to add to `main`'s `## Quick gate` is:

```sh
python3 scripts/gen-tokens-css.py --check
```

## Running the browser checks

`tests/web/run.sh` - the pinned official container, `npm ci` inside it, the bundle served over
loopback. Nothing node or npm runs on the host. The reference pictures live in
`tests/web/shots/<project>/`; the first set is taken on staging (lab1x1) with
`tests/web/run.sh -- --update-snapshots` and committed, and every later run is a diff against them.

Read `skills/web-ui-look` before designing or restyling any of these pages: it is the same palette
plus the rules about when colour, a pill and an icon are allowed, the list order, and the page-brief
template.

## The layout rule a screenshot will not show you

A grid item keeps `min-width: auto`, so one long code line or one table inside a card sets the
minimum width of the whole page and the phone user loses its right side. Every card is
`min-width: 0`, a text column is `minmax(0, 1fr)`, and what genuinely cannot shrink takes
`overflow-x: auto` on its own container. `assertNoSidewaysScroll` and `probe.mjs` check exactly
this, and name the elements that stick past the edge.
