//! The `decision` wait: what one read of a vetting page's document says about a row.
//!
//! No artifactd runs here. The document is the JSON the pages write, and the fake server - the one
//! the sweep is driven against - is in `harnessd`'s `harness/tests/decisions.rs`, where the whole
//! path from a GET to a woken row is tested. What is tested here is the READING: the four rules the
//! pages and this reader share, and the failure policy that turns every "could not read" into
//! "not yet".

use super::*;

use crate::builtins::todo::decisions::{
    Artifactd, Read, Status, Verdicts, Want, split_base, status,
};

/// `ui-vetting`'s document, from the page's own shape: a wrapper, a `decisions` map, an order.
fn vetting(pairs: &[(&str, &str, &str)]) -> Verdicts {
    let mut map = serde_json::Map::new();
    let mut order: Vec<String> = Vec::new();
    for (key, verdict, at) in pairs {
        let mut e = serde_json::Map::new();
        if !verdict.is_empty() {
            e.insert("verdict".into(), (*verdict).into());
        }
        e.insert("at".into(), (*at).into());
        map.insert((*key).to_string(), e.into());
        order.push((*key).into());
    }
    Verdicts::from_value(&serde_json::json!({
        "schema": "ui-vetting/1",
        "decisions": map,
        "order": order,
    }))
}

/// `letichat-click-through-12-30`'s document: the same map, a different vocabulary, and the whole
/// page named as one group.
fn clickthrough(pairs: &[(&str, &str, &str)]) -> Verdicts {
    let mut map = serde_json::Map::new();
    let mut order: Vec<String> = Vec::new();
    for (key, verdict, at) in pairs {
        map.insert(
            (*key).to_string(),
            serde_json::json!({"verdict": verdict, "words": "", "at": at}),
        );
        order.push((*key).into());
    }
    Verdicts::from_value(&serde_json::json!({
        "schema": "clickthrough-1230/1",
        "group": "clickthrough-12-30",
        "decisions": map,
        "order": order,
    }))
}

/// One key, decided: the wait clears and carries the verdict and the operator's words.
#[test]
fn one_key_clears_when_the_page_holds_a_verdict_and_carries_its_words() {
    let doc = {
        let mut m = serde_json::Map::new();
        m.insert(
            "v5-timestamp".into(),
            serde_json::json!({
                "verdict": "approved",
                "words": "ship it, but the font is small",
                "at": "2027-01-03T12:00:00Z",
            }),
        );
        Verdicts::from_value(&serde_json::json!({"decisions": m}))
    };
    let want = Want::Key("v5-timestamp".into());
    let Status::Decided(lines) = status(&want, &doc) else {
        panic!("a key with a verdict is decided");
    };
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].verdict, "approved");
    assert_eq!(lines[0].words, "ship it, but the font is small");
    let line = lines[0].line();
    assert!(line.contains("v5-timestamp"), "{line}");
    assert!(line.contains("approved"), "{line}");
    assert!(line.contains("ship it"), "{line}");
}

/// Nothing on the page yet is NOT a decision: an empty document keeps the row waiting.
#[test]
fn an_empty_document_keeps_the_row_waiting() {
    let doc = Verdicts::from_value(&serde_json::json!({"schema": "ui-vetting/1"}));
    let Status::Pending(line) = status(&Want::Key("v5-timestamp".into()), &doc) else {
        panic!("an empty document decides nothing");
    };
    assert!(line.contains("0 of 1 decided"), "{line}");
}

/// A key the page does not list stays a wait. The operator has not decided it, and a row that
/// read that as a decision would start on an absence.
#[test]
fn a_key_the_page_does_not_list_stays_pending() {
    let doc = vetting(&[("other-change", "approved", "2027-01-03T12:00:00Z")]);
    let Status::Pending(line) = status(&Want::Key("v5-timestamp".into()), &doc) else {
        panic!("a key nobody listed is not decided");
    };
    assert!(line.contains("still waiting"), "{line}");
}

