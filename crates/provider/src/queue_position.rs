//! Queue position on a door we host: llama-server says where a streamed request stands while it
//! waits for a seat, so a long line is waited out instead of cut at the first-byte deadline and
//! sent again from the start. Every wire name of the contract lives here, so a rename is one edit.

use std::time::{Duration, Instant};

use serde_json::Value;

/// Response headers sent at admission, before the stream. Position is 1-based in arrival order;
/// 0 is a request that holds its seat and is restoring its cache.
pub const POSITION_HEADER: &str = "x-llama-queue-position";
pub const DEPTH_HEADER: &str = "x-llama-queue-depth";
/// SSE comment words: `: queued N/M`, `: restoring <tier> <done>/<total> tokens`, `: seated`.
pub const QUEUED: &str = "queued";
pub const RESTORING: &str = "restoring";
pub const SEATED: &str = "seated";
/// The trailing word of a restoring comment, optional on the wire.
pub const TOKENS: &str = "tokens";
/// `timings.queued_ms` on a final chunk or a non-streamed body.
pub const TIMINGS: &str = "timings";
pub const QUEUED_MS: &str = "queued_ms";
/// `GET /sched/eta` on a door we host: its own estimate of how long a request that arrives now
/// waits for its first token. Asked while a request sits in the line, and only while it does.
pub const ETA_PATH: &str = "/sched/eta";
/// The trailing word of a queued comment that carries the door's estimate: `: queued 3/7
/// eta_ms=12000`, the spelling the server writes. A door that says it this way is never asked: the
/// line it already sends carries the number.
pub const ETA_COMMENT: &str = "eta_ms=";
/// The shortest gap between two `GET /sched/eta` for one wait. The estimate moves on the door's
/// turn clock, not on the beat its queue position arrives on, and every ask is a request to a box
/// that is already busy.
pub const ETA_ASK: Duration = Duration::from_secs(3);

/// The io kind of a connection lost before the answer was whole, in the queue or later. The retry
/// ladder sends it again.
pub const LOST_KIND: std::io::ErrorKind = std::io::ErrorKind::ConnectionAborted;

/// Whether a failure is a lost connection, read off the kind alone.
pub fn is_lost(kind: std::io::ErrorKind) -> bool {
    kind == LOST_KIND
}

/// One thing the door said about where the request stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    Queued {
        position: u64,
        depth: Option<u64>,
        /// The door's estimate of the wait to the first token, in ms: from its own comment, or
        /// from the `GET /sched/eta` asked while this request stood in the line.
        eta_ms: Option<u64>,
    },
    Restoring {
        tier: String,
        done: u64,
        total: u64,
    },
    Seated,
}

impl Seen {
    /// The line a head shows: `queued #3 of 7`, `restoring 41k/137k tokens`, `seated`.
    pub fn said(&self) -> String {
        match self {
            Seen::Queued {
                position,
                depth: Some(d),
                ..
            } => format!("{QUEUED} #{position} of {d}"),
            Seen::Queued { position, .. } => format!("{QUEUED} #{position}"),
            Seen::Restoring { total: 0, .. } => RESTORING.to_string(),
            Seen::Restoring { done, total, .. } => {
                format!("{RESTORING} {}/{} {TOKENS}", short(*done), short(*total))
            }
            Seen::Seated => SEATED.to_string(),
        }
    }
}

/// `41k`, `1.2M`, `950`.
pub fn short(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{}k", n / 1_000),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// What the provider tells the daemon: the door, and what it said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub host: String,
    pub seen: Seen,
}

/// The admission headers, when the door sent a position.
pub fn from_headers(position: Option<&str>, depth: Option<&str>) -> Option<Seen> {
    let position = position?.trim().parse().ok()?;
    if position == 0 {
        return Some(Seen::Restoring {
            tier: String::new(),
            done: 0,
            total: 0,
        });
    }
    Some(Seen::Queued {
        position,
        depth: depth.and_then(|d| d.trim().parse().ok()),
        eta_ms: None,
    })
}

