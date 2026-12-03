//! The header's model segment says which side of a door's price window the session is on: `PEAK
//! until 18:30` in the warning register while the expensive hours run, `off-peak -50% until 02:30`
//! outside them, and `flat` for a door whose price does not move. The words are the daemon's
//! reading of the provider's published data - the head draws them and nothing else decides them.
//! Which DOOR they are about is the other half, and the one a bare alias used to get wrong: see
//! [`App::header_door`].

use super::*;

/// The daemon's `models.price` row, as `harnessd` publishes it: one `<door> <level> <words>` choice
/// per door it can name, `local 3 flat` among them (`doors_to_price` always writes that one).
fn price_row(prices: &[&str]) -> letibot_sessionlog::protocol::SettingRow {
    letibot_sessionlog::protocol::SettingRow {
        key: letibot_sessionlog::protocol::MODEL_PRICE_KEY.into(),
        value: String::new(),
        source: String::new(),
        editable: String::new(),
        choices: prices.iter().map(|p| (*p).to_string()).collect(),
        tools: Vec::new(),
    }
}

/// The daemon's `models.doors` row: the door names a one-word spelling may be (`door catalogue`).
fn doors_row(doors: &[&str]) -> letibot_sessionlog::protocol::SettingRow {
    letibot_sessionlog::protocol::SettingRow {
        key: letibot_sessionlog::protocol::MODEL_DOORS_KEY.into(),
        value: String::new(),
        source: String::new(),
        editable: String::new(),
        choices: doors.iter().map(|d| (*d).to_string()).collect(),
        tools: Vec::new(),
    }
}

/// The round's live model fact, exactly as the engine emits it: `TurnStarted.model` is `cfg.model`
/// (`crates/turn/src/engine.rs`), the LOCAL BINDING alias the prompt is rendered with - never the
/// `provider/model` the settings row carries. `seq` is past the row's, which is how a live turn
/// outranks it.
fn a_round_on(a: &mut App, model: &str) {
    a.apply(ServerFrame::Event(env(
        9,
        SessionEvent::TurnStarted {
            turn_id: "t1".into(),
            model: model.into(),
            ledger_head: "0000".into(),
            began_ms: None,
        },
    )));
}

/// The `model` settings row: what this session answers with, as the daemon spells it -
/// `deepseek/deepseek-flash` for a metered session, `local (alias)` for its own server.
fn model_row(model: &str) -> letibot_sessionlog::protocol::SettingRow {
    letibot_sessionlog::protocol::SettingRow {
        key: "model".into(),
        value: model.into(),
        source: String::new(),
        editable: "/models PROVIDER/MODEL".into(),
        choices: vec![model.to_string()],
        tools: Vec::new(),
    }
}

/// A head attached to a session on `model`, with the daemon's `models.price` row beside it.
fn on_door(model: &str, prices: &[&str]) -> App {
    let mut a = app();
    a.session_id = "s".into();
    a.head_id = "h1".into();
    a.apply(ServerFrame::Settings {
        rows: vec![model_row(model), price_row(prices)],
    });
    a
}

/// The expensive hours, off them, and a door whose price does not move - each after the model name
/// it is a fact about.
#[test]
fn the_model_segment_says_which_side_of_the_window_the_session_is_on() {
    let peak = on_door("deepseek/deepseek-flash", &["deepseek 1 PEAK until 18:30"]);
    let line = peak.header_line(200);
    assert!(
        line.contains("deepseek/deepseek-flash · PEAK until 18:30"),
        "{line}"
    );

    let off = on_door(
        "deepseek/deepseek-flash",
        &["deepseek 0 off-peak -50% until 02:30"],
    );
    let line = off.header_line(200);
    assert!(
        line.contains("deepseek/deepseek-flash · off-peak -50% until 02:30"),
        "{line}"
    );

    let flat = on_door("glm/glm-5.3", &["glm 3 flat"]);
    let line = flat.header_line(200);
    assert!(line.contains("glm/glm-5.3 · flat"), "{line}");

    // And a head whose daemon is older than the row says nothing about a price rather than guessing
    // one: no row, no segment.
    let mut old = on_door("deepseek/deepseek-flash", &[]);
    old.settings.retain(|r| r.key != "models.price");
    let line = old.header_line(200);
    assert!(!line.contains("flat"), "{line}");
    assert!(!line.contains("PEAK"), "{line}");
}

