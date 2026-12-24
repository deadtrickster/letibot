//! The head's place in the daemon: attaching, the link and getting it back, stopping,
//! and the tree of sessions this head can switch between.

use super::*;
use crate::ui::render::dur_human;
use letibot_sessionlog::client::Unreadable;
use letibot_sessionlog::origin::SessionOrigin;
use letibot_sessionlog::registry::short_id;
use letibot_sessionlog::view::Warned;

impl App {
    /// Which process this head is attached to: called by the caller that opened the socket, once per connection,
    /// including a reconnect, where the answer can be a different process. The head is the one holder of this fact,
    /// since `/status`, the farewell and the driver all read it from here.
    pub fn set_daemon_pid(&mut self, pid: Option<i32>) {
        self.daemon_pid = pid;
    }

    /// The daemon's pid, or `None` when the kernel would not name the peer.
    pub fn daemon_pid(&self) -> Option<i32> {
        self.daemon_pid
    }

    /// The stop this head is waiting on, or `None`: `Some` from the moment the frame goes out until the head exits.
    /// Read by the renderer for its line, by the driver for the four facts it observes, and by `main` for the
    /// farewell.
    pub fn stopping(&self) -> Option<&Stopping> {
        self.stopping.as_ref()
    }

    /// The same, to write the observations into. The driver is the only writer: it holds
    /// the socket, the clock and the pid, and none of those are the app's.
    pub fn stopping_mut(&mut self) -> Option<&mut Stopping> {
        self.stopping.as_mut()
    }

    /// The head has asked, and is now waiting. Called by the driver once, when the
    /// frame has been written (or failed to be), and never before - a head that showed
    /// this line while it had not sent anything would be lying about what it did.
    pub fn stop_began(&mut self, who: &str, sent: bool, pid: Option<i32>, now_ms: u64) {
        self.stopping = Some(Stopping {
            who: who.to_string(),
            since_ms: now_ms,
            deadline_ms: now_ms.saturating_add(STOP_DEADLINE_MS),
            sent,
            acked: false,
            closed: false,
            gone: false,
            pid,
            turn_busy: self.turn_busy(),
            forced: None,
        });
    }

    /// The head is stopping the daemon the forced way from the start, because the
    /// daemon is an older build. No stop frame went out - see [`ForceWhy::OlderDaemon`]  -
    /// so `sent` is false and the farewell says why rather than *could NOT be sent*.
    pub fn force_stop_began(&mut self, who: &str, pid: Option<i32>, why: ForceWhy, now_ms: u64) {
        self.stopping = Some(Stopping {
            who: who.to_string(),
            since_ms: now_ms,
            deadline_ms: now_ms,
            sent: false,
            acked: false,
            closed: false,
            gone: false,
            pid,
            turn_busy: self.turn_busy(),
            forced: Some(Forcing {
                why,
                since_ms: now_ms,
                outcome: None,
            }),
        });
    }

    /// The ordinary stop did not finish and the head is escalating, once: called when the deadline passes with the
    /// process still there. A second call is ignored, and if the escalation fails too the person is told what to run.
    pub fn force_stop_escalated(&mut self, why: ForceWhy, now_ms: u64) {
        if let Some(s) = self.stopping.as_mut()
            && s.forced.is_none()
        {
            s.forced = Some(Forcing {
                why,
                since_ms: now_ms,
                outcome: None,
            });
        }
    }

    /// The forced stop has an answer. `gone` is the force path's own observation of the
    /// process; it is folded into [`Stopping::gone`] so every reader sees one fact.
    pub fn force_stop_finished(&mut self, outcome: ForceOutcome) {
        if let Some(s) = self.stopping.as_mut()
            && let Some(f) = s.forced.as_mut()
        {
            if outcome.gone {
                s.gone = true;
            }
            f.outcome = Some(outcome);
        }
    }

    /// The protocol the attached daemon said it speaks in its `Hello`, or `None` before one.
    pub fn daemon_protocol(&self) -> Option<u32> {
        self.daemon_protocol
    }

    /// Whether the daemon echoed this feature in [`ServerFrame::Features`]: the one reading that
    /// says it will not drop the field the feature fills, which a version number cannot.
    pub(crate) fn accepts(&self, feature: &str) -> bool {
        self.daemon_features.iter().any(|f| f == feature)
    }

    /// Whether a plain detach should be sent on the way out: not while a stop is in flight, since the daemon's
    /// `Detach` handling would take this head off the session it is shutting down. The connection is going anyway.
    pub fn wants_detach(&self) -> bool {
        self.stopping.is_none()
    }

    /// The farewell this head owes after the screen is gone: a person who chose *stop* and got a running daemon
    /// learns it here, once, on stderr, rather than from `ps` a day later. `None` when there is nothing to say.
    pub fn stop_farewell(&self) -> Option<String> {
        let s = self.stopping.as_ref()?;
        let secs = s.since_ms.max(self.now_ms).saturating_sub(s.since_ms) / 1000;
        // A forced stop is always said, whether or not it worked: the person chose *stop* and the head did
        // something sharper, interrupting the turns and signalling the process, so the farewell says so and why,
        // even when the daemon is gone.
        let forced = s.forced.as_ref().map(|f| {
            let done = match &f.outcome {
                Some(o) if o.gone => format!("done: {}.", o.said),
                Some(o) => format!("the forced way did not finish it either: {}.", o.said),
                None => "the forced way had not finished when this head left.".to_string(),
            };
            format!("{}\n  {done}", f.why.line())
        });
        if s.gone {
            return forced;
        }
        // A `Bye` is not the daemon going: it is published from the connection thread the instant the stop is read,
        // so the wait is not cut short and this sentence is composed once `gone` settles. A `Bye` makes it stronger
        // rather than quieter, not a reason to stop waiting.
        let pid = pid_word(s.pid);
        let ask = if matches!(
            s.forced,
            Some(Forcing {
                why: ForceWhy::OlderDaemon { .. },
                ..
            })
        ) {
            "was not sent as a stop frame, because the daemon is an older build"
        } else if self.bye.is_some() {
            "was acknowledged, and the daemon began shutting down"
        } else if s.acked {
            "was acknowledged and did not stop"
        } else if s.sent {
            "was sent and never acknowledged"
        } else {
            "could NOT be sent"
        };
        let because = if s.turn_busy {
            // And a round can be inside a command: one worker runs the round's tools, so a stop arriving mid-command
            // waits for it, and that command's own deadline is what ends it.
            "A turn was running; the daemon interrupts it on the way out, so this is the \
             round a COMMAND is inside — and its own deadline is what ends that. This is a \
             slow stop rather than a refused one."
        } else {
            "No turn was running, so there was nothing for it to finish."
        };
        let forced = forced.map(|f| format!("{f}\n  ")).unwrap_or_default();
        Some(format!(
            "the daemon was asked to stop and had not gone {secs}s later.\n  \
             the request {ask}; the daemon is still there ({pid}).\n  {because}\n  \
             {forced}`letibot --stop --force` finishes it — it aborts in-flight turns over the \
             protocol, then signals, and says `NOT stopped` if the process survives."
        ))
    }

    /// Why the daemon ended this, for after the screen is given back: `Some` only when a `Bye` arrived. The caller
    /// prints it once the terminal is restored, since anything said into the transcript goes down with the
    /// alternate screen.
    pub fn farewell(&self) -> Option<&str> {
        self.bye.as_deref()
    }

    pub fn head_id(&self) -> &str {
        &self.head_id
    }

    /// The next door call's number, for the `call_id` the daemon keys its pending set on.
    pub fn next_head_run(&mut self) -> u64 {
        self.head_run_seq += 1;
        self.head_run_seq
    }

    /// Tell the head it is about to ask the daemon, so the frames it draws meanwhile tell the truth. Called once,
    /// by a head that has taken the screen. See [`Self::attaching`].
    pub fn begin_attach(&mut self) {
        self.begin_attach_at(self.now_ms);
    }

    /// The same, with the clock stated rather than read, for a caller that knows it  -
    /// and for a test, which has no clock.
    pub fn begin_attach_at(&mut self, now_ms: u64) {
        self.attaching = true;
        self.attach_started_ms = now_ms;
    }

    /// The head id the daemon just seated this connection with, once. Taken rather than read, because a client that
    /// re-applied a stale one would ack into the session it left.
    pub fn take_seated(&mut self) -> Option<String> {
        self.seated.take()
    }

