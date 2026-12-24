//! The provider notice: what the daemon says about its own trouble, in the chat's text.
//!
//! A TUI head has a status line and `/notes` for a move, a park or a stall. A LibreChat head has
//! the message, so each of those events rides the completion's stream as one fenced block of its
//! own, and the newest one still unresolved is what `GET /v1/sessions/{model}/status` answers
//! with. A notice never ends the stream and never enters the model's context: it is said to the
//! person reading the chat, and the turn goes on underneath it.
//!
//! The sentences are the log's: [`letibot_sessionlog::warning::limit_words`] is the one spelling
//! the TUI draws its status row from, so the two heads say one thing about one event.

use letibot_sessionlog::activity::Activity;
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::view::Warned;
use letibot_sessionlog::warning::{limit_words, quota_sentence};
use letibot_wire::contract::{Described, NoticeAction, NoticeFollow};
use serde_json::{Value, json};

/// The fence a notice travels in. A client that does not know it still sees a json code block.
pub use letibot_wire::fence::NOTICE as NOTICE_FENCE;

/// The three registers a chip is drawn in. This is the CHAT's, not the log's:
/// [`letibot_sessionlog::warning::Class`] says how a row is drawn in the conversation's margin,
/// where a handled wait is dim housekeeping; a chat head has no other channel for the fact, so a
/// trouble the session is working through is a `warn`, the end of one is news, and only what no
/// wait lifts is an `error`.
const INFO: &str = "info";
const WARN: &str = "warn";
const ERROR: &str = "error";

/// One line of trouble: the level a head draws it with, the event it came from, the sentence, and
/// the model it is about when the event names one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub level: &'static str,
    /// The event's kind: the warning code, `provider_<kind>`, or `model_retry`.
    pub code: String,
    pub text: String,
    /// What it is about, spelled `provider/model`, or empty when the event names none.
    pub model: String,
    /// R734: the route a chat calls to pick a turn up again, on the one notice about a turn that
    /// outlived its completion stream. Additive: every other notice leaves it out.
    pub follow: Option<Follow>,
    /// R737: the one tap a recovery offer carries - `/retry` through the verb route. Additive:
    /// every other notice leaves it out.
    pub action: Option<Action>,
}

/// One tap a notice offers: the words on the button, and the verb route that carries the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Action {
    pub id: &'static str,
    pub label: &'static str,
    pub method: &'static str,
    /// The tail under `/v1/sessions/<id>/`.
    pub tail: &'static str,
    /// The verb line the body carries.
    pub line: &'static str,
}

impl Action {
    /// R737: the offer after a self-hosted door came back. One tap, and the daemon never resumes
    /// the old turn by itself.
    pub const RETRY: Action = Action {
        id: "retry",
        label: "Resume the turn",
        method: "POST",
        tail: super::SESSION_VERB_TAIL,
        line: "/retry",
    };

    /// The route for one session: its id is one path segment, percent-encoded.
    pub fn path(&self, model: &str) -> String {
        format!(
            "{}/{}/{}",
            super::PATH_SESSIONS,
            encode_segment(model),
            self.tail
        )
    }
}

/// One path segment, percent-encoded: every byte but the unreserved set as `%XX`.
fn encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'@') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The route a chat re-follows a running turn with: `POST /v1/chat/completions` with the model
/// this completion addressed, `stream: true` and `letibot.follow: true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Follow {
    pub method: &'static str,
    pub path: &'static str,
}

impl Follow {
    pub const CHAT: Follow = Follow {
        method: "POST",
        path: super::PATH_CHAT,
    };

    /// The body keys a follow-on takes besides `model`.
    pub fn body(&self) -> Value {
        json!({ "stream": true, "letibot": { "follow": true } })
    }
}

impl Notice {
    /// What this notice does to the one standing before it.
    pub fn effect(&self) -> Effect {
        match self.level {
            // A wake is a fact about how the stream started, said once: it is not news the status
            // chip holds, and it must not take a standing trouble down with it.
            INFO if self.code == "model_fallback_skip"
                || self.code == "session_woken"
                || self.code == "turn_continues" =>
            {
                Effect::Remark
            }
            INFO => Effect::Lift,
            _ => Effect::Trouble,
        }
    }

