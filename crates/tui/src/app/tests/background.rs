//! Background runs, drawn: a stretch of harness notices between two turns is one line with its
//! counts, letichat's words; a click or `alt-u` opens it in place; a model's reply ends it; a
//! lone notice is left as it is. Golden tests over whole frames (`app::background`,
//! `ui::transcript::background`).

use super::*;
use letibot_transcript::NoticeKind;

/// A restart that is news, so the rung draws it: the operator's own quiet restart (nothing was
/// running) is shown only at `loud`, and below it the fold counts it neither.
const RESTART: &str = "[restart] The daemon restarted (down 4m12s).\n\nRestored, carrying on \
                       where they were:\n  - subagent `s-a` (running)\n  - monitor `ci`";

/// A row the daemon appended with its body: the announcement, then the content.
fn row(a: &mut App, seq: u64, id: &str, kind: &str, item: TranscriptItem) {
    a.apply(ServerFrame::Event(env(seq, testing::appended(id, kind))));
    a.apply(ServerFrame::Event(env(
        seq + 1,
        SessionEvent::TranscriptContent {
            item_id: id.into(),
            item: Box::new(item),
        },
    )));
}

fn operator(a: &mut App, seq: u64, id: &str, text: &str) {
    row(
        a,
        seq,
        id,
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![UserPart::Text { text: text.into() }],
        },
    );
}

fn reply(a: &mut App, seq: u64, id: &str, text: &str) {
    row(
        a,
        seq,
        id,
        "assistant",
        TranscriptItem::Assistant {
            text: text.into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
}

/// A line the harness put in the conversation, as the daemon writes it: a `[tag]` row, a room
/// message, a job's completion - the `User` item every notice but a monitor's arrives as.
fn said(a: &mut App, seq: u64, id: &str, text: &str) {
    row(
        a,
        seq,
        id,
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![UserPart::Text { text: text.into() }],
        },
    );
}

fn monitor(a: &mut App, seq: u64, id: &str, text: &str) {
    row(
        a,
        seq,
        id,
        "notice",
        TranscriptItem::Notice {
            kind: NoticeKind::Monitor,
            text: text.into(),
            facts: None,
        },
    );
}

/// One room message as the room delivers it: the header, then the body quoted.
fn room(seq: usize) -> String {
    format!("#{seq} [project] from alex (box1/cc-e90320f4) (say) to all\n> message {seq}")
}

/// The operator's own example: a restart, four room messages, three monitors, between a reply
/// and the reply after it. Returns the seq it stopped at.
fn the_run(a: &mut App, from: u64) -> u64 {
    let mut seq = from;
    said(a, seq, &format!("s.{seq}"), RESTART);
    for n in 41..45 {
        seq += 2;
        said(a, seq, &format!("s.{seq}"), &room(n));
    }
    for line in [
        "[monitor] `ci` fired: the run exited 0.",
        "[monitor] `log` expired without firing.",
        "[monitor] `gate` fired: the gate is green.",
    ] {
        seq += 2;
        monitor(a, seq, &format!("s.{seq}"), line);
    }
    seq
}

/// A conversation holding that run: a prompt, a reply, the run, a reply.
fn a_conversation() -> App {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    operator(&mut a, 1, "s.1", "what happened while I was away?");
    reply(&mut a, 3, "s.3", "quite a lot, in fact:");
    let seq = the_run(&mut a, 5);
    reply(
        &mut a,
        seq + 2,
        &format!("s.{}", seq + 2),
        "the gate is green, so I landed it.",
    );
    a
}

/// What a reader sees on the rows, escapes off.
fn plain(screen: &[String]) -> Vec<String> {
    screen.iter().map(|r| seen(r)).collect()
}

/// Is this row a run's line? The hint bar names `background updates` too, so the fold's mark is
/// what tells the line from the bar: a narrow line has no session label.
fn is_line(row: &str) -> bool {
    row.contains("background updates") && (row.contains('▸') || row.contains('▾'))
}

/// The run's line on the screen holding `needle`: its row and its text.
fn the_line(screen: &[String], needle: &str) -> (usize, String) {
    let rows = plain(screen);
    let hits: Vec<(usize, &String)> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| is_line(r) && r.contains(needle))
        .collect();
    assert_eq!(
        hits.len(),
        1,
        "{needle:?} is on {} of {} rows:\n{}",
        hits.len(),
        rows.len(),
        rows.join("\n")
    );
    let (i, r) = hits[0];
    (i, r.clone())
}

