//! Derived presence in the head: the coordinator's worded seat state under each roster member and
//! on the Sessions rows, and the rosters asked for so the Sessions rows have it.

use super::rooms::{opened, ops, reply, rooms_reply, screen};
use super::*;
use serde_json::json;

fn row_with<'a>(rows: &'a [String], needle: &str) -> &'a str {
    rows.iter()
        .find(|r| r.contains(needle))
        .unwrap_or_else(|| panic!("no row has {needle:?}:\n{}", rows.join("\n")))
}

fn host_with_seats(a: &mut App) {
    reply(a, rooms_reply(&[("host", 2, 0, 0)]));
    reply(
        a,
        json!({"type": "roster", "room": "host", "rows": [
            {"name": "alpha", "id": "s-x", "kind": "session", "connected": true, "project": "",
             "label": "alpha", "seat": {"state": "in_turn", "since_ms": 1, "connected": true,
             "says": "in turn 3m", "doing": "letibot@z-r163", "owns": ["crates/room/** 52m left"]}},
            {"name": "beta", "id": "s-y", "kind": "session", "connected": true, "project": "",
             "label": "beta", "seat": {"state": "rate_limited", "until_ms": 9, "words": "",
             "connected": true, "says": "rate-limited, 4m left", "doing": ""}},
        ]}),
    );
}

#[test]
fn the_member_column_draws_the_coordinators_presence_under_each_seat() {
    let mut a = opened(1_000);
    host_with_seats(&mut a);
    let rows = screen(&mut a, 140);
    let all = rows.join("\n");
    let at = |n: &str| rows.iter().position(|r| r.contains(n)).unwrap();
    assert!(at("in turn 3m") == at("● s alpha") + 1, "{all}");
    assert!(at("letibot@z-r163") == at("in turn 3m") + 1, "{all}");
    assert!(
        at("owns crates/room/**") == at("letibot@z-r163") + 1,
        "{all}"
    );
    assert!(row_with(&rows, "rate-limited, 4m left").contains("rate-limited"));
}

#[test]
fn a_sessions_row_says_the_derived_state_instead_of_running_or_idle() {
    let mut a = opened(1_000);
    a.sessions = vec![brief("s-x", "alpha", true)];
    a.rooms_sync_sessions();
    let before = screen(&mut a, 140).join("\n");
    assert!(
        before.contains("running"),
        "the head's own word until a roster says: {before}"
    );
    host_with_seats(&mut a);
    let rows = screen(&mut a, 140);
    assert!(
        rows.iter()
            .any(|r| r.contains("in turn 3m") && !r.contains("● s")),
        "{}",
        rows.join("\n")
    );
}

#[test]
fn the_rosters_of_other_rooms_are_asked_only_while_there_are_sessions_rows() {
    let mut a = opened(1_000);
    reply(
        &mut a,
        rooms_reply(&[("host", 2, 0, 0), ("project/ab12cd34ef56", 1, 0, 0)]),
    );
    a.clock(3_500);
    let asked: Vec<String> = ops(&mut a)
        .iter()
        .filter(|o| o["type"] == "roster")
        .map(|o| o["room"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(asked, ["host"], "no Sessions rows: the selected room only");

    a.sessions = vec![brief("s-x", "alpha", true)];
    a.rooms_sync_sessions();
    a.clock(6_000);
    let asked: Vec<String> = ops(&mut a)
        .iter()
        .filter(|o| o["type"] == "roster")
        .map(|o| o["room"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(asked, ["host", "project/ab12cd34ef56"]);

    // Closed, with the sidebar on, the Sessions rows still get their rosters.
    a.pop_surface();
    a.sidebar_command("on");
    a.clock(60_000);
    let types: Vec<String> = ops(&mut a)
        .iter()
        .map(|o| {
            format!(
                "{} {}",
                o["type"].as_str().unwrap_or(""),
                o["room"].as_str().unwrap_or("")
            )
        })
        .collect();
    assert!(types.contains(&"roster host".to_string()), "{types:?}");
    assert!(
        types.contains(&"roster project/ab12cd34ef56".to_string()),
        "{types:?}"
    );
}

#[test]
fn a_seat_held_on_a_permission_card_is_marked_from_its_kind_not_its_words() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 2, 0, 0)]));
    reply(
        &mut a,
        json!({"type": "roster", "room": "host", "rows": [
            {"name": "alpha", "id": "s-x", "kind": "session", "connected": true, "project": "",
             "label": "alpha", "seat": {"state": "waiting", "on": ["gate-hold-xq"], "turn": false,
             "connected": true, "says": "gate-hold-xq", "doing": "",
             "pending": [{"kind": "approval", "session": "s-x", "ask": "adj-1"}]}},
            {"name": "beta", "id": "s-y", "kind": "session", "connected": true, "project": "",
             "label": "beta", "seat": {"state": "waiting", "on": ["room-ask-zq"], "turn": false,
             "connected": true, "says": "room-ask-zq", "doing": "",
             "pending": [{"kind": "question", "session": "s-y", "ask": "4"}]}},
        ]}),
    );
    let rows = screen(&mut a, 140);
    assert!(
        row_with(&rows, "gate-hold-xq").contains("! gate-hold-xq"),
        "{}",
        rows.join("\n")
    );
    assert!(
        row_with(&rows, "room-ask-zq").contains("? room-ask-zq"),
        "{}",
        rows.join("\n")
    );
}

