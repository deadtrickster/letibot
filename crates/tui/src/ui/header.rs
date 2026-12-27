//! The header: the session, the model, the context, the clock.

use crate::app::*;
use crate::ui::render::visible_width;
use crate::ui::*;
use letibot_sessionlog::registry::SessionBrief;
use rano::agent::header::{Context, GitMark, Header};
use rano::agent::text::ellipsise_left;
use rano::style::Role;

/// How close the conversation is to the wall its rounds are decided by - the state the header's
/// context size is drawn in. `None` is a session whose window or count the head does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    /// Nothing to judge: no window row, or no count yet.
    None,
    /// Room to spare. The count is drawn as it always was.
    Under,
    /// At or past the daemon's mark - the window less the reserve a round is judged against.
    Near,
    /// At or past the window itself: a round sent now could not fit.
    Over,
}

impl App {
    /// The session header: which session, what it is talking to, and how big it has got.
    ///
    /// ```text
    ///   ▌ the cache question  ~/Projects/letibot   2/4 · glm-5.3-flash · 41.2k ctx · 92% cached · 45 tok/s · 12.3s · 1.2k out
    /// ```
    ///
    /// `cached` is cached over THIS prompt (`f_sim`, never `f_keep`); the last three fields are the last turn's rate, wall time and
    /// output. It degrades by deletion: the tail goes in priority order and the path is shortened from its left, since a path is
    /// recognised by its end.
    // A test's door: `cfg(test)` says so, its only readers are two assertions in `app/tests/session.rs`. Drawing goes through
    // `header_row`, which reads the click target off what was drawn.
    #[cfg(test)]
    pub(crate) fn header_line(&self, w: usize) -> String {
        self.header_row(w).0
    }

    /// The header row, and where its workspace path sits on it: a rectangle read off what was
    /// drawn, never from the words' length, because the fit shortens the path from its left. `None`
    /// when no path is there: no target is safer than a pane for a tree nobody pointed at.
    pub(crate) fn header_row(&self, w: usize) -> (String, Option<(usize, usize)>) {
        let mut h = self.header_view();
        // The context size is drawn against the window (`36.4k/262.1k ctx`), wider than the bare
        // `36.4k ctx` rano laid the row out for. rano is told the difference BEFORE it fits the
        // row: its own drop loop then leaves the room, and the gap between the git field and the
        // tail survives. The old pass took the difference out of the row's padding, and when the
        // padding was the gap itself the two ran together - `(master!1?1)1/156`, the sweep's tui-02.
        let ctx = self.ctx_said();
        let fit = w.saturating_sub(ctx.as_ref().map_or(0, |c| c.extra));
        // rano drops the model before the rate, the clock and the spend, and never shortens the
        // title. The head gives the model its place back: see the shrinks below.
        let mut line = h.line(fit);
        // Whether a line carries a fact, read off its spans: the tail is one span, and no string is
        // built to ask - this runs every frame, and the frame has an allocation budget.
        let says = |l: &rano::render::text::Line, want: &str| {
            l.spans.iter().any(|s| s.content.contains(want))
        };
        // The model stays on the row ahead of the price window, the title, the last turn's numbers,
        // the spend, the git field and the path: each gives way in that order until it fits.
        // `Claude Code · opus5.5` is a name whole, with no price window after it.
        let on_claude = h
            .model
            .starts_with(letibot_sessionlog::protocol::CLAUDE_CODE);
        let model_cols = match on_claude {
            true => h.model.len(),
            false => h.model.find(" · ").unwrap_or(h.model.len()),
        };
        if model_cols > 0 && !says(&line, &h.model[..model_cols]) {
            let model = h.model[..model_cols].to_string();
            let shrinks: [fn(&mut Header, &str) -> bool; 5] = [
                |h, model| {
                    let had = h.model != model;
                    h.model = model.to_string();
                    had
                },
                |h, _| {
                    let had = h.out_tokens.is_some() || h.duration_ms.is_some();
                    h.out_tokens = None;
                    h.duration_ms = None;
                    h.tok_per_s = None;
                    had
                },
                |h, _| h.spent_micros.take().is_some(),
                |h, _| {
                    let had = !h.git.is_empty();
                    h.git.clear();
                    had
                },
                |h, _| {
                    let had = !h.workspace.is_empty();
                    h.workspace.clear();
                    had
                },
            ];
            for shrink in shrinks {
                if !shrink(&mut h, &model) {
                    continue;
                }
                line = h.line(fit);
                if says(&line, &model) {
                    break;
                }
                if let Some(l) = self.shrink_left(&mut h, fit, &model) {
                    line = l;
                    break;
                }
            }
        }
        if h.context.is_some_and(|c| c.tokens > 0)
            && !says(&line, " ctx")
            && let Some(l) = self.shrink_left(&mut h, fit, " ctx")
        {
            line = l;
        }
        // The door's price window, cut out of the tail and given its own register: the expensive
        // hours are the warning, and every other state keeps the tail's faint. The door is
        // `header_door`'s answer - the same one the segment was built with - and a segment it
        // cannot name carries no words to cut out.
        let priced = h.model.split_once(" · ").filter(|_| !on_claude);
        let price = priced.and_then(|(model, words)| {
            self.header_door(model)
                .map(|door| (door, words.to_string()))
        });
        let line = self.ctx_in_its_register(line, ctx.as_ref());
        let line = self.price_in_its_register(price.as_ref(), line);
        // The spans before the path: the name, then `subagent of …` when there is one. The path's
        // span is recognised by its own leading two columns rather than by its index alone, since a
        // frame that dropped the path has the git field's lead or the padding there instead.
        let after = 1 + usize::from(h.subagent_of.is_some());
        let mut at = 0usize;
        let mut path = None;
        for (i, s) in line.spans.iter().enumerate() {
            if i == after
                && let Some(rest) = s.content.strip_prefix("  ")
                && !rest.is_empty()
                && !rest.starts_with('(')
                && !rest.trim().is_empty()
            {
                path = Some((at + 2, s.width() - 2));
                break;
            }
            at += s.width();
        }
        (crate::ui::render::row(&line, self.cfg.palette()), path)
    }

