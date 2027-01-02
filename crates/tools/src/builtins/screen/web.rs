//! `screen web` and `screen dom`: a page rendered by headless Chrome or Chromium inside the seat,
//! one process and throwaway profile per call. The PNG comes back as base64 on stdout, so no file
//! crosses the boundary. Look-only: clicking would need a DevTools session.
//!
//! A page that keeps a connection open (SSE, websockets, a long poll) must not hold the capture:
//! Chrome's `--virtual-time-budget` pauses virtual time while a fetch is pending, so the settle pass
//! over DevTools waits on the page's own signals and a load-time pass follows it as the fallback.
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
/// The settle pass waits for the page's own signals; this bound is the failure path, the wait
/// that gives up and says what it was waiting for. A caller's `wait_ms` does not shorten it: a
/// page still working is not a page that failed.
const SETTLE_BOUND_MS: u64 = 10_000;
/// The helper's shell cap on top of the settle bound: ~0.1 s (8 s under load) for the browser to
/// open its DevTools socket, the bound itself, and ~3 s for one picture of a page that keeps a
/// connection open (measured; no capture parameter changes it).
const SETTLE_GRACE_MS: u64 = 12_000;

/// The settle pass, as a small `python3` program the script writes into its own
/// scratch directory. It is a separate program because the browser has to be
/// *asked* when the page is ready, and the command line cannot be asked: Chrome's
/// headless switches offer a budget and a timeout and no settle signal, and a
/// headless page reports itself hidden, which clamps its timers to one-second
/// buckets, so a page whose content arrives from a script is caught mid-render
/// more often than the budget suggests. Over the DevTools socket the same Chrome
/// will say when the document is complete, will run its timers at normal speed
/// once it is told it has focus, and will paint on request.
///
/// It needs nothing but a `python3` and a loopback socket, and the script falls
/// back to the command-line passes whenever it cannot run or does not settle.
const SETTLE_PY: &str = r##"
"""Capture a page once its document has settled, over the DevTools protocol.

The headless command line has no settle signal. `--dump-dom` writes the document
when its virtual time budget expires, which races whatever the page's own scripts
still had to do, and a headless page reports itself hidden so its timers are
clamped to one-second buckets, which makes the race worse than it looks.

This drives the same Chrome over CDP instead: the page is marked focused so its
timers run at normal speed, and the document is waited on for an observable
signal - the load event, the network drained of ordinary fetches, and no change
to the document across a fixed number of animation frames (a count of DOM events,
not a wall clock, so a loaded box stretches the quiet window rather than
shortening it). A page holding a stream open never drains its network, so its
signal is the first non-empty text node. The wall-clock bound is the failure path
only, and it says what it was waiting for. Exits non-zero when it could not get
there, and the shell falls back to the command-line passes.
"""
import base64
import json
import os
import re
import socket
import struct
import subprocess
import sys
import time
import http.client

QUIET_FRAMES = 4      # consecutive unchanged frames: the settle signal
SOCK_TIMEOUT = 25.0
PORT_TIMEOUT = 8.0    # how long Chrome gets to open its DevTools port

# Runs at document start in every page: the state the settle loop reads is counts of
# DOM events (frames, changes, the first text), never a duration.
INSTALL = r"""
(() => {
  const s = { changes: 0, frames: 0, quiet: 0, text: 0, state: '', href: '', html: '' };
  window.__letibot = s;
  let dirty = true, last = null;
  try {
    new MutationObserver(() => { dirty = true; }).observe(document, {
      subtree: true, childList: true, characterData: true, attributes: true,
    });
  } catch (e) {}
  const tick = () => {
    s.frames++;
    let changed = false;
    if (dirty) {
      dirty = false;
      let now = '';
      try { now = document.documentElement ? document.documentElement.outerHTML : ''; } catch (e) {}
      if (now !== last) { last = now; s.html = now; s.changes++; changed = true; }
    }
    const state = document.readyState;
    if (changed || state !== s.state || s.text === 0) {
      const b = document.body;
      try { s.text = b && b.innerText ? b.innerText.trim().length : 0; } catch (e) {}
      s.state = state;
      s.href = location.href;
    }
    s.quiet = changed ? 0 : s.quiet + 1;
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
})();
"""

