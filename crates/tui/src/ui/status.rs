//! The status lines: `/status`'s report, and the link's and a stop's one-line state.

use crate::app::*;
use crate::ui::render::{dur_human, row, text_rows};
use crate::ui::*;
use letibot_sessionlog::warning::Class;
use rano::agent::status as facts;

impl App {
    /// The line a head with no daemon draws, above the composer. A resident line and not a note: it
    /// is a state, true until it is not, so it cannot scroll away with the conversation. Under
    /// `LINK_IMPATIENT_MS` it draws nothing here; past it, how long and what the operator can do.
    pub(crate) fn link_line(&self, w: usize) -> Vec<String> {
        let Link::Reconnecting {
            since_ms, attempts, ..
        } = &self.link
        else {
            return Vec::new();
        };
        let out = self.now_ms.saturating_sub(*since_ms);
        // Under the threshold the drop is a blip and is drawn in the status row, which never changes
        // height: as lines of its own here it moved the conversation down and back up again.
        if self.link_blip().is_some() {
            return Vec::new();
        }
        let said = format!(
            "the daemon connection is down — trying for {} ({} attempt{}). If the \
             daemon is gone: `letibot` starts one and `letibot --status` says what is \
             on the socket. This head keeps trying either way.",
            dur_human(out),
            attempts,
            if *attempts == 1 { "" } else { "s" },
        );
        text_rows(&facts::warning(&said, w), self.cfg.palette())
    }

    /// The line a read-only attach draws, above the composer. A resident line for `link_line`'s
    /// reason, and it carries the chord as well as both versions, the direction and what still
    /// works: that is the one fact which must not be off-screen while the lock is on.
    pub(crate) fn lock_line(&self, w: usize) -> Vec<String> {
        if !self.skew_locked() {
            return Vec::new();
        }
        let said = format!(
            "read-only — this daemon speaks protocol {} and this head speaks {}: an OLDER \
             build. Reading and scrolling work and nothing is lost; nothing is sent, because \
             a command it has never heard of ends the connection. {ATTACH_ANYWAY_CHORD} \
             attaches anyway — the whole sentence is in the note at the handshake.",
            self.daemon_protocol.unwrap_or_default(),
            letibot_sessionlog::protocol::PROTOCOL_VERSION,
        );
        text_rows(&facts::warning(&said, w), self.cfg.palette())
    }

    /// The line a stood-down auto-compaction draws. A resident line for `link_line`'s reason: the
    /// warning that announced it scrolls away. It keeps the two doors apart - pre-emptive tidying is
    /// off, a turn refused for length is still compacted, `/compact` is by hand.
    pub(crate) fn compact_off_line(&self, w: usize) -> Vec<String> {
        let Some(said) = &self.auto_compact_off else {
            return Vec::new();
        };
        let said = format!(
            "{said}. The session is no longer tidied pre-emptively at the wall; a \
             turn the provider refuses for length is still compacted, and `/compact` \
             does it by hand. A fresh session, or a larger --context-window, is the \
             way past a summary that cannot shrink."
        );
        text_rows(&facts::warning(&said, w), self.cfg.palette())
    }

    /// The line a paused plan-check draws, above the composer. A resident line for
    /// `compact_off_line`'s reason, and in the warning register because a session whose board stopped
    /// asking must never be mistaken for one whose clock broke. It names the end.
    pub(crate) fn nag_pause_line(&self, w: usize) -> Vec<String> {
        let Some(until) = &self.nags_paused else {
            return Vec::new();
        };
        let said = if until.is_empty() {
            "nags PAUSED — no plan-check reaches this session; `/nag resume` turns them back on"
                .to_string()
        } else {
            format!(
                "nags PAUSED {until} — no plan-check reaches this session; `/nag resume` turns \
                 them back on"
            )
        };
        text_rows(&facts::warning(&said, w), self.cfg.palette())
    }

