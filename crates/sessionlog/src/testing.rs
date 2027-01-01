//! Event builders and a recorded session.
//!
//! Public rather than `#[cfg(test)]` so the TUI can use [`recorded_session`] as a fixture.

pub mod wire_corpus;

use letibot_transcript::{ToolOutcome, TranscriptItem, UserPart};

use crate::event::{
    Decider, DecisionOption, DecisionOutcome, DeltaTarget, FinishReason, OnTimeout, OptionKind,
    PromptProgress, Served, SessionEvent, Timings, TodoBy, TodoEntry, TodoStatus, Usage,
};

pub fn warn(detail: &str) -> SessionEvent {
    SessionEvent::Warning {
        code: "test".into(),
        detail: detail.into(),

        compaction: None,
    }
}

pub fn turn_started(turn_id: &str) -> SessionEvent {
    SessionEvent::TurnStarted {
        turn_id: turn_id.into(),
        model: "qwen3-next-80b".into(),
        ledger_head: "0000".into(),
        began_ms: None,
    }
}

pub fn progress(turn_id: &str) -> SessionEvent {
    SessionEvent::PromptProgress {
        turn_id: turn_id.into(),
        progress: PromptProgress {
            total: 1000,
            cache: 900,
            processed: 950,
            time_ms: 40,
            estimated: false,
        },
    }
}

/// The same frame as the daemon's own guess, for a head's test of the estimated bar: the counters
/// advance at the speed the door has shown, and `estimated` is what tells a head it may not call
/// them a measurement.
pub fn progress_estimated(turn_id: &str, processed: u64, time_ms: u64) -> SessionEvent {
    SessionEvent::PromptProgress {
        turn_id: turn_id.into(),
        progress: PromptProgress {
            total: 1000,
            cache: 900,
            processed,
            time_ms,
            estimated: true,
        },
    }
}

pub fn tokens_generated(turn_id: &str, tokens: u64) -> SessionEvent {
    SessionEvent::TokensGenerated {
        turn_id: turn_id.into(),
        tokens,
    }
}

pub fn delta(turn_id: &str, text: &str) -> SessionEvent {
    SessionEvent::Delta {
        turn_id: turn_id.into(),
        target: DeltaTarget::Text,
        text: text.into(),
    }
}

pub fn reasoning(turn_id: &str, text: &str) -> SessionEvent {
    SessionEvent::Delta {
        turn_id: turn_id.into(),
        target: DeltaTarget::Reasoning,
        text: text.into(),
    }
}

pub fn proposed(turn_id: &str, call_id: &str, name: &str) -> SessionEvent {
    proposed_on(turn_id, call_id, name, "")
}

/// A proposal with a display target: what the call is *about*.
pub fn proposed_on(turn_id: &str, call_id: &str, name: &str, target: &str) -> SessionEvent {
    SessionEvent::ToolCallProposed {
        turn_id: turn_id.into(),
        call_id: call_id.into(),
        name: name.into(),
        args_digest: "fnv1a:0000000000000000".into(),
        target: target.into(),
    }
}

pub fn requested(req_id: &str, summary: &str) -> SessionEvent {
    SessionEvent::DecisionRequested {
        write_targets: Vec::new(),
        edits: Vec::new(),
        req_id: req_id.into(),
        // The `kind`: which of the two vocabularies settles it. Not the access
        // class - `exec` was here and reads as one, and a permission over `exec` is
        // still answered by option id.
        kind: "permission".into(),
        call_id: Some("c1".into()),
        // The fixture's tool is a shell, so the declaration is `exec` - the one access a
        // card draws the joining clause for. See
        // `SessionEvent::DecisionRequested::access`.
        access: "exec".into(),
        summary: summary.into(),
        target: String::new(),
        detail: String::new(),
        options_note: String::new(),
        options: vec![
            DecisionOption {
                option_id: "allow".into(),
                label: "Allow once".into(),
                kind: OptionKind::AllowOnce,
            },
            DecisionOption {
                option_id: "deny".into(),
                label: "Deny".into(),
                kind: OptionKind::RejectOnce,
            },
        ],
        choices: Vec::new(),
        because: String::new(),
        advice: None,
        // The fixture is this session's own call: a card a subagent's gate posted
        // here would carry `Some`. See `SubagentAsk`.
        subagent: None,
        shadow: None,
        deadline: None,
        on_timeout: OnTimeout::Deny,
    }
}

