//! The shown-lines gate across the events that rebuild a session (R529).
//!
//! `edit` may only replace lines a tool showed this session, and the fact lives in the runtime's
//! `FileLedger` - so a session that comes back (a resume, a child restored, the daemon restarted)
//! must come back holding what it was shown, and a fold, which replaces the conversation, must not
//! take the fact away. What must NOT survive is the permissiveness: a line whose bytes moved on
//! disk is refused whatever the ledger was told to, because the gate's whole point is that the
//! session edited what it read.

use super::*;

/// A scratch directory that removes itself.
struct Scratch(std::path::PathBuf);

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

/// A provider that answers every round `done`, the fold's summary turn included: the byte
/// vocabulary needs no GGUF and no server, and nothing here is about what the model said.
struct Answers;

impl letibot_backend::MessagesBackend for Answers {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "deepseek"
    }
    fn model(&self) -> &str {
        "not-called"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        Ok(letibot_backend::Completion {
            text: "done".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: letibot_backend::Finish::Stop,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 10,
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

/// The file the session reads and then edits: three lines, and the one in the middle is the edit.
const FILE: &str = "note.txt";
const BEFORE: &str = "one\ntwo\nthree\n";

/// A session on `dir`'s store, its own logs directory - which is where a fact that must outlive
/// the process lives - and a rule standing at "this tool, unasked", so a fixture with no head can
/// make the model's own `edit`. Everything else is the always-ask point every fixture opens at.
fn a_session(dir: &Scratch, id: &str) -> Harness {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.logs_root = Some(dir.0.join("logs"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    // The seat that WRITES: `for_this_box`'s own covers reads only, and the gate this file is about
    // is on `edit`. `leticode` is the seat a Mac's own daemon seats, and it opens unconfined here.
    cfg.seat = crate::config::Seat::Leticode;
    cfg.permission = vec![letibot_tools::permission::Rule::new(
        "edit",
        "*",
        letibot_tools::permission::Action::Allow,
    )];
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    h.provider = Some(Box::new(Answers));
    h
}

/// One tool call through the session's own runtime, the door a model's call takes.
fn call(h: &Harness, name: &str, args: serde_json::Value) -> letibot_tools::ToolResult {
    let rt = h.runtime_handle();
    let call = ToolCall {
        id: format!("call_{name}"),
        name: name.to_string(),
        arguments: args.to_string(),
    };
    rt.invoke("t1", &call, &mut letibot_tools::NullToolSink)
}

/// The agent's own answer, for a refusal that names why.
fn said(r: &letibot_tools::ToolResult) -> String {
    format!("{:?} {}", r.outcome, r.payload)
}

fn read_the_file(h: &Harness) {
    let r = call(h, "read", serde_json::json!({"path": FILE}));
    assert!(
        r.outcome == letibot_transcript::ToolOutcome::Ok,
        "the read did not answer: {}",
        said(&r)
    );
}

/// The edit the whole item is about: line 2, `two` -> `TWO`.
fn edit_line_two(h: &Harness) -> letibot_tools::ToolResult {
    call(
        h,
        "edit",
        serde_json::json!({"path": FILE, "old_string": "two", "new_string": "TWO"}),
    )
}

/// The green half: an edit of lines this session read in this process is allowed. Without it
/// nothing below says what a refusal means.
#[test]
fn a_read_in_this_process_licenses_the_edit() {
    let dir = Scratch::new("shown-lines-baseline");
    std::fs::write(dir.0.join(FILE), BEFORE).unwrap();
    let h = a_session(&dir, "s-shown-lines");
    read_the_file(&h);
    let r = edit_line_two(&h);
    assert!(
        r.outcome == letibot_transcript::ToolOutcome::Ok,
        "a read in this very process must license the edit: {}",
        said(&r)
    );
    assert_eq!(
        std::fs::read_to_string(dir.0.join(FILE)).unwrap(),
        "one\nTWO\nthree\n"
    );
}

/// A fold replaces the conversation. The session's memory of what it read is not the conversation's
/// - the ledger is the runtime's - so the lines it read before the fold are still its own after it.
#[test]
fn a_fold_does_not_take_back_the_lines_a_read_was_shown() {
    let dir = Scratch::new("shown-lines-fold");
    std::fs::write(dir.0.join(FILE), BEFORE).unwrap();
    let mut h = a_session(&dir, "s-shown-lines");
    h.submit_operator("first").expect("the first turn runs");
    read_the_file(&h);
    let was = h.transcript_id().to_string();
    h.compact().expect("the fold lands");
    assert_ne!(
        h.transcript_id(),
        was,
        "a fold is a fork onto a transcript of its own: {:#?}",
        h.items()
    );
    let r = edit_line_two(&h);
    assert!(
        r.outcome == letibot_transcript::ToolOutcome::Ok,
        "a fold must not take the shown lines back: {}",
        said(&r)
    );
}

/// A session that comes back - the daemon restarted, `/resume`, a child `task_resume` restored -
/// comes back holding what it was shown: the ledger is the session's, and the model's memory of the
/// file is no better than the session's own record of it.
#[test]
fn a_reopened_session_still_may_edit_the_lines_it_read_before() {
    let dir = Scratch::new("shown-lines-reopen");
    std::fs::write(dir.0.join(FILE), BEFORE).unwrap();
    {
        let h = a_session(&dir, "s-shown-lines");
        read_the_file(&h);
    }
    // The daemon stopped; the session is opened again on its own store, its own id, its own logs.
    let h = a_session(&dir, "s-shown-lines");
    let r = edit_line_two(&h);
    assert!(
        r.outcome == letibot_transcript::ToolOutcome::Ok,
        "a resumed session may still edit what it read before: {}",
        said(&r)
    );
}

/// The refusals the operator counted are not a spelling case either (R512 resolved the key, and
/// this pins the wiring rather than the function): the file read under one name may be edited under
/// another - the workspace-relative one, the absolute one, and one with `..` walked through it.
#[test]
fn the_spellings_of_one_file_are_one_entry_across_a_reopen() {
    let dir = Scratch::new("shown-lines-spelling");
    std::fs::write(dir.0.join(FILE), BEFORE).unwrap();
    {
        let h = a_session(&dir, "s-shown-lines");
        read_the_file(&h);
    }
    let h = a_session(&dir, "s-shown-lines");
    let absolute = dir.0.join(FILE).display().to_string();
    for spelled in [absolute, format!("{}/./{}", dir.0.display(), FILE)] {
        let r = call(
            &h,
            "edit",
            serde_json::json!({"path": spelled, "old_string": "two", "new_string": "TWO"}),
        );
        assert!(
            r.outcome == letibot_transcript::ToolOutcome::Ok,
            "`{spelled}` names the file the relative read showed: {}",
            said(&r)
        );
        // Put it back, so the second spelling is the same edit of the same bytes.
        std::fs::write(dir.0.join(FILE), BEFORE).unwrap();
        read_the_file(&h);
    }
}

/// And what must not survive is the permissiveness: the file moved on disk since the read, so the
/// line the ledger holds is not the line the edit would replace. The line is inserted ABOVE, so the
/// text the edit aims at is still in the file - what moved is where it sits, which is exactly the
/// `Stale` the gate exists for.
#[test]
fn a_line_that_moved_on_disk_is_still_refused() {
    let dir = Scratch::new("shown-lines-moved");
    std::fs::write(dir.0.join(FILE), BEFORE).unwrap();
    let h = a_session(&dir, "s-shown-lines");
    read_the_file(&h);
    // Somebody else wrote the file: `two` is line 3 now, and line 3 was `three` when it was read.
    std::fs::write(dir.0.join(FILE), "zero\none\ntwo\nthree\n").unwrap();
    let r = edit_line_two(&h);
    assert!(
        matches!(r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
        "the bytes moved on disk and the edit must be refused: {}",
        said(&r)
    );
    assert!(
        said(&r).contains("changed since this session was shown"),
        "and refused as a change, not as an absence: {}",
        said(&r)
    );
}

/// The same after a reopen: a ledger that is restored is a ledger that can license an edit, so it
/// has to be held to the bytes. A `Stale` line must stay stale across the process boundary.
#[test]
fn a_reopened_session_refuses_a_line_that_moved_while_it_was_closed() {
    let dir = Scratch::new("shown-lines-moved-closed");
    std::fs::write(dir.0.join(FILE), BEFORE).unwrap();
    {
        let h = a_session(&dir, "s-shown-lines");
        read_the_file(&h);
    }
    std::fs::write(dir.0.join(FILE), "zero\none\ntwo\nthree\n").unwrap();
    let h = a_session(&dir, "s-shown-lines");
    let r = edit_line_two(&h);
    assert!(
        matches!(r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
        "a restored ledger must not license a line that moved: {}",
        said(&r)
    );
    assert!(
        said(&r).contains("changed since this session was shown"),
        "and says so as a change: {}",
        said(&r)
    );
}