/// `Save words` writes a note beside a key and decides nothing. The note is shown, the wait holds.
#[test]
fn words_without_a_verdict_are_not_a_decision() {
    let mut m = serde_json::Map::new();
    m.insert(
        "v5-timestamp".into(),
        serde_json::json!({"words": "look at the header again", "at": "2027-01-03T12:00:00Z"}),
    );
    let doc = Verdicts::from_value(&serde_json::json!({"decisions": m}));
    let Status::Pending(line) = status(&Want::Key("v5-timestamp".into()), &doc) else {
        panic!("words are not a verdict");
    };
    assert!(
        line.contains("note saved") && line.contains("header again"),
        "the note is worth reading while waiting: {line}"
    );
}

/// A set of keys clears only when EVERY one holds a verdict, and a refusal is said on the row as
/// soon as it lands rather than held until the last approval.
#[test]
fn a_set_of_keys_clears_when_every_one_is_decided_and_a_refusal_shows_early() {
    let doc = vetting(&[
        ("c/a", "approved", "2027-01-03T12:00:00Z"),
        ("c/b", "rejected", "2027-01-03T12:01:00Z"),
    ]);
    let want = Want::Keys(vec!["c/a".into(), "c/b".into(), "c/c".into()]);
    let Status::Pending(line) = status(&want, &doc) else {
        panic!("one of three keys has no verdict");
    };
    assert!(line.contains("2 of 3 decided"), "{line}");
    assert!(line.contains("c/b"), "the refused screen is named: {line}");
    assert!(line.contains("rejected"), "{line}");
    assert!(line.contains("1/1 still waiting"), "{line}");

    // The last click lands, and the wait clears with all three verdicts on it.
    let doc = vetting(&[
        ("c/a", "approved", "2027-01-03T12:00:00Z"),
        ("c/b", "rejected", "2027-01-03T12:01:00Z"),
        ("c/c", "changes", "2027-01-03T12:02:00Z"),
    ]);
    let Status::Decided(lines) = status(&want, &doc) else {
        panic!("every key now holds a verdict");
    };
    assert_eq!(lines.len(), 3);
    // Oldest click first: the note reads as the sequence of them.
    assert_eq!(lines[0].key, "c/a");
    assert_eq!(lines[2].key, "c/c");
    assert!(lines.iter().any(|v| v.refused()), "the refusal travels");
}

/// A group is its members, and it clears when all of them are decided.
#[test]
fn a_group_clears_when_every_member_is_decided() {
    let doc = Verdicts::from_value(&serde_json::json!({
        "schema": "ui-vetting/1",
        "groups": {"tui-md-preview": ["tui-md-preview/one", "tui-md-preview/two"]},
        "decisions": {
            "tui-md-preview/one": {"verdict": "approved", "at": "2027-01-03T12:00:00Z"},
        },
    }));
    let want = Want::Group("tui-md-preview".into());
    let Status::Pending(line) = status(&want, &doc) else {
        panic!("half the group is undecided");
    };
    assert!(line.contains("1 of 2 decided"), "{line}");

    let doc = Verdicts::from_value(&serde_json::json!({
        "schema": "ui-vetting/1",
        "groups": {"tui-md-preview": ["tui-md-preview/one", "tui-md-preview/two"]},
        "decisions": {
            "tui-md-preview/one": {"verdict": "approved", "at": "2027-01-03T12:00:00Z"},
            "tui-md-preview/two": {"verdict": "approved", "at": "2027-01-03T12:05:00Z"},
        },
    }));
    let Status::Decided(lines) = status(&want, &doc) else {
        panic!("every member is decided");
    };
    assert_eq!(lines.len(), 2);
}