/// An SSE comment line (`: ...`) as a queue signal. Anything else, comment or not, is `None`.
pub fn comment(line: &str) -> Option<Seen> {
    let mut words = line.strip_prefix(':')?.split_whitespace();
    match words.next()? {
        QUEUED => {
            let (p, d) = fraction(words.next()?)?;
            Some(Seen::Queued {
                position: p,
                depth: d,
                eta_ms: eta_word(&mut words),
            })
        }
        RESTORING => {
            let tier = words.next()?.to_string();
            let (done, total) = fraction(words.next()?)?;
            Some(Seen::Restoring {
                tier,
                done,
                total: total?,
            })
        }
        SEATED => Some(Seen::Seated),
        _ => None,
    }
}

/// `N/M` or a bare `N`.
fn fraction(word: &str) -> Option<(u64, Option<u64>)> {
    match word.split_once('/') {
        Some((a, b)) => Some((a.parse().ok()?, Some(b.parse().ok()?))),
        None => Some((word.parse().ok()?, None)),
    }
}

/// The `eta_ms=<ms>` a queued comment may end with, from whatever words follow the place. `-1` is
/// the door's word for "no estimate", and so is anything that is not a number: the rest of the
/// comment still stands.
fn eta_word(words: &mut std::str::SplitWhitespace<'_>) -> Option<u64> {
    let rest = words.next()?.strip_prefix(ETA_COMMENT)?;
    match rest.parse::<i64>() {
        Ok(ms) if ms >= 0 => Some(ms as u64),
        _ => None,
    }
}

/// The body of `GET /sched/eta`: the estimate, when the door says it has one. `known` is the
/// door's own word for "this is an estimate and not a guess of nothing"; a door that answers the
/// route without the field is believed.
pub fn eta_of(body: &Value) -> Option<u64> {
    let known = body.get("known").and_then(Value::as_bool).unwrap_or(true);
    if !known {
        return None;
    }
    body.get("eta_ms").and_then(Value::as_u64)
}

/// The prompt size to ask the door's estimate about, from the serialised request: this tree's
/// four-bytes-a-token rule, the same one the daemon's own prompt count falls back to.
pub fn prompt_tokens(payload_bytes: usize) -> u64 {
    (payload_bytes / 4) as u64
}

/// `timings.queued_ms` from a chunk or a whole body.
pub fn queued_ms_of(body: &Value) -> Option<u64> {
    body.get(TIMINGS)?.get(QUEUED_MS)?.as_u64()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    Silent,
    Queued {
        position: u64,
        depth: Option<u64>,
        eta_ms: Option<u64>,
    },
    Restoring {
        tier: String,
        done: u64,
    },
    Seated,
}

/// One request's wait, from the response head on. It has no bound, whether the line moves or stands
/// still: a door that is gone is told by its health, not by its queue.
#[derive(Debug)]
pub struct Wait {
    started: Instant,
    phase: Phase,
    since: Instant,
    max_position: u64,
    queued: Duration,
    restoring: Duration,
    seated_at: Option<Instant>,
    tier: Option<String>,
    server_queued_ms: Option<u64>,
}

impl Wait {
    pub fn new(now: Instant) -> Wait {
        Wait {
            started: now,
            phase: Phase::Silent,
            since: now,
            max_position: 0,
            queued: Duration::ZERO,
            restoring: Duration::ZERO,
            seated_at: None,
            tier: None,
            server_queued_ms: None,
        }
    }

    /// Take one signal. `true` when a head should be told: anything changed, depth included.
    pub fn observe(&mut self, seen: &Seen, now: Instant) -> bool {
        let next = match seen {
            Seen::Queued {
                position,
                depth,
                eta_ms,
            } => Phase::Queued {
                position: *position,
                depth: *depth,
                // A place restated without an estimate does not take the one we asked for down:
                // the door's comment and our own `GET /sched/eta` say the same fact at different
                // beats, and a number that blinks is worse than a number that lags.
                eta_ms: eta_ms.or(self.eta()),
            },
            Seen::Restoring { tier, done, .. } => Phase::Restoring {
                tier: tier.clone(),
                done: *done,
            },
            Seen::Seated => Phase::Seated,
        };
        if next == self.phase {
            return false;
        }
        if std::mem::discriminant(&self.phase) != std::mem::discriminant(&next) {
            self.close(now);
        }
        match &next {
            Phase::Queued { position, .. } => {
                self.max_position = self.max_position.max(*position);
            }
            Phase::Restoring { tier, .. } => self.tier = Some(tier.clone()),
            Phase::Seated => {
                self.seated_at.get_or_insert(now);
            }
            Phase::Silent => {}
        }
        self.phase = next;
        true
    }

