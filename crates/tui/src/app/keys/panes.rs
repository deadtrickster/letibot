//! What a surface's keys do: the dispatch from a key to the focused surface's binding
//! (`keys::bindings`), and each surface's acts - the outputs, the config pane, the overlays,
//! the session picker, and the subagents, todos, queue, standing and jobs panes.

use super::bindings::Act;
use super::*;
use crate::app::chat_nav::Jump;
use crate::ui::panes::queue::{Selected, Verb, verb_moves};
use std::ops::ControlFlow;

/// The next stop from `at` in a list of `n`, wrapping - the one rule every list's arrows keep.
fn step(at: usize, n: usize, up: bool) -> usize {
    match (up, at) {
        (true, 0) => n - 1,
        (true, _) => at - 1,
        (false, _) => (at + 1) % n,
    }
}

/// Which way a key moves: up for ↑, PageUp and a notch up.
fn upward(k: &Key) -> bool {
    matches!(k, Key::Up | Key::PageUp | Key::WheelUp | Key::Left)
}

/// Where a page key lands: `by` stops on from `at`, clamped to the list's last stop. It does not
/// wrap - a page that wrapped would jump from the bottom of a list to its top, where an arrow, one
/// row at a time, wraps without costing anybody their place.
fn page(at: usize, n: usize, up: bool, by: usize) -> usize {
    if up {
        at.saturating_sub(by)
    } else {
        (at + by).min(n - 1)
    }
}

/// Rows a notch of the wheel moves: three, as on every other list here.
const WHEEL_STOPS: usize = 3;

impl App {
    /// The keys of the surface in front, and of no other: the stack's top, which is the same value
    /// `main_area` draws. The key is looked up in that surface's table; a key it does not name falls
    /// through to the shared rules: Esc and ctrl-c pop, and Enter is owned (`Surface::owns_enter`).
    pub(crate) fn key_surface(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        if let Some(s) = self.focused_surface() {
            // A `/` filter's own two keys, before the pane's: Esc takes the filter down rather than
            // the pane - the reader wants their rows back - and Enter is the row's, because what is
            // typed into the composer is a question about the list and not a message.
            if self.filtering() {
                match k {
                    Key::Esc => {
                        self.clear_filter();
                        return ControlFlow::Break(None);
                    }
                    Key::Enter => {
                        if let Some(b) = self.binding_for(s, k) {
                            let _ = self.surface_act(s, b.act, k);
                        }
                        return ControlFlow::Break(None);
                    }
                    _ => {}
                }
            }
        }
        let Some(s) = self.focused_surface() else {
            return ControlFlow::Continue(());
        };
        if let Some(b) = self.binding_for(s, k)
            && let ControlFlow::Break(r) = self.surface_act(s, b.act, k)
        {
            return ControlFlow::Break(r);
        }
        match k {
            Key::Esc | Key::CtrlC => {
                // A plugin pane's Esc leaves the VIEW before it leaves the pane (C3's ladder:
                // detail, then view, then the pane). The detail is a surface, so the pop below is
                // already that step; a view is not a surface, so this one is the pane's own.
                if self.plugin_esc() {
                    return ControlFlow::Break(None);
                }
                // A message cursor is a mode inside the view, so Esc leaves it before it leaves the
                // view: the composer has the keys again, and the chat is where it was.
                if s == Surface::Rooms && self.rooms_cursor_drop() {
                    return ControlFlow::Break(None);
                }
                // A note being typed on the branch pane is dropped before the pane is: the notes
                // written so far stay, and the next Esc closes it.
                if s == Surface::Branch && self.branch.marked.take().is_some() {
                    self.say(
                        "the marked line is dropped - the notes stay; esc again closes the pane",
                    );
                    return ControlFlow::Break(None);
                }
                // A plugin's pane leaving the screen is the daemon's business too (`PaneClose`):
                // the host keeps a refresh clock per open pane, and a dashboard nobody is looking
                // at must stop reading files. The pop below is silent, hence a step of its own.
                if self.focused_surface() == Some(Surface::PluginPane) {
                    return ControlFlow::Break(self.close_plugin());
                }
                self.pop_surface();
                ControlFlow::Break(None)
            }
            // Swallowed, and said: with a line typed, Enter over a reading pane did nothing.
            Key::Enter if s.owns_enter() => {
                if !self.editor.text().is_empty() {
                    self.say("this pane takes enter — your line is held; esc closes the pane, then enter sends it");
                }
                ControlFlow::Break(None)
            }
            _ => ControlFlow::Continue(()),
        }
    }

