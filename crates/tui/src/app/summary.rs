//! The summary turn's own text, and the view that answers *written where*: the status row's
//! `N chars written` is a door onto the end of the record as the daemon streams it.
//!
//! The text itself is never in this head's transcript while it streams - it lives in the summary
//! turn's buffer in the daemon and becomes durable only when the fork lands - so the daemon
//! carries its TAIL on the progress event it already publishes (`SUMMARY_TAIL_CHARS`, on the
//! counter's own throttle). What arrives is the last 2,000 characters, which is what a reader
//! wants: this is a window onto a record being written, not a copy of it.

use super::*;
use rano::agent::header::thousands;
use rano::render::Line;
use rano::style::Role;

/// The summary turn as this head last heard it: the end of the record, and how the turn ended.
///
/// Its own field rather than a part of [`CompactionLine`], because that is cleared by the warning
/// that ends the fold and this must outlive it: the honest answer to *written where* after a
/// failure is the last tail there was, and what was written is not un-said by the ending.
#[derive(Debug, Clone)]
pub(crate) struct SummaryView {
    /// The end of what the daemon last said the half had written.
    pub(crate) tail: String,
    /// The record as this head has put it together from the tails, each new one appended past the
    /// overlap with what it already held: a frame carries only the last 2,000 characters.
    pub(crate) text: String,
    pub(crate) half: u64,
    pub(crate) halves: u64,
    /// What the half has produced, and in which unit the daemon counted it.
    pub(crate) written: u64,
    pub(crate) unit: String,
    /// How the turn ended, once it has. `None` while it runs.
    pub(crate) ended: Option<SummaryEnd>,
}

/// How a summary turn ended, as far as this head can tell.
#[derive(Debug, Clone)]
pub(crate) enum SummaryEnd {
    /// The fork landed: the record is the conversation's own first row now, and the daemon sent it
    /// split into the sections it was asked for.
    Folded {
        /// `(heading, body)` in the order the instruction asked for them. Empty when the model
        /// wrote no heading it was asked for - a record is still a record, and the view says so.
        sections: Vec<(String, String)>,
        /// The transcript the record opened, for the one line that says where it went.
        transcript: String,
    },
    /// It did not: the daemon's own sentence, and [`SummaryView::tail`] is all there was of it.
    Failed { why: String },
}

impl SummaryView {
    /// The view a progress frame opens or moves. A frame is a turn that is RUNNING, so it also ends
    /// any ending this view was holding: a session folds twice, and the second turn's first frame
    /// must not still be called `folded` by the first one's report.
    pub(crate) fn moved(
        &mut self,
        tail: String,
        half: u64,
        halves: u64,
        written: u64,
        unit: String,
    ) {
        // A new turn or half starts its record over; the same one grows by what the tail adds.
        if self.ended.is_some() || half != self.half || halves != self.halves {
            self.text.clear();
        }
        stitch(&mut self.text, &tail);
        self.tail = tail;
        self.half = half;
        self.halves = halves;
        self.written = written;
        self.unit = unit;
        self.ended = None;
    }

    /// What the popup's top edge calls this.
    pub(crate) fn title(&self) -> String {
        let what = match &self.ended {
            Some(SummaryEnd::Folded { .. }) => "the record as folded".to_string(),
            Some(SummaryEnd::Failed { .. }) => "the summary turn, as far as it got".to_string(),
            None if self.halves > 1 => {
                format!("summary turn · half {} of {}", self.half, self.halves)
            }
            None => "summary turn".to_string(),
        };
        if self.written == 0 {
            what
        } else {
            format!("{what} · {} {} written", thousands(self.written), self.unit)
        }
    }

    /// The one line above the text: which of the three states this is. `None` while the turn runs -
    /// the title's `half N of M` is the whole of what there is to say then.
    pub(crate) fn note(&self) -> Option<String> {
        match &self.ended {
            None => None,
            Some(SummaryEnd::Folded { transcript, .. }) if transcript.is_empty() => {
                Some("folded: this record is the conversation now".to_string())
            }
            Some(SummaryEnd::Folded { transcript, .. }) => Some(format!(
                "folded: this record is the conversation now, in {transcript}"
            )),
            Some(SummaryEnd::Failed { .. }) => Some(
                "the summary turn failed, and this is what it had written when it stopped"
                    .to_string(),
            ),
        }
    }
}

