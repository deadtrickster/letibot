//! The selection a daemon keeps for every head of the session (S13): read once when the session
//! is loaded, written whole at the rev this head last read, and replaced whenever another head
//! writes. A daemon too old for it leaves the file store in charge.
//!
//! The file a head kept before is read once: when the daemon has nothing yet, its entries become
//! the daemon's first write, and either way the file is removed once the daemon has answered.

use super::*;
use letibot_sessionlog::protocol::SELECTION_SINCE;

/// Where this head is with the daemon's copy.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    /// `GetSelection` is out and unanswered.
    asked: bool,
    /// The daemon answered: it keeps the selection, and writes go to it.
    on: bool,
    /// This head's write the daemon has not answered yet.
    in_flight: Option<String>,
    /// A change made while a write or the first read was out, sent once it is answered.
    dirty: bool,
    next: u64,
}

impl Shared {
    /// Writes go to the daemon, or wait for its first answer.
    pub(crate) fn keeps_it(&self) -> bool {
        self.on || self.asked
    }
}

impl State {
    /// Read the daemon's copy again at the next pump: a new attachment may face another daemon.
    pub(crate) fn reattached(&mut self) {
        self.shared = Shared::default();
    }

    /// Replace the selection with the daemon's, then carry its entries onto the newest card of
    /// each diagram, as a scan would have.
    fn adopt(&mut self, rev: u64, json: Option<&str>) -> bool {
        self.stored = json
            .and_then(|j| serde_json::from_str::<Stored>(j).ok())
            .unwrap_or_default();
        self.stored.rev = rev;
        self.reanchor_all()
    }

    fn reanchor_all(&mut self) -> bool {
        let mut next: Vec<Option<usize>> = vec![None; self.docs.len()];
        for j in 0..self.docs.len() {
            if let Some(i) = Self::predecessor(&self.docs[..j], &self.docs[j]) {
                next[i] = Some(j);
            }
        }
        let mut changed = false;
        for e in self.stored.entries.iter_mut().filter(|e| !e.stale) {
            let Some(mut i) =
                e.r.container
                    .card()
                    .and_then(|k| self.by_key.get(&k).copied())
            else {
                continue;
            };
            while let Some(j) = next[i] {
                changed = true;
                match reanchor(&e.r, &self.docs[j]) {
                    Some(r) => e.r = r,
                    None => {
                        e.stale = true;
                        break;
                    }
                }
                i = j;
            }
        }
        changed
    }

    fn forget_file(&self, session: &str) {
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_file(file_of(dir, session));
        }
    }
}

impl App {
    /// Ask a daemon that keeps selections for this session's, once per load. A head that may send
    /// nothing - one whose daemon is an older build and which nobody attached anyway - does not ask:
    /// the read would be refused, and a later `ctrl-^` asks on the next pass.
    pub(super) fn ask_shared_selection(&mut self) {
        let locked = self.skew_locked();
        let s = &mut self.diagram_sel.shared;
        if s.asked || s.on || locked || self.daemon_protocol.unwrap_or(0) < SELECTION_SINCE {
            return;
        }
        s.asked = true;
        self.queued.push(Action::GetSelection);
    }

    /// Send the selection as it stands, unless a write or the first read is still out.
    pub(super) fn push_shared_selection(&mut self) {
        let sel = &mut self.diagram_sel;
        if sel.shared.asked || sel.shared.in_flight.is_some() {
            sel.shared.dirty = true;
            return;
        }
        sel.shared.next += 1;
        let id = format!("sel-{}", sel.shared.next);
        let selection = if sel.stored.entries.is_empty() {
            None
        } else {
            serde_json::to_string(&sel.stored).ok()
        };
        sel.shared.in_flight = Some(id.clone());
        self.queued.push(Action::SetSelection {
            id,
            base_rev: sel.stored.rev,
            selection,
        });
    }

    /// The daemon's `Selection`: the answer to this head's read or write, or another head's write.
    pub(crate) fn on_shared_selection(
        &mut self,
        rev: u64,
        selection: Option<String>,
        request: Option<String>,
        stale: bool,
    ) {
        let sel = &mut self.diagram_sel;
        let send;
        if sel.shared.asked && request.is_none() {
            sel.shared.asked = false;
            sel.shared.on = true;
            let session = self.session_id.clone();
            sel.forget_file(&session);
            let kept = !sel.stored.entries.is_empty();
            if rev == 0 && selection.is_none() && kept {
                sel.stored.rev = 0;
                send = true;
            } else {
                let moved = sel.adopt(rev, selection.as_deref());
                send = std::mem::take(&mut sel.shared.dirty) || moved;
            }
        } else if !sel.shared.on {
            return;
        } else if request.is_some() && request == sel.shared.in_flight {
            sel.shared.in_flight = None;
            if stale {
                sel.shared.dirty = false;
                send = sel.adopt(rev, selection.as_deref());
            } else {
                sel.stored.rev = rev;
                send = std::mem::take(&mut sel.shared.dirty);
            }
        } else if rev > sel.stored.rev && sel.shared.in_flight.is_none() {
            send = sel.adopt(rev, selection.as_deref());
        } else {
            // A write of this head is out and will come back stale with this copy, or this is a
            // copy already read.
            return;
        }
        if send {
            self.diagram_sel.settle();
            self.push_shared_selection();
        }
        self.refresh_pick_view();
        self.invalidate_history();
    }
}
