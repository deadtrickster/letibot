//! The selection vocabulary letichat speaks (`packages/data-provider/src/selection.ts`): the
//! element address, the stored entry, and the ```selection block a prompt carries. The block is
//! built here byte for byte as `buildSelectionBlock` builds it, so the model reads one format
//! whichever head the person used.

use serde::{Deserialize, Serialize};

/// What an element is: the accessibility tree's role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SelKind {
    Node,
    Edge,
    Label,
    Region,
    Span,
    Cell,
}

impl SelKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            SelKind::Node => "node",
            SelKind::Edge => "edge",
            SelKind::Label => "label",
            SelKind::Region => "region",
            SelKind::Span => "span",
            SelKind::Cell => "cell",
        }
    }
}

/// Where a piece of content lives. The TUI uses a message container: the transcript row's id,
/// part 0, and which diagram fence of the row.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Container {
    Message {
        message: String,
        part: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        block: Option<u32>,
    },
    Artifact {
        artifact: String,
    },
}

impl Container {
    pub(crate) fn of_card(item_id: &str, index: usize) -> Container {
        Container::Message {
            message: item_id.to_string(),
            part: 0,
            block: Some(index as u32),
        }
    }

    /// The card a TUI container names, when it names one.
    pub(crate) fn card(&self) -> Option<(String, usize)> {
        match self {
            Container::Message { message, block, .. } => {
                Some((message.clone(), block.unwrap_or(0) as usize))
            }
            Container::Artifact { .. } => None,
        }
    }
}

/// The address of one element: stable within a version, re-anchored across versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ElementRef {
    #[serde(rename = "type")]
    pub(crate) ty: String,
    pub(crate) container: Container,
    pub(crate) version: u32,
    pub(crate) path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) selector: Option<serde_json::Value>,
}

/// One stored entry: the address, the label it was chosen under, and whether it went stale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    #[serde(rename = "ref")]
    pub(crate) r: ElementRef,
    pub(crate) kind: SelKind,
    pub(crate) label: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) stale: bool,
}

/// A session's selection: letichat's `TSelection`, plus whether the next prompt carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stored {
    pub(crate) v: u32,
    pub(crate) rev: u64,
    pub(crate) entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) attached: bool,
}

impl Default for Stored {
    fn default() -> Self {
        Stored {
            v: 1,
            rev: 0,
            entries: Vec::new(),
            attached: false,
        }
    }
}

/// The words a path's kind segment may be.
const PATH_KIND_WORDS: [&str; 7] = ["node", "edge", "label", "region", "span", "cell", "line"];

/// `[<local>/]<word>/<id>`, the id keeping its slashes: `(local, word, id)`.
pub(crate) fn parse_element_path(path: &str) -> Option<(Option<&str>, &str, &str)> {
    let parts: Vec<&str> = path.splitn(3, '/').collect();
    let is_word = |w: &str| PATH_KIND_WORDS.contains(&w);
    if parts.len() >= 2 && is_word(parts[0]) {
        let id = &path[parts[0].len() + 1..];
        return Some((None, parts[0], id));
    }
    if parts.len() == 3 && !parts[0].is_empty() && is_word(parts[1]) {
        return Some((Some(parts[0]), parts[1], parts[2]));
    }
    None
}

/// The key two refs share when they name the same content (any version).
pub(crate) fn container_key(ty: &str, c: &Container) -> String {
    match c {
        Container::Artifact { artifact } => format!("{ty}:a:{artifact}"),
        Container::Message {
            message,
            part,
            block,
        } => format!("{ty}:m:{message}:{part}:{}", block.unwrap_or(0)),
    }
}

/// The key of one piece of content: its container, plus the local prefix when it has one.
pub(crate) fn content_key(r: &ElementRef) -> String {
    let key = container_key(&r.ty, &r.container);
    match parse_element_path(&r.path).and_then(|(local, _, _)| local) {
        Some(local) => format!("{key}/{local}"),
        None => key,
    }
}

/// The key of one element of one piece of content, any version.
pub(crate) fn refkey(r: &ElementRef) -> String {
    format!("{}#{}", container_key(&r.ty, &r.container), r.path)
}

/// What a type tells the block about one selected element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Described {
    pub(crate) r: ElementRef,
    pub(crate) kind: SelKind,
    pub(crate) label: String,
    /// The rest of the element's line after its path and label: endpoints, value.
    pub(crate) detail: Option<String>,
    /// Source lines that define it, `(lineNumber, text)`.
    pub(crate) excerpt: Vec<(u32, String)>,
}

/// One piece of content's share of the block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Group {
    /// `mermaid "login flow" (flowchart)`
    pub(crate) title: String,
    /// The short name chips use: `login flow`.
    pub(crate) name: String,
    pub(crate) version: u32,
    pub(crate) elements: Vec<Described>,
}

