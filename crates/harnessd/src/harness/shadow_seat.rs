//! The shadow's hooks into a session: the position its verdicts are stamped with, the turn_end
//! trigger, and what a verdict does once it arrives. The decisions are `crate::shadow::turn_end`'s.

use super::*;
use crate::shadow::{Job, runner::Mode, turn_end};

/// A registry item for the during job: its entry, content version and file, if it has one.
type Registered = (
    crate::shadow::during::Entry,
    String,
    Option<std::path::PathBuf>,
);

/// The prefix a told monitor finding's key carries in the store's `queue_told`: one table for the
/// whole box, so each key names the session it belongs to.
const MONITOR_TOLD: &str = "monitor:";

impl Harness {
    /// This session's shadow as the annotator of the cards relayed to it, when its permission job
    /// is on. Read through the cell, so a shadow opened later is the one asked.
    pub(crate) fn relay_annotator(
        &self,
    ) -> Option<Arc<dyn letibot_sessionlog::pending_asks::Annotator>> {
        if !self.cfg.shadow.is_on(Job::Permission) {
            return None;
        }
        let bell = self.session_registry.bell().clone();
        let id = self.cfg.session_id.clone();
        self.shadow_answering
            .set_wake(Arc::new(move || bell.ring_wake(&id)));
        Some(Arc::new(crate::shadow::permission::Relay {
            cell: self.shadow_cell.clone(),
            home: std::env::var_os("HOME").map(Into::into).unwrap_or_default(),
            answering: self.shadow_answering.clone(),
        }))
    }

    /// This session's shadow as the oracle of the reads relayed to it, when it is one.
    pub(crate) fn relay_oracle(&self) -> Option<Arc<dyn letibot_tools::Adjudicator>> {
        self.shadow_adjudicator()
    }

    /// The shadow as an adjudicator, when a stage is promoted for this session: `None` is a session
    /// the shadow only observes, and every card is the person's.
    pub(crate) fn shadow_adjudicator(&self) -> Option<Arc<dyn letibot_tools::Adjudicator>> {
        if !crate::shadow::is_oracle(&self.cfg) {
            return None;
        }
        Some(Arc::new(crate::shadow::oracle::ShadowAdjudicator::new(
            self.shadow_cell.clone(),
            self.shadow_answering.clone(),
            self.cfg.shadow.stages().collect(),
            std::env::var_os("HOME").map(Into::into).unwrap_or_default(),
            self.cfg.workspace.clone(),
            self.cfg.store_at().is_some(),
            self.granted_roots(),
        )))
    }

    /// The roots this session's view holds beyond its workspace, read at each ask: the granted
    /// folder is a workspace to the shadow's stages, and a revoked one stops counting at once.
    pub(crate) fn granted_roots(&self) -> letibot_tools::view::GrantedRoots {
        let backend = self.runtime.backend.clone();
        letibot_tools::view::GrantedRoots::live(move || {
            backend
                .boundary()
                .map(|b| b.view.granted())
                .unwrap_or_default()
        })
    }

    /// The rows the shadow owes this session: it stopped answering and somebody has to arm it
    /// again. An ordinary allow is not one of these - it is machinery, and no longer a card.
    fn shadow_breaker_rows(&mut self) {
        let mut rows: Vec<TranscriptItem> = self
            .shadow_answering
            .take_rows()
            .into_iter()
            .map(|(title, body)| TranscriptItem::Offer {
                kind: letibot_transcript::OfferKind::Shadow,
                body: format!("{title}\n\n{body}"),
                title,
            })
            .collect();
        if !rows.is_empty()
            && let Err(e) = self.append_offer_rows(&mut rows)
        {
            self.warn(
                "offer_rows_not_stored",
                format!(
                    "the shadow's breaker row was appended but the store refused it: {e}. It \
                     stays in the session's ledger; the next store write carries it."
                ),
            );
        }
    }

