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

/// How long a queue may stand still before the wait is reported as stalled.
pub const DEFAULT_STALL: Duration = Duration::from_secs(300);

/// The stall bound in force: `stall`, never below the door's first-byte deadline. Zero stays zero,
/// which waits for ever.
pub fn stall_bound(stall: Duration, first_byte: Duration) -> Duration {
    if stall.is_zero() {
        return stall;
    }
    stall.max(first_byte)
}

/// The io kind a stalled queue fails with. Not `TimedOut`: the ladder re-sends a timeout, and a
/// re-send joins the back of the line it was stalled in.
pub const STALL_KIND: std::io::ErrorKind = std::io::ErrorKind::ResourceBusy;

/// Whether a failure is a stalled queue, read off the kind alone.
pub fn is_stall(kind: std::io::ErrorKind) -> bool {
    kind == STALL_KIND
}

/// One thing the door said about where the request stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    Queued { position: u64, depth: Option<u64> },
    Restoring { tier: String, done: u64, total: u64 },
    Seated,
}

impl Seen {
    /// The line a head shows: `queued #3 of 7`, `restoring 41k/137k tokens`, `seated`.
    pub fn said(&self) -> String {
        match self {
            Seen::Queued {
                position,
                depth: Some(d),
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

/// `timings.queued_ms` from a chunk or a whole body.
pub fn queued_ms_of(body: &Value) -> Option<u64> {
    body.get(TIMINGS)?.get(QUEUED_MS)?.as_u64()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    Silent,
    Queued { position: u64, depth: Option<u64> },
    Restoring { tier: String, done: u64 },
    Seated,
}

/// One request's wait, from the response head on. Decides which bound is in force: none of these
/// signals is today's stream, a moving queue has no bound, a still one stalls after `stall`.
#[derive(Debug)]
pub struct Wait {
    stall: Duration,
    started: Instant,
    phase: Phase,
    moved_at: Instant,
    since: Instant,
    max_position: u64,
    queued: Duration,
    restoring: Duration,
    seated_at: Option<Instant>,
    tier: Option<String>,
    server_queued_ms: Option<u64>,
}

impl Wait {
    /// `stall` zero waits on a still queue for ever.
    pub fn new(stall: Duration, now: Instant) -> Wait {
        Wait {
            stall,
            started: now,
            phase: Phase::Silent,
            moved_at: now,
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
            Seen::Queued { position, depth } => Phase::Queued {
                position: *position,
                depth: *depth,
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
        // Only progress counts as movement: a line growing behind us does not bring a seat nearer.
        let moved = match (&self.phase, &next) {
            (Phase::Queued { position: a, .. }, Phase::Queued { position: b, .. }) => a != b,
            (Phase::Restoring { tier: a, done: x }, Phase::Restoring { tier: b, done: y }) => {
                a != b || x != y
            }
            _ => true,
        };
        if std::mem::discriminant(&self.phase) != std::mem::discriminant(&next) {
            self.close(now);
        }
        match &next {
            Phase::Queued { position, .. } => self.max_position = self.max_position.max(*position),
            Phase::Restoring { tier, .. } => self.tier = Some(tier.clone()),
            Phase::Seated => {
                self.seated_at.get_or_insert(now);
            }
            Phase::Silent => {}
        }
        if moved {
            self.moved_at = now;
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

    /// Still in line and nothing moved for the stall bound.
    pub fn stalled(&self, now: Instant) -> bool {
        self.waiting()
            && !self.stall.is_zero()
            && now.saturating_duration_since(self.moved_at) >= self.stall
    }

    /// How long nothing has moved.
    pub fn still_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.moved_at)
    }

    /// Where the request stands: `queued #3 of 7`, `restoring from disk at 41k`.
    pub fn place_said(&self) -> String {
        match &self.phase {
            Phase::Queued {
                position,
                depth: Some(d),
            } => format!("{QUEUED} #{position} of {d}"),
            Phase::Queued { position, .. } => format!("{QUEUED} #{position}"),
            Phase::Restoring { tier, done } if tier.is_empty() => {
                format!("{RESTORING} at {}", short(*done))
            }
            Phase::Restoring { tier, done } => {
                format!("{RESTORING} from {tier} at {}", short(*done))
            }
            _ => "waiting".into(),
        }
    }

    /// The sentence a stall fails with.
    pub fn stall_said(&self, now: Instant) -> String {
        format!(
            "the door held the request {} and nothing moved for {}s; not sent again, since a new \
             request joins the back of the same line",
            self.place_said(),
            self.still_for(now).as_secs()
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
    /// `answered`, `stalled` or `failed`.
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
                depth: Some(7)
            })
        );
        assert_eq!(
            comment(":queued 2"),
            Some(Seen::Queued {
                position: 2,
                depth: None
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
                depth: Some(9)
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

    #[test]
    fn the_head_line_reads_as_the_operator_asked() {
        let q = Seen::Queued {
            position: 3,
            depth: Some(7),
        };
        assert_eq!(q.said(), "queued #3 of 7");
        let r = Seen::Restoring {
            tier: "ram".into(),
            done: 41_000,
            total: 137_000,
        };
        assert_eq!(r.said(), "restoring 41k/137k tokens");
    }

    #[test]
    fn the_stall_bound_is_never_below_the_first_byte_and_zero_stays_for_ever() {
        let s = Duration::from_secs;
        assert_eq!(stall_bound(s(300), s(1_800)), s(1_800));
        assert_eq!(stall_bound(s(3_600), s(1_800)), s(3_600));
        assert_eq!(stall_bound(s(0), s(1_800)), s(0));
    }

    #[test]
    fn a_moving_line_never_stalls_and_a_still_one_does() {
        let t0 = Instant::now();
        let s = Duration::from_secs(10);
        let mut w = Wait::new(s, t0);
        let q = |p, d| Seen::Queued {
            position: p,
            depth: Some(d),
        };
        assert!(w.observe(&q(5, 5), t0));
        assert!(w.observe(&q(4, 5), t0 + Duration::from_secs(8)));
        assert!(!w.stalled(t0 + Duration::from_secs(16)));
        // The line grows behind us: told, but not movement.
        assert!(w.observe(&q(4, 9), t0 + Duration::from_secs(17)));
        assert!(w.stalled(t0 + Duration::from_secs(18)));
        // Restoring progress is movement.
        let r = |d| Seen::Restoring {
            tier: "disk".into(),
            done: d,
            total: 100,
        };
        assert!(w.observe(&r(10), t0 + Duration::from_secs(19)));
        assert!(w.observe(&r(20), t0 + Duration::from_secs(28)));
        assert!(!w.stalled(t0 + Duration::from_secs(37)));
        assert!(w.observe(&Seen::Seated, t0 + Duration::from_secs(40)));
        assert!(!w.waiting());
        assert!(!w.stalled(t0 + Duration::from_secs(400)));
        let r = w.report("h:1", "answered", t0 + Duration::from_secs(50));
        assert_eq!(r.max_position, 5);
        assert_eq!(r.queued_ms, 19_000);
        assert_eq!(r.restore_ms, 21_000);
        assert_eq!(r.seat_ms, Some(40_000));
        assert_eq!(r.tier.as_deref(), Some("disk"));
    }
}
