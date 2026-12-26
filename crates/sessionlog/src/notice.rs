//! What a head shows for a provider trouble, and when it stops showing it.
//!
//! One model for both heads. The TUI draws it - a retry row while an outage is handled, the limit
//! line above the composer, the waiting row on the status line, and a note in the conversation for
//! the rest - and head-api sends it to a chat: the same events, the same lifetime. A head that
//! shows more, or shows it longer, is a second answer to the same question.

use crate::event::SessionEvent;

/// The three lines a head keeps on screen while a provider trouble lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    /// The retry row: `retrying: 3 attempts, 429 rate limited, 41s`.
    Retrying,
    /// The limit line: a move, a park or a return a usage limit caused.
    Limit,
    /// The self-hosted door's wait: `waiting for <model> to come back`.
    Waiting,
}

/// One standing line as the head shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub line: Line,
    /// The code the line is about: `model_retry`, `limit_park`, `self_door_waiting`.
    pub code: String,
    /// The event's own sentence, as the log holds it: what a note's dismissal is keyed on.
    pub detail: String,
    /// The line as the head draws it.
    pub text: String,
    /// The model it is about, empty when the event names none.
    pub model: String,
    /// The event's own instant, Unix ms: what "the same trouble" means.
    pub at_ms: u64,
}

/// A note in the conversation: said once, at its place, and never standing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub code: String,
    pub text: String,
}

/// What one event does to what a head shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// A line went up or was rewritten.
    Stand(Shown),
    /// A line came down: the retry row was dropped, the wait lifted, the limit line closed.
    Lift(Line),
    /// A note in the conversation: said once, never standing.
    Note(Note),
    /// Nothing a head shows for this event.
    Nothing,
}

/// What a head shows for one event, with no state behind it: the stream's notice for it.
pub fn shown(event: &SessionEvent, ts: u64) -> Step {
    match event {
        SessionEvent::ModelRetry {
            host,
            said,
            ended,
            gone,
            ..
        } => {
            if *gone {
                return Step::Lift(Line::Retrying);
            }
            Step::Stand(Shown {
                line: Line::Retrying,
                code: "model_retry".into(),
                detail: said.clone(),
                text: ended.clone().unwrap_or_else(|| said.clone()),
                model: host.clone(),
                at_ms: ts,
            })
        }
        // A spent account is a note beside the conversation; the other three kinds are the retry
        // line's to say, and a move is `model_fallback`'s.
        SessionEvent::ProviderTrouble {
            kind,
            model,
            detail,
            reset_ms,
            count,
            switched_to,
        } if kind == "quota" && switched_to.is_none() => Step::Note(Note {
            code: "provider_quota".into(),
            text: crate::warning::quota_sentence(model, detail, *reset_ms, *count),
        }),
        SessionEvent::ProviderTrouble { .. } => Step::Nothing,
        SessionEvent::Warning { code, detail, .. } => warning_step(code, detail, ts),
        _ => Step::Nothing,
    }
}

/// The warning codes the TUI files as a note in the conversation and head-api sends as one notice
/// that does not stand: the provider family, and nothing else.
pub const NOTED: &[&str] = &[
    "endpoint_refused",
    "endpoint_wait",
    "model_endpoint_retry",
    "provider_quota",
    "provider_back",
    "model_fallback_skip",
    "first_byte_retry",
    "model_stream_stalled",
    "empty_reply_reasked",
    "model_slow_first_byte",
    "provider_refusal_body",
    "limit_retry",
    "limit_cleared",
    "limit_cleared_early",
    "limit_park_interrupted",
];

/// The warning codes that raise the limit line: a session that moved models, parked, or came back.
pub const LIMIT_NOTICES: &[&str] = &[
    "model_fallback",
    "limit_park",
    "limit_resumed",
    "limit_returned",
];

