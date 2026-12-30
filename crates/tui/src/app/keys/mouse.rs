//! The mouse, routed by what was drawn: a click and a wheel notch go to the topmost target the last
//! frame recorded under the pointer (`app::hits`), in that target's own rows.

use super::*;
use crate::app::panes::SubStop;
use std::ops::ControlFlow;

impl App {
    /// A card that owns every key is up - `allow-all`, a todo draft, a password, `!term close`,
    /// a prompt, a key ask, the diff popup. Their handlers take the mouse as one of their keys,
    /// so the pointer means nothing while one of them is in front.
    fn modal_up(&self) -> bool {
        self.mode_confirm.is_some()
            || self.todo_draft.is_some()
            || self.secret.is_some()
            || self.term_ask.is_some()
            || self.link_ask.is_some()
            || (self.prompt.is_some() && !self.prompt_away)
            || self.key_ask.is_some()
            || self.diff_popup.is_some()
    }

    /// Is the target still what is on the screen - a key earlier in the same read can have
    /// closed the pane or answered the card the last frame drew, and a click measured against
    /// that frame must not be answered by whatever is in its place now.
    fn still_drawn(&self, t: Target) -> bool {
        match t {
            Target::Surface(s) => self.focused_surface() == Some(s),
            Target::TodoWait => self.focused_surface() == Some(Surface::Todos),
            Target::RoomMember | Target::RoomChan => self.focused_surface() == Some(Surface::Rooms),
            Target::SideRow => !self.sidebar.rows.is_empty(),
            Target::SideBorder => self.sidebar.drawn,
            // The editor's column and its border are there only while the frame drew them: a key
            // earlier in the same read can have closed the pane.
            Target::EditorColumn | Target::EditorBorder => self.editor_col > 0 && self.editor_up(),
            Target::Conversation
            | Target::Notice
            | Target::NoteCard
            | Target::Picture
            | Target::Document
            | Target::Mermaid
            | Target::Proposal
            | Target::Media
            | Target::CallArgs => self.drawn() == Drawn::Conversation,
            // A finished child's line is a row of the conversation - the same test, and for
            // the same reason: a key earlier in the same read can have put a pane over it.
            Target::TaskAgent => self.drawn() == Drawn::Conversation,
            // And so is a call the turn is still drawing - it is below the history, inside
            // the conversation's own rectangle, and a pane over it is a pane over that.
            Target::LiveCall => self.drawn() == Drawn::Conversation,
            // A line of the window is a line only while the window is open - a key earlier in
            // the same read can have closed it (Esc, `ctrl-v`, a prompt sent), and the rows the
            // last frame recorded are then text again.
            Target::PayloadLine => self.payload_window_open(),
            // A decision's rows answer only while the decision the FRAME drew is the front
            // card: a key earlier in the same read can have answered it and another decision
            // taken the slot, and a row index from the old card marks a row on the new one.
            Target::Decision => match (&self.drawn_card, self.open.first()) {
                (Some((Target::Decision, drew)), Some(d)) => drew == &d.req_id,
                _ => false,
            },
            Target::QuitCard => self.quit_card,
            Target::ReseatCard => self.reseat_card_up(),
            // The setting card is a target only while it is the card in the slot: hidden
            // behind a decision it is not drawn, and a click at its old rows must not move
            // a cursor nobody can see.
            Target::SettingCard => {
                matches!(self.drawn_card, Some((Target::SettingCard, _))) && self.pick_card_up()
            }
            // The chrome's labels are drawn by whatever screen is up - the composer's two
            // edges and the header belong to no surface, so there is none that can have closed
            // under them between the frame and the click.
            Target::CountLabel(_)
            | Target::GitField
            | Target::HeaderRepo
            | Target::QueueStandings
            | Target::QueueStuck => true,
            // A pending switch's shortcut is on offer only while that switch still waits for a
            // moment the shortcut can promote it to: the daemon's row says, and the warning that
            // cleared it can have landed between the frame and the click.
            Target::ModelWhen(w) => self.model_shortcut_line(w).is_some(),
            // The compaction's `written` counter is a door only while the view it opens has
            // something to say: the warning that ends a fold clears `compacting`, and the frame
            // that recorded this hit may be older than that warning.
            Target::Written => self.summary_view_open(),
            // The wait words are a door only while a monitor is still in the daemon's wait list -
            // a fired or retired monitor's row is a different line, and the frame that recorded
            // this hit may be older than the event that replaced it.
            Target::WaitingMonitor => self
                .activity
                .waiting_on()
                .iter()
                .any(|w| matches!(w, letibot_sessionlog::activity::Waiting::Monitor(_))),
            // A link is drawn by whatever screen is up - the reply, a note, a pane - so the
            // record is the frame's own and nothing can have closed under it. A link the frame
            // no longer has is not in `link_targets`, which the click checks before it acts.
            Target::Link => true,
            // A panel's title is a door only while its pane is the one on the screen: the
            // frame that recorded it may have been covered by another pane since.
            Target::PluginPanel => self.focused_surface() == Some(Surface::PluginPane),
            Target::FlashNotice => self.status_click.is_some(),
        }
    }