/// A question, not a permission: model-provided choices in plain text, no
/// adjudication ladder, and the one line saying what the model is stuck on.
pub fn asked(req_id: &str, text: &str, choices: &[&str], because: &str) -> SessionEvent {
    SessionEvent::DecisionRequested {
        write_targets: Vec::new(),
        edits: Vec::new(),
        req_id: req_id.into(),
        kind: "question".into(),
        call_id: Some("c1".into()),
        // A question is not a gate, and nothing about a declaration asks for it.
        access: String::new(),
        summary: text.into(),
        target: String::new(),
        detail: String::new(),
        options: Vec::new(),
        options_note: String::new(),
        choices: choices.iter().map(|c| (*c).into()).collect(),
        because: because.into(),
        advice: None,
        subagent: None,
        shadow: None,
        deadline: None,
        on_timeout: OnTimeout::Deny,
    }
}

pub fn answered(req_id: &str, option_id: &str) -> SessionEvent {
    SessionEvent::DecisionAnswered {
        req_id: req_id.into(),
        outcome: DecisionOutcome::Selected {
            option_id: option_id.into(),
        },
        by: Decider {
            kind: "human".into(),
            identity: "dead@lab2x1".into(),
        },
        basis: "typed d".into(),
        late: false,
    }
}

pub fn tool_progress(call_id: &str, note: &str) -> SessionEvent {
    SessionEvent::ToolProgress {
        turn_id: "t1".into(),
        call_id: call_id.into(),
        note: note.into(),
    }
}

/// A turn's ENDING: the prompt is over, and a head may write its report. A round of a longer
/// turn is [`turn_finished_round`].
pub fn turn_finished(turn_id: &str) -> SessionEvent {
    SessionEvent::TurnFinished {
        turn_id: turn_id.into(),
        finish_reason: FinishReason::Eos,
        usage: Usage {
            prompt_tokens: 1000,
            cached_tokens: 900,
            predicted_tokens: 42,
            cost_micros_usd: None,
            lifetime_cost_micros_usd: None,
            // Nothing measured: a fixture is not served by a slot, and the checked-in acceptance
            // fixture is this event byte for byte.
            served: Served::default(),
        },
        timings: Timings {
            prompt_ms: 40.0,
            predicted_ms: 900.0,
            wall_ms: 950,
        },
        ends_turn: true,
        // Nothing measured, for the reason `served` above says: no slot served this fixture, so
        // nothing compared its prompt against a previous one.
        prefix_check: None,
        dialect_template_sha: String::new(),
    }
}

/// A round's ending, with the turn still running: a call it proposed is unanswered, so the
/// prompt is not over and nothing a head writes about an ending may be written yet.
pub fn turn_finished_round(turn_id: &str) -> SessionEvent {
    match turn_finished(turn_id) {
        SessionEvent::TurnFinished {
            turn_id,
            finish_reason,
            usage,
            timings,
            prefix_check,
            dialect_template_sha,
            ..
        } => SessionEvent::TurnFinished {
            turn_id,
            finish_reason,
            usage,
            timings,
            ends_turn: false,
            prefix_check,
            dialect_template_sha,
        },
        _ => unreachable!("turn_finished answers a TurnFinished"),
    }
}

/// The prompt's end, after its last round's `TurnFinished`.
pub fn turn_ended(turn_id: &str) -> SessionEvent {
    SessionEvent::TurnEnded {
        turn_id: turn_id.into(),
    }
}

pub fn appended(item_id: &str, kind: &str) -> SessionEvent {
    SessionEvent::TranscriptAppended {
        item_id: item_id.into(),
        kind: kind.into(),
        ledger_head: "beef".into(),
        item: None,
        body_bytes: 0,
    }
}

/// The body for a row `appended` announced: the operator's prompt, since a row that names
/// nobody is the session's own.
pub fn content(item_id: &str, text: &str) -> SessionEvent {
    SessionEvent::TranscriptContent {
        item_id: item_id.into(),
        item: Box::new(letibot_transcript::TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![letibot_transcript::UserPart::Text { text: text.into() }],
        }),
    }
}

/// The daemon saying that a fork replaced the transcript - the event a carry is preceded by.
pub fn forked(transcript_id: &str, parent_id: &str) -> SessionEvent {
    SessionEvent::TranscriptForked {
        transcript_id: transcript_id.into(),
        parent_id: parent_id.into(),
        context_after: None,
    }
}