    /// `/shadow`: the reads the shadow answered and its breaker. `/shadow revoke [N]` revokes
    /// grant N (the newest when left out) through the same path as `/permissions revoke`.
    pub(crate) fn shadow_verb(
        &mut self,
        store: Option<&letibot_tokencore::store::Store>,
        set: &letibot_sessionlog::pending_asks::PendingAsks,
        revoke: Option<Option<usize>>,
    ) -> crate::slash::SlashReply {
        let Some(store) = store else {
            return crate::slash::SlashReply::refused(vec![
                "no store, so the shadow keeps no grant and answers none".into(),
            ]);
        };
        let state = |a: &crate::shadow::permission::Answering| {
            format!(
                "answer_reads: {} · {} of {} disagreements",
                match (a.is_on(), a.tripped(), a.unreadable()) {
                    (true, _, _) => "on".to_string(),
                    (false, _, Some(e)) => {
                        format!("the breaker store could not be read: {e}")
                    }
                    (false, true, None) => "tripped, /shadow arm re-arms".to_string(),
                    (false, false, None) => "off".to_string(),
                },
                a.disagreements(),
                crate::shadow::permission::BREAKER_AT
            )
        };
        let listing = revoke.is_none();
        let mut reply = crate::grants::shadow(store, Some(set), revoke);
        if listing {
            reply.lines.insert(0, state(&self.shadow_answering));
        } else if reply.ok {
            reply.lines.push(state(&self.shadow_answering));
        }
        self.shadow_breaker_rows();
        reply
    }

    /// `/shadow arm`: the operator's re-arm of a tripped breaker, said in the main session.
    pub(crate) fn shadow_arm(&mut self) -> crate::slash::SlashReply {
        let reply = match self.shadow_answering.arm() {
            Ok(line) => crate::slash::SlashReply::listing(vec![line]),
            Err(e) => crate::slash::SlashReply::refused(vec![e]),
        };
        self.shadow_breaker_rows();
        self.publish_shadow();
        reply
    }

    /// Open the shadow once the session is stored, and move its position to the rows that count:
    /// an operator message, an agent's line or an answer. Harness notices and display rows do not.
    pub(crate) fn tend_shadow(&mut self) {
        if matches!(self.shadow, crate::shadow::Slot::NotYet) {
            let bell = self.session_registry.bell().clone();
            let id = self.cfg.session_id.clone();
            let wake: crate::shadow::Wake = Arc::new(move || bell.ring_wake(&id));
            self.shadow = crate::shadow::open_for(&self.cfg, &self.model_name(), wake);
            if let crate::shadow::Slot::On {
                shadow, recorder, ..
            } = &self.shadow
            {
                *self.shadow_cell.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((shadow.clone(), recorder.clone()));
            }
        }
        self.publish_shadow();
        let Some(s) = self.shadow.get() else {
            return;
        };
        let (from, mut n) = self.shadow_counted;
        let items = &self.session.items;
        for i in items.iter().skip(from) {
            if crate::shadow::words::moves_position(i) {
                n += 1;
            }
        }
        self.shadow_counted = (items.len(), n);
        s.advance(n);
        // A persistent shadow is fed every new row once, with its author. A watched transcript
        // that shrank (compacted) is fed from where it now ends.
        if s.persistent() {
            let from = self.shadow_fed.min(items.len());
            s.feed(crate::shadow::feed::rows_of(items, from));
            self.shadow_fed = items.len();
        }
    }

    /// The shadow as the operator sees it: on the watched session's bar and on the shadow's own
    /// row. Republished at each tend, which is every point a verdict can be acted on.
    pub(crate) fn publish_shadow(&self) {
        // A job that stopped answering says it once here, and once when it answers again: the
        // shadow's own record is a log nobody reads while it is silent, and silence from a shadow
        // reads as "checked, and fine".
        if let Some(s) = self.shadow.get() {
            for (code, line) in s.take_notices() {
                self.warn(code, line);
            }
        }
        let brief = self.shadow.get().map(|s| {
            let states = s.states();
            letibot_sessionlog::ShadowBrief {
                session_id: crate::shadow::session_id(&self.cfg.session_id),
                jobs: states
                    .iter()
                    .map(|(j, st)| format!("{} {}", j.as_str(), st.mode.as_str()))
                    .collect(),
                model: states
                    .first()
                    .and_then(|(j, _)| s.label(*j))
                    .unwrap_or_default(),
                tripped: states.iter().any(|(_, st)| st.mode == Mode::Paused)
                    || self.shadow_answering.tripped(),
                last_verdict: s.last_verdict(),
                // Why it is not armed, so the row a person reads says the count, the remedy and the
                // last disagreement - or the store's fault, which is not a trip at all.
                disagreements: self.shadow_answering.disagreements(),
                why: self.shadow_answering.why(),
                unreadable: self.shadow_answering.unreadable(),
            }
        });
        self.session_registry
            .set_shadow(&self.cfg.session_id, brief);
    }

