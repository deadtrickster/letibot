//! Background runs: a stretch of harness notices between two turns, drawn as ONE line with its
//! counts, the rows a click or `alt-u` opens in place.
//!
//! letichat folds the same rows the same way (`background.ts` and `BackgroundGroup.tsx` under
//! `client/src/components/Chat/Messages/Content/` on the fork): a run opens on a notice and takes
//! the notices and the rows that draw nothing after it; a reply, a prompt, a call or a card ends
//! it; a lone notice is left as it is, since one line needs no fold. The words are its words:
//! `N background updates · n room · n monitor · n <daemon tag> · n note`, each kind counted once,
//! in the order first seen, and the total is the notes in the run.
//!
//! One rule differs, and it is the operator's: a model's reply is never folded - not even the
//! no-op answer letichat takes into the run (`Nothing pending.`) - so here a reply ENDS it.

use crate::ui::render::{RenderConfig, row_strings, trim_to, visible_width};
use letibot_sessionlog::view::SnapshotItem;
use letibot_transcript::{NoticeKind, Speaker, TranscriptItem};
use rano::render::{Line, Span};
use rano::style::Role;

/// The tags a daemon line opens with, besides `monitor` and `meanwhile`: letichat's `DAEMON_TAGS`
/// (`packages/api/src/letibot/notes.ts`), which the bridge's `notice_sort` spells as the row's
/// `of`. A line with any other `[tag]` is a plain note.
const DAEMON_TAGS: &[&str] = &[
    "restart",
    "shadow",
    "gate",
    "usage",
    "reseat",
    "parent",
    "nudge",
    "fallback",
    "provider",
    "outage",
    "interrupted",
    "limit",
    "workspace",
];

/// The word every note that is none of the named kinds is counted under.
pub(crate) const NOTE: &str = "note";

/// The question row `ask_user_question` writes: a card that waits on an answer, never background.
const ASKED: &str = "asked: ";

/// What one row is to the run finder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A harness notice, counted under its word.
    Note(&'static str),
    /// A row that puts nothing on the screen: a delimiter, a round's empty assistant row, a row
    /// announced with no body. It neither counts nor ends a run.
    Blank,
    /// Anything else that draws a line: the person's prompt, the model's reply, a call, a card.
    /// It ends the run.
    Other,
}

/// The word a notice row is counted under, or `None` for a row that is not a harness notice: a
/// person's prompt, a model's reply, a call, a question waiting on an answer.
pub(crate) fn note_word(it: &SnapshotItem) -> Option<&'static str> {
    let text = match it.item.as_ref()? {
        TranscriptItem::Notice {
            kind: NoticeKind::Monitor,
            ..
        } => return Some("monitor"),
        TranscriptItem::User { parts, speaker } => match speaker {
            Speaker::Operator => return None,
            Speaker::Peer { .. } => return Some(NOTE),
            Speaker::Agent => crate::ui::transcript::user::user_text(parts),
        },
        _ => return None,
    };
    // The bridge's `notice_sort`, in its order: a room line, a `[tag]` word, a parent's message,
    // a session's message, and everything else - and the question card first, which is never
    // background.
    if letibot_plugin::card::readers::is_room_line(&text) {
        // A message the room aimed at THIS seat (`to dm`, `to you`, `to @you`) is the one thing a
        // reader came back to the pane for: it is not a background update, and it ends the run the
        // way the person's own prompt does. The room talking past the reader - `to all`, a digest -
        // folds, as it always did.
        return if letibot_plugin::card::readers::room_addresses_you(&text) {
            None
        } else {
            Some("room")
        };
    }
    if text.starts_with(ASKED) {
        return None;
    }
    if let Some(rest) = text.strip_prefix('[')
        && let Some((tag, _)) = rest.split_once(']')
        && !tag.is_empty()
        && tag.chars().all(|c| c.is_ascii_lowercase() || c == ' ')
    {
        return Some(tag_word(tag));
    }
    if text.starts_with("message from your parent session `") {
        return Some("parent");
    }
    Some(NOTE)
}

/// The word a line's `[tag]` is counted under: `monitor` and `meanwhile` by their own names, a
/// daemon tag by its tag, and any other tag as a plain note.
fn tag_word(tag: &str) -> &'static str {
    DAEMON_TAGS
        .iter()
        .copied()
        .chain(["monitor", "meanwhile"])
        .find(|t| *t == tag)
        .unwrap_or(NOTE)
}