pub(crate) const SELECTION_FENCE: &str = "selection";

/// `SELECTION_BLOCK_LIMITS`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) chars: usize,
    pub(crate) elements_per_group: usize,
    pub(crate) label: usize,
    pub(crate) excerpt_lines: usize,
    pub(crate) line_chars: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            chars: 2400,
            elements_per_group: 40,
            label: 80,
            excerpt_lines: 12,
            line_chars: 160,
        }
    }
}

/// A JS string's `length`: UTF-16 code units, which is what every cap above counts.
pub(crate) fn js_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

fn clip(text: &str, max: usize) -> String {
    if js_len(text) <= max {
        return text.to_string();
    }
    let keep = max.saturating_sub(1);
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > keep {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// A run of three or more backticks becomes as many `'`: the person's words cannot close the fence.
fn fence_safe(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0usize;
    let flush = |out: &mut String, run: usize| {
        let c = if run >= 3 { '\'' } else { '`' };
        out.extend(std::iter::repeat_n(c, run));
    };
    for c in text.chars() {
        if c == '`' {
            run += 1;
            continue;
        }
        flush(&mut out, run);
        run = 0;
        out.push(c);
    }
    flush(&mut out, run);
    out
}

fn plural(count: usize, one: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {one}s")
    }
}

/// `2 nodes, 1 edge` from a list of kinds, in first-seen order.
pub(crate) fn count_kinds(kinds: &[SelKind]) -> String {
    let mut counts: Vec<(SelKind, usize)> = Vec::new();
    for k in kinds {
        match counts.iter_mut().find(|(c, _)| c == k) {
            Some((_, n)) => *n += 1,
            None => counts.push((*k, 1)),
        }
    }
    counts
        .iter()
        .map(|(k, n)| plural(*n, k.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A chip's words: `2 nodes - login flow`.
pub(crate) fn chip_text(kinds: &[SelKind], name: &str) -> String {
    format!("{} - {name}", count_kinds(kinds))
}

/// `buildSelectionBlock`: compact and bounded; past the element or character cap the rest is
/// counted, never cut mid-line.
pub(crate) fn build_selection_block(groups: &[Group], max: Limits) -> String {
    let live: Vec<&Group> = groups.iter().filter(|g| !g.elements.is_empty()).collect();
    if live.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = Vec::new();
    let mut size = 0usize;
    let mut omitted = 0usize;
    let mut push = |line: &str, lines: &mut Vec<String>| -> bool {
        let safe = fence_safe(&clip(line, max.line_chars));
        let n = js_len(&safe);
        if size + n + 1 > max.chars {
            return false;
        }
        lines.push(safe);
        size += n + 1;
        true
    };
    for group in live {
        let kinds: Vec<SelKind> = group.elements.iter().map(|e| e.kind).collect();
        if !push(
            &format!(
                "selected: {} in {} v{}",
                count_kinds(&kinds),
                group.title,
                group.version
            ),
            &mut lines,
        ) {
            omitted += group.elements.len();
            continue;
        }
        let shown = &group.elements[..group.elements.len().min(max.elements_per_group)];
        omitted += group.elements.len() - shown.len();
        let mut excerpt: Vec<(u32, String)> = Vec::new();
        for e in shown {
            let label = if e.label.is_empty() {
                String::new()
            } else {
                format!(" \"{}\"", clip(&e.label, max.label))
            };
            let detail = e
                .detail
                .as_ref()
                .map(|d| format!(" {d}"))
                .unwrap_or_default();
            if !push(&format!("- {}{label}{detail}", e.r.path), &mut lines) {
                omitted += 1;
                continue;
            }
            for (line, text) in &e.excerpt {
                // A JS Map keyed by line, written only while under the cap.
                if excerpt.len() >= max.excerpt_lines {
                    continue;
                }
                match excerpt.iter_mut().find(|(l, _)| l == line) {
                    Some(slot) => slot.1 = text.clone(),
                    None => excerpt.push((*line, text.clone())),
                }
            }
        }
        if !excerpt.is_empty() && push("source:", &mut lines) {
            excerpt.sort_by_key(|(l, _)| *l);
            for (line, text) in &excerpt {
                if !push(&format!("{line}: {text}"), &mut lines) {
                    break;
                }
            }
        }
    }
    if omitted > 0 {
        lines.push(format!("({omitted} more not shown)"));
    }
    format!("```{SELECTION_FENCE}\n{}\n```", lines.join("\n"))
}

/// The person's text with the block after it, as the prompt is sent and recorded.
pub(crate) fn append_selection_block(text: &str, block: &str) -> String {
    if block.is_empty() {
        return text.to_string();
    }
    let body = text.trim_end();
    if body.is_empty() {
        block.to_string()
    } else {
        format!("{body}\n\n{block}")
    }
}
