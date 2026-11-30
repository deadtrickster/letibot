//! The session list at the scale a daemon actually reaches: five hundred sessions, one pane, and a
//! guest whose budget one call may burn.
//!
//! MEASURED, debug (`cargo test`) on the operator's Mac, before this file's own test was written:
//! the list's guest costs **55k fuel per fed row** (the parse and the indexes) and **30k per row
//! drawn**, linearly - 4.3M at 50 rows, 8.5M at 100, 17.1M at 200, 21.4M at the feed's cap of 250 -
//! and a call that reaches 50M is refused with `fuel 50000000` and rano's `trapped: …`, which names
//! no fuel anywhere in it. The head's own half is the feed (~10 ms for 250 rows) and rano's drawing
//! (~25 ms for 250 rows); the guest is 2.6 ms of it.

use super::*;
use std::time::{Duration, Instant};

/// `n` sessions, `depth` deep per root, in one project - and this head standing in the newest of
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

/// The bound the operator set: five hundred sessions, one draw, under fifty milliseconds - and the
/// guest inside half its budget, so a row twice as heavy as a fixture's is still answered.
///
/// The number this does NOT cover is a fresh process's FIRST draw: a head compiles its built-in
/// layers there (thirteen modules, MEASURED 0.75-3.1 s each, 24.0 s the lot) on a thread of its own
/// (`App::start_host_build`), once per process - never on the frame, which is why the frame is
/// bounded and the compile is not. A test's `host_inline` door pays it where it stands, so warming
/// the stack is part of the fixture.
#[test]
fn a_five_hundred_session_draw_is_under_fifty_milliseconds() {
    let a = a_head_with(500, 1);
    // The first draw builds the stack; the projection is what a live frame costs.
    let first = Instant::now();
    let _ = a.picker_lines(100);
    let built = first.elapsed();

    // The best of three warm frames: a machine doing something else inflates one measurement, and a
    // bound that fails for the box's reasons teaches a reader to ignore it.
    let mut lines = Vec::new();
    let mut took = Duration::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        lines = a.picker_lines(100);
        took = took.min(t.elapsed());
    }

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
        "the guest stays inside half of its 50M budget: {fuel} fuel, {} ms a draw, {built:?} to \
         build the stack",
        took.as_millis()
    );
    assert!(
        took < Duration::from_millis(50),
        "five hundred sessions draw under the 50 ms bound: {} ms (feed, guest and {} rows of rano)",
        took.as_millis(),
        lines.len()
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
