//! The provider notice: what the daemon says about its own trouble, in the chat's text.
//!
//! The lines are the TUI's, read off the one model both heads share
//! ([`letibot_sessionlog::notice`]): a waiting row, a limit line and a retry row stand and lift
//! on the same events, in the same order, for a chat and for a screen. A chat has no status line,
//! so each event rides the completion's stream as one fenced block of its own, and the line that
//! still stands is what `GET /v1/sessions/{model}/status` answers with. A notice never ends the
//! stream and never enters the model's context: it is said to the person reading the chat, and
//! the turn goes on underneath it.
//!
//! The sentences are the log's: [`letibot_sessionlog::warning::limit_words`] is the one spelling
//! the TUI draws its own lines from, so the two heads say one thing about one event.

use letibot_sessionlog::activity::Activity;
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::notice::{Feed, Line, Note as LineNote, Shown, Step};
use letibot_sessionlog::view::Warned;
use letibot_sessionlog::warning::limit_words;
use letibot_wire::contract::{Described, NoticeAction, NoticeFollow};
use serde_json::{Value, json};

/// The fence a notice travels in. A client that does not know it still sees a json code block.
pub use letibot_wire::fence::NOTICE as NOTICE_FENCE;

/// The three registers a chip is drawn in. This is the CHAT's, not the log's:
/// [`letibot_sessionlog::warning::Class`] says how a row is drawn in the conversation's margin,
/// where a handled wait is dim housekeeping; a chat head has no other channel for the fact, so a
/// standing line is a `warn`, a note the log files is `info` unless it is a failure, and only a
/// failure is an `error`.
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
    /// The route a chat calls to pick a turn up again, on the one notice about a turn that
    /// outlived its completion stream. Additive: every other notice leaves it out.
    pub follow: Option<Follow>,
    /// The one tap a recovery offer carries - `/retry` through the verb route. Additive:
    /// every other notice leaves it out.
    pub action: Option<Action>,
    /// What it does to the chip the standing line holds.
    pub effect: Effect,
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
    /// The offer after a self-hosted door came back. One tap, and the daemon never resumes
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
        self.effect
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

/// The completion's own ending when the turn it asked for has not answered by the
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
        effect: Effect::Trouble,
    }
}

/// The completion's own ending when the turn it follows outlived the stream's deadline. The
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
        effect: Effect::Remark,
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

/// The session was stopped when the chat spoke, and this completion woke it. `info`: nothing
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
        effect: Effect::Remark,
    }
}

/// What a notice does to the chip that holds the standing line. Every notice is said in the
/// stream; only a line's stand and its lift are remembered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// A line of trouble stands: the chip holds it until the line comes down.
    Trouble,
    /// A line came down: it takes that standing notice down instead of replacing it.
    Lift,
    /// A note beside the conversation: news for the person reading, but it neither raises a chip
    /// nor takes a standing line down.
    Remark,
}

/// The notice this event is worth, or `None` for one the chat has no business showing: a trouble
/// the retry row already says, the ladder's live line while it runs, and every event that is not
/// trouble at all.
pub fn notice_of(event: &SessionEvent, ts: u64) -> Option<Notice> {
    match letibot_sessionlog::notice::shown(event, ts) {
        Step::Stand(s) => Some(standing(&s)),
        Step::Lift(Line::Retrying) => lift_retry(event),
        Step::Lift(Line::Waiting) => lift_wait(event),
        Step::Lift(Line::Limit) => None,
        Step::Note(n) => Some(noted(&n)),
        Step::Nothing => None,
    }
}

/// A line that stands: the chip holds it. `warn` whatever the line is, since the session is
/// working through it and the sentence says which line it is.
pub fn standing(s: &Shown) -> Notice {
    Notice {
        level: WARN,
        code: s.code.clone(),
        text: s.text.clone(),
        model: s.model.clone(),
        follow: None,
        action: None,
        effect: Effect::Trouble,
    }
}