    /// At a round boundary: queue the during check when the subject changed or enough calls ran.
    /// Nothing here waits; the verdict's skill pick is read at a later round.
    pub(crate) fn shadow_during_round(&mut self) {
        if !self.shadow.get().is_some_and(|s| s.is_on(Job::During)) {
            return;
        }
        let todos = self.todos.snapshot();
        let (entries, written) = self.shadow_registry();
        let versions = entries
            .iter()
            .map(|(e, v, _)| (e.name.clone(), v.clone()))
            .collect();
        let changed = self.shadow_during.registry(versions);
        // An item this session wrote is never offered back to it, so its change is no news either.
        let fresh: std::collections::BTreeSet<String> = changed
            .names()
            .into_iter()
            .filter(|n| !written.contains(n))
            .collect();
        if !changed.is_empty()
            && let Some((_, rec, _)) = self.shadow.parts()
        {
            rec.row(&changed.row(), "");
        }
        let due = self.shadow_during.due(&self.session.items, &todos);
        let why = match (due, fresh.is_empty()) {
            (Some(why), _) => why,
            (None, false) => changed.row(),
            (None, true) => return,
        };
        let entries: Vec<crate::shadow::during::Entry> = entries
            .into_iter()
            .filter(|(e, _, _)| !written.contains(&e.name))
            .map(|(e, _, _)| e)
            .collect();
        self.submit_during(why, entries, fresh, &todos);
    }

    /// Every skill and project note, with its content version and the set this session wrote.
    fn shadow_registry(&self) -> (Vec<Registered>, std::collections::BTreeSet<String>) {
        let wrote: Vec<std::path::PathBuf> = self
            .session
            .items
            .iter()
            .filter_map(|i| match i {
                TranscriptItem::Assistant { tool_calls, .. } => Some(tool_calls),
                _ => None,
            })
            .flatten()
            .filter_map(crate::notes_offer::written_of)
            .collect();
        let wrote_under = |dir: &std::path::Path| {
            wrote.iter().any(|w| match w.is_absolute() {
                true => w.starts_with(dir),
                false => w
                    .parent()
                    .is_some_and(|p| !p.as_os_str().is_empty() && dir.ends_with(p)),
            })
        };
        let mut out = Vec::new();
        let mut written = std::collections::BTreeSet::new();
        for s in self.skills.model_skills() {
            let dir = s
                .path
                .as_deref()
                .and_then(std::path::Path::parent)
                .map(|d| d.to_path_buf());
            if dir.as_deref().is_some_and(wrote_under) {
                written.insert(s.name.clone());
            }
            let v = crate::skills_offer::version_of(&s);
            out.push((
                crate::shadow::during::Entry {
                    about: crate::shadow::during::about_skill(&s),
                    name: s.name,
                },
                v,
                dir,
            ));
        }
        if let Ok(dir) = std::fs::read_dir(self.cfg.project_notes()) {
            for e in dir.flatten() {
                let file = e.file_name().to_string_lossy().into_owned();
                if !file.ends_with(".md") {
                    continue;
                }
                let text = std::fs::read_to_string(e.path()).unwrap_or_default();
                let name = format!("note:{file}");
                if wrote
                    .iter()
                    .any(|w| w.file_name() == Some(e.file_name().as_os_str()))
                {
                    written.insert(name.clone());
                }
                let about = text
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("")
                    .to_string();
                out.push((
                    crate::shadow::during::Entry { name, about },
                    crate::offer_evidence::version(&text),
                    Some(e.path()),
                ));
            }
        }
        (out, written)
    }