/// A group the document does not list has NO members, and no members is nobody having decided
/// anything - never the vacuous truth that would clear the row at once.
#[test]
fn a_group_with_no_members_is_not_decided() {
    let doc = vetting(&[("elsewhere", "approved", "2027-01-03T12:00:00Z")]);
    let Status::Pending(line) = status(&Want::Group("nothing-here".into()), &doc) else {
        panic!("a group with no members must not read as decided");
    };
    assert!(line.contains("no members"), "{line}");
}

/// One click on a group's own key covers every screen of it: the newest `at` wins, and the group's
/// key is in the chain.
#[test]
fn one_click_on_the_group_key_covers_every_member() {
    let doc = Verdicts::from_value(&serde_json::json!({
        "schema": "ui-vetting/1",
        "groups": {"rc-34j": ["rc-34j/a", "rc-34j/b"]},
        "decisions": {
            "group:rc-34j": {"verdict": "approved", "at": "2027-01-03T12:00:00Z"},
        },
    }));
    let Status::Decided(lines) = status(&Want::Group("rc-34j".into()), &doc) else {
        panic!("the group's own verdict covers its members");
    };
    assert_eq!(lines.len(), 2, "each member carries the group's verdict");
    assert!(lines.iter().all(|v| v.verdict == "approved"));
    // The line names the MEMBER, which is what the reader of the note has to recognise.
    assert!(lines.iter().any(|v| v.key == "rc-34j/a"));
}

/// The newest `at` wins: a change approved, then one of its screens refused afterwards.
#[test]
fn the_newest_stamp_wins_and_a_later_screen_click_overrides_its_change() {
    let doc = vetting(&[
        ("c/x", "approved", "2027-01-03T12:00:00Z"),
        ("c", "rejected", "2027-01-03T12:10:00Z"),
    ]);
    // The screen inherits the change's refusal, because it is newer than the screen's own yes.
    let Status::Decided(lines) = status(&Want::Key("c/x".into()), &doc) else {
        panic!("the newer change-level verdict decides the screen");
    };
    assert_eq!(lines[0].verdict, "rejected");
    assert_eq!(lines[0].key, "c/x", "the row names the key it waited on");

    // And the screen's OWN later click overrides the change again.
    let doc = vetting(&[
        ("c", "rejected", "2027-01-03T12:10:00Z"),
        ("c/x", "approved", "2027-01-03T12:20:00Z"),
    ]);
    let Status::Decided(lines) = status(&Want::Key("c/x".into()), &doc) else {
        panic!("the screen's own newer click wins");
    };
    assert_eq!(lines[0].verdict, "approved");
}

/// Equal stamps go to the more specific key: a click on the screen written at the same instant as
/// the change's is the screen's word.
#[test]
fn an_equal_stamp_goes_to_the_more_specific_key() {
    let doc = vetting(&[
        ("c", "approved", "2027-01-03T12:00:00Z"),
        ("c/x", "rejected", "2027-01-03T12:00:00Z"),
    ]);
    let Status::Decided(lines) = status(&Want::Key("c/x".into()), &doc) else {
        panic!("the screen's own entry decides it");
    };
    assert_eq!(lines[0].verdict, "rejected");
}

/// A change whose screens were each vetted is vetted itself, even with no entry of its own - the
/// rule the page keeps, and the one a seat waiting on the CHANGE needs.
#[test]
fn a_change_whose_every_screen_was_vetted_is_vetted() {
    let doc = Verdicts::from_value(&serde_json::json!({
        "schema": "ui-vetting/1",
        "groups": {"c": ["c/a", "c/b"]},
        "decisions": {
            "c/a": {"verdict": "approved", "at": "2027-01-03T12:00:00Z"},
            "c/b": {"verdict": "approved", "at": "2027-01-03T12:01:00Z"},
        },
    }));
    let Status::Decided(lines) = status(&Want::Key("c".into()), &doc) else {
        panic!("every screen of the change was vetted");
    };
    assert_eq!(lines[0].key, "c");
    assert_eq!(lines[0].verdict, "approved");

    // One screen refused: the change is still decided, and the refusal is in its words.
    let doc = Verdicts::from_value(&serde_json::json!({
        "schema": "ui-vetting/1",
        "groups": {"c": ["c/a", "c/b"]},
        "decisions": {
            "c/a": {"verdict": "approved", "at": "2027-01-03T12:00:00Z"},
            "c/b": {"verdict": "rejected", "words": "the header is wrong", "at": "2027-01-03T12:05:00Z"},
        },
    }));
    let Status::Decided(lines) = status(&Want::Key("c".into()), &doc) else {
        panic!("a refused screen is still a decision");
    };
    assert!(
        lines[0].refused(),
        "the change reads as refused: {:?}",
        lines[0]
    );
    assert!(lines[0].words.contains("header"), "{:?}", lines[0].words);
}

