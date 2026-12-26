//! The page a child with no session gets: what the head holds of it, drawn on the conversation's
//! own surface. Enter on such a row used to be refused by the daemon's store door, which left the
//! person at the row they pressed with a sentence about a session that is not there.

use crate::app::*;
use crate::ui::render::{RenderConfig, row_strings};
use rano::agent::text::wrapped;
use rano::style::Role;

/// What the page says of itself, so it is never read as a conversation: the head holds this child's
/// two texts and none of its doing.
const PAGE_HEAD: &str = "has no session yet - nothing typed here reaches it, and nothing here acts";

/// The same head for a child that will never open: the present tense above promises a later, and a
/// child whose spawn failed has none. Said in the past, so the page does not go on saying `not yet`
/// about a fact that has become `never` - the reason under it is the daemon's own.
const PAGE_HEAD_ENDED: &str = "never opened - nothing typed here reaches it, and nothing here acts";

/// The head for a child whose session RAN and is closed. Different from the two above in what it
/// offers: the full rows are in the store, and the pane's `O` opens them - the page itself is what
/// this head holds, and Enter cannot and must not bring the session back to look at them.
const PAGE_HEAD_CLOSED: &str = "is closed - O opens the conversation from the store; nothing typed here reaches it, and nothing here acts";

/// The way out, at the foot of it.
const PAGE_FOOT: &str = "esc gives the parent back";

/// The foot of a CLOSED page: the way out and the way in, in one line.
const PAGE_FOOT_CLOSED: &str =
    "esc gives the parent back · O opens the conversation from the store";

impl App {
    /// The body for a child that has no conversation: the daemon's sentence about why it waits, then
    /// the brief it was sent with, through the renderer the child's own first row uses so the page and
    /// the conversation it gives way to read as one thing. The head of the brief is kept and its tail
    /// cut: whoever pressed Enter on the row came for the instruction, and the first lines are it.
    pub(crate) fn child_page_window(&mut self, room: usize, cfg: &RenderConfig) -> Vec<String> {
        // Nothing of the session this head is seated in is on this screen, so its click doors go with
        // it: a table left pointing at a row that is not drawn is a door into the parent, from under a
        // page whose whole point is that this screen is not the parent.
        self.file_rows.clear();
        self.notice_rows.clear();
        self.card_rows.clear();
        self.call_rows.clear();
        self.picture_rows.clear();
        self.payload_rows.clear();
        self.marker_rows.clear();
        self.background_rows.clear();
        self.picture_refs.clear();
        self.view_top = 0;
        self.view_room = room;
        self.view_pad = 0;
        let p = cfg.palette();
        // The body is drawn two columns in (the gutter) and `wrap` cuts at the width it is given, so
        // `cfg.width` would clip the last words rather than fold them.
        let w = cfg.width.saturating_sub(2);
        let Some(row) = self.the_page_child() else {
            // The child's row left the fold while its page was up: nothing is left to draw, and the
            // frame that lands ends the page (`settle_the_child_page`) or the person leaves it.
            self.body_len = 0;
            return Vec::new();
        };
        let name = row.name();
        let closed = self.child_page_closed;
        // The daemon's own words: the cap sentence for a queued child, the ending sentence for a child
        // that failed before it opened, and the state word only when nothing else came with the row.
        let why = if closed {
            // A closed session's page: the last word the row carries, which for a `done` child is its
            // ending sentence and for a refused view trip is the state word the list left behind.
            let note = row.prompt.trim();
            if note.is_empty() {
                format!("its last state word was `{}`", row.state)
            } else {
                note.to_string()
            }
        } else if row.is_finished() {
            let note = row.prompt.trim();
            if note.is_empty() {
                "the daemon sent no word about why it never opened".to_string()
            } else {
                note.to_string()
            }
        } else {
            row.queued_for()
                .map(str::to_string)
                .or_else(|| row.no_session_yet().map(str::to_string))
                .unwrap_or_else(|| "the daemon said nothing about it".to_string())
        };
        let brief = row.task.trim().to_string();
        let mut rows = row_strings(
            &rano::agent::screens::system_row(
                "page",
                &format!(
                    "{name} {}",
                    if closed {
                        PAGE_HEAD_CLOSED
                    } else if row.is_finished() {
                        PAGE_HEAD_ENDED
                    } else {
                        PAGE_HEAD
                    }
                ),
                w,
            ),
            p,
        );
        rows.extend(row_strings(
            &rano::agent::screens::system_row("daemon", &why, w),
            p,
        ));
        rows.push(String::new());
        if brief.is_empty() {
            rows.extend(row_strings(
                &wrapped("the daemon sent no brief with this child", w, Role::Faint),
                p,
            ));
        } else {
            rows.extend(crate::ui::transcript::blocks::parent_block(
                "parent",
                &brief,
                row.spawned_ms,
                cfg,
            ));
        }
        // A closed child's own last word, under the brief it was sent with: what the head holds of
        // the answer is the half of the conversation a person reading a finished child came for, and
        // it is in the row already. The full rows are the store's, and the foot names the key.
        let answer = row.answer.as_deref().unwrap_or("").trim().to_string();
        if !answer.is_empty() {
            rows.push(String::new());
            rows.extend(crate::ui::transcript::blocks::parent_block(
                &row.name(),
                &answer,
                row.spawned_ms,
                cfg,
            ));
        }
        // The foot says how to go, and how much of the page the screen lost: one row when there is
        // room, and the count is of the whole page because the brief is the part a long one loses.
        let cut = rows.len().saturating_sub(room.saturating_sub(1));
        let way_out = if closed { PAGE_FOOT_CLOSED } else { PAGE_FOOT };
        let foot = if cut > 0 {
            format!(
                "{cut} more line(s) here - p in the subagents pane shows the brief whole · {way_out}"
            )
        } else {
            way_out.to_string()
        };
        let foot = wrapped(&foot, w, Role::Faint);
        let over = rows.len().saturating_sub(room.saturating_sub(foot.len()));
        if over > 0 {
            rows.truncate(room.saturating_sub(foot.len()));
        }
        rows.extend(row_strings(&foot, p));
        self.body_len = rows.len();
        rows
    }
}