    /// The notice as the wire's object. `since_ms` is how long ago the event happened: for a
    /// stream delta the transport lag, for the status route how long it has been unresolved.
    /// `id` is the notice's own identity ([`notice_id`]): a client dismisses it by that and keeps
    /// it dismissed until a new event gives a new one. `model_id` is the session the notice is
    /// about, for the action's route.
    pub fn body(&self, since_ms: u64, id: &str, model_id: &str) -> Value {
        letibot_wire::contract::Notice {
            version: super::NOTICE_FENCE_VERSION,
            level: self.level,
            code: self.code.clone(),
            text: self.text.clone(),
            model: self.model.clone(),
            since_ms,
            id: Some(id.to_string()),
            follow: self.follow.as_ref().map(|f| NoticeFollow {
                method: f.method,
                path: f.path,
                body: f.body(),
            }),
            action: self.action.as_ref().map(|a| NoticeAction {
                id: a.id.to_string(),
                label: a.label.to_string(),
                method: a.method,
                path: a.path(model_id),
                body: json!({ "line": a.line }),
            }),
        }
        .to_value()
    }
}

/// A notice's `since_ms` for an event stamped `ts`. An event with no stamp (`0`) has no age: it is
/// said as `0`, which a chat reads as "not known", never as the time since the epoch.
pub fn age_ms(ts: u64, now: u64) -> u64 {
    if ts == 0 { 0 } else { now.saturating_sub(ts) }
}

/// A notice's identity, `code@ts`: the same event keeps it across polls and a new event gets a
/// new one, which is what a client's dismissal is keyed on.
pub fn notice_id(code: &str, ts: u64) -> String {
    format!("{code}@{ts}")
}

/// The block one notice is: the fence, the object, the fence, and nothing beside it.
pub fn notice_block(notice: &Notice, since_ms: u64, id: &str, model_id: &str) -> String {
    letibot_wire::fence::bare(
        NOTICE_FENCE,
        &notice.body(since_ms, id, model_id).to_string(),
    )
}

/// R719: the completion's own ending when the turn it asked for has not answered by the
/// first-token deadline. `taken` is false when the prompt's own row never appeared, so the turn
/// it asked for did not start; `activity` is what the daemon last said the session waits on, so
/// the notice names the card, job or limit that holds it.
pub fn no_reply_notice(patience: std::time::Duration, taken: bool, activity: &Activity) -> Notice {
    let waited = waited_words(patience);
    let what = if taken {
        "the turn started and the model has not replied"
    } else {
        "the prompt has not started a turn"
    };
    let waiting = activity.line();
    let text = if waiting.is_empty() {
        format!("no answer within {waited}: {what}")
    } else {
        format!("no answer within {waited}: {what} ({waiting})")
    };
    Notice {
        level: WARN,
        code: "completion_no_reply".into(),
        text,
        model: String::new(),
        follow: None,
        action: None,
    }
}

/// R734: the completion's own ending when the turn it follows outlived the stream's deadline. The
/// turn is still running and the head only detached, so the notice says so and names the route a
/// chat calls to pick the rest up - never an error a client draws as a provider failure or retries.
pub fn turn_continues_notice() -> Notice {
    Notice {
        level: INFO,
        code: "turn_continues".into(),
        text: "the session is still working; the rest of this turn arrives in the chat".into(),
        model: String::new(),
        follow: Some(Follow::CHAT),
        action: None,
    }
}

/// A waited bound in the words a person reads: whole seconds when it is whole, one decimal when
/// it was set in millis.
fn waited_words(patience: std::time::Duration) -> String {
    if patience.subsec_nanos() == 0 {
        format!("{}s", patience.as_secs())
    } else {
        format!("{:.1}s", patience.as_secs_f64())
    }
}

/// R731: the session was stopped when the chat spoke, and this completion woke it. `info`: nothing
/// is wrong. The wait is `since_ms` of the block rather than a number in the sentence - a resume is
/// a measured thing, and a sentence with a measurement in it cannot be a contract a client replays.
pub fn woken_notice() -> Notice {
    Notice {
        level: INFO,
        code: "session_woken".into(),
        text: "this session was stopped; it was woken to answer this message, which is the first \
               thing it has answered since"
            .into(),
        model: String::new(),
        follow: None,
        action: None,
    }
}

