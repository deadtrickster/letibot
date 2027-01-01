use super::*;
use crate::ledger::{TokenLedger, hash_tokens};
use letibot_transcript::blob::{AltBy, BlobState};
use letibot_transcript::{
    Backgrounding, CallOrigin, OfferKind, ReasoningField, SegmentEdge, SystemOrigin, ToolOutcome,
};

fn store() -> Store {
    Store::open_in_memory().unwrap()
}

fn prefix() -> StablePrefixRecord {
    let tokens = vec![1u32, 2, 3, 4];
    StablePrefixRecord {
        dialect_sha: "aa".repeat(32),
        system: "you are a harness".into(),
        tools_json: vec![r#"{"name":"read"}"#.into()],
        h_init: hash_tokens(&tokens),
        tokens,
        vocab_source: "/models/x.gguf".into(),
        effort: None,
    }
}

/// The two light lookups answer from the `session` row alone, and they keep the three cases the
/// merge queue's parent walk depends on apart: a child names its parent, a root names none
/// (`Some(None)`), and an id this store does not hold is `None`.
#[test]
fn the_light_lookups_read_one_row_and_keep_root_and_unknown_apart() {
    let s = Store::open_in_memory().unwrap();
    let (_, _) = seeded(&s);
    s.put_session(&SessionRecord {
        id: "sess-child".into(),
        title: None,
        model_id: "qwen".into(),
        dialect_sha: "d".into(),
        workspace_root: "/w/child".into(),
        owner: "deadtrickster".into(),
        role: Some("coder".into()),
        approvers: vec![],
        parent_session_id: Some("sess-1".into()),
    })
    .unwrap();

    assert_eq!(
        s.session_parent("sess-child").unwrap(),
        Some(Some("sess-1".into()))
    );
    assert_eq!(
        s.session_parent("sess-1").unwrap(),
        Some(None),
        "a root names no parent"
    );
    assert_eq!(
        s.session_parent("nobody").unwrap(),
        None,
        "an unknown id is not a root"
    );

    assert_eq!(
        s.session_workspace("sess-child").unwrap().as_deref(),
        Some("/w/child")
    );
    assert_eq!(s.session_workspace("nobody").unwrap(), None);
}

/// The keyed lookup is the listing's row, field for field. The two are calls into one
/// query, and this keeps them the same row.
#[test]
fn the_keyed_session_is_the_same_row_the_listing_returns() {
    let s = Store::open_in_memory().unwrap();
    let (_, _) = seeded(&s);
    let keyed = s.session("sess-1").unwrap().expect("held");
    let listed = s
        .list_sessions()
        .unwrap()
        .into_iter()
        .find(|x| x.id == "sess-1")
        .expect("listed");
    assert_eq!(keyed, listed);
    assert!(s.session("nobody").unwrap().is_none());
}

fn seeded(s: &Store) -> (String, String) {
    let p = prefix();
    let prefix_id = s.put_stable_prefix(&p).unwrap();
    s.put_session(&SessionRecord {
        id: "sess-1".into(),
        title: Some("t".into()),
        model_id: "qwen".into(),
        dialect_sha: p.dialect_sha.clone(),
        workspace_root: "/w".into(),
        owner: "deadtrickster".into(),
        role: None,
        approvers: vec!["deadtrickster".into()],
        parent_session_id: None,
    })
    .unwrap();
    s.put_transcript("tr-1", "sess-1", &prefix_id).unwrap();
    ("tr-1".into(), prefix_id)
}

/// A session of nothing but the operator's offers is one the model was never sent, so a delete
/// removes it whole; a session holding one model row is still refused, because that history is
/// what the append-only log keeps.
#[test]
fn an_offer_only_session_can_be_deleted_and_a_said_one_cannot() {
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let offer = TranscriptItem::Offer {
        kind: letibot_transcript::OfferKind::Skill,
        title: "a skill".into(),
        body: "what it would say".into(),
    };
    let toks = vec![7u32];
    let row = ledger.append("it-offer", &toks).unwrap().clone();
    s.append_item(&tr, 0, &offer, &row, &toks).unwrap();
    s.delete_empty_session("sess-1")
        .expect("an offer is the operator's, not history the log keeps");
    assert!(
        s.session("sess-1").unwrap().is_none(),
        "the session is gone"
    );
    s.load_transcript(&tr)
        .expect_err("its transcript went with it, so no row points at nothing");

    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let said = TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![letibot_transcript::UserPart::Text {
            text: "hello".into(),
        }],
    };
    let toks = vec![9u32];
    let row = ledger.append("it-said", &toks).unwrap().clone();
    s.append_item(&tr, 0, &said, &row, &toks).unwrap();
    let why = s.delete_empty_session("sess-1").unwrap_err().to_string();
    assert!(why.contains("the model was sent"), "{why}");
}

/// A listed session carries its current transcript's last row - what the subagents
/// pane reads to say how a child it did not watch ended.
#[test]
fn a_listed_session_carries_its_last_row() {
    let s = store();
    let (tr, _) = seeded(&s);
    assert_eq!(
        s.list_sessions().unwrap()[0].last_item,
        None,
        "no rows, no last row"
    );
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let answer = TranscriptItem::Assistant {
        text: "the answer".into(),
        tool_calls: vec![],
        truncated: false,
    };
    let items = [
        TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![letibot_transcript::UserPart::Text {
                text: "the question".into(),
            }],
        },
        answer.clone(),
    ];
    for (seq, item) in items.iter().enumerate() {
        let toks = vec![10 + seq as u32];
        let row = ledger.append(&format!("it-{seq}"), &toks).unwrap().clone();
        s.append_item(&tr, seq as u32, item, &row, &toks).unwrap();
    }
    assert_eq!(s.list_sessions().unwrap()[0].last_item, Some(answer));
}

/// A split set's keyed session carries the history its project file holds: the resume reads
/// `items` and `transcript_id` off it, and empty columns there open the session a second time.
#[test]
fn a_split_sets_session_carries_its_project_files_history() {
    let dir = letibot_testenv::TempDir::new("store-split-history");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let s = Store::open_set(&dir, "42ce9f1aae08").expect("a set's handle");
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let answer = TranscriptItem::Assistant {
        text: "the answer".into(),
        tool_calls: vec![],
        truncated: false,
    };
    let row = ledger.append("it-0", &[10]).unwrap().clone();
    s.append_item(&tr, 0, &answer, &row, &[10]).unwrap();

    let keyed = s.session("sess-1").unwrap().expect("held");
    assert_eq!(keyed.items, 1, "the row in the project file is counted");
    assert_eq!(keyed.transcript_id.as_deref(), Some(tr.as_str()));
    assert_eq!(keyed.last_item, Some(answer));
    assert_eq!(
        s.list_sessions().unwrap()[0],
        keyed,
        "the listing is the same row"
    );
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Write one named session with `rows` rows through a set's handle, so the index records the
/// handle's key for it and the rows land in that key's project file.
fn seeded_in(s: &Store, id: &str, rows: u32) {
    let p = prefix();
    let prefix_id = s.put_stable_prefix(&p).unwrap();
    s.put_session(&SessionRecord {
        id: id.into(),
        title: Some(id.into()),
        model_id: "qwen".into(),
        dialect_sha: p.dialect_sha.clone(),
        workspace_root: format!("/w/{id}"),
        owner: "deadtrickster".into(),
        role: None,
        approvers: vec![],
        parent_session_id: None,
    })
    .unwrap();
    let tr = format!("{id}#t0");
    s.put_transcript(&tr, id, &prefix_id).unwrap();
    let mut ledger = TokenLedger::new(&tr, &p.tokens).unwrap();
    for seq in 0..rows {
        let item = TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![letibot_transcript::UserPart::Text {
                text: format!("row {seq} of {id}"),
            }],
        };
        let toks = vec![10 + seq];
        let row = ledger
            .append(&format!("{tr}.{seq}"), &toks)
            .unwrap()
            .clone();
        s.append_item(&tr, seq, &item, &row, &toks).unwrap();
    }
}

/// A data directory holds one project file per folder, and a listing over the DIRECTORY is what
/// `letibot session list` and `letibot --continue` both read. Each row's history has to come from
/// the file its own index row names - not from the one file the listing's handle happens to have
/// open, which is another project's and answers zero rows for every session but its own.
#[test]
fn a_split_listing_reads_every_sessions_history_from_its_own_project_file() {
    let dir = letibot_testenv::TempDir::new("store-split-listing");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (a, b) = (
        crate::migrate_split::project_key("/w/s-a"),
        crate::migrate_split::project_key("/w/s-b"),
    );
    {
        // Two daemons' worth of store: each opens its own key and writes its own session.
        let mine = Store::open_set(&dir, &a).expect("a set's handle");
        seeded_in(&mine, "s-a", 3);
        seeded_in(&mine, "s-a-empty", 0);
        let other = Store::open_set(&dir, &b).expect("the other project's handle");
        seeded_in(&other, "s-b", 5);
    }

    // Opened the way a command line opens a data directory: one key, and every project's rows.
    let from_a = Store::open_set(&dir, &a).expect("a set's handle");
    let listed = from_a.list_sessions().expect("the listing");
    let row = |id: &str| {
        listed
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("{id} is in the listing: {listed:?}"))
    };
    assert_eq!(row("s-a").items, 3, "this handle's own project file");
    assert_eq!(
        row("s-b").items,
        5,
        "another project's history is in the listing's own count"
    );
    assert_eq!(
        row("s-a-empty").items,
        0,
        "a session nobody said anything in"
    );
    assert_eq!(
        row("s-b").transcript_id.as_deref(),
        Some("s-b#t0"),
        "the current transcript comes from the same file as the count"
    );
    assert!(
        row("s-b").last_activity_ms > row("s-a-empty").last_activity_ms,
        "a session with rows is newer than one that never had any"
    );
    // The same query keyed to one session: `Store::session` is the listing's SQL, so it had the
    // same hole when the session belonged to another project.
    let keyed = from_a.session("s-b").expect("held").expect("there");
    assert_eq!(keyed.items, 5, "the keyed lookup reads the same file");
    // And from the other side, so this is a property of the LISTING and not of which handle opened
    // first: b's handle sees a's rows too.
    let from_b = Store::open_set(&dir, &b).expect("the other project's handle");
    assert_eq!(
        from_b.session("s-a").expect("held").expect("there").items,
        3
    );
    drop((from_a, from_b));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A project file that is gone is not a listing that fails: the index's empty columns are what a
/// session whose history was renamed away answers, and the row is still there.
#[test]
fn a_split_listing_answers_when_a_project_file_is_gone() {
    let dir = letibot_testenv::TempDir::new("store-split-gone");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (a, b) = (
        crate::migrate_split::project_key("/w/s-a"),
        crate::migrate_split::project_key("/w/s-b"),
    );
    {
        let mine = Store::open_set(&dir, &a).expect("a set's handle");
        seeded_in(&mine, "s-a", 2);
        let other = Store::open_set(&dir, &b).expect("the other project's handle");
        seeded_in(&other, "s-b", 4);
    }
    let gone = dir.join("projects").join(format!("{b}.db"));
    std::fs::rename(&gone, gone.with_extension("db.away")).expect("renamed away");

    let listed = Store::open_set(&dir, &a).expect("a set's handle");
    let rows = listed.list_sessions().expect("the listing answers anyway");
    let by = |id: &str| rows.iter().find(|s| s.id == id).expect("held").items;
    assert_eq!(by("s-a"), 2, "the file that is there is still read");
    assert_eq!(by("s-b"), 0, "the one that is gone keeps the index's count");
    drop(listed);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A project file that is not a database is the same answer as one that is gone. A half-migrated or
/// damaged file opens read-only and fails at its first query, so the listing has to catch it there:
/// the other project's rows still answer, and the damaged one keeps the index's columns.
#[test]
fn a_split_listing_answers_when_a_project_file_is_not_a_database() {
    let dir = letibot_testenv::TempDir::new("store-split-corrupt");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (a, b) = (
        crate::migrate_split::project_key("/w/s-a"),
        crate::migrate_split::project_key("/w/s-b"),
    );
    {
        let mine = Store::open_set(&dir, &a).expect("a set's handle");
        seeded_in(&mine, "s-a", 2);
        let other = Store::open_set(&dir, &b).expect("the other project's handle");
        seeded_in(&other, "s-b", 4);
    }
    let file = dir.join("projects").join(format!("{b}.db"));
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", file.display()));
    }
    std::fs::write(&file, b"this is not a database").expect("a file that will not open");

    let listed = Store::open_set(&dir, &a).expect("a set's handle");
    let rows = listed.list_sessions().expect("the listing answers anyway");
    let by = |id: &str| rows.iter().find(|s| s.id == id).expect("held").items;
    assert_eq!(by("s-a"), 2, "the file that is there is still read");
    assert_eq!(
        by("s-b"),
        0,
        "and a file sqlite will not read keeps the index's count, rather than failing the listing"
    );
    drop(listed);
    let _ = std::fs::remove_dir_all(&dir);
}

/// one row, by ordinal, without loading the transcript it is in. The read behind
/// `FetchRow` for a row the daemon's bounded view has trimmed. It is one indexed lookup -
/// the primary key is `(transcript_id, seq)` - and an ordinal is relative to the current transcript.
#[test]
fn a_row_is_readable_by_ordinal_without_loading_its_transcript() {
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let items = [
        TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![letibot_transcript::UserPart::Text {
                text: "first".into(),
            }],
        },
        TranscriptItem::Assistant {
            text: "second".into(),
            tool_calls: vec![],
            truncated: false,
        },
    ];
    for (seq, item) in items.iter().enumerate() {
        let toks = vec![10 + seq as u32];
        let row = ledger.append(&format!("it-{seq}"), &toks).unwrap().clone();
        s.append_item(&tr, seq as u32, item, &row, &toks).unwrap();
    }

    // The ordinal is relative to the CURRENT transcript, which is the one the rows went into.
    // That is the mapping the `FetchRow` glue depends on, and after a fork it is the whole reason
    // the lookup goes through the session rather than a transcript id the head has never heard of.
    assert_eq!(
        s.current_transcript_id("sess-1").unwrap().as_deref(),
        Some("tr-1")
    );

    // The row by ordinal, read through the same serde form the wire carries - so
    // this asserts the shape `body_of` will be handed, not a private one.
    let json = s.row_json_at(&tr, 1).unwrap().expect("row 1 is there");
    let back: TranscriptItem = serde_json::from_str(&json).unwrap();
    assert_eq!(back, items[1]);

    // An ordinal the transcript does not have is `None`, not an empty string  -
    // the rule `RowFetched` states for the wire: "nobody has it" and "it is empty"
    // must not look alike.
    assert_eq!(s.row_json_at(&tr, 2).unwrap(), None);
    assert_eq!(s.row_json_at(&tr, 9_999).unwrap(), None);

    // A session nothing was written for has no current transcript, so the same read
    // answers `None` rather than somebody else's row.
    assert_eq!(s.current_transcript_id("no-such-session").unwrap(), None);
}

/// A fork's rows are the ones an ordinal names. After a compaction the session has two
/// transcripts and ordinal 3 belongs to the new base; the "newest transcript" rule is what prevents
/// answering with a row nobody asked about. Asserted against the store, not a comment about it.
#[test]
fn an_ordinal_follows_the_fork_to_the_new_base() {
    let s = store();
    let (tr, prefix_id) = seeded(&s);
    s.put_fork("tr-2", "sess-1", &prefix_id, &tr, 1).unwrap();
    assert_eq!(
        s.current_transcript_id("sess-1").unwrap().as_deref(),
        Some("tr-2"),
        "the newest transcript is the one an ordinal is relative to"
    );
    // …and the new base has none of the old rows: ordinal 0 of a fork that carried
    // nothing is not the old transcript's row 0.
    assert_eq!(s.row_json_at("tr-2", 0).unwrap(), None);
}

/// The ordinal a reader pages by has to keep growing when the session forks. A chat holds the number
/// it was last given for days and reads on from it, and a fork restarts `seq` at 0 - so a session
/// whose chat held `812` answered nothing for two days after a reseat wrote a transcript of 245
/// rows. The base is every row the session wrote in the transcripts before this one.
#[test]
fn a_fork_marks_its_rows_from_where_the_transcript_it_replaced_ends() {
    let s = store();
    let (tr, prefix_id) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let say = |t: &str| TranscriptItem::Assistant {
        text: t.into(),
        tool_calls: vec![],
        truncated: false,
    };
    for seq in 0..7u32 {
        let row = ledger.append(&format!("it-{seq}"), &[7]).unwrap().clone();
        s.append_item(&tr, seq, &say(&format!("row {seq}")), &row, &[7])
            .unwrap();
    }
    assert_eq!(
        s.current_transcript_mark("sess-1").unwrap(),
        Some((tr.clone(), 0)),
        "a session's first transcript is numbered from its own rows"
    );

    s.put_fork("tr-2", "sess-1", &prefix_id, &tr, 7).unwrap();
    let mut forked = TokenLedger::new("tr-2", &[1, 2, 3, 4]).unwrap();
    for seq in 0..3u32 {
        let row = forked.append(&format!("f{seq}"), &[7]).unwrap().clone();
        s.append_item("tr-2", seq, &say(&format!("fork row {seq}")), &row, &[7])
            .unwrap();
    }
    assert_eq!(
        s.current_transcript_mark("sess-1").unwrap(),
        Some(("tr-2".to_string(), 7)),
        "the fork is numbered from where the transcript it replaced ended"
    );

    s.put_fork("tr-3", "sess-1", &prefix_id, "tr-2", 3).unwrap();
    assert_eq!(
        s.current_transcript_mark("sess-1").unwrap(),
        Some(("tr-3".to_string(), 10)),
        "every transcript the session wrote counts, so the ordinals only ever grow"
    );
}

/// A delivery is a kind of row, not a way of writing somebody's words. A monitor's firing is
/// stored as a `notice`: the kind is on the row so a head draws it as news, and no `speaker`
/// default can make it read as the operator's.
#[test]
fn a_notice_row_is_stored_with_its_own_kind_and_reads_back_as_a_delivery() {
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let item = TranscriptItem::Notice {
        kind: letibot_transcript::NoticeKind::Monitor,
        text: "[monitor] `watch` fired: the file changed.".into(),
        facts: None,
    };
    let toks = vec![10];
    let row = ledger.append("it-0", &toks).unwrap().clone();
    s.append_item(&tr, 0, &item, &row, &toks).unwrap();

    let page = s.rows_json_from(&tr, 0, 1).unwrap();
    assert_eq!(
        page[0].2, "notice",
        "the kind rides with the row, and it is the row's own"
    );
    let back: TranscriptItem = serde_json::from_str(&page[0].3).unwrap();
    assert_eq!(back, item, "a notice round-trips as itself");
    assert!(
        !matches!(back, TranscriptItem::User { .. }),
        "a delivery is not somebody's message"
    );
}

/// A page of rows costs one query and comes back in ordinal order with the id and kind a head
/// needs to draw them: the read a head scrolling above its window makes.
#[test]
fn a_page_of_rows_is_read_in_order_with_its_ids_and_kinds() {
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    for seq in 0..4u32 {
        let item = TranscriptItem::Assistant {
            text: format!("row {seq}"),
            tool_calls: vec![],
            truncated: false,
        };
        let toks = vec![10 + seq];
        let row = ledger.append(&format!("it-{seq}"), &toks).unwrap().clone();
        s.append_item(&tr, seq, &item, &row, &toks).unwrap();
    }

    let page = s.rows_json_from(&tr, 1, 2).unwrap();
    let ids: Vec<&str> = page.iter().map(|(_, id, _, _, _)| id.as_str()).collect();
    assert_eq!(ids, ["it-1", "it-2"], "the page is the ordinals asked for");
    assert!(
        page.iter().all(|(_, _, kind, _, _)| kind == "assistant"),
        "the kind rides with the row: a head draws it, it does not read the JSON to find out"
    );
    let back: TranscriptItem = serde_json::from_str(&page[0].3).unwrap();
    assert!(matches!(back, TranscriptItem::Assistant { ref text, .. } if text == "row 1"));
    // The clock the row was written at, so a paged row draws the time every other row does.
    assert!(
        page.iter().all(|(_, _, _, _, at)| *at > 0),
        "a paged row came back with no clock"
    );

    // A page that starts past the end is empty, and a short one is short rather than padded.
    assert!(s.rows_json_from(&tr, 9, 4).unwrap().is_empty());
    assert_eq!(s.rows_json_from(&tr, 3, 4).unwrap().len(), 1);
}

#[test]
fn a_stable_prefix_is_addressed_by_its_content_and_its_dialect() {
    let s = store();
    let p = prefix();
    let a = s.put_stable_prefix(&p).unwrap();
    let b = s.put_stable_prefix(&p).unwrap();
    assert_eq!(a, b, "the same prefix must not be stored twice");

    // Same text, different renderer, therefore different tokens: it must not
    // collide, or a GLM session would inherit Qwen's ids.
    let mut other = p.clone();
    other.dialect_sha = "bb".repeat(32);
    other.tokens = vec![9, 9, 9];
    other.h_init = hash_tokens(&other.tokens);
    let c = s.put_stable_prefix(&other).unwrap();
    assert_ne!(a, c);
    assert_eq!(s.get_stable_prefix(&a).unwrap().0, vec![1, 2, 3, 4]);
    assert_eq!(s.get_stable_prefix(&c).unwrap().0, vec![9, 9, 9]);
}

#[test]
fn transcript_item_cannot_be_updated_or_deleted() {
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let item = TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![letibot_transcript::UserPart::Text { text: "hi".into() }],
    };
    let row = ledger.append("it-0", &[10, 11]).unwrap().clone();
    s.append_item(&tr, 0, &item, &row, &[10, 11]).unwrap();

    let update = s.conn().execute(
        "UPDATE transcript_item SET item_json = '{}' WHERE transcript_id = ?1",
        params![tr],
    );
    assert!(update.is_err(), "UPDATE must be refused by the trigger");
    assert!(format!("{:?}", update.unwrap_err()).contains("append-only"));

    let delete = s.conn().execute(
        "DELETE FROM transcript_item WHERE transcript_id = ?1",
        params![tr],
    );
    assert!(delete.is_err(), "DELETE must be refused by the trigger");
    assert!(format!("{:?}", delete.unwrap_err()).contains("append-only"));

    assert_eq!(s.item_count(&tr).unwrap(), 1);
}

#[test]
fn a_row_that_does_not_continue_the_previous_one_is_refused() {
    let s = store();
    let (tr, _) = seeded(&s);
    let item = TranscriptItem::Reasoning {
        text: "t".into(),
        field: ReasoningField::Inline,
        truncated: false,
    };
    let good = LedgerRow {
        item_id: "a".into(),
        tok_offset: 4,
        tok_len: 2,
        h_k: [1; 32],
    };
    s.append_item(&tr, 0, &item, &good, &[1, 2]).unwrap();

    // A hole in the token stream.
    let gap = LedgerRow {
        item_id: "b".into(),
        tok_offset: 9,
        tok_len: 1,
        h_k: [2; 32],
    };
    assert!(s.append_item(&tr, 1, &item, &gap, &[3]).is_err());

    // A seq that skips.
    let skip = LedgerRow {
        item_id: "c".into(),
        tok_offset: 6,
        tok_len: 1,
        h_k: [3; 32],
    };
    assert!(s.append_item(&tr, 5, &item, &skip, &[3]).is_err());

    // A re-insert at an index already used: the seq trigger catches it before
    // the primary key does, and either way it is refused.
    let reuse = LedgerRow {
        item_id: "d".into(),
        tok_offset: 4,
        tok_len: 2,
        h_k: [4; 32],
    };
    assert!(s.append_item(&tr, 0, &item, &reuse, &[1, 2]).is_err());

    // A blob that does not match the row's length.
    let lying = LedgerRow {
        item_id: "e".into(),
        tok_offset: 6,
        tok_len: 7,
        h_k: [5; 32],
    };
    assert!(s.append_item(&tr, 1, &item, &lying, &[3]).is_err());

    // And the good continuation still works.
    let next = LedgerRow {
        item_id: "f".into(),
        tok_offset: 6,
        tok_len: 1,
        h_k: [6; 32],
    };
    s.append_item(&tr, 1, &item, &next, &[3]).unwrap();
    assert_eq!(s.item_count(&tr).unwrap(), 2);
}

#[test]
fn a_fork_records_where_it_forked() {
    let s = store();
    let (tr, prefix_id) = seeded(&s);
    s.put_fork("tr-2", "sess-1", &prefix_id, &tr, 3).unwrap();
    let loaded = s.load_transcript("tr-2").unwrap();
    assert_eq!(loaded.parent_transcript_id.as_deref(), Some("tr-1"));
    assert_eq!(loaded.forked_at_seq, Some(3));

    let fresh = s.load_transcript(&tr).unwrap();
    assert_eq!(fresh.parent_transcript_id, None);
    assert_eq!(fresh.forked_at_seq, None);

    // The CHECK keeps the two fields together.
    let half = s.conn().execute(
        "INSERT INTO transcript (id, session_id, parent_transcript_id, forked_at_seq,
                                     stable_prefix_id, created_at)
             VALUES ('tr-3', 'sess-1', 'tr-1', NULL, ?1, 0)",
        params![prefix_id],
    );
    assert!(
        half.is_err(),
        "a parent without a fork point must be refused"
    );
}

#[test]
fn store_round_trip_rebuilds_the_same_ledger() {
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();

    let items: Vec<TranscriptItem> = vec![
        TranscriptItem::System {
            text: "boot".into(),
            origin: SystemOrigin::Bootstrap,
        },
        TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![letibot_transcript::UserPart::Text {
                text: "hello".into(),
            }],
        },
        TranscriptItem::Reasoning {
            text: "think".into(),
            field: ReasoningField::Inline,
            truncated: false,
        },
        TranscriptItem::SegmentMark {
            segment_id: "s0".into(),
            label: "l".into(),
            kind: "k".into(),
            edge: letibot_transcript::SegmentEdge::Open,
        },
        TranscriptItem::Assistant {
            text: "hi".into(),
            tool_calls: vec![],
            truncated: false,
        },
    ];
    // The SegmentMark renders to nothing; every other item to something.
    let payloads: Vec<Vec<u32>> = vec![vec![20, 21], vec![22], vec![23, 24, 25], vec![], vec![26]];

    for (seq, (item, toks)) in items.iter().zip(&payloads).enumerate() {
        let row = ledger.append(&format!("it-{seq}"), toks).unwrap().clone();
        s.append_item(&tr, seq as u32, item, &row, toks).unwrap();
    }

    let loaded = s.load_transcript(&tr).unwrap();
    assert_eq!(loaded.prefix_tokens, vec![1, 2, 3, 4]);
    assert_eq!(loaded.h_init, ledger.h_init());
    assert_eq!(loaded.items.len(), 5);
    assert_eq!(
        loaded
            .items
            .iter()
            .map(|(i, ..)| i.clone())
            .collect::<Vec<_>>(),
        items
    );

    let restored = TokenLedger::restore(
        "tr-1-restored",
        &loaded.prefix_tokens,
        loaded.h_init,
        &loaded.ledger_input(),
    )
    .unwrap();
    assert_eq!(restored.tokens(), ledger.tokens());
    assert_eq!(restored.head(), ledger.head());
    assert_eq!(restored.rows(), ledger.rows());
    assert_eq!(restored.span(), ledger.span());
    restored.verify_chain().unwrap();
}

