//! The harness's half of `pending_intent` (`letibot_tokencore::store::intents`): which rows this
//! session's transcript is the delivery of an intent, and the mark each carries into the store. A
//! mark is written in the commit that stores its row, so a daemon that dies between the two writes
//! neither - see [`Marks`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use letibot_tokencore::store::IntentKind;
use letibot_transcript::{Speaker, TranscriptItem, UserPart};
use serde::{Deserialize, Serialize};

use super::Harness;
use super::children::message_from_a_session;

/// What a `message` intent carries: who said it, what, and when they said it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagePayload {
    pub from: String,
    pub text: String,
    pub sent_ms: u64,
}

/// One row that is a delivery: its words, and the intents it closes when the store takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub text: String,
    pub ids: Vec<i64>,
}

/// The line between two messages of one delivery: the index, the hour the message was sent and who
/// sent it, so a child reading three at once can tell them apart and answer each.
pub fn separator(index: usize, of: usize, sent_ms: u64, from: &str, mine: Option<&str>) -> String {
    let who = if mine == Some(from) {
        "the parent".to_string()
    } else {
        format!("session `{from}`")
    };
    format!(
        "--- message {index} of {of}, {}, from {who} ---",
        hh_mm(sent_ms)
    )
}

/// The messages a session reads in one delivery, as one row. One message is the row the live door
/// writes ([`message_from_a_session`]); more are each behind their separator, in the order sent.
pub fn one_row(messages: &[MessagePayload], mine: Option<&str>) -> String {
    if messages.len() == 1 {
        return message_from_a_session(&messages[0].from, &messages[0].text, mine);
    }
    let of = messages.len();
    let mut text = String::new();
    for (i, m) in messages.iter().enumerate() {
        text.push_str(&separator(i + 1, of, m.sent_ms, &m.from, mine));
        text.push('\n');
        text.push_str(&m.text);
        if i + 1 < of {
            text.push('\n');
        }
    }
    text
}

/// `HH:MM` in this box's zone, for a separator; empty when the clock cannot be read.
fn hh_mm(ms: u64) -> String {
    let secs = (ms / 1000) as libc::time_t;
    // SAFETY: `localtime_r` writes into `tm` and reads `secs`, both owned here; the `_r` form keeps
    // no shared static, and the daemon runs many threads.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    if !ok {
        return String::new();
    }
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

