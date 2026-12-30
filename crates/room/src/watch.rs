//! A seat's standing rule: what it wants to be woken by that was not addressed to it.
//!
//! Attention is three fixed words (`to_me`, `mentions`, `all`); a watch says what else a seat
//! cares about. The ROOM keeps them, not the bridge, because three readers have to agree about
//! one message - the channel, `room-wait` and `room-inbox` - and a rule kept by one of them would
//! make the other two deaf. So a watch is filed here beside the cursors, evaluated when a message
//! is said, and delivered through the seat's one cursor like a direct message.
//!
//! Every bound in this file is a decision with a number in it, because a watch is a rule that runs
//! against EVERY message on the box: the seat's cap, the pattern's size, the haystack a matcher
//! reads, and the burst a wake is folded into.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::chat::{Message, Seat};

/// Watches one seat may keep. A seat typically watches a project, a person and a topic; eight is
/// generous for that and caps what ONE message costs, because every message is tested against
/// every seat's every watch.
pub const MAX_WATCHES: usize = 8;

/// The longest pattern a watch may carry, in bytes - for a substring and for a regex alike.
/// A pattern is typed by a model and kept for ever, so it is bounded at the door.
pub const MAX_PATTERN: usize = 512;

/// How many bytes of a message a matcher reads. `regex` is linear in its haystack by construction,
/// so this number IS the run-time limit: no pattern can cost more than a walk over 4 KiB.
pub const MAX_SEARCHED: usize = 4096;

/// The most rooms, authors and kinds one watch may name. A watch that names more is a watch that
/// should be several, and each list is walked per message.
pub const MAX_FILTERS: usize = 8;

/// One wake per watch per minute. Ten matches inside the window are one wake with a count; a
/// module that is a chat window, not a firehose, gets a minute to catch up.
pub const FOLD_MS: u64 = 60_000;

/// A watch with no `until` lives as long as its seat: renewed every time the seat connects, and
/// expires a day after the seat was last here. A day is long enough for a session that is
/// restarting and short enough that a seat that ended does not listen for ever.
pub const LIFE_MS: u64 = 24 * 60 * 60 * 1000;

/// What a `{"like": …}` watch matches at when it names no threshold: alike enough that the two
/// texts are about the same thing, and not so alike that every line about a project matches.
pub const DEFAULT_THRESHOLD: f32 = 0.80;

/// The vectors a meaning watch is scored against. The room holds no store and no model, so the
/// door is handed in: `crates/harnessd` backs it with the box's one embedder, and a room with no
/// door scores nothing (a meaning watch then never matches, and says so when it is added).
pub trait Meaning: Send + Sync + std::fmt::Debug {
    /// How alike `said` and `wanted` are, `0.0`..`1.0`, or `None` when this box cannot say -
    /// no embedder, a text it has never embedded and may not embed now, or a budget spent.
    fn score(&self, wanted: &str, said: &str) -> Option<f32>;
}

/// What a watch matches on. Not `PartialEq`: a regex's compiled machine is not a value two
/// watches could compare, and the fields a caller cares about are read one by one.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Matcher {
    /// A case-insensitive substring: what a person writes for `serenedb`.
    Like { text: String },
    /// A regular expression, as written. Sized and compiled at the door.
    Regex {
        pattern: String,
        /// Built once, when the watch is added or replayed. Never on the wire.
        #[serde(skip)]
        compiled: Option<Box<regex::Regex>>,
    },
    /// Meaning: a cosine at or above `threshold` against the vectors the box keeps.
    Meaning { like: String, threshold: f32 },
}

impl Matcher {
    /// The text the caller wrote, for a list a person reads.
    pub fn text(&self) -> &str {
        match self {
            Matcher::Like { text } => text,
            Matcher::Regex { pattern, .. } => pattern,
            Matcher::Meaning { like, .. } => like,
        }
    }