    /// The left half shortened until `want` is on the row: the path from its left down to its
    /// floor, then a long title from its right. `None` when no length brings it back, with `h`
    /// whole again.
    fn shrink_left(
        &self,
        h: &mut Header,
        fit: usize,
        want: &str,
    ) -> Option<rano::render::text::Line> {
        let says = |l: &rano::render::text::Line| l.spans.iter().any(|s| s.content.contains(want));
        let (path, name) = (h.workspace.clone(), h.name.clone());
        let mut room = visible_width(&path);
        while !path.is_empty() && room > PATH_FLOOR {
            room = room.saturating_sub(4).max(PATH_FLOOR);
            h.workspace = ellipsise_left(&path, room);
            let l = h.line(fit);
            if says(&l) {
                return Some(l);
            }
        }
        let mut room = visible_width(&name);
        while room > TITLE_FLOOR {
            room = room.saturating_sub(4).max(TITLE_FLOOR);
            h.name = crate::ui::render::trim_to(&name, room);
            let l = h.line(fit);
            if says(&l) {
                return Some(l);
            }
        }
        h.workspace = path;
        h.name = name;
        None
    }

    /// The header's facts, in rano's words - `rano::agent::header` lays them out (most
    /// valuable first, dropped from the end until the name fits; the name, the parent and the
    /// workspace in one quiet register; the repository's segments in their own colours).
    pub(crate) fn header_view(&self) -> Header {
        let name = self.own_handle();
        // Shown for one session too: otherwise the one case with no session identity anywhere else
        // is also the case with no position indicator, and "1/1" is a fact. Both halves count ROOTS
        // and the position is the current session's root - this is which conversation, not a tree.
        let roots: Vec<&SessionBrief> = self
            .sessions
            .iter()
            .filter(|s| s.parent_session_id.is_none())
            .collect();
        let root = self.session_root();
        let at = roots
            .iter()
            .position(|s| s.session_id == root)
            .map(|i| i + 1)
            .unwrap_or(0);
        let position = (at, roots.len());
        // What this session is talking to: whichever the head was told more recently, the `model`
        // settings row or a `TurnStarted`, compared by the `seq` each arrived at. `wiring.model` is the
        // daemon's word at the session's creation, so a header with only that marks it unconfirmed.
        let from_settings = self
            .settings
            .iter()
            .find(|r| r.key == "model")
            .map(|r| header_model(&r.value))
            .filter(|m| !m.is_empty());
        let live_is_newer = self.model_from_live_at > self.model_from_settings_at;
        let model = match (from_settings, live_is_newer) {
            (Some(row), false) => row,
            (Some(row), true) if self.model.is_empty() => row,
            (Some(_), true) => self.model.clone(),
            (None, _) => {
                if !self.model.is_empty() {
                    self.model.clone()
                } else if !self.wiring.model.is_empty() {
                    format!("{}?", self.wiring.model)
                } else {
                    self.model.clone()
                }
            }
        };
        // The door's published price window, on the model segment it is a fact about: `PEAK until
        // 18:30` while the expensive hours run, `off-peak -50% until 02:30` outside them, `flat`
        // for a door whose price does not move. The words and the instant are the daemon's own
        // reading of the provider's data, in this box's time. A door the head cannot name gets NO
        // segment: the price of an hour nobody identified is a missing fact, and `flat` would be a
        // claim - the one a bare alias made about DeepSeek's peak window.
        // Claude Code is no metered door: it is drawn by its label and has no price.
        let unconfirmed = model.ends_with('?');
        let shown = letibot_sessionlog::protocol::model_shown(model.trim_end_matches('?'));
        let on_claude = shown.starts_with(letibot_sessionlog::protocol::CLAUDE_CODE);
        let model = match (on_claude, unconfirmed) {
            (true, true) => format!("{shown}?"),
            (true, false) => shown,
            (false, _) => model,
        };
        let door = (!on_claude).then(|| self.header_door(&model)).flatten();
        let model = match door.and_then(|d| self.price_of(&d)) {
            Some((_, words)) if !model.is_empty() => format!("{model} · {words}"),
            _ => model,
        };

        // Live prefill numbers win over the last turn's: while a turn runs, "how big is this
        // prompt" is a question about the prompt being sent. The third element says whether the
        // cache fraction is a measurement, which a kept usage is only if the turn measured it.
        let usage: Option<(u64, u64, bool)> = self.context_usage();
        // The meter. Beside the token count, because that is where the
        // question "what is this costing me" is already being asked.
        let spent_micros = self.spent_seen.then_some(self.spent_micros);
        // A percentage nobody measured is refused, the rule the rate beside it is held to: a
        // row that carries the size but not the fraction shows the size and says nothing about
        // the cache.
        let context = usage.map(|(tokens, cached, cache_measured)| Context {
            tokens,
            cached,
            cache_measured,
        });
        // The last turn's speed and duration, measured when it ended. A rate nobody measured is
        // refused - a turn that decoded nothing has no `predicted_ms` - and this field is dropped
        // first on a narrow screen, because the context numbers are what this header exists for.
        let (mut tok_per_s, mut duration_ms, mut out_tokens) = (None, None, None);
        if let (Some(u), Some(tm)) = (self.usage, self.last_timings) {
            // A round too short or too small to time says nothing: an instant tool-call round
            // read as `900000 tok/s`.
            if tm.predicted_ms >= RATE_MIN_MS && u.predicted_tokens >= RATE_MIN_TOKENS {
                tok_per_s = Some(u.predicted_tokens as f64 * 1000.0 / tm.predicted_ms);
            }
            // While a turn runs the header shows NO duration and NO rate: `last_timings` is measured
            // when a ROUND ends, and a round ends at every tool call, so its wall-ms restarts inside
            // one turn - and its rate is the round's, not the live one the composer row is drawing.
            // Two `tok/s` in one frame that disagree (the sweep's `3` against the row's `39`) read as
            // a defect in whichever is wrong; the composer row is the one clock and the one rate then.
            let busy = self.turn_busy();
            tok_per_s = tok_per_s.filter(|_| !busy);
            // The whole turn's clock where the head saw it start and end; a round's own wall time
            // is the last round's, which after a tool call is a few milliseconds.
            let turn_ms = self
                .turn
                .as_ref()
                .filter(|t| t.started_ms != 0 && self.turn_ended_ts > t.started_ms)
                .map(|t| self.turn_ended_ts - t.started_ms);
            duration_ms = turn_ms
                .or((tm.wall_ms >= RATE_MIN_MS as u64).then_some(tm.wall_ms))
                .filter(|_| !busy);
            // And how much the answer was - the last of the turn's numbers, and
            // the reason an ordinary ending leaves the body with no footer line
            // at all.
            out_tokens = (u.predicted_tokens > 0).then_some(u.predicted_tokens);
        }
        use crate::gitfield::GitRole as R;
        Header {
            // One label, and only for a subagent: `subagent of <parent>`, named from the
            // daemon's own list (`parent_session_id`) and only then: a session whose brief this
            // head does not hold draws no label rather than a guess.
            subagent_of: self
                .parent_session()
                .map(|parent| self.session_label(&parent)),
            name,
            workspace: if self.wiring.workspace.is_empty() {
                String::new()
            } else {
                tilde(&self.header_workspace())
            },
            // The workspace's repository, in gitstatus's own segments, drawn from the pieces the
            // READER rendered. An unreadable repository is no pieces, and draws nothing rather than
            // a blank that reads like a clean tree.
            git: self
                .git
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|(text, role)| {
                    (
                        text.clone(),
                        match role {
                            R::BranchClean => GitMark::BranchClean,
                            R::BranchDirty => GitMark::BranchDirty,
                            R::Behind => GitMark::Behind,
                            R::Ahead => GitMark::Ahead,
                            R::Stash => GitMark::Stash,
                            R::Action => GitMark::Action,
                            R::Conflict => GitMark::Conflict,
                            R::Staged => GitMark::Staged,
                            R::Unstaged => GitMark::Unstaged,
                            R::Untracked => GitMark::Untracked,
                        },
                    )
                })
                .collect(),
            position,
            model,
            spent_micros,
            context,
            tok_per_s,
            duration_ms,
            out_tokens,
        }
    }
}

