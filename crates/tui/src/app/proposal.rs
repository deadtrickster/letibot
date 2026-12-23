//! Proposals: text the model offers for the person to accept or edit before it is used - a commit
//! message, a PR body, a reply, a config snippet - written as a ```proposal fence. The card's
//! Done sends the person's edit as their own message, in the same bytes letichat's
//! `buildOperatorEdit` sends, so the model reads one format whichever head the person used.
//!
//! Versions are not stored anywhere new. v1 is the fence; every later version is the final text
//! of a Done or Restore message the person sent after it, read back off the transcript. A head
//! that sent one keeps it locally only until its own row arrives.

use super::*;
use letibot_transcript::{TranscriptItem, UserPart};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// What a proposal is, from the fence's `kind=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PKind {
    Commit,
    Pr,
    Reply,
    Config,
    Text,
}

impl PKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            PKind::Commit => "commit",
            PKind::Pr => "pr",
            PKind::Reply => "reply",
            PKind::Config => "config",
            PKind::Text => "text",
        }
    }

    /// Code and config keep their lines; prose wraps.
    pub(crate) fn is_code(self) -> bool {
        matches!(self, PKind::Commit | PKind::Config)
    }

    fn of(raw: &str) -> PKind {
        match raw.to_ascii_lowercase().as_str() {
            "commit" | "commit-message" => PKind::Commit,
            "pr" | "pull-request" | "pr-body" => PKind::Pr,
            "reply" | "email" | "message" => PKind::Reply,
            "config" => PKind::Config,
            _ => PKind::Text,
        }
    }
}

/// A proposal fence's info string, read: `kind=<kind> id=<id> title="..."` in any order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Meta {
    pub(crate) kind: PKind,
    /// `None` when the fence names none or an invalid one; the card then calls it `p1`.
    pub(crate) id: Option<String>,
    pub(crate) title: Option<String>,
}

impl Meta {
    pub(crate) fn id(&self) -> &str {
        self.id.as_deref().unwrap_or("p1")
    }
}

/// The fence info string names a proposal: its first word is `proposal`, as letichat matches it.
pub(crate) fn is_proposal_lang(lang: &str) -> bool {
    lang.split_whitespace().next() == Some("proposal")
}

fn valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= 40
        && b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

