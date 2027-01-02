//! A seat's presence, derived from harness facts and never from the agent's word. `connected` only
//! proves a process holds the socket; the state says whether the agent behind it can act. The daemon
//! sends [`SeatFacts`] every tick, and the coordinator turns them into the roster's [`SeatView`].

use serde::{Deserialize, Serialize};

use crate::item::duration;
pub use letibot_transcript::pending::{Pending, PendingKind};

/// Facts older than this, on a seat that is still connected, are unknown rather than idle: a
/// daemon that stopped reporting is a sensor that went dark, not a seat with nothing to do. A
/// reporter that cannot beat this fast declares its own window, see [`SeatFacts::stale_after_ms`].
pub const SEAT_STALE_MS: u64 = 15_000;

/// A declared status lives this long unless the seat names another TTL.
pub const STATUS_TTL_DEFAULT_MS: u64 = 30 * 60 * 1000;

/// The longest TTL a declared status may ask for.
pub const STATUS_TTL_MAX_MS: u64 = 4 * 60 * 60 * 1000;

/// Files kept in "working on", newest first.
pub const RECENT_FILES: usize = 3;

/// How long since anything happened on a seat before it stops being one anybody is working with.
/// The default listing of who is around leaves such a seat out: a seat rate-limited or failing
/// five days ago kept its sentence and read as a worker stuck on a red thing. `all` still answers
/// it and a DM still reaches it, so this is a fold and not a forgetting. One bound for every
/// listing: the room's `who`, a head's roster column and `GET /v1/seats` fold on this number.
pub const GONE_AFTER_MS: u64 = 24 * 60 * 60 * 1000;

/// The one age test behind [`SeatView::is_gone`], for a reader that holds an instant and not a
/// view. An unknown age is not an age: a seat with no measurement is not gone BY THIS, whatever
/// else the listing folds - [`SeatView::is_gone`] holds the half that needs no age.
pub fn silent_for_a_day(seen_ms: u64, in_turn: bool, now: u64) -> bool {
    !in_turn && seen_ms > 0 && now.saturating_sub(seen_ms) > GONE_AFTER_MS
}

/// The verdicts a listing folds by, and the ONE question asked of them. Every listing of who is
/// around - the coordinator's `who`, `GET /v1/seats` and `GET /v1/rooms/who`, a head's member
/// column and its `@` offer - reads these off the row it was given and asks this, so a seat cannot
/// be live on one list and folded on another. Each listing keeps its own rule on top of it (a
/// member column also wants a process up; the `@` offer marks an away seat `away`), but the fold
/// is decided once, here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SeatVerdicts {
    /// The room's own machinery: [`crate::lease::is_room_infrastructure`]. Nobody started it.
    pub infra: bool,
    /// The session behind the seat is closed - its daemon no longer holds it. A finished package.
    pub closed: bool,
    /// Nobody has been heard from it for [`GONE_AFTER_MS`] and no turn is in flight.
    pub gone: bool,
}

impl SeatVerdicts {
    /// Whether a listing offers this row as a seat a person chats with.
    pub fn chatable(self) -> bool {
        !self.infra && !self.closed && !self.gone
    }
}

/// The outcome of the seat's last model call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub ok: bool,
    pub at_ms: u64,
    /// The provider's words, one line, when it failed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// A one-line status the agent set. It expires, and it clears when the row it was set on closes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declared {
    pub text: String,
    pub until_ms: u64,
    /// The in-progress row when it was said, empty when there was none.
    #[serde(default)]
    pub row: String,
}

/// What a seat is working on, read from its board, its workspace and its edits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingOn {
    /// The in-progress todo row's title, empty when none is.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub row: String,
    /// The repository's folder name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// The worktree's folder name when it is not the repository's own checkout.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub worktree: String,
    /// The last files edited, newest first, at most [`RECENT_FILES`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Declared>,
    /// A Claude Code bridge's own build stamp. Only a bridge sends it: a daemon's seats have none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub build: String,
    /// The bridge's executable was replaced by another build, so it serves stale behaviour until
    /// its seat reconnects `/mcp`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