/// The expensive window is drawn in the warning register, and every other state is not: a header
/// that painted `off-peak` red would cry wolf twice a day.
#[test]
fn only_the_expensive_window_is_drawn_as_a_warning() {
    use letibot_ui::painter::Sgr;
    let sgr = |a: &mut App| {
        a.cfg.color = true;
        let palette = a.cfg.palette();
        (a.header_row(200).0, palette.sgr(rano::style::Role::Warning))
    };
    let mut peak = on_door("deepseek/deepseek-flash", &["deepseek 1 PEAK until 18:30"]);
    let (drawn, warn) = sgr(&mut peak);
    assert!(!warn.is_empty() && drawn.contains(warn), "{drawn:?}");
    for words in ["deepseek 0 off-peak -50% until 02:30", "glm 3 flat"] {
        let mut a = on_door("deepseek/deepseek-flash", &[words]);
        let (drawn, warn) = sgr(&mut a);
        assert!(!drawn.contains(warn), "{words} is no warning: {drawn:?}");
    }
}

/// The finding: a metered session's LIVE model is the alias its vocabulary renders the prompt with,
/// not the door, and every round of every turn says so. Read as `local` - the read this pins
/// against - the segment drew `<alias> · flat` beside the `local 3 flat` the daemon always
/// publishes, and inside DeepSeek's peak window that is a false statement about the hour, rather
/// than a missing one.
#[test]
fn a_bare_alias_on_a_metered_session_names_the_door_it_is_metered_by() {
    for (row, want) in [
        ("deepseek 1 PEAK until 18:30", "PEAK until 18:30"),
        (
            "deepseek 0 off-peak -50% until 02:30",
            "off-peak -50% until 02:30",
        ),
    ] {
        let mut a = on_door("deepseek/deepseek-flash", &[row, "local 3 flat"]);
        a_round_on(&mut a, "deepseek-flash");
        assert_eq!(a.header_view().model, format!("deepseek-flash · {want}"));
    }
}

/// A one-word spelling names a door when it is a name the daemon PUBLISHED as one. A preset whose
/// default model does not resolve reports the provider's own name (`prompt_model_name`'s
/// empty-model arm), so the row reads `deepseek` and the session is on DeepSeek: matched against
/// `models.doors`, that is the door, and the segment says PEAK. Saying nothing here would leave the
/// operator watching the expensive hour in silence on the one row that spells the door out.
#[test]
fn a_row_that_names_only_a_published_door_is_that_door() {
    let mut a = app();
    a.session_id = "s".into();
    a.head_id = "h1".into();
    a.apply(ServerFrame::Settings {
        rows: vec![
            model_row("deepseek"),
            doors_row(&["deepseek deepseek", "glm zhipuai"]),
            price_row(&["deepseek 1 PEAK until 18:30", "local 3 flat"]),
        ],
    });
    a_round_on(&mut a, "deepseek-flash");
    // The live alias is the NAME (it outranks the row for it); the ROW is what named the door, and
    // without this arm the `None` it used to answer would leave the expensive window unstated.
    assert_eq!(a.header_view().model, "deepseek-flash · PEAK until 18:30");
}

/// A door the head cannot name draws NO price segment. Two shapes with no door in them, both real:
/// a one-word spelling that is no door's published name, and a head holding nothing but the alias.
/// `flat` for either would be a claim about a door nobody named - the claim above, one frame
/// earlier.
#[test]
fn a_door_the_head_cannot_name_draws_no_price_segment() {
    for named in [Some("deepseek-flash"), Some("nobody-at-all"), None] {
        let mut a = app();
        a.session_id = "s".into();
        a.head_id = "h1".into();
        let mut rows = Vec::new();
        rows.extend(named.map(model_row));
        rows.push(doors_row(&["deepseek deepseek", "glm zhipuai"]));
        rows.push(price_row(&["deepseek 1 PEAK until 18:30", "local 3 flat"]));
        a.apply(ServerFrame::Settings { rows });
        a_round_on(&mut a, "deepseek-flash");
        // Absent, not empty: the name alone, with no ` · ` and no words after it.
        assert_eq!(a.header_view().model, "deepseek-flash", "{named:?}");
        let line = a.header_line(200);
        assert!(
            !line.contains("flat") && !line.contains("PEAK"),
            "a price nobody could name ({named:?}): {line}"
        );
    }
}

/// And a local session still says `flat`: its bare alias is the daemon's own server's, which has no
/// price windows, and the row the daemon publishes for that door says so.
#[test]
fn a_local_sessions_bare_alias_is_named_local_and_still_says_flat() {
    let mut a = on_door(
        "local (qwen-3.8-flash-next)",
        &["deepseek 1 PEAK until 18:30", "local 3 flat"],
    );
    a_round_on(&mut a, "qwen-3.8-flash-next");
    assert_eq!(a.header_view().model, "qwen-3.8-flash-next · flat");
}