PROBE = (
    "JSON.stringify(window.__letibot ? [window.__letibot.state, location.href,"
    " window.__letibot.changes, window.__letibot.frames, window.__letibot.quiet,"
    " window.__letibot.text] : null)"
)
MARKUP = (
    "JSON.stringify([document.readyState, location.href, document.documentElement"
    " ? document.documentElement.outerHTML"
    " : (window.__letibot && window.__letibot.html) || ''])"
)


class WSError(Exception):
    pass


class WS:
    """Just enough of RFC 6455 to talk to one DevTools target."""

    def __init__(self, host, port, path, timeout):
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.buf = b""
        key = base64.b64encode(os.urandom(16)).decode()
        self.sock.sendall((
            "GET %s HTTP/1.1\r\nHost: %s:%d\r\nUpgrade: websocket\r\n"
            "Connection: Upgrade\r\nSec-WebSocket-Key: %s\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n" % (path, host, port, key)
        ).encode())
        while b"\r\n\r\n" not in self.buf:
            self._more()
        head, self.buf = self.buf.split(b"\r\n\r\n", 1)
        if b" 101 " not in head.split(b"\r\n", 1)[0]:
            raise WSError("handshake refused: %r" % head[:120])

    def _more(self):
        chunk = self.sock.recv(65536)
        if not chunk:
            raise WSError("closed")
        self.buf += chunk

    def send(self, data):
        raw = data.encode()
        mask = os.urandom(4)
        head = b"\x81"
        n = len(raw)
        if n < 126:
            head += bytes([0x80 | n])
        elif n < 65536:
            head += bytes([0x80 | 126]) + struct.pack(">H", n)
        else:
            head += bytes([0x80 | 127]) + struct.pack(">Q", n)
        self.sock.sendall(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(raw)))

    def recv(self):
        while True:
            frame = self._frame()
            if frame is not None:
                return frame

    def _frame(self):
        while len(self.buf) < 2:
            self._more()
        opcode = self.buf[0] & 0x0F
        marker = self.buf[1] & 0x7F
        head = 2 + (2 if marker == 126 else 8 if marker == 127 else 0)
        while True:
            while len(self.buf) < head:
                self._more()
            length = (
                struct.unpack(">H", self.buf[2:4])[0]
                if marker == 126
                else struct.unpack(">Q", self.buf[2:10])[0]
                if marker == 127
                else marker
            )
            if len(self.buf) >= head + length:
                break
            self._more()
        payload = self.buf[head:head + length]
        self.buf = self.buf[head + length:]
        if opcode == 0x8:
            raise WSError("peer closed")
        if opcode in (0x9, 0xA):
            return None
        return payload.decode("utf-8", "replace")


class CDP:
    def __init__(self, ws, alive):
        self.ws = ws
        self.alive = alive
        self.next_id = 0
        self.events = []

    def _read(self, timeout):
        self.ws.sock.settimeout(max(0.001, timeout))
        try:
            msg = self.ws.recv()
        except socket.timeout:
            return None
        if not msg:
            return None
        try:
            return json.loads(msg)
        except ValueError:
            return None

    def call(self, method, params=None, timeout=25.0):
        self.next_id += 1
        mine = self.next_id
        self.ws.send(json.dumps({"id": mine, "method": method, "params": params or {}}))
        deadline = time.monotonic() + timeout
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                raise WSError("%s timed out" % method)
            obj = self._read(min(left, 1.0))
            if obj is None:
                if not self.alive():
                    raise WSError("browser exited")
                continue
            if obj.get("id") == mine:
                if "error" in obj:
                    raise WSError("%s: %s" % (method, obj["error"]))
                return obj.get("result", {})
            if obj.get("method"):
                self.events.append(obj)

    def pump(self, wait):
        """Collect DevTools events for up to `wait` seconds, returning once one arrives."""
        got = 0
        deadline = time.monotonic() + wait
        while True:
            left = deadline - time.monotonic()
            if left <= 0 and not self.ws.buf:
                break
            obj = self._read(max(0.001, left))
            if obj is None:
                if not self.alive():
                    raise WSError("browser exited")
                if got:
                    break
                continue
            if obj.get("method"):
                self.events.append(obj)
                got += 1
        return got


def page_target(port, alive, deadline):
    while time.monotonic() < deadline:
        try:
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
            conn.request("GET", "/json/list")
            body = conn.getresponse().read()
            conn.close()
            for target in json.loads(body):
                if target.get("type") == "page" and target.get("webSocketDebuggerUrl"):
                    return target["webSocketDebuggerUrl"]
        except Exception:
            pass
        if not alive():
            return None
        time.sleep(0.05)
    return None