/// The `model` settings row, as the header shows it: `local (glm-5.3-flash)` or
/// `deepseek/deepseek-flash`. The header has one slot and wants the name - `glm-5.3-flash`, or the
/// provider pair, which is worth its width because it is also how you tell you are being billed.
pub(crate) use rano::agent::header::header_model;

/// The shortest the header's path gets: rano's own floor, below which it drops the path instead.
const PATH_FLOOR: usize = 8;

/// The least decode time and output a header rate is drawn from.
const RATE_MIN_MS: f64 = 250.0;
const RATE_MIN_TOKENS: u64 = 32;

/// The fewest columns a long title is cut to so the model fits beside it.
const TITLE_FLOOR: usize = 16;

/// The context size as the head says it, and how much wider that is than rano's field.
struct CtxSaid {
    said: String,
    role: Option<Role>,
    extra: usize,
}

impl App {
    /// The header line with the door's price window drawn in its own register: the expensive hours
    /// are the warning, a record the daemon could not read is the failure, and every other state
    /// (`off-peak`, `flat`) keeps the tail's faint. rano draws the whole right-hand tail as ONE
    /// span, so the words are cut out of it - the same pass [`App::ctx_in_its_register`] makes
    /// for the context size.
    pub(crate) fn price_in_its_register(
        &self,
        price: Option<&(String, String)>,
        line: rano::render::text::Line,
    ) -> rano::render::text::Line {
        let Some((door, words)) = price else {
            return line;
        };
        let Some(level) = self.price_of(door).map(|(level, _)| level) else {
            return line;
        };
        // Only the two states a reader must not miss get a register of their own; `off-peak` and
        // `flat` are the tail's faint, which is what they are.
        if level != 1 && level != 2 {
            return line;
        }
        use rano::render::text::Span;
        let mut out: Vec<Span> = Vec::with_capacity(line.spans.len() + 2);
        let mut done = false;
        for span in line.spans {
            if done || !span.content.contains(words.as_str()) {
                out.push(span);
                continue;
            }
            let i = span.content.find(words.as_str()).unwrap_or(0);
            let before = span.content[..i].to_string();
            let after = span.content[i + words.len()..].to_string();
            let plain = span.style.clone();
            if !before.is_empty() {
                out.push(Span {
                    content: before,
                    style: plain.clone(),
                });
            }
            out.push(Span {
                content: words.clone(),
                style: rano::render::Style::of(price_role(level)),
            });
            if !after.is_empty() {
                out.push(Span {
                    content: after,
                    style: plain,
                });
            }
            done = true;
        }
        rano::render::text::Line {
            spans: out,
            style: line.style,
        }
    }