/// The one row holding `needle`.
fn the_row(screen: &[String], needle: &str) -> (usize, String) {
    let rows = plain(screen);
    let hits: Vec<(usize, &String)> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.contains(needle))
        .collect();
    assert_eq!(
        hits.len(),
        1,
        "{needle:?} is on {} of {} rows:\n{}",
        hits.len(),
        rows.len(),
        rows.join("\n")
    );
    let (i, r) = hits[0];
    (i, r.clone())
}

/// What the run's notices draw as when they are on the screen: the cards' words, not the
/// daemon's sentences.
const SHOWN: [&str; 7] = [
    "restarted, stopped by operator · down 4m12s",
    "message 41",
    "message 44",
    "ci the run exited 0",
    "log expired without firing",
    "gate the gate is green",
    "#42 in project",
];

/// A run of mixed notices folds into ONE line, letichat's words, and the model's replies on
/// either side stay.
#[test]
fn a_mixed_run_is_one_line_with_letichats_counts() {
    let mut a = a_conversation();
    for w in [80usize, 200] {
        let screen = a.screen(w, 40);
        let rows = plain(&screen);
        let (_, line) = the_line(&screen, "8 background updates");
        assert!(
            line.contains("8 background updates · 1 restart · 4 room · 3 monitor ▸"),
            "w={w}: {line}"
        );
        // Below 90 columns the line drops its lead, as every session row does.
        assert_eq!(line.contains("session · "), w >= 90, "w={w}: {line}");
        // The eight notices are behind it: not one of their own words is on the screen.
        for hidden in SHOWN {
            assert!(
                !rows.iter().any(|r| r.contains(hidden)),
                "w={w}: {hidden:?} is folded away:\n{}",
                rows.join("\n")
            );
        }
        // And the turns on either side are whole.
        assert!(
            rows.iter()
                .any(|r| r.contains("what happened while I was away"))
        );
        assert!(rows.iter().any(|r| r.contains("quite a lot, in fact")));
        assert!(
            rows.iter()
                .any(|r| r.contains("the gate is green, so I landed it"))
        );
    }
}

/// A model's reply ends the run: the notices on each side of it fold separately, and the reply
/// is never behind a line. letichat takes a no-op answer into the run; the operator's rule here
/// is that a reply is never folded.
#[test]
fn a_models_reply_ends_the_run_and_is_never_folded() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    operator(&mut a, 1, "s.1", "go on");
    said(&mut a, 3, "s.3", RESTART);
    said(&mut a, 5, "s.5", &room(76));
    monitor(&mut a, 7, "s.7", "[monitor] `ci` fired: the run exited 0.");
    reply(&mut a, 9, "s.9", "Nothing pending.");
    said(
        &mut a,
        11,
        "s.11",
        "[fallback] glm refused (429); continuing this task on deepseek now.",
    );
    monitor(
        &mut a,
        13,
        "s.13",
        "[monitor] `log` expired without firing.",
    );
    let screen = a.screen(100, 40);
    let rows = plain(&screen);
    let lines: Vec<&String> = rows.iter().filter(|r| is_line(r)).collect();
    assert_eq!(lines.len(), 2, "{}", rows.join("\n"));
    assert!(
        lines[0].contains("3 background updates · 1 restart · 1 room · 1 monitor ▸"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains("2 background updates · 1 fallback · 1 monitor ▸"),
        "{}",
        lines[1]
    );
    // The reply sits between the two lines, on its own.
    let (before, _) = the_row(&screen, "3 background updates");
    let (reply, _) = the_row(&screen, "Nothing pending.");
    let (after, _) = the_row(&screen, "2 background updates");
    assert!(before < reply && reply < after, "{before} {reply} {after}");
    for hidden in [
        "restarted, stopped by operator · down 4m12s",
        "glm refused",
        "#76 in project",
    ] {
        assert!(
            !rows.iter().any(|r| r.contains(hidden)),
            "{hidden:?} is folded away:\n{}",
            rows.join("\n")
        );
    }
}

