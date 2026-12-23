//! ```proposal fences: the info string, the diff and the Done bytes letichat's
//! `buildOperatorEdit` sends (its spec's expected strings, copied), versions read back off the
//! person's own messages, the card at every width, and its keys.

use super::*;
use crate::app::proposal::{
    EditAction, PKind, done, edit_line, fences, fold, parse_meta, restore, unified_diff,
    versions_in,
};

const COMMIT_V1: &str = "Fix the login redirect\n\nThe callback dropped the return path.\n";
const COMMIT_V2: &str =
    "Keep the return path through login\n\nThe callback dropped the return path.\n";

/// The card's v1 and v2 as the TUI holds them: the fence body, no closing newline.
const V1: &str = "Fix the login redirect\n\nThe callback dropped the return path.";
const V2: &str = "Keep the return path through login\n\nThe callback dropped the return path.";

const REPLY: &str = "Here is a message for the commit:\n\n```proposal kind=commit id=p1\nFix the login redirect\n\nThe callback dropped the return path.\n```\n\nSay if it reads right.\n";

fn app_with(text: &str) -> App {
    let mut a = app();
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
            text: text.to_string(),
            tool_calls: Vec::new(),
            truncated: false,
        },
    );
    a.clock(1_000);
    a
}

/// The screen as read, the transcript's gutter taken off.
fn plain(screen: &[String]) -> Vec<String> {
    screen
        .iter()
        .map(|l| seen(l).trim_start().to_string())
        .collect()
}

fn title_row(a: &mut App, w: usize, h: usize) -> usize {
    plain(&a.screen(w, h))
        .iter()
        .position(|l| l.contains("✎ proposal"))
        .expect("the card's title")
}

fn prompt_text(r: Option<Action>) -> String {
    match r {
        Some(Action::Prompt(p)) => p.text,
        other => panic!("no prompt: {other:?}"),
    }
}

// --- the info string ---------------------------------------------------------------

