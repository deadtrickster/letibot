//! `screen web` and `screen dom`: a page rendered by headless Chrome or Chromium inside the seat,
//! one process and throwaway profile per call. The PNG comes back as base64 on stdout, so no file
//! crosses the boundary. Look-only: clicking would need a DevTools session.
//!
//! A page that keeps a connection open (SSE, websockets, a long poll) must not hold the capture:
//! Chrome's `--virtual-time-budget` pauses virtual time while a fetch is pending, so the settled
//! pass is wall-clock capped and a load-time pass follows it. Whatever was painted is returned.
//!
//! Google Chrome's `--headless=new` hangs on live http(s) URLs on lab2x1 (it connects and sends
//! nothing), so discovery prefers Playwright's `chrome-headless-shell` and falls back down the
//! list; a pass with a blank picture and an empty page retries once with the next browser.

use std::time::Duration;

use serde_json::Value;

use crate::exec::{ScopeKind, SpawnRequest, Waited};
use crate::runtime::{Invocation, InvokeCtx};

const DEFAULT_W: u64 = 1280;
const DEFAULT_H: u64 = 800;
const MAX_W: u64 = 4096;
const MAX_H: u64 = 16_000;
/// The window `full_page` renders in: tall, then the page's own height is what shows.
const FULL_PAGE_H: u64 = 6_000;
/// How long JS gets to settle (virtual time), and the default of the `wait_ms` argument.
const DEFAULT_WAIT_MS: u64 = 2_000;
const MAX_WAIT_MS: u64 = 20_000;
const DEADLINE: Duration = Duration::from_secs(60);
const DOM_BYTES: usize = 48 * 1024;
/// How much of the page's visible text the model is given.
const MAX_TEXT_CHARS: usize = 4_000;

/// The browser search and the run, as one `sh` script reading its inputs from the environment so
/// no value is ever quoted into it. Two passes: the settled one (virtual time, capped on the
/// wall clock because a pending stream pauses virtual time forever), then one that captures at
/// load with Chrome's own load timeout, so a long-lived connection cannot block the picture.
const SCRIPT: &str = r#"
unreadable=""
cands=""
add() {
  [ -n "$1" ] || return 0
  [ -x "$1" ] || return 0
  [ -r "$1" ] || { unreadable=$1; return 0; }
  case "
$cands
" in
    *"
$1
"*) return 0 ;;
  esac
  cands="$cands$1
"
}
# Discovery order: explicit override, Playwright's headless shell (newest cache entry, then PATH),
# chromium, and google-chrome last (its --headless=new hangs on live pages on lab2x1).
add "$LETIBOT_SCREEN_BROWSER"
add "$SCREEN_CHROME"
if [ -n "$HOME" ]; then
  newest=$(ls -dt \
    "$HOME"/.cache/ms-playwright/chromium_headless_shell-*/*/chrome-headless-shell \
    "$HOME"/.cache/ms-playwright/chromium_headless_shell-*/chrome-headless-shell \
    "$HOME"/.cache/ms-playwright/chromium-headless-shell-*/*/chrome-headless-shell \
    "$HOME"/.cache/ms-playwright/chromium-headless-shell-*/chrome-headless-shell \
    2>/dev/null | head -n 1)
  add "$newest"
fi
for n in chrome-headless-shell; do
  p=$(command -v "$n" 2>/dev/null) && add "$p"
done
add "/Applications/Chromium.app/Contents/MacOS/Chromium"
for n in chromium chromium-browser; do
  p=$(command -v "$n" 2>/dev/null) && add "$p"
done
add "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
[ -n "$HOME" ] && add "$HOME/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
for n in google-chrome-stable google-chrome chrome; do
  p=$(command -v "$n" 2>/dev/null) && add "$p"
done
[ -n "$cands" ] || { echo "---NOCHROME---"; echo "$unreadable"; exit 0; }
d=$(mktemp -d "${TMPDIR:-/tmp}/screen-web.XXXXXX") || { echo "---NOTMP---"; exit 0; }
trap 'rm -rf "$d"' EXIT

