//! The notes: disclosures filed, retired and counted, and the one-line notice.

use super::*;
use letibot_sessionlog::view::{SettledDecision, Warned};
use letibot_sessionlog::warning::Class;

/// How many notes this head holds. One list serves two doors - the conversation's own and the
/// edge's - so the cap belongs to the list, and a door that forgot it would grow for the life of the
/// box.
pub(crate) const NOTES_KEPT: usize = 64;

/// What this head keeps quiet: the warning kinds `leticode.toml`'s `[warnings] mute` names. The
/// mute is the LISTING's, not the event's: `/notes` still holds the sentence and marks it retired,
/// so a muted kind is hidden and restored, never lost.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Quiet {
    pub(crate) muted: Vec<String>,
}

impl Quiet {
    /// The head's own answer: nothing muted.
    pub(crate) fn shipped() -> Quiet {
        Quiet { muted: Vec::new() }
    }
}

impl App {
    /// Post a transient line, which lives for [`NOTICE_MS`] of wall time and then gets out of the way. It does not
    /// take the input line's place, since a head that did left nowhere to see what you were typing for the rest of
    /// the session.
    pub(crate) fn say(&mut self, text: &str) {
        #[cfg(test)]
        {
            self.said += 1;
        }
        self.notice = Some(text.to_string());
        self.notice_until = Some(self.now_ms.saturating_add(NOTICE_MS));
    }

    /// File something that happened between rows, at the row it happened at. Test-only: every
    /// warning the daemon raises is filed beside the conversation ([`App::note_beside`]).
    #[cfg(test)]
    pub(crate) fn note(&mut self, n: Note) {
        // A warning is announced once, so it is noted once: the same `Warning` reaches a head from the snapshot at
        // anchor 0 and from the live arm at the current end, and the second copy reads as pinned under the
        // conversation. Identity is `(code, log ts, detail)`, and the first anchor wins.
        if holds(&self.notes, &n) {
            return;
        }
        self.file_note(n);
    }

    /// File a note BESIDE the conversation: `/notes` lists it, `/status` counts it, and no row is drawn for it. The
    /// edge-bound diagnostics are filed here, through the same identity test and cap as [`App::note`], since two
    /// doors into one list drift.
    pub(crate) fn note_beside(&mut self, n: Note) {
        if holds(&self.notes, &n) {
            return;
        }
        self.notes.push((Placed::Beside, n));
        // Born older than what the reader has read, or not: the same one writer of the mark's keys.
        self.hide_read();
        self.cap_notes();
    }

    /// Put a note in the conversation, with the bookkeeping and without the identity test. The split exists for
    /// [`Note::Pane`], the one disclosure that cannot be redelivered: a second pane exiting with the same words is a
    /// second ending, and [`note_key`] cannot tell it from the first.
    pub(crate) fn file_note(&mut self, n: Note) {
        let at = self.items.len();
        self.file_note_at(at, n);
    }

    /// [`App::file_note`] at a seam that is not the end of the conversation: a fork's marker belongs
    /// where the history stops and the transcript the fork published begins, and the walk reads the
    /// list in seam order, so the note is INSERTED in that order and not appended.
    pub(crate) fn file_note_at(&mut self, at: usize, n: Note) {
        let after = self
            .notes
            .iter()
            .position(|(place, _)| matches!(place, Placed::Seam(there) if *there > at));
        let at_in_list = after.unwrap_or(self.notes.len());
        self.notes.insert(at_in_list, (Placed::Seam(at), n));
        // A note born older than what the reader has read is born hidden: the watermark's half of filing, and the
        // reason a re-said notice cannot rebuild a wall that was cleared. Through `hide_read`, so there is one writer
        // of the mark's keys and one place the cap lives.
        self.hide_read();
        self.cap_notes();
    }

    /// Put each Codex compaction this head has no row for at the row it happened after, by the log's
    /// clock. One from before the oldest held row stays [`Placed::Before`] until a page holds its row.
    pub(crate) fn seat_compactions(&mut self) {
        let mut i = 0;
        while i < self.notes.len() {
            let at = match &self.notes[i] {
                (Placed::Before, Note::Folded(w)) => self
                    .items
                    .iter()
                    .rposition(|r| r.ts != 0 && r.ts <= w.ts)
                    .map(|row| row + 1)
                    // Under the last held row with the tail let go: its own row may be below.
                    .filter(|at| *at < self.items.len() || self.items_below == 0),
                _ => None,
            };
            let Some(at) = at else {
                i += 1;
                continue;
            };
            let (_, n) = self.notes.remove(i);
            let to = self
                .notes
                .iter()
                .position(|(place, _)| matches!(place, Placed::Seam(there) if *there > at))
                .unwrap_or(self.notes.len());
            self.notes.insert(to, (Placed::Seam(at), n));
            // The forward walk's cursor stays past every note it has passed, and past one above the
            // rows drawn: the backward walk draws that one.
            if i < self.note_upto {
                self.note_upto -= 1;
            }
            if to < self.note_upto {
                self.note_upto += 1;
            } else if at <= self.hist_floor && !self.hist_lines.is_empty() {
                self.note_upto = to + 1;
            }
            if to <= i {
                i += 1;
            }
        }
    }