/// The `key=value` pairs of an info string, scanned the way letichat's regex scans them:
/// `"..."` with backslash escapes, `'...'`, or a run of non-space characters.
fn fields(meta: &str) -> BTreeMap<String, String> {
    let chars: Vec<char> = meta.chars().collect();
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let mut out = BTreeMap::new();
    let mut i = 0;
    while i < chars.len() {
        if !(chars[i].is_ascii_alphabetic() || chars[i] == '_') {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < chars.len() && word(chars[j]) {
            j += 1;
        }
        if chars.get(j) != Some(&'=') {
            i += 1;
            continue;
        }
        let key: String = chars[i..j].iter().collect::<String>().to_lowercase();
        let v = j + 1;
        let quoted = |q: char| -> Option<(String, usize)> {
            if chars.get(v) != Some(&q) {
                return None;
            }
            let mut k = v + 1;
            let mut s = String::new();
            while k < chars.len() {
                match chars[k] {
                    c if c == q => return Some((s, k + 1)),
                    '\\' if q == '"' && k + 1 < chars.len() && chars[k + 1] != '\n' => {
                        s.push(chars[k + 1]);
                        k += 2;
                    }
                    c => {
                        s.push(c);
                        k += 1;
                    }
                }
            }
            None
        };
        let found = quoted('"').or_else(|| quoted('\'')).or_else(|| {
            let mut k = v;
            while k < chars.len() && !chars[k].is_whitespace() {
                k += 1;
            }
            (k > v).then(|| (chars[v..k].iter().collect(), k))
        });
        match found {
            Some((value, end)) => {
                out.insert(key, value);
                i = end;
            }
            None => i += 1,
        }
    }
    out
}

/// The info string after `proposal`, read. An unknown kind is `text`.
pub(crate) fn parse_meta(meta: &str) -> Meta {
    let f = fields(meta);
    let kind = PKind::of(f.get("kind").map(String::as_str).unwrap_or(""));
    let id = f.get("id").filter(|id| valid_id(id)).cloned();
    let title = f
        .get("title")
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    Meta { kind, id, title }
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut v: Vec<&str> = text.split('\n').collect();
    if v.last() == Some(&"") {
        v.pop();
    }
    v
}

/// Above this many cells the diff is one hunk that replaces everything.
const MAX_LCS_CELLS: usize = 4_000_000;

fn line_ops<'a>(a: &[&'a str], b: &[&'a str]) -> Vec<(char, &'a str)> {
    let mut start = 0;
    while start < a.len() && start < b.len() && a[start] == b[start] {
        start += 1;
    }
    let (mut end_a, mut end_b) = (a.len(), b.len());
    while end_a > start && end_b > start && a[end_a - 1] == b[end_b - 1] {
        end_a -= 1;
        end_b -= 1;
    }
    let mut out: Vec<(char, &str)> = a[..start].iter().map(|l| (' ', *l)).collect();
    let (mid_a, mid_b) = (&a[start..end_a], &b[start..end_b]);
    let (n, m) = (mid_a.len(), mid_b.len());
    if n * m > MAX_LCS_CELLS {
        out.extend(mid_a.iter().map(|l| ('-', *l)));
        out.extend(mid_b.iter().map(|l| ('+', *l)));
    } else {
        let width = m + 1;
        let mut lcs = vec![0u32; (n + 1) * width];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i * width + j] = if mid_a[i] == mid_b[j] {
                    lcs[(i + 1) * width + j + 1] + 1
                } else {
                    lcs[(i + 1) * width + j].max(lcs[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && mid_a[i] == mid_b[j] {
                out.push((' ', mid_a[i]));
                i += 1;
                j += 1;
            } else if i < n && (j >= m || lcs[(i + 1) * width + j] >= lcs[i * width + j + 1]) {
                out.push(('-', mid_a[i]));
                i += 1;
            } else {
                out.push(('+', mid_b[j]));
                j += 1;
            }
        }
    }
    out.extend(a[end_a..].iter().map(|l| (' ', *l)));
    out
}

fn hunk_range(start: usize, count: usize) -> String {
    let first = if count == 0 { start } else { start + 1 };
    if count == 1 {
        format!("{first}")
    } else {
        format!("{first},{count}")
    }
}

/// A unified diff of two texts by line, three lines of context. Empty when equal. letichat's
/// `unifiedDiff`, line for line.
pub(crate) fn unified_diff(before: &str, after: &str, from: &str, to: &str) -> String {
    const CONTEXT: usize = 3;
    if before == after {
        return String::new();
    }
    let ops = line_ops(&split_lines(before), &split_lines(after));
    let changed: Vec<usize> = (0..ops.len()).filter(|i| ops[*i].0 != ' ').collect();
    let mut out = vec![format!("--- {from}"), format!("+++ {to}")];
    if changed.is_empty() {
        out.push("@@ -1 +1 @@".into());
        out.push("\\ trailing newline changed".into());
        return out.join("\n");
    }
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for i in changed {
        match groups.last_mut() {
            Some(last) if i - last.1 <= CONTEXT * 2 + 1 => last.1 = i,
            _ => groups.push((i, i)),
        }
    }
    let (mut a_at, mut b_at) = (Vec::with_capacity(ops.len()), Vec::with_capacity(ops.len()));
    let (mut a, mut b) = (0, 0);
    for (op, _) in &ops {
        a_at.push(a);
        b_at.push(b);
        if *op != '+' {
            a += 1;
        }
        if *op != '-' {
            b += 1;
        }
    }
    for (first, last) in groups {
        let from = first.saturating_sub(CONTEXT);
        let to = (last + CONTEXT).min(ops.len() - 1);
        let slice = &ops[from..=to];
        let a_count = slice.iter().filter(|(o, _)| *o != '+').count();
        let b_count = slice.iter().filter(|(o, _)| *o != '-').count();
        out.push(format!(
            "@@ -{} +{} @@",
            hunk_range(a_at[from], a_count),
            hunk_range(b_at[from], b_count)
        ));
        out.extend(slice.iter().map(|(o, l)| format!("{o}{l}")));
    }
    out.join("\n")
}

/// A fence no backtick run inside `body` can close.
fn fenced(body: &str, info: &str) -> String {
    let mut longest = 2;
    let mut run = 0;
    for c in body.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(longest + 1);
    let body = body.strip_suffix('\n').unwrap_or(body);
    format!("{fence}{info}\n{body}\n{fence}")
}

/// What one Done or Restore did to a proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EditAction {
    /// Done made a new version.
    Edited,
    /// Done with no change.
    Accepted,
    /// An older version copied forward as the newest.
    Restored { from_version: usize },
}

