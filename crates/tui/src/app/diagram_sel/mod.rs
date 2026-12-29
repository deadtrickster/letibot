//! Selection as context for diagram cards (S14): a focused mermaid or draw.io card opens a
//! numbered list of its elements, ticked ones are outlined in a re-render, and Enter attaches them
//! to the next prompt as the same ```selection block letichat sends.
//!
//! The selection is the session's (letichat's `TSelection` shape plus `attached`) and persists
//! until it is cleared. A daemon that keeps it (S13) is its one copy, shared with every other head
//! of the session; with an older daemon this head keeps it in
//! `$XDG_STATE_HOME/letibot/selection/<session>.json`, which a newer daemon takes over once. A newer card of the same diagram - same title,
//! same file, or an untitled one of the same type sharing most of its ids - re-anchors it by id;
//! elements that are gone are struck out and never sent.

pub(crate) mod block;
pub(crate) mod mermaid_src;
mod shared;

use super::*;
use crate::app::mermaid::{Kind, MermaidKey};
use block::{Container, Described, ElementRef, Entry, Group, Limits, SelKind, Stored, content_key};
use letibot_transcript::TranscriptItem;
use mermaid_src::Elem;
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::PathBuf;

/// The seam a selectable content type fills: where its elements come from and how they are
/// named. Mermaid and draw.io read their source; CAD (S21) will read `cad_topology` and draw
/// `cad_view_labels`, once the CAD server has them.
pub(crate) trait ElementSource {
    /// The type word refs carry: `mermaid`, `drawio`, `cad`.
    fn ty(&self) -> &'static str;
    fn elements(&self) -> &[Elem];
    /// The chip's name and the block's title.
    fn heading(&self) -> (String, String);
}

/// One diagram card, read for selection.
#[derive(Debug, Clone)]
pub(crate) struct Doc {
    pub(crate) key: MermaidKey,
    pub(crate) kind: Kind,
    pub(crate) source: String,
    pub(crate) name: String,
    pub(crate) title: String,
    /// What makes two cards versions of one diagram.
    lineage: String,
    /// A title, a page name or a file: lineage by name. Untitled cards match by shared ids.
    named: bool,
    pub(crate) version: u32,
    pub(crate) elements: Vec<Elem>,
    /// The mermaid reading, for the highlight lines.
    mermaid: Option<mermaid_src::Doc>,
}

impl ElementSource for Doc {
    fn ty(&self) -> &'static str {
        self.kind.label()
    }
    fn elements(&self) -> &[Elem] {
        &self.elements
    }
    fn heading(&self) -> (String, String) {
        (self.name.clone(), self.title.clone())
    }
}

impl Doc {
    pub(crate) fn container(&self) -> Container {
        Container::of_card(&self.key.0, self.key.1)
    }

    fn content_key(&self) -> String {
        block::container_key(self.ty(), &self.container())
    }

    fn ref_of(&self, e: &Elem) -> ElementRef {
        let selector = e
            .path
            .strip_prefix("line/")
            .and_then(|n| n.parse::<usize>().ok())
            .map(|n| mermaid_src::line_quote(&self.source, n));
        ElementRef {
            ty: self.ty().to_string(),
            container: self.container(),
            version: self.version,
            path: e.path.clone(),
            selector,
        }
    }

    /// `describe(doc, ref, 'source')`: the label, the ends of an edge and the lines naming it.
    fn describe(&self, r: &ElementRef, kind: SelKind, label: &str) -> Described {
        if let Some(n) = r
            .path
            .strip_prefix("line/")
            .and_then(|n| n.parse::<u32>().ok())
        {
            let text = self
                .source
                .split('\n')
                .nth(n as usize - 1)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            return Described {
                r: r.clone(),
                kind: SelKind::Span,
                label: text.clone(),
                detail: None,
                excerpt: vec![(n, text)],
            };
        }
        let Some(e) = self.elements.iter().find(|e| e.path == r.path) else {
            return Described {
                r: r.clone(),
                kind,
                label: label.to_string(),
                detail: None,
                excerpt: Vec::new(),
            };
        };
        let detail = e.connects.as_ref().map(|(a, b)| format!("({a} -> {b})"));
        let excerpt = match self.kind {
            Kind::Mermaid => {
                let ids: Vec<&str> = match &e.connects {
                    Some((a, b)) => vec![a.as_str(), b.as_str()],
                    None => vec![e.id.as_str()],
                };
                mermaid_src::lines_naming(&self.source, &ids, 3)
            }
            Kind::Drawio => Vec::new(),
        };
        Described {
            r: r.clone(),
            kind: e.kind,
            label: e.label.clone(),
            detail,
            excerpt,
        }
    }
}

