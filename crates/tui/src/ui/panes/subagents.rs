//! The subagents pane: the tree of children this session spawned, and a child's output.

use crate::app::*;
use crate::ui::render::text_rows;
use crate::ui::*;
use letibot_sessionlog::event::{Envelope, SessionEvent};
use letibot_sessionlog::view::SnapshotItem;
use letibot_transcript::TranscriptItem;
use letibot_ui::text::without_control_lines;
use rano::agent::pane::PaneLines;
use rano::agent::subagents::{SubagentOutput, SubagentRow, SubagentsPane};
use rano::render::{Line, Span};
use rano::style::Role;

/// The columns rano indents a row's detail under its child by (`detail_column` in its own pane).
/// The sentence a hold adds under a row is a detail, and an indented one.
const DETAIL_COLUMN: usize = 7;

/// A held child's sentence, as one faint row under its detail: the words the daemon published,
/// and nothing this head can say better - an unknown state cannot be drawn by rano's own row.
fn held_line(said: &str) -> Line {
    Line::new(vec![Span::role(
        format!("{}{said}", " ".repeat(DETAIL_COLUMN)),
        Role::Faint,
    )])
}

/// The mark a child waiting for a `[subagents]` place is drawn by: the pane's pending register and not
/// a colour of this head's own - a parked child is work in progress that has not started, which is
/// what [`crate::ui::severity`] answers for `Pending`. Rano's row table knows `opening`, `running`,
/// `done` and `failed`, and every other word draws `[?]`, the mark for a daemon that said nothing.
pub(crate) const QUEUED_MARK: &str = "[ ]";

/// What a queued child's detail line says in place of rano's `waiting`.
pub(crate) const QUEUED_WORDS: &str = "queued, not started";

/// What a STOPPING child's detail line says, under a row rano can only draw as `waiting`: the state
/// word rano's table has no mark for, spelled where a person reads it.
pub(crate) const STOPPING_WORDS: &str =
    "stopping — `job_kill` reached it; nothing it is doing now is the work";

impl App {
    /// The subagent tree: the children this session spawned, drawn from [`App::subagent_stops`] -
    /// the list the arrows, Enter and `p` read - so the drawn mark and the key that acts cannot
    /// disagree; `&mut self` records those rows, which is what the arrows scroll to.
    pub(crate) fn subagents_lines(&mut self, w: usize) -> Vec<String> {
        let pane = self.subagents_view();
        let stops = pane.stops();
        let hint = pane.hint_text();
        // rano's own hint row is a second copy of the keys the hint bar already names, in other
        // words: the bar is the one hint line the pane has.
        let content = crate::ui::panes::without_hint(pane.content(w), hint);
        let content = self.with_queued_marks(content, &stops);
        let content = self.with_progress_marks(content, &stops);
        let content = self.with_held_rows(content, &stops);
        self.subagents_stop_rows = content.stop_rows;
        text_rows(&content.lines, self.cfg.palette())
    }

    /// A queued child's row, drawn with this head's own mark. The state word rano is handed for a
    /// parked child is `running` - the only word its table keeps out of the `finished` group - so the
    /// mark rano draws is the running one, and the child has not started. Its sentence under the row
    /// says what it waits for, and the mark says which of the two it is.
    fn with_queued_marks(&self, mut content: PaneLines, stops: &[SubStop]) -> PaneLines {
        let role = crate::ui::severity::role(Some(letibot_sessionlog::pane::Role::Pending));
        for (k, stop) in stops.iter().enumerate() {
            let SubStop::Agent(i) = stop else { continue };
            if !self.subagents.get(*i).is_some_and(SubagentState::is_queued) {
                continue;
            }
            let Some(line) = content
                .stop_rows
                .get(k)
                .and_then(|r| content.lines.get_mut(*r))
            else {
                continue;
            };
            // The running mark is the bracketed span, not the row's first: a lead span may precede it.
            let at = line
                .spans
                .iter()
                .position(|s| s.content == "[~]")
                .unwrap_or(0);
            if let Some(mark) = line.spans.get_mut(at) {
                *mark = Span::role(QUEUED_MARK, role);
            }
            // rano's word for a running child with no turn is `waiting`, which reads as started.
            let detail = content.stop_rows[k] + 1;
            if let Some(line) = content.lines.get_mut(detail) {
                for span in &mut line.spans {
                    if let Some(head) = span.content.strip_suffix(" · waiting") {
                        span.content = format!("{head} · {QUEUED_WORDS}");
                    }
                }
            }
        }
        content
    }