/// What a notice does to the one the chip holds. Every notice is said in the stream; only the
/// first two are remembered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// A trouble, `warn` or `error`: it stands until a lift.
    Trouble,
    /// The trouble's end: it takes the standing notice down instead of replacing it.
    Lift,
    /// A name the ladder skipped: news for the person reading, but the session is no less in
    /// trouble for it, so it neither raises a notice nor takes the standing one down.
    Remark,
}

/// The notice this event is worth, or `None` for one the chat has no business showing: a trouble
/// the fallback already said, the ladder's live line while it runs, and every event that is not
/// trouble at all.
pub fn notice_of(event: &SessionEvent) -> Option<Notice> {
    match event {
        SessionEvent::Warning { code, detail, .. } => warning_notice(code, detail),
        SessionEvent::ProviderTrouble {
            kind,
            model,
            detail,
            reset_ms,
            count,
            switched_to,
        } => trouble_notice(
            kind,
            model,
            detail,
            *reset_ms,
            *count,
            switched_to.as_deref(),
        ),
        // The retry line at the one moment it ends: the endpoint came back. While it runs the line
        // is the live row's business, and the trouble above it has already been said.
        SessionEvent::ModelRetry {
            host, ended, gone, ..
        } => {
            if !*gone {
                return None;
            }
            Some(Notice {
                level: INFO,
                code: "model_retry".into(),
                text: ended
                    .clone()
                    .unwrap_or_else(|| format!("the endpoint at {host} answers again")),
                model: String::new(),
                follow: None,
                action: None,
            })
        }
        _ => None,
    }
}

/// The newest warning a snapshot holds that is worth remembering, with the instant it was filed.
/// A lift is returned like any other: it is what takes the notice down. A remark is passed over.
pub fn latest_filed(warnings: &[Warned]) -> Option<(Notice, u64)> {
    warnings
        .iter()
        .filter_map(|w| Some((warning_notice(&w.code, &w.detail)?, w.ts)))
        .rfind(|(n, _)| n.effect() != Effect::Remark)
}

/// The warnings a chat head is told about. A lift is `info`: the trouble ending, not a new one.
fn warning_notice(code: &str, detail: &str) -> Option<Notice> {
    let level = match code {
        "model_fallback"
        | "limit_park"
        | "provider_rate_limit"
        | "provider_timeout"
        | "provider_stall"
        | "self_door_waiting"
        | "provider_back" => WARN,
        "model_fallback_skip"
        | "limit_resumed"
        | "limit_returned"
        | "self_door_back"
        | "provider_answered" => INFO,
        "provider_quota" | "model_endpoint_retry" | "endpoint_refused" | "self_door_down" => ERROR,
        _ => return None,
    };
    // R737: the self-hosted door's own notices. The wait and the lift are the log's sentence; the
    // ending and the recovery offer carry the one tap that resumes the turn, never a replay.
    match code {
        "self_door_waiting" | "self_door_back" | "provider_answered" => {
            return Some(Notice {
                level,
                code: code.to_string(),
                text: one_line(detail, 200),
                model: String::new(),
                follow: None,
                action: None,
            });
        }
        "self_door_down" => {
            return Some(Notice {
                level,
                code: code.to_string(),
                text: one_line(detail, 200),
                model: String::new(),
                follow: None,
                action: Some(Action::RETRY),
            });
        }
        "provider_back" => {
            return Some(Notice {
                level,
                code: code.to_string(),
                text: format!(
                    "{} - `/retry` resumes the turn it stopped",
                    one_line(detail, 160)
                ),
                model: String::new(),
                follow: None,
                action: Some(Action::RETRY),
            });
        }
        _ => {}
    }
    if code == "model_fallback_skip"
        && let Some((name, why)) = skipped(detail)
    {
        return Some(Notice {
            level,
            code: code.to_string(),
            text: format!("`{name}` is not a name this session can take - {why}"),
            model: name,
            follow: None,
            action: None,
        });
    }
    // The sentence is the log's, for the shapes it reads and for the ones it does not: a detail
    // of an unknown shape keeps its first clause rather than saying nothing.
    let words = limit_words(code, detail);
    Some(Notice {
        level,
        code: code.to_string(),
        text: words.text,
        model: words.model.unwrap_or_default(),
        follow: None,
        action: None,
    })
}