    /// The word a list calls this kind of watch.
    pub fn kind(&self) -> &'static str {
        match self {
            Matcher::Like { .. } => "like",
            Matcher::Regex { .. } => "regex",
            Matcher::Meaning { .. } => "meaning",
        }
    }

    /// Read the `match` a caller wrote: a string is a substring, `{"regex": …}` a regex and
    /// `{"like": …, "threshold": …}` a meaning. Every refusal names the field and the bound.
    pub fn parse(of: &serde_json::Value) -> Result<Matcher, String> {
        use serde_json::Value;
        let sized = |text: &str| -> Result<String, String> {
            let text = text.trim();
            if text.is_empty() {
                return Err("`match` is empty: a watch that matches nothing wakes nobody".into());
            }
            if text.len() > MAX_PATTERN {
                return Err(format!(
                    "`match` is {} bytes and the bound is {MAX_PATTERN}: a pattern is kept for \
                     ever and walked against every message",
                    text.len()
                ));
            }
            Ok(text.to_string())
        };
        match of {
            Value::String(s) => Ok(Matcher::Like { text: sized(s)? }),
            Value::Object(map) => {
                if let Some(p) = map.get("regex").and_then(Value::as_str) {
                    let pattern = sized(p)?;
                    let compiled = compile(&pattern)?;
                    return Ok(Matcher::Regex {
                        pattern,
                        compiled: Some(Box::new(compiled)),
                    });
                }
                if let Some(l) = map.get("like").and_then(Value::as_str) {
                    let like = sized(l)?;
                    let threshold = match map.get("threshold") {
                        None | Some(Value::Null) => DEFAULT_THRESHOLD,
                        Some(v) => match v.as_f64() {
                            Some(t) if (0.0..=1.0).contains(&t) => t as f32,
                            _ => {
                                return Err(format!(
                                    "`threshold` is a cosine between 0.0 and 1.0, and `{v}` is \
                                     not one"
                                ));
                            }
                        },
                    };
                    return Ok(Matcher::Meaning { like, threshold });
                }
                Err(
                    "a `match` object is `{\"regex\": \"…\"}` or `{\"like\": \"…\", \
                     \"threshold\": 0.8}`; a plain string is a substring"
                        .into(),
                )
            }
            _ => Err(
                "`match` is a substring (a string), a `{\"regex\": …}` or a \
                 `{\"like\": …, \"threshold\": …}`"
                    .into(),
            ),
        }
    }

    /// Does this matcher match `text`? `now_ms` is the room's clock, which a meaning score's door
    /// needs for its cache.
    pub fn matches(&self, text: &str, meaning: Option<&dyn Meaning>) -> bool {
        let hay = &text[..floor_boundary(text, MAX_SEARCHED)];
        match self {
            Matcher::Like { text: want } => hay.to_lowercase().contains(&want.to_lowercase()),
            Matcher::Regex { pattern, compiled } => match compiled {
                Some(re) => re.is_match(hay),
                // A desk with no compiled form is a watch filed by a build that could not build
                // it; it matches nothing rather than matching everything.
                None => match compile(pattern) {
                    Ok(re) => re.is_match(hay),
                    Err(_) => false,
                },
            },
            Matcher::Meaning { like, threshold } => meaning
                .and_then(|door| door.score(like, hay))
                .is_some_and(|score| score >= *threshold),
        }
    }
}

