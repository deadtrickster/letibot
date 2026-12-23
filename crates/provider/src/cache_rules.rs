//! What each door says about its prompt cache: how long an entry is held, what a cached token
//! costs against an uncached one, and whether a hit restarts the clock. Data and never a policy -
//! the record is the provider's own, [dated](`CacheRule::fetched`), and a door with no record is
//! [`Option::None`] rather than a guessed default.
//!
//! `data/prompt-cache.json` is the record. Taking it again is a person reading the page named in a
//! door's `source` and transcribing the sentences the record keeps in `says`: a TTL and a cached
//! rate are prose on the provider's page, and a script that guessed them from markup would be a
//! rule of this tree. The `fetched_at` date is the day the page was read, and the tests here pin
//! that the vendored record still carries one.
//!
//! A record is refused, not trusted, when its fetched date is missing or unreadable, when it
//! names no cached rate, or when a rate is out of its range. A refused door says so
//! ([`Door::Refused`]); it is not drawn as a door with a flat cache, because a flat cache is a
//! fact about the provider and a refusal is a fact about the file.
//!
//! **A TTL of `null` is the answer, not a gap.** DeepSeek and Z.AI price a cached token and say
//! nothing about how long the entry lives; those records carry `ttl_s: null` and a keep-warm is
//! never timed against them. Inventing an hour there would spend real requests on a rule nobody
//! published.
//!
//! **One meter, one record, however many doors it is reached by** (the `also` list, as in
//! [`crate::pricing`]).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

/// The vendored record, compiled in: a box with no cache and no network still knows what a door
/// publishes, and the date it was read is on the record rather than in this file.
pub const DATA: &str = include_str!("../data/prompt-cache.json");

/// One door's published prompt-cache rules, as its source stated them on [`CacheRule::fetched`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheRule {
    /// The door this belongs to, as a preset names it (`kimi-code`).
    pub door: String,
    /// Where the numbers came from, verbatim - the page, not this repository. A record built from
    /// `providers.toml` says so here, and that is the only way this field is not a URL.
    pub source: String,
    /// The date the page said this, as `YYYYMMDD`. The record's whole authority: absent, it is
    /// refused. `0` means the operator's own word in `providers.toml`, which has no page date.
    pub fetched: u32,
    /// How long the door holds a cached prefix after the last request that touched it, in seconds.
    /// `None` is the door's own silence, and a silent door is never keep-warmed.
    pub ttl_s: Option<u64>,
    /// The TTL tiers the door offers, shortest first, when it names more than one.
    pub ttl_tiers_s: Vec<u64>,
    /// What a cached input token costs as a thousandth of an uncached one: 100 is a tenth.
    pub cached_per_mille: u64,
    /// What writing the prefix into the cache costs as a thousandth of an uncached input token.
    /// A door that bills no separate write says 1000 rather than nothing.
    pub write_per_mille: u64,
    /// Whether a request that HITS the cache restarts its clock. This is the whole basis of a
    /// keep-warm, and `None` is the source not saying so.
    pub refreshes_on_hit: Option<bool>,
    /// True when the meter is a box the operator runs: no page answers, the probe does
    /// (`crate::prefix_cache`), and no per-token price is spent either way.
    pub self_hosted: bool,
    /// The source's own sentences, kept so a reader can check the transcription rather than trust it.
    pub says: String,
    /// What the source excludes and this record cannot carry - named so nobody reads the record as
    /// complete.
    pub except: Option<String>,
}

/// What is known about one door's cache: the record, or the reason it will not be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Door {
    /// A record that read cleanly.
    Known(Box<CacheRule>),
    /// An entry that is in the file and will not be trusted, with the reason.
    Refused(String),
}

static PARSED: OnceLock<BTreeMap<String, Door>> = OnceLock::new();

/// The parsed vendored record, once per process.
pub fn doors() -> &'static BTreeMap<String, Door> {
    PARSED.get_or_init(|| parse(DATA))
}