    /// A click is answered from the last frame alone: the topmost target under the pointer, the
    /// stop on that row, that surface's act. It selects - Enter still switches, answers, opens -
    /// except on targets that are buttons; a click on no target is nobody's and falls through.
    pub(crate) fn key_click(&mut self, k: &Key) -> ControlFlow<Option<Action>> {
        let Key::Click { x, y } = *k else {
            return ControlFlow::Continue(());
        };
        let Some(hit) = self.hit_at(x, y).cloned() else {
            // A click aimed at nothing on the last frame is a click away from the card: the keys go
            // back to the composer, where the pointer was aimed.
            if self.card_focus && !self.open.is_empty() {
                self.unfocus_card();
            }
            return ControlFlow::Continue(());
        };
        // Anywhere on an entry is the entry - its second line too (a subagent's facts), the
        // same block that lights up under the pointer. See `App::stop_block`.
        let row = usize::from(y);
        let stop = hit.stop_at(row).or_else(|| {
            // The conversation's rows are a stop each, so a row without one is not the card above
            // it: two cards packed together have no blank between them, and reaching back made the
            // lower card's rows open the upper card's diff.
            if hit.target == Target::Conversation {
                return None;
            }
            // Except on the seam that counts what a panel could not draw: it is nobody's row, and a
            // block reaching across it would make a click on the count select the row above.
            if hit.target == Target::Surface(Surface::PluginPane)
                && self.plugin_seam_at.contains(&row)
            {
                return None;
            }
            self.stop_block(&hit, row).map(|(s, _)| s)
        });
        let target = hit.target;
        if !self.still_drawn(target) {
            return ControlFlow::Break(None);
        }
        // A click anywhere but on the card is a click away from it: the keys go back to the
        // composer. A click on the card's own rows or reply box hands them the other way, below.
        if self.card_focus && !self.open.is_empty() && target != Target::Decision {
            self.unfocus_card();
        }
        // A background run's line opens or folds that run in place (`app::background`). Read
        // before every other table, since the line is also the first row of the notices it stands
        // for and those tables would read it as one of them.
        if let Some(run) = self.background_at(y) {
            self.toggle_background(&run);
            return ControlFlow::Break(None);
        }
        // A run marker's clause opens its run, that kind only (`app::runclick`).
        if target == Target::Conversation
            && let Some(m) = self.marker_at(x, y).cloned()
        {
            self.open_marker(m);
            return ControlFlow::Break(None);
        }
        // The conversation's row acts through `App::conversation_act`, the table the hover reads. A
        // click on a settled row is `ctrl-v` on THAT row: the pointer names the row the keyboard
        // cannot.
        if target == Target::Conversation {
            match self.conversation_act(&hit, y) {
                Some(crate::app::pointer::ConvAct::Card(id)) => {
                    self.flip_card_tools(&id);
                    return ControlFlow::Break(None);
                }
                Some(crate::app::pointer::ConvAct::Row(_)) if self.toggle_row_window(y) => {
                    return ControlFlow::Break(None);
                }
                _ => {}
            }
        }
        self.click_on(target, stop)
    }

