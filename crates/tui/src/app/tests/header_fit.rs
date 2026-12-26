//! The header keeps the model at 120 columns and below: the price window, a long title, the last
//! turn's numbers and the spend give way first.

use super::*;

fn priced(title: &str) -> App {
    let mut a = app();
    a.session_id = "s".into();
    a.head_id = "h1".into();
    let mut b = brief("s", title, false);
    b.slug = title.into();
    a.sessions = vec![b];
    a.wiring.workspace = "/tmp/ta/ws".into();
    a.git = Some(vec![
        ("master".into(), crate::gitfield::GitRole::BranchDirty),
        ("!1".into(), crate::gitfield::GitRole::Unstaged),
    ]);
    a.apply(ServerFrame::Settings {
        rows: vec![
            letibot_sessionlog::protocol::SettingRow {
                key: "model".into(),
                value: "deepseek/deepseek-flash".into(),
                source: String::new(),
                editable: "/models PROVIDER/MODEL".into(),
                choices: vec!["deepseek/deepseek-flash".into()],
                tools: Vec::new(),
            },
            letibot_sessionlog::protocol::SettingRow {
                key: letibot_sessionlog::protocol::MODEL_PRICE_KEY.into(),
                value: String::new(),
                source: String::new(),
                editable: String::new(),
                choices: vec!["deepseek 0 off-peak -50% until Mon 02:00".into()],
                tools: Vec::new(),
            },
        ],
    });
    a.apply(ServerFrame::Event(env(
        10,
        SessionEvent::TurnStarted {
            turn_id: "t1".into(),
            model: "deepseek/deepseek-flash".into(),
            ledger_head: "0000".into(),
            began_ms: None,
        },
    )));
    a.apply(ServerFrame::Event(env(
        11,
        finished_costing("t1", Some(12_345)),
    )));
    a
}

#[test]
fn the_model_stays_on_the_header_at_120_and_below() {
    let mut shots = Vec::new();
    for title in [
        "audit",
        "long-explain-the-cache-miss-3",
        "longslow-why-did-the-prefix-cache-miss-on-the-second-round",
    ] {
        let a = priced(title);
        for w in [80, 120, 200] {
            let line = a.header_line(w);
            assert!(crate::ui::render::visible_width(&line) <= w, "{w}: {line}");
            assert!(
                line.contains("deepseek/deepseek-flash"),
                "{w} {title}: {line}"
            );
            shots.push(format!("{w}: {}", line.trim_end()));
        }
    }
    // The price window is there when the row has room for it.
    assert!(
        priced("audit")
            .header_line(200)
            .contains("off-peak -50% until Mon 02:00"),
        "{}",
        priced("audit").header_line(200)
    );
    let shot = shots.join("\n");
    assert_eq!(golden("header-fit.txt", shot.clone()), shot);
}