/// What the vendored record says about `name`. `None` is a door with no record at all: not a flat
/// cache, and never a reason to send a keep-warm.
pub fn door(name: &str) -> Option<&Door> {
    doors().get(name)
}

/// `YYYY-MM-DD` as `YYYYMMDD`, as [`crate::pricing`] reads it.
fn parsed_date(text: &str) -> Option<u32> {
    let mut parts = text.trim().split('-');
    let y: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    (parts.next().is_none() && (1..=12).contains(&m) && (1..=31).contains(&d))
        .then_some(y * 10_000 + m * 100 + d)
}

/// One door's record from its JSON, or the reason it will not be trusted.
fn one(door: &str, v: &serde_json::Value) -> Result<CacheRule, String> {
    let source = v["source"].as_str().unwrap_or_default().trim();
    if source.is_empty() {
        return Err("no source page named".into());
    }
    let fetched = v["fetched_at"]
        .as_str()
        .and_then(parsed_date)
        .ok_or("no fetched_at date, and a record with no date is refused rather than trusted")?;
    let cached = v["cached_per_mille"]
        .as_u64()
        .filter(|n| *n <= 1000)
        .ok_or("no cached_per_mille between 0 and 1000")?;
    // A write rate is optional: the door that bills none pays the input rate for it (Kimi's page
    // says so plainly), which is 1000 and not a gap.
    let write = match v["write_per_mille"].as_u64() {
        Some(n) if n <= 4000 => n,
        Some(_) => {
            return Err("a write rate over 4x the input rate is not a number this reads".into());
        }
        None => 1000,
    };
    let ttl = match &v["ttl_s"] {
        serde_json::Value::Null => None,
        v => Some(
            v.as_u64()
                .filter(|n| *n > 0 && *n <= 7 * 86_400)
                .ok_or("a ttl_s that is not null and not a span of at most a week")?,
        ),
    };
    Ok(CacheRule {
        door: door.to_string(),
        source: source.to_string(),
        fetched,
        ttl_s: ttl,
        ttl_tiers_s: v["ttl_tiers_s"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_u64().filter(|n| *n > 0))
            .collect(),
        cached_per_mille: cached,
        write_per_mille: write,
        refreshes_on_hit: v["refreshes_on_hit"].as_bool(),
        self_hosted: v["self_hosted"].as_bool().unwrap_or(false),
        says: v["says"].as_str().unwrap_or_default().trim().to_string(),
        except: v["except"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    })
}

/// The whole record: one [`Door`] per entry, refused ones included, so a broken record is visible
/// rather than absent. An entry's `also` names the other doors the same meter is reached by.
pub fn parse(text: &str) -> BTreeMap<String, Door> {
    let mut out = BTreeMap::new();
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return out;
    };
    for (name, entry) in v["doors"].as_object().into_iter().flatten() {
        let door = match one(name, entry) {
            Ok(p) => Door::Known(Box::new(p)),
            Err(why) => Door::Refused(why),
        };
        for alias in entry["also"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str())
        {
            out.insert(
                alias.to_string(),
                match &door {
                    Door::Known(p) => Door::Known(Box::new((**p).clone())),
                    Door::Refused(why) => Door::Refused(why.clone()),
                },
            );
        }
        out.insert(name.clone(), door);
    }
    out
}

impl CacheRule {
    /// How many keep-warms one re-prefill pays for on this door: an uncached token's price over a
    /// cached one. `None` when the source does not say a hit refreshes the clock, because a request
    /// that is not known to hold the cache is a request that buys nothing.
    pub fn keep_warm_budget(&self) -> Option<usize> {
        if self.refreshes_on_hit != Some(true) || self.ttl_s? == 0 {
            return None;
        }
        (self.cached_per_mille > 0).then(|| (1000 / self.cached_per_mille) as usize)
    }