    /// The cap on the note list, as one function because filing has two doors now: a cap written into
    /// one of them is a list that grows through the other for the life of the box.
    pub(crate) fn cap_notes(&mut self) {
        while self.notes.len() > NOTES_KEPT {
            self.notes.remove(0);
            self.note_upto = self.note_upto.saturating_sub(1);
            // Every mark holds a `note_upto`, and dropping the oldest note shifts every index down by one: a mark
            // that is not shifted rewinds to the wrong note and re-renders it.
            for m in &mut self.hist_marks {
                m.note_upto = m.note_upto.saturating_sub(1);
            }
        }
    }

    /// Remove a note entirely, when the daemon withdraws the model's live line. Unlike
    /// [`App::retire`] nothing stays in `/notes`, and the walk is rebuilt because marks hold
    /// indices into this list.
    pub(crate) fn drop_note(&mut self, i: usize) {
        if i >= self.notes.len() {
            return;
        }
        self.notes.remove(i);
        self.invalidate_history();
    }

    /// Is this note one the reader does not see? A retired note is not rendered and nothing else changes: it stays in
    /// `notes`, [`App::notes_lines`] lists it, [`App::retired_notes`] counts it. The key set, the
    /// muted kinds and the watermark are three ways to the one question.
    pub(crate) fn is_retired(&self, n: &Note) -> bool {
        self.dismissed.contains(&note_key(n))
            || muted(&self.quiet, n)
            || already_read(&self.read_marks, n)
    }

    /// What this reader has read of one kind of notice - the newest `ts` a `ctrl-n`
    /// covered, or `None` for a kind it has never read.
    #[cfg(test)]
    pub(crate) fn read_upto(&self, kind: &str) -> Option<u64> {
        self.read_marks
            .iter()
            .find(|(k, _)| k == kind)
            .map(|(_, ts)| *ts)
    }

    /// `ctrl-n`'s act: say how far this reader has read, per kind, then hide what that covers. Per kind and not per
    /// copy, since the mark is `(code, newest ts)` and a copy arriving after it is read because it is not newer. A
    /// note with no clock is never marked.
    pub(crate) fn mark_read(&mut self) {
        let before = self.read_marks.clone();
        for (_, n) in &self.notes {
            let (Some(kind), Some(ts)) = (note_kind(n), note_stamp(n)) else {
                continue;
            };
            if ts == 0 {
                continue;
            }
            match self.read_marks.iter_mut().find(|(k, _)| k == kind) {
                Some(row) => row.1 = row.1.max(ts),
                None => self.read_marks.push((kind.to_string(), ts)),
            }
        }
        let added = self.hide_read();
        if self.read_marks != before || added > 0 {
            self.invalidate_history();
        }
    }

    /// Put every note the mark covers into `dismissed`, and answer how many went in: one writer for the second half
    /// of the mark, called from the three moments the two records can disagree. `dismissed` stays the record
    /// everything else reads.
    pub(crate) fn hide_read(&mut self) -> usize {
        let mut added = 0;
        for (_, n) in &self.notes {
            if !covered_by_mark(&self.read_marks, n) {
                continue;
            }
            let key = note_key(n);
            if !self.dismissed.contains(&key) {
                self.dismissed.push(key);
                added += 1;
            }
        }
        if added > 0 {
            // The same cap `retire` keeps: this is the reader's memory of what they have read, and an unbounded one
            // grows for the life of the box. A key that falls off is a copy whose kind the mark still covers.
            let over = self
                .dismissed
                .len()
                .saturating_sub(crate::prefs::RETIRED_CAP);
            if over > 0 {
                self.dismissed.drain(..over);
            }
        }
        added
    }

    /// How many of the notes this head holds are hidden right now, which is the number `/status` shows. Computed
    /// from the notes rather than kept as a counter, since a counter can disagree with the screen.
    pub(crate) fn retired_notes(&self) -> usize {
        self.notes
            .iter()
            .filter(|(_, n)| self.is_retired(n))
            .count()
    }