/// Read one card's source into its elements.
fn read_doc(key: MermaidKey, kind: Kind, source: String, file: Option<&str>) -> Option<Doc> {
    match kind {
        Kind::Mermaid => {
            let m = mermaid_src::parse(&source);
            let (name, title) = m.heading();
            let named = m.title.is_some();
            let lineage = match &m.title {
                Some(t) => format!("mermaid:title:{t}"),
                None => format!("mermaid:type:{}", m.diagram_type),
            };
            Some(Doc {
                key,
                kind,
                elements: m.elements.clone(),
                mermaid: Some(m),
                source,
                name,
                title,
                lineage,
                named,
                version: 1,
            })
        }
        Kind::Drawio => {
            let (page, cells) = crate::app::drawio::select_cells(&source).ok()?;
            let by_id: HashMap<&str, &crate::app::drawio::SelCell> =
                cells.iter().map(|c| (c.id.as_str(), c)).collect();
            let label_of = |id: &str| {
                by_id
                    .get(id)
                    .map(|c| c.label.clone())
                    .filter(|l| !l.is_empty())
                    .unwrap_or_else(|| id.to_string())
            };
            let elements = cells
                .iter()
                .map(|c| Elem {
                    path: format!("cell/{}", c.id),
                    kind: if c.edge_label {
                        SelKind::Label
                    } else if c.edge {
                        SelKind::Edge
                    } else {
                        SelKind::Node
                    },
                    id: c.id.clone(),
                    label: if c.label.is_empty() {
                        c.id.clone()
                    } else {
                        c.label.clone()
                    },
                    connects: match (&c.source, &c.target) {
                        (Some(a), Some(b)) => Some((label_of(a), label_of(b))),
                        _ => None,
                    },
                    link_index: None,
                    cluster: false,
                })
                .collect();
            let (name, lineage, named) = match (file, page) {
                (Some(f), _) => (f.to_string(), format!("drawio:file:{f}"), true),
                (None, Some(p)) => (p.clone(), format!("drawio:page:{p}"), true),
                (None, None) => ("diagram".to_string(), "drawio:untitled".to_string(), false),
            };
            Some(Doc {
                key,
                kind,
                title: format!("drawio \"{name}\""),
                name,
                source,
                lineage,
                named,
                version: 1,
                elements,
                mermaid: None,
            })
        }
    }
}

/// The element list a focused card shows: numbered, filtered, with a cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Picker {
    /// Index into the visible (filtered) rows.
    pub(crate) cursor: usize,
    pub(crate) filter: String,
    /// `/` was pressed and keys go to the filter.
    pub(crate) filtering: bool,
    /// Digits typed: the number the cursor jumps to.
    jump: String,
}

/// The card the keyboard is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Focus {
    pub(crate) key: MermaidKey,
    pub(crate) picker: Option<Picker>,
}

/// One picker row, ready to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) n: usize,
    pub(crate) path: String,
    pub(crate) kind: SelKind,
    pub(crate) label: String,
    pub(crate) detail: Option<String>,
    pub(crate) ticked: bool,
}

/// What the picker draws this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct View {
    pub(crate) rows: Vec<Row>,
    pub(crate) cursor: usize,
    pub(crate) total: usize,
    pub(crate) ticked: usize,
    pub(crate) filter: String,
    pub(crate) filtering: bool,
    /// Entries of this diagram that a newer version lost: shown struck out, never sent.
    pub(crate) gone: Vec<String>,
}

/// The session's selection and the diagram cards read for it.
#[derive(Debug, Default)]
pub(crate) struct State {
    pub(crate) stored: Stored,
    loaded_for: Option<String>,
    /// Where selections are kept; `None` keeps them in memory only.
    pub(crate) dir: Option<PathBuf>,
    docs: Vec<Doc>,
    by_key: HashMap<MermaidKey, usize>,
    scanned: usize,
    scanned_tail: Option<String>,
    /// The daemon's copy, when it keeps one: see [`shared`].
    pub(crate) shared: shared::Shared,
}