    fn close(&mut self, now: Instant) {
        let spent = now.saturating_duration_since(self.since);
        match self.phase {
            Phase::Queued { .. } => self.queued += spent,
            Phase::Restoring { .. } => self.restoring += spent,
            _ => {}
        }
        self.since = now;
    }

    pub fn note_server_queued_ms(&mut self, ms: u64) {
        self.server_queued_ms = Some(ms);
    }

    /// The estimate the head last read for this request, `None` when it is not in the line.
    pub fn eta(&self) -> Option<u64> {
        match &self.phase {
            Phase::Queued { eta_ms, .. } => *eta_ms,
            _ => None,
        }
    }

    /// The door's estimate moved on its own - the answer to our own `GET /sched/eta`. This
    /// request's place with the new number on it, or `None` when it is no longer standing in line,
    /// which is the door's answer beating ours to the seat.
    pub fn eta_said(&mut self, ms: u64) -> Option<Seen> {
        match &mut self.phase {
            Phase::Queued {
                position,
                depth,
                eta_ms,
            } => {
                // The door is asked on a beat and its number usually has not moved; a head told the
                // same number twice has nothing new to draw.
                if *eta_ms == Some(ms) {
                    return None;
                }
                *eta_ms = Some(ms);
                Some(Seen::Queued {
                    position: *position,
                    depth: *depth,
                    eta_ms: Some(ms),
                })
            }
            _ => None,
        }
    }

    /// The door said anything of this contract.
    pub fn signalled(&self) -> bool {
        self.phase != Phase::Silent || self.server_queued_ms.is_some()
    }

    /// Queued or restoring: no seat yet, and no first byte owed.
    pub fn waiting(&self) -> bool {
        matches!(self.phase, Phase::Queued { .. } | Phase::Restoring { .. })
    }

    pub fn seated(&self) -> bool {
        self.phase == Phase::Seated
    }

    /// When the answer's own clock starts: the seat, else the response head.
    pub fn answer_from(&self) -> Instant {
        self.seated_at.unwrap_or(self.started)
    }

    /// Where the request stands, as a failure says it.
    fn at(&self) -> String {
        match &self.phase {
            Phase::Queued {
                position,
                depth: Some(d),
                ..
            } => format!("at #{position} of {d}"),
            Phase::Queued { position, .. } => format!("at #{position}"),
            Phase::Restoring { tier, done } => format!("restoring from {tier} at {}", short(*done)),
            _ => "waiting".into(),
        }
    }

    /// The sentence a connection lost in the queue fails with.
    pub fn lost_said(&self, why: &str) -> String {
        format!(
            "the connection was lost while the door held the request in its queue {}: {why}",
            self.at()
        )
    }

    /// The round's record, once it is over.
    pub fn report(mut self, host: &str, outcome: &'static str, now: Instant) -> Report {
        self.close(now);
        Report {
            host: host.to_string(),
            outcome,
            queued_ms: self.queued.as_millis() as u64,
            restore_ms: self.restoring.as_millis() as u64,
            seat_ms: self
                .seated_at
                .map(|s| s.saturating_duration_since(self.started).as_millis() as u64),
            max_position: self.max_position,
            tier: self.tier,
            server_queued_ms: self.server_queued_ms,
        }
    }
}