    /// How many notes this head holds and is not drawing: older than the shown conversation, or
    /// filed beside it on purpose. `/status` shows it. A seam below `hist_floor` counts too.
    pub(crate) fn notes_before(&self) -> usize {
        self.notes
            .iter()
            .filter(|(place, _)| match place {
                Placed::Before | Placed::Beside => true,
                Placed::Seam(at) => *at < self.hist_floor,
            })
            .count()
    }

    /// Retire a note, or all of them, and answer how many were newly hidden. Written through one function so the two
    /// callers cannot disagree about the three things that happen together: the key list, the rendered history, and
    /// the file.
    pub(crate) fn retire(&mut self, keys: Vec<String>) -> usize {
        let mut added = 0;
        for k in keys {
            if self.dismissed.contains(&k) {
                continue;
            }
            self.dismissed.push(k);
            added += 1;
        }
        if added == 0 {
            return 0;
        }
        // Oldest out, `prefs::RETIRED_CAP` deep: the list is this reader's memory,
        // and an unbounded one is a file that grows for the life of the box.
        let over = self
            .dismissed
            .len()
            .saturating_sub(crate::prefs::RETIRED_CAP);
        if over > 0 {
            self.dismissed.drain(..over);
        }
        // A note that was in `hist_lines` has to come out of it, and the walk is
        // incremental: the only honest way to un-draw a line is to rebuild.
        self.invalidate_history();
        added
    }

    /// Take back what the file says is retired, not only what this head wrote: `load_prefs` runs once at startup, so
    /// a dismissal another head recorded since is otherwise invisible. Called where the person is looking or acting,
    /// not on a timer.
    pub(crate) fn refresh_retired(&mut self) {
        let Some(path) = self.prefs_path.clone() else {
            return;
        };
        let (p, _) = crate::prefs::load(&path);
        if p.retired != self.dismissed {
            self.dismissed = p.retired;
            // And what the watermark covers goes straight back in: this replaces the whole set from a file another
            // head may have written, so a key the mark added in memory would be dropped and the wall would come back
            // on the next draw.
            self.hide_read();
            self.invalidate_history();
        }
    }

    /// True when a disclosure counter has moved past what this reader has been shown: the triangle is a pointer at
    /// `/status` and reading that screen acknowledges it, without which the mark is permanent.
    pub(crate) fn alarmed(&self) -> bool {
        self.counters().exceeds(self.acked)
    }

    /// The first disclosure counter that moved past what was acknowledged, by name, so the edge's
    /// triangle is explained. The count is `/status`'s, so the edge does not change every tick. For
    /// the three fault counters the word is the words of the newest fault of that register the note
    /// list holds, not the register's name alone.
    pub(crate) fn alarm_word(&self) -> Option<String> {
        let (now, seen) = (self.counters(), self.acked);
        let (name, _, _) = [
            ("dropped", now.dropped, seen.dropped),
            ("scrubbed", now.scrubbed, seen.scrubbed),
            ("resync", now.resyncs, seen.resyncs),
            ("unreadable", now.unreadable, seen.unreadable),
            ("gap", now.gaps, seen.gaps),
            ("orphan", now.orphan_bodies, seen.orphan_bodies),
            ("slow", now.slow_first_byte, seen.slow_first_byte),
            ("refused", now.refused, seen.refused),
            ("failed", now.failed, seen.failed),
            // The register between the two, and last of the three so a real fault is the one the
            // triangle explains first. It is on the edge because a rising memory floor has to be
            // seen; it is not the red because a daemon holding memory is nobody's failed act.
            ("warning", now.warned, seen.warned),
        ]
        .into_iter()
        .find(|(_, n, s)| n > s)?;
        let named = match name {
            "failed" => self.fault_words(Class::Failure),
            "refused" => self.fault_words(Class::Refused),
            "warning" => self.fault_words(Class::Warned),
            _ => None,
        };
        Some(match named {
            Some(words) => format!("{name}: {words} · /status"),
            None => format!("{name} · /status"),
        })
    }

    /// The newest STANDING fault of one register, in plain words cut for the edge: the daemon's
    /// own sentence's first clause, its backticks gone. Never the internal code - the code is what
    /// `/notes` and `/status` list, and the edge is for a person. `None` with no fault standing.
    fn fault_words(&self, want: Class) -> Option<String> {
        let f = self
            .faults
            .iter()
            .rev()
            .find(|f| letibot_sessionlog::warning::class(&f.code) == want)?;
        plain_words(&f.detail, 56)
    }