/// One edit, ready to be said: letichat's `ProposalEdit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Edit {
    pub(crate) id: String,
    pub(crate) kind: PKind,
    pub(crate) action: EditAction,
    pub(crate) from: usize,
    pub(crate) to: usize,
    /// The final text: the version the person left the proposal at.
    pub(crate) text: String,
    pub(crate) before: String,
}

/// The line the model receives as the person's own message: letichat's `buildOperatorEdit` for
/// a proposal, byte for byte.
pub(crate) fn edit_line(e: &Edit) -> String {
    let name = format!("proposal {} ({})", e.id, e.kind.as_str());
    let head = match e.action {
        EditAction::Accepted => return format!("accepted {name} v{} unchanged", e.to),
        EditAction::Restored { from_version } => {
            format!("restored {name} to v{from_version} as v{}", e.to)
        }
        EditAction::Edited => format!("edited {name} v{} -> v{}", e.from, e.to),
    };
    let diff = unified_diff(
        &e.before,
        &e.text,
        &format!("{} v{}", e.id, e.from),
        &format!("{} v{}", e.id, e.to),
    );
    let fin = format!("final text:\n{}", fenced(&e.text, "text"));
    if diff.is_empty() {
        format!("{head}\n\n{fin}")
    } else {
        format!("{head}\n\n{}\n\n{fin}", fenced(&diff, "diff"))
    }
}

/// Typed text first, then each edit, as one prompt: letichat's `foldOperatorEdits`.
pub(crate) fn fold(typed: &str, edits: &[String]) -> String {
    let typed = if typed.trim().is_empty() { "" } else { typed };
    std::iter::once(typed)
        .chain(edits.iter().map(String::as_str))
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Done: a new version when the text changed, otherwise an acceptance of the current one.
/// `versions[0]` is v1; the newest is current.
pub(crate) fn done(versions: &[String], text: &str, id: &str, kind: PKind) -> (Vec<String>, Edit) {
    let current = versions.len();
    let now = versions.last().cloned().unwrap_or_default();
    if text == now {
        let e = Edit {
            id: id.into(),
            kind,
            action: EditAction::Accepted,
            from: current,
            to: current,
            text: text.into(),
            before: String::new(),
        };
        return (versions.to_vec(), e);
    }
    let mut next = versions.to_vec();
    next.push(text.to_string());
    let e = Edit {
        id: id.into(),
        kind,
        action: EditAction::Edited,
        from: current,
        to: next.len(),
        text: text.into(),
        before: now,
    };
    (next, e)
}

/// Restore: an older version becomes the newest as a copy, so nothing is deleted. `None` for the
/// current version or one that does not exist.
pub(crate) fn restore(
    versions: &[String],
    version: usize,
    id: &str,
    kind: PKind,
) -> Option<(Vec<String>, Edit)> {
    let current = versions.len();
    if version < 1 || version >= current {
        return None;
    }
    let text = versions[version - 1].clone();
    let mut next = versions.to_vec();
    next.push(text.clone());
    let e = Edit {
        id: id.into(),
        kind,
        action: EditAction::Restored {
            from_version: version,
        },
        from: current,
        to: next.len(),
        text,
        before: versions[current - 1].clone(),
    };
    Some((next, e))
}

/// A version an edit message carries: which proposal, which version number, and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seen {
    pub(crate) id: String,
    pub(crate) to: usize,
    pub(crate) text: String,
}

/// `vN` -> N.
fn version(s: &str) -> Option<usize> {
    s.strip_prefix('v')?.parse().ok()
}