    /// Queue one during check. `fresh` registry items go on the shortlist whatever the lexical cut
    /// says: a new or edited item is checked once against the running session.
    fn submit_during(
        &mut self,
        why: String,
        entries: Vec<crate::shadow::during::Entry>,
        fresh: std::collections::BTreeSet<String>,
        todos: &[letibot_tokencore::store::TodoItem],
    ) {
        let loaded: std::collections::BTreeSet<String> = self
            .session
            .items
            .iter()
            .filter_map(|i| match i {
                TranscriptItem::Assistant { tool_calls, .. } => Some(tool_calls),
                _ => None,
            })
            .flatten()
            .filter_map(crate::skills_offer::loaded_of)
            .collect();
        let window: String = self
            .session
            .items
            .iter()
            .rev()
            .take(12)
            .map(letibot_sessionlog::view::body_of)
            .collect::<Vec<_>>()
            .join("\n");
        // The pre-filter is the similarity offers' own score, embedding plus lexical, over the
        // subject they read; the shadow picks from what it leaves.
        let subject = crate::skills_offer::subject(&self.session.items, todos);
        let ranked = self.skills.ranked_with(
            &subject,
            crate::shadow::during::SHORTLIST,
            self.cfg.tier().as_ref(),
        );
        let mut short =
            crate::shadow::during::shortlist_ranked(&ranked, &entries, &window, &loaded);
        for e in entries.iter().filter(|e| fresh.contains(&e.name)) {
            if !short.iter().any(|s| s.name == e.name) {
                short.push(e.clone());
            }
        }
        let mut shown = crate::shadow::during::shown(&self.session.items, todos, &short, &loaded);
        shown.data = format!("triggered by: {why}\n\n{}", shown.data);
        let q = crate::shadow::during::question(&why, todos, &short, &loaded);
        self.tend_shadow();
        if let Some(s) = self.shadow.get() {
            s.submit_asking(Job::During, shown, q);
        }
    }

    /// Whether the turn_end job takes this turn end: on, and not paused by its breaker. A paused
    /// job leaves the regex nudge to act at once, as it does with no shadow.
    pub(crate) fn shadow_takes_turn_end(&self) -> bool {
        self.shadow.get().is_some_and(|s| {
            s.states()
                .iter()
                .any(|(j, st)| *j == Job::TurnEnd && st.mode != Mode::Paused)
        })
    }

    /// Queue the turn_end check for the turn that just ended with `reply`.
    pub(crate) fn submit_turn_end(&mut self, reply: &str) {
        self.tend_shadow();
        let todos = self.todos.snapshot();
        let mut blocked = Vec::new();
        if reply.trim_end().ends_with('?') {
            blocked.push("the answer ends in a question to the operator".to_string());
        }
        if !letibot_tokencore::store::operator_asks(&todos).is_empty() {
            blocked.push("a todo row is waiting on the operator".to_string());
        }
        let words = crate::shadow::words::recent(&self.session.items);
        let mut shown = turn_end::shown(&words, reply, &todos, &blocked);
        // The answer's own row, so a note quoting the model names where it said it.
        let at = self
            .session
            .items
            .iter()
            .rposition(|i| matches!(i, TranscriptItem::Assistant { .. }));
        for s in shown.spans.iter_mut() {
            if s.author == crate::shadow::words::Author::Assistant {
                s.row = at;
            }
        }
        let from = turn_end::turn_start(&self.session.items);
        let mut q = turn_end::question(from, &todos, &blocked);
        // What the turn did, read once and handed to both halves: the request's own facts for a
        // persistent conversation, the shown data for a stateless call. The findings a rule proves
        // are kept either way, because they stand whether or not the model answers at all.
        let reached = self.session.items.len();
        let turn = self.cfg.shadow.turn_monitor().map(|cap| {
            crate::shadow::overreach::read(
                &self.session.items,
                from.unwrap_or(reached),
                &self.cfg.workspace,
                cap,
            )
        });
        if let Some(t) = &turn {
            crate::shadow::overreach::push(&mut shown, t);
            q.facts.push('\n');
            q.facts.push_str(&crate::shadow::overreach::facts(t));
        }
        let position = self.shadow.get().map_or(0, |s| s.position());
        self.turn_monitors.push(crate::shadow::overreach::Monitor {
            position,
            reply: reply.to_string(),
            found: turn.map(|t| t.found).unwrap_or_default(),
        });
        if let Some(s) = self.shadow.get() {
            s.submit_asking(Job::TurnEnd, shown, q);
        }
    }

    /// Append one row the harness found, with no turn: the monitor's finding is told, never put to
    /// anybody, so it lands in the transcript and the store and the model meets it in its context.
    fn append_notice_row(&mut self, text: &str) -> Result<(), HarnessError> {
        let item = TranscriptItem::Notice {
            kind: letibot_transcript::NoticeKind::Monitor,
            text: text.to_string(),
            facts: None,
        };
        let mut sink = CapturingSink::new(self.hub.clone());
        self.session
            .append_items(&self.engine, std::slice::from_ref(&item), &mut sink)?;
        self.reconcile(&mut sink, std::slice::from_ref(&item));
        self.persist()
    }