    /// The codes behind a fault counter, newest first and deduped, read off the STANDING faults:
    /// a fault whose condition has ended is no longer a fact about now and is not named. This is the
    /// list `/notes` draws its rows from, so a named fault is one a reader can still find there.
    pub(crate) fn fault_codes(&self, want: Class) -> Vec<String> {
        use letibot_sessionlog::warning::class;
        let mut out: Vec<String> = Vec::new();
        for f in self.faults.iter().rev() {
            if class(&f.code) == want && !out.contains(&f.code) {
                out.push(f.code.clone());
            }
        }
        out
    }

    /// The counter one register moves. `Routine` has none: it is not a fault, so it is not counted.
    pub(crate) fn count_of(&self, want: Class) -> u64 {
        match want {
            Class::Failure => self.failed,
            Class::Refused => self.refused,
            Class::Warned => self.warned,
            Class::Routine => 0,
        }
    }

    /// A fault counter as `/status` shows it: the number the edge points at, and the codes behind
    /// it named. A bare `failed 1` makes the reader open `/notes` to learn what the head already
    /// knows; the codes are the words a session log is grepped with.
    pub(crate) fn fault_line(&self, want: Class) -> String {
        let n = self.count_of(want);
        let codes = self.fault_codes(want);
        // A zero with codes beside it would be a count and a list that disagree: the codes are the
        // counted faults', and a failure the daemon routes to the status line is counted nowhere.
        if n == 0 || codes.is_empty() {
            return n.to_string();
        }
        // Three names and then the count of the rest: the row is one line of a scrolling pane, and
        // a fault list past three is a session whose sentence is the wall, not this row.
        let (shown, rest) = (codes.len().min(3), codes.len().saturating_sub(3));
        format!(
            "{n} · {}{}",
            codes[..shown].join(", "),
            if rest > 0 {
                format!(", +{rest} more in /notes")
            } else {
                String::new()
            }
        )
    }

    /// This head's six disclosure counters, as one value - the shape the alarm and its
    /// acknowledgement both compare, so *"has anything moved"* has one definition.
    pub(crate) fn counters(&self) -> Counters {
        Counters {
            dropped: self.dropped,
            scrubbed: self.scrubbed,
            resyncs: self.resyncs,
            unreadable: self.unreadable,
            gaps: self.gaps,
            orphan_bodies: self.orphan_bodies,
            slow_first_byte: self.slow_first_byte,
            refused: self.refused,
            failed: self.failed,
            warned: self.warned,
        }
    }

    /// The reader has read the numbers, so stop pointing at them: called when `/status` opens, and only then.
    /// Nothing is reset, since the screen keeps showing the raw values and a counter that moves again starts the
    /// conversation over.
    pub(crate) fn acknowledge_counters(&mut self) {
        self.acked = self.counters();
    }

    /// Move the counter that belongs to an edge-bound code, or say this head has none: one place, so the `Warning`
    /// arm and the test that checks every `ALARM_ONLY` row read the same table. `false` is the case worth having,
    /// since a code with nowhere to go is then said rather than swallowed.
    pub(crate) fn count_edge_note(&mut self, code: &str) -> bool {
        match code {
            "model_slow_first_byte" => {
                self.slow_first_byte += 1;
                true
            }
            _ => false,
        }
    }

    /// Drop the transient notice, once the operator has had a frame to see it, and stop
    /// whatever clock it started.
    pub fn clear_notice(&mut self) {
        self.notice = None;
        self.notice_until = None;
    }

    /// File a fault: a failure, a warning or a refusal the daemon raised, kept while it still
    /// describes NOW. One standing row per code - a second saying of the same fault is the same
    /// condition, and the newest sentence is the one that is true now. Counted on the edge as
    /// `failed`/`warning`/`refused`, each in its own register.
    pub(crate) fn note_fault(&mut self, code: &str, detail: &str) {
        let class = letibot_sessionlog::warning::class(code);
        if class.is_routine() {
            return;
        }
        self.faults.retain(|f| f.code != code);
        self.faults.push(Fault {
            code: code.to_string(),
            detail: detail.to_string(),
        });
        match class {
            Class::Refused => self.refused += 1,
            Class::Warned => self.warned += 1,
            Class::Failure => self.failed += 1,
            Class::Routine => {}
        }
    }

    /// The condition behind a fault is over: the endpoint answered, or the daemon's own list no
    /// longer carries the notice. The alarm is a condition, not a scar - the row leaves the edge,
    /// the count gives it back, and `/notes` still holds the sentence as history.
    pub(crate) fn end_fault(&mut self, code: &str) {
        let Some(at) = self.faults.iter().position(|f| f.code == code) else {
            return;
        };
        let f = self.faults.remove(at);
        match letibot_sessionlog::warning::class(&f.code) {
            Class::Refused => self.refused = self.refused.saturating_sub(1),
            Class::Warned => self.warned = self.warned.saturating_sub(1),
            Class::Failure => self.failed = self.failed.saturating_sub(1),
            Class::Routine => {}
        }
        // An ack past the count is not a debt the edge collects later.
        self.acked.refused = self.acked.refused.min(self.refused);
        self.acked.warned = self.acked.warned.min(self.warned);
        self.acked.failed = self.acked.failed.min(self.failed);
    }