    /// Every session's parent, as a position on this list, built in ONE pass: a chain walk that
    /// looks each parent up by scanning the list is quadratic, and `placements` walks every chain.
    /// Measured with 500 sessions ten deep: 1.3 ms by the scan and 1.1 ms by the index, so this is
    /// not what makes a big list slow - the drawing is, see `tests::sessions_list` - but the shape
    /// is the one that stays linear when a daemon has thousands.
    pub(crate) fn parent_index(&self) -> Vec<Option<usize>> {
        let at: std::collections::HashMap<&str, usize> = self
            .sessions
            .iter()
            .enumerate()
            .map(|(i, s)| (s.session_id.as_str(), i))
            .collect();
        self.sessions
            .iter()
            .map(|s| {
                s.parent_session_id
                    .as_deref()
                    .and_then(|p| at.get(p).copied())
            })
            .collect()
    }

    /// This session and every session on the list whose parent chain reaches it. Empty for a head
    /// with no session.
    pub(crate) fn own_tree(&self) -> std::collections::HashSet<String> {
        let me = self.session_id.as_str();
        let mut out = std::collections::HashSet::new();
        if me.is_empty() {
            return out;
        }
        out.insert(me.to_string());
        let parents = self.parent_index();
        for (i, s) in self.sessions.iter().enumerate() {
            // This tree is the sessions a reader may be told about, and the harness's own agents
            // are not among a session's descendants however their rows are parented.
            if s.is_daemon_helper() {
                continue;
            }
            let mut at = i;
            for _ in 0..MAX_CHAIN {
                if self.sessions[at].parent_session_id.as_deref() == Some(me) {
                    out.insert(s.session_id.clone());
                    break;
                }
                match parents[at] {
                    Some(p) => at = p,
                    None => break,
                }
            }
        }
        out
    }

    pub(crate) fn index_of(&self, id: &str) -> Option<usize> {
        self.sessions.iter().position(|s| s.session_id == id)
    }