    /// One act, on one surface. `Continue` is the act declining - nothing to act on - and the
    /// key then falls through as though no binding had named it.
    pub(crate) fn surface_act(
        &mut self,
        s: Surface,
        act: Act,
        k: &Key,
    ) -> ControlFlow<Option<Action>> {
        // A key that is not the archive ends its arm: the second press is the confirmation. A
        // letter typed into the composer is unbound here and never reaches a binding, so it
        // cannot disarm anything - the arm's own clock ends that case (`archive::ARM_MS`).
        if !matches!(act, Act::Remove | Act::Undo) {
            self.clear_archive_arm();
        }
        let up = upward(k);
        match act {
            Act::Swallow => ControlFlow::Break(None),
            // The window moves in the surface's own units: a line for an arrow, a page for a page
            // key, three lines a notch. `pane_scroll` clamps against the last draw's numbers,
            // because the key handler has no width or height and a guessed clamp walks past the end.
            Act::Scroll => {
                let by = match k {
                    Key::PageUp | Key::PageDown => self.screen_rows.max(1),
                    Key::WheelUp | Key::WheelDown => 3,
                    _ => 1,
                };
                self.scroll_pane(up, by);
                ControlFlow::Break(None)
            }
            Act::Cursor => self.cursor_by(s, up, None),
            // A page key on a list whose window is drawn around its cursor: a scroll moves the
            // picture, and the picture is a function of the cursor - so the page is a cursor move.
            Act::Page => self.page_act(s, k),
            Act::Roster => self.rooms_toggle_roster(),
            Act::DismissSend => self.rooms_dismiss_send(),
            Act::RoomDm => self.rooms_dm_selected(),
            // Enter on an empty composer in `/rooms` reads the message under the cursor first - its
            // picture, its first link - and only then the failed line's resend it has always been.
            Act::ResendSend => match self.rooms_enter() {
                ControlFlow::Break(r) => ControlFlow::Break(r),
                ControlFlow::Continue(()) => self.rooms_resend_send(),
            },
            // The room's chat keys act on the message under the cursor. With no cursor they
            // decline and the key is the composer's.
            Act::RoomCursor => {
                // Tab puts the cursor on the newest message; a channel with nothing in it has none to
                // put it on, and the key is not the composer's even then.
                self.rooms_cursor_newest();
                ControlFlow::Break(None)
            }
            Act::RoomSwitcher => self.rooms_switcher(),
            Act::RoomUnread => self.rooms_jump(Jump::Unread),
            Act::RoomTail => self.rooms_jump(Jump::Tail),
            Act::RoomCopy => self.rooms_copy(),
            Act::RoomThread => self.rooms_thread(),
            Act::RoomSearchStep(forward) => self.rooms_search_step(forward),
            Act::RoomReply => {
                let Some(seq) = self.rooms_cursor() else {
                    return ControlFlow::Continue(());
                };
                self.rooms_set_reply(Some(seq));
                ControlFlow::Break(None)
            }
            Act::Open => self.open_act(s),
            // The pane's `?`: the card listing every key it takes.
            Act::Keys => ControlFlow::Break(self.open_key_card(s)),
            Act::Alt => self.todos_alt(),
            // `w` opens what the selected row waits on - the keyboard's half of the click on its
            // `waits on …` link (`App::open_wait`). A row that waits on nothing declines, and the
            // letter stays the composer's.
            Act::WaitsOn => match self.selected_wait() {
                Some(w) => ControlFlow::Break(self.open_wait(&w)),
                None => ControlFlow::Continue(()),
            },
            Act::Peek => self.subagents_peek(),
            Act::Model => self.subagents_model(),
            // `O` on a child's row: the explicit reopen from the store. Enter only looks.
            Act::Resume => self.subagents_resume(),
            // The skills pane's `s`: hand the skill to the session. The daemon loads the body and
            // writes the message, so the head never holds one. The branch pane's: hand the batch
            // of notes over, as one message the head does hold (`app::branch`).
            Act::Hand => {
                if s == Surface::Branch {
                    self.branch_send()
                } else {
                    self.skill_hand()
                }
            }
            // The branch pane's own three: mark the line under the cursor, drop the note under
            // it, read the branch again.
            Act::Mark => self.branch_mark(),
            Act::DropNote => self.branch_drop_note(),
            Act::ReadAgain => self.branch_read_again(),
            // `o` goes into the reviewer's session: the row under the cursor, or the one opened
            // whole.
            Act::Reviewer => ControlFlow::Break(self.go_to_reviewer()),
            // `del` kills the job or retires the monitor under the cursor; with none live it declines.
            Act::KillJob => match self.kill_selected_job(s) {
                Some(a) => ControlFlow::Break(Some(a)),
                None => ControlFlow::Continue(()),
            },
            Act::Retire => match self.retire_selected_monitor() {
                Some(a) => ControlFlow::Break(Some(a)),
                None => ControlFlow::Continue(()),
            },
            // Enter reads the same subagent again, because a running one has new output.
            Act::Reread => match self.sub_out.as_ref() {
                Some(v) => {
                    let id = v.session_id.clone();
                    self.ask_peek(&id);
                    ControlFlow::Break(Some(Action::Peek(id)))
                }
                None => ControlFlow::Continue(()),
            },
            // A job's output pages: → and Enter ask for the page after the one on screen (or
            // re-read the end of a running job), ← walks back. `→` keeps the empty-composer guard
            // Enter does not have, because it is a cursor key first and a half-typed line moves.
            Act::PageOut => ControlFlow::Break(self.job_out_page(!matches!(k, Key::Left))),
            Act::Expand | Act::Collapse => self.picker_fold(act == Act::Expand),
            // `tab` moves between the queue's two views, and the strip the pane draws says so.
            // It works over an empty queue too: the strip still says which half you are looking at.
            Act::View => {
                self.queue_view = self.queue_view.other();
                ControlFlow::Break(None)
            }
            Act::Verb(v) => self.queue_verb(v),
            // `/`: the line the pane is narrowed by. The composer's line becomes the filter, so what
            // is typed next narrows the rows instead of being a message (see `app::filter`).
            Act::Filter => {
                self.start_filter();
                ControlFlow::Break(None)
            }
            // A plugin's own keys, read from the view on the screen: a panel's key, `f`, `l`, or
            // an action letter of the selected stop.
            Act::PluginKey => self.plugin_key(k),
            // `d` folds the done group away, or opens it: the switch is this head's
            // ([`App::toggle_todos_fold_done`]), so nothing goes to the daemon and the pane draws
            // the answer on the next frame.
            Act::FoldDone => {
                self.toggle_todos_fold_done();
                ControlFlow::Break(None)
            }
            // `del` on the session list: arm, or archive. See `app::archive`.
            Act::Remove => ControlFlow::Break(self.archive_selected()),
            // `ctrl-z`: the last archive, back. A wrong archive is a row in another group, not a
            // keystroke that loses anything, so one word brings it back.
            Act::Undo => ControlFlow::Break(self.unarchive_last()),
        }
    }