    /// A turn the model answered proves the model is answering: the endpoint's own faults are over.
    pub(crate) fn end_endpoint_faults(&mut self) {
        let over: Vec<String> = self
            .faults
            .iter()
            .filter(|f| {
                let code = letibot_sessionlog::warning::family(&f.code);
                code == "model_endpoint_retry"
                    || code == "endpoint_refused"
                    || code.starts_with("model_endpoint")
                    || code.starts_with("endpoint_")
            })
            .map(|f| f.code.clone())
            .collect();
        for code in over {
            self.end_fault(&code);
        }
    }

    /// A fresh snapshot is the daemon's own list of what still stands: a durable fault it no longer
    /// carries has ended - a seat that opens without the missing-token notice is carrying the token.
    pub(crate) fn end_faults_not_in(&mut self, warnings: &[letibot_sessionlog::view::Warned]) {
        let gone: Vec<String> = self
            .faults
            .iter()
            .filter(|f| {
                letibot_sessionlog::warning::is_durable(&f.code)
                    && !warnings.iter().any(|w| w.code == f.code)
            })
            .map(|f| f.code.clone())
            .collect();
        for code in gone {
            self.end_fault(&code);
        }
    }

    /// Take down the notes whose sentence has been on the screen long enough, on this head's clock. It returns
    /// whether anything went so the caller rebuilds once, since a note is a seam and the walk is incremental, and a
    /// timer may not write the retired key.
    pub(crate) fn fade_fleeting_notes(&mut self) -> bool {
        let before = self.notes.len();
        self.notes.retain(|(_, n)| !past_its_time(n, self.now_ms));
        before != self.notes.len()
    }
}

/// How a save treats the retired set, since one write cannot express both verbs: a dismissal asserts a key is
/// retired and a restore asserts it is not. A union cannot restore; a replacement can, but would discard keys
/// another head retired since this one loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetiredWrite {
    /// Add to the file's set. A dismissal is an assertion no other head's save may contradict.
    Union,
    /// Take this head's set as the whole truth. A restore is an assertion of removal.
    Replace,
}

/// One fault the daemon raised that still describes NOW: what it was, and the sentence it came in.
/// An alarm is a condition while it stands and leaves this list when the condition ends.
#[derive(Debug, Clone)]
pub(crate) struct Fault {
    pub(crate) code: String,
    pub(crate) detail: String,
}

/// The plain words a fault's sentence gives an edge: the first clause, its backticks gone, cut to
/// the room the border has. Never an internal code - the code is for `/notes` and `/status`.
pub(crate) fn plain_words(detail: &str, max: usize) -> Option<String> {
    let flat = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = [" (", ": ", "; ", " — "]
        .iter()
        .filter_map(|m| flat.find(m))
        .min()
        .unwrap_or(flat.len());
    let words = flat[..end]
        .trim_end_matches([',', '.', ':'])
        .replace('`', "");
    let words = words.trim();
    (!words.is_empty()).then(|| crate::ui::render::trim_to(words, max))
}

/// The disclosure counters as one comparable value: a struct rather than one argument each, because the alarm and
/// its acknowledgement have to agree about which numbers count, and a list spelled out at two call sites grows at
/// one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counters {
    pub(crate) dropped: u64,
    pub(crate) scrubbed: u64,
    pub(crate) resyncs: u64,
    pub(crate) unreadable: u64,
    pub(crate) gaps: u64,
    pub(crate) orphan_bodies: u64,
    pub(crate) slow_first_byte: u64,
    /// Refusals and failures the daemon raised while this head watched. Their sentences are in
    /// `/notes`; these are the number the EDGE points at, because a fault filed only in a list
    /// nobody opened is a fault nobody read.
    pub(crate) refused: u64,
    pub(crate) failed: u64,
    /// The register between them: `memory_creep`, the daemon measuring itself. Counted and drawn,
    /// because a floor that really rises has to be seen, and counted apart from `failed` because
    /// no act of anybody's failed.
    pub(crate) warned: u64,
}