#[test]
fn the_info_string_is_read_in_any_order() {
    let m = parse_meta("kind=commit id=p1");
    assert_eq!((m.kind, m.id.as_deref()), (PKind::Commit, Some("p1")));
    let m = parse_meta("id=p2 kind=pr");
    assert_eq!((m.kind, m.id.as_deref()), (PKind::Pr, Some("p2")));
    let m = parse_meta(r#"kind=reply id=r1 title="Reply to \"Bob\"""#);
    assert_eq!(m.title.as_deref(), Some("Reply to \"Bob\""));
    assert_eq!(
        parse_meta("kind=text id=x title='one two'")
            .title
            .as_deref(),
        Some("one two")
    );
}

#[test]
fn aliases_map_and_an_unknown_kind_is_text() {
    assert_eq!(parse_meta("kind=commit-message id=p1").kind, PKind::Commit);
    assert_eq!(parse_meta("kind=pull-request id=p1").kind, PKind::Pr);
    assert_eq!(parse_meta("kind=poem id=p1").kind, PKind::Text);
    let m = parse_meta("");
    assert_eq!((m.kind, m.id), (PKind::Text, None));
}

#[test]
fn an_id_that_is_not_a_plain_token_is_refused() {
    assert_eq!(parse_meta("kind=text id=<script>").id, None);
    assert_eq!(
        parse_meta(&format!("kind=text id={}", "a".repeat(41))).id,
        None
    );
    assert_eq!(parse_meta("kind=text id=<script>").id(), "p1");
}

#[test]
fn only_top_level_proposal_fences_are_found_in_order() {
    let text = "```proposal kind=pr id=a\nbody a\n```\n\n```rust\nfn x() {}\n```\n\n````markdown\n```proposal kind=text id=inner\nno\n```\n````\n\n```proposal id=b\nbody b\n```\n";
    let fs = fences(text);
    assert_eq!(fs.len(), 2, "{fs:?}");
    assert_eq!((fs[0].meta.id(), fs[0].text.as_str()), ("a", "body a"));
    assert_eq!((fs[1].meta.id(), fs[1].meta.kind), ("b", PKind::Text));
}

// --- the diff and the Done bytes: letichat's `operatorEdit.spec.ts` ----------------

#[test]
fn the_diff_is_empty_for_equal_texts_and_one_hunk_around_a_change() {
    assert_eq!(unified_diff("a\n", "a\n", "a", "b"), "");
    assert_eq!(
        unified_diff(COMMIT_V1, COMMIT_V2, "p1 v1", "p1 v2"),
        [
            "--- p1 v1",
            "+++ p1 v2",
            "@@ -1,3 +1,3 @@",
            "-Fix the login redirect",
            "+Keep the return path through login",
            " ",
            " The callback dropped the return path.",
        ]
        .join("\n")
    );
}

#[test]
fn far_apart_changes_are_two_hunks_with_three_lines_of_context() {
    let before = (1..=20)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let after =
        before
            .replacen("line 2\n", "line two\n", 1)
            .replacen("line 19", "line nineteen", 1);
    let diff = unified_diff(&before, &after, "a", "b");
    assert_eq!(diff.lines().filter(|l| l.starts_with("@@ ")).count(), 2);
    assert!(diff.contains("@@ -1,5 +1,5 @@"), "{diff}");
    assert!(diff.contains("@@ -16,5 +16,5 @@"), "{diff}");
}

#[test]
fn insertions_into_and_deletions_from_empty_text() {
    assert_eq!(
        unified_diff("", "a\nb\n", "x", "y"),
        "--- x\n+++ y\n@@ -0,0 +1,2 @@\n+a\n+b"
    );
    assert_eq!(
        unified_diff("a\n", "", "x", "y"),
        "--- x\n+++ y\n@@ -1 +0,0 @@\n-a"
    );
}

fn edited() -> crate::app::proposal::Edit {
    crate::app::proposal::Edit {
        id: "p1".into(),
        kind: PKind::Commit,
        action: EditAction::Edited,
        from: 1,
        to: 2,
        text: COMMIT_V2.into(),
        before: COMMIT_V1.into(),
    }
}

/// The Done line letichat's spec pins, byte for byte.
#[test]
fn done_sends_letichats_edited_bytes() {
    assert_eq!(
        edit_line(&edited()),
        [
            "edited proposal p1 (commit) v1 -> v2",
            "",
            "```diff",
            "--- p1 v1",
            "+++ p1 v2",
            "@@ -1,3 +1,3 @@",
            "-Fix the login redirect",
            "+Keep the return path through login",
            " ",
            " The callback dropped the return path.",
            "```",
            "",
            "final text:",
            "```text",
            "Keep the return path through login",
            "",
            "The callback dropped the return path.",
            "```",
        ]
        .join("\n")
    );
}

#[test]
fn done_unchanged_sends_letichats_accepted_bytes() {
    let e = crate::app::proposal::Edit {
        action: EditAction::Accepted,
        to: 1,
        text: COMMIT_V1.into(),
        ..edited()
    };
    assert_eq!(edit_line(&e), "accepted proposal p1 (commit) v1 unchanged");
}

/// letichat passes `diff: ''` here; the TUI's restore of an identical text builds the same
/// empty diff, so the bytes agree.
#[test]
fn restore_sends_letichats_restored_bytes_with_a_fence_longer_than_the_text() {
    let e = crate::app::proposal::Edit {
        id: "c1".into(),
        kind: PKind::Text,
        action: EditAction::Restored { from_version: 1 },
        from: 3,
        to: 4,
        text: "run ```make```\n".into(),
        before: "run ```make```\n".into(),
    };
    assert_eq!(
        edit_line(&e),
        "restored proposal c1 (text) to v1 as v4\n\nfinal text:\n````text\nrun ```make```\n````"
    );
}

#[test]
fn typed_words_go_first_and_empty_typed_words_are_dropped() {
    let a = "accepted proposal p1 (commit) v1 unchanged".to_string();
    assert_eq!(
        fold("ship it", std::slice::from_ref(&a)),
        "ship it\n\naccepted proposal p1 (commit) v1 unchanged"
    );
    assert_eq!(fold("  ", &["a".into(), "b".into()]), "a\n\nb");
}

// --- versions: letichat's S7/S12 walk ----------------------------------------------

#[test]
fn v2_then_v3_then_restore_v1_as_v4_then_edit_into_v5() {
    let v = vec![COMMIT_V1.to_string()];
    let (v, e) = done(&v, COMMIT_V2, "p1", PKind::Commit);
    assert_eq!((e.action.clone(), e.from, e.to), (EditAction::Edited, 1, 2));
    let v3 = format!("{COMMIT_V2}Refs: #12\n");
    let (v, e) = done(&v, &v3, "p1", PKind::Commit);
    assert_eq!((e.from, e.to), (2, 3));
    assert!(edit_line(&e).contains("+Refs: #12"));
    let (v, e) = restore(&v, 1, "p1", PKind::Commit).expect("v1 restores");
    assert_eq!(
        (e.action.clone(), e.from, e.to),
        (EditAction::Restored { from_version: 1 }, 3, 4)
    );
    let line = edit_line(&e);
    assert_eq!(
        line.lines().next(),
        Some("restored proposal p1 (commit) to v1 as v4")
    );
    assert!(line.contains("-Keep the return path through login"));
    assert!(line.contains("+Fix the login redirect"));
    assert_eq!(v, vec![COMMIT_V1, COMMIT_V2, &v3, COMMIT_V1]);
    let (_, e) = done(&v, "Short subject\n", "p1", PKind::Commit);
    assert_eq!((e.from, e.to, e.before.as_str()), (4, 5, COMMIT_V1));
}

#[test]
fn done_unchanged_makes_no_version_and_restore_refuses_the_current_one() {
    let v = vec![COMMIT_V1.to_string()];
    let (next, e) = done(&v, COMMIT_V1, "p1", PKind::Commit);
    assert_eq!(next, v);
    assert_eq!(e.action, EditAction::Accepted);
    let v = vec![COMMIT_V1.to_string(), COMMIT_V2.to_string()];
    assert!(restore(&v, 2, "p1", PKind::Commit).is_none());
    assert!(restore(&v, 0, "p1", PKind::Commit).is_none());
}

/// What a Done or Restore sends reads back as the version it made, after the person's own
/// words and beside other edits in the same message.
#[test]
fn an_edit_message_reads_back_as_its_versions() {
    let e = crate::app::proposal::Edit {
        text: V2.into(),
        before: V1.into(),
        ..edited()
    };
    let r = crate::app::proposal::Edit {
        id: "c1".into(),
        kind: PKind::Text,
        action: EditAction::Restored { from_version: 1 },
        from: 3,
        to: 4,
        text: "run ```make```".into(),
        before: "x".into(),
    };
    let msg = fold(
        "also push it",
        &[
            edit_line(&e),
            "accepted proposal p9 (pr) v1 unchanged".into(),
            edit_line(&r),
        ],
    );
    let seen = versions_in(&msg);
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!((seen[0].id.as_str(), seen[0].to), ("p1", 2));
    assert_eq!(seen[0].text, V2);
    assert_eq!((seen[1].id.as_str(), seen[1].to), ("c1", 4));
    assert_eq!(seen[1].text, "run ```make```");
}

// --- the card ----------------------------------------------------------------------

#[test]
fn a_proposal_renders_as_a_card_and_never_as_its_fence() {
    let mut a = app_with(REPLY);
    let screen = plain(&a.screen(100, 30));
    let joined = screen.join("\n");
    assert!(
        screen
            .iter()
            .any(|l| l.starts_with("✎ proposal p1 · commit · v1")),
        "{joined}"
    );
    assert!(!joined.contains("```"), "no fence: {joined}");
    assert!(!joined.contains("kind="), "no info string: {joined}");
    assert!(
        !joined.contains("┌─ proposal"),
        "not a code block: {joined}"
    );
    assert!(joined.contains("│ Fix the login redirect"), "{joined}");
    assert!(joined.contains("Say if it reads right."), "{joined}");
}

#[test]
fn commit_keeps_its_lines_and_prose_wraps() {
    let long = "word ".repeat(30);
    let text = format!(
        "```proposal kind=commit id=c\n{long}\n```\n\n```proposal kind=reply id=r title=\"To Bob\"\n{long}\n```\n"
    );
    let mut a = app_with(&text);
    let screen = plain(&a.screen(60, 40));
    let joined = screen.join("\n");
    let rail = |l: &&String| l.starts_with("│ word");
    let commit = screen
        .iter()
        .skip_while(|l| !l.contains("c · commit"))
        .skip(1);
    assert_eq!(
        commit
            .take_while(|l| l.starts_with('│'))
            .filter(rail)
            .count(),
        1,
        "{joined}"
    );
    assert!(
        screen.iter().any(|l| l.contains("r · reply · v1 · To Bob")),
        "{joined}"
    );
    let reply = screen
        .iter()
        .skip_while(|l| !l.contains("r · reply"))
        .skip(1);
    assert!(
        reply
            .take_while(|l| l.starts_with('│'))
            .filter(rail)
            .count()
            >= 3,
        "{joined}"
    );
}

/// A turn still writing a proposal draws the card too, not a code block naming the info string.
#[test]
fn a_proposal_still_being_written_is_a_card() {
    let cfg = RenderConfig {
        width: 80,
        color: false,
        ..RenderConfig::default()
    };
    let blocks = rano::markdown::lex("```proposal kind=config id=k\nport = 8080\n");
    let rows: Vec<String> = blocks
        .iter()
        .flat_map(|b| crate::ui::render::prose_block_rows(b, &cfg, 200))
        .map(|l| seen(&l))
        .collect();
    assert_eq!(rows[0], "✎ proposal k · config · v1", "{rows:?}");
    assert_eq!(rows[1], "│ port = 8080");
    assert_eq!(rows[2], "│ (still writing…)");
}

/// The reflow gate: every width from a phone's to a wide desktop's draws the whole card inside
/// the pane, title first.
#[test]
fn the_card_reflows_at_every_width() {
    let text = format!(
        "```proposal kind=pr id=p7 title=\"Proposals in the TUI\"\n## Summary\n\n{}\n```\n\n```proposal kind=commit id=p8\ntui: proposal cards with versions and keys - a long subject that runs past a phone\n```\n",
        "Bring editable proposals to letibot sessions. ".repeat(6)
    );
    for w in [20, 32, 40, 60, 80, 120, 200] {
        let h = 120;
        let mut a = app_with(&text);
        let screen: Vec<String> = a.screen(w, h).iter().map(|l| seen(l)).collect();
        let joined = screen.join("\n");
        for l in &screen {
            assert!(
                width::width(l) <= w,
                "{w}: a row past the edge: {l:?}\n{joined}"
            );
        }
        let titles: Vec<&String> = screen
            .iter()
            .filter(|l| l.trim_start().starts_with("✎ "))
            .collect();
        assert_eq!(titles.len(), 2, "{w}x{h}: both cards titled\n{joined}");
        assert!(
            !joined.contains("```") && !joined.contains("kind="),
            "{w}: {joined}"
        );
    }
}

// --- the keys ----------------------------------------------------------------------

#[test]
fn enter_focuses_the_card_then_enter_accepts_it_unchanged() {
    let mut a = app_with(REPLY);
    let _ = a.screen(100, 30);
    assert_eq!(a.key(Key::Enter), None, "the first Enter only focuses");
    let joined = plain(&a.screen(100, 30)).join("\n");
    assert!(
        joined.contains("│ e edit · enter done · esc cancel"),
        "the focused card names its keys:\n{joined}"
    );
    assert_eq!(
        prompt_text(a.key(Key::Enter)),
        "accepted proposal p1 (commit) v1 unchanged"
    );
    assert!(a.proposals.focus.is_none());
}

#[test]
fn esc_cancels_and_sends_nothing() {
    let mut a = app_with(REPLY);
    let _ = a.screen(100, 30);
    a.key(Key::Enter);
    assert_eq!(a.key(Key::Esc), None);
    assert!(a.proposals.focus.is_none());
    assert!(
        a.take_actions()
            .iter()
            .all(|x| !matches!(x, Action::Prompt(_)))
    );
}

/// S7.4: words typed before Done go in the same message, first.
#[test]
fn a_click_focuses_and_done_folds_the_typed_words_in_first() {
    let mut a = app_with(REPLY);
    typed(&mut a, "also push it");
    let y = title_row(&mut a, 100, 30);
    a.key(Key::Click { x: 4, y: y as u16 });
    assert!(a.proposals.focus.is_some(), "the click focused the card");
    assert_eq!(
        prompt_text(a.key(Key::Enter)),
        "also push it\n\naccepted proposal p1 (commit) v1 unchanged"
    );
    assert!(
        a.editor.text().is_empty(),
        "the composer was spent on the message"
    );
}

fn edit_to(a: &mut App, text: &str) {
    a.key(Key::Char('e'));
    let p = a.edit_pane.as_mut().expect("e opened the editor pane");
    let b = &mut p.ed.buffers[p.ed.cur].buf;
    b.set_rows(text.split('\n').map(|l| l.chars().collect()).collect());
    b.modified = true;
}

#[test]
fn e_edits_in_the_editor_pane_and_enter_sends_the_edit() {
    let mut a = app_with(REPLY);
    let _ = a.screen(100, 30);
    a.key(Key::Enter);
    edit_to(&mut a, V2);
    let joined = plain(&a.screen(140, 30)).join("\n");
    assert!(joined.contains("p1 · commit · v1 · editing"), "{joined}");
    let sent = prompt_text(a.key(Key::Enter));
    let want = edit_line(&crate::app::proposal::Edit {
        text: V2.into(),
        before: V1.into(),
        ..edited()
    });
    assert_eq!(sent, want);
    assert!(
        a.edit_pane.is_none(),
        "the draft was the pane's only buffer"
    );
    // The card shows v2 at once, before the row comes back.
    let joined = plain(&a.screen(100, 30)).join("\n");
    assert!(joined.contains("p1 · commit · ‹ v2 of 2 ›"), "{joined}");
    assert!(
        joined.contains("│ Keep the return path through login"),
        "{joined}"
    );
}

/// S14: saving the draft in the editor pane is Done.
#[test]
fn saving_the_draft_in_the_pane_is_done() {
    let mut a = app_with(REPLY);
    let _ = a.screen(100, 30);
    a.key(Key::Enter);
    edit_to(&mut a, V2);
    let path = a
        .proposals
        .focus
        .as_ref()
        .unwrap()
        .draft
        .as_ref()
        .unwrap()
        .path
        .clone();
    std::fs::write(&path, format!("{V2}\n")).unwrap();
    let p = a.edit_pane.as_mut().unwrap();
    let cur = p.ed.cur;
    p.ed.buffers[cur].buf.modified = false;
    a.editor_tick(std::time::Instant::now());
    let sent: Vec<String> = a
        .take_actions()
        .into_iter()
        .filter_map(|x| match x {
            Action::Prompt(p) => Some(p.text),
            _ => None,
        })
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with("edited proposal p1 (commit) v1 -> v2\n\n```diff\n"));
    assert!(!path.exists(), "the draft file is gone");
}

