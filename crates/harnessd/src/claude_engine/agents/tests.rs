//! The stream is a real one (Claude Code 2.1.358), cut to the fields read here: a foreground
//! subagent that answers and a background one that is stopped.

use super::*;

const TWO: &str = include_str!("../fixtures/two-agents.jsonl");
const OLDER: &str = include_str!("../fixtures/think-ask-fail.jsonl");

fn play(lines: &str) -> (Agents, Vec<News>) {
    let mut agents = Agents::default();
    let mut news = Vec::new();
    for line in lines.lines() {
        news.extend(agents.see(1, &serde_json::from_str(line).expect("a stream-json line")));
    }
    (agents, news)
}

/// The states an agent went through, each said once.
fn states(news: &[News], description: &str) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for n in news {
        let (News::Agent(r) | News::AgentItem(r, _)) = n else {
            continue;
        };
        if r.description == description && seen.last() != Some(&r.state) {
            seen.push(r.state.clone());
        }
    }
    seen
}

#[test]
fn a_foreground_and_a_background_agent_are_rows_with_all_the_stream_says() {
    let (agents, news) = play(TWO);
    let [fg, bg] = agents.rows() else {
        panic!("two agents: {:?}", agents.rows());
    };
    assert_eq!(
        (fg.description.as_str(), fg.role.as_str(), fg.model.as_str()),
        ("fg writer", "general-purpose", "claude/haiku5.5")
    );
    assert!(fg.prompt.ends_with("touch fg.txt"), "{}", fg.prompt);
    assert_eq!(fg.tokens, 13_647);
    assert_eq!(fg.state, "done");
    assert!(
        fg.answer
            .as_deref()
            .is_some_and(|a| a.starts_with("I ran `touch fg.txt`")),
        "{:?}",
        fg.answer
    );
    assert_eq!(
        (bg.description.as_str(), bg.state.as_str(), &bg.answer),
        ("bg napper", "failed", &None)
    );
    assert!(bg.said.starts_with("stopped"), "{}", bg.said);
    assert_eq!(states(&news, "fg writer"), ["opening", "running", "done"]);
    // Its last lines arrive after it was stopped, and do not start it again.
    assert_eq!(states(&news, "bg napper"), ["opening", "running", "failed"]);
}

#[test]
fn an_agents_own_rows_are_told_under_its_call() {
    let (agents, news) = play(TWO);
    let of = |call: &str| -> Vec<&TranscriptItem> {
        news.iter()
            .filter_map(|n| match n {
                News::AgentItem(r, item) if r.call == call => Some(&**item),
                _ => None,
            })
            .collect()
    };
    let fg = of(&agents.rows()[0].call);
    assert!(matches!(fg[0], TranscriptItem::User { .. }), "{fg:?}");
    assert!(
        fg.iter()
            .any(|i| matches!(i, TranscriptItem::ToolResult { name, .. } if name == "Bash")),
        "{fg:?}"
    );
    assert!(!of(&agents.rows()[1].call).is_empty());
}

/// A Claude Code that says nothing of tasks: the call opens the agent and its result ends it.
#[test]
fn without_task_lines_the_call_and_its_result_are_the_agents_life() {
    let (agents, news) = play(OLDER);
    let [only] = agents.rows() else {
        panic!("one agent: {:?}", agents.rows());
    };
    assert_eq!(
        (only.call.as_str(), only.state.as_str()),
        ("toolu_sub", "done")
    );
    assert_eq!(only.answer.as_deref(), Some("one file, old.txt"));
    assert_eq!(states(&news, "look around"), ["opening", "running", "done"]);
}

#[test]
fn an_agent_ends_with_its_process_and_a_continued_one_keeps_its_row() {
    let mut agents = Agents::default();
    let start = |call: &str| {
        serde_json::json!({"type": "system", "subtype": "task_started", "task_id": "a1",
            "tool_use_id": call, "task_type": "local_agent", "is_backgrounded": true,
            "description": "long look"})
    };
    agents.see(1, &start("toolu_1"));
    assert!(agents.process_ended(2).is_empty(), "another process's end");
    assert_eq!(agents.process_ended(1).len(), 1);
    assert_eq!(agents.rows()[0].state, "failed");

    agents.see(2, &start("toolu_2"));
    let [row] = agents.rows() else {
        panic!("one agent: {:?}", agents.rows());
    };
    assert_eq!((row.call.as_str(), row.running()), ("toolu_1", true));
}