    /// The one row for the findings nobody has been told yet, and no row at all when every one of
    /// them is about an action this session already met. The monitor re-reads every row since the
    /// last operator prompt at each turn end, so a turn that did nothing finds the same action
    /// again: told once, it is not told again at a later turn end or at a turn a restart wakes.
    fn file_monitor_findings(
        &mut self,
        found: &[crate::shadow::overreach::Finding],
        recorder: &dyn crate::shadow::record::Recorder,
    ) {
        let fresh: Vec<crate::shadow::overreach::Finding> = found
            .iter()
            .filter(|f| !self.finding_told(&f.key()))
            .cloned()
            .collect();
        let Some((row, keys)) = crate::shadow::overreach::row_of(&fresh) else {
            return;
        };
        let TranscriptItem::Notice { text, .. } = &row else {
            return;
        };
        let text = text.clone();
        recorder.row("turn_end · monitor · a finding", &text);
        if let Err(e) = self.append_notice_row(&text) {
            // Nobody was told, so nothing is recorded as told: the next turn end finds it fresh.
            self.warn(
                "monitor_row_not_stored",
                format!(
                    "the monitor's finding was found but the store refused the row: {e}. \
                     It stays in the session's ledger; the next store write carries it."
                ),
            );
            return;
        }
        for key in keys {
            self.note_finding_told(&key);
        }
    }

    /// Whether this finding's action has been told already: in this harness's own record, or in the
    /// store - which is what carries the answer across a restart.
    fn finding_told(&self, key: &str) -> bool {
        if self.monitor_told.contains(key) {
            return true;
        }
        let Some(store) = &self.store else {
            return false;
        };
        store
            .told(&format!("{MONITOR_TOLD}{}:{key}", self.cfg.session_id))
            .ok()
            .flatten()
            .is_some()
    }

    /// Record a finding as told, in the store first: a restart that re-reads the same rows must not
    /// re-arm what the session has already read.
    fn note_finding_told(&mut self, key: &str) {
        self.monitor_told.insert(key.to_string());
        let store = match &self.store {
            Some(store) => store,
            None => return,
        };
        let _ = store.tell_once(
            &format!("{MONITOR_TOLD}{}:{key}", self.cfg.session_id),
            letibot_sessionlog::event::now_ms(),
        );
    }

    /// The verdicts that arrived since the last wake, acted on: the notices a wake says, and the
    /// display rows (a proposed note) appended now.
    pub(crate) fn shadow_notices(&mut self) -> Vec<String> {
        self.shadow_breaker_rows();
        let Some((events, recorder, shadow_id)) = self.shadow.parts() else {
            return Vec::new();
        };
        // The position as the rows stand now, so a fallback about an older turn is seen as one.
        self.tend_shadow();
        let now = self.shadow.get().map_or(0, |s| s.position());
        let mut notices = Vec::new();
        let mut rows = Vec::new();
        let events: Vec<crate::shadow::Event> = {
            let mut q = events.lock().unwrap_or_else(|e| e.into_inner());
            let (mine, rest): (std::collections::VecDeque<_>, _) = std::mem::take(&mut *q)
                .into_iter()
                .partition(|e| e.job == Job::TurnEnd);
            *q = rest;
            mine.into()
        };
        for e in events {
            let held = self.shadow_held.take();
            let monitor = self.turn_monitors.take_at(e.position);
            let reminded = turn_end::reminded_since_operator(&self.session.items);
            let moved = now > e.position;
            let (act, said) =
                turn_end::decide(&e.outcome, held.as_deref(), reminded, moved, &shadow_id);
            if let Some(said) = said {
                recorder.row(&said, "");
            }
            match act {
                turn_end::Act::Remind(t) | turn_end::Act::Regex(t) => notices.push(t),
                turn_end::Act::Nothing => {}
            }
            // What the turn did beyond the ask: the rule's findings, which stand whatever the model
            // answered, and then the model's. One row, and no turn: a finding is told, not put to
            // anybody - the operator reads it in the head and the model meets it in its context.
            if self.cfg.shadow.turn_monitor().is_some() {
                let mut found = monitor
                    .as_ref()
                    .map(|m| m.found.clone())
                    .unwrap_or_default();
                if let crate::shadow::runner::Outcome::Verdict(
                    crate::shadow::verdict::Verdict::TurnEnd { overreach, .. },
                ) = &e.outcome
                {
                    found.extend(overreach.iter().cloned());
                }
                self.file_monitor_findings(&found, recorder.as_ref());
            }
            if let crate::shadow::runner::Outcome::Verdict(
                crate::shadow::verdict::Verdict::TurnEnd {
                    note: Some(quote), ..
                },
            ) = &e.outcome
            {
                // A note that only says again what the answer said is a card the operator has
                // already read: dropped, and said so in the shadow's own record.
                if monitor
                    .as_ref()
                    .is_some_and(|m| crate::shadow::overreach::restates(&quote.text, &m.reply))
                {
                    recorder.row(
                        "turn_end · note dropped",
                        "the proposed note restates the assistant's last answer, so nothing is \
                         offered: a card for words the operator has just read is noise.",
                    );
                } else {
                    let at = quote.row.and_then(|r| self.row_clock(r));
                    let mut row = turn_end::note_row(quote, at.as_deref(), &shadow_id);
                    if let TranscriptItem::Offer { body, .. } = &mut row {
                        let n = self.session.items.len() + rows.len();
                        body.push_str(&format!("\n\n{}", crate::note_accept::hint(n)));
                    }
                    rows.push(row);
                }
            }
        }
        if !rows.is_empty()
            && let Err(e) = self.append_offer_rows(&mut rows)
        {
            self.warn(
                "offer_rows_not_stored",
                format!(
                    "the shadow's verdict rows were appended but the store refused them: {e}. \
                     They stay in the session's ledger; the next store write carries them."
                ),
            );
        }
        self.publish_shadow();
        notices
    }

