//! The recall offer against a real store and fork chain: a turn about "etcd reference-format
//! archives" left behind by compaction, then "remember how we built the etcd archives?". No model
//! and no network: the point is the index and the line.

use std::path::{Path, PathBuf};

use letibot_harnessd::recall_index;
use letibot_harnessd::recall_offer::{LOG, Offers};
use letibot_tokencore::ledger::LedgerRow;
use letibot_tokencore::store::{SessionRecord, StablePrefixRecord, Store};
use letibot_transcript::{SystemOrigin, ToolCall, ToolOutcome, TranscriptItem, UserPart};

/// A directory that removes itself.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-recall-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("making the scratch dir");
        Dir(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: letibot_transcript::Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn assistant(text: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: Vec::new(),
        truncated: false,
    }
}

fn result(name: &str, payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: "c1".into(),
        name: name.into(),
        outcome: ToolOutcome::Ok,
        payload: payload.into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

fn row(seq: u32) -> LedgerRow {
    LedgerRow {
        item_id: format!("i{seq}"),
        // The fixture seats a three-token prefix, so row 0 starts after it.
        tok_offset: 3 + seq,
        tok_len: 1,
        h_k: [0u8; 32],
    }
}

/// A session whose earlier turn built the etcd archives, compacted into `#t1`: the work is in `#t0`,
/// which the prompt no longer carries, and the live transcript holds only the summary and the turn
/// in hand. Returns the store, the session id and the live transcript's id.
fn store_with_a_compaction(dir: &Path, workspace: &Path) -> (Store, String, String, String) {
    let store = Store::open(&dir.join("sessions.db")).expect("opening the store");
    let session_id = "s-etcd".to_string();
    store
        .put_session(&SessionRecord {
            id: session_id.clone(),
            title: Some("the store split".into()),
            model_id: "m".into(),
            dialect_sha: "d".into(),
            workspace_root: workspace.display().to_string(),
            owner: "dead".into(),
            approvers: vec![],
            role: None,
            parent_session_id: None,
        })
        .expect("putting the session");
    let prefix = StablePrefixRecord {
        dialect_sha: "d".into(),
        system: "you are letibot".into(),
        tools_json: vec![],
        tokens: vec![1, 2, 3],
        h_init: [0u8; 32],
        vocab_source: "test".into(),
        effort: None,
    };
    let prefix_id = store
        .put_stable_prefix(&prefix)
        .expect("putting the prefix");

    let t0 = format!("{session_id}#t0");
    store
        .put_transcript(&t0, &session_id, &prefix_id)
        .expect("putting t0");
    // The turn the compaction is about to take away: the person asked for the export, the model
    // said how it was built.
    for (seq, item) in [
        TranscriptItem::System {
            text: "you are letibot".into(),
            origin: SystemOrigin::Bootstrap,
        },
        user("build the etcd export as reference-format archives, one file per key prefix"),
        assistant(
            "done: the exporter walks the prefixes and writes one reference-format archive each",
        ),
        result("bash", "ls: etcd-0001.archive etcd-0002.archive"),
        // Two more turns, because a corpus of ONE document weighs every term at zero and nothing
        // can score against it - a real conversation is never one turn, and this fixture is.
        user("now the postgres backfill, in batches"),
        assistant("batched in a thousand rows, the lock released between them"),
        user("and the model card's filter"),
        assistant("a digit narrows the card instead of marking a row"),
    ]
    .into_iter()
    .enumerate()
    {
        store
            .append_item(&t0, seq as u32, &item, &row(seq as u32), &[seq as u32])
            .expect("appending to t0");
    }

    // The compaction: a fork at seq 2 that carries a summary, and then the turn in hand.
    let t1 = format!("{session_id}#t1");
    store
        .put_fork(&t1, &session_id, &prefix_id, &t0, 2)
        .expect("forking");
    for (seq, item) in [
        user("[summary: the export work is done]"),
        user("now the restore"),
        assistant("the restore replays key by key"),
    ]
    .into_iter()
    .enumerate()
    {
        store
            .append_item(&t1, seq as u32, &item, &row(seq as u32), &[seq as u32])
            .expect("appending to t1");
    }
    (store, session_id, t1, prefix_id)
}

/// A subagent of that session, in the same workspace, with a turn of its own: its parent's index
/// must not carry it, because a child's turns re-tell the work its parent did.
fn add_child(store: &Store, prefix_id: &str, workspace: &Path, parent: &str) -> String {
    let child = "s-etcd-child".to_string();
    store
        .put_session(&SessionRecord {
            id: child.clone(),
            title: Some("a child".into()),
            model_id: "m".into(),
            dialect_sha: "d".into(),
            workspace_root: workspace.display().to_string(),
            owner: "dead".into(),
            approvers: vec![],
            role: None,
            parent_session_id: Some(parent.to_string()),
        })
        .expect("putting the child");
    let t = format!("{child}#t0");
    store
        .put_transcript(&t, &child, prefix_id)
        .expect("putting the child's transcript");
    for (seq, item) in [
        user("a subagent: ship the kafka credentials rotation"),
        assistant("rotated and restarted"),
    ]
    .into_iter()
    .enumerate()
    {
        store
            .append_item(&t, seq as u32, &item, &row(seq as u32), &[seq as u32])
            .expect("appending to the child");
    }
    child
}

/// The two tools a seat has to have for the hint to be composed at all.
fn tools() -> Vec<String> {
    vec!["transcript".to_string(), "read".to_string()]
}

/// The line the model is handed, as text.
fn text_of(item: &TranscriptItem) -> String {
    match item {
        TranscriptItem::User { parts, .. } => parts
            .iter()
            .filter_map(|p| match p {
                UserPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" "),
        other => panic!("a user-side row, not {other:?}"),
    }
}

/// A reseat forks onto a copy of every row: the old transcript's turns are all in the prompt, so
/// none of them is offered as a turn the prompt no longer carries.
#[test]
fn a_turn_a_reseat_carried_over_is_not_offered_as_gone() {
    let d = Dir::new("reseat");
    let workspace = d.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("the workspace");
    let (store, session_id, _compacted, prefix_id) = store_with_a_compaction(d.path(), &workspace);
    // The reseat of the live transcript: every one of its rows, copied as stored.
    let t1 = format!("{session_id}#t1");
    let t2 = format!("{session_id}#t2");
    store
        .put_fork(&t2, &session_id, &prefix_id, &t1, 9)
        .expect("forking");
    let carried = [
        user("[summary: the export work is done]"),
        user("now the restore"),
        assistant("the restore replays key by key"),
    ];
    for (seq, item) in carried.iter().enumerate() {
        store
            .append_item(&t2, seq as u32, item, &row(seq as u32), &[seq as u32])
            .expect("appending to t2");
    }
    let built = recall_index::build(Some(&store), &workspace, Some(t2.as_str()), "", None);
    let texts: Vec<&String> = built.units.iter().map(|u| &u.text).collect();
    assert!(
        !texts.iter().any(|t| t.contains("replays key by key")),
        "a turn the live transcript carries is not offered: {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("reference-format archives")),
        "the turn the compaction really took away still is: {texts:?}"
    );
}

/// An evicted turn about "etcd reference-format archives", and "remember how we built the etcd
/// archives?" gets a tail hint naming `transcript`, a match on those words and the turn's session.
/// Without a back-reference and with nothing over the floor it says nothing.
#[test]
fn an_evicted_turn_is_offered_when_the_operator_refers_back() {
    let d = Dir::new("done-when");
    let workspace = d.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("the workspace");
    let (store, session_id, live, _prefix) = store_with_a_compaction(d.path(), &workspace);

    // No embedder on this box's fixture, so this is the lexical path - which is the third clause.
    let built = recall_index::build(Some(&store), &workspace, Some(live.as_str()), "", None);
    assert!(
        built
            .units
            .iter()
            .any(|u| u.text.contains("reference-format archives")),
        "the evicted turn is in the index: {:?}",
        built.units.iter().map(|u| &u.text).collect::<Vec<_>>()
    );
    assert!(
        !built
            .units
            .iter()
            .any(|u| u.text.contains("now the restore")),
        "and the live transcript, which the prompt carries, is not"
    );

    let mut offers = Offers::new().with_tools(tools().iter());
    offers.units(built.units, built.vectors);
    let words = "remember how we built the etcd archives?";
    assert!(offers.compose(words, words), "the hint is earned");
    let text = text_of(&offers.tail()[0]);
    assert!(
        text.contains("`transcript` with match: \"archives\""),
        "{text}"
    );
    assert!(
        text.contains("etcd"),
        "and the other term that scored it: {text}"
    );
    assert!(text.contains("history: true"), "{text}");
    assert!(text.contains(&session_id), "the source session: {text}");
    assert!(text.contains("the store split"), "and its title: {text}");

    // A prompt with no back-reference and nothing over the floor says nothing at all.
    let mut quiet = Offers::new().with_tools(tools().iter());
    let again = recall_index::build(Some(&store), &workspace, Some(live.as_str()), "", None);
    quiet.units(again.units, again.vectors);
    let sourdough = "the sourdough starter wants equal weights of flour and water";
    assert!(!quiet.compose(sourdough, sourdough));
    assert!(quiet.tail().is_empty());
}

/// Plan 1.7's own clause, kept as a test: a session archived a month ago still answers a recall
/// after the reap pass has aged its record streams out. The logs are that session's debug trail;
/// what a recall reads is the store, which archiving never touches - and the room notes it never
/// took, which are its record, are not aged out at all.
#[test]
fn a_session_archived_a_month_ago_is_still_recalled_after_its_logs_are_reaped() {
    let d = Dir::new("archived-reap");
    let workspace = d.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("the workspace");
    let (store, session_id, live, _prefix) = store_with_a_compaction(d.path(), &workspace);

    // The session's own log directory, as the daemon leaves it: two record streams and the room
    // notes it never took.
    let logs = d.path().join("data/logs");
    let dir = logs.join(&session_id);
    std::fs::create_dir_all(&dir).expect("the session's logs");
    for (name, body) in [
        ("delivery-log.jsonl", "{\"decided\":\"held\"}\n"),
        ("recall-offers.jsonl", "{\"taken\":false}\n"),
        ("room-notes.jsonl", "{\"line\":\"a note nobody took\"}\n"),
    ] {
        std::fs::write(dir.join(name), body).expect("a record stream");
    }

    // Archived now, and the plan read 31 days later: the clock is the archive's, so no fixture has
    // to move a store's clock.
    store
        .set_archived(&session_id, true, Some("the package settled"))
        .expect("archiving");
    let day = 86_400_000i64;
    let now = now_ms() + 31 * day;
    let places = letibot_tools::lifecycle::Places {
        gc_root: d.path().join("gc"),
        box_id: "box".into(),
        settings: Default::default(),
        data_dir: d.path().join("data"),
        rundir: d.path().join("run"),
        daemon_logs: d.path().join("logs"),
        firecode_runs: None,
        firecode_cache: None,
        proc_root: d.path().join("proc"),
        cgroup_fs: d.path().join("cgroup"),
        docker_engine: None,
    };

    // The plan's row is what the pass acts on: the three stream files, and neither the room notes
    // nor a file that is not a stream.
    let bounded = letibot_tools::lifecycle::bounded_holdings(&places, &store, now);
    let row = bounded
        .iter()
        .find(|b| b.kind == "session-logs")
        .expect("the session's logs are listed");
    let due: Vec<String> = row
        .reap
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(due, vec!["delivery-log.jsonl", "recall-offers.jsonl"]);
    for p in &row.reap {
        std::fs::remove_file(p).expect("the reap removes what it listed");
    }
    assert!(
        dir.join("room-notes.jsonl").exists(),
        "its record outlives it"
    );
    assert!(!dir.join("recall-offers.jsonl").exists());

    // And the recall still answers from the archived session's transcript.
    let built = recall_index::build(Some(&store), &workspace, Some(live.as_str()), "", None);
    let texts: Vec<&String> = built.units.iter().map(|u| &u.text).collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("reference-format archives")),
        "a 31-day-old archived session is still recalled: {texts:?}"
    );
    let mut offers = Offers::new().with_tools(tools().iter());
    offers.units(built.units, built.vectors);
    let words = "remember how we built the etcd archives?";
    assert!(offers.compose(words, words), "and the hint is still earned");
    let text = text_of(&offers.tail()[0]);
    assert!(
        text.contains(&session_id),
        "naming the archived session: {text}"
    );
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The round that makes the call is the take-up, and the log says so - which is what the floor is
/// tuned from rather than guessed.
#[test]
fn the_rounds_own_transcript_call_is_logged_as_a_take_up() {
    let d = Dir::new("take-up");
    let workspace = d.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("the workspace");
    let (store, _session, live, _prefix) = store_with_a_compaction(d.path(), &workspace);
    let built = recall_index::build(Some(&store), &workspace, Some(live.as_str()), "", None);

    let logs = d.path().join("logs");
    std::fs::create_dir_all(&logs).expect("the logs dir");
    let mut offers = Offers::new().with_tools(tools().iter());
    offers.units(built.units, built.vectors);
    let words = "remember how we built the etcd archives?";
    assert!(offers.compose(words, words));
    let call = ToolCall {
        id: "c9".into(),
        name: "transcript".into(),
        arguments: r#"{"match": "etcd", "history": true}"#.into(),
    };
    let settled = offers
        .settle(&logs, "s-me", &[call])
        .cloned()
        .expect("the round's offer");
    assert!(settled.taken);
    let text = std::fs::read_to_string(logs.join(LOG)).expect("the log exists");
    let row: serde_json::Value =
        serde_json::from_str(text.lines().next().expect("a line")).expect("a JSON line");
    assert_eq!(row["taken"], true);
    assert_eq!(row["match"], "archives");
}

/// The index is a cache by unit id: the first read embeds what it found and the second embeds
/// nothing, because the vectors are in the project's own file.
#[test]
fn the_index_costs_its_embeddings_once() {
    let d = Dir::new("warm");
    let workspace = d.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("the workspace");
    let (store, _session, live, _prefix) = store_with_a_compaction(d.path(), &workspace);
    let tier = letibot_embeddings::testing::planted(
        &d.path().join("data"),
        &[&["etcd", "prefix"], &["restore", "replay"]],
    );
    let first = recall_index::build(
        Some(&store),
        &workspace,
        Some(live.as_str()),
        "planted",
        Some(&tier),
    );
    assert!(!first.units.is_empty(), "there is something to index");
    assert_eq!(
        first.embedded,
        first.units.len(),
        "the first read embeds every unit"
    );
    assert!(
        first.scanned > 0,
        "the first read has to read a transcript it does not hold"
    );
    let second = recall_index::build(
        Some(&store),
        &workspace,
        Some(live.as_str()),
        "planted",
        Some(&tier),
    );
    assert_eq!(second.embedded, 0, "and the second read embeds none");
    assert_eq!(second.scanned, 0, "and reads no transcript at all");
    assert_eq!(second.vectors.len(), first.vectors.len());
}

/// A subagent's turns are not the project's past: a child re-tells the work its parent did, and a
/// hint pointing at the child's copy of it is a hint pointing at nothing new. Off by default, and
/// this is the default.
#[test]
fn a_childs_turns_are_not_in_the_projects_index() {
    let d = Dir::new("child");
    let workspace = d.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("the workspace");
    let (store, session, live, prefix) = store_with_a_compaction(d.path(), &workspace);
    add_child(&store, &prefix, &workspace, &session);
    let built = recall_index::build(Some(&store), &workspace, Some(live.as_str()), "", None);
    assert!(
        !built
            .units
            .iter()
            .any(|u| u.text.contains("kafka credentials")),
        "the child's turn was indexed: {:?}",
        built.units.iter().map(|u| &u.text).collect::<Vec<_>>()
    );
    assert!(
        built.units.iter().all(|u| u.session == session),
        "and every unit is the parent's"
    );
}