/// The three rows a person does not chat with, in the shapes the coordinator sends them: its own
/// session, a seat that last spoke days ago (still connected, `provider error` for five days), and
/// a package that finished. None is listed by default; the roster key lists all of them, the
/// folded connected seats before the offline one.
#[test]
fn the_member_column_folds_the_rows_that_are_not_chat_targets() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 5, 0, 0)]));
    reply(
        &mut a,
        json!({"type": "roster", "room": "host", "rows": [
            {"name": "operator", "kind": "operator", "connected": true, "project": "", "label": ""},
            {"name": "s-room-lab2x1-0a52", "kind": "session", "connected": true, "infra": true,
             "project": "", "label": "", "seat": {"state": "in_turn", "connected": true,
             "says": "in turn 2m", "doing": ""}},
            {"name": "arangodb", "kind": "session", "connected": true, "gone": true,
             "project": "", "label": "", "seat": {"state": "provider_error", "connected": true,
             "says": "provider error 5d", "doing": ""}},
            {"name": "s-pkg", "kind": "session", "connected": false, "project": "", "label": ""},
        ]}),
    );
    let rows = screen(&mut a, 140);
    let all = rows.join("\n");
    assert!(
        row_with(&rows, "● op operator").contains("operator"),
        "{all}"
    );
    for folded in ["s-room-lab2x1-0a52", "arangodb", "s-pkg"] {
        assert!(!all.contains(folded), "{folded} is folded away:\n{all}");
    }
    // The number on top is the number of rows under it, and what is folded says so and names the key.
    assert!(all.contains("1 here"), "{all}");
    assert!(row_with(&rows, "+3 hidden").contains("z lists"), "{all}");
    // Pinned as drawn at the width the UI vetting is read at: the folded column and its count.
    let fold = screen(&mut a, 120).join("\n");
    assert_eq!(golden("rooms-fold-120.txt", fold.clone()), fold);

    a.key(Key::Char('z'));
    let rows = screen(&mut a, 140);
    let all = rows.join("\n");
    let at = |n: &str| rows.iter().position(|r| r.contains(n)).unwrap();
    assert!(
        at("arangodb") < at("s-room-lab2x1-0a52"),
        "the folded seats are named, by name:\n{all}"
    );
    assert!(
        at("s-room-lab2x1-0a52") < at("s-pkg"),
        "the connected ones before the offline one:\n{all}"
    );
    assert!(!all.contains("+3 hidden"), "{all}");
    assert!(all.contains("z hides them again"), "{all}");
    // And the roster key's listing at the same width: the folded rows back, connected first.
    let shown = screen(&mut a, 120).join("\n");
    assert_eq!(golden("rooms-fold-z-120.txt", shown.clone()), shown);
}

/// The composer's `@` offers a seat a person can address. A seat that is merely away stays in the
/// offer - marked away, and the send waits for it - while the room's own machinery and a package
/// whose session has closed are not seats to address at all. The roster key puts those rows in
/// hand, so this is where the fold has to hold as well as in the column.
#[test]
fn the_at_offer_folds_the_queue_seat_and_the_finished_package_and_keeps_the_away_seat() {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 3, 0, 0)]));
    reply(
        &mut a,
        json!({"type": "roster", "room": "host", "rows": [
            {"name": "alpha", "id": "s-x", "kind": "session", "connected": false,
             "project": "", "label": ""},
            {"name": "gatekeeper-letibot", "id": "s-gatekeeper-ab12cd34ef56", "kind": "session",
             "connected": true, "infra": true, "project": "", "label": ""},
            {"name": "s-pkg", "id": "s-pkg", "kind": "session", "connected": false,
             "closed": true, "project": "", "label": ""},
        ]}),
    );
    let people = a.room_completer().people;
    let handles: Vec<&str> = people.iter().map(|p| p.handle.as_str()).collect();
    assert_eq!(
        handles,
        ["alpha"],
        "the machinery and the finished package are not offered"
    );
    let alpha = people.iter().find(|p| p.handle == "alpha").expect("alpha");
    assert!(
        !alpha.connected,
        "the away seat is offered as away, not dropped"
    );
}

