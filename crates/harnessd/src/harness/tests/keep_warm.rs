//! R742: the arithmetic that decides what to do about a door's cache across an idle gap.
//!
//! This file is the decision alone - the door's record, the operator's word and the environment's,
//! against how far off the wake is. The request it authorises and the row it leaves are driven in
//! [`super::warm_after_switch`], which already holds a fake door to send them to.

use letibot_provider::cache_rules::CacheRule;

use super::super::warm::{COLD_WAKE_FOLD_TOKENS, CacheGap, cold_wake_fold_bound, keep_warm_plan};
use super::*;

const MIN: u64 = 60;
const HOUR: u64 = 3_600;

const TTL: Duration = Duration::from_secs(5 * MIN);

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

fn hold(secs: u64) -> CacheGap {
    CacheGap::Hold(Duration::from_secs(secs))
}

/// The gap that makes the keeps worth sending. At a tenth of the uncached rate, ten keeps are what
/// one re-prefill pays for, so a six-minute gap is held and a fifty-minute gap is the last one that
/// still is (nine keeps).
#[test]
fn a_bridge_is_held_only_while_the_keeps_cost_less_than_the_refill() {
    let kimi = kimi();
    assert_eq!(
        keep_warm_plan(
            Some(&kimi),
            None,
            Some(Duration::from_secs(6 * MIN)),
            &no_env
        ),
        hold(270),
        "a six-minute gap on a five-minute TTL is one keep, sent 90% into the TTL",
    );
    assert_eq!(
        keep_warm_plan(
            Some(&kimi),
            None,
            Some(Duration::from_secs(50 * MIN)),
            &no_env
        ),
        hold(270),
        "fifty minutes is nine keeps, still under the ten a refill pays for",
    );
}

/// The brief's example: past fifty minutes the keeps cost more than the re-prefill they replace, so
/// the cache is not held. That is a different answer from silence - it is the gap the fold is for -
/// so the plan says so, with the TTL and the wake the fold's own sentence needs.
#[test]
fn a_gap_the_keeps_cannot_pay_for_is_left_to_lapse_and_not_left_silent() {
    let wake_in = Duration::from_secs(55 * MIN);
    assert_eq!(
        keep_warm_plan(Some(&kimi()), None, Some(wake_in), &no_env),
        CacheGap::LeftToLapse { ttl: TTL, wake_in },
        "eleven TTLs in the gap is ten keeps, which is no longer cheaper than one refill",
    );
}

/// A wake the entry outlives on its own is not a gap: the cache is still there when the session
/// wakes, so a keep would buy nothing at any price and there is nothing to fold away from.
#[test]
fn a_wake_inside_the_ttl_is_left_alone() {
    let kimi = kimi();
    assert_eq!(
        keep_warm_plan(
            Some(&kimi),
            None,
            Some(Duration::from_secs(4 * MIN)),
            &no_env
        ),
        CacheGap::Nothing
    );
    assert_eq!(
        keep_warm_plan(Some(&kimi), None, Some(TTL), &no_env),
        CacheGap::Nothing,
        "exactly one TTL is still one TTL - the next turn lands inside it",
    );
}

/// A door that publishes no TTL is never acted on, however cheap its cached rate looks. Timing a
/// keep against an invented hour would spend real requests on a rule nobody published, and so would
/// guessing the moment the cache is gone to fold ahead of it.
#[test]
fn a_door_that_says_nothing_about_lifetime_is_never_acted_on() {
    assert_eq!(
        keep_warm_plan(
            Some(&deepseek()),
            None,
            Some(Duration::from_secs(2 * HOUR)),
            &no_env
        ),
        CacheGap::Nothing
    );
    assert_eq!(
        keep_warm_plan(None, None, Some(Duration::from_secs(6 * MIN)), &no_env),
        CacheGap::Nothing,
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
        keep_warm_plan(
            Some(&kimi),
            Some(false),
            Some(Duration::from_secs(6 * MIN)),
            &no_env
        ),
        CacheGap::Nothing
    );
    assert_eq!(
        keep_warm_plan(
            Some(&kimi),
            Some(true),
            Some(Duration::from_secs(55 * MIN)),
            &no_env
        ),
        hold(270),
        "the arithmetic refuses this gap; the operator's yes outranks it",
    );
    assert_eq!(
        keep_warm_plan(
            Some(&deepseek()),
            Some(true),
            Some(Duration::from_secs(6 * MIN)),
            &no_env
        ),
        CacheGap::Nothing,
        "a yes about cost is not a clock: with no TTL there is nothing to time the keeps by",
    );
}