/// The words of a row the harness itself speaks as an agent's: a parent's message, a notice.
fn agent_text(item: &TranscriptItem) -> Option<String> {
    match item {
        TranscriptItem::User {
            speaker: Speaker::Agent,
            parts,
        } => match parts.first() {
            Some(UserPart::Text { text }) => Some(text.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// A row the ENGINE will append, by its words, and the intents it delivers: the claim a mid-turn
/// `Message` with an intent behind it registers, matched when the row is stored.
pub(crate) type Claim = (String, Vec<i64>);

/// The claims every [`super::HubSteering`] of one harness shares - `held`'s reason: one built per
/// round must not own them.
pub(crate) type Claims = Arc<Mutex<VecDeque<Claim>>>;

/// Which rows of this session deliver which pending intents. Two ways in, because a row reaches
/// the transcript by two doors: the harness appends its own rows and knows their index, and the
/// engine appends what steering took, whose index nobody knows then - claimed by its words.
#[derive(Debug, Default)]
pub(crate) struct Marks {
    /// `(row index, ids)`: a row the harness appends, by its index in the session.
    exact: Vec<(usize, Vec<i64>)>,
    /// The claims a `HubSteering` registers, shared with every one this harness builds.
    by_text: Claims,
    /// Rows the next turn appends after its words, each with the ids it delivers.
    after: Vec<Claim>,
    /// The ids the next words row delivers.
    words: Vec<i64>,
}

impl Marks {
    /// The claims a `HubSteering` registers a mid-turn message under.
    pub(crate) fn claims(&self) -> Claims {
        self.by_text.clone()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.exact.is_empty()
            && self.after.is_empty()
            && self.words.is_empty()
            && self
                .by_text
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    /// The marks for rows `[from, to)` of `items`: each row's ids by `seq`, and the claims those rows
    /// settle - [`Self::stored`] takes the same claims back out. A claim settles one row, so two rows
    /// of the same words settle two claims in order.
    fn matched(
        &self,
        from: usize,
        to: usize,
        items: &[TranscriptItem],
    ) -> (Vec<(u32, i64)>, Vec<Claim>) {
        let mut marks = Vec::new();
        for (row, ids) in &self.exact {
            if *row >= from && *row < to {
                marks.extend(ids.iter().map(|id| (*row as u32, *id)));
            }
        }
        let mut settled = Vec::new();
        let by_text = self.by_text.lock().unwrap_or_else(|e| e.into_inner());
        let mut taken = vec![false; by_text.len()];
        for (i, item) in items
            .iter()
            .enumerate()
            .take(to.min(items.len()))
            .skip(from)
        {
            let Some(text) = agent_text(item) else {
                continue;
            };
            let Some(at) = by_text
                .iter()
                .enumerate()
                .position(|(n, (t, _))| !taken[n] && *t == text)
            else {
                continue;
            };
            taken[at] = true;
            let (_, ids) = &by_text[at];
            marks.extend(ids.iter().map(|id| (i as u32, *id)));
            settled.push((text, ids.clone()));
        }
        (marks, settled)
    }

    /// The marks rows `[from, to)` carry into the store.
    pub(crate) fn marks_for(
        &self,
        from: usize,
        to: usize,
        items: &[TranscriptItem],
    ) -> Vec<(u32, i64)> {
        if self.is_empty() {
            return Vec::new();
        }
        self.matched(from, to, items).0
    }

    /// Rows `[from, to)` are stored, so their claims are spent: a retried chunk is marked from
    /// what is still claimed, and a claim is never spent twice.
    pub(crate) fn stored(&mut self, from: usize, to: usize, items: &[TranscriptItem]) {
        if self.is_empty() {
            return;
        }
        let (_, settled) = self.matched(from, to, items);
        self.exact.retain(|(row, _)| *row < from || *row >= to);
        let mut by_text = self.by_text.lock().unwrap_or_else(|e| e.into_inner());
        for (text, ids) in settled {
            if let Some(at) = by_text.iter().position(|(t, i)| *t == text && *i == ids) {
                by_text.remove(at);
            }
        }
    }
}

impl Harness {
    /// The messages sent to this session while nothing could hear it - to a child still starting,
    /// or to one whose daemon died before its turn ended - as the one row that delivers them.
    /// `None` when nothing is open, and for a session with no store.
    pub(crate) fn pending_messages(&self) -> Option<Delivery> {
        let store = self.store.as_ref()?;
        let open = store
            .open_intents(&self.cfg.session_id, IntentKind::Message)
            .ok()?;
        let messages: Vec<MessagePayload> = open
            .iter()
            .filter_map(|i| serde_json::from_str(&i.payload).ok())
            .collect();
        if messages.is_empty() {
            return None;
        }
        Some(Delivery {
            text: one_row(&messages, self.cfg.parent_session_id.as_deref()),
            ids: letibot_tokencore::store::ids_of(&open),
        })
    }

    /// [`Self::pending_messages`] queued for the next turn: after its words, each message marked
    /// in the commit that stores the row. A child's start, where nothing else would read them.
    pub(crate) fn deliver_what_was_kept(&mut self) {
        if let Some(d) = self.pending_messages() {
            self.intents.after.push((d.text, d.ids));
        }
    }

    /// The words the next turn opens with deliver `intent` ([`Self::parents_message_turn`]).
    pub(crate) fn words_deliver(&mut self, intent: Option<i64>) {
        self.intents.words = intent.into_iter().collect();
    }

    /// The opening rows of a turn, with what they deliver recorded against their indices: the words
    /// (its last row before this) deliver the intents the door named, and what was kept goes after
    /// them as the harness's own rows. Called by `submit_items_then`, where the order is final.
    pub(crate) fn append_what_was_kept_after(&mut self, items: &mut Vec<TranscriptItem>) {
        let base = self.session.items.len();
        let words = std::mem::take(&mut self.intents.words);
        if !words.is_empty() && !items.is_empty() {
            self.intents.exact.push((base + items.len() - 1, words));
        }
        for (text, ids) in std::mem::take(&mut self.intents.after) {
            self.intents.exact.push((base + items.len(), ids));
            items.push(TranscriptItem::User {
                speaker: Speaker::Agent,
                parts: vec![UserPart::Text { text }],
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(from: &str, text: &str, sent_ms: u64) -> MessagePayload {
        MessagePayload {
            from: from.into(),
            text: text.into(),
            sent_ms,
        }
    }

    fn user(text: &str) -> TranscriptItem {
        TranscriptItem::User {
            speaker: Speaker::Agent,
            parts: vec![UserPart::Text { text: text.into() }],
        }
    }

    #[test]
    fn one_message_is_the_live_row_and_more_are_separated_in_order() {
        let mine = Some("s-parent");
        assert_eq!(
            one_row(&[m("s-parent", "stop", 0)], mine),
            "[parent] stop",
            "a single kept message reads as a live one does"
        );
        let sent = 1_761_900_000_000;
        let row = one_row(
            &[
                m("s-parent", "first", sent),
                m("s-parent", "second", sent + 60_000),
            ],
            mine,
        );
        let first = separator(1, 2, sent, "s-parent", mine);
        let second = separator(2, 2, sent + 60_000, "s-parent", mine);
        assert_eq!(row, format!("{first}\nfirst\n{second}\nsecond"), "{row}");
        assert!(
            first.starts_with("--- message 1 of 2, ") && first.ends_with(", from the parent ---")
        );
        assert!(
            separator(1, 1, sent, "s-peer", mine).ends_with("from session `s-peer` ---"),
            "a sender that is not the parent is named by its id"
        );
        assert!(hh_mm(sent).contains(':'), "the hour is read, not invented");
    }

    #[test]
    fn a_mark_rides_the_row_it_was_claimed_for_and_is_spent_once() {
        let mut marks = Marks::default();
        // The harness's own row: by index, before the row exists.
        marks.exact.push((3, vec![7]));
        let items = vec![
            user("a"),
            user("b"),
            user("c"),
            user("the words"),
            user("after"),
        ];
        assert_eq!(marks.marks_for(0, 3, &items), Vec::<(u32, i64)>::new());
        assert_eq!(marks.marks_for(3, 5, &items), vec![(3, 7)]);
        marks.stored(0, 3, &items);
        assert_eq!(
            marks.marks_for(3, 5, &items),
            vec![(3, 7)],
            "not stored yet"
        );
        marks.stored(3, 5, &items);
        assert!(marks.exact.is_empty(), "stored, so spent");

        // A row the engine appends mid-turn: by words, and two of the same words settle two claims
        // in order.
        let claims = marks.claims();
        claims.lock().unwrap().extend([
            ("[parent] same".to_string(), vec![11]),
            ("[parent] same".to_string(), vec![12]),
        ]);
        let items = vec![user("x"), user("[parent] same"), user("[parent] same")];
        assert_eq!(marks.marks_for(0, 3, &items), vec![(1, 11), (2, 12)]);
        marks.stored(0, 2, &items);
        assert_eq!(
            marks.marks_for(2, 3, &items),
            vec![(2, 12)],
            "the first row's claim is spent, the second's waits for its row"
        );
    }
}
