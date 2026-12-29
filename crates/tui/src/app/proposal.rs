//! Proposals in the TUI: the card, its draft in the editor pane, and the keys. What a proposal is
//! and the bytes its Done sends are `letibot_wire::proposal`'s, the same ones letichat sends.
//! A head that sent an edit keeps the version locally only until its own row arrives.

use super::*;
use letibot_transcript::{TranscriptItem, UserPart};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[cfg(test)]
pub(crate) use letibot_wire::proposal::{Edit, EditAction, ProposalKind as PKind};
pub(crate) use letibot_wire::proposal::{
    Meta, done, edit_line, fold, is_proposal_lang, parse_meta, restore, versions_in,
};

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
    /// Where this head's drafts go; `None` is [`draft_dir`]. A test names its own.
    pub(crate) draft_dir: Option<PathBuf>,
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
            | Key::FocusOut
            // The terminal talking about itself is not a key aimed at the composer, and a report
            // arriving over a focused card must not take the focus off it. The answer about one of
            // this head's desktop notices is the same kind of arrival.
            | Key::Visibility { .. }
            | Key::Notice { .. } => ControlFlow::Continue(()),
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
        let dir = self.proposals.draft_dir.clone().unwrap_or_else(draft_dir);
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