run_capped() {
  secs=$1
  shift
  if command -v timeout >/dev/null 2>&1; then
    timeout -k 1 "$secs" "$@"
    return $?
  fi
  "$@" &
  p=$!
  ( sleep "$secs"; kill -9 "$p" 2>/dev/null ) &
  w=$!
  wait "$p"
  rc=$?
  kill "$w" 2>/dev/null
  wait "$w" 2>/dev/null
  return $rc
}

attempt() {
  dir=$1
  vtb=$2
  cap=$3
  ad="$d/$dir"
  mkdir -p "$ad"
  set -- --headless=new --no-sandbox --disable-gpu --hide-scrollbars --no-first-run \
    --no-default-browser-check --disable-crash-reporter --disable-breakpad --disable-extensions \
    --use-mock-keychain --password-store=basic --disable-features=MediaRouter --disable-background-networking \
    --user-data-dir="$d/profile-$dir" --window-size="$SCREEN_W,$SCREEN_H" \
    --timeout="$SCREEN_TIMEOUT"
  if [ "$vtb" = 1 ]; then
    set -- "$@" --virtual-time-budget="$SCREEN_WAIT"
  fi
  if [ "$SCREEN_MODE" = dom ]; then
    run_capped "$cap" "$chrome" "$@" --dump-dom "$SCREEN_URL" >"$ad/dom.html" 2>"$ad/log"
  else
    run_capped "$cap" "$chrome" "$@" --dump-dom --screenshot="$ad/out.png" "$SCREEN_URL" >"$ad/dom.html" 2>"$ad/log"
  fi
}

has_dom() { [ -s "$d/$1/dom.html" ]; }
has_png() { [ -s "$d/$1/out.png" ]; }
dom_content() { [ -s "$d/$1/dom.html" ] && grep -q '[^[:space:]]' "$d/$1/dom.html" 2>/dev/null; }
# Tiny-size heuristic: a single-colour PNG deflates to roughly one byte per 200 pixels plus a
# few KiB, while any painted content is far larger. Used only to decide whether to try the next
# browser, never to fail a capture on its own.
png_blank() {
  f="$d/$1/out.png"
  [ -s "$f" ] || return 0
  size=$(wc -c <"$f" | tr -d ' ')
  w=${SCREEN_W:-1280}
  h=${SCREEN_H:-800}
  budget=$((w * h / 32 + 4096))
  [ "$size" -lt "$budget" ]
}
ready() {
  has_dom "$1" || return 1
  [ "$SCREEN_MODE" = dom ] || has_png "$1" || return 1
  return 0
}

is_web=0
case "$SCREEN_URL" in http://*|https://*) is_web=1 ;; esac
skip=${SCREEN_SKIP:-0}
idx=0
tried=0
failed_browser=""
failed_how=""
saved_use=""
saved_note=""
saved_browser=""
result_use=""
result_note=""
result_browser=""
lastp="b1"
while IFS= read -r chrome; do
  [ -n "$chrome" ] || continue
  idx=$((idx + 1))
  [ "$idx" -le "$skip" ] && continue
  p="b$idx"
  lastp=$p
  note=""
  attempt "$p-one" 1 "$SCREEN_CAP_SETTLE"
  if ready "$p-one"; then
    use="$p-one"
    if grep -q "timed out" "$d/$p-one/log" 2>/dev/null; then
      note="the page did not finish loading; this is what had painted"
    fi
  else
    attempt "$p-two" 0 "$SCREEN_CAP_LOAD"
    if ready "$p-two"; then
      use="$p-two"
      note="the page was still loading or kept a connection open; this is what had painted when it was captured"
    elif has_png "$p-one" || has_dom "$p-one"; then
      use="$p-one"
      note="the page did not finish; this is what had painted"
    elif has_png "$p-two" || has_dom "$p-two"; then
      use="$p-two"
      note="the page did not finish; this is what had painted"
    else
      use=""
    fi
  fi
  nopaint=1
  nodom=1
  if [ -n "$use" ]; then
    if [ "$SCREEN_MODE" = dom ]; then
      nopaint=0
    elif has_png "$use" && ! png_blank "$use"; then
      nopaint=0
    fi
    if dom_content "$use"; then nodom=0; fi
  fi
  if [ "$is_web" = 1 ] && [ "$nopaint" = 1 ] && [ "$nodom" = 1 ]; then
    if [ -n "$use" ]; then
      if [ "$SCREEN_MODE" = dom ]; then how="an empty page"; else how="a blank picture and an empty page"; fi
    else
      how="no picture and no page"
      if grep -qi "timed out" "$d/$p-one/log" "$d/$p-two/log" 2>/dev/null; then
        how="a timed-out page with no picture and no page"
      fi
    fi
    if [ "$tried" = 0 ]; then
      tried=1
      failed_browser=$chrome
      failed_how=$how
      if [ -n "$use" ]; then
        saved_use=$use
        saved_note=$note
        saved_browser=$chrome
      fi
      continue
    fi
    if [ -n "$use" ]; then
      result_use=$use
      result_note=$note
      result_browser=$chrome
    elif [ -n "$saved_use" ]; then
      result_use=$saved_use
      result_note=$saved_note
      result_browser=$saved_browser
    fi
    break
  fi
  result_use=$use
  result_note=$note
  result_browser=$chrome
  if [ -n "$failed_browser" ]; then
    extra="$failed_browser produced $failed_how; retried with $chrome"
    if [ -n "$result_note" ]; then result_note="$result_note; $extra"; else result_note=$extra; fi
  fi
  break