    /// How big this conversation is, as the header and its colour both read it: `(tokens, cached,
    /// whether the cache fraction was measured)`. The live prefill bar wins while a round is being
    /// prefilled - then "how big is this prompt" is a question about the prompt on the wire - and
    /// otherwise it is the last ROUND's own count, which `TurnFinished` carries after every round
    /// and not only at a turn's end.
    pub(crate) fn context_usage(&self) -> Option<(u64, u64, bool)> {
        match self.turn.as_ref().and_then(|t| t.progress.as_ref()) {
            Some(pp) if pp.total > 0 => Some((pp.total, pp.cache, true)),
            _ => self
                .usage
                .filter(|u| u.prompt_tokens > 0)
                .map(|u| (u.prompt_tokens, u.cached_tokens, self.usage_cache_measured)),
        }
    }

    /// Whether the context number the header shows is an estimate: a live prefill total is the
    /// server's own count, and otherwise the daemon's `context.estimated` row or a fork says.
    pub(crate) fn context_is_estimated(&self) -> bool {
        let prefilling = self
            .turn
            .as_ref()
            .and_then(|t| t.progress.as_ref())
            .is_some_and(|p| p.total > 0);
        !prefilling && self.context_estimated
    }

    /// The window this session's wall is judged against and the count it turns at, from the daemon's
    /// own rows (`context.window`, `context.mark`). `None` when the daemon published neither - a
    /// daemon older than the keys, or a session whose window is unknown - and then the header draws
    /// the bare count it always did.
    pub(crate) fn context_mark(&self) -> Option<(u64, u64)> {
        let row = |key: &str| {
            self.settings
                .iter()
                .find(|r| r.key == key)
                .and_then(|r| r.value.trim().parse::<u64>().ok())
        };
        Some((
            row(letibot_sessionlog::protocol::CONTEXT_WINDOW_KEY)?,
            row(letibot_sessionlog::protocol::CONTEXT_MARK_KEY)?,
        ))
    }