impl Counters {
    /// Has any counter moved past what was acknowledged: per counter, so acknowledging is *I have seen two resyncs*
    /// and not *stop telling me about resyncs*. A counter that went backwards is not news, since an alarm that fired
    /// on a decrease would be a mark nobody could clear.
    pub(crate) fn exceeds(self, seen: Counters) -> bool {
        self.dropped > seen.dropped
            || self.scrubbed > seen.scrubbed
            || self.resyncs > seen.resyncs
            || self.unreadable > seen.unreadable
            || self.gaps > seen.gaps
            || self.orphan_bodies > seen.orphan_bodies
            || self.slow_first_byte > seen.slow_first_byte
            || self.refused > seen.refused
            || self.failed > seen.failed
            || self.warned > seen.warned
    }
}

/// Where a note sits, or whether it sits in the conversation at all. A warning is how a head shows a fact once, and
/// a head that has just attached has shown nothing, so replaying a snapshot's warnings drew a wall above a
/// conversation they did not precede. They are prior: the head was not there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Placed {
    /// At this many rows: the seam the walk puts it back into.
    Seam(usize),
    /// Before this window. Reachable - `/notes` lists it, `/status` counts it, and a
    /// reader who wants it is one verb away - and not drawn, because it is not news.
    Before,
    /// Beside the conversation, filed while this head watched and on purpose not a row: every
    /// warning's sentence goes here. Not drawn, like `Before`, and NOT prior - the 12-24 sweep
    /// found a question answered in the same head a minute earlier listed as `[before this
    /// window]`, because the two reasons for an absence shared one placement.
    Beside,
}

/// Something that happened between two transcript rows.
#[derive(Debug, Clone)]
pub(crate) enum Note {
    /// The post-flight assertions and the guards land here, and a guard
    /// nobody notices is a guard nobody wrote.
    Warned(Warned),
    /// A refusal nobody made: the harness itself could not read the call, so there is nothing for the person to
    /// answer, grant or lift, and the thing that has to change is the model's next attempt. Hence its own variant.
    NotRun(Warned),
    /// A settled decision renders as its outcome, not as an open prompt, and not as nothing either: a tool that was
    /// refused has to look refused. Boxed because a decision is the widest thing a note carries.
    Decided(Box<SettledDecision>),
    /// A question the person answered: a faint line and not a verdict. `Decided`'s four words are a permission's,
    /// and a question has no ladder, so none of them is true of it.
    Answered {
        /// The daemon's id for the ask, so a redelivery of the same answer is not a
        /// second row.
        req_id: String,
        summary: String,
        /// The person, as `kind identity`.
        by: String,
        /// What they said, rendered by the tool's own renderer.
        said: String,
    },
    /// A pane's ending, as a row that is still there a minute later. A notice lives for
    /// `NOTICE_MS`, so a program that died at once flashed and was gone.
    Pane {
        /// The line that was run, verb included - *what ended* is half the fact.
        line: String,
        /// The last rows the program left on the screen, in order and with the blank
        /// ones dropped. See [`TermPane::last_rows`] for why the screen and not the bytes,
        /// and why the tail.
        said: Vec<String>,
        /// The daemon's own sentence: the exit status, or the operator's act. Never
        /// guessed here - see [`ServerFrame::TermEnded`].
        reason: String,
        /// This head asked for the end and the person confirmed it: its own record that it sent
        /// [`Action::TermClose`], and not a reading of the reason's wording. `closed` and not `left`, since leaving
        /// is a detach now.
        closed: bool,
    },
    /// One model call being retried, as ONE row. The wire sends the row's whole value on every
    /// failed attempt, so a head that holds the row rewrites it - which is what makes five attempts
    /// one line rather than five, and what lets that line settle to how the call ended.
    Retrying(Retry),
    /// Where the record was folded: the rows ABOVE this seam are the transcript the fork replaced,
    /// kept on the screen as history because the summary carried none of them. A note and not a row:
    /// the conversation is one record, and a line the model was never sent is not one of its rows.
    Compacted {
        /// The transcript those rows belong to, which is also the one a page above them is asked of.
        parent: String,
        /// How many of them the head is holding above the seam.
        kept: usize,
    },
    /// Where Codex folded its own context: the model goes on from a summary, and no row moved.
    Folded(Warned),
    /// How a turn ended when the ending is news (failed, interrupted, cut short), kept as a row
    /// once the next turn replaces the pane that drew it.
    Ended {
        turn_id: String,
        state: letibot_sessionlog::view::TurnState,
    },
}