done <<EOF
$cands
EOF
use=$result_use
note=$result_note
if [ -z "$use" ] && [ -n "$saved_use" ]; then
  use=$saved_use
  note=$saved_note
  result_browser=$saved_browser
fi
if [ -n "$use" ] && [ -n "$failed_browser" ]; then
  case "$note" in
    *"$failed_browser produced"*) ;;
    *) extra="$failed_browser produced $failed_how"
       if [ -n "$note" ]; then note="$note; $extra"; else note=$extra; fi ;;
  esac
fi
if [ -z "$use" ]; then
  echo "---FAILED---"
  [ -n "$failed_browser" ] && echo "$failed_browser: $failed_how"
  if [ -s "$d/$lastp-two/log" ]; then tail -c 1500 "$d/$lastp-two/log"; elif [ -s "$d/$lastp-one/log" ]; then tail -c 1500 "$d/$lastp-one/log"; fi
  exit 0
fi
echo "---OK---"
echo "$note"
echo "---BROWSER---"
echo "$result_browser"
if [ "$SCREEN_MODE" != dom ] && has_png "$use"; then
  echo "---PNG---"
  base64 <"$d/$use/out.png"
fi
if has_dom "$use"; then
  echo "---DOM---"
  head -c "$SCREEN_DOM_BYTES" "$d/$use/dom.html"
fi
"#;

struct Captured {
    note: String,
    browser: String,
    png: Option<Vec<u8>>,
    dom: Option<String>,
}

fn plain_b64(text: &str) -> String {
    text.chars().filter(|c| !c.is_ascii_whitespace()).collect()
}

fn parse_ok(body: &str) -> Captured {
    let (note, rest) = body.split_once('\n').unwrap_or((body, ""));
    let (browser, rest) = match rest.strip_prefix("---BROWSER---\n") {
        Some(after) => {
            let (browser, rest) = after.split_once('\n').unwrap_or((after, ""));
            (browser.trim().to_string(), rest)
        }
        None => (String::new(), rest),
    };
    let (png_b64, dom) = match rest.split_once("---PNG---\n") {
        Some((_, after)) => match after.split_once("---DOM---\n") {
            Some((b64, dom)) => (Some(b64), Some(dom.to_string())),
            None => (Some(after), None),
        },
        None => match rest.split_once("---DOM---\n") {
            Some((_, dom)) => (None, Some(dom.to_string())),
            None => (None, None),
        },
    };
    Captured {
        note: note.trim().to_string(),
        browser,
        png: png_b64
            .map(plain_b64)
            .filter(|s| !s.is_empty())
            .map(|s| letibot_transcript::media::decode_base64(&s)),
        dom,
    }
}

