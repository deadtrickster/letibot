//! The events are Claude Code's own (2.1.358), cut to the fields read here.

use super::*;

fn table() -> (Tasks, Arc<Mutex<Vec<String>>>, u64) {
    let tasks = Tasks::default();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let log = heard.clone();
    tasks.tell(Arc::new(move |news: &News| {
        log.lock().unwrap().push(match news {
            News::Started(r) => format!("started {}", r.id),
            News::Settled(r) => format!("settled {} {}", r.id, r.state),
            News::StopRefused(id, why) => format!("refused {id}: {why}"),
            News::Agent(_) | News::AgentItem(..) => return,
        });
    }));
    let process = tasks.attach(Arc::new(Mutex::new(None)));
    (tasks, heard, process)
}

fn see(tasks: &Tasks, process: u64, line: &str) {
    tasks.see(
        process,
        &serde_json::from_str(line).expect("a stream-json line"),
    );
}

const CALLS: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"sleep 300","description":"long nap","run_in_background":true}},{"type":"tool_use","id":"toolu_2","name":"Monitor","input":{"command":"tail -f log","description":"tick watch"}}]}}"#;
const SHELL: &str = r#"{"type":"system","subtype":"task_started","task_id":"bcv3d1hb5","tool_use_id":"toolu_1","description":"long nap","is_backgrounded":true,"task_type":"local_bash"}"#;
const MONITOR: &str = r#"{"type":"system","subtype":"task_started","task_id":"b5z90ds1h","tool_use_id":"toolu_2","description":"tick watch","is_backgrounded":true,"task_type":"local_bash"}"#;
const AGENT: &str = r#"{"type":"system","subtype":"task_started","task_id":"a6f211fc1","tool_use_id":"toolu_3","description":"tiny agent","is_backgrounded":true,"task_type":"local_agent"}"#;
const STOPPED: &str = r#"{"type":"system","subtype":"task_notification","task_id":"bcv3d1hb5","status":"stopped","output_file":"/nonexistent/bcv3d1hb5.output","summary":"long nap"}"#;

#[test]
fn each_kind_of_background_task_is_a_row_and_settles_on_its_notification() {
    let (tasks, heard, p) = table();
    for line in [CALLS, SHELL, MONITOR, AGENT] {
        see(&tasks, p, line);
    }
    let rows: Vec<_> = tasks.rows().iter().map(TaskRow::entry).collect();
    let shown: Vec<_> = rows
        .iter()
        .map(|r| (r.id.as_str(), r.how.as_str(), r.command.as_str(), r.running))
        .collect();
    assert_eq!(
        shown,
        [
            (
                "bcv3d1hb5",
                "Claude Code shell",
                "long nap: sleep 300",
                true
            ),
            (
                "b5z90ds1h",
                "Claude Code monitor",
                "tick watch: tail -f log",
                true
            ),
            ("a6f211fc1", "Claude Code subagent", "tiny agent", true),
        ]
    );
    see(&tasks, p, STOPPED);
    let shell = tasks.get("bcv3d1hb5").expect("the row stays");
    assert!(!shell.running());
    assert_eq!(
        (shell.state.as_str(), shell.summary.as_str()),
        ("stopped", "long nap")
    );
    assert_eq!(
        shell.entry().redirect.as_deref(),
        Some("/nonexistent/bcv3d1hb5.output")
    );
    assert_eq!(
        *heard.lock().unwrap(),
        [
            "started bcv3d1hb5",
            "started b5z90ds1h",
            "started a6f211fc1",
            "settled bcv3d1hb5 stopped"
        ]
    );
}

#[test]
fn a_foreground_call_is_a_row_only_once_it_is_moved_to_the_background() {
    let (tasks, _, p) = table();
    see(&tasks, p, &SHELL.replace("true", "false"));
    assert!(tasks.rows().is_empty());
    see(
        &tasks,
        p,
        r#"{"type":"system","subtype":"task_updated","task_id":"bcv3d1hb5","patch":{"is_backgrounded":true}}"#,
    );
    assert!(tasks.get("bcv3d1hb5").expect("moved").running());
    // A subagent's own shell is the subagent's.
    see(
        &tasks,
        p,
        r#"{"type":"system","subtype":"task_started","task_id":"b1","owned_by_subagent":true}"#,
    );
    assert!(tasks.get("b1").is_none());
}

