//! Claude Code's background tasks in the session's own job table: listed, waited on by a board row,
//! stopped one at a time, and settled by their notification or by their process's end. The `claude`
//! is the fixture's fake.

use super::claude_switch_history::{a_seat, open, switch, turn};
use super::*;
use letibot_sessionlog::protocol::JobEntry;
use letibot_tokencore::store::{Store, TodoNeed, TodoStatus};

const TASK: &str = "bfake1";

fn row(h: &Harness) -> JobEntry {
    h.job_entries()
        .into_iter()
        .find(|j| j.id == TASK)
        .expect("the task is in the job table")
}

fn settled(h: &Harness) -> JobEntry {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let r = row(h);
        if !r.running {
            return r;
        }
        assert!(std::time::Instant::now() < deadline, "still running: {r:?}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn a_background_task_is_a_job_and_a_board_row_waits_on_it() {
    let (own, bin, cfg) = a_seat("task-wait");
    let mut h = open(&cfg);
    switch(&mut h);
    turn(&mut h, "FAKE-TASK");

    let running = row(&h);
    assert!(running.running, "{running:?}");
    assert_eq!(running.how, "Claude Code shell");
    assert_eq!(running.command, "long nap: sleep 300");
    assert_eq!(h.job_fate(TASK), JobFate::Running);

    h.todos.upsert_model(&[(
        "read the nap".to_string(),
        TodoStatus::InProgress,
        vec![TodoNeed::Job {
            handle: TASK.into(),
        }],
    )]);
    assert_eq!(h.resolve_ended_waits().waits, 0, "the task still runs");

    std::fs::write(bin.join("task-done"), "").expect("the fake's task may end");
    let ended = settled(&h);
    assert_eq!(ended.state, "completed");
    assert!(ended.redirect.is_some_and(|p| p.ends_with("bfake1.output")));
    assert_eq!(
        h.resolve_ended_waits().waits,
        1,
        "its notification ends the wait"
    );
    assert!(h.todos.snapshot()[0].needs.is_empty());

    let said = h
        .job_output(TASK, 0, 4096)
        .expect("the task reads")
        .join("\n");
    assert!(
        said.contains("Background command \"long nap\" completed") && said.contains("napped"),
        "{said}"
    );
    // The store's row is what a restart reads.
    let store = Store::open(cfg.store.as_ref().expect("a store")).expect("the store opens");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !store
        .jobs(&cfg.session_id)
        .expect("the rows")
        .iter()
        .any(|j| j.handle == TASK && j.state == "completed")
    {
        assert!(std::time::Instant::now() < deadline, "no settled row");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    crate::harness::claude_turn::release(&cfg.session_id);
    drop(own);
}

#[test]
fn one_task_is_stopped_alone_through_claude_code() {
    let (own, bin, cfg) = a_seat("task-stop");
    let mut h = open(&cfg);
    switch(&mut h);
    turn(&mut h, "FAKE-TASK");
    let said = h.kill_job_for_operator(TASK);
    assert!(said.ok, "{:?}", said.lines);
    assert_eq!(settled(&h).state, "stopped");
    let told = std::fs::read_to_string(bin.join("stdin")).expect("the fake's stdin");
    assert!(
        told.contains(r#""subtype":"stop_task""#) && !told.contains(r#""subtype":"interrupt""#),
        "{told}"
    );
    assert!(!h.kill_job_for_operator(TASK).ok, "it has ended");
    crate::harness::claude_turn::release(&cfg.session_id);
    drop(own);
}

#[test]
fn a_task_ends_with_its_process() {
    let (own, _bin, cfg) = a_seat("task-gone");
    let mut h = open(&cfg);
    switch(&mut h);
    turn(&mut h, "FAKE-TASK");
    crate::harness::claude_turn::release(&cfg.session_id);
    assert_eq!(settled(&h).state, "ended with Claude Code's process");
    drop(own);
}

/// What a wake was written to Claude Code, joined so a test reads one message per entry.
fn told_claude(bin: &std::path::Path) -> String {
    std::fs::read_to_string(bin.join("stdin")).expect("the fake logged its stdin")
}

/// The notification of a background command that ends while no turn is open belongs to a model that
/// is not listening. The fake, unlike Claude Code, opens no turn for it, so the wake owes the
/// telling: a turn of ours that names the task and how it ended.
#[test]
fn a_task_that_ends_between_turns_wakes_the_session_with_a_turn() {
    let (own, bin, cfg) = a_seat("task-wake");
    let mut h = open(&cfg);
    switch(&mut h);
    turn(&mut h, "FAKE-TASK");
    std::fs::write(bin.join("task-done"), "").expect("the fake's task may end");
    assert_eq!(settled(&h).state, "completed");
    // The reader is the one that files the ending, a line after the row settles.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let woken = h
        .claude_wake()
        .expect("the wake runs")
        .expect("the wake opens a turn: nothing else told the model the task ended");
    assert_eq!(woken.text, "FAKE-CLAUDE-ANSWER");
    let told = told_claude(&bin);
    assert!(
        told.contains(TASK) && told.contains("completed"),
        "the wake names the task and its ending: {told}"
    );
    // And the head reads why the turn opened: the notice is a row, in the harness's own voice.
    let notice = h
        .items()
        .iter()
        .rev()
        .find_map(|i| match i {
            TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts,
            } => parts.iter().find_map(|p| match p {
                letibot_transcript::UserPart::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        })
        .expect("the notice is a row of the session's own");
    assert!(notice.contains(TASK), "{notice}");
    crate::harness::claude_turn::release(&cfg.session_id);
    drop(own);
}

/// The 2026-12-28 shape: the process was closed while its background check still ran, so no
/// notification ever came, and the session sat idle for hours. The ending of the task with the
/// process is news the model never hears from Claude Code, so the wake says it.
#[test]
fn a_task_that_ends_with_the_process_wakes_the_session_with_a_turn() {
    let (own, bin, cfg) = a_seat("task-wake-gone");
    let mut h = open(&cfg);
    switch(&mut h);
    turn(&mut h, "FAKE-TASK");
    crate::harness::claude_turn::release(&cfg.session_id);
    assert_eq!(settled(&h).state, "ended with Claude Code's process");
    std::thread::sleep(std::time::Duration::from_millis(300));
    let woken = h
        .claude_wake()
        .expect("the wake runs")
        .expect("the wake opens a turn: the ending died with the process, so Claude Code cannot say it");
    assert_eq!(woken.text, "FAKE-CLAUDE-ANSWER");
    let told = told_claude(&bin);
    assert!(
        told.contains(TASK) && told.contains("ended with Claude Code's process"),
        "the wake names the task and says it ended with the process: {told}"
    );
    drop(own);
}

/// The newest event about the session's one Claude Code subagent that `want` accepts.
fn agent_event(h: &Harness, want: impl Fn(&SessionEvent) -> bool) -> SessionEvent {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let found = h
            .hub
            .retained()
            .into_iter()
            .map(|e| e.event)
            .filter(|e| matches!(e, SessionEvent::Subagent { .. }) && want(e))
            .last();
        if let Some(e) = found {
            return e;
        }
        assert!(std::time::Instant::now() < deadline, "no such event");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn a_claude_code_subagent_is_a_child_with_its_own_rows_cards_and_stop() {
    let (own, bin, cfg) = a_seat("agent-child");
    let mut h = open(&cfg);
    switch(&mut h);
    turn(&mut h, "FAKE-AGENT");

    let child = format!("{}-agent-toolufakeagent", cfg.session_id);
    let running = agent_event(
        &h,
        |e| matches!(e, SessionEvent::Subagent { prompt, .. } if prompt == "Running ls"),
    );
    let SessionEvent::Subagent {
        subagent_id,
        state,
        role,
        task,
        model,
        slug,
        ..
    } = running
    else {
        unreachable!()
    };
    assert_eq!(
        [&subagent_id, &state, &role, &task, &model, &slug].map(String::as_str),
        [
            child.as_str(),
            "running",
            "Explore",
            "list the files",
            "claude/haiku5.5",
            "look-around"
        ]
    );

    let store = Store::open(cfg.store.as_ref().expect("a store")).expect("the store opens");
    let row = store
        .session(&child)
        .expect("the store reads")
        .expect("the child's own row");
    assert_eq!(row.title.as_deref(), Some("look around"));
    assert_eq!(
        row.parent_session_id.as_deref(),
        Some(cfg.session_id.as_str())
    );
    assert_eq!(row.context_tokens, Some(13_647));
    assert_eq!(row.items, 2, "what it was asked, and the call it made");

    let mut ask = crate::claude_engine::Ask {
        request_id: "r1".into(),
        tool: "Bash".into(),
        input: serde_json::json!({"command": "ls"}),
        tool_use_id: "toolu_inner".into(),
        description: String::new(),
        suggestions: serde_json::Value::Null,
        agent_id: Some("afake1".into()),
        decision_reason: None,
        title: None,
        blocked_path: None,
        answered: Vec::new(),
    };
    let asker = h.claude_asker(&ask).expect("the subagent asks");
    assert_eq!(
        (asker.handle.as_str(), asker.task.as_str()),
        (child.as_str(), "look around")
    );
    ask.agent_id = None;
    assert!(h.claude_asker(&ask).is_none(), "the main conversation asks");

    let said = h.kill_job_for_operator(&child);
    assert!(said.ok, "{:?}", said.lines);
    agent_event(&h, |e| {
        matches!(e, SessionEvent::Subagent { state, prompt, .. }
            if state == "failed" && prompt.starts_with("stopped"))
    });
    let told = std::fs::read_to_string(bin.join("stdin")).expect("the fake's stdin");
    assert!(
        told.contains(r#""task_id":"afake1""#) && !told.contains(r#""subtype":"interrupt""#),
        "{told}"
    );
    assert!(!h.kill_job_for_operator(&child).ok, "it has ended");
    crate::harness::claude_turn::release(&cfg.session_id);
    drop(own);
}
