//! The long waits as one line of the status row: a fill the daemon named, a fold, and a snapshot's
//! announced rows still arriving. One line in the row the fit ladder reserves, so nothing above the
//! composer moves, and a click opens the whole of it while it leaves anything out.

use crate::app::*;
use crate::ui::loading::{BODY_PATIENCE, MIN_FILLING};
use crate::ui::render::{trim_to, visible_width};
use rano::agent::header::thousands;
use rano::agent::text::duration;
use rano::agent::turn_status::{Prefill, bar};
use rano::render::{Line, Role, Span};

/// The bar's width in the row, the end caps included: wide enough to move visibly over a minute's
/// carry, narrow enough to leave the label and the numbers room on an 80-column terminal.
pub(crate) const PROGRESS_BAR_COLS: usize = 12;

/// One progress, in pieces the row can give up one at a time: the advice first, then the
/// clock, then the counts, then the bar and its percentage - and never the label.
#[derive(Debug, Clone)]
pub(crate) struct Progress {
    /// What is happening, in the words of whoever is doing it. Never dropped.
    pub(crate) label: String,
    /// The label's colour: in flight, or needing a person.
    pub(crate) role: Role,
    /// How far along, when there is a total to be a fraction of. A fold that is writing has none,
    /// and a bar that invented one would be an indicator that is not the fact.
    pub(crate) bar: Option<Prefill>,
    /// The counts, in the operation's own unit.
    pub(crate) counts: Option<String>,
    /// How fast the operation's own frames say it is going: tokens a second over the last few.
    pub(crate) rate: Option<String>,
    /// What to do about it, last on the row and the first piece given up.
    pub(crate) advice: Option<String>,
    /// When it started, on this head's clock - the row's clock, and the order between two.
    pub(crate) since_ms: u64,
    /// Everything the block says, for the click.
    pub(crate) detail: String,
    /// The block carried prose the row form never shows, so the row is a click target even when
    /// every piece fits.
    pub(crate) more: bool,
}