/// The last char boundary at or below `max`, so a cut never splits a character.
fn floor_boundary(text: &str, max: usize) -> usize {
    if text.len() <= max {
        return text.len();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// Build a pattern under the size caps `regex` itself is given: a pattern that would build a huge
/// machine is refused here rather than at the first message it is walked against.
fn compile(pattern: &str) -> Result<regex::Regex, String> {
    regex::RegexBuilder::new(pattern)
        // 1 MiB of compiled program and 1 MiB of lazy DFA: generous for a chat filter and far
        // under what a pattern built to hurt this box would need.
        .size_limit(1 << 20)
        .dfa_size_limit(1 << 20)
        .build()
        .map_err(|e| {
            let why = e.to_string();
            let first = why
                .lines()
                .next()
                .unwrap_or("it is not a regex")
                .to_string();
            format!("`{pattern}` is not a regex this room will run: {first}")
        })
}

/// One seat's standing rule.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Watch {
    /// What the seat calls it: `serenedb`. The name is what a delivered header says and what
    /// `remove` takes, so it is unique per seat.
    pub name: String,
    pub matcher: Matcher,
    /// Rooms it reads, empty for every room the seat can see. A room is written as the room id
    /// (`host`, `project/<key>`) or as the project key alone.
    #[serde(default)]
    pub rooms: Vec<String>,
    /// Authors it accepts, empty for anyone. An author is the id or handle a message carries.
    #[serde(default)]
    pub authors: Vec<String>,
    /// `say` kinds and seat words it accepts (`fyi`, `ask`, `operator`), empty for all.
    #[serde(default)]
    pub kinds: Vec<String>,
    /// When it stops, in the room's own milliseconds. Absent is the seat's life ([`LIFE_MS`]).
    #[serde(default)]
    pub until: Option<u64>,
    pub added_ms: u64,
    /// The last time the seat keeping it was here: what *the session's life* is measured from.
    #[serde(default)]
    pub renewed_ms: u64,
}

impl Watch {
    /// Whether this watch is still standing at `now_ms`.
    pub fn live(&self, now_ms: u64) -> bool {
        match self.until {
            Some(until) => now_ms <= until,
            None => now_ms <= self.renewed_ms.saturating_add(LIFE_MS),
        }
    }

    /// When it stops - what a list prints instead of a bare `None`.
    pub fn ends(&self) -> u64 {
        self.until
            .unwrap_or_else(|| self.renewed_ms.saturating_add(LIFE_MS))
    }

    /// Does `m` match this watch? `mine` says whether an author is the seat keeping the watch -
    /// the author's own messages never match, and the caller is the one that can tell (a seat's id
    /// and the name it writes under are two spellings the room resolves, not this file). The
    /// filters are checked before the text, so a cheap refusal costs nothing.
    pub fn matches(
        &self,
        m: &Message,
        mine: impl Fn(&str) -> bool,
        now_ms: u64,
        meaning: Option<&dyn Meaning>,
    ) -> bool {
        if mine(&m.author) || !self.live(now_ms) {
            return false;
        }
        if !self.rooms.is_empty() && !self.rooms.iter().any(|r| room_named(r, &m.room)) {
            return false;
        }
        if !self.authors.is_empty() && !self.authors.iter().any(|a| author_named(a, &m.author)) {
            return false;
        }
        if !self.kinds.is_empty()
            && !self.kinds.iter().any(|k| {
                let k = k.trim().to_lowercase();
                k == m.say_kind().word() || k == m.kind.word()
            })
        {
            return false;
        }
        self.matcher.matches(&m.text, meaning)
    }
}

/// Is `named` the room `room`? A caller writes `host`, `project/<key>` or the key itself, and a
/// project room's id is the only one that is derived: the key is what a person knows.
fn room_named(named: &str, room: &str) -> bool {
    let named = named.trim();
    if named.eq_ignore_ascii_case(room) {
        return true;
    }
    match crate::chat::project_of_room(room) {
        Some(key) => named.eq_ignore_ascii_case(key),
        None => false,
    }
}

/// Is `named` the author `author`? Exact, case-insensitively, or the handle part of an id: a
/// watch on `cc@serenedb` catches `cc@serenedb:review` so a person does not have to spell a
/// suffix they cannot see.
fn author_named(named: &str, author: &str) -> bool {
    let named = named.trim().to_lowercase();
    let author = author.to_lowercase();
    author == named || author.starts_with(&format!("{named}:"))
}

/// The `add` a caller sends, before the room has read it: the tool's own fields, unresolved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    pub name: String,
    /// The matcher as the caller wrote it - a string, `{"regex": …}` or `{"like": …, …}`.
    pub of: serde_json::Value,
    #[serde(default)]
    pub rooms: Vec<String>,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub kinds: Vec<String>,
    /// How long it stands, as a caller writes it: `30m`, `2h`, `1d`, `90s`, or a bare number of
    /// minutes. `None` is the seat's life. Read against the ROOM's clock, so two boxes with two
    /// clocks file one expiry.
    #[serde(default)]
    pub until: Option<String>,
}