/// The retry row's own ending: the endpoint answers again. `info`: a recovered retry is not a
/// finding.
fn lift_retry(event: &SessionEvent) -> Option<Notice> {
    let SessionEvent::ModelRetry { host, ended, .. } = event else {
        return None;
    };
    Some(Notice {
        level: INFO,
        code: "model_retry".into(),
        text: ended
            .clone()
            .unwrap_or_else(|| format!("the endpoint at {host} answers again")),
        model: String::new(),
        follow: None,
        action: None,
        effect: Effect::Lift,
    })
}

/// The waiting row's ending: the door answered, or it stayed down and the turn is parked on it. A
/// parked turn ends as a stop, which says nothing to a chat, so the park's sentence is said whole.
fn lift_wait(event: &SessionEvent) -> Option<Notice> {
    let SessionEvent::Warning { code, detail, .. } = event else {
        return None;
    };
    let parked = code == "self_door_down";
    Some(Notice {
        level: if parked { WARN } else { INFO },
        code: code.clone(),
        text: one_line(detail, if parked { 600 } else { 200 }),
        model: String::new(),
        follow: None,
        action: None,
        effect: Effect::Lift,
    })
}

/// A note the log files beside the conversation: said once, in the stream, and never the chip. A
/// failure is drawn as one, a warning (`memory_creep`: the harness measuring itself) as the middle
/// register, and the rest are `info`.
fn noted(n: &LineNote) -> Notice {
    let class = letibot_sessionlog::warning::class(&n.code);
    let level = if class.is_failure() {
        ERROR
    } else if class.is_warned() {
        WARN
    } else {
        INFO
    };
    // The recovery offer carries the one tap that resumes the turn it stopped, never a
    // replay; the sentence says the same thing in words.
    if n.code == "provider_back" {
        return Notice {
            level,
            code: n.code.clone(),
            text: format!(
                "{} - `/retry` resumes the turn it stopped",
                one_line(&n.text, 160)
            ),
            model: String::new(),
            follow: None,
            action: Some(Action::RETRY),
            effect: Effect::Remark,
        };
    }
    if n.code == "model_fallback_skip"
        && let Some((name, why)) = skipped(&n.text)
    {
        return Notice {
            level,
            code: n.code.clone(),
            text: format!("`{name}` is not a name this session can take - {why}"),
            model: name,
            follow: None,
            action: None,
            effect: Effect::Remark,
        };
    }
    // The sentence is the log's, for the shapes it reads and for the ones it does not: a detail
    // of an unknown shape keeps its first clause rather than saying nothing.
    let words = limit_words(&n.code, &n.text);
    Notice {
        level,
        code: n.code.clone(),
        text: words.text,
        model: words.model.unwrap_or_default(),
        follow: None,
        action: None,
        effect: Effect::Remark,
    }
}