/// The second page, with its own vocabulary and no prefix on its keys: the same reader, the same
/// rules. `fix` is that page's refusal and `leave` its acceptance.
#[test]
fn the_click_through_pages_shape_reads_with_its_own_verdict_words() {
    let doc = clickthrough(&[
        ("V1", "fix", "2026-12-30T15:00:00Z"),
        ("V2", "keep-a", "2026-12-30T15:01:00Z"),
    ]);
    let Status::Pending(line) = status(
        &Want::Keys(vec!["V1".into(), "V2".into(), "V3".into()]),
        &doc,
    ) else {
        panic!("V3 has no verdict");
    };
    assert!(line.contains("2 of 3 decided"), "{line}");
    // The refusal is FIRST: the word that says "change it" is the one the seat must see.
    assert!(
        line.find("V1").expect("V1 is named") < line.find("V2").expect("V2 is named"),
        "a `fix` is named before an accepted one: {line}"
    );

    let doc = clickthrough(&[
        ("V1", "fix", "2026-12-30T15:00:00Z"),
        ("V2", "keep-a", "2026-12-30T15:01:00Z"),
        ("V3", "leave", "2026-12-30T15:02:00Z"),
    ]);
    let Status::Decided(lines) = status(
        &Want::Keys(vec!["V1".into(), "V2".into(), "V3".into()]),
        &doc,
    ) else {
        panic!("all three are decided");
    };
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0].verdict, "fix");
}

/// A page that says it IS one group: `group: "clickthrough-12-30"` makes its order the membership,
/// prefix or no prefix, so a seat can wait on the whole pass by name.
#[test]
fn a_page_that_names_its_own_group_is_its_membership() {
    let doc = clickthrough(&[("V1", "leave", "2026-12-30T15:00:00Z")]);
    let Status::Pending(line) = status(&Want::Group("clickthrough-12-30".into()), &doc) else {
        panic!("V2 is undecided");
    };
    assert!(line.contains("1 of 2 decided"), "{line}");
    let doc = clickthrough(&[
        ("V1", "leave", "2026-12-30T15:00:00Z"),
        ("V2", "no", "2026-12-30T15:01:00Z"),
    ]);
    let Status::Decided(lines) = status(&Want::Group("clickthrough-12-30".into()), &doc) else {
        panic!("every finding of the page is decided");
    };
    assert_eq!(lines.len(), 2);
    assert!(lines.iter().any(|v| v.verdict == "no" && v.refused()));
}

/// The row's own words for what it waits on, which the TUI and the note both say.
#[test]
fn a_wait_says_what_it_waits_on() {
    assert_eq!(
        Want::Key("v5-timestamp".into()).label("ui-vetting", "decisions"),
        "ui-vetting/v5-timestamp"
    );
    assert_eq!(
        Want::Group("tui-md-preview".into()).label("ui-vetting", "decisions"),
        "ui-vetting/group:tui-md-preview"
    );
    assert_eq!(
        Want::Keys(vec!["a".into(), "b".into()]).label("ui-vetting", "decisions"),
        "ui-vetting/… 2 keys (a, b)"
    );
    // A document that is not the default is named, because two pages on one artifact differ by it.
    assert_eq!(
        Want::Key("k".into()).label("ui-vetting", "notes"),
        "ui-vetting/k in notes"
    );
}