    /// A path with `$HOME` written as `~`, against this head's home and not the environment's:
    /// the list's rows, the plugin's feed and the status line all read it here, and two readers of
    /// the environment is how a picture came to depend on which process drew it.
    pub(crate) fn tilde_path(&self, path: &str) -> String {
        let home = self.home.as_str();
        match path.strip_prefix(home) {
            Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
                format!("~{rest}")
            }
            _ => path.to_string(),
        }
    }

    /// The session a typed number names: the n-th session, not the n-th row. A group's line takes
    /// no number, because a number is something a reader types to go somewhere. `None` past the
    /// last session and for `0`, since the list is numbered from 1.
    pub(crate) fn session_at_number(&self, n: usize) -> Option<usize> {
        // The numbers are the drawn list's, whichever of the two drew it, because a number that
        // means one thing on the screen and another here is the two-enumerations defect.
        self.picker_rows()
            .iter()
            .filter(|r| r.number.is_some())
            .filter_map(|r| r.session)
            .nth(n.checked_sub(1)?)
    }

    /// Where each session of the daemon's list is drawn: its project, and the `system` group it
    /// belongs in when it is one of the harness's own agents. Parallel to `self.sessions` and not a
    /// map, because every reader indexes the other one and a map would be a second way to spell it.
    pub(crate) fn placements(&self) -> Vec<Placement> {
        let own: Vec<Project> = self
            .sessions
            .iter()
            .map(|s| project_of(&s.wiring.workspace))
            .collect();
        // One index for the whole list: the two chain walks below are O(chain) each, and a
        // parent looked up by scanning the list makes the pair quadratic - 500 sessions, ten
        // draws a second.
        let parents = self.parent_index();
        (0..self.sessions.len())
            .map(|i| Placement {
                // The root of the chain decides, because a child's workspace can be a review clone
                // or another machine: only a session nobody spawned is placed by its own path.
                project: own[self.root_of_in(&parents, i)].key.clone(),
                system: self.system_kind_in(&parents, i),
            })
            .collect()
    }

    /// The session at the top of this one's chain - itself for a session nobody spawned - against
    /// an index already built.
    fn root_of_in(&self, parents: &[Option<usize>], i: usize) -> usize {
        let mut at = i;
        for _ in 0..MAX_CHAIN {
            match parents[at] {
                Some(parent) => at = parent,
                None => break,
            }
        }
        at
    }

    /// Which system agent this session is, if it is one: its own row's marks first, then the
    /// chain's - against an index already built. The order is the point, since the review queue's
    /// own session is a gatekeeper and everything hanging from it is a reviewer.
    fn system_kind_in(&self, parents: &[Option<usize>], i: usize) -> Option<SystemKind> {
        let mut at = i;
        for _ in 0..MAX_CHAIN {
            let s = &self.sessions[at];
            let here = at == i;
            if letibot_sessionlog::is_gatekeeper_session(&s.session_id) {
                return Some(if here {
                    SystemKind::Gatekeeper
                } else {
                    SystemKind::Reviewer
                });
            }
            // The seat as well as the origin, as `letibot_sessionlog::is_shadow` reads it.
            if here
                && (s.origin == SessionOrigin::Shadow || s.role == letibot_sessionlog::SHADOW_SEAT)
            {
                return Some(SystemKind::Shadow);
            }
            if s.origin == SessionOrigin::Queue {
                return Some(if here && s.parent_session_id.is_none() {
                    SystemKind::Gatekeeper
                } else {
                    SystemKind::Reviewer
                });
            }
            // A brief carries no seat, so a reviewer is known here by the brief its title was cut
            // from; `App::fold_subagents` fills the same gap the same way.
            if s.title
                .starts_with(letibot_sessionlog::GATEKEEPER_TITLE_PREFIX)
            {
                return Some(SystemKind::Reviewer);
            }
            if s.title
                .starts_with(letibot_sessionlog::NOTES_KEEPER_TITLE_PREFIX)
            {
                return Some(SystemKind::Keeper);
            }
            match parents[at] {
                Some(parent) => at = parent,
                None => break,
            }
        }
        None
    }

    /// The projects this daemon holds, in the order it lists them - the top level of the tree.
    pub(crate) fn projects(&self, place: &[Placement]) -> Vec<Project> {
        let mut out: Vec<Project> = Vec::new();
        for p in place {
            if !out.iter().any(|q| q.key == p.project) {
                out.push(Project {
                    key: p.project.clone(),
                    name: String::new(),
                });
            }
        }
        // The name, and the whole path only when two projects would read alike: two checkouts
        // called `letibot` are two rows a reader cannot tell apart, so both say where they are.
        let names: Vec<String> = out.iter().map(|p| project_name(&p.key)).collect();
        let shared: Vec<bool> = names
            .iter()
            .map(|n| names.iter().filter(|m| *m == n).count() > 1)
            .collect();
        for (i, p) in out.iter_mut().enumerate() {
            p.name = if shared[i] {
                self.tilde_path(&p.key)
            } else {
                names[i].clone()
            };
        }
        out
    }

    /// Which top-level group a project is drawn in: the daemon's own workspace (the project of the session this
    /// head is in), a session active inside [`RECENT_MS`] of `now`, or everything older.
    pub(crate) fn bucket_of(&self, place: &[Placement], key: &str, now: u64) -> Bucket {
        if self
            .index_of(&self.session_id)
            .is_some_and(|i| place[i].project == key)
        {
            return Bucket::Own;
        }
        let moved = (0..self.sessions.len())
            .filter(|&i| place[i].project == key)
            .map(|i| self.sessions[i].moved_ms)
            .max()
            .unwrap_or(0);
        if moved >= now.saturating_sub(RECENT_MS) && moved > 0 {
            Bucket::Recent
        } else {
            Bucket::Older
        }
    }

    /// The conversation this head's session belongs to: itself, unless it is a sub-session. The
    /// header counts conversations, and this keeps a head driving a child from reading `0/4`.
    pub(crate) fn session_root(&self) -> String {
        let mut cur = self.session_id.as_str();
        while let Some(s) = self.sessions.iter().find(|s| s.session_id == cur)
            && let Some(p) = s.parent_session_id.as_deref()
        {
            cur = p;
        }
        cur.to_string()
    }

    /// How many rows this session's store row holds while this head holds none of them, asked where both sources are
    /// in hand. Only while the head holds nothing: a compacted view is trimmed to the window, so `items.len()` is
    /// smaller than `stored_items` for any long conversation.
    pub(crate) fn rows_the_store_holds(&self) -> Option<u32> {
        if !self.items.is_empty() {
            return None;
        }
        self.sessions
            .iter()
            .find(|s| s.session_id == self.session_id)
            .map(|b| b.stored_items)
            .filter(|n| *n > 0)
    }

    /// The daemon is opening this session and nothing takes a command yet: its boot's steps are still
    /// running ([`App::booting`]), or the store's rows are announced and not loaded ([`App::restoring`]).
    /// Both end before the session's own thread starts, so a verb typed now waits for the open.
    pub(crate) fn daemon_opening(&self) -> bool {
        self.booting.is_some() || self.restoring.is_some()
    }

    /// The daemon's own count for the restore, while its `Filling` for one is live: `(rows done,
    /// rows there are)`. `None` before the first tick, after the last, and during any other fill.
    pub(crate) fn restore_filling(&self) -> Option<(u64, u64)> {
        self.filling
            .as_ref()
            .filter(|(what, ..)| what == letibot_sessionlog::RESTORING_ROWS)
            .map(|(_, _, done, total)| (*done, *total))
    }

    /// The restore this head is waiting on, as `(rows arrived, rows the store holds)`, and `None` when
    /// none is. The daemon's count once it ticks, and before that the head's own - no row of the store's
    /// has arrived. A row landing or the last tick ends it, and the wait is an ordinary delivery.
    pub(crate) fn restore_in_flight(&self) -> Option<(u64, u64)> {
        match self.restore_filling() {
            Some(counts) => Some(counts),
            None => self.restoring.map(|rows| (0, u64::from(rows))),
        }
    }

    pub(crate) fn session_label(&self, id: &str) -> String {
        let brief = self.sessions.iter().find(|s| s.session_id == id);
        // A shadow is named by the session it watches: its stored title is its job states.
        if let Some(parent) = brief
            .filter(|b| is_shadow_brief(b))
            .and_then(|b| b.parent_session_id.as_deref())
            .filter(|p| *p != id)
        {
            return format!("shadow of {}", self.session_label(parent));
        }
        // A subagent is named by its slug, the name its parent was handed; its title is the first
        // line of a brief that can run to 256 characters.
        if let Some(b) = brief.filter(|b| !b.slug.trim().is_empty()) {
            return b.slug.clone();
        }
        brief
            .filter(|s| !s.title.is_empty())
            .map(|s| s.title.clone())
            .unwrap_or_else(|| short_id(id))
    }

    /// This box's seat host, for the printed handle: the field a test pins, else the data dir's
    /// pinned `seat-host`, read once.
    pub(crate) fn box_host(&self) -> String {
        if !self.seat_host.is_empty() {
            return self.seat_host.clone();
        }
        static HOST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        HOST.get_or_init(|| {
            let dir = letibot_plugins::paths::data_dir()
                .unwrap_or_else(|| std::path::PathBuf::from(".").join("letibot"));
            letibot_room::id::seat_host(&dir)
        })
        .clone()
    }

    /// This session's own printed handle `name@box`: the nick if the room has given one in its
    /// settings row, else the title's slug (or a subagent's slug), else the short id - and then the
    /// box. Live as `/rename` moves the title and as a nick row moves the label.
    pub(crate) fn own_handle(&self) -> String {
        if self.session_id.is_empty() {
            return String::new();
        }
        let nick = self
            .settings
            .iter()
            .find(|r| r.key == "handle_nick")
            .map(|r| r.value.trim().to_string())
            .filter(|v| !v.is_empty());
        let name = if let Some(nick) = nick {
            nick
        } else {
            let brief = self
                .sessions
                .iter()
                .find(|s| s.session_id == self.session_id);
            brief
                .map(|b| b.slug.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    brief
                        .map(|b| letibot_room::chat::slug_of(&b.title))
                        .filter(|s| letibot_room::chat::is_member_handle(s))
                })
                .unwrap_or_else(|| letibot_room::chat::short_id(&self.session_id))
        };
        letibot_room::chat::handle_of(&name, &self.box_host())
    }

    /// The printed handle `name@box` of a seat a card or a pane names, the way the room's `who`
    /// prints it: the roster's name for the seat when a row carries it, else the short id at its
    /// box (`chat::drawn`). A seat that is no id at all - a bridge's `cc@<folder>`, the operator -
    /// stays as the room spells it.
    pub(crate) fn seat_handle(&self, seat: &str) -> String {
        if let Some(named) = self.rooms.seat_handle(seat) {
            return named;
        }
        letibot_room::chat::drawn(letibot_room::SeatId::parse(seat.trim()), None, seat.trim())
    }

    /// A child as a person reads it, from what this head knows of it: a short id, or its slug when
    /// it has one. See [`crate::app::child_name`].
    pub(crate) fn child_label(&self, id: &str) -> String {
        let slug = self
            .subagents
            .iter()
            .find(|s| s.session_id == id)
            .map(|s| s.slug.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.sessions
                    .iter()
                    .find(|s| s.session_id == id)
                    .map(|s| s.slug.clone())
            })
            .unwrap_or_default();
        crate::app::child_name(&slug, id)
    }

    /// Ask the daemon for a session, and switch to it once seated: what `--continue` and `--session
    /// ID` turn into. It cannot be an `Attach` naming the id, since the daemon refuses an attach to a
    /// session it does not hold and *not held yet* is the state a resume is for.
    pub fn request_session(&mut self, id: &str) {
        if id.is_empty() {
            return;
        }
        self.want_new_session = true;
        self.fetching = Some(id.to_string());
        self.trip = Trip::Store;
        self.queued.push(Action::ResumeSession(id.to_string()));
    }

    /// Make a session and go there once this head is attached: `--new [TITLE]` against a daemon
    /// that is already running.
    pub fn request_new_session(&mut self, title: &str) {
        self.want_new_session = true;
        self.queued.push(Action::NewSession(title.to_string()));
    }

    /// A frame this head could not read: said and counted, and not fatal. It leaves `seq` alone and acks nothing,
    /// since no frame was parsed and inventing a seq would rewind the read mark over frames already read.
    pub fn unreadable(&mut self, u: Unreadable) -> Disposition {
        self.unreadable += 1;
        // `ts` is 0: this happened on the socket rather than on the session's log, and the log's
        // clock is not this. Beside the conversation, like every other count `/status` keeps: a
        // frame this head could not read is not something any model was sent.
        self.note_beside(Note::Warned(Warned {
            code: "unreadable_frame".into(),
            detail: u.said(),
            ts: 0,
        }));
        Disposition::Control
    }

    /// The daemon connection has gone, called when a write fails, when the pump's channel closes and when a
    /// reconnect fails. Idempotent, since both ways it is noticed arrive together, so the elapsed time is measured
    /// from the first report. A head that is going away does not reconnect.
    pub fn link_down(&mut self, why: &str) {
        if self.quit || self.bye.is_some() {
            return;
        }
        // A restart is a departure this head asked for, so the link going down is the WAIT and not
        // the end: `should_reconnect` keeps trying until the new daemon answers, and the handover
        // ([`App::take_restart_handover`]) is what finishes this phase.
        if let Some(r) = &mut self.restart {
            r.went_down = true;
        }
        // No answer is coming, so nothing is asked for: a `SuggestShell` kept here would go on
        // saying *asking the model* for ever, waiting on an id that was never sent.
        self.clear_shell_suggestions();
        // A link that went down because this head asked is not news: the daemon closing our socket
        // is the answer arriving, and reconnecting would open a second socket to a process on its
        // way out.
        if self.stopping.is_some() {
            return;
        }
        // And the pane goes with the connection: the pty is the daemon's, so a head that cannot
        // reach it can neither feed the screen nor forward the one key that leaves.
        self.drop_pane();
        if self.link.is_down() {
            // Already known: refresh the reason if this report has one and keep the
            // clock. Both reports are true; the first is the more useful clock.
            if let Link::Reconnecting { why: known, .. } = &mut self.link
                && !why.is_empty()
            {
                *known = why.to_string();
            }
            return;
        }
        self.link = Link::Reconnecting {
            since_ms: self.now_ms,
            attempts: 0,
            why: why.to_string(),
            next_try_ms: self.now_ms.saturating_add(RECONNECT_BACKOFF_MS),
        };
    }

    /// Whether the caller should try to get back now: the link is down and the backoff has passed.
    /// The timing lives on the head because the head has the clock, and a caller with its own copy
    /// would be a second version of one rule.
    pub fn should_reconnect(&self) -> bool {
        matches!(&self.link, Link::Reconnecting { next_try_ms, .. } if self.now_ms >= *next_try_ms)
    }

    /// An attempt to get back is out: the caller has opened a socket and sent its `ATTACH`, which stops the retry
    /// from eating its own answer, since a loop that asked between the two would close the socket about to be
    /// answered.
    pub fn reconnect_sent(&mut self) {
        if let Link::Reconnecting { next_try_ms, .. } = &mut self.link {
            *next_try_ms = self.now_ms.saturating_add(RECONNECT_BACKOFF_MS);
        }
    }

    /// An attempt to get back has failed, and this is the last thing it said. Counted, because a
    /// head that has tried forty times and one that has tried once are in different situations, and
    /// *still reconnecting* says neither.
    pub fn reconnect_failed(&mut self, why: &str) {
        if let Link::Reconnecting {
            attempts,
            why: known,
            next_try_ms,
            ..
        } = &mut self.link
        {
            *attempts += 1;
            *known = why.to_string();
            *next_try_ms = self.now_ms.saturating_add(RECONNECT_BACKOFF_MS);
        }
    }

    /// The daemon is back: the `Hello` says so, being the frame that seats the connection. It returns the sentence
    /// rather than filing it, since the next thing the arm does is fold in the snapshot, which replaces `self.notes`
    /// wholesale. `None` when nothing was down.
    pub(crate) fn link_up(&mut self) -> Option<String> {
        let Link::Reconnecting {
            since_ms, attempts, ..
        } = self.link.clone()
        else {
            return None;
        };
        let out = self.now_ms.saturating_sub(since_ms);
        // Only when there were failed attempts: the ordinary reconnect succeeds first try, and
        // empty brackets are a head saying a number where there is none.
        let tries = if attempts == 0 {
            String::new()
        } else {
            format!(
                " ({} attempt{})",
                attempts,
                if attempts == 1 { "" } else { "s" }
            )
        };
        self.link = Link::Attached;
        Some(format!(
            "the daemon is back after {}{tries}. Resuming from seq {} — anything the \
             daemon has for me in the gap arrives as events, or as a resync if it is \
             larger than the daemon still holds.",
            dur_human(out),
            self.seq,
        ))
    }

    /// A command did not leave, because there is no daemon to send it to. Said once per batch, since
    /// the alternative is one sentence per action and the batch is usually one action.
    pub fn refused_while_detached(&mut self) {
        self.say("no daemon connection — that did not go out");
    }

    /// Whether the link to the daemon is down: what the screen asks before it draws the detached
    /// line, and what `submit` asks before it turns a line into a prompt.
    pub fn detached(&self) -> bool {
        self.link.is_down()
    }

    /// The head asked the launcher for a new daemon (`/restart`). From here on the daemon's goodbye
    /// is not this head's end, and the process it is in is on its way to becoming the new binary.
    pub fn restart_asked(&mut self) {
        self.restart = Some(Restarting { went_down: false });
    }

    /// Whether a `/restart` is in flight: what the `Bye` arm asks before taking a goodbye as final.
    pub fn restarting(&self) -> bool {
        self.restart.is_some()
    }

    /// The new daemon has answered, so this process is to become the new binary: `Some(session)` is
    /// the session to resume and the caller `exec`s. Taken ONCE — a head that could ask twice would
    /// try the handover on every frame after it.
    ///
    /// The link must have been down and come back: a restart asked a moment ago is still attached to
    /// the OLD daemon, which is not yet the build on disk.
    pub fn take_restart_handover(&mut self) -> Option<String> {
        if !self.restart.as_ref()?.went_down || self.link.is_down() {
            return None;
        }
        self.restart = None;
        Some(self.session_id.clone())
    }

    /// The handover did not happen — the new binary could not be run — so this process stays the
    /// head it was and says why. A link that is still down keeps trying, which is the ordinary
    /// reconnect; one that is up needs nothing, since this head is attached already.
    pub fn restart_fell_back(&mut self, why: &str) {
        self.restart = None;
        self.say(&format!(
            "restart: this head could not become the new binary ({why}); it is still running, \
             attached to the daemon on the old one"
        ));
    }

    /// Is this head holding everything it would send, because the daemon speaks an older protocol and nobody has said
    /// attach anyway. Older locks and newer does not: an unknown frame from a newer daemon is a reading problem the
    /// head survives, while an older daemon's missing arm closes the socket.
    pub(crate) fn skew_locked(&self) -> bool {
        self.daemon_protocol
            .is_some_and(|d| d < letibot_sessionlog::protocol::PROTOCOL_VERSION)
            && self
                .daemon_seat
                .is_some_and(|seat| self.skew_override_for != Some(seat))
    }

    /// [`letibot_sessionlog::protocol_skew`]'s sentence for the daemon this head is seated with, or
    /// `None` when the builds match. Every refusal and the resident line draw from here, so the
    /// argument cannot be said two ways.
    pub(crate) fn skew_sentence(&self) -> Option<String> {
        self.daemon_protocol.and_then(|d| {
            letibot_sessionlog::protocol_skew(d, letibot_sessionlog::protocol::PROTOCOL_VERSION)
        })
    }

    /// The sentence for a DOCUMENT this head could not read at all - a pane's view, a frame's
    /// shape - when the reason is a newer daemon. Ordinary skew is survivable and
    /// `skew_sentence` says so; a reading that did not happen is not, and the fix is the other
    /// half of the skew: a head from the daemon's own build. `None` when this head is not the
    /// older one, so no caller blames a build that is not at fault.
    pub(crate) fn head_older_sentence(&self) -> Option<String> {
        let mine = letibot_sessionlog::protocol::PROTOCOL_VERSION;
        let theirs = self.daemon_protocol.filter(|d| *d > mine)?;
        Some(format!(
            "this head is OLDER than the daemon: it speaks protocol {mine} and the daemon speaks \
             {theirs}, so a document from its build cannot be read here. Restart the head from the \
             daemon's own install - quit this one and run `letibot` again; nothing is lost, since \
             the session lives in the daemon."
        ))
    }

    /// `ctrl-^`: attach anyway. Nothing is re-sent, since a refused line was held in the composer and not queued,
    /// and re-sending somebody's words after they moved on is an act nobody asked for. What it sends are the reads
    /// the seating owes.
    pub(crate) fn attach_anyway(&mut self) {
        if !self.skew_locked() {
            return;
        }
        self.skew_override_for = self.daemon_seat;
        self.queued.push(Action::TermStatus);
        self.refetch_session_facts();
        let older = self
            .daemon_protocol
            .unwrap_or(letibot_sessionlog::protocol::PROTOCOL_VERSION);
        self.say(&format!(
            "attached anyway — this head now sends to a daemon speaking protocol {older} \
             against its own {}. The first frame the two do not share still ends the \
             connection, with a `Bye` naming both builds; restarting the daemon is the fix.",
            letibot_sessionlog::protocol::PROTOCOL_VERSION
        ));
    }

    /// A command did not leave, because this head is holding its sends against an older daemon.
    /// [`App::refused_while_detached`]'s shape, once per batch. The sentence names both why nothing
    /// left and what to do about it, because the reader just pressed a key.
    pub(crate) fn refused_while_locked(&mut self) {
        if let Some(said) = self.skew_sentence() {
            self.say(&format!(
                "{said} Nothing was sent — this attach is read-only by default, and \
                 {ATTACH_ANYWAY_CHORD} attaches anyway.",
            ));
        }
    }

    /// Leave the pane without ending it: the rectangle goes and the conversation comes back, and nothing is sent, so
    /// the program keeps running on the daemon's pty and a later `!term` attaches to the same run. See [`TermPane`].
    pub fn detach(&mut self) -> bool {
        let Some(p) = self.term.as_mut() else {
            return false;
        };
        p.detached = true;
        true
    }

    /// `!term close`: the ending, and the head asks first. The four answers are a pane of this head's own, a live one
    /// the daemon named, no pane at all, and not asked yet, which holds the line and runs this same decision when the
    /// status arrives. Nothing here ends anything.
    pub(crate) fn begin_close(&mut self, which: Option<u32>) -> Option<Action> {
        // This head's own pane, when it is the one meant.
        if let Some(p) = &self.term
            && (which.is_none() || which == p.pane)
        {
            let Some(pane) = p.pane else {
                self.say(
                    "the pane has not started yet — the daemon has not numbered it. Nothing was \
                     ended; try again in a moment.",
                );
                return None;
            };
            let line = p.line.clone();
            self.ask_close(&line, pane);
            return None;
        }
        match (self.term_fact.clone(), which) {
            (PaneFact::Running(list), Some(n)) => match list.iter().find(|b| b.pane == n) {
                Some(b) => {
                    let line = format!("!term {}", b.command);
                    self.ask_close(&line, n);
                }
                None => {
                    self.say(&format!(
                        "there is no pane {n} running in this session — {}. Nothing was ended.",
                        panes_said(&list)
                    ));
                }
            },
            (PaneFact::Running(list), None) if list.len() == 1 => {
                let line = format!("!term {}", list[0].command);
                self.ask_close(&line, list[0].pane);
            }
            (PaneFact::Running(list), None) => {
                self.say(&format!(
                    "this session has {} panes running — {}. `!term close N` says which; \
                     nothing was ended.",
                    list.len(),
                    panes_said(&list)
                ));
            }
            (PaneFact::None, _) => {
                self.say(
                    "this session has no pane to end — `!term COMMAND` starts one, and \
                     `!term` attaches to one that is already running",
                );
            }
            (PaneFact::Unasked, _) => {
                self.close_pending = true;
                self.close_which = which;
                self.say("asking the daemon what this session is running…");
                return Some(Action::TermStatus);
            }
        }
        None
    }

    /// Raise the confirmation card, and it is the only place [`App::term_ask`] is set - so
    /// there is one place a pane can be ended from, and it is the one that asks.
    pub(crate) fn ask_close(&mut self, line: &str, pane: u32) {
        // A card that names one of several says which by number; one that is the only pane
        // reads as it always did.
        let several = matches!(&self.term_fact, PaneFact::Running(l) if l.len() > 1);
        let line = if several {
            format!("pane {pane}, {line}")
        } else {
            line.to_string()
        };
        let line = line.as_str();
        self.term_ask = Some(TermAsk {
            line: line.to_string(),
            pane,
        });
    }

    /// Go to another session: the one door every switch goes through, and the reason the wait is a state and not a
    /// gap. A `Switch` is a round trip, so until the second `Hello` lands the screen holds the session being left,
    /// which is why the wait is a state [`Self::wait_for_session`] rather than a silence. The arm is read
    /// off the daemon's list; Enter on a child's row does not read it - see [`Self::enter_child`].
    pub(crate) fn switch_to(&mut self, id: String) -> Option<Action> {
        self.trip_to(id, Trip::List)
    }

    /// `O` on a CHILD's row: the RESUME door. The store opens a closed child's session from its
    /// rows, or answers with the hub it already holds - and this is the only child-row key that may
    /// do that, because opening a session is a state change and a person merely reading a row must
    /// not cause one. Enter, the click and the settled page all ask [`App::view_child`] instead.
    /// The list cannot answer for this one either way: a daemon closing a session sends no
    /// `Sessions` frame (`Sessions::close`, `crates/harnessd/src/sessions.rs:3649`), so a head holds
    /// a row for a session that is gone, and a `Switch` naming an id the daemon cannot resolve is
    /// refused by name (`REJECT_UNKNOWN_SESSION`, `crates/sessionlog/src/server.rs:1841`).
    pub(crate) fn enter_child(&mut self, id: String) -> Option<Action> {
        self.trip_to(id, Trip::Child)
    }

    /// Enter on a CHILD's row: the view door, in every state, and never the store. `Switch` seats
    /// the head where a hub is held; where none is, the daemon's refusal by name is not a dead end
    /// but the landing gear - the `Rejected` arm opens the child's page (`Trip::View`). The key
    /// cannot reopen, wake, interrupt or stop the child it looks at: the child's state after Enter
    /// is its state before it (`enter_never_signals_the_child_it_opens`).
    pub(crate) fn view_child(&mut self, id: String) -> Option<Action> {
        self.trip_to(id, Trip::View)
    }

    /// The VIEW of a child named by id alone, wherever the name came from - the row under the
    /// cursor, the click on a child's line in the conversation: the same decision, so one door can
    /// never reopen what the other only opens. A row that says no session yet opens the not-yet
    /// page; a finished row whose session the daemon no longer holds opens the CLOSED page (its full
    /// rows are in the store, and `O` opens them); everything else asks the view door, whose refusal
    /// lands on the page too. A finished row whose session IS held again (reopened elsewhere) goes in
    /// like any live one.
    pub(crate) fn open_child(&mut self, id: String) -> Option<Action> {
        let row = self.subagents.iter().find(|s| s.session_id == id).cloned();
        match row {
            Some(row) if row.no_session_yet().is_some() => {
                self.open_child_page(&id, false);
                None
            }
            Some(row) if row.is_finished() && !self.child_holds_a_hub(&id) => {
                self.open_child_page(&id, true);
                None
            }
            _ => self.view_child(id),
        }
    }

    /// The trip both doors take. Only [`Trip::List`] reads the daemon's list to choose the arm; the
    /// store doors go straight to it. A child's trip says nothing while it waits and claims nothing
    /// on arrival about who opened the session: the answer is one frame for a hub kept and a hub
    /// reopened, so the head cannot tell which it got and must not say.
    fn trip_to(&mut self, id: String, trip: Trip) -> Option<Action> {
        if let Some(f) = self
            .fleet
            .iter()
            .chain(self.fleet_mine.iter())
            .find(|f| f.id == id)
        {
            // Another daemon holds it, and this head is attached to one socket: the command is the
            // way in.
            let said = format!("{} - {}", f.state.word(), f.attach_command());
            self.say(&said);
            return None;
        }
        if id == self.session_id {
            self.close_surface(Surface::Picker);
            self.say("already here");
            return None;
        }
        // A session on disk but not in this daemon is brought in first: two frames, the second sent
        // on the answer. An archived row is the same case; the daemon unarchives it as it opens it.
        // The view door never takes this arm: it looks and cannot open, which is the whole rule.
        if trip == Trip::Child
            || trip == Trip::Store
            || (trip == Trip::List
                && (self.sessions.iter().any(|b| b.session_id == id && !b.live)
                    || self.archived_here(&id)))
        {
            self.want_new_session = true;
            // The store's own doors may say what they are doing; a child's row may not, because the
            // child may be open and then nothing is being resumed.
            if trip != Trip::Child {
                self.say(&format!(
                    "resuming {} from the store…",
                    self.session_label(&id)
                ));
            }
            self.wait_for_session(&id, trip);
            return Some(Action::ResumeSession(id));
        }
        // `since_seq` is not sent: this head has no state for the session it is going to, so a snapshot is the only
        // honest ask, and it keeps no per-session marks, which would be a cache with no invalidation rule.
        self.wait_for_session(&id, trip);
        Some(Action::Switch(id))
    }

    /// The wait a switch is, as one act: every door that goes anywhere calls it, which is what makes
    /// one pending state true rather than a claim. `fetching` is the session asked for and
    /// `attaching` is *told nothing yet*, and the `Hello` that answers clears both. The trip goes
    /// with it because what the arrival is allowed to SAY is decided here, at the ask, and cannot be
    /// read back off an answer that is the same frame for two different acts.
    pub(crate) fn wait_for_session(&mut self, id: &str, trip: Trip) {
        // The head is going somewhere, which is the end of any page: a page is the view of a child
        // that has nowhere to go, and it must not outlive the trip that replaces it.
        self.child_page = None;
        self.child_page_closed = false;
        self.fetching = Some(id.to_string());
        self.trip = trip;
        self.begin_attach();
        if self.is_open(Surface::Subagents) {
            self.fold_subagents();
        }
    }

    /// The session whose children the subagents pane shows: the one this head stands in, or while a switch is in
    /// flight the one it asked for. Without it, `esc` out of a subagent drew the child's own empty list for as long
    /// as the switch took.
    pub(crate) fn subagent_parent(&self) -> &str {
        match self.fetching.as_deref() {
            Some(to) if self.is_open(Surface::Subagents) => to,
            _ => &self.session_id,
        }
    }

    /// Enter on a child the head cannot be seated in: the PAGE. A `queued` child sits on the
    /// `[subagents]` cap, an `opening` one is inside its own open, a finished one has no session for
    /// the daemon to seat a head in, and a view trip the daemon refused named a session that is
    /// gone. All four left the person at the row they pressed with a sentence about a session that
    /// is not there. The head holds what there is of such a child - the brief it was sent with, the
    /// daemon's sentence about it, and a `done` child's answer - so it shows them, and says in
    /// words that this is a page and not a conversation. It is not a trip: nothing is asked of the
    /// daemon, which is why the state is not [`App::fetching`] (a `Rejected` about anything else
    /// would end it). `closed` tells the two kinds apart: a child that has not started yet, and one
    /// whose session ran and ended - the latter's full rows are in the store and the pane's `O`
    /// opens them.
    pub(crate) fn open_child_page(&mut self, id: &str, closed: bool) {
        let name = self
            .subagents
            .iter()
            .find(|s| s.session_id == id)
            .map(|s| s.name())
            .unwrap_or_else(|| self.session_label(id));
        self.child_page = Some(id.to_string());
        self.child_page_closed = closed;
        // The pane the Enter came from closes, as a switch closes it: the page takes the body.
        self.close_surface(Surface::Subagents);
        self.say(&format!(
            "{name} {} - showing what the head holds of it. {}",
            if closed {
                "is closed"
            } else {
                "has no session yet"
            },
            if closed {
                "`O` opens the conversation from the store; esc gives the parent back"
            } else {
                "esc gives the parent back"
            }
        ));
    }

    /// The row the page is drawn from, or `None` when this head is not showing a page. A child whose
    /// row leaves the fold while its page is up leaves nothing to draw, and the page is drawn from
    /// the row each frame rather than from a copy taken at the key press.
    pub(crate) fn the_page_child(&self) -> Option<&SubagentState> {
        let id = self.child_page.as_deref()?;
        self.subagents.iter().find(|s| s.session_id == id)
    }

    /// The page's way out. The cursor goes back onto the child's own row, which is where Enter found
    /// it, so the round trip is one key each way.
    pub(crate) fn leave_child_page(&mut self) {
        self.up_from = self.child_page.take();
        self.child_page_closed = false;
        self.push_surface(Surface::Subagents);
    }

    /// What a line typed while the page is up is answered with, and why: this head is seated in the
    /// parent, and the page names a child. A prompt sent from here would run in the parent under a
    /// screen that says something else, so the page holds the line instead of passing it through.
    pub(crate) fn page_refusal(&self) -> Option<String> {
        // A child's session closed under a head seated in it: the rows on the screen name a session
        // that is gone, and a line typed here - prompt, `!` command or slash verb - would run in no
        // session at all. The line is held, and `esc` is named as the way out.
        if self.dead_view.is_some() {
            return Some(
                "that child's session has ended - nothing typed here reaches it, and nothing here acts. esc gives the parent back"
                    .to_string(),
            );
        }
        let row = self.the_page_child()?;
        Some(format!(
            "{} {} - nothing typed here reaches it, and nothing here acts. {}",
            row.name(),
            if self.child_page_closed {
                "is closed"
            } else {
                "has no session yet"
            },
            if self.child_page_closed {
                "`O` opens the conversation from the store; esc gives the parent back"
            } else {
                "esc gives the parent back"
            }
        ))
    }

    /// A child's session CLOSED while this head sat in it. The view was opened the way a file is,
    /// so the child ending does not end the head: the rows it holds stay on the screen, this says
    /// what happened in the status row, and `esc` gives the parent back. Holds that parent - the
    /// session `esc` returns to and the one a later reconnect should ask for, since the seated one
    /// is gone.
    pub(crate) fn closed_view_of(&self) -> Option<&str> {
        self.dead_view.as_deref()
    }

    /// What the `Bye` arm does when the head was seated in a CHILD: the child's session went, this
    /// head did not. The rows it already holds are the conversation, so nothing is cleared; the
    /// composer is refused by [`App::page_refusal`]'s closed branch and `esc` by the arm that already
    /// gives the parent back. The link is aimed at the parent so a later reconnect lands on a session
    /// that exists, and nothing here resumes, wakes or stops the child: its session closed, and a
    /// head reading it is not the act that decides what comes after.
    pub(crate) fn freeze_the_child_view(&mut self, reason: &str) {
        let Some(parent) = self.parent_session() else {
            return;
        };
        self.dead_view = Some(parent.clone());
        self.fetching = None;
        self.attaching = false;
        // A model card aimed at this child was waiting for the seating that is never coming.
        if self.model_card_for.take().is_some() {
            self.say("that child was not seated - nothing was offered to switch");
        }
        self.say(&format!(
            "the child's session has ended ({reason}) - its rows stay here; esc gives the parent back"
        ));
    }

    /// Whether this child has a conversation this head can be seated in: the daemon's list carries a
    /// row for it at all - a session row is only written once the harness opens, so a child parked on
    /// the cap is not in the list whatever else the head holds - or its row has reached `running`,
    /// which the daemon publishes only once the hub is in the registry.
    pub(crate) fn child_has_a_session(&self, id: &str) -> bool {
        self.sessions.iter().any(|b| b.session_id == id)
            || self
                .subagents
                .iter()
                .any(|s| s.session_id == id && s.state == "running")
    }

    /// Whether the daemon's list says a hub STANDS for this child now - the weaker question
    /// [`App::child_has_a_session`] asks is whether it ever opened, and a stored row (`live: false`)
    /// names a session no view door can attach to: seating it needs the store door, which a look
    /// must never ask for (R558). Enter, a click and `M` are all judged by this one.
    pub(crate) fn child_holds_a_hub(&self, id: &str) -> bool {
        self.sessions.iter().any(|b| b.session_id == id && b.live)
            || self
                .subagents
                .iter()
                .any(|s| s.session_id == id && s.state == "running")
    }

    /// The page gives way to the conversation the moment the child has one: the Enter the person
    /// pressed is honoured then, with no second key, at the VIEW door - the same one Enter uses, so a
    /// child the daemon closed in the meantime is refused by name and lands back on its page rather
    /// than reopened by a key that only wanted to look. A child that ends without ever opening keeps
    /// the page: there is nothing to switch to, and its last word is what the page draws.
    pub(crate) fn settle_the_child_page(&mut self) {
        let Some(id) = self.child_page.clone() else {
            return;
        };
        // The row is gone from the fold, so there is no child to show: the parent's own conversation
        // comes back rather than an empty page.
        if !self.subagents.iter().any(|s| s.session_id == id) {
            self.child_page = None;
            return;
        }
        if !self.child_has_a_session(&id) {
            return;
        }
        // A page opened CLOSED does not yield on the list's word: the list that says this child has
        // a session is the one the daemon's own refusal just contradicted, and yielding to it would
        // send the head back on the trip that fails. A closed page's doors are the person's: `O`,
        // or Enter again once the list is proven by a seat that holds.
        if self.child_page_closed {
            return;
        }
        self.child_page = None;
        if let Some(a) = self.view_child(id.clone()) {
            self.queued.push(a);
        } else {
            // The door declined - the child was closed in the moment between. The page stays up
            // rather than the screen falling back on a row that still says a child exists.
            self.child_page = Some(id);
        }
    }

    /// Whether the conversation this head holds is one it is on its way out of: a switch is a round trip, so until
    /// the second `Hello` lands every row in `items` is the session being left. Not `attaching`, which is the state
    /// where the head holds no rows at all. A child's page is the same rule for a different reason: the rows are the
    /// parent's, and the screen is showing a child that has none of its own.
    pub(crate) fn leaving(&self) -> bool {
        self.the_page_child().is_some()
            || self
                .fetching
                .as_deref()
                .is_some_and(|to| to != self.session_id)
    }

    /// The session this head is on its way to, as a person reads it, or `None`. Read by the status row, and the
    /// reason a switch is a state rather than a blank screen: the conversation drawn while it happens is the one
    /// being left, and nothing in it says a move is in flight. A page is not a move, so it says nothing here - the
    /// page has a line of its own ([`App::child_page_line`]).
    pub(crate) fn switching_to(&self) -> Option<String> {
        if self.the_page_child().is_some() {
            return None;
        }
        let id = self.fetching.as_deref()?;
        self.leaving().then(|| self.session_label(id))
    }

    /// The status row's line for a child's page: the child's name and why it has no session, in the
    /// daemon's own words. The row would otherwise say the parent's state while the body shows a
    /// child, which is the half-truth the page exists to close.
    pub(crate) fn child_page_line(&self) -> Option<String> {
        // A child's session closed under a head seated in it: the rows on the screen are the child's
        // and the status row says whose they are and how to go back.
        if let Some(parent) = self.dead_view.as_deref() {
            let name = self.session_label(&self.session_id);
            let back = self.session_label(parent);
            return Some(format!("{name} · closed · esc gives {back} back"));
        }
        let row = self.the_page_child()?;
        // A page opened for a child whose session ran and ended says `closed`, which is a different
        // fact from `never opened`: the rows are in the store, and `O` opens them.
        if self.child_page_closed {
            return Some(format!(
                "{} · closed · O opens it from the store",
                row.name()
            ));
        }
        // The status row is read in the present, so it says `never opened` for a child that will not:
        // the same word the page's head uses, for the same reason.
        let why = if row.is_finished() {
            let note = row.prompt.trim();
            if note.is_empty() {
                "never opened".to_string()
            } else {
                format!("never opened · {note}")
            }
        } else {
            row.queued_for()
                .map(|s| s.to_string())
                .or_else(|| row.no_session_yet().map(|s| s.to_string()))
                .unwrap_or_else(|| "no session yet".to_string())
        };
        Some(format!("{} · {why}", row.name()))
    }

    /// Everything a seated head must ask for, in one place: attach, re-attach and the return from a switch all land
    /// in the `Hello` arm and answer with `ListSessions`, `ListJobs` and `Settings`. A `Hello` carries a copy, and a
    /// copy is not an ask, so every answer is re-folded.
    pub(crate) fn refetch_session_facts(&mut self) {
        self.queued.push(Action::Settings);
        // A new connection owes no answer to an ask the old one carried.
        self.jobs_in_flight = false;
        self.jobs_again = false;
        self.queued.push(Action::ListJobs);
        self.queued.push(Action::ListSessions);
        // And the board: the read the head draws *who waits on the person* from. Without it the read happened only
        // when the `asks` settings row said a question waited, so a head that reattached after it was taken back kept
        // the copy it had.
        if !self.queued.contains(&Action::ListTodos) {
            self.queued.push(Action::ListTodos);
        }
        // The queues, for the edge: the composer's bottom edge draws this session's repository's standing, and before
        // this the only ask for the snapshot was opening the pane, so a head that never opened `/queue` drew none.
        if !self.queued.contains(&Action::ListMergeQueue) {
            self.queued.push(Action::ListMergeQueue);
        }
    }

    /// The session that spawned this one, or `None` when this head is not in a subagent. Read off the daemon's list
    /// and not inferred from the id, since a head string-matching `s-…-sub-…` would be inventing a fact the registry
    /// already states.
    pub(crate) fn parent_session(&self) -> Option<String> {
        self.sessions
            .iter()
            .find(|s| s.session_id == self.session_id)
            .and_then(|s| s.parent_session_id.clone())
    }
}