    /// How close this conversation is to the wall its rounds are decided by - the state the header's
    /// context size is drawn in. `Near` is the daemon's own mark ([`App::context_mark`]): the window
    /// less the reserve a round is judged against, so the colour and the compaction agree.
    pub(crate) fn at_the_context_mark(&self) -> Mark {
        let Some((window, mark)) = self.context_mark() else {
            return Mark::None;
        };
        let Some((tokens, _, _)) = self.context_usage() else {
            return Mark::None;
        };
        match tokens {
            t if t >= window => Mark::Over,
            t if t >= mark => Mark::Near,
            _ => Mark::Under,
        }
    }

    /// The context size as the head draws it - against the window, and in the colour of how close
    /// the conversation is to the wall - with how many columns that is WIDER than the bare `N ctx`
    /// rano laid out. `None` when the head has neither a window nor an estimate: then rano's own
    /// field is the truth and nothing is replaced. Collapses into `header_view` the day rano's
    /// `Context` carries the window.
    fn ctx_said(&self) -> Option<CtxSaid> {
        let (tokens, _, _) = self.context_usage()?;
        let window = self.context_mark().map(|(window, _)| window);
        let estimated = self.context_is_estimated();
        if window.is_none() && !estimated {
            return None;
        }
        let role = match self.at_the_context_mark() {
            Mark::Over => Some(Role::Failure),
            Mark::Near => Some(Role::Warning),
            Mark::Under | Mark::None => None,
        };
        let mark = if estimated { "~" } else { "" };
        // rano's own field is `{tokens} ctx`; the width it laid out for is that, and no second
        // string is built to measure it.
        let count = rano::agent::header::thousands(tokens);
        let bare = visible_width(&count) + " ctx".len();
        let said = match window {
            Some(window) => format!(
                "{mark}{count}/{} ctx",
                rano::agent::header::thousands(window)
            ),
            None => format!("{mark}{count} ctx"),
        };
        Some(CtxSaid {
            extra: visible_width(&said).saturating_sub(bare),
            said,
            role,
        })
    }