    /// A page key on a list: the cursor moves a page of stops, so the window that follows it moves
    /// too. The rooms view's page keys scroll its chat, which is the list a reader pages there.
    fn page_act(&mut self, s: Surface, k: &Key) -> ControlFlow<Option<Action>> {
        // A page is the window less one row: the row above the new page keeps the reader's place.
        let by = match (s, k) {
            (_, Key::WheelUp | Key::WheelDown) => WHEEL_STOPS,
            (Surface::Picker, _) => self.picker_height().saturating_sub(1).max(1),
            _ => self.screen_rows.saturating_sub(1).max(1),
        };
        // The window moves a page too, so rows past the last stop are reached; the picker's
        // window is drawn around its cursor and has none.
        match s {
            Surface::Picker => {}
            Surface::Rooms => {
                self.scroll_pane(upward(k), self.screen_rows.max(1));
                return ControlFlow::Break(None);
            }
            _ => self.scroll_pane(upward(k), by),
        }
        self.cursor_by(s, upward(k), Some(by))
    }

    /// Up/down on a list walks its one enumeration of stops, the same one `▸`, Enter and a click
    /// read, wrapping at the ends with the window following. `by` is a page, clamped instead of
    /// wrapped.
    fn cursor_by(
        &mut self,
        s: Surface,
        up: bool,
        by: Option<usize>,
    ) -> ControlFlow<Option<Action>> {
        let mv = |at: usize, n: usize| match by {
            None => step(at, n, up),
            Some(by) => page(at, n, up, by),
        };
        match s {
            Surface::Picker => {
                let n = self.picker_rows().len();
                if n == 0 {
                    return ControlFlow::Continue(());
                }
                self.picker_seat_pending = false;
                self.picker_sel = mv(self.picker_sel.min(n - 1), n);
            }
            // The view follows the config cursor, its `from …` line too (`config_follow`).
            Surface::Config => {
                let n = self.config_rows().len().max(1);
                self.config_sel = mv(self.config_sel.min(n - 1), n);
                self.config_follow();
            }
            Surface::Todos => {
                let stops = self.todos_stops();
                if stops.is_empty() {
                    return ControlFlow::Continue(());
                }
                let n = stops.len();
                self.todos_sel = mv(self.todos_sel.min(n - 1), n);
                self.sync_repo_from_stop(&stops);
                self.scroll_into_view(self.todos_row_of());
            }
            Surface::Queue => {
                let n = self.queue_stop_count();
                if n == 0 {
                    return ControlFlow::Continue(());
                }
                self.queue_sel = mv(self.queue_sel.min(n - 1), n);
                self.scroll_into_view(self.queue_row_of());
            }
            Surface::Standing => {
                // The rows a `/` filter keeps: the cursor walks what is DRAWN, not the whole list.
                let n = self.standing_hits().len();
                if n == 0 {
                    return ControlFlow::Continue(());
                }
                self.standing_sel = mv(self.standing_sel.min(n - 1), n);
                self.scroll_into_view(self.standing_row_of());
            }
            Surface::Skills => {
                let n = self.skill_hits().len();
                if n == 0 {
                    return ControlFlow::Continue(());
                }
                self.skills_sel = mv(self.skills_sel.min(n - 1), n);
                self.scroll_into_view(self.skills_row_of());
            }
            Surface::Subagents => {
                let n = self.subagent_stops().len();
                if n == 0 {
                    return ControlFlow::Continue(());
                }
                self.subagents_sel = mv(self.subagents_sel.min(n - 1), n);
                self.scroll_into_view(self.subagents_row_of());
            }
            Surface::Jobs => {
                let n = self.job_stops().len();
                if n == 0 {
                    return ControlFlow::Continue(());
                }
                self.jobs_sel = mv(self.jobs_sel.min(n - 1), n);
                self.scroll_into_view(self.jobs_row_of());
            }
            Surface::Monitors => {
                let n = self.monitor_stops().len();
                if n == 0 {
                    return ControlFlow::Continue(());
                }
                self.monitors_sel = mv(self.monitors_sel.min(n - 1), n);
                self.scroll_into_view(self.monitors_row_of());
            }
            Surface::Branch => {
                let n = self.branch_stops().len();
                if n == 0 {
                    return ControlFlow::Continue(());
                }
                self.branch.sel = mv(self.branch.sel.min(n - 1), n);
                self.scroll_into_view(self.branch_row_of());
            }
            // A plugin's pane: the cursor walks its STOPS - the lines and rows with an id, the
            // markdown items and the findings (C3) - and the window follows it.
            Surface::PluginPane => {
                let n = self.plugin_stops().len();
                if n == 0 {
                    return ControlFlow::Continue(());
                }
                self.plugin_sel = mv(self.plugin_sel.min(n - 1), n);
                self.scroll_into_view(self.plugin_row_of());
            }
            Surface::Rooms => {
                // With a message cursor up the arrows walk messages; with none they switch
                // channel, which is what they have always done in this view.
                if let ControlFlow::Break(r) = self.rooms_cursor_move(up) {
                    return ControlFlow::Break(r);
                }
                self.rooms_step(up)
            }
            // The hits the daemon answered with; with none there is no row to walk, and every
            // key is the find bar's, which owns them while it is open.
            Surface::Search => {
                let n = self.find.as_ref().map_or(0, |f| f.results.len());
                if n == 0 {
                    return ControlFlow::Break(None);
                }
                self.search_move(!up);
            }
            // The `/pane` listing walks its panes; any other listing is text, and scrolls.
            Surface::Listing => {
                let n = self.listed_panes().len();
                if n == 0 {
                    if by.is_none() {
                        self.scroll_pane(up, 1);
                    }
                    return ControlFlow::Break(None);
                }
                self.pane_listing_sel = mv(self.pane_listing_sel.min(n - 1), n);
                if let Some(r) = self.pane_listing_rows.get(self.pane_listing_sel).cloned() {
                    self.scroll_into_view(r.end.saturating_sub(1));
                    self.scroll_into_view(r.start);
                }
            }
            _ => return ControlFlow::Continue(()),
        }
        ControlFlow::Break(None)
    }