/// One series of retries, as the row that draws it. The values are the daemon's: the words of the
/// line, the attempts behind the popup, and the line the row settles to once the series stops.
#[derive(Debug, Clone)]
pub(crate) struct Retry {
    /// Which series this row is. A second outage is a second row, and a row that moved is not.
    pub(crate) series: u64,
    /// The endpoint being retried, as the daemon spells a host.
    pub(crate) host: String,
    /// How many attempts have failed so far.
    pub(crate) attempts: u32,
    /// The row's line while the ladder is still trying.
    pub(crate) said: String,
    /// Every failed attempt, oldest first: the popup's list.
    pub(crate) log: Vec<String>,
    /// The line the row settles to, `None` while the series is still going.
    pub(crate) ended: Option<String>,
    /// When this head filed the row: the clock a watermark compares, as every note has.
    pub(crate) ts: u64,
    /// When the row last moved: the failed attempt the status row's clock counts from.
    pub(crate) moved_ms: u64,
    /// When the daemon sends again, Unix ms, while it waits to.
    pub(crate) next_ms: Option<u64>,
}

impl Retry {
    /// The last attempt's reason, `503 server error`, off the newest `<clock> · <reason>` entry.
    pub(crate) fn reason(&self) -> &str {
        self.log
            .last()
            .and_then(|l| l.split_once(" · ").map(|(_, r)| r))
            .unwrap_or(&self.said)
    }

    /// The row's line as it stands: the ending once there is one, because a settled row that still
    /// said `retrying` would be a row about a call nothing is doing anything about.
    pub(crate) fn line(&self) -> &str {
        self.ended.as_deref().unwrap_or(&self.said)
    }

    /// Is the ladder still trying? A settled row is history and must not be rewritten by the next
    /// series, which is the whole difference between a value moving and a second outage.
    pub(crate) fn live(&self) -> bool {
        self.ended.is_none()
    }
}

/// The kind a retry row is filed under: one event, never a burst of itself, so a series counts its
/// own attempts inside its line rather than in a count of rows.
pub(crate) const MODEL_RETRY: &str = "model_retry";

impl Note {
    /// A settled decision, as the note it deserves. One function because the live arm and the snapshot arm both
    /// file this, and a snapshot that made a different note than the live path is the drift this closes.
    pub(crate) fn settled(d: SettledDecision) -> Note {
        if d.kind != "question" {
            return Note::Decided(Box::new(d));
        }
        // `kind identity`, or the kind alone: `gate:timeout` has an identity and a
        // bare `subagent` does not, and an empty quoted name is worse than no name.
        let by = if d.by.identity.is_empty() {
            d.by.kind.clone()
        } else {
            format!("{} {}", d.by.kind, d.by.identity)
        };
        Note::Answered {
            req_id: d.req_id,
            summary: d.summary,
            by,
            said: d.basis,
        }
    }
}

/// The kind of notice a note is, for the watermark: its warning code, or `None` for the disclosures that are not a
/// stream of the same thing happening again. `Warned` and `NotRun` are the two that arrive by the hundred and carry
/// a clock.
pub(crate) fn note_kind(n: &Note) -> Option<&str> {
    match n {
        // The FAMILY and not the code: a refusal's code carries its request id, which is the notice's identity, so
        // what kind of thing it is has to be read off the prefix.
        Note::Warned(w) | Note::NotRun(w) => Some(letibot_sessionlog::warning::family(&w.code)),
        // A series is a kind of its own, so `ctrl-n` retires a settled one and [`LIVE`] keeps it
        // out of a burst: its attempts are counted in its line, not in a count of rows.
        Note::Retrying(_) => Some(MODEL_RETRY),
        Note::Decided(_)
        | Note::Answered { .. }
        | Note::Pane { .. }
        | Note::Compacted { .. }
        | Note::Folded(_)
        | Note::Ended { .. } => None,
    }
}

/// When a note happened, by the session log's clock: the value a watermark compares. `0` is a note that happened on
/// the socket rather than on the log, and it is returned as itself, since two notes with no clock cannot be ordered.
pub(crate) fn note_stamp(n: &Note) -> Option<u64> {
    match n {
        Note::Warned(w) | Note::NotRun(w) => Some(w.ts),
        Note::Retrying(r) => Some(r.ts),
        _ => None,
    }
}

/// Has this reader read this note's kind past it? The watermark's whole question, as a free function so the drawing
/// walk, which holds the head's fields destructured, asks exactly what [`App::is_retired`] asks.
pub(crate) fn already_read(marks: &[(String, u64)], n: &Note) -> bool {
    read_against(marks, n, false)
}

/// Is this note at or before its kind's mark? The same question for the copies this head holds, and `<=` where
/// [`already_read`] is `<`: a note at the mark's own instant was on the screen when the mark was taken, so the copy
/// is read.
pub(crate) fn covered_by_mark(marks: &[(String, u64)], n: &Note) -> bool {
    read_against(marks, n, true)
}