    /// The header line with its context size swapped for the head's own, in its own register. rano
    /// draws the whole right-hand tail as ONE span - every fact joined by ` · ` - so the fact is cut
    /// out of it and the span split in three, which is also what leaves the colour on the context
    /// size alone rather than on the model and the rate beside it. The room was reserved before the
    /// row was laid out ([`App::header_row`]), so nothing is taken from the padding here.
    fn ctx_in_its_register(
        &self,
        line: rano::render::text::Line,
        ctx: Option<&CtxSaid>,
    ) -> rano::render::text::Line {
        let Some(ctx) = ctx else {
            return line;
        };
        use rano::render::text::Span;
        let mut out: Vec<Span> = Vec::with_capacity(line.spans.len() + 2);
        let mut done = false;
        for span in line.spans {
            let Some(i) = span.content.find(" ctx") else {
                out.push(span);
                continue;
            };
            // A field, not a substring: what follows `ctx` is the separator or the row's end.
            let rest = &span.content[i + 4..];
            if done || !(rest.is_empty() || rest.starts_with(" · ")) {
                out.push(span);
                continue;
            }
            // ` · ` is four bytes: the dot is U+00B7. Three took the space after it, and the model's
            // price words ran into the count - `flat ·36.4k/262.1k ctx`, the sweep's tui-02.
            let start = span.content[..i]
                .rfind(" · ")
                .map_or(0, |j| j + " · ".len());
            let end = (i + 4).min(span.content.len());
            let before = span.content[..start].to_string();
            let after = span.content[end..].to_string();
            let plain = span.style.clone();
            if !before.is_empty() {
                out.push(Span {
                    content: before,
                    style: plain.clone(),
                });
            }
            out.push(Span {
                content: ctx.said.clone(),
                style: ctx.role.map_or(plain.clone(), rano::render::Style::of),
            });
            if !after.is_empty() {
                out.push(Span {
                    content: after,
                    style: plain,
                });
            }
            done = true;
        }
        rano::render::text::Line {
            spans: out,
            style: line.style,
        }
    }

    /// What the terminal's window title says: the session's name and the folder, so a tab is told
    /// apart by the conversation in it rather than reading `leticode` like every other tab. The
    /// name is the header's; before a session is attached there is nothing to name but the program.
    pub fn window_title(&self) -> String {
        if self.session_id.is_empty() {
            return "letibot".to_string();
        }
        let label = self.session_label(&self.session_id);
        let titled = self
            .sessions
            .iter()
            .any(|s| s.session_id == self.session_id && !s.title.is_empty());
        let folder = std::path::Path::new(&self.wiring.workspace)
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        // A name leads; a short id does not - before the first message (which titles the
        // session) the folder is the more useful word to find a tab by.
        match (titled, folder.is_empty()) {
            (_, true) => label,
            (true, false) => format!("{label} · {folder}"),
            (false, false) => format!("{folder} · {label}"),
        }
    }
}