#[test]
fn a_stored_row_with_one_edit_excerpt_reads_back_as_a_one_item_list() {
    // Older rows carry `"edit": {…}`, one object. Reading one back is a one-item list, so nothing is
    // migrated and a resumed daemon draws the same row.
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let item = TranscriptItem::ToolResult {
        call_id: "c".into(),
        name: "edit".into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload: "done".into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    };
    let row = ledger.append("it", &[1]).unwrap().clone();
    s.append_item(&tr, 0, &item, &row, &[1]).unwrap();
    // The row an OLD daemon wrote: the same item, with the excerpt under the single `edit` key.
    let old = serde_json::json!({
        "type": "tool_result",
        "call_id": "c",
        "name": "edit",
        "outcome": {"outcome": "ok"},
        "payload": "done",
        "edit": {
            "path": "a.txt",
            "created": false,
            "before_start": 1,
            "after_start": 1,
            "before_lines": 2,
            "after_lines": 2,
            "truncated": false,
            "before": "one\nTWO",
            "after": "one\nTHREE"
        }
    });
    s.conn()
        .execute(
            "INSERT INTO transcript_item\n                 (transcript_id, seq, item_id, kind, item_json, tok_offset, tok_len, h_k, tokens, created_at)\n             SELECT transcript_id, 1, 'it-old', 'tool_result', ?1, tok_offset + tok_len, tok_len, h_k, tokens, created_at\n               FROM transcript_item WHERE item_id = 'it'",
            [old.to_string()],
        )
        .unwrap();
    let back = s.load_transcript(&tr).unwrap();
    assert_eq!(
        back.items.len(),
        2,
        "the old row and the one this daemon wrote"
    );
    match &back.items[1].0 {
        TranscriptItem::ToolResult { edits, .. } => {
            assert_eq!(edits.len(), 1, "one object, one item: {edits:?}");
            assert_eq!(edits[0].path, "a.txt");
            assert_eq!(edits[0].after, "one\nTHREE");
        }
        other => panic!("not a tool result: {other:?}"),
    }
}