def main():
    url, out_png, out_html, flags_file, bound_arg, window, mode, browser = sys.argv[1:9]
    bound = max(1, int(bound_arg)) / 1000.0

    with open(flags_file) as fh:
        flags = [line.rstrip("\n") for line in fh if line.strip()]
    prof = out_html + ".profile"
    subprocess.run(["rm", "-rf", prof], check=False)
    # The same flags the command-line passes use, plus a DevTools port on
    # loopback for as long as this capture lasts.
    args = [browser] + flags + [
        "--remote-debugging-port=0",
        "--remote-debugging-address=127.0.0.1",
        "--user-data-dir=%s" % prof,
        "--window-size=%s" % window,
        "about:blank",
    ]
    log_path = out_html + ".chrome.log"
    log = open(log_path, "wb")
    proc = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=log)
    alive = lambda: proc.poll() is None  # noqa: E731
    t0 = time.monotonic()
    try:
        port = None
        deadline = t0 + PORT_TIMEOUT
        pat = re.compile(r"DevTools listening on ws://([\d.]+):(\d+)/")
        while time.monotonic() < deadline:
            try:
                seen = open(log_path, "rb").read().decode("utf-8", "replace")
            except OSError:
                seen = ""
            m = pat.search(seen)
            if m:
                port = int(m.group(2))
                break
            if not alive():
                sys.stderr.write("browser exited before DevTools opened: %s\n" % seen[-300:])
                return 4
            time.sleep(0.03)
        if port is None:
            sys.stderr.write("no DevTools port\n")
            return 4
        target = page_target(port, alive, time.monotonic() + PORT_TIMEOUT)
        if not target:
            sys.stderr.write("no page target\n")
            return 4
        m = re.match(r"ws://([\d.]+):(\d+)(/\S+)", target)
        cdp = CDP(WS(m.group(1), int(m.group(2)), m.group(3), SOCK_TIMEOUT), alive)
        cdp.call("Page.enable")
        cdp.call("Network.enable")
        cdp.call("Page.addScriptToEvaluateOnNewDocument", {"source": INSTALL})
        # A headless page says it is hidden, which clamps its timers to
        # one-second buckets; claiming focus is what lets its scripts run.
        cdp.call("Emulation.setFocusEmulationEnabled", {"enabled": True})
        # Ask for the viewport as well: a page that has not finished painting
        # answers a capture with a default surface, so the picture comes back at
        # some size nobody asked for. The window flag does not pin it down.
        try:
            vw, vh = (int(x) for x in window.split(",")[:2])
            cdp.call("Emulation.setDeviceMetricsOverride",
                     {"width": vw, "height": vh, "deviceScaleFactor": 1, "mobile": False},
                     timeout=3.0)
        except (WSError, ValueError):
            pass  # best effort: the window size the browser was started with still applies
        cdp.call("Page.navigate", {"url": url})

        requests = {}

        def absorb(evs):
            for ev in evs:
                name = ev.get("method")
                p = ev.get("params") or {}
                rid = p.get("requestId")
                if name == "Network.requestWillBeSent" and rid:
                    rtype = p.get("type") or ""
                    requests[rid] = {
                        "type": rtype,
                        "url": (p.get("request") or {}).get("url", ""),
                        "stream": rtype in ("EventSource", "WebSocket"),
                        "done": False,
                    }
                elif name == "Network.responseReceived" and rid and rid in requests:
                    r = p.get("response") or {}
                    rtype = p.get("type") or requests[rid]["type"]
                    mime = (r.get("mimeType") or "").lower()
                    requests[rid]["type"] = rtype
                    if mime.startswith("text/event-stream") or rtype in ("EventSource", "WebSocket"):
                        requests[rid]["stream"] = True
                elif name == "Network.webSocketCreated" and rid and rid in requests:
                    requests[rid]["stream"] = True
                elif name in ("Network.loadingFinished", "Network.loadingFailed") and rid in requests:
                    requests[rid]["done"] = True

        def probe():
            try:
                res = cdp.call("Runtime.evaluate", {"expression": PROBE, "returnByValue": True}, 5)
                value = (res.get("result") or {}).get("value")
                return json.loads(value) if value else None
            except (WSError, ValueError):
                return None

        quieted = False
        state = None
        deadline = time.monotonic() + bound
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                break
            cdp.pump(min(left, 0.04))
            evs, cdp.events = cdp.events, []
            absorb(evs)
            state = probe()
            if not state or len(state) != 6:
                if not alive():
                    sys.stderr.write("browser exited while settling\n")
                    return 4
                continue
            ready, href, changes, frames, quiet, text = state
            if href in ("", "about:blank"):
                continue
            pending = [r for r in requests.values() if not r["done"] and not r["stream"]]
            streams = [r for r in requests.values() if r["stream"]]
            if ready != "complete" or quiet < QUIET_FRAMES:
                continue
            content = (text > 0) if streams else (not pending)
            if content:
                quieted = True
                break
        if state is None or state[1] in ("", "about:blank"):
            sys.stderr.write("the page never gave a document\n")
            return 5

        if mode != "dom":
            shot = cdp.call("Page.captureScreenshot", {"format": "png"}, 20)
            data = shot.get("data")
            if not data:
                sys.stderr.write("no screenshot data\n")
                return 6
            with open(out_png, "wb") as fh:
                fh.write(base64.b64decode(data))
        # Re-read: the text handed back should be the document the picture was
        # taken of, even if the page moved again in between.
        dom = ""
        for _ in range(2):
            try:
                res = cdp.call("Runtime.evaluate", {"expression": MARKUP, "returnByValue": True}, 5)
                got = json.loads((res.get("result") or {}).get("value") or "[]")
                if len(got) == 3 and got[2]:
                    dom = got[2]
                    break
            except (WSError, ValueError):
                pass
        if not dom:
            sys.stderr.write("no document after settle\n")
            return 5
        with open(out_html, "w") as fh:
            fh.write(dom[: 512 * 1024])
        if not quieted:
            ready, href, changes, frames, quiet, text = state
            pending = [r for r in requests.values() if not r["done"] and not r["stream"]]
            streams = [r for r in requests.values() if r["stream"]]
            if ready != "complete":
                why = "the document was still %s" % (ready or "loading")
            elif pending:
                why = "waiting for %d pending request%s: %s" % (
                    len(pending), "" if len(pending) == 1 else "s",
                    ", ".join(r["url"] for r in pending[:3]),
                )
            elif streams:
                why = "waiting for the first text from %d open stream%s" % (
                    len(streams), "" if len(streams) == 1 else "s")
            else:
                why = "waiting for the document to hold still for %d frames (it changed %d times in %d frames)" % (
                    QUIET_FRAMES, changes, frames)
            with open(out_html + ".waited", "w") as fh:
                fh.write(why)
        sys.stderr.write("settled in %.0fms (%s, dom %d bytes, %s)\n"
                         % ((time.monotonic() - t0) * 1000,
                            "unchanged for %d frames" % QUIET_FRAMES if quieted else why,
                            len(dom), "quiet" if quieted else "still changing"))
        return 0
    except WSError as exc:
        sys.stderr.write("devtools: %s\n" % exc)
        return 7
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            proc.kill()
        log.close()