/// The head line of an edit that made a version: `(id, to)`.
fn edit_head(line: &str) -> Option<(String, usize)> {
    let rest = line
        .strip_prefix("edited proposal ")
        .or_else(|| line.strip_prefix("restored proposal "))?;
    let (id, rest) = rest.split_once(' ')?;
    let rest = rest.strip_prefix('(')?;
    let (_, rest) = rest.split_once(") ")?;
    let words: Vec<&str> = rest.split(' ').collect();
    let to = match words.as_slice() {
        [from, "->", to] if version(from).is_some() => version(to)?,
        ["to", from, "as", to] if version(from).is_some() => version(to)?,
        _ => return None,
    };
    valid_id(id).then(|| (id.to_string(), to))
}

/// Every version the edit messages in `text` carry, in order. A message may hold several edits
/// after the person's own words; an `accepted ... unchanged` line makes no version.
pub(crate) fn versions_in(text: &str) -> Vec<Seen> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some((id, to)) = edit_head(lines[i]) else {
            i += 1;
            continue;
        };
        i += 1;
        // The final text follows the diff: the first `final text:` line, then its fence.
        while i < lines.len() && lines[i] != "final text:" && edit_head(lines[i]).is_none() {
            i += 1;
        }
        if lines.get(i) != Some(&"final text:") {
            continue;
        }
        let Some(open) = lines.get(i + 1) else { break };
        let ticks = open.len() - open.trim_start_matches('`').len();
        if ticks < 3 || &open[ticks..] != "text" {
            i += 1;
            continue;
        }
        let fence = &open[..ticks];
        let Some(close) = (i + 2..lines.len()).find(|k| lines[*k] == fence) else {
            break;
        };
        out.push(Seen {
            id,
            to,
            text: lines[i + 2..close].join("\n"),
        });
        i = close + 1;
    }
    out
}

/// What names a proposal card: the row that carries the reply, and which proposal fence of it.
pub(crate) type ProposalKey = (String, usize);

/// A proposal fence as the reply wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fence {
    pub(crate) meta: Meta,
    /// v1: the fence body, without the closing newline.
    pub(crate) text: String,
}

/// The reply's proposal fences, in document order: top-level code blocks whose info word is
/// `proposal`, read by the same parser the transcript draws with.
pub(crate) fn fences(text: &str) -> Vec<Fence> {
    if !text.contains("proposal") {
        return Vec::new();
    }
    crate::ui::render::finished_blocks(text)
        .into_iter()
        .filter_map(|b| match b {
            rano::markdown::Block::Code { lang, lines, .. } if is_proposal_lang(&lang) => {
                Some(Fence {
                    meta: parse_meta(lang.trim_start().trim_start_matches("proposal")),
                    text: lines.join("\n"),
                })
            }
            _ => None,
        })
        .collect()
}

/// The open draft: the file the editor pane edits, and what was written there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Draft {
    pub(crate) path: PathBuf,
    pub(crate) wrote: String,
}

/// The card the keyboard is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Focus {
    pub(crate) key: ProposalKey,
    /// The version `‹ ›` stepped to; `None` is the current one.
    pub(crate) viewing: Option<usize>,
    pub(crate) draft: Option<Draft>,
}

/// Every proposal's later versions, the focused card, and where the last draw put each card.
#[derive(Debug, Default)]
pub(crate) struct ProposalCards {
    /// v2 onward, read off the person's edit messages in the transcript.
    later: BTreeMap<ProposalKey, Vec<String>>,
    /// v2 onward as this head sent them, until the transcript catches up.
    local: BTreeMap<ProposalKey, Vec<String>>,
    /// The newest card for each proposal id: where an edit naming that id lands.
    newest: BTreeMap<String, ProposalKey>,
    scanned: usize,
    /// The id of the last row scanned: a transcript replaced under the scan starts it over.
    scanned_tail: Option<String>,
    pub(crate) focus: Option<Focus>,
    drawn: RefCell<BTreeMap<ProposalKey, mermaid::Where>>,
}

impl ProposalCards {
    /// v2 onward for one card: the transcript's, or this head's own while it is ahead.
    pub(crate) fn later(&self, key: &ProposalKey) -> &[String] {
        let seen = self.later.get(key).map(Vec::as_slice).unwrap_or(&[]);
        match self.local.get(key) {
            Some(mine) if mine.len() > seen.len() => mine,
            _ => seen,
        }
    }

    /// The focus, when it is on this card.
    pub(crate) fn focused(&self, key: &ProposalKey) -> Option<&Focus> {
        self.focus.as_ref().filter(|f| &f.key == key)
    }

