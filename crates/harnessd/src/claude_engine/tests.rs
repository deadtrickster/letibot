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
    let Out::Approval(a) = asks[0] else {
        unreachable!()
    };
    assert_eq!(
        (
            a.request_id.as_str(),
            a.tool.as_str(),
            a.tool_use_id.as_str()
        ),
        ("req-7", "Bash", "toolu_rm")
    );
    assert_eq!(a.input["command"], "rm old.txt");
    assert_eq!(a.suggestions[0]["destination"], "session");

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
    assert_eq!(u["message"]["content"][0]["text"], "hi \"there\"");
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
    let launch = Launch {
        claude_id: a.clone(),
        resume: false,
        mode: "auto".into(),
        model: Some("opus".into()),
        effort: Some("xhigh".into()),
        deny: DENY.iter().map(|s| s.to_string()).collect(),
        extra: vec!["--x".into()],
        rm_guard: Some("/bin/harnessd --claude-rm-guard".into()),
        session: "s-1796771920593962810".into(),
        room_name: None,
    };
    let argv = launch.args();
    let pair = |k: &str, v: &str| argv.windows(2).any(|w| w[0] == k && w[1] == v);
    assert!(pair("--session-id", &a));
    assert!(pair("--permission-prompt-tool", "stdio"));
    assert!(pair("--permission-mode", "auto"));
    assert!(pair("--model", "opus"));
    assert!(pair("--effort", "xhigh"));
    assert!(pair("--disallowedTools", "Bash(git push --force:*)"));
    assert!(argv.contains(&"Bash(* | sh)".to_string()));
    assert_eq!(argv.last().unwrap(), "--x");
    let settings: Value = argv
        .windows(2)
        .find(|w| w[0] == "--settings")
        .map(|w| serde_json::from_str(&w[1]).unwrap())
        .unwrap();
    assert_eq!(
        settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "/bin/harnessd --claude-rm-guard"
    );
    let resumed = Launch {
        resume: true,
        ..launch
    };
    assert!(
        resumed
            .args()
            .windows(2)
            .any(|w| w[0] == "--resume" && w[1] == a)
    );
}

/// `/models claude`, a model, and a terminal session handed over by its own id.
#[test]
fn a_choice_names_the_model_and_the_session_it_resumes() {
    assert_eq!(Choice::parse("claude"), Some(Choice::default()));
    let c = Choice::parse("claude/opus#053AD213-08E0-49AE-9DBA-CC3FE46A282F").unwrap();
    assert_eq!(c.model.as_deref(), Some("opus"));
    assert_eq!(
        c.session.as_deref(),
        Some("053ad213-08e0-49ae-9dba-cc3fe46a282f")
    );
    assert_eq!(Choice::parse(&c.name()), Some(c));
    assert_eq!(Choice::parse("deepseek/flash"), None);
    assert_eq!(Choice::parse("claude#../etc"), None);
    assert_eq!(Choice::parse("claudette"), None);
}

fn ask(tool: &str, input: Value) -> Ask {
    Ask {
        request_id: "req-7".into(),
        tool: tool.into(),
        input,
        tool_use_id: "toolu_1".into(),
        description: "Remove old.txt".into(),
        suggestions: json!([{"type": "addRules", "behavior": "allow", "destination": "session",
                              "rules": [{"toolName": "Bash", "ruleContent": "rm old.txt"}]}]),
        answered: Vec::new(),
    }
}

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("letibot-ce-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn response(line: &str) -> Value {
    let v: Value = serde_json::from_str(line).unwrap();
    assert_eq!(v["type"], "control_response");
    assert_eq!(v["response"]["request_id"], "req-7");
    v["response"]["response"].clone()
}

/// A permission ask is a card with the ladder and a deadline that denies; each rung answers
/// Claude Code in its own words, and "allow for this session" carries its rule back.
#[test]
fn a_permission_ask_is_a_card_and_each_rung_answers_it() {
    let a = ask("Bash", json!({"command": "rm old.txt"}));
    let SessionEvent::DecisionRequested {
        req_id,
        kind,
        target,
        options,
        deadline,
        on_timeout,
        ..
    } = a.card(1000)
    else {
        panic!("a card")
    };
    assert_eq!(req_id, "cc-req-7");
    assert_eq!(kind, "permission");
    assert_eq!(target, "rm old.txt");
    assert_eq!(options.len(), 3);
    assert_eq!(deadline, Some(1000 + ASK_PATIENCE.as_millis() as u64));
    assert_eq!(on_timeout, OnTimeout::Deny);

    let rung = |id: &str| {
        response(&a.answer_line(&Reply::Permission {
            option_id: id.into(),
            pattern: None,
            note: None,
            bounded: false,
        }))
    };
    let once = rung("allow_once");
    assert_eq!(once["behavior"], "allow");
    assert_eq!(once["updatedInput"]["command"], "rm old.txt");
    assert!(once.get("updatedPermissions").is_none());
    let session = rung("allow_session");
    assert_eq!(session["updatedPermissions"][0]["destination"], "session");
    assert_eq!(rung("reject_once")["behavior"], "deny");
    assert_eq!(response(&a.timed_out_line())["behavior"], "deny");
}