/// One of the provider's four troubles, as the event says it. A trouble that moved the session is
/// said by `model_fallback` with the refusal behind it, and the ladder repeats the event once per
/// attempt: the notice is the episode's, so `count` past 1 says nothing new.
fn trouble_notice(
    kind: &str,
    model: &str,
    detail: &str,
    reset_ms: Option<u64>,
    count: u32,
    switched_to: Option<&str>,
) -> Option<Notice> {
    if switched_to.is_some() || count > 1 {
        return None;
    }
    let (level, text) = match kind {
        "rate_limit" => (
            WARN,
            format!("{model} hit its limit - {}", one_line(detail, 160)),
        ),
        "timeout" => (
            WARN,
            format!("{model} did not answer - {}", one_line(detail, 160)),
        ),
        "stall" => (
            WARN,
            format!("{model} has gone quiet - {}", one_line(detail, 160)),
        ),
        // No wait lifts a spent account, so this is the one trouble that asks for a person.
        "quota" => (ERROR, quota_sentence(model, detail, reset_ms, count)),
        _ => return None,
    };
    Some(Notice {
        level,
        code: format!("provider_{kind}"),
        text,
        model: model.to_string(),
        follow: None,
        action: None,
    })
}

/// `` `[fallback]` names `NAME` and this session cannot take it: WHY. Trying the next name. ``
fn skipped(detail: &str) -> Option<(String, String)> {
    let rest = flat(detail)
        .strip_prefix("`[fallback]` names `")
        .map(str::to_owned)?;
    let (name, rest) = rest.split_once("` and this session cannot take it: ")?;
    Some((name.to_string(), one_line(&first_clause(rest), 160)))
}

/// The first sentence of an already flat text: what a one-line notice has room for.
fn first_clause(s: &str) -> String {
    s.split(". ")
        .next()
        .unwrap_or(s)
        .trim()
        .trim_end_matches(['.', ';'])
        .to_string()
}

/// Whitespace to one space, then at most `n` chars with an ellipsis.
fn one_line(s: &str, n: usize) -> String {
    let flat = flat(s);
    if flat.chars().count() <= n {
        return flat;
    }
    let mut out: String = flat.chars().take(n.saturating_sub(1)).collect();
    out = out.trim_end().to_string();
    out.push('…');
    out
}