/// `$XDG_STATE_HOME/letibot/selection`, else `~/.local/state/letibot/selection`. Tests keep
/// theirs in memory unless they name a directory.
pub(crate) fn default_dir() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".local").join("state"))
        })?;
    Some(base.join("letibot").join("selection"))
}

fn file_of(dir: &std::path::Path, session: &str) -> PathBuf {
    let safe: String = session
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("{safe}.json"))
}

impl State {
    pub(crate) fn new() -> State {
        State {
            dir: default_dir(),
            ..State::default()
        }
    }

    pub(crate) fn doc(&self, key: &MermaidKey) -> Option<&Doc> {
        self.by_key.get(key).map(|i| &self.docs[*i])
    }

    fn doc_of(&self, r: &ElementRef) -> Option<&Doc> {
        self.doc(&r.container.card()?)
    }

    /// The live entries: what a prompt carries.
    pub(crate) fn live(&self) -> impl Iterator<Item = &Entry> {
        self.stored.entries.iter().filter(|e| !e.stale)
    }

    pub(crate) fn attached(&self) -> bool {
        self.stored.attached && self.live().next().is_some()
    }

    /// Nothing live is nothing to attach.
    fn settle(&mut self) {
        if !self.stored.entries.iter().any(|e| !e.stale) {
            self.stored.attached = false;
        }
    }