    /// The line a board waiting on the operator draws, for as long as any open row waits on a
    /// question: it quotes the first, counts the rest and names the key. A question card put away with
    /// Esc is said first, because it holds a running call that lapses at its deadline.
    pub(crate) fn waiting_line(&self, w: usize) -> Vec<String> {
        // Folded away with alt-h - the bottom edge counts them instead (`app/waiting.rs`).
        if self.asks_folded() {
            return Vec::new();
        }
        // The operator's own command, its card put away - the run is blocked on a
        // line and nothing on the screen said so once Esc had taken the card down.
        if let Some(p) = self.prompt.as_ref().filter(|_| self.prompt_away) {
            let asks = p
                .question
                .as_deref()
                .map(|q| format!(" asks \"{}\"", q.trim()))
                .unwrap_or_default();
            let said = format!(
                "YOUR COMMAND IS WAITING: `{}`{asks} — alt-a brings the card back, or `!send LINE`",
                p.command.trim()
            );
            return text_rows(&facts::warning(&said, w), self.cfg.palette());
        }
        let asks = self.operator_asks();
        if let Some(a) = self
            .away
            .iter()
            .find(|a| !a.is_todo() && !a.is_board() && a.session_id == self.session_id)
        {
            use letibot_sessionlog::event::OnTimeout;
            let d = &a.decision;
            let question = d.kind == "question";
            let clock = match d.deadline {
                Some(at) => format!(
                    " — {} left, then {}",
                    time_left(at.saturating_sub(self.now_ms)),
                    match d.on_timeout {
                        OnTimeout::Deny if question => "the model goes on without your answer",
                        OnTimeout::Deny => "it is denied",
                        OnTimeout::Allow => "it runs anyway",
                        OnTimeout::Ask => "the guard model decides",
                    }
                ),
                None => String::new(),
            };
            // Every other card put away here is counted too - the line named one
            // and counted only the todo questions.
            let others = self
                .away
                .iter()
                .filter(|o| !o.is_todo() && !o.is_board() && o.session_id == self.session_id)
                .count()
                - 1;
            let mut more: Vec<String> = Vec::new();
            match others {
                0 => {}
                1 => more.push("+1 more put away".into()),
                n => more.push(format!("+{n} more put away")),
            }
            match asks.len() {
                0 => {}
                1 => more.push("+1 todo question".into()),
                n => more.push(format!("+{n} todo questions")),
            }
            let more = if more.is_empty() {
                String::new()
            } else {
                format!(" ({})", more.join(", "))
            };
            // `·` before the key, so the key hint is its own segment and a button.
            let said = format!(
                "{} PUT AWAY: \"{}\"{clock}{more} · alt-a brings it back · alt-h hides",
                if question { "QUESTION" } else { "PERMISSION" },
                d.summary.trim()
            );
            return text_rows(&facts::warning(&said, w), self.cfg.palette());
        }
        // A board read and answered from here is the truth over the `asks` settings row, which was
        // written before the answer and which nothing refreshes: a question the model took back would
        // otherwise be quoted from it for ever.
        let setting = if self.todo_answered.is_empty() && !self.board_read_here() {
            self.asks_setting.as_ref()
        } else {
            None
        };
        // The row whose card is on the screen is not waiting to be opened: the line
        // said "alt-a to answer" about the card already up, and alt-a then did nothing.
        let front = self
            .open
            .first()
            .and_then(|d| d.req_id.strip_prefix(TODO_ASK))
            .map(str::to_string);
        let asks: Vec<_> = asks
            .into_iter()
            .filter(|a| front.as_deref() != Some(a.content.as_str()))
            .collect();
        if front.is_some() && asks.is_empty() {
            return Vec::new();
        }
        let said = match (asks.first(), setting) {
            (Some(first), _) => {
                let more = match asks.len() {
                    1 => String::new(),
                    n => format!(" (+{} more)", n - 1),
                };
                // `·` before the key, so the key hint is its own segment and a button.
                format!(
                    "WAITING ON YOU: \"{}\" on `{}`{more} · alt-a to answer · alt-h hides",
                    first.question.trim(),
                    letibot_sessionlog::event::todo_title(&first.content)
                )
            }
            (None, Some(setting)) => {
                format!("WAITING ON YOU: {setting} · alt-a to answer · alt-h hides")
            }
            (None, None) => return Vec::new(),
        };
        text_rows(&facts::warning(&said, w), self.cfg.palette())
    }