    /// A running child's mark is green: running is progress, and yellow is spent on the live states that
    /// are not - a child parked on the cap ([`App::with_queued_marks`]) and a child winding down after
    /// `job_kill` - as the count on the composer's top edge spends it ([`App::box_top`]).
    fn with_progress_marks(&self, mut content: PaneLines, stops: &[SubStop]) -> PaneLines {
        let role = crate::ui::severity::role(Some(letibot_sessionlog::pane::Role::Success));
        let pending = crate::ui::severity::role(Some(letibot_sessionlog::pane::Role::Pending));
        for (k, stop) in stops.iter().enumerate() {
            let SubStop::Agent(i) = stop else { continue };
            let Some(s) = self.subagents.get(*i) else {
                continue;
            };
            if s.is_finished() || s.is_queued() {
                continue;
            }
            let Some(line) = content
                .stop_rows
                .get(k)
                .and_then(|r| content.lines.get_mut(*r))
            else {
                continue;
            };
            // A child that was told to stop is not making progress, so its mark is not the green one.
            let role = if s.is_stopping() { pending } else { role };
            if let Some(mark) = line.spans.iter_mut().find(|s| s.content == "[~]") {
                *mark = Span::role("[~]", role);
            }
        }
        content
    }

    /// The pane's rows with one more under every child that has something of its own to say: a child
    /// held for its jobs, a child waiting for a place, and a child winding down after `job_kill`. The
    /// state word rano draws is `waiting`, which names the state and not the work, so the daemon's own
    /// sentence - which names each job, or the cap that parked it - is drawn under it.
    fn with_held_rows(&self, content: PaneLines, stops: &[SubStop]) -> PaneLines {
        // Where each child's sentence goes: rano draws a child on one row and one detail line under
        // it, and the clamp is for a pane that drew fewer rows than its stops claim.
        let mut at: Vec<(usize, String)> = Vec::new();
        for (k, stop) in stops.iter().enumerate() {
            let SubStop::Agent(i) = stop else { continue };
            let Some(said) = self.subagents.get(*i).and_then(|s| {
                s.held_for()
                    .or_else(|| s.queued_for())
                    .or_else(|| s.is_stopping().then_some(STOPPING_WORDS))
            }) else {
                continue;
            };
            if let Some(row) = content.stop_rows.get(k) {
                at.push(((row + 2).min(content.lines.len()), said.to_string()));
            }
        }
        if at.is_empty() {
            return content;
        }
        // A stop's row is its record and the head's clicks read it, so it moves with the line it
        // names - `shifts[i]` is how many lines were inserted before the original line `i`.
        let mut shifts: Vec<usize> = Vec::with_capacity(content.lines.len() + 1);
        let mut lines: Vec<Line> = Vec::with_capacity(content.lines.len() + at.len());
        let mut added = 0;
        let mut next = 0;
        for (i, line) in content.lines.iter().enumerate() {
            while next < at.len() && at[next].0 == i {
                lines.push(held_line(&at[next].1));
                added += 1;
                next += 1;
            }
            shifts.push(added);
            lines.push(line.clone());
        }
        shifts.push(added);
        let stop_rows = content
            .stop_rows
            .iter()
            .map(|r| r + shifts[(*r).min(shifts.len() - 1)])
            .collect();
        PaneLines { lines, stop_rows }
    }

    /// The model answering a child and the size of its context, when the daemon's list says one.
    fn model_and_tokens(&self, s: &SubagentState) -> String {
        let model = letibot_sessionlog::protocol::model_shown(&s.model);
        let tokens = self
            .sessions
            .iter()
            .find(|b| b.session_id == s.session_id)
            .and_then(|b| b.context_tokens);
        match tokens {
            Some(n) if !model.is_empty() => {
                format!(
                    "{model} · {} tokens",
                    crate::ui::transcript::notice_card::tokens(n)
                )
            }
            _ => model,
        }
    }

    /// `del` on a child's row: the daemon stops that child and no other.
    pub(crate) fn stop_selected_subagent(&mut self) -> Option<Action> {
        let stops = self.subagent_stops();
        let at = self.subagents_sel.min(stops.len().saturating_sub(1));
        let SubStop::Agent(i) = *stops.get(at)? else {
            return None;
        };
        let row = self.subagents.get(i)?;
        let (id, name, over) = (row.session_id.clone(), row.name(), row.is_finished());
        if over {
            self.say(&format!("{name} is not running"));
            return None;
        }
        self.say(&format!("stopping {name}"));
        Some(Action::Slash {
            line: format!("job kill {id}"),
        })
    }

