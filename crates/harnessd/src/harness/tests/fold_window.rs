//! The arithmetic a fold uses when the door it asked refused the prompt for length. The window the
//! next attempt plans against comes from the door's own two numbers, and the one promise the retry
//! loop rests on is that it is smaller than the window that was refused: an identical request must
//! never go out twice.

use super::*;
use crate::config::{CarriedScale, ProviderConfig};
use crate::harness::turns::ContextLengthRefusal;

fn refusal(requested: Option<u64>, limit: Option<u64>) -> ContextLengthRefusal {
    ContextLengthRefusal {
        requested,
        limit,
        prompt: None,
    }
}

/// The field body, in its own numbers (R560): a session holding 718528 tokens on a 1M model was
/// switched to a 262144 one, and its fold prompt came back refused at 265432 - the estimate that
/// sized it was the model the session left. The next plan is the room the door named, less what a
/// fold also asks to write and less the margin; it is smaller than the window it replaces, and it
/// is not a collapse to a tenth of the window for an overshoot of 1.2%.
#[test]
fn the_next_window_is_the_rooms_the_door_s_own_numbers_leave() {
    let next = wall::fold_window_after_refusal(
        262_144,
        refusal(Some(265_432), Some(262_144)),
        16_384 + 8_000,
    )
    .expect("a door this wide leaves room to shrink into");
    assert!(
        next < 262_144,
        "the next plan is smaller, or it is the refusal again: {next}"
    );
    assert!(
        next <= 262_144 - 24_384,
        "the room the fold asks to write in is kept out of the prompt: {next}"
    );
    assert!(next > 220_000, "1.2% over is a cut, not a collapse: {next}");
}

/// The promise, stated as the loop needs it: whatever the door answers, the plan that follows is
/// smaller than the plan it refused. Including the two shapes where the units disagree widest - a
/// window nothing is measured against, and an estimate that read the door four times too small.
#[test]
fn every_answer_is_smaller_than_the_window_it_replaces() {
    for (window, counted, limit) in [
        (262_144, 265_432, 262_144),
        (1_000_000, 1_048_576, 262_144),
        (60_000, 90_000, 60_000),
        (u64::MAX, 300_000, 262_144),
        (40_000, 41_000, 40_000),
    ] {
        let next = wall::fold_window_after_refusal(window, refusal(Some(counted), Some(limit)), 0)
            .unwrap_or_else(|| panic!("a door of {limit} leaves room beside a cap of nothing"));
        assert!(
            next < window,
            "{window} planned again at {next}: not smaller"
        );
        assert!(next > 0, "a window of nothing plans nothing");
    }
}

/// A door whose whole window is smaller than the record the fold asks to write has no room to
/// shrink into, and the answer is `None`: the caller's own sentence, not a fifth request.
#[test]
fn a_door_narrower_than_the_fold_s_own_reserve_has_no_room() {
    assert_eq!(
        wall::fold_window_after_refusal(262_144, refusal(Some(30_000), Some(20_000)), 24_384),
        None,
        "20000 of window cannot hold a 24384 record and a prompt beside it"
    );
}

/// A refusal that names neither number is still a refusal for length. Half the budget is sent
/// again - a guess, and said to be one - because the alternative is the prompt just refused.
#[test]
fn a_refusal_that_names_no_numbers_halves_the_budget() {
    assert_eq!(
        wall::fold_window_after_refusal(100_000, refusal(None, None), 0),
        Some(50_000)
    );
    // A budget of one has no half to fall to: that is the give-up, not an endless halving.
    assert_eq!(
        wall::fold_window_after_refusal(1, refusal(None, None), 0),
        None
    );
}

/// A fold planned on the standing measurement keeps a margin only when that measurement belongs to
/// ANOTHER model, which is the standing state after a switch to a smaller window. A window measured
/// on the door answering - or one nothing is measured on at all, where the plan is in the same
/// units as the count - is planned whole, because a margin there is a fold smaller than it needs.
#[test]
fn a_fold_planned_on_another_model_s_measurement_keeps_the_margin() {
    let mut cfg = Config::for_this_box("/tmp");
    cfg.context_window = Some(262_144);
    cfg.provider = Some(ProviderConfig {
        name: "darwin".into(),
        model: Some("darwin-180b".into()),
        api_key: None,
        thinking: false,
    });
    assert_eq!(
        wall::fold_budget(&cfg),
        262_144,
        "nothing measured anywhere: the window as the config gave it"
    );
    cfg.carried_scale = Some(CarriedScale {
        model: "kimi-code-global/k3.1-pro".into(),
        ledger: 10,
        provider: 10,
    });
    assert_eq!(
        wall::fold_budget(&cfg),
        262_144 - 262_144 * wall::FOLD_MARGIN_PER_MILLE / 1000,
        "the ratio standing in is kimi's, so the plan keeps the margin a switch is measured at"
    );
    cfg.ledger_scale = Some((10, 10));
    assert_eq!(
        wall::fold_budget(&cfg),
        262_144,
        "this door measured it: no margin, and the fold is not made smaller than it needs"
    );
}