    /// The line a head draws while it waits for a daemon it asked to stop. A resident line for
    /// `link_line`'s reason, and it carries the elapsed time, the time left and what the daemon has
    /// answered so far: waiting and waiting-with-an-answer are different facts.
    pub(crate) fn stopping_line(&self, w: usize) -> Vec<String> {
        let Some(s) = self.stopping.as_ref() else {
            return Vec::new();
        };
        if s.resolved(self.now_ms) {
            return Vec::new();
        }
        text_rows(
            &facts::warning(&s.waiting_line(self.now_ms), w),
            self.cfg.palette(),
        )
    }

    /// The alarm line for the unboxed composer, the short-screen path with no border corner for a `⚠`. Only counters that
    /// have moved, in [`Role::Attention`]; every counter and its meaning is `/status`'s. Ordered by how likely it is to
    /// matter and truncated from the right.
    pub(crate) fn status_line(&self, w: usize) -> String {
        if !self.alarmed() {
            return String::new();
        }
        let mut said = format!(
            "⚠ dropped {} · scrubbed {} · resync {}",
            self.dropped, self.scrubbed, self.resyncs
        );
        // Named, not only counted. The other three are facts about what this head
        // did with what it was given; this one is a fact about the wire, and it is
        // the only one that means "you are running two different builds".
        if self.unreadable > 0 {
            said.push_str(&format!(
                " · unreadable {} (frames this head could not read)",
                self.unreadable
            ));
        }
        // A gap is a hole in the conversation in front of the reader, so it belongs on the border and
        // not only on `/status`. `behind` and `orphan` are deliberately not here - an ordinary backlog,
        // and a body for a row already gone - and both are on `/status`.
        if self.gaps > 0 {
            said.push_str(&format!(
                " · gaps {} (events that never arrived; a resync was asked for)",
                self.gaps
            ));
        }
        // A fault is the reason the mark is up more often than a dropped frame, and the class word
        // alone is not an answer: name the code, which is the word `/notes` lists and the session
        // log is grepped with. Three registers, in the order a reader should meet them: the red
        // first, then the harness measuring itself, then their own refusals.
        use letibot_sessionlog::warning::Class;
        for (n, want, word) in [
            (self.failed, Class::Failure, "failed"),
            (self.warned, Class::Warned, "warning"),
            (self.refused, Class::Refused, "refused"),
        ] {
            if n == 0 {
                continue;
            }
            match self.fault_codes(want).first() {
                Some(code) => said.push_str(&format!(" · {word} {n}: {code}")),
                None => said.push_str(&format!(" · {word} {n}")),
            }
        }
        said.push_str(" · /status");
        row(&facts::alarm(&said, w), self.cfg.palette())
    }