    /// Whether keeping the cache warm between now (`last_hit_ms`, the last request that touched it)
    /// and the wake at `wake_ms` costs less than the one re-prefill it replaces.
    ///
    /// The bridge needs one keep-warm per TTL that fits in the gap, less the one the TTL already
    /// covers, and each is billed at the cached rate while the re-prefill is billed at the uncached
    /// one. So the bridge is cheaper exactly when `keeps × cached_per_mille < 1000`, which bounds
    /// the spend on its own: Kimi's 10%-of-input hit rate and 5-minute TTL say a wake more than
    /// fifty minutes out is cheaper re-prefilled, and its 1-hour tier says ten hours.
    pub fn keep_warm_is_cheaper(&self, last_hit_ms: u64, wake_ms: u64) -> bool {
        let Some(ttl_ms) = self.ttl_s.map(|s| s.saturating_mul(1000)) else {
            return false;
        };
        let Some(budget) = self.keep_warm_budget() else {
            return false;
        };
        if wake_ms <= last_hit_ms + ttl_ms {
            // The entry is still held when the session wakes: there is nothing to replace.
            return false;
        }
        // Keeps needed to bridge the gap: the TTL that covers it is the one already bought.
        let keeps = (wake_ms - last_hit_ms).div_ceil(ttl_ms) - 1;
        usize::try_from(keeps).unwrap_or(usize::MAX) < budget
    }

    /// The record as one line for a person: the door, what it holds and for how long, and where
    /// that came from.
    pub fn words(&self) -> String {
        let ttl = match self.ttl_s {
            Some(s) => format!("holds {s}s"),
            None => "says no TTL".to_string(),
        };
        let refresh = match self.refreshes_on_hit {
            Some(true) => ", a hit refreshes it",
            Some(false) => ", a hit does not refresh it",
            None => ", silent on refresh",
        };
        format!(
            "{}: {}, cached input at {}‰ of uncached{refresh} ({}, read {})",
            self.door, ttl, self.cached_per_mille, self.source, self.fetched
        )
    }
}

/// What this box applies to `name`: the vendored record, with the numbers the operator wrote in
/// `file`'s `[provider.<name>]` taking precedence over it (R742). `None` is a door with neither a
/// record nor an override, which is not a cache that never expires: it is a door this box will not
/// send a keep-warm to.
///
/// An override with no record behind it is honoured and says so in `source`: the operator's word
/// has no page date, so [`CacheRule::fetched`] is `0` and the door is not presented as transcribed.
pub fn rule(name: &str, file: Option<&Path>) -> Option<CacheRule> {
    rule_in(name, &crate::registry::Registry::read(file))
}

/// [`rule`] with `providers.toml` already read, for a caller that holds a [`crate::registry::Registry`]
/// for other reasons and should not read the file twice for the cache rule.
pub fn rule_in(name: &str, reg: &crate::registry::Registry) -> Option<CacheRule> {
    let stated_ttl = reg.cache_ttl_s(name);
    let stated_cached = reg.cached_price_per_mille(name);
    let base = match door(name) {
        Some(Door::Known(p)) => (**p).clone(),
        _ if stated_ttl.is_some() || stated_cached.is_some() => CacheRule {
            door: name.to_string(),
            source: "providers.toml".to_string(),
            fetched: 0,
            ttl_s: stated_ttl,
            ttl_tiers_s: stated_ttl.into_iter().collect(),
            cached_per_mille: stated_cached.unwrap_or(1000),
            write_per_mille: 1000,
            refreshes_on_hit: Some(true),
            self_hosted: reg.self_hosted(name),
            says: format!(
                "the operator's own words in providers.toml: cache_ttl_s = {stated_ttl:?}, \
                 cached_price_per_mille = {stated_cached:?}"
            ),
            except: Some(
                "nothing on this door is transcribed from a page, and a keep-warm is timed by the \
                 ttl the operator wrote"
                    .to_string(),
            ),
        },
        _ => return None,
    };
    Some(CacheRule {
        ttl_s: stated_ttl.or(base.ttl_s),
        cached_per_mille: stated_cached.unwrap_or(base.cached_per_mille),
        self_hosted: reg.self_hosted(name) || base.self_hosted,
        ..base
    })
}