    fn save(&mut self, session: &str) {
        self.stored.rev += 1;
        self.settle();
        let Some(dir) = &self.dir else { return };
        let path = file_of(dir, session);
        if self.stored.entries.is_empty() {
            let _ = std::fs::remove_file(&path);
            return;
        }
        let Ok(json) = serde_json::to_string(&self.stored) else {
            return;
        };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    fn load(&mut self, session: &str) {
        self.stored = self
            .dir
            .as_ref()
            .and_then(|d| std::fs::read_to_string(file_of(d, session)).ok())
            .and_then(|s| serde_json::from_str::<Stored>(&s).ok())
            .unwrap_or_default();
        self.shared = shared::Shared::default();
        self.loaded_for = Some(session.to_string());
        self.docs.clear();
        self.by_key.clear();
        self.scanned = 0;
        self.scanned_tail = None;
    }

    /// The ticked paths of one card.
    fn ticked_in(&self, doc: &Doc) -> Vec<String> {
        let key = doc.content_key();
        self.live()
            .filter(|e| content_key(&e.r) == key)
            .map(|e| e.r.path.clone())
            .collect()
    }

    /// Each piece of content's described elements, for the block: letichat's `describeEntries`.
    pub(crate) fn describe(&self) -> Vec<Group> {
        let mut groups: Vec<(String, Group)> = Vec::new();
        for e in self.live() {
            let key = content_key(&e.r);
            let doc = self.doc_of(&e.r);
            let at = match groups.iter().position(|(k, _)| *k == key) {
                Some(i) => i,
                None => {
                    let (name, title) = doc
                        .map(|d| d.heading())
                        .unwrap_or_else(|| (e.r.ty.clone(), e.r.ty.clone()));
                    groups.push((
                        key,
                        Group {
                            title,
                            name,
                            version: e.r.version,
                            elements: Vec::new(),
                        },
                    ));
                    groups.len() - 1
                }
            };
            let d = match doc {
                Some(d) => d.describe(&e.r, e.kind, &e.label),
                None => Described {
                    r: e.r.clone(),
                    kind: e.kind,
                    label: e.label.clone(),
                    detail: None,
                    excerpt: Vec::new(),
                },
            };
            groups[at].1.elements.push(d);
        }
        groups.into_iter().map(|(_, g)| g).collect()
    }

    /// The block for the live entries, or '' when none is live.
    pub(crate) fn block(&self) -> String {
        block::build_selection_block(&self.describe(), Limits::default())
    }

    /// The chips: one per piece of content, `(name, live kinds, stale kinds)`.
    pub(crate) fn chips(&self) -> Vec<(String, Vec<SelKind>, Vec<SelKind>)> {
        let mut out: Vec<(String, String, Vec<SelKind>, Vec<SelKind>)> = Vec::new();
        for e in &self.stored.entries {
            let key = content_key(&e.r);
            let at = match out.iter().position(|(k, ..)| *k == key) {
                Some(i) => i,
                None => {
                    let name = self
                        .doc_of(&e.r)
                        .map(|d| d.name.clone())
                        .unwrap_or_else(|| e.r.ty.clone());
                    out.push((key, name, Vec::new(), Vec::new()));
                    out.len() - 1
                }
            };
            if e.stale {
                out[at].3.push(e.kind);
            } else {
                out[at].2.push(e.kind);
            }
        }
        out.into_iter().map(|(_, n, l, s)| (n, l, s)).collect()
    }

    /// Read the rows not read yet. A card that continues an older one's diagram carries that
    /// card's entries over by id. Answers whether the stored selection changed.
    fn scan(
        &mut self,
        items: &[SnapshotItem],
        upto: usize,
        mermaid: &crate::app::mermaid::MermaidCards,
    ) -> bool {
        let replaced = self.scanned > items.len()
            || (self.scanned > 0
                && items.get(self.scanned - 1).map(|i| &i.item_id) != self.scanned_tail.as_ref());
        if replaced {
            self.docs.clear();
            self.by_key.clear();
            self.scanned = 0;
            self.scanned_tail = None;
        }
        let mut changed = false;
        let upto = upto.min(items.len());
        while self.scanned < upto {
            let it = &items[self.scanned];
            let Some(item) = it.item.as_ref() else { break };
            let mut found: Vec<Doc> = Vec::new();
            match item {
                TranscriptItem::Assistant { text, .. }
                    if text.contains("```") || text.contains("~~~") =>
                {
                    for f in crate::ui::transcript::mermaid::fences(text) {
                        if !f.closed {
                            continue;
                        }
                        let key = (it.item_id.clone(), f.index);
                        if let Some(d) = read_doc(key, f.kind, f.source(), None) {
                            found.push(d);
                        }
                    }
                }
                TranscriptItem::ToolResult { .. } => {
                    if let (Some(src), Some((name, _))) =
                        (mermaid.file_source(&it.item_id), mermaid.file(&it.item_id))
                        && let Some(d) = read_doc(
                            (it.item_id.clone(), 0),
                            Kind::Drawio,
                            src.to_string(),
                            Some(name),
                        )
                    {
                        found.push(d);
                    }
                }
                _ => {}
            }
            self.scanned += 1;
            self.scanned_tail = Some(it.item_id.clone());
            for d in found {
                changed |= self.add_doc(d);
            }
        }
        changed
    }

    /// The card an incoming `d` continues: the newest older card of the same diagram.
    fn predecessor(docs: &[Doc], d: &Doc) -> Option<usize> {
        docs.iter().rposition(|p| {
            p.kind == d.kind
                && p.lineage == d.lineage
                && (d.named || shares_most(&p.elements, &d.elements))
        })
    }

    fn add_doc(&mut self, mut d: Doc) -> bool {
        let prev = Self::predecessor(&self.docs, &d);
        let mut changed = false;
        if let Some(i) = prev {
            d.version = self.docs[i].version + 1;
            let old = self.docs[i].content_key();
            for e in self.stored.entries.iter_mut() {
                if e.stale || content_key(&e.r) != old {
                    continue;
                }
                changed = true;
                match reanchor(&e.r, &d) {
                    Some(r) => e.r = r,
                    None => e.stale = true,
                }
            }
        }
        self.by_key.insert(d.key.clone(), self.docs.len());
        self.docs.push(d);
        changed
    }
}

/// An untitled diagram continues an older one when at least half the older one's ids survive.
fn shares_most(old: &[Elem], new: &[Elem]) -> bool {
    if old.is_empty() || old[0].path.starts_with("line/") {
        return false;
    }
    let kept = old
        .iter()
        .filter(|o| new.iter().any(|n| n.path == o.path))
        .count();
    kept * 2 >= old.len()
}

/// The same element in a newer card, or `None` when it is gone.
fn reanchor(r: &ElementRef, new: &Doc) -> Option<ElementRef> {
    if r.path.starts_with("line/") {
        let line = mermaid_src::find_line(&new.source, r.selector.as_ref()?)?;
        let e = new
            .elements
            .iter()
            .find(|e| e.path == format!("line/{line}"))?;
        return Some(new.ref_of(e));
    }
    let e = new.elements.iter().find(|e| e.path == r.path)?;
    Some(new.ref_of(e))
}

/// Strike-through by a combining long stroke after each character: zero width, any terminal.
pub(crate) fn struck(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for c in text.chars() {
        out.push(c);
        if c != ' ' {
            out.push('\u{0336}');
        }
    }
    out
}

impl App {
    /// Load the session's selection, read new cards, carry entries to newer versions and keep
    /// the focused card's picture marked. Called from the clock.
    pub(crate) fn pump_diagram_sel(&mut self) {
        if self.diagram_sel.loaded_for.as_deref() != Some(self.session_id.as_str()) {
            let id = self.session_id.clone();
            self.diagram_sel.load(&id);
            self.mermaid.focus = None;
            self.invalidate_history();
        }
        self.ask_shared_selection();
        let upto = self.mermaid.scanned();
        let changed = self.diagram_sel.scan(&self.items, upto, &self.mermaid);
        if changed {
            self.selection_changed();
        }
        self.diagram_marks();
    }