impl WorkingOn {
    /// The declared status disagrees with the derived row: it was said on another row, or on
    /// none while a row is now in progress.
    pub fn disagrees(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.row != self.row)
    }

    /// One line for a roster row: the status (and the row when they disagree), the place, the files.
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        if self.stale {
            parts.push(format!("stale letibot-mcp {}", self.build));
        }
        match &self.status {
            Some(s) if self.disagrees() && !self.row.is_empty() => {
                parts.push(format!("says \"{}\", on \"{}\"", s.text, self.row));
            }
            Some(s) if self.disagrees() => parts.push(format!("says \"{}\", no row", s.text)),
            Some(s) => parts.push(format!("\"{}\"", s.text)),
            None if !self.row.is_empty() => parts.push(format!("on \"{}\"", self.row)),
            None => {}
        }
        let mut place = self.repo.clone();
        if !self.branch.is_empty() {
            place = if place.is_empty() {
                self.branch.clone()
            } else {
                format!("{place}@{}", self.branch)
            };
        }
        if !self.worktree.is_empty() {
            place = format!("{place} in {}", self.worktree);
        }
        if !place.is_empty() {
            parts.push(place);
        }
        if !self.files.is_empty() {
            parts.push(self.files.join(", "));
        }
        parts.join(" · ")
    }
}

/// What a seat's daemon reports about it, from the harness alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatFacts {
    /// A prompt is in flight, since this instant.
    #[serde(default)]
    pub turn_since_ms: Option<u64>,
    /// The last turn ended at this instant.
    #[serde(default)]
    pub idle_since_ms: Option<u64>,
    #[serde(default)]
    pub last_call: Option<Call>,
    /// Parked on a provider limit until this instant.
    #[serde(default)]
    pub limited_until_ms: Option<u64>,
    /// The daemon's words for that limit, `paused until 21:02:27 UTC`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub limit: String,
    /// Cards open on the session that only the operator can answer: `pending.len()`, kept on
    /// the wire for a coordinator older than `pending`.
    #[serde(default)]
    pub cards: u32,
    /// The same cards, typed: an approval, a question or other, with who asked and the ask id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<Pending>,
    #[serde(default)]
    pub working: WorkingOn,
    /// The recent edits with their instants, newest first: what renews a path claim.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<Edit>,
    /// How long these facts stand on a seat that is still connected. `None` is [`SEAT_STALE_MS`];
    /// a shorter ask is not honoured, since the floor is the point of the check. A Claude Code
    /// bridge has no daemon ticking every second: it folds its facts into a slow poll, so it says
    /// how often it reports and a live bridge is not read as a sensor that went dark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after_ms: Option<u64>,
}

/// One file edit and when it landed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub path: String,
    pub at_ms: u64,
}

/// The derived state, in the order it is judged: a seat that cannot act says why first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SeatState {
    /// No connection: the daemon or the session is down.
    Stopped {
        since_ms: Option<u64>,
    },
    /// Connected, but its facts are missing or old. Never read as idle.
    Unknown {
        why: String,
    },
    RateLimited {
        until_ms: u64,
        words: String,
    },
    /// The last model call failed and no turn is retrying it.
    ProviderError {
        at_ms: u64,
        error: String,
    },
    /// Blocked on somebody else: an operator card while a turn is parked on it, an ask, a queue
    /// wait. `on` is the words, `pending` the same entries typed, which is what a mark is read
    /// from. A card that is open with no turn in flight is not here: it is on the view's `cards`.
    Waiting {
        on: Vec<String>,
        #[serde(default)]
        pending: Vec<Pending>,
        turn: bool,
    },
    InTurn {
        since_ms: u64,
    },
    Idle {
        since_ms: Option<u64>,
    },
}

impl SeatState {
    /// What it waits on, typed; empty for every state but `Waiting`.
    pub fn pending(&self) -> &[Pending] {
        match self {
            SeatState::Waiting { pending, .. } => pending,
            _ => &[],
        }
    }

    /// Whether the agent behind this seat can act on a message now.
    pub fn can_act(&self) -> bool {
        !matches!(
            self,
            SeatState::Stopped { .. }
                | SeatState::RateLimited { .. }
                | SeatState::ProviderError { .. }
        )
    }