/// The daemon connection, as far as this head can tell: a socket goes away for ordinary reasons, and the head's job
/// is to keep drawing the session it has, say the link is down, and keep trying to get it back. It is not to exit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Attached,
    /// Down, and the caller is retrying. `attempts` counts the tries made since it went
    /// down; `since_ms` is this head's own clock, so `now - since_ms` is how long the
    /// operator has been without a daemon.
    Reconnecting {
        since_ms: u64,
        attempts: u32,
        /// The last thing known about why: the io error, the pump going away, or the
        /// refusal from the last attempt to connect.
        why: String,
        /// No attempt before this, on the head's own clock. The backoff lives here
        /// rather than in the caller so a test can drive it with `clock`.
        next_try_ms: u64,
    },
}

impl Link {
    pub fn is_down(&self) -> bool {
        matches!(self, Link::Reconnecting { .. })
    }
}

/// A `/restart` this head asked and has not finished: the launcher is replacing the daemon, and this
/// process is waiting to become the new binary. The one fact here is whether the old daemon has gone,
/// because until it has, *the link is up* means the daemon that is being replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Restarting {
    /// The link went down at least once since the restart was asked.
    pub went_down: bool,
}

/// A head that has asked the daemon to stop, and is waiting to find out.
///
/// The operator chose *exit, and stop the daemon too* and got the exit without the stop, leaving `harnessd`
/// idle. The old code discarded both results and returned:
///
/// ```text
/// let _ = self.client.stop(app.seq, &who);
/// let _ = self.client.detach();
/// ```
///
/// A request is not an outcome: the head does not leave while the stop is unresolved, and keeps apart three
/// observations, each a different answer for the operator:
/// - `sent`: the write returned `Ok`, the most a writer can know.
/// - `acked`: the daemon answered `Accepted { note: "stopping" }`, so the request was read.
/// - `closed`: the daemon's socket file is gone.
/// - `gone`: the process has exited and been collected, by `waitpid(WNOHANG)` for this head's own child and
///   by `/proc` otherwise, a zombie counting as gone. The only observation that is *the daemon has gone*.
///
/// A bare `fs::metadata("/proc/{pid}")` test would report a stopped daemon as running, since a zombie keeps its
/// directory until its parent waits. See [`crate::driver::Parentage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopping {
    /// The identity that asked, as the daemon will have announced it.
    pub who: String,
    /// The head's own clock when the frame went out.
    pub since_ms: u64,
    /// When the head stops waiting and says what it saw.
    pub deadline_ms: u64,
    pub sent: bool,
    pub acked: bool,
    pub closed: bool,
    pub gone: bool,
    /// The daemon's pid, from `SO_PEERCRED` on this very connection: the process at the other end of the socket and
    /// not a number read out of a file. `None` when the kernel would not say, which the farewell states rather than
    /// fills in.
    pub pid: Option<i32>,
    /// Whether the model was still working when the head gave up waiting: the daemon interrupts its turns on the way
    /// out, so this is not a turn finishing its round. It is what tells a stop inside a command from a daemon that
    /// did not go.
    pub turn_busy: bool,
    /// The force path, when the head took it - directly for an older daemon, or once,
    /// automatically, when the ordinary stop's deadline passed with the process still there.
    /// `None` for a stop that never needed it.
    pub forced: Option<Forcing>,
}