    fn selection_changed(&mut self) {
        if self.diagram_sel.shared.keeps_it() {
            self.diagram_sel.settle();
            self.push_shared_selection();
        } else {
            let id = self.session_id.clone();
            self.diagram_sel.save(&id);
        }
        self.refresh_pick_view();
        self.invalidate_history();
    }

    /// Which diagram language a card draws, read off its row.
    pub(crate) fn diagram_kind_of(&self, key: &MermaidKey) -> Kind {
        let Some(it) = self.items.iter().find(|i| i.item_id == key.0) else {
            return Kind::Mermaid;
        };
        match it.item.as_ref() {
            Some(TranscriptItem::Assistant { text, .. }) => {
                crate::ui::transcript::mermaid::fences(text)
                    .into_iter()
                    .nth(key.1)
                    .map(|f| f.kind)
                    .unwrap_or(Kind::Mermaid)
            }
            _ => Kind::Drawio,
        }
    }

    /// The picture a card should show: marked while its picker is open, plain otherwise.
    fn diagram_marks(&mut self) {
        let Some(focus) = self.mermaid.focus.clone() else {
            self.unmark_others(None);
            return;
        };
        self.unmark_others(Some(&focus.key));
        let Some((kind, base)) = self.mermaid.base(&focus.key).cloned() else {
            return;
        };
        let Some(picker) = &focus.picker else {
            self.mermaid_variant(focus.key.clone(), kind, base, None);
            return;
        };
        let Some(doc) = self.diagram_sel.doc(&focus.key) else {
            return;
        };
        let ticked = self.diagram_sel.ticked_in(doc);
        let visible = visible(doc, &picker.filter);
        let cursor = visible
            .get(picker.cursor)
            .map(|i| doc.elements[*i].path.clone());
        match kind {
            Kind::Mermaid => {
                let Some(m) = &doc.mermaid else { return };
                let t: Vec<&str> = ticked.iter().map(String::as_str).collect();
                let src = mermaid_src::highlighted(&base, m, &t, cursor.as_deref());
                self.mermaid_variant(focus.key.clone(), kind, src.unwrap_or(base), None);
            }
            Kind::Drawio => {
                let id_of = |p: &str| p.strip_prefix("cell/").unwrap_or(p).to_string();
                let marks = crate::app::drawio::Marks {
                    ticked: ticked.iter().map(|p| id_of(p)).collect(),
                    cursor: cursor.as_deref().map(id_of),
                    numbers: visible
                        .iter()
                        .map(|i| (doc.elements[*i].id.clone(), i + 1))
                        .collect(),
                };
                self.mermaid_variant(focus.key.clone(), kind, base, Some(marks));
            }
        }
    }

    /// Cards that are not focused go back to their plain picture.
    fn unmark_others(&mut self, keep: Option<&MermaidKey>) {
        let marked: Vec<(MermaidKey, Kind, String)> = self
            .mermaid
            .marked_cards()
            .into_iter()
            .filter(|(k, ..)| Some(k) != keep)
            .collect();
        for (key, kind, base) in marked {
            self.mermaid_variant(key, kind, base, None);
        }
    }

