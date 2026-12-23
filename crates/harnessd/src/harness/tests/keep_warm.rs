//! R742: the arithmetic that decides whether a door's cache is held open across an idle gap.
//!
//! This file is the decision alone - the door's record, the operator's word and the environment's,
//! against how far off the wake is. The request it authorises and the row it leaves are driven in
//! [`super::warm_after_switch`], which already holds a fake door to send them to.

use letibot_provider::cache_rules::CacheRule;

use super::super::warm::keep_warm_gap;
use super::*;

const MIN: u64 = 60;
const HOUR: u64 = 3_600;

fn no_env(_: &str) -> Option<String> {
    None
}

fn env_with(value: &'static str) -> impl Fn(&str) -> Option<String> {
    move |k| (k == "LETIBOT_KEEP_WARM").then(|| value.to_string())
}

/// Kimi's published five-minute tier: a cached token at a tenth of the uncached rate, and a hit that
/// restarts the clock. The numbers are the vendored record's (`data/prompt-cache.json`), written out
/// here so the test states what it is computing rather than trusting a file to say the same.
fn kimi() -> CacheRule {
    CacheRule {
        door: "kimi-code".into(),
        source: "https://platform.kimi.ai/docs/pricing/chat".into(),
        fetched: 2026_1223,
        ttl_s: Some(5 * MIN),
        ttl_tiers_s: vec![5 * MIN, HOUR],
        cached_per_mille: 100,
        write_per_mille: 1000,
        refreshes_on_hit: Some(true),
        self_hosted: false,
        says: "cache hit is 10% of the input price; the entry lives 5 minutes".into(),
        except: None,
    }
}

/// DeepSeek's shape: a cached rate and no published TTL at all. Silence is the answer.
fn deepseek() -> CacheRule {
    CacheRule {
        door: "deepseek".into(),
        source: "https://api-docs.deepseek.com/quick_start/pricing".into(),
        fetched: 2026_1223,
        ttl_s: None,
        ttl_tiers_s: Vec::new(),
        cached_per_mille: 10,
        write_per_mille: 1000,
        refreshes_on_hit: None,
        self_hosted: false,
        says: "cache hit priced at 1% of input; no lifetime stated".into(),
        except: None,
    }
}

/// A door the operator runs: no page, and the numbers they wrote in `providers.toml`. With no rate
/// written the door has no price to compare a keep against, which is its own case below.
fn self_hosted() -> CacheRule {
    CacheRule {
        self_hosted: true,
        ttl_s: Some(10 * MIN),
        cached_per_mille: 1000,
        refreshes_on_hit: Some(true),
        ..kimi()
    }
}

/// The gap that makes the keeps worth sending, and the ones that do not. At a tenth of the uncached
/// rate, ten keeps are what one re-prefill pays for, so a six-minute gap is worth holding and a
/// fifty-five-minute gap is not - the brief's example, arrived at by the record's arithmetic.
#[test]
fn a_bridge_is_worth_sending_only_while_the_keeps_cost_less_than_the_refill() {
    let kimi = kimi();
    assert_eq!(
        keep_warm_gap(
            Some(&kimi),
            None,
            Some(Duration::from_secs(6 * MIN)),
            &no_env
        ),
        Some(Duration::from_secs(270)),
        "a six-minute gap on a five-minute TTL is one keep at a tenth of the refill",
    );
    assert_eq!(
        keep_warm_gap(
            Some(&kimi),
            None,
            Some(Duration::from_secs(50 * MIN)),
            &no_env
        ),
        Some(Duration::from_secs(270)),
        "ten keeps is the budget: fifty minutes is the last gap that pays (9 keeps)",
    );
    assert_eq!(
        keep_warm_gap(
            Some(&kimi),
            None,
            Some(Duration::from_secs(55 * MIN)),
            &no_env
        ),
        None,
        "at fifty-five minutes the keeps cost more than the re-prefill they replace",
    );
}

/// A wake the entry outlives on its own is not a gap: the cache is still there when the session
/// wakes, so a keep would buy nothing at any price.
#[test]
fn a_wake_inside_the_ttl_is_left_alone() {
    let kimi = kimi();
    assert_eq!(
        keep_warm_gap(
            Some(&kimi),
            None,
            Some(Duration::from_secs(4 * MIN)),
            &no_env
        ),
        None
    );
    assert_eq!(
        keep_warm_gap(
            Some(&kimi),
            None,
            Some(Duration::from_secs(5 * MIN)),
            &no_env
        ),
        None,
        "exactly one TTL is still one TTL - the next turn lands inside it",
    );
}