/// The longest a watch may be asked to stand: thirty days. A watch is a session's rule for while
/// it works, and one that outlives the work is a seat nobody can account for.
pub const MAX_LIFE_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// Read an `until` against `now`: `90s`, `30m`, `2h`, `1d`, `500ms`, or a bare number of minutes.
/// A spec this build cannot read is refused with the shapes it does read rather than guessed at.
pub fn until_ms(now: u64, spec: &str) -> Result<u64, String> {
    let spec = spec.trim().to_lowercase();
    if spec.is_empty() {
        return Err("`until` is empty: leave it out for the seat's life".into());
    }
    let (digits, unit) = match spec.strip_suffix("ms") {
        Some(d) => (d, 1u64),
        None => match spec.chars().last() {
            Some('s') => (&spec[..spec.len() - 1], 1_000),
            Some('m') => (&spec[..spec.len() - 1], 60_000),
            Some('h') => (&spec[..spec.len() - 1], 60 * 60_000),
            Some('d') => (&spec[..spec.len() - 1], 24 * 60 * 60_000),
            // A bare number is minutes: the unit a person reaches for first.
            _ => (spec.as_str(), 60_000),
        },
    };
    let n: u64 = digits
        .trim()
        .parse()
        .map_err(|_| format!("`{spec}` is not a length of time: `90s`, `30m`, `2h` or `1d`"))?;
    let ms = n.saturating_mul(unit);
    if ms == 0 {
        return Err("a watch that ends the moment it is filed matches nothing".into());
    }
    if ms > MAX_LIFE_MS {
        return Err(format!(
            "`{spec}` is longer than the {MAX_LIFE_MS} ms a watch may stand (30 days)"
        ));
    }
    Ok(now.saturating_add(ms))
}

/// One seat's watches, and what a message is matched against.
#[derive(Debug, Default)]
pub struct Watches {
    by_seat: BTreeMap<String, Vec<Watch>>,
}

/// One match of one message: the watch that caught it and where it stands in its burst.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caught {
    pub watch: String,
    /// `Some((count, since))` when this message was folded into a burst that already rang: the
    /// number of matches since the wake, and the `seq` the burst woke for.
    pub folded: Option<(u32, u64)>,
}