/// Run Chrome on `url` in `mode` (`web` for picture + DOM, `dom` for DOM only) and return what it
/// captured, or the sentence for why there is none.
fn run(ctx: &mut InvokeCtx<'_>, args: &Value, mode: &str) -> Result<Captured, Box<Invocation>> {
    let Some(url) = args.get("url").and_then(|v| v.as_str()).map(str::trim) else {
        return Err(Box::new(Invocation::failed(
            "this action needs `url`",
            "an http(s) or file URL",
        )));
    };
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://"))
    {
        return Err(Box::new(Invocation::failed(
            "unsupported URL",
            "only http://, https:// and file:// are rendered",
        )));
    }
    let Some(host) = ctx.backend.processes() else {
        return Err(Box::new(Invocation::failed(
            "no browser on this seat",
            "this seat has no local process host",
        )));
    };
    let num = |k: &str| args.get(k).and_then(|v| v.as_u64());
    let width = num("width").unwrap_or(DEFAULT_W).clamp(100, MAX_W);
    let full = args.get("full_page").and_then(|v| v.as_bool()) == Some(true);
    let height = match (num("height"), full) {
        (Some(h), _) => h.clamp(100, MAX_H),
        (None, true) => FULL_PAGE_H,
        (None, false) => DEFAULT_H,
    };
    let wait = num("wait_ms").unwrap_or(DEFAULT_WAIT_MS).min(MAX_WAIT_MS);
    let seconds = |ms: u64| format!("{:.3}", ms as f64 / 1000.0);
    let timeout = wait + 500;
    let cwd = ctx
        .backend
        .workdir(".")
        .map_err(|e| Box::new(Invocation::failed("no working directory", e.to_string())))?;
    let mut env = vec![
        ("SCREEN_URL".to_string(), url.to_string()),
        ("SCREEN_MODE".to_string(), mode.to_string()),
        ("SCREEN_W".to_string(), width.to_string()),
        ("SCREEN_H".to_string(), height.to_string()),
        ("SCREEN_WAIT".to_string(), wait.to_string()),
        ("SCREEN_TIMEOUT".to_string(), timeout.to_string()),
        ("SCREEN_CAP_SETTLE".to_string(), seconds(wait + 1500)),
        ("SCREEN_CAP_LOAD".to_string(), seconds(timeout + 4000)),
        ("SCREEN_DOM_BYTES".to_string(), DOM_BYTES.to_string()),
    ];
    // The spawn clears its environment; carry the operator's override through by name.
    if let Ok(browser) = std::env::var("LETIBOT_SCREEN_BROWSER")
        && !browser.trim().is_empty()
    {
        env.push(("LETIBOT_SCREEN_BROWSER".to_string(), browser));
    }
    let id = host
        .spawn(&SpawnRequest {
            command: SCRIPT.to_string(),
            slug: Some("screen-web".to_string()),
            cwd,
            scope: ScopeKind::Turn,
            scope_name: None,
            background: false,
            env,
            tty: false,
            memory: None,
            env_trailer: false,
        })
        .map_err(|e| {
            Box::new(Invocation::failed(
                "the browser did not start",
                e.to_string(),
            ))
        })?;
    let waited = host
        .wait_job(&id, DEADLINE)
        .map_err(|e| Box::new(Invocation::failed("the browser run failed", e.to_string())))?;
    if matches!(waited, Waited::Deadline { .. }) {
        let _ = host.kill_job(&id);
        return Err(Box::new(Invocation::failed(
            "the page took too long",
            format!(
                "no picture inside {}s; the browser was killed",
                DEADLINE.as_secs()
            ),
        )));
    }
    let out = host
        .output(&id, 0, usize::MAX)
        .map_err(|e| Box::new(Invocation::failed("no output", e.to_string())))?;
    if out.dropped > 0 {
        return Err(Box::new(Invocation::failed(
            "the picture was too large to carry",
            "use a smaller `height`, or drop `full_page`",
        )));
    }
    let text = String::from_utf8_lossy(&out.bytes).into_owned();
    if let Some((_, body)) = text.split_once("---NOCHROME---") {
        return Err(Box::new(Invocation::failed(
            "no Chrome or Chromium in this seat",
            format!(
                "looked for $LETIBOT_SCREEN_BROWSER, Playwright's chrome-headless-shell, chromium \
                 and google-chrome (in that order) where this seat runs.{} Install chromium or a \
                 headless shell there, or run `screen web` from a session whose seat has it.",
                match body.trim() {
                    "" => String::new(),
                    p => format!(" `{p}` exists but this seat's view cannot read it."),
                }
            ),
        )));
    }
    if text.contains("---NOTMP---") {
        return Err(Box::new(Invocation::failed(
            "no temporary directory",
            "TMPDIR is unusable where this seat runs",
        )));
    }
    if let Some((_, body)) = text.split_once("---OK---\n") {
        return Ok(parse_ok(body));
    }
    if let Some((_, body)) = text.split_once("---FAILED---") {
        let hint = if body.contains("134") {
            "\nChrome aborted while starting. On macOS it needs the window server and \
             LaunchServices, which the seatbelt profile does not grant and this tool does not \
             ask for. Use a seat with Linux chromium."
        } else {
            ""
        };
        return Err(Box::new(Invocation::failed(
            "the browser produced nothing",
            format!("{}{hint}", body.trim()),
        )));
    }
    Err(Box::new(Invocation::failed(
        "the browser produced nothing",
        text.trim().to_string(),
    )))
}