fn read_against(marks: &[(String, u64)], n: &Note, inclusive: bool) -> bool {
    let (Some(kind), Some(ts)) = (note_kind(n), note_stamp(n)) else {
        return false;
    };
    if ts == 0 {
        return false;
    }
    marks
        .iter()
        .any(|(k, mark)| k == kind && if inclusive { ts <= *mark } else { ts < *mark })
}

/// What a note is called when a reader wants to retire it: one identity per disclosure, built from the note's own
/// facts and from nothing about where it is on the screen, so it survives a resync and a restart.
pub(crate) fn note_key(n: &Note) -> String {
    match n {
        Note::Warned(w) => format!("w|{}|{}|{:016x}", w.code, w.ts, fnv1a(&w.detail)),
        Note::NotRun(w) => format!("n|{}|{}|{:016x}", w.code, w.ts, fnv1a(&w.detail)),
        Note::Decided(d) => format!("d|{}", d.req_id),
        Note::Answered { req_id, .. } => format!("a|{req_id}"),
        Note::Pane {
            line, said, reason, ..
        } => format!("t|{line}|{reason}|{:016x}", fnv1a(&said.join("\n"))),
        // By the series and not by the text: the row's whole point is that the text moves while
        // the row stays, so a key built from it would be a hidden dismissal on every attempt.
        Note::Retrying(r) => format!("r|{}", r.series),
        // One fork is one seam, named by the transcript it left: two folds of one conversation are
        // two markers and as many as the history has boundaries.
        Note::Compacted { parent, .. } => format!("f|{parent}"),
        Note::Folded(w) => format!("c|{}", w.ts),
        Note::Ended { turn_id, .. } => format!("e|{turn_id}"),
    }
}

/// Is this announcement already one this head holds? One identity for a disclosure, and it is [`note_key`]'s rather
/// than a second rule, since the same announcement has to mean the same thing to the walk, the listing and the file.
/// The rows a kept turn ending or a Codex compaction is filed at: each one closes a run of hidden
/// rows, so a marker never counts work from both sides of the line.
pub(crate) fn ended_seams(notes: &[(Placed, Note)]) -> Vec<usize> {
    notes
        .iter()
        .filter_map(|(place, n)| match (place, n) {
            (Placed::Seam(at), Note::Ended { .. } | Note::Folded(_)) => Some(*at),
            _ => None,
        })
        .collect()
}

pub(crate) fn holds(notes: &[(Placed, Note)], n: &Note) -> bool {
    let k = note_key(n);
    notes.iter().any(|(_, o)| note_key(o) == k)
}

/// FNV-1a, 64-bit. Hand-rolled rather than `std`'s hasher, which is not stable across releases, and a key that
/// changed when the head was rebuilt would resurrect every note the person had retired.
pub(crate) fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// How long a status notice stays on the screen, in wall-clock milliseconds. 1600 is the number already in effect:
/// the old countdown was 60 frames, which was 1.6 s on a live head.
pub const NOTICE_MS: u64 = 1_600;

/// How long a fleeting note stays in the conversation: the codes in
/// [`letibot_sessionlog::warning::FLEETING`] are the rule about which ones and why. Thirty seconds, and the number is
/// the operator's.
pub const FLEETING_MS: u64 = 30_000;

/// Is this note past the time it is drawn for? The `FLEETING` codes only, and the class table is what keeps the set
/// honest: a `Failure` or a `Refused` is never here, so a fault can never be on a timer.
pub(crate) fn past_its_time(n: &Note, now_ms: u64) -> bool {
    let w = match n {
        Note::Warned(w) | Note::NotRun(w) => w,
        _ => return false,
    };
    letibot_sessionlog::warning::is_fleeting(&w.code) && now_ms >= w.ts.saturating_add(FLEETING_MS)
}

/// Is this note one the reader has retired? - [`App::is_retired`] as a free function, for the
/// walk, which holds the head's fields destructured.
pub(crate) fn note_retired(
    dismissed: &[String],
    quiet: &Quiet,
    marks: &[(String, u64)],
    n: &Note,
) -> bool {
    dismissed.contains(&note_key(n)) || muted(quiet, n) || already_read(marks, n)
}

/// Is this note's KIND one `[warnings] mute` names? The kind is what `ctrl-n` retires by - the
/// warning code, or `family`'s answer for one that carries an id - so a mute says it once per
/// kind instead of once per copy.
pub(crate) fn muted(quiet: &Quiet, n: &Note) -> bool {
    note_kind(n).is_some_and(|kind| quiet.muted.iter().any(|m| m == kind))
}
