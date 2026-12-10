//! R509: a bill that cannot be paid is not a rate limit. Zhipu answers `429` with `(1113)` and a
//! Chinese sentence - 余额不足或无可用资源包,请充值 - which the retry rule has to read as money that no
//! wait lifts, and which a person reading a row has to be given in English. The other vendors'
//! shapes of the same state are here too: the point is that one predicate answers all of them, and
//! that it does not answer for a rate limit or for a model that is out of its plan.

use letibot_http::HttpError;
use letibot_http::retry::{Policy, Trouble};
use letibot_http::zai;

fn said(code: u16, body: &str) -> HttpError {
    HttpError::Status {
        code,
        body: body.into(),
        retry_after: None,
    }
}

/// What the provider crate renders for the GLM refusal the operator met: the vendor's message and
/// its business code in the parenthesis the code table reads.
const GLM_1113: &str = "余额不足或无可用资源包,请充值 (1113)";

#[test]
fn a_glm_balance_refusal_is_billing_and_says_what_to_do() {
    let e = said(429, GLM_1113);
    assert_eq!(Policy::trouble(&e), Some(Trouble::Quota));
    assert!(
        Policy::is_out_of_money(&e),
        "1113 is the account's, so every model behind that key fails alike"
    );
    assert!(
        !Policy::standard().class(&e).retryable(),
        "a balance is not retried: the ladder would send the same prompt to the same empty wallet"
    );
    assert_eq!(
        zai::meaning(1113),
        Some("balance exhausted / no resource package - top up")
    );
    assert_eq!(zai::code(GLM_1113), Some(1113));
}

/// The same state from the two vendors whose bodies already say it in English: no code table entry,
/// and none needed - the check is that `is_out_of_money` answers both, so the caller has one question
/// to ask. A code this table cannot translate answers `None` rather than a guess.
#[test]
fn the_same_state_from_another_vendor_is_billing_too_and_needs_no_translation() {
    let anthropic = said(
        402,
        r#"{"error":{"message":"Your credit balance is too low to access the API. Please go to Plans & Billing to upgrade or purchase credits.","type":"billing_error"}}"#,
    );
    let openai = said(
        429,
        r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#,
    );
    for e in [&anthropic, &openai] {
        assert_eq!(Policy::trouble(e), Some(Trouble::Quota), "{e}");
        assert!(Policy::is_out_of_money(e), "{e}");
    }
    // The bodies are English already, so there is nothing to translate and nothing is invented.
    assert_eq!(
        zai::code(
            r#"{"error":{"message":"Your credit balance is too low to access the API.","type":"billing_error"}}"#
        ),
        None,
        "a body with no GLM business code in it is no GLM body"
    );
    assert_eq!(zai::meaning(1013), None, "not a code this table carries");
}

/// The two refusals that look like money and are not the account's, which is the whole reason the
/// predicate is narrow: a rate limit lifts on its own, and `1311` is one model out of its plan -
/// moving the whole session off the vendor for either would be a turn lost for nothing.
#[test]
fn a_rate_limit_and_a_model_out_of_its_plan_are_not_a_bill() {
    let rate = said(429, "Rate limit reached for requests (1302)");
    assert_eq!(Policy::trouble(&rate), Some(Trouble::RateLimit));
    assert!(!Policy::is_out_of_money(&rate));
    assert!(
        Policy::standard().class(&rate).retryable(),
        "a rate limit is retried"
    );

    let plan = said(429, "the model is not in your plan (1311)");
    assert_eq!(Policy::trouble(&plan), Some(Trouble::Quota));
    assert!(
        !Policy::is_out_of_money(&plan),
        "1311 is the MODEL's refusal, not the wallet's: another model on that key answers"
    );
    assert_eq!(zai::meaning(1311), Some("this model is not in the plan"));
}