    /// Enter on a list: the row's act.
    pub(crate) fn open_act(&mut self, s: Surface) -> ControlFlow<Option<Action>> {
        match s {
            // The session under the cursor. The empty-composer rule is the binding's: a
            // half-typed id's Enter still means the id, and `submit` takes it.
            Surface::Picker => {
                // The row's own act, from whichever list is drawn: `switch` on a session, `fold`
                // on a group (`app::sessions_pane`). The layer decides which rows act and how;
                // the head performs it.
                let Some(row) = self.picker_row() else {
                    return ControlFlow::Continue(());
                };
                let Some(act) = row.enter.clone() else {
                    // A row with no act on Enter - there is none in this tree - must say nothing
                    // rather than look like a broken key.
                    return ControlFlow::Break(None);
                };
                ControlFlow::Break(self.perform(&row.id, &act))
            }
            // Changes the row under the cursor when it is one that can change now, and says why
            // when it is not.
            Surface::Config => ControlFlow::Break(self.config_change()),
            Surface::Todos => self.todos_read(),
            Surface::Queue => {
                // A row that folds is folded by Enter, before Enter means open the entry: the
                // history's own row says `enter opens it` and carries `{"fold": true}`, so the
                // finished rows cannot be reached at all without this.
                if self.queue_fold() {
                    return ControlFlow::Break(None);
                }
                // What Enter opens is the ENTRY, with the ask it was produced under, the state and
                // its reason, and the verdict's evidence. The id comes from the row that was DRAWN,
                // so a pane drawn by a layer opens the row being looked at.
                let Some(id) = self.queue_selected_id() else {
                    return ControlFlow::Continue(());
                };
                self.queue_open = Some(id);
                self.push_surface(Surface::QueueEntry);
                ControlFlow::Break(None)
            }
            Surface::Standing => {
                if self.standing.is_empty() {
                    return ControlFlow::Continue(());
                }
                self.open_note();
                ControlFlow::Break(None)
            }
            Surface::Skills => self.skill_open(),
            Surface::Subagents => self.subagents_enter(),
            Surface::Jobs => self.jobs_enter(),
            Surface::Search => ControlFlow::Break(self.search_open()),
            Surface::Monitors => {
                self.open_monitor_details();
                ControlFlow::Break(None)
            }
            // Enter reads the stop under the cursor whole: a finding with its evidence, its fix
            // and its verify; a row with its `detail` (C3).
            Surface::PluginPane => ControlFlow::Break(self.plugin_enter()),
            Surface::Listing => self.open_listed_pane(),
            _ => ControlFlow::Continue(()),
        }
    }