    /// The state in a person's words, ages measured at `now`.
    pub fn line(&self, now: u64, last_call: Option<&Call>) -> String {
        let ago = |at: u64| duration(now.saturating_sub(at));
        match self {
            SeatState::Stopped { since_ms: Some(at) } => format!("stopped {}", ago(*at)),
            SeatState::Stopped { since_ms: None } => "stopped".into(),
            SeatState::Unknown { why } => format!("unknown: {why}"),
            SeatState::RateLimited { until_ms, words } => {
                let left = duration(until_ms.saturating_sub(now));
                if words.is_empty() {
                    format!("rate-limited, {left} left")
                } else {
                    format!("rate-limited, {words} ({left} left)")
                }
            }
            SeatState::ProviderError { at_ms, error } => {
                format!("provider error {} ago: {error}", ago(*at_ms))
            }
            SeatState::Waiting { on, turn, .. } => {
                let head = if *turn {
                    "in turn, waiting on"
                } else {
                    "waiting on"
                };
                format!("{head} {}", on.join(", "))
            }
            SeatState::InTurn { since_ms } => format!("in turn {}", ago(*since_ms)),
            SeatState::Idle { since_ms } => {
                let mut s = match since_ms {
                    Some(at) => format!("idle {}", ago(*at)),
                    None => "idle".into(),
                };
                match last_call {
                    Some(c) if c.ok => s.push_str(", last call ok"),
                    Some(_) => s.push_str(", last call failed"),
                    None => {}
                }
                s
            }
        }
    }
}

/// The roster's view of one seat: the derived state, the low-level `connected`, and what it works on,
/// each also worded so a head draws the coordinator's sentence instead of a copy of this logic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatView {
    #[serde(flatten)]
    pub state: SeatState,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_call: Option<Call>,
    #[serde(default)]
    pub working: WorkingOn,
    /// `state` in words.
    #[serde(default)]
    pub says: String,
    /// `working` in words.
    #[serde(default)]
    pub doing: String,
    /// Its live ownership claims, worded: `crates/room/** 52m left`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owns: Vec<String>,
    /// The operator's cards that are open on the seat, whatever its state: a card a person has
    /// not answered is visible even when nothing parks a turn on it. `Waiting`'s `pending` holds
    /// these too, but only while a turn is parked on them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<Pending>,
}

impl SeatView {
    /// The last instant presence knows anything happened on this seat, or `None` when it has never
    /// measured one. The state carries that instant for every state that has one, which is also how
    /// the age crosses to another box: an `idle_since_ms` and a failed call's `at_ms` are wall-clock
    /// instants, not ages, so the far box's clock never has to agree with this one. A rate limit
    /// counts at its `until_ms`, which is ahead of now: a seat still limited is one presence has
    /// heard from.
    pub fn last_activity_ms(&self) -> Option<u64> {
        let at = match &self.state {
            SeatState::InTurn { since_ms } => Some(*since_ms),
            SeatState::Idle { since_ms } => *since_ms,
            SeatState::ProviderError { at_ms, .. } => Some(*at_ms),
            SeatState::RateLimited { until_ms, .. } => Some(*until_ms),
            SeatState::Stopped { since_ms } => *since_ms,
            // A wait and an unknown say nothing about when this seat last did a thing.
            SeatState::Waiting { .. } | SeatState::Unknown { .. } => None,
        };
        at.into_iter()
            .chain(self.last_call.as_ref().map(|c| c.at_ms))
            .max()
    }

    /// Whether nobody has been heard from this seat for [`GONE_AFTER_MS`]. A turn in flight is
    /// never gone, whatever the last recorded instant says, and an unknown age is not an age: a
    /// seat presence has never measured stays listed - while its process is up.
    ///
    /// The other half is the seat with NO process and nothing to say: `Stopped` with no instant
    /// (nothing was ever measured, and its box forwarded none) says nothing about time, and such a
    /// row went on being offered a week after the seat died. No process and no activity is the
    /// fold; `all` still answers it and a DM still reaches it.
    pub fn is_gone(&self, now: u64) -> bool {
        match &self.state {
            SeatState::InTurn { .. } | SeatState::Waiting { turn: true, .. } => return false,
            _ => {}
        }
        match self.last_activity_ms() {
            Some(at) => silent_for_a_day(at, false, now),
            None => !self.connected,
        }
    }
}