/// One request's queue wait, for the metrics row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub host: String,
    /// `answered`, `lost` or `failed`.
    pub outcome: &'static str,
    pub queued_ms: u64,
    pub restore_ms: u64,
    /// From the response head to `: seated`; `None` when no seat was announced.
    pub seat_ms: Option<u64>,
    pub max_position: u64,
    pub tier: Option<String>,
    /// The server's own `timings.queued_ms`.
    pub server_queued_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_parse_and_others_do_not() {
        assert_eq!(
            comment(": queued 3/7"),
            Some(Seen::Queued {
                position: 3,
                depth: Some(7),
                eta_ms: None
            })
        );
        assert_eq!(
            comment(":queued 2"),
            Some(Seen::Queued {
                position: 2,
                depth: None,
                eta_ms: None
            })
        );
        // The door's own estimate, on the line it already sends: nothing is polled for it. This is
        // the spelling the server writes (`server-context.cpp`, s9), `-1` being its word for "I do
        // not know".
        assert_eq!(
            comment(": queued 3/7 eta_ms=12000"),
            Some(Seen::Queued {
                position: 3,
                depth: Some(7),
                eta_ms: Some(12_000)
            })
        );
        assert_eq!(
            comment(": queued 2 eta_ms=0"),
            Some(Seen::Queued {
                position: 2,
                depth: None,
                eta_ms: Some(0)
            })
        );
        assert_eq!(
            comment(": queued 3/7 eta_ms=-1"),
            Some(Seen::Queued {
                position: 3,
                depth: Some(7),
                eta_ms: None
            }),
            "-1 is the door saying it has no estimate, not a wait of minus one millisecond"
        );
        // A number the door could not say does not take the place it could say down.
        assert_eq!(
            comment(": queued 3/7 eta_ms=soon"),
            Some(Seen::Queued {
                position: 3,
                depth: Some(7),
                eta_ms: None
            })
        );
        // The other word, which no door writes: still not an estimate.
        assert_eq!(
            comment(": queued 3/7 eta 12000"),
            Some(Seen::Queued {
                position: 3,
                depth: Some(7),
                eta_ms: None
            })
        );
        assert_eq!(
            comment(": restoring disk 41000/137000 tokens"),
            Some(Seen::Restoring {
                tier: "disk".into(),
                done: 41_000,
                total: 137_000
            })
        );
        assert_eq!(comment(": seated"), Some(Seen::Seated));
        assert_eq!(comment(": ping"), None);
        assert_eq!(comment(": queued x/7"), None);
        assert_eq!(comment("data: {}"), None);
        assert_eq!(
            from_headers(Some("4"), Some("9")),
            Some(Seen::Queued {
                position: 4,
                depth: Some(9),
                eta_ms: None
            })
        );
        assert_eq!(from_headers(None, Some("9")), None);
        assert_eq!(
            from_headers(Some("0"), Some("3"))
                .map(|s| s.said())
                .as_deref(),
            Some("restoring")
        );
    }

    /// The shape `GET /sched/eta` answers with, as the door said it on 2026-12-31 (`lu1:18091`).
    #[test]
    fn the_eta_answer_is_read_and_a_door_that_has_no_estimate_is_not_invented_one() {
        let body = |known: bool, eta: Option<u64>| {
            let mut v = serde_json::json!({
                "known": known,
                "wait_ms": 160124, "wait_seat_ms": 160124, "wait_cells_ms": 0,
                "restore_ms": 0, "prefill_ms": 0, "fixed_ms": 0,
                "ahead": 2, "n": 0, "d": 0, "src": "none",
                "seats": 6, "running": 5, "waiting": 2, "gate": 0,
                "cells_free": 166369, "prefill_tps": 560.5, "restore_tps": 68312.4,
                "turn_ms": 73761, "age_ms": 102
            });
            match eta {
                Some(ms) => {
                    v["eta_ms"] = serde_json::json!(ms);
                }
                None => {
                    v.as_object_mut().unwrap().remove("eta_ms");
                }
            }
            v
        };
        assert_eq!(eta_of(&body(true, Some(160_124))), Some(160_124));
        assert_eq!(
            eta_of(&body(false, Some(1_000))),
            None,
            "no estimate to tell"
        );
        assert_eq!(eta_of(&body(true, None)), None, "no number to tell");
        // A door that answers the route without saying whether it knows is believed.
        assert_eq!(eta_of(&serde_json::json!({"eta_ms": 7})), Some(7));
        assert_eq!(eta_of(&serde_json::json!({})), None);
        assert_eq!(
            eta_of(&serde_json::json!({"known": true, "eta_ms": 1.5})),
            None,
            "a fraction is not a millisecond count"
        );
        assert_eq!(prompt_tokens(4000), 1000);
        assert_eq!(prompt_tokens(3), 0);
    }

    #[test]
    fn the_head_line_reads_as_the_operator_asked() {
        let q = Seen::Queued {
            position: 3,
            depth: Some(7),
            eta_ms: None,
        };
        assert_eq!(q.said(), "queued #3 of 7");
        // The estimate is the head's to draw beside the place, not part of the door's line.
        let with_eta = Seen::Queued {
            position: 3,
            depth: Some(7),
            eta_ms: Some(12_000),
        };
        assert_eq!(with_eta.said(), "queued #3 of 7");
        let r = Seen::Restoring {
            tier: "ram".into(),
            done: 41_000,
            total: 137_000,
        };
        assert_eq!(r.said(), "restoring 41k/137k tokens");
    }

    /// An estimate the door did not send with its place - the answer to our own `GET /sched/eta`
    /// - is told once per number, and a place restated without one keeps it.
    #[test]
    fn an_estimate_we_asked_for_is_told_once_per_number_and_kept_across_the_beats() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut w = Wait::new(t0);
        let q = |p, d| Seen::Queued {
            position: p,
            depth: Some(d),
            eta_ms: None,
        };
        assert!(w.observe(&q(4, 9), t0));
        assert_eq!(w.eta(), None);
        assert_eq!(
            w.eta_said(12_000),
            Some(Seen::Queued {
                position: 4,
                depth: Some(9),
                eta_ms: Some(12_000)
            })
        );
        assert_eq!(w.eta(), Some(12_000));
        // The door restates the place on its own beat: the number stands, and nothing is re-told.
        assert!(!w.observe(&q(4, 9), at(1)));
        assert_eq!(w.eta(), Some(12_000));
        // The line moves: the place changes, and the estimate rides along rather than blinking.
        assert!(
            w.observe(&q(3, 9), at(2)),
            "the place moved, so the head is told"
        );
        assert_eq!(
            w.eta_said(9_000),
            Some(Seen::Queued {
                position: 3,
                depth: Some(9),
                eta_ms: Some(9_000)
            })
        );
        assert!(w.observe(&Seen::Seated, at(3)));
        assert_eq!(
            w.eta_said(1_000),
            None,
            "the request has its seat: there is no wait to estimate"
        );
        assert_eq!(w.eta(), None);
    }

    #[test]
    fn a_wait_is_told_once_per_change_and_reported_whole() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut w = Wait::new(t0);
        let q = |p, d| Seen::Queued {
            position: p,
            depth: Some(d),
            eta_ms: None,
        };
        assert!(w.observe(&q(5, 5), t0));
        assert!(w.observe(&q(4, 5), at(8)));
        assert!(!w.observe(&q(4, 5), at(3_000)), "a place restated");
        assert!(w.waiting());
        // The line grows behind us.
        assert!(w.observe(&q(4, 9), at(3_500)));
        let r = |d| Seen::Restoring {
            tier: "disk".into(),
            done: d,
            total: 100,
        };
        assert!(w.observe(&r(10), at(3_600)));
        assert!(w.observe(&r(20), at(3_610)));
        assert!(w.observe(&Seen::Seated, at(3_620)));
        assert!(!w.waiting());
        let r = w.report("h:1", "answered", at(3_630));
        assert_eq!(r.max_position, 5);
        assert_eq!(r.queued_ms, 3_600_000);
        assert_eq!(r.restore_ms, 20_000);
        assert_eq!(r.seat_ms, Some(3_620_000));
        assert_eq!(r.tier.as_deref(), Some("disk"));
    }
}