/// What one warning does: the lines it raises or lifts, or the note it files.
fn warning_step(code: &str, detail: &str, ts: u64) -> Step {
    match code {
        "self_door_waiting" => Step::Stand(Shown {
            line: Line::Waiting,
            code: code.into(),
            detail: detail.into(),
            text: detail.into(),
            model: waiting_model(detail).unwrap_or_default(),
            at_ms: ts,
        }),
        // The wait is over. `self_door_down` is the turn's own ending (the TUI filters it, the chat
        // gets it as the completion's error): it takes the line down and says nothing of its own.
        "self_door_back" | "provider_answered" | "self_door_down" => Step::Lift(Line::Waiting),
        _ if LIMIT_NOTICES.contains(&code) => {
            let words = crate::warning::limit_words(code, detail);
            Step::Stand(Shown {
                line: Line::Limit,
                code: code.into(),
                detail: detail.into(),
                text: words.text,
                model: words.model.unwrap_or_default(),
                at_ms: ts,
            })
        }
        _ if NOTED.contains(&code) => Step::Note(Note {
            code: code.into(),
            text: detail.into(),
        }),
        _ => Step::Nothing,
    }
}

/// The model a wait notice names: `the model server for local/qwen at 127.0.0.1:8080 is not
/// answering; ...`. The TUI reads the same words off the same sentence.
pub fn waiting_model(detail: &str) -> Option<String> {
    let rest = detail.strip_prefix("the model server for ")?;
    let (model, _) = rest.split_once(" at ")?;
    (!model.is_empty()).then(|| model.to_string())
}

/// The lines that stand now, as one head's model of a session: what the TUI keeps on screen, and
/// what a chat's chip holds.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Feed {
    retrying: Option<Shown>,
    limit: Option<Shown>,
    waiting: Option<Shown>,
}

impl Feed {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one event in. The step is what a head shows for it: a lift is a step only when the
    /// line it takes down was standing.
    pub fn apply(&mut self, event: &SessionEvent, ts: u64) -> Step {
        // A turn ending closes the lines that are the turn's own: the wait it was in, and every
        // limit line but a move's (the session is still on the moved-to model).
        if matches!(
            event,
            SessionEvent::TurnEnded { .. }
                | SessionEvent::TurnFailed { .. }
                | SessionEvent::TurnInterrupted { .. }
        ) {
            let mut lifted = None;
            if self.waiting.take().is_some() {
                lifted = Some(Line::Waiting);
            }
            if self
                .limit
                .as_ref()
                .is_some_and(|l| l.code != "model_fallback")
            {
                self.limit = None;
                if lifted.is_none() {
                    lifted = Some(Line::Limit);
                }
            }
            return lifted.map_or(Step::Nothing, Step::Lift);
        }
        let step = shown(event, ts);
        match &step {
            Step::Stand(s) => self.set(s.clone()),
            Step::Lift(l) if !self.clear(*l) => return Step::Nothing,
            _ => {}
        }
        step
    }

    fn set(&mut self, s: Shown) {
        match s.line {
            Line::Retrying => self.retrying = Some(s),
            Line::Limit => self.limit = Some(s),
            Line::Waiting => self.waiting = Some(s),
        }
    }

    fn clear(&mut self, line: Line) -> bool {
        let slot = match line {
            Line::Retrying => &mut self.retrying,
            Line::Limit => &mut self.limit,
            Line::Waiting => &mut self.waiting,
        };
        slot.take().is_some()
    }

    /// The line of one kind that stands, if it does.
    pub fn line(&self, line: Line) -> Option<&Shown> {
        match line {
            Line::Retrying => self.retrying.as_ref(),
            Line::Limit => self.limit.as_ref(),
            Line::Waiting => self.waiting.as_ref(),
        }
    }

    /// The lines that stand now, oldest first.
    pub fn standing(&self) -> Vec<&Shown> {
        let mut out: Vec<&Shown> = [&self.waiting, &self.limit, &self.retrying]
            .into_iter()
            .flatten()
            .collect();
        out.sort_by_key(|s| s.at_ms);
        out
    }

    /// The newest standing line: what a chat's one chip holds.
    pub fn newest(&self) -> Option<&Shown> {
        self.standing().into_iter().next_back()
    }

    /// Take one line down: what a head does for a turn that ended after it.
    pub fn lift(&mut self, line: Line) -> bool {
        self.clear(line)
    }