/// `AskUserQuestion` waits for the person, and the chosen label comes back as its answer.
#[test]
fn a_question_waits_and_its_answer_fills_the_input() {
    let q = ask(
        "AskUserQuestion",
        json!({"questions": [{"question": "Which db?", "header": "db", "multiSelect": false,
                              "options": [{"label": "sqlite"}, {"label": "postgres"}]}]}),
    );
    let SessionEvent::DecisionRequested {
        kind,
        summary,
        choices,
        deadline,
        ..
    } = q.card(0)
    else {
        panic!("a card")
    };
    assert_eq!(kind, "question");
    assert_eq!(summary, "Which db?");
    assert_eq!(choices, vec!["sqlite".to_string(), "postgres".to_string()]);
    assert_eq!(deadline, None);
    let picked = response(&q.answer_line(&Reply::Question(
        letibot_sessionlog::question::QuestionAnswer {
            option: Some(1),
            ..Default::default()
        },
    )));
    assert_eq!(picked["behavior"], "allow");
    assert_eq!(picked["updatedInput"]["answers"]["Which db?"], "postgres");
    let abstained = response(&q.answer_line(&Reply::Question(
        letibot_sessionlog::question::QuestionAnswer {
            abstain: true,
            ..Default::default()
        },
    )));
    assert_eq!(abstained["behavior"], "deny");
}

/// In a set, a question left unanswered is said as such beside the others' answers, words that are
/// not the offered labels go as typed, and a set with no answer at all is a refusal.
#[test]
fn a_question_set_keeps_what_was_and_was_not_answered() {
    use letibot_sessionlog::question::QuestionAnswer;
    let set = || {
        ask(
            "AskUserQuestion",
            json!({"questions": [
                {"question": "Which db?", "options": [{"label": "sqlite"}, {"label": "postgres"}]},
                {"question": "Which checks?", "multiSelect": true,
                 "options": [{"label": "fmt"}, {"label": "lint"}]}]}),
        )
    };
    let no = || Reply::Question(QuestionAnswer::abstaining());
    let mut a = set();
    assert_eq!(a.req_id(), "cc-req-7");
    assert!(a.next_question(&no()));
    assert_eq!(a.req_id(), "cc-req-7-q2");
    let own = Reply::Question(QuestionAnswer::free("fmt, and the docs"));
    assert!(!a.next_question(&own), "the last answer settles the ask");
    let said = response(&a.answer_line(&own));
    assert_eq!(
        said["updatedInput"]["answers"],
        json!({"Which db?": NOT_ANSWERED, "Which checks?": "fmt, and the docs"})
    );
    let mut none = set();
    assert!(none.next_question(&no()));
    assert_eq!(response(&none.answer_line(&no()))["behavior"], "deny");
}

/// The three editing tools preview against the file on disk; a new file is one, a path outside the
/// folder keeps its full name, and any other tool draws nothing.
#[test]
fn an_editing_ask_previews_its_change() {
    let own = scratch("edits");
    std::fs::write(own.join("a.txt"), "one\ntwo\n").unwrap();
    let at = own.join("a.txt").display().to_string();
    let one = |tool: &str, input: Value| {
        let edits = ask(tool, input).edits(&own);
        assert_eq!(edits.len(), 1, "{tool}");
        edits.into_iter().next().unwrap()
    };
    let multi = one(
        "MultiEdit",
        json!({"file_path": at, "edits": [
            {"old_string": "one", "new_string": "1"},
            {"old_string": "two", "new_string": "2"}]}),
    );
    assert_eq!(
        (multi.before.as_str(), multi.after.as_str()),
        ("one\ntwo", "1\n2")
    );
    assert_eq!(multi.path, "a.txt");
    let whole = one("Write", json!({"file_path": at, "content": "new\n"}));
    assert_eq!(
        (whole.before.as_str(), whole.after.as_str()),
        ("one\ntwo", "new")
    );
    let made = own.join("sub/b.txt").display().to_string();
    for made in [
        one("Write", json!({"file_path": made, "content": "hi\n"})),
        one(
            "Edit",
            json!({"file_path": made, "old_string": "", "new_string": "hi\n"}),
        ),
    ] {
        assert!(made.created && made.after == "hi", "{made:?}");
    }
    let outside = own.with_extension("elsewhere").display().to_string();
    let named = one("Write", json!({"file_path": outside, "content": "x"}));
    assert_eq!(named.path, outside);
    assert!(ask("Bash", json!({"command": "ls"})).edits(&own).is_empty());
    let dir = json!({"file_path": own.display().to_string(), "content": "x"});
    assert!(ask("Write", dir).edits(&own).is_empty());
    std::fs::remove_dir_all(&own).unwrap();
}