if __name__ == "__main__":
    sys.exit(main())
"##;

/// Off when the variable is set to anything but "0": the switch is for a person
/// who wants no DevTools socket on their loopback, so setting it at all means off.
fn settle_allowed(disable: Option<&str>) -> bool {
    match disable {
        Some(v) => v.trim().is_empty() || v == "0",
        None => true,
    }
}

/// The settle pass is on unless the operator turns it off. It opens a DevTools
/// socket on loopback for the length of one capture, which the command-line
/// passes never do, so a box that shares loopback with something untrusted can
/// have it back off: `LETIBOT_SCREEN_NO_SETTLE=1` and the capture is as it was.
fn settle_enabled() -> bool {
    settle_allowed(std::env::var("LETIBOT_SCREEN_NO_SETTLE").ok().as_deref())
}

/// The script as it runs: the search and the passes, with the settle helper put
/// into the hole the script leaves for it. One copy of the helper, and the script
/// that reaches the seat always has it.
fn script() -> String {
    SCRIPT.replace("__SETTLE_PY__", SETTLE_PY.trim())
}

/// The browser search and the run, as one `sh` script reading its inputs from the environment so
/// no value is ever quoted into it. Three passes, in order of how much they know about the page:
/// the settle helper, which asks the browser when the document has stopped changing and paints
/// then; the settled command-line pass (virtual time, capped on the wall clock because a pending
/// stream pauses virtual time forever); and one that captures at load with Chrome's own load
/// timeout, so a long-lived connection cannot block the picture. The helper is skipped when there
/// is no `python3` or it is turned off, and the command-line passes are the fallback whenever it
/// does not produce a document. Whatever was painted is returned.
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