    /// Record where a draw put a card. Called by the drawing side, which is handed a `&`.
    pub(crate) fn place(&self, key: &ProposalKey, at: mermaid::Where) {
        if let Ok(mut drawn) = self.drawn.try_borrow_mut() {
            drawn.insert(key.clone(), at);
        }
    }
}

/// Where draft files go: private to this user, outside every workspace.
fn draft_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    base.join(format!("letibot-proposals-{}", whoami()))
}

fn whoami() -> String {
    std::env::var("USER").unwrap_or_else(|_| "user".into())
}

/// The text a draft holds: rano ends a file with a newline, the card's text does not.
fn draft_text(raw: &str) -> String {
    raw.strip_suffix('\n').unwrap_or(raw).to_string()
}

impl App {
    /// Read the rows not scanned yet for proposal fences and for the person's edits of them.
    /// Called from the clock; a version that arrived redraws the history.
    pub(crate) fn pump_proposals(&mut self) {
        let p = &mut self.proposals;
        let replaced = p.scanned > self.items.len()
            || (p.scanned > 0
                && self.items.get(p.scanned - 1).map(|i| &i.item_id) != p.scanned_tail.as_ref());
        if replaced {
            p.later.clear();
            p.newest.clear();
            p.scanned = 0;
            p.scanned_tail = None;
        }
        let mut changed = false;
        for it in self.items.iter().skip(p.scanned) {
            // A row whose body has not arrived stops the walk; it is read on a later tick.
            let Some(item) = it.item.as_ref() else { break };
            p.scanned += 1;
            p.scanned_tail = Some(it.item_id.clone());
            match item {
                TranscriptItem::Assistant { text, .. } => {
                    for (i, f) in fences(text).into_iter().enumerate() {
                        p.newest
                            .insert(f.meta.id().to_string(), (it.item_id.clone(), i));
                    }
                }
                TranscriptItem::User { parts, speaker } if speaker.is_operator() => {
                    for part in parts {
                        let UserPart::Text { text } = part else {
                            continue;
                        };
                        if !text.contains(" proposal ") {
                            continue;
                        }
                        for seen in versions_in(text) {
                            let Some(key) = p.newest.get(&seen.id) else {
                                continue;
                            };
                            let later = p.later.entry(key.clone()).or_default();
                            match seen.to {
                                n if n >= 2 && n - 2 < later.len() => later[n - 2] = seen.text,
                                _ => later.push(seen.text),
                            }
                            changed = true;
                        }
                    }
                }
                _ => {}
            }
        }
        if changed {
            self.invalidate_history();
        }
    }

    /// The fence a card was drawn from, read off its row.
    fn proposal_fence(&self, key: &ProposalKey) -> Option<Fence> {
        let it = self.items.iter().find(|i| i.item_id == key.0)?;
        let Some(TranscriptItem::Assistant { text, .. }) = it.item.as_ref() else {
            return None;
        };
        fences(text).into_iter().nth(key.1)
    }

    /// Every version of one card, v1 first.
    fn proposal_versions(&self, key: &ProposalKey) -> Option<(Meta, Vec<String>)> {
        let f = self.proposal_fence(key)?;
        let mut all = vec![f.text];
        all.extend(self.proposals.later(key).iter().cloned());
        Some((f.meta, all))
    }

    /// The proposal cards on this window, as `(row of the window, key)`.
    pub(crate) fn proposal_rows_in(&self, start: usize, end: usize) -> Vec<(usize, ProposalKey)> {
        let end = end.min(self.hist_lines.len());
        let Ok(drawn) = self.proposals.drawn.try_borrow() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (key, w) in drawn.iter() {
            let Some(span) = self.span_for(&key.0) else {
                continue;
            };
            for line in span.at + w.at..span.at + w.at + w.lines {
                if line >= start && line < end {
                    out.push((line - start, key.clone()));
                }
            }
        }
        out.sort_by_key(|(y, _)| *y);
        out
    }

    /// The newest proposal card the last frame drew - what Enter focuses.
    pub(crate) fn newest_proposal_ref(&self) -> Option<ProposalKey> {
        self.proposal_rows
            .iter()
            .max_by_key(|(y, _)| *y)
            .and_then(|(_, k)| self.proposal_refs.get(*k).cloned())
    }