    /// `/status`: this head's own instrumentation, with what each number means. The gloss is the part
    /// the border could not carry and the reason the counters are worth keeping: `scrubbed 4` is not
    /// actionable unless a reader knows what scrubbing is.
    pub(crate) fn status_lines(&self, w: usize) -> Vec<String> {
        // The screen says what it just did: opening this acknowledged the alarm, and a mark that
        // vanishes with nothing said cannot be told from a bug. Only when there was something to
        // acknowledge - a permanent sentence about an absent mark is the furniture this file deletes.
        let note = (self.acked != Counters::default()).then(|| {
            "the alarm is acknowledged up to the values below — the ⚠ is gone, and any \
             counter that moves again brings it back"
                .to_string()
        });
        let mut rows: Vec<facts::Fact> = Vec::new();
        let mut row = |k: &str, v: String, why: &str| {
            rows.push(facts::Fact {
                key: k.to_string(),
                value: v,
                why: why.to_string(),
            });
        };

        if !self.session_id.is_empty() {
            row(
                "session",
                self.session_id.clone(),
                "In full, the form a command takes; the header shows the last eight characters.",
            );
        }
        if !self.head_id.is_empty() {
            row(
                "head",
                format!("{} · {} attached", self.head_id, self.heads.max(1)),
                "Heads attached to this session. Closing one does not stop the turn.",
            );
        }
        // The session's mode, read through the SAME function the permission card's `mode \`x\``
        // line reads (`mode_current`), so a card and this screen cannot name two modes at once.
        // Absent when the daemon has sent no rows yet, which is not a mode.
        let mode = self.mode_current();
        if !mode.trim().is_empty() {
            row(
                "mode",
                mode,
                "What this session may do without asking; `/mode` sets it. Not the verbosity below.",
            );
        }
        // A stood-down auto-compaction is a state, not an event, so it sits beside `session` and
        // `head` rather than among the diagnostics: a person diagnosing a session that stopped
        // compacting needs this first. Absent means the guard has not fired, which is not drawn.
        if let Some(said) = &self.auto_compact_off {
            row("auto-compact", "off".into(), said);
        }
        // A paused plan-check is the same kind of state, and the same place: the fact a
        // person diagnosing *why has nothing asked about my plan* needs first.
        if let Some(until) = &self.nags_paused {
            row(
                "nags",
                if until.is_empty() {
                    "PAUSED".into()
                } else {
                    format!("PAUSED {until}")
                },
                "This session's idle plan-check is paused (`/nag pause`): nothing is armed \
                 or sent while it holds, and the board still takes edits. `/nag resume` ends \
                 it, and a daemon restart ends it too.",
            );
        }
        let unread = self.rooms.unread_total();
        if unread > 0 {
            row(
                "rooms",
                format!("{unread} unread"),
                "Messages in the chat rooms after this head's last look, from the room list it \
                 asks for every ten seconds while /rooms is closed.",
            );
        }
        if let Some((tokens, _, _)) = self.context_usage() {
            let est = self.context_is_estimated();
            let window = self
                .context_mark()
                .map(|(w, _)| format!(" of {}", rano::agent::header::thousands(w)))
                .unwrap_or_default();
            row(
                "context",
                format!(
                    "{}{}{window}{}",
                    if est { "~" } else { "" },
                    rano::agent::header::thousands(tokens),
                    if est { " (estimated)" } else { "" }
                ),
                "How big the conversation is, from the last round's count or the estimate the \
                 daemon published. `~` and `(estimated)` mean the number is the four-bytes-a-token \
                 estimate (a byte-counted ledger or a model no round has measured yet), not a \
                 measured token count.",
            );
        }
        if self.spent_seen {
            let lifetime = self.usage.and_then(|u| u.lifetime_cost_micros_usd);
            let mut value = format!("${:.4} this daemon", self.spent_micros as f64 / 1_000_000.0);
            if let Some(l) = lifetime {
                value.push_str(&format!(" · ${:.4} lifetime", l as f64 / 1_000_000.0));
            }
            row(
                "cost",
                value,
                "What the turns this head saw finish cost, summed from each turn's own delta. The \
                 lifetime figure is the engine's cumulative total (Claude Code's `total_cost_usd`), \
                 which includes spend from before this daemon's first reading of it.",
            );
        }
        if let Some(r) = self.settings.iter().find(|r| r.key == "vocab") {
            row(
                "vocab",
                r.value.clone(),
                "The vocabulary the ledger tokenizes with, from the daemon's settings row. \
                 `none — the vocabulary is unreachable` means the byte vocabulary is in force and \
                 token counts are four-bytes-a-token estimates.",
            );
        }
        row(
            "seq",
            format!("{} · {} rendered", self.seq, self.rendered),
            "The log's position and how many of its events reached the screen.",
        );
        row(
            "filtered",
            format!("{} ({})", self.filtered, self.visibility.as_str()),
            "Events the current verbosity hides. `/verbosity` lists the profiles.",
        );
        // The notes this head holds and how many the reader retired. Present and at zero, because
        // "retired nothing" and "does not count what it retired" must not look alike. Beside
        // `filtered` because it is the same kind of number, not a fact about what is gone.
        row(
            "notes",
            format!(
                "{} · {} retired{}",
                self.notes.len(),
                self.retired_notes(),
                // A third number, because a note may be off the screen for a third reason: the reader retired it, or it is not
                // a row's news at all (a snapshot from before this window, or an edge diagnostic). The zero case says nothing,
                // not "0 not drawn" on every attach.
                match self.notes_before() {
                    0 => String::new(),
                    n => format!(" · {n} not drawn"),
                }
            ),
            "What this head is holding: a guard that fired, a settled decision, a sentence the \
             daemon interrupted with. Retired means hidden, not deleted: `/notes` lists every one, \
             `/notes restore` brings the retired back. Not drawn: it came with a snapshot, or it is a \
             warning, which is never a row.",
        );
        // The numbers the edge points at. A fault filed only in `/notes` is a fault nobody
        // read, so every refusal, warning and failure the daemon raises is counted here and the `⚠`
        // on the composer's edge is drawn while any of them has moved since the last read.
        row(
            "refused",
            self.fault_line(Class::Refused),
            "Refusals of something somebody typed, with their codes; `/notes` has each sentence.",
        );
        row(
            "failed",
            self.fault_line(Class::Failure),
            "Things that did not work, with their codes; `/notes` has each sentence.",
        );
        row(
            "warning",
            self.fault_line(Class::Warned),
            "The harness measuring itself - a memory floor that will not come back down. Worth \
             seeing, and nobody's fault; `/notes` has each sentence.",
        );
        row(
            "dropped",
            self.dropped.to_string(),
            "Events the daemon's scrollback threw away before this head asked. Gone, not hidden.",
        );
        row(
            "scrubbed",
            self.scrubbed.to_string(),
            "Live-only frames a late head was not sent (partial tool output and the like).",
        );
        row(
            "resync",
            self.resyncs.to_string(),
            "Times this head fell too far behind and took a fresh snapshot.",
        );
        // Three rows and not one, because they are three facts about three places and a single number
        // cannot tell them apart: `gaps` is the wire losing them, `behind` is the daemon still holding
        // them, `orphan` is the wire delivering them with no row to put them on.
        row(
            "gaps",
            self.gaps.to_string(),
            "Times events the daemon sent never reached this head. The hole is repaired; the count \
             says it happened.",
        );
        row(
            "behind",
            self.behind.to_string(),
            "How far ahead of this head the daemon last said it was, in events.",
        );
        // Present and zero, like every counter here.
        row(
            "orphan",
            self.orphan_bodies.to_string(),
            "Bodies that arrived for rows this head no longer holds, so could not be drawn.",
        );
        // A diagnostic and not an event in the conversation: nothing about the turn is wrong, so this
        // is a number to read when the triangle is up. The daemon's code is in the gloss because
        // leaving the note out took the only place that spelling appeared, and it is what greps work on.
        row(
            "first byte",
            self.slow_first_byte.to_string(),
            "Times the provider was slow to send the first byte (`model_slow_first_byte`). Nothing \
             is wrong with the turn; a fact about the provider.",
        );

        // What the last turn's ending measured. The trap is that zero reuse is one number for
        // a slot that did not hold the history and for a prompt of ours that diverged; the check is
        // the daemon's verdict on which, and the dialect names the template it was judged under.
        row(
            "prefix",
            self.prefix_check_line(),
            "The last turn's cache check. `held`: the server reused the prompt. `DIVERGED`: our \
             prompt changed, which is a defect in us. `not run`: no verdict, not a pass.",
        );
        if !self.dialect_template_sha.is_empty() {
            row(
                "dialect",
                self.dialect_template_sha.clone(),
                "The prompt template's identity on the last turn; a model update changes it.",
            );
        }

        // The names, which is the pair `orphan` was missing: that counts bodies with no row, this
        // counts rows with no body. Named and not counted because a count is not checkable, and on
        // `/status` rather than the line because a name is long and the line is trimmed to the frame.
        let unfilled: Vec<&str> = {
            let mut ids: Vec<&str> = self
                .bulk
                .as_ref()
                .map(|b| b.ids.iter().map(String::as_str).collect())
                .unwrap_or_default();
            ids.sort_unstable();
            ids
        };
        row(
            "unfilled",
            unfilled.len().to_string(),
            &format!(
                "Rows a snapshot announced whose content never arrived; named, since a count is \
                 not checkable: {}",
                if unfilled.is_empty() {
                    "none".to_string()
                } else {
                    unfilled.join(", ")
                }
            ),
        );
        // Present and zero, like every other counter here: an absent field and a zero field must not
        // look the same, and a head that does not count these at all is a different statement.
        row(
            "unreadable",
            self.unreadable.to_string(),
            "Frames that arrived and could not be parsed: almost always a daemon newer than this \
             head. The head stays attached and says so on the border.",
        );
        // The version, always present: which build is on the other end of this socket is answered
        // nowhere else on the screen and is the first thing to check when a head behaves strangely.
        // `None` reads as not told yet, which is a different statement from a version.
        row(
            "protocol",
            match self.daemon_protocol {
                None => "not told yet".to_string(),
                Some(d) if d == letibot_sessionlog::protocol::PROTOCOL_VERSION => format!(
                    "{d} · the same build as this head (protocol {})",
                    letibot_sessionlog::protocol::PROTOCOL_VERSION
                ),
                Some(d) => format!(
                    "{d} · this head speaks {} — {} build",
                    letibot_sessionlog::protocol::PROTOCOL_VERSION,
                    if d > letibot_sessionlog::protocol::PROTOCOL_VERSION {
                        "NEWER"
                    } else {
                        "OLDER"
                    }
                ),
            },
            "The daemon's protocol against this head's. A newer daemon's unknown frames are skipped; \
             an older one drops the connection on a command it has never heard of, so this head \
             holds its sends read-only until `ctrl-^`. Restarting the daemon fixes either.",
        );
        // Which PROCESS is on the other end, from `SO_PEERCRED` on this head's own connection - the
        // fact a `ps` was reached for after a stop that did not happen. A head does not signal it:
        // knowing which process it is and signalling it are different acts.
        row(
            "daemon",
            match self.daemon_pid {
                Some(p) => p.to_string(),
                None => "not told (the kernel did not name the peer)".to_string(),
            },
            "The daemon's process id, the number `ps` shows. `letibot --stop` asks it to stop; the \
             quit card's second row does the same and waits until it has gone.",
        );
        row(
            "verbosity",
            self.visibility.as_str(),
            "What this head draws. NOT the session's mode: that is the `mode` row above. \
             `/verbosity` lists the profiles (conversation, read-edits, terse, normal, loud), \
             `/verbosity NAME` sets one, and a switch moved off a profile reads as `custom …`. On \
             the composer's edge while it hides rows, as `verbosity: NAME`.",
        );
        if !self.wiring.workspace.is_empty() {
            row(
                "workspace",
                tilde(&self.wiring.workspace),
                "Where the daemon is standing. Tools resolve relative paths here.",
            );
        }
        let pane = facts::FactsPane {
            title: "this head".into(),
            note,
            facts: rows,
            footer: "/status or esc closes this".into(),
        };
        // The hint bar already says this pane's keys; the pane's own footer would say them twice.
        let lines = crate::ui::panes::without_footer(pane.lines(w), "/status or esc closes this");
        text_rows(&lines, self.cfg.palette())
    }

