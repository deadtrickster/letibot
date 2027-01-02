//! The jobs pane: the background jobs this session started, and a job's output - drawn by
//! `rano::agent::jobs` from the daemon's job table this head keeps.

use crate::app::*;
use crate::ui::render::text_rows;
use rano::agent::jobs::{JobOutput, JobRow, JobsPane};

impl App {
    /// The job-output view: one job's retained window, with its own header because the daemon sent
    /// the offsets rather than a sentence. The tail shows by default and arrows walk back toward the
    /// beginning of the loaded window, so the footer must say how much further a reader can go.
    pub(crate) fn job_out_lines(&mut self, w: usize, room: usize) -> Vec<String> {
        let p = self.cfg.palette();
        // A seat's handle repeats across seats, so its title carries the job's name and the seat.
        let seat_title = self.job_out.as_ref().and_then(|v| {
            let seat = v.seat.as_deref()?;
            let mut title = format!("job output — {}", v.job);
            let name = self
                .seat_boards
                .iter()
                .find(|b| b.seat == seat)
                .and_then(|b| b.jobs.iter().find(|j| j.handle == v.job))
                .map(|j| j.name.trim().to_string())
                .filter(|n| !n.is_empty());
            if let Some(name) = name {
                title.push_str(&format!(" · {name}"));
            }
            title.push_str(&format!(" · {}", self.seat_handle(seat)));
            Some(rano::agent::text::clean_line(&title))
        });
        let Some(v) = self.job_out.as_mut() else {
            return Vec::new();
        };
        let view = JobOutput {
            job: v.job.clone(),
            error: v.error.clone(),
            loading: v.loading,
            state: v.state.clone(),
            never_ran: v.never_ran,
            redirect: v.redirect.clone(),
            from: v.from,
            to: v.to,
            produced: v.produced,
            dropped: v.dropped,
            lines: v.lines.clone(),
            scroll: v.scroll,
            has_next: v.next.is_some(),
            has_back: !v.back.is_empty(),
        };
        // The whole command first, wrapped: the list row shortened it, and a reader deciding
        // whether to kill a job needs to see what it runs. At most half the room.
        let head = wrap_command(&v.command, w.max(8), (room / 2).max(1));
        let (mut lines, scroll) = view.lines(room.saturating_sub(head.len()));
        // rano draws its own hint row on this pane, ending `Esc to jobs` - which is not what Esc
        // does here when the pane was opened from a seat's board row or a subagent. The head's bar
        // already says what Esc does and names the surface it goes back to, so the pane's line is
        // a second answer to the same question: dropped by its own words.
        if let Some(at) = lines
            .iter()
            .position(|l| l.plain().trim_start().starts_with("arrows scroll"))
        {
            lines.remove(at);
        }
        // The scroll clamped against what was drawn, stored back: the arrows move it, and
        // only the draw knows how much of the window fits.
        if v.error.is_none() {
            v.scroll = scroll;
        }
        if let Some(title) = seat_title
            && let Some(first) = lines.first_mut()
            && first.plain() == format!("job output — {}", rano::agent::text::clean_line(&v.job))
        {
            *first = rano::agent::pane::title(title);
        }
        let mut out = head;
        out.extend(text_rows(&lines, p));
        out
    }

    /// The jobs pane's or a job output's `x`: `/job kill ID` for the running job it is on.
    pub(crate) fn kill_selected_job(&mut self, s: Surface) -> Option<Action> {
        if self.session_id.is_empty() {
            return None;
        }
        let id = match s {
            Surface::JobOut => {
                let v = self.job_out.as_ref()?;
                // A Claude Code seat's job belongs to its seat, not to this session: `/job kill`
                // is this session's verb and would name a different job of its own (`j1`) or
                // nothing, so the refusal is said rather than the line posted.
                if v.seat.is_some() {
                    self.say("that is a Claude Code seat's job — not this session's to kill");
                    return None;
                }
                v.job.clone()
            }
            Surface::Subagents => return self.stop_selected_subagent(),
            _ => {
                let stops = self.job_stops();
                let JobStop::Job(i) =
                    *stops.get(self.jobs_sel.min(stops.len().saturating_sub(1)))?
                else {
                    return None;
                };
                let row = self.job_hits().get(i).and_then(|k| self.jobs.get(*k))?;
                if !row.running {
                    self.say(&format!("`{}` is not running", row.id));
                    return None;
                }
                row.id.clone()
            }
        };
        self.say(&format!("killing job `{id}`"));
        Some(Action::Slash {
            line: format!("job kill {id}"),
        })
    }