    /// Put the keyboard on a card. Its keys are named on its last row.
    pub(crate) fn focus_proposal(&mut self, key: ProposalKey) {
        if self.proposals.focused(&key).is_some() {
            return;
        }
        self.drop_proposal_draft();
        self.proposals.focus = Some(Focus {
            key,
            viewing: None,
            draft: None,
        });
        self.invalidate_history();
    }

    /// The keys a focused card owns. Anything else takes the focus off it and goes on.
    pub(crate) fn key_proposal(&mut self, k: &Key) -> std::ops::ControlFlow<Option<Action>> {
        use std::ops::ControlFlow;
        let Some(focus) = self.proposals.focus.clone() else {
            return ControlFlow::Continue(());
        };
        if self.drawn() != Drawn::Conversation || self.card_in_front() {
            return ControlFlow::Continue(());
        }
        let Some((meta, versions)) = self.proposal_versions(&focus.key) else {
            self.proposals.focus = None;
            return ControlFlow::Continue(());
        };
        let current = versions.len();
        let shown = focus.viewing.unwrap_or(current);
        match k {
            Key::Enter => ControlFlow::Break(self.proposal_done()),
            Key::Esc => {
                self.drop_proposal_draft();
                self.proposals.focus = None;
                self.invalidate_history();
                self.say("proposal left as it was - nothing sent");
                ControlFlow::Break(None)
            }
            Key::Char('e') => {
                self.edit_proposal(&focus.key, &versions[current - 1]);
                ControlFlow::Break(None)
            }
            Key::Left | Key::Char('<') | Key::Right | Key::Char('>') => {
                let older = matches!(k, Key::Left | Key::Char('<'));
                let next = if older {
                    shown.saturating_sub(1).max(1)
                } else {
                    (shown + 1).min(current)
                };
                if let Some(f) = self.proposals.focus.as_mut() {
                    f.viewing = (next < current).then_some(next);
                }
                self.invalidate_history();
                ControlFlow::Break(None)
            }
            Key::Char('r') => {
                let Some((next, edit)) = restore(&versions, shown, meta.id(), meta.kind) else {
                    self.say(&format!(
                        "v{shown} is the current version - ‹ › step to an older one to restore it"
                    ));
                    return ControlFlow::Break(None);
                };
                let sent = self.send_proposal_edit(&edit_line(&edit));
                if matches!(sent, Some(Action::Prompt(_))) {
                    self.proposals
                        .local
                        .insert(focus.key.clone(), next[1..].to_vec());
                }
                if let Some(f) = self.proposals.focus.as_mut() {
                    f.viewing = None;
                }
                self.invalidate_history();
                ControlFlow::Break(sent)
            }
            // Reading keys leave the focus where it is.
            Key::Up
            | Key::Down
            | Key::PageUp
            | Key::PageDown
            | Key::WheelUp
            | Key::WheelDown
            | Key::Wheel { .. }
            | Key::Hover { .. }
            | Key::Press { .. }
            | Key::Drag { .. }
            | Key::Release { .. }
            | Key::Click { .. }
            | Key::FocusIn
            | Key::FocusOut => ControlFlow::Continue(()),
            _ => {
                // The draft stays open in the editor: a key aimed at the composer is not a Cancel.
                if focus.draft.is_none() {
                    self.proposals.focus = None;
                    self.invalidate_history();
                }
                ControlFlow::Continue(())
            }
        }
    }

