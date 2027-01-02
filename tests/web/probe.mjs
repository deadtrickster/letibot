// Measure a page in a real browser WITHOUT docker, for a seat that has chromium but no container:
// drives chrome-headless-shell over CDP with node's own WebSocket.
//
//   node tests/web/probe.mjs <url> [width] [height] [css-selector-for-colours] [out.png] [js]
//
// With `out.png` it also saves a full-page picture at that width, which is what a vetting triptych
// is made of. With `js` it evaluates that expression after the page has settled and prints it.
//
// Prints the document's sideways overflow with the elements causing it, the computed colours of the
// selector, and any console error. Exit 0 means nothing sideways and nothing in the console. The
// gate is the pinned Playwright suite (`run.sh`); this is the fast look while a page is being
// written. It starts chromium with --no-sandbox (confined shells have no user namespace), so point
// it at local fixture pages only.
import { spawn } from "node:child_process";
import { readdirSync, writeFileSync } from "node:fs";
import { setTimeout as delay } from "node:timers/promises";

// The browser playwright installed, whichever build number that was: newest directory wins.
function localChromium() {
  const root = `${process.env.HOME}/.cache/ms-playwright`;
  const dirs = readdirSync(root, { withFileTypes: true })
    .filter((d) => d.isDirectory() && d.name.startsWith("chromium_headless_shell-"))
    .map((d) => d.name)
    .sort();
  for (const d of dirs.reverse()) {
    const bin = `${root}/${d}/chrome-headless-shell-linux64/chrome-headless-shell`;
    try {
      readdirSync(`${root}/${d}/chrome-headless-shell-linux64`);
      return bin;
    } catch {}
  }
  return "chrome-headless-shell";
}

const BIN = process.env.CHROME || localChromium();

const [url, wStr = "1280", hStr = "800", selArg = "", outPath = "", jsArg = ""] = process.argv.slice(2);
// `-` is the shell's way of saying "no colour selector, but I do want a picture".
const colourSel = selArg === "-" ? "" : selArg;
const width = Number(wStr);
const height = Number(hStr);
const port = 9300 + (process.pid % 50);
const profile = `/tmp/probe-profile-${process.pid}`;

const chrome = spawn(
  BIN,
  [
    `--remote-debugging-port=${port}`,
    `--user-data-dir=${profile}`,
    "--no-first-run",
    "--no-default-browser-check",
    "--hide-scrollbars",
    "--no-sandbox", // see the header: confined shells have no user namespace
    "--disable-gpu",
    "--disable-dev-shm-usage",
    "about:blank",
  ],
  { stdio: ["ignore", "pipe", "pipe"] },
);
chrome.stdout.resume();
process.on("exit", () => {
  try {
    chrome.kill("SIGKILL");
  } catch {}
});