/// A daemon rolled back past a new notice kind still opens the session that holds one.
#[test]
fn a_transcript_with_a_notice_of_an_unknown_kind_still_loads() {
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let item = TranscriptItem::Notice {
        kind: letibot_transcript::NoticeKind::Monitor,
        text: "it fired".into(),
        facts: None,
    };
    let row = ledger.append("it", &[1]).unwrap().clone();
    s.append_item(&tr, 0, &item, &row, &[1]).unwrap();
    s.conn()
        .execute(
            "INSERT INTO transcript_item
                 (transcript_id, seq, item_id, kind, item_json, tok_offset, tok_len, h_k, tokens, created_at)
             SELECT transcript_id, 1, 'it-new', 'notice', ?1, tok_offset + tok_len, tok_len, h_k, tokens, created_at
               FROM transcript_item WHERE item_id = 'it'",
            [r#"{"type":"notice","kind":"weather","text":"it rains"}"#],
        )
        .unwrap();
    let back = s.load_transcript(&tr).expect("the session still opens");
    assert_eq!(
        back.items[1].0,
        TranscriptItem::Notice {
            kind: letibot_transcript::NoticeKind::Unknown,
            text: "it rains".into(),
            facts: None,
        }
    );
}

/// One row written straight into the store as JSON - what a newer build leaves behind, since this
/// one has no variant to write an unknown word with - appended to an ordinary session of one row.
/// What the tests below assert is therefore the LOAD of a session that holds one such row and
/// nothing else; the row is the second item, the first being the row this build wrote itself.
fn one_stored_row(json: &str) -> LoadedTranscript {
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let row = ledger.append("it", &[1]).unwrap().clone();
    s.append_item(
        &tr,
        0,
        &TranscriptItem::Notice {
            kind: letibot_transcript::NoticeKind::Monitor,
            text: "this build wrote it".into(),
            facts: None,
        },
        &row,
        &[1],
    )
    .unwrap();
    // Appended, not rewritten: the store refuses an UPDATE, and this is what a newer build's write
    // looks like from here - a row whose JSON this build has no variant for.
    s.conn()
        .execute(
            "INSERT INTO transcript_item
                 (transcript_id, seq, item_id, kind, item_json, tok_offset, tok_len, h_k, tokens, created_at)
             SELECT transcript_id, 1, 'it-newer', 'notice', ?1, tok_offset + tok_len, tok_len, h_k, tokens, created_at
               FROM transcript_item WHERE item_id = 'it'",
            [json],
        )
        .unwrap();
    s.load_transcript(&tr)
        .expect("a session holding a word this build has never seen still opens")
}

/// A rollback past a new row kind still opens the session, and the row keeps its own words as a
/// plain notice with the stored row beside them.
#[test]
fn a_stored_session_holding_an_unknown_row_type_still_opens() {
    let back = one_stored_row(r#"{"type":"plan_update","plan_id":"p-3","text":"ship it"}"#);
    assert_eq!(
        back.items[1].0,
        TranscriptItem::Notice {
            kind: letibot_transcript::NoticeKind::Unknown,
            text: "ship it".into(),
            facts: Some(serde_json::json!({
                "type": "plan_update",
                "plan_id": "p-3",
                "text": "ship it"
            })),
        }
    );
}

/// A speaker this build has no word for is nobody's authority, and the row keeps its words.
#[test]
fn a_stored_session_holding_an_unknown_speaker_still_opens() {
    let back = one_stored_row(
        r#"{"type":"user","parts":[{"kind":"text","text":"a word"}],"speaker":"child"}"#,
    );
    assert_eq!(
        back.items[1].0,
        TranscriptItem::User {
            parts: vec![letibot_transcript::UserPart::Text {
                text: "a word".into()
            }],
            speaker: letibot_transcript::Speaker::Agent,
        }
    );
}

/// A system row of an unknown origin is a later change, not the opening prompt.
#[test]
fn a_stored_session_holding_an_unknown_system_origin_still_opens() {
    let back = one_stored_row(r#"{"type":"system","text":"the box moved","origin":"rolled"}"#);
    assert_eq!(
        back.items[1].0,
        TranscriptItem::System {
            text: "the box moved".into(),
            origin: SystemOrigin::Update,
        }
    );
}

/// A thought whose wire field this build cannot name rides inline, with its text.
#[test]
fn a_stored_session_holding_an_unknown_reasoning_field_still_opens() {
    let back = one_stored_row(
        r#"{"type":"reasoning","text":"a thought","field":{"sealed_inline":{"sig":"x"}}}"#,
    );
    assert_eq!(
        back.items[1].0,
        TranscriptItem::Reasoning {
            text: "a thought".into(),
            field: ReasoningField::Inline,
            truncated: false,
        }
    );
}

/// A call whose ending this build cannot name claims no success, and keeps its result text.
#[test]
fn a_stored_session_holding_an_unknown_tool_outcome_still_opens() {
    let back = one_stored_row(
        r#"{"type":"tool_result","call_id":"c1","name":"bash","outcome":{"outcome":"aborted","code":7},"payload":"the output"}"#,
    );
    let TranscriptItem::ToolResult {
        outcome, payload, ..
    } = &back.items[1].0
    else {
        panic!("the row keeps its kind: {:?}", back.items[1].0);
    };
    assert_eq!(
        outcome,
        &ToolOutcome::Failed {
            reason: "unknown outcome `aborted` written by a newer build".into(),
        }
    );
    assert_eq!(payload, "the output");
}

/// A promotion this build has no word for is the runtime's doing.
#[test]
fn a_stored_session_holding_an_unknown_backgrounding_still_opens() {
    let back = one_stored_row(
        r#"{"type":"tool_result","call_id":"c1","name":"bash","outcome":{"outcome":"backgrounded","handle":"j1","ran_for_ms":5,"how":{"how":"dragged","by":"dead"},"next":"job_output"},"payload":""}"#,
    );
    let TranscriptItem::ToolResult { outcome, .. } = &back.items[1].0 else {
        panic!("the row keeps its kind: {:?}", back.items[1].0);
    };
    assert_eq!(
        outcome,
        &ToolOutcome::Backgrounded {
            handle: "j1".into(),
            ran_for_ms: 5,
            how: Backgrounding::Promoted,
            next: "job_output".into(),
        }
    );
}

/// An origin this build cannot name is somebody's call and not the operator's act.
#[test]
fn a_stored_session_holding_an_unknown_call_origin_still_opens() {
    let back = one_stored_row(
        r#"{"type":"tool_result","call_id":"c1","name":"bash","outcome":"ok","payload":"","origin":{"machine":{"id":"m-1"}}}"#,
    );
    let TranscriptItem::ToolResult { origin, .. } = &back.items[1].0 else {
        panic!("the row keeps its kind: {:?}", back.items[1].0);
    };
    assert_eq!(origin, &Some(CallOrigin::Unknown));
}

/// An offer of a kind this build cannot name keeps its headline and its body.
#[test]
fn a_stored_session_holding_an_unknown_offer_kind_still_opens() {
    let back =
        one_stored_row(r#"{"type":"offer","kind":"commit","title":"a commit","body":"changed"}"#);
    assert_eq!(
        back.items[1].0,
        TranscriptItem::Offer {
            kind: OfferKind::Unknown,
            title: "a commit".into(),
            body: "changed".into(),
        }
    );
}

/// An edge word this build cannot name closes the segment; the mark keeps its label.
#[test]
fn a_stored_session_holding_an_unknown_segment_edge_still_opens() {
    let back = one_stored_row(
        r#"{"type":"segment_mark","segment_id":"s1","label":"turn 3","kind":"turn","edge":"boundary"}"#,
    );
    let TranscriptItem::SegmentMark { edge, label, .. } = &back.items[1].0 else {
        panic!("the row keeps its kind: {:?}", back.items[1].0);
    };
    assert_eq!(edge, &SegmentEdge::Close);
    assert_eq!(label, "turn 3");
}

/// A message part this build cannot read keeps its own words; the part before it is as written.
#[test]
fn a_stored_session_holding_an_unknown_message_part_still_opens() {
    let back = one_stored_row(
        r#"{"type":"user","speaker":"operator","parts":[{"kind":"text","text":"look"},{"kind":"hologram","frames":["a"]}]}"#,
    );
    assert_eq!(
        back.items[1].0,
        TranscriptItem::User {
            parts: vec![
                letibot_transcript::UserPart::Text {
                    text: "look".into()
                },
                letibot_transcript::UserPart::Text {
                    text: "[hologram]".into()
                },
            ],
            speaker: letibot_transcript::Speaker::Operator,
        }
    );
}

/// A blob in a state this build cannot name does not claim its bytes are on this box.
#[test]
fn a_stored_session_holding_an_unknown_blob_state_still_opens() {
    let back = one_stored_row(
        r#"{"type":"tool_result","call_id":"c1","name":"read","outcome":"ok","payload":"","blobs":[{"id":"ab","kind":"image","mime":"image/png","bytes":2,"state":"archived_to_deneb"}]}"#,
    );
    let TranscriptItem::ToolResult { blobs, .. } = &back.items[1].0 else {
        panic!("the row keeps its kind: {:?}", back.items[1].0);
    };
    assert_eq!(blobs.len(), 1);
    assert_eq!(blobs[0].state, Some(BlobState::Gone));
    assert_eq!(blobs[0].id, "ab");
}

/// A caption this build cannot attribute is the harness's own, not the producer's.
#[test]
fn a_stored_session_holding_an_unknown_alt_author_still_opens() {
    let back = one_stored_row(
        r#"{"type":"tool_result","call_id":"c1","name":"read","outcome":"ok","payload":"","blobs":[{"id":"ab","kind":"image","mime":"image/png","bytes":2,"alt":"a chart","alt_by":"poster"}]}"#,
    );
    let TranscriptItem::ToolResult { blobs, .. } = &back.items[1].0 else {
        panic!("the row keeps its kind: {:?}", back.items[1].0);
    };
    assert_eq!(blobs[0].alt_by, Some(AltBy::Summary));
    assert_eq!(blobs[0].alt, "a chart");
}

/// A session holding every unknown word at once - the shape of a store a newer release wrote and
/// this one opens after a rollback - loads in one pass, and every row kept its words.
#[test]
fn a_stored_session_holding_every_unknown_word_at_once_still_opens() {
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let rows = [
        r#"{"type":"plan_update","text":"ship it"}"#,
        r#"{"type":"user","parts":[{"kind":"text","text":"a word"}],"speaker":"child"}"#,
        r#"{"type":"system","text":"moved","origin":"rolled"}"#,
        r#"{"type":"reasoning","text":"a thought","field":"sealed_inline"}"#,
        r#"{"type":"tool_result","call_id":"c1","name":"bash","outcome":{"outcome":"aborted"},"payload":"out"}"#,
        r#"{"type":"offer","kind":"commit","title":"a commit","body":"changed"}"#,
        r#"{"type":"segment_mark","segment_id":"s1","label":"turn 3","kind":"turn","edge":"boundary"}"#,
    ];
    let first = ledger.append("it-first", &[7]).unwrap().clone();
    s.append_item(
        &tr,
        0,
        &TranscriptItem::Notice {
            kind: letibot_transcript::NoticeKind::Monitor,
            text: "this build wrote it".into(),
            facts: None,
        },
        &first,
        &[7],
    )
    .unwrap();
    for (at, json) in rows.iter().enumerate() {
        // Appended the way a newer build appends: each row continues the one before it, which is
        // what the store's own append triggers hold every writer to.
        s.conn()
            .execute(
                "INSERT INTO transcript_item
                     (transcript_id, seq, item_id, kind, item_json, tok_offset, tok_len, h_k, tokens, created_at)
                 SELECT transcript_id, ?2, ?3, 'notice', ?1, tok_offset + tok_len, tok_len, h_k, tokens, created_at
                   FROM transcript_item WHERE transcript_id = ?4 AND seq = ?5",
                params![json, at as u32 + 1, format!("it-{at}"), tr.as_str(), at as u32],
            )
            .unwrap();
    }
    let back = s.load_transcript(&tr).expect("it opens");
    assert_eq!(back.items.len(), rows.len() + 1);
    let words: Vec<String> = back.items[1..]
        .iter()
        .map(|(item, _, _)| match item {
            TranscriptItem::Notice { text, .. } => text.clone(),
            TranscriptItem::User { parts, .. } => parts
                .iter()
                .map(|p| match p {
                    letibot_transcript::UserPart::Text { text } => text.clone(),
                    _ => String::new(),
                })
                .collect(),
            TranscriptItem::System { text, .. } => text.clone(),
            TranscriptItem::Reasoning { text, .. } => text.clone(),
            TranscriptItem::ToolResult { payload, .. } => payload.clone(),
            TranscriptItem::Offer { title, .. } => title.clone(),
            TranscriptItem::SegmentMark { label, .. } => label.clone(),
            TranscriptItem::Assistant { text, .. } => text.clone(),
        })
        .collect();
    assert_eq!(
        words,
        vec![
            "ship it",
            "a word",
            "moved",
            "a thought",
            "out",
            "a commit",
            "turn 3"
        ]
    );
}

#[test]
fn kinds_are_denormalised_correctly() {
    let s = store();
    let (tr, _) = seeded(&s);
    // The ledger's prefix is the STORE's - `seeded`'s four tokens - so the first row starts
    // where they end. A ledger over an empty prefix would be a row the store refuses.
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let item = TranscriptItem::ToolResult {
        call_id: "c".into(),
        name: "read".into(),
        outcome: letibot_transcript::ToolOutcome::Abstained {
            reason: "no cover".into(),
        },
        payload: "{}".into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    };
    let row = ledger.append("it", &[1]).unwrap().clone();
    s.append_item(&tr, 0, &item, &row, &[1]).unwrap();
    let kind: String = s
        .conn()
        .query_row("SELECT kind FROM transcript_item", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kind, "tool_result");

    // Abstained must survive the round trip as itself, not as Ok.
    let back = s.load_transcript(&tr).unwrap();
    assert_eq!(back.items[0].0, item);
}

/// A v1 store - one written before a session could record its role - is carried forward, and every
/// row in it reads back as "unrecorded". This is the test the operator's ten live sessions depend
/// on: `migrate()` must not return `Ok(())` for any version it already knew.
#[test]
fn a_v1_store_is_migrated_and_its_rows_read_as_unrecorded() {
    // A file, not `open_in_memory`, because the point is a store that already
    // exists on disk at an older version.
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v1");
    let path = path_dir.join("letibot-migrate-v1.db");

    // Make a REAL store, then reverse the v2 step on it. Hand-writing the v1 DDL was the first
    // attempt and it was wrong: the fixture lacked `transcript`, which `list_sessions` joins, so
    // the test failed on a table the migration never touches.
    {
        let s = Store::open(&path).unwrap();
        s.put_session(&SessionRecord {
            id: "s-old".into(),
            title: Some("a title".into()),
            model_id: "m".into(),
            dialect_sha: "sha".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
    }
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "DROP INDEX session_live_name;
                 ALTER TABLE session DROP COLUMN role;
                 DROP INDEX session_by_parent;
                 ALTER TABLE session DROP COLUMN parent_session_id;
                 DELETE FROM schema_version;
                 INSERT INTO schema_version (version) VALUES (1);",
        )
        .unwrap();
        // Prove the fixture really is v1: the column is gone.
        assert!(
            c.query_row("SELECT role FROM session", [], |r| r
                .get::<_, Option<String>>(0))
                .is_err(),
            "the fixture still has a role column, so it is not a v1 store"
        );
        assert!(
            c.query_row("SELECT parent_session_id FROM session", [], |r| r
                .get::<_, Option<String>>(0))
                .is_err(),
            "the fixture still has a parent_session_id column, so it is not a v1 store"
        );
    }

    // Opening it runs the migration.
    let s = Store::open(&path).unwrap();
    let got = s.session("s-old").unwrap().expect("the v1 row survived");
    assert_eq!(got.title.as_deref(), Some("a title"));
    assert_eq!(
        got.role, None,
        "a session written before v2 must read as unrecorded, not as some default"
    );

    // The version moved, and opening again is a no-op rather than a re-migration.
    let v: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION);
    drop(s);
    let s = Store::open(&path).unwrap();
    assert!(
        s.session("s-old").unwrap().is_some(),
        "reopen is idempotent"
    );

    // And a role written after the migration comes back.
    s.put_session(&SessionRecord {
        id: "s-new".into(),
        title: None,
        model_id: "m".into(),
        dialect_sha: "sha".into(),
        workspace_root: "/w".into(),
        owner: "dead".into(),
        role: Some("planner".into()),
        approvers: vec![],
        parent_session_id: None,
    })
    .unwrap();
    assert_eq!(
        s.session("s-new").unwrap().unwrap().role.as_deref(),
        Some("planner")
    );
}

#[test]
fn a_v2_store_is_migrated_and_gains_a_todo_table() {
    // Same fixture rule as the v1 test: a real store, one step reversed, and
    // the migration has to put back exactly what `SCHEMA_SQL` would have.
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v2");
    let path = path_dir.join("letibot-migrate-v2.db");

    {
        let s = Store::open(&path).unwrap();
        s.put_session(&SessionRecord {
            id: "s-todo".into(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "sha".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            role: Some("coder".into()),
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
    }
    {
        // Reverse the v3 step (the table goes away) and the v4 step (the column
        // goes away), and the version says 2 - so the migration has to put both
        // back.
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute("DROP TABLE todo", []).unwrap();
        c.execute("DROP INDEX session_by_parent", []).unwrap();
        // The name index is built from the two columns this fixture takes away, so it has to go
        // first or sqlite refuses the drop.
        c.execute("DROP INDEX session_live_name", []).unwrap();
        c.execute("ALTER TABLE session DROP COLUMN parent_session_id", [])
            .unwrap();
        c.execute("UPDATE schema_version SET version = 2", [])
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    let v: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION);
    // The migrated table works, and the session's rows survived the trip.
    assert!(s.todos("s-todo").unwrap().is_empty());
    s.put_todos(
        "s-todo",
        &[TodoItem {
            content: "ship the pane".into(),
            status: TodoStatus::InProgress,
            by: TodoBy::Model,
            when: None,
            needs: Vec::new(),
            priority: None,
            raised_by: None,
        }],
    )
    .unwrap();
    assert_eq!(s.todos("s-todo").unwrap().len(), 1);
}

/// A job survives the daemon that ran it - the whole point of the table, and the half nothing
/// could answer before it existed. The process table is memory, so a handle the pane listed a moment
/// ago answered `no job ... here` to the next daemon. Closing and reopening the store is the proof.
#[test]
fn a_job_survives_the_daemon_that_ran_it() {
    let dir = letibot_testenv::TempDir::new("letibot-jobs");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sessions.db");

    let started = JobRecord {
        handle: "j7".into(),
        command: "cargo test --release".into(),
        how: "asked".into(),
        state: "running".into(),
        produced: 0,
        elapsed_ms: 12_000,
        redirect: None,
    };
    {
        let s = Store::open(&path).expect("a store");
        // The session row first, because `job.session_id` is a foreign key and `foreign_keys` is
        // on. The daemon's own order gives this for free: the session row is written at open, and a
        // job is only ever backgrounded inside a session.
        s.put_session(&SessionRecord {
            id: "s-jobs".into(),
            title: Some("jobs".into()),
            model_id: "qwen".into(),
            dialect_sha: "sha".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .expect("the session row");
        s.put_job("s-jobs", &started).expect("the job row");
    }
    {
        let s = Store::open(&path).expect("the same store, a second daemon");
        let back = s.jobs("s-jobs").expect("the job table reads");
        assert_eq!(back.len(), 1, "the job did not come back: {back:?}");
        assert_eq!(back[0], started, "the row came back changed");

        // And the settlement is the SAME row. A job has one state at a time, so the
        // second write updates it - a table that appended would make `jobs()` a history of
        // states, when its caller wants one handle's fate.
        let settled = JobRecord {
            state: "exited 0".into(),
            produced: 4_096,
            ..started.clone()
        };
        s.put_job("s-jobs", &settled).expect("the settlement");
        assert_eq!(
            s.jobs("s-jobs").expect("reads"),
            vec![settled],
            "the settlement made a second row"
        );
        // And a session that never ran a job reads empty - "no jobs" and "the table
        // is missing" have to be different answers or the second shows up as the first.
        assert!(s.jobs("s-other").expect("reads").is_empty());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store written before the job table gains one - and this is the test that guards a live box.
/// Same fixture rule as the v1 test: build a real store, `DROP TABLE` by hand, walk the version
/// back, and assert the migration puts back exactly what `SCHEMA_SQL` would have.
#[test]
fn a_v14_store_is_migrated_and_gains_a_job_table() {
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v14");
    let path = path_dir.join("letibot-migrate-v14.db");

    {
        let s = Store::open(&path).unwrap();
        s.put_session(&SessionRecord {
            id: "s-v14".into(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "sha".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            role: Some("coder".into()),
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
    }
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute("DROP TABLE job", []).unwrap();
        c.execute("UPDATE schema_version SET version = 14", [])
            .unwrap();
        // Prove the fixture really is v14: the table is gone.
        assert!(
            c.query_row("SELECT 1 FROM job", [], |r| r.get::<_, i64>(0))
                .is_err(),
            "the fixture still has a job table, so it is not a v14 store"
        );
    }

    // Opening it runs the migration, and the table it added is a working one - not merely
    // present: a `CREATE TABLE` that disagreed with `SCHEMA_SQL` would pass an existence check
    // and fail on the first insert.
    let s = Store::open(&path).unwrap();
    let v: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION);
    assert!(s.jobs("s-v14").unwrap().is_empty());
    s.put_job(
        "s-v14",
        &JobRecord {
            handle: "j1".into(),
            command: "cargo build".into(),
            how: "asked".into(),
            state: "running".into(),
            produced: 0,
            elapsed_ms: 10,
            redirect: None,
        },
    )
    .unwrap();
    assert_eq!(s.jobs("s-v14").unwrap().len(), 1);
}

/// An old board reads back with no edges, and a need of a kind this build does not know does not
/// take the plan with it. `Harness::new` restores a board with `todos(id).unwrap_or_default()`, so
/// a need that refused to deserialize would silently EMPTY THE WHOLE PLAN. The row stays blocked.
#[test]
fn a_board_without_needs_reads_back_and_an_unknown_kind_does_not_empty_the_plan() {
    let s = store();
    let _seeded = seeded(&s);
    let write_raw = |json: &str| {
        s.conn()
            .execute(
                "INSERT INTO todo (session_id, todos_json, updated_ms) VALUES (?1, ?2, 0) \
                     ON CONFLICT(session_id) DO UPDATE SET todos_json = ?2",
                params!["sess-1", json],
            )
            .unwrap();
    };
    // A row exactly as a build before this field would have written it.
    write_raw(r#"[{"content":"old row","status":"pending","by":"model","when":null}]"#);
    let back = s.todos("sess-1").unwrap();
    assert_eq!(back.len(), 1, "the plan is not emptied");
    assert_eq!(back[0].content, "old row");
    assert!(
        back[0].needs.is_empty(),
        "and the row has no edges, which is what it was"
    );

    // And a need of a kind a NEWER build wrote - a wasm predicate, which this one cannot
    // evaluate (see `TodoNeed`'s own list of what is still only shaped for). The plan comes
    // back; the edge reads as unknown; nothing is satisfied.
    write_raw(
        r#"[{"content":"waiting on a child","status":"pending","by":"model","when":null,
                "needs":[{"kind":"wasm","module":"check.wasm"}]}]"#,
    );
    let back = s.todos("sess-1").unwrap();
    assert_eq!(
        back.len(),
        1,
        "a need kind this build does not know must not take the plan with it"
    );
    assert_eq!(back[0].content, "waiting on a child");
    assert_eq!(
        back[0].needs,
        vec![TodoNeed::Unknown],
        "and the edge is kept as one nobody can evaluate, never dropped"
    );

    // And the shape it round-trips as is the tagged one, so a reader of the raw row sees a
    // kind rather than a bare string: `{"kind": "row", "content": …}`.
    write_raw(
        r#"[{"content":"deploy","status":"pending","by":"model","when":null,
                       "needs":[{"kind":"row","content":"run the tests"}]}]"#,
    );
    s.put_todos("sess-1", &s.todos("sess-1").unwrap()).unwrap();
    let raw: String = s
        .conn()
        .query_row(
            "SELECT todos_json FROM todo WHERE session_id = ?1",
            params!["sess-1"],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        raw.contains(r#""kind":"row","content":"run the tests""#),
        "the edge is a tagged kind on the wire between this crate and `sqlite3`: {raw}"
    );

    // And the job edge is the same tagged shape under its own kind, so the two facts a
    // board cannot hold - a child session and a background job - are told apart by a reader of
    // the raw row rather than guessed at from the payload.
    write_raw(
        r#"[{"content":"deploy","status":"pending","by":"model","when":null,
                       "needs":[{"kind":"job","handle":"j2070"}]}]"#,
    );
    let back = s.todos("sess-1").unwrap();
    assert_eq!(
        back[0].needs,
        vec![TodoNeed::Job {
            handle: "j2070".into()
        }],
        "a job edge round-trips as a job edge"
    );
    s.put_todos("sess-1", &back).unwrap();
    let raw: String = s
        .conn()
        .query_row(
            "SELECT todos_json FROM todo WHERE session_id = ?1",
            params!["sess-1"],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        raw.contains(r#""kind":"job","handle":"j2070""#),
        "and it is written back as the kind a later build reads: {raw}"
    );
}

#[test]
fn todos_are_replaced_whole_and_read_back_in_order() {
    let s = store();
    let _seeded = seeded(&s);

    // No list yet: empty, not an error, not a distinction from "cleared".
    assert!(s.todos("sess-1").unwrap().is_empty());

    let first = vec![
        TodoItem {
            content: "read the harness".into(),
            status: TodoStatus::Completed,
            by: TodoBy::Model,
            when: None,
            needs: Vec::new(),
            priority: None,
            raised_by: None,
        },
        TodoItem {
            content: "seat the tool".into(),
            status: TodoStatus::InProgress,
            by: TodoBy::Model,
            when: None,
            needs: Vec::new(),
            priority: None,
            raised_by: None,
        },
        TodoItem {
            content: "render the pane".into(),
            status: TodoStatus::Pending,
            by: TodoBy::Model,
            when: None,
            needs: Vec::new(),
            priority: None,
            raised_by: None,
        },
    ];
    s.put_todos("sess-1", &first).unwrap();
    assert_eq!(
        s.todos("sess-1").unwrap(),
        first,
        "order survives the store"
    );

    // The second write is the list, not a patch on it: the revision the model
    // made is the only one the store holds.
    let second = vec![TodoItem {
        content: "render the pane".into(),
        status: TodoStatus::InProgress,
        by: TodoBy::Model,
        when: None,
        needs: Vec::new(),
        priority: None,
        raised_by: None,
    }];
    s.put_todos("sess-1", &second).unwrap();
    assert_eq!(s.todos("sess-1").unwrap(), second);

    // An empty write clears; the row remains and answers empty.
    s.put_todos("sess-1", &[]).unwrap();
    assert!(s.todos("sess-1").unwrap().is_empty());
}

/// A row's `priority` and its raiser survive the store, and a board written before either key
/// existed reads back exactly as it did. There is NO schema bump for these two and none is wanted:
/// one board is one JSON blob (`todo.todos_json`), so `serde(default)` is the whole migration - a
/// v83 row without the keys reads as the plain row it always was, and a board written by a build
/// that knows them survives a downgrade with the words kept in the blob and unread. The same is
/// true of `needs`, which arrived the same way with no arm either.
#[test]
fn a_rows_priority_and_raiser_survive_the_store_and_an_old_blob_reads_back_plain() {
    let s = store();
    let _seeded = seeded(&s);

    // A board the PREVIOUS build wrote, byte for byte: neither key. It reads back as the plain row
    // - absent is normal, not the bottom of the scale, which is what would otherwise move every
    // board on the box when the head starts ordering on the word.
    s
        .conn()
        .execute(
            "INSERT INTO todo (session_id, todos_json, updated_ms) VALUES ('sess-1', ?1, 1)",
            params![r#"[{"content":"from before","status":"pending","by":"operator","when":null,"needs":[]}]"#],
        )
        .unwrap();
    let old = s.todos("sess-1").unwrap();
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].content, "from before");
    assert_eq!(old[0].status, TodoStatus::Pending);
    assert_eq!(old[0].by, TodoBy::Operator);
    assert_eq!(old[0].when, None);
    assert!(old[0].needs.is_empty());
    assert_eq!(
        (old[0].priority, old[0].raised_by.clone()),
        (None, None),
        "neither key is a value the store invents"
    );

    let urgent = TodoItem {
        content: "the gate is red".into(),
        status: TodoStatus::InProgress,
        by: TodoBy::Model,
        when: None,
        needs: Vec::new(),
        priority: Some(TODO_PRIORITY_URGENT),
        raised_by: Some("cc@rano".into()),
    };
    let low = TodoItem {
        content: "tidy the fixture".into(),
        status: TodoStatus::Pending,
        by: TodoBy::Operator,
        when: None,
        needs: Vec::new(),
        priority: Some(TODO_PRIORITY_LOW),
        raised_by: None,
    };
    // And the old board is writable: the whole list is replaced on every write, so the words land
    // on the rows that carry them.
    s.put_todos("sess-1", &[urgent.clone(), low.clone()])
        .unwrap();
    assert_eq!(
        s.todos("sess-1").unwrap(),
        vec![urgent.clone(), low],
        "both words survive, in the order the board had them"
    );
    let raw: String = s
        .conn()
        .query_row(
            "SELECT todos_json FROM todo WHERE session_id = ?1",
            params!["sess-1"],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        raw.contains(r#""priority":0,"raised_by":"cc@rano""#),
        "and they are kept as the two keys every reader of the blob looks for: {raw}"
    );
}

/// One board, three rows, three shapes: both keys, the number on its own, and neither. The default
/// is per row, not per board - which is the case that actually happens, because the two words can
/// land in a build while an older blob on the box still holds rows in any of these shapes, and a
/// board is one blob written whole.
#[test]
fn a_board_mixing_rows_with_and_without_the_two_keys_reads_back_row_by_row() {
    let s = store();
    let _seeded = seeded(&s);
    s
        .conn()
        .execute(
            "INSERT INTO todo (session_id, todos_json, updated_ms) VALUES ('sess-1', ?1, 1)",
            params![
                r#"[{"content":"both","status":"pending","by":"model","when":null,"needs":[],"priority":0,"raised_by":"cc@rano"},
                    {"content":"the number only","status":"pending","by":"model","when":null,"needs":[],"priority":3},
                    {"content":"neither","status":"pending","by":"model","when":null,"needs":[]}]"#
            ],
        )
        .unwrap();
    let rows = s.todos("sess-1").unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| (r.content.as_str(), r.priority, r.raised_by.as_deref()))
            .collect::<Vec<_>>(),
        vec![
            ("both", Some(TODO_PRIORITY_URGENT), Some("cc@rano")),
            ("the number only", Some(TODO_PRIORITY_LOW), None),
            ("neither", None, None),
        ],
        "each row keeps its own shape: the board is one blob, not one schema"
    );
}

/// A seat's board is the same blob under another key, so the two words cross it the same way - and
/// a seat board is exactly where `raised_by` matters, since several seats write one board.
#[test]
fn a_seat_boards_priority_and_raiser_survive_the_store() {
    let s = store();
    let row = TodoItem {
        content: "answer the ask".into(),
        status: TodoStatus::Pending,
        by: TodoBy::Peer("cc@rano".into()),
        when: None,
        needs: Vec::new(),
        priority: Some(TODO_PRIORITY_URGENT),
        raised_by: Some("cc@letibot".into()),
    };
    s.put_seat_todos("cc@proj", std::slice::from_ref(&row))
        .unwrap();
    assert_eq!(s.seat_todos("cc@proj").unwrap(), vec![row]);
}

/// A row's title is what precedes the detail separator - the part the pane draws first - and
/// a row with no separator is all title. The split is a function rather than a rule each reader
/// spells, because every reader must cut the row in the same place.
#[test]
fn a_rows_title_is_what_precedes_the_detail_separator() {
    assert_eq!(todo_title("plain row"), "plain row");
    assert_eq!(
        todo_title("fix the test — it fails when the store is busy"),
        "fix the test"
    );
    assert_eq!(todo_title("  padded  "), "padded", "the board's own trim");
    assert_eq!(
        todo_title("a — b — c"),
        "a",
        "the FIRST separator, not the last"
    );
    assert_eq!(
        todo_title("one line\nand another"),
        "one line\nand another",
        "**a newline is not a separator**: the pane flattens one, so a second line is not a \
             body the row has — see `todo_title`'s doc"
    );
    assert_eq!(TODO_DETAIL_SEP, " — ", "the spelling both heads write");
}

/// A row longer than the writer's bounds still reads: the bounds are a rule about WRITING, and nothing
/// in the store refuses or shortens a row that is already there. Dropping one would be a migration by
/// accident, which is the outcome the fail-loud rules here exist against.
#[test]
fn a_row_longer_than_the_bound_still_reads() {
    let s = store();
    let _seeded = seeded(&s);
    let legacy = "L".repeat(TODO_ROW_MAX_BYTES + 40);
    s.conn()
        .execute(
            "INSERT INTO todo (session_id, todos_json, updated_ms) VALUES (?1, ?2, 0) \
                 ON CONFLICT(session_id) DO UPDATE SET todos_json = ?2",
            params![
                "sess-1",
                format!(
                    r#"[{{"content":"{legacy}","status":"pending","by":"model","when":null}}]"#
                )
            ],
        )
        .unwrap();
    let back = s.todos("sess-1").unwrap();
    assert_eq!(back.len(), 1, "the row is not dropped");
    assert_eq!(
        back[0].content, legacy,
        "and not one character of it is cut"
    );
    assert_eq!(
        todo_title(&back[0].content).chars().count(),
        TODO_ROW_MAX_BYTES + 40
    );

    // And it survives a write of the whole list, which is what a resumed session does with
    // it: the store is not a second door the bounds are enforced at.
    s.put_todos("sess-1", &back).unwrap();
    assert_eq!(s.todos("sess-1").unwrap()[0].content, legacy);
}

/// A postponed row is a row the store keeps, and the LIFT is the same round trip. The row's own
/// words, its author and its condition have to come back with it, or lifting it would quietly lose
/// the handle it was waiting on. `postponed` is also the spelling `sqlite3` shows.
#[test]
fn a_postponed_row_round_trips_through_the_store_and_so_does_lifting_it() {
    let s = store();
    let _seeded = seeded(&s);
    let set_aside = TodoItem {
        content: "push once CI lands".into(),
        status: TodoStatus::Postponed,
        by: TodoBy::Operator,
        when: Some(TodoCondition::Job {
            handle: "j121".into(),
        }),
        needs: Vec::new(),
        priority: None,
        raised_by: None,
    };
    s.put_todos("sess-1", std::slice::from_ref(&set_aside))
        .unwrap();
    let back = s.todos("sess-1").unwrap();
    assert_eq!(
        back,
        vec![set_aside],
        "the postponed row, its author and its handle all survive the store"
    );
    // The word on the wire between this crate and `sqlite3`.
    let raw: String = s
        .conn()
        .query_row(
            "SELECT todos_json FROM todo WHERE session_id = ?1",
            params!["sess-1"],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        raw.contains(r#""status":"postponed""#),
        "a store reader spells it the way every other status is spelled: {raw}"
    );

    // And the lift. Back to open work, which is a different row to the evaluator and to
    // the idle check, and it must be a different row after a restart too.
    let lifted = TodoItem {
        status: TodoStatus::Pending,
        ..s.todos("sess-1").unwrap().remove(0)
    };
    s.put_todos("sess-1", std::slice::from_ref(&lifted))
        .unwrap();
    assert_eq!(s.todos("sess-1").unwrap(), vec![lifted]);
}

/// A cancelled row is a row the store KEEPS, and the word on the wire is `cancelled`. `/todo rm N`
/// writes this status instead of taking the row out, so the one thing that has to be true is that a
/// store read hands it back - words, author, condition and all. `cancelled` is the spelling `sqlite3` shows.
#[test]
fn a_cancelled_row_stays_on_the_board_and_the_store_keeps_it() {
    let s = store();
    let _seeded = seeded(&s);
    let struck_off = TodoItem {
        content: "push leticl to github".into(),
        status: TodoStatus::Cancelled,
        by: TodoBy::Operator,
        when: None,
        needs: Vec::new(),
        priority: None,
        raised_by: None,
    };
    s.put_todos("sess-1", std::slice::from_ref(&struck_off))
        .unwrap();
    assert_eq!(
        s.todos("sess-1").unwrap(),
        vec![struck_off],
        "**the row is still there** — `rm` is a status, not a removal"
    );
    let raw: String = s
        .conn()
        .query_row(
            "SELECT todos_json FROM todo WHERE session_id = ?1",
            params!["sess-1"],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        raw.contains(r#""status":"cancelled""#),
        "a store reader spells it the way every other status is spelled: {raw}"
    );
}

/// A parent's row round trips with the operator's own spelling for its author - `Parent
/// <session-id-of-parent>` - and the store is where it has to survive, because a resumed child
/// rebuilds its board from here. An author this reader does not know is refused, naming the word.
#[test]
fn a_parents_row_round_trips_with_the_authors_own_string() {
    let s = store();
    let _seeded = seeded(&s);
    let told = TodoItem {
        content: "land the parity row".into(),
        status: TodoStatus::Pending,
        by: TodoBy::parent_of("s-1789462738453908838"),
        when: None,
        needs: Vec::new(),
        priority: None,
        raised_by: None,
    };
    s.put_todos("sess-1", std::slice::from_ref(&told)).unwrap();
    assert_eq!(s.todos("sess-1").unwrap(), vec![told]);

    let raw: String = s
        .conn()
        .query_row(
            "SELECT todos_json FROM todo WHERE session_id = ?1",
            params!["sess-1"],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        raw.contains(r#""by":"Parent s-1789462738453908838""#),
        "the author is the operator's string, in full, beside the other two words: {raw}"
    );

    // An unknown author is refused by name. Not read back as the model's - a list whose
    // `by` this reader cannot parse is a list it says so about, taking nothing with it. (The
    // `at line … column …` tail is serde_json's own and not part of the sentence.)
    let bad = r#"[{"content":"x","status":"pending","by":"the cat"}]"#;
    let err = serde_json::from_str::<Vec<TodoItem>>(bad)
        .unwrap_err()
        .to_string();
    assert!(
        err.starts_with(
            "`the cat` is not a todo author: model, operator, queue, `Parent <session-id>` or \
             `Peer <handle>`"
        ),
        "the refusal names the word it did not understand: {err}"
    );
}

/// A driving head's row keeps its handle through the store, and is nobody else's.
#[test]
fn a_drivers_row_round_trips_under_its_handle() {
    let raw = r#"[{"content":"rebase on main","status":"pending","by":"Peer cc@rano"}]"#;
    let rows: Vec<TodoItem> = serde_json::from_str(raw).expect("a peer's word is known");
    assert_eq!(rows[0].by, TodoBy::Peer("cc@rano".into()));
    assert_eq!(
        serde_json::to_string(&rows[0].by).expect("serialises"),
        r#""Peer cc@rano""#
    );
}

/// The queue's word round-trips too - the fourth author, and the one that is not a session. It is
/// a bare name on the wire (`"queue"`), so this is the pair of custom impls agreeing; the rows it
/// stamps are written by the daemon and are a view of the merge queue.
#[test]
fn the_queues_word_round_trips_and_is_not_read_as_anybody_elses() {
    let raw = r#"[{"content":"review `agent/m-1` (entry m-1): keep the record","status":"pending","by":"queue"}]"#;
    let rows: Vec<TodoItem> = serde_json::from_str(raw).expect("the queue's word is known");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].by, TodoBy::Queue);
    assert_eq!(
        serde_json::to_string(&rows[0].by).expect("serialises"),
        r#""queue""#,
        "one word, the same on both sides"
    );
}

#[test]
fn the_last_turns_context_lives_on_the_session_row() {
    let s = store();
    let _seeded = seeded(&s);

    // Before a turn has finished the row says so: `None`, not zero. A head
    // renders `None` as no number; a stored zero would be a number nobody took.
    let got = s.session("sess-1").unwrap().unwrap();
    assert_eq!(got.context_tokens, None);
    assert_eq!(got.context_cached, None);
    assert_eq!(got.context_ledger, None);

    s.set_context("sess-1", Some(44_700), Some(40_000), Some(43_900))
        .unwrap();
    let got = s.session("sess-1").unwrap().unwrap();
    assert_eq!(got.context_tokens, Some(44_700));
    assert_eq!(got.context_cached, Some(40_000));
    // The other half of the measurement, and the reason both moved together. A provider count
    // with no ledger beside it cannot be turned into a ratio, and supplying TODAY's ledger is the
    // bug this column exists to stop.
    assert_eq!(got.context_ledger, Some(43_900));

    // A later turn replaces the number: it is the LAST turn's prompt, not a
    // sum and not a maximum.
    s.set_context("sess-1", Some(51_000), Some(44_700), Some(50_200))
        .unwrap();
    let got = s.session("sess-1").unwrap().unwrap();
    assert_eq!(got.context_tokens, Some(51_000));
    assert_eq!(got.context_cached, Some(44_700));
    assert_eq!(got.context_ledger, Some(50_200));

    // Clearing takes the pair with it. A row that kept the ledger while the
    // count went away would read as a measurement of nothing.
    s.set_context("sess-1", None, None, None).unwrap();
    let got = s.session("sess-1").unwrap().unwrap();
    assert_eq!(got.context_tokens, None);
    assert_eq!(got.context_ledger, None);

    // The window, which has its own setter and its own lifetime. A session opens
    // with one and keeps it until the model underneath it moves; nothing about a turn
    // touches it, which is exactly why it is not a fifth parameter on `set_context`.
    s.set_window("sess-1", Some(262_144)).unwrap();
    assert_eq!(
        s.session("sess-1").unwrap().unwrap().context_window,
        Some(262_144)
    );
    // A turn's write does not disturb it - the two facts are measured at different
    // times and folding them together would say they were measured together.
    s.set_context("sess-1", Some(9), Some(8), Some(7)).unwrap();
    assert_eq!(
        s.session("sess-1").unwrap().unwrap().context_window,
        Some(262_144)
    );
    // A session whose window nobody can name CLEARS it rather than keeping a stale
    // one: `None` is the record saying it cannot answer, not a large window.
    s.set_window("sess-1", None).unwrap();
    assert_eq!(s.session("sess-1").unwrap().unwrap().context_window, None);
    assert!(matches!(
        s.set_window("nope", Some(1)),
        Err(StoreError::NotFound(_))
    ));

    // A session nobody has written is not a row to update.
    assert!(matches!(
        s.set_context("nope", Some(1), None, None),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn a_v7_store_is_migrated_and_gains_the_context_columns() {
    // Same fixture rule as the v1/v2 tests: a real store, one step reversed,
    // and the migration has to put back exactly what `SCHEMA_SQL` would have.
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v7");
    let path = path_dir.join("letibot-migrate-v7.db");

    {
        let s = Store::open(&path).unwrap();
        s.put_session(&SessionRecord {
            id: "s-ctx".into(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "sha".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
    }
    {
        // Reverse the v8 step: the columns go away and the version says 7.
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute("ALTER TABLE session DROP COLUMN context_tokens", [])
            .unwrap();
        c.execute("ALTER TABLE session DROP COLUMN context_cached", [])
            .unwrap();
        // And v12's, because a genuine v7 store never had it either: leaving this column would
        // make the v12 arm hit its idempotence check. v14's is NOT dropped here - sqlite refuses
        // `DROP COLUMN context_window`. v13's first: provider_choice before context_ledger.
        c.execute("ALTER TABLE session DROP COLUMN provider_choice", [])
            .unwrap();
        c.execute("ALTER TABLE session DROP COLUMN context_ledger", [])
            .unwrap();
        c.execute("UPDATE schema_version SET version = 7", [])
            .unwrap();
        assert!(
            c.query_row("SELECT context_tokens FROM session", [], |r| r
                .get::<_, Option<i64>>(0))
                .is_err(),
            "the fixture still has a context_tokens column, so it is not a v7 store"
        );
        assert!(
            c.query_row("SELECT context_ledger FROM session", [], |r| r
                .get::<_, Option<i64>>(0))
                .is_err(),
            "the fixture still has a context_ledger column, so the v12 ALTER is untested"
        );
    }

    let s = Store::open(&path).unwrap();
    let v: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION);
    // The migrated row reads as "no turn has finished since the column
    // existed", and a write after the migration comes back.
    let got = s.session("s-ctx").unwrap().expect("the v7 row survived");
    assert_eq!(got.context_tokens, None);
    // v12's column arrived with the same migration run, and is `None` on this
    // pre-existing row: unverifiable rather than zero, so the recovery refuses
    // the pair. See the v12 arm.
    assert_eq!(got.context_ledger, None);
    // v14's column arrived with the same run, and is `None` on a pre-existing row:
    // *nobody recorded one* - never the parent's window and never a guess. See the
    // v14 arm for why it is not backfilled.
    assert_eq!(got.context_window, None);
    s.set_window("s-ctx", Some(262_144)).unwrap();
    assert_eq!(
        s.session("s-ctx").unwrap().unwrap().context_window,
        Some(262_144)
    );

    s.set_context("s-ctx", Some(12_000), Some(11_000), Some(11_800))
        .unwrap();
    let got = s.session("s-ctx").unwrap().unwrap();
    assert_eq!(got.context_tokens, Some(12_000));
    assert_eq!(got.context_cached, Some(11_000));
    assert_eq!(got.context_ledger, Some(11_800));
}

/// A v13 store gains the window column - v14's arm, with a fixture of its own, because sqlite
/// refuses to drop `context_window`. A hand-written v13 `session` is the right fixture for an
/// additive arm, and the other tables are absent, so this reads through `connection()`.
#[test]
fn a_v13_store_gains_the_context_window_column() {
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v13");
    let path = path_dir.join("letibot-migrate-v13.db");

    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE session (
                     id    TEXT PRIMARY KEY,
                     title TEXT,
                     role  TEXT
                 );
                 INSERT INTO session (id, title, role) VALUES ('s-window', 'old', 'coder');
                 CREATE TABLE schema_version (version INTEGER);
                 INSERT INTO schema_version (version) VALUES (13);",
        )
        .unwrap();
        // Prove the fixture really is pre-v14, or the arm below is tested by nothing.
        assert!(
            c.query_row("SELECT context_window FROM session", [], |r| r
                .get::<_, Option<i64>>(0))
                .is_err(),
            "the fixture already has a context_window column, so it is not a v13 store"
        );
    }

    let s = Store::open(&path).unwrap();
    let v: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION, "the migration stamped the new version");

    // The column is there, and the row that predates it says *nobody recorded one*  -
    // never the parent window, and never a catalogue guess. See the v14 arm.
    let got: Option<i64> = s
        .connection()
        .query_row(
            "SELECT context_window FROM session WHERE id = 's-window'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(got, None);

    // And it is writeable through the API this column exists for.
    s.set_window("s-window", Some(262_144)).unwrap();
    let got: Option<i64> = s
        .connection()
        .query_row(
            "SELECT context_window FROM session WHERE id = 's-window'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(got, Some(262_144));

    // Reopening is a no-op rather than a second migration.
    drop(s);
    let s = Store::open(&path).unwrap();
    assert!(
        s.set_window("s-window", Some(1)).is_ok(),
        "a store already at the current version still answers a write"
    );
}

/// A v18 store gains the stood-down pair - v19's arm, in the v13 fixture's shape (additive arms
/// take hand-written DDL). What is asserted is what the arm DOES: the two columns appear, a row
/// written before them reads as *the guard has not fired*, and a pair written through the API comes back.
#[test]
fn a_v18_store_gains_the_stood_down_pair() {
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v18");
    let path = path_dir.join("letibot-migrate-v18.db");

    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE session (
                     id    TEXT PRIMARY KEY,
                     title TEXT,
                     role  TEXT
                 );
                 INSERT INTO session (id, title, role) VALUES ('s-stood', 'old', 'coder');
                 CREATE TABLE schema_version (version INTEGER);
                 INSERT INTO schema_version (version) VALUES (18);",
        )
        .unwrap();
        // Prove the fixture really is pre-v19, or the arm below is tested
        // by nothing.
        assert!(
            c.query_row("SELECT auto_compact_resident FROM session", [], |r| r
                .get::<_, Option<i64>>(0))
                .is_err(),
            "the fixture already has an auto_compact_resident column, so it is not a v18 store"
        );
    }

    let s = Store::open(&path).unwrap();
    let v: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION, "the migration stamped the new version");

    // Both columns are there, and the row that predates them says *the
    // guard has not fired* - which is not the same fact as `auto_compact`
    // being on, and is deliberately not backfilled.
    let (resident, after): (Option<i64>, Option<i64>) = s
        .connection()
        .query_row(
            "SELECT auto_compact_resident, auto_compact_after FROM session \
                 WHERE id = 's-stood'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((resident, after), (None, None));

    // And the pair is writeable through the API this column exists for.
    s.set_auto_compact_stood_down("s-stood", Some((1_849_499, 1_850_000)))
        .unwrap();
    let (resident, after): (Option<i64>, Option<i64>) = s
        .connection()
        .query_row(
            "SELECT auto_compact_resident, auto_compact_after FROM session \
                 WHERE id = 's-stood'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((resident, after), (Some(1_849_499), Some(1_850_000)));

    // Reopening is a no-op rather than a second migration.
    drop(s);
    let s = Store::open(&path).unwrap();
    assert!(
        s.set_auto_compact_stood_down("s-stood", None).is_ok(),
        "a store already at the current version still answers a write"
    );
}

/// A v20 store gains the frozen prefix's fingerprint - v21's arm, in the v13 fixture's shape. What
/// is asserted is what the arm DOES: the column appears, a row written before it reads `NULL` -
/// *nobody recorded one here* - and a fingerprint written through the API comes back.
#[test]
fn a_v20_store_gains_the_prefix_fingerprint_column() {
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v20");
    let path = path_dir.join("letibot-migrate-v20.db");

    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE session (
                     id    TEXT PRIMARY KEY,
                     title TEXT,
                     role  TEXT
                 );
                 INSERT INTO session (id, title, role) VALUES ('s-seated', 'old', 'coder');
                 CREATE TABLE schema_version (version INTEGER);
                 INSERT INTO schema_version (version) VALUES (20);",
        )
        .unwrap();
        // Prove the fixture really is pre-v21, or the arm below is tested by nothing.
        assert!(
            c.query_row("SELECT prefix_fingerprint FROM session", [], |r| r
                .get::<_, Option<String>>(0))
                .is_err(),
            "the fixture already has a prefix_fingerprint column, so it is not a v20 store"
        );
    }

    let s = Store::open(&path).unwrap();
    let v: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION, "the migration stamped the new version");

    let got: Option<String> = s
        .connection()
        .query_row(
            "SELECT prefix_fingerprint FROM session WHERE id = 's-seated'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        got, None,
        "a session seated before the column existed reads as unrecorded, which the \
             resume path answers by falling back to the session's own stable_prefix row \
             rather than by treating it as unchanged"
    );

    // And it is writeable through the API this column exists for.
    s.set_prefix_fingerprint("s-seated", "0123456789abcdef")
        .unwrap();
    let got: Option<String> = s
        .connection()
        .query_row(
            "SELECT prefix_fingerprint FROM session WHERE id = 's-seated'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(got.as_deref(), Some("0123456789abcdef"));
    // A session nobody has heard of is refused by name rather than silently doing
    // nothing - the rule every setter in this file follows.
    assert!(s.set_prefix_fingerprint("s-nobody", "x").is_err());

    // Reopening is a no-op rather than a second migration.
    drop(s);
    let s = Store::open(&path).unwrap();
    assert!(
        s.set_prefix_fingerprint("s-seated", "fedcba9876543210")
            .is_ok(),
        "a store already at the current version still answers a write"
    );
}

/// A v44 store gains the queued prompt's context column - v45's arm, in the v13 fixture's shape. A
/// column has no `IF NOT EXISTS`, so the arm asks first; a prompt queued before it must read as one
/// that carried no context rather than as a lost prompt.
#[test]
fn a_v45_file_with_no_prompt_journal_still_opens() {
    // A split set's `shared.db` at v45: the journal table lives in the project file.
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v45-shared");
    let path = path_dir.join("letibot-migrate-v45-shared.db");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, role TEXT,
                                   archived_ms INTEGER, archived_reason TEXT);
             CREATE TABLE schema_version (version INTEGER);
             INSERT INTO schema_version (version) VALUES (45);",
        )
        .unwrap();
    }
    let opened = Store::open(&path);
    let v: Option<i64> = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .ok();
    let _ = std::fs::remove_file(&path);
    assert!(opened.is_ok(), "{:?}", opened.err());
    assert_eq!(v, Some(SCHEMA_VERSION));
}

#[test]
fn a_v44_project_file_with_no_session_table_still_opens() {
    // A split set's project file at v44: `session` lives in `shared.db`.
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v44-project");
    let path = path_dir.join("letibot-migrate-v44-project.db");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE queued_prompt (
                 session_id TEXT NOT NULL, seq INTEGER NOT NULL, enqueued_ms INTEGER NOT NULL,
                 head_id TEXT NOT NULL, identity TEXT NOT NULL, client_request_id TEXT NOT NULL,
                 text TEXT NOT NULL, attachments_json TEXT NOT NULL,
                 PRIMARY KEY (session_id, seq));
             CREATE TABLE schema_version (version INTEGER);
             INSERT INTO schema_version (version) VALUES (44);",
        )
        .unwrap();
    }
    let opened = Store::open(&path);
    let c = rusqlite::Connection::open(&path).unwrap();
    let v: Option<i64> = c
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .ok();
    let col = c
        .query_row("SELECT context_json FROM queued_prompt", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .is_ok();
    drop(c);
    let _ = std::fs::remove_file(&path);
    assert!(opened.is_ok(), "{:?}", opened.err());
    assert_eq!(v, Some(SCHEMA_VERSION));
    assert!(col, "the v46 arm still reached the project file's journal");
}

/// A journal written before v53 reads as the operator's steers, and the columns then round-trip.
#[test]
fn a_v51_store_gains_the_prompt_sender_and_lane_columns() {
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v51");
    let path = path_dir.join("letibot-migrate-v51.db");
    {
        let s = Store::open(&path).unwrap();
        s.connection()
            .execute_batch(
                "ALTER TABLE queued_prompt DROP COLUMN from_who;
                 ALTER TABLE queued_prompt DROP COLUMN delivery;
                 INSERT INTO queued_prompt (session_id, seq, enqueued_ms, head_id, identity,
                     client_request_id, text, attachments_json)
                     VALUES ('s-old', 0, 7, 'tui', 'dead', 'c1', 'carry on', '[]');
                 UPDATE schema_version SET version = 51;",
            )
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    let got = s.queued_prompts("s-old").unwrap();
    assert_eq!(
        (got[0].from_who.as_str(), got[0].delivery.as_str()),
        ("", "")
    );
    let mut p = got[0].clone();
    p.from_who = "cc@rano".into();
    p.delivery = "queue".into();
    s.replace_queued_prompts("s-old", std::slice::from_ref(&p))
        .unwrap();
    assert_eq!(s.queued_prompts("s-old").unwrap(), vec![p]);
    drop(s);
    let _ = std::fs::remove_file(&path);
}

/// A journal written before v55 reads as prompts, and a queued skill load then round-trips.
#[test]
fn a_v53_store_gains_the_queued_skill_column() {
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v53");
    let path = path_dir.join("letibot-migrate-v53.db");
    {
        let s = Store::open(&path).unwrap();
        s.connection()
            .execute_batch(
                "ALTER TABLE queued_prompt DROP COLUMN skill;
                 INSERT INTO queued_prompt (session_id, seq, enqueued_ms, head_id, identity,
                     client_request_id, text, attachments_json)
                     VALUES ('s-old', 0, 7, 'tui', 'dead', 'c1', 'carry on', '[]');
                 UPDATE schema_version SET version = 53;",
            )
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    let got = s.queued_prompts("s-old").unwrap();
    assert_eq!(got[0].skill, "");
    let mut p = got[0].clone();
    p.skill = "pane-screenshot".into();
    p.text = String::new();
    s.replace_queued_prompts("s-old", std::slice::from_ref(&p))
        .unwrap();
    assert_eq!(s.queued_prompts("s-old").unwrap(), vec![p]);
    drop(s);
    let _ = std::fs::remove_file(&path);
}

/// A session written before v56 reads as nothing limited, and its limit state then round-trips.
#[test]
fn a_v55_store_gains_the_limit_state_column() {
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v55");
    let path = path_dir.join("letibot-migrate-v55.db");
    {
        let s = Store::open(&path).unwrap();
        let _ = seeded(&s);
        s.connection()
            .execute_batch(
                "ALTER TABLE session DROP COLUMN limit_state;
                 UPDATE schema_version SET version = 55;",
            )
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.limit_state("sess-1").unwrap(), None);
    s.set_limit_state("sess-1", Some("{\"park\":null}"))
        .unwrap();
    assert_eq!(
        s.limit_state("sess-1").unwrap().as_deref(),
        Some("{\"park\":null}")
    );
    s.set_limit_state("sess-1", None).unwrap();
    assert_eq!(s.limit_state("sess-1").unwrap(), None);
    assert!(s.set_limit_state("no-such", Some("{}")).is_err());
    drop(s);
    let _ = std::fs::remove_file(&path);
}

/// A session written before v80 has no turn cap of its own, and one it is given comes back.
#[test]
fn a_v79_store_gains_the_claude_turn_cap_column() {
    let dir = letibot_testenv::TempDir::new("letibot-migrate-v79");
    let path = dir.join("store.db");
    {
        let s = Store::open(&path).unwrap();
        let _ = seeded(&s);
        s.connection()
            .execute_batch(
                "ALTER TABLE session DROP COLUMN claude_max_turns;
                 UPDATE schema_version SET version = 79;",
            )
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.claude_max_turns("sess-1").unwrap(), None);
    s.set_claude_max_turns("sess-1", Some(40)).unwrap();
    assert_eq!(s.claude_max_turns("sess-1").unwrap(), Some(40));
    assert!(s.set_claude_max_turns("no-such", Some(1)).is_err());
}

/// A session written before v81 has no recorded placement, and one it is given comes back.
#[test]
fn a_v80_store_gains_the_placement_column() {
    let dir = letibot_testenv::TempDir::new("letibot-migrate-v80");
    let path = dir.join("store.db");
    {
        let s = Store::open(&path).unwrap();
        let _ = seeded(&s);
        s.connection()
            .execute_batch(
                "ALTER TABLE session DROP COLUMN placement;
                 UPDATE schema_version SET version = 80;",
            )
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.session_placement("sess-1").unwrap(), None);
    s.set_session_placement("sess-1", "host:lab2x1:vm").unwrap();
    assert_eq!(
        s.session_placement("sess-1").unwrap().as_deref(),
        Some("host:lab2x1:vm")
    );
    assert!(s.set_session_placement("no-such", "host").is_err());
}

/// A conversation written before v83 has no pinned late prompt, and one it is given comes back.
#[test]
fn a_v82_store_gains_the_late_pin_column() {
    let dir = letibot_testenv::TempDir::new("letibot-migrate-v82");
    let path = dir.join("store.db");
    let transcript;
    {
        let s = Store::open(&path).unwrap();
        let _ = seeded(&s);
        transcript = s.current_transcript_id("sess-1").unwrap().unwrap();
        s.connection()
            .execute_batch(
                "ALTER TABLE transcript DROP COLUMN late_pin;
                 UPDATE schema_version SET version = 82;",
            )
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.late_pin(&transcript).unwrap(), None);
    s.set_late_pin(&transcript, "{}").unwrap();
    assert_eq!(s.late_pin(&transcript).unwrap().as_deref(), Some("{}"));
    assert!(s.set_late_pin("no-such", "{}").is_err());
}

/// An owner written before v85 has no standing flag, and one it is given comes back. The flag is
/// what keeps the hard TTL from closing a monitor package, so a migration that left it out would
/// put every standing watch back under the bound it was started to escape.
#[test]
fn a_v84_store_gains_the_standing_column() {
    let dir = letibot_testenv::TempDir::new("letibot-migrate-v84");
    let path = dir.join("store.db");
    {
        let s = Store::open(&path).unwrap();
        let _ = seeded(&s);
        s.put_owner(&OwnerRow::live("s-old", OwnerKind::Package, None, 1_000))
            .expect("the owner");
        s.connection()
            .execute_batch(
                "ALTER TABLE owner DROP COLUMN standing;
                 UPDATE schema_version SET version = 84;",
            )
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    let back = s.owner("s-old").unwrap().expect("the row");
    assert!(
        !back.standing,
        "a row from before the column reads as bound, which is what it was"
    );
    let mut standing = back.clone();
    standing.standing = true;
    s.put_owner(&standing).expect("the standing write");
    assert!(s.owner("s-old").unwrap().unwrap().standing);
}

/// A session written before v77 reads as nothing owed to Claude Code, and the switch's mark then
/// round-trips: the fact exists precisely so that a restart between the switch and the turn that
/// pays for it does not lose it, and does not pay for it twice.
#[test]
fn a_v76_store_gains_the_claude_carry_column() {
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v76");
    let path = path_dir.join("letibot-migrate-v76.db");
    {
        let s = Store::open(&path).unwrap();
        let _ = seeded(&s);
        s.connection()
            .execute_batch(
                "ALTER TABLE session DROP COLUMN claude_carry_at;
                 UPDATE schema_version SET version = 76;",
            )
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.claude_carry_at("sess-1").unwrap(), None);
    s.set_claude_carry_at("sess-1", Some(1_798_000_000_000))
        .unwrap();
    assert_eq!(
        s.claude_carry_at("sess-1").unwrap(),
        Some(1_798_000_000_000)
    );
    s.set_claude_carry_at("sess-1", None).unwrap();
    assert_eq!(s.claude_carry_at("sess-1").unwrap(), None);
    assert!(s.set_claude_carry_at("no-such", Some(1)).is_err());
    drop(s);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_v44_store_gains_the_prompt_context_column() {
    let path_dir = letibot_testenv::TempDir::new("letibot-migrate-v44");
    let path = path_dir.join("letibot-migrate-v44.db");

    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE session (
                     id    TEXT PRIMARY KEY,
                     title TEXT,
                     role  TEXT
                 );
                 INSERT INTO session (id, title, role) VALUES ('s-queued', 'old', 'coder');
                 CREATE TABLE queued_prompt (
                     session_id        TEXT NOT NULL,
                     seq               INTEGER NOT NULL,
                     enqueued_ms       INTEGER NOT NULL,
                     head_id           TEXT NOT NULL,
                     identity          TEXT NOT NULL,
                     client_request_id TEXT NOT NULL,
                     text              TEXT NOT NULL,
                     attachments_json  TEXT NOT NULL,
                     PRIMARY KEY (session_id, seq)
                 );
                 INSERT INTO queued_prompt VALUES
                     ('s-queued', 0, 7, 'tui', 'dead', 'c1', 'carry on', '[]');
                 CREATE TABLE schema_version (version INTEGER);
                 INSERT INTO schema_version (version) VALUES (44);",
        )
        .unwrap();
        // Prove the fixture really is pre-v45, or the arm below is tested by nothing.
        assert!(
            c.query_row("SELECT context_json FROM queued_prompt", [], |r| r
                .get::<_, String>(0))
                .is_err(),
            "the fixture already has a context_json column, so it is not a v44 store"
        );
    }

    let s = Store::open(&path).unwrap();
    let v: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION, "the migration stamped the new version");

    let got = s.queued_prompts("s-queued").unwrap();
    assert_eq!(
        got.len(),
        1,
        "the prompt the migration found is still there"
    );
    assert_eq!(got[0].text, "carry on");
    assert_eq!(
        got[0].context_json, "",
        "a prompt queued before the column carried no editor context, which is what empty says"
    );

    // And what the column exists for round-trips: the journal put back after a kill keeps the
    // context, so a restarted daemon still sends what the operator was looking at.
    let wire = r#"{"origin":"rano","refs":[],"open":[],"ask":null,"outcomes":[]}"#;
    s.replace_queued_prompts(
        "s-queued",
        &[QueuedPrompt {
            enqueued_ms: 9,
            head_id: "tui".into(),
            identity: "dead".into(),
            client_request_id: "c2".into(),
            text: "and now this".into(),
            attachments_json: "[]".into(),
            context_json: wire.into(),
            from_who: String::new(),
            delivery: String::new(),
            skill: String::new(),
        }],
    )
    .unwrap();
    let got = s.queued_prompts("s-queued").unwrap();
    assert_eq!(got[0].context_json, wire);

    // Reopening is a no-op rather than a second migration: the arm must not try the ALTER twice.
    drop(s);
    let s = Store::open(&path).unwrap();
    assert_eq!(
        s.queued_prompts("s-queued").unwrap()[0].context_json,
        wire,
        "a store already at v45 still reads its queue"
    );
}

/// The guard's pair survives the daemon that decided it. The old write was `auto_compact = false`
/// in memory: it died with the process, so a restart re-armed the looping AND cleared the one fact
/// that explained a session that would not tidy itself. Closing and reopening proves the row is on disk.
#[test]
fn a_stood_down_compaction_survives_the_daemon_that_decided_it() {
    let dir = letibot_testenv::TempDir::new("letibot-stood");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sessions.db");

    // The pair at the wedge's own scale: a session compacted
    // 1,849,499 ledger tokens and the summary still stood within a
    // headroom of the 1,000,000-token plan.
    {
        let s = Store::open(&path).unwrap();
        s.put_session(&SessionRecord {
            id: "s-wedge".into(),
            title: Some("the wedged session".into()),
            model_id: "m".into(),
            dialect_sha: "sha".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
        s.set_auto_compact_stood_down("s-wedge", Some((1_849_499, 1_530_411)))
            .unwrap();
    }

    // The next daemon opens the same file and reads the finding.
    let s = Store::open(&path).unwrap();
    let got = s
        .session("s-wedge")
        .unwrap()
        .expect("the row survived the reopen");
    assert_eq!(
        got.auto_compact_stood_down,
        Some((1_849_499, 1_530_411)),
        "the pair comes back in the units it was taken in — LEDGER tokens, \
             because that is what the guard decided in"
    );

    // And a session the guard never fired on stays absent, which is a
    // different fact from a pair of zeros: `None` is *the guard has not
    // fired*, and the settings row keeps it apart from `--no-auto-compact`.
    s.put_session(&SessionRecord {
        id: "s-fresh".into(),
        title: None,
        model_id: "m".into(),
        dialect_sha: "sha".into(),
        workspace_root: "/w".into(),
        owner: "dead".into(),
        role: None,
        approvers: vec![],
        parent_session_id: None,
    })
    .unwrap();
    assert_eq!(
        s.session("s-fresh")
            .unwrap()
            .unwrap()
            .auto_compact_stood_down,
        None
    );
}

/// The provider a session was SWITCHED TO is a fact on the session row, and it round-trips -
/// `name`, `name/model`, `local`, and NULL for one that never chose. `None` says *no opinion, the
/// daemon's default stands*; `Some("local")` says *the local server, deliberately*.
#[test]
fn the_provider_choice_round_trips_with_its_four_spellings() {
    let s = store();
    let _ = seeded(&s);
    // Never switched: NULL, not the empty string - `set_title`'s own rule, so an
    // unset choice reads as an absence and not as a name that is blank.
    assert_eq!(s.provider_choice("sess-1").unwrap(), None);
    assert_eq!(s.session("sess-1").unwrap().unwrap().provider_choice, None);

    s.set_provider_choice("sess-1", Some("deepseek")).unwrap();
    assert_eq!(
        s.provider_choice("sess-1").unwrap().as_deref(),
        Some("deepseek")
    );
    s.set_provider_choice("sess-1", Some("glm-coding/glm-5.3"))
        .unwrap();
    // Also on the listing, which is what a resume reads.
    assert_eq!(
        s.session("sess-1")
            .unwrap()
            .unwrap()
            .provider_choice
            .as_deref(),
        Some("glm-coding/glm-5.3")
    );
    // The deliberate switch back is BY NAME, not NULL.
    s.set_provider_choice("sess-1", Some("local")).unwrap();
    assert_eq!(
        s.provider_choice("sess-1").unwrap().as_deref(),
        Some("local")
    );
    s.set_provider_choice("sess-1", None).unwrap();
    assert_eq!(s.provider_choice("sess-1").unwrap(), None);
    // And a session that does not exist is refused, not invented.
    assert!(s.set_provider_choice("no-such", Some("deepseek")).is_err());
}

/// The models a box last switched to, as the card's recent group reads them: one row per model,
/// the session used most recently first, and never more than the caller asked for. A session that
/// never chose contributes nothing, which is not the same as choosing `local`.
#[test]
fn the_recent_models_are_the_last_switches_newest_first_and_once_each() {
    let s = store();
    let prefix_id = s.put_stable_prefix(&prefix()).unwrap();
    let switch = |id: &str, choice: Option<&str>| {
        s.put_session(&SessionRecord {
            id: id.into(),
            title: Some(id.into()),
            model_id: "qwen".into(),
            dialect_sha: prefix_id.clone(),
            workspace_root: "/w".into(),
            owner: "deadtrickster".into(),
            role: None,
            approvers: vec!["deadtrickster".into()],
            parent_session_id: None,
        })
        .unwrap();
        if let Some(c) = choice {
            s.set_provider_choice(id, Some(c)).unwrap();
        }
        // A session's activity is its newest row, and these have none: the fallback is the moment it
        // was written, so two sessions written twice in one millisecond tie - wait for the clock to
        // tick rather than guess how long that takes.
        let now_ms = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        };
        let wrote_at = now_ms();
        crate::testing::wait_until("the clock's next millisecond", || now_ms() > wrote_at);
    };
    switch("recent-a", Some("deepseek/deepseek-flash"));
    switch("recent-b", Some("glm/glm-5.3"));
    // The same model again, and a session that never chose.
    switch("recent-c", Some("glm/glm-5.3"));
    switch("recent-d", None);
    switch("recent-e", Some("local"));

    assert_eq!(
        s.recent_models(10).unwrap(),
        vec![
            "local".to_string(),
            "glm/glm-5.3".to_string(),
            "deepseek/deepseek-flash".to_string()
        ],
        "the newest switch first, one row per model"
    );
    assert_eq!(
        s.recent_models(2).unwrap(),
        vec!["local".to_string(), "glm/glm-5.3".to_string()],
        "the list is capped at what was asked for"
    );
    assert!(s.recent_models(0).unwrap().is_empty());
}

/// A v12 store gains the column as NULL, which is exactly "never switched": a session recorded
/// before this column existed resumes on the daemon's own default. Walked back from a current store,
/// so the migration is exercised against rows that already exist rather than an empty file.
#[test]
fn a_v12_store_gains_the_provider_column_as_never_switched() {
    let path_dir = letibot_testenv::TempDir::new("letibot-v13");
    let path = path_dir.join("letibot-v13.db");

    {
        let s = Store::open(&path).unwrap();
        let _ = seeded(&s);
    }
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute("ALTER TABLE session DROP COLUMN provider_choice", [])
            .unwrap();
        c.execute("UPDATE schema_version SET version = 12", [])
            .unwrap();
    }

    let s = Store::open(&path).unwrap();
    assert_eq!(
        s.provider_choice("sess-1").unwrap(),
        None,
        "a session recorded before the column existed has no choice, and NULL says so"
    );
    // And the column is there to be written: the migration is not a no-op that
    // merely bumps the version.
    s.set_provider_choice("sess-1", Some("glm-coding/glm-5.3"))
        .unwrap();
    assert_eq!(
        s.provider_choice("sess-1").unwrap().as_deref(),
        Some("glm-coding/glm-5.3")
    );
}

#[test]
fn the_v8_migration_backfills_the_context_of_a_conversation_already_on_disk() {
    // The case that matters: a store being upgraded holds a conversation whose last turn finished
    // before the column existed. Without the backfill its row reads `NULL` - "no turn has finished" -
    // and an attaching head shows no context until the next turn.
    let path_dir = letibot_testenv::TempDir::new("letibot-backfill-v8");
    let path = path_dir.join("letibot-backfill-v8.db");

    {
        let s = Store::open(&path).unwrap();
        let (tr, _) = seeded(&s);
        // Two items: 2 tokens and 3 tokens. The prefix carries 4.
        let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
        let item = TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![letibot_transcript::UserPart::Text { text: "hi".into() }],
        };
        let row = ledger.append("it-0", &[10, 11]).unwrap().clone();
        s.append_item(&tr, 0, &item, &row, &[10, 11]).unwrap();
        let row = ledger.append("it-1", &[12, 13, 14]).unwrap().clone();
        s.append_item(&tr, 1, &item, &row, &[12, 13, 14]).unwrap();
    }
    {
        // Reverse the v8 step: the columns go away and the version says 7. The
        // conversation's rows stay, which is what the migration has to read.
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute("ALTER TABLE session DROP COLUMN context_tokens", [])
            .unwrap();
        c.execute("ALTER TABLE session DROP COLUMN context_cached", [])
            .unwrap();
        c.execute("UPDATE schema_version SET version = 7", [])
            .unwrap();
    }

    let s = Store::open(&path).unwrap();
    let got = s.session("sess-1").unwrap().expect("the row survived");
    // 4 (prefix) + 2 + 3 (items) = 9: the prompt the next round would send.
    assert_eq!(
        got.context_tokens,
        Some(9),
        "the backfill is the prefix plus the current transcript's items"
    );
    // The fraction of a prompt that was never sent is not a measurement.
    assert_eq!(got.context_cached, None);

    // A session with no transcript is not invented a number: the subquery
    // finds nothing and the row stays `NULL`.
    s.put_session(&SessionRecord {
        id: "s-empty".into(),
        title: None,
        model_id: "m".into(),
        dialect_sha: "sha".into(),
        workspace_root: "/w".into(),
        owner: "dead".into(),
        role: None,
        approvers: vec![],
        parent_session_id: None,
    })
    .unwrap();
    // Reopening must not backfill it: the column already exists, so the
    // `NULL` means "no turn has finished", not "needs a number".
    drop(s);
    let s = Store::open(&path).unwrap();
    let got = s.session("s-empty").unwrap().unwrap();
    assert_eq!(got.context_tokens, None, "no transcript, no number");
}

/// A row that waits on the operator survives the store, and the picker can find it. Both edges
/// round-trip tagged (`operator`, `answered`), a row written before they existed still loads, and
/// `sessions_waiting_on_operator` counts only OPEN rows with an unanswered question.
#[test]
fn an_operator_question_round_trips_and_the_store_counts_who_is_waiting() {
    let s = store();
    let _seeded = seeded(&s);
    for id in ["waits", "quiet"] {
        s.put_session(&SessionRecord {
            id: id.into(),
            title: None,
            model_id: "qwen".into(),
            dialect_sha: "sha".into(),
            workspace_root: "/w".into(),
            owner: "deadtrickster".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
    }
    let row = |content: &str, status: TodoStatus, needs: Vec<TodoNeed>| TodoItem {
        content: content.into(),
        status,
        by: TodoBy::Model,
        when: None,
        needs,
        priority: None,
        raised_by: None,
    };
    let asked = TodoNeed::Operator {
        question: "which db?".into(),
        options: vec!["postgres".into(), "sqlite".into()],
    };
    let answered = TodoNeed::Answered {
        question: "which db?".into(),
        reply: "the operator chose \"postgres\"".into(),
        ask: None,
    };
    s.put_todos(
        "waits",
        &[
            row("deploy", TodoStatus::Pending, vec![asked.clone()]),
            row("done already", TodoStatus::Completed, vec![asked.clone()]),
            row("answered", TodoStatus::Pending, vec![answered.clone()]),
        ],
    )
    .unwrap();
    s.put_todos(
        "quiet",
        &[row("answered", TodoStatus::Pending, vec![answered.clone()])],
    )
    .unwrap();
    let back = s.todos("waits").unwrap();
    assert_eq!(back[0].needs, vec![asked]);
    assert_eq!(back[2].needs, vec![answered]);
    let waiting = s.sessions_waiting_on_operator().unwrap();
    assert_eq!(waiting.get("waits"), Some(&1));
    assert!(!waiting.contains_key("quiet"));
    assert_eq!(operator_asks(&back).len(), 1);
}

/// Both sides of one ask survive the store: the asker's edge and the row on the target's board
/// that says the question is owed. The settled form keeps the room's id, and an `answered` edge
/// written before that field existed reads back with none - which is every row already on a board.
#[test]
fn an_ask_and_an_owed_edge_round_trip_and_an_old_answer_reads() {
    let s = store();
    let _seeded = seeded(&s);
    let row = |content: &str, needs: Vec<TodoNeed>| TodoItem {
        content: content.into(),
        status: TodoStatus::Pending,
        by: TodoBy::Model,
        when: None,
        needs,
        priority: None,
        raised_by: None,
    };
    let ask = TodoNeed::Ask {
        ask: 4211,
        of: "serenedb".into(),
        room: "host".into(),
        question: "which port?".into(),
    };
    let owed = TodoNeed::Owed { ask: 4211 };
    let settled = TodoNeed::Answered {
        question: "which port?".into(),
        reply: "`serenedb` answered: 5433".into(),
        ask: Some(4211),
    };
    s.put_todos(
        "sess-1",
        &[
            row("wire the port", vec![ask.clone(), settled.clone()]),
            row("answer arango", vec![owed.clone()]),
        ],
    )
    .unwrap();
    let back = s.todos("sess-1").unwrap();
    assert_eq!(back[0].needs, vec![ask, settled.clone()]);
    assert_eq!(back[1].needs, vec![owed]);

    // The tagged spelling is what a reader of the raw column sees, so the two sides of one ask
    // are told apart there rather than guessed at from the payload.
    let raw: String = s
        .conn()
        .query_row(
            "SELECT todos_json FROM todo WHERE session_id = ?1",
            params!["sess-1"],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        raw.contains(r#"{"kind":"ask","ask":4211,"of":"serenedb","room":"host""#),
        "an ask is its own kind on the wire between this crate and `sqlite3`: {raw}"
    );
    assert!(
        raw.contains(r#"{"kind":"owed","ask":4211}"#),
        "and the row on the other board holds the same id under its own kind: {raw}"
    );

    // A row an older build wrote: an answer with no `ask` at all. The same board, overwritten -
    // what is being read is the column's shape, not a second session.
    s.conn()
        .execute(
            "INSERT INTO todo (session_id, todos_json, updated_ms) VALUES (?1, ?2, 0) \
             ON CONFLICT(session_id) DO UPDATE SET todos_json = ?2",
            params![
                "sess-1",
                r#"[{"content":"deploy","status":"pending","by":"model","when":null,
                     "needs":[{"kind":"answered","question":"which db?","reply":"postgres"}]}]"#
            ],
        )
        .unwrap();
    let back = s.todos("sess-1").unwrap();
    assert_eq!(
        back[0].needs,
        vec![TodoNeed::Answered {
            question: "which db?".into(),
            reply: "postgres".into(),
            ask: None,
        }],
        "an operator's answer written before asks existed still reads, with no room id"
    );
}

/// A `n`-row run continuing `ledger`, as [`Store::append_items`] takes it.
fn rows_for(
    ledger: &mut TokenLedger,
    from: usize,
    n: usize,
) -> Vec<(TranscriptItem, LedgerRow, Vec<TokenId>)> {
    (from..from + n)
        .map(|i| {
            let toks: Vec<TokenId> = (0..32).map(|t| (i * 32 + t) as TokenId).collect();
            let row = ledger.append(&format!("it-{i}"), &toks).unwrap().clone();
            let item = TranscriptItem::Assistant {
                text: format!("row {i}"),
                tool_calls: vec![],
                truncated: false,
            };
            (item, row, toks)
        })
        .collect()
}

fn borrowed(
    rows: &[(TranscriptItem, LedgerRow, Vec<TokenId>)],
) -> Vec<(&TranscriptItem, &LedgerRow, &[TokenId])> {
    rows.iter().map(|(i, r, t)| (i, r, t.as_slice())).collect()
}

/// A run of rows lands whole or not at all, and the triggers still check every row. `append_items`
/// must refuse exactly what the single form refuses, and for the WHOLE run: a chunk that half-landed
/// would leave the harness's `persisted` count disagreeing with the store.
#[test]
fn a_run_of_rows_lands_whole_or_not_at_all() {
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let first = rows_for(&mut ledger, 0, 10);
    s.append_items(&tr, 0, borrowed(&first)).unwrap();
    assert_eq!(s.item_count(&tr).unwrap(), 10);

    // A run whose fourth row leaves a hole in the token stream.
    let good = rows_for(&mut ledger, 10, 6);
    let mut bad = good.clone();
    bad[3].1.tok_offset += 7;
    assert!(s.append_items(&tr, 10, borrowed(&bad)).is_err());
    assert_eq!(
        s.item_count(&tr).unwrap(),
        10,
        "none of the refused run's rows landed, not even the three before the bad one"
    );

    // A run at a seq that skips is refused too.
    assert!(s.append_items(&tr, 11, borrowed(&good)).is_err());
    assert_eq!(s.item_count(&tr).unwrap(), 10);

    // And the good continuation lands, readable as the rows it wrote.
    s.append_items(&tr, 10, borrowed(&good)).unwrap();
    let back = s.load_transcript(&tr).unwrap();
    assert_eq!(back.items.len(), 16);
    assert_eq!(back.items[15].1, good[5].1);
    assert_eq!(back.items[15].2, good[5].2);
    // The connection is not left inside a transaction.
    assert!(s.connection().is_autocommit());
}

/// A row is written at the clock its announcement carried, not at the moment the write landed: a
/// reader replaying it then dates it when it happened, the way a live reader that saw the
/// announcement dated it. A row the caller gives no clock - past the end of the slice, or a slice
/// with none - is written at now.
#[test]
fn a_row_keeps_the_clock_it_was_announced_at() {
    let s = store();
    let (tr, _) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let rows = rows_for(&mut ledger, 0, 3);
    let announced = [1_700_000_000_111u64, 1_700_000_000_222];
    let before = letibot_metrics::now_ms() as i64;
    s.append_items_delivering(
        &tr,
        0,
        borrowed(&rows),
        Landing {
            at: &announced,
            ..Landing::default()
        },
    )
    .unwrap();
    let after = letibot_metrics::now_ms() as i64;
    assert_eq!(s.item_created_at(&tr, 0).unwrap(), Some(1_700_000_000_111));
    assert_eq!(s.item_created_at(&tr, 1).unwrap(), Some(1_700_000_000_222));
    let third = s.item_created_at(&tr, 2).unwrap().expect("a clock");
    assert!(
        (before..=after).contains(&third),
        "a row with no clock of its own is written at now: {third} not in {before}..={after}"
    );
}

/// Under a competing writer, one autocommit `INSERT` per row is one trip each for the file's write
/// lock, and a re-seat takes minutes; a run per transaction does not. Trips are asserted, not time.
#[test]
fn a_run_takes_the_write_lock_once_per_chunk_not_once_per_row() {
    let path_dir = letibot_testenv::TempDir::new("letibot-append-commits");
    let path = path_dir.join("letibot-append-commits.db");
    let s = Store::open(&path).unwrap();
    let (tr, prefix_id) = seeded(&s);
    s.put_transcript("tr-2", "sess-1", &prefix_id).unwrap();
    // Every commit on this connection, counted: each is one trip for the write lock.
    let commits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let commits = commits.clone();
        // A hook that did not install makes every count below zero, which the assertions would
        // read as *this batching beats that one* - so the failure is named here instead.
        s.connection()
            .commit_hook(Some(move || {
                commits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                false
            }))
            .expect("the commit hook installs");
    }
    let count = || commits.load(std::sync::atomic::Ordering::Relaxed);

    const N: usize = 200;
    let mut one = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let rows = rows_for(&mut one, 0, N);
    let before = count();
    for (i, (item, row, toks)) in rows.iter().enumerate() {
        s.append_item(&tr, i as u32, item, row, toks).unwrap();
    }
    let one_by_one = count() - before;

    let mut run = TokenLedger::new("tr-2", &[1, 2, 3, 4]).unwrap();
    let rows = rows_for(&mut run, 0, N);
    let before = count();
    for (k, chunk) in borrowed(&rows).chunks(Store::APPEND_CHUNK).enumerate() {
        s.append_items(
            "tr-2",
            (k * Store::APPEND_CHUNK) as u32,
            chunk.iter().copied(),
        )
        .unwrap();
    }
    let in_runs = count() - before;

    assert_eq!(s.item_count(&tr).unwrap(), N as u32);
    assert_eq!(s.item_count("tr-2").unwrap(), N as u32);
    assert!(
        one_by_one >= N,
        "the premise: a row per transaction ({one_by_one} commits for {N} rows)"
    );
    assert_eq!(
        in_runs,
        N.div_ceil(Store::APPEND_CHUNK),
        "the run form must not pay the lock per row: {in_runs} commits for {N} rows"
    );
}

/// The round's context row rides the round's last chunk: one commit, not two. The pair is read
/// back whole, and a session row that is not there does not refuse the rows.
#[test]
fn the_context_row_rides_the_rows_commit() {
    let s = store();
    let (tr, _) = seeded(&s);
    let commits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let commits = commits.clone();
        s.connection()
            .commit_hook(Some(move || {
                commits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                false
            }))
            .expect("the commit hook installs");
    }
    let count = || commits.load(std::sync::atomic::Ordering::Relaxed);

    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let rows = rows_for(&mut ledger, 0, 3);
    let before = count();
    s.append_items_with_context(
        &tr,
        0,
        borrowed(&rows),
        Some(("sess-1", Some(900), Some(400), Some(77))),
    )
    .unwrap();
    assert_eq!(count() - before, 1, "rows and context are one commit");
    let row = s.session("sess-1").unwrap().unwrap();
    assert_eq!(
        (row.context_tokens, row.context_cached, row.context_ledger),
        (Some(900), Some(400), Some(77))
    );

    let more = rows_for(&mut ledger, 3, 2);
    s.append_items_with_context(
        &tr,
        3,
        borrowed(&more),
        Some(("no-such-session", Some(1), None, None)),
    )
    .unwrap();
    assert_eq!(s.item_count(&tr).unwrap(), 5);
}

fn job_store(tag: &str) -> (letibot_testenv::TempDir, Store) {
    let dir = letibot_testenv::TempDir::new(&format!("letibot-jobs-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sessions.db");
    let s = Store::open(&path).expect("a store");
    for id in ["s-a", "s-b"] {
        s.put_session(&SessionRecord {
            id: id.into(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "sha".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
    }
    (dir, s)
}

fn job_row(handle: &str, state: &str) -> JobRecord {
    JobRecord {
        handle: handle.into(),
        command: "cargo test".into(),
        how: "asked".into(),
        state: state.into(),
        produced: 0,
        elapsed_ms: 10,
        redirect: None,
    }
}

/// A job that ended and was never delivered is found again by the next daemon - and
/// one that was delivered, or is still `running`, is not. A settlement written AFTER the delivery
/// (the watcher and the reader race) does not take the delivery back.
#[test]
fn a_settled_job_nobody_was_told_about_is_found_and_a_delivered_one_is_not() {
    let (dir, s) = job_store("undelivered");
    s.put_job("s-a", &job_row("j1", "running")).unwrap();
    s.put_job("s-a", &job_row("j2", "running")).unwrap();
    s.put_job("s-a", &job_row("j3", "running")).unwrap();
    s.put_job("s-a", &job_row("j1", "exited 0")).unwrap();
    s.put_job("s-a", &job_row("j2", "exited 1")).unwrap();
    s.deliver_job("s-a", "j2").unwrap();
    s.put_job("s-a", &job_row("j2", "exited 1")).unwrap();
    let left: Vec<String> = s
        .undelivered_jobs("s-a")
        .unwrap()
        .into_iter()
        .map(|j| j.handle)
        .collect();
    assert_eq!(left, vec!["j1".to_string()], "only j1 ended untold");
    assert!(s.undelivered_jobs("s-b").unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The highest `jN` across every session is what a daemon seeds its counter above, so
/// a handle minted after a restart cannot be one a session already has.
#[test]
fn the_highest_job_number_is_read_across_sessions() {
    let (dir, s) = job_store("maxjob");
    assert_eq!(s.max_job_number().unwrap(), 0, "an empty store");
    s.put_job("s-a", &job_row("j9", "exited 0")).unwrap();
    s.put_job("s-b", &job_row("j41", "running")).unwrap();
    s.put_job("s-b", &job_row("j100", "exited 0")).unwrap();
    // Not a counter's handle: a subagent's, or a name.
    s.put_job("s-b", &job_row("s-1-sub", "exited 0")).unwrap();
    s.put_job("s-b", &job_row("jx", "exited 0")).unwrap();
    assert_eq!(s.max_job_number().unwrap(), 100);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A v27 store gains `job.delivered`, and its existing rows read as delivered - this build
/// cannot know which endings those daemons told, and re-announcing all of them would bury the one
/// that matters. A row written after the migration starts undelivered.
#[test]
fn a_v27_store_is_migrated_and_its_old_jobs_count_as_delivered() {
    let (dir, s) = job_store("v27");
    let path = dir.join("sessions.db");
    s.put_job("s-a", &job_row("j1", "exited 0")).unwrap();
    drop(s);
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute("ALTER TABLE job DROP COLUMN delivered", [])
            .unwrap();
        c.execute("UPDATE schema_version SET version = 27", [])
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    let v: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION);
    assert!(
        s.undelivered_jobs("s-a").unwrap().is_empty(),
        "a job from before the column was re-announced"
    );
    s.put_job("s-a", &job_row("j2", "exited 0")).unwrap();
    assert_eq!(s.undelivered_jobs("s-a").unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An unsealed fork is not the session's conversation; a sealed one is. A daemon that
/// dies while a fork's rows are being written resumes onto the parent, whole, rather than onto the
/// part of the fork that had been written.
#[test]
fn an_unsealed_fork_is_not_current_until_it_is_sealed() {
    let s = store();
    let (tr, prefix_id) = seeded(&s);
    s.put_fork_unsealed("tr-2", "sess-1", &prefix_id, &tr, 1)
        .unwrap();
    assert_eq!(
        s.current_transcript_id("sess-1").unwrap().as_deref(),
        Some(tr.as_str()),
        "a fork whose rows are not all stored must not be what a resume opens"
    );
    assert_eq!(
        s.session("sess-1").unwrap().unwrap().id,
        "sess-1",
        "the session row still reads"
    );
    s.seal_transcript("tr-2").unwrap();
    assert_eq!(
        s.current_transcript_id("sess-1").unwrap().as_deref(),
        Some("tr-2"),
        "sealed, the fork is the conversation"
    );
    assert!(s.seal_transcript("nope").is_err());
}

/// A row that does not start where the transcript's prefix ends is refused - the assertion the
/// insert trigger cannot make for `seq` 0. `s-gatekeeper#t0` was seated under a 24,407-token prefix,
/// and a newer daemon appended fourteen rows starting at 32162; no resume has rebuilt it since.
#[test]
fn a_first_row_that_does_not_start_after_the_prefix_is_refused() {
    let s = store();
    let (tr, _) = seeded(&s);
    let item = TranscriptItem::Assistant {
        text: "x".into(),
        tool_calls: vec![],
        truncated: false,
    };
    let toks = vec![5u32, 6];
    // The prefix is four tokens long, so row 0 starts at 4 and nowhere else.
    for wrong in [0u32, 3, 5, 32162] {
        let row = LedgerRow {
            item_id: "a".into(),
            tok_offset: wrong,
            tok_len: 2,
            h_k: [7; 32],
        };
        let err = s
            .append_item(&tr, 0, &item, &row, &toks)
            .expect_err("a row at the wrong offset must be refused");
        let said = err.to_string();
        assert!(
            said.contains(&format!("would start at token {wrong}")),
            "the refusal must name the offset it was given: {said}"
        );
        assert!(
            said.contains("ends: 4"),
            "and the one the store requires: {said}"
        );
        assert_eq!(s.item_count(&tr).unwrap(), 0, "nothing was written");
    }

    // The batched form is the same assertion once for the run - `Harness::persist`'s path.
    let row = LedgerRow {
        item_id: "b".into(),
        tok_offset: 9,
        tok_len: 2,
        h_k: [8; 32],
    };
    let err = s
        .append_items(&tr, 9, [(&item, &row, toks.as_slice())])
        .expect_err("a run that starts anywhere else is refused too");
    assert!(err.to_string().contains("ends: 4"), "{err}");
    assert_eq!(s.item_count(&tr).unwrap(), 0);

    // And the honest row lands, as many times as the prefix and the rows so far allow.
    let good = LedgerRow {
        item_id: "c".into(),
        tok_offset: 4,
        tok_len: 2,
        h_k: [9; 32],
    };
    s.append_item(&tr, 0, &item, &good, &toks).unwrap();
    let after = LedgerRow {
        item_id: "d".into(),
        tok_offset: 6,
        tok_len: 2,
        h_k: [10; 32],
    };
    s.append_item(&tr, 1, &item, &after, &toks).unwrap();
    assert_eq!(s.item_count(&tr).unwrap(), 2);
}

/// An empty transcript is re-seated; one with rows is refused, because those rows speak the prefix
/// they were written under. The first half is what `Harness::open` does to a transcript an older
/// build seated and nobody has written to - the second is the guard that makes it safe.
#[test]
fn a_transcript_is_reseated_only_while_it_holds_no_rows() {
    let s = store();
    let (tr, old) = seeded(&s);
    let mut other = prefix();
    other.system = "a newer build's prompt".into();
    other.tokens = vec![9u32; 12];
    other.h_init = hash_tokens(&other.tokens);
    let new = s.put_stable_prefix(&other).unwrap();

    assert_eq!(s.transcript_prefix_id(&tr).unwrap().as_deref(), Some(&*old));
    assert_eq!(s.stable_prefix_ids_of_len(12).unwrap(), vec![new.clone()]);
    assert!(
        s.stable_prefix_ids_of_len(4).unwrap().contains(&old),
        "the four-token prefix is one of the four-token answers"
    );

    s.set_transcript_prefix(&tr, &new).unwrap();
    assert_eq!(s.transcript_prefix_id(&tr).unwrap().as_deref(), Some(&*new));

    // Now it has a row, and the same call must refuse rather than make that row unreadable.
    let item = TranscriptItem::Assistant {
        text: "x".into(),
        tool_calls: vec![],
        truncated: false,
    };
    let toks = vec![5u32, 6, 7];
    let row = LedgerRow {
        item_id: "a".into(),
        // Twelve tokens of prefix now, which is also what the anchor requires.
        tok_offset: 12,
        tok_len: 3,
        h_k: [1; 32],
    };
    s.append_item(&tr, 0, &item, &row, &toks).unwrap();
    let err = s
        .set_transcript_prefix(&tr, &old)
        .expect_err("a transcript with rows must not have its prefix moved");
    assert!(err.to_string().contains("holds 1 row(s)"), "{err}");
    assert_eq!(s.transcript_prefix_id(&tr).unwrap().as_deref(), Some(&*new));

    // An unknown transcript is `NotFound`, not a silent success.
    assert!(s.set_transcript_prefix("no-such", &new).is_err());
    assert_eq!(s.transcript_prefix_id("no-such").unwrap(), None);
}

/// The reader floor - a build older than its store, kept working when the newer schema only
/// added things and refused by name when it did not. See `store/floor.rs`.
mod reader_floor {
    use super::*;

    /// A store file of this test's own, removed when it drops. The house pattern in this file is
    /// four lines of temp path plus a `Clean` guard per test; one struct is enough here.
    struct TempDb(
        std::path::PathBuf,
        #[expect(dead_code, reason = "held for its drop, which removes the file")]
        letibot_testenv::TempDir,
    );

    impl TempDb {
        fn new(tag: &str) -> TempDb {
            let dir = letibot_testenv::TempDir::new(&format!("letibot-floor-{tag}"));
            TempDb(dir.join("store.db"), dir)
        }
    }

    /// The version the file carries, read on a connection of its own - so what is asserted is what
    /// is ON DISK, not what this build's `Store` believes.
    fn version_of(path: &std::path::Path) -> i64 {
        rusqlite::Connection::open(path)
            .unwrap()
            .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
            .unwrap()
    }

    /// What a fresh store's floor is: the newest arm that breaks a reader.
    fn floor_now() -> Option<i64> {
        Some(reader_floor_for(SCHEMA_VERSION))
    }

    /// The floor the file records, or `None` when it records none.
    fn floor_of(path: &std::path::Path) -> Option<i64> {
        rusqlite::Connection::open(path)
            .unwrap()
            .query_row("SELECT min_reader FROM schema_reader_floor", [], |r| {
                r.get(0)
            })
            .optional()
            .unwrap()
    }

    /// A store one version ahead of this build, migrated additively - the state a daemon from
    /// before a nullable column opens. The bump is a real `ALTER TABLE … ADD COLUMN`, the version
    /// raised, the floor left where it was: nothing written here is anything this build reads.
    fn bump_additively(path: &std::path::Path) {
        let c = rusqlite::Connection::open(path).unwrap();
        c.execute("ALTER TABLE session ADD COLUMN newer_only TEXT", [])
            .unwrap();
        c.execute(
            "UPDATE schema_version SET version = ?1",
            params![SCHEMA_VERSION + 1],
        )
        .unwrap();
    }

    /// The arithmetic, and the numbers this tree actually carries. A store at 37 is readable by
    /// anything that knows 37 and by nothing older, because v37 is where a transcript row took a kind
    /// a younger reader cannot deserialize.
    #[test]
    fn the_floor_is_the_newest_breaking_arm_at_or_below_the_version() {
        assert_eq!(reader_floor_for(FIRST_SCHEMA), FIRST_SCHEMA);
        assert_eq!(
            reader_floor_for(22),
            FIRST_SCHEMA,
            "nothing below 23 broke a reader"
        );
        assert_eq!(reader_floor_for(23), 23, "the arm that cleared the queue");
        assert_eq!(
            reader_floor_for(24),
            24,
            "the arm that took the tables away"
        );
        assert_eq!(
            reader_floor_for(36),
            24,
            "the versions between the two breaking arms leave it where it was"
        );
        assert_eq!(
            reader_floor_for(SCHEMA_VERSION),
            37,
            "the notice row a younger reader cannot read"
        );
        assert_eq!(
            reader_floor_for(SCHEMA_VERSION + 1),
            37,
            "a version this build has never seen cannot raise the floor it knows"
        );
    }

    /// Every arm of `migrate_from` declares itself, and the declaration covers every arm. This
    /// reads the source rather than a list kept in step by hand, because the failure it catches is a
    /// migration written by somebody who did not know this file exists. Both directions matter.
    #[test]
    fn every_migration_arm_declares_whether_it_breaks_a_reader() {
        let src = include_str!("../store.rs");
        let mut arms: Vec<i64> = Vec::new();
        for line in src.lines() {
            let Some(rest) = line.trim_start().strip_prefix("if from < ") else {
                continue;
            };
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            assert!(
                !digits.is_empty(),
                "an arm whose number does not parse: {line}"
            );
            arms.push(digits.parse().unwrap());
        }
        let declared: Vec<i64> = READER_ARMS.iter().map(|(v, _)| *v).collect();
        // Sorted, because the arms are not written in order: 19, 20 and 21 arrived out of
        // sequence and stay where they landed (each says why), so the sequence is not the claim  -
        // the SET of arms is.
        let mut sorted_arms = arms.clone();
        sorted_arms.sort_unstable();
        let mut sorted_declared = declared.clone();
        sorted_declared.sort_unstable();
        assert_eq!(
            sorted_arms, sorted_declared,
            "every `if from < N` arm needs one row in `READER_ARMS` — and a row with no arm is a \
             version this build claims to migrate and does not"
        );
        assert_eq!(
            arms.last().copied(),
            Some(SCHEMA_VERSION),
            "the last arm is the version this build stamps"
        );
        assert_eq!(
            arms.len(),
            (SCHEMA_VERSION - FIRST_SCHEMA) as usize,
            "no gap: every version from 2 to SCHEMA_VERSION has an arm"
        );
    }

    /// A store ahead of this build, migrated additively, OPENS - and says so. A nullable column bumps the
    /// version, and an older daemon must not refuse a store it can read.
    #[test]
    fn a_store_one_version_ahead_opens_when_its_floor_allows_it() {
        let db = TempDb::new("ahead");
        {
            let s = Store::open(&db.0).unwrap();
            assert_eq!(
                s.newer_store(),
                None,
                "a store this build wrote is not newer"
            );
            let (tr, _) = seeded(&s);
            assert_eq!(
                s.session("sess-1")
                    .unwrap()
                    .unwrap()
                    .transcript_id
                    .as_deref(),
                Some(&*tr)
            );
        }
        assert_eq!(floor_of(&db.0), floor_now());
        bump_additively(&db.0);
        let ahead = SCHEMA_VERSION + 1;

        let s = Store::open(&db.0).expect("an additive schema ahead of this build must open");
        let newer = s.newer_store().expect("the daemon has to be told");
        assert_eq!(newer.found, ahead);
        assert_eq!(newer.known, SCHEMA_VERSION);
        assert_eq!(
            newer.sentence(),
            format!(
                "a newer build (schema {ahead}) wrote this store; this one (schema \
                 {SCHEMA_VERSION}) reads it (floor {}) - install the newer build to clear this",
                newer.floor
            )
        );
        assert!(newer.floor <= SCHEMA_VERSION, "{newer:?}");
        assert!(
            !newer.sentence().contains("restart"),
            "{}",
            newer.sentence()
        );

        // It is a store this build can USE, not a read-only courtesy: the rows are there and a
        // write lands.
        assert!(s.session("sess-1").unwrap().is_some(), "the old session");
        s.set_title("sess-1", "renamed by an older build").unwrap();
        assert_eq!(
            s.session("sess-1").unwrap().unwrap().title.as_deref(),
            Some("renamed by an older build")
        );

        // And nothing of the newer build's was overwritten: the version it stamped is still
        // there, and the floor is still the one its migrations declared.
        assert_eq!(version_of(&db.0), ahead);
        assert_eq!(floor_of(&db.0), floor_now());
    }

    /// A store whose floor is above this build is REFUSED, and the message names the fix. The floor
    /// is the newer build's declaration that it changed something an older reader reads; what a person
    /// is owed is not a version comparison but the command that fixes it.
    #[test]
    fn a_store_whose_floor_is_above_this_build_is_refused_naming_the_fix() {
        let db = TempDb::new("floor");
        Store::open(&db.0).unwrap();
        let ahead = SCHEMA_VERSION + 2;
        let needed = SCHEMA_VERSION + 1;
        {
            let c = rusqlite::Connection::open(&db.0).unwrap();
            c.execute("UPDATE schema_version SET version = ?1", params![ahead])
                .unwrap();
            c.execute(
                "UPDATE schema_reader_floor SET min_reader = ?1 WHERE only_row = 1",
                params![needed],
            )
            .unwrap();
        }

        let err = Store::open(&db.0)
            .err()
            .expect("a store that needs a newer reader");
        let said = err.to_string();
        assert!(
            said.contains(&format!(
                "store schema is version {ahead}; this build knows {SCHEMA_VERSION}"
            )),
            "{said}"
        );
        assert!(
            said.contains(&format!("the store needs a reader of at least {needed}")),
            "{said}"
        );
        assert!(
            said.contains("restart this daemon from a current build: letibot --stop"),
            "{said}"
        );
        // A lower build never stamps its own version over a higher one, and does not lower a
        // floor it is not fit to read.
        assert_eq!(version_of(&db.0), ahead);
        assert_eq!(floor_of(&db.0), Some(needed));
    }

    /// A store ahead of this build that records no floor is refused too, and says which of the two
    /// facts it is: this build cannot tell whether the newer schema is additive. It fails closed on
    /// purpose: *nobody said* is not *it was safe*.
    #[test]
    fn a_store_ahead_with_no_floor_record_is_refused() {
        let db = TempDb::new("nofloor");
        Store::open(&db.0).unwrap();
        {
            let c = rusqlite::Connection::open(&db.0).unwrap();
            c.execute(
                "UPDATE schema_version SET version = ?1",
                params![SCHEMA_VERSION + 1],
            )
            .unwrap();
            c.execute("DROP TABLE schema_reader_floor", []).unwrap();
        }

        let err = Store::open(&db.0)
            .err()
            .expect("a store with no floor to compare");
        let said = err.to_string();
        assert!(
            said.contains("records no reader floor to compare against"),
            "{said}"
        );
        assert!(
            said.contains("restart this daemon from a current build: letibot --stop"),
            "{said}"
        );
        assert_eq!(version_of(&db.0), SCHEMA_VERSION + 1);
    }

    /// The two ordinary opens did not change: a store at this build's version opens saying
    /// nothing, and one behind it migrates up as it always did - and now gains a floor.
    #[test]
    fn a_store_at_this_version_or_behind_is_opened_exactly_as_before() {
        let db = TempDb::new("same");
        Store::open(&db.0).unwrap();
        assert_eq!(version_of(&db.0), SCHEMA_VERSION);
        assert_eq!(floor_of(&db.0), floor_now(), "a fresh store's floor");
        // A second open at the same version: nothing to do, nothing said, nothing written.
        {
            let s = Store::open(&db.0).unwrap();
            assert_eq!(s.newer_store(), None);
        }
        assert_eq!(version_of(&db.0), SCHEMA_VERSION);

        // Now the same store walked back to a version behind this build, the way every fixture in
        // this file does it - a dropped column and a lowered version - and with the floor table
        // gone, which is what a store from before this change looks like.
        {
            let c = rusqlite::Connection::open(&db.0).unwrap();
            c.execute("ALTER TABLE session DROP COLUMN origin", [])
                .unwrap();
            c.execute("UPDATE schema_version SET version = 20", [])
                .unwrap();
            c.execute("DROP TABLE schema_reader_floor", []).unwrap();
        }
        let s = Store::open(&db.0).expect("a store behind this build migrates up");
        assert_eq!(s.newer_store(), None, "a migrated store is not a newer one");
        assert_eq!(version_of(&db.0), SCHEMA_VERSION);
        assert_eq!(
            floor_of(&db.0),
            floor_now(),
            "the migration records the floor it moved the store to"
        );
    }

    /// A live view answers the same question the open does, because it is the same reader: it
    /// reads a store a newer build migrated additively, and refuses one whose floor it is below.
    #[test]
    fn a_live_view_follows_the_same_rule() {
        let db = TempDb::new("view");
        Store::open(&db.0).unwrap();
        bump_additively(&db.0);
        crate::store::live_view::LiveView::open(&db.0).expect("an additive schema ahead of us");

        {
            let c = rusqlite::Connection::open(&db.0).unwrap();
            c.execute(
                "UPDATE schema_reader_floor SET min_reader = ?1 WHERE only_row = 1",
                params![SCHEMA_VERSION + 1],
            )
            .unwrap();
        }
        assert!(
            crate::store::live_view::LiveView::open(&db.0).is_err(),
            "a floor above this build is refused by a view too"
        );
    }
}

/// A v33 store gains the supervisor's `process` table, and nothing else moves - one new table,
/// `IF NOT EXISTS`. The table appears, a v33 store's `job` rows are untouched, the six states
/// round-trip, and `open_processes` answers the open ones - `lost` included.
#[test]
fn a_v33_store_gains_the_process_table() {
    let (dir, s) = job_store("v34");
    let path = dir.join("sessions.db");
    s.put_job("s-a", &job_row("j1", "running")).unwrap();
    drop(s);
    {
        // Walk the store back to v33 by removing what the arm adds, which is this table and its
        // indexes. A fixture that only lowered the number would be testing the number.
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch("DROP TABLE process;").unwrap();
        c.execute("UPDATE schema_version SET version = 33", [])
            .unwrap();
        assert!(
            c.prepare("SELECT 1 FROM process").is_err(),
            "the fixture still has a process table, so it is not a v33 store"
        );
    }

    let s = Store::open(&path).unwrap();
    let v: i64 = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, SCHEMA_VERSION, "the migration stamped the new version");
    assert_eq!(
        s.jobs("s-a").unwrap().len(),
        1,
        "the job history is not the supervisor's to rewrite"
    );

    let mut running = ProcessRecord::starting("s-a", "j1", None, 4242);
    running.state = ProcState::Running;
    running.pgid = Some(4242);
    running.identity = "starttime:1771".into();
    running.command = "cargo test --offline".into();
    running.cwd = "/w".into();
    running.scope = "session.s-a".into();
    running.deadline_ms = Some(1_700_000_600_000);
    s.put_process(&running).unwrap();

    let mut remote = ProcessRecord::starting("s-b", "j2", Some("lab2x1".into()), 88);
    remote.identity = "pid 88, cmdline sleep 30".into();
    s.put_process(&remote).unwrap();

    let mut finished = ProcessRecord::starting("s-a", "j0", None, 11);
    finished.identity = "starttime:1700".into();
    s.put_process(&finished).unwrap();
    s.check_process(
        "s-a",
        "j0",
        &Check::new(ProcState::Done, 1_700_000_000_000, 3, "proc").with_exit(0),
    )
    .unwrap();

    let got = s.process("s-a", "j1").unwrap().expect("the record");
    assert_eq!(got.state, ProcState::Running);
    assert_eq!(got.pgid, Some(4242));
    assert_eq!(got.identity, "starttime:1771");
    assert_eq!(got.deadline_ms, Some(1_700_000_600_000));
    assert_eq!((got.check_ms, got.check_how), (None, None));

    // The one query the supervisor runs: every open process, on every host. `lost` is open  -
    // a host that could not be reached is a job that may still run - and `done` is not.
    let open = s.open_processes().unwrap();
    let handles: Vec<&str> = open.iter().map(|p| p.handle.as_str()).collect();
    assert_eq!(
        handles,
        vec!["j1", "j2"],
        "the ended job is not open, and the remote one is beside the local one"
    );
    let ended = s.process("s-a", "j0").unwrap().expect("the record");
    assert_eq!((ended.state, ended.exit), (ProcState::Done, Some(0)));

    // A check writes the state and the clock that dates it in one statement, and a state the
    // record did not change keeps its exit.
    s.check_process(
        "s-b",
        "j2",
        &Check::new(ProcState::Lost, 1_700_000_001_000, 20_000, "ssh"),
    )
    .unwrap();
    let lost = s.process("s-b", "j2").unwrap().unwrap();
    assert_eq!(lost.state, ProcState::Lost);
    assert_eq!(lost.check_ms, Some(1_700_000_001_000));
    assert_eq!(lost.check_how.as_deref(), Some("ssh"));
    assert!(
        s.open_processes().unwrap().iter().any(|p| p.handle == "j2"),
        "lost is still looked after"
    );

    // Every word round-trips through the column, which is what a reader of a restart sees.
    for state in [
        ProcState::Starting,
        ProcState::Running,
        ProcState::Done,
        ProcState::Stopped,
        ProcState::Dead,
        ProcState::Lost,
    ] {
        let mut p = ProcessRecord::starting("s-a", "j9", None, 5);
        p.state = state;
        p.identity = "starttime:1".into();
        s.put_process(&p).unwrap();
        assert_eq!(s.process("s-a", "j9").unwrap().unwrap().state, state);
    }

    // And a handle the store never supervised writes nothing rather than inventing a row.
    s.check_process("s-a", "j404", &Check::new(ProcState::Dead, 1, 1, "proc"))
        .unwrap();
    assert!(s.process("s-a", "j404").unwrap().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The stored prompt queue is replaced whole, keeps its order, and is per session.
#[test]
fn queued_prompts_are_replaced_whole_in_order_per_session() {
    let s = store();
    let p = |t: &str| QueuedPrompt {
        enqueued_ms: 5,
        head_id: "h".into(),
        identity: "dead".into(),
        client_request_id: format!("c-{t}"),
        text: t.into(),
        attachments_json: "[]".into(),
        context_json: String::new(),
        from_who: String::new(),
        delivery: String::new(),
        skill: String::new(),
    };
    s.replace_queued_prompts("s-a", &[p("one"), p("two")])
        .unwrap();
    s.replace_queued_prompts("s-b", &[p("other")]).unwrap();
    let texts = |id: &str| -> Vec<String> {
        s.queued_prompts(id)
            .unwrap()
            .into_iter()
            .map(|q| q.text)
            .collect()
    };
    assert_eq!(texts("s-a"), vec!["one", "two"]);
    s.replace_queued_prompts("s-a", &[p("two")]).unwrap();
    assert_eq!(texts("s-a"), vec!["two"]);
    assert_eq!(texts("s-b"), vec!["other"]);
    s.replace_queued_prompts("s-a", &[]).unwrap();
    assert!(texts("s-a").is_empty());
}

/// A store of `n` sessions, each with a transcript of `items` rows; every tenth is the child of
/// the first. In a file, since the cost under test is page reads.
fn synthetic_store(path: &std::path::Path, n: usize, items: u32) -> Store {
    let s = Store::open(path).unwrap();
    let p = prefix();
    let prefix_id = s.put_stable_prefix(&p).unwrap();
    for i in 0..n {
        let id = format!("sess-{i}");
        s.put_session(&SessionRecord {
            id: id.clone(),
            title: None,
            model_id: "qwen".into(),
            dialect_sha: p.dialect_sha.clone(),
            workspace_root: format!("/w/{}", i % 7),
            owner: "o".into(),
            role: None,
            approvers: vec![],
            parent_session_id: (i > 0 && i % 10 == 0).then(|| "sess-0".to_string()),
        })
        .unwrap();
        let tr = format!("tr-{i}");
        s.put_transcript(&tr, &id, &prefix_id).unwrap();
        let mut ledger = TokenLedger::new(&tr, &p.tokens).unwrap();
        let item = TranscriptItem::Assistant {
            text: "x".repeat(400),
            tool_calls: vec![],
            truncated: false,
        };
        let mut rows = Vec::new();
        for seq in 0..items {
            let toks = vec![seq + 1; 32];
            let row = ledger
                .append(&format!("it-{i}-{seq}"), &toks)
                .unwrap()
                .clone();
            rows.push((row, toks));
        }
        s.append_items(&tr, 0, rows.iter().map(|(r, t)| (&item, r, t.as_slice())))
            .unwrap();
    }
    s
}

/// The per-round kin read does not grow with the store: its plan has no table scan, its rows
/// are the list's rows for the same sessions, and it finishes in a fixed fraction of a full list.
#[test]
fn a_childrens_read_is_keyed_and_independent_of_the_session_count() {
    let path_dir = letibot_testenv::TempDir::new("letibot-kin");
    let path = path_dir.join("letibot-kin.db");
    let s = synthetic_store(&path, 2000, 20);

    // Plan: every table is reached by SEARCH. A SCAN of `session`, `transcript` or
    // `transcript_item` is the walk of the store this exists to avoid.
    let raw = rusqlite::Connection::open(&path).unwrap();
    for filter in [" WHERE s.parent_session_id = ?1", " WHERE s.id = ?1"] {
        let mut st = raw
            .prepare(&format!("EXPLAIN QUERY PLAN {}", sessions_sql(filter)))
            .unwrap();
        let plan: Vec<String> = st
            .query_map(["x"], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(
            plan.iter().all(|l| !l.starts_with("SCAN")),
            "{filter}: a scan in the plan: {plan:#?}"
        );
    }

    let t = std::time::Instant::now();
    let kids = s.children_of("sess-0").unwrap();
    let kin_ms = t.elapsed().as_millis();
    assert_eq!(kids.len(), 199);
    let t = std::time::Instant::now();
    let one = s.children_of("sess-1999").unwrap();
    let none_ms = t.elapsed().as_millis();
    assert!(one.is_empty());
    let t = std::time::Instant::now();
    let all = s.list_sessions().unwrap();
    let list_ms = t.elapsed().as_millis();
    assert_eq!(all.len(), 2000);
    eprintln!(
        "children_of(199 kids): {kin_ms} ms, children_of(none): {none_ms} ms, list_sessions(2000): {list_ms} ms"
    );

    // Same rows as the list, and the count and activity read by key are the real ones.
    let mut listed: Vec<_> = all
        .into_iter()
        .filter(|x| x.parent_session_id.as_deref() == Some("sess-0"))
        .collect();
    let mut kids = kids;
    listed.sort_by(|a, b| a.id.cmp(&b.id));
    kids.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(kids, listed);
    assert!(kids.iter().all(|k| k.items == 20));
    // A lookup that finds no child is a few index probes: it must not cost a list.
    assert!(
        none_ms * 10 <= list_ms.max(10) || none_ms < 50,
        "children_of(none) took {none_ms} ms against {list_ms} ms for the whole list"
    );
    let _ = std::fs::remove_file(&path);
}

/// The count and the last activity of a session come from its newest `seq`, so a session with
/// a forked second transcript reports the newer one, and an empty one reports zero rows.
#[test]
fn a_listed_session_counts_its_newest_transcripts_rows() {
    let s = store();
    let (tr, prefix_id) = seeded(&s);
    assert_eq!(s.list_sessions().unwrap()[0].items, 0);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    let item = TranscriptItem::Assistant {
        text: "a".into(),
        tool_calls: vec![],
        truncated: false,
    };
    for seq in 0..3u32 {
        let toks = vec![10 + seq];
        let row = ledger.append(&format!("c-{seq}"), &toks).unwrap().clone();
        s.append_item(&tr, seq, &item, &row, &toks).unwrap();
    }
    let got = s.list_sessions().unwrap().remove(0);
    assert_eq!(got.items, 3);
    assert!(got.last_activity_ms > 0);
    let _ = prefix_id;
}

fn named_session(s: &Store, id: &str, root: &str, title: Option<&str>) {
    s.put_session(&SessionRecord {
        id: id.into(),
        title: title.map(Into::into),
        model_id: "qwen".into(),
        dialect_sha: prefix().dialect_sha,
        workspace_root: root.into(),
        owner: "deadtrickster".into(),
        role: None,
        approvers: vec![],
        parent_session_id: None,
    })
    .unwrap();
}

/// A name another session in the project holds is refused, whatever its case, and the refusal
/// says who has it. Another project's name, and a session's own, are free.
#[test]
fn rename_refuses_a_name_another_session_in_the_project_has() {
    let s = store();
    seeded(&s);
    named_session(&s, "sess-2", "/w", None);
    named_session(&s, "sess-3", "/other", None);
    s.rename_unique("sess-1", "stroppy-rust").unwrap();

    let e = s.rename_unique("sess-2", "Stroppy-Rust").unwrap_err();
    assert!(matches!(e, StoreError::Refused(_)), "{e}");
    assert!(e.to_string().contains("sess-1"), "names the holder: {e}");
    assert_eq!(s.title("sess-2").unwrap(), None, "nothing was written");

    s.rename_unique("sess-3", "stroppy-rust")
        .expect("another project");
    s.rename_unique("sess-1", "stroppy-rust")
        .expect("its own name again");
    s.rename_unique("sess-1", "").expect("clearing is free");
}

/// A name is an identifier too: `Stroppy Conformity` and `stroppy-conformity` are one name, so a
/// rename to the second is refused while the first is held.
#[test]
fn rename_refuses_a_name_with_the_same_slug() {
    let s = store();
    seeded(&s);
    named_session(&s, "sess-2", "/w", None);
    s.rename_unique("sess-1", "Stroppy Conformity").unwrap();
    let e = s.rename_unique("sess-2", "stroppy-conformity").unwrap_err();
    assert!(matches!(e, StoreError::Refused(_)), "{e}");
    assert_eq!(super::slug_of("  Fix the  parser!! "), "fix-the-parser");
    assert_eq!(super::slug_of("!!!"), "");
}

/// A default name is unique per project with a numeric suffix, and never replaces a name.
#[test]
fn a_default_name_takes_a_suffix_and_leaves_a_name_alone() {
    let s = store();
    seeded(&s);
    s.set_title("sess-1", "").unwrap();
    named_session(&s, "sess-2", "/w", None);
    named_session(&s, "sess-3", "/w", None);
    named_session(&s, "sess-4", "/other", None);
    assert_eq!(
        s.name_default("sess-1", "fix-parser").unwrap().as_deref(),
        Some("fix-parser")
    );
    assert_eq!(
        s.name_default("sess-2", "fix-parser").unwrap().as_deref(),
        Some("fix-parser-2")
    );
    assert_eq!(
        s.name_default("sess-3", "fix-parser").unwrap().as_deref(),
        Some("fix-parser-3")
    );
    assert_eq!(
        s.name_default("sess-4", "fix-parser").unwrap().as_deref(),
        Some("fix-parser"),
        "another project"
    );
    assert_eq!(s.name_default("sess-1", "other").unwrap(), None);
    assert_eq!(s.title("sess-1").unwrap().as_deref(), Some("fix-parser"));
}

/// `named_in` finds a name by title or slug, in one workspace only.
#[test]
fn named_in_matches_title_or_slug_in_the_workspace() {
    let s = store();
    seeded(&s);
    named_session(&s, "sess-2", "/other", None);
    s.rename_unique("sess-1", "Stroppy Conformity").unwrap();
    s.rename_unique("sess-2", "Stroppy Conformity").unwrap();
    let got = s.named_in("/w", "stroppy-conformity").unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, "sess-1");
    assert_eq!(s.named_in("/w", "STROPPY CONFORMITY").unwrap().len(), 1);
    assert!(s.named_in("/w", "stroppy").unwrap().is_empty());
}

/// What opening one session reads, keyed and index-only: the corpus counts the banner takes,
/// the session's own row, and the transcript it resumes. None may scan `adjudication`.
#[test]
fn the_reads_an_open_makes_reach_a_row_by_an_index() {
    let s = store();
    let (tr, _prefix) = seeded(&s);
    let conn = s.connection();

    // A plan over a statement whose parameters are never read: one bind per placeholder, so
    // `EXPLAIN QUERY PLAN` prepares it and SQLite is not asked what `?1` is.
    let plan = |sql: &str| -> Vec<String> {
        let mut st = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let args: Vec<String> = (0..st.parameter_count()).map(|_| "x".into()).collect();
        let binds: Vec<&dyn rusqlite::ToSql> =
            args.iter().map(|a| a as &dyn rusqlite::ToSql).collect();
        st.query_map(binds.as_slice(), |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    // A `SCAN` of a TABLE materialises every row of it; a `SCAN` of a covering INDEX reads a
    // narrow index instead, and is what an aggregate over one table has to cost.
    let reads_rows =
        |line: &str| line.starts_with("SCAN") && !line.contains("USING COVERING INDEX");

    for (what, sql) in [
        ("the corpus counts", corpus_counts_sql()),
        ("the transcript's rows", TRANSCRIPT_ITEMS_SQL.to_string()),
        ("the session row", sessions_sql(" WHERE s.id = ?1")),
    ] {
        let lines = plan(&sql);
        assert!(
            lines.iter().all(|l| !reads_rows(l)),
            "{what}: a table scan in the plan, 8.2 GB of transcript_item or 946 MB of \
             adjudication on this box's store: {lines:#?}"
        );
    }
    // Named, not merely absent: the counts must not fall back to the primary key's index either,
    // which is about twice the size of the v42 index.
    let counts = plan(&corpus_counts_sql());
    assert!(
        counts
            .iter()
            .any(|l| l.contains("adjudication_corpus_counts")),
        "the counts lost their index and would read the corpus row by row: {counts:#?}"
    );
    assert_eq!(
        tr, "tr-1",
        "the transcript a resume of this store would open"
    );
}

/// A store written before v42 is given the corpus index when it opens. One build, once: the
/// row this leaves behind is what makes every later open's counts an index read.
#[test]
fn a_store_from_before_the_corpus_index_is_migrated_onto_it() {
    let path_dir = letibot_testenv::TempDir::new("letibot-corpus-index");
    let path = path_dir.join("letibot-corpus-index.db");
    {
        let s = Store::open(&path).unwrap();
        let (sid, _prefix) = seeded(&s);
        s.record_adjudication(&NewAdjudication {
            request_id: "before-v42".into(),
            session_id: sid,
            asked: true,
            ..Default::default()
        })
        .unwrap();
        // The store a v41 build left: the table and its rows, and no index for the counts.
        s.connection()
            .execute_batch(
                "DROP INDEX adjudication_corpus_counts;
                 UPDATE schema_version SET version = 41;",
            )
            .unwrap();
    }

    let s = Store::open(&path).unwrap();
    let has: bool = s
        .connection()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master
               WHERE type = 'index' AND name = 'adjudication_corpus_counts')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(has, "the v42 arm did not build the index at open");
    assert_eq!(
        s.corpus_counts().unwrap().decided_by_operator,
        1,
        "and the rows written before it still count"
    );
    let _ = std::fs::remove_file(&path);
}

/// A store at this version that lacks `queue_mute`, the table the modes batch gained without a
/// version, gets it on open: the split refuses a store whose tables are not this schema's.
#[test]
fn a_current_store_missing_queue_mute_gets_it_on_open() {
    let dir = letibot_testenv::TempDir::new("store-queue-mute");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("one.db");
    drop(Store::open(&path).unwrap());
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE queue_mute")
        .unwrap();
    let s = Store::open_reader(&path).unwrap();
    assert!(
        s.connection().prepare("SELECT 1 FROM queue_mute").is_err(),
        "the fixture dropped it"
    );
    drop(s);
    let s = Store::open_private(&path).unwrap();
    s.connection()
        .prepare("SELECT 1 FROM queue_mute")
        .expect("the open put it back");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An archive is a LISTING's fact: the row and its transcripts stay, the default listing leaves it
/// out, and naming it by id still finds it carrying the reason. The three filter values are the
/// whole of the vocabulary a caller has.
#[test]
fn an_archived_session_leaves_the_list_and_still_answers_to_its_id() {
    let s = Store::open_in_memory().unwrap();
    let (tr, _) = seeded(&s);
    assert_eq!(s.list_sessions().unwrap().len(), 1);

    s.set_archived("sess-1", true, Some("the question was answered"))
        .unwrap();
    assert!(
        s.list_sessions().unwrap().is_empty(),
        "the default listing is the one that puts it out of sight"
    );
    assert_eq!(s.list_sessions_archived(Archived::Yes).unwrap().len(), 1);
    assert_eq!(s.list_sessions_archived(Archived::Any).unwrap().len(), 1);

    let row = s.session("sess-1").unwrap().expect("still reachable by id");
    let first = row.archived_ms.expect("the stamp is on the row");
    assert_eq!(
        row.archived_reason.as_deref(),
        Some("the question was answered")
    );
    assert_eq!(
        row.transcript_id.as_deref(),
        Some(tr.as_str()),
        "an archive carries no history away"
    );

    // A second archive is not a second act: the first clock stands.
    s.set_archived("sess-1", true, Some("again")).unwrap();
    let again = s.session("sess-1").unwrap().unwrap();
    assert_eq!(again.archived_ms, Some(first));

    s.set_archived("sess-1", false, None).unwrap();
    let back = s.list_sessions().unwrap();
    assert_eq!(back.len(), 1, "and unarchiving puts it back in the list");
    assert_eq!(back[0].archived_ms, None);
    assert_eq!(back[0].archived_reason, None);

    // A row that is not there is refused by name, not silently counted as archived.
    assert!(matches!(
        s.set_archived("sess-nope", true, None),
        Err(StoreError::NotFound(_))
    ));
}

/// A store written before the archive columns is carried forward, and the old row reads as one in
/// the list: nothing was ever archived.
#[test]
fn a_store_from_before_the_archive_columns_gains_them() {
    let s = Store::open_in_memory().unwrap();
    seeded(&s);
    s.connection()
        .execute_batch(
            "DROP INDEX session_live_name;
             ALTER TABLE session DROP COLUMN archived_ms;
             ALTER TABLE session DROP COLUMN archived_reason;
             UPDATE schema_version SET version = 44;",
        )
        .expect("unwind to v44");
    let s = s.remigrate().expect("the migration runs at open");
    const { assert!(SCHEMA_VERSION >= 45, "the archive columns arrived at v45") };
    let row = s.session("sess-1").unwrap().expect("the old row survived");
    assert_eq!(
        row.archived_ms, None,
        "a row written before the columns is in the list, because nothing archived it"
    );
    s.set_archived("sess-1", true, Some("after the migration"))
        .expect("the columns are there now");
    assert_eq!(s.list_sessions_archived(Archived::Yes).unwrap().len(), 1);
}

/// A journal grown by writes is back to zero after the checkpoint, and the rows are still there.
#[test]
fn a_truncating_checkpoint_shrinks_the_wal() {
    let dir = letibot_testenv::TempDir::new("letibot-wal-truncate");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("one.db");
    let s = Store::open_private(&path).unwrap();
    {
        let c = s.connection();
        c.execute_batch("CREATE TABLE junk (b BLOB)").unwrap();
        for _ in 0..200 {
            c.execute("INSERT INTO junk VALUES (zeroblob(16384))", [])
                .unwrap();
        }
    }
    let wal = dir.join("one.db-wal");
    let before = std::fs::metadata(&wal).unwrap().len();
    assert!(before > 1024 * 1024, "the journal grew: {before}");
    let done = s.checkpoint_truncate().unwrap();
    assert_eq!(done.len(), 1);
    assert!(!done[0].busy, "{done:?}");
    assert_eq!(done[0].wal_bytes, 0);
    assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
    let n: i64 = s
        .connection()
        .query_row("SELECT count(*) FROM junk", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 200);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `/fork`: the new session holds the source's rows up to the point and none after, its chain
/// restores, and the source is unchanged.
#[test]
fn a_forked_session_holds_the_rows_up_to_the_point_and_the_source_is_untouched() {
    let s = store();
    let (tr, prefix_id) = seeded(&s);
    let mut ledger = TokenLedger::new(&tr, &[1, 2, 3, 4]).unwrap();
    for seq in 0..10u32 {
        let item = TranscriptItem::Assistant {
            text: format!("row {seq}"),
            tool_calls: vec![],
            truncated: false,
        };
        let toks = vec![10 + seq, 20 + seq];
        let row = ledger.append(&format!("it-{seq}"), &toks).unwrap().clone();
        s.append_item(&tr, seq, &item, &row, &toks).unwrap();
    }
    s.set_provider_choice("sess-1", Some("deepseek")).unwrap();
    s.set_limit_state(
        "sess-1",
        Some(r#"{"park":{"until_ms":99,"reset_ms":99,"model":"glm","said":true}}"#),
    )
    .unwrap();

    let fork = s.fork_session("sess-1", "sess-2", 3).unwrap();
    let loaded = s.load_transcript(&fork).unwrap();
    assert_eq!(loaded.session_id, "sess-2");
    assert_eq!(loaded.parent_transcript_id.as_deref(), Some(tr.as_str()));
    assert_eq!(loaded.forked_at_seq, Some(3));
    assert_eq!(loaded.stable_prefix_id, prefix_id);
    let texts: Vec<_> = loaded
        .items
        .iter()
        .map(|(item, _, _)| match item {
            TranscriptItem::Assistant { text, .. } => text.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(texts, ["row 0", "row 1", "row 2"]);
    TokenLedger::restore(
        &fork,
        &loaded.prefix_tokens,
        loaded.h_init,
        &loaded.ledger_input(),
    )
    .expect("the fork's chain verifies");

    let forked = s.session("sess-2").unwrap().expect("the fork is a session");
    assert_eq!(forked.workspace_root, "/w");
    assert_eq!(forked.parent_session_id, None);
    assert_eq!(forked.origin.as_deref(), Some("operator"));
    assert_eq!(forked.provider_choice.as_deref(), Some("deepseek"));
    assert_eq!(
        s.limit_state("sess-2").unwrap(),
        s.limit_state("sess-1").unwrap(),
        "a fork continues the conversation, so it carries the park the source was in"
    );
    assert_eq!(s.current_transcript_id("sess-2").unwrap(), Some(fork));

    assert_eq!(s.item_count(&tr).unwrap(), 10, "the source keeps every row");
    assert_eq!(s.current_transcript_id("sess-1").unwrap(), Some(tr));

    assert!(
        s.fork_session("sess-1", "sess-3", 11).is_err(),
        "past the end"
    );
    assert!(
        s.fork_session("sess-1", "sess-2", 1).is_err(),
        "an existing id"
    );
}

/// A file nothing else can open: a raw rollback-journal connection holds `BEGIN EXCLUSIVE`, so a
/// `Store::open` waits in the busy handler until `release` is sent. Stamped with this build's
/// version, because tables with no version are refused before the wait.
fn held_file(dir: &std::path::Path) -> (std::path::PathBuf, std::sync::mpsc::Sender<()>) {
    let path = dir.join("held.db");
    let (held, hold) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let p = path.clone();
    std::thread::spawn(move || {
        let raw = rusqlite::Connection::open(&p).unwrap();
        raw.execute_batch(&format!(
            "CREATE TABLE schema_version (version INTEGER);
             INSERT INTO schema_version (version) VALUES ({SCHEMA_VERSION});
             CREATE TABLE x(a);
             BEGIN EXCLUSIVE;
             INSERT INTO x VALUES (1);"
        ))
        .unwrap();
        held.send(()).unwrap();
        let _ = released.recv();
        raw.execute_batch("ROLLBACK").unwrap();
    });
    hold.recv().unwrap();
    (path, release)
}

fn open_dir(tag: &str) -> letibot_testenv::TempDir {
    let dir = letibot_testenv::TempDir::new(&format!("letibot-open-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// One open waiting on a locked file does not hold up an open of another file.
#[test]
fn a_slow_open_of_one_store_does_not_block_opening_another() {
    let dir = open_dir("other");
    let (held, release) = held_file(&dir);
    let (done, finished) = std::sync::mpsc::channel();
    let (began, opening) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        began.send(()).unwrap();
        done.send(Store::open(&held).is_ok()).unwrap()
    });
    // The opener is one call from the busy handler once it has said it is starting, and the lock is
    // held until `release` - so there is a held open to measure rather than a guess at one.
    opening.recv().unwrap();
    let t = std::time::Instant::now();
    Store::open(&dir.join("other.db")).expect("the other store opens");
    let took = t.elapsed();
    assert!(
        finished.try_recv().is_err(),
        "the held open finished early, so it measured nothing"
    );
    assert!(
        took < std::time::Duration::from_secs(2),
        "opening another store waited {took:?} behind the held one"
    );
    release.send(()).unwrap();
    assert!(
        finished.recv().unwrap(),
        "the held open failed once released"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two opens of one file racing a slow first open still share one connection.
#[test]
fn racing_opens_of_one_file_share_one_connection() {
    let dir = open_dir("same");
    let (held, release) = held_file(&dir);
    let (began, opening) = std::sync::mpsc::channel();
    let opens: Vec<_> = (0..2)
        .map(|_| {
            let p = held.clone();
            let began = began.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                Store::open(&p).expect("opens once released")
            })
        })
        .collect();
    // Both opens are one call from the busy handler before the lock goes, so they really do race.
    for _ in 0..2 {
        opening.recv().unwrap();
    }
    release.send(()).unwrap();
    let stores: Vec<Store> = opens.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(
        std::sync::Arc::ptr_eq(&stores[0].shared, &stores[1].shared),
        "two racing opens built two connections to one file"
    );
    drop(stores);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An arm that adds several columns and is interrupted between them. A guard on its first column
/// reads the arm as done and the rest are lost; a guard on its last passes, the batch runs again
/// and the migration is REFUSED on a duplicate column.
mod interrupted_arms {
    use super::*;

    /// A store file this test owns, removed when it drops.
    struct Fixture(
        std::path::PathBuf,
        #[expect(dead_code, reason = "held for its drop, which removes the file")]
        letibot_testenv::TempDir,
    );

    impl Fixture {
        /// A store of this build for the test to unwind: the arms' own DDL is the only honest
        /// record of what an older file looked like, so an old file is made from a current one.
        fn seeded(tag: &str) -> Fixture {
            let dir = letibot_testenv::TempDir::new(&format!("letibot-interrupted-{tag}"));
            let fixture = Fixture(dir.join("store.db"), dir);
            Store::open(fixture.path()).expect("a store of this build");
            fixture
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }

        /// Undo what this test is about, on a connection of its own, and say the old version. An
        /// assertion on the fixture follows every call: a fixture that is not the state claimed
        /// proves nothing about the arm.
        fn unwound(&self, sql: &str) {
            rusqlite::Connection::open(self.path())
                .expect("a connection to the fixture")
                .execute_batch(sql)
                .expect("the fixture's DDL");
        }
    }

    /// The columns `table` has, read off the FILE: what is asserted is what is on disk, not what a
    /// `Store` this build opened believes.
    fn columns(fixture: &Fixture, table: &str) -> Vec<String> {
        let conn = rusqlite::Connection::open(fixture.path()).expect("a connection");
        let mut st = conn
            .prepare("SELECT name FROM pragma_table_info(?1)")
            .expect("a statement");
        let mut names: Vec<String> = st
            .query_map([table], |r| r.get::<_, String>(0))
            .expect("the column list")
            .filter_map(std::result::Result::ok)
            .collect();
        names.sort();
        names
    }

    /// v19 adds the stood-down pair. A kill after the first `ALTER` leaves `auto_compact_resident`
    /// and no `auto_compact_after`, which a guard on the first column reads as an arm that has run.
    #[test]
    fn a_kill_inside_v19_does_not_lose_a_column() {
        let fixture = Fixture::seeded("v19");
        fixture.unwound(
            "ALTER TABLE session DROP COLUMN auto_compact_after;
             UPDATE schema_version SET version = 18;",
        );
        assert!(
            columns(&fixture, "session").contains(&"auto_compact_resident".to_string()),
            "the fixture is not a half-applied v19 arm"
        );
        assert!(
            !columns(&fixture, "session").contains(&"auto_compact_after".to_string()),
            "the fixture still has the column the arm adds, so the arm is untested"
        );

        Store::open(fixture.path()).expect("the migration finishes the arm it started");
        let got = columns(&fixture, "session");
        assert!(
            got.contains(&"auto_compact_after".to_string()),
            "a kill between the arm's two ALTERs lost its second column for good: {got:?}"
        );
    }

    /// v8 adds the pair a turn's context is measured with, guarded on `context_tokens` alone.
    #[test]
    fn a_kill_inside_v8_does_not_lose_the_second_column() {
        let fixture = Fixture::seeded("v8");
        fixture.unwound(
            "ALTER TABLE session DROP COLUMN context_cached;
             UPDATE schema_version SET version = 7;",
        );
        assert!(
            !columns(&fixture, "session").contains(&"context_cached".to_string()),
            "the fixture still has the column the arm adds"
        );

        Store::open(fixture.path()).expect("the migration finishes the arm it started");
        let got = columns(&fixture, "session");
        assert!(
            got.contains(&"context_cached".to_string()),
            "a kill between the arm's two ALTERs lost its second column for good: {got:?}"
        );
    }

    /// v20 adds three columns to an existing table, guarded on the LAST: a kill after `attempts`
    /// makes the batch run again and the migration is refused. The fixture is the v18 shape minus
    /// the v20 columns, asserted under `_v23`, where v24 archives the table.
    #[test]
    fn a_kill_inside_v20_is_finished_rather_than_refused() {
        let fixture = Fixture::seeded("v20");
        fixture.unwound(
            "CREATE TABLE merge_review (
                 entry_id TEXT PRIMARY KEY,
                 attempts INTEGER NOT NULL DEFAULT 0
             );
             UPDATE schema_version SET version = 19;",
        );
        assert!(
            columns(&fixture, "merge_review").contains(&"attempts".to_string()),
            "the fixture is not a half-applied v20 arm"
        );

        Store::open(fixture.path()).expect("the migration finishes the arm it started");
        let got = columns(&fixture, "merge_review_v23");
        for column in ["attempts", "failed_ms", "failure"] {
            assert!(
                got.contains(&column.to_string()),
                "the arm left the table without {column}: {got:?}"
            );
        }
    }
}

/// An arm's probe asks a question of the file and must hear the answer: a file it cannot ask about
/// is refused, not read as "the arm has already run" and stamped as if it had.
mod unreadable_files {
    use super::*;

    /// A store file of this build, made old and unanswerable by the caller.
    struct Fixture(
        std::path::PathBuf,
        #[expect(dead_code, reason = "held for its drop, which removes the file")]
        letibot_testenv::TempDir,
    );

    impl Fixture {
        fn seeded(tag: &str) -> Fixture {
            let dir = letibot_testenv::TempDir::new(&format!("letibot-unreadable-{tag}"));
            let fixture = Fixture(dir.join("store.db"), dir);
            Store::open(fixture.path()).expect("a store of this build");
            fixture
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }

        fn unwound(&self, sql: &str) {
            rusqlite::Connection::open(self.path())
                .expect("a connection to the fixture")
                .execute_batch(sql)
                .expect("the fixture's DDL");
        }

        /// The version the FILE records, read without opening it as a `Store`.
        fn version(&self) -> i64 {
            rusqlite::Connection::open(self.path())
                .expect("a connection")
                .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
                .expect("the version row")
        }
    }

    /// v28's arm probes `job` for its own column. A file whose `job` is a view over a table that is
    /// not there cannot answer, and the answer is an ERROR: read as `false`, the migration would go
    /// on and stamp a version its arms never reached.
    #[test]
    fn an_arm_whose_probe_cannot_be_answered_refuses_the_file() {
        let fixture = Fixture::seeded("probe");
        fixture.unwound(
            "DROP TABLE job;
             CREATE VIEW job AS SELECT * FROM nope;
             UPDATE schema_version SET version = 27;",
        );
        assert_eq!(fixture.version(), 27, "the fixture is not a v27 file");

        let why = Store::open(fixture.path())
            .err()
            .expect("a file whose tables cannot be asked about is refused")
            .to_string();
        assert!(
            why.contains("no such table") || why.contains("malformed"),
            "the refusal has to be the probe's own answer: {why}"
        );
        assert_eq!(
            fixture.version(),
            27,
            "a refused migration leaves the file at the version it was"
        );
    }
}

/// A store migrated from an older version must hold what a fresh one holds, in the file the
/// assignment gives it. The two lists this tree keeps - the arms of `migrate_from` and the batches
/// of `schema_sql` - are only in step if that is true.
mod migrated_schema {
    use super::*;
    use std::collections::BTreeSet;

    /// A project key, shaped like the folder hash `scripts/letibot` computes.
    const KEY: &str = "42ce9f1aae08";

    /// A directory of this test's own.
    fn temp(name: &str) -> letibot_testenv::TempDir {
        let dir = letibot_testenv::TempDir::new(&format!("store-migrated-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a temp directory");
        dir
    }

    /// The module whose text holds a batch an arm calls by name.
    fn module(name: &str) -> Option<&'static str> {
        Some(match name {
            "chunks" => include_str!("chunks.rs"),
            "citations" => include_str!("citations.rs"),
            "disclosures" => include_str!("disclosures.rs"),
            "findings" => include_str!("findings.rs"),
            "grants" => include_str!("grants.rs"),
            "intents" => include_str!("intents.rs"),
            "leases" => include_str!("leases.rs"),
            "marks" => include_str!("marks.rs"),
            "modes" => include_str!("modes.rs"),
            "owners" => include_str!("owners.rs"),
            "packages" => include_str!("packages.rs"),
            "procs" => include_str!("procs.rs"),
            "projects" => include_str!("projects.rs"),
            "prompts" => include_str!("prompts.rs"),
            "queues" => include_str!("queues.rs"),
            "recall" => include_str!("recall.rs"),
            "seat" => include_str!("seat.rs"),
            // The store's own module, for a batch it holds as a const of its own rather than of a
            // submodule (`crate::store::SESSION_INDEXES_SQL`).
            "store" => include_str!("../store.rs"),
            "subagents" => include_str!("subagents.rs"),
            "told" => include_str!("told.rs"),
            "transfer" => include_str!("transfer.rs"),
            "writers" => include_str!("writers.rs"),
            _ => return None,
        })
    }

    /// The arms of `migrate_from`: the version each is gated on, and its own source text.
    fn arms() -> Vec<(i64, String)> {
        let src = include_str!("../store.rs");
        let from = src.find("fn migrate_from(").expect("the migration's arms");
        let body = &src[from..];
        let end = body
            .find("/// Insert a stable prefix")
            .unwrap_or(body.len());
        let body = &body[..end];
        let mut starts: Vec<(usize, i64)> = Vec::new();
        for (at, _) in body.match_indices("if from < ") {
            let rest = &body[at + "if from < ".len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(version) = digits.parse() {
                starts.push((at, version));
            }
        }
        starts
            .iter()
            .enumerate()
            .map(|(i, (at, version))| {
                let end = starts.get(i + 1).map_or(body.len(), |next| next.0);
                (*version, body[*at..end].to_string())
            })
            .collect()
    }

    /// The literal of `const NAME` in `src`.
    fn const_sql(src: &str, name: &str) -> Option<String> {
        let head = format!("const {name}:");
        let at = src.find(&head)?;
        let rest = &src[at + head.len()..];
        let quote = rest.find('"')?;
        let rest = &rest[quote..];
        if let Some(after) = rest.strip_prefix("r#\"") {
            let end = after.find("\"#")?;
            return Some(after[..end].to_string());
        }
        let end = rest[1..].find('"')?;
        Some(rest[1..1 + end].to_string())
    }

    /// The SQL an arm runs: its own literals, and the batch of every `module::CONST` it names.
    fn sql_of(arm: &str) -> String {
        let mut text = String::new();
        let mut rest = arm;
        while let Some(at) = rest.find('"') {
            let after = &rest[at + 1..];
            let Some(end) = after.find('"') else { break };
            text.push_str(&after[..end]);
            text.push('\n');
            rest = &after[end + 1..];
        }
        for (at, _) in arm.match_indices("::") {
            let module_name: String = arm[..at]
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let const_name: String = arm[at + 2..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let (Some(src), false) = (module(&module_name), const_name.is_empty()) else {
                continue;
            };
            if let Some(sql) = const_sql(src, &const_name) {
                text.push_str(&sql);
                text.push('\n');
            }
        }
        text
    }

    /// What one piece of DDL created: the drops that undo it, objects first and columns after.
    fn undone_by(sql: &str) -> (Vec<String>, Vec<String>) {
        let words: Vec<&str> = sql
            .split(|c: char| c.is_whitespace() || c == '(' || c == ';')
            .filter(|word| !word.is_empty())
            .map(|word| word.trim_matches(','))
            .collect();
        let at = |n: usize| words.get(n).copied().unwrap_or("");
        let mut objects = Vec::new();
        let mut columns = Vec::new();
        let mut i = 0;
        while i < words.len() {
            if at(i).eq_ignore_ascii_case("CREATE") {
                let mut j = i + 1;
                if at(j).eq_ignore_ascii_case("UNIQUE") {
                    j += 1;
                }
                let kind = at(j);
                if !["TABLE", "INDEX", "TRIGGER"]
                    .iter()
                    .any(|k| kind.eq_ignore_ascii_case(k))
                {
                    i += 1;
                    continue;
                }
                j += 1;
                if at(j).eq_ignore_ascii_case("IF") {
                    j += 3; // IF NOT EXISTS
                }
                let name = at(j).trim_matches('"');
                if !name.is_empty() {
                    objects.push(format!("{} {name}", kind.to_ascii_uppercase()));
                }
                i = j + 1;
                continue;
            }
            if at(i).eq_ignore_ascii_case("ALTER") && at(i + 1).eq_ignore_ascii_case("TABLE") {
                if at(i + 3).eq_ignore_ascii_case("ADD") && at(i + 4).eq_ignore_ascii_case("COLUMN")
                {
                    columns.push(format!("{} {}", at(i + 2).trim_matches('"'), at(i + 5)));
                }
                i += 5;
                continue;
            }
            i += 1;
        }
        (objects, columns)
    }

    /// Undo the arms above `version`, latest first - but only what no arm at or below it creates
    /// too, because a table two arms name (`merge_queue` at 16 and again at 22) belongs to the older
    /// one. A drop SQLite refuses is skipped: what decides the store is right is the comparison.
    fn rewind(conn: &Connection, version: i64) {
        let arms = arms();
        let mut kept: BTreeSet<String> = BTreeSet::new();
        for (arm, body) in &arms {
            if *arm > version {
                continue;
            }
            let (objects, columns) = undone_by(&sql_of(body));
            kept.extend(objects);
            kept.extend(columns.into_iter().map(|column| format!("COLUMN {column}")));
        }
        let mut drops: Vec<String> = Vec::new();
        for (arm, body) in arms.into_iter().rev() {
            if arm <= version {
                continue;
            }
            let (objects, columns) = undone_by(&sql_of(&body));
            drops.extend(objects.into_iter().filter(|key| !kept.contains(key)));
            drops.extend(
                columns
                    .into_iter()
                    .map(|column| format!("COLUMN {column}"))
                    .filter(|key| !kept.contains(key)),
            );
        }
        for key in drops {
            let sql = match key.strip_prefix("COLUMN ") {
                Some(column) => {
                    let (table, column) = column.split_once(' ').unwrap_or((column, ""));
                    format!("ALTER TABLE {table} DROP COLUMN {column}")
                }
                None => format!("DROP {key}"),
            };
            let _ = conn.execute_batch(&sql);
        }
        let _ = conn.execute("UPDATE schema_version SET version = ?1", [version]);
    }

    /// Every object a file holds. A table is its COLUMNS, sorted - SQLite rewrites a table's stored
    /// text on `ALTER TABLE ... ADD COLUMN`, so the text differs for the same table and the column
    /// list does not; an index or a trigger is its name.
    fn objects(path: &std::path::Path) -> BTreeSet<String> {
        let conn = Connection::open(path).expect("a connection to the file");
        let mut st = conn
            .prepare(
                "SELECT type, name FROM sqlite_master \
                  WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
            )
            .expect("a statement");
        let listed: Vec<(String, String)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("the object list")
            .filter_map(std::result::Result::ok)
            .collect();
        let mut out = BTreeSet::new();
        for (kind, name) in listed {
            out.insert(format!("{kind} {name}"));
            if kind != "table" {
                continue;
            }
            let mut columns = conn
                .prepare(
                    "SELECT name, type, \"notnull\", COALESCE(dflt_value, '') \
                      FROM pragma_table_info(?1)",
                )
                .expect("a statement");
            let described: Vec<String> = columns
                .query_map([&name], |r| {
                    Ok(format!(
                        "column {name}.{} {} {}{}",
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?
                    ))
                })
                .expect("the columns")
                .filter_map(std::result::Result::ok)
                .collect();
            out.extend(described);
        }
        out
    }

    /// What the transition itself leaves behind, which is the tree's history and not drift: the
    /// `merge_review` table (made by the v18 arm and by no fresh schema) and the v24 archive of the
    /// pre-v24 pair under `_v23` names.
    fn tolerated(object: &str) -> bool {
        object.starts_with("table merge_review ")
            || object.contains("merge_review_v23")
            || object.contains("merge_queue_v23")
    }

    /// A store migrated from each recorded version holds what a fresh one holds, in the file the
    /// assignment gives it. A pre-split store is one file holding every table, and there only a
    /// missing object is drift, since the transition's own leftovers are not.
    #[test]
    fn migrating_from_each_recorded_version_equals_a_fresh_set() {
        let fresh_file = temp("fresh-one");
        Store::open(&fresh_file.join("one.db")).expect("a fresh single file");
        let want_one = objects(&fresh_file.join("one.db"));

        let fresh_set = temp("fresh-set");
        split::StoreSet::open(&fresh_set, KEY).expect("a fresh set");
        let want_set = [
            objects(&fresh_set.join("shared.db")),
            objects(&fresh_set.join("projects").join(format!("{KEY}.db"))),
        ];

        for (version, _) in READER_ARMS {
            if *version >= SCHEMA_VERSION {
                continue;
            }
            let version = *version;
            if version < 44 {
                // Before the split there was one file, holding every table.
                let dir = temp(&format!("one-{version}"));
                let path = dir.join("one.db");
                Store::open(&path).expect("a store to rewind");
                rewind(&Connection::open(&path).expect("a connection"), version);
                Store::open(&path)
                    .unwrap_or_else(|e| panic!("a store from version {version} migrates: {e}"));
                let got = objects(&path);
                let missing: Vec<&String> = want_one.difference(&got).collect();
                assert!(
                    missing.is_empty(),
                    "a store migrated from version {version} lost what a fresh one has: {missing:#?}"
                );
                continue;
            }

            let dir = temp(&format!("set-{version}"));
            split::StoreSet::open(&dir, KEY).expect("a set to rewind");
            let paths = [
                dir.join("shared.db"),
                dir.join("projects").join(format!("{KEY}.db")),
            ];
            for path in &paths {
                rewind(&Connection::open(path).expect("a connection"), version);
            }
            split::open_handle(&dir, KEY, true)
                .unwrap_or_else(|e| panic!("a set from version {version} migrates: {e}"));
            for (index, path) in paths.iter().enumerate() {
                let got = objects(path);
                let missing: Vec<&String> = want_set[index].difference(&got).collect();
                let extra: Vec<&String> = got
                    .difference(&want_set[index])
                    .filter(|object| !tolerated(object))
                    .collect();
                assert!(
                    missing.is_empty(),
                    "a set migrated from version {version} is missing from {}: {missing:#?}",
                    path.display()
                );
                assert!(
                    extra.is_empty(),
                    "a set migrated from version {version} holds in {} what a fresh one does \
                     not - a table an arm put in the wrong file: {extra:#?}",
                    path.display()
                );
            }
        }
    }

    /// The parse the comparison rides on: a version's arms are read off the source, and each one's
    /// batch is resolved from the module it names - so a new arm or a new batch is covered by
    /// `migrating_from_each_recorded_version_equals_a_fresh_set` the day it is written.
    #[test]
    fn every_arm_names_the_batches_this_parse_can_read() {
        let arms = arms();
        assert_eq!(
            arms.len(),
            READER_ARMS.len(),
            "the parse found {} arms and the tree records {}",
            arms.len(),
            READER_ARMS.len()
        );
        for (version, body) in &arms {
            for (at, _) in body.match_indices("::") {
                let module_name: String = body[..at]
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                let const_name: String = body[at + 2..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                // Only a `module::CONST` is a batch: a doc comment naming `harnessd::modes` is not.
                if const_name.is_empty()
                    || !const_name
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
                {
                    continue;
                }
                assert!(
                    module(&module_name).is_some(),
                    "arm {version} names `{module_name}::{const_name}`, which this test cannot \
                     read a batch out of - add it to `module` or the rewind leaves its tables \
                     behind"
                );
            }
        }
    }
}

/// The name rule, as the store keeps it: one live main session of one FOLDER to a name. These are
/// the store's own half of what `-r NAME` and the bridge promise - `meaning` is the other half.
mod names {
    use super::*;

    fn put(s: &Store, id: &str, folder: &str, title: Option<&str>) {
        s.put_session(&SessionRecord {
            id: id.into(),
            title: title.map(Into::into),
            model_id: "qwen".into(),
            dialect_sha: "d".into(),
            workspace_root: folder.into(),
            owner: "operator".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
    }

    fn dir(tag: &str) -> letibot_testenv::TempDir {
        let d = letibot_testenv::TempDir::new(&format!("name-{tag}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Two spellings of one folder are one folder: `/w`, `/w/` and a symlink to it are a single
    /// scope, so a name cannot be held twice by spelling the path differently.
    #[test]
    fn a_folder_is_its_canonical_path() {
        let root = dir("canon");
        let real = root.join("proj");
        std::fs::create_dir_all(&real).unwrap();
        let link = root.join("through-a-link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let real_s = real.to_string_lossy().into_owned();
        let trailing = format!("{real_s}/");
        let link_s = link.to_string_lossy().into_owned();

        let s = store();
        put(&s, "s-1", &real_s, Some("one"));
        // A trailing slash and a symlink are the SAME folder: a session written in either spelling
        // may not hold `one` again, and the row's own spelling is the one the rule reads.
        for (at, spelling) in [&trailing, &link_s].into_iter().enumerate() {
            let id = format!("s-aside-{at}");
            put(&s, &id, spelling, None);
            let e = s
                .rename_unique(&id, "one")
                .expect_err(&format!("{spelling} is the same folder"));
            assert!(e.to_string().contains("s-1"), "{e}");
        }
        // And a second session in that folder may keep its own name.
        put(&s, "s-2", &link_s, Some("two"));
        assert_eq!(s.title("s-2").unwrap().as_deref(), Some("two"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An archived session frees its name, the clash a live holder causes says which archived
    /// session used to answer to it, and a row that comes back to a taken name is dashed.
    #[test]
    fn an_archived_session_frees_its_name_and_says_so() {
        let s = store();
        put(&s, "s-old", "/w", Some("night shift"));
        s.set_archived("s-old", true, Some("a week ago")).unwrap();
        // Free now, so a live session takes it without a dash.
        put(&s, "s-new", "/w", None);
        s.rename_unique("s-new", "night shift").unwrap();

        // An archived row is not under the rule - its name is nobody's address - so it may be
        // renamed to a name a live session holds, and the DASH is decided when it comes back.
        put(&s, "s-other", "/w", Some("day shift"));
        s.set_archived("s-other", true, None).unwrap();
        s.rename_unique("s-other", "night shift")
            .expect("an archived name is not an address");

        // A live holder AND an archived one of the same name: the refusal names the live one and
        // says the archived one used to answer to it too.
        let s2 = store();
        put(&s2, "s-away", "/w", Some("shared"));
        s2.set_archived("s-away", true, None).unwrap();
        put(&s2, "s-live", "/w", Some("shared"));
        put(&s2, "s-third", "/w", None);
        let e = s2.rename_unique("s-third", "shared").unwrap_err();
        let said = e.to_string();
        assert!(
            said.contains("s-live") && said.contains("s-away") && said.contains("archived"),
            "{said}"
        );

        // Coming back to a name a live session has taken: the counter rule, and it is SAID.
        assert_eq!(
            s.set_archived("s-old", false, None).unwrap().as_deref(),
            Some("night shift-2")
        );
        assert_eq!(
            s.title("s-old").unwrap().as_deref(),
            Some("night shift-2"),
            "the returning session is the one that moves"
        );
        assert_eq!(s.title("s-new").unwrap().as_deref(), Some("night shift"));
    }

    /// A subagent is not addressed by name, so it never holds one: its title may be its parent's,
    /// and renaming it to a name a main session holds is allowed.
    #[test]
    fn a_subagent_does_not_hold_a_name() {
        let s = store();
        put(&s, "s-1", "/w", Some("the work"));
        s.put_session(&SessionRecord {
            id: "s-child".into(),
            title: Some("the work".into()),
            model_id: "qwen".into(),
            dialect_sha: "d".into(),
            workspace_root: "/w".into(),
            owner: "operator".into(),
            role: None,
            approvers: vec![],
            parent_session_id: Some("s-1".into()),
        })
        .expect("a child may share its parent's title");
        put(&s, "s-2", "/w", None);
        s.rename_unique("s-child", "the work")
            .expect("still a child");
        let e = s.rename_unique("s-2", "the work").unwrap_err();
        assert!(
            e.to_string().contains("s-1"),
            "the MAIN session holds it: {e}"
        );
    }

    /// A title nobody typed is a label, not a claim on an address: the low-level write dashes it
    /// rather than refusing, because a package, a shadow, a reviewer, a restore or a test writing a
    /// row must never be the reason a session cannot open.
    #[test]
    fn a_title_somebody_else_holds_is_dashed_and_never_refused() {
        let s = store();
        put(&s, "s-1", "/w", Some("a session"));
        put(&s, "s-2", "/w", Some("A Session"));
        put(&s, "s-3", "/w", Some("a session"));
        assert_eq!(s.title("s-1").unwrap().as_deref(), Some("a session"));
        assert_eq!(
            s.title("s-2").unwrap().as_deref(),
            Some("A Session-2"),
            "the dash keeps the caller's own spelling and takes the first free number"
        );
        assert_eq!(
            s.title("s-3").unwrap().as_deref(),
            Some("a session-3"),
            "and the next one skips a number already held, whatever its case"
        );
        // A name of its own is not a clash: a rename to the name a session ALREADY answers to goes
        // through untouched, which is what makes reopening a stored session safe.
        s.rename_unique("s-1", "a session").expect("its own name");
        assert_eq!(s.title("s-1").unwrap().as_deref(), Some("a session"));
        // A child holds nothing, so it keeps the title it was given.
        s.put_session(&SessionRecord {
            id: "s-child".into(),
            title: Some("a session".into()),
            model_id: "qwen".into(),
            dialect_sha: "d".into(),
            workspace_root: "/w".into(),
            owner: "operator".into(),
            role: None,
            approvers: vec![],
            parent_session_id: Some("s-1".into()),
        })
        .expect("a child may share its parent's title");
        assert_eq!(s.title("s-child").unwrap().as_deref(), Some("a session"));
        // Another folder is another scope.
        put(&s, "s-elsewhere", "/other", Some("a session"));
        assert_eq!(
            s.title("s-elsewhere").unwrap().as_deref(),
            Some("a session")
        );
    }

    /// The row keeps the title it was given, spaces and all: the column is the bytes a listing
    /// draws, so a store that trimmed it would shorten a name nobody asked it to shorten. A title
    /// with nothing but space in it is no name at all, which is what an empty title means.
    #[test]
    fn a_title_is_written_as_it_was_given() {
        let s = store();
        put(&s, "s-1", "/w", Some("  the deck  "));
        assert_eq!(s.title("s-1").unwrap().as_deref(), Some("  the deck  "));
        put(&s, "s-2", "/w", Some("   "));
        assert_eq!(s.title("s-2").unwrap(), None);
    }

    /// Two connections renaming to one name at once: the file decides, exactly one wins, and the
    /// loser is told who has it. Not a read before a write - the read would let both through.
    #[test]
    fn two_renames_at_once_cannot_both_win() {
        let at = dir("race");
        let file = at.join("sessions.db");
        {
            let s = Store::open(&file).unwrap();
            put(&s, "s-1", "/w", None);
            put(&s, "s-2", "/w", None);
        }
        let (a, b) = (
            Store::open_private(&file).unwrap(),
            Store::open_private(&file).unwrap(),
        );
        let go = std::sync::Arc::new(std::sync::Barrier::new(2));
        let run = |store: Store, id: &'static str, go: std::sync::Arc<std::sync::Barrier>| {
            std::thread::spawn(move || {
                go.wait();
                store
                    .rename_unique(id, "the same name")
                    .map_err(|e| e.to_string())
            })
        };
        let (first, second) = (run(a, "s-1", go.clone()), run(b, "s-2", go));
        let results = [first.join().unwrap(), second.join().unwrap()];
        let won = results.iter().filter(|r| r.is_ok()).count();
        assert_eq!(won, 1, "exactly one rename won: {results:?}");
        let lost = results
            .iter()
            .find_map(|r| r.as_ref().err())
            .expect("a loser");
        assert!(lost.contains("taken in this folder by"), "{lost}");
    }

    /// The auto title is a default, never an overwrite: a name that lands between the check and
    /// the write wins, and the derivation reports that it lost instead of clobbering it.
    #[test]
    fn a_rename_that_lands_first_beats_the_auto_title() {
        let s = store();
        put(&s, "s-1", "/w", None);
        s.rename_unique("s-1", "typed by a person").unwrap();
        assert_eq!(
            s.name_default("s-1", "from-the-first-message").unwrap(),
            None
        );
        assert_eq!(
            s.title("s-1").unwrap().as_deref(),
            Some("typed by a person")
        );
        // And with nothing in the way it takes the base, then dashes.
        put(&s, "s-2", "/w", None);
        put(&s, "s-3", "/w", None);
        assert_eq!(
            s.name_default("s-2", "fix-parser").unwrap().as_deref(),
            Some("fix-parser")
        );
        assert_eq!(
            s.name_default("s-3", "fix-parser").unwrap().as_deref(),
            Some("fix-parser-2")
        );
    }

    /// A name that reads as an id is refused where a person types one, so the two can never be
    /// two spellings of one answer.
    #[test]
    fn a_name_that_reads_as_an_id_is_refused() {
        let s = store();
        put(&s, "s-1", "/w", None);
        for bad in ["s-17", "cc@folder:name", "S 17"] {
            let e = s
                .rename_unique("s-1", bad)
                .expect_err(&format!("{bad} reads as an id"));
            assert!(e.to_string().contains("not a session name"), "{bad}: {e}");
        }
        s.rename_unique("s-1", "a session name").expect("a name");
        // A row that already has one keeps it: the rule is about what a person TYPES.
        put(&s, "s-2", "/w", None);
        s.set_title("s-2", "cc-legacy")
            .expect("a stored name is not refused");
    }

    /// What a typed name means: the live exact one first, then a prefix, then an archived row.
    /// A caller with no way to ask a person gets a refusal that names what to do instead.
    #[test]
    fn a_typed_name_means_exact_then_prefix_then_archived() {
        let s = store();
        put(&s, "s-1", "/w", Some("gate repair"));
        put(&s, "s-2", "/w", Some("gate repair again"));
        put(&s, "s-old", "/w", Some("gate watch"));
        s.set_archived("s-old", true, None).unwrap();
        put(&s, "s-elsewhere", "/other", Some("gate repair"));

        assert_eq!(
            s.meaning(&["/w".into()], "gate repair")
                .unwrap()
                .opened("gate repair")
                .unwrap(),
            "s-1"
        );
        assert_eq!(
            s.meaning(&["/w".into()], "gate-repair")
                .unwrap()
                .opened("gate-repair")
                .unwrap(),
            "s-1",
            "the slug is the same name"
        );
        let prefixes = s.meaning(&["/w".into()], "gate").unwrap();
        assert!(
            matches!(&prefixes, Meaning::Prefixes(rows) if rows.len() == 2),
            "{prefixes:?}"
        );
        let e = prefixes.opened("gate").unwrap_err();
        assert!(
            e.contains("s-1") && e.contains("s-2") && e.contains("Use the id"),
            "{e}"
        );
        let away = s.meaning(&["/w".into()], "gate watch").unwrap();
        assert!(
            matches!(&away, Meaning::Archived(rows) if rows[0].id == "s-old"),
            "{away:?}"
        );
        assert!(away.opened("gate watch").unwrap_err().contains("archived"));
        assert_eq!(
            s.meaning(&["/w".into()], "nothing here").unwrap(),
            Meaning::Nothing
        );
        assert!(matches!(
            s.meaning(&["/w".into(), "/other".into()], "gate repair").unwrap(),
            Meaning::Ambiguous(rows) if rows.len() == 2
        ));
    }

    /// The file's rule is built by the migration: two rows that already shared a name of one
    /// folder are separated, and the index exists afterwards. Written as a v61 store would have -
    /// no keys, no index - because that is the shape the arm has to carry forward.
    #[test]
    fn the_name_migration_dashes_the_duplicates_it_finds() {
        let at = dir("migrate");
        let file = at.join("sessions.db");
        {
            let s = Store::open(&file).unwrap();
            put(&s, "s-1", "/w", Some("same"));
            put(&s, "s-2", "/w", None);
        }
        {
            // The shape a build older than v62 leaves: no index, no key on the row it names.
            let conn = rusqlite::Connection::open(&file).unwrap();
            conn.execute_batch(
                "DROP INDEX session_live_name;
                 UPDATE session SET title = 'same', name_slug = NULL WHERE id = 's-2';
                 UPDATE session SET name_slug = NULL;",
            )
            .unwrap();
        }
        let s = Store::open(&file).unwrap();
        assert_eq!(s.title("s-1").unwrap().as_deref(), Some("same"));
        assert_eq!(
            s.title("s-2").unwrap().as_deref(),
            Some("same-2"),
            "the older session keeps the name it has been answering to"
        );
        let indexed: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master \
                  WHERE type = 'index' AND name = 'session_live_name'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(indexed, 1, "the migration builds the index");
        // And it refuses now.
        put(&s, "s-3", "/w", None);
        assert!(s.rename_unique("s-3", "same").is_err());
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }
}

/// The operator's box, as a number: a daemon with **516 sessions**. A listing over it is what the
/// head's list and the panes ask for every couple of seconds, and what the store's one connection is
/// held by while they do - so it is bounded here, and the number is printed because a bound nobody
/// measured is a guess. On this Mac, a set of 516 sessions with 400 rows each (an 857 MB project
/// file) listed in 12-16 ms; 2000 sessions of 20 rows in one file in 26 ms. The bound is far above
/// both: it exists to catch a return to per-row work, not to hold a busy box to a millisecond.
#[test]
fn a_listing_over_five_hundred_sessions_answers_in_the_time_a_list_should() {
    let dir = letibot_testenv::TempDir::new("letibot-516");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let s = set_of(&dir, 516, 40);
    // Warm: the first listing is the store's own open and its page reads.
    let rows = s.list_sessions().unwrap();
    assert_eq!(rows.len(), 516);
    let t = std::time::Instant::now();
    for _ in 0..3 {
        let rows = s.list_sessions().unwrap();
        assert_eq!(rows.len(), 516);
    }
    let each = t.elapsed().as_millis() / 3;
    eprintln!("list_sessions(516 sessions x 40 rows): {each} ms each");
    assert!(
        each < 400,
        "a listing over 516 sessions took {each} ms; it measured 12-16 ms at 516 x 400 rows"
    );
    // And it is still one statement per page of ids rather than one per session: a batch that never
    // ran would leave every row's history columns as the index has them, which is zero rows.
    assert!(
        rows.iter().all(|r| r.items == 40),
        "every row's history came from its project file"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Finding 12's rule, said as a test: a listing is the sessions that are IN the list, and
/// `archived_ms IS NULL` is what that means. An archived session is not drawn, is still reachable by
/// the caller that asks for it (`--archived` is `Archived::Any`, `--archived-only` is `Yes`), and
/// nothing is deleted - the row, its transcript and its history keep answering.
#[test]
fn a_listing_leaves_archived_sessions_out_and_the_cli_filter_puts_them_back() {
    let s = store();
    let p = prefix();
    let prefix_id = s.put_stable_prefix(&p).unwrap();
    for id in ["s-live", "s-old", "s-ancient"] {
        s.put_session(&SessionRecord {
            id: id.into(),
            title: None,
            model_id: "qwen".into(),
            dialect_sha: p.dialect_sha.clone(),
            workspace_root: "/w".into(),
            owner: "o".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
        s.put_transcript(&format!("tr-{id}"), id, &prefix_id)
            .unwrap();
    }
    for id in ["s-old", "s-ancient"] {
        s.set_archived(id, true, Some("settled")).unwrap();
    }
    let listed = |a: Archived| -> Vec<String> {
        let mut ids: Vec<String> = s
            .list_sessions_archived(a)
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(
        listed(Archived::No),
        vec!["s-live"],
        "the default is the list itself"
    );
    assert_eq!(
        listed(Archived::Yes),
        vec!["s-ancient", "s-old"],
        "--archived-only"
    );
    assert_eq!(
        listed(Archived::Any),
        vec!["s-ancient", "s-live", "s-old"],
        "--archived puts them back in the list"
    );
    // Out of the list, never out of reach: the row still answers, history and all.
    let one = s
        .session("s-old")
        .unwrap()
        .expect("an archived session is readable");
    assert!(one.archived_ms.is_some(), "the row keeps when it went");
    assert_eq!(one.archived_reason.as_deref(), Some("settled"));
    assert_eq!(one.transcript_id.as_deref(), Some("tr-s-old"));
}

/// The store's side of a daemon with many sessions: a session's own open processes are ITS rows, and
/// `open_processes` - the supervisor's question - is every session's. A read that costs the store per
/// session is a daemon that reads n² rows a tick, which is what a session-held read must not be.
#[test]
fn a_sessions_open_processes_are_its_own_rows_and_not_the_stores() {
    let s = store();
    let (_tr, prefix_id) = seeded(&s);
    let mut all = 0usize;
    for i in 0..40 {
        let id = format!("s-{i}");
        s.put_session(&SessionRecord {
            id: id.clone(),
            title: None,
            model_id: "qwen".into(),
            dialect_sha: "d".into(),
            workspace_root: "/w".into(),
            owner: "o".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .unwrap();
        s.put_transcript(&format!("hist-{i}"), &id, &prefix_id)
            .unwrap();
        for handle in ["j1", "j2"] {
            let mut p = ProcessRecord::starting(id.clone(), handle, None, 900 + i as u32);
            p.state = ProcState::Running;
            s.put_process(&p).unwrap();
            all += 1;
        }
    }
    // One session that ended its job: an ended row is not open, and neither read reports it.
    let mut done = ProcessRecord::starting("s-1", "j9", None, 5);
    done.state = ProcState::Done;
    s.put_process(&done).unwrap();

    let whole = s.open_processes().unwrap();
    assert_eq!(
        whole.len(),
        all,
        "the supervisor's read is every session's rows"
    );
    let mine = s.open_processes_of("s-7").unwrap();
    assert_eq!(mine.len(), 2, "one session's read is two rows, not {all}");
    assert!(mine.iter().all(|p| p.session == "s-7"));
    assert!(s.open_processes_of("nobody").unwrap().is_empty());
}

/// A page of ids is ONE statement: 600 sessions in a set cross three [`HISTORY_BATCH`] pages, and
/// the row at the far side of a page break is filled from its own history - the mistake a batched
/// read makes is pairing a page's answer with another page's rows.
#[test]
fn a_history_batch_fills_every_row_of_its_page() {
    let dir = letibot_testenv::TempDir::new("letibot-batch");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let s = set_of(&dir, 600, 3);
    const { assert!(HISTORY_BATCH < 600, "the fixture must cross a page break") };
    let rows = s.list_sessions().unwrap();
    assert_eq!(rows.len(), 600);
    for r in &rows {
        assert_eq!(r.items, 3, "{} was not filled from its own history", r.id);
        assert_eq!(
            r.transcript_id.as_deref(),
            Some(format!("tr-{}", r.id.trim_start_matches("sess-")).as_str()),
            "{} names another session's transcript",
            r.id
        );
    }
    // Every page is covered: the first row of the second page and the last of the third.
    for id in ["sess-0", "sess-255", "sess-256", "sess-599"] {
        let one = s.session(id).unwrap().unwrap_or_else(|| panic!("{id}"));
        assert_eq!(one.items, 3, "{id} was left as the index had it");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session's subagent model is a fact of the SESSION (`session.subagent_model`): it reads back
/// through a reopen, `None` says *never chosen* rather than *the local server*, and clearing it is
/// a write like any other. A row written before the column existed reads `None`, which is what
/// every session that never chose one is.
#[test]
fn the_subagent_model_is_a_sessions_fact_that_survives_a_reopen() {
    let dir = letibot_testenv::TempDir::new("letibot-subagent-model");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sessions.db");
    {
        let s = Store::open(&path).unwrap();
        seeded(&s);
        assert_eq!(
            s.subagent_model("sess-1").unwrap(),
            None,
            "a session that never chose inherits the tree's `[subagents] model`"
        );
        s.set_subagent_model("sess-1", Some("deepseek/deepseek-flash"))
            .unwrap();
    }
    {
        // A second opener - the restart - and the write is still there.
        let s = Store::open(&path).unwrap();
        assert_eq!(
            s.subagent_model("sess-1").unwrap().as_deref(),
            Some("deepseek/deepseek-flash")
        );
        s.set_subagent_model("sess-1", None).unwrap();
        assert_eq!(s.subagent_model("sess-1").unwrap(), None);
    }
    // And a store walked back to before the column: the migration adds it, and its rows say NULL.
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute("ALTER TABLE session DROP COLUMN subagent_model", [])
            .unwrap();
        c.execute("UPDATE schema_version SET version = 63", [])
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(
        s.subagent_model("sess-1").unwrap(),
        None,
        "a row written before v64 is not a choice the operator made"
    );
    // An id this store does not hold is refused rather than silently written nowhere.
    assert!(
        s.set_subagent_model("sess-nobody", Some("local")).is_err(),
        "a write against a missing row says so"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session's RUNNING-subagent cap is a fact of the SESSION (`session.subagent_cap`), beside
/// `subagent_model` and for its reason: `/subagents N` moves one session's number, and a config file
/// holds one answer for every daemon. It reads back through a reopen, `None` says *the tree's
/// `[subagents] max_running` is in force* rather than *no cap*, and zero is refused rather than
/// written - the number can be moved but not switched off, which is the config's rule too.
#[test]
fn the_subagent_cap_is_a_sessions_fact_that_survives_a_reopen() {
    let dir = letibot_testenv::TempDir::new("letibot-subagent-cap");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sessions.db");
    {
        let s = Store::open(&path).unwrap();
        seeded(&s);
        assert_eq!(
            s.subagent_cap("sess-1").unwrap(),
            None,
            "a session that never set one runs under the tree's `[subagents] max_running`"
        );
        s.set_subagent_cap("sess-1", Some(3)).unwrap();
        assert_eq!(s.subagent_cap("sess-1").unwrap(), Some(3));
        assert!(
            s.set_subagent_cap("sess-1", Some(0)).is_err(),
            "a cap of zero admits nothing, and the config refuses that number too"
        );
        assert_eq!(
            s.subagent_cap("sess-1").unwrap(),
            Some(3),
            "the refusal wrote nothing"
        );
    }
    {
        // A second opener - the restart - and the number is still there.
        let s = Store::open(&path).unwrap();
        assert_eq!(s.subagent_cap("sess-1").unwrap(), Some(3));
        s.set_subagent_cap("sess-1", None).unwrap();
        assert_eq!(
            s.subagent_cap("sess-1").unwrap(),
            None,
            "clearing is a write like any other"
        );
    }
    // A store that never had the column, built the way a fixture hand-writes one: the v67 arm adds
    // it and every row says NULL, which is the config's number in force - what that store always
    // meant. Not `ALTER TABLE ... DROP COLUMN`: the cap is this table's newest column, and sqlite
    // refuses that drop for the reason `schema_without_session_starter` spells out.
    let prior = dir.join("pre-v67.db");
    {
        let c = rusqlite::Connection::open(&prior).unwrap();
        c.execute_batch(&schema_without_subagent_cap()).unwrap();
        // A version row, not an UPDATE: tables with no version read as an interrupted creation.
        c.execute("INSERT INTO schema_version (version) VALUES (66)", [])
            .unwrap();
    }
    let s = Store::open(&prior).unwrap();
    seeded(&s);
    assert_eq!(
        s.subagent_cap("sess-1").unwrap(),
        None,
        "a row written before the column is not a cap the operator set"
    );
    s.set_subagent_cap("sess-1", Some(12)).unwrap();
    assert_eq!(
        s.subagent_cap("sess-1").unwrap(),
        Some(12),
        "the arm made a column a write lands in"
    );
    // An id this store does not hold is refused rather than silently written nowhere.
    assert!(
        s.set_subagent_cap("sess-nobody", Some(4)).is_err(),
        "a write against a missing row says so"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `SCHEMA_SQL` without `session.subagent_cap`: the schema a v66 store has. The cut runs from the
/// comma that ends the definition BEFORE the cap to the table's own `)` - and takes the cap's
/// comment with it, since the newest column of a table carries no comma of its own.
fn schema_without_subagent_cap() -> String {
    let at = SCHEMA_SQL
        .find("subagent_cap")
        .expect("`session` has a `subagent_cap` column");
    let head = &SCHEMA_SQL[..at];
    // `starter` is the column before it, and the comma that ends its definition is the first one
    // AFTER its name - the nearest comma before the cap is inside `starter`'s comment.
    let starter = head.rfind("starter").expect("the column before the cap");
    let comma = starter
        + SCHEMA_SQL[starter..]
            .find(',')
            .expect("the comma that ends its definition");
    let close = at
        + SCHEMA_SQL[at..]
            .find("\n);")
            .expect("the end of the `session` table");
    format!("{}{}", &SCHEMA_SQL[..comma], &SCHEMA_SQL[close..])
}

/// `SCHEMA_SQL` without `session.starter`: the schema a v64 store has, which is what a fixture
/// that wants a store the column was never in needs. The cut runs from the comma that ends the
/// definition BEFORE `starter` to the table's own `)` - the one column, because the newest is the
/// last - and takes the index over it with it, since a partial index on a column the schema does
/// not have is a CREATE that fails.
///
/// Not `ALTER TABLE session DROP COLUMN starter`: dropping a table's LAST column makes sqlite cut
/// at the nearest comma in the raw `CREATE TABLE`, which here sits inside a `--` comment, so the
/// rewritten schema never closes (`incomplete input`).
fn schema_without_session_starter() -> String {
    // Everything from the column before `starter` onwards: the comma that ends that column's
    // definition, `starter` itself, its comment, and the table's own `)`.
    let at = SCHEMA_SQL
        .find("subagent_model")
        .expect("`session` has a `subagent_model` column");
    let rest = &SCHEMA_SQL[at..];
    let comma = at + rest.find(',').expect("the comma that ends its definition");
    let close = at + rest.find("\n);").expect("the end of the `session` table");
    let cut = format!("{}{}", &SCHEMA_SQL[..comma], &SCHEMA_SQL[close..]);
    // And the index over the column, spelled the same in `SCHEMA_SQL` as in the v65 arm.
    let index = STARTER_INDEX_SQL.trim();
    let mark = cut.find(index).expect("the index over the column");
    format!("{}{}", &cut[..mark], &cut[mark + index.len()..])
}

/// A session's STARTER is the seat that opened it, written once and kept where every process can
/// read it back: the bridge's hold on a session is this fact, not a map in the process that made
/// it. A store walked back to before the column gives every row `None`, which is *nobody said* -
/// a hold no seat re-derives - rather than a guess made from the parent edge.
#[test]
fn a_sessions_starter_is_the_seat_that_opened_it_and_survives_a_reopen() {
    let dir = letibot_testenv::TempDir::new("letibot-starter");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sessions.db");
    let seat = "lab2x1/cc-7c1f";
    {
        let s = Store::open(&path).unwrap();
        seeded(&s);
        assert_eq!(s.session_starter("sess-1").unwrap(), None);
        assert!(
            s.sessions_started_by(seat).unwrap().is_empty(),
            "a session nobody said started is nobody's hold"
        );
        s.set_session_starter("sess-1", seat).unwrap();
        assert!(
            s.set_session_starter("sess-1", "  \u{20}").is_err(),
            "an empty starter says nothing and is refused rather than written"
        );
        assert!(
            s.set_session_starter("sess-nobody", seat).is_err(),
            "a hold recorded against no session is a hold its seat never gets back"
        );
    }
    {
        // A second opener - the reconnected seat's own read.
        let s = Store::open(&path).unwrap();
        assert_eq!(s.session_starter("sess-1").unwrap().as_deref(), Some(seat));
        let mine = s.sessions_started_by(seat).unwrap();
        assert_eq!(mine.len(), 1, "{mine:?}");
        assert_eq!(mine[0].id, "sess-1");
        assert!(!mine[0].archived);
        assert!(
            s.sessions_started_by("lab2x1/cc-other").unwrap().is_empty(),
            "the hold is the seat's: another seat's read is empty"
        );
        assert!(
            s.sessions_started_by("").unwrap().is_empty(),
            "a bridge that cannot say who it is holds nothing"
        );
    }
    // And a store whose schema predates the column: the migration adds it, and its rows say NULL.
    // It starts from a store the column was never in rather than dropping it from the one above -
    // see `schema_without_session_starter` for why the drop is refused on this table - and then
    // takes the column back the way a real upgrade does, so the walk-back below is the same one
    // every other fixture in this file does.
    let prior = dir.join("pre-v65.db");
    {
        let c = rusqlite::Connection::open(&prior).unwrap();
        c.execute_batch(&schema_without_session_starter()).unwrap();
        // A version row, not an UPDATE: tables and no version read as an interrupted creation and
        // `Store::open` refuses the file rather than guess at it.
        c.execute("INSERT INTO schema_version (version) VALUES (64)", [])
            .unwrap();
    }
    {
        // The upgrade arrives over a store that never had the column, and a row written into it
        // before any seat said so is nobody's hold.
        let s = Store::open(&prior).unwrap();
        seeded(&s);
        assert_eq!(s.session_starter("sess-1").unwrap(), None);
        assert!(s.sessions_started_by(seat).unwrap().is_empty());
        s.set_session_starter("sess-1", seat).unwrap();
    }
    {
        let c = rusqlite::Connection::open(&prior).unwrap();
        // The index first: sqlite refuses to drop a column one of its indexes names.
        c.execute("DROP INDEX session_by_starter", []).unwrap();
        c.execute("ALTER TABLE session DROP COLUMN starter", [])
            .unwrap();
        c.execute("UPDATE schema_version SET version = 64", [])
            .unwrap();
    }
    let s = Store::open(&prior).unwrap();
    assert_eq!(
        s.session_starter("sess-1").unwrap(),
        None,
        "a row written before v65 does not claim a seat it never named"
    );
    assert!(s.sessions_started_by(seat).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `/remote-control` is the session's own row, off by default, and a child's row is its
/// own - it never inherits the parent's exposure.
#[test]
fn remote_control_is_off_by_default_and_never_inherited() {
    let s = Store::open_in_memory().unwrap();
    let (_, _) = seeded(&s);
    assert!(!s.remote_control("sess-1").unwrap());
    assert!(s.remote_control_sessions().unwrap().is_empty());

    s.set_remote_control("sess-1", true).unwrap();
    assert!(s.remote_control("sess-1").unwrap());
    assert_eq!(
        s.remote_control_sessions()
            .unwrap()
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["sess-1"]
    );

    s.put_session(&SessionRecord {
        id: "sess-child".into(),
        title: None,
        model_id: "qwen".into(),
        dialect_sha: "d".into(),
        workspace_root: "/w/child".into(),
        owner: "deadtrickster".into(),
        role: None,
        approvers: vec![],
        parent_session_id: Some("sess-1".into()),
    })
    .unwrap();
    assert!(
        !s.remote_control("sess-child").unwrap(),
        "a child starts off whatever its parent's exposure is"
    );

    s.set_remote_control("sess-1", false).unwrap();
    assert!(s.remote_control_sessions().unwrap().is_empty());
}

/// A store that never heard of `remote_control` (schema 73) migrates to 74 additively: every
/// existing row reads as not exposed.
#[test]
fn a_store_before_remote_control_migrates_to_off() {
    let dir = letibot_testenv::TempDir::new("letibot-v74");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sessions.db");
    let s = Store::open(&path).unwrap();
    let (_, _) = seeded(&s);
    drop(s);
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute("ALTER TABLE session DROP COLUMN remote_control", [])
            .unwrap();
        c.execute("UPDATE schema_version SET version = 73", [])
            .unwrap();
    }
    let s = Store::open(&path).expect("a store at 73 migrates up");
    assert_eq!(s.stored_schema_version().unwrap(), SCHEMA_VERSION);
    assert!(
        !s.remote_control("sess-1").unwrap(),
        "a row from before v74 reads as not exposed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `n` sessions of `items` rows each in a SPLIT SET, which is the shape this box's daemon has:
/// an index file and one project file per project, so a listing fills four columns per row from
/// the project file with one query each.
fn set_of(dir: &std::path::Path, n: usize, items: u32) -> Store {
    let s = Store::open_set(dir, "42ce9f1aae08").unwrap();
    let p = prefix();
    let prefix_id = s.put_stable_prefix(&p).unwrap();
    let text = "y".repeat(2000);
    for i in 0..n {
        let id = format!("sess-{i}");
        s.put_session(&SessionRecord {
            id: id.clone(),
            title: None,
            model_id: "qwen".into(),
            dialect_sha: p.dialect_sha.clone(),
            workspace_root: format!("/w/{}", i % 7),
            owner: "o".into(),
            role: None,
            approvers: vec![],
            parent_session_id: (i > 0 && i % 10 == 0).then(|| "sess-0".to_string()),
        })
        .unwrap();
        let tr = format!("tr-{i}");
        s.put_transcript(&tr, &id, &prefix_id).unwrap();
        let mut ledger = TokenLedger::new(&tr, &p.tokens).unwrap();
        let item = TranscriptItem::Assistant {
            text: text.clone(),
            tool_calls: vec![],
            truncated: false,
        };
        let mut rows = Vec::new();
        for seq in 0..items {
            let toks = vec![seq + 1; 32];
            let row = ledger
                .append(&format!("it-{i}-{seq}"), &toks)
                .unwrap()
                .clone();
            rows.push((row, toks));
        }
        s.append_items(&tr, 0, rows.iter().map(|(r, t)| (&item, r, t.as_slice())))
            .unwrap();
    }
    s
}

/// head-api reads the store read-only; a store still on the schema before `remote_control` has no
/// exposed sessions rather than an error.
#[test]
fn a_store_without_the_remote_control_column_lists_no_exposed_sessions() {
    let s = Store::open_in_memory().unwrap();
    let (_, _) = seeded(&s);
    s.conn()
        .execute_batch("ALTER TABLE session DROP COLUMN remote_control")
        .unwrap();
    assert!(s.remote_control_sessions().unwrap().is_empty());
}