/// Background work opens and settles by task id; a subagent's own shell is not the session's.
#[test]
fn background_tasks_open_and_settle() {
    let mut m = Mapper::new("x");
    let started =
        r#"{"type":"system","subtype":"task_started","task_id":"a1","is_backgrounded":true}"#;
    let inner =
        r#"{"type":"system","subtype":"task_started","task_id":"b1","owned_by_subagent":true}"#;
    let done =
        r#"{"type":"system","subtype":"task_notification","task_id":"a1","status":"completed"}"#;
    assert_eq!(
        m.line(started),
        vec![Out::Task {
            id: "a1".into(),
            open: true
        }]
    );
    assert!(m.line(inner).is_empty());
    let foreground =
        r#"{"type":"system","subtype":"task_started","task_id":"f1","is_backgrounded":false}"#;
    assert!(m.line(foreground).is_empty());
    assert_eq!(
        m.line(done),
        vec![Out::Task {
            id: "a1".into(),
            open: false
        }]
    );
    let agent_start = r#"{"type":"system","subtype":"task_started","task_id":"a2","task_type":"local_agent","tool_use_id":"toolu_9","is_backgrounded":true}"#;
    assert_eq!(
        m.line(agent_start),
        vec![Out::Task {
            id: "a2".into(),
            open: true
        }]
    );
    let agent = r#"{"type":"system","subtype":"task_notification","task_id":"a2","status":"completed","summary":"probe agent"}"#;
    assert_eq!(
        m.line(agent),
        vec![
            Out::Task {
                id: "a2".into(),
                open: false
            },
            Out::AgentDone {
                call: "toolu_9".into(),
                summary: "probe agent".into()
            }
        ]
    );
    let opened =
        r#"{"type":"stream_event","event":{"type":"message_start"},"parent_tool_use_id":null}"#;
    assert_eq!(m.line(opened), vec![Out::TurnOpened]);
}

/// The reaper never closes a turn, spares open background work until the silence cap, and
/// closes a quiet idle process.
#[test]
fn the_reaper_spares_turns_and_live_background_work() {
    let min = Duration::from_secs(60);
    assert_eq!(reap_verdict(true, 0, 60 * min), None);
    assert_eq!(reap_verdict(false, 0, 9 * min), None);
    assert_eq!(reap_verdict(false, 0, 10 * min), Some(Reap::Idle));
    assert_eq!(reap_verdict(false, 2, 20 * min), None);
    assert_eq!(reap_verdict(false, 2, 30 * min), Some(Reap::Silent));
}

/// The rm guard: inside the working folder passes; outside it, a home path, a climb out with
/// `..`, the folder itself and a path made at runtime are refused.
#[test]
fn the_rm_guard_keeps_removal_inside_the_working_folder() {
    let cwd = Path::new("/work/project");
    let home = Path::new("/home/alex");
    assert_eq!(rm_outside("rm -rf build target/debug", cwd, home), None);
    assert_eq!(rm_outside("cargo test && rm -f ./out.txt", cwd, home), None);
    assert_eq!(rm_outside("echo rm /etc/passwd", cwd, home), None);
    assert!(rm_outside("rm -rf /tmp/other", cwd, home).is_some());
    assert!(rm_outside("rm -rf ../sibling", cwd, home).is_some());
    assert!(rm_outside("ls; sudo rm -r ~/notes", cwd, home).is_some());
    assert!(rm_outside("rm -rf .", cwd, home).is_some());
    assert!(rm_outside("rm -rf \"$TARGET\"", cwd, home).is_some());
    assert!(rm_outside("FOO=1 /bin/rm /work/other/x", cwd, home).is_some());
}