    /// Put the keyboard on a diagram card. Its keys are named under it.
    pub(crate) fn focus_diagram(&mut self, key: MermaidKey) {
        self.mermaid.focus = Some(Focus { key, picker: None });
        self.mermaid.view = None;
        self.invalidate_history();
    }

    fn open_picker(&mut self) {
        let Some(focus) = self.mermaid.focus.as_mut() else {
            return;
        };
        let Some(doc) = self.diagram_sel.doc(&focus.key) else {
            self.say("this diagram has no elements to select yet");
            return;
        };
        if doc.elements.is_empty() {
            self.say("this diagram has no elements to select");
            return;
        }
        focus.picker = Some(Picker::default());
        self.refresh_pick_view();
        self.invalidate_history();
    }

    /// Rebuild what the picker draws.
    pub(crate) fn refresh_pick_view(&mut self) {
        let Some(Focus {
            key,
            picker: Some(p),
        }) = self.mermaid.focus.as_ref()
        else {
            self.mermaid.view = None;
            return;
        };
        let Some(doc) = self.diagram_sel.doc(key) else {
            self.mermaid.view = None;
            return;
        };
        let ticked = self.diagram_sel.ticked_in(doc);
        let vis = visible(doc, &p.filter);
        let rows = vis
            .iter()
            .map(|i| {
                let e = &doc.elements[*i];
                Row {
                    n: i + 1,
                    path: e.path.clone(),
                    kind: e.kind,
                    label: e.label.clone(),
                    detail: e.connects.as_ref().map(|(a, b)| format!("{a} -> {b}")),
                    ticked: ticked.contains(&e.path),
                }
            })
            .collect();
        let lineage = doc.lineage.clone();
        let gone = self
            .diagram_sel
            .stored
            .entries
            .iter()
            .filter(|e| e.stale)
            .filter(|e| {
                self.diagram_sel
                    .doc_of(&e.r)
                    .is_some_and(|d| d.lineage == lineage)
            })
            .map(|e| format!("{} {}", e.kind.as_str(), e.label))
            .collect();
        self.mermaid.view = Some(View {
            rows,
            cursor: p.cursor.min(vis.len().saturating_sub(1)),
            total: doc.elements.len(),
            ticked: ticked.len(),
            filter: p.filter.clone(),
            filtering: p.filtering,
            gone,
        });
    }

    /// The keys a focused diagram card owns. Anything else takes the focus off it and goes on.
    pub(crate) fn key_diagram(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        let Some(focus) = self.mermaid.focus.clone() else {
            return ControlFlow::Continue(());
        };
        if self.drawn() != Drawn::Conversation || self.card_in_front() {
            return ControlFlow::Continue(());
        }
        if self.diagram_sel.doc(&focus.key).is_none()
            && self.mermaid.held(&focus.key.0, focus.key.1).is_none()
        {
            self.mermaid.focus = None;
            return ControlFlow::Continue(());
        }
        let reading = matches!(
            k,
            Key::PageUp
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
                | Key::FocusOut
                | Key::Visibility { .. }
                | Key::Background { .. }
                | Key::Notice { .. }
        );
        if reading {
            return ControlFlow::Continue(());
        }
        let Some(picker) = focus.picker else {
            return match k {
                Key::Enter => {
                    self.mermaid.focus = None;
                    self.invalidate_history();
                    self.open_mermaid(&focus.key.0, focus.key.1);
                    ControlFlow::Break(None)
                }
                Key::Char('s') => {
                    self.open_picker();
                    ControlFlow::Break(None)
                }
                Key::Esc => {
                    self.mermaid.focus = None;
                    self.invalidate_history();
                    ControlFlow::Break(None)
                }
                Key::Up | Key::Down => ControlFlow::Continue(()),
                _ => {
                    self.mermaid.focus = None;
                    self.invalidate_history();
                    ControlFlow::Continue(())
                }
            };
        };
        self.key_picker(&focus.key, picker, k);
        ControlFlow::Break(None)
    }

