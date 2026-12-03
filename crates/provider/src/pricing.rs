//! A door's published time-of-day pricing: which hours of the day cost more, by how much, and when
//! the window turns. Data and never a rule - the record is the provider's own, [dated](`Pricing::fetched`),
//! and a door with no record is [`Price::Flat`] rather than a guessed default.
//!
//! `data/pricing-windows.json` is the record. Taking it again is a person reading the page named in
//! a door's `source` and transcribing the sentence the record keeps in `says`: the hours are prose on
//! the provider's page, and a script that guessed them from markup would be a rule of this tree.
//! The `fetched_at` date is the day the page was read, and `crates/provider/src/pricing.rs`'s tests
//! pin that the vendored record still carries one.
//!
//! A record is refused, not trusted, when its fetched date is missing or unreadable, when its zone
//! is not one this tree reads, when a range is malformed or crosses midnight, or when it names no
//! hours at all. A refused door says so ([`Door::Refused`]); it is not drawn as `flat`, because
//! `flat` is a fact about the price and a refusal is a fact about the file.
//!
//! **One meter, one record, however many doors it is reached by.** `deepseek` and
//! `deepseek-anthropic` are the same models at the same price over two protocols; the record names
//! the second in `also` rather than transcribing the page twice, so two doors cannot drift apart.
//!
//! **These windows are the DOOR's, never a plan's.** How much of a plan is spent and when it resets
//! are [`crate::usage_poll`]'s, read from the plan's own answer at runtime; nothing here names a
//! plan, a share or a reset, and nothing in this tree may write one down.

use std::collections::BTreeMap;

/// The vendored record, compiled in: a box with no cache and no network still knows what a door
/// publishes, and the date it was read is on the record rather than in this file.
pub const DATA: &str = include_str!("../data/pricing-windows.json");

/// The only zone a source states, and therefore the only one this reads. A record naming any other
/// is refused: reading `America/New_York` as UTC would be a guessed default in the one place the
/// brief forbids one.
const ZONE: &str = "UTC";

const MINUTES: u64 = 1_440;

/// One door's published pricing, as its source stated it on [`Pricing::fetched`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pricing {
    /// The door this belongs to, as a preset names it (`deepseek`).
    pub door: String,
    /// Where the numbers came from, verbatim - the page, not this repository.
    pub source: String,
    /// The date the page said this, as `YYYYMMDD`. The record's whole authority: absent, it is refused.
    pub fetched: u32,
    /// The days the expensive ranges apply to, ISO (`1` Monday .. `7` Sunday). Every other day is
    /// off-peak in full.
    pub days: Vec<u8>,
    /// The expensive part of those days, as `[from, to)` in minutes past midnight in [`ZONE`],
    /// ascending and not crossing midnight.
    pub expensive: Vec<(u32, u32)>,
    /// What an off-peak hour costs against a peak one, as the source publishes it: 50 is `-50%`.
    pub discount_percent: u32,
    /// The source's own sentence, kept so a reader can check the transcription rather than trust it.
    pub says: String,
    /// What the source excludes and this record cannot carry - named so nobody reads the record as
    /// complete. A holiday it does not know is read as a peak day, which errs towards saying so.
    pub except: Option<String>,
}

/// What an instant costs on one door.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Price {
    /// The hours cost the same: the door publishes no time-of-day pricing, or none this tree reads.
    Flat,
    /// The expensive window, and when it ends, Unix millis.
    Peak { until_ms: u64 },
    /// A discounted window, its discount and when it ends. `discount_percent` is the record's
    /// number: a door that publishes a window and no discount says 0 rather than an invented one.
    OffPeak {
        until_ms: u64,
        discount_percent: u32,
    },
}

/// One door in the record: priced, or refused with the reason it was not trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Door {
    Priced(Box<Pricing>),
    Refused(String),
}

/// The parsed record, once per process. A file that will not parse at all answers an empty map,
/// and every door is then `flat` - the same answer as a box that never read one.
pub fn doors() -> &'static BTreeMap<String, Door> {
    static PARSED: std::sync::OnceLock<BTreeMap<String, Door>> = std::sync::OnceLock::new();
    PARSED.get_or_init(|| parse(DATA))
}

/// The record for one door, as a preset names it. `None` when the record says nothing about it.
pub fn door(name: &str) -> Option<&'static Door> {
    doors().get(name)
}

