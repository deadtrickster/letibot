//! The session list at the scale a daemon actually reaches: five hundred live sessions, a store with
//! a long history of put-away ones, and one guest whose budget one ask may burn.
//!
//! MEASURED, debug (`cargo test`) on the operator's Mac: the list's guest costs ~154 fuel a BYTE of
//! the feed. 250 rows (the live cap) is 119 658 bytes and 18.4M of the 50M one call may burn - 37%,
//! answered in 10.3 ms cold in a fresh process and 8.8 ms warm. A store with a long history used to
//! hand it MORE than that: this Mac holds 462 live sessions and 1708 archived ones, and 1958 rows /
//! 808 692 bytes burned `fuel 50000000` in 30.7 ms and trapped - no answer, no list, an empty pane.
//! `ARCHIVED_FEED_ROWS` is what closes that, and `a_store_with_a_long_history...` is the test.

use super::*;
use crate::app::sessions_pane::{self, ARCHIVED_FEED_ROWS};
use letibot_plugin::pane::SESSION_FEED_ROWS;

/// `n` live sessions, `depth` deep per root, in one project - and this head standing in the newest of
/// them, which is the shape a daemon has: the project a person is working in is the one drawn open.
fn a_head_with(n: usize, depth: usize) -> App {
    let mut a = app();
    let mut briefs = Vec::new();
    let mut id = 0;
    for _ in 0..n {
        let mut parent: Option<String> = None;
        for d in 0..depth {
            let mut b = brief(
                &format!("s-{id:04}"),
                &format!("the habr article, part {id}, and what it cost"),
                false,
            );
            b.parent_session_id = parent.clone();
            // Newest last, so the cap keeps this head's own project and the list is drawn open.
            b.moved_ms = 1_700_000_000_000 + id as u64;
            b.live = d == 0;
            parent = Some(b.session_id.clone());
            briefs.push(b);
            id += 1;
        }
    }
    let here = briefs
        .last()
        .expect("a session to stand in")
        .session_id
        .clone();
    a.apply(hello(&here, briefs, Hub::new(&here).snapshot()));
    a.push_surface(Surface::Picker);
    a
}

/// The condition a five-hundred-session frame has to meet: ONE ask of the guest, that ask inside the
/// hook's fuel budget, and the list actually drawn. Not a wall clock - this Mac runs other sessions'
/// builds at load 20+, so a duration measured here is the neighbours' as much as the pane's, and a
/// bound that fails for the box's reasons teaches a reader to ignore it. The number that IS the
/// pane's own is the fuel: it is what the guest did, counted by the engine.
///
/// A fresh process's FIRST draw is not in this bound either: a head compiles its built-in layers
/// there, on a thread of its own (`App::start_host_build`), and a pane opened before its layer is
/// in draws `sdk::LOADING` - never on the frame. A test's `host_inline` door pays it where it stands.
#[test]
fn five_hundred_sessions_are_one_ask_inside_the_fuel_budget() {
    let a = a_head_with(500, 1);
    // The first draw builds the stack; the projection is what a live frame costs.
    let lines = a.picker_lines(100);
    let (fuel, asked) = {
        let host = a.sessions_host.borrow();
        let host = host.as_ref().expect("a host");
        (host.burned("b-sessions"), host.list_asks())
    };
    assert!(
        lines.len() > 200,
        "the list is drawn, not folded to a few lines: {} lines",
        lines.len()
    );
    assert_eq!(
        asked, 1,
        "one guest run: a frame whose input did not change asks nothing"
    );
    let fuel = fuel.expect("the guest answered, so it measured fuel");
    assert!(
        fuel < 25_000_000,
        "the guest stays inside half of its 50M budget: {fuel} fuel, {} rows of rano",
        lines.len()
    );
}

/// A store with a long history, which is the box this row came from: MEASURED
/// `sqlite3 ~/.local/share/letibot/shared.db` on this Mac - **462 live sessions and 1708 archived**
/// ones. The archived group is the half of the feed that grows without end, and it used to ride it
/// uncapped: one ask was handed 1958 rows / 808 692 bytes, burned `fuel 50000000` in 30.7 ms and
/// trapped, so the guest answered nothing and the pane had no list on exactly the boxes with a
/// history. That is the empty sessions pane - not a parse failure and not a wait.
///
/// What the fix has to hold, in one test: the feed is cut to what ONE ask can pay for, the group a
/// person put away is still drawn, what the cap left out is counted and said, and the guest answers
/// inside its budget.
#[test]
fn a_store_with_a_long_history_draws_and_says_what_the_cap_left_out() {
    let mut a = a_head_with(462, 1);
    a.archived = (0..1708)
        .map(|i| {
            let mut b = brief(&format!("s-arch-{i:04}"), "put away for now", false);
            b.live = false;
            b.moved_ms = 1_600_000_000_000 + i as u64;
            b
        })
        .collect();

    let feed = a.sessions_feed();
    let rows = feed["sessions"].as_array().expect("rows").clone();

    // The symptom first, because it is what the row is about: the guest answers, and the pane draws
    // a list. Before the archived group was capped this ask burned the whole 50M budget and trapped,
    // so `picker_list` drew one sentence and no list at all.
    let list = a.picker_list(100, 40);
    assert!(
        list.rows.len() > 100,
        "the list is drawn, not one sentence: {} rows",
        list.rows.len()
    );
    let (fuel, owed) = {
        let host = a.sessions_host.borrow();
        let host = host.as_ref().expect("a host");
        (host.burned("b-sessions"), host.why(sessions_pane::HOOK))
    };
    assert_eq!(
        owed, None,
        "the layer answered, so the pane owes no sentence"
    );
    assert!(
        fuel.is_some_and(|f| f < 45_000_000),
        "and the ask stays inside the hook's 50M budget: {fuel:?}"
    );

    assert_eq!(
        rows.len(),
        SESSION_FEED_ROWS + ARCHIVED_FEED_ROWS,
        "one ask's whole allowance, and not a row more"
    );
    let put_away = rows
        .iter()
        .filter(|r| r["bucket"] == letibot_plugin::sessions::ARCHIVED_BUCKET)
        .count();
    assert_eq!(
        put_away, ARCHIVED_FEED_ROWS,
        "the group a person put away is still drawn, out of the room the live list left"
    );
    // Both halves of the cut are counted: 212 live rows and 1608 put-away ones.
    assert_eq!(
        feed["more"], 1820,
        "a list that stops at 350 and says nothing reads as a daemon that holds 350"
    );
}

/// An idle frame does not ask the guest again, at the scale where asking is expensive: the one-slot
/// cache is keyed by the whole input, and five hundred sessions are a hundred and twenty kilobytes of
/// it. Two frames, one ask.
#[test]
fn a_second_frame_at_five_hundred_sessions_asks_the_guest_nothing() {
    let a = a_head_with(500, 1);
    let one = a.picker_lines(100).join("\n");
    let asked = a
        .sessions_host
        .borrow()
        .as_ref()
        .expect("a host")
        .list_asks();
    assert_eq!(asked, 1, "the first frame asks once");
    let two = a.picker_lines(100).join("\n");
    assert_eq!(one, two, "the same picture");
    assert_eq!(
        a.sessions_host
            .borrow()
            .as_ref()
            .expect("a host")
            .list_asks(),
        asked,
        "and the second asks nothing"
    );
}
