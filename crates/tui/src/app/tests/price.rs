//! The header's model segment says which side of a door's price window the session is on: `PEAK
//! until 18:30` in the warning register while the expensive hours run, `off-peak -50% until 02:30`
//! outside them, and `flat` for a door whose price does not move. The words are the daemon's
//! reading of the provider's published data - the head draws them and nothing else decides them.

use super::*;

/// A head attached to a session on `model`, with the daemon's `models.price` row beside it.
fn on_door(model: &str, prices: &[&str]) -> App {
    let mut a = app();
    a.session_id = "s".into();
    a.head_id = "h1".into();
    a.apply(ServerFrame::Settings {
        rows: vec![
            letibot_sessionlog::protocol::SettingRow {
                key: "model".into(),
                value: model.into(),
                source: String::new(),
                editable: "/models PROVIDER/MODEL".into(),
                choices: vec![model.to_string()],
                tools: Vec::new(),
            },
            letibot_sessionlog::protocol::SettingRow {
                key: letibot_sessionlog::protocol::MODEL_PRICE_KEY.into(),
                value: String::new(),
                source: String::new(),
                editable: String::new(),
                choices: prices.iter().map(|p| (*p).to_string()).collect(),
                tools: Vec::new(),
            },
        ],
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