/// A click on the line opens the run in place - the line stays as its header with the other
/// mark, and every notice draws as it always did - and a second click folds it.
#[test]
fn a_click_opens_the_run_and_folds_it_again() {
    let mut a = a_conversation();
    let screen = a.screen(100, 60);
    let (y, line) = the_line(&screen, "8 background updates");
    assert!(line.ends_with('▸'), "{line}");
    assert_eq!(a.key(Key::Click { x: 10, y: y as u16 }), None);
    assert!(
        a.diff_popup.is_none(),
        "the click opened the run, not a notice"
    );
    let open = a.screen(100, 60);
    let rows = plain(&open);
    let (header_y, header) = the_line(&open, "8 background updates");
    assert!(header.ends_with('▾'), "the header stays, open: {header}");
    assert!(header.contains("8 background updates · 1 restart · 4 room · 3 monitor"));
    // The notices under it, each its own row as before the fold, in the transcript's order.
    let (restart, _) = the_row(&open, "restarted, stopped by operator · down 4m12s");
    let (last_gate, _) = the_row(&open, "gate the gate is green");
    let (landed, _) = the_row(&open, "so I landed it");
    assert!(
        header_y < restart && restart < last_gate && last_gate < landed,
        "{header_y} {restart} {last_gate} {landed}"
    );
    for shown in SHOWN {
        assert!(rows.iter().any(|r| r.contains(shown)), "{shown}");
    }
    // The hover lights the line, and a second click on the header folds it.
    a.key(Key::Hover {
        x: 10,
        y: header_y as u16,
    });
    assert_eq!(
        a.key(Key::Click {
            x: 10,
            y: header_y as u16
        }),
        None
    );
    let folded = plain(&a.screen(100, 60));
    assert!(
        !folded
            .iter()
            .any(|r| r.contains("restarted, stopped by operator · down 4m12s")),
        "{}",
        folded.join("\n")
    );
    assert!(a.background_open.is_empty());
    // Nothing else moved: the store is the store - two turns and the eight notices.
    assert_eq!(a.items.len(), 11);
}

/// `alt-u` is the keyboard's click: the newest run opens, and folds again; with no run to open,
/// it says so and does nothing else.
#[test]
fn alt_u_opens_the_newest_run_and_folds_it() {
    let mut a = a_conversation();
    let screen = a.screen(100, 40);
    assert!(the_line(&screen, "8 background updates").1.ends_with('▸'));
    a.key(Key::AltU);
    let open = plain(&a.screen(100, 40));
    assert!(
        open.iter()
            .any(|r| r.contains("restarted, stopped by operator · down 4m12s"))
    );
    assert!(open.iter().any(|r| r.contains("3 monitor ▾")));
    a.key(Key::AltU);
    let folded = plain(&a.screen(100, 40));
    assert!(
        !folded
            .iter()
            .any(|r| r.contains("restarted, stopped by operator · down 4m12s"))
    );
    let mut b = app();
    b.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    operator(&mut b, 1, "s.1", "hi");
    b.screen(100, 20);
    b.key(Key::AltU);
    assert_eq!(b.said, 1);
}

/// `alt-n` on a folded run opens the run first: the newest notice is behind the line, and the
/// next press opens it whole.
#[test]
fn alt_n_opens_a_folded_run_before_its_newest_notice() {
    let mut a = a_conversation();
    let screen = a.screen(100, 40);
    assert!(the_line(&screen, "8 background updates").1.ends_with('▸'));
    a.key(Key::AltN);
    let open = plain(&a.screen(100, 40));
    assert!(
        open.iter()
            .any(|r| r.contains("restarted, stopped by operator · down 4m12s"))
    );
    assert!(
        a.diff_popup.is_none(),
        "the first press opened the run, not a popup"
    );
    a.key(Key::AltN);
    assert!(
        a.diff_popup.is_some(),
        "the second opens the newest notice whole"
    );
}