/// The stream names its model and its real context window, from `init` and again from a `result`'s
/// `modelUsage`; the 1M Opus fixture reports 1,000,000 and the table answers when the CLI is older.
#[test]
fn the_stream_names_its_model_and_context_window() {
    let out = run(READ_BASH);
    let models: Vec<(&str, u64)> = out
        .iter()
        .filter_map(|o| match o {
            Out::Model { model, window } => Some((model.as_str(), *window)),
            _ => None,
        })
        .collect();
    assert_eq!(
        models,
        vec![
            ("claude-opus-5-6", 1_000_000),
            ("claude-opus-5-6", 1_000_000)
        ]
    );
    assert_eq!(model_window("claude-opus-5-6"), 1_000_000);
    assert_eq!(model_window("claude-sonnet-4-5[1m]"), 1_000_000);
    assert_eq!(model_window("claude-sonnet-4-5"), 200_000);
}

/// A resumed or forked transcript starts from history: its first cumulative total is the baseline,
/// so this daemon's delta is zero, and a fresh session counts its first total in full.
#[test]
fn spend_deltas_a_cumulative_total_from_its_first_baseline() {
    let mut resumed = Spend::new(true);
    assert_eq!(resumed.baseline(), None);
    assert_eq!(resumed.observe(12.34), (0, 12_340_000));
    assert_eq!(resumed.baseline(), Some(12.34));
    assert_eq!(resumed.observe(12.50), (160_000, 12_500_000));

    let mut fresh = Spend::new(false);
    assert_eq!(fresh.observe(0.25), (250_000, 250_000));
    assert_eq!(fresh.observe(0.30), (50_000, 300_000));
}

#[test]
fn a_tight_narrowed_or_placed_seat_never_reaches_claude_code() {
    let at = |depth, narrowed, here, point| {
        seat_refusal(Seat {
            depth,
            narrowed,
            here,
            point,
        })
    };
    let grandchild = at(2, false, true, "allow-all").expect("a child's child is tight");
    assert!(grandchild.contains("tight seat"), "{grandchild}");
    let narrowed = at(1, true, true, "allow-all").expect("narrowed access");
    assert!(narrowed.contains("narrowed"), "{narrowed}");
    let vm = at(0, false, false, "allow-all").expect("a VM's tools are not this box's");
    assert!(vm.contains("VM"), "{vm}");
    let asks = at(1, false, true, "writes allowed").expect("a person answers there");
    assert!(asks.contains("`writes allowed`"), "{asks}");
    // A root's own point is the operator's choice, and the engine's first slice took it as is.
    for point in [
        "automode",
        "automode-edits",
        "allow-all (this box, consented)",
    ] {
        let said = at(1, false, true, point);
        assert!(
            said.as_deref()
                .is_none_or(|w| w.contains("no `claude` on PATH")),
            "{point}: {said:?}"
        );
    }
    let root = at(0, false, true, "always-ask");
    assert!(
        root.as_deref()
            .is_none_or(|w| w.contains("no `claude` on PATH")),
        "{root:?}"
    );
}

/// Each approval point runs Claude Code at the mode that asks the same things; bypass only where a
/// VM is the boundary.
#[test]
fn a_letibot_point_maps_onto_a_claude_permission_mode() {
    use letibot_tools::mode::Mode;
    for (mode, want) in [
        (Mode::READ_ONLY, "plan"),
        (Mode::ALWAYS_ASK, "default"),
        (Mode::WRITES_ALLOWED, "acceptEdits"),
        (Mode::AUTO, "auto"),
        (Mode::AUTO_EDITS, "auto"),
        (Mode::ALLOW_ALL, "bypassPermissions"),
        (Mode::ALLOW_ALL_HERE, "auto"),
    ] {
        assert_eq!(permission_mode(&mode), want, "{}", mode.name);
    }
    let line: Value = serde_json::from_str(&set_mode_line("m1", "plan")).unwrap();
    assert_eq!(line["request"]["subtype"], json!("set_permission_mode"));
    assert_eq!(line["request"]["mode"], json!("plan"));
}

/// Two answers under one idle: what a turn that ran on into queued words ends with.
#[test]
fn queued_words_are_two_results_and_one_idle() {
    let out = run(include_str!("fixtures/queued-words.jsonl"));
    let ends: Vec<&Out> = out
        .iter()
        .filter(|o| matches!(o, Out::State { .. } | Out::Finished(_)))
        .collect();
    let [
        Out::State { idle: false },
        Out::Finished(first),
        Out::Finished(second),
        Out::State { idle: true },
    ] = ends[..]
    else {
        panic!("{ends:?}");
    };
    let both = first.clone().then(second.clone());
    assert_eq!(both.text, "SECOND");
    assert_eq!(both.output_tokens, 541);
    assert_eq!(both.cache_read, 2 * 21426);
    assert_eq!(both.cost_usd, second.cost_usd, "a running total, not a sum");
}