/// One of every variant, so an exhaustiveness assertion has something to walk.
pub fn one_of_each() -> Vec<SessionEvent> {
    vec![
        turn_started("t1"),
        progress("t1"),
        tokens_generated("t1", 42),
        delta("t1", "x"),
        proposed("t1", "c1", "read"),
        requested("r1", "do it"),
        answered("r1", "allow"),
        SessionEvent::ToolStarted {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            name: "read".into(),
            access: "read".into(),
            holds: None,
        },
        tool_progress("c1", "half"),
        SessionEvent::ToolFinished {
            turn_id: "t1".into(),
            call_id: "c1".into(),
            outcome: ToolOutcome::Ok,
            payload_digest: "fnv1a:1".into(),
            inline_bytes: 12,
            full_bytes: 12,
            spill: None,
            repairs: 0,
            edits: Vec::new(),
        },
        turn_finished("t1"),
        SessionEvent::TurnInterrupted {
            turn_id: "t1".into(),
            reason: "operator".into(),
            partial_kept: true,
            park: None,
        },
        appended("s.0", "user"),
        content("s.0", "hi"),
        forked("s#t1", "s#t0"),
        SessionEvent::HeadAttached {
            head_id: "h1".into(),
            kind: "tui".into(),
            identity: "dead".into(),
        },
        SessionEvent::HeadDetached {
            head_id: "h1".into(),
            kind: "tui".into(),
            identity: "dead".into(),
        },
        warn("careful"),
        SessionEvent::Explain {
            turn_id: "t1".into(),
            plan: serde_json::json!({"stage": "render"}),
        },
        SessionEvent::CommandIssued {
            head_id: "h1".into(),
            identity: "dead".into(),
            command: "prompt".into(),
            client_request_id: "c1".into(),
            note: "queued".into(),
        },
        SessionEvent::SessionRenamed {
            title: "the name".into(),
        },
        SessionEvent::TodosUpdated {
            todos: vec![
                TodoEntry {
                    content: "read the harness".into(),
                    status: TodoStatus::Completed,
                    by: TodoBy::Model,
                    when: None,
                    needs: Vec::new(),
                    priority: None,
                    raised_by: None,
                },
                TodoEntry {
                    content: "render the pane".into(),
                    status: TodoStatus::Pending,
                    by: TodoBy::Model,
                    when: None,
                    needs: Vec::new(),
                    priority: None,
                    raised_by: None,
                },
            ],
        },
        SessionEvent::DenialRaised {
            request_id: "adj-s1-0001".into(),
            turn_id: "t1".into(),
            call_id: "c1".into(),
            tool: "bash".into(),
            summary: "bash(command: systemctl --user restart llama)".into(),
            baseline: "1 command; intents: privilege_escalation(system)".into(),
            by: "human:dead".into(),
            basis: "always-ask: privilege escalation".into(),
            tier: "always_ask".into(),
            outcome: "denied".into(),
            repeat_count: 1,
            breaker_open: false,
            grant: "grant `adj-s1-0001` (bash) for this session".into(),
        },
        SessionEvent::Subagent {
            subagent_id: "s-sub-1".into(),
            state: "running".into(),
            prompt: "summarize ~/bin/letibot".into(),
            role: "coder".into(),
            task: "summarize ~/bin/letibot".into(),
            model: String::new(),
            answer: None,
            slug: "summarize-bin-letibot".into(),
        },
        SessionEvent::JobSettled {
            job: "j7".into(),
            state: "exited 0".into(),
            produced: 41_392,
            elapsed_ms: 74_206,
            edits: Vec::new(),
        },
        SessionEvent::JobOutput {
            job: "j7".into(),
            from: 0,
            to: 24,
            produced: 24,
            dropped: 0,
            state: "exited 0".into(),
            never_ran: false,
            lines: vec!["building".into(), "done".into()],
            next: None,
        },
        // What the session is waiting on (`PROTOCOL_VERSION` 52) - the value a caller reads
        // instead of inventing a settle window. One of each: the two turn entries, the delivery
        // window, a job and a child by name, a monitor and the card that needs a person.
        SessionEvent::ActivityChanged {
            activity: crate::activity::Activity::of(vec![
                crate::activity::Waiting::Calls,
                crate::activity::Waiting::Delivery,
                crate::activity::Waiting::Job("j7".into()),
                crate::activity::Waiting::Monitor("ci".into()),
                crate::activity::Waiting::Child("s-sub-1".into()),
                crate::activity::Waiting::Ask("adj-s1-0001".into()),
            ]),
        },
        // A model call being retried, as one row's whole value (`PROTOCOL_VERSION` 59): the
        // line, the attempts behind the popup, and the line it settles to.
        SessionEvent::ModelRetry {
            host: "api.deepseek.com".into(),
            attempts: 2,
            said: "retrying: 2 attempts, 429 rate limited, 41s".into(),
            log: vec![
                "10:31:22 · 429 rate limited".into(),
                "10:31:41 · timeout".into(),
            ],
            ended: Some("answered after 3 attempts, 52s".into()),
            gone: false,
            next_ms: None,
        },
        // A prompt out on a door with nothing back yet (`PROTOCOL_VERSION` 89): the door, the
        // prompt's size, whether the door has been sent it before, and the silence it is given.
        SessionEvent::FirstByte {
            model: "glm-coding/glm-5.4".into(),
            host: "api.z.ai".into(),
            tokens: 676_847,
            cold: true,
            attempt: 2,
            of: 3,
            deadline_ms: Some(120_000),
        },
        // The door's word that the prompt is waiting for a slot (`PROTOCOL_VERSION` 90): which door,
        // and how many requests it named ahead of ours. Live-only, like the wait row above it.
        SessionEvent::DoorQueue {
            host: "127.0.0.1:12345".into(),
            queued: 3,
            place: None,
        },
    ]
}