/// What the coordinator knows beside the facts: the connection and what the seat waits on in the room.
#[derive(Debug, Clone, Default)]
pub struct RoomSide {
    pub connected: bool,
    pub gone_since_ms: Option<u64>,
    /// When the facts arrived, by the coordinator's clock.
    pub heard_ms: Option<u64>,
    /// Open asks it made and queue waits it declared, worded.
    pub waits: Vec<String>,
    /// The same, typed: a room ask is a question, a declared queue wait is other.
    pub pending: Vec<Pending>,
}

/// Derive a seat's view. `facts` is `None` for a seat whose daemon never reported.
pub fn derive(facts: Option<&SeatFacts>, room: &RoomSide, now: u64) -> SeatView {
    let cards = facts.map(operator_cards).unwrap_or_default();
    let state = state_of(facts, &cards, room, now);
    let working = facts.map(|f| f.working.clone()).unwrap_or_default();
    let last_call = facts.and_then(|f| f.last_call.clone());
    let mut says = state.line(now, last_call.as_ref());
    // A card the seat does not wait on is still a card a person owes. It says so at the end of
    // the line, so a seat that is idle with an open question is not read as one with nothing on it.
    if !cards.is_empty() && !matches!(state, SeatState::Waiting { .. }) {
        says.push_str(&format!(" · {}", card_words(&cards).join(", ")));
    }
    SeatView {
        says,
        doing: working.line(),
        state,
        connected: room.connected,
        last_call,
        working,
        owns: Vec::new(),
        cards,
    }
}

/// The operator's cards on these facts, typed. A daemon older than `pending` sends the count
/// alone, and its cards are then of no known kind.
fn operator_cards(f: &SeatFacts) -> Vec<Pending> {
    if !f.pending.is_empty() {
        return f.pending.clone();
    }
    (0..f.cards)
        .map(|_| Pending::new(PendingKind::Other, "", ""))
        .collect()
}

/// The cards as the words a wait or a line is drawn from: `the operator's approval`,
/// `2 operator questions`, one clause per kind present.
fn card_words(cards: &[Pending]) -> Vec<String> {
    [
        PendingKind::Approval,
        PendingKind::Question,
        PendingKind::Other,
    ]
    .into_iter()
    .filter_map(|k| {
        let n = cards.iter().filter(|p| p.kind == k).count();
        let word = match k {
            PendingKind::Approval => "approval",
            PendingKind::Question => "question",
            PendingKind::Other => "card",
        };
        match n {
            0 => None,
            1 => Some(format!("the operator's {word}")),
            n => Some(format!("{n} operator {word}s")),
        }
    })
    .collect()
}

fn state_of(facts: Option<&SeatFacts>, cards: &[Pending], room: &RoomSide, now: u64) -> SeatState {
    if !room.connected {
        return SeatState::Stopped {
            since_ms: room.gone_since_ms,
        };
    }
    let Some(f) = facts else {
        return SeatState::Unknown {
            why: "its daemon reports no facts".into(),
        };
    };
    // The reporter's own window, never shorter than the floor: a bridge whose facts ride a slow
    // poll is a live seat with a slow sensor, not one that went dark.
    let stale_ms = f.stale_after_ms.unwrap_or(SEAT_STALE_MS).max(SEAT_STALE_MS);
    let age = room.heard_ms.map(|h| now.saturating_sub(h));
    if let Some(age) = age.filter(|a| *a > stale_ms) {
        return SeatState::Unknown {
            why: format!("facts {} old", duration(age)),
        };
    }
    if let Some(until) = f.limited_until_ms.filter(|u| *u > now) {
        return SeatState::RateLimited {
            until_ms: until,
            words: f.limit.clone(),
        };
    }
    let in_turn = f.turn_since_ms.is_some();
    // A card holds the seat only while a turn is parked on it. Between turns it is an open offer
    // and not a block: a message reaches the seat anyway, so the state stays what the facts say
    // and the card rides on the view, counted, rather than reading as held.
    let mut on: Vec<String> = if in_turn {
        card_words(cards)
    } else {
        Vec::new()
    };
    on.extend(room.waits.iter().cloned());
    if !on.is_empty() {
        let held = !cards.is_empty();
        let mut pending: Vec<Pending> = if in_turn { cards.to_vec() } else { Vec::new() };
        pending.extend(room.pending.iter().cloned());
        return SeatState::Waiting {
            on,
            pending,
            turn: in_turn && !held,
        };
    }
    if let Some(since) = f.turn_since_ms {
        return SeatState::InTurn { since_ms: since };
    }
    if let Some(c) = f.last_call.as_ref().filter(|c| !c.ok) {
        return SeatState::ProviderError {
            at_ms: c.at_ms,
            error: c.error.clone(),
        };
    }
    SeatState::Idle {
        since_ms: f.idle_since_ms,
    }
}