#[test]
fn a_process_that_ends_settles_its_own_tasks_and_no_others() {
    let (tasks, _, old) = table();
    see(&tasks, old, SHELL);
    let new = tasks.attach(Arc::new(Mutex::new(None)));
    see(&tasks, new, MONITOR);
    tasks.process_ended(old);
    assert_eq!(tasks.get("bcv3d1hb5").unwrap().state, PROCESS_ENDED);
    assert!(tasks.get("b5z90ds1h").unwrap().running());
}

#[test]
fn a_stop_names_one_task_and_a_refused_one_is_said() {
    let (tasks, heard, p) = table();
    let line: Value = serde_json::from_str(&stop_task_line(1, "bcv3d1hb5")).unwrap();
    assert_eq!(
        line["request"],
        json!({"subtype": "stop_task", "task_id": "bcv3d1hb5"})
    );
    see(&tasks, p, SHELL);
    assert!(tasks.stop("b404").is_err());
    assert!(
        tasks
            .stop("bcv3d1hb5")
            .unwrap_err()
            .contains("no more input")
    );
    let refused = json!({"type": "control_response", "response": {"subtype": "error",
        "request_id": line["request_id"], "error": "not supported"}});
    tasks.see(p, &refused);
    assert_eq!(
        heard.lock().unwrap().last().unwrap(),
        "refused bcv3d1hb5: not supported"
    );
    see(&tasks, p, STOPPED);
    assert!(tasks.stop("bcv3d1hb5").unwrap_err().contains("stopped"));
}

/// An ending is owed the model until a turn of the process that wrote it has heard it. A process that
/// ends with its task still running leaves news no conversation of Claude Code's holds.
#[test]
fn a_settled_task_is_owed_until_a_turn_of_its_process_has_heard_it() {
    let (tasks, _, p) = table();
    see(&tasks, p, SHELL);
    assert!(!tasks.has_untold());
    see(&tasks, p, STOPPED);
    assert_eq!(tasks.untold().len(), 1, "a notification is filed");
    // A turn opened on that process: Claude Code's own conversation has the notification.
    tasks.clear_untold(p);
    assert!(!tasks.has_untold());

    see(&tasks, p, MONITOR);
    tasks.process_ended(p);
    assert!(
        tasks.has_untold(),
        "the process died with the task still running"
    );
    // A new process resumes the transcript, which never held the notification: the ending stays.
    let next = tasks.attach(Arc::new(Mutex::new(None)));
    tasks.clear_untold(next);
    let owed = tasks.take_untold();
    assert_eq!(owed.len(), 1);
    assert_eq!(
        (owed[0].id.as_str(), owed[0].state.as_str()),
        ("b5z90ds1h", PROCESS_ENDED)
    );
    assert!(!tasks.has_untold(), "said once");
}

/// The notice a wake hands the model: the shape a native job's notice has, with the ending the task
/// had and never the output itself.
#[test]
fn the_notice_names_the_task_its_ending_and_where_its_output_is() {
    let (tasks, _, p) = table();
    for line in [CALLS, SHELL, STOPPED] {
        see(&tasks, p, line);
    }
    let one = settled_notice(&tasks.take_untold());
    assert!(
        one.starts_with("[job] a background command you started in Claude Code has ended:\n"),
        "{one}"
    );
    assert!(one.contains("`bcv3d1hb5` stopped after "), "{one}");
    assert!(one.contains("long nap: sleep 300"), "{one}");
    assert!(one.contains("/nonexistent/bcv3d1hb5.output"), "{one}");
    assert!(one.contains("BashOutput"), "{one}");

    // A subagent finished, and two of anything are counted rather than named one by one.
    see(&tasks, p, AGENT);
    see(
        &tasks,
        p,
        r#"{"type":"system","subtype":"task_notification","task_id":"a6f211fc1","status":"completed","summary":"tiny agent"}"#,
    );
    see(&tasks, p, SHELL);
    see(&tasks, p, STOPPED);
    let both = settled_notice(&tasks.take_untold());
    assert!(
        both.starts_with("[job] 2 background tasks you started in Claude Code have ended:\n"),
        "{both}"
    );
    assert!(both.contains("`a6f211fc1` completed"), "{both}");

    // The 2026-12-28 ending: the process went with the task, and nothing names an output file.
    see(&tasks, p, MONITOR);
    tasks.process_ended(p);
    let gone = settled_notice(&tasks.take_untold());
    assert!(
        gone.starts_with("[job] a monitor you started in Claude Code has ended:\n"),
        "{gone}"
    );
    assert!(gone.contains(PROCESS_ENDED), "{gone}");
    assert!(gone.contains("may still be running"), "{gone}");
    assert!(!gone.contains("BashOutput"), "no file to point at: {gone}");
}