pub fn web(ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
    let url = args
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let cap = match run(ctx, args, "web") {
        Ok(c) => c,
        Err(e) => return *e,
    };
    let Some(bytes) = cap.png else {
        return Invocation::failed(
            "no picture",
            format!("the browser wrote no picture{}", cap.note_suffix()),
        );
    };
    let Some(media) = crate::media::Media::of("page.png", &bytes) else {
        return Invocation::failed("no picture", "the browser's PNG did not decode");
    };
    let dom = cap.dom.as_deref().unwrap_or("");
    let title = page_title(dom).unwrap_or_else(|| "(no title)".to_string());
    let text = clip_chars(&visible_text(dom), MAX_TEXT_CHARS);
    let mut inv = Invocation::ok("");
    let mut payload = format!("url: {url}\ntitle: {title}\n{}", media.summary());
    if !cap.browser.is_empty() {
        payload.push_str(&format!("\nbrowser: {}", cap.browser));
    }
    if !cap.note.is_empty() {
        payload.push_str(&format!("\nnote: {}", cap.note));
    }
    payload.push_str(&format!(
        "\n\nThe picture is attached to this result. Look at it and answer from what is in it; \
         if it did not arrive, say so rather than guessing at the contents.{}",
        if text.is_empty() {
            String::new()
        } else {
            format!("\n\nvisible text:\n{text}")
        }
    ));
    inv.payload = payload;
    inv.media = Some(media);
    inv
}

impl Captured {
    fn note_suffix(&self) -> String {
        if self.note.is_empty() {
            String::new()
        } else {
            format!(" ({})", self.note)
        }
    }
}

pub fn dom(ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
    let cap = match run(ctx, args, "dom") {
        Ok(c) => c,
        Err(e) => return *e,
    };
    let Some(html) = cap.dom else {
        return Invocation::failed(
            "no page",
            format!("the browser wrote no document{}", cap.note_suffix()),
        );
    };
    let body = if args.get("html").and_then(|v| v.as_bool()) == Some(true) {
        html
    } else {
        visible_text(&html)
    };
    if cap.browser.is_empty() {
        Invocation::ok(body)
    } else {
        Invocation::ok(format!("browser: {}\n{body}", cap.browser))
    }
}

/// The page's `<title>`, trimmed and with the common entities spelled out.
fn page_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open = lower[start..].find('>')? + start + 1;
    let close = lower[open..].find("</title>")? + open;
    let title = unescape(&html[open..close]);
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    (!title.is_empty()).then_some(title)
}

fn unescape(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

/// The first `max` characters of `text`, with a marker when it was cut.
fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("\n…");
    out
}