/// Clamp an asked TTL to the declared-status rule: default when absent or zero, capped at the max.
pub fn status_ttl(asked_ms: Option<u64>) -> u64 {
    match asked_ms {
        None | Some(0) => STATUS_TTL_DEFAULT_MS,
        Some(t) => t.min(STATUS_TTL_MAX_MS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn here(heard: u64) -> RoomSide {
        RoomSide {
            connected: true,
            heard_ms: Some(heard),
            ..RoomSide::default()
        }
    }

    #[test]
    fn a_connected_seat_with_no_or_old_facts_is_unknown_never_idle() {
        let v = derive(None, &here(0), 1_000);
        assert!(matches!(v.state, SeatState::Unknown { .. }), "{v:?}");
        let f = SeatFacts::default();
        let v = derive(Some(&f), &here(0), SEAT_STALE_MS + 1_001);
        assert!(v.says.starts_with("unknown: facts"), "{}", v.says);
        assert!(v.connected);
    }

    #[test]
    fn a_card_between_turns_is_idle_with_the_card_counted_not_held() {
        let now = 100_000;
        // The seat is between turns and a card is open on its board. It answers a message right
        // now, so it is not held: the state is what the facts say and the card is counted.
        let f = SeatFacts {
            idle_since_ms: Some(now - 30_000),
            cards: 2,
            ..SeatFacts::default()
        };
        let v = derive(Some(&f), &here(now), now);
        assert!(matches!(v.state, SeatState::Idle { .. }), "{v:?}");
        assert_eq!(v.says, "idle 30s · 2 operator cards");
        assert_eq!(v.cards.len(), 2, "the count is on the view: {:?}", v.cards);
        assert!(v.state.can_act());
        // Typed cards keep their kind, so a head marks the row from them without the count alone.
        let typed = SeatFacts {
            idle_since_ms: Some(now - 30_000),
            pending: vec![Pending::new(PendingKind::Approval, "s-1", "adj-3")],
            ..SeatFacts::default()
        };
        let v = derive(Some(&typed), &here(now), now);
        assert!(matches!(v.state, SeatState::Idle { .. }), "{v:?}");
        assert_eq!(v.says, "idle 30s · the operator's approval");
        assert_eq!(v.cards[0].kind, PendingKind::Approval);
        // A seat parked on a provider failure is that failure, with the card said after it.
        let failed = SeatFacts {
            cards: 1,
            last_call: Some(Call {
                ok: false,
                at_ms: now - 10_000,
                error: "429".into(),
            }),
            ..SeatFacts::default()
        };
        let v = derive(Some(&failed), &here(now), now);
        assert!(matches!(v.state, SeatState::ProviderError { .. }), "{v:?}");
        assert_eq!(v.says, "provider error 10s ago: 429 · the operator's card");
    }

    #[test]
    fn a_card_holds_the_seat_while_its_turn_is_parked_on_it() {
        let now = 100_000;
        let f = SeatFacts {
            turn_since_ms: Some(now - 5_000),
            cards: 1,
            ..SeatFacts::default()
        };
        let v = derive(Some(&f), &here(now), now);
        assert!(matches!(v.state, SeatState::Waiting { .. }), "{v:?}");
        assert_eq!(v.says, "waiting on the operator's card");
        assert_eq!(v.cards.len(), 1);
        // Room waits stay waits between turns, and an open card rides with them: the seat waits
        // on the ask and not on the card, and the card is still there to be seen.
        let room = RoomSide {
            connected: true,
            heard_ms: Some(now),
            waits: vec!["ask #4 of serenedb".into()],
            ..RoomSide::default()
        };
        let idle = SeatFacts {
            cards: 1,
            idle_since_ms: Some(now - 1_000),
            ..SeatFacts::default()
        };
        let v = derive(Some(&idle), &room, now);
        assert_eq!(v.says, "waiting on ask #4 of serenedb");
        assert_eq!(v.cards.len(), 1, "the card is not lost by the wait");
    }

    #[test]
    fn a_bridge_that_reports_slowly_is_unknown_only_past_its_own_window() {
        // A Claude Code bridge folds its facts into a 30 s poll. Facts 29 s old are a live bridge,
        // not a sensor that went dark; the bare 15 s floor is what read them as one before.
        let f = SeatFacts {
            stale_after_ms: Some(90_000),
            ..SeatFacts::default()
        };
        let v = derive(Some(&f), &here(0), 29_000);
        assert!(matches!(v.state, SeatState::Idle { .. }), "{v:?}");
        let v = derive(Some(&f), &here(0), 91_000);
        assert!(v.says.starts_with("unknown: facts"), "{}", v.says);
        // A declared window shorter than the floor is not a licence to read a dark sensor as idle.
        let quick = SeatFacts {
            stale_after_ms: Some(1_000),
            ..SeatFacts::default()
        };
        let v = derive(Some(&quick), &here(0), SEAT_STALE_MS + 1_001);
        assert!(matches!(v.state, SeatState::Unknown { .. }), "{v:?}");
    }

    #[test]
    fn a_seat_with_no_connection_is_stopped_whatever_its_last_facts_said() {
        let f = SeatFacts {
            turn_since_ms: Some(10),
            ..SeatFacts::default()
        };
        let room = RoomSide {
            connected: false,
            gone_since_ms: Some(1_000),
            ..RoomSide::default()
        };
        let v = derive(Some(&f), &room, 61_000);
        assert_eq!(v.says, "stopped 1m");
        assert!(!v.state.can_act());
        assert!(!v.connected);
    }

    #[test]
    fn the_states_are_judged_limit_then_waits_then_turn_then_error_then_idle() {
        let now = 100_000;
        let mut f = SeatFacts {
            turn_since_ms: Some(40_000),
            limited_until_ms: Some(now + 60_000),
            limit: "paused until 21:02:27 UTC".into(),
            last_call: Some(Call {
                ok: false,
                at_ms: 90_000,
                error: "503".into(),
            }),
            cards: 1,
            ..SeatFacts::default()
        };
        let room = RoomSide {
            waits: vec!["ask #4 of serenedb".into()],
            ..here(now)
        };
        let v = derive(Some(&f), &room, now);
        // The limit is still the state, and it is still said first; the card the turn is parked
        // on is named alongside it rather than swallowed by it.
        assert_eq!(
            v.says,
            "rate-limited, paused until 21:02:27 UTC (1m left) · the operator's card"
        );
        assert!(matches!(v.state, SeatState::RateLimited { .. }), "{v:?}");
        assert!(!v.state.can_act());
        f.limited_until_ms = Some(now - 1);
        let v = derive(Some(&f), &room, now);
        assert_eq!(
            v.says, "waiting on the operator's card, ask #4 of serenedb",
            "a card stops the turn, so it is not said as in turn"
        );
        f.cards = 0;
        let v = derive(Some(&f), &here(now), now);
        assert_eq!(v.says, "in turn 1m", "a turn retrying a failure is in turn");
        f.turn_since_ms = None;
        let v = derive(Some(&f), &here(now), now);
        assert_eq!(v.says, "provider error 10s ago: 503");
        assert!(!v.state.can_act());
        f.last_call = Some(Call {
            ok: true,
            at_ms: 95_000,
            error: String::new(),
        });
        f.idle_since_ms = Some(70_000);
        let v = derive(Some(&f), &here(now), now);
        assert_eq!(v.says, "idle 30s, last call ok");
        assert!(v.state.can_act());
    }

    #[test]
    fn a_permission_card_is_an_approval_naming_its_asker_and_ask() {
        let now = 100_000;
        let f = SeatFacts {
            turn_since_ms: Some(90_000),
            cards: 2,
            pending: vec![
                Pending::new(PendingKind::Question, "s-1", "q-1"),
                Pending::new(PendingKind::Approval, "s-1-sub-7", "adj-3"),
            ],
            ..SeatFacts::default()
        };
        let room = RoomSide {
            waits: vec!["ask #4 of cc".into()],
            pending: vec![Pending::new(PendingKind::Question, "s-1", "4")],
            ..here(now)
        };
        let v = derive(Some(&f), &room, now);
        assert_eq!(
            v.says,
            "waiting on the operator's approval, the operator's question, ask #4 of cc"
        );
        let p = v.state.pending();
        assert_eq!(p.len(), 3, "{p:?}");
        assert_eq!(letibot_transcript::pending::mark(p), Some('!'));
        assert!(p.contains(&Pending::new(PendingKind::Approval, "s-1-sub-7", "adj-3")));
        let wire = serde_json::to_value(&v).unwrap();
        assert_eq!(wire["state"], "waiting");
        assert_eq!(wire["pending"][1]["kind"], "approval");
        assert_eq!(wire["pending"][1]["session"], "s-1-sub-7");
        assert_eq!(wire["pending"][1]["ask"], "adj-3");
    }

    #[test]
    fn a_count_from_an_older_daemon_waits_on_cards_of_no_known_kind() {
        let now = 100_000;
        let f = SeatFacts {
            turn_since_ms: Some(now - 5_000),
            cards: 1,
            ..SeatFacts::default()
        };
        let v = derive(Some(&f), &here(now), now);
        assert_eq!(v.says, "waiting on the operator's card");
        assert_eq!(v.state.pending()[0].kind, PendingKind::Other);
    }

    #[test]
    fn working_on_shows_both_only_when_the_declared_status_disagrees() {
        let mut w = WorkingOn {
            row: "wire the port".into(),
            repo: "letibot".into(),
            branch: "z-r163".into(),
            worktree: "wt-z-r163".into(),
            files: vec!["a.rs".into(), "b.rs".into()],
            status: None,
            ..WorkingOn::default()
        };
        assert_eq!(
            w.line(),
            "on \"wire the port\" · letibot@z-r163 in wt-z-r163 · a.rs, b.rs"
        );
        w.status = Some(Declared {
            text: "bisecting the flake".into(),
            until_ms: 1,
            row: "wire the port".into(),
        });
        assert!(!w.disagrees());
        assert!(w.line().starts_with("\"bisecting the flake\" · letibot"));
        w.status.as_mut().unwrap().row = "another row".into();
        assert!(w.disagrees());
        assert!(
            w.line()
                .starts_with("says \"bisecting the flake\", on \"wire the port\" · "),
            "{}",
            w.line()
        );
    }

    #[test]
    fn a_status_ttl_defaults_to_thirty_minutes_and_caps_at_four_hours() {
        assert_eq!(status_ttl(None), 30 * 60_000);
        assert_eq!(status_ttl(Some(0)), 30 * 60_000);
        assert_eq!(status_ttl(Some(60_000)), 60_000);
        assert_eq!(status_ttl(Some(24 * 3_600_000)), 4 * 3_600_000);
    }

    #[test]
    fn the_view_is_additive_on_the_wire() {
        let v = derive(None, &RoomSide::default(), 0);
        let j = serde_json::to_value(&v).unwrap();
        assert_eq!(j["state"], "stopped");
        assert_eq!(j["connected"], false);
        assert_eq!(j["says"], "stopped");
        let back: SeatView = serde_json::from_value(j).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn a_stale_bridge_leads_its_line_and_a_fresh_one_says_nothing() {
        let mut w = WorkingOn {
            repo: "letibot".into(),
            branch: "main".into(),
            build: "v0.9.22+abc".into(),
            ..WorkingOn::default()
        };
        assert_eq!(w.line(), "letibot@main");
        assert!(serde_json::to_value(&w).unwrap().get("stale").is_none());
        w.stale = true;
        assert_eq!(w.line(), "stale letibot-mcp v0.9.22+abc · letibot@main");
        let j = serde_json::to_value(&w).unwrap();
        assert_eq!(j["stale"], true);
        assert_eq!(serde_json::from_value::<WorkingOn>(j).unwrap(), w);
    }
}