    fn click_on(&mut self, target: Target, stop: Option<usize>) -> ControlFlow<Option<Action>> {
        match (target, stop) {
            // The git field opens the repo card - the same card `/repo` opens.
            (Target::GitField, _) => {
                let _ = self.command("repo");
                return ControlFlow::Break(None);
            }
            // A click on the corner's repository runs `/queue /PATH`, so the pane and the verb
            // agree on scope. Scoped by `header_workspace()`, the tree the row draws, not
            // `wiring.workspace`.
            (Target::HeaderRepo, _) => {
                let Some(repo) = crate::gitfield::repo_of(&self.header_workspace()) else {
                    return ControlFlow::Break(None);
                };
                return ControlFlow::Break(
                    self.queue_in(QueueScope::Path(repo.display().to_string())),
                );
            }
            (Target::CountLabel(l), _) => {
                // A count label opens its pane through the label's chord.
                return ControlFlow::Break(self.toggle_surface(match l {
                    CountLabel::Subagents => Surface::Subagents,
                    CountLabel::Jobs => Surface::Jobs,
                    CountLabel::Monitors => Surface::Monitors,
                }));
            }
            // `/queue`'s own act through the verb's door, so a click keeps the rule a bare
            // `/queue` keeps: the pane opens on THIS session's repository, not on whatever scope
            // the last `/queue all` left - and a second click closes it, as the verb would.
            (Target::QueueStandings, _) => return ControlFlow::Break(self.command("queue")),
            (Target::QueueStuck, _) => return ControlFlow::Break(self.queue_stuck_own()),
            // The pending line's two shortcuts: the switch promoted to its moment, through the
            // verb's own line so a click and `/models NAME now` cannot disagree.
            (Target::ModelWhen(w), _) => {
                return ControlFlow::Break(
                    self.model_shortcut_line(w)
                        .map(|line| Action::Slash { line }),
                );
            }
            // The `written` counter opens the summary turn's own text, tailing it: the counter has
            // said HOW MUCH for as long as it has existed, and this is the first door onto WHERE.
            (Target::Written, _) => {
                self.open_summary_view();
                return ControlFlow::Break(None);
            }
            // The wait words open the monitors view - the same door the box-top count and
            // `/monitors` take, which also asks for the table on the way in.
            (Target::WaitingMonitor, _) => {
                return ControlFlow::Break(self.toggle_surface(Surface::Monitors));
            }
            // A file link opens in the editor pane at the line its `rano://` URL names (a
            // `file://` one still answers, for a frame drawn without the rewrite); anything else
            // goes to the platform's opener, the only process that can open a URL from here - this
            // head takes the mouse, so the terminal never gets the click to open it itself.
            (Target::Link, Some(k)) => {
                let url = self.link_targets.get(k).cloned();
                return ControlFlow::Break(url.and_then(|u| self.open_link(&u)));
            }
            // An edit or write row opens its change in the diff popup - the whole file with
            // the change inline; `ctrl-]` from there is the editor. A click elsewhere in the
            // conversation is nobody's and falls through.
            (Target::Conversation, Some(k)) => {
                if let Some((_, f)) = self.file_rows.get(k).cloned() {
                    // A change opens to be reviewed; a cited line has none, and opens the file
                    // there.
                    if f.change.is_some() {
                        self.open_diff_popup(&f);
                    } else {
                        self.open_in_editor(&f);
                    }
                }
                return ControlFlow::Break(None);
            }
            // A job's completion notice opens whole in a popup, like a diff click.
            (Target::Notice, Some(k)) => {
                self.open_notice_popup(k);
                return ControlFlow::Break(None);
            }
            // A call the turn is still drawing opens what its own row will - the diff popup for a
            // card with a change behind it, a sentence for one without, and a running digest's
            // part reader for its card. The record is keyed by the CALL, so a card whose
            // words changed since the frame still answers about the call.
            (Target::LiveCall, Some(k)) => {
                let call = self.call_rows.get(k).map(|(_, id)| id.clone());
                return ControlFlow::Break(call.and_then(|id| self.open_call(&id)));
            }
            // A finished child's line goes to the child: the popup only restated the notice the
            // model already had, and its conclusions are in its own conversation. It takes the same
            // VIEW door as Enter on the child's row - one decision, so a click can never reopen
            // what a key press only opens: a closed session lands on the child's page for
            // both. `esc` still gives the parent back as the list does.
            (Target::TaskAgent, Some(k)) => {
                let Some(session) = self.task_switches.get(k).cloned() else {
                    return ControlFlow::Break(None);
                };
                return ControlFlow::Break(self.open_child(session));
            }
            // A red target's warning opens whole in a popup, like a job's notice. The recovery
            // offer is the exception: the click is the one tap, `/retry`, and nothing to read.
            (Target::NoteCard, Some(i)) => {
                if self.note_cards.get(i).and_then(|c| c.code.as_deref()) == Some("provider_back") {
                    return ControlFlow::Break(Some(Action::Slash {
                        line: "/retry".into(),
                    }));
                }
                self.open_card_popup(i);
                return ControlFlow::Break(None);
            }
            // A todo row's `waits on j97` opens the job - a button, like the notice: the click is
            // the act and `w` on the row is the same act. A flash notice cut to its line opens
            // whole, and so does a progress the status row could not say all of.
            (Target::FlashNotice, _) => {
                if let Some((title, text)) = self.status_click.clone() {
                    self.open_text_popup(text, (title, rano::style::Role::Pending));
                }
                return ControlFlow::Break(None);
            }
            (Target::SideBorder, _) => return ControlFlow::Break(None),
            // The editor's border is the drag's, and a click on it is nobody's; anywhere else on
            // the column is the pane's, and takes the keyboard.
            (Target::EditorBorder, _) => return ControlFlow::Break(None),
            (Target::EditorColumn, _) => {
                if let Some(p) = self.edit_pane.as_mut() {
                    p.focused = true;
                    p.dirty = true;
                }
                return ControlFlow::Break(None);
            }
            (Target::SideRow, Some(k)) => {
                return ControlFlow::Break(self.sidebar_click(k));
            }
            (Target::RoomChan, Some(k)) => {
                if let Some((_, row)) = self.rooms.chan_rows.get(k).cloned() {
                    match row {
                        crate::app::rooms::ListRow::Chan(c) => {
                            if let crate::app::rooms::Chan::Session(id) = c {
                                return ControlFlow::Break(self.rooms_switch_session(id));
                            }
                            self.rooms_go(c);
                        }
                        other => return ControlFlow::Break(self.list_row_act(other)),
                    }
                }
                return ControlFlow::Break(None);
            }
            (Target::RoomMember, Some(k)) => {
                self.rooms_mention(k);
                return ControlFlow::Break(None);
            }
            (Target::TodoWait, Some(k)) => {
                return ControlFlow::Break(self.open_wait_link(k));
            }
            // A click on a panel's title opens that panel's view - C3's one click, and the
            // same act its key runs, through the same door.
            (Target::PluginPanel, Some(i)) => {
                return ControlFlow::Break(self.plugin_panel_key(i));
            }
            // A picture's row opens the picture, larger - the same act Enter does, and the
            // reason the thumbnail is a target at all (see `app::pictures`). A card in the chrome
            // is in front of the conversation: a click on the rows behind it is nobody's, since
            // what the person is looking at there is the card.
            (Target::Picture, Some(k)) => {
                if let Some(r) = self.picture_refs.get(k).cloned()
                    && !self.card_in_front()
                {
                    self.open_picture(&r);
                }
                return ControlFlow::Break(None);
            }
            // A markdown card opens the document whole: rano's markdown renderer over the
            // conversation, in the popup Esc closes. The row stays exactly where it was drawn.
            (Target::Document, Some(k)) => {
                if let Some(id) = self.document_refs.get(k).cloned() {
                    self.open_preview(&id);
                }
                return ControlFlow::Break(None);
            }
            // A mermaid card opens its picture whole in the viewer that scrolls: the diagram is
            // the card's reading, and the source is its `s` key there.
            // A proposal card takes the keyboard: its keys are named on its last row.
            (Target::Proposal, Some(k)) => {
                if let Some(key) = self.proposal_refs.get(k).cloned() {
                    self.focus_proposal(key);
                }
                return ControlFlow::Break(None);
            }
            (Target::Mermaid, Some(k)) => {
                if let Some((id, index)) = self.mermaid_refs.get(k).cloned() {
                    self.open_mermaid(&id, index);
                }
                return ControlFlow::Break(None);
            }
            // A model or video card opens its viewer in the popup: the same card, interactive.
            (Target::Media, Some(k)) => {
                if let Some(key) = self.media_refs.get(k).cloned() {
                    self.open_media_viewer(&key);
                }
                return ControlFlow::Break(None);
            }
            // The clause at a call's foot opens the whole of what the call carried: the brief or the
            // message its header cut to one line. The door is the clause's OWN row and not the call's
            // header, which already answers a click (the payload window).
            (Target::CallArgs, Some(k)) => {
                self.open_call_brief(k);
                return ControlFlow::Break(None);
            }
            // A line of the open window takes the reader there - the act is the offset the
            // arrows and the wheel move, not a second cursor. A row of the window that carries no
            // line (the header, the `… +N lines` seam) is the window's and moves nothing.
            (Target::PayloadLine, Some(line)) => {
                self.payload_click(line);
                return ControlFlow::Break(None);
            }
            (Target::PayloadLine, None) => return ControlFlow::Break(None),
            (
                Target::Conversation
                | Target::Notice
                | Target::NoteCard
                | Target::Picture
                | Target::Document
                | Target::Mermaid
                | Target::Proposal
                | Target::CallArgs,
                None,
            ) => {
                return ControlFlow::Continue(());
            }
            (_, None) => return ControlFlow::Break(None),
            (Target::Surface(s), Some(k)) => match s {
                // A click on a group's line folds it (`App::click_picker`): a session's row
                // only marks, and Enter still switches.
                Surface::Picker => self.click_picker(k),
                Surface::Todos => {
                    self.todos_sel = k;
                    let stops = self.todos_stops();
                    self.sync_repo_from_stop(&stops);
                }
                // A click on a queue row OPENS it - Enter's own act through the same door: a click
                // that only moved the mark left the detail behind a key already pressed and found
                // inert, and a queue row is a thing you open, not a thing you point at.
                Surface::Queue => {
                    self.queue_sel = k;
                    return self.open_act(Surface::Queue);
                }
                Surface::Subagents => {
                    self.subagents_sel = k;
                    // A QUEUED child's row is the one row a click READS: its brief is text already
                    // here that the row has no room for, so the click goes through `p`'s door. Every
                    // other row keeps the mark alone - its Enter LEAVES this session, and a click on
                    // a row is nobody's way to navigate away.
                    if let Some(SubStop::Agent(i)) = self.subagent_stops().get(k).copied()
                        && self.subagents.get(i).is_some_and(|r| r.is_queued())
                    {
                        self.read_queued_brief(i);
                        return ControlFlow::Break(None);
                    }
                }
                Surface::Jobs => self.jobs_sel = k,
                Surface::Monitors => self.monitors_sel = k,
                Surface::PluginPane => self.plugin_sel = k,
                Surface::Standing => self.standing_sel = k,
                Surface::Config => self.config_sel = k,
                // A `/pane` row opens its pane, as Enter does: the row is a door, not a mark.
                Surface::Listing => {
                    self.pane_listing_sel = k;
                    return self.open_act(Surface::Listing);
                }
                _ => return ControlFlow::Break(None),
            },
            // A click on a row marks it and gives the card the keys - Enter answers it from here; a
            // click on the card's reply box gives the keys to the box. Both are the explicit move
            // `key_decision` makes with ↑ and tab.
            (Target::Decision, Some(CARD_FIELD)) => {
                self.card_focus = true;
                self.card_in_field = true;
            }
            (Target::Decision, Some(k)) => {
                self.sel = k;
                self.card_focus = true;
                self.card_in_field = false;
            }
            // A stop that is not a choice is the card's consequence rows, drawn under both.
            (Target::QuitCard, Some(k)) if k != NO_CHOICE => self.quit_sel = k,
            (Target::QuitCard, Some(_)) => return ControlFlow::Break(None),
            (Target::ReseatCard, Some(k)) => {
                if let Some(c) = self.reseat.as_mut() {
                    c.sel = k;
                }
            }
            (Target::SettingCard, Some(k)) => {
                self.mode_sel = k;
                // The reader has taken the cursor, so a settings answer landing from here on must
                // not move it - see [`App::pick_unseeded`].
                self.pick_unseeded = false;
            }
        }
        ControlFlow::Break(None)
    }