/// A door that publishes no TTL is never keep-warmed, however cheap its cached rate looks. Timing a
/// keep against an invented hour would spend real requests on a rule nobody published.
#[test]
fn a_door_that_says_nothing_about_lifetime_is_never_keep_warmed() {
    assert_eq!(
        keep_warm_gap(
            Some(&deepseek()),
            None,
            Some(Duration::from_secs(2 * HOUR)),
            &no_env
        ),
        None
    );
    assert_eq!(
        keep_warm_gap(None, None, Some(Duration::from_secs(6 * MIN)), &no_env),
        None,
        "and a door with no record at all is the same answer",
    );
}

/// `keep_warm = false` in `providers.toml` ends the question whatever the numbers say.
/// `keep_warm = true` is the operator's word that this door is worth holding open even where they do
/// not - the door they pay for a warm answer on.
#[test]
fn the_operators_word_beats_the_arithmetic_in_both_directions() {
    let kimi = kimi();
    assert_eq!(
        keep_warm_gap(
            Some(&kimi),
            Some(false),
            Some(Duration::from_secs(6 * MIN)),
            &no_env
        ),
        None
    );
    assert_eq!(
        keep_warm_gap(
            Some(&kimi),
            Some(true),
            Some(Duration::from_secs(5 * HOUR)),
            &no_env
        ),
        Some(Duration::from_secs(270)),
        "the arithmetic refuses this gap; the operator's yes outranks it",
    );
    assert_eq!(
        keep_warm_gap(
            Some(&deepseek()),
            Some(true),
            Some(Duration::from_secs(6 * MIN)),
            &no_env
        ),
        None,
        "a yes about cost is not a clock: with no TTL there is nothing to time the keeps by",
    );
}

/// The environment's two settings: no background requests at all, or only on a meter the operator
/// runs. Neither is consulted when `providers.toml` has already answered for the door.
#[test]
fn the_environment_narrows_the_keeps_and_the_file_narrows_it_further() {
    let kimi = kimi();
    assert_eq!(
        keep_warm_gap(
            Some(&kimi),
            None,
            Some(Duration::from_secs(6 * MIN)),
            &env_with("off")
        ),
        None
    );
    assert_eq!(
        keep_warm_gap(
            Some(&kimi),
            None,
            Some(Duration::from_secs(6 * MIN)),
            &env_with("self")
        ),
        None,
        "a metered cloud door is not the operator's box",
    );
    let priced = CacheRule {
        cached_per_mille: 100,
        ..self_hosted()
    };
    assert_eq!(
        keep_warm_gap(
            Some(&priced),
            None,
            Some(Duration::from_secs(30 * MIN)),
            &env_with("self")
        ),
        Some(Duration::from_secs(9 * MIN)),
        "the operator's own box, with the rate they wrote for it",
    );
    assert_eq!(
        keep_warm_gap(
            Some(&self_hosted()),
            None,
            Some(Duration::from_secs(30 * MIN)),
            &env_with("self")
        ),
        None,
        "a self-run door nobody priced has no comparison to make: `keep_warm = true` holds it anyway",
    );
    assert_eq!(
        keep_warm_gap(
            Some(&self_hosted()),
            Some(true),
            Some(Duration::from_secs(30 * MIN)),
            &env_with("self")
        ),
        Some(Duration::from_secs(9 * MIN)),
    );
    assert_eq!(
        keep_warm_gap(
            Some(&kimi),
            Some(true),
            Some(Duration::from_secs(6 * MIN)),
            &env_with("off")
        ),
        Some(Duration::from_secs(270)),
        "`off` is a default, not a veto over the file's yes",
    );
}

/// The keep goes at 90% of the TTL, so it lands before the entry ages out rather than on its
/// boundary, and it is never shorter than a few seconds however short the TTL is written.
#[test]
fn the_keep_goes_a_little_inside_the_ttl() {
    let hour = CacheRule {
        ttl_s: Some(HOUR),
        cached_per_mille: 10,
        ..kimi()
    };
    assert_eq!(
        keep_warm_gap(
            Some(&hour),
            None,
            Some(Duration::from_secs(2 * HOUR)),
            &no_env
        ),
        Some(Duration::from_secs(3_240)),
    );
}