fn flat(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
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

    fn trouble(kind: &str, model: &str, detail: &str, count: u32) -> SessionEvent {
        SessionEvent::ProviderTrouble {
            kind: kind.into(),
            model: model.into(),
            detail: detail.into(),
            reset_ms: None,
            count,
            switched_to: None,
        }
    }

    #[test]
    fn a_move_is_said_in_the_log_s_words_and_names_the_model_that_answers() {
        let n = notice_of(&warn(
            "model_fallback",
            "[fallback] glm/glm-5.4 reset 07:15:00 UTC is past wait_if_within 5m - on \
             deepseek/deepseek-flash until then.",
        ))
        .expect("a move is a notice");
        assert_eq!(n.code, "model_fallback");
        assert_eq!(n.level, WARN);
        assert_eq!(
            n.text,
            "glm/glm-5.4 hit its limit (resets 07:15:00 UTC) - now on deepseek/deepseek-flash"
        );
        assert_eq!(n.model, "deepseek/deepseek-flash");
    }

    #[test]
    fn a_park_is_said_and_a_lift_is_info_that_names_the_limited_model() {
        let p = notice_of(&warn(
            "limit_park",
            "glm/glm-5.4 said `rate limit exceeded`, so this session is parked until \
             07:15:00 UTC. Nothing is lost.",
        ))
        .expect("a park is a notice");
        assert_eq!(p.level, WARN);
        assert_eq!(p.code, "limit_park");
        assert_eq!(
            p.text,
            "glm/glm-5.4 hit its limit - parked until 07:15:00 UTC"
        );
        assert_eq!(p.model, "glm/glm-5.4");
        let r = notice_of(&warn(
            "limit_resumed",
            "the limit on glm/glm-5.4 lifted, so the turn it stopped goes on",
        ))
        .expect("a lift is a notice");
        assert_eq!(r.level, INFO);
        assert_eq!(r.text, "glm/glm-5.4's limit lifted - the turn goes on");
        assert_eq!(r.model, "glm/glm-5.4");
    }

    #[test]
    fn a_skip_names_the_name_that_was_refused_and_says_the_ladder_is_trying() {
        let n = notice_of(&warn(
            "model_fallback_skip",
            "`[fallback]` names `glm/glm-4.6` and this session cannot take it: no key for \
             `glm`. Trying the next name.",
        ))
        .expect("a skip is a notice");
        assert_eq!(n.level, INFO, "nothing moved; the round is still going");
        assert_eq!(n.model, "glm/glm-4.6");
        assert_eq!(
            n.text,
            "`glm/glm-4.6` is not a name this session can take - no key for `glm`"
        );
    }

    #[test]
    fn a_trouble_stands_a_lift_takes_it_down_and_a_skip_does_neither() {
        let trouble = notice_of(&trouble("stall", "glm/glm-5.4", "no byte for 90s", 1))
            .expect("a stall is a notice");
        assert_eq!(trouble.effect(), Effect::Trouble);
        let lift = notice_of(&warn(
            "limit_resumed",
            "the limit on glm/glm-5.4 lifted, so the turn it stopped goes on",
        ))
        .expect("a lift is a notice");
        assert_eq!(lift.effect(), Effect::Lift);
        let skip = notice_of(&warn(
            "model_fallback_skip",
            "`[fallback]` names `glm/glm-4.6` and this session cannot take it: no key for `glm`.",
        ))
        .expect("a skip is a notice");
        assert_eq!(
            skip.effect(),
            Effect::Remark,
            "a skipped name is said and then forgotten: the standing trouble outlives it"
        );
        // So the newest thing the snapshot holds is still the park the skip followed, not the skip.
        let filed = vec![
            Warned {
                code: "limit_park".into(),
                detail: "glm/glm-5.4 said `429`, so this session is parked until 07:15.".into(),
                ts: 100,
            },
            Warned {
                code: "model_fallback_skip".into(),
                detail: "`[fallback]` names `glm/glm-4.6` and this session cannot take it.".into(),
                ts: 200,
            },
        ];
        let (n, ts) = latest_filed(&filed).expect("the park is the newest thing that stands");
        assert_eq!(n.code, "limit_park");
        assert_eq!(ts, 100, "the remark at 200 was passed over");
    }

    #[test]
    fn a_detail_of_a_shape_not_read_keeps_its_first_clause() {
        let n = notice_of(&warn("limit_park", "something the head has never read."))
            .expect("a limit warning is still a notice");
        assert_eq!(n.text, "something the head has never read");
        assert!(n.model.is_empty(), "the sentence named no model");
    }

    #[test]
    fn the_troubles_are_one_notice_per_episode_and_a_spent_account_is_an_error() {
        let s = notice_of(&trouble(
            "stall",
            "glm/glm-5.4",
            "nothing came back for 90s",
            1,
        ))
        .expect("a stall is a notice");
        assert_eq!(s.code, "provider_stall");
        assert_eq!(s.level, WARN);
        assert_eq!(
            s.text,
            "glm/glm-5.4 has gone quiet - nothing came back for 90s"
        );
        assert_eq!(s.model, "glm/glm-5.4");
        assert!(
            notice_of(&trouble("stall", "glm/glm-5.4", "still quiet", 2)).is_none(),
            "the ladder repeats the event; the notice is the episode's, not the attempt's"
        );
        let q = notice_of(&trouble("quota", "glm/glm-5.4", "insufficient credit", 1))
            .expect("a spent account is a notice");
        assert_eq!(q.code, "provider_quota");
        assert_eq!(q.level, ERROR);
        assert_eq!(q.text, "glm/glm-5.4: insufficient credit");
    }

    #[test]
    fn a_trouble_that_moved_the_session_is_said_by_the_move_and_not_twice() {
        let e = SessionEvent::ProviderTrouble {
            kind: "timeout".into(),
            model: "glm/glm-5.4".into(),
            detail: "timed out".into(),
            reset_ms: None,
            count: 1,
            switched_to: Some("deepseek/deepseek-flash".into()),
        };
        assert!(notice_of(&e).is_none(), "`model_fallback` is the one row");
    }

    #[test]
    fn the_retry_line_is_said_only_when_it_ends() {
        let running = SessionEvent::ModelRetry {
            host: "api.glm.ai".into(),
            attempts: 3,
            said: "retrying: 3 attempts, 429 rate limited, 41s".into(),
            log: Vec::new(),
            ended: None,
            gone: false,
        };
        assert!(notice_of(&running).is_none(), "the line is still going");
        let back = SessionEvent::ModelRetry {
            host: "api.glm.ai".into(),
            attempts: 3,
            said: "retrying: 3 attempts, 429 rate limited, 41s".into(),
            log: Vec::new(),
            ended: None,
            gone: true,
        };
        let n = notice_of(&back).expect("the recovery is said");
        assert_eq!(n.level, INFO);
        assert_eq!(n.code, "model_retry");
        assert_eq!(n.text, "the endpoint at api.glm.ai answers again");
    }

    #[test]
    fn nothing_else_is_a_notice_and_the_spent_ladder_is_an_error() {
        let n = notice_of(&warn(
            "model_endpoint_retry",
            "the waits are spent. Trying again in 60s.",
        ))
        .expect("the red half of the wait is said");
        assert_eq!(n.level, ERROR);
        assert_eq!(n.text, "the waits are spent");
        for quiet in [
            warn("auto_compact", "folded 40 rows"),
            warn("turn_failed", "the provider refused the prompt"),
            SessionEvent::Delta {
                turn_id: "t1".into(),
                target: letibot_sessionlog::event::DeltaTarget::Text,
                text: "hi".into(),
            },
        ] {
            assert!(notice_of(&quiet).is_none(), "{quiet:?} is no notice");
        }
    }

    #[test]
    fn the_newest_filed_warning_wins_and_a_lift_outranks_the_trouble_it_ends() {
        let filed = vec![
            Warned {
                code: "limit_park".into(),
                detail: "glm/glm-5.4 said `429`, so this session is parked until 07:15. Nothing \
                         is lost."
                    .into(),
                ts: 100,
            },
            Warned {
                code: "auto_compact".into(),
                detail: "folded".into(),
                ts: 200,
            },
        ];
        let (n, ts) = latest_filed(&filed).expect("the park is the newest warning worth saying");
        assert_eq!(ts, 100);
        assert_eq!(n.code, "limit_park");
        let lifted = vec![Warned {
            code: "limit_resumed".into(),
            detail: "the limit on glm/glm-5.4 lifted, so the turn it stopped goes on".into(),
            ts: 300,
        }];
        let (n, _) = latest_filed(&lifted).expect("a lift is still the newest fact");
        assert_eq!(
            n.effect(),
            Effect::Lift,
            "the caller takes the notice down on a lift"
        );
        assert!(latest_filed(&[]).is_none());
    }

    #[test]
    fn a_deadline_notice_says_whether_the_turn_started_and_what_holds_it() {
        use letibot_sessionlog::activity::Waiting;

        let quiet = no_reply_notice(std::time::Duration::from_secs(120), false, &Activity::Quiet);
        assert_eq!(quiet.code, "completion_no_reply");
        assert_eq!(quiet.level, "warn");
        assert!(
            quiet.text.contains("has not started a turn"),
            "{}",
            quiet.text
        );
        assert!(!quiet.text.contains("waiting on"), "{}", quiet.text);

        let held = Activity::of(vec![Waiting::Ask("adj-s1-0001".into())]);
        let waiting = no_reply_notice(std::time::Duration::from_secs(120), false, &held);
        assert!(
            waiting.text.contains("waiting on: ask adj-s1-0001"),
            "{}",
            waiting.text
        );

        let started = no_reply_notice(
            std::time::Duration::from_secs(120),
            true,
            &Activity::of(vec![Waiting::Turn]),
        );
        assert!(
            started.text.contains("the turn started"),
            "{}",
            started.text
        );
    }

    #[test]
    fn a_notice_block_is_one_fenced_json_object_and_nothing_beside_it() {
        let n = Notice {
            level: WARN,
            code: "provider_stall".into(),
            text: "glm/glm-5.4 has gone quiet".into(),
            model: "glm/glm-5.4".into(),
            follow: None,
            action: None,
        };
        let block = notice_block(&n, 250, &notice_id(&n.code, 1_700_000_000_000), "s-1");
        let body = block
            .strip_prefix("```letibot-notice\n")
            .and_then(|b| b.strip_suffix("\n```"))
            .expect("one fenced block, nothing beside it");
        let v: Value = serde_json::from_str(body).expect("the body is json");
        assert_eq!(v["level"], "warn");
        assert_eq!(v["code"], "provider_stall");
        assert_eq!(v["text"], "glm/glm-5.4 has gone quiet");
        assert_eq!(v["model"], "glm/glm-5.4");
        assert_eq!(v["since_ms"], 250);
        assert_eq!(
            v["id"], "provider_stall@1700000000000",
            "a client dismisses the notice by its id, which does not move while the event stands"
        );
        assert!(v.get("follow").is_none(), "a trouble names no follow route");
        assert!(v.get("action").is_none(), "a trouble offers no tap");
    }

    /// R734: a turn that outlived the completion stream ends with an info notice that says it is
    /// still working and names the route to pick the rest up; it is a remark, never a lift.
    #[test]
    fn a_timed_out_turn_says_it_continues_and_names_the_follow_route() {
        let n = turn_continues_notice();
        assert_eq!(n.level, INFO);
        assert_eq!(n.code, "turn_continues");
        assert_eq!(n.effect(), Effect::Remark);
        let v = n.body(1800, "turn_continues@1", "s-1");
        assert_eq!(v["follow"]["method"], "POST");
        assert_eq!(v["follow"]["path"], "/v1/chat/completions");
        assert_eq!(v["follow"]["body"]["stream"], true);
        assert_eq!(v["follow"]["body"]["letibot"]["follow"], true);
    }

    /// An event with no stamp says no age: `0`, not the milliseconds since the epoch that a chat
    /// drew as "since 20811d". A stamp from the future is no age either.
    #[test]
    fn an_unstamped_event_has_no_age() {
        let now = 1_798_000_000_000;
        assert_eq!(age_ms(0, now), 0);
        assert_eq!(age_ms(now - 90_000, now), 90_000);
        assert_eq!(age_ms(now + 5, now), 0);
    }

    /// R737: the recovery offer after a self-hosted door came back carries one tap - the verb
    /// route's `/retry` for this session - and the ending that preceded it carries the same tap.
    #[test]
    fn a_door_that_comes_back_offers_one_retry_and_the_ending_carries_it_too() {
        let back = notice_of(&warn(
            "provider_back",
            "the model server for local at 127.0.0.1:8080 answers again",
        ))
        .expect("a recovery is a notice");
        assert_eq!(back.level, WARN);
        assert_eq!(
            back.effect(),
            Effect::Trouble,
            "the offer stands until answered"
        );
        assert_eq!(back.action, Some(Action::RETRY));
        let v = back.body(500, "provider_back@1", "s-42");
        assert_eq!(v["action"]["id"], "retry");
        assert_eq!(v["action"]["label"], "Resume the turn");
        assert_eq!(v["action"]["method"], "POST");
        assert_eq!(v["action"]["path"], "/v1/sessions/s-42/verb");
        assert_eq!(v["action"]["body"]["line"], "/retry");
        let down = notice_of(&warn(
            "self_door_down",
            "local at 127.0.0.1:8080: connection refused - the model server is not running. \
             tried 4 times over 1h, then gave up; the session keeps watching for it and `/retry` \
             asks again when it is back",
        ))
        .expect("the ending is a notice");
        assert_eq!(down.level, ERROR);
        assert_eq!(down.action, Some(Action::RETRY));
        let waiting = notice_of(&warn(
            "self_door_waiting",
            "the model server at 127.0.0.1:8080 is not answering; waiting for it to come back",
        ))
        .expect("the wait is a notice");
        assert_eq!(waiting.level, WARN);
        assert!(waiting.action.is_none());
        let lift = notice_of(&warn(
            "self_door_back",
            "the model server for local at 127.0.0.1:8080 answers again; the turn goes on.",
        ))
        .expect("the lift is a notice");
        assert_eq!(lift.effect(), Effect::Lift);
    }
}