/// Versions are the person's own messages after the fence: a head that sent nothing reads v2
/// off the transcript, steps back to v1 and restores it as v3.
#[test]
fn versions_come_from_the_transcript_and_restore_copies_one_forward() {
    let mut a = app_with(REPLY);
    let e = crate::app::proposal::Edit {
        text: V2.into(),
        before: V1.into(),
        ..edited()
    };
    shell_row(&mut a, 3, "s.1", "user", operator_row(&edit_line(&e)));
    a.clock(2_000);
    let joined = plain(&a.screen(100, 40)).join("\n");
    assert!(joined.contains("p1 · commit · ‹ v2 of 2 ›"), "{joined}");
    a.key(Key::Enter);
    a.key(Key::Left);
    let joined = plain(&a.screen(100, 40)).join("\n");
    assert!(joined.contains("‹ v1 of 2 ›"), "{joined}");
    assert!(joined.contains("│ Fix the login redirect"), "{joined}");
    assert!(joined.contains("r restore v1 as v3"), "{joined}");
    let sent = prompt_text(a.key(Key::Char('r')));
    assert!(
        sent.starts_with(
            "restored proposal p1 (commit) to v1 as v3\n\n```diff\n--- p1 v2\n+++ p1 v3\n"
        ),
        "{sent}"
    );
    assert!(
        sent.ends_with(&format!("final text:\n```text\n{V1}\n```")),
        "{sent}"
    );
}