/// The lines a snapshot's warnings leave standing, in order: what a head that attached mid-episode
/// draws. `turn_failed` is the ending that lifts the waiting line; the rest go through the one
/// model, as they do live.
pub fn feed_from_warnings(warnings: &[Warned]) -> Feed {
    let mut feed = Feed::new();
    for w in warnings {
        if w.code == "turn_failed" {
            feed.lift(Line::Waiting);
            continue;
        }
        feed.apply(
            &SessionEvent::Warning {
                code: w.code.clone(),
                detail: w.detail.clone(),
                compaction: None,
            },
            w.ts,
        );
    }
    feed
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

    fn retry(attempts: u32, ended: Option<&str>, gone: bool) -> SessionEvent {
        SessionEvent::ModelRetry {
            host: "api.glm.ai".into(),
            attempts,
            said: "retrying: 3 attempts, 429 rate limited, 41s".into(),
            log: Vec::new(),
            ended: ended.map(str::to_string),
            gone,
            next_ms: None,
        }
    }

    #[test]
    fn a_move_is_said_in_the_log_s_words_and_names_the_model_that_answers() {
        let n = notice_of(
            &warn(
                "model_fallback",
                "[fallback] glm/glm-5.4 reset 07:15:00 UTC is past wait_if_within 5m - on \
                 deepseek/deepseek-flash until then.",
            ),
            1,
        )
        .expect("a move is a notice");
        assert_eq!(n.code, "model_fallback");
        assert_eq!(n.level, WARN);
        assert_eq!(n.effect(), Effect::Trouble, "the limit line stands");
        assert_eq!(
            n.text,
            "glm/glm-5.4 hit its limit (resets 07:15:00 UTC) - now on deepseek/deepseek-flash"
        );
        assert_eq!(n.model, "deepseek/deepseek-flash");
    }

    #[test]
    fn a_park_and_its_lift_are_the_one_limit_line_the_tui_draws() {
        let p = notice_of(
            &warn(
                "limit_park",
                "glm/glm-5.4 said `rate limit exceeded`, so this session is parked until \
                 07:15:00 UTC. Nothing is lost.",
            ),
            1,
        )
        .expect("a park is a notice");
        assert_eq!(p.level, WARN);
        assert_eq!(p.code, "limit_park");
        assert_eq!(
            p.text,
            "glm/glm-5.4 hit its limit - parked until 07:15:00 UTC"
        );
        assert_eq!(p.model, "glm/glm-5.4");
        // The lift is the same line rewritten, as the TUI's notice above the composer is: it
        // stands until a turn ends after it, which the feed lifts.
        let r = notice_of(
            &warn(
                "limit_resumed",
                "the limit on glm/glm-5.4 lifted, so the turn it stopped goes on",
            ),
            2,
        )
        .expect("a lift is a notice");
        assert_eq!(r.level, WARN);
        assert_eq!(r.effect(), Effect::Trouble);
        assert_eq!(r.text, "glm/glm-5.4's limit lifted - the turn goes on");
        assert_eq!(r.model, "glm/glm-5.4");
    }

    #[test]
    fn a_skip_names_the_name_that_was_refused_and_says_the_ladder_is_trying() {
        let n = notice_of(
            &warn(
                "model_fallback_skip",
                "`[fallback]` names `glm/glm-4.6` and this session cannot take it: no key for \
                 `glm`. Trying the next name.",
            ),
            1,
        )
        .expect("a skip is a notice");
        assert_eq!(n.level, INFO, "nothing moved; the round is still going");
        assert_eq!(n.effect(), Effect::Remark);
        assert_eq!(n.model, "glm/glm-4.6");
        assert_eq!(
            n.text,
            "`glm/glm-4.6` is not a name this session can take - no key for `glm`"
        );
    }

    #[test]
    fn the_three_lines_stand_the_lifts_take_them_down_and_a_note_does_neither() {
        let waiting = notice_of(
            &warn(
                "self_door_waiting",
                "the model server for local at 127.0.0.1:8080 is not answering; waiting for it to \
                 come back",
            ),
            1,
        )
        .expect("the wait is a notice");
        assert_eq!(waiting.effect(), Effect::Trouble);
        assert_eq!(waiting.code, "self_door_waiting");
        assert_eq!(waiting.model, "local");
        let back = notice_of(
            &warn(
                "self_door_back",
                "the model server for local at 127.0.0.1:8080 answers again; the turn goes on.",
            ),
            2,
        )
        .expect("the lift is a notice");
        assert_eq!(back.effect(), Effect::Lift);
        assert_eq!(back.level, INFO);
        assert_eq!(back.code, "self_door_back");
        // A door that stayed down parks the turn, which the chat sees only as a stop: this says why.
        let parked = "local at 127.0.0.1:8080: connection refused - the model server is not \
                      running. waited 30m, so the turn is parked and goes on by itself when it is \
                      back";
        let down = notice_of(&warn("self_door_down", parked), 3).expect("the park is a notice");
        assert_eq!(down.effect(), Effect::Lift, "nothing waits in the turn now");
        assert_eq!(down.level, WARN);
        assert_eq!(down.text, parked, "the whole sentence");
        // A skip is said and then forgotten: the standing line outlives it.
        let skip = notice_of(
            &warn(
                "model_fallback_skip",
                "`[fallback]` names `glm/glm-4.6` and this session cannot take it: no key for \
                 `glm`.",
            ),
            4,
        )
        .expect("a skip is a notice");
        assert_eq!(skip.effect(), Effect::Remark);
        // So the newest thing a snapshot's warnings leave standing is still the line the skip
        // followed, not the skip.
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
        let feed = feed_from_warnings(&filed);
        let newest = feed.newest().expect("the park is the newest line standing");
        assert_eq!(newest.code, "limit_park");
        assert_eq!(newest.at_ms, 100, "the note at 200 was passed over");
    }

    #[test]
    fn a_detail_of_a_shape_not_read_keeps_its_first_clause() {
        let n = notice_of(&warn("limit_park", "something the head has never read."), 1)
            .expect("a limit warning is still a notice");
        assert_eq!(n.text, "something the head has never read");
        assert!(n.model.is_empty(), "the sentence named no model");
    }

    #[test]
    fn the_ladder_s_trouble_is_the_retry_row_s_and_a_spent_account_is_a_note() {
        // The TUI shows nothing for a stall, a timeout or a rate limit: the retry row says it.
        for kind in ["rate_limit", "timeout", "stall"] {
            assert!(
                notice_of(&trouble(kind, "glm/glm-5.4", "no byte for 90s", 1), 1).is_none(),
                "{kind} is the retry row's to say"
            );
        }
        let q = notice_of(
            &trouble("quota", "glm/glm-5.4", "insufficient credit", 1),
            2,
        )
        .expect("a spent account is a notice");
        assert_eq!(q.code, "provider_quota");
        assert_eq!(q.level, ERROR);
        assert_eq!(q.effect(), Effect::Remark, "a note beside the conversation");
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
        assert!(
            notice_of(&e, 1).is_none(),
            "`model_fallback` is the one row"
        );
    }

    #[test]
    fn the_retry_row_stands_while_it_runs_and_its_ending_lifts_it() {
        let running = notice_of(&retry(3, None, false), 10).expect("the live row is a notice");
        assert_eq!(running.level, WARN);
        assert_eq!(running.code, "model_retry");
        assert_eq!(running.effect(), Effect::Trouble);
        assert_eq!(running.text, "retrying: 3 attempts, 429 rate limited, 41s");
        assert_eq!(running.model, "api.glm.ai");
        let back = notice_of(&retry(3, None, true), 20).expect("the recovery is said");
        assert_eq!(back.level, INFO);
        assert_eq!(back.code, "model_retry");
        assert_eq!(back.effect(), Effect::Lift);
        assert_eq!(back.text, "the endpoint at api.glm.ai answers again");
        let ended = notice_of(&retry(3, Some("gave up after 3 attempts"), true), 30)
            .expect("the settled row is the lift's sentence");
        assert_eq!(ended.text, "gave up after 3 attempts");
    }

    #[test]
    fn nothing_else_is_a_notice_and_the_spent_ladder_is_an_error() {
        let n = notice_of(
            &warn(
                "model_endpoint_retry",
                "the waits are spent. Trying again in 60s.",
            ),
            1,
        )
        .expect("the red half of the wait is said");
        assert_eq!(n.level, ERROR);
        assert_eq!(n.effect(), Effect::Remark);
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
            assert!(notice_of(&quiet, 1).is_none(), "{quiet:?} is no notice");
        }
    }

    #[test]
    fn the_newest_filed_line_wins_and_a_turn_ending_takes_a_limit_line_down() {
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
        let feed = feed_from_warnings(&filed);
        let newest = feed.newest().expect("the park is the newest line standing");
        assert_eq!(newest.at_ms, 100);
        assert_eq!(newest.code, "limit_park");
        assert!(feed_from_warnings(&[]).newest().is_none());

        // A turn that ended after the lift closes the line, as the TUI's notice closes.
        let mut feed = feed_from_warnings(&[Warned {
            code: "limit_resumed".into(),
            detail: "the limit on glm/glm-5.4 lifted, so the turn it stopped goes on".into(),
            ts: 300,
        }]);
        assert_eq!(
            feed.newest().map(|s| s.code.as_str()),
            Some("limit_resumed")
        );
        feed.apply(
            &SessionEvent::TurnEnded {
                turn_id: "t1".into(),
            },
            400,
        );
        assert!(
            feed.newest().is_none(),
            "the turn's end takes the line down"
        );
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
            code: "self_door_waiting".into(),
            text: "the model server for local at 127.0.0.1:8080 is not answering".into(),
            model: "local".into(),
            follow: None,
            action: None,
            effect: Effect::Trouble,
        };
        let block = notice_block(&n, 250, &notice_id(&n.code, 1_700_000_000_000), "s-1");
        let body = block
            .strip_prefix("```letibot-notice\n")
            .and_then(|b| b.strip_suffix("\n```"))
            .expect("one fenced block, nothing beside it");
        let v: Value = serde_json::from_str(body).expect("the body is json");
        assert_eq!(v["level"], "warn");
        assert_eq!(v["code"], "self_door_waiting");
        assert_eq!(
            v["text"],
            "the model server for local at 127.0.0.1:8080 is not answering"
        );
        assert_eq!(v["model"], "local");
        assert_eq!(v["since_ms"], 250);
        assert_eq!(
            v["id"], "self_door_waiting@1700000000000",
            "a client dismisses the notice by its id, which does not move while the event stands"
        );
        assert!(v.get("follow").is_none(), "a trouble names no follow route");
        assert!(v.get("action").is_none(), "a trouble offers no tap");
    }

    /// A turn that outlived the completion stream ends with an info notice that says it is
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

    /// The recovery offer after a self-hosted door came back carries one tap - the verb
    /// route's `/retry` for this session - and the sentence names the same line.
    #[test]
    fn a_door_that_comes_back_offers_one_retry_and_the_ending_carries_it_too() {
        let back = notice_of(
            &warn(
                "provider_back",
                "the model server for local at 127.0.0.1:8080 answers again",
            ),
            1,
        )
        .expect("a recovery is a notice");
        assert_eq!(back.level, INFO);
        assert_eq!(
            back.effect(),
            Effect::Remark,
            "the offer is a note, as the TUI's card is: it stands on no line"
        );
        assert_eq!(
            back.text,
            "the model server for local at 127.0.0.1:8080 answers again - `/retry` resumes the \
             turn it stopped"
        );
        assert_eq!(back.action, Some(Action::RETRY));
        let v = back.body(500, "provider_back@1", "s-42");
        assert_eq!(v["action"]["id"], "retry");
        assert_eq!(v["action"]["label"], "Resume the turn");
        assert_eq!(v["action"]["method"], "POST");
        assert_eq!(v["action"]["path"], "/v1/sessions/s-42/verb");
        assert_eq!(v["action"]["body"]["line"], "/retry");
    }

    /// The chat's list is the TUI's list: every event goes through the one model, and the notices
    /// that stand are the model's standing lines, in the order they stand. A head that watched a
    /// sequence and one that read the same sequence from a snapshot agree.
    #[test]
    fn the_chat_s_notices_are_the_model_s_standing_lines() {
        let events = vec![
            warn(
                "self_door_waiting",
                "the model server for local at 127.0.0.1:8080 is not answering; waiting for it to \
                 come back",
            ),
            retry(1, None, false),
            warn(
                "limit_park",
                "glm/glm-5.4 said `rate limit exceeded`, so this session is parked until \
                 07:15:00 UTC. Nothing is lost.",
            ),
            SessionEvent::TurnEnded {
                turn_id: "t1".into(),
            },
            retry(2, None, true),
            warn(
                "self_door_back",
                "the model server for local at 127.0.0.1:8080 answers again; the turn goes on.",
            ),
            warn(
                "provider_back",
                "the model server for local at 127.0.0.1:8080 answers again",
            ),
            warn(
                "self_door_waiting",
                "the model server for local at 127.0.0.1:8080 is not answering",
            ),
            warn(
                "provider_answered",
                "the provider local at 127.0.0.1:8080 answers again; the trouble notice comes down.",
            ),
        ];
        let mut feed = Feed::new();
        let mut said: Vec<Notice> = Vec::new();
        for (i, e) in events.iter().enumerate() {
            let ts = 10 * (i as u64 + 1);
            let step = feed.apply(e, ts);
            let notice = notice_of(e, ts);
            if let Some(n) = &notice {
                said.push(n.clone());
            }
            match &step {
                Step::Stand(s) => {
                    let n = notice.expect("a standing line is a notice");
                    assert_eq!(n.code, s.code, "step {i}: the notice is the line's own");
                    assert_eq!(n.text, s.text, "step {i}: the same sentence");
                    assert_eq!(n.effect(), Effect::Trouble, "step {i}");
                }
                Step::Lift(l) => {
                    // The chat gets a lift for the two lines it holds; a limit line comes down on
                    // a turn's end, which is no notice.
                    let turn_end = matches!(
                        e,
                        SessionEvent::TurnEnded { .. }
                            | SessionEvent::TurnFailed { .. }
                            | SessionEvent::TurnInterrupted { .. }
                    );
                    match (l, &notice) {
                        (Line::Retrying, Some(n)) => {
                            assert_eq!(n.effect(), Effect::Lift, "step {i}");
                            assert_eq!(n.code, "model_retry", "step {i}: the retry row's lift");
                        }
                        (Line::Waiting, Some(n)) => {
                            assert_eq!(n.effect(), Effect::Lift, "step {i}");
                        }
                        (_, None) => assert!(
                            turn_end || matches!(l, Line::Limit),
                            "step {i}: {e:?} lifted {l:?} with no notice"
                        ),
                        (_, Some(n)) => {
                            panic!("step {i}: {e:?} lifted {l:?} as {n:?}")
                        }
                    }
                }
                Step::Note(_) => {
                    let n = notice.expect("a note is a notice");
                    assert_eq!(n.effect(), Effect::Remark, "step {i}");
                }
                Step::Nothing => {
                    // Nothing changed in the model. The stream may still say a lift for a line
                    // that was not standing - an info chip that takes nothing down - and nothing
                    // else.
                    if let Some(n) = &notice {
                        assert_eq!(n.effect(), Effect::Lift, "step {i}: {n:?}");
                    }
                }
            }
        }
        // The last step lifted the wait: nothing stands, and the status route answers with null.
        assert!(feed.standing().is_empty(), "{:?}", feed.standing());
        assert!(feed.newest().is_none());
        assert!(
            said.iter()
                .any(|n| n.code == "provider_back" && n.action.is_some()),
            "the offer was said: {said:?}"
        );
        // A snapshot of the same facts replays the warnings alone, as a head that attached mid
        // episode does: the turn's end that closed the limit line is no warning, so the line it
        // closed is the one thing still standing there - as the TUI's own notice is.
        let filed: Vec<Warned> = events
            .iter()
            .enumerate()
            .filter_map(|(i, e)| match e {
                SessionEvent::Warning { code, detail, .. } => Some(Warned {
                    code: code.clone(),
                    detail: detail.clone(),
                    ts: 10 * (i as u64 + 1),
                }),
                _ => None,
            })
            .collect();
        let replayed = feed_from_warnings(&filed);
        assert_eq!(
            replayed.newest().map(|s| s.code.as_str()),
            Some("limit_park"),
            "the snapshot's one standing line"
        );
    }
}