/// What a row is to the run finder. `vis` is the rung: the operator's own quiet restart is shown
/// only at `loud`, so below it the row is a blank the fold neither counts nor stands for. `bound`
/// is this head's echoes: a body-less `user` row is the person's prompt when one is bound to it.
pub(crate) fn kind(
    vis: crate::app::Visibility,
    bound: &std::collections::HashMap<String, String>,
    it: &SnapshotItem,
) -> Kind {
    match (note_word(it), it.item.as_ref()) {
        (Some(word), Some(item)) if vis.keeps(item) => return Kind::Note(word),
        // A notice the rung hides draws nothing, and is not counted.
        (Some(_), Some(_)) => return Kind::Blank,
        _ => {}
    }
    match it.item.as_ref() {
        Some(TranscriptItem::SegmentMark { .. }) => Kind::Blank,
        // A round's assistant row with no prose draws nothing: its calls are their own rows below.
        Some(TranscriptItem::Assistant { text, .. }) if text.trim().is_empty() => Kind::Blank,
        // No body: a tool result draws its own header while it waits, and the rest draw nothing
        // unless they are this head's echo.
        None if it.kind == "tool_result" => Kind::Other,
        None if bound.contains_key(&it.item_id) => Kind::Other,
        None => Kind::Blank,
        Some(_) => Kind::Other,
    }
}

/// One run, as `[start, end)`: at least two notes, and the blank rows between and after them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// One word a note, in the transcript's order: what the summary counts.
    words: Vec<&'static str>,
}

impl Run {
    /// How many notes the run holds - the number the summary opens with.
    pub(crate) fn notes(&self) -> usize {
        self.words.len()
    }

    /// The run as a frame drew it, for the cache's check. `open` is the reader's, and the line is
    /// the words without the clock: a clock is a fact about the row, not about the run.
    pub(crate) fn drawn(&self, open: bool) -> Drawn {
        Drawn {
            start: self.start,
            end: self.end,
            said: summary(&self.words),
            open,
        }
    }
}

/// A row in no run.
const NO_RUN: u32 = u32::MAX;

/// One run as a frame drew it: the rows, the line, and whether the rows were under it. The history
/// cache keeps the last frame's list, and a frame that computes another rewinds to where they part
/// (`App::rewind_background`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Drawn {
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// The line as words, without the register or the clock: what a reader would notice changing.
    pub(crate) said: String,
    pub(crate) open: bool,
}

/// The runs of a transcript, precomputed and handed to the walks, so a per-row question is one
/// lookup (the run finder's own `RunIndex`, for this fold).
#[derive(Debug, Default)]
pub(crate) struct BackgroundIndex {
    of_row: Vec<u32>,
    runs: Vec<Run>,
}

impl BackgroundIndex {
    /// One pass over the rows: a stretch of notes and blanks between two `Other` rows is a run
    /// when it holds two notes or more.
    pub(crate) fn of(
        items: &[SnapshotItem],
        vis: crate::app::Visibility,
        bound: &std::collections::HashMap<String, String>,
    ) -> BackgroundIndex {
        let mut of_row = vec![NO_RUN; items.len()];
        let mut runs: Vec<Run> = Vec::new();
        let mut open: Option<Run> = None;
        for (r, it) in items.iter().enumerate() {
            match kind(vis, bound, it) {
                Kind::Note(word) => match open.as_mut() {
                    Some(run) => {
                        run.words.push(word);
                        run.end = r + 1;
                    }
                    None => {
                        open = Some(Run {
                            start: r,
                            end: r + 1,
                            words: vec![word],
                        })
                    }
                },
                // A blank after the last note is the run's until something drawn says otherwise.
                Kind::Blank => {
                    if let Some(run) = open.as_mut() {
                        run.end = r + 1;
                    }
                }
                Kind::Other => {
                    if let Some(run) = open.take()
                        && run.notes() >= 2
                    {
                        of_row[run.start..run.end].fill(runs.len() as u32);
                        runs.push(run);
                    }
                }
            }
        }
        if let Some(run) = open.take()
            && run.notes() >= 2
        {
            of_row[run.start..run.end].fill(runs.len() as u32);
            runs.push(run);
        }
        BackgroundIndex { of_row, runs }
    }

    /// The run `row` sits in, or `None`.
    pub(crate) fn at(&self, row: usize) -> Option<&Run> {
        let idx = self.of_row.get(row).copied().filter(|i| *i != NO_RUN)?;
        self.runs.get(idx as usize)
    }