/// Edits a peer or the session itself wrote are not the person's, and make no version.
#[test]
fn an_edit_line_that_is_not_the_operators_makes_no_version() {
    let mut a = app_with(REPLY);
    let e = crate::app::proposal::Edit {
        text: V2.into(),
        before: V1.into(),
        ..edited()
    };
    shell_row(
        &mut a,
        3,
        "s.1",
        "user",
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Agent,
            parts: vec![UserPart::Text {
                text: edit_line(&e),
            }],
        },
    );
    a.clock(2_000);
    let joined = plain(&a.screen(100, 40)).join("\n");
    assert!(joined.contains("p1 · commit · v1"), "{joined}");
}

/// The frames the pane-screenshot look is taken from: written only when asked, in colour.
#[test]
fn frames_for_the_eye() {
    let Some(dir) = std::env::var_os("LETIBOT_PROPOSAL_FRAMES") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!(
        "{REPLY}\n```proposal kind=reply id=r1 title=\"Reply to Bob\"\nThanks Bob - the redirect fix is in, and the return path now survives the login round trip. {}\n```\n",
        "I will push it after the gate is green."
    );
    for (w, h, focused) in [
        (80, 24, true),
        (120, 40, false),
        (120, 40, true),
        (200, 60, true),
    ] {
        let mut a = App::new(RenderConfig {
            width: w,
            color: true,
            ..RenderConfig::default()
        });
        a.rooms.next_poll_ms = u64::MAX;
        a.seat_host = "lab2x1".into();
        a.host_inline.set(true);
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
                text: text.clone(),
                tool_calls: Vec::new(),
                truncated: false,
            },
        );
        a.clock(1_000);
        let _ = a.screen(w, h);
        if focused && let Some((_, k)) = a.proposal_rows.iter().min_by_key(|(y, _)| *y) {
            let key = a.proposal_refs[*k].clone();
            a.focus_proposal(key);
        }
        let frame = a.screen(w, h).join("\n");
        let tag = if focused { "focused" } else { "plain" };
        std::fs::write(dir.join(format!("proposal-{w}x{h}-{tag}.ansi")), frame).unwrap();
    }
}