impl Watches {
    /// File a watch for `seat`. `Err` is a refusal in the caller's words: the seat's cap, a name
    /// already taken, a matcher that cannot be built, a filter list past its bound, an expiry in
    /// the past.
    pub fn add(&mut self, seat: &str, ask: Ask, now_ms: u64) -> Result<Watch, String> {
        let name = ask.name.trim().to_lowercase();
        if name.is_empty() {
            return Err("a watch needs a `name` - it is what a delivered header says".into());
        }
        if name.len() > 32
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "`{name}` is not a watch name: letters, digits, `-` and `_`, up to 32 of them"
            ));
        }
        let held = self.by_seat.get(seat).map_or(&[][..], Vec::as_slice);
        if held.iter().any(|w| w.name == name) {
            return Err(format!(
                "this seat already has a watch named `{name}`: remove it first, or add it under \
                 another name"
            ));
        }
        let live = held.iter().filter(|w| w.live(now_ms)).count();
        if live >= MAX_WATCHES {
            return Err(format!(
                "this seat keeps {live} watches and the bound is {MAX_WATCHES}: every message is \
                 tested against each, so remove one first"
            ));
        }
        for (list, bound, what) in [
            (&ask.rooms, MAX_FILTERS, "rooms"),
            (&ask.authors, MAX_FILTERS, "authors"),
            (&ask.kinds, MAX_FILTERS, "kinds"),
        ] {
            if list.len() > bound {
                return Err(format!(
                    "`{what}` names {} entries and the bound is {bound}",
                    list.len()
                ));
            }
        }
        // The expiry, read against the room's own clock: `2h` is a fact about when this room is
        // asked, not about the clock on the box the caller runs on. An `until` written empty is a
        // caller's mistake and is refused rather than read as *no expiry*.
        let until = match ask.until.as_deref() {
            Some(spec) => Some(until_ms(now_ms, spec)?),
            None => None,
        };
        let matcher = Matcher::parse(&ask.of)?;
        let watch = Watch {
            name,
            matcher,
            rooms: clean(ask.rooms),
            authors: clean(ask.authors),
            kinds: clean(ask.kinds),
            until,
            added_ms: now_ms,
            renewed_ms: now_ms,
        };
        self.by_seat
            .entry(seat.to_string())
            .or_default()
            .retain(|w| w.live(now_ms));
        self.by_seat
            .entry(seat.to_string())
            .or_default()
            .push(watch.clone());
        Ok(watch)
    }

    /// Take `name` off `seat`. `Err` names the ones it does keep.
    pub fn remove(&mut self, seat: &str, name: &str) -> Result<(), String> {
        let name = name.trim().to_lowercase();
        let Some(list) = self.by_seat.get_mut(seat) else {
            return Err(format!(
                "this seat has no watches, so there is no `{name}` to remove"
            ));
        };
        let before = list.len();
        list.retain(|w| w.name != name);
        if list.len() == before {
            let known: Vec<&str> = list.iter().map(|w| w.name.as_str()).collect();
            return Err(match known.is_empty() {
                true => format!("this seat has no watch named `{name}`"),
                false => format!(
                    "this seat has no watch named `{name}` (it has {})",
                    known.join(", ")
                ),
            });
        }
        if list.is_empty() {
            self.by_seat.remove(seat);
        }
        Ok(())
    }

    /// This seat's standing watches at `now_ms`, oldest first.
    pub fn of(&self, seat: &str, now_ms: u64) -> Vec<&Watch> {
        self.by_seat
            .get(seat)
            .map(|list| list.iter().filter(|w| w.live(now_ms)).collect())
            .unwrap_or_default()
    }

    /// Every seat's standing watches - what the roster shows.
    pub fn all(&self, now_ms: u64) -> Vec<(&str, &Watch)> {
        self.by_seat
            .iter()
            .flat_map(|(seat, list)| {
                list.iter()
                    .filter(move |w| w.live(now_ms))
                    .map(move |w| (seat.as_str(), w))
            })
            .collect()
    }

    /// Every watch the room holds, live or not - what a state snapshot writes, so a store
    /// rewritten before the next prune keeps the rule it was told.
    pub fn every(&self) -> Vec<(&str, &Watch)> {
        self.by_seat
            .iter()
            .flat_map(|(seat, list)| list.iter().map(move |w| (seat.as_str(), w)))
            .collect()
    }

    /// Which of this seat's watches catch `m`, in the order they were added. The first match is
    /// the one a delivered header names; a message caught twice is still one message.
    pub fn caught(
        &self,
        seat: &str,
        m: &Message,
        mine: impl Fn(&str) -> bool,
        now_ms: u64,
        meaning: Option<&dyn Meaning>,
    ) -> Vec<String> {
        self.of(seat, now_ms)
            .into_iter()
            .filter(|w| w.matches(m, &mine, now_ms, meaning))
            .map(|w| w.name.clone())
            .collect()
    }

    /// Take the seat's watch of `name` as seen: the seat is here, so a watch with no `until`
    /// starts its life again. `true` when anything moved.
    pub fn renew(&mut self, seat: &str, now_ms: u64) -> bool {
        let Some(list) = self.by_seat.get_mut(seat) else {
            return false;
        };
        let mut moved = false;
        for w in list.iter_mut().filter(|w| w.until.is_none()) {
            // Never backwards: a clock that steps back, or a store written by a box ahead of this
            // one, must not shorten a watch's life.
            if w.renewed_ms < now_ms {
                w.renewed_ms = now_ms;
                moved = true;
            }
        }
        moved
    }

    /// Drop what has expired - a seat that has gone, a watch past its `until`. `true` when the
    /// stored state changed and must be written again.
    pub fn prune(&mut self, now_ms: u64) -> bool {
        let mut moved = false;
        self.by_seat.retain(|_, list| {
            let before = list.len();
            list.retain(|w| w.live(now_ms));
            moved |= list.len() != before;
            !list.is_empty()
        });
        moved
    }

    /// Put a watch back from the log, with its regex built once here rather than once per message:
    /// a compiled machine is not on the wire, so a replayed `Regex` arrives without one.
    pub fn restored(&mut self, seat: &str, mut watch: Watch) {
        if watch.name.is_empty() {
            return;
        }
        if let Matcher::Regex { pattern, compiled } = &mut watch.matcher
            && compiled.is_none()
        {
            *compiled = compile(pattern).ok().map(Box::new);
        }
        let list = self.by_seat.entry(seat.to_string()).or_default();
        match list.iter_mut().find(|w| w.name == watch.name) {
            Some(slot) => *slot = watch,
            None => list.push(watch),
        }
    }

    /// Is this seat keeping a watch of that name? What a replay of `remove` asks.
    pub fn remove_quietly(&mut self, seat: &str, name: &str) {
        if let Some(list) = self.by_seat.get_mut(seat) {
            list.retain(|w| w.name != name);
            if list.is_empty() {
                self.by_seat.remove(seat);
            }
        }
    }
}