/// The text a page shows: scripts and styles dropped, tags removed, blank runs collapsed.
fn visible_text(html: &str) -> String {
    let mut out = String::new();
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    while i < html.len() {
        let rest = &lower[i..];
        if let Some(skip) = ["<script", "<style"].iter().find(|t| rest.starts_with(*t)) {
            let close = format!("</{}", &skip[1..]);
            i = rest.find(&close).map_or(html.len(), |e| i + e);
            i = lower[i..].find('>').map_or(html.len(), |e| i + e + 1);
            continue;
        }
        if rest.starts_with('<') {
            let end = rest.find('>').map_or(html.len(), |e| i + e + 1);
            let block = [
                "<p", "<div", "<br", "<li", "<h", "<tr", "<section", "<article",
            ]
            .iter()
            .any(|t| rest.starts_with(t));
            if block {
                out.push('\n');
            }
            i = end;
            continue;
        }
        let ch = html[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    let mut lines: Vec<String> = unescape(&out)
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    lines.dedup_by(|a, b| a.is_empty() && b.is_empty());
    lines.join("\n").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::{MAX_TEXT_CHARS, SCRIPT, clip_chars, page_title, visible_text};

    /// Chrome on macOS asks the login keychain for its storage key, and a seat that denies it
    /// raises a dialog whose "Reset To Defaults" resets that keychain. Nothing here launches
    /// Chrome without the flags that keep it away from it.
    #[test]
    fn the_command_line_keeps_chrome_off_the_keychain() {
        for flag in [
            "--use-mock-keychain",
            "--password-store=basic",
            "--disable-crash-reporter",
            "--no-first-run",
            "--no-default-browser-check",
            "--user-data-dir=",
        ] {
            assert!(SCRIPT.contains(flag), "{flag} is missing from the script");
        }
        // One launch line per mode, both through the shared `set --` list.
        assert_eq!(SCRIPT.matches("\"$chrome\" \"$@\"").count(), 2);
    }

    #[test]
    fn the_text_view_drops_markup_scripts_and_styles() {
        let html = "<html><head><style>p{}</style></head><body><h1>Title</h1><p>one  <b>two</b></p>\
                    <script>var x = '<p>no</p>';</script><div>three &amp; four</div></body></html>";
        assert_eq!(visible_text(html), "Title\none two\nthree & four");
    }

    #[test]
    fn the_title_comes_out_of_the_head() {
        let html = "<html><head><title> Page  &amp;  Co </title></head><body>x</body></html>";
        assert_eq!(page_title(html).as_deref(), Some("Page & Co"));
        assert_eq!(page_title("<html><body>none</body></html>"), None);
    }

    #[test]
    fn the_visible_text_is_capped() {
        let long = "x".repeat(MAX_TEXT_CHARS + 50);
        let cut = clip_chars(&long, MAX_TEXT_CHARS);
        assert!(cut.ends_with('…'), "{cut:?}");
        assert_eq!(cut.chars().count(), MAX_TEXT_CHARS + 2);
    }

    /// The settled pass must be wall-clock capped and the load pass must not use virtual time:
    /// virtual time waits on a pending fetch (an open SSE stream), which never ends.
    #[test]
    fn the_script_caps_the_settled_pass_and_has_a_load_pass() {
        assert!(SCRIPT.contains("run_capped"));
        assert!(SCRIPT.contains("SCREEN_CAP_SETTLE"));
        assert!(SCRIPT.contains("SCREEN_CAP_LOAD"));
        assert!(SCRIPT.contains("--timeout=\"$SCREEN_TIMEOUT\""));
        assert_eq!(
            SCRIPT.matches("--virtual-time-budget=").count(),
            1,
            "virtual time is only on the settled pass"
        );
    }

    /// A fake chrome that hangs on virtual time for a `*sse*` URL, as Chrome's virtual clock waits
    /// on a pending fetch, and answers the reload pass at once.
    const FAKE_CHROME: &str = r#"#!/bin/sh
shot=""
dom=0
vtb=0
url=""
for a in "$@"; do
  case "$a" in
    --screenshot=*) shot=${a#--screenshot=} ;;
    --dump-dom) dom=1 ;;
    --virtual-time-budget=*) vtb=1 ;;
    http*) url=$a ;;
  esac
done
case "$url" in
  *sse*) if [ "$vtb" = 1 ]; then sleep 30; exit 0; fi ;;
esac
if [ "$dom" = 1 ]; then
  printf '%s' '<html><head><title>Fake Page</title></head><body><p>fake body</p></body></html>'
