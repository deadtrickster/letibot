//! What waits on you, folded away: alt-h folds the yellow `WAITING ON YOU` / `PUT AWAY` line and
//! the composer's bottom edge counts what waits instead. A question that arrives after the fold is
//! news, so the line comes back by itself - the fold remembers what it hid, not that it hid.

use super::*;
use crate::app::todos::TODO_ASK;

/// How often the host room's roster is read to name the seat a board question came from: a name
/// changes rarely, and the read is the coordinator's.
pub(crate) const BOARD_ROSTER_MS: u64 = 10_000;

impl App {
    /// Everything the waiting line speaks for, one key each: the operator's own command
    /// blocked on a line, every question or permission card put away in this session, every todo
    /// row's question. What a fold remembers, and what decides that the fold still holds.
    pub(crate) fn waiting_keys(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(p) = self.prompt.as_ref().filter(|_| self.prompt_away) {
            out.push(format!("cmd:{}", p.command));
        }
        for a in &self.away {
            if !a.is_todo() && !a.is_board() && a.session_id == self.session_id {
                out.push(a.decision.req_id.clone());
            }
        }
        for a in self.operator_asks() {
            out.push(format!("{TODO_ASK}{}\u{1f}{}", a.content, a.question));
        }
        out
    }

    /// Whether the waiting line is folded now: a fold holds while everything waiting is
    /// something it hid. A new question, or nothing waiting at all, ends it.
    pub(crate) fn asks_folded(&self) -> bool {
        let Some(hidden) = &self.asks_hidden else {
            return false;
        };
        let now = self.waiting_keys();
        !now.is_empty() && now.iter().all(|k| hidden.contains(k))
    }

    /// The count the bottom edge draws while folded: how many things wait on you.
    pub(crate) fn asks_folded_count(&self) -> Option<usize> {
        self.asks_folded().then(|| self.waiting_keys().len())
    }

    /// Other seats' board questions waiting on their line in this session, oldest first.
    pub(crate) fn board_asks(&self) -> impl Iterator<Item = &AwayCard> {
        self.away
            .iter()
            .filter(|a| a.is_board() && a.session_id == self.session_id)
    }

    /// The seats the board questions waiting here or open in front were asked by, oldest first,
    /// each once.
    fn board_seats(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for seat in self
            .away
            .iter()
            .filter(|a| a.is_board() && a.session_id == self.session_id)
            .filter_map(|a| crate::ui::cards::decision::board_asker(&a.decision))
            .chain(
                self.open
                    .iter()
                    .filter_map(crate::ui::cards::decision::board_asker),
            )
        {
            if !out.contains(&seat) {
                out.push(seat);
            }
        }
        out
    }

    /// A board question names the seat that asked it, and the room's roster is what holds the
    /// handle that seat is printed by; a head that never opened `/rooms` holds no row for it, so
    /// the host room is asked while a question waits unnamed. Once a `BOARD_ROSTER_MS`, since a
    /// roster read is the coordinator's work and a name changes rarely.
    pub(crate) fn board_roster_ask(&mut self) {
        let unnamed = self
            .board_seats()
            .into_iter()
            .any(|seat| self.rooms.seat_handle(seat).is_none());
        if !unnamed || self.now_ms < self.rooms.next_host_roster_ms {
            return;
        }
        self.rooms.next_host_roster_ms = self.now_ms.saturating_add(BOARD_ROSTER_MS);
        self.queued.push(Action::RoomChat {
            op: serde_json::json!({"type": "roster", "room": "host"}),
            id: None,
        });
    }

    /// A board question arrives or is refreshed: it waits on the seat-questions line and never
    /// takes the keyboard. A new one flashes the line once.
    pub(crate) fn park_board_ask(&mut self, d: letibot_sessionlog::view::OpenDecision) {
        if let Some(a) = self.away.iter_mut().find(|a| a.decision.req_id == d.req_id) {
            a.decision = d;
            return;
        }
        self.away.push(AwayCard {
            session_id: self.session_id.clone(),
            decision: d,
            draft: String::new(),
            sel: 0,
            in_field: false,
        });
        self.board_flash_until = self.now_ms + crate::ui::cards::decision::BOARD_FLASH_MS;
    }

    /// Open the oldest board question as the card, with the keys. False when none waits.
    pub(crate) fn open_board_ask(&mut self) -> bool {
        let sid = self.session_id.clone();
        let Some(i) = self
            .away
            .iter()
            .position(|a| a.is_board() && a.session_id == sid)
        else {
            return false;
        };
        let a = self.away.remove(i);
        self.card_field = letibot_ui::editor::Editor::new();
        if !a.draft.is_empty() {
            self.card_field.insert(&a.draft);
        }
        let rows = decision_rows(&a.decision);
        self.sel = a.sel.min(rows.saturating_sub(1));
        self.sel_for = a.decision.req_id.clone();
        self.card_focus = true;
        self.card_in_field = rows == 0 || a.in_field;
        self.open.insert(0, a.decision);
        true
    }

