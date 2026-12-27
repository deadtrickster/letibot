//! `/usage`: the pane asks the daemon, keeps the answer to ITS ask, and draws one block per group
//! at every width. The pictures under `data/usage-*.txt` are the 80- and 200-column readings:
//! `LETIBOT_BLESS=1 cargo test -p letibot-tui usage` re-blesses them, and the diff is the change.

use super::*;
use letibot_metrics::usage::{By, Report, Row};

/// The home the fixture's folders hang under, so a picture reads `~/…` on any box.
const HOME: &str = "/home/dead";

/// A box like the operator's: one cloud door that is priced, one local door that is not, and a
/// third group only the session grouping would name.
fn report(by: By, oldest: Option<u64>) -> Report {
    let cloud = Row {
        key: match by {
            By::Session => "s-1798387452183240514".into(),
            By::Folder => "/home/dead/Projects/letibot".into(),
            _ => "deepseek41/deepseek-v4.1-flash".into(),
        },
        title: (by == By::Session).then(|| "idea-failures-to-owner".into()),
        rounds: 397_709,
        input: 108_694_549_892,
        cached: 107_971_049_190,
        output: 222_732_707,
        cost_micros_usd: 12_345_678,
        priced_rounds: 397_709,
    };
    let local = Row {
        key: match by {
            By::Session => "s-1798387443785361909".into(),
            By::Folder => "/home/dead/.cache/letibot/gc/lab2x1/wt/idea-board-lanes".into(),
            _ => "qwen4/qwen4-35b-a3b".into(),
        },
        title: (by == By::Session).then(|| String::new()),
        rounds: 36_770,
        input: 4_892_517_473,
        cached: 4_757_078_136,
        output: 29_048_156,
        cost_micros_usd: 0,
        priced_rounds: 0,
    };
    let mut total = Row {
        key: "total".into(),
        ..Row::default()
    };
    total.add(&cloud);
    total.add(&local);
    Report {
        by,
        since_ms: 1_797_000_000_000,
        oldest_ms: oldest,
        rows: vec![cloud, local],
        total,
    }
}

fn answer(by: By, since: &str) -> ServerFrame {
    ServerFrame::Usage {
        since: since.into(),
        by,
        report: Some(report(by, Some(1_796_100_000_000))),
        why: None,
    }
}

/// The heads the answer lands under, for the 80- and 200-column pictures: the home is the
/// fixture's so a folder reads `~/…` on any box.
fn seated(by: By, since: &str) -> App {
    // No stamp in a picture: the date is this box's zone's reading, and a picture is owed the
    // same on every box. The sentence itself is checked in the test that reads one.
    let mut a = app();
    a.session_id = "s-1798387452183240514".into();
    a.home = HOME.to_string();
    a.daemon_protocol = Some(letibot_sessionlog::protocol::PROTOCOL_VERSION);
    assert!(matches!(
        a.submit(format!("/usage {since} {}", by.word())),
        Some(Action::Usage { .. })
    ));
    assert_eq!(a.top_surface(), Some(Surface::Usage));
    a.apply(ServerFrame::Usage {
        since: since.into(),
        by,
        report: Some(report(by, None)),
        why: None,
    });
    a
}

/// The verb opens the pane on an ask, the pane says it is asking, and the daemon's answer is kept
/// only when it answers the ask on the screen: a report for another grouping is not a table under
/// the wrong heading.
#[test]
fn usage_opens_on_an_ask_and_keeps_the_answer_to_that_ask() {
    let mut a = app();
    a.session_id = "s1".into();
    a.daemon_protocol = Some(letibot_sessionlog::protocol::PROTOCOL_VERSION);
    assert_eq!(
        a.submit("/usage".into()),
        Some(Action::Usage {
            since: "24h".into(),
            by: By::Model
        }),
        "the verb's defaults are the shell's"
    );
    assert!(a.is_open(Surface::Usage));
    let asking = a.screen(80, 24).join("\n");
    assert!(
        asking.contains("token use by model, last 24h") && asking.contains("asking the daemon"),
        "{asking}"
    );
    // An answer to another ask: dropped, and the pane still says it is asking.
    a.apply(answer(By::Folder, "7d"));
    assert!(a.usage_answer.is_none());
    assert!(a.screen(80, 24).join("\n").contains("asking the daemon"));
    a.apply(answer(By::Model, "24h"));
    let shown = a.screen(80, 24).join("\n");
    assert!(
        shown.contains("the file's rounds go back to"),
        "the title says how far back the file goes: {shown}"
    );
    assert!(shown.contains("deepseek41/deepseek-v4.1-flash"), "{shown}");
    assert!(shown.contains("input 108,694,549,892"), "{shown}");
    assert!(shown.contains("cached 107,971,049,190 (99.33%)"), "{shown}");
    assert!(shown.contains("re-prefill 723,500,702"), "{shown}");
    assert!(shown.contains("output 222,732,707"), "{shown}");
    assert!(
        shown.contains("cost $12.3457 over 397,709 priced rounds"),
        "{shown}"
    );
    assert!(
        shown.contains("no price on any round"),
        "the local door: {shown}"
    );
    assert!(shown.contains("36,770 unpriced"), "{shown}");
    assert!(shown.contains("total"), "{shown}");
    assert!(
        shown.contains("input 113,587,067,365"),
        "the total's input: {shown}"
    );

    // Esc closes it like every screen, and bare `/usage` over the pane in front is the toggle.
    a.key(Key::Esc);
    assert!(!a.is_open(Surface::Usage));
    assert!(a.submit("/usage 2d day".into()).is_some());
    assert_eq!(a.usage_asked, ("2d".to_string(), By::Day));
    assert!(
        a.submit("/usage".into()).is_none(),
        "bare over the pane: a toggle"
    );
    assert!(!a.is_open(Surface::Usage));
}