    /// `→` and `←` on the session picker. `→` expands the row, or walks into its first child when
    /// already expanded; `←` collapses it, or walks out to its parent. Only the row under the
    /// cursor ever closes.
    fn picker_fold(&mut self, open: bool) -> ControlFlow<Option<Action>> {
        let rows = self.picker_rows();
        if rows.is_empty() {
            return ControlFlow::Continue(());
        }
        let at = self.picker_sel.min(rows.len() - 1);
        let row = rows[at].clone();
        // The row's own fold, when the key has one to give: `→` expands a closed row, `←`
        // collapses an open one. The row itself stays on the list, so the cursor needs no move.
        if (open && row.folds_open()) || (!open && row.is_open()) {
            self.set_row_fold(&row.id, open);
            return ControlFlow::Break(None);
        }
        // Nothing to fold this way, so the key walks the tree instead: into the row's first row
        // for `→`, out to the row it is drawn under for `←`. The ends of the tree are the ends of
        // the gesture, and the cursor does not leave the list it was on.
        if let Some(to) = tree_step(&self.sessions, &rows, at, open) {
            self.picker_sel = to;
        }
        ControlFlow::Break(None)
    }

    /// Enter on the subagent tree IS the view of that child: Enter means one thing everywhere in
    /// this head, and a row is a child, not a status. The view is opened the way a file is - it
    /// shows the child and changes nothing about it. A session the daemon holds seats the head in it
    /// ([`App::view_child`], the plain `Switch`); a session it does not - a finished child, a row the
    /// daemon closed without telling this head - opens the child's PAGE
    /// ([`App::open_child_page`]), and a view trip refused mid-flight lands on that page too. Enter
    /// itself NEVER asks the store door: opening a closed session is a state change, and the key
    /// that reopens is the pane's own `O` ([`App::subagents_resume`]). The group row is the other
    /// thing Enter means here - Enter on it unfolds the finished children, the rule the todos pane
    /// keeps.
    fn subagents_enter(&mut self) -> ControlFlow<Option<Action>> {
        let stops = self.subagent_stops();
        let Some(stop) = stops.get(self.subagents_sel.min(stops.len().saturating_sub(1))) else {
            return ControlFlow::Continue(());
        };
        match *stop {
            SubStop::Finished => {
                self.subagents_finished_open = !self.subagents_finished_open;
                ControlFlow::Break(None)
            }
            SubStop::Agent(i) => {
                let id = self.subagents[i].session_id.clone();
                self.close_surface(Surface::Subagents);
                ControlFlow::Break(self.open_child(id))
            }
        }
    }