/// Why the head stopped the daemon the forced way: an exit-and-stop that did not take against an older daemon, and
/// the operator's answer that the head should take the force path itself with a line saying why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForceWhy {
    /// The daemon's `Hello` named an older protocol than this head speaks, so such a daemon may not read the stop
    /// frame at all: the head does not ask and wait, it goes straight to the force path, whose frame every daemon it
    /// can attach to understands.
    OlderDaemon { daemon: u32, head: u32 },
    /// The ordinary stop was asked for and the process was still there at the deadline.
    DidNotStop { waited_ms: u64 },
}

impl ForceWhy {
    /// The sentence, said on the screen while the head waits and again in the farewell.
    pub fn line(&self) -> String {
        let how = format!(
            "stopping it the forced way: in-flight turns are interrupted first, then it is \
             sent SIGTERM, and SIGKILL if it is still there {}s later",
            FORCE_TERM_GRACE_MS / 1000
        );
        match self {
            ForceWhy::OlderDaemon { daemon, head } => format!(
                "the daemon is an older build (protocol {daemon}, this head speaks {head}) — {how}"
            ),
            ForceWhy::DidNotStop { waited_ms } => format!(
                "the daemon did not stop within {}s — {how}",
                waited_ms / 1000
            ),
        }
    }
}

