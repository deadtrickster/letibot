//! Proposals: text the model offers for the person to accept or edit before it is used, written as
//! a ```proposal fence. The person's Done, accepted and restored lines are built here, so every
//! head sends the model the same bytes; the corpus's `proposal` family pins them.
//!
//! Versions are not stored anywhere new. v1 is the fence; every later version is the final text
//! of a Done or Restore message the person sent after it, read back off the transcript.
//!
//! A media proposal (a picture, an SVG, a diagram, a CAD part) is an edit of something the chat
//! already versions. Its lines name the content's versions and carry no text: the bytes live in
//! the version store, and the person's own edit is told as a short summary.

use std::collections::BTreeMap;

/// What a proposal is, from the fence's `kind=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalKind {
    Commit,
    Pr,
    Reply,
    Config,
    Text,
    Image,
    Svg,
    Drawio,
    Mermaid,
    Cad,
}

impl ProposalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProposalKind::Commit => "commit",
            ProposalKind::Pr => "pr",
            ProposalKind::Reply => "reply",
            ProposalKind::Config => "config",
            ProposalKind::Text => "text",
            ProposalKind::Image => "image",
            ProposalKind::Svg => "svg",
            ProposalKind::Drawio => "drawio",
            ProposalKind::Mermaid => "mermaid",
            ProposalKind::Cad => "cad",
        }
    }

    /// An edit of versioned content rather than of text the person types over.
    pub fn is_media(self) -> bool {
        matches!(
            self,
            ProposalKind::Image
                | ProposalKind::Svg
                | ProposalKind::Drawio
                | ProposalKind::Mermaid
                | ProposalKind::Cad
        )
    }

    /// Code and config keep their lines; prose wraps.
    pub fn is_code(self) -> bool {
        matches!(self, ProposalKind::Commit | ProposalKind::Config)
    }

    fn of(raw: &str) -> ProposalKind {
        match raw.to_ascii_lowercase().as_str() {
            "commit" | "commit-message" => ProposalKind::Commit,
            "pr" | "pull-request" | "pr-body" => ProposalKind::Pr,
            "reply" | "email" | "message" => ProposalKind::Reply,
            "config" => ProposalKind::Config,
            "image" | "picture" => ProposalKind::Image,
            "svg" => ProposalKind::Svg,
            "drawio" | "draw.io" => ProposalKind::Drawio,
            "mermaid" => ProposalKind::Mermaid,
            "cad" => ProposalKind::Cad,
            _ => ProposalKind::Text,
        }
    }
}

/// A proposal fence's info string, read: `kind=<kind> id=<id> title="..."` in any order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    pub kind: ProposalKind,
    /// `None` when the fence names none or an invalid one; the card then calls it `p1`.
    pub id: Option<String>,
    pub title: Option<String>,
}

impl Meta {
    pub fn id(&self) -> &str {
        self.id.as_deref().unwrap_or("p1")
    }
}