    /// Who decides this round's skill offers. `None` is similarity, as with no shadow: the during
    /// job is off or paused. `Some((picks, shadow id))` is the shadow's verified picks since the last
    /// round, empty for no offer; each pick acted on or dropped is a row in the shadow session.
    pub(crate) fn shadow_skill_picks(
        &mut self,
    ) -> Option<(Vec<crate::shadow::verdict::Pick>, String)> {
        let s = self.shadow.get()?;
        let during = s.states().into_iter().find(|(j, _)| *j == Job::During)?.1;
        if during.mode == Mode::Paused {
            return None;
        }
        let (events, recorder, shadow_id) = self.shadow.parts()?;
        let mine: Vec<crate::shadow::Event> = {
            let mut q = events.lock().unwrap_or_else(|e| e.into_inner());
            let (mine, rest): (std::collections::VecDeque<_>, _) = std::mem::take(&mut *q)
                .into_iter()
                .partition(|e| e.job == Job::During);
            *q = rest;
            mine.into()
        };
        let mut picks = Vec::new();
        for e in mine {
            let stale = crate::shadow::during::operator_since(&self.session.items, e.position);
            match crate::shadow::during::skill_picks(&e.outcome, stale) {
                Ok(p) => {
                    let names: Vec<&str> = p.iter().map(|p| p.name.as_str()).collect();
                    recorder.row(
                        &format!("during · offer · {} · at #{}", names.join(", "), e.position),
                        "the pick acts: offered in the watched session's next request",
                    );
                    picks = p;
                }
                Err(why) if why != "no skill picked" && why != "no verdict" => {
                    recorder.row(&format!("during · no offer · at #{}", e.position), &why)
                }
                Err(_) => {}
            }
        }
        Some((picks, shadow_id))
    }

    /// The shadow's last turn_end verdict about the final answer, for the restart check: `Some(word,
    /// promise)` when it judged this answer, `None` when it has said nothing about it.
    pub(crate) fn shadow_on_the_last_answer(&self) -> Option<(String, Option<String>)> {
        if !self.cfg.shadow.is_on(Job::TurnEnd) {
            return None;
        }
        let at = self
            .session
            .items
            .iter()
            .filter(|i| crate::shadow::words::moves_position(i))
            .count() as u64;
        let store = self.cfg.store_at()?.open_existing().ok()?;
        let (position, word, promise) =
            crate::shadow::record::last_turn_end(&store, &self.cfg.session_id)?;
        (position == at).then_some((word, promise))
    }

    /// A transcript row's clock time, `HH:MM` UTC, from the store.
    fn row_clock(&self, row: usize) -> Option<String> {
        let store = self.cfg.store_at()?.open_existing().ok()?;
        let ms = store
            .item_created_at(&self.session.transcript_id, row as u64)
            .ok()??;
        let secs = (ms / 1000).rem_euclid(86_400);
        Some(format!("{:02}:{:02} UTC", secs / 3600, (secs / 60) % 60))
    }
}