    /// Bring one named card under the eyes. This is what a desktop notice's button does: it opens
    /// the card its notice was sent for and answers nothing - see [`App::notice_arrived`] for why
    /// a toast cannot carry an answer.
    ///
    /// The card may already be the one on the screen (nothing to do), sit behind another card
    /// (which this press does not move: the front card may hold an answer half-written), or be put
    /// away in alt-h's drawer - the case a notice is sent for, since the person is not looking.
    pub(crate) fn surface_card(&mut self, req_id: &str) {
        if self.open.first().is_some_and(|d| d.req_id == req_id) {
            return;
        }
        let Some(i) = self.away.iter().position(|a| a.decision.req_id == req_id) else {
            if self.open.iter().any(|d| d.req_id == req_id) {
                self.say("another card is in front of it — answer that one first");
            } else {
                // The ask was settled or taken down since the notice went out, which is the same
                // edge that retires the toast: this is a press on one that had barely gone stale.
                self.say("nothing is waiting on that card any more");
            }
            return;
        };
        // Out of the drawer before the front card goes into it, so the index in hand stays true.
        let a = self.away.remove(i);
        // What was in front is put away the way alt-h does it, its words and its mark with it:
        // the press asked for a different card, and nothing of the first is lost.
        self.stash_front_card();
        self.card_field = letibot_ui::editor::Editor::new();
        if !a.draft.is_empty() {
            self.card_field.insert(&a.draft);
        }
        let rows = decision_rows(&a.decision);
        self.sel = a.sel.min(rows.saturating_sub(1));
        self.sel_for = a.decision.req_id.clone();
        self.card_focus = true;
        self.card_in_field = rows == 0 || a.in_field;
        self.open.insert(0, a.decision);
    }

    /// alt-h: a board question's card closes back onto its line; with none open and one waiting,
    /// the oldest opens; otherwise fold what waits on you away, or bring it back.
    pub(crate) fn alt_h(&mut self) {
        if self
            .open
            .first()
            .is_some_and(|d| crate::ui::cards::decision::is_board_ask(&d.req_id))
        {
            self.stash_front_card();
            return;
        }
        if self.card_up().is_none() && self.open.is_empty() && self.open_board_ask() {
            return;
        }
        self.toggle_asks_folded();
    }

    /// The seat-questions line: one row, the count and the key, loud for a moment after a new one.
    pub(crate) fn board_line(&self, w: usize) -> Vec<String> {
        let n = self.board_asks().count();
        if n == 0 {
            return Vec::new();
        }
        let front = self
            .open
            .first()
            .is_some_and(|d| crate::ui::cards::decision::is_board_ask(&d.req_id));
        let said = if front {
            crate::i18n::tf("card.board_more", &[("n", &n.to_string())])
        } else {
            crate::i18n::count("card.board_line", n)
        };
        let role = if self.now_ms < self.board_flash_until {
            rano::style::Role::Attention
        } else {
            rano::style::Role::Pending
        };
        let line = rano::agent::text::one(rano::agent::text::trim_to(&said, w), role);
        crate::ui::rows::text_rows(&[line], self.cfg.palette())
    }

    /// alt-h - fold what waits on you away, or bring it back.
    ///
    /// Folding says nothing. The whole point of the fold is the line it takes off the screen, and
    /// the 12-24 sweep measured the old sentence as LONGER than the line it replaced - the fold
    /// saved no space. The composer's edge is the record while folded: it counts them and names
    /// the key that brings them back, in the place the eye is already looking.
    pub(crate) fn toggle_asks_folded(&mut self) {
        if self.asks_folded() {
            self.asks_hidden = None;
            return;
        }
        let keys = self.waiting_keys();
        if keys.is_empty() {
            self.say("nothing is waiting on you");
            return;
        }
        self.asks_hidden = Some(keys);
    }

    /// `/asks`: every question waiting on you, whole, answering none - the cards put away,
    /// then the todo rows' questions, each with its options.
    pub(crate) fn asks_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(p) = self.prompt.as_ref().filter(|_| self.prompt_away) {
            out.push(format!("your command is waiting: `{}`", p.command.trim()));
            if let Some(q) = &p.question {
                out.push(format!("  asks \"{}\"", q.trim()));
            }
            out.push(String::new());
        }
        for a in self
            .away
            .iter()
            .filter(|a| !a.is_todo() && a.session_id == self.session_id)
        {
            let d = &a.decision;
            let kind = if d.kind == "question" {
                "question"
            } else {
                "permission"
            };
            out.push(format!("{kind}, put away: \"{}\"", d.summary.trim()));
            if !d.target.trim().is_empty() {
                out.push(format!("  on {}", d.target.trim()));
            }
            for c in &d.choices {
                out.push(format!("  · {}", c.trim()));
            }
            if let Some(at) = d.deadline {
                out.push(format!(
                    "  {} left",
                    crate::ui::status::time_left(at.saturating_sub(self.now_ms))
                ));
            }
            out.push(String::new());
        }
        for a in self.operator_asks() {
            out.push(format!(
                "on `{}`: \"{}\"",
                letibot_sessionlog::event::todo_title(&a.content),
                a.question.trim()
            ));
            for o in &a.options {
                out.push(format!("  · {}", o.trim()));
            }
            out.push(String::new());
        }
        if out.is_empty() {
            out.push("nothing is waiting on you".into());
        } else {
            out.push("alt-a answers the first · alt-h folds the line away".into());
        }
        out
    }
}