/// The force path in flight, and its answer once it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forcing {
    pub why: ForceWhy,
    /// The head's own clock when the force path started.
    pub since_ms: u64,
    pub outcome: Option<ForceOutcome>,
}

/// What the force path did - `crate::head::force_stop`'s answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForceOutcome {
    /// The daemon's process is gone, observed (zombie-aware, as `watch_stop` observes it).
    pub gone: bool,
    /// What was done, in order, as the operator reads it: the interrupt's answer, each
    /// signal and what followed it, or why no signal was sent.
    pub said: String,
}

/// How long the force path gives SIGTERM before SIGKILL: five seconds, the figure
/// `scripts/letibot --stop --force` waits (`wait_gone`) between the two, so the head's force
/// path and the wrapper's are one path with one number.
pub const FORCE_TERM_GRACE_MS: u64 = 5_000;

impl Stopping {
    /// Has the question been answered? Either the daemon's process is gone or the deadline has passed and the head
    /// can say what it observed. A force path in flight holds the head either way, since it ends on its own
    /// observation of the process.
    pub fn resolved(&self, now_ms: u64) -> bool {
        match &self.forced {
            Some(f) => f.outcome.is_some(),
            None => self.gone || now_ms >= self.deadline_ms,
        }
    }

    /// The line the head draws while it waits, so the screen is never a freeze.
    pub fn waiting_line(&self, now_ms: u64) -> String {
        if let Some(f) = &self.forced {
            return format!(
                "stopping the daemon: {} — {} so far.",
                f.why.line(),
                dur_human(now_ms.saturating_sub(f.since_ms)),
            );
        }
        let out = now_ms.saturating_sub(self.since_ms);
        let left = self.deadline_ms.saturating_sub(now_ms);
        let seen = if self.acked {
            "the daemon answered and is shutting down"
        } else if self.sent {
            "the request went out and the daemon has not answered yet"
        } else {
            "the request could not be sent — the socket is already gone"
        };
        format!(
            "stopping the daemon: {seen} — {} waiting, {} before this head stops it \
             the forced way. A turn already generating is interrupted on the \
             way out, not waited for.",
            dur_human(out),
            dur_human(left),
        )
    }
}

