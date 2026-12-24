use super::*;
use letibot_transcript::ToolOutcome;

const READ_BASH: &str = include_str!("fixtures/read-bash-answer.jsonl");
const THINK_ASK: &str = include_str!("fixtures/think-ask-fail.jsonl");

fn run(fixture: &str) -> Vec<Out> {
    let mut m = Mapper::new("0f0f0f0f-1111-2222-3333-444444444444");
    fixture.lines().flat_map(|l| m.line(l)).collect()
}

fn rows(out: &[Out]) -> Vec<&TranscriptItem> {
    out.iter()
        .filter_map(|o| match o {
            Out::Row(i) => Some(i),
            _ => None,
        })
        .collect()
}

/// A recorded turn: two calls and their results become rows paired by id, the answer is the
/// last row, the deltas stream on their own channels, and the result line closes the turn.
#[test]
fn a_recorded_turn_maps_to_calls_results_and_an_answer() {
    let out = run(READ_BASH);
    let rows = rows(&out);
    let shape: Vec<String> = rows
        .iter()
        .map(|i| match i {
            TranscriptItem::Assistant { tool_calls, .. } if !tool_calls.is_empty() => {
                format!("call:{}", tool_calls[0].name)
            }
            TranscriptItem::Assistant { text, .. } => format!("answer:{text}"),
            TranscriptItem::ToolResult { name, payload, .. } => format!("result:{name}:{payload}"),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            "call:Read".to_string(),
            "result:Read:1\thello\n2\t".to_string(),
            "call:Bash".to_string(),
            "result:Bash:hi".to_string(),
            "answer:`notes.txt` contains just \"hello\", and `echo hi` printed \"hi\".".to_string(),
        ]
    );
    let TranscriptItem::Assistant { tool_calls, .. } = rows[2] else {
        panic!("a call row")
    };
    let args: Value = serde_json::from_str(&tool_calls[0].arguments).unwrap();
    assert_eq!(args["command"], "echo hi");

    let text: String = out
        .iter()
        .filter_map(|o| match o {
            Out::Delta(DeltaTarget::Text, t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        text,
        "`notes.txt` contains just \"hello\", and `echo hi` printed \"hi\"."
    );
    assert!(
        out.iter()
            .any(|o| matches!(o, Out::Delta(DeltaTarget::ToolCall, _)))
    );
    let Some(Out::Finished(f)) = out.last() else {
        panic!("the result line ends the turn")
    };
    assert_eq!(f.subtype, "success");
    assert!(!f.is_error);
    assert_eq!(f.output_tokens, 177);
    assert_eq!(f.cache_read, 45619);
    assert!(f.cost_usd.unwrap() > 0.0);
}

/// Thinking is a reasoning row, an ask is an approval for the card, a refused call is a failed
/// result, and a subagent's own rows land under its `Agent` call instead of the main turn.
#[test]
fn thinking_asks_failures_and_subagents_map_apart() {
    let out = run(THINK_ASK);
    let main = rows(&out);
    assert!(
        matches!(main[0], TranscriptItem::Reasoning { text, .. } if text == "the user wants the file removed")
    );
    let thought: String = out
        .iter()
        .filter_map(|o| match o {
            Out::Delta(DeltaTarget::Reasoning, t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thought, "the user wants the file removed");

    let asks: Vec<&Out> = out
        .iter()
        .filter(|o| matches!(o, Out::Approval { .. }))
        .collect();
    assert_eq!(asks.len(), 1);
    let Out::Approval {
        request_id,
        tool,
        input,
        tool_use_id,
    } = asks[0]
    else {
        unreachable!()
    };
    assert_eq!(
        (request_id.as_str(), tool.as_str(), tool_use_id.as_str()),
        ("req-7", "Bash", "toolu_rm")
    );
    assert_eq!(input["command"], "rm old.txt");

    let failed = main.iter().find_map(|i| match i {
        TranscriptItem::ToolResult {
            call_id, outcome, ..
        } if call_id == "toolu_rm" => Some(outcome),
        _ => None,
    });
    assert!(matches!(failed, Some(ToolOutcome::Failed { .. })));

    let children: Vec<(&str, &TranscriptItem)> = out
        .iter()
        .filter_map(|o| match o {
            Out::Child { parent, item } => Some((parent.as_str(), item)),
            _ => None,
        })
        .collect();
    assert_eq!(children.len(), 2);
    assert!(children.iter().all(|(p, _)| *p == "toolu_sub"));
    assert!(matches!(children[1].1, TranscriptItem::ToolResult { name, .. } if name == "Bash"));
    // The Agent call's own result is the parent's row.
    assert!(main.iter().any(
        |i| matches!(i, TranscriptItem::ToolResult { name, payload, .. } if name == "Agent" && payload == "one file, old.txt")
    ));
    assert!(matches!(
        main.last(),
        Some(TranscriptItem::Assistant { text, .. }) if text == "I was not allowed to remove it."
    ));
}

#[test]
fn the_lines_written_to_claude_are_what_it_reads() {
    let u: Value = serde_json::from_str(&user_line("hi \"there\"")).unwrap();
    assert_eq!(u["message"]["content"], "hi \"there\"");
    let i: Value = serde_json::from_str(&interrupt_line("x1")).unwrap();
    assert_eq!(i["request"]["subtype"], "interrupt");
    let input = json!({"command": "ls"});
    let a: Value = serde_json::from_str(&approval_line("r1", true, &input, "")).unwrap();
    assert_eq!(a["response"]["response"]["updatedInput"], input);
    let d: Value = serde_json::from_str(&approval_line("r1", false, &input, "no")).unwrap();
    assert_eq!(d["response"]["response"]["behavior"], "deny");
    assert_eq!(d["response"]["request_id"], "r1");
}

#[test]
fn a_session_id_maps_to_one_stable_claude_id() {
    let u = "0F0F0F0F-1111-2222-3333-444444444444";
    assert_eq!(claude_id(u), u.to_ascii_lowercase());
    let a = claude_id("s-1796771920593962810");
    assert_eq!(a, claude_id("s-1796771920593962810"));
    assert_ne!(a, claude_id("s-1796771920593962811"));
    assert_eq!(a.len(), 36);
    assert_eq!(&a[14..15], "5");
    let argv = args(&a, false, "auto");
    assert!(argv.windows(2).any(|w| w[0] == "--session-id" && w[1] == a));
    assert!(
        argv.windows(2)
            .any(|w| w[0] == "--permission-prompt-tool" && w[1] == "stdio")
    );
    assert!(args(&a, true, "auto").contains(&"--resume".to_string()));
}