    /// `O`: reopen the child under the cursor from the store and seat the head in it. Looking at
    /// a row (Enter) must never reopen a session, so reopening has its own key.
    /// `queued`/`opening` have no session anywhere yet, store included, and say so.
    fn subagents_resume(&mut self) -> ControlFlow<Option<Action>> {
        let stops = self.subagent_stops();
        let Some(SubStop::Agent(i)) = stops
            .get(self.subagents_sel.min(stops.len().saturating_sub(1)))
            .copied()
        else {
            return ControlFlow::Continue(());
        };
        let row = self.subagents[i].clone();
        if let Some(why) = row.no_session_yet() {
            self.say(&format!(
                "that subagent is {why} - the store has no rows of its own to open yet"
            ));
            return ControlFlow::Break(None);
        }
        self.close_surface(Surface::Subagents);
        ControlFlow::Break(self.enter_child(row.session_id))
    }

    /// The brief a queued child was spawned with, opened whole: the text the `Subagent` event carried
    /// and the row has no room for, with the daemon's own sentence about the cap under it. `p`'s door
    /// for a queued child - the only text behind that row - and a click reads through it too.
    pub(super) fn read_queued_brief(&mut self, i: usize) {
        // `task` is the brief the spawn carried and the only text behind the row. `prompt` is not a
        // stand-in for it: on a queued row that is the daemon's one-line reason for waiting, which the
        // row already shows - a popup of it would pass a reason off as the instruction.
        let row = &self.subagents[i];
        let text = row.task.trim().to_string();
        let name = row.name();
        if text.is_empty() {
            self.say("that subagent is queued, and the daemon sent no brief with it");
            return;
        }
        // The daemon's own sentence about what it is waiting behind, under the brief it was sent with.
        let text = match row.queued_for() {
            Some(why) => format!("{text}\n\n{why}"),
            None => text,
        };
        self.open_text_popup(text, (format!("queued · {name}"), rano::style::Role::Faint));
    }

    /// `p`: reading, not moving. The output opens on the `Peeked` reply and this head never leaves
    /// the session it is in - the whole argument for the `Peek` frame. Nothing to read under the fold
    /// header, so `p` on it falls through. A queued child has a brief and no session, so `p` reads
    /// the text the spawn carried rather than asking the daemon for output.
    fn subagents_peek(&mut self) -> ControlFlow<Option<Action>> {
        let stops = self.subagent_stops();
        let Some(SubStop::Agent(i)) = stops
            .get(self.subagents_sel.min(stops.len().saturating_sub(1)))
            .copied()
        else {
            return ControlFlow::Continue(());
        };
        let row = &self.subagents[i];
        if row.is_queued() {
            self.read_queued_brief(i);
            return ControlFlow::Break(None);
        }
        if let Some(why) = row.no_session_yet() {
            self.say(&format!("that subagent is {why} - nothing to read yet"));
            return ControlFlow::Break(None);
        }
        let id = row.session_id.clone();
        self.ask_peek(&id);
        ControlFlow::Break(Some(Action::Peek(id)))
    }

    /// `M`: the model of the child under the cursor. It is the switch into that child and THEN the
    /// card, because a model card is aimed at the session the head is seated in: what it lists, what
    /// it prices and what the line it emits is sent to are all that session's own. Drawn from over
    /// here it would be the parent's models wearing the child's name. The ask is held until a
    /// `Hello` arrives for THAT session (the head's `model_card_for`), so a switch that lands
    /// elsewhere never opens the wrong card.
    fn subagents_model(&mut self) -> ControlFlow<Option<Action>> {
        let stops = self.subagent_stops();
        let Some(SubStop::Agent(i)) = stops
            .get(self.subagents_sel.min(stops.len().saturating_sub(1)))
            .copied()
        else {
            return ControlFlow::Continue(());
        };
        let row = &self.subagents[i];
        if let Some(why) = row.no_session_yet() {
            self.say(&format!(
                "that subagent is {why} - no session to pick a model for"
            ));
            return ControlFlow::Break(None);
        }
        // The card is aimed at a LIVE seat: over a child whose session is closed there is no
        // session to pick for, and the trip M makes would land on the page with a card that has
        // nowhere to open. `O` first, then `M`.
        if row.is_finished() && !self.child_holds_a_hub(&row.session_id) {
            self.say(
                "that subagent's session is closed - no live session to pick a model for; O opens it",
            );
            return ControlFlow::Break(None);
        }
        self.model_card_for = Some(row.session_id.clone());
        self.subagents_enter()
    }

