//! A skill, note, todo, commit or past turn offered to the model, drawn as ONE faint line with its
//! body one click away. The row is the line the model was sent (`NoticeKind::Offer`) and the card is
//! its metadata; `TranscriptItem::Offer` is a shadow's record, or an offer in an older transcript.
//!
//! ```text
//! skill offered: rust-skills (0.41) · loaded · click for details
//! note offered: build.md (0.33) · click for details
//! ```

use letibot_sessionlog::view::SnapshotItem;
use letibot_transcript::OfferKind;
use letibot_transcript::offer::Offered;
use rano::style::Role;

use crate::ui::render::{trim_to, visible_width};
use crate::ui::transcript::line_cards::{CLICK, Card, CardLine};

/// The card for an offer row: its headline, the lead accented, the popup titled by the headline.
pub(crate) fn offer_card(kind: OfferKind, title: &str) -> Card {
    let lead = match kind {
        OfferKind::Skill => "skill offered",
        OfferKind::Note => "note offered",
        OfferKind::Todo => "todo offered",
        OfferKind::Done => "done offered",
        OfferKind::Recall => "recall offered",
        // The row's own `shadow · ` label says it; the line goes on from there.
        OfferKind::Shadow => "",
        // A kind this build has no word for is drawn as the plain line the row kept, with no lead
        // word claimed for it.
        OfferKind::Unknown => "offered",
    };
    let head = title.lines().next().unwrap_or("").trim();
    let head = match kind {
        OfferKind::Shadow => head.strip_prefix("shadow ").unwrap_or(head),
        _ => head,
    };
    Card::new(
        format!("{head} · {CLICK}"),
        0,
        lead,
        Role::Faint,
        head.to_string(),
    )
}

/// The take-up's word for the offer at row `k`, read off the rows after it.
pub(crate) fn mark_at(items: &[SnapshotItem], k: usize) -> Option<&'static str> {
    Offered::of(items.get(k)?.item.as_ref()?)?
        .mark(items[k + 1..].iter().filter_map(|it| it.item.as_ref()))
}

/// The offer's one line in `cols`. The mark is kept whole and the headline gives up the columns: a
/// long note name would otherwise hide that the note was read.
pub(crate) fn offer_line(o: &Offered, mark: Option<&str>, cols: usize) -> CardLine {
    let room = cols.saturating_sub(mark.map_or(0, |m| visible_width(m) + 3));
    let head = o.title.lines().next().unwrap_or("").trim();
    offer_card(o.offer, &marked(&trim_to(head, room), mark)).cut(cols)
}

/// An offer's headline with its take-up mark.
pub(crate) fn marked(title: &str, mark: Option<&str>) -> String {
    match mark {
        Some(word) => format!("{title} · {word}"),
        None => title.to_string(),
    }
}