    /// `e`: the current version in the editor pane, as a draft file. Saving it there, or Enter
    /// back on the card, is Done.
    fn edit_proposal(&mut self, key: &ProposalKey, text: &str) {
        let dir = draft_dir();
        let safe: String = format!("{}-{}", key.0, key.1)
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let path = dir.join(format!("{safe}.txt"));
        let wrote = format!("{text}\n");
        let made = std::fs::create_dir_all(&dir).and_then(|()| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            }
            std::fs::write(&path, &wrote)
        });
        if let Err(e) = made {
            self.say(&format!("cannot write the draft {}: {e}", path.display()));
            return;
        }
        if let Some(f) = self.proposals.focus.as_mut() {
            f.viewing = None;
            f.draft = Some(Draft {
                path: path.clone(),
                wrote,
            });
        }
        self.open_in_editor(&editor::FileRef::file(&path.display().to_string()));
        self.invalidate_history();
    }

    /// The draft's text as the editor holds it, saved or not, else as the file holds it.
    fn draft_now(&self, d: &Draft) -> Option<String> {
        if let Some(i) = self.draft_buffer(d) {
            let p = self.edit_pane.as_ref()?;
            return Some(draft_text(&p.ed.buffers[i].buf.text()));
        }
        std::fs::read_to_string(&d.path)
            .ok()
            .map(|s| draft_text(&s))
    }

    /// The pane's buffer for a draft, by the file it names.
    fn draft_buffer(&self, d: &Draft) -> Option<usize> {
        let p = self.edit_pane.as_ref()?;
        let want = std::fs::canonicalize(&d.path).unwrap_or_else(|_| d.path.clone());
        p.ed.buffers.iter().position(|b| {
            b.buf
                .name
                .as_ref()
                .is_some_and(|n| n == &d.path || std::fs::canonicalize(n).is_ok_and(|n| n == want))
        })
    }

    /// The draft goes: its buffer out of the pane (the pane with it, when it was the only one)
    /// and its file off the disk.
    fn drop_proposal_draft(&mut self) {
        let Some(d) = self.proposals.focus.as_mut().and_then(|f| f.draft.take()) else {
            return;
        };
        if let Some(i) = self.draft_buffer(&d) {
            // The pane goes with the draft when nothing else in it is a file or holds an edit.
            let only = self.edit_pane.as_ref().is_some_and(|p| {
                p.ed.buffers
                    .iter()
                    .enumerate()
                    .all(|(k, b)| k == i || (b.buf.name.is_none() && !b.buf.modified))
            });
            if only {
                self.close_editor();
            } else if let Some(p) = self.edit_pane.as_mut() {
                // rano reads `cur` as an index into `buffers`.
                p.ed.buffers.remove(i);
                if p.ed.cur >= p.ed.buffers.len() {
                    p.ed.cur = p.ed.buffers.len() - 1;
                }
                p.dirty = true;
            }
        }
        let _ = std::fs::remove_file(&d.path);
    }

    /// Done on the focused card: the draft (or the current text, unchanged) as the person's own
    /// message, folded after whatever they typed.
    fn proposal_done(&mut self) -> Option<Action> {
        let focus = self.proposals.focus.clone()?;
        let (meta, versions) = self.proposal_versions(&focus.key)?;
        let text = match &focus.draft {
            Some(d) => self.draft_now(d)?,
            None => versions[versions.len() - 1].clone(),
        };
        let (next, edit) = done(&versions, &text, meta.id(), meta.kind);
        let sent = self.send_proposal_edit(&edit_line(&edit));
        if matches!(sent, Some(Action::Prompt(_))) {
            if next.len() > versions.len() {
                self.proposals
                    .local
                    .insert(focus.key.clone(), next[1..].to_vec());
            }
            self.drop_proposal_draft();
            self.proposals.focus = None;
        }
        self.invalidate_history();
        sent
    }

    /// A save in the editor pane is Done: the draft's buffer is clean and the file is no longer
    /// what the card wrote. Called after every pass of the pane.
    pub(crate) fn proposal_saved(&mut self) {
        let Some(d) = self.proposals.focus.as_ref().and_then(|f| f.draft.clone()) else {
            return;
        };
        let Some(i) = self.draft_buffer(&d) else {
            return;
        };
        let clean = self
            .edit_pane
            .as_ref()
            .is_some_and(|p| !p.ed.buffers[i].buf.modified);
        if !clean {
            return;
        }
        if std::fs::read_to_string(&d.path).is_ok_and(|now| now != d.wrote)
            && let Some(a) = self.proposal_done()
        {
            self.queued.push(a);
        }
    }

    /// One edit line as the person's message: their typed words first, then the edit, through
    /// the composer's own send. A line that is a command stays in the composer.
    fn send_proposal_edit(&mut self, line: &str) -> Option<Action> {
        let typed = self.editor.expanded();
        let command = typed.starts_with('/') || typed.starts_with('!');
        let text = if command {
            line.to_string()
        } else {
            let len = self.editor.text().len();
            self.editor.kill_range(0..len);
            fold(&typed, &[line.to_string()])
        };
        self.submit(text)
    }
}