    /// Enter on the todos pane reads the row under the cursor whole, in an overlay - the one place a
    /// row longer than the pane can be read at all. The add control is the exception: there is no
    /// text there. With a line typed, the composer's Enter is the answer (`submit`).
    fn todos_read(&mut self) -> ControlFlow<Option<Action>> {
        let stops = self.todos_stops();
        let Some(stop) = stops.get(self.todos_sel.min(stops.len().saturating_sub(1))) else {
            return ControlFlow::Continue(());
        };
        match stop {
            TodoStop::Add => self.open_todo_card(),
            // A row waiting on YOU opens its question, the act the row is waiting for. The card
            // carries the row's words, so nothing the read overlay shows is lost.
            TodoStop::Mine(content) | TodoStop::Theirs(content)
                if self.operator_asks().iter().any(|a| &a.content == content) =>
            {
                let content = content.clone();
                self.open_operator_ask(Some(&content));
            }
            row => {
                self.todos_open = Some(row.clone());
                self.push_surface(Surface::TodoRow);
            }
        }
        ControlFlow::Break(None)
    }

    /// `x` is the todos pane's own acts: the card on the control, the toggle on one of the
    /// operator's rows, the unfold on a repo item. On the model's rows there is no act to perform,
    /// said rather than left as a key that does nothing. Half-typed, tab completes a `/command`.
    fn todos_alt(&mut self) -> ControlFlow<Option<Action>> {
        let stops = self.todos_stops();
        let Some(stop) = stops
            .get(self.todos_sel.min(stops.len().saturating_sub(1)))
            .cloned()
        else {
            return ControlFlow::Continue(());
        };
        // The stop the cursor is on, kept so a row that MOVES under the key is followed rather
        // than left behind - see the `Mine` arm below.
        let was = stop.clone();
        match stop {
            TodoStop::Add => {
                self.open_todo_card();
                ControlFlow::Break(None)
            }
            // Marking done is the operator's own row, though the status is the model's act too: the
            // daemon's `set_operator_states` is its own door and `/todo done N` the typed one. A
            // completed row reopens, because a cursor that only goes one way cannot be corrected.
            TodoStop::Mine(content) => {
                use letibot_sessionlog::event::TodoStatus;
                let mut mine = self.operator_todos();
                if let Some(t) = mine.iter_mut().find(|t| t.content == content) {
                    t.status = if t.status == TodoStatus::Completed {
                        TodoStatus::Pending
                    } else {
                        TodoStatus::Completed
                    };
                }
                self.say("toggled");
                self.echo_operator_todos(mine.clone());
                // The cursor follows the ROW, not the index it had: marking a row done moves it into
                // the done group, and an index kept across that lands on whichever row slid into the
                // hole. The next DRAW scrolls to where the row landed.
                let stops = self.todos_stops();
                if let Some(at) = stops.iter().position(|here| *here == was) {
                    self.todos_sel = at;
                }
                self.todos_follow = true;
                ControlFlow::Break(Some(Action::SetOperatorTodos {
                    items: mine,
                    moved: Vec::new(),
                }))
            }
            TodoStop::Repo(i) => {
                self.repo_sel = i;
                self.repo_open = !self.repo_open;
                self.scroll_into_view(self.todos_row_of());
                ControlFlow::Break(None)
            }
            // Said, not silently nothing: the model moves its own row's status and the operator
            // may not, and a Tab that did nothing would read as a pane that stopped answering.
            TodoStop::Theirs(_) => {
                self.say("that row is the model's — nothing here moves it; enter reads it whole");
                ControlFlow::Break(None)
            }
        }
    }

    /// The person's queue verbs: approve, veto, remove, restart - each the SAME verb its typed
    /// spelling sends (`Action::Slash`), so key and verb cannot drift, and a row the daemon would
    /// refuse is said, not sent (`verb_moves`). Only on an empty composer, and on the row's own id.
    fn queue_verb(&mut self, verb: Verb) -> ControlFlow<Option<Action>> {
        let Some(id) = self.queue_selected_id() else {
            return ControlFlow::Continue(());
        };
        ControlFlow::Break(self.queue_verb_on(verb, &id))
    }

