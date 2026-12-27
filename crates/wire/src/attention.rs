//! The deep link of an attention item: the one object a push carries so a client lands on the
//! exact place (`docs/design/attention-inbox.md`). head-api writes it into each item of
//! `GET /v1/attention`; the TUI reads it back; letichat's TypeScript table for it is generated
//! when that package lands.

use serde::{Deserialize, Serialize};

/// The kind words an item and its target share, in the order the list spells them.
pub const KINDS: [&str; 4] = ["card", "blocker", "board", "notice"];

/// The place an item opens. Every key is on the wire; the ones a kind does not use are `null`,
/// so a client never branches on which key happens to be there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// `card`, `blocker`, `board` or `notice`: the item's own `kind`, repeated, so a hub can
    /// hand a target on without its client reading the item.
    pub kind: String,
    /// The session to open: a `card`'s and a `notice`'s.
    pub session: Option<String>,
    /// The card to put in front, by `req_id`: a `card`'s.
    pub card: Option<String>,
    /// The room a `blocker` stands in.
    pub room: Option<String>,
    /// The `blocker`'s line; its thread is where the answer goes.
    pub seq: Option<u64>,
    /// The seat whose board holds the row, by its stable id: a `board`'s.
    pub seat: Option<String>,
    /// The row's words: a `board`'s. The question is the item's `body`.
    pub row: Option<String>,
    /// The box the item is on.
    #[serde(rename = "box")]
    pub box_name: String,
}

impl Target {
    fn of_kind(kind: &str, box_name: &str) -> Target {
        Target {
            kind: kind.into(),
            session: None,
            card: None,
            room: None,
            seq: None,
            seat: None,
            row: None,
            box_name: box_name.into(),
        }
    }

    /// A card to put in front of a session, by `req_id`.
    pub fn card(session: &str, req_id: &str, box_name: &str) -> Target {
        let mut t = Self::of_kind("card", box_name);
        t.session = Some(session.into());
        t.card = Some(req_id.into());
        t
    }

    /// A `blocker` line: the room and its `seq`.
    pub fn blocker(room: &str, seq: u64, box_name: &str) -> Target {
        let mut t = Self::of_kind("blocker", box_name);
        t.room = Some(room.into());
        t.seq = Some(seq);
        t
    }

    /// A board row waiting on the operator: the seat's id and the row's words.
    pub fn board(seat: &str, row: &str, box_name: &str) -> Target {
        let mut t = Self::of_kind("board", box_name);
        t.seat = Some(seat.into());
        t.row = Some(row.into());
        t
    }

    /// Provider trouble standing on a session: the session to open.
    pub fn notice(session: &str, box_name: &str) -> Target {
        let mut t = Self::of_kind("notice", box_name);
        t.session = Some(session.into());
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_round_trips_with_every_key_on_the_wire() {
        for t in [
            Target::card("s-1", "req-1", "lab2x1"),
            Target::blocker("project/a156c9c34c8e", 412, "lab2x1"),
            Target::board("lab2x1/cc-2e4a9c1b", "Ship the card dock", "lab2x1"),
            Target::notice("s-2", "lab2x1"),
        ] {
            let v = serde_json::to_value(&t).expect("a contract serialises");
            let mut keys: Vec<&str> = v
                .as_object()
                .expect("an object")
                .keys()
                .map(String::as_str)
                .collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                [
                    "box", "card", "kind", "room", "row", "seat", "seq", "session"
                ],
                "{t:?}"
            );
            let back: Target = serde_json::from_value(v.clone()).expect("reads back");
            assert_eq!(back, t);
            // The keys the kind does not use are null, not absent.
            for (k, used) in [
                ("session", t.session.is_some()),
                ("card", t.card.is_some()),
                ("room", t.room.is_some()),
                ("seq", t.seq.is_some()),
                ("seat", t.seat.is_some()),
                ("row", t.row.is_some()),
            ] {
                assert_eq!(v[k].is_null(), !used, "{t:?}: {k}");
            }
        }
    }

    #[test]
    fn every_kind_has_its_constructor_and_the_kind_words_are_the_list_s() {
        let made = [
            Target::card("s", "r", "b"),
            Target::blocker("host", 1, "b"),
            Target::board("seat", "row", "b"),
            Target::notice("s", "b"),
        ];
        for (t, kind) in made.iter().zip(KINDS) {
            assert_eq!(t.kind, kind);
        }
    }
}