/// The environment's two settings: no background requests at all, or only on a meter the operator
/// runs. Neither is consulted when `providers.toml` has already answered for the door.
#[test]
fn the_environment_narrows_the_keeps_and_the_file_narrows_it_further() {
    let kimi = kimi();
    assert_eq!(
        keep_warm_plan(
            Some(&kimi),
            None,
            Some(Duration::from_secs(6 * MIN)),
            &env_with("off")
        ),
        CacheGap::Nothing
    );
    assert_eq!(
        keep_warm_plan(
            Some(&kimi),
            None,
            Some(Duration::from_secs(6 * MIN)),
            &env_with("self")
        ),
        CacheGap::Nothing,
        "a metered cloud door is not the operator's box",
    );
    let priced = CacheRule {
        cached_per_mille: 100,
        ..self_hosted()
    };
    assert_eq!(
        keep_warm_plan(
            Some(&priced),
            None,
            Some(Duration::from_secs(30 * MIN)),
            &env_with("self")
        ),
        hold(9 * MIN),
        "the operator's own box, with the rate they wrote for it",
    );
    assert_eq!(
        keep_warm_plan(
            Some(&self_hosted()),
            None,
            Some(Duration::from_secs(30 * MIN)),
            &env_with("self")
        ),
        CacheGap::LeftToLapse {
            ttl: Duration::from_secs(10 * MIN),
            wake_in: Duration::from_secs(30 * MIN),
        },
        "a self-run door nobody priced has no comparison to make: a keep costs what a refill does",
    );
    assert_eq!(
        keep_warm_plan(
            Some(&self_hosted()),
            Some(true),
            Some(Duration::from_secs(30 * MIN)),
            &env_with("self")
        ),
        hold(9 * MIN),
        "`keep_warm = true` holds it anyway, and is the only way to",
    );
    assert_eq!(
        keep_warm_plan(
            Some(&kimi),
            Some(true),
            Some(Duration::from_secs(6 * MIN)),
            &env_with("off")
        ),
        hold(270),
        "`off` is a default, not a veto over the file's yes",
    );
}

/// The keep goes at 90% of the TTL, so it lands before the entry ages out rather than on its
/// boundary, whatever the TTL is.
#[test]
fn the_keep_goes_a_little_inside_the_ttl() {
    let hour = CacheRule {
        ttl_s: Some(HOUR),
        cached_per_mille: 10,
        ..kimi()
    };
    assert_eq!(
        keep_warm_plan(
            Some(&hour),
            None,
            Some(Duration::from_secs(2 * HOUR)),
            &no_env
        ),
        hold(3_240),
        "a hundredth-rate hit buys a hundred keeps, so two hours on a one-hour tier is held",
    );
}

/// The fold's bound is the operator's number, and the environment can move it or turn the fold out
/// without touching the keep-warm. A value that does not parse is the default and not zero: a typo
/// should not fold every idle session on the box.
#[test]
fn the_fold_bound_is_the_operators_number_unless_the_environment_moves_it() {
    assert_eq!(cold_wake_fold_bound(&no_env), COLD_WAKE_FOLD_TOKENS);
    assert_eq!(COLD_WAKE_FOLD_TOKENS, 300_000);
    let bound = |v: &'static str| {
        cold_wake_fold_bound(&move |k: &str| {
            (k == "LETIBOT_COLD_WAKE_FOLD_TOKENS").then(|| v.to_string())
        })
    };
    assert_eq!(bound("120000"), 120_000, "a number moves it");
    assert_eq!(bound(" 120000 "), 120_000, "and is trimmed");
    assert_eq!(bound("off"), 0, "`off` turns the fold out");
    assert_eq!(bound("0"), 0, "and so does zero");
    assert_eq!(
        bound("12k"),
        COLD_WAKE_FOLD_TOKENS,
        "garbage is the default"
    );
}