/// The roster the fold is vetted on, as the coordinator's `roster` reply sends it: two people, a
/// package whose session closed, the review queue's seat and the room's own coordinator. Seeded as
/// JSON rather than as `Member` values so the same test draws the branch and the base alike - on
/// the base the two verdicts are not fields yet, and the rows come back.
fn fold_scene() -> App {
    let mut a = opened(1_000);
    reply(&mut a, rooms_reply(&[("host", 5, 0, 0)]));
    reply(
        &mut a,
        json!({"type": "roster", "room": "host", "rows": [
            {"name": "alice", "id": "s-alice", "kind": "session", "connected": true,
             "project": "letibot", "label": "alice",
             "seat": {"state": "in_turn", "since_ms": 1, "connected": true,
                      "says": "in turn 12m", "doing": "crates/room/src/seat.rs"}},
            {"name": "carol", "id": "s-carol", "kind": "session", "connected": false,
             "project": "letibot", "label": "carol"},
            {"name": "decode-tolerant-rows", "id": "s-pkg", "kind": "session",
             "connected": false, "closed": true, "project": "letibot",
             "label": "decode-tolerant-rows"},
            {"name": "s-gatekeeper-letibot", "id": "s-gatekeeper-ab12cd34ef56",
             "kind": "session", "connected": true, "infra": true, "project": "letibot",
             "label": "gatekeeper", "seat": {"state": "idle", "since_ms": 1, "connected": true,
                      "says": "idle 4m", "doing": ""}},
            {"name": "s-room-lab2x1", "id": "s-room-lab2x1", "kind": "session",
             "connected": true, "infra": true, "project": "", "label": "the room"},
        ]}),
    );
    a
}

/// The frames the presence fold is vetted by, at the terminal sizes the operator reads: the
/// members column, and the composer with a fragment a CLOSED package's name answers to and Tab
/// pressed on it.
///
/// The second scene is the fold's only visible half in the head, and that is worth saying plainly:
/// the Rooms surface draws no candidate list (`chat_compose::completion_row` is the strip a layer
/// reads, with no caller in the frame), and a seat the tree says is CLOSED has no socket, so the
/// member column was already leaving it out. What changes is what Tab puts in the line: on the base
/// it completes a finished package's name and the next Enter is addressed to a seat that cannot
/// answer, which is #10949; on the branch there is nothing to complete.
///
/// `LETIBOT_SHOTS_DIR=<dir> cargo test -p letibot-tui --lib rooms_fold_shots -- --ignored` writes
/// one `.html` per scene per size and a contact sheet per scene; `scripts/tui-reflow-png.sh <dir>`
/// turns those into PNGs with headless Chrome, and `make-diff.py` the before/after pair. Ignored:
/// it asserts nothing, and a gate that ran it would pass a test that proved nothing.
#[test]
#[ignore]
fn rooms_fold_shots() {
    let Some(dir) = std::env::var_os("LETIBOT_SHOTS_DIR").map(std::path::PathBuf::from) else {
        eprintln!("rooms_fold_shots: LETIBOT_SHOTS_DIR is not set; wrote nothing");
        return;
    };
    const SIZES: [(usize, usize); 3] = [(80, 24), (120, 36), (94, 48)];
    for (scene, fragment) in [("members", ""), ("at-tab", "@decode")] {
        let mut sheet = String::new();
        for (w, h) in SIZES {
            let mut a = fold_scene();
            a.cfg.color = true;
            if !fragment.is_empty() {
                a.set_composer(fragment);
                // Not asserted: whether Tab has anything to complete IS the pair. The base fills
                // the line with the closed package's name; the branch leaves the fragment alone.
                a.rooms_complete();
            }
            let rows = a.screen(w, h);
            std::fs::write(
                dir.join(format!("rooms-{scene}-{w}x{h}.html")),
                super::reflow_shot::page(&rows, w, h),
            )
            .expect("the frame");
            sheet.push_str(&super::reflow_shot::block(&rows, &format!("{w}×{h}")));
        }
        let (sw, sh) = super::reflow_shot::sheet_size(&SIZES);
        std::fs::write(
            dir.join(format!("rooms-{scene}-contact.html")),
            super::reflow_shot::document_with(&sheet, sw, sh),
        )
        .expect("the sheet");
    }
}