    fn set_picker(&mut self, p: Option<Picker>) {
        if let Some(f) = self.mermaid.focus.as_mut() {
            f.picker = p;
        }
        self.refresh_pick_view();
        self.invalidate_history();
    }

    fn key_picker(&mut self, key: &MermaidKey, mut p: Picker, k: &Key) {
        let Some(doc) = self.diagram_sel.doc(key).cloned() else {
            self.set_picker(None);
            return;
        };
        let vis = visible(&doc, &p.filter);
        if p.filtering {
            match k {
                Key::Char(c) => {
                    p.filter.push(*c);
                    p.cursor = 0;
                }
                Key::Paste(s) => {
                    p.filter.push_str(s.trim());
                    p.cursor = 0;
                }
                Key::Backspace => {
                    p.filter.pop();
                    p.cursor = 0;
                }
                Key::Enter => p.filtering = false,
                Key::Esc => {
                    p.filtering = false;
                    p.filter.clear();
                    p.cursor = 0;
                }
                Key::Up => p.cursor = p.cursor.saturating_sub(1),
                Key::Down => p.cursor = (p.cursor + 1).min(vis.len().saturating_sub(1)),
                _ => {}
            }
            self.set_picker(Some(p));
            return;
        }
        let jumping = matches!(k, Key::Char(c) if c.is_ascii_digit());
        if !jumping {
            p.jump.clear();
        }
        match k {
            Key::Up | Key::Char('k') => p.cursor = p.cursor.saturating_sub(1),
            Key::Down | Key::Char('j') => {
                p.cursor = (p.cursor + 1).min(vis.len().saturating_sub(1))
            }
            Key::Home => p.cursor = 0,
            Key::End => p.cursor = vis.len().saturating_sub(1),
            Key::Char(c) if c.is_ascii_digit() => {
                p.jump.push(*c);
                let n: usize = p.jump.parse().unwrap_or(0);
                match vis.iter().position(|i| i + 1 == n) {
                    Some(at) => p.cursor = at,
                    None => {
                        // A number no row has: start over from this digit.
                        p.jump = c.to_string();
                        let n = c.to_digit(10).unwrap_or(0) as usize;
                        if let Some(at) = vis.iter().position(|i| i + 1 == n) {
                            p.cursor = at;
                        }
                    }
                }
            }
            Key::Char(' ') => {
                if let Some(i) = vis.get(p.cursor) {
                    self.toggle_element(&doc, *i);
                    p.cursor = (p.cursor + 1).min(vis.len().saturating_sub(1));
                }
            }
            Key::Char('a') => {
                let elements: Vec<usize> = vis.clone();
                self.tick_all(&doc, &elements);
            }
            Key::Char('x') => self.clear_doc(&doc),
            Key::Char('/') => {
                p.filtering = true;
            }
            Key::Enter => {
                let n = self.diagram_sel.ticked_in(&doc).len();
                if n == 0
                    && let Some(i) = vis.get(p.cursor)
                {
                    // Enter on an empty selection takes the element under the cursor.
                    self.toggle_element(&doc, *i);
                }
                if self.diagram_sel.live().next().is_some() {
                    self.diagram_sel.stored.attached = true;
                    self.selection_changed();
                    self.say("selection attached - it rides with your next message");
                }
                self.mermaid.focus = None;
                self.refresh_pick_view();
                self.invalidate_history();
                return;
            }
            Key::Esc => {
                self.set_picker(None);
                if let Some(f) = self.mermaid.focus.as_mut() {
                    f.picker = None;
                }
                self.mermaid.focus = None;
                self.invalidate_history();
                return;
            }
            _ => {}
        }
        self.set_picker(Some(p));
    }

    fn toggle_element(&mut self, doc: &Doc, i: usize) {
        let e = &doc.elements[i];
        let r = doc.ref_of(e);
        let key = block::refkey(&r);
        let entries = &mut self.diagram_sel.stored.entries;
        match entries
            .iter()
            .position(|x| !x.stale && block::refkey(&x.r) == key)
        {
            Some(at) => {
                entries.remove(at);
            }
            None => entries.push(Entry {
                r,
                kind: e.kind,
                label: e.label.clone(),
                stale: false,
            }),
        }
        self.selection_changed();
    }