/// A realistic session: a user turn, reasoning, a tool call gated by a decision, and an answer
/// with markdown in it - long and blocky enough to exercise the incremental lexer, emitted
/// as small deltas, which is how it arrives from the engine.
pub fn recorded_session() -> Vec<SessionEvent> {
    let mut out = vec![
        appended("s.0", "system"),
        appended("s.1", "user"),
        turn_started("s#1"),
        progress("s#1"),
    ];
    for w in chunks("The user is asking about the prefix cache. I should check the ledger first.") {
        out.push(reasoning("s#1", &w));
    }
    // With its display target, because `--demo` is the fixture people look at
    // to decide whether the head is any good, and a demo that shows `Read (c1)`
    // demonstrates the thing that was fixed as though it had not been.
    out.push(proposed_on(
        "s#1",
        "c1",
        "read",
        "/home/dead/Projects/letibot/TODO.md",
    ));
    out.push(requested("d1", "read /home/dead/Projects/letibot/TODO.md"));
    out.push(answered("d1", "allow"));
    out.push(SessionEvent::ToolStarted {
        turn_id: "s#1".into(),
        call_id: "c1".into(),
        name: "read".into(),
        access: "read".into(),
        holds: None,
    });
    out.push(tool_progress("c1", "40 of 276 lines"));
    // The assistant row that MADE the call, appended before the row that answers it - which is
    // what the daemon does and what the store holds for every real session. It is also the row a
    // head reads a settled call's display target out of: the arguments live on it and nowhere else.
    out.push(appended("s.2", "assistant"));
    out.push(SessionEvent::ToolFinished {
        turn_id: "s#1".into(),
        call_id: "c1".into(),
        outcome: ToolOutcome::Ok,
        payload_digest: "fnv1a:deadbeefdeadbeef".into(),
        inline_bytes: 8_412,
        full_bytes: 8_412,
        spill: None,
        repairs: 0,
        edits: Vec::new(),
    });
    out.push(appended("s.3", "tool_result"));
    for w in chunks(MARKDOWN) {
        out.push(delta("s#1", &w));
    }
    out.push(appended("s.4", "assistant"));
    out.push(turn_finished("s#1"));
    out
}