/// Append `tail` to `text` past their overlap: the end of `text` is found in `tail` and only what
/// follows it is added. With no overlap the frames between were missed, which is said in the text
/// rather than glued over.
fn stitch(text: &mut String, tail: &str) {
    if text.is_empty() {
        text.push_str(tail);
        return;
    }
    if tail.is_empty() || text.ends_with(tail) {
        return;
    }
    // The last stretch of what is held, short enough to be inside the next tail and long enough
    // that a repeated phrase does not place it wrong.
    let keep = text
        .char_indices()
        .rev()
        .nth(OVERLAP_CHARS - 1)
        .map_or(0, |(at, _)| at);
    let end = &text[keep..];
    match tail.rfind(end) {
        Some(at) => text.push_str(&tail[at + end.len()..]),
        None => {
            text.push_str("\n\n[… a stretch this head did not receive …]\n\n");
            text.push_str(tail);
        }
    }
}

/// How much of the held record is looked for in the next tail.
const OVERLAP_CHARS: usize = 160;

/// The tail as rows, wrapped to the popup's width: a model writes long lines, and the popup's `row`
/// does not wrap - the frame would be drawn wider than the terminal.
fn push_tail(rows: &mut Vec<Line>, tail: &str, width: usize) {
    use crate::ui::render::wrap;
    use letibot_ui::text::without_control;
    if tail.is_empty() {
        rows.push(Line::styled(
            "nothing has been written yet: the half is still being read, and the record begins \
             after it",
            Role::Pending,
        ));
        return;
    }
    for line in tail.lines() {
        if line.is_empty() {
            rows.push(Line::default());
        } else {
            for w in wrap(&without_control(line), width.max(4)) {
                rows.push(Line::raw(w));
            }
        }
    }
}

impl App {
    /// The summary turn's progress frame: the counter the status row draws, and the tail behind it.
    pub(crate) fn summary_moved(
        &mut self,
        tail: String,
        half: u64,
        halves: u64,
        written: u64,
        unit: String,
    ) {
        match self.summary.as_mut() {
            Some(v) => v.moved(tail, half, halves, written, unit),
            None => {
                self.summary = Some(SummaryView {
                    text: tail.clone(),
                    tail,
                    half,
                    halves,
                    written,
                    unit,
                    ended: None,
                })
            }
        }
    }

    /// The fold landed: the daemon's report carries the record, split into the sections it was
    /// asked for. Recorded only for a view this head already holds - a fold it never watched has
    /// nothing open to say it in, and the record is a row of the conversation either way.
    pub(crate) fn summary_folded(
        &mut self,
        report: Option<&letibot_sessionlog::event::CompactionReport>,
    ) {
        let Some(v) = self.summary.as_mut() else {
            return;
        };
        let (sections, transcript) = match report {
            Some(r) => (
                r.sections
                    .iter()
                    .map(|s| (s.name.clone(), s.body.clone()))
                    .collect(),
                r.transcript.clone(),
            ),
            None => (Vec::new(), String::new()),
        };
        v.ended = Some(SummaryEnd::Folded {
            sections,
            transcript,
        });
    }

    /// The turn did not finish, in the daemon's own words. The tail stays: it is what was written.
    pub(crate) fn summary_failed(&mut self, why: &str) {
        if let Some(v) = self.summary.as_mut() {
            v.ended = Some(SummaryEnd::Failed {
                why: why.to_string(),
            });
        }
    }

    /// The words the status row drew the compaction's `written` count in, or `None` when it drew
    /// none: the progress's own `counts` string, so a click's rectangle is read from what the frame
    /// says rather than from a second composition of the same numbers. `None` while the half is
    /// still being READ - there is nothing written to look at yet, and the row says so itself.
    pub(crate) fn written_word(&self) -> Option<String> {
        self.progresses()
            .iter()
            .filter_map(|f| f.counts.as_deref())
            .find(|c| c.ends_with(" written"))
            .map(str::to_string)
    }

    /// Whether the summary view has anything to draw - the door a click is answered by, and the
    /// one place the popup asks.
    pub(crate) fn summary_view_open(&self) -> bool {
        self.summary.is_some()
    }

