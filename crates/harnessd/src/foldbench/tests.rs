use super::*;
use letibot_backend::{Completion, Finish, Meter, TurnCost};
use letibot_sessionlog::view::body_of;
use letibot_transcript::{Speaker, SystemOrigin, ToolCall, ToolOutcome, UserPart};
use std::sync::Mutex;

/// A scratch directory that removes itself.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn told(text: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: vec![],
        truncated: false,
    }
}

fn called(id: &str, name: &str, arguments: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: String::new(),
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }],
        truncated: false,
    }
}

fn answered(id: &str, name: &str, payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: id.into(),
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

/// Six exchanges of one call each: one `read` per exchange.
fn a_conversation() -> Vec<TranscriptItem> {
    let mut items = vec![user("start")];
    for i in 0..6u32 {
        items.push(called(
            &format!("c{i}"),
            "read",
            r#"{"path":"crates/secret.rs"}"#,
        ));
        items.push(answered(&format!("c{i}"), "read", "/etc/hosts has it"));
        items.push(user(&format!("next {i}")));
    }
    items
}

#[test]
fn each_agreement_case_is_told_apart() {
    let no = Action::default();
    let read = Action {
        calls: vec![("read".into(), r#"{"path":"crates/a.rs","limit":10}"#.into())],
        text_ended_turn: false,
    };
    let read_reordered = Action {
        calls: vec![("read".into(), r#"{"limit":10,"path":"crates/a.rs"}"#.into())],
        text_ended_turn: false,
    };
    let read_other = Action {
        calls: vec![("read".into(), r#"{"path":"crates/b.rs"}"#.into())],
        text_ended_turn: false,
    };
    let bash = Action {
        calls: vec![("bash".into(), r#"{"command":"ls"}"#.into())],
        text_ended_turn: false,
    };
    let text = Action {
        calls: vec![],
        text_ended_turn: true,
    };

    assert_eq!(agreement(&no, &no), Agreement::BothNoCall);
    assert_eq!(agreement(&read, &read_reordered), Agreement::SameCall);
    assert_eq!(agreement(&read, &read_other), Agreement::SameToolOtherArgs);
    assert_eq!(agreement(&read, &bash), Agreement::OtherTool);
    assert_eq!(agreement(&read, &no), Agreement::ArmNoCall);
    assert_eq!(agreement(&no, &read), Agreement::RecordedNoCall);
    assert_eq!(agreement(&text, &no), Agreement::BothNoCall);

    assert!(Agreement::BothNoCall.agreed());
    assert!(Agreement::SameCall.agreed());
    assert!(!Agreement::SameToolOtherArgs.agreed());
    assert!(Agreement::SameToolOtherArgs.tool_agreed());
    assert!(!Agreement::OtherTool.tool_agreed());
    assert!(!Agreement::ArmNoCall.agreed());
    assert!(!Agreement::RecordedNoCall.tool_agreed());
}

#[test]
fn arg_match_compares_values_not_key_order() {
    let recorded = Action {
        calls: vec![(
            "read".into(),
            r#"{"path":"crates/a.rs","limit":10,"offset":5}"#.into(),
        )],
        text_ended_turn: false,
    };
    let reordered = Action {
        calls: vec![(
            "read".into(),
            r#"{"offset":5,"limit":10,"path":"crates/a.rs"}"#.into(),
        )],
        text_ended_turn: false,
    };
    let partial = Action {
        calls: vec![(
            "read".into(),
            r#"{"path":"crates/a.rs","limit":99,"other":1}"#.into(),
        )],
        text_ended_turn: false,
    };
    let no_call = Action::default();
    assert_eq!(arg_match(&recorded, &reordered), 1.0);
    let share = arg_match(&recorded, &partial);
    assert!((share - 1.0 / 3.0).abs() < 1e-9, "{share}");
    assert_eq!(arg_match(&no_call, &no_call), 1.0);
    assert_eq!(arg_match(&recorded, &no_call), 0.0);
    assert_eq!(arg_match(&no_call, &recorded), 0.0);
}

#[test]
fn cuts_need_three_exchanges_of_history_and_spread_evenly() {
    let items = a_conversation();
    // Assistant turns open at 1, 4, 7, 10, 13 and 16; only the fourth onward has three exchanges
    // of history behind it.
    assert_eq!(cuts(&items, 100), vec![10, 13, 16]);
    assert_eq!(cuts(&items, 0), Vec::<usize>::new());
    let one = cuts(&items, 1);
    assert_eq!(one.len(), 1);
    assert!(one[0] >= 10, "three exchanges of history: {one:?}");
    assert_eq!(cuts(&items, 2), vec![10, 16]);
    assert_eq!(cuts(&items, 3), vec![10, 13, 16]);
    assert_eq!(
        cuts(&a_conversation()[..6], 3),
        Vec::<usize>::new(),
        "two exchanges is not enough history to cut in"
    );
}

#[test]
fn exchanges_after_stops_at_a_user_row_or_the_next_turn() {
    let items = a_conversation();
    // From the first assistant turn: its call and its result, ending before the user row.
    let next = exchanges_after(&items, 1, 1);
    assert_eq!(next.len(), 2, "{next:?}");
    assert!(matches!(next[0], TranscriptItem::Assistant { .. }));
    assert!(matches!(next[1], TranscriptItem::ToolResult { .. }));
    // Three exchanges from the same cut: their rows, the separators between them, and not the
    // fourth exchange's call.
    let three = exchanges_after(&items, 1, 3);
    assert_eq!(three.len(), 8, "{three:?}");
    assert_eq!(
        three
            .iter()
            .filter(|i| matches!(i, TranscriptItem::Assistant { .. }))
            .count(),
        3,
        "{three:?}"
    );
    assert!(exchanges_after(&items, 1, 0).is_empty());
}

#[test]
fn forward_misses_name_what_the_summary_does_not() {
    let mut history = vec![user("start")];
    history.push(called("c1", "read", r#"{"path":"crates/secret.rs"}"#));
    history.push(answered("c1", "read", "/etc/hosts has it"));
    history.push(called("c2", "bash", r#"{"command":"cargo test -p a"}"#));
    history.push(answered("c2", "bash", "ok"));
    let next = vec![
        called("c3", "read", r#"{"path":"crates/secret.rs"}"#),
        answered("c3", "read", "/etc/hosts again"),
    ];
    let refs = forward_refs(&history, &next);
    assert_eq!(
        refs,
        vec!["crates/secret.rs".to_string(), "/etc/hosts".to_string()]
    );
    let summary = "## Objective\n- keep carrying crates/secret.rs\n";
    let misses = forward_misses(&history, summary, &next);
    assert_eq!(misses, vec!["/etc/hosts".to_string()]);
    assert!(forward_misses(&history, "/etc/hosts crates/secret.rs", &next).is_empty());
    let cmd_next = vec![called("c4", "bash", r#"{"command":"cargo test -p a"}"#)];
    assert!(
        forward_misses(&history, "ran nothing", &cmd_next).contains(&"cargo test -p a".to_string())
    );
    assert!(
        forward_misses(&history, "ran `cargo test -p a`", &cmd_next).is_empty(),
        "a command the summary names is not a miss"
    );
}

#[test]
fn summary_counts_each_arm() {
    let recorded = Action {
        calls: vec![("read".into(), r#"{"path":"x"}"#.into())],
        text_ended_turn: false,
    };
    let arm = |agreement, arg_match| ArmResult {
        prompt_tokens: Some(100),
        wall_ms: 1,
        first_token_ms: None,
        action: Action::default(),
        agreement,
        arg_match,
    };
    let base = CutResult {
        session: "s".into(),
        transcript: "t".into(),
        cut: 3,
        history_items: 3,
        history_bytes: 10,
        door: "d".into(),
        model: "m".into(),
        window: Some(1000),
        full: arm(Agreement::SameCall, 1.0),
        compacted: Ok(arm(Agreement::SameToolOtherArgs, 0.5)),
        fold_ms: 10,
        summary_chars: 5,
        tail_items: 1,
        tail_holds_trigger: true,
        recorded: recorded.clone(),
        forward_refs: 2,
        forward_misses: vec!["a".into()],
        agreed_full: true,
        agreed_compacted: false,
        tool_agreed_full: true,
        tool_agreed_compacted: true,
        arm: ArmCost::default(),
    };
    let mut failed = base.clone();
    failed.compacted = Err("no room".into());
    failed.agreed_full = false;
    failed.forward_misses = vec!["a".into(), "b".into()];
    let sum = summary(&[base, failed]);
    assert_eq!(sum.cuts, 2);
    assert_eq!(sum.folds_failed, 1);
    assert_eq!(sum.full.n, 2);
    assert_eq!(sum.full.agreed, 1);
    assert_eq!(sum.compacted.n, 1);
    assert_eq!(sum.compacted.tool_agreed, 1);
    assert_eq!(sum.compacted.mean_arg_match, Some(0.5));
    assert_eq!(sum.mean_forward_misses, Some(1.5));
    assert_eq!(sum.mean_fold_ms, Some(10.0));
    assert!(sum.table().contains("compacted"), "{}", sum.table());
}

/// A session opened on a scratch single-file store, the way `fold_hold.rs` builds one.
fn open(dir: &Scratch, id: &str) -> Harness {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = Dialect::Qwen;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.logs_root = Some(dir.0.join("logs"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    cfg.context_window = Some(131_072);
    cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(id);
    Harness::open(&parts, cfg, hub).expect("the session opens")
}

/// Append rows the way an import does: a run of tool results is held until the next non-result.
fn append(h: &mut Harness, items: &[TranscriptItem]) {
    let mut held: Vec<TranscriptItem> = Vec::new();
    for item in items {
        h.import_row(item.clone(), &mut held)
            .expect("the row appends");
    }
    h.flush_imported(&mut held).expect("the results append");
}

#[test]
fn an_export_round_trips_its_items_and_prefix() {
    let dir = Scratch::new("foldbench-export");
    let sid = "s-foldbench-export";
    let mut h = open(&dir, sid);
    h.bench_seat_prefix("be terse".into(), vec![r#"{"name":"read"}"#.into()])
        .expect("the prompt seats");
    let items = vec![
        user("read the file"),
        called("c1", "read", r#"{"path":"crates/secret.rs"}"#),
        answered("c1", "read", "fine"),
        told("it is fine"),
    ];
    append(&mut h, &items);
    h.persist().expect("the rows persist");
    let transcript_id = h.transcript_id().to_string();
    drop(h);

    let out = dir.0.join("exported");
    let path = export(&dir.0.join("sessions.db"), sid, &out).expect("the export writes");
    let t = Transcript::load(&path).expect("the export loads");
    assert_eq!(t.session_id, sid);
    assert_eq!(t.transcript_id, transcript_id);
    assert_eq!(t.parent_transcript_id, None);
    assert_eq!(t.model_id, "qwen-3.8-flash-next");
    assert_eq!(t.system, "be terse");
    assert_eq!(t.tools_json, vec![r#"{"name":"read"}"#.to_string()]);
    assert!(!t.dialect_sha.is_empty());
    assert_eq!(t.items, items);
}

/// A data directory is read through its shared index: the session's project key names a split set
/// whose project file holds the transcript, and `export_all` writes one file for it.
#[test]
fn an_export_reads_a_data_directory_through_its_index() {
    let dir = Scratch::new("foldbench-split");
    let key = "abcdef012345";
    let set = Store::open_set(&dir.0, key).expect("a set");
    set.put_session(&letibot_tokencore::SessionRecord {
        id: "s-split".into(),
        title: None,
        model_id: "m-1".into(),
        dialect_sha: "d".into(),
        workspace_root: "/tmp".into(),
        owner: "op".into(),
        approvers: vec![],
        role: None,
        parent_session_id: None,
    })
    .expect("a session row");
    let prefix_id = set
        .put_stable_prefix(&letibot_tokencore::StablePrefixRecord {
            dialect_sha: "d".into(),
            system: "be terse".into(),
            tools_json: vec!["tool".into()],
            tokens: vec![],
            h_init: [0u8; 32],
            vocab_source: "bytes:test".into(),
            effort: None,
        })
        .expect("a prefix row");
    let tid = "s-split#t0".to_string();
    set.put_transcript(&tid, "s-split", &prefix_id)
        .expect("a transcript");
    let item = user("hello");
    let row = letibot_tokencore::LedgerRow {
        item_id: "i0".into(),
        tok_offset: 0,
        tok_len: 2,
        h_k: [0u8; 32],
    };
    set.append_item(&tid, 0, &item, &row, &[1, 2])
        .expect("a row");
    drop(set);

    let out = dir.0.join("exported");
    let paths = export_all(&dir.0, &out).expect("the export writes");
    assert_eq!(paths.len(), 1, "{paths:?}");
    let t = Transcript::load(&paths[0]).expect("the export loads");
    assert_eq!(t.session_id, "s-split");
    assert_eq!(t.transcript_id, tid);
    assert_eq!(t.model_id, "m-1");
    assert_eq!(t.system, "be terse");
    assert_eq!(t.tools_json, vec!["tool".to_string()]);
    assert_eq!(t.items, vec![item]);
}

/// A fake door: the summary request gets a canned record, every action request a `read` call.
struct Fake {
    requests: Mutex<Vec<Vec<TranscriptItem>>>,
}

const RECORD: &str =
    "## Objective\n- carry on with crates/secret.rs\n## Relevant Files\n- crates/secret.rs: read\n";

impl MessagesBackend for Fake {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "glm"
    }
    fn model(&self) -> &str {
        "glm-5.3"
    }
    fn authority(&self) -> String {
        "a fake door".into()
    }
    fn complete(
        &self,
        req: &TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> StreamFlow,
    ) -> Result<Completion, letibot_backend::BackendError> {
        // The summary turn is the one carrying the record template's own sections lead; the
        // compacted prompt's record note opens on `## Objective` too, so that word cannot say it.
        let summary = req
            .items
            .iter()
            .any(|i| body_of(i).contains("Write the record in exactly these sections"));
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(req.items.to_vec());
        let (text, tool_calls, finish) = if summary {
            (RECORD.to_string(), Vec::new(), Finish::Stop)
        } else {
            (
                String::new(),
                vec![ToolCall {
                    id: "call-1".into(),
                    name: "read".into(),
                    arguments: r#"{"path":"crates/secret.rs"}"#.into(),
                }],
                Finish::ToolCalls,
            )
        };
        Ok(Completion {
            text,
            reasoning: String::new(),
            tool_calls,
            finish,
            cost: TurnCost {
                meter: Meter::Metered,
                prompt_tokens: 100,
                cached_tokens: 0,
                generated_tokens: 1,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

fn a_transcript(sid: &str) -> Transcript {
    let items = vec![
        user("start"),
        called("c0", "read", r#"{"path":"crates/secret.rs"}"#),
        answered("c0", "read", "/etc/hosts has the entry"),
        user("next"),
        called("c1", "bash", r#"{"command":"cargo test -p x"}"#),
        answered("c1", "bash", "ok"),
        user("more"),
        told("looking at it"),
        user("now"),
        called("c9", "read", r#"{"path":"crates/secret.rs"}"#),
        answered("c9", "read", "the /etc/hosts file again"),
    ];
    Transcript {
        session_id: sid.into(),
        transcript_id: format!("{sid}#t0"),
        parent_transcript_id: None,
        dialect_sha: "dialect".into(),
        model_id: "glm-5.3".into(),
        system: "be terse".into(),
        tools_json: vec![r#"{"name":"read"}"#.into()],
        items,
    }
}

#[test]
fn a_replay_scores_both_arms_and_the_compacted_prompt_opens_with_the_record() {
    let dir = Scratch::new("foldbench-replay");
    let sid = "s-foldbench-replay";
    let mut h = open(&dir, sid);
    let fake = Arc::new(Fake {
        requests: Mutex::new(Vec::new()),
    });
    h.bench_set_door(Box::new(SharedDoor(fake.clone())));
    let t = a_transcript(sid);
    let cut = 9;
    let result = run_one(&mut h, fake.as_ref(), &t, cut, 256);

    assert_eq!(result.session, sid);
    assert_eq!(result.cut, cut);
    assert_eq!(result.history_items, cut);
    assert!(result.history_bytes > 0);
    assert_eq!(result.door, "glm");
    assert_eq!(result.model, "glm-5.3");
    assert_eq!(result.window, Some(131_072));
    assert_eq!(result.recorded.calls[0].0, "read");

    // The full arm is scored against the recorded call.
    assert_eq!(result.full.agreement, Agreement::SameCall);
    assert_eq!(result.full.arg_match, 1.0);
    assert!(result.agreed_full);
    assert!(result.tool_agreed_full);
    assert_eq!(result.full.prompt_tokens, Some(100));

    // The fold landed and the compacted arm is scored too.
    let compacted = result.compacted.as_ref().expect("the fold lands");
    assert_eq!(compacted.agreement, Agreement::SameCall);
    assert_eq!(compacted.arg_match, 1.0);
    assert!(result.agreed_compacted, "{result:?}");
    assert!(result.tool_agreed_compacted);
    assert!(result.summary_chars > 0);
    assert!(result.tail_holds_trigger, "{result:?}");
    assert_eq!(
        result.forward_refs, 2,
        "the file and the identifier: {result:?}"
    );
    assert_eq!(result.forward_misses, vec!["/etc/hosts".to_string()]);

    // The compacted prompt opens with the record note.
    let requests = fake.requests.lock().unwrap();
    assert!(requests.len() >= 3, "{} requests", requests.len());
    let last = requests.last().expect("the compacted arm asked");
    match &last[0] {
        TranscriptItem::System {
            text,
            origin: SystemOrigin::Update,
        } => {
            assert!(text.contains("## Objective"), "{text}");
            assert!(text.contains("crates/secret.rs"), "{text}");
        }
        other => panic!("the compacted prompt does not open on the record: {other:?}"),
    }
    assert_eq!(
        requests[0].len(),
        cut,
        "the full arm was asked over the whole history"
    );
    assert!(
        requests[1..requests.len() - 1].iter().all(|r| r
            .iter()
            .any(|i| body_of(i).contains("Write the record in exactly these sections"))),
        "the middle requests are the fold's summary turn"
    );
}

#[test]
fn the_cli_refuses_a_run_with_no_door_and_an_export_naming_nothing() {
    assert!(dispatch(&["nope".to_string()]).is_err());
    assert!(
        dispatch(&["export".to_string(), "--store".to_string(), "s".to_string()])
            .unwrap_err()
            .contains("--out")
    );
    let dir = Scratch::new("foldbench-cli");
    let providers = dir.0.join("providers.toml");
    std::fs::write(&providers, "").unwrap();
    let err = dispatch(&[
        "run".to_string(),
        "--from".to_string(),
        dir.0.display().to_string(),
        "--providers".to_string(),
        providers.display().to_string(),
    ])
    .unwrap_err();
    assert!(err.contains("no door named"), "{err}");
    let err = dispatch(&[
        "export".to_string(),
        "--store".to_string(),
        "s".to_string(),
        "--out".to_string(),
        dir.0.display().to_string(),
    ])
    .unwrap_err();
    assert!(err.contains("--session") && err.contains("--all"), "{err}");
}

/// The rolling arm with nothing old enough to chunk folds as today, says so, and both arms report
/// the request bytes the fold left unchanged at the front.
#[test]
fn the_rolling_arm_with_no_chunk_falls_back_and_reports_the_kept_prefix() {
    let dir = Scratch::new("foldbench-rolling");
    let sid = "s-foldbench-rolling";
    let mut h = open(&dir, sid);
    let fake = Arc::new(Fake {
        requests: Mutex::new(Vec::new()),
    });
    h.bench_set_door(Box::new(SharedDoor(fake.clone())));
    h.rolling_set_door(fake.clone());
    let t = a_transcript(sid);
    let result = run_arm(&mut h, fake.as_ref(), &t, 9, 256, Arm::Rolling);
    assert!(result.compacted.is_ok(), "{result:?}");
    assert_eq!(result.arm.arm, "rolling");
    assert_eq!(result.arm.wall, "fold-fallback");
    assert_eq!(result.arm.chunk_requests, 0);
    // Today's fold rewrites the whole conversation: nothing past the head is kept.
    assert_eq!(result.arm.prefix_kept_bytes, 0, "{:?}", result.arm);
    assert!(result.arm.after_bytes > 0 && result.arm.before_bytes > 0);
}