/// The fence info string names a proposal: its first word is `proposal`, as letichat matches it.
pub fn is_proposal_lang(lang: &str) -> bool {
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
pub fn parse_meta(meta: &str) -> Meta {
    let f = fields(meta);
    let kind = ProposalKind::of(f.get("kind").map(String::as_str).unwrap_or(""));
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
pub fn unified_diff(before: &str, after: &str, from: &str, to: &str) -> String {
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
pub enum EditAction {
    /// Done made a new version.
    Edited,
    /// Done with no change.
    Accepted,
    /// An older version copied forward as the newest.
    Restored { from_version: usize },
    /// Turned down: the content stays at the version it was.
    Rejected,
}

/// One edit, ready to be said: letichat's `ProposalEdit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub id: String,
    pub kind: ProposalKind,
    pub action: EditAction,
    pub from: usize,
    pub to: usize,
    /// The final text: the version the person left the proposal at. For a media kind, the short
    /// account of the person's own edit (`crop, 2 pen`), or empty.
    pub text: String,
    pub before: String,
}

/// The line the model receives as the person's own message: letichat's `buildOperatorEdit` for
/// a proposal, byte for byte.
pub fn edit_line(e: &Edit) -> String {
    let name = format!("proposal {} ({})", e.id, e.kind.as_str());
    if e.kind.is_media() {
        return media_line(e, &name);
    }
    let head = match e.action {
        EditAction::Rejected => return format!("rejected {name}"),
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

/// A media proposal's line: the content's versions, and the person's own edit in brackets.
fn media_line(e: &Edit, name: &str) -> String {
    let summary = e.text.trim();
    let tail = if summary.is_empty() {
        String::new()
    } else {
        format!(" ({summary})")
    };
    match e.action {
        EditAction::Accepted => format!("accepted {name} as v{}", e.to),
        EditAction::Edited => format!("edited {name} v{} -> v{}{tail}", e.from, e.to),
        EditAction::Restored { from_version } => {
            format!("restored {name} to v{from_version} as v{}", e.to)
        }
        EditAction::Rejected => format!("rejected {name}"),
    }
}

/// Typed text first, then each edit, as one prompt: letichat's `foldOperatorEdits`.
pub fn fold(typed: &str, edits: &[String]) -> String {
    let typed = if typed.trim().is_empty() { "" } else { typed };
    std::iter::once(typed)
        .chain(edits.iter().map(String::as_str))
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Done: a new version when the text changed, otherwise an acceptance of the current one.
/// `versions[0]` is v1; the newest is current.
pub fn done(versions: &[String], text: &str, id: &str, kind: ProposalKind) -> (Vec<String>, Edit) {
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
pub fn restore(
    versions: &[String],
    version: usize,
    id: &str,
    kind: ProposalKind,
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
pub struct Seen {
    pub id: String,
    pub to: usize,
    pub text: String,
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
pub fn versions_in(text: &str) -> Vec<Seen> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn far_apart_changes_are_two_hunks_with_three_lines_of_context() {
        let before = (1..=20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let after =
            before
                .replacen("line 2\n", "line two\n", 1)
                .replacen("line 19", "line nineteen", 1);
        let diff = unified_diff(&before, &after, "a", "b");
        assert_eq!(diff.lines().filter(|l| l.starts_with("@@ ")).count(), 2);
        assert!(diff.contains("@@ -1,5 +1,5 @@"), "{diff}");
        assert!(diff.contains("@@ -16,5 +16,5 @@"), "{diff}");
    }

    fn media(action: EditAction, from: usize, to: usize, text: &str) -> String {
        edit_line(&Edit {
            id: "p2".into(),
            kind: parse_meta("kind=image").kind,
            action,
            from,
            to,
            text: text.into(),
            before: String::new(),
        })
    }

    #[test]
    fn a_media_proposal_names_versions_and_carries_no_text() {
        assert_eq!(
            media(EditAction::Accepted, 2, 3, ""),
            "accepted proposal p2 (image) as v3"
        );
        assert_eq!(
            media(EditAction::Edited, 3, 4, "crop, 2 pen"),
            "edited proposal p2 (image) v3 -> v4 (crop, 2 pen)"
        );
        assert_eq!(
            media(EditAction::Edited, 3, 4, " "),
            "edited proposal p2 (image) v3 -> v4"
        );
        assert_eq!(
            media(EditAction::Rejected, 2, 2, ""),
            "rejected proposal p2 (image)"
        );
        assert_eq!(
            media(EditAction::Restored { from_version: 1 }, 4, 5, ""),
            "restored proposal p2 (image) to v1 as v5"
        );
        /* A media line is never read back as a text version. */
        assert!(versions_in(&media(EditAction::Edited, 3, 4, "crop")).is_empty());
    }

    #[test]
    fn every_media_kind_parses_and_an_unknown_one_is_still_text() {
        for (word, kind) in [
            ("image", ProposalKind::Image),
            ("picture", ProposalKind::Image),
            ("svg", ProposalKind::Svg),
            ("draw.io", ProposalKind::Drawio),
            ("mermaid", ProposalKind::Mermaid),
            ("cad", ProposalKind::Cad),
        ] {
            let k = parse_meta(&format!("kind={word}")).kind;
            assert_eq!(k, kind, "{word}");
            assert!(k.is_media() && !k.is_code());
        }
        assert_eq!(parse_meta("kind=video").kind, ProposalKind::Text);
        assert!(!ProposalKind::Commit.is_media());
    }

    #[test]
    fn a_rejected_text_proposal_is_one_line() {
        let e = Edit {
            id: "p1".into(),
            kind: ProposalKind::Commit,
            action: EditAction::Rejected,
            from: 1,
            to: 1,
            text: "x".into(),
            before: String::new(),
        };
        assert_eq!(edit_line(&e), "rejected proposal p1 (commit)");
    }

    #[test]
    fn a_proposal_with_no_valid_id_is_called_p1() {
        assert_eq!(parse_meta("kind=text id=<script>").id(), "p1");
    }

    #[test]
    fn only_a_fence_whose_first_word_is_proposal_is_one() {
        assert!(is_proposal_lang("proposal kind=pr"));
        assert!(!is_proposal_lang("proposals"));
        assert!(!is_proposal_lang("text proposal"));
    }
}