# The settle helper, written next to the captures it competes for. It is a program
# rather than more shell because it has to hold a DevTools socket open, and it is
# written here rather than run from the tool because this is where the browser is:
# a confined shell, a firecode VM and a remote seat each run this script, and only
# this script knows which browser it ended up with.
settle_py=""
if [ "${SCREEN_SETTLE:-1}" = 1 ] && command -v python3 >/dev/null 2>&1; then
  settle_py="$d/settle.py"
  cat >"$settle_py" <<'PYEOF'
__SETTLE_PY__
PYEOF
fi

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
  base_flags "$ad/flags"
  set --
  while IFS= read -r flag; do
    [ -n "$flag" ] && set -- "$@" "$flag"
  done <"$ad/flags"
  set -- "$@" --user-data-dir="$d/profile-$dir" --window-size="$SCREEN_W,$SCREEN_H" \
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

# The flags every pass uses, one per line so the settle helper and the command
# line cannot drift apart: they are the same browser with the same settings, and
# differ only in whether anything waited for the page.
base_flags() {
  cat >"$1" <<EOF
--headless=new
--no-sandbox
--disable-gpu
--hide-scrollbars
--no-first-run
--no-default-browser-check
--disable-crash-reporter
--disable-breakpad
--disable-extensions
--use-mock-keychain
--password-store=basic
--disable-features=MediaRouter
--disable-background-networking
EOF
}

