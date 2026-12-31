// The diff card, one renderer for every page: the token sheet and the changes view draw the same
// card from the same shape `GET /v1/repos/{repo}/changes` answers.
//
//   <link rel="stylesheet" href="tokens.css"> + diffcard.css
//   <script src="diffcard.js"></script>
//   LetibotDiff.renderInto(container, files); LetibotDiff.watchFade(document);
//
// A file is `{path, kind, old_path, added, deleted, binary, folded, truncated, hunks}`, and a hunk
// is `{old_start, old_lines, new_start, new_lines, heading, lines:[{op, old, new, text}]}` with
// `op` one of `context`, `add`, `del`, `nonl`. A fixture may spell `op` as `kind` and
// `new_lines` as `new_count`; both are read.

(function () {
  const KEYWORDS = new Set(['let', 'fn', 'mut', 'pub', 'const', 'use', 'if', 'else', 'match', 'return',
    'impl', 'struct', 'enum', 'true', 'false', 'exec', 'set', 'str', 'self', 'as']);
  const TOKEN = /(\/\/.*$|"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|\b\d[\d_]*\b|\b[A-Z][A-Za-z0-9_]*\b|\b[a-z_][A-Za-z0-9_]*\b)/g;

  function span(cls, text) {
    const e = document.createElement('span');
    if (cls) e.className = cls;
    e.textContent = text;
    return e.outerHTML;
  }

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  // Rust-ish tokens, enough to colour a line; a diff card is not a parser.
  function tokens(text) {
    const out = [];
    let at = 0;
    let m;
    TOKEN.lastIndex = 0;
    while ((m = TOKEN.exec(text))) {
      if (m.index > at) out.push({ cls: '', text: text.slice(at, m.index) });
      const t = m[0];
      let cls = '';
      if (t.startsWith('//')) cls = 'comment';
      else if (t[0] === '"' || t[0] === "'") cls = 'string';
      else if (/^\d/.test(t)) cls = 'number';
      else if (KEYWORDS.has(t)) cls = 'keyword';
      else if (/^[A-Z]/.test(t)) cls = 'type-name';
      out.push({ cls, text: t });
      at = m.index + t.length;
    }
    if (at < text.length) out.push({ cls: '', text: text.slice(at) });
    return out;
  }

  function commonEnds(a, b) {
    let p = 0;
    while (p < a.length && p < b.length && a[p] === b[p]) p++;
    let s = 0;
    while (s < a.length - p && s < b.length - p && a[a.length - 1 - s] === b[b.length - 1 - s]) s++;
    return [p, s];
  }

  // Mark the changed part of a del/add pair on both sides, and nothing when most of the line moved.
  // A pair that differs only in whitespace is marked as whitespace: both sides, leading and
  // trailing, so a whitespace-only change reads as one.
  function pairMarks(lines) {
    const marks = new Map();
    const wsLines = new Set();
    const mark = (line, from, to, cls) => {
      if (to > from) marks.set(line, { from, to, cls });
    };
    let i = 0;
    while (i < lines.length) {
      if (lines[i].op !== 'del') { i++; continue; }
      const dels = [];
      while (i < lines.length && lines[i].op === 'del') dels.push(lines[i++]);
      const adds = [];
      while (i < lines.length && lines[i].op === 'add') adds.push(lines[i++]);
      if (!adds.length) continue;
      const pairs = [];
      if (dels.length === adds.length) {
        dels.forEach((d, k) => pairs.push([d, adds[k]]));
      } else {
        const used = new Set();
        for (const d of dels) {
          let best = -1;
          let score = 0.6;
          adds.forEach((a, k) => {
            if (used.has(k)) return;
            const [p, s] = commonEnds(d.text, a.text);
            const sc = (p + s) / Math.max(d.text.length, a.text.length, 1);
            if (sc > score) { score = sc; best = k; }
          });
          if (best >= 0) { used.add(best); pairs.push([d, adds[best]]); }
        }
      }
      for (const [d, a] of pairs) {
        if (d.text !== a.text && d.text.replace(/\s+/g, '') === a.text.replace(/\s+/g, '')) {
          wsLines.add(d);
          wsLines.add(a);
          continue;
        }
        const [p, s] = commonEnds(d.text, a.text);
        if ((p + s) / Math.max(d.text.length, a.text.length, 1) < 0.5) continue;
        mark(d, p, d.text.length - s, 'w-del');
        mark(a, p, a.text.length - s, 'w-add');
      }
    }
    return { marks, wsLines };
  }

  // Split a line into coloured pieces, cutting at the mark's edges so the mark wraps whole tokens.
  function pieces(text, m) {
    const out = [];
    let at = 0;
    for (const s of tokens(text)) {
      const a = at;
      const b = at + s.text.length;
      at = b;
      const bounds = [a];
      if (m) for (const x of [m.from, m.to]) if (x > a && x < b) bounds.push(x);
      bounds.push(b);
      bounds.sort((x, y) => x - y);
      for (let k = 0; k + 1 < bounds.length; k++) {
        const lo = bounds[k];
        const hi = bounds[k + 1];
        out.push({ cls: s.cls, text: text.slice(lo, hi), marked: !!m && lo >= m.from && hi <= m.to });
      }
    }
    return out;
  }

  function lineHtml(text, m) {
    const list = pieces(text, m);
    let html = '';
    let i = 0;
    while (i < list.length) {
      if (!list[i].marked) { html += span(list[i].cls, list[i].text); i++; continue; }
      const inner = [];
      while (i < list.length && list[i].marked) { inner.push(span(list[i].cls, list[i].text)); i++; }
      html += `<span class="${m.cls}">${inner.join('')}</span>`;
    }
    return html;
  }

  function trailing(text) {
    const m = /[ \t]+$/.exec(text);
    if (!m) return [text, ''];
    return [text.slice(0, m.index), m[0]];
  }

  /** One shape, whatever a fixture or the endpoint spelled. */
  function normalize(f) {
    const hunks = (f.hunks || []).map((h) => ({
      old_start: h.old_start,
      old_lines: h.old_lines ?? h.old_count ?? 0,
      new_start: h.new_start,
      new_lines: h.new_lines ?? h.new_count ?? 0,
      heading: h.heading || null,
      lines: (h.lines || []).map((l) => ({
        op: l.op || l.kind,
        old: l.old ?? null,
        new: l.new ?? null,
        text: l.text ?? '',
      })),
    }));
    return {
      path: f.path,
      kind: f.kind || 'modified',
      old_path: f.old_path || f.renamed_from || null,
      mode: f.mode || null,
      binary: !!f.binary,
      folded: f.folded || null,
      truncated: !!f.truncated,
      added: typeof f.added === 'number' ? f.added : null,
      deleted: typeof f.deleted === 'number' ? f.deleted : null,
      hunks,
    };
  }

  function hunkRow(h) {
    const row = el('div', 'hunk');
    // The hunk header carries the new side's number, the one the card's column shows.
    const at = h.new_lines > 0 ? h.new_start : h.old_start;
    row.append(el('span', 'lnum', `Line ${at}`));
    row.append(el('span', 'fn', h.heading || ''));
    return row;
  }

  function foldRow(hidden) {
    const row = el('div', 'fold-row');
    const button = el('button', '', `Show ${hidden} lines`);
    button.type = 'button';
    row.append(button, el('span', '', `${hidden} unchanged lines hidden`));
    return row;
  }

  function dots(ws) {
    return `<span class="ws">${[...ws].map((c) => (c === '\t' ? '\u2192' : '\u00b7')).join('')}</span>`;
  }

  /** A line's text as the card draws it: leading whitespace when the change is whitespace only,
   *  the colour roles, the word marks, and trailing whitespace. The one renderer for every view. */
  function lineText(line, m, wsLine) {
    let [code, ws] = trailing(line.text);
    // A whitespace-only line marks its leading whitespace too: that is the whole change.
    let lead = '';
    if (wsLine) {
      const at = /^[ \t]+/.exec(code);
      if (at) {
        lead = at[0];
        code = code.slice(lead.length);
      }
    }
    const shift = lead.length;
    const clipped = m && {
      cls: m.cls,
      from: Math.max(0, Math.min(m.from - shift, code.length)),
      to: Math.max(0, Math.min(m.to - shift, code.length)),
    };
    return (lead ? dots(lead) : '') + lineHtml(code, clipped) + (ws ? dots(ws) : '');
  }

  function lineRow(line, m, wsLine) {
    const row = el('div', `ln ${line.op}`);
    row.append(el('span', 'no', line.old === null ? '' : String(line.old)));
    row.append(el('span', 'nn', line.new === null ? '' : String(line.new)));
    row.append(el('span', 'sign', line.op === 'add' ? '+' : line.op === 'del' ? '-' : ''));
    const txt = el('span', 'txt');
    txt.innerHTML = lineText(line, m, wsLine);
    row.append(txt);
    return row;
  }

  function nonlRow() {
    const row = el('div', 'ln nonl-row');
    row.append(el('span', 'no', ''), el('span', 'nn', ''), el('span', 'sign', ''));
    row.append(el('span', 'txt', 'no newline at end of file'));
    return row;
  }

  function counted(f) {
    let add = 0;
    let del = 0;
    for (const h of f.hunks) for (const l of h.lines) { if (l.op === 'add') add++; else if (l.op === 'del') del++; }
    return { add, del };
  }

  /** One file's card. */
  function renderFile(raw) {
    const f = normalize(raw);
    const card = el('div', 'diff' + (f.kind === 'deleted' ? ' deleted' : ''));
    card.dataset.path = f.path;
    const head = el('div', 'head');
    // Only a file with rows to show has something to open: a binary and a rename with no edits
    // carry no button at all. A folded file has rows, so it opens like any other.
    const openable = !f.binary && f.hunks.length > 0;
    const fold = el('button', 'fold', '-');
    fold.type = 'button';
    fold.setAttribute('aria-expanded', 'true');
    fold.setAttribute('aria-label', 'fold this file');

    const cut = f.path.lastIndexOf('/');
    const path = el('div', 'path');
    path.title = f.path;
    const dirs = cut < 0 ? '' : middleDirs(f.path.slice(0, cut + 1));
    const name = cut < 0 ? f.path : f.path.slice(cut + 1);
    // The folders give way first and the file name is never cut: it wraps if it must. A long path
    // on a phone drops its folders but keeps `…/`, so the name never reads as a root file.
    if (dirs.length + name.length > 24) path.classList.add('long');
    path.append(el('span', 'dirs', dirs), el('span', 'dirs-short', dirs ? '\u2026/' : ''));
    path.append(el('b', '', name));

    let what = '';
    if (f.kind === 'new') what = f.mode && f.mode !== '100644' ? `new, mode ${f.mode.replace(/^100/, '')}` : 'new';
    else if (f.kind === 'deleted') what = 'deleted';
    else if (f.binary) what = 'binary';
    else if (f.kind === 'renamed' || f.kind === 'copied') {
      const name = f.old_path ? f.old_path.slice(f.old_path.lastIndexOf('/') + 1) : '';
      what = name ? `renamed from ${name}` : f.kind;
    }

    if (openable) head.append(fold);
    head.append(path);
    if (what) head.append(el('span', 'what', what));
    // A zero side is noise: a deletion shows its count alone, a rename with no edits shows none.
    const rows = counted(f);
    const add = f.added ?? rows.add;
    const del = f.deleted ?? rows.del;
    if (add || del) {
      const box = el('span', 'counts');
      if (add) box.append(el('span', 'p', `+${add}`));
      if (add && del) box.append(' ');
      if (del) box.append(el('span', 'm', `-${del}`));
      head.append(box);
    }
    card.append(head);

    const wrap = el('div', 'fade-wrap');
    const body = el('div', 'body scroller');
    wrap.append(body, el('div', 'fade'));
    card.append(wrap);

    if (f.binary) {
      card.append(el('div', 'none', 'binary file, no text to show'));
      return card;
    }
    if (!f.hunks.length) {
      card.append(el('div', 'none', f.kind === 'renamed' ? 'renamed, no changes to the content' : 'no lines to show'));
      return card;
    }

    let nextNew = null;
    f.hunks.forEach((h, hi) => {
      if (hi > 0 && nextNew !== null) {
        const gap = h.new_start - nextNew;
        if (gap > 0) body.append(foldRow(gap));
      }
      body.append(hunkRow(h));
      const { marks, wsLines } = pairMarks(h.lines);
      for (const line of h.lines) {
        if (line.op === 'nonl') { body.append(nonlRow()); continue; }
        body.append(lineRow(line, marks.get(line), wsLines.has(line)));
        if (line.new !== null) nextNew = line.new + 1;
      }
    });

    // A long file opens folded; the count is git's, so it matches the header. The note about rows
    // that did not fit belongs at the end of the rows, so it is only read once they are open.
    const drawn = body.querySelectorAll('.ln').length;
    if (f.truncated) {
      body.append(el('div', 'none', `showing ${drawn} of ${(f.added ?? 0) + (f.deleted ?? 0)} rows - the rest did not fit`));
    }
    // A file folded for a named reason (a lockfile, a bundle) and a file folded for its size are
    // the same state: closed, one line saying why, and a "+" that opens it.
    const why = f.folded
      ? `folded - ${f.folded}`
      : drawn > 40
        ? `folded - ${(f.added ?? 0) + (f.deleted ?? 0) || drawn} lines`
        : null;
    if (why) {
      const note = el('div', 'none fold-note', why);
      wrap.hidden = true;
      fold.textContent = '+';
      fold.setAttribute('aria-expanded', 'false');
      fold.setAttribute('aria-label', 'unfold this file');
      card.append(note);
      fold.addEventListener('click', () => {
        const open = wrap.hidden;
        wrap.hidden = !open;
        note.hidden = open;
        fold.textContent = open ? '-' : '+';
        fold.setAttribute('aria-expanded', String(open));
        fold.setAttribute('aria-label', open ? 'fold this file' : 'unfold this file');
      });
    }
    return card;
  }

  /** The folders of a path, cut in the middle; the file name is never touched. */
  function middleDirs(dirs, max = 22) {
    if (dirs.length <= max) return dirs;
    const keep = max - 1;
    const head = Math.ceil(keep / 2);
    const tail = keep - head;
    return dirs.slice(0, head) + '\u2026' + dirs.slice(dirs.length - tail);
  }

  /** Draw one card per file into `container`. */
  function renderInto(container, files) {
    for (const f of files || []) container.append(renderFile(f));
  }

  /** The fade is drawn only while there is more to the right, and gone at the end. */
  function watchFade(root) {
    for (const wrap of (root || document).querySelectorAll('.fade-wrap')) {
      const scroller = wrap.querySelector('.scroller');
      if (!scroller) continue;
      const update = () => wrap.toggleAttribute('data-more',
        scroller.scrollWidth - scroller.clientWidth - scroller.scrollLeft > 1);
      scroller.addEventListener('scroll', update, { passive: true });
      new ResizeObserver(update).observe(scroller);
      update();
    }
  }

  window.LetibotDiff = {
    renderFile,
    renderInto,
    watchFade,
    normalize,
    // The same row renderer every view uses: a line's text with its marks and its whitespace.
    lineText,
    pairMarks,
    foldRow,
    hunkRow,
  };
})();