fi
if [ -n "$shot" ]; then cp "$SCREEN_FAKE_PNG" "$shot"; fi
exit 0
"#;

    #[test]
    fn the_script_falls_back_when_a_page_holds_a_stream_open() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            letibot_testenv::temp_dir().join(format!("screen-web-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("fake-chrome");
        std::fs::write(&fake, FAKE_CHROME).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let png_path = dir.join("fake.png");
        std::fs::write(&png_path, letibot_transcript::testing::png(32, 16)).unwrap();
        let run = |url: &str| {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(super::SCRIPT)
                .env("SCREEN_CHROME", &fake)
                .env("SCREEN_URL", url)
                .env("SCREEN_MODE", "web")
                .env("SCREEN_W", "320")
                .env("SCREEN_H", "200")
                .env("SCREEN_WAIT", "150")
                .env("SCREEN_TIMEOUT", "500")
                .env("SCREEN_CAP_SETTLE", "0.8")
                .env("SCREEN_CAP_LOAD", "4")
                .env("SCREEN_DOM_BYTES", "4096")
                .env("SCREEN_FAKE_PNG", &png_path)
                .env("TMPDIR", letibot_testenv::temp_dir())
                .output()
                .expect("sh");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let started = std::time::Instant::now();
        let text = run("http://127.0.0.1:1/sse.html");
        let took = started.elapsed();
        assert!(text.contains("---OK---"), "{text}");
        assert!(took < std::time::Duration::from_secs(4), "took {took:?}");
        let body = text.split_once("---OK---\n").unwrap().1;
        let cap = super::parse_ok(body);
        assert!(cap.png.is_some_and(|b| !b.is_empty()), "no png in {text}");
        assert!(
            cap.dom.as_deref().is_some_and(|d| d.contains("Fake Page")),
            "{text}"
        );
        assert!(!cap.note.is_empty(), "the fallback was not noted: {text}");
        // A page with no open stream is captured on the settled pass, with no note.
        let text = run("http://127.0.0.1:1/plain.html");
        let cap = super::parse_ok(text.split_once("---OK---\n").unwrap().1);
        assert!(cap.png.is_some(), "{text}");
        assert!(cap.note.is_empty(), "a settled page was noted: {text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_fake(path: &std::path::Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A fake browser script: prints `dom` for `--dump-dom` and copies the PNG at `png` for
    /// `--screenshot`, recording its own path in `SCREEN_STARTED` when that is set.
    fn fake_browser(dom: &str, png: Option<&std::path::Path>) -> String {
        let shot = match png {
            Some(p) => format!("cp '{}' \"$shot\"", p.display()),
            None => ":".to_string(),
        };
        format!(
            "#!/bin/sh\nshot=\"\"\ndom=0\nfor a in \"$@\"; do\n  case \"$a\" in\n    --screenshot=*) shot=${{a#--screenshot=}} ;;\n    --dump-dom) dom=1 ;;\n  esac\ndone\n[ -n \"$SCREEN_STARTED\" ] && printf '%s\\n' \"$0\" >>\"$SCREEN_STARTED\"\nif [ \"$dom\" = 1 ]; then printf '%s' '{dom}'; fi\nif [ -n \"$shot\" ]; then {shot}; fi\nexit 0\n"
        )
    }

    /// A PNG fixture: single-colour (`blank`) or with two colours.
    fn png_fixture(w: u32, h: u32, blank: bool) -> Vec<u8> {
        use flate2::write::ZlibEncoder;
        use std::io::Write;
        let mut raw = Vec::new();
        for y in 0..h {
            raw.push(0);
            for x in 0..w {
                let px: [u8; 4] = if !blank && (x + y) % 2 == 0 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 0, 255]
                };
                raw.extend_from_slice(&px);
            }
        }
        let mut z = ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(&raw).unwrap();
        let idat = z.finish().unwrap();
        let chunk = |out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]| {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let mut crc = crc32fast::Hasher::new();
            crc.update(kind);
            crc.update(data);
            out.extend_from_slice(&crc.finalize().to_be_bytes());
        };
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &idat);
        chunk(&mut out, b"IEND", &[]);
        out
    }

    fn run_script(home: &std::path::Path, path: &str, envs: &[(&str, &str)]) -> String {
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c")
            .arg(super::SCRIPT)
            .env("HOME", home)
            .env("PATH", path)
            .env("SCREEN_URL", "http://127.0.0.1:1/page.html")
            .env("SCREEN_MODE", "web")
            .env("SCREEN_W", "320")
            .env("SCREEN_H", "200")
            .env("SCREEN_WAIT", "50")
            .env("SCREEN_TIMEOUT", "200")
            .env("SCREEN_CAP_SETTLE", "1")
            .env("SCREEN_CAP_LOAD", "2")
            .env("SCREEN_DOM_BYTES", "4096")
            .env("TMPDIR", letibot_testenv::temp_dir())
            .env_remove("LETIBOT_SCREEN_BROWSER")
            .env_remove("SCREEN_CHROME");
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("sh");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn discovery_prefers_a_playwright_headless_shell_over_google_chrome() {
        let dir = letibot_testenv::temp_dir()
            .join(format!("screen-web-test-{}-discovery", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let bin = dir.join("bin");
        let good = dir.join("good.png");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(&good, png_fixture(32, 16, false)).unwrap();
        let dom = "<html><head><title>Good</title></head><body>second</body></html>";
        let headless = home.join(".cache/ms-playwright/chromium_headless_shell-1234/chrome-headless-shell-linux64/chrome-headless-shell");
        let chrome = bin.join("google-chrome");
        write_fake(&headless, &fake_browser(dom, Some(&good)));
        write_fake(&chrome, &fake_browser(dom, Some(&good)));
        let started = dir.join("started.txt");
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let text = run_script(
            &home,
            &path,
            &[("SCREEN_STARTED", started.to_str().unwrap())],
        );
        assert!(text.contains("---OK---"), "{text}");
        assert!(
            text.contains(&format!("---BROWSER---\n{}", headless.display())),
            "did not pick the Playwright headless shell: {text}"
        );
        let ran = std::fs::read_to_string(&started).unwrap_or_default();
        assert!(ran.contains("chrome-headless-shell"), "{ran}");
        assert!(!ran.contains("google-chrome"), "{ran}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fake_browser_writing_a_blank_picture_falls_back_to_the_next_browser() {
        let dir = letibot_testenv::temp_dir()
            .join(format!("screen-web-test-{}-blank", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let blank = dir.join("blank.png");
        let good = dir.join("good.png");
        std::fs::write(&blank, png_fixture(32, 16, true)).unwrap();
        std::fs::write(&good, png_fixture(32, 16, false)).unwrap();
        let first = bin.join("chrome-headless-shell");
        let second = bin.join("chromium");
        write_fake(&first, &fake_browser("", Some(&blank)));
        write_fake(
            &second,
            &fake_browser(
                "<html><head><title>Second</title></head><body>ok</body></html>",
                Some(&good),
            ),
        );
        let started = dir.join("started.txt");
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let text = run_script(
            &home,
            &path,
            &[("SCREEN_STARTED", started.to_str().unwrap())],
        );
        assert!(text.contains("---OK---"), "{text}");
        assert!(
            text.contains(&format!("---BROWSER---\n{}", second.display())),
            "did not fall back to chromium: {text}"
        );
        let body = text.split_once("---OK---\n").unwrap().1;
        let cap = super::parse_ok(body);
        assert!(
            cap.note.contains(&first.display().to_string()),
            "the note does not say which browser failed: {text}"
        );
        assert!(
            cap.dom.as_deref().is_some_and(|d| d.contains("ok")),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_browser_env_override_wins() {
        let dir = letibot_testenv::temp_dir()
            .join(format!("screen-web-test-{}-override", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let good = dir.join("good.png");
        std::fs::write(&good, png_fixture(32, 16, false)).unwrap();
        let dom = "<html><head><title>Good</title></head><body>override</body></html>";
        let headless = home.join(".cache/ms-playwright/chromium_headless_shell-1234/chrome-headless-shell-linux64/chrome-headless-shell");
        let chrome = bin.join("google-chrome");
        let chosen = dir.join("my-browser");
        write_fake(&headless, &fake_browser(dom, Some(&good)));
        write_fake(&chrome, &fake_browser(dom, Some(&good)));
        write_fake(&chosen, &fake_browser(dom, Some(&good)));
        let started = dir.join("started.txt");
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let text = run_script(
            &home,
            &path,
            &[
                ("LETIBOT_SCREEN_BROWSER", chosen.to_str().unwrap()),
                ("SCREEN_STARTED", started.to_str().unwrap()),
            ],
        );
        assert!(text.contains("---OK---"), "{text}");
        assert!(
            text.contains(&format!("---BROWSER---\n{}", chosen.display())),
            "the override did not win: {text}"
        );
        let ran = std::fs::read_to_string(&started).unwrap_or_default();
        assert!(ran.contains("my-browser"), "{ran}");
        assert!(!ran.contains("chrome-headless-shell"), "{ran}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