    /// Every run, oldest first: the newest is the last, which is what a key addresses.
    pub(crate) fn runs(&self) -> &[Run] {
        &self.runs
    }
}

/// The words of one run, each counted once, in the order first seen: letichat's `noteCounts`.
fn counts(words: &[&'static str]) -> Vec<(&'static str, usize)> {
    let mut out: Vec<(&'static str, usize)> = Vec::new();
    for word in words {
        match out.iter_mut().find(|(w, _)| w == word) {
            Some((_, n)) => *n += 1,
            None => out.push((word, 1)),
        }
    }
    out
}

/// The summary as plain words - `8 background updates · 1 restart · 4 room · 3 monitor` - for a
/// test that reads the words rather than the registers, and for the cache's key.
pub(crate) fn summary(words: &[&'static str]) -> String {
    let kinds = counts(words)
        .into_iter()
        .map(|(word, n)| format!("{n} {word}"))
        .collect::<Vec<_>>()
        .join(" · ");
    format!("{} background updates · {kinds}", words.len())
}

/// The disclosure at the end of the line: closed, or open with the rows under it.
pub(crate) fn mark(open: bool) -> &'static str {
    if open { "▾" } else { "▸" }
}

/// The run's one line, laid out as the session rows it stands for are (`session · `, faint, the
/// clock at the end): the total, then each kind's count with its word in the notice leads'
/// register. A clause that does not fit goes whole, newest first; the mark keeps its column.
pub(crate) fn line(run: &Run, open: bool, ts: u64, cfg: &RenderConfig) -> String {
    let stamp = crate::ui::transcript::blocks::clock_time(ts);
    let cols = crate::ui::transcript::blocks::session_text_cols(ts, cfg);
    let mark = mark(open);
    // The total and the mark stay; a kind clause that does not fit goes, newest first.
    let keep = cols.saturating_sub(visible_width(mark) + 1);
    let total = format!("{} background updates", run.notes());
    let mut width = visible_width(&total);
    let mut clauses: Vec<(usize, &'static str)> = Vec::new();
    for (word, n) in counts(&run.words) {
        // ` · `, the count, a space, the word.
        let clause = 3 + n.to_string().len() + 1 + visible_width(word);
        if width + clause > keep {
            break;
        }
        width += clause;
        clauses.push((n, word));
    }
    // Narrow, the lead goes as on every session row: `cols` already counts without it.
    let mut spans = vec![Span::raw("  ")];
    if !crate::ui::transcript::blocks::bare(cfg) {
        spans.push(Span::role("session · ".to_string(), Role::Faint));
    }
    spans.push(Span::role(trim_to(&total, keep), Role::Faint));
    for (n, word) in &clauses {
        spans.push(Span::role(format!(" · {n} "), Role::Faint));
        spans.push(Span::role(word.to_string(), Role::Info));
    }
    spans.push(Span::role(format!(" {mark}"), Role::Faint));
    if !stamp.is_empty() {
        spans.push(Span::role(format!("  {stamp}"), Role::Faint));
    }
    // Every span carries its own register, as the notice rows do: the counts faint, the kind
    // words in the notice leads' colour, with no faint under them.
    row_strings(&[Line::new(spans)], cfg.palette()).remove(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_transcript::UserPart;

    fn row(id: &str, kind: &str, item: Option<TranscriptItem>) -> SnapshotItem {
        SnapshotItem {
            citations: Vec::new(),
            item_id: id.into(),
            kind: kind.into(),
            ledger_head: String::new(),
            ts: 0,
            item,
        }
    }

    /// A row the session spoke: the `User` item every harness notice arrives as.
    fn said(id: &str, text: &str) -> SnapshotItem {
        row(
            id,
            "user",
            Some(TranscriptItem::User {
                speaker: Speaker::Agent,
                parts: vec![UserPart::Text { text: text.into() }],
            }),
        )
    }

    fn reply(id: &str, text: &str) -> SnapshotItem {
        row(
            id,
            "assistant",
            Some(TranscriptItem::Assistant {
                text: text.into(),
                tool_calls: Vec::new(),
                truncated: false,
            }),
        )
    }

    fn monitor(id: &str, text: &str) -> SnapshotItem {
        row(
            id,
            "notice",
            Some(TranscriptItem::Notice {
                kind: NoticeKind::Monitor,
                text: text.into(),
                facts: None,
            }),
        )
    }

    fn runs(items: &[SnapshotItem]) -> Vec<(usize, usize, usize)> {
        BackgroundIndex::of(
            items,
            crate::app::Visibility::of(crate::app::Profile::NORMAL),
            &Default::default(),
        )
        .runs()
        .iter()
        .map(|r| (r.start, r.end, r.notes()))
        .collect()
    }

    /// letichat's own cases (`background.test.ts`), on this head's rows: a run opens on a note and
    /// takes the notes and the blanks; a lone note is not folded; a reply ends it.
    #[test]
    fn a_run_opens_on_a_note_and_takes_the_notes_and_the_blanks() {
        let items = vec![
            monitor("n1", "[monitor] `ci` fired"),
            row("b1", "segment_mark", None),
            monitor("n2", "[monitor] `log` expired"),
            row("b2", "user", None),
            said("n3", "[restart] the daemon restarted"),
            reply("r1", "Nothing pending."),
            monitor("n4", "[monitor] one"),
            row("b3", "segment_mark", None),
        ];
        assert_eq!(runs(&items), vec![(0, 5, 3)]);
        // A round's empty assistant row draws nothing and does not end the run either.
        let items = vec![
            monitor("n1", "[monitor] `ci` fired"),
            reply("a1", ""),
            monitor("n2", "[monitor] `log` expired"),
        ];
        assert_eq!(runs(&items), vec![(0, 3, 2)]);
    }

    #[test]
    fn a_lone_note_is_not_folded_and_a_reply_ends_the_run() {
        let items = vec![
            reply("r1", "here is the plan"),
            monitor("n1", "[monitor] `ci` fired"),
            // The person's prompt: `[monitor]` or not, their words are never a notice.
            row(
                "p1",
                "user",
                Some(TranscriptItem::User {
                    speaker: Speaker::Operator,
                    parts: vec![UserPart::Text {
                        text: "[monitor] and now this".into(),
                    }],
                }),
            ),
            row("b1", "segment_mark", None),
        ];
        assert_eq!(runs(&items), Vec::<(usize, usize, usize)>::new());
        let items = vec![monitor("n1", "x"), row("b1", "segment_mark", None)];
        assert!(runs(&items).is_empty());
        // And the operator's one rule, where letichat folds the no-op answer in: a model's reply
        // ends the run, so each side of it is a lone note and stays as it is.
        let items = vec![
            monitor("n1", "[monitor] `ci` fired"),
            reply("r1", "Nothing pending."),
            monitor("n2", "[monitor] `log` expired"),
            reply("r2", "Standing by."),
        ];
        assert!(runs(&items).is_empty());
    }

    /// The words are letichat's, and the rows letichat never folds - a person's prompt, a question
    /// waiting on an answer, a call - are not notes at all.
    #[test]
    fn the_words_are_letichats() {
        assert_eq!(note_word(&monitor("m", "anything")), Some("monitor"));
        let room = "#41 [project] from dead (say) to all\n> the gate is green";
        assert_eq!(note_word(&said("room", room)), Some("room"));
        assert_eq!(
            note_word(&said(
                "mw",
                "[meanwhile] 1 room message while you were idle"
            )),
            Some("meanwhile")
        );
        assert_eq!(
            note_word(&said("rs", "[restart] The daemon restarted (down 1s).")),
            Some("restart")
        );
        assert_eq!(
            note_word(&said("pr", "[provider] glm refused: 429")),
            Some("provider")
        );
        assert_eq!(
            note_word(&said(
                "fb",
                "[fallback] glm refused (429); continuing on deepseek."
            )),
            Some("fallback")
        );
        assert_eq!(
            note_word(&said(
                "an",
                "[answer] on \"wire the port\": you chose \"yes\""
            )),
            Some(NOTE)
        );
        assert_eq!(
            note_word(&said(
                "job",
                "[job `j1`] finished: cargo test\nOutput: `job_output j1`"
            )),
            Some(NOTE)
        );
        assert_eq!(
            note_word(&said(
                "par",
                "message from your parent session `s-1`: do the thing"
            )),
            Some("parent")
        );
        let peer = row(
            "peer",
            "user",
            Some(TranscriptItem::User {
                speaker: Speaker::Peer {
                    from: "cc@rano".into(),
                },
                parts: vec![UserPart::Text {
                    text: "cc@rano: the rano branch is up".into(),
                }],
            }),
        );
        assert_eq!(note_word(&peer), Some(NOTE));
        // Never background: the person's words, a question waiting on an answer, a reply, a call.
        let person = row(
            "p",
            "user",
            Some(TranscriptItem::User {
                speaker: Speaker::Operator,
                parts: vec![UserPart::Text {
                    text: "[monitor] looks like one".into(),
                }],
            }),
        );
        assert_eq!(note_word(&person), None);
        assert_eq!(
            note_word(&said("q", "asked: \"Postpone?\" — 2 options")),
            None
        );
        assert_eq!(note_word(&reply("r", "[monitor] not a notice")), None);
        assert_eq!(note_word(&row("x", "tool_result", None)), None);
        // And the kinds the walks read: a bound echo is a prompt, an unbound body is a blank.
        let bound = std::collections::HashMap::from([("e".to_string(), "hi".to_string())]);
        let vis = crate::app::Visibility::of(crate::app::Profile::NORMAL);
        assert_eq!(kind(vis, &bound, &row("e", "user", None)), Kind::Other);
        assert_eq!(kind(vis, &bound, &row("x", "user", None)), Kind::Blank);
        assert_eq!(
            kind(vis, &bound, &row("t", "tool_result", None)),
            Kind::Other
        );
    }

    /// The operator's line, word for word: the total, then each kind once in the order first seen.
    #[test]
    fn the_summary_counts_each_kind_once_in_the_order_first_seen() {
        let items = vec![
            said("a", "[restart] back"),
            said("b", "#1 [host] from alex (say) to all\n> joined"),
            monitor("c", "[monitor] beyond the ask: wrote a file"),
            monitor("d", "[monitor] `ci` fired: the run exited 0."),
            monitor("e", "[monitor] `log` expired without firing."),
            said("f", "#1 [host] from alex (say) to all\n> left"),
            said("g", "#1 [host] from alex (say) to all\n> back again"),
            said("h", "#1 [host] from alex (say) to all\n> gone"),
        ];
        let bg = BackgroundIndex::of(
            &items,
            crate::app::Visibility::of(crate::app::Profile::NORMAL),
            &Default::default(),
        );
        assert_eq!(bg.runs().len(), 1);
        assert_eq!(
            summary(&bg.runs()[0].words),
            "8 background updates · 1 restart · 4 room · 3 monitor"
        );
        assert_eq!(
            summary(&["note", "meanwhile", "note"]),
            "3 background updates · 2 note · 1 meanwhile"
        );
        // Every row of the run answers `at`, and a row outside it does not.
        assert!(bg.at(4).is_some());
        assert!(bg.at(8).is_none());
    }

    /// One line at 80 and at 200: the mark keeps its column, and a clause that does not fit goes
    /// whole rather than cut.
    #[test]
    fn the_line_is_one_row_and_keeps_its_mark() {
        let items = vec![
            said("a", "[restart] back"),
            said("b", "#1 [host] from alex (say) to all\n> joined"),
            monitor("c", "x"),
            monitor("d", "y"),
            monitor("e", "z"),
        ];
        let run = BackgroundIndex::of(
            &items,
            crate::app::Visibility::of(crate::app::Profile::NORMAL),
            &Default::default(),
        )
        .runs()[0]
            .clone();
        let wide = line(
            &run,
            false,
            1_700_000_000_000,
            &RenderConfig {
                width: 200,
                color: false,
                ..RenderConfig::default()
            },
        );
        let plain = letibot_ui::text::without_control_lines(&wide);
        assert!(
            plain.contains("session · 5 background updates · 1 restart · 1 room · 3 monitor ▸"),
            "{plain}"
        );
        let open = line(
            &run,
            true,
            0,
            &RenderConfig {
                width: 80,
                color: false,
                ..RenderConfig::default()
            },
        );
        let plain = letibot_ui::text::without_control_lines(&open);
        assert!(plain.ends_with("3 monitor ▾"), "{plain}");
        assert!(crate::ui::render::visible_width(&plain) <= 80, "{plain}");
        // Narrower than the clauses: the lead goes, the total and the mark stay, and the clauses
        // that do not fit go.
        let narrow = line(
            &run,
            false,
            0,
            &RenderConfig {
                width: 40,
                color: false,
                ..RenderConfig::default()
            },
        );
        let plain = letibot_ui::text::without_control_lines(&narrow);
        assert!(
            plain.contains("5 background updates · 1 restart ▸"),
            "{plain}"
        );
        assert!(!plain.contains("monitor"), "{plain}");
        assert!(
            !plain.contains("session ·"),
            "a narrow row drops its lead: {plain}"
        );
        assert!(crate::ui::render::visible_width(&plain) <= 40, "{plain}");
    }
}