/// A daemon below 99 is refused by name and nothing opens - the frame would end the connection;
/// a word that is neither a span nor a grouping is refused by name too.
#[test]
fn an_older_daemon_and_a_bad_word_are_refused_by_name() {
    let mut a = app();
    a.session_id = "s1".into();
    a.daemon_protocol = Some(98);
    assert!(a.submit("/usage".into()).is_none());
    assert!(!a.is_open(Surface::Usage));
    let said = a.notice.clone().unwrap_or_default();
    assert!(
        said.contains("protocol 98") && said.contains("99"),
        "{said}"
    );
    a.notice = None;
    a.daemon_protocol = Some(letibot_sessionlog::protocol::PROTOCOL_VERSION);
    assert!(a.submit("/usage agent".into()).is_none());
    assert!(!a.is_open(Surface::Usage));
    let said = a.notice.clone().unwrap_or_default();
    assert!(said.contains("agent") && said.contains("span"), "{said}");
    // The answer's own refusal is drawn, not a table of zeros.
    assert!(a.submit("/usage".into()).is_some());
    a.apply(ServerFrame::Usage {
        since: "24h".into(),
        by: By::Model,
        report: None,
        why: Some("no metrics file at /x/metrics.db".into()),
    });
    let shown = a.screen(80, 24).join("\n");
    assert!(
        shown.contains("no metrics file at /x/metrics.db"),
        "{shown}"
    );
    assert!(!shown.contains("total"), "{shown}");
}

/// The wheel scrolls the pane and not the conversation under it: a reading surface, like `/status`.
#[test]
fn the_wheel_scrolls_the_usage_pane_and_leaves_the_transcript_alone() {
    let mut a = seated(By::Session, "all");
    a.screen(60, 10);
    assert!(a.pane_len > a.pane_room, "the rows outgrow a 10-row pane");
    let top = a.view_top;
    assert_eq!(a.key(Key::WheelDown), None);
    assert_eq!(a.pane_scroll, 3);
    assert_eq!(a.view_top, top, "the transcript did not move");
    assert!(a.following());
}

/// The pictures: 80 columns wraps each block's numbers onto two lines and 200 keeps them on one,
/// and both read the same rows. A session's title rides its id; a folder reads `~/…`.
#[test]
fn usage_pictures_at_80_and_200() {
    let mut w80 = seated(By::Session, "24h");
    let rows = w80.screen(80, 24);
    assert!(
        rows.iter().any(|l| l.contains("re-prefill 723,500,702")),
        "{rows:?}"
    );
    assert_eq!(golden("usage-80.txt", rows.join("\n")), rows.join("\n"));
    let mut w200 = seated(By::Session, "24h");
    let rows = w200.screen(200, 50);
    assert!(
        rows.iter().any(|l| l.contains("input 108,694,549,892")
            && l.contains("cached 107,971,049,190 (99.33%)")
            && l.contains("re-prefill 723,500,702")),
        "one line at 200: {rows:?}"
    );
    assert_eq!(golden("usage-200.txt", rows.join("\n")), rows.join("\n"));

    let mut folders = seated(By::Folder, "7d");
    let rows = folders.screen(120, 30);
    let text = rows.join("\n");
    assert!(text.contains("~/Projects/letibot"), "{text}");
    assert!(text.contains("token use by folder, last 7d"), "{text}");
    assert!(
        !text.contains("idea-failures-to-owner"),
        "a folder row carries no session title: {text}"
    );
}

/// A block's numbers break before the separator, never after it, and the tail starts under the
/// block's own indent - the screen's wrap would leave a dangling `·` and a flush-left tail.
#[test]
fn usage_numbers_wrap_before_the_separator_and_keep_the_indent() {
    let mut a = seated(By::Session, "24h");
    let rows = a.screen(80, 24);
    let text = rows.join("\n");
    assert!(
        !text.lines().any(|l| l.trim_end().ends_with('·')),
        "a separator dangles at a line's end: {text}"
    );
    assert!(
        rows.iter()
            .any(|l| l.starts_with("    re-prefill 723,500,702 · output 222,732,707")),
        "the tail starts under its block's own indent: {rows:?}"
    );
    let mut wide = seated(By::Session, "24h");
    let wide_rows = wide.screen(200, 50);
    assert!(
        wide_rows.iter().any(|l| l.contains("rounds 397,709")
            && l.contains("re-prefill 723,500,702 · output 222,732,707")),
        "at 200 the same numbers sit on one line: {wide_rows:?}"
    );
}