    /// Take every line down: a head that attached to a session with nothing standing.
    pub fn clear_all(&mut self) {
        self.retrying = None;
        self.limit = None;
        self.waiting = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warn(code: &str, detail: &str) -> SessionEvent {
        SessionEvent::Warning {
            code: code.into(),
            detail: detail.into(),
            compaction: None,
        }
    }

    fn retry(host: &str, attempts: u32, gone: bool) -> SessionEvent {
        SessionEvent::ModelRetry {
            host: host.into(),
            attempts,
            said: format!("retrying: {attempts} attempts, 429 rate limited, 41s"),
            log: Vec::new(),
            ended: None,
            gone,
            next_ms: None,
        }
    }

    #[test]
    fn a_retry_line_stands_from_the_first_attempt_until_it_is_gone() {
        let mut f = Feed::new();
        assert!(matches!(
            f.apply(&retry("api.z.ai", 2, false), 10),
            Step::Stand(_)
        ));
        assert_eq!(f.line(Line::Retrying).unwrap().at_ms, 10);
        assert!(matches!(
            f.apply(&retry("api.z.ai", 3, false), 20),
            Step::Stand(_)
        ));
        assert_eq!(f.line(Line::Retrying).unwrap().at_ms, 20);
        assert_eq!(
            f.apply(&retry("api.z.ai", 3, true), 30),
            Step::Lift(Line::Retrying)
        );
        assert!(f.line(Line::Retrying).is_none());
        assert_eq!(
            f.apply(&retry("api.z.ai", 3, true), 40),
            Step::Nothing,
            "a lift with nothing standing is not a step"
        );
    }

    #[test]
    fn the_limit_line_closes_on_a_turn_end_but_a_move_stays() {
        let mut f = Feed::new();
        f.apply(&warn("limit_park", "parked until 13:07"), 10);
        assert_eq!(f.line(Line::Limit).unwrap().code, "limit_park");
        assert_eq!(
            f.apply(
                &SessionEvent::TurnEnded {
                    turn_id: "t".into()
                },
                20
            ),
            Step::Lift(Line::Limit)
        );
        f.apply(&warn("model_fallback", "[fallback] moved"), 30);
        assert_eq!(
            f.apply(
                &SessionEvent::TurnEnded {
                    turn_id: "t".into()
                },
                40
            ),
            Step::Nothing,
            "the session is still on the moved-to model"
        );
        assert_eq!(f.line(Line::Limit).unwrap().code, "model_fallback");
    }

    #[test]
    fn the_wait_stands_until_the_lift_or_the_turn_that_ended_on_it() {
        let mut f = Feed::new();
        let wait = "the model server for local/qwen at 127.0.0.1:8080 is not answering; waiting";
        f.apply(&warn("self_door_waiting", wait), 10);
        assert_eq!(f.line(Line::Waiting).unwrap().model, "local/qwen");
        f.apply(
            &SessionEvent::TurnFailed {
                turn_id: "t".into(),
                error: "gave up".into(),
                partial_kept: false,
            },
            20,
        );
        assert!(f.line(Line::Waiting).is_none());

        f.apply(&warn("self_door_waiting", wait), 30);
        f.apply(&warn("self_door_down", "waited 1h, then gave up"), 40);
        assert!(
            f.line(Line::Waiting).is_none(),
            "the ending takes the wait down"
        );
        assert!(
            matches!(
                shown(&warn("self_door_down", "gave up"), 40),
                Step::Lift(Line::Waiting)
            ),
            "and says nothing of its own: the turn's ending is the news"
        );
    }

    #[test]
    fn a_provider_trouble_that_is_not_a_spent_account_is_not_a_notice() {
        for kind in ["rate_limit", "timeout", "stall"] {
            let e = SessionEvent::ProviderTrouble {
                kind: kind.into(),
                model: "glm/glm-5.4".into(),
                detail: "429".into(),
                reset_ms: None,
                count: 1,
                switched_to: None,
            };
            assert_eq!(
                shown(&e, 1),
                Step::Nothing,
                "{kind} is the retry line's to say"
            );
        }
        let quota = SessionEvent::ProviderTrouble {
            kind: "quota".into(),
            model: "glm/glm-5.4".into(),
            detail: "insufficient credit".into(),
            reset_ms: None,
            count: 1,
            switched_to: None,
        };
        assert!(matches!(shown(&quota, 1), Step::Note(n) if n.code == "provider_quota"));
    }

    #[test]
    fn a_refused_door_is_a_note_and_never_a_standing_line() {
        let mut f = Feed::new();
        let step = f.apply(
            &warn("endpoint_refused", "x refused the connection at h"),
            10,
        );
        assert!(matches!(step, Step::Note(n) if n.code == "endpoint_refused"));
        assert!(f.standing().is_empty(), "a note does not stand");
    }
}
