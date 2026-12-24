//! Elided prose and tool output: a block over its fold threshold keeps its head, names its key
//! and opens into a bounded card whose rest is reachable by scrolling.

use super::*;

/// A pipe table with `rows` body rows and four columns, the shape rano draws with a rule between
/// every row - so 22 rows are 47 screen rows, past the old 40-line tool budget.
fn table(rows: usize) -> String {
    let mut s = String::from("| name | kind | size | note |\n| --- | --- | --- | --- |\n");
    for i in 0..rows {
        s.push_str(&format!("| row {i} | kind | {i} | note |\n"));
    }
    s
}

fn assistant_app(text: &str, profile: Profile) -> App {
    let mut a = app();
    a.visibility = Visibility::of(profile);
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.0",
        "assistant",
        TranscriptItem::Assistant {
            text: text.into(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    a
}

fn tool_app(lines: usize) -> App {
    let payload: String = (0..lines).map(|i| format!("LINE-{i}\n")).collect();
    let mut a = app();
    a.visibility = Visibility::of(Profile::NORMAL);
    a.apply(hello(
        "s",
        vec![brief("s", "one", false)],
        Hub::new("s").snapshot(),
    ));
    shell_row(
        &mut a,
        1,
        "s.t1",
        "tool_result",
        TranscriptItem::ToolResult {
            call_id: "c0".into(),
            name: "bash".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload,
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    );
    a
}

/// Where `needle` starts on the screen, as (x, y), with the head's escapes removed.
fn find(screen: &[String], needle: &str) -> (u16, u16) {
    for (y, l) in screen.iter().enumerate() {
        let cells: String = crate::app::keyhints::cells(l).into_iter().collect();
        if let Some(x) = cells.find(needle) {
            return (cells[..x].chars().count() as u16, y as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{}", screen.join("\n"));
}

/// A 22x4 table at every profile that draws assistant prose: all of it, no elision.
#[test]
fn a_22x4_assistant_table_is_whole_at_every_profile() {
    let md = table(22);
    for profile in Profile::ALL {
        let mut a = assistant_app(&md, profile);
        let screen = a.screen(120, 100).join("\n");
        assert!(
            screen.contains("row 0") && screen.contains("row 21"),
            "{}: the table is cut:\n{screen}",
            profile.name
        );
        assert!(
            !screen.contains("lines elided") && !screen.contains("table · 22"),
            "{}: the table was folded:\n{screen}",
            profile.name
        );
    }
}

/// A block over the generous threshold keeps its head, not rano's tail, and opens on the title.
#[test]
fn an_elided_assistant_block_keeps_the_head_and_opens_on_the_title() {
    let mut a = assistant_app(&table(150), Profile::NORMAL);
    let folded = a.screen(120, 80);
    let folded_text = folded.join("\n");
    assert!(
        folded_text.contains("▸ table · 150 × 4"),
        "the title is not drawn:\n{folded_text}"
    );
    assert!(
        folded_text.contains("lines elided"),
        "the seam is not drawn:\n{folded_text}"
    );
    assert!(
        folded_text.contains("row 0"),
        "the head is missing:\n{folded_text}"
    );
    assert!(
        !folded_text.contains("row 149"),
        "the tail is on screen in a folded block:\n{folded_text}"
    );
    let (x, y) = find(&folded, "▸ table · 150 × 4");
    assert_eq!(a.key(Key::Click { x, y }), None);
    assert_eq!(a.payload_sel.as_deref(), Some("s.0"));
    let open = a.screen(120, 80).join("\n");
    assert!(
        open.contains("row 0"),
        "the card does not start at the head:\n{open}"
    );
    assert!(
        !open.contains("row 149"),
        "the bounded card dumped the whole block:\n{open}"
    );
    a.key(Key::End);
    let end = a.screen(120, 80).join("\n");
    assert!(
        end.contains("row 149"),
        "the tail is not reachable by scrolling:\n{end}"
    );
}

/// The elision line is the other half of the same door.
#[test]
fn an_elided_assistant_block_opens_on_the_elision_line() {
    let mut a = assistant_app(&table(150), Profile::NORMAL);
    let folded = a.screen(120, 80);
    let (x, y) = find(&folded, "lines elided");
    assert_eq!(a.key(Key::Click { x, y }), None);
    assert_eq!(a.payload_sel.as_deref(), Some("s.0"));
    a.screen(120, 80);
    a.key(Key::End);
    let end = a.screen(120, 80).join("\n");
    assert!(end.contains("row 149"), "the tail is unreachable:\n{end}");
}

/// Enter and `/t` open the newest elided assistant block into the same scrollable card, and `/t`
/// again closes it.
#[test]
fn enter_and_the_fold_verb_open_and_close_the_assistant_card() {
    for use_verb in [false, true] {
        let mut a = assistant_app(&table(150), Profile::READ_EDITS);
        a.screen(120, 80);
        if use_verb {
            assert_eq!(a.command("t"), None);
        } else {
            assert_eq!(a.key(Key::Enter), None);
        }
        assert_eq!(a.payload_sel.as_deref(), Some("s.0"));
        a.screen(120, 80);
        a.key(Key::End);
        let end = a.screen(120, 80).join("\n");
        assert!(
            end.contains("row 149"),
            "the full block is not reachable ({use_verb}):\n{end}"
        );
        if use_verb {
            assert_eq!(a.command("t"), None);
            let folded = a.screen(120, 80).join("\n");
            assert!(
                folded.contains("lines elided") && !folded.contains("row 149"),
                "`/t` twice did not fold the block back:\n{folded}"
            );
        }
    }
}

/// Tool output is still bounded at its own budget, and its elision opens into the window whose
/// scroll reaches the end by click, Enter and the fold verb's row door.
#[test]
fn tool_output_stays_bounded_and_its_window_scrolls_to_the_end() {
    let mut a = tool_app(120);
    let screen = a.screen(120, 80).join("\n");
    assert!(screen.contains("▸ Ran"), "no tool header:\n{screen}");
    assert!(screen.contains("+"), "no elision seam:\n{screen}");
    assert!(
        !screen.contains("LINE-119"),
        "the folded tool row dumped its tail:\n{screen}"
    );
    // Enter opens the newest elided row's window and End reaches the payload's end.
    assert_eq!(a.key(Key::Enter), None);
    assert_eq!(a.payload_sel.as_deref(), Some("s.t1"));
    a.screen(120, 80);
    a.key(Key::End);
    let end = a.screen(120, 80).join("\n");
    assert!(
        end.contains("LINE-119"),
        "Enter's window cannot reach the end:\n{end}"
    );

    // And a click on the header (or seam) opens the same window.
    let mut b = tool_app(120);
    let screen = b.screen(120, 80);
    let (x, y) = find(&screen, "▸ Ran");
    assert_eq!(b.key(Key::Click { x, y }), None);
    assert_eq!(b.payload_sel.as_deref(), Some("s.t1"));
    b.screen(120, 80);
    b.key(Key::End);
    assert!(b.screen(120, 80).join("\n").contains("LINE-119"));

    let mut c = tool_app(120);
    let screen = c.screen(120, 80);
    let (x, y) = find(&screen, "ctrl-v opens it");
    assert_eq!(c.key(Key::Click { x, y }), None);
    assert_eq!(c.payload_sel.as_deref(), Some("s.t1"));
    c.screen(120, 80);
    c.key(Key::End);
    assert!(c.screen(120, 80).join("\n").contains("LINE-119"));

    // `/t` still unfolds the rows to their budget, and the window reaches what that leaves out.
    let mut d = tool_app(120);
    d.screen(120, 80);
    assert_eq!(d.command("t"), None);
    let open = d.screen(120, 80).join("\n");
    assert!(
        open.contains("LINE-10"),
        "`/t` did not unfold tool output:\n{open}"
    );
    assert!(
        !open.contains("LINE-119"),
        "tool output lost its bound:\n{open}"
    );
    let (x, y) = find(&d.screen(120, 80), "▾ Ran");
    assert_eq!(d.key(Key::Click { x, y }), None);
    d.screen(120, 80);
    d.key(Key::End);
    assert!(d.screen(120, 80).join("\n").contains("LINE-119"));
}