/// How long a head waits for a daemon it asked to stop, and how long an orderly stop is given before it is forced.
/// Five seconds was the wrapper's figure for SIGTERM then SIGKILL, and it was fine while the deadline only decided
/// when to print a sentence.
pub const STOP_DEADLINE_MS: u64 = 15_000;

/// How long between attempts to get back: flat, and the same number the other head uses. A daemon coming back is
/// back in well under a second, and one that is gone costs one connect per interval, so growing it would optimise
/// nothing.
pub const RECONNECT_BACKOFF_MS: u64 = 2_000;

/// When a head with no daemon stops saying `reconnecting` and starts saying how long, and what the person can do.
/// Under it a drop is usually over before the sentence is read; over it the wait is not a moment.
pub const LINK_IMPATIENT_MS: u64 = 15_000;

/// A pid as a sentence fragment, or the honest absence: `None` is *the kernel would not name the peer*, which is a
/// different statement from a pid of zero, and printing a number the head does not have sends the person to `ps`.
pub(crate) fn pid_word(pid: Option<i32>) -> String {
    match pid {
        Some(p) => format!("pid {p}"),
        None => "a pid the kernel did not name".to_string(),
    }
}

/// Which door a trip to another session asked at, and so what its arrival may say. The answer the
/// daemon gives is one frame for two acts, so the promise is made at the door and kept there rather
/// than read back off the reply.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Trip {
    /// A row of the picker or of the parent's list: `Switch` while the list says this daemon holds
    /// the session, the store when it says it does not or the row is archived.
    List,
    /// A door that names the store: `/resume ID`, and what `--continue` turns into. The wait says so.
    Store,
    /// Enter on a child's row: the store door in every state, and silent, because the child may be
    /// open and the daemon answers an open hub and a reopened one identically. The pane's explicit
    /// `O` - the reopen - is what asks here now; the key that merely LOOKS asks [`Trip::View`].
    Child,
    /// Enter on a child's row: the VIEW door, `Switch` and nothing beside it. It attaches to a hub
    /// the daemon holds and is refused by name for one it does not, and unlike [`Trip::Child`] it
    /// cannot OPEN a session as a side effect of the person looking at its row. A refusal naming a
    /// child this head holds a row for lands on the child's page, not as a dead end
    /// (`enter_on_a_child_the_daemon_closed_lands_on_its_page_and_the_pane_reopens_it`).
    View,
}

