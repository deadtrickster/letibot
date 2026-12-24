#!/usr/bin/env bash
# The PNG half of the TUI reflow gate. The test writes every frame as HTML sized to the
# terminal it was drawn for (see `crates/tui/src/app/tests/reflow_shot.rs`); this turns each
# one into a PNG with headless Chrome, which is the same capture-pane-to-pipe pipeline a
# pane screenshot uses, with the browser as the only external piece.
#
#   TUI_REFLOW_SHOTS=~/parity-shots/tui-reflow \
#     cargo test -p letibot-tui write_the_frames
#   scripts/tui-reflow-png.sh ~/parity-shots/tui-reflow
#
# Every .html under the directory becomes a .png beside it, at the pixel size the file
# declares in its own <meta name="letibot-shot" content="WxH"> tag - so the sheet's size is
# the test's arithmetic on the font metrics, not a guess made here.
set -euo pipefail

DIR="${1:-$HOME/parity-shots/tui-reflow}"
if [[ ! -d "$DIR" ]]; then
  echo "no such directory: $DIR (run the test with TUI_REFLOW_SHOTS first)" >&2
  exit 1
fi

# The browser, in the order a person would expect it found. $CHROME overrides.
find_chrome() {
  local c
  for c in "${CHROME:-}" \
    google-chrome-stable google-chrome chromium chromium-browser \
    /opt/google/chrome/chrome; do
    if [[ -n "$c" ]] && command -v "$c" >/dev/null 2>&1; then
      printf '%s\n' "$c"
      return 0
    fi
  done
  return 1
}

if ! CHROME_BIN="$(find_chrome)"; then
  echo "no chrome found: set CHROME=/path/to/chrome" >&2
  exit 1
fi

shots=0
fails=0
while IFS= read -r -d '' html; do
  png="${html%.html}.png"
  # The size the test computed for this page. A file without the tag is not one of ours.
  size="$(sed -n 's/.*name="letibot-shot" content="\([0-9]*x[0-9]*\)".*/\1/p' "$html" | head -1)"
  if [[ -z "$size" ]]; then
    echo "skip $html: no letibot-shot size tag" >&2
    continue
  fi
  # Chrome prints "N bytes written" on success and something else on a crash; the file is
  # the fact, so the exit status is what is checked and the noise is kept for the log.
  if "$CHROME_BIN" --headless=new --no-sandbox --disable-gpu \
    --hide-scrollbars --force-device-scale-factor=1 \
    --window-size="${size/x/,}" \
    --screenshot="$png" "file://$html" >"$png.log" 2>&1 && [[ -s "$png" ]]; then
    shots=$((shots + 1))
    rm -f "$png.log"
  else
    fails=$((fails + 1))
    echo "FAILED $html -> $png (${size}): $(tail -2 "$png.log" 2>/dev/null | tr '\n' ' ')" >&2
  fi
done < <(find "$DIR" -name '*.html' -print0 | sort -z)

echo "$shots shot(s) into $DIR, $fails failed"
[[ "$fails" -eq 0 ]]
