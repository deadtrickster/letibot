/* The workflow pages: the runs list and one run with its DAG and its one evidence panel.
   The words are the host's: `view.rs` folds the run, `GET /v1/workflows…` answers it, and this
   file draws it. With `?api=v1` the page reads the bridge; with nothing it reads the fixtures
   `tests/web/make-workflow-fixture.mjs` wrote from real run directories, in the same shape. */
(function () {
  'use strict';

  // --- the host's words, by the same names (crates/workflow-host/src/view.rs) ---
  const ICONS = {
    good: '<path d="M20 6 9 17l-5-5"/>',
    bad: '<path d="M18 6 6 18M6 6l12 12"/>',
    odd: '<path d="M12 3 22 20H2Z"/><path d="M12 9v4M12 17h.01"/>',
    live: '<path d="M7 4l13 8-13 8Z"/>',
    idle: '<circle cx="12" cy="12" r="8"/>',
  };
  const SSTATE = {
    done: 'good', running: 'live', failed: 'bad', stopped: 'idle',
    interrupted: 'odd', unreadable: 'odd', queued: 'idle',
  };
  const ERROR_WORD = {
    failed: 'failed', deadline: 'deadline', refused_by_grant: 'refused by the grant',
    no_valid_answer: 'no valid answer', outcome_unknown: 'outcome unknown',
  };

  // --- small renderers, one definition each ---
  function esc(s) {
    return String(s == null ? '' : s)
      .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;').replace(/'/g, '&#39;');
  }
  function icon(k) {
    return '<svg class="ic" viewBox="0 0 24 24" aria-hidden="true">' + (ICONS[k] || ICONS.idle) + '</svg>';
  }
  function mark(state, tone, word) {
    const k = tone || SSTATE[state] || 'idle';
    return '<span class="state" data-state="' + k + '">' + icon(k) + esc(word || state) + '</span>';
  }
  function pill(state, word) {
    const k = SSTATE[state] || 'idle';
    return '<span class="pill" data-state="' + k + '">' + icon(k) + esc(word || state) + '</span>';
  }
  function dur(ms) {
    if (ms == null) return '—';
    if (ms < 1000) return ms <= 0 ? '0s' : Math.round(ms) + 'ms';
    const s = Math.round(ms / 1000);
    if (s < 60) return s + 's';
    const m = Math.floor(s / 60), r = s % 60;
    if (m < 60) return m + 'm' + (r ? String(r).padStart(2, '0') + 's' : '');
    return Math.floor(m / 60) + 'h' + String(m % 60).padStart(2, '0') + 'm';
  }
  function stamp(ms) {
    if (ms == null) return '—';
    const d = new Date(ms), p = (n) => String(n).padStart(2, '0');
    return d.getFullYear() + '-' + p(d.getMonth() + 1) + '-' + p(d.getDate()) + ' ' +
      p(d.getHours()) + ':' + p(d.getMinutes()) + ':' + p(d.getSeconds());
  }
  function when(ms, now) {
    if (ms == null) return '—';
    if (now - ms < 3600000) return Math.max(1, Math.round((now - ms) / 60000)) + 'm ago';
    const d = new Date(ms), p = (n) => String(n).padStart(2, '0');
    return p(d.getMonth() + 1) + '-' + p(d.getDate()) + ' ' + p(d.getHours()) + ':' + p(d.getMinutes());
  }
  // The compact start time beside a workflow: the clock today, the date once it is not.
  function startShort(ms, now) {
    if (ms == null) return '';
    const d = new Date(ms), n = new Date(now), p = (x) => String(x).padStart(2, '0');
    const clock = p(d.getHours()) + ':' + p(d.getMinutes());
    if (d.getFullYear() === n.getFullYear() && d.getMonth() === n.getMonth() &&
        d.getDate() === n.getDate()) return clock;
    return p(d.getMonth() + 1) + '-' + p(d.getDate()) + ' ' + clock;
  }
  // A long step name keeps the name of the row it names: the path loses its middle to an
  // ellipsis, the last segment (`store-retry`, `wt-jobs`, `letibot-profiles`) does not.
  function splitKey(key) {
    const s = String(key == null ? '' : key);
    const i = Math.max(s.lastIndexOf('/'), s.lastIndexOf(':'));
    if (i < 0 || i === s.length - 1) return [s, ''];
    return [s.slice(0, i + 1), s.slice(i + 1)];
  }
  function midkey(key, cls) {
    const parts = splitKey(key);
    return '<span class="midkey' + (cls ? ' ' + cls : '') + '" title="' + esc(key) + '">' +
      '<span class="kh">' + esc(parts[0]) + '</span>' +
      (parts[1] ? '<span class="kt">' + esc(parts[1]) + '</span>' : '') + '</span>';
  }
  function fmtBytes(n) {
    if (n == null) return '—';
    if (n < 1024) return n + ' B';
    const kb = n / 1024;
    if (kb < 1024) return (kb < 10 ? kb.toFixed(1) : Math.round(kb)) + ' KB';
    return (kb / 1024).toFixed(kb < 10240 ? 1 : 0) + ' MB';
  }
  function num(n) { return n == null ? '—' : Number(n).toLocaleString('en-US'); }

  // The bar's segments are disjoint counts and each width IS that count's share of the whole;
  // the queued part of the track is left empty (a queued step has no share of the work yet).
  function bar(parts, total) {
    if (!total) return '';
    let h = '<span class="bar" role="img" aria-label="' +
      parts.map((p) => p[1] + ' ' + p[0]).join(', ') + ' of ' + total + ' steps">';
    for (const [cls, n] of parts) {
      if (n > 0) h += '<i class="' + cls + '" style="flex:0 0 ' + (n * 100 / total).toFixed(2) + '%"></i>';
    }
    return h + '</span>';
  }

  // --- the theme: OS by default, `?theme=` for a shot, the button flips and remembers ---
  const THEME_NAME = 'letibot-theme:';
  function storedTheme() {
    try {
      return (window.name || '').indexOf(THEME_NAME) === 0 ? window.name.slice(THEME_NAME.length) : null;
    } catch (e) { return null; }
  }
  function applyTheme(t) {
    if (t === 'light' || t === 'dark') document.documentElement.setAttribute('data-theme', t);
    else document.documentElement.removeAttribute('data-theme');
    const btn = document.getElementById('theme');
    if (btn) btn.textContent = 'theme: ' + themeNow();
  }
  function themeNow() {
    const t = document.documentElement.getAttribute('data-theme');
    if (t === 'light' || t === 'dark') return t;
    return window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  }
  function themeStart() {
    const q = new URLSearchParams(location.search).get('theme');
    applyTheme(q === 'light' || q === 'dark' ? q : storedTheme());
    const btn = document.getElementById('theme');
    if (btn) btn.addEventListener('click', () => {
      const next = themeNow() === 'dark' ? 'light' : 'dark';
      try { window.name = THEME_NAME + next; } catch (e) { /* this load only */ }
      applyTheme(next);
    });
  }

  // --- the data: one place says where the page reads ---
  const Q = new URLSearchParams(location.search);
  const MODE = Q.get('api') === 'v1' ? 'v1' : 'fixture';
  async function getJson(url) {
    const r = await fetch(url);
    if (!r.ok) return null;
    try { return await r.json(); } catch (e) { return null; }
  }
  const fetchList = () => getJson(MODE === 'v1' ? '/v1/workflows' : 'fixtures/runs.json');
  const fetchRun = (run) => getJson(MODE === 'v1'
    ? '/v1/workflows/' + encodeURIComponent(run)
    : 'fixtures/api/' + encodeURIComponent(run) + '.json');
  // The fixture names a step by its index in the run document; the API names it by the step key.
  function fetchStep(run, index, key, start, end) {
    const q = start == null ? '' : '?start=' + start + (end == null ? '' : '&end=' + end);
    return getJson(MODE === 'v1'
      ? '/v1/workflows/' + encodeURIComponent(run) + '/steps/' + encodeURIComponent(key) + q
      : 'fixtures/api/' + encodeURIComponent(run) + '/step-' + index + '.json');
  }
  let NOW = Date.now();
  async function clockStart() {
    if (MODE === 'fixture') {
      const m = await getJson('fixtures/meta.json');
      if (m && m.now_ms) NOW = m.now_ms;
    }
    return NOW;
  }
  function verdict(label) {
    const de = document.documentElement;
    const over = de.scrollWidth > window.innerWidth || document.body.scrollWidth > window.innerWidth;
    document.title = (over ? 'OVERFLOW ' : 'no-overflow ') + label +
      ' (' + window.innerWidth + 'px, doc ' + de.scrollWidth + ')';
  }
  window.__rendered = false;
  function rendered() {
    verdict(document.body.dataset.page || 'page');
    window.__rendered = true;
  }

  // ============================================================================
  // The runs list
  // ============================================================================

  function triggerWords(t) {
    if (!t || t.kind === 'unknown') return '—';
    if (t.kind === 'cli' && t.command) return t.command;
    if (t.kind === 'session' && t.session) return 'session ' + t.session;
    return t.command || t.session || '—';
  }

  function runsRow(r) {
    const stopped = r.stopped_on;
    let stop = '';
    let stopClass = 'c-stop empty';
    if (stopped) {
      stopClass = 'c-stop';
      stop = '<div class="stopcell">' + mark(stopped.state, SSTATE[stopped.state], stopped.state) +
        midkey(stopped.key) + '</div>';
    } else if (r.why) {
      stopClass = 'c-stop';
      stop = '<div class="stopcell why" title="' + esc(r.why) + '">' + esc(r.why) + '</div>';
    }
    const trig = triggerWords(r.trigger);
    const started = startShort(r.started_ms, NOW);
    return '<tr class="res' + (r.state === 'unreadable' ? ' unreadable' : '') +
      '" title="' + esc(r.run) + '">' +
      '<td class="c-st">' + mark(r.state) + '</td>' +
      '<td class="c-wf"><a href="run.html?run=' + encodeURIComponent(r.run) + '" title="' +
        esc(r.run) + '">' + esc(r.workflow) + '</a>' +
        (started ? '<span class="t" title="' + esc(stamp(r.started_ms)) + '">' + esc(started) +
          '</span>' : '') + '</td>' +
      '<td class="c-trig' + (trig === '—' ? ' empty' : '') + '" title="' + esc(trig) + '">' +
        (trig === '—' ? '<span class="dim">—</span>' : '<span class="trigcell">' + esc(trig) +
          '</span>') + '</td>' +
      '<td class="num c-took">' + (r.took_ms == null ? '—' : dur(r.took_ms)) + '</td>' +
      '<td class="' + stopClass + '">' + stop + '</td></tr>';
  }

  async function runsPage() {
    const box = document.getElementById('box');
    const list = document.getElementById('rows');
    const summary = document.getElementById('summary');
    const more = document.getElementById('more');
    const data = await fetchList();
    if (!data || !Array.isArray(data.runs)) {
      summary.textContent = MODE === 'v1'
        ? 'GET /v1/workflows did not answer; the bridge may be down.'
        : 'fixtures/runs.json did not load; run tests/web/make-workflow-fixture.mjs.';
      rendered();
      return;
    }
    const runs = data.runs.slice().sort((a, b) =>
      (b.started_ms || 0) - (a.started_ms || 0) || String(b.run).localeCompare(String(a.run)));
    box.textContent = data.box || '—';
    const LIMIT = 20;
    let shown = 0;
    const draw = (upTo) => {
      let h = '';
      for (let i = shown; i < Math.min(upTo, runs.length); i++) h += runsRow(runs[i]);
      list.insertAdjacentHTML('beforeend', h);
      shown = Math.min(upTo, runs.length);
      more.innerHTML = runs.length > shown
        ? '<button class="btn" id="show-more" type="button">Show ' + (runs.length - shown) + ' more</button>'
        : '';
      const btn = document.getElementById('show-more');
      if (btn) btn.addEventListener('click', () => draw(shown + LIMIT));
    };
    if (!runs.length) {
      list.insertAdjacentHTML('beforeend',
        '<tr class="emptyrow"><td colspan="5" class="dim" style="padding:14px 10px">' +
        'no runs on this box yet · <span class="mono">letibot workflow run &lt;name&gt;</span> starts one</td></tr>');
    } else {
      draw(LIMIT);
    }
    const bad = runs.filter((r) => ['failed', 'interrupted', 'stopped', 'unreadable'].includes(r.state)).length;
    const going = runs.filter((r) => r.state === 'running').length;
    summary.textContent = 'newest first · ' + runs.length + ' run' + (runs.length === 1 ? '' : 's') +
      (going ? ' · ' + going + ' running' : '') +
      (bad ? ' · ' + bad + ' need a look' : '');
    rendered();
  }

  // ============================================================================
  // The run page: the DAG, then the one evidence panel
  // ============================================================================

  // Layers: a node sits one column to the right of everything it was asked after. The edges
  // the document carries are the same `after` lists, so the picture and the words agree.
  function layersOf(nodes) {
    const byKey = new Map(nodes.map((n) => [n.key, n]));
    const layer = new Map();
    const visit = (key, seen) => {
      if (layer.has(key)) return layer.get(key);
      if (seen.has(key)) return 0;
      seen.add(key);
      const n = byKey.get(key);
      if (!n) return 0;
      let l = 0;
      for (const a of n.after || []) if (byKey.has(a)) l = Math.max(l, visit(a, seen) + 1);
      layer.set(key, l);
      return l;
    };
    for (const n of nodes) visit(n.key, new Set());
    return layer;
  }

  function nodeMeta(n) {
    const parts = [n.kind];
    if (n.model) parts.push(n.model);
    if (n.tone === 'bad' && (n.error || n.last_line)) {
      parts.push(ERROR_WORD[n.error] || n.error || n.last_line);
    } else if (n.took_ms != null) parts.push(dur(n.took_ms));
    else if (n.state === 'running' && n.started_ms != null) parts.push(dur(Math.max(0, NOW - n.started_ms)));
    return parts.join(' · ');
  }

  // The graph is fitted to its frame: the cards narrow until the columns fit, and when even the
  // narrowest will not, the graph is the stack it already is in words (`after`), so a column is
  // never hidden and the page never scrolls sideways. True when it stacked.
  function fitDag(dag, frame) {
    const cols = dag.querySelectorAll('.col').length;
    dag.classList.remove('stacked');
    frame.classList.remove('stacked');
    if (!cols) return false;
    const pad = window.innerWidth <= 660 ? 10 : 12;
    const avail = frame.clientWidth - 2 * pad;
    const roomy = window.innerWidth <= 900 ? { w: 196, gap: 18 } : { w: 216, gap: 30 };
    const MINW = 170;
    let gap = cols > 1 ? roomy.gap : 0;
    let w = Math.floor((avail - gap * (cols - 1)) / cols);
    if (w > roomy.w) w = roomy.w;
    if (w < MINW && cols > 1) {
      gap = 12;
      w = Math.floor((avail - gap * (cols - 1)) / cols);
      if (w > roomy.w) w = roomy.w;
    }
    if (w < MINW) {
      dag.classList.add('stacked');
      frame.classList.add('stacked');
      dag.style.removeProperty('--nodew');
      dag.style.gap = '';
      return true;
    }
    dag.style.setProperty('--nodew', w + 'px');
    dag.style.gap = gap + 'px';
    return false;
  }

  function drawEdges(dag, edges, els) {
    let svg = dag.querySelector('svg.edges');
    if (!svg) {
      svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      svg.setAttribute('class', 'edges');
      dag.prepend(svg);
    }
    const box = dag.getBoundingClientRect();
    const w = dag.scrollWidth, h = dag.scrollHeight;
    svg.setAttribute('width', w);
    svg.setAttribute('height', h);
    svg.setAttribute('viewBox', '0 0 ' + w + ' ' + h);
    const at = (key) => {
      const el = els.get(key);
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return { x: r.left - box.left, y: r.top - box.top, w: r.width, h: r.height };
    };
    let d = '';
    for (const e of edges || []) {
      const a = at(e.from), b = at(e.to);
      if (!a || !b) continue;
      const x1 = a.x + a.w, y1 = a.y + a.h / 2, x2 = b.x, y2 = b.y + b.h / 2;
      const dx = Math.max(18, (x2 - x1) / 2);
      d += 'M' + x1.toFixed(1) + ',' + y1.toFixed(1) +
        ' C' + (x1 + dx).toFixed(1) + ',' + y1.toFixed(1) + ' ' +
        (x2 - dx).toFixed(1) + ',' + y2.toFixed(1) + ' ' + x2.toFixed(1) + ',' + y2.toFixed(1) + ' ';
    }
    svg.innerHTML = d ? '<path d="' + d + '"/>' : '';
  }

  function renderDag(dag, doc, selectedKey, onSelect) {
    const nodes = doc.nodes || [];
    const layer = layersOf(nodes);
    const max = nodes.reduce((m, n) => Math.max(m, layer.get(n.key) || 0), 0);
    const cols = [];
    for (let i = 0; i <= max; i++) cols.push([]);
    for (const n of nodes) cols[layer.get(n.key) || 0].push(n);
    const els = new Map();
    dag.innerHTML = '';
    for (const col of cols) {
      const el = document.createElement('div');
      el.className = 'col';
      for (const n of col) {
        const b = document.createElement('button');
        b.type = 'button';
        b.className = 'node t-' + (n.tone || 'idle');
        b.dataset.key = n.key;
        b.setAttribute('aria-current', n.key === selectedKey ? 'true' : 'false');
        b.title = n.key + (n.why ? ' — ' + n.why : '');
        b.innerHTML =
          '<span class="st">' + mark(n.state, n.tone) + '</span>' +
          midkey(n.label || n.key, 'nm') +
          '<span class="meta">' + esc(nodeMeta(n)) + '</span>' +
          (n.after && n.after.length
            ? '<span class="after">after ' + esc(n.after.join(', ')) + '</span>' : '');
        b.addEventListener('click', () => onSelect(n.key));
        el.appendChild(b);
        els.set(n.key, b);
      }
      dag.appendChild(el);
    }
    if (!nodes.length) {
      dag.innerHTML = '<span class="lonely">this run asked for no steps</span>';
    }
    return els;
  }

  // --- the evidence panel: ONE component, drawn from a node of the run document and, when the
  // step route has answered, from the step document that adds its byte windows. ---

  function kv(pairs) {
    return '<dl class="kv">' + pairs.map(([k, v]) =>
      '<dt>' + esc(k) + '</dt><dd>' + v + '</dd>').join('') + '</dl>';
  }

  // The byte range a window covers, in the file's own bytes: short files in rounded units, big
  // ones exactly, so the last 8 KB of a 2.4 MB stdout does not read "2.4 MB to 2.4 MB".
  function span(from, to, total) {
    if (total >= 1048576) return 'bytes ' + num(from) + ' to ' + num(to) + ' of ' + num(total);
    return fmtBytes(from) + ' to ' + fmtBytes(to) + ' of ' + fmtBytes(total);
  }

  // One stream of the step's logs. A file that fits its window is shown whole; a bigger one opens
  // at the latest window (the node's tail) and Start / End move it, with the range always up.
  function logStream(label, win, file) {
    if (!win && !file) return '<div class="missing">' + esc(label) + ': no file</div>';
    const bytes = win ? win.bytes : file.bytes;
    if (!bytes) return '<div class="missing">' + esc(label) + ' · empty</div>';
    const whole = win && !win.more && win.start === 0 && win.end === bytes;
    if (whole) {
      return '<div class="winline"><span>' + esc(label) + ' · ' + span(0, bytes, bytes) + '</span></div>' +
        '<pre class="log">' + esc(win.text || '') + '</pre>';
    }
    const tail = Math.min(bytes, 8192);
    const atEnd = WIN[label] !== 'start';
    const from = atEnd ? bytes - tail : (win ? win.start : 0);
    const to = atEnd ? bytes : (win ? win.end : tail);
    const text = atEnd ? ((file && file.tail) || '') : ((win && win.text) || '');
    const left = !atEnd && win ? Math.max(0, bytes - win.end) : 0;
    const seg = (k, word, on) => '<button class="btn seg" type="button" data-wto="' + label +
      '" data-to="' + k + '" aria-pressed="' + (on ? 'true' : 'false') + '">' + word + '</button>';
    return '<div class="winline"><span>' + esc(label) + ' · ' + span(from, to, bytes) +
      (left ? ' · ' + esc(fmtBytes(left)) + ' more' : '') + '</span>' +
      '<span class="winctl">' + seg('start', 'Start', !atEnd) + seg('end', 'End', atEnd) + '</span></div>' +
      '<pre class="log">' + esc(text) + '</pre>';
  }

  function fileTail(label, f) {
    if (!f) return '<div class="missing">' + esc(label) + ': no file</div>';
    if (!f.tail) return '<div class="missing">' + esc(label) + ' · ' + fmtBytes(f.bytes) + ' · empty</div>';
    return '<details class="req"><summary>' + esc(label) + ' · ' + fmtBytes(f.bytes) +
      ' · last ' + fmtBytes(f.tail.length) + '</summary><pre class="log">' + esc(f.tail) + '</pre></details>';
  }

  function answerText(answer) {
    if (answer == null) return '';
    if (typeof answer === 'string') return answer;
    try { return JSON.stringify(answer, null, 1); } catch (e) { return String(answer); }
  }

  function jsonBytes(s) {
    try { return new TextEncoder().encode(s).length; } catch (e) { return s.length; }
  }

  // A session's answer: the verdict first, then the reason in prose that wraps (cut at six lines
  // until "Show full answer"), with the raw JSON folded under both. Anything else is its JSON.
  function answerBlock(answer) {
    if (answer == null) return '';
    const raw = answerText(answer);
    if (typeof answer === 'string') return '<pre class="log">' + esc(answer) + '</pre>';
    const named = answer && typeof answer === 'object' && !Array.isArray(answer) &&
      (typeof answer.verdict === 'string' || typeof answer.reason === 'string');
    let h = '';
    if (named) {
      const reason = typeof answer.reason === 'string' ? answer.reason : '';
      h += '<div class="ans"><div class="verdicts"><span class="lab">verdict</span>' +
        '<b class="v">' + esc(typeof answer.verdict === 'string' ? answer.verdict : '—') + '</b></div>';
      if (reason) {
        h += '<div class="reasonwrap' + (ANS_OPEN ? ' open' : '') + '">' + esc(reason) + '</div>' +
          '<button class="btn ans-more" type="button" hidden>Show full answer</button>';
      }
      h += '<details class="req"><summary>raw JSON · ' + fmtBytes(jsonBytes(raw)) + '</summary>' +
        '<pre class="json">' + esc(raw) + '</pre></details></div>';
      return h;
    }
    return '<pre class="json">' + esc(raw) + '</pre>';
  }

  let WIN = { stdout: 'end', stderr: 'end' };
  let ANS_OPEN = false;
  let ANS_LONG = false;

  function renderEvidence(panel, node, step) {
    const ev = node.evidence || {};
    const req = ev.request || {};
    const stateWord = node.state;
    const took = node.took_ms != null ? dur(node.took_ms)
      : (node.state === 'running' && node.started_ms != null ? dur(Math.max(0, NOW - node.started_ms)) : '—');
    const head =
      '<div class="hd">' + pill(stateWord, stateWord) +
      '<span class="nm">' + esc(node.label || node.key) + '</span>' +
      (node.label && node.label !== node.key
        ? '<span class="key dim" title="' + esc(node.key) + '">' + esc(node.key) + '</span>' : '') +
      '<span class="dim">' + esc(node.kind) + (node.model ? ' · ' + esc(node.model) : '') + '</span>' +
      '<span class="hd-facts dim">attempt ' + esc(ev.attempt || node.attempts || 1) +
        ' · took ' + esc(took) + '</span></div>';

    let body = '';

    // The result first: a step that went wrong is why the page was opened, so the host's own word
    // for it and its account sit on the first screen, above the request that led to it.
    body += '<h3>Result</h3>';
    if (ev.exit != null) {
      const cls = ev.exit === 0 ? 'exit-good' : 'exit-bad';
      body += '<div class="figs"><span>exit <b class="' + cls + '">' + esc(ev.exit) + '</b></span>' +
        (ev.truncated ? '<span class="dim">its output was cut at the host\'s cap</span>' : '') + '</div>';
    } else if (ev.answer != null) {
      body += answerBlock(ev.answer);
      if (ev.answer_truncated) {
        body += '<div class="missing">the answer was cut at 64 KB; the whole one is in the answer file</div>';
      }
    } else if (node.state === 'failed') {
      body += '<div class="result"><span class="word">' +
        esc(ERROR_WORD[node.error] || node.error || 'failed') + '</span>' +
        (node.why ? '<span class="why">' + esc(node.why) + '</span>' : '') + '</div>';
    } else if (node.state === 'running') {
      body += '<div class="missing">no answer yet</div>';
    } else if (node.state === 'queued') {
      body += '<div class="missing">not asked yet</div>';
    } else {
      body += '<div class="missing">no outcome recorded</div>';
    }

    // What it was asked: the command as run, or the session's prompt and shape.
    body += '<h3>Asked</h3>';
    if (req.kind === 'command') {
      body += '<pre class="log">$ ' + esc(req.command || (req.argv || []).join(' ')) + '</pre>';
      body += kv([
        ['cwd', esc(req.cwd || '—')],
        ['deadline', req.deadline_s != null ? esc(req.deadline_s + ' s') : '—'],
        ['idempotent', req.idempotent ? 'yes' : 'no'],
      ]);
    } else {
      body += kv([
        ['model', esc(req.model || node.model || '—')],
        ['cwd', esc(req.cwd || '—')],
        ['deadline', req.deadline_s != null ? esc(req.deadline_s + ' s') : '—'],
      ]);
      if (req.prompt != null) {
        body += '<details class="req"><summary>prompt · ' + esc(String(req.prompt).length) +
          ' characters</summary><pre class="log">' + esc(req.prompt) + '</pre></details>';
      }
      if (req.schema != null) {
        body += '<details class="req"><summary>schema</summary><pre class="json">' +
          esc(answerText(req.schema)) + '</pre></details>';
      }
    }

    // Timings: the step's own, from the journal's clock.
    body += '<h3>Timings</h3>' + kv([
      ['started', node.started_ms != null ? esc(stamp(node.started_ms)) : '—'],
      ['ended', node.ended_ms != null ? esc(stamp(node.ended_ms)) : '—'],
      ['took', esc(took)],
      ['attempts', esc(node.attempts || 0)],
    ]);

    // The numbers a session left behind.
    const s = ev.session;
    if (s) {
      const figs = [];
      if (s.rounds != null) figs.push('<span>rounds <b>' + esc(num(s.rounds)) + '</b></span>');
      if (s.tool_calls != null) figs.push('<span>tool calls <b>' + esc(num(s.tool_calls)) + '</b></span>');
      if (s.model_calls != null) figs.push('<span>model calls <b>' + esc(num(s.model_calls)) + '</b></span>');
      if (s.prompt_tokens != null) figs.push('<span>in <b>' + esc(num(s.prompt_tokens)) + '</b></span>');
      if (s.cached_tokens != null) figs.push('<span>cached <b>' + esc(num(s.cached_tokens)) + '</b></span>');
      if (s.output_tokens != null) figs.push('<span>out <b>' + esc(num(s.output_tokens)) + '</b></span>');
      if (s.wall_ms != null) figs.push('<span>wall <b>' + esc(dur(s.wall_ms)) + '</b></span>');
      if (figs.length) body += '<h3>Session</h3><div class="figs">' + figs.join('') + '</div>';
    }

    // Logs: the windows the step route answered and the tail the node carries. A file bigger than
    // its window opens at the latest one; Start and End move it and the byte range stays up.
    body += '<h3>Logs</h3>';
    if (step && step.logs) {
      body += logStream('stdout', step.logs.stdout, ev.files && ev.files.stdout);
      body += logStream('stderr', step.logs.stderr, ev.files && ev.files.stderr);
      if (step.logs.answer && step.logs.answer.bytes > 0 && ev.answer == null) {
        body += logStream('answer', step.logs.answer, ev.files && ev.files.answer);
      }
    } else {
      body += fileTail('stdout', ev.files && ev.files.stdout);
      body += fileTail('stderr', ev.files && ev.files.stderr);
      if (ev.files && ev.files.answer) body += fileTail('answer', ev.files.answer);
    }

    // The files the step left, relative to the run's folder: the link to what is on disk.
    const files = ev.files || {};
    const names = ['stdout', 'stderr', 'answer', 'summary', 'result', 'spec'];
    const present = names.filter((k) => files[k]);
    if (present.length || files.dir) {
      body += '<h3>Files</h3>';
      if (files.dir) body += '<div class="path">' + esc(files.dir) + '</div>';
      body += '<div class="files">' + present.map((k) =>
        '<div class="f"><span class="nm">' + esc(files[k].name) + '</span>' +
        '<span class="sz">' + fmtBytes(files[k].bytes) + '</span></div>').join('') + '</div>';
    }

    panel.innerHTML = head + '<div class="body">' + body + '</div>';
    wirePanel(panel, () => renderEvidence(panel, node, step));
  }

  // The panel's controls, wired after every render: Start / End move a stream's window and redraw
  // the panel, "Show full answer" unclamps the reason, and the button stays hidden where the
  // six lines already hold the whole answer.
  function wirePanel(panel, redraw) {
    panel.querySelectorAll('[data-wto]').forEach((btn) => btn.addEventListener('click', () => {
      WIN[btn.dataset.wto] = btn.dataset.to;
      redraw();
    }));
    const wrap = panel.querySelector('.reasonwrap');
    const more = panel.querySelector('.ans-more');
    if (more) {
      more.addEventListener('click', () => {
        ANS_OPEN = !ANS_OPEN;
        if (wrap) wrap.classList.toggle('open', ANS_OPEN);
        more.textContent = ANS_OPEN ? 'Show less' : 'Show full answer';
      });
    }
    if (wrap && more) {
      if (!ANS_OPEN) ANS_LONG = wrap.scrollHeight > wrap.clientHeight + 2;
      if (ANS_LONG) {
        more.hidden = false;
        more.textContent = ANS_OPEN ? 'Show less' : 'Show full answer';
      }
    }
  }

  async function runPage() {
    const wfEl = document.getElementById('wf');
    const stateEl = document.getElementById('state');
    const headEl = document.getElementById('head');
    const frameEl = document.getElementById('dagwrap');
    const dagEl = document.getElementById('dag');
    const panel = document.getElementById('ev');
    const runId = Q.get('run');
    if (!runId) {
      wfEl.textContent = 'no run named';
      document.getElementById('dagwrap').hidden = true;
      headEl.innerHTML = '<div class="kv"><dd>This page needs a run: <a href="runs.html">the runs list</a> ' +
        'links each one as <span class="mono">run.html?run=&lt;id&gt;</span>.</dd></div>';
      rendered();
      return;
    }
    const doc = await fetchRun(runId);
    if (!doc || !doc.run) {
      wfEl.textContent = 'no run named ' + runId;
      document.getElementById('dagwrap').hidden = true;
      headEl.innerHTML = '<div class="kv"><dd>No run <span class="mono">' + esc(runId) +
        '</span> on this box · <a href="runs.html">the runs list</a></dd></div>';
      rendered();
      return;
    }
    document.title = doc.workflow + ' · ' + doc.run;
    wfEl.textContent = doc.workflow;
    // The host's `why` tells a reader at the CLI to resume the run; the page offers no such act,
    // so an interrupted run says only what is true of it here: the runner is gone, nothing answered.
    const why = doc.state === 'interrupted' ? 'Runner gone · no result recorded' : doc.why;
    stateEl.innerHTML = pill(doc.state) +
      (why ? ' <span class="dim" style="font-size:12.5px">' + esc(why) + '</span>' : '');

    // --- header: what the run is about, when it started, how far it is, the plumbing folded ---
    const args = doc.args || [];
    const repoAt = args.indexOf('--repo');
    const subject = repoAt >= 0 && args[repoAt + 1]
      ? args[repoAt + 1] : (doc.folder ? doc.folder.replace(/\/+$/, '').split('/').pop() : '—');
    const took = doc.state === 'running' ? Math.max(0, NOW - doc.started_ms) : doc.took_ms;
    const stopped = doc.stopped_on;
    const grant = doc.grant;
    const grantLine = grant
      ? 'may run ' + (grant.exec && grant.exec.length ? grant.exec.join(', ') : 'nothing') +
        ' · may ask ' + (grant.session === null ? 'no session'
          : (grant.session.length ? grant.session.join(', ') : 'the box\'s default model'))
      : 'no grant readable';
    const result = doc.result;
    const headRows = [
      ['subject', esc(subject)],
      ['started', '<time title="' + esc(stamp(doc.started_ms)) + '">' + esc(when(doc.started_ms, NOW)) +
        '</time> · on ' + esc(doc.box || '—')],
      ['took', esc(took != null ? dur(took) : '—')],
    ];
    if (stopped || why) {
      headRows.push([stopped && stopped.state === 'running' ? 'waiting on' : 'stopped on', stopped
        ? mark(stopped.state, SSTATE[stopped.state], stopped.state) + ' <span class="key">' + esc(stopped.key) + '</span>' +
          (stopped.words ? ' <span class="dim">' + esc(stopped.words) + '</span>' : '')
        : esc(why)]);
    }
    headEl.innerHTML =
      kv(headRows) +
      '<div class="counts">' +
        bar([['b', doc.failed], ['h', doc.running], ['f', doc.done]], doc.steps) +
        '<span><b>' + esc(doc.steps) + '</b> <span class="dim">steps</span></span>' +
        '<span><b>' + esc(doc.done) + '</b> <span class="dim">done</span></span>' +
        (doc.running ? '<span class="state" data-state="live">' + icon('live') + '<b>' + esc(doc.running) +
          '</b> running</span>' : '') +
        (doc.queued ? '<span><b>' + esc(doc.queued) + '</b> <span class="dim">queued</span></span>' : '') +
        (doc.failed ? '<span class="state" data-state="bad">' + icon('bad') + '<b>' + esc(doc.failed) +
          '</b> failed</span>' : '') +
        (doc.steps ? '' : '<span class="dim">no steps</span>') +
      '</div>' +
      '<details class="fold"><summary>details — the run id, what it does, where it lives, what it was granted</summary>' +
        kv([
          ['run', '<span class="mono">' + esc(doc.run) + '</span>'],
          ['does', esc(doc.purpose || '—')],
          ['folder', '<span class="path">' + esc(doc.folder || '—') + '</span>'],
          ['trigger', esc(triggerWords(doc.trigger))],
          ['args', '<span class="mono" style="font-size:12px">' + esc(args.join(' ') || '—') + '</span>'],
          ['grant', esc(grantLine)],
          ['driver', '<span class="mono">pid ' + esc(doc.driver && doc.driver.pid ? doc.driver.pid : '—') +
            '</span> <span class="dim">· ' + (doc.driver && doc.driver.alive ? 'alive' : 'gone') + '</span>'],
          ['files', '<span class="path">' + esc(doc.files && doc.files.dir ? doc.files.dir : '—') + '</span>'],
          ['module', '<span class="mono" style="font-size:12px">' + esc((doc.module_sha256 || '—').slice(0, 12)) + '</span>'],
          ['manifest', '<span class="mono" style="font-size:12px">' + esc((doc.manifest_sha256 || '—').slice(0, 12)) + '</span>'],
        ]) +
        (result != null
          ? '<details class="req"><summary>result · what the run wrote back</summary><pre class="json">' +
            esc(answerText(result)) + '</pre></details>'
          : '') +
      '</details>';

    // --- the DAG and the one evidence panel ---
    const nodes = doc.nodes || [];
    const byKey = new Map(nodes.map((n, i) => [n.key, { n, i }]));
    const wanted = Q.get('step') || (stopped && stopped.key) || (nodes[0] && nodes[0].key);
    let selected = byKey.has(wanted) ? wanted : (nodes[0] && nodes[0].key);
    const stepCache = new Map();

    async function select(key, push) {
      selected = key;
      const entry = byKey.get(key);
      if (!entry) return;
      WIN = { stdout: 'end', stderr: 'end' };
      ANS_OPEN = false;
      ANS_LONG = false;
      dagEl.querySelectorAll('.node').forEach((el) =>
        el.setAttribute('aria-current', el.dataset.key === key ? 'true' : 'false'));
      if (push) {
        const u = new URL(location.href);
        u.searchParams.set('run', runId);
        u.searchParams.set('step', key);
        history.replaceState(null, '', u);
      }
      panel.hidden = false;
      renderEvidence(panel, entry.n, stepCache.get(key) || null);
      if (!stepCache.has(key)) {
        const step = await fetchStep(runId, entry.i, key);
        if (step) stepCache.set(key, step);
        if (selected === key) renderEvidence(panel, entry.n, stepCache.get(key) || null);
      }
    }

    const els = renderDag(dagEl, doc, selected, (key) => select(key, true));
    if (selected) select(selected, false);
    // The cards are fitted to the frame, or the graph is stacked; the edges are drawn to whatever
    // the cards came out as, and again whenever the window changes the fit.
    const redraw = () => {
      if (!fitDag(dagEl, frameEl)) drawEdges(dagEl, doc.edges, els);
    };
    redraw();
    window.addEventListener('resize', redraw);

    rendered();
  }

  // --- the one entry ---
  themeStart();
  clockStart().then(() => {
    if (document.body.dataset.page === 'runs') runsPage();
    else runPage();
  });
})();