async function versionUrl(tries = 60) {
  for (let i = 0; i < tries; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/json/list`);
      const list = await r.json();
      const page = list.find((t) => t.type === "page");
      if (page) return page.webSocketDebuggerUrl;
    } catch {}
    await delay(200);
  }
  throw new Error("chrome-headless-shell did not open a debug port");
}

const wsUrl = await versionUrl();
const ws = new WebSocket(wsUrl);
await new Promise((res, rej) => {
  ws.onopen = res;
  ws.onerror = rej;
});

let nextId = 1;
const pending = new Map();
const events = [];
ws.onmessage = (m) => {
  const msg = JSON.parse(m.data);
  if (msg.id && pending.has(msg.id)) {
    const { res, rej } = pending.get(msg.id);
    pending.delete(msg.id);
    if (msg.error) rej(new Error(JSON.stringify(msg.error)));
    else res(msg.result);
    return;
  }
  if (msg.method) events.push(msg);
};
const send = (method, params = {}) =>
  new Promise((res, rej) => {
    const id = nextId++;
    pending.set(id, { res, rej });
    ws.send(JSON.stringify({ id, method, params }));
  });

await send("Page.enable");
await send("Runtime.enable");
await send("Log.enable");
await send("Emulation.setDeviceMetricsOverride", {
  width,
  height,
  deviceScaleFactor: 1,
  mobile: false,
});
await send("Page.navigate", { url });
for (let i = 0; i < 100; i++) {
  if (events.some((e) => e.method === "Page.loadEventFired")) break;
  await delay(100);
}
await delay(300);

const MEASURE = `(() => {
  const de = document.documentElement;
  const docWide = de.scrollWidth - de.clientWidth;
  const bodyWide = document.body.scrollWidth - document.body.clientWidth;
  const wide = [];
  for (const el of document.querySelectorAll("body *")) {
    const r = el.getBoundingClientRect();
    if (r.right > de.clientWidth + 1) {
      const cs = getComputedStyle(el);
      // An element inside a scroll container is allowed to be wide; the page is not.
      let owner = el.parentElement, contained = false;
      while (owner && owner !== document.body) {
        const ocs = getComputedStyle(owner);
        if (ocs.overflowX !== "visible") { contained = true; break; }
        owner = owner.parentElement;
      }
      if (!contained)
        wide.push({
          tag: el.tagName.toLowerCase(),
          cls: el.className && String(el.className).slice(0, 40),
          id: el.id || "",
          right: Math.round(r.right),
          overflowX: cs.overflowX,
          nowrap: cs.whiteSpace,
          text: (el.textContent || "").trim().slice(0, 40),
        });
    }
  }
  return { docWide, bodyWide, wide: wide.slice(0, 12) };
})()`;

const out = await send("Runtime.evaluate", {
  expression: MEASURE,
  returnByValue: true,
});
const m = out.result.value;
console.log(`viewport ${width}x${height}  ${url}`);
console.log(`document sideways: ${m.docWide}px   body: ${m.bodyWide}px`);
if (m.wide.length) {
  console.log("unbounded elements past the right edge:");
  for (const e of m.wide)
    console.log(
      `  ${e.tag}${e.id ? "#" + e.id : ""}.${e.cls} right=${e.right} overflow-x=${e.overflowX} ws=${e.nowrap} "${e.text}"`,
    );
}
if (colourSel) {
  const r = await send("Runtime.evaluate", {
    expression: `(() => {
      const lin = (c) => (c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4));
      const lum = (rgb) => {
        const [r, g, b] = rgb.map((v) => lin(v / 255));
        return 0.2126 * r + 0.7152 * g + 0.0722 * b;
      };
      const parse = (s) => {
        const v = (s.match(/[\\d.]+/g) || []).slice(0, 3).map(Number);
        // color-mix() computes to color(srgb 0..1 ...), everything else to rgb() 0..255.
        const unit = /^color\\(/.test(s) ? 255 : 1;
        return v.map((x) => x * unit);
      };
      const ratio = (a, b) => {
        const [x, y] = [lum(parse(a)), lum(parse(b))].sort((p, q) => q - p);
        return (x + 0.05) / (y + 0.05);
      };
      return [...document.querySelectorAll(${JSON.stringify(colourSel)})].map((el) => {
        const cs = getComputedStyle(el);
        return {
          t: el.textContent.trim().slice(0, 24),
          fg: cs.color,
          bg: cs.backgroundColor,
          ratio: ratio(cs.color, cs.backgroundColor).toFixed(2),
        };
      });
    })()`,
    returnByValue: true,
  });
  const found = r.result?.value;
  if (!Array.isArray(found)) throw new Error(`the selector matched nothing to read: ${colourSel}`);
  for (const c of found) console.log(`  ${c.t}  fg=${c.fg} bg=${c.bg} ratio=${c.ratio}`);
}
if (jsArg) {
  const r = await send("Runtime.evaluate", {
    expression: `Promise.resolve((() => (${jsArg}))()).then((v) => JSON.stringify(v))`,
    returnByValue: true,
    awaitPromise: true,
  });
  if (r.exceptionDetails) console.log(`  js threw: ${JSON.stringify(r.exceptionDetails).slice(0, 200)}`);
  else console.log(`  js: ${r.result?.value}`);
}
if (outPath) {
  const shot = await send("Page.captureScreenshot", {
    format: "png",
    captureBeyondViewport: true,
  });
  writeFileSync(outPath, Buffer.from(shot.data, "base64"));
  console.log(`shot: ${outPath}`);
}
const problems = events.filter(
  (e) =>
    e.method === "Log.entryAdded" ||
    e.method === "Runtime.exceptionThrown" ||
    (e.method === "Runtime.consoleAPICalled" &&
      ["error", "warning"].includes(e.params.type)),
);
for (const p of problems.slice(0, 10)) {
  const d = p.params.entry || p.params.exceptionDetails || p.params;
  console.log(`  console: ${JSON.stringify(d).slice(0, 200)}`);
}
ws.close();
chrome.kill("SIGKILL");
process.exit(m.docWide > 0 || m.bodyWide > 0 || problems.length ? 1 : 0);