/// A run of one is not folded: letichat leaves a lone note as it is, since one line needs no
/// fold - and neither does a run of one on either side of a reply.
#[test]
fn a_lone_notice_is_left_as_it_is() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    operator(&mut a, 1, "s.1", "go on");
    monitor(&mut a, 3, "s.3", "[monitor] `ci` fired: the run exited 0.");
    reply(&mut a, 5, "s.5", "noted.");
    said(
        &mut a,
        7,
        "s.7",
        "[reseat] the prompt changed; reseat at the next compaction.",
    );
    let screen = a.screen(100, 40);
    let rows = plain(&screen);
    assert!(!rows.iter().any(|r| is_line(r)), "{}", rows.join("\n"));
    assert!(rows.iter().any(|r| r.contains("ci the run exited 0")));
    assert!(
        rows.iter().any(|r| r.contains("reseat")),
        "{}",
        rows.join("\n")
    );
}

/// A notice that joins the run at the foot, or a body that lands inside it, redraws the line
/// the cache already drew: the history is rewound to the run's first row, not left stale.
#[test]
fn a_notice_joining_the_run_redraws_its_line() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    operator(&mut a, 1, "s.1", "go on");
    monitor(&mut a, 3, "s.3", "[monitor] `ci` fired: the run exited 0.");
    said(
        &mut a,
        5,
        "s.5",
        "[reseat] the prompt changed; reseat at the next compaction.",
    );
    let has = |a: &mut App, said: &str| {
        let screen = a.screen(100, 40);
        plain(&screen)
            .iter()
            .any(|r| is_line(r) && r.contains(said))
    };
    assert!(has(&mut a, "2 background updates · 1 monitor · 1 reseat ▸"));
    // A third notice, announced with its body: the line counts it.
    monitor(&mut a, 7, "s.7", "[monitor] `log` expired without firing.");
    assert!(has(&mut a, "3 background updates · 2 monitor · 1 reseat ▸"));
    // And one announced WITHOUT its body first: a blank row joins nothing until its body lands,
    // and then the cache, which walked past it, is rewound to the run's first row.
    a.apply(ServerFrame::Event(env(9, testing::appended("s.9", "user"))));
    assert!(has(&mut a, "3 background updates · 2 monitor · 1 reseat ▸"));
    a.apply(ServerFrame::Event(env(
        10,
        SessionEvent::TranscriptContent {
            item_id: "s.9".into(),
            item: Box::new(TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts: vec![UserPart::Text {
                    text: "[fallback] glm refused (429); continuing on deepseek now.".into(),
                }],
            }),
        },
    )));
    assert!(has(
        &mut a,
        "4 background updates · 2 monitor · 1 reseat · 1 fallback ▸"
    ));
    // A reply after it ends the run and leaves the line as it was.
    reply(&mut a, 11, "s.11", "nothing pending on my side.");
    let screen = a.screen(100, 40);
    let rows = plain(&screen);
    assert!(
        rows.iter()
            .any(|r| is_line(r) && r.contains("4 background updates"))
    );
    assert!(
        rows.iter()
            .any(|r| r.contains("nothing pending on my side"))
    );
}

/// `loud` is the rung that folds nothing: every notice row draws as it is, and no run has a
/// line. Below it the operator's own quiet restart is not drawn, and the fold does not count it.
#[test]
fn the_loud_rung_draws_every_notice_row() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    operator(&mut a, 1, "s.1", "go on");
    said(
        &mut a,
        3,
        "s.3",
        "[restart] The daemon restarted (down 1s). Nothing was running.",
    );
    monitor(&mut a, 5, "s.5", "[monitor] `ci` fired: the run exited 0.");
    monitor(&mut a, 7, "s.7", "[monitor] `log` expired without firing.");
    // At `normal` the quiet restart is not shown, so the run is the two monitors.
    let screen = a.screen(100, 40);
    let (_, line) = the_line(&screen, "background updates");
    assert!(
        line.contains("2 background updates · 2 monitor ▸"),
        "the quiet restart is not counted below loud: {line}"
    );
    // At `loud` every row is drawn and nothing is folded.
    a.set_verbosity("loud");
    let screen = a.screen(100, 40);
    let rows = plain(&screen);
    assert!(!rows.iter().any(|r| is_line(r)), "{}", rows.join("\n"));
    assert!(
        rows.iter()
            .any(|r| r.contains("restarted, stopped by operator"))
    );
    assert!(rows.iter().any(|r| r.contains("ci the run exited 0")));
    // And back: the fold returns with the rung.
    a.set_verbosity("normal");
    assert!(
        the_line(&a.screen(100, 40), "2 background updates")
            .1
            .contains("2 monitor ▸")
    );
}

