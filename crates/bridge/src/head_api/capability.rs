//! Whether a seat can act, not only that it holds a connection.
//!
//! The coordinator derives a session seat's state from its daemon's facts (`letibot_room::seat`):
//! rate limited, provider error, waiting, in a turn, idle, stopped. This lifts that state onto the
//! seat rows `/v1/rooms/who` and `/v1/seats` answer, and adds the one fact the coordinator does not
//! hold: a local session at its context wall, read from the store's last measurement.

use letibot_room::SeatId;
use letibot_tokencore::store::StoredSession;
use serde_json::{Value, json};

/// The keys a seat row carries about what its agent can do. `view` is the coordinator's `seat`
/// object (a `SeatView`), or null for a seat it derives nothing for: then `state` and `can_act`
/// are null, which a client draws as presence only.
pub fn add_to(row: &mut Value, view: &Value) {
    let state = view["state"].as_str().filter(|s| !s.is_empty());
    row["state"] = json!(state);
    row["can_act"] = match state {
        // Facts missing or stale are not a seat that can act: they are a sensor gone dark.
        None | Some("unknown") => Value::Null,
        Some(s) => json!(!matches!(s, "stopped" | "rate_limited" | "provider_error")),
    };
    row["says"] = json!(view["says"].as_str().unwrap_or(""));
    match state {
        Some("rate_limited") => row["until_ms"] = view["until_ms"].clone(),
        Some("provider_error") => row["error"] = view["error"].clone(),
        Some("waiting") => row["waiting_on"] = view["on"].clone(),
        _ => {}
    }
    // The cards the seat is sitting on, as a count and never their contents: a seat that is idle
    // with two questions on it is idle waiting for a person, and a list says how many.
    if let Some(cards) = view["cards"].as_array().filter(|cards| !cards.is_empty()) {
        row["operator_cards"] = json!(cards.len());
    }
}

/// `ctx` and `at_wall` for a local session, from the store's last measurement. Nothing is added
/// when the session has never been measured: an unmeasured window is not a full one.
pub fn add_wall(row: &mut Value, stored: Option<&StoredSession>) {
    let Some(s) = stored else {
        return;
    };
    let (Some(resident), Some(window)) = (s.context_tokens, s.context_window) else {
        return;
    };
    if resident == 0 || window == 0 {
        return;
    }
    row["ctx"] = json!({ "resident": resident, "window": window });
    row["at_wall"] = json!(at_wall(resident, window));
}

/// The daemon's own wall: within a headroom of the window, the headroom a sixteenth floored at
/// 2k and capped at a quarter (`letibot_harnessd::config::headroom_of`).
pub fn at_wall(resident: u64, window: u64) -> bool {
    let headroom = (window / 16).max(2048).min(window / 4);
    resident.saturating_add(headroom) >= window
}

/// The session id behind a seat id minted on this box, or `None` for anything else.
pub fn local_session(seat_id: &str, host: &str) -> Option<String> {
    let id = SeatId::parse(seat_id)?;
    (id.host() == host && id.local().starts_with("s-")).then(|| id.local().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A seat between turns with cards on it says how many, and stays what its facts said it was:
    /// idle, not held. The cards themselves never leave its own box.
    #[test]
    fn a_seat_with_cards_on_it_says_how_many() {
        let mut row = json!({});
        add_to(
            &mut row,
            &json!({
                "state": "idle",
                "says": "idle 30s · 2 operator cards",
                "cards": [{"kind": "approval"}, {"kind": "answer"}],
            }),
        );
        assert_eq!(row["state"], "idle");
        assert_eq!(row["can_act"], true);
        assert_eq!(row["operator_cards"], 2);
        let mut clear = json!({});
        add_to(&mut clear, &json!({"state": "idle", "says": "idle 30s"}));
        assert!(
            clear.get("operator_cards").is_none(),
            "no cards, no key: {clear}"
        );
    }

    #[test]
    fn a_limited_seat_cannot_act_and_says_until_when() {
        let mut row = json!({});
        add_to(
            &mut row,
            &json!({"state": "rate_limited", "until_ms": 99, "words": "paused", "says": "rate-limited, paused (3m left)"}),
        );
        assert_eq!(row["state"], "rate_limited");
        assert_eq!(row["can_act"], false);
        assert_eq!(row["until_ms"], 99);
        assert_eq!(row["says"], "rate-limited, paused (3m left)");
    }

    #[test]
    fn a_waiting_seat_can_act_and_names_what_it_waits_on() {
        let mut row = json!({});
        add_to(
            &mut row,
            &json!({"state": "waiting", "on": ["1 approval"], "turn": true, "says": "in turn, waiting on 1 approval"}),
        );
        assert_eq!(row["can_act"], true);
        assert_eq!(row["waiting_on"], json!(["1 approval"]));
        let mut err = json!({});
        add_to(
            &mut err,
            &json!({"state": "provider_error", "at_ms": 1, "error": "529 overloaded"}),
        );
        assert_eq!(
            (err["can_act"].clone(), err["error"].clone()),
            (json!(false), json!("529 overloaded"))
        );
    }

    #[test]
    fn a_seat_with_no_view_is_presence_only() {
        let mut row = json!({});
        add_to(&mut row, &Value::Null);
        assert!(row["state"].is_null() && row["can_act"].is_null());
        assert_eq!(row["says"], "");
        let mut dark = json!({});
        add_to(
            &mut dark,
            &json!({"state": "unknown", "why": "facts 1m old"}),
        );
        assert_eq!(dark["state"], "unknown");
        assert!(dark["can_act"].is_null(), "unknown is not able");
    }

    #[test]
    fn the_wall_is_a_sixteenth_of_the_window_floored_and_capped() {
        assert!(!at_wall(100_000, 200_000));
        assert!(at_wall(188_000, 200_000), "inside the 12.5k headroom");
        assert!(!at_wall(187_000, 200_000));
        assert!(
            at_wall(6_200, 8_192),
            "a quarter caps a tiny window's floor"
        );
    }

    #[test]
    fn only_a_session_minted_here_is_local() {
        assert_eq!(local_session("lab/s-abc", "lab").as_deref(), Some("s-abc"));
        assert_eq!(local_session("other/s-abc", "lab"), None);
        assert_eq!(local_session("lab/cc-1", "lab"), None);
        assert_eq!(local_session("", "lab"), None);
    }
}
