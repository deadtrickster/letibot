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

/// The way out, at the foot of it.
const PAGE_FOOT: &str = "esc gives the parent back";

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
        // The daemon's own words: the cap sentence for a queued child, the ending sentence for a child
        // that failed before it opened, and the state word only when nothing else came with the row.
        let why = if row.is_finished() {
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
                    if row.is_finished() {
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
        // The foot says how to go, and how much of the page the screen lost: one row when there is
        // room, and the count is of the whole page because the brief is the part a long one loses.
        let cut = rows.len().saturating_sub(room.saturating_sub(1));
        let foot = if cut > 0 {
            format!(
                "{cut} more line(s) here - p in the subagents pane shows the brief whole · {PAGE_FOOT}"
            )
        } else {
            PAGE_FOOT.to_string()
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