    /// One verb, on one entry: the key's act, and the act a plugin row carries. The row is looked up
    /// in the snapshot by id, because whether the daemon would take the verb is a question about
    /// the row's STATE (`verb_moves`); a row not in the last snapshot is said, not sent.
    pub(crate) fn queue_verb_on(&mut self, verb: Verb, id: &str) -> Option<Action> {
        let review = self.queues.reviews.iter().find(|r| r.id == id);
        let merge = self.queues.merges.iter().find(|m| m.id == id);
        let (selected, branch, repository, target) = match (review, merge) {
            (Some(r), _) => (
                Selected::Review(r),
                r.branch.clone(),
                r.repository.clone(),
                r.target.clone(),
            ),
            (None, Some(m)) => (
                Selected::Merge(m),
                m.branch.clone(),
                m.repository.clone(),
                m.target.clone(),
            ),
            (None, None) => {
                let said = format!(
                    "`{id}` is not in the last snapshot of the queue — it may have moved out of \
                     the window. Nothing was sent."
                );
                self.say(&said);
                return None;
            }
        };
        if let Err(why) = verb_moves(verb, &selected) {
            let said = format!(
                "`{branch}`: {} does nothing here — {why}. Nothing was sent.",
                verb.word()
            );
            self.say(&said);
            return None;
        }
        // `regate` is about the row's TARGET, named with its repository so the re-gate reaches the
        // project the row is in and not the session's own.
        let line = if verb == Verb::Regate {
            format!("queue regate {repository} {target}")
                .trim()
                .to_string()
        } else {
            // In the scope the pane shows: the daemon acts in this session's repository unless the
            // line names another, so a row the pane drew under `/queue all` is sent under `all`.
            format!("queue {}{} {id}", self.queue_scope.prefix(), verb.word())
        };
        Some(Action::Slash { line })
    }

    /// Enter on the jobs pane reads the row it is on, or folds the group - the shape the subagents
    /// pane keeps. The output opens in a pane, not in the conversation: the read is a
    /// `ReadJobOutput`, answered by a `JobOutput` event the overlay draws, with the list behind it.
    fn jobs_enter(&mut self) -> ControlFlow<Option<Action>> {
        let stops = self.job_stops();
        let Some(stop) = stops.get(self.jobs_sel.min(stops.len().saturating_sub(1))) else {
            return ControlFlow::Continue(());
        };
        match *stop {
            JobStop::Finished => {
                self.jobs_finished_open = !self.jobs_finished_open;
                ControlFlow::Break(None)
            }
            JobStop::Job(i) => {
                if self.session_id.is_empty() {
                    self.say("not attached to a session yet");
                    return ControlFlow::Break(None);
                }
                // A stop is a position in the rows on the screen; the job is found through the
                // filter that put them there.
                let Some(at) = self.job_hits().get(i).copied() else {
                    return ControlFlow::Continue(());
                };
                ControlFlow::Break(self.open_job_out(at))
            }
        }
    }

    /// The output window of job `i` of [`App::jobs`], opened on top of whatever is drawn: the jobs
    /// pane's Enter, and a click on a todo row's `waits on j97` link, so the two cannot come to
    /// show a job two ways.
    pub(crate) fn open_job_out(&mut self, i: usize) -> Option<Action> {
        let row = &self.jobs[i];
        let job = row.id.clone();
        // Where its output went, when it did not come here: the window for a redirected job is
        // empty by construction, so the pane needs the file's name.
        let redirect = row.redirect.clone();
        let command = row.command.clone();
        self.job_out = Some(JobOut {
            job: job.clone(),
            command,
            state: String::new(),
            never_ran: false,
            redirect,
            from: 0,
            to: 0,
            produced: 0,
            dropped: 0,
            lines: Vec::new(),
            next: None,
            back: Vec::new(),
            scroll: 0,
            loading: true,
            polling: false,
            asked_ms: self.now_ms,
            error: None,
        });
        self.push_surface(Surface::JobOut);
        Some(Action::ReadJobOutput { job, offset: 0 })
    }
}

/// Where a tree key lands: the first row under `at` for `→`, the row `at` sits under for `←`. The
/// indent answers, and the parent edge where the indent stops at three steps.
fn tree_step(
    sessions: &[SessionBrief],
    rows: &[crate::app::sessions_pane::Listed],
    at: usize,
    into: bool,
) -> Option<usize> {
    let row = rows.get(at)?;
    if into {
        // `→` reaches rows under the cursor only where the drawing put them there: a leaf, drawn
        // with nothing under it, is where the key stops.
        if !row.is_open() {
            return None;
        }
        return rows
            .get(at + 1)
            .filter(|next| next.depth > row.depth)
            .map(|_| at + 1)
            .or_else(|| {
                rows.iter().position(|r| {
                    r.session
                        .and_then(|i| sessions.get(i))
                        .is_some_and(|s| s.parent_session_id.as_deref() == Some(row.id.as_str()))
                })
            });
    }
    let above = (0..at).rev().find(|&i| rows[i].depth < row.depth);
    above.or_else(|| {
        let parent = sessions.get(row.session?)?.parent_session_id.as_deref()?;
        rows.iter().position(|r| r.id == parent)
    })
}