/// What an edge names decides what the sweep reads. An edge with nothing in it names nothing and
/// is not a wait that can ever be met by a read.
#[test]
fn an_edge_names_its_artifact_document_and_want() {
    let need = TodoNeed::Decision {
        artifact: "ui-vetting".into(),
        doc: String::new(),
        key: "v5".into(),
        keys: vec![],
        group: String::new(),
        progress: None,
    };
    let (artifact, doc, want) = Want::from_need(&need).expect("the edge names a key");
    assert_eq!(artifact, "ui-vetting");
    assert_eq!(doc, "decisions", "the default document");
    assert_eq!(want, Want::Key("v5".into()));

    let need = TodoNeed::Decision {
        artifact: "letichat-click-through-12-30".into(),
        doc: String::new(),
        key: String::new(),
        keys: vec![],
        group: "clickthrough-12-30".into(),
        progress: None,
    };
    let (_, _, want) = Want::from_need(&need).expect("the edge names a group");
    assert_eq!(want, Want::Group("clickthrough-12-30".into()));

    let empty = TodoNeed::Decision {
        artifact: "ui-vetting".into(),
        doc: String::new(),
        key: String::new(),
        keys: vec![],
        group: String::new(),
        progress: None,
    };
    assert!(
        Want::from_need(&empty).is_none(),
        "an edge that wants nothing is not a wait the reader can settle"
    );
}

// -- where to read ----------------------------------------------------------------

fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let owned: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |k: &str| {
        owned
            .iter()
            .find(|(name, _)| name == k)
            .map(|(_, v)| v.clone())
    }
}

/// The server comes from the environment the CLI already uses, and a URL there wins over the file.
#[test]
fn the_server_comes_from_the_environment_the_cli_already_uses() {
    let a = Artifactd::from_lookup(lookup(&[(
        "ARTIFACTD_URL",
        "http://192.168.1.163:8788/artifacts/",
    )]))
    .expect("a URL is a server");
    assert_eq!(a.words(), "http://192.168.1.163:8788/artifacts");
    let b = Artifactd::from_lookup(lookup(&[("LETIBOT_ARTIFACTD_URL", "http://10.0.0.5:8788")]))
        .expect("letibot's own override");
    assert_eq!(b.words(), "http://10.0.0.5:8788");
}

/// With no server anywhere the reader says so, and that sentence is what the row shows while the
/// wait holds - it is never read as a decision.
#[test]
fn no_server_is_said_and_is_not_a_decision() {
    let e = Artifactd::from_lookup(lookup(&[])).expect_err("nothing names a server");
    assert!(e.contains("artifactd"), "{e}");
    // A HOME with no config is the same answer as no HOME at all.
    let e = Artifactd::from_lookup(lookup(&[("HOME", "/nonexistent-home-for-this-test")]))
        .expect_err("no config file is no server");
    assert!(e.contains("public_url"), "{e}");
}

/// An https server is not readable by the tree's one blocking client, and the reason says what to
/// point at instead rather than leaving the row waiting on a mystery.
#[test]
fn an_https_server_is_refused_with_the_address_to_use_instead() {
    let e = Artifactd::from_lookup(lookup(&[(
        "LETIBOT_ARTIFACTD_URL",
        "https://chat.h.khaprov.com/artifacts",
    )]))
    .expect_err("plain HTTP only");
    assert!(e.contains("https"), "{e}");
    assert!(e.contains("LAN"), "{e}");
}