    fn tick_all(&mut self, doc: &Doc, elements: &[usize]) {
        let have = self.diagram_sel.ticked_in(doc);
        for i in elements {
            let e = &doc.elements[*i];
            if have.contains(&e.path) {
                continue;
            }
            self.diagram_sel.stored.entries.push(Entry {
                r: doc.ref_of(e),
                kind: e.kind,
                label: e.label.clone(),
                stale: false,
            });
        }
        self.selection_changed();
    }

    /// `x`: this diagram's entries go, the ones an older version lost with them.
    fn clear_doc(&mut self, doc: &Doc) {
        let key = doc.content_key();
        let lineage = doc.lineage.clone();
        let sel = &self.diagram_sel;
        let keep: Vec<Entry> = sel
            .stored
            .entries
            .iter()
            .filter(|e| {
                content_key(&e.r) != key
                    && !(e.stale && sel.doc_of(&e.r).is_some_and(|d| d.lineage == lineage))
            })
            .cloned()
            .collect();
        self.diagram_sel.stored.entries = keep;
        self.selection_changed();
    }

    /// The person's words with the block after them, when the selection is attached; the
    /// attachment is spent by the send, the selection stays.
    pub(crate) fn with_selection(&mut self, text: String) -> String {
        if !self.diagram_sel.attached() {
            return text;
        }
        let block = self.diagram_sel.block();
        self.diagram_sel.stored.attached = false;
        self.selection_changed();
        block::append_selection_block(&text, &block)
    }

    /// Backspace on an empty composer: an attached selection is detached, and a selection that
    /// is not attached loses its newest chip.
    pub(crate) fn backspace_selection(&mut self) -> bool {
        if !self.editor.text().is_empty() || self.diagram_sel.stored.entries.is_empty() {
            return false;
        }
        if self.diagram_sel.attached() {
            self.diagram_sel.stored.attached = false;
        } else {
            let last = content_key(&self.diagram_sel.stored.entries.last().expect("not empty").r);
            self.diagram_sel
                .stored
                .entries
                .retain(|e| content_key(&e.r) != last);
        }
        self.selection_changed();
        true
    }

    /// The chip line above the composer: what the next message carries, and what went stale.
    pub(crate) fn selection_line(&self, w: usize) -> Vec<String> {
        let chips = self.diagram_sel.chips();
        if chips.is_empty() || w == 0 {
            return Vec::new();
        }
        use rano::render::{Line, Span};
        use rano::style::Role;
        let attached = self.diagram_sel.attached();
        let mut spans = vec![Span::role(
            if attached {
                "◆ attached "
            } else {
                "◇ selected "
            },
            if attached { Role::Strong } else { Role::Faint },
        )];
        for (i, (name, live, stale)) in chips.iter().enumerate() {
            if i > 0 {
                spans.push(Span::role(" · ", Role::Faint));
            }
            if !live.is_empty() {
                spans.push(Span::role(
                    format!("[{} ×]", block::chip_text(live, name)),
                    if attached { Role::Info } else { Role::Plain },
                ));
            }
            if !stale.is_empty() {
                if !live.is_empty() {
                    spans.push(Span::role(" ", Role::Faint));
                }
                spans.push(Span::role(
                    format!(
                        "{} gone{}",
                        struck(&block::count_kinds(stale)),
                        if live.is_empty() {
                            format!(" - {name}")
                        } else {
                            String::new()
                        }
                    ),
                    Role::Faint,
                ));
            }
        }
        let hint = if attached {
            " · ⌫ detaches"
        } else {
            " · not sent · ⌫ clears"
        };
        spans.push(Span::role(hint, Role::Faint));
        let line = Line::new(spans);
        vec![crate::ui::render::row(
            &rano::render::truncate(&line, w),
            self.cfg.palette(),
        )]
    }
}

/// The rows a filter keeps, as indices into the doc's elements: number, path or label.
fn visible(doc: &Doc, filter: &str) -> Vec<usize> {
    let f = filter.trim().to_lowercase();
    (0..doc.elements().len())
        .filter(|i| {
            if f.is_empty() {
                return true;
            }
            let e = &doc.elements[*i];
            (i + 1).to_string() == f
                || e.path.to_lowercase().contains(&f)
                || e.label.to_lowercase().contains(&f)
        })
        .collect()
}