    /// The subagents pane's facts, in rano's words: each child's state and what it was
    /// asked ([`subagent_asked`], the words the folded notice uses too), its short id, role,
    /// model and answer, the fold of the finished ones, and the cursor.
    pub(crate) fn subagents_view(&self) -> SubagentsPane {
        SubagentsPane {
            agents: self
                .subagents
                .iter()
                .map(|s| SubagentRow {
                    // A held child is drawn by rano as `running` with no turn generating, since
                    // rano groups an unknown state word with the finished; what it is held FOR is
                    // the line under the row. A child parked by the `[subagents]` cap gets
                    // [`QUEUED_MARK`], and one `job_kill` reached gets the pending mark with
                    // [`STOPPING_WORDS`] under the row.
                    state: if s.held_for().is_some() || s.is_queued() || s.is_stopping() {
                        "running".to_string()
                    } else {
                        s.state.clone()
                    },
                    asked: subagent_asked(s),
                    // The child by its name, `fix-login · …14688401`, where the pane drew the
                    // bare short id - the operator's *"slugs for subagents too"*. A child nobody
                    // named still draws its short id alone.
                    session: s.name(),
                    role: s.role.clone(),
                    model: self.model_and_tokens(s),
                    generating: s.generating,
                    answer: s.answer.as_deref().map(one_plain_line),
                })
                .collect(),
            finished_open: self.subagents_finished_open,
            selected: self.subagents_sel,
        }
    }

    /// A peeked session's rows, drawn by the renderer every other row goes through - markdown, the
    /// air rule and tool cards included - from `Peeked::snapshot`'s items, once when they land
    /// rather than per frame. `targets` is seeded from the snapshot's own turn; absent, not invented.
    pub(crate) fn sub_out_from_rows(&self, items: &[SnapshotItem]) -> Vec<String> {
        let cfg = self.cfg.clone();
        let mut targets: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for it in items {
            if let Some(TranscriptItem::Assistant { tool_calls, .. }) = it.item.as_ref() {
                for c in tool_calls {
                    targets.insert(
                        c.id.clone(),
                        letibot_sessionlog::display_target(&c.arguments),
                    );
                }
            }
        }
        let no_tails = std::collections::HashMap::new();
        let mut out: Vec<String> = Vec::new();
        // The walk's own separator rule: air where the KIND changes, and none between two activity
        // rows. One rule for the transcript and for this pane, or the pane is a second renderer
        // again in the one place nobody would look.
        let mut prev: Option<RowClass> = None;
        for (i, it) in items.iter().enumerate() {
            let answered = round_results(items, i);
            let re = question_before(items, i);
            // The same rule as the transcript's own walk: a child's card that refused its call's
            // argument lists the rows the call carried.
            let asked = crate::ui::transcript::tool_result::rows_asked(items, i);
            let command = crate::ui::transcript::tool_result::command_run(items, i);
            let ctx = ItemCtx {
                // A child's rows are drawn with the head's own readers: this head does not hold the
                // child's stack, and a peeked child's cards are not its session's to ask.
                cards: &Cards::readers_only(),
                // A child's documents are not this head's: no page has been rendered for its rows,
                // so a card there is its header and the row that says the page is coming.
                pdf: &self.pdf,
                // Nor its markdown: a card there is drawn from the child's own payload, so it is the
                // child's reading and not this head's.
                preview: &self.preview,
                // A child's mermaid cards are not this head's: its fences are not rendered here,
                // so they draw as source exactly as before.
                mermaid: &self.mermaid,
                proposals: &self.proposals,
                // Nor its models and videos: no canvas of this head's is the child's.
                media: &self.media_cards,
                cfg: &cfg,
                // Not this head's rows either: the maps that carry a placeholder are keyed by THIS
                // session's item ids, so a child's bodyless row draws nothing rather than a guess.
                pending: &Default::default(),
                think: Fold::Folded,
                tools: Fold::Folded,
                raw: false,
                targets: &targets,
                command: command.as_deref(),
                offer_mark: crate::ui::transcript::offer_card::mark_at(items, i),
                asked: &asked,
                // And no clause naming a call's whole text: both doors onto it - the click pass and
                // `alt-t` - read THIS head's conversation rows, so a clause here would promise a way
                // in that this pane does not have.
                call_brief: None,
                answered: &answered,
                subagents: &self.subagents,
                // No tails for a peeked child: the jobs it names are its own, and this head
                // asks only for the output of the session it is attached to.
                job_tails: &no_tails,
                // No durations, no diffs and no approvals: this head did not watch these calls run,
                // and the maps that carry them are keyed by THIS session's item ids. The renderer
                // already says *replayed* for all three rather than inventing one.
                drawn_live: false,
                // Not this head's session: its cited files are compared with nothing.
                workspace: "",
                elapsed_ms: None,
                edits: &[],
                // Not this head's session either: a job it settled is no row of this child's.
                job_edits: &Default::default(),
                decision: None,
                bound: None,
                // Nothing here is this head's own echo, so the mark never appears.
                echo_mark: QUEUED,
                // The lifted set, because this pane exists to show a child's rows whole: it is
                // the same "the rung lifted" the open run draws its own rows with, so a peeked
                // session is not filtered by whatever profile the parent happens to be in.
                vis: Visibility::lifted(),
                diff_split: self.diff_split,
                payload_view: None,
                payload_max: None,
                window_rows: usize::MAX,
                payload_newest: None,
                replied_to: re.as_deref(),
            };
            let (class, rows) = item_lines(it, &ctx);
            if rows.is_empty() {
                continue;
            }
            let pack = prev == Some(RowClass::Activity) && class == RowClass::Activity;
            if !out.is_empty() && !pack {
                out.push(String::new());
            }
            out.extend(rows);
            prev = Some(class);
        }
        out
    }

