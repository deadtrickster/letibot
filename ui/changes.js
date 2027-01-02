// The Changes page: a branch read against its base, one commit or all of them, one file card per
// changed file. Every number and hunk comes from `GET /v1/repos/{repo}/changes` (the fixture is the
// same shape), so the page never invents a count.
//
// Addressable: `#all` and `#commit/<sha>`. Keys: n/p move commits, j/k move files.

(function () {
  const C = window.LETIBOT_CHANGES || { range: { commits: [], files: [], totals: {} }, commits: {}, commits_w: {}, whitespace: {} };
  const state = { sha: null, w: false, sbs: false, focus: 0, focused: false, touched: false };
  const $ = (id) => document.getElementById(id);
  // The widths `changes.css` stacks at and offers split view from: one pair, read by both.
  const narrow = () => window.matchMedia('(max-width: 1099px)').matches;
  const splitFits = () => !window.matchMedia('(max-width: 1279px)').matches;

  function el(tag, cls, text) {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  /** The range or the commit the address names, with or without whitespace. */
  function data() {
    if (!state.sha) return state.w ? C.whitespace : C.range;
    const table = state.w ? C.commits_w : C.commits;
    return table[state.sha] || C.range;
  }

  /** A branch reads as a story: oldest commit first, so Next walks forward in time. */
  function commitsInOrder() {
    return [...C.range.commits].reverse();
  }

  // The branch is a property of the view, not of a commit's own range: a commit is still on it.
  function branchOf() {
    return C.range.head.branch || C.range.head.ref || 'HEAD';
  }

  function counts(add, del) {
    const box = el('span', 'counts');
    if (add) box.append(el('span', 'p', `+${add}`));
    if (add && del) box.append(' ');
    if (del) box.append(el('span', 'm', `-${del}`));
    return box.childNodes.length ? box : null;
  }

  // A path that does not fit loses folders, never the file name; a name too long for the column
  // keeps its head and its extension. The whole path stays in the title either way.

  /** The folders of a path, cut; the file name is returned whole and wraps if it must. */
  function pathParts(path, maxDirs = 16) {
    const cut = path.lastIndexOf('/');
    const name = cut < 0 ? path : path.slice(cut + 1);
    const dirs = cut < 0 ? '' : path.slice(0, cut + 1);
    if (dirs.length <= maxDirs) return [dirs, name];
    const keep = maxDirs - 1;
    const head = Math.ceil(keep / 2);
    return [dirs.slice(0, head) + '…' + dirs.slice(dirs.length - (keep - head)), name];
  }

  function letterOf(kind) {
    return { new: 'A', deleted: 'D', renamed: 'R', copied: 'C', typechange: 'T' }[kind] || 'M';
  }

  // ---- the commit list ------------------------------------------------------
  function renderCommits() {
    const list = $('commit-list');
    list.replaceChildren();
    const all = el('li');
    const allLink = el('a', '');
    allLink.href = '#all';
    allLink.setAttribute('aria-current', String(!state.sha));
    const allRow = el('div', 'row');
    allRow.append(el('span', 'subject', 'All changes'));
    const total = state.w ? C.whitespace.totals : C.range.totals;
    const box = counts(total.added, total.deleted);
    if (box) allRow.append(box);
    allLink.append(allRow);
    allLink.append(el('div', 'meta', `${(state.w ? C.whitespace : C.range).files_total} ${(state.w ? C.whitespace : C.range).files_total === 1 ? 'file' : 'files'}`));
    all.append(allLink);
    list.append(all);

    for (const c of commitsInOrder()) {
      const li = el('li');
      const a = el('a', '');
      a.href = `#commit/${c.sha}`;
      a.setAttribute('aria-current', String(state.sha === c.sha));
      const row = el('div', 'row');
      row.append(el('span', 'subject', c.subject));
      const box = counts(c.added, c.deleted);
      if (box) row.append(box);
      a.append(row);
      const meta = el('div', 'meta');
      meta.append(el('span', 'sha', c.short));
      meta.append(el('span', '', c.author));
      meta.append(el('span', '', new Date(c.at * 1000).toISOString().slice(0, 10)));
      a.append(meta);
      li.append(a);
      list.append(li);
    }
  }

  // ---- the file list --------------------------------------------------------
  function renderFiles() {
    const list = $('file-list');
    list.replaceChildren();
    for (const f of data().files || []) {
      const li = el('li');
      const a = el('a', '');
      a.href = `#file/${encodeURIComponent(f.path)}`;
      const row = el('div', 'row');
      row.append(el('span', `letter ${f.kind}`, letterOf(f.kind)));
      const path = el('span', 'path');
      path.title = f.path;
      const [dirs, name] = pathParts(f.path);
      // A long path drops its folders on a phone; `…/` stays so the name does not read as a root
      // file, and the whole path stays in the title either way.
      if (dirs.length + name.length > 24) path.classList.add('long');
      path.append(el('span', 'dirs', dirs), el('span', 'dirs-short', dirs ? '…/' : ''), el('b', '', name));
      row.append(path);
      const box = counts(f.added, f.deleted);
      if (box) row.append(box);
      a.append(row);
      const note = f.folded ? `${f.folded}, folded` : f.binary ? 'binary' : '';
      if (note) a.append(el('div', 'meta', note));
      li.append(a);
      list.append(li);
    }
  }

  // ---- the range header -----------------------------------------------------
  function renderHead() {
    const d = data();
    const branch = branchOf();
    $('crumb-repo').textContent = d.repo || 'repo';
    $('crumb-what').textContent = state.sha ? `${branch} - ${state.sha.slice(0, 9)}` : branch;
    $('range-base').textContent = d.base.ref;
    // One commit's range ends at that commit, not at the branch: the counts beside it are its own.
    $('range-head-ref').textContent = state.sha ? d.head.sha.slice(0, 9) : branch;
    const picked = state.sha ? commitsInOrder().find((x) => x.sha === state.sha) : null;
    $('range-subject').textContent = picked ? picked.subject : '';
    // A single commit's base is its parent, which is the merge base too: one number, not two.
    $('range-merge').textContent = d.merge_base === d.base.sha ? '' : `merge base ${d.merge_base.slice(0, 9)}`;
    const box = $('range-counts');
    box.replaceChildren();
    box.append(el('span', '', `${d.files_total} ${d.files_total === 1 ? 'file' : 'files'}`));
    const c = counts(d.totals.added, d.totals.deleted);
    if (c) box.append(c);
    if (d.whitespace) box.append(el('span', '', 'whitespace ignored'));

    const commits = commitsInOrder();
    const at = state.sha ? commits.findIndex((x) => x.sha === state.sha) : -1;
    // The list is oldest first, so Previous walks back in time and Next forward.
    $('prev').disabled = at <= 0;
    $('next').disabled = at === commits.length - 1;
    $('prev').textContent = at > 0 ? `Previous commit (${commits[at - 1].short})` : 'Previous commit';
    $('next').textContent = at + 1 < commits.length ? `Next commit (${commits[at + 1].short})` : 'Next commit';
    $('sbs').setAttribute('aria-pressed', String(state.sbs));
    $('ws').setAttribute('aria-pressed', String(state.w));

    // On a phone each list is one line: the selection, and how many files there are.
    $('commits-note').textContent = state.sha
      ? (commits.find((x) => x.sha === state.sha) || {}).subject || ''
      : 'All changes';
    const total = counts(d.totals.added, d.totals.deleted);
    $('files-note').textContent = `${d.files_total} ${d.files_total === 1 ? 'file' : 'files'}${
      total ? ' ' + total.textContent : ''
    }`;
  }

  // ---- side by side ---------------------------------------------------------
  function sbsRows(lines) {
    const rows = [];
    let i = 0;
    while (i < lines.length) {
      const l = lines[i];
      if (l.op === 'context') {
        rows.push({ left: { line: l, no: l.old }, right: { line: l, no: l.new } });
        i++;
        continue;
      }
      if (l.op === 'nonl') {
        rows.push({ left: { note: 'no newline at end of file' }, right: null });
        i++;
        continue;
      }
      const dels = [];
      while (i < lines.length && lines[i].op === 'del') dels.push(lines[i++]);
      const adds = [];
      while (i < lines.length && lines[i].op === 'add') adds.push(lines[i++]);
      const n = Math.max(dels.length, adds.length);
      for (let k = 0; k < n; k++) {
        rows.push({
          left: dels[k] ? { line: dels[k], no: dels[k].old } : null,
          right: adds[k] ? { line: adds[k], no: adds[k].new } : null,
        });
      }
    }
    return rows;
  }

  // A half draws its line through the card's own renderer, so both views carry the same word marks
  // and the same whitespace dots; the sign is the one thing only this view needs.
  function halfOf(h, marks, wsLines) {
    if (!h) return el('div', 'half empty');
    if (h.note) {
      const half = el('div', 'half');
      half.append(el('span', 'no', ''), el('span', 'sign', ''), el('span', 'txt', h.note));
      return half;
    }
    const half = el('div', `half ${h.line.op}`.trim());
    half.append(el('span', 'no', h.no === null || h.no === undefined ? '' : String(h.no)));
    half.append(el('span', 'sign', h.line.op === 'add' ? '+' : h.line.op === 'del' ? '-' : ''));
    const txt = el('span', 'txt');
    txt.innerHTML = LetibotDiff.lineText(h.line, marks.get(h.line), wsLines.has(h.line));
    half.append(txt);
    return half;
  }

  /** The same card the range view draws, with its body in two panes. */
  function sideBySide(card, f) {
    const body = card.querySelector('.body');
    if (!body || !f.hunks || !f.hunks.length) return card;
    card.classList.add('sbs');
    body.replaceChildren();
    let nextNew = null;
    for (const h of LetibotDiff.normalize(f).hunks) {
      if (nextNew !== null) {
        const gap = h.new_start - nextNew;
        if (gap > 0) body.append(LetibotDiff.foldRow(gap));
      }
      body.append(LetibotDiff.hunkRow(h));
      const { marks, wsLines } = LetibotDiff.pairMarks(h.lines);
      for (const row of sbsRows(h.lines)) {
        const r = el('div', 'sbs-row');
        r.append(halfOf(row.left, marks, wsLines), halfOf(row.right, marks, wsLines));
        body.append(r);
      }
      for (const l of h.lines) {
        if (l.new !== null && l.new !== undefined) nextNew = l.new + 1;
      }
    }
    return card;
  }

  // ---- the file cards -------------------------------------------------------
  function renderDiffs() {
    const box = $('diffs');
    box.replaceChildren();
    const files = data().files || [];
    for (const f of files) {
      const card = LetibotDiff.renderFile(f);
      if (state.sbs && splitFits()) sideBySide(card, f);
      box.append(card);
    }
    LetibotDiff.watchFade(box);
    focusCard();
  }

  function cards() {
    return [...document.querySelectorAll('#diffs > .diff')];
  }

  function focusCard() {
    const list = cards();
    if (!list.length) return;
    state.focus = Math.max(0, Math.min(state.focus, list.length - 1));
    // A ring on load would read as a selection the reader never made.
    list.forEach((c, i) => c.classList.toggle('focused', state.focused && i === state.focus));
  }

  function moveFile(step) {
    const list = cards();
    if (!list.length) return;
    state.focused = true;
    state.focus = Math.max(0, Math.min(state.focus + step, list.length - 1));
    focusCard();
    list[state.focus].scrollIntoView({ block: 'start' });
  }

  // ---- the address ----------------------------------------------------------
  /** A commit by its sha, or by the short sha the page prints when only one commit matches. */
  function commitSha(name) {
    const all = C.range.commits.map((c) => c.sha);
    if (all.includes(name)) return name;
    const hits = all.filter((s) => s.startsWith(name));
    return name.length >= 4 && hits.length === 1 ? hits[0] : name;
  }

  function fromHash() {
    const h = location.hash || '#all';
    const commit = /^#commit\/(.+)$/.exec(h);
    if (commit) {
      state.sha = commitSha(decodeURIComponent(commit[1]));
      return;
    }
    state.sha = null;
    const file = /^#file\/(.+)$/.exec(h);
    if (file) {
      const path = decodeURIComponent(file[1]);
      const at = (data().files || []).findIndex((f) => f.path === path);
      if (at >= 0) state.focus = at;
    }
  }

  // The scroll place per address, remembered in `window.name`: the artifactd frame forbids
  // `sessionStorage`, and back must put the reader where they were.
  function remembered() {
    try {
      return JSON.parse(window.name || '{}').scroll || {};
    } catch {
      return {};
    }
  }

  function remember(key, y) {
    try {
      const all = JSON.parse(window.name || '{}');
      all.scroll = { ...(all.scroll || {}), [key]: y };
      window.name = JSON.stringify(all);
    } catch {
      /* a name that is not ours is left alone */
    }
  }

  // On a phone each list is one line until it is asked for: the selection, and how many files.
  function syncDetails() {
    const wide = !narrow();
    const commits = $('commits-details');
    const files = $('files-details');
    if (wide) {
      commits.open = true;
      files.open = true;
    } else if (!state.touched) {
      commits.open = false;
      files.open = false;
    }
  }

  function render() {
    syncDetails();
    renderCommits();
    renderFiles();
    renderHead();
    renderDiffs();
    $('prev').onclick = () => moveCommit(-1);
    $('next').onclick = () => moveCommit(1);
    $('sbs').onclick = () => {
      state.sbs = !state.sbs;
      render();
    };
    $('ws').onclick = () => {
      state.w = !state.w;
      render();
    };
  }

  function moveCommit(step) {
    const commits = commitsInOrder();
    if (!commits.length) return;
    // The address is the view: the step is read from it, not from the last render, so two keys in
    // one tick still walk one commit each.
    const h = location.hash || '';
    const now = h.startsWith('#commit/') ? commitSha(decodeURIComponent(h.slice('#commit/'.length))) : null;
    const at = now ? commits.findIndex((c) => c.sha === now) : -1;
    const next = at + step;
    if (next < 0 || next >= commits.length) return;
    location.hash = `#commit/${commits[next].sha}`;
  }

  let shown = location.hash || '#all';
  window.addEventListener('hashchange', () => {
    remember(shown, window.scrollY);
    shown = location.hash || '#all';
    fromHash();
    state.focus = 0;
    render();
    const y = remembered()[shown];
    window.scrollTo(0, y || 0);
  });

  document.addEventListener('keydown', (event) => {
    if (event.target && /input|textarea|select/i.test(event.target.tagName)) return;
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const key = event.key;
    if (key === 'n') { moveCommit(1); event.preventDefault(); }
    else if (key === 'p') { moveCommit(-1); event.preventDefault(); }
    else if (key === 'j') { moveFile(1); event.preventDefault(); }
    else if (key === 'k') { moveFile(-1); event.preventDefault(); }
  });

  fromHash();
  render();
  window.scrollTo(0, remembered()[shown] || 0);

  // A summary the reader opened stays open across a re-render.
  for (const id of ['commits-details', 'files-details']) {
    $(id).addEventListener('toggle', () => {
      state.touched = true;
    });
  }
  // Crossing the split view's width redraws the cards, so a pressed Side by side follows the room.
  let split = splitFits();
  window.addEventListener('resize', () => {
    syncDetails();
    if (split !== splitFits()) {
      split = splitFits();
      if (state.sbs) renderDiffs();
    }
  });

  // The theme switch, as every page has it.
  const switch_ = $('switch');
  function paintSwitch() {
    const now = LetibotTheme.current() || '';
    for (const button of switch_.querySelectorAll('button')) {
      button.setAttribute('aria-pressed', String(button.dataset.themeChoice === now));
    }
  }
  switch_.addEventListener('click', (event) => {
    const button = event.target.closest('button');
    if (!button) return;
    LetibotTheme.set(button.dataset.themeChoice || null);
    paintSwitch();
  });
  LetibotTheme.start();
  paintSwitch();
})();