/// `s` with its first letter upper-cased - the daemon names an operation mid-sentence
/// (`re-seating: rendering …`) and the row starts with it.
fn capital(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// `done` of `total`, the numerator padded to the denominator's width so the clock after it does
/// not walk as the count grows (the operator: *"move cat to the right most position or thngs jump
/// around"* - the same rule, one widget later).
fn of(done: u64, total: u64) -> String {
    let t = thousands(total);
    format!("{:>n$}/{t}", thousands(done), n = t.chars().count())
}

impl Progress {
    /// The row forms, fullest first: everything; without the advice; without the clock; without
    /// the rate; without the counts; the bar alone; the label alone. A form identical to the one
    /// before it is skipped, and `more` rides with the label so it is never dropped.
    pub(crate) fn forms(&self, more: usize, now_ms: u64) -> Vec<Line> {
        let mut label = vec![Span::role(self.label.clone(), self.role)];
        if more > 0 {
            label.push(Span::role(format!(" +{more}"), Role::Faint));
        }
        let bar_spans = self.bar.map(|p| {
            let mut s = bar(&p, PROGRESS_BAR_COLS);
            let pct = (p.fraction() * 100.0).floor() as u64;
            s.push(Span::role(format!(" {pct:>3}%"), Role::Faint));
            s
        });
        let clock = duration(now_ms.saturating_sub(self.since_ms));
        let build = |with_bar: bool,
                     with_counts: bool,
                     with_rate: bool,
                     with_clock: bool,
                     with_advice: bool| {
            let mut l = Line::new(label.clone());
            if with_bar && let Some(b) = &bar_spans {
                l.push(Span::raw(" · "));
                l.spans.extend(b.iter().cloned());
            }
            if with_counts && let Some(c) = &self.counts {
                l.push(Span::raw(" · "));
                l.push(Span::role(c.clone(), Role::Faint));
            }
            if with_rate && let Some(r) = &self.rate {
                l.push(Span::raw(" · "));
                l.push(Span::role(r.clone(), Role::Faint));
            }
            if with_clock {
                l.push(Span::raw(" · "));
                l.push(Span::role(clock.clone(), Role::Faint));
            }
            if with_advice && let Some(a) = &self.advice {
                l.push(Span::raw(" · "));
                l.push(Span::role(a.clone(), Role::Faint));
            }
            l
        };
        let mut out: Vec<Line> = Vec::new();
        for (b, c, r, k, a) in [
            (true, true, true, true, true),
            (true, true, true, true, false),
            (true, true, true, false, false),
            (true, true, false, false, false),
            (true, false, false, false, false),
            (false, false, false, false, false),
        ] {
            let l = build(b, c, r, k, a);
            if out.last().is_none_or(|p| p.plain() != l.plain()) {
                out.push(l);
            }
        }
        out
    }
}

impl App {
    /// Every progress live now, oldest first. The status row shows the last one - the one the
    /// reader just caused - and counts the rest as `+N`. A fill is gated by [`MIN_FILLING`],
    /// a fold reads then writes, and a snapshot's rows are a finding past [`BODY_PATIENCE`].
    pub(crate) fn progresses(&self) -> Vec<Progress> {
        let now_ms = self.now_ms;
        let mut out: Vec<Progress> = Vec::new();
        if let Some((what, unit, done, total)) = &self.filling
            && (*total >= MIN_FILLING || what.starts_with("warming "))
        {
            let counts = format!("{} {unit}", of(*done, *total));
            out.push(Progress {
                label: capital(what),
                role: Role::Pending,
                bar: Some(Prefill {
                    total: *total,
                    // Settled, not computed: a landed row is `█`, never the prefill's `▓`
                    // being-worked-on glyph - nothing here is being computed.
                    cache: *done,
                    processed: *done,
                    time_ms: 0,
                }),
                detail: format!("{what}\n\n{counts}"),
                counts: Some(counts),
                rate: None,
                advice: None,
                since_ms: self.filling_since,
                more: false,
            });
        }
        if self.compacting.is_none()
            && let Some((waits, since)) = &self.compaction_pending
        {
            // The pending phase, in the daemon's words for what it waits on.
            out.push(Progress {
                label: capital(waits),
                role: Role::Pending,
                bar: None,
                counts: None,
                rate: None,
                advice: None,
                since_ms: *since,
                detail: format!(
                    "{waits}\n\nThe summary turn starts as soon as it can; the conversation \
                     is kept either way."
                ),
                more: false,
            });
        }
        if let Some(c) = &self.compacting {
            // One summary turn names the model writing it; the local plan's halves are counted.
            let label = if c.halves <= 1 {
                if self.model.is_empty() {
                    "Compacting · summary turn".to_string()
                } else {
                    format!("Compacting · summary turn on {}", self.model)
                }
            } else {
                format!("Compacting half {} of {}", c.half, c.halves)
            };
            // The bar, its counts and its rate are the SERVER's, frame against frame: `processed` is
            // a fraction of the frame's own `total`, never of the ledger's `prompt_tokens`. The
            // prompt's SIZE is the MODEL's count of it: the server's total where it named one, else
            // what the daemon says — the provider's usage for the round, or the ledger through the
            // pair the session measured. The ledger's own count rides the row only with its unit
            // NAMED: on a door that renders through another tokenizer it is 3x the fold, and `tok`
            // is the other unit's name. That was the bug — `727,552 tok prompt` for a fold the
            // model was sent 228,000 of.
            let frame = c.prefill.frame();
            let reading = frame.filter(|f| f.processed > 0 && f.processed < f.total);
            // `(tokens, estimated?)`, in the order the sources are believed.
            let size = frame
                .filter(|f| f.total > 0)
                .map(|f| (f.total, false))
                .or_else(|| {
                    c.model_prompt.map(|s| match s {
                        letibot_sessionlog::event::PromptSize::Reported(n) => (n, false),
                        letibot_sessionlog::event::PromptSize::Estimated(n) => (n, true),
                    })
                });
            // A scaled count says it is scaled: the daemon measured one and inferred the other, and
            // on this row the difference is a character.
            let size_text = |(n, estimated)| {
                format!(
                    "{}{} tok prompt",
                    if estimated { "~" } else { "" },
                    thousands(n)
                )
            };
            let (bar, counts, rate) = match (c.written, reading) {
                (0, Some(f)) => (
                    Some(Prefill {
                        total: f.total,
                        cache: f.cache,
                        processed: f.processed,
                        time_ms: 0,
                    }),
                    Some(format!("{} tok read", of(f.processed, f.total))),
                    c.prefill.rate().map(crate::ui::prefill::rate_text),
                ),
                // Reading, and the server named no total: the size is all the line has, and it is
                // the model's count or an estimate of it. Where the daemon knows neither — no round
                // measured, no usage reported — the ledger's count is said in ITS OWN unit.
                (0, None) => (
                    None,
                    size.map(size_text).or_else(|| {
                        (c.prompt_tokens > 0)
                            .then(|| format!("{} ledger units", thousands(c.prompt_tokens)))
                    }),
                    None,
                ),
                (written, _) if written > 0 || frame.is_some_and(|f| f.processed > 0) => {
                    // What it has written, and what the prompt was. The provider's count of the
                    // round arrives at its ending, which is where this phase starts — so the
                    // estimate gives way to the measurement in front of the reader.
                    let mut pieces = Vec::new();
                    if let Some(s) = size {
                        pieces.push(size_text(s));
                    }
                    pieces.push(format!("{} {} written", thousands(written), c.unit));
                    (None, Some(pieces.join(" · ")), None)
                }
                // Nothing read, written or sized: the clock is the only fact.
                _ => (None, None, None),
            };
            out.push(Progress {
                // The click says why the fold is running: the daemon's announcement is where a
                // reader asks that, and it is no longer a row of its own.
                detail: format!(
                    "compacting half {} of {} — {}\n\n{}",
                    c.half,
                    c.halves,
                    counts.as_deref().unwrap_or("nothing read yet"),
                    self.compacting_why.as_deref().unwrap_or(
                        "Nothing shows on the transcript until it lands, and the conversation is \
                         kept either way."
                    )
                ),
                label,
                role: Role::Pending,
                bar,
                counts,
                rate,
                advice: None,
                since_ms: self.compacting_since,
                more: true,
            });
        }
        if self.filling.is_none()
            && let Some(b) = &self.bulk
        {
            let missing = b.ids.len();
            let total = b.announced.max(missing) as u64;
            let arrived = total - missing as u64;
            if now_ms.saturating_sub(b.at_ms) >= BODY_PATIENCE {
                // What this head OBSERVED, and no cause it cannot see - it was told these rows
                // exist and the bodies never arrived. The ids first, because the row is cut from
                // the right; all of them in the click and on `/status`.
                let mut ids: Vec<&str> = b.ids.iter().map(String::as_str).collect();
                ids.sort_unstable();
                let named = if missing <= 4 {
                    ids.join(", ")
                } else {
                    format!("{}, … ({} more)", ids[..3].join(", "), missing - 3)
                };
                out.push(Progress {
                    label: format!("{missing} row(s) never filled"),
                    role: Role::Warning,
                    bar: None,
                    counts: Some(named),
                    rate: None,
                    advice: Some("/resync clears this".to_string()),
                    since_ms: b.at_ms,
                    detail: format!(
                        "{missing} row(s) announced to this head and never filled: {} — \
                         `/resync` clears this",
                        ids.join(", ")
                    ),
                    more: missing > 4,
                });
            } else {
                let counts = format!("{} rows", of(arrived, total));
                out.push(Progress {
                    label: "Rows arriving".to_string(),
                    role: Role::Pending,
                    bar: Some(Prefill {
                        total,
                        cache: arrived,
                        processed: arrived,
                        time_ms: 0,
                    }),
                    detail: format!(
                        "{total} row(s) announced, waiting for the daemon to send them — \
                         {arrived} arrived, {missing} to come"
                    ),
                    counts: Some(counts),
                    rate: None,
                    advice: None,
                    since_ms: b.at_ms,
                    more: false,
                });
            }
        }
        // Stable: a tie keeps the order above.
        out.sort_by_key(|p| p.since_ms);
        out
    }

    /// The progress the status row shows, and what a click on it would open - `None` when
    /// nothing is in progress. The last one to start, its forms fullest first, and the detail of
    /// every one that is live.
    pub(crate) fn progress_shown(&self) -> Option<(Vec<Line>, String, bool)> {
        let all = self.progresses();
        let last = all.last()?;
        let forms = last.forms(all.len() - 1, self.now_ms);
        let detail = all
            .iter()
            .rev()
            .map(|p| p.detail.clone())
            .collect::<Vec<_>>()
            .join("\n\n———\n\n");
        let more = all.len() > 1 || last.more;
        Some((forms, detail, more))
    }
}

/// `line` followed by `form`, joined after the turn's words or behind a spinner on an idle
/// row, and cut to `w` when the label alone fits. `None` when not even
/// [`super::turn_status::TRANSIENT_MIN`] columns would; the flag says the label was cut.
pub(crate) fn with_progress(
    line: &Line,
    form: &Line,
    w: usize,
    now_ms: u64,
) -> Option<(Line, bool)> {
    let mut out = line.clone();
    if out.width() == 0 {
        out.push(Span::role(
            format!("{} ", rano::agent::text::spinner(now_ms)),
            Role::Pending,
        ));
    } else {
        out.push(Span::raw(" · "));
    }
    let room = w.saturating_sub(out.width());
    if form.width() <= room {
        out.spans.extend(form.spans.iter().cloned());
        return Some((out, false));
    }
    if room < super::turn_status::TRANSIENT_MIN {
        return None;
    }
    // The label alone, cut: still the thing it is about.
    let cut = trim_to(&form.plain(), room);
    debug_assert!(visible_width(&cut) <= room);
    let style = form
        .spans
        .first()
        .map(|s| s.style.clone())
        .unwrap_or_default();
    out.push(Span {
        content: cut,
        style,
    });
    Some((out, true))
}