/// Whether this box keeps `name`'s cache warm at all, before the arithmetic: `off` for none,
/// `self` for a door whose meter the operator runs, and anything else for every door the record
/// says something about. The default is the widest, because [`CacheRule::keep_warm_is_cheaper`]
/// refuses the keep-warms that are not worth one; a knob is for a box that wants no background
/// requests whatever the arithmetic says.
pub fn keep_warm_enabled(rule: &CacheRule, env: &dyn Fn(&str) -> Option<String>) -> bool {
    match env("LETIBOT_KEEP_WARM").as_deref().map(str::trim) {
        Some("off") => false,
        Some("self") => rule.self_hosted,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: u64 = 60_000;
    const H: u64 = 3_600_000;

    fn record(extra: &str) -> String {
        format!(
            r#"{{"doors": {{"kimi-code": {{"source": "https://example.test/pricing", "fetched_at":
            "2026-12-23", "ttl_s": 300, "ttl_tiers_s": [300, 3600], "cached_per_mille": 100,
            "write_per_mille": 1000, "refreshes_on_hit": true {extra}}}}}}}"#
        )
    }

    fn known() -> CacheRule {
        match parse(&record("")).remove("kimi-code") {
            Some(Door::Known(p)) => *p,
            other => panic!("the record must be readable: {other:?}"),
        }
    }

    /// The break-even is the record's own arithmetic, not a constant: a tenth-rate hit buys ten
    /// keep-warms per re-prefill, and a door that says nothing about refresh buys none.
    #[test]
    fn the_budget_is_the_uncached_rate_over_the_cached_one() {
        assert_eq!(known().keep_warm_budget(), Some(10));
        let silent = CacheRule {
            refreshes_on_hit: None,
            ..known()
        };
        assert_eq!(
            silent.keep_warm_budget(),
            None,
            "a hit that is not known to refresh the clock buys nothing"
        );
        let free = CacheRule {
            cached_per_mille: 20,
            ..known()
        };
        assert_eq!(free.keep_warm_budget(), Some(50));
    }

    /// Inside the TTL there is nothing to replace; just past it one keep-warm is worth it; and past
    /// the tenth TTL the keeps cost more than the re-prefill they save.
    #[test]
    fn a_keep_warm_is_sent_only_for_the_gap_where_it_is_the_cheaper_half() {
        let r = known();
        let last = 10 * H;
        assert!(
            !r.keep_warm_is_cheaper(last, last + 4 * MIN),
            "the entry is still held when the session wakes"
        );
        assert!(
            !r.keep_warm_is_cheaper(last, last + 5 * MIN),
            "exactly at the TTL is still held: the wake is the TTL's own end"
        );
        assert!(r.keep_warm_is_cheaper(last, last + 6 * MIN), "one keep");
        assert!(r.keep_warm_is_cheaper(last, last + 45 * MIN), "nine keeps");
        assert!(
            !r.keep_warm_is_cheaper(last, last + 55 * MIN),
            "ten keeps cost what one re-prefill costs"
        );
        assert!(
            !r.keep_warm_is_cheaper(last, last + 26 * H),
            "a day out is never worth bridging at a tenth the rate"
        );
    }

    /// A door that publishes no TTL is not keep-warmed at any distance: the record's silence is the
    /// answer, and the arithmetic has nothing to be timed against.
    #[test]
    fn a_door_with_no_ttl_is_never_keep_warmed() {
        let r = CacheRule {
            ttl_s: None,
            ..known()
        };
        assert!(!r.keep_warm_is_cheaper(0, H));
        assert_eq!(r.keep_warm_budget(), None);
    }

    /// A record with no date, no cached rate, or a ttl that is neither null nor a span is refused
    /// with its reason, rather than read as a door with a flat cache.
    #[test]
    fn an_unreadable_record_is_refused_with_its_reason() {
        for (why, extra) in [
            ("no fetched_at date", r#""fetched_at": null"#),
            ("no cached_per_mille", r#""cached_per_mille": null"#),
            ("between 0 and 1000", r#""cached_per_mille": 1200"#),
            ("at most a week", r#""ttl_s": 999999999"#),
            ("no source page", r#""source": """#),
        ] {
            let text = record(&format!(", {extra}"));
            match parse(&text).get("kimi-code") {
                Some(Door::Refused(m)) => assert!(m.contains(why), "{why}: {m}"),
                other => panic!("a record with {why} must be refused: {other:?}"),
            }
        }
    }

    /// The vendored record is the one this box runs on: every door in it dated, sourced, and with
    /// the sentence a reader can check.
    #[test]
    fn the_vendored_record_carries_its_date_and_its_source() {
        assert!(
            doors().contains_key("kimi-code") && doors().contains_key("deepseek"),
            "the doors this box uses are in the record: {:?}",
            doors().keys().collect::<Vec<_>>()
        );
        for (name, d) in doors() {
            let Door::Known(p) = d else {
                panic!("the vendored record must be readable: {name}: {d:?}");
            };
            assert!(p.fetched >= 20_250_101, "{name} has no fetched date");
            assert!(p.source.starts_with("https://"), "{name} names no page");
            assert!(
                p.says.len() > 40,
                "{name} keeps no sentence from the page: {}",
                p.says
            );
        }
        let kimi = match door("kimi-code") {
            Some(Door::Known(p)) => (**p).clone(),
            other => panic!("kimi-code: {other:?}"),
        };
        assert_eq!(kimi.ttl_s, Some(300));
        assert_eq!(kimi.ttl_tiers_s, vec![300, 3600]);
        assert_eq!(kimi.cached_per_mille, 100);
        assert_eq!(kimi.refreshes_on_hit, Some(true));
        assert!(
            kimi.says.contains("each hit automatically refreshes"),
            "the sentence a keep-warm rests on is kept: {}",
            kimi.says
        );
        // One meter, several doors: the plan's hosts reach the same record.
        assert_eq!(door("kimi-code-global"), door("kimi-code"));
        // DeepSeek prices a cached token and says nothing about how long it lives.
        let ds = match door("deepseek") {
            Some(Door::Known(p)) => (**p).clone(),
            other => panic!("deepseek: {other:?}"),
        };
        assert_eq!(ds.ttl_s, None);
        assert_eq!(ds.cached_per_mille, 20);
        assert!(!ds.keep_warm_is_cheaper(0, H));
        // A door nobody transcribed is absent, not flat.
        assert!(door("openai").is_none());
    }

    /// The words are for a person: the span, the rate, and where both came from.
    #[test]
    fn the_words_name_the_span_the_rate_and_the_page() {
        let w = known().words();
        assert!(w.contains("holds 300s"), "{w}");
        assert!(w.contains("100‰"), "{w}");
        assert!(w.contains("a hit refreshes it"), "{w}");
        assert!(w.contains("example.test/pricing"), "{w}");
    }

    /// The knob is for a box that wants no background requests whatever the arithmetic says; the
    /// default is the widest, and `self` is the box's own meters only.
    #[test]
    fn the_knob_turns_background_requests_off_or_limits_them_to_own_meters() {
        let r = known();
        assert!(keep_warm_enabled(&r, &|_| None));
        assert!(!keep_warm_enabled(&r, &|_| Some("off".into())));
        assert!(!keep_warm_enabled(&r, &|_| Some("self".into())));
        let own = CacheRule {
            self_hosted: true,
            ..known()
        };
        assert!(keep_warm_enabled(&own, &|_| Some("self".into())));
        assert!(!keep_warm_enabled(&own, &|_| Some("off".into())));
    }
}