/// The filters as written, trimmed and without the empties: `[""]` is no filter at all.
fn clean(list: Vec<String>) -> Vec<String> {
    list.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// How a matcher reads in a list: `serenedb`, `regex /serene[dn]b/`, `meaning "the store" ≥0.80`.
pub fn describe(matcher: &Matcher) -> String {
    match matcher {
        Matcher::Like { text } => text.clone(),
        Matcher::Regex { pattern, .. } => format!("regex /{pattern}/"),
        Matcher::Meaning { like, threshold } => format!("meaning \"{like}\" ≥{threshold:.2}"),
    }
}

/// One watch as a reader sees it: the name it is removed by, and the line a list prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub name: String,
    pub line: String,
}

/// One line per watch, as `room_watch list` and the roster print it: what a person reads. `now` is
/// the room's clock, so an expiry reads as a length of time and not as a number nobody can place.
pub fn line(w: &Watch, now: u64) -> String {
    let mut out = format!("{}: {}", w.name, describe(&w.matcher));
    if !w.rooms.is_empty() {
        out.push_str(&format!(" · rooms {}", w.rooms.join(",")));
    }
    if !w.authors.is_empty() {
        out.push_str(&format!(" · from {}", w.authors.join(",")));
    }
    if !w.kinds.is_empty() {
        out.push_str(&format!(" · kinds {}", w.kinds.join(",")));
    }
    out.push_str(&match w.until {
        Some(until) => format!(" · ends in {}", spelled(until.saturating_sub(now))),
        None => " · while this seat is here".to_string(),
    });
    out
}

/// A length of time as a person says it: `45s`, `12m`, `2h`, `3d`.
fn spelled(ms: u64) -> String {
    for (unit, name) in [(86_400_000u64, "d"), (3_600_000, "h"), (60_000, "m")] {
        if ms >= unit {
            return format!("{}{name}", ms / unit);
        }
    }
    format!("{}s", ms / 1_000)
}