    /// The output view: the session's own rows, as a terminal scrolls them - or, when the daemon
    /// answered with its event ring, the plain fallback sayings so on the screen.
    pub(crate) fn sub_out_lines(&mut self, room: usize) -> Vec<String> {
        let p = self.cfg.palette();
        let session = match self.sub_out.as_ref() {
            Some(v) => self.child_label(&v.session_id),
            None => return Vec::new(),
        };
        let Some(v) = self.sub_out.as_mut() else {
            return Vec::new();
        };
        let frame = SubagentOutput {
            session,
            dropped: v.dropped,
            degraded: v.degraded,
            spill: v.spill.clone(),
        };
        let l = frame.layout(room, v.lines.len(), v.scroll);
        v.scroll = l.scroll;
        let mut out = text_rows(&l.head, p);
        // The child's own rows, already drawn by this head's renderer.
        out.extend(v.lines[l.start..l.end].iter().cloned());
        out.extend(std::iter::repeat_n(String::new(), l.pad));
        out.push(crate::ui::render::row(&l.footer, p));
        out.truncate(room);
        out
    }
}

/// A subagent's output: its tool results and its own prose, in the order they were given - a
/// `digest` child answers in text and calls no tools, so tool results alone showed nothing. Control
/// lines are stripped here, at the one builder, and the spill paths are named at the end.
pub(crate) fn subagent_out_lines(events: &[Envelope]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut spills: Vec<String> = Vec::new();
    for env in events {
        match &env.event {
            SessionEvent::TranscriptContent { item, .. } => match &**item {
                TranscriptItem::ToolResult {
                    name,
                    outcome,
                    payload,
                    ..
                } => {
                    out.push(format!("· {name} — {}", outcome_word(outcome)));
                    // A subagent's scrollback is content this head did not author, so it is
                    // sanitised here at the one builder rather than in `sub_out_lines`, and the spill
                    // file gets the same text the pane draws.
                    for line in without_control_lines(payload).lines() {
                        out.push(format!("  {line}"));
                    }
                    out.push(String::new());
                }
                // The answer, in the order it was given, so a subagent that
                // worked and then reported reads as the one conversation it was.
                TranscriptItem::Assistant { text, .. } if !text.trim().is_empty() => {
                    for line in without_control_lines(text).lines() {
                        out.push(line.to_string());
                    }
                    out.push(String::new());
                }
                _ => {}
            },
            SessionEvent::ToolFinished {
                spill: Some(path), ..
            } => spills.push(path.clone()),
            _ => {}
        }
    }
    if !spills.is_empty() {
        out.push("full output on disk:".to_string());
        for s in spills {
            out.push(format!("  {s}"));
        }
        out.push(String::new());
    }
    out
}