/// `YYYY-MM-DD` as `YYYYMMDD`, the shape [`Pricing::fetched`] keeps so it orders as a number.
fn parsed_date(text: &str) -> Option<u32> {
    let mut parts = text.trim().split('-');
    let y: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    (parts.next().is_none() && (1..=12).contains(&m) && (1..=31).contains(&d))
        .then_some(y * 10_000 + m * 100 + d)
}

/// `HH:MM` as minutes past midnight. A string this cannot read is `None`, never a zero - a zero
/// would be a real instant, and a mistyped range would silently move.
fn parsed_clock(text: &str) -> Option<u32> {
    let (h, m) = text.trim().split_once(':')?;
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// One door's record from its JSON, or the reason it will not be trusted.
fn one(door: &str, v: &serde_json::Value) -> Result<Pricing, String> {
    let source = v["source"].as_str().unwrap_or_default().trim();
    if source.is_empty() {
        return Err("no source page named".into());
    }
    let fetched = v["fetched_at"]
        .as_str()
        .and_then(parsed_date)
        .ok_or("no fetched_at date, and a record with no date is refused rather than trusted")?;
    let zone = v["zone"].as_str().unwrap_or_default().trim();
    if zone != ZONE {
        return Err(format!(
            "zone {zone:?} is not one this tree reads (only {ZONE}, the one a source states)"
        ));
    }
    let expensive = v["expensive"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or("names no expensive hours")?;
    let mut ranges = Vec::with_capacity(expensive.len());
    for pair in expensive {
        let (from, to) = match pair.as_array().map(|p| (p.first(), p.get(1))) {
            Some((Some(a), Some(b))) => (a, b),
            _ => return Err("an expensive range is not a [from, to] pair".into()),
        };
        let from = from
            .as_str()
            .and_then(parsed_clock)
            .ok_or("an expensive range's start is not HH:MM")?;
        let to = to
            .as_str()
            .and_then(parsed_clock)
            .ok_or("an expensive range's end is not HH:MM")?;
        if from >= to {
            return Err(
                "an expensive range ends before it starts: a range over midnight is two".into(),
            );
        }
        ranges.push((from, to));
    }
    ranges.sort_unstable();
    let days = v["days"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or("names no days the expensive hours apply to")?
        .iter()
        .map(|d| d.as_u64().filter(|n| (1..=7).contains(n)).map(|n| n as u8))
        .collect::<Option<Vec<u8>>>()
        .ok_or("a day is not ISO 1..7")?;
    let discount = v["discount_percent"]
        .as_u64()
        .filter(|n| *n <= 100)
        .ok_or("no discount_percent between 0 and 100")?;
    Ok(Pricing {
        door: door.to_string(),
        source: source.to_string(),
        fetched,
        days,
        expensive: ranges,
        discount_percent: discount as u32,
        says: v["says"].as_str().unwrap_or_default().trim().to_string(),
        except: v["except"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    })
}

/// The whole record: one [`Door`] per entry, refused ones included, so a broken record is visible
/// rather than absent. An entry's `also` names the other doors the same meter is reached by - one
/// price over two protocols - and each of them is that same record.
pub fn parse(text: &str) -> BTreeMap<String, Door> {
    let mut out = BTreeMap::new();
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return out;
    };
    for (name, entry) in v["doors"].as_object().into_iter().flatten() {
        let door = match one(name, entry) {
            Ok(p) => Door::Priced(Box::new(p)),
            Err(why) => Door::Refused(why),
        };
        for alias in entry["also"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str())
        {
            out.insert(alias.to_string(), door.clone());
        }
        out.insert(name.clone(), door);
    }
    out
}

/// The ISO weekday of a day count: 1970-01-01 was a Thursday, which is 4.
fn weekday_of(day: i64) -> u8 {
    (day + 3).rem_euclid(7) as u8 + 1
}

impl Pricing {
    /// Whether `day`'s hours are the EXPENSIVE ones.
    fn expensive_day(&self, day: i64) -> bool {
        self.days.contains(&weekday_of(day))
    }

    /// Whether the minute `m` past the epoch is an expensive one. A range is `[from, to)`, so the
    /// minute a range ENDS on is already the other side: that is the instant a window turns at.
    fn peak_at(&self, m: i64) -> bool {
        let (day, minute) = (m.div_euclid(MINUTES as i64), m.rem_euclid(MINUTES as i64));
        let minute = minute as u32;
        self.expensive_day(day)
            && self
                .expensive
                .iter()
                .any(|(from, to)| (*from..*to).contains(&minute))
    }

    /// What an instant costs, and when that answer next changes. Every edge is a candidate - a
    /// range's start or end on an expensive day, and every midnight - and `until` is the nearest
    /// candidate after `now_ms` at which the ANSWER is different. A midnight the answer survives
    /// is not a turn: a Thursday evening is off-peak until Friday's first hour, not until Friday's
    /// midnight.
    pub fn at(&self, now_ms: u64) -> Price {
        let minutes = (now_ms / 60_000) as i64;
        let peak = self.peak_at(minutes);
        // Eight days of candidates covers a weekend and a two-day holiday either side of one.
        let mut until: Option<i64> = None;
        for d in minutes.div_euclid(MINUTES as i64)..=minutes.div_euclid(MINUTES as i64) + 8 {
            let start = d * MINUTES as i64;
            let mut edges = vec![start];
            if self.expensive_day(d) {
                for (from, to) in &self.expensive {
                    edges.push(start + *from as i64);
                    edges.push(start + *to as i64);
                }
            }
            for at in edges {
                if at > minutes && self.peak_at(at) != peak {
                    until = Some(until.map_or(at, |u: i64| u.min(at)));
                }
            }
        }
        // A parsed record names hours and days, so a turn exists within eight days; `flat` here is
        // the total function's floor and not a reading of any record.
        let Some(until) = until else {
            return Price::Flat;
        };
        let until_ms = until as u64 * 60_000;
        match peak {
            true => Price::Peak { until_ms },
            false => Price::OffPeak {
                until_ms,
                discount_percent: self.discount_percent,
            },
        }
    }
}

/// The words a head draws for a state: `PEAK until 18:30`, `off-peak -50% until 02:30`, `flat`.
/// `now_ms` and `offset_s` are the head's own clock and zone, so the instant on the row is the
/// operator's wall clock and not the record's.
pub fn words(price: Price, now_ms: u64, offset_s: i64) -> String {
    match price {
        Price::Flat => "flat".to_string(),
        Price::Peak { until_ms } => format!(
            "PEAK until {}",
            crate::usage_poll::clock(until_ms, now_ms, offset_s)
        ),
        Price::OffPeak {
            until_ms,
            discount_percent,
        } => {
            let pct = match discount_percent {
                0 => String::new(),
                n => format!(" -{n}%"),
            };
            format!(
                "off-peak{pct} until {}",
                crate::usage_poll::clock(until_ms, now_ms, offset_s)
            )
        }
    }
}

/// The notice a TURN of the window is said as, once: `peak started until 18:30`, `off-peak started
/// -50% until 02:30`. `None` for `flat`, which cannot turn.
pub fn notice(price: Price, now_ms: u64, offset_s: i64) -> Option<String> {
    match price {
        Price::Flat => None,
        Price::Peak { until_ms } => Some(format!(
            "peak started until {}",
            crate::usage_poll::clock(until_ms, now_ms, offset_s)
        )),
        Price::OffPeak {
            until_ms,
            discount_percent,
        } => {
            let pct = match discount_percent {
                0 => String::new(),
                n => format!(" -{n}%"),
            };
            Some(format!(
                "off-peak started{pct} until {}",
                crate::usage_poll::clock(until_ms, now_ms, offset_s)
            ))
        }
    }
}

/// The register a state is drawn in, as a level a head reads the way `models.limits` reads its
/// own: `1` is the expensive window (the head paints it as a warning), `2` a record that could not
/// be trusted, `0` a discounted window, and `3` a door whose price does not move with the hour
/// (`flat`, which a card says once rather than beside every model).
pub fn level(price: Price) -> usize {
    match price {
        Price::Peak { .. } => 1,
        Price::OffPeak { .. } => 0,
        Price::Flat => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-03T00:00:00Z, a Thursday.
    const THURSDAY: u64 = 1_796_256_000_000;
    /// 2026-12-05T00:00:00Z, a Saturday.
    const SATURDAY: u64 = 1_796_428_800_000;
    const H: u64 = 3_600_000;

    fn record(extra: &str) -> String {
        format!(
            r#"{{"doors": {{"deepseek": {{"source": "https://example.test/pricing", "fetched_at":
            "2026-12-03", "zone": "UTC", "expensive": [["01:00", "04:00"], ["06:00", "10:00"]],
            "days": [1, 2, 3, 4, 5], "discount_percent": 50 {extra}}}}}}}"#
        )
    }

    fn priced() -> Pricing {
        match parse(&record("")).remove("deepseek") {
            Some(Door::Priced(p)) => *p,
            other => panic!("the record must be priced: {other:?}"),
        }
    }

    /// Both sides of one boundary, and the turn is the range's own end: `06:00 - 10:00` on a
    /// Thursday is peak until 10:00, then off-peak until the next range's start, and the words are
    /// the operator's wall clock (`offset_s`), not the record's UTC.
    #[test]
    fn a_boundary_is_peak_on_one_side_and_off_peak_on_the_other() {
        let p = priced();
        // 06:00 UTC: the second range starts.
        let at = THURSDAY + 6 * H;
        assert_eq!(
            p.at(at),
            Price::Peak {
                until_ms: THURSDAY + 10 * H
            }
        );
        assert_eq!(
            words(p.at(at), at, 0),
            "PEAK until 10:00",
            "the range's end, in the record's own zone"
        );
        // A zone an hour east of UTC: the same instant is 07:00 there and turns at 11:00.
        assert_eq!(words(p.at(at), at, 3600), "PEAK until 11:00");
        // One millisecond later than the end: off-peak, until the next expensive start.
        let after = THURSDAY + 10 * H;
        let next_day = THURSDAY + 24 * H + H;
        assert_eq!(
            p.at(after),
            Price::OffPeak {
                until_ms: next_day,
                discount_percent: 50
            }
        );
        assert_eq!(words(p.at(after), after, 3600), "off-peak -50% until 02:00");
    }

    /// A Saturday is off-peak in full, and its turn is Monday's first hour - named, because it is
    /// more than a day away.
    #[test]
    fn a_weekend_is_off_peak_until_monday() {
        let p = priced();
        let sat = SATURDAY + 12 * H;
        assert_eq!(
            p.at(sat),
            Price::OffPeak {
                until_ms: SATURDAY + 2 * 24 * H + H,
                discount_percent: 50
            }
        );
        assert_eq!(words(p.at(sat), sat, 0), "off-peak -50% until Mon 01:00");
    }

    /// Every hour of eight days, walked: the state at each instant is the state the rules give,
    /// and `until` is the very next hour at which that answer changes.
    #[test]
    fn the_turn_is_always_the_next_instant_the_answer_changes() {
        let p = priced();
        let mut at = THURSDAY;
        for _ in 0..8 * 24 {
            let now = p.at(at);
            let next = p.at(at + H);
            let until = match now {
                Price::Peak { until_ms } | Price::OffPeak { until_ms, .. } => until_ms,
                Price::Flat => panic!("a priced door is never flat"),
            };
            assert!(until > at, "{at} turns at {until}");
            if now != next {
                assert_eq!(until, at + H, "the turn is the hour the answer changes at");
                assert_eq!(p.at(until), next, "the state at the turn is the next one");
            } else {
                assert!(until > at + H, "a steady hour does not turn inside itself");
                assert_ne!(p.at(until), now, "the turn does change the answer");
            }
            at += H;
        }
    }

    /// A record with no date is refused, and a refused door is not drawn as `flat` - `flat` is a
    /// fact about the price, a refusal a fact about the file.
    #[test]
    fn a_record_with_no_fetched_date_is_refused_rather_than_trusted() {
        let undated = r#"{"doors": {"deepseek": {"source": "https://example.test/p", "zone": "UTC",
            "expensive": [["01:00", "04:00"]], "days": [1], "discount_percent": 50}}}"#;
        match parse(undated).remove("deepseek") {
            Some(Door::Refused(why)) => assert!(why.contains("fetched_at"), "{why}"),
            other => panic!("an undated record must be refused: {other:?}"),
        }
        let bad = r#"{"doors": {"deepseek": {"source": "https://example.test/p",
            "fetched_at": "yesterday", "zone": "UTC", "expensive": [["01:00", "04:00"]],
            "days": [1], "discount_percent": 50}}}"#;
        assert!(matches!(
            parse(bad).remove("deepseek"),
            Some(Door::Refused(_))
        ));
    }

    #[test]
    fn a_range_that_cannot_be_read_is_refused_and_so_is_a_zone_this_tree_cannot_read() {
        // A range over midnight is two ranges; read as one it would be an hour that never comes.
        let over = record("").replace("[\"06:00\", \"10:00\"]", "[\"22:00\", \"02:00\"]");
        assert!(matches!(
            parse(&over).remove("deepseek"),
            Some(Door::Refused(_))
        ));
        let zone = record("").replace("\"UTC\"", "\"Asia/Shanghai\"");
        match parse(&zone).remove("deepseek") {
            Some(Door::Refused(why)) => assert!(why.contains("zone"), "{why}"),
            other => panic!("a zone this tree cannot read is refused: {other:?}"),
        }
        let day = record("").replace("[1, 2, 3, 4, 5]", "[0, 8]");
        assert!(matches!(
            parse(&day).remove("deepseek"),
            Some(Door::Refused(_))
        ));
        let no_hours = record("").replace("[[\"01:00\", \"04:00\"], [\"06:00\", \"10:00\"]]", "[]");
        assert!(matches!(
            parse(&no_hours).remove("deepseek"),
            Some(Door::Refused(_))
        ));
    }

    /// The vendored record parses, carries its date and its source, and says what the source said.
    #[test]
    fn the_vendored_record_carries_its_date_and_its_source() {
        let Some(Door::Priced(p)) = door("deepseek") else {
            panic!(
                "the vendored record must price deepseek: {:?}",
                door("deepseek")
            );
        };
        assert_eq!(p.fetched, 20_261_203);
        assert!(p.source.starts_with("https://api-docs.deepseek.com/"));
        assert!(
            p.says.contains("half of the peak rates"),
            "the source's own sentence is kept: {}",
            p.says
        );
        assert!(
            p.at(THURSDAY + 2 * H) != Price::Flat,
            "deepseek publishes windows, so no hour is flat"
        );
        assert_eq!(door("no-such-door"), None);
        // One meter over two protocols is one record, not two transcriptions of one page.
        let Some(Door::Priced(anthropic)) = door("deepseek-anthropic") else {
            panic!(
                "the anthropic door is the same price: {:?}",
                door("deepseek-anthropic")
            );
        };
        assert_eq!(anthropic.fetched, p.fetched);
        assert_eq!(anthropic.expensive, p.expensive);
    }

    /// The discount on the words is the record's number, not a constant of this file.
    #[test]
    fn the_discount_is_the_records_number() {
        let p = match parse(
            &record("").replace("\"discount_percent\": 50", "\"discount_percent\": 70"),
        )
        .remove("deepseek")
        {
            Some(Door::Priced(p)) => *p,
            other => panic!("{other:?}"),
        };
        let at = THURSDAY + 12 * H;
        assert_eq!(words(p.at(at), at, 0), "off-peak -70% until 01:00");
    }

    /// The window that outlives a day is the one that taught this lesson: deepseek's weekend off-peak
    /// runs Fri 10:00 to Mon 01:00, and the clock names the weekday while the end is over a day away
    /// and only the hour once it is nearer - so the SAME state renders two ways while it stands. A
    /// session told by those words would be told `off-peak started` twice.
    #[test]
    fn a_window_that_outlives_a_day_renders_two_ways_without_turning() {
        let p = priced();
        let friday = THURSDAY + 24 * H + 11 * H;
        let sunday = THURSDAY + 3 * 24 * H + 2 * H;
        assert_eq!(
            p.at(friday),
            p.at(sunday),
            "one window: nothing turned between Friday morning and Sunday night"
        );
        assert_eq!(
            words(p.at(friday), friday, 0),
            "off-peak -50% until Mon 01:00"
        );
        assert_eq!(words(p.at(sunday), sunday, 0), "off-peak -50% until 01:00");
    }

    /// The notice names the window that just started, once per turn: the words a head shows and
    /// the notice a session is told are the same instant.
    #[test]
    fn the_notice_names_the_window_that_started() {
        let p = priced();
        let peak = THURSDAY + 6 * H;
        assert_eq!(
            notice(p.at(peak), peak, 0).unwrap(),
            "peak started until 10:00"
        );
        let off = THURSDAY + 12 * H;
        assert_eq!(
            notice(p.at(off), off, 0).unwrap(),
            "off-peak started -50% until 01:00"
        );
        assert_eq!(notice(Price::Flat, off, 0), None);
        assert_eq!(level(Price::Flat), 3, "a flat door is its own register");
        assert_eq!(level(p.at(peak)), 1, "the expensive window is the warning");
        assert_eq!(level(p.at(off)), 0);
    }
}