/// The seat word a watcher's own text can be filtered by: `operator` for a person, `session` for
/// anything a daemon speaks for. Here so a filter list and a listing spell them once.
pub fn seat_word(seat: Seat) -> &'static str {
    seat.word()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(author: &str, text: &str) -> Message {
        Message {
            seq: 1,
            ts: 1,
            room: "host".into(),
            author: author.into(),
            kind: Seat::Session,
            to: None,
            thread: None,
            fleet_id: None,
            thread_fleet: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            text: text.into(),
            via: Vec::new(),
        }
    }

    fn ask(name: &str, of: serde_json::Value) -> Ask {
        Ask {
            name: name.into(),
            of,
            ..Ask::default()
        }
    }

    #[test]
    fn a_string_is_a_substring_and_an_object_says_which() {
        let Ok(Matcher::Like { text }) = Matcher::parse(&serde_json::json!("SereneDB")) else {
            panic!("a string is a substring");
        };
        assert_eq!(text, "SereneDB");
        assert!(matches!(
            Matcher::parse(&serde_json::json!({"regex": "^#\\d+"})),
            Ok(Matcher::Regex { .. })
        ));
        assert!(matches!(
            Matcher::parse(&serde_json::json!({"like": "the store", "threshold": 0.7})),
            Ok(Matcher::Meaning { threshold, .. }) if (threshold - 0.7).abs() < 1e-6
        ));
        // A threshold that is not a cosine, a pattern past the bound, and nothing at all.
        assert!(Matcher::parse(&serde_json::json!({"like": "x", "threshold": 2})).is_err());
        assert!(Matcher::parse(&serde_json::json!("x".repeat(MAX_PATTERN + 1))).is_err());
        assert!(Matcher::parse(&serde_json::json!({"regex": "("})).is_err());
        assert!(Matcher::parse(&serde_json::json!({"neither": "x"})).is_err());
    }

    #[test]
    fn a_watch_reads_rooms_authors_and_kinds_before_the_text() {
        let mut watches = Watches::default();
        let w = watches
            .add(
                "s-a",
                Ask {
                    name: "serenedb".into(),
                    of: serde_json::json!("serenedb"),
                    rooms: vec!["42ce9f1aae08".into()],
                    authors: vec!["cc@serenedb".into()],
                    kinds: vec!["post".into()],
                    until: None,
                },
                1_000,
            )
            .expect("a watch");
        let mut m = msg("cc@serenedb:review", "serenedb retriage #3010");
        m.room = "project/42ce9f1aae08".into();
        let not_mine = |_: &str| false;
        assert!(
            w.matches(&m, not_mine, 1_000, None),
            "the key names the room"
        );
        // The author's own line never matches its watch.
        assert!(!w.matches(&m, |a: &str| a == "cc@serenedb:review", 1_000, None));
        // Another room, another author, another kind, another text.
        let mut other = m.clone();
        other.room = "project/ffffffffffff".into();
        assert!(!w.matches(&other, not_mine, 1_000, None));
        let mut from = m.clone();
        from.author = "s-b".into();
        assert!(!w.matches(&from, not_mine, 1_000, None));
        let mut fyi = m.clone();
        fyi.refs = vec![crate::chat::Ref {
            kind: crate::chat::SAY.to_string(),
            id: "fyi".to_string(),
        }];
        assert!(
            !w.matches(&fyi, not_mine, 1_000, None),
            "an fyi is not a post"
        );
        // A seat word is a kind too: the operator's own line is `operator`, not `session`.
        let mut from_the_person = m.clone();
        from_the_person.kind = Seat::Operator;
        from_the_person.author = "operator".into();
        assert!(!w.matches(&from_the_person, not_mine, 1_000, None));
        let mut text = m.clone();
        text.text = "stroppy conforms".into();
        assert!(!w.matches(&text, not_mine, 1_000, None));
    }

    #[test]
    fn a_regex_is_walked_over_a_bounded_haystack() {
        let mut watches = Watches::default();
        let w = watches
            .add(
                "s-a",
                ask("numeric", serde_json::json!({"regex": "#3\\d{3}"})),
                1_000,
            )
            .expect("a watch");
        assert!(w.matches(&msg("s-b", "see #3010"), |_| false, 1_000, None));
        assert!(!w.matches(&msg("s-b", "see #4010"), |_| false, 1_000, None));
        // Past the bound the matcher never looks, so a pattern that would match at byte 5000
        // does not match at all - the run-time limit is the haystack's.
        let tail = format!("{} #3010", "x".repeat(MAX_SEARCHED));
        assert!(!w.matches(&msg("s-b", &tail), |_| false, 1_000, None));
    }

    #[test]
    fn a_meaning_watch_needs_a_door_and_a_threshold() {
        #[derive(Debug)]
        struct Planted(f32);
        impl Meaning for Planted {
            fn score(&self, _wanted: &str, _said: &str) -> Option<f32> {
                Some(self.0)
            }
        }
        let mut watches = Watches::default();
        let w = watches
            .add(
                "s-a",
                ask(
                    "store",
                    serde_json::json!({"like": "the store is slow", "threshold": 0.8}),
                ),
                1_000,
            )
            .expect("a watch");
        let door = Planted(0.91);
        assert!(w.matches(
            &msg("s-b", "queries are taking seconds"),
            |_| false,
            1_000,
            Some(&door)
        ));
        let low = Planted(0.42);
        assert!(!w.matches(
            &msg("s-b", "queries are taking seconds"),
            |_| false,
            1_000,
            Some(&low)
        ));
        // No door at all is no score, and no score is no match.
        assert!(!w.matches(
            &msg("s-b", "queries are taking seconds"),
            |_| false,
            1_000,
            None
        ));
    }

    #[test]
    fn the_cap_the_expiry_and_the_name_are_checked_at_the_door() {
        let mut watches = Watches::default();
        for i in 0..MAX_WATCHES {
            watches
                .add("s-a", ask(&format!("w{i}"), serde_json::json!("x")), 1_000)
                .expect("under the cap");
        }
        let over = watches.add("s-a", ask("one-more", serde_json::json!("x")), 1_000);
        let said = over.expect_err("the ninth watch is past the cap");
        assert!(said.contains("8"), "{said}");
        // A second seat has its own eight.
        assert!(
            watches
                .add("s-b", ask("w0", serde_json::json!("x")), 1_000)
                .is_ok()
        );
        // A name already held, an expiry already past, and a name that is not one.
        assert!(
            watches
                .add("s-a", ask("W0", serde_json::json!("x")), 1_000)
                .is_err()
        );
        assert!(
            watches
                .add(
                    "s-c",
                    Ask {
                        until: Some("".into()),
                        ..ask("late", serde_json::json!("x"))
                    },
                    1_000
                )
                .is_err()
        );
        // A length of time this build cannot read, and one past the month a watch may stand.
        assert!(
            watches
                .add(
                    "s-c",
                    Ask {
                        until: Some("soon".into()),
                        ..ask("soon", serde_json::json!("x"))
                    },
                    1_000
                )
                .is_err()
        );
        assert!(
            watches
                .add(
                    "s-c",
                    Ask {
                        until: Some("40d".into()),
                        ..ask("long", serde_json::json!("x"))
                    },
                    1_000
                )
                .is_err()
        );
        assert_eq!(until_ms(1_000, "30m"), Ok(1_000 + 30 * 60_000));
        assert_eq!(until_ms(0, "2h"), Ok(2 * 60 * 60_000));
        assert_eq!(until_ms(0, "90s"), Ok(90_000));
        assert_eq!(until_ms(0, "5"), Ok(5 * 60_000), "a bare number is minutes");
        assert!(
            watches
                .add("s-c", ask("has space", serde_json::json!("x")), 1_000)
                .is_err()
        );
        assert!(watches.remove("s-a", "nothing").is_err());
        // An expired watch is gone: it is not listed, does not count against the cap, and does
        // not catch a message said after it ended.
        assert!(watches.remove("s-a", "w0").is_ok());
        let ended = watches
            .add(
                "s-a",
                Ask {
                    until: Some("1s".into()),
                    ..ask("soon", serde_json::json!("x"))
                },
                1_000,
            )
            .expect("a watch that ends later");
        assert!(ended.live(1_500) && !ended.live(2_500));
        assert!(watches.prune(2_500));
        assert!(watches.of("s-a", 2_500).iter().all(|w| w.name != "soon"));
    }

    #[test]
    fn a_watch_with_no_until_lives_as_long_as_its_seat() {
        let mut watches = Watches::default();
        watches
            .add("s-a", ask("serenedb", serde_json::json!("serenedb")), 1_000)
            .expect("a watch");
        let seat = "s-a";
        // A day of silence is a seat that ended.
        assert_eq!(watches.of(seat, 1_000 + LIFE_MS).len(), 1);
        assert!(watches.of(seat, 1_000 + LIFE_MS + 1).is_empty());
        // A seat that comes back renews it.
        watches.renew(seat, 1_000 + LIFE_MS + 1);
        assert_eq!(watches.of(seat, 2 * LIFE_MS).len(), 1);
        // A watch with an `until` is not moved by a reconnect.
        watches
            .add(
                seat,
                Ask {
                    until: Some("49s".into()),
                    ..ask("for-a-while", serde_json::json!("x"))
                },
                1_000,
            )
            .expect("a watch");
        watches.renew(seat, 40_000);
        let live = watches.of(seat, 60_000);
        assert!(
            live.iter().all(|w| w.name != "for-a-while"),
            "an `until` is not moved by a reconnect: {live:?}"
        );
    }
}