/// The token is read for the request and never said: what a log, a notice or a row may carry is
/// the address, and the address alone.
#[test]
fn the_token_is_never_in_the_words_a_row_or_a_log_may_carry() {
    let cfg_dir = std::env::temp_dir().join(format!("artifactd-cfg-{}", std::process::id()));
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let file = cfg_dir.join("config.json");
    std::fs::write(
        &file,
        r#"{"public_url":"http://192.168.1.163:8788/artifacts","token":"s3cr3t-publish","read_token":"read-me"}"#,
    )
    .unwrap();
    let a = Artifactd::from_lookup(lookup(&[(
        "ARTIFACTD_CONFIG",
        file.to_string_lossy().as_ref(),
    )]))
    .expect("the config names the server");
    assert_eq!(a.words(), "http://192.168.1.163:8788/artifacts");
    assert!(
        !a.words().contains("s3cr3t") && !a.words().contains("read-me"),
        "no token in what a row may say: {}",
        a.words()
    );
    // And the failure path says the address, never the token it was refused with.
    let why = Read::Unreachable(format!("artifactd at {} did not answer", a.words())).complaint();
    assert!(
        why.contains("192.168.1.163:8788"),
        "a row that cannot read says where: {why}"
    );
    assert!(!why.contains("s3cr3t") && !why.contains("read-me"), "{why}");
    let _ = std::fs::remove_file(file);
    let _ = std::fs::remove_dir(&cfg_dir);
}

/// The mount path is carried: artifactd behind a proxy answers under `/artifacts`, and a read that
/// dropped the prefix would ask the proxy for a path it does not have.
#[test]
fn the_mount_path_is_carried_into_the_request_path() {
    assert_eq!(
        split_base("http://192.168.1.163:8788/artifacts"),
        Some(("192.168.1.163".into(), 8788, "/artifacts".into()))
    );
    assert_eq!(
        split_base("http://127.0.0.1:8788"),
        Some(("127.0.0.1".into(), 8788, String::new()))
    );
    assert_eq!(split_base("https://x.example"), None);
    assert_eq!(split_base(""), None);
}

/// The first real use outside a vetting page: the cci-look plan's `answers` document - five
/// questions, each `{choice, words, at}`. Letibot is not told the word `choice`; the document says
/// which of its own fields answer a question.
fn question_page(answers: serde_json::Value, declared: serde_json::Value) -> Verdicts {
    Verdicts::from_value(&serde_json::json!({
        "schema": "cci-look-pages/1",
        "answered_when": declared,
        "answers": answers,
        "order": ["order", "grouping", "links", "foldable", "theme"],
    }))
}

/// A picked option answers, and so does prose - because the page declared `["choice", "words"]`.
/// The set of five waits for all five and says where it stands while it waits.
#[test]
fn a_question_page_declares_which_of_its_fields_answer_it() {
    let doc = question_page(
        serde_json::json!({
            "order": {"choice": "two per row", "words": "", "at": "2027-01-04T09:00:00Z"},
            "foldable": {"choice": "", "words": "only where a page is long",
                          "at": "2027-01-04T09:01:00Z"},
        }),
        serde_json::json!(["choice", "words"]),
    );
    let Status::Decided(lines) = status(&Want::Key("order".into()), &doc) else {
        panic!("a `choice` the page names answers its key");
    };
    assert_eq!(lines[0].verdict, "two per row");
    let Status::Decided(lines) = status(&Want::Key("foldable".into()), &doc) else {
        panic!("`words` answers a key of a page that declared it");
    };
    assert_eq!(lines[0].verdict, "only where a page is long");
    assert!(
        matches!(status(&Want::Key("links".into()), &doc), Status::Pending(_)),
        "a question the page has not touched is still open"
    );

    let want = Want::Keys(
        ["order", "grouping", "links", "foldable", "theme"]
            .iter()
            .map(|k| k.to_string())
            .collect(),
    );
    let Status::Pending(line) = status(&want, &doc) else {
        panic!("three questions are open");
    };
    assert!(line.contains("2 of 5 decided"), "{line}");
    assert!(line.contains("3/5 still waiting"), "{line}");
}