    /// The last ending's prefix verdict as one value, in the words a reader acts on: `held` with
    /// its shortfall, `DIVERGED` with the engine's sentence, `not run` with the backend's reason.
    pub(crate) fn prefix_check_line(&self) -> String {
        use letibot_sessionlog::event::PrefixCheck as P;
        match &self.prefix_check {
            None => "not told".to_string(),
            Some(P::FirstTurn) => "first turn: nothing to compare against".to_string(),
            Some(P::Held {
                expected_cached_min,
                cached,
                shortfall: 0,
            }) => format!("held: {cached} of {expected_cached_min} token(s) reused"),
            Some(P::Held {
                expected_cached_min,
                cached,
                shortfall,
            }) => format!(
                "held: short by {shortfall}, {cached} of the {expected_cached_min} token(s) it \
                 could have reused"
            ),
            Some(P::Violated { detail }) => format!("DIVERGED: {detail}"),
            // The engine's reasons open with the invariant they cite (`SKIPPED I1: …`), which is a
            // word for its own log and not for a person reading this row.
            Some(P::Skipped { reason }) => {
                let reason = reason.strip_prefix("SKIPPED I1: ").unwrap_or(reason);
                format!("not run: {reason}")
            }
        }
    }
}

/// Time left on a question's clock, in whole seconds - `45s`, `4m12s`, `1h05m`. Whole seconds
/// rather than [`dur_human`]'s tenths, because this is a countdown a person reads at a glance and
/// a figure that changes ten times a second is one nobody can read.
pub(crate) fn time_left(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
    }
}