    /// The popup's rows at `width`: the record as it was folded, or the tail as it streamed, and the
    /// one line above them saying which. `note` is that line, in the popup's own slot outside the
    /// scrolling rows, so it cannot be scrolled away from the text it explains.
    ///
    /// Laid out every frame rather than cached: the text MOVES, and a layout keyed on the width
    /// would draw the tail the view opened on for the whole minute after it.
    pub(crate) fn summary_popup_layout(&self, width: usize) -> crate::app::diff_popup::Layout {
        use crate::ui::render::trim_to;
        let mut rows: Vec<Line> = Vec::new();
        let view = self.summary.as_ref();
        let note = view
            .and_then(SummaryView::note)
            .map(|n| trim_to(n.as_str(), width));
        match view.map(|v| &v.ended) {
            // The fold: the record itself, as the daemon split it, which is what the conversation
            // now holds. The `## heading` lines are the daemon's own spelling.
            Some(Some(SummaryEnd::Folded { sections, .. })) if sections.is_empty() => push_wrapped(
                &mut rows,
                "this record was written without the headings it was asked for, so there is nothing \
                 to draw here but the row it became in the conversation",
                Some(Role::Pending),
                width,
            ),
            Some(Some(SummaryEnd::Folded { sections, .. })) => {
                let mut md = String::new();
                for (name, body) in sections {
                    let body = if body.is_empty() {
                        "(nothing under it)"
                    } else {
                        body.as_str()
                    };
                    md.push_str(&format!("## {name}\n\n{body}\n\n"));
                }
                rows.extend(self.summary_markdown(&md, width, true));
            }
            // The failure: why it stopped, then the last of what it had written - which is the
            // honest answer to *written where* when there is no record.
            Some(Some(SummaryEnd::Failed { why })) => {
                push_wrapped(&mut rows, why, Some(Role::Warning), width);
                rows.push(Line::default());
                rows.push(Line::styled(
                    "the last of what it had written when it stopped:",
                    Role::Pending,
                ));
                rows.extend(self.summary_markdown(
                    view.map_or("", |v| v.text.as_str()),
                    width,
                    true,
                ));
            }
            // Running, or no frame yet: the record as far as it has been received.
            _ => match view.map(|v| v.text.as_str()).filter(|t| !t.is_empty()) {
                Some(text) => rows.extend(self.summary_markdown(text, width, false)),
                None => push_tail(&mut rows, "", width),
            },
        }
        crate::app::diff_popup::Layout {
            width,
            split: self.diff_split,
            rows,
            // The newest line of this text is its LAST, which `follow` chases; there is nothing for
            // the first frame to place the reader on.
            first: 0,
            note,
        }
    }
}

impl App {
    /// The record as markdown, drawn the way a markdown preview is: its headings, lists and code
    /// are the model's structure, and raw `##` and backticks are not what a reader wants to scan.
    fn summary_markdown(&self, text: &str, width: usize, finished: bool) -> Vec<Line> {
        use letibot_ui::text::without_control_lines;
        let text = without_control_lines(text);
        let opts = crate::ui::render::md_options(&self.cfg, crate::app::diff_popup::PREVIEW_ROWS);
        let blocks = if finished {
            crate::ui::render::finished_blocks(&text)
        } else {
            rano::markdown::lex(&text)
        };
        blocks
            .iter()
            .flat_map(|block| rano::markdown::render_bounded(block, width, &opts))
            .collect()
    }
}

/// `s` as rows in `role`, wrapped to `width`: a model writes long lines, and the popup's own `row`
/// does not wrap - unwrapped text is a frame wider than the terminal.
fn push_wrapped(rows: &mut Vec<Line>, s: &str, role: Option<Role>, width: usize) {
    use crate::ui::render::wrap;
    use letibot_ui::text::without_control;
    for w in wrap(&without_control(s), width.max(4)) {
        rows.push(match role {
            Some(r) => Line::styled(w, r),
            None => Line::raw(w),
        });
    }
}

#[cfg(test)]
mod stitch_tests {
    use super::stitch;

    /// Two windows of one record that overlap join into the record, once, with no gap mark.
    #[test]
    fn overlapping_tails_join_into_the_record() {
        let record: String = (0..400)
            .map(|i| format!("line {i} of the record\n"))
            .collect();
        let mut text = String::new();
        let mut at = 0;
        while at < record.len() {
            let end = (at + 900).min(record.len());
            let from = end.saturating_sub(2_000);
            stitch(&mut text, &record[from..end]);
            at = end;
        }
        assert_eq!(text, record);
    }
}