/// Under no declaration the answer is a verdict-shaped field: `choice` still answers, because it is
/// in letibot's own list, and prose does not - the vetting page's rule, unchanged, and the reason a
/// page that means prose to answer says so.
#[test]
fn with_nothing_declared_a_choice_answers_and_prose_does_not() {
    let doc = Verdicts::from_value(&serde_json::json!({
        "schema": "cci-look-pages/1",
        "answers": {
            "foldable": {"choice": "", "words": "only where a page is long",
                          "at": "2027-01-04T09:01:00Z"},
            "theme": {"choice": "dark", "words": "", "at": "2027-01-04T09:02:00Z"},
        },
    }));
    assert!(
        matches!(status(&Want::Key("theme".into()), &doc), Status::Decided(_)),
        "a choice answers without being declared"
    );
    let Status::Pending(line) = status(&Want::Key("foldable".into()), &doc) else {
        panic!("words alone are a note until the page says otherwise");
    };
    assert!(
        line.contains("note saved: only where a page is long"),
        "and the note is read out while the key waits: {line}"
    );
}

/// A declaration narrows as well as widens: a page that says `verdict` is not answered by a
/// `choice`, whatever letibot's own fallback list would have read.
#[test]
fn a_declaration_of_verdict_narrows_what_answers_a_key() {
    let doc = Verdicts::from_value(&serde_json::json!({
        "answered_when": "verdict",
        "answers": {"theme": {"choice": "dark", "words": "", "at": "2027-01-04T09:02:00Z"}},
    }));
    assert!(
        matches!(status(&Want::Key("theme".into()), &doc), Status::Pending(_)),
        "the page's rule is the rule, not the fallback"
    );
}

/// `"any"`: a page that keeps its answers in a field nobody has heard of still answers. A stamp is
/// not an answer - the entry that says only WHEN was written decided nothing.
#[test]
fn any_answers_from_whatever_field_the_entry_holds() {
    let doc = Verdicts::from_value(&serde_json::json!({
        "answered_when": "any",
        "answers": {"links": {"pick": "two per row", "at": "2027-01-04T09:03:00Z"}},
    }));
    let Status::Decided(lines) = status(&Want::Key("links".into()), &doc) else {
        panic!("`any` reads the entry's own word");
    };
    assert_eq!(lines[0].verdict, "two per row");
    let stamped = Verdicts::from_value(&serde_json::json!({
        "answered_when": "any",
        "answers": {"links": {"at": "2027-01-04T09:03:00Z"}},
    }));
    assert!(
        matches!(
            status(&Want::Key("links".into()), &stamped),
            Status::Pending(_)
        ),
        "a write with no word in it is not an answer"
    );
}

/// A page that keeps no `answers` or `decisions` wrapper is read as one flat answer map - and the
/// document's own keys (`schema`, `order`, `answered_when`, the group it names) are never read as
/// somebody's answer to a question of the same name.
#[test]
fn a_flat_answer_map_skips_the_keys_that_belong_to_the_page() {
    let doc = Verdicts::from_value(&serde_json::json!({
        "answered_when": ["choice"],
        "foldable": {"choice": "per page", "words": "", "at": "2027-01-04T09:04:00Z"},
        "theme": {"choice": "", "words": "", "at": "2027-01-04T09:05:00Z"},
    }));
    assert!(
        matches!(
            status(&Want::Key("foldable".into()), &doc),
            Status::Decided(_)
        ),
        "the document itself is the answer map"
    );
    assert!(matches!(
        status(&Want::Key("answered_when".into()), &doc),
        Status::Pending(_)
    ));
    // A page that carries the shaped keys is not a flat map: nothing is invented for it.
    let shaped = Verdicts::from_value(&serde_json::json!({
        "schema": "cci-look-pages/1",
        "foldable": {"choice": "per page", "words": "", "at": "2027-01-04T09:04:00Z"},
    }));
    assert!(
        matches!(
            status(&Want::Key("foldable".into()), &shaped),
            Status::Pending(_)
        ),
        "a schema document keeps its answers under a wrapper, or has none"
    );
}