    /// A wheel notch goes to the surface under the pointer and only to it: the pane or output
    /// scrolls, the conversation scrolls or pages its window, a decision card scrolls its content.
    /// `Continue` hands the notch on with no position; a card with nowhere to go moves nothing.
    pub(crate) fn wheel_at(&mut self, up: bool, x: u16, y: u16) -> ControlFlow<Option<Action>> {
        if self.modal_up() {
            return ControlFlow::Continue(());
        }
        let Some(target) = self.hit_at(x, y).map(|h| h.target) else {
            return ControlFlow::Continue(());
        };
        if !self.still_drawn(target) {
            return ControlFlow::Break(None);
        }
        const NOTCH: usize = 3;
        // A link is a click, not a wheel - a notch over a URL is handed on with no position,
        // so the transcript under the pointer still scrolls. A long reply is mostly URLs, and a
        // wheel that stopped dead over one would be the worse defect.
        if target == Target::Link {
            return ControlFlow::Continue(());
        }
        match target {
            Target::Surface(_) | Target::TodoWait | Target::PluginPanel | Target::RoomMember
            | Target::RoomChan
            | Target::SideRow
            | Target::SideBorder => {
                self.scroll_pane(up, NOTCH)
            }
            // A window, not an open run - a run is the conversation's own rows and the
            // conversation scrolls under it (see [`App::run_is_open`]).
            Target::Conversation | Target::Notice | Target::NoteCard | Target::Picture
            | Target::Document
            | Target::Mermaid
            | Target::Proposal
            | Target::Media
            | Target::CallArgs
            | Target::TaskAgent
            | Target::PayloadLine
            | Target::LiveCall
                if self.payload_window_open() =>
            {
                self.page_payload(up, NOTCH)
            }
            Target::Conversation | Target::Notice | Target::NoteCard | Target::Picture
            | Target::Document
            | Target::Mermaid
            | Target::Proposal
            | Target::Media
            | Target::CallArgs
            | Target::TaskAgent
            // A wheel over a live call's card scrolls the conversation - the card is a row of
            // it, and a notch that stopped dead over one would read as a frozen head.
            | Target::LiveCall => {
                // A notch aimed at a document's PAGE turns it, where a key sent at no row at all would
                // read the reader's own: the pointer says which card it was over, and at the ends of
                // the document the notch reaches the conversation unchanged.
                if target == Target::Conversation
                    && self.turn_pdf_page(up, NOTCH, self.line_at(y))
                {
                    return ControlFlow::Break(None);
                }
                let k = if up { Key::WheelUp } else { Key::WheelDown };
                self.scroll_conversation_rows(&k, up, NOTCH);
            }
            Target::Decision | Target::QuitCard | Target::ReseatCard => {
                self.scroll_card(up, NOTCH);
            }
            Target::SettingCard
            | Target::CountLabel(_)
            | Target::GitField
            | Target::HeaderRepo
            | Target::QueueStandings
            | Target::QueueStuck
            | Target::ModelWhen(_)
            | Target::FlashNotice
            // The wait words are a button but not a scroll, as the `written` counter below is.
            | Target::WaitingMonitor
            // A line of the window with no window up - `still_drawn` has already refused
            // this one, so it is here for the enum and not for a pointer that can reach it.
            | Target::PayloadLine => {}
            // The `written` counter is a button but not a scroll: a notch over it belongs to the
            // row's neighbours, and the popup it opens is the conversation's own rectangle.
            Target::Written => {}
            // The editor's column is rano's: a notch over it is nobody's here, and the two
            // arms exist because this match is exhaustive over the enum.
            Target::EditorColumn | Target::EditorBorder => {}
            // A link returned above, with the notch handed on: the arm is here because this
            // match is exhaustive over the enum and a missing arm is a click swallowed.
            Target::Link => {}
        }
        ControlFlow::Break(None)
    }
}