/// The transcript rows `recorded_session` announces, so a head fixture can be
/// reconciled the way the daemon reconciles a live one.
pub fn recorded_items() -> Vec<(String, TranscriptItem)> {
    vec![
        (
            "s.0".into(),
            TranscriptItem::System {
                text: "You are letibot.".into(),
                origin: letibot_transcript::SystemOrigin::Bootstrap,
            },
        ),
        (
            "s.1".into(),
            TranscriptItem::User {
                speaker: Default::default(),
                parts: vec![UserPart::Text {
                    text: "Why is the prefix cache missing?".into(),
                }],
            },
        ),
        (
            // The row that made the call. Its `arguments` are the only surviving
            // copy of what the call was about once the proposal event has gone by,
            // and they are what `letibot_sessionlog::display_target` reads.
            "s.2".into(),
            TranscriptItem::Assistant {
                text: String::new(),
                tool_calls: vec![letibot_transcript::ToolCall {
                    id: "c1".into(),
                    name: "read".into(),
                    arguments: r#"{"path":"/home/dead/Projects/letibot/TODO.md"}"#.into(),
                }],
                truncated: false,
            },
        ),
        (
            "s.3".into(),
            TranscriptItem::ToolResult {
                call_id: "c1".into(),
                name: "read".into(),
                outcome: ToolOutcome::Ok,
                payload: "…276 lines…".into(),
                edits: Vec::new(),
                origin: None,
                media: None,
                ran_ms: None,
                decision: None,
                blobs: Vec::new(),
            },
        ),
        (
            "s.4".into(),
            TranscriptItem::Assistant {
                text: MARKDOWN.into(),
                tool_calls: vec![],
                truncated: false,
            },
        ),
    ]
}

