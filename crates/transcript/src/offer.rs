//! What an offer line offered: the metadata of a [`NoticeKind::Offer`] row, kept in its `facts`,
//! which no renderer sends. Heads draw the offer card from it, and read off the rows after it
//! whether the model took it up.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{NoticeKind, OfferKind, ToolCall, TranscriptItem};

/// How much of a body rides on the row, so a store does not grow by a whole note each offer.
const BODY_MAX: usize = 6_000;

/// The `kind` word of the facts, beside a monitor's own.
const FACTS_KIND: &str = "offer";

/// One offer, as its row carries it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Offered {
    #[serde(deserialize_with = "crate::tolerant::offer_kind")]
    pub offer: OfferKind,
    /// The skill's name, the note's path, the todo row's words, the commit, the past turn.
    pub target: String,
    /// The card's headline, without the take-up mark.
    pub title: String,
    pub score: f64,
    /// What a click opens under the line itself. Empty when the line says it all.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
}

impl Offered {
    /// The row: `text` is what the model is sent, and nothing else on it is.
    pub fn row(self, text: String) -> TranscriptItem {
        let mut facts = serde_json::to_value(&self).unwrap_or_default();
        facts["kind"] = FACTS_KIND.into();
        TranscriptItem::Notice {
            kind: NoticeKind::Offer,
            text,
            facts: Some(facts),
        }
    }

    /// The offer a row carries, or `None` for any other row.
    pub fn of(item: &TranscriptItem) -> Option<Offered> {
        let TranscriptItem::Notice {
            kind: NoticeKind::Offer,
            facts: Some(facts),
            ..
        } = item
        else {
            return None;
        };
        Offered::deserialize(facts).ok()
    }

    /// `body`, cut to what a row keeps.
    pub fn with_body(mut self, body: &str) -> Offered {
        let cut = (0..=BODY_MAX.min(body.len()))
            .rev()
            .find(|&i| body.is_char_boundary(i))
            .unwrap_or(0);
        self.body = body[..cut].to_string();
        if cut < body.len() {
            self.body.push_str("\n[cut]");
        }
        self
    }

    /// The word for a take-up, when `later` - the rows after this one - holds the call that is one.
    pub fn mark<'a>(
        &self,
        later: impl IntoIterator<Item = &'a TranscriptItem>,
    ) -> Option<&'static str> {
        later.into_iter().find_map(|item| match item {
            TranscriptItem::Assistant { tool_calls, .. } => {
                tool_calls.iter().find_map(|c| self.taken_by(c))
            }
            _ => None,
        })
    }

    /// The word for a take-up, when `call` is one: a skill's load, a note's read.
    pub fn taken_by(&self, call: &ToolCall) -> Option<&'static str> {
        match self.offer {
            OfferKind::Skill => {
                (loaded_of(call).as_deref() == Some(self.target.as_str())).then_some("loaded")
            }
            OfferKind::Note => read_of(call)
                .is_some_and(|p| same_note(&p, Path::new(&self.target)))
                .then_some("read"),
            OfferKind::Todo | OfferKind::Done | OfferKind::Recall | OfferKind::Shadow => None,
            // A kind this build has no word for has no take-up this build can name.
            OfferKind::Unknown => None,
        }
    }
}

/// The skill a tool call would put into the conversation: a `skill` load's `name`. Deliberately
/// narrow, and for the notes' reason - a `find` that named it was a search, not a use.
pub fn loaded_of(call: &ToolCall) -> Option<String> {
    if call.name != "skill" {
        return None;
    }
    let args: serde_json::Value = serde_json::from_str(&call.arguments).ok()?;
    match args.get("action").and_then(|v| v.as_str()) {
        Some("load") => args.get("name").and_then(|v| v.as_str()).map(String::from),
        _ => None,
    }
}

/// The note a tool call would put into the conversation - `read`'s `path`, or a `notes` read's
/// `path`/`name`. Deliberately narrow: `grep`, `search` and `glob` can mention a note without
/// opening it, and counting those would make the ratio measure interest rather than use.
pub fn read_of(call: &ToolCall) -> Option<PathBuf> {
    let args: serde_json::Value = serde_json::from_str(&call.arguments).ok()?;
    match call.name.as_str() {
        "read" => args.get("path").and_then(|v| v.as_str()).map(PathBuf::from),
        "notes" => {
            if args.get("action").and_then(|v| v.as_str()) != Some("read") {
                return None;
            }
            args.get("path")
                .or_else(|| args.get("name"))
                .and_then(|v| v.as_str())
                .map(PathBuf::from)
        }
        _ => None,
    }
}

/// Whether two spellings name the same note: the path a call carries may be absolute
/// workspace-relative, or a bare name, so the comparison is by trailing components. Two notes with
/// the same file name in two sources are *not the same note* when both paths are absolute.
pub fn same_note(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if a.is_absolute() && b.is_absolute() {
        return false;
    }
    // `.md` optional on either side: the `notes` tool takes a bare stem and the offer names the
    // file, so `the-offer-and-the-tail` and `/notes/proj/the-offer-and-the-tail.md` are one.
    let norm = |p: &Path| p.display().to_string().trim_end_matches(".md").to_string();
    let (a, b) = (norm(a), norm(b));
    a == b || a.ends_with(&format!("/{b}")) || b.ends_with(&format!("/{a}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(offer: OfferKind, target: &str) -> Offered {
        Offered {
            offer,
            target: target.into(),
            title: format!("offered: {target}"),
            score: 0.41,
            body: String::new(),
        }
    }

    fn calls(name: &str, arguments: &str) -> TranscriptItem {
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "c".into(),
                name: name.into(),
                arguments: arguments.into(),
            }],
            truncated: false,
        }
    }

    #[test]
    fn the_row_gives_back_its_offer_after_a_store_round_trip() {
        let o = offered(OfferKind::Skill, "rust-skills").with_body("Run clippy.");
        let json = serde_json::to_string(&o.clone().row("[skill offer] x".into())).unwrap();
        let back: TranscriptItem = serde_json::from_str(&json).unwrap();
        assert_eq!(Offered::of(&back), Some(o));
    }

    #[test]
    fn a_take_up_is_read_off_the_rows_after_it() {
        let skill = offered(OfferKind::Skill, "rust-skills");
        let load = calls("skill", r#"{"action":"load","name":"rust-skills"}"#);
        let find = calls("skill", r#"{"action":"find","name":"rust-skills"}"#);
        assert_eq!(skill.mark([&find, &load]), Some("loaded"));
        assert_eq!(skill.mark([&find]), None);
        let note = offered(OfferKind::Note, "/n/build.md");
        assert_eq!(
            note.mark([&calls("notes", r#"{"action":"read","name":"build"}"#)]),
            Some("read")
        );
        assert_eq!(note.mark([&load]), None);
    }

    #[test]
    fn a_long_body_is_cut_on_a_character() {
        let o = offered(OfferKind::Note, "n").with_body(&"é".repeat(BODY_MAX));
        assert!(o.body.ends_with("\n[cut]"));
        assert!(o.body.len() < BODY_MAX + 10);
    }
}