# The settled capture, over DevTools. Its note file says what the wait was still
# waiting for when the bound ran out.
settle_attempt() {
  dir=$1
  ad="$d/$dir"
  mkdir -p "$ad"
  base_flags "$ad/flags"
  run_capped "${SCREEN_SETTLE_CAP:-22}" python3 "$settle_py" "$SCREEN_URL" "$ad/out.png" \
    "$ad/dom.html" "$ad/flags" "${SCREEN_SETTLE_BOUND:-$SCREEN_WAIT}" "$SCREEN_W,$SCREEN_H" \
    "$SCREEN_MODE" "$chrome" >"$ad/log" 2>&1
  if [ "$SCREEN_MODE" = dom ]; then
    [ -s "$ad/dom.html" ]
  else
    [ -s "$ad/dom.html" ] && [ -s "$ad/out.png" ]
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
  use=""
  note=""
  if [ -n "$settle_py" ] && settle_attempt "$p-settle"; then
    use="$p-settle"
    if [ -s "$d/$p-settle/dom.html.waited" ]; then
      note="$(head -c 300 "$d/$p-settle/dom.html.waited"); this is what it looked like when the wait ended"
    fi
  fi
  if [ -z "$use" ]; then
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
  if [ -s "$d/$lastp-two/log" ]; then tail -c 1500 "$d/$lastp-two/log"; elif [ -s "$d/$lastp-one/log" ]; then tail -c 1500 "$d/$lastp-one/log"; elif [ -s "$d/$lastp-settle/log" ]; then tail -c 1500 "$d/$lastp-settle/log"; fi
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
        (
            "SCREEN_SETTLE".to_string(),
            if settle_enabled() { "1" } else { "0" }.to_string(),
        ),
        // The helper's own bound is the settle failure path; this is the backstop for a
        // browser that answers its DevTools port and then does nothing.
        (
            "SCREEN_SETTLE_BOUND".to_string(),
            wait.max(SETTLE_BOUND_MS).to_string(),
        ),
        (
            "SCREEN_SETTLE_CAP".to_string(),
            seconds(wait.max(SETTLE_BOUND_MS) + SETTLE_GRACE_MS),
        ),
    ];
    // The spawn clears its environment; carry the operator's override through by name.
    if let Ok(browser) = std::env::var("LETIBOT_SCREEN_BROWSER")
        && !browser.trim().is_empty()
    {
        env.push(("LETIBOT_SCREEN_BROWSER".to_string(), browser));
    }
    let id = host
        .spawn(&SpawnRequest {
            command: script(),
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
    use super::{
        MAX_TEXT_CHARS, SCRIPT, clip_chars, page_title, script, settle_allowed, visible_text,
    };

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

    /// The settle pass must decide "rendered" from signals the page itself gives - the load
    /// event, the network drained, unchanged animation frames, a stream's first text - and never
    /// from a wall-clock quiet period: the command line has no settle signal and a headless page
    /// clamps timers to one-second buckets. The helper runs first and the command-line passes follow.
    #[test]
    fn the_script_asks_the_browser_when_the_page_has_settled() {
        let run = script();
        assert!(
            !run.contains("__SETTLE_PY__"),
            "the helper was never put into the script"
        );
        assert!(
            run.contains("Emulation.setFocusEmulationEnabled"),
            "the page would be left hidden, and its timers clamped"
        );
        assert!(run.contains("Page.captureScreenshot"));
        let asked = run
            .find("settle_attempt \"$p-settle\"")
            .expect("no settle pass in the script");
        let told = run
            .find("attempt \"$p-one\" 1")
            .expect("no settled command-line pass");
        assert!(asked < told, "the command line runs before the helper");
        // The observable signals: the document is observed from its start, its requests are
        // counted, and the quiet window is a number of animation frames.
        assert!(run.contains("Page.addScriptToEvaluateOnNewDocument"));
        assert!(run.contains("Network.enable"));
        assert!(run.contains("MutationObserver"));
        assert!(run.contains("requestAnimationFrame(tick)"));
        assert!(run.contains("quiet < QUIET_FRAMES"));
        assert!(
            !run.contains("time.sleep(poll)"),
            "the settle loop is waiting out a quiet period in wall-clock time again"
        );
        // The bound is the failure path and says what it was waiting for.
        assert!(run.contains("dom.html.waited"));
        assert!(run.contains("this is what it looked like when the wait ended"));
        assert!(
            run.contains("\"${SCREEN_SETTLE_BOUND:-$SCREEN_WAIT}\""),
            "the helper is not handed the settle bound"
        );
        const { assert!(super::SETTLE_BOUND_MS >= 10_000) };
    }

    /// Both kinds of pass drive one browser with one set of flags: the keychain
    /// flags in particular must not be missing from the DevTools pass, which is the
    /// one that runs by default now.
    #[test]
    fn every_pass_shares_one_browser_and_one_flag_list() {
        let run = script();
        assert_eq!(
            run.matches("base_flags \"$ad/flags\"").count(),
            2,
            "only one of the two kinds of pass reads the shared flags"
        );
        assert_eq!(
            run.matches("--use-mock-keychain").count(),
            1,
            "the flags are written down twice and can drift"
        );
        assert!(
            run.contains("\"$SCREEN_MODE\" \"$chrome\""),
            "the helper is not told which browser it is settling"
        );
    }

    #[test]
    fn the_settle_pass_is_on_and_a_person_can_turn_it_off() {
        assert!(
            settle_allowed(None),
            "off by default would leave the bug in place"
        );
        assert!(settle_allowed(Some("0")));
        assert!(settle_allowed(Some("   ")));
        assert!(!settle_allowed(Some("1")));
        assert!(!settle_allowed(Some("yes")));
        assert!(
            SCRIPT.contains("${SCREEN_SETTLE:-1}"),
            "the script does not honour the switch"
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
        let dir = std::env::temp_dir().join(format!("screen-web-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("fake-chrome");
        crate::testing::write_exec(&fake, FAKE_CHROME.as_bytes());
        let png_path = dir.join("fake.png");
        std::fs::write(&png_path, letibot_transcript::testing::png(32, 16)).unwrap();
        let run = |url: &str| {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(super::script())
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
                .env("TMPDIR", std::env::temp_dir())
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
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        crate::testing::write_exec(path, body.as_bytes());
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
            .arg(super::script())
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
            .env("TMPDIR", std::env::temp_dir())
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
        let dir =
            std::env::temp_dir().join(format!("screen-web-test-{}-discovery", std::process::id()));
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
        let dir =
            std::env::temp_dir().join(format!("screen-web-test-{}-blank", std::process::id()));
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
        let dir =
            std::env::temp_dir().join(format!("screen-web-test-{}-override", std::process::id()));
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