/// The question a person waits on is never background: it ends a run, and it is on the screen.
#[test]
fn a_question_waiting_on_an_answer_is_never_folded() {
    let mut a = app();
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    operator(&mut a, 1, "s.1", "pick one");
    said(&mut a, 3, "s.3", RESTART);
    said(
        &mut a,
        5,
        "s.5",
        "asked: \"Postpone or land now?\" — 2 options: Postpone it / Land now",
    );
    monitor(&mut a, 7, "s.7", "[monitor] `ci` fired: the run exited 0.");
    let screen = a.screen(100, 40);
    let rows = plain(&screen);
    assert!(!rows.iter().any(|r| is_line(r)));
    assert!(
        rows.iter()
            .any(|r| r.contains("restarted, stopped by operator · down 4m12s"))
    );
    assert!(rows.iter().any(|r| r.contains("Postpone")));
}

/// The frames on disk, for a person and for the PNGs: `TUI_BACKGROUND_SHOTS=<dir>` writes one
/// `.ansi`, one `.txt` and one `.html` per frame - the reflow sheets' shapes (`reflow_shot`), so
/// `scripts/tui-reflow-png.sh` makes the PNGs where a browser is. Without it, nothing extra.
#[test]
fn write_the_frames() {
    let Some(dir) = std::env::var_os("TUI_BACKGROUND_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    let mut a = a_conversation();
    // The frames in colour, as the terminal gets them: a test's head paints without its palette.
    a.cfg.color = true;
    for (w, h) in [(80usize, 24usize), (200, 50)] {
        let rows = a.screen(w, h);
        write(&dir, "folded", w, h, &rows);
    }
    let screen = a.screen(80, 24);
    let (y, _) = the_line(&screen, "8 background updates");
    a.key(Key::Click { x: 10, y: y as u16 });
    // And one taller frame at 80: the open run is eleven rows, more than a 24-row pane holds.
    for (w, h) in [(80usize, 24usize), (80, 40), (200, 50)] {
        let rows = a.screen(w, h);
        write(&dir, "open", w, h, &rows);
    }
    let mut b = app();
    b.cfg.color = true;
    b.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    operator(&mut b, 1, "s.1", "go on");
    said(&mut b, 3, "s.3", RESTART);
    said(&mut b, 5, "s.5", &room(76));
    monitor(&mut b, 7, "s.7", "[monitor] `ci` fired: the run exited 0.");
    reply(&mut b, 9, "s.9", "Nothing pending.");
    said(
        &mut b,
        11,
        "s.11",
        "[fallback] glm refused (429); continuing this task on deepseek now.",
    );
    monitor(
        &mut b,
        13,
        "s.13",
        "[monitor] `log` expired without firing.",
    );
    for (w, h) in [(80usize, 24usize), (200, 50)] {
        let rows = b.screen(w, h);
        write(&dir, "interrupted", w, h, &rows);
    }
}

fn write(dir: &std::path::Path, name: &str, w: usize, h: usize, rows: &[String]) {
    std::fs::create_dir_all(dir).expect("the shot directory");
    let base = dir.join(format!("{name}-{w}x{h}"));
    std::fs::write(
        base.with_extension("ansi"),
        format!("{}\n", rows.join("\n")),
    )
    .unwrap();
    std::fs::write(
        base.with_extension("txt"),
        format!("{}\n", plain(rows).join("\n")),
    )
    .unwrap();
    std::fs::write(
        base.with_extension("html"),
        super::reflow_shot::page(rows, w, h),
    )
    .unwrap();
}