/// Split into small pieces the way a token stream arrives: 1–6 characters, never
/// aligned to a block boundary, which is what makes the incremental lexer's guards
/// matter.
fn chunks(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut want = 3usize;
    for c in s.chars() {
        cur.push(c);
        if cur.chars().count() >= want {
            out.push(std::mem::take(&mut cur));
            want = 1 + (out.len() * 7) % 6;
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub const MARKDOWN: &str = "\
## Why the cache missed

The short answer is `reasoning_content`. Three things had to line up:

1. The dialect replays prior reasoning into the field the model expects.
2. The ledger appends **ids**, never re-derived text.
3. The stable prefix is frozen before the first turn.

Here is the shape of the check:

```rust
assert_eq!(
    cached_tokens(n + 1),
    prompt_tokens(n) + committed_tokens(n),
);
```

> Note that `predicted_tokens` is the wrong term here — a trailing stop token is
> stripped before commit, so the witness must record **committed** tokens.

That is the whole of it. The remaining divergence is the server's own checkpoint
behaviour on a hybrid model, which is a measurement of llama.cpp and not a
violation of the invariant.
";

/// Where a test's scratch directory goes: the system temp dir, reached through a short path
/// when the temp dir's own is long. A Unix socket's path has to fit `sun_path` (104 bytes on
/// macOS, 108 on Linux), and `TMPDIR` on a Mac is ~50 of those before a test has named anything.
pub fn scratch_root() -> std::path::PathBuf {
    #[cfg(target_os = "macos")]
    {
        std::path::PathBuf::from("/tmp")
    }
    #[cfg(not(target_os = "macos"))]
    {
        static ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        ROOT.get_or_init(|| short_alias(std::env::temp_dir()))
            .clone()
    }
}

/// The longest temp dir [`scratch_root`] uses as it is. `/tmp` and `/var/tmp` pass; a directory
/// in `$HOME` does not. Sixteen leaves ninety bytes for a test's own names and its socket.
pub const SHORT_ROOT: usize = 16;

/// `temp` itself when it is short, else `/tmp/lbt-<pid>` linked to it - or `temp` again if the
/// link cannot be made, which leaves the old behaviour rather than a new failure.
#[cfg(not(target_os = "macos"))]
fn short_alias(temp: std::path::PathBuf) -> std::path::PathBuf {
    short_alias_at(temp, &format!("/tmp/lbt-{}", std::process::id()))
}

/// [`short_alias`] with the link's name handed in, so its test cannot replace the link the
/// process's own [`scratch_root`] is using.
#[cfg(not(target_os = "macos"))]
fn short_alias_at(temp: std::path::PathBuf, link: &str) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStrExt;
    if temp.as_os_str().as_bytes().len() <= SHORT_ROOT {
        return temp;
    }
    sweep_dead_links("lbt-");
    let link = std::path::PathBuf::from(link);
    let _ = std::fs::create_dir_all(&temp);
    if std::fs::read_link(&link).is_ok_and(|to| to == temp) {
        return link;
    }
    let _ = std::fs::remove_file(&link);
    match std::os::unix::fs::symlink(&temp, &link) {
        Ok(()) => link,
        Err(_) => temp,
    }
}

/// A scratch name under [`scratch_root`] that no other call in this process can mint:
/// `<prefix>-<pid>-<clock ns>-<counter>`. The counter is the guarantee: two tests released
/// together can read the same nanosecond, and two fixtures sharing a name share a session store.
/// A later run can reuse the pid, so a caller wanting an empty directory clears the name first.
/// Nothing is created here, because a caller may want a socket or a file, not a dir.
pub fn scratch(prefix: &str) -> std::path::PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    scratch_root().join(format!("{prefix}-{}-{ns}-{n}", std::process::id()))
}

/// Where a test binds `dir`'s socket: `dir/<name>` when that fits `sun_path`, otherwise the
/// same file reached through a short symlink in `/tmp`. The limit is the kernel's, so the product
/// refusing such a path is correct and the fix belongs here.
pub fn socket_path(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStrExt;
    // sun_path minus its NUL: 104 on macOS, 108 on Linux.
    const ROOM: usize = if cfg!(target_os = "macos") { 103 } else { 107 };
    let direct = dir.join(name);
    if direct.as_os_str().as_bytes().len() <= ROOM {
        return direct;
    }
    sweep_dead_links("letibot-sk-");
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let link = std::path::PathBuf::from("/tmp").join(format!(
        "letibot-sk-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(dir, &link)
        .unwrap_or_else(|e| panic!("linking {} at {}: {e}", dir.display(), link.display()));
    link.join(name)
}

/// The directory a fixture hands `$LETIBOT_ROOM_SHORT_DIR`, so its daemon's room files stay inside
/// `scratch`.
///
/// `letibot_room::room_dir` keeps a room's socket, lease and chat state in `$XDG_DATA_HOME/letibot`
/// while `room-<host key>.sock` fits `sun_path`, and falls back to `$LETIBOT_ROOM_SHORT_DIR` when it
/// does not. A fixture's scratch is exactly that deep case once the host name is long, and the
/// fallback default is the shared `/tmp/letibot-<uid>` - outside the scratch, so the `Drop` that
/// removes the scratch never reaps those files and they outlive the test on a check box.
///
/// The room's own directory is made under `scratch` and reached through a short symlink, the way
/// [`socket_path`] reaches a deep dir: the path the coordinator binds is short, the files go with
/// the scratch. The link is named `<prefix><pid>-<n>`, so [`sweep_dead_links`] takes it when this
/// process is gone and a fixture killed mid-run leaves no more than an empty directory behind,
/// which its scratch's `Drop` has already taken.
pub fn room_short_root(scratch: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = scratch.join("room");
    if !dir.exists() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap_or_else(|e| panic!("making {}: {e}", dir.display()));
    } else {
        // The room's directory is the user's own: `ensure_room_dir` refuses another's, and a
        // scratch reused from an earlier run may carry the default mode.
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    sweep_dead_links("letibot-rs-");
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let link = std::path::PathBuf::from("/tmp").join(format!(
        "letibot-rs-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(&dir, &link)
        .unwrap_or_else(|e| panic!("linking {} at {}: {e}", dir.display(), link.display()));
    link
}

/// Remove the `/tmp/<prefix><pid>[-<n>]` SYMLINKS whose process is gone - never a file or a
/// directory, never a live pid's. Linux only, because `/proc` is the probe.
fn sweep_dead_links(prefix: &str) {
    if !std::path::Path::new("/proc/self").exists() {
        return;
    }
    let Ok(entries) = std::fs::read_dir("/tmp") else {
        return;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(prefix)) else {
            continue;
        };
        let (pid, n) = rest.split_once('-').unwrap_or((rest, "0"));
        if !digits(pid) || !digits(n) {
            continue;
        }
        let is_link = std::fs::symlink_metadata(entry.path())
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if is_link && !std::path::Path::new("/proc").join(pid).exists() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// How long a test waits for a thing to happen before it calls it never-happened. Generous on
/// purpose: nothing here asserts how FAST anything is, and a loaded box is slow.
pub const PATIENCE: std::time::Duration = std::time::Duration::from_secs(60);

/// The gap between two looks inside a busy wait: short enough that an event which has already
/// been handled is not blurred by the wait, long enough that the wait costs the box nothing.
const TICK: std::time::Duration = std::time::Duration::from_millis(2);

/// Poll `cond` until it holds, and panic naming `what` if it has not within [`PATIENCE`]. A busy
/// wait, not a sleep: it ends when the thing happened instead of after a guess about how long
/// that takes.
pub fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    wait_for(what, || cond().then_some(()));
}

/// The same for a wait that answers something: `Some` ends it and is returned, `None` keeps
/// looking. A screen, a row or a socket is handed back rather than looked at twice.
pub fn wait_for<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        if let Some(got) = look() {
            return got;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "waited {PATIENCE:?} for {what}, which never happened"
        );
        std::thread::sleep(TICK);
    }
}

/// Poll `what`/`cond` for a bound of its own, and answer whether it happened. For the waits that
/// are not [`PATIENCE`]-long, or that a caller wants to report as a count rather than a panic.
pub fn wait_within(limit: std::time::Duration, cond: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + limit;
    let mut cond = cond;
    while std::time::Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(TICK);
    }
    cond()
}

/// A tree root no real process descends from, for `serve_registry_rooted`: a test that serves
/// in-process and runs a head as its own child must not have that child judged a tool call.
pub const FOREIGN_TREE: i32 = i32::MAX;

#[cfg(test)]
mod scratch_tests {
    use super::{scratch, scratch_root};

    /// Two names minted one after the other are two names, which the clock alone cannot promise.
    #[test]
    fn two_names_from_one_process_never_meet() {
        let a = scratch("letibot-scratch-test");
        let b = scratch("letibot-scratch-test");
        assert_ne!(a, b);
        assert!(a.starts_with(scratch_root()));
        assert!(b.starts_with(scratch_root()));
        // The clock is one segment of the name and the counter another, so a leftover in /tmp can
        // still be dated by a person reading it.
        let name = a.file_name().unwrap().to_str().unwrap();
        assert!(name.split('-').count() >= 4, "{}", a.display());
    }
}

#[cfg(test)]
mod socket_path_tests {
    use super::socket_path;

    /// A short dir is used as it is; a long one is reached through a link that binds.
    #[test]
    fn a_socket_path_always_fits_and_a_long_one_still_lands_in_its_dir() {
        let short = std::path::Path::new("/tmp/x");
        assert_eq!(socket_path(short, "h.sock"), short.join("h.sock"));

        let long = std::env::temp_dir().join(format!(
            "letibot-socket-path-test-{}-{}",
            std::process::id(),
            "x".repeat(90)
        ));
        std::fs::create_dir_all(&long).unwrap();
        let p = socket_path(&long, "harnessd.sock");
        assert!(p.as_os_str().len() <= 107, "{}", p.display());
        let listener = std::os::unix::net::UnixListener::bind(&p).expect("it binds");
        assert!(
            long.join("harnessd.sock").exists(),
            "the socket is in the dir"
        );
        drop(listener);
        let _ = std::fs::remove_file(p.parent().unwrap());
        let _ = std::fs::remove_dir_all(&long);
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod short_alias_tests {
    use super::short_alias_at;

    /// A short temp dir is itself; a long one is reached through a short link to the same dir.
    #[test]
    fn a_long_temp_dir_is_reached_through_a_short_link_to_itself() {
        let name = format!("/tmp/lbt-{}-1", std::process::id());
        assert_eq!(
            short_alias_at("/tmp".into(), &name),
            std::path::PathBuf::from("/tmp")
        );
        let long = std::env::temp_dir().join(format!(
            "letibot-short-alias-test-{}-{}",
            std::process::id(),
            "y".repeat(40)
        ));
        let got = short_alias_at(long.clone(), &name);
        assert_eq!(got, std::path::PathBuf::from(&name));
        assert_eq!(std::fs::read_link(&got).unwrap(), long);
        std::fs::write(got.join("f"), "x").unwrap();
        assert!(long.join("f").is_file(), "the files land in the long dir");
        let _ = std::fs::remove_file(&got);
        let _ = std::fs::remove_dir_all(&long);
    }
}

#[cfg(test)]
mod room_short_root_tests {
    use super::{room_short_root, scratch};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    // What `letibot_room` puts under the door: its 12-hex `dir_digest`, then its own name. The
    // longest name a room writes is the coordinator's placement record, whose host key is the box's
    // host name dashed out with 8 hex on the end.
    const DIGEST: &str = "0123456789ab";
    const HOST_KEY: &str = "lab1x1-h-khaprov-com-8c8de39a";
    const LONGEST_ROOM_FILE: &str = "daemon-room-lab1x1-h-khaprov-com-8c8de39a.placement";

    fn bytes(p: &std::path::Path) -> usize {
        p.as_os_str().as_bytes().len()
    }

    /// The whole point of the door: a path the coordinator can `bind`, whose files land in the
    /// fixture's scratch so that scratch's `Drop` reaps them.
    #[test]
    fn the_room_files_bind_through_the_door_and_land_in_the_scratch() {
        let scratch = scratch("letibot-room-short-test");
        let door = room_short_root(&scratch);
        assert_eq!(std::fs::read_link(&door).unwrap(), scratch.join("room"));
        assert_eq!(
            std::fs::metadata(scratch.join("room"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700,
            "the room's directory is the user's own, as `ensure_room_dir` makes it"
        );

        let socket = door.join(DIGEST).join(format!("room-{HOST_KEY}.sock"));
        assert!(
            bytes(&socket) < 108,
            "a socket path under the door fits sun_path: {} ({})",
            socket.display(),
            bytes(&socket)
        );
        // The door is the level above the per-directory digest dir, which `letibot_room` makes for
        // itself before it binds. The test is the one that has to make it here.
        std::fs::create_dir_all(socket.parent().expect("the socket has a parent"))
            .expect("the digest dir");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("it binds");
        let in_scratch = scratch
            .join("room")
            .join(DIGEST)
            .join(format!("room-{HOST_KEY}.sock"));
        // `exists`, not `is_file`: a socket is not a regular file, and `is_file` is false for one.
        assert!(
            in_scratch.exists(),
            "the socket is in the scratch, not in the shared /tmp/letibot-<uid>: {}",
            in_scratch.display()
        );
        assert!(
            std::fs::metadata(&in_scratch)
                .expect("the socket is there")
                .file_type()
                .is_socket(),
            "and it is the listener's socket, not a name left behind"
        );

        let longest = door.join(DIGEST).join(LONGEST_ROOM_FILE);
        assert!(
            bytes(&longest) < 108,
            "the longest name a room writes still fits: {} ({})",
            longest.display(),
            bytes(&longest)
        );
        std::fs::write(&longest, "x").unwrap();
        assert!(
            scratch
                .join("room")
                .join(DIGEST)
                .join(LONGEST_ROOM_FILE)
                .is_file()
        );

        drop(listener);
        let _ = std::fs::remove_file(&door);
        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// Two fixtures over one scratch share its room directory; two calls in one process never share
    /// the link, which is what lets each hand the door to its own daemon.
    #[test]
    fn two_calls_never_share_a_link() {
        let scratch = scratch("letibot-room-short-two");
        let a = room_short_root(&scratch);
        let b = room_short_root(&scratch);
        assert_ne!(a, b, "two doors of one process are two links");
        assert_eq!(
            std::fs::read_link(&a).unwrap(),
            std::fs::read_link(&b).unwrap(),
            "and both reach the one room directory of that scratch"
        );
        let other = super::scratch("letibot-room-short-two-other");
        let c = room_short_root(&other);
        assert_ne!(
            std::fs::read_link(&c).unwrap(),
            std::fs::read_link(&a).unwrap(),
            "a different scratch is a different room directory"
        );
        for d in [a, b, c] {
            let _ = std::fs::remove_file(&d);
        }
        let _ = std::fs::remove_dir_all(&scratch);
        let _ = std::fs::remove_dir_all(&other);
    }

    /// A fixture killed mid-run leaves its link behind; the next one's sweep takes the links whose
    /// process is gone and leaves a live process's alone.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_link_whose_process_is_gone_is_swept_and_a_live_one_is_left() {
        use super::sweep_dead_links;
        let dead = (900_000u32..)
            .find(|p| !std::path::Path::new("/proc").join(p.to_string()).exists())
            .expect("a pid no process holds");
        let gone = std::path::PathBuf::from(format!("/tmp/letibot-rs-{dead}-0"));
        let live = std::path::PathBuf::from(format!("/tmp/letibot-rs-{}-9999", std::process::id()));
        for link in [&gone, &live] {
            let _ = std::fs::remove_file(link);
            std::os::unix::fs::symlink(std::path::Path::new("/tmp"), link).unwrap();
        }
        sweep_dead_links("letibot-rs-");
        assert!(
            std::fs::symlink_metadata(&gone).is_err(),
            "the dead process's link is swept"
        );
        assert!(
            std::fs::symlink_metadata(&live).is_ok(),
            "a live process's link is not"
        );
        for link in [&gone, &live] {
            let _ = std::fs::remove_file(link);
        }
    }
}