/// Whether a session's workspace is a folder other than the one this head was started in - the
/// folder the operator is sitting in, and the one the launcher resolved this daemon from. A
/// subdirectory of it is the same folder: `letibot` run inside one joins the repository's daemon.
pub(crate) fn another_folder(workspace: &str) -> bool {
    let real = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let here = match std::env::current_dir() {
        Ok(here) => real(&here),
        Err(_) => return true,
    };
    let there = real(std::path::Path::new(workspace));
    !(there == here || here.starts_with(&there))
}

/// Which daemon a head is drawing: a pair rather than the pid alone, because the kernel reuses pids, so a daemon
/// restarted onto the same number is a different daemon with the same identity, and the protocol version is the
/// other half.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DaemonSeat {
    /// The process at the other end of this socket, from `SO_PEERCRED`. `None` when the kernel
    /// would not say, which compares equal to another `None` - the one case this cannot tell
    /// apart, and the reason the protocol version is beside it.
    pub(crate) pid: Option<i32>,
    /// The version the daemon claims, from the `Hello` that seated this connection.
    pub(crate) protocol: u32,
}

/// Where one session is drawn - the project, and the `system` group it belongs in when it is
/// one of the harness's own agents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placement {
    pub(crate) project: String,
    pub(crate) system: Option<SystemKind>,
}

/// A project: the top level of the tree - a workspace root, shown by its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Project {
    /// The path the project is, and the key its fold state is kept under.
    pub(crate) key: String,
    /// What the row says: the folder's name, or the whole path when two projects would read alike.
    pub(crate) name: String,
}

/// One of the harness's own agents: the groups under a project's `system` branch. These are the marks this tree
/// can read off a session row, and a row carrying none of them is drawn as the session it looks like.
/// Whether a brief is a shadow's record, by origin or seat - the same marks
/// `letibot_sessionlog::is_shadow` reads, so a head and the CLI cannot differ.
pub(crate) fn is_shadow_brief(b: &SessionBrief) -> bool {
    letibot_sessionlog::is_shadow(&b.group_row())
}

/// A running shadow's facts as one line: jobs, model, breaker, last verdict. The breaker is
/// `breaker_why`, so a row that says `tripped` also says its count, the remedy and the reason.
pub(crate) fn shadow_facts(b: &letibot_sessionlog::ShadowBrief) -> String {
    let mut facts = vec![b.jobs.join(", ")];
    if !b.model.is_empty() {
        facts.push(b.model.clone());
    }
    facts.push(b.breaker_why());
    if let Some(v) = &b.last_verdict {
        facts.push(format!("last {v}"));
    }
    facts.retain(|f| !f.is_empty());
    facts.join(" · ")
}

impl App {
    /// The shadow watching `id`, when its harness published one.
    pub(crate) fn shadow_of(&self, id: &str) -> Option<&letibot_sessionlog::ShadowBrief> {
        self.sessions
            .iter()
            .find(|s| s.session_id == id)
            .and_then(|s| s.shadow.as_ref())
    }

    /// A shadow row's facts: its watched session's published brief, else the job states its
    /// stored title carries, said as not running.
    pub(crate) fn shadow_row_facts(&self, b: &SessionBrief) -> Option<String> {
        if !is_shadow_brief(b) {
            return None;
        }
        let live = b
            .parent_session_id
            .as_deref()
            .and_then(|p| self.shadow_of(p))
            .filter(|s| s.session_id == b.session_id);
        Some(match live {
            Some(s) => shadow_facts(s),
            None => match b.title.strip_prefix("shadow · ") {
                Some(jobs) => format!("{jobs} · not running"),
                None => "not running".to_string(),
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SystemKind {
    /// The review queue's own session, one per project (`s-gatekeeper-<key>`).
    Gatekeeper,
    /// A review's own child, and anything it spawned.
    Reviewer,
    /// The notes keeper, which repairs memory and runs nothing.
    Keeper,
    /// A shadow: a second model's verdicts on the session it is parented to.
    Shadow,
}

impl SystemKind {
    /// The word on the group's line, and the last part of its fold key.
    pub(crate) fn title(self) -> &'static str {
        match self {
            SystemKind::Gatekeeper => "gatekeepers",
            SystemKind::Reviewer => "reviewers",
            SystemKind::Keeper => "keepers",
            SystemKind::Shadow => "shadows",
        }
    }
}

/// How recent a project's newest session must be for it to sit in `other projects` rather than `older`.
pub(crate) const RECENT_MS: u64 = 24 * 60 * 60 * 1000;

/// Where a project is drawn: open at the top, or in one of two folded groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bucket {
    Own,
    Recent,
    Older,
}

impl Bucket {
    /// The word the feed carries for it.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Bucket::Own => "own",
            Bucket::Recent => "recent",
            Bucket::Older => "older",
        }
    }
}

/// How far up a parent chain this tree will walk before it decides the chain loops. A child is
/// always created after its parent, so a real chain is short; this is a store somebody edited.
pub(crate) const MAX_CHAIN: usize = 64;

/// The project a workspace belongs to: the top level of the session list, and the one rule a worktree needs so that
/// it is not a project of its own. A session's workspace is whatever the daemon serves, so a checkout, a child's
/// worktree and a review clone all resolve to the repository that owns them.
pub(crate) fn project_of(workspace: &str) -> Project {
    let path = workspace.trim_end_matches('/');
    if path.is_empty() {
        return Project {
            key: String::new(),
            name: NO_WORKSPACE.to_string(),
        };
    }
    let segs: Vec<&str> = path.split('/').collect();
    let Some(at) = segs.iter().rposition(|s| *s == WORKTREES) else {
        return named(path);
    };
    let above = segs[..at].join("/");
    // `…/.claude/worktrees/agent-x` - the worktrees folder is the repository's own, so what
    // precedes `.claude` IS the project.
    if segs.get(at.wrapping_sub(1)) == Some(&".claude") {
        let repo = segs[..at - 1].join("/");
        return named(&repo);
    }
    let after = &segs[at + 1..];
    match after.len() {
        // `…/worktrees/<repository>/agent-x` - one folder per repository, for an org folder of
        // several, so the repository is named here.
        n if n >= 2 => named(&format!("{above}/{}", after[0])),
        // `…/letibot/worktrees/agent-x` - the folder is named after the repository inside it.
        1 => {
            let name = above.rsplit('/').next().unwrap_or_default();
            named(&format!("{above}/{name}"))
        }
        // `…/worktrees` itself: nothing below it to name a repository by.
        _ => named(&above),
    }
}

/// A project from its key, with the name a person reads.
fn named(key: &str) -> Project {
    Project {
        key: key.to_string(),
        name: project_name(key),
    }
}

/// What a project is called: the folder's name, not its full path.
fn project_name(key: &str) -> String {
    if key.is_empty() {
        return NO_WORKSPACE.to_string();
    }
    key.rsplit('/').next().unwrap_or(key).to_string()
}

/// What a session with no workspace at all is drawn under - a daemon too old to say, or a session
/// whose row predates the column. It is a name, not a group invented for nothing.
const NO_WORKSPACE: &str = "(no workspace)";

/// The folder `task_start` puts a worktree in, spelled once.
const WORKTREES: &str = "worktrees";

/// The live panes, as a person reads them: `1 `!term mc`, 2 `!term nano``.
pub(crate) fn panes_said(list: &[letibot_sessionlog::PaneBrief]) -> String {
    list.iter()
        .map(|b| format!("{} `!term {}`", b.pane, b.command))
        .collect::<Vec<_>>()
        .join(", ")
}