    /// How many jobs this session has running, for the composer's top edge.
    ///
    /// `None` when zero. Counted from the daemon's table, never a fold of events: there is no `JobStarted`, and a job may predate the
    /// attach. A job writing to a file has a window that stays empty, so the redirected ones are counted too:
    ///
    /// ```text
    /// 3 jobs running · 1 to a file
    /// ```
    ///
    /// A settled job's redirect is not counted.
    #[cfg(test)]
    pub(crate) fn jobs_line(&self) -> Option<String> {
        self.jobs_view().running_line()
    }

    /// The jobs pane's facts, in rano's words: the daemon's table as it stands, the fold
    /// of the finished ones, and the cursor.
    ///
    /// `JobEntry::slug` is on the wire but not drawn: rano's `JobRow` has no field for it, and a slug put into `id` or `command` would
    /// break `ReadJobOutput` or encode structure as words. Until rano adds one, `/job` shows it beside the id (`Harness::job_lines`).
    ///
    /// `JobEntry::child` is drawn, in the same way: the `how` column is the one the pane reads for
    /// "how this job came to be", and a child's row says which child. `id` stays the handle, since
    /// `ReadJobOutput` asks for the output by it — and a child's handle is not this session's to read.
    pub(crate) fn jobs_view(&self) -> JobsPane {
        JobsPane {
            // The rows a `/` filter keeps: the stops, the cursor and the drawing are one list, so a
            // stop's index is a position in what is on the screen.
            jobs: self
                .job_hits()
                .into_iter()
                .filter_map(|i| self.jobs.get(i))
                .map(|j| JobRow {
                    id: j.id.clone(),
                    command: j.command.clone(),
                    how: match j.child.is_empty() {
                        false => format!("{} · {}", j.child, j.how),
                        true => j.how.clone(),
                    },
                    state: j.state.clone(),
                    running: j.running,
                    never_ran: j.never_ran,
                    redirect: j.redirect.clone(),
                    produced: j.produced,
                    elapsed_ms: j.elapsed_ms,
                })
                .collect(),
            finished_open: self.jobs_finished_open,
            selected: self.jobs_sel,
        }
    }

    /// The daemon's job table as rows: running first, then one folded `finished (N)` row. The rows
    /// come from `job_stops` - the same enumeration the arrows, Enter and the drawn mark read - and
    /// each stop's line is recorded in `jobs_stop_rows`, which is what the arrows scroll to.
    pub(crate) fn jobs_lines(&mut self, w: usize) -> Vec<String> {
        let view = self.jobs_view();
        let hint = view.hint_text();
        // rano draws the hint row inside the pane; this head's hint bar already says the job's
        // keys in its own words, so that row is the second copy and goes.
        let content = crate::ui::panes::without_hint(view.content(w), hint);
        // The rows the stops landed on, taken as they went out - the record the arrows
        // scroll by and a click is tested against.
        self.jobs_stop_rows = content.stop_rows;
        text_rows(&content.lines, self.cfg.palette())
    }
}

/// `$ command`, cut into lines of `w` characters, at most `max` of them: the last one ends in `…`
/// when the command is longer than that.
fn wrap_command(command: &str, w: usize, max: usize) -> Vec<String> {
    if command.is_empty() {
        return Vec::new();
    }
    let flat = format!("$ {}", command.replace('\n', " ⏎ "));
    let chars: Vec<char> = flat.chars().collect();
    let mut out: Vec<String> = chars.chunks(w).map(|c| c.iter().collect()).collect();
    if out.len() > max {
        out.truncate(max);
        if let Some(last) = out.last_mut() {
            last.pop();
            last.push('…');
        }
    }
    out
}

#[cfg(test)]
mod wrap_command_tests {
    use super::wrap_command;

    #[test]
    fn a_long_command_wraps_and_a_longer_one_is_cut_with_an_ellipsis() {
        assert_eq!(wrap_command("", 10, 3), Vec::<String>::new());
        assert_eq!(wrap_command("echo hi", 20, 3), vec!["$ echo hi"]);
        assert_eq!(wrap_command("abcdefghij", 6, 3), vec!["$ abcd", "efghij"]);
        let cut = wrap_command("abcdefghijklmnopqrstuvwxyz", 6, 2);
        assert_eq!(cut, vec!["$ abcd", "efghi…"]);
        assert_eq!(wrap_command("a\nb", 20, 3), vec!["$ a ⏎ b"]);
    }
}
