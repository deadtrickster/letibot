//! The headless reviewer's own words: the schema it is asked for, the argv it is started with, and
//! what its stdout says. No process is started here - `claude_tests` runs the real `serve` against a
//! stub binary.

use super::*;

fn settings() -> Settings {
    Settings::new(PathBuf::from("/usr/local/bin/claude"))
}

/// The schema is the queue's own verdict, field for field: [`Decision::ALL`] and the three
/// evidence fields `review_verdict` takes. One spelling, so a Claude verdict and a letibot
/// reviewer's are written onto a row by the same code.
#[test]
fn the_schema_is_the_queues_own_verdict_and_nothing_else() {
    let s = schema();
    let words: Vec<&str> = s["properties"]["decision"]["enum"]
        .as_array()
        .expect("the decision's words")
        .iter()
        .map(|v| v.as_str().expect("a word"))
        .collect();
    let want: Vec<&str> = Decision::ALL.iter().map(|d| d.as_str()).collect();
    assert_eq!(words, want, "the enum is `Decision::ALL`, in its order");
    let mut required: Vec<&str> = s["required"]
        .as_array()
        .expect("required")
        .iter()
        .map(|v| v.as_str().expect("a field"))
        .collect();
    required.sort_unstable();
    assert_eq!(required, vec!["commands", "decision", "files", "reasons"]);
    assert_eq!(
        s["additionalProperties"], false,
        "a field the queue does not read must not be asked for"
    );
    for field in ["reasons", "files", "commands"] {
        assert_eq!(
            s["properties"][field]["type"], "array",
            "`{field}` is a list of strings"
        );
    }
}

/// The argv a run is started with: the prompt, the output format the queue can read, the schema, the
/// permission mode and the tools - the shape the headless docs give. `--allowedTools` takes every
/// argument until the next flag, so the tools come last.
#[test]
fn the_argv_names_the_prompt_the_schema_the_mode_and_the_tools() {
    let s = settings();
    let args = argv(&s, "review this", None, None);
    assert_eq!(args[0], "-p");
    assert_eq!(args[1], "review this");
    let at = |flag: &str| args.iter().position(|a| a == flag).map(|i| i + 1);
    assert_eq!(&args[at("--output-format").expect("a format")], "json");
    let schema_at = at("--json-schema").expect("the schema");
    let parsed: Value = serde_json::from_str(&args[schema_at]).expect("the schema is JSON");
    assert_eq!(
        parsed,
        schema(),
        "the whole verdict schema, as one argument"
    );
    assert_eq!(
        &args[at("--permission-mode").expect("a mode")],
        DEFAULT_PERMISSION_MODE
    );
    let tools_at = at("--allowedTools").expect("the tools");
    assert_eq!(&args[tools_at..], &DEFAULT_TOOLS[..]);
    assert!(
        !args.iter().any(|a| a == "--resume"),
        "a review nobody has run before resumes nothing: {args:?}"
    );
    // A project's own tools replace the default list rather than joining it.
    let mut own = s.clone();
    own.allowed_tools = vec!["Read".into(), "Bash(git diff:*)".into()];
    let args = argv(&own, "p", None, None);
    let tools_at = args.iter().position(|a| a == "--allowedTools").unwrap() + 1;
    assert_eq!(&args[tools_at..], &["Read", "Bash(git diff:*)"]);
}

/// A re-review continues the conversation the last run left: `--resume <id>` before the tool list,
/// because `--allowedTools` would otherwise swallow the id as another tool name.
#[test]
fn a_review_with_a_conversation_resumes_it() {
    let argv = argv(&settings(), "the next head", Some("cc-7"), Some("ignored"));
    let resume = argv.iter().position(|a| a == "--resume").expect("--resume");
    assert_eq!(argv[resume + 1], "cc-7");
    let tools = argv
        .iter()
        .position(|a| a == "--allowedTools")
        .expect("the tools");
    assert!(resume < tools, "the id is not a tool: {argv:?}");
    assert!(!argv.iter().any(|a| a == "--session-id"), "{argv:?}");
}

/// A run with nothing to resume is started under an id the queue chose, so the conversation of a
/// run its daemon loses can still be resumed.
#[test]
fn a_fresh_run_is_started_under_the_id_the_queue_keeps() {
    let id = fresh_session_id().expect("an id");
    assert_eq!(id.len(), 36, "{id}");
    assert_eq!(id.as_bytes()[14], b'4', "a v4 uuid: {id}");
    let argv = argv(&settings(), "p", None, Some(&id));
    let at = argv
        .iter()
        .position(|a| a == "--session-id")
        .expect("--session-id");
    assert_eq!(argv[at + 1], id);
    assert!(no_conversation(
        "No conversation found with session ID: 1234"
    ));
}

/// The docs' result object, read as the queue's verdict: the id a re-review resumes and the
/// decision with its evidence.
#[test]
fn a_verdict_in_structured_output_is_the_queues_verdict() {
    let out = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1200,
        "result":"I read the change.","session_id":"cc-1",
        "structured_output":{"decision":"reject","reasons":["the retry is unbounded"],
        "files":["crates/x.rs"],"commands":["git diff base...head"]}}"#;
    let answer = read_stdout(out).expect("a verdict");
    assert_eq!(answer.session_id.as_deref(), Some("cc-1"));
    assert_eq!(answer.verdict.decision, Decision::Reject);
    assert_eq!(answer.verdict.reasons, vec!["the retry is unbounded"]);
    assert_eq!(answer.verdict.looked_at.files, vec!["crates/x.rs"]);
    assert_eq!(
        answer.verdict.looked_at.commands,
        vec!["git diff base...head"]
    );
}

/// A result without `structured_output` is a FAILED review and never a pass. The two shapes that
/// matter are an explicit error and a plain prose answer; both are refused, and both keep the run's
/// own words so the operator can see what came instead.
#[test]
fn a_result_without_structured_output_is_an_error_never_a_pass() {
    for out in [
        r#"{"type":"result","is_error":true,"result":"invalid api key","session_id":"cc-2"}"#,
        r#"{"type":"result","is_error":false,"result":"Looks good to me!","session_id":"cc-3"}"#,
    ] {
        let why = read_stdout(out).expect_err("no verdict");
        assert!(why.contains("structured_output"), "{why}");
    }
    let errored = read_stdout(r#"{"is_error":true,"result":"invalid api key"}"#).unwrap_err();
    assert!(
        errored.contains("invalid api key"),
        "the run's own sentence is kept: {errored}"
    );
    // Not JSON at all is the same failure, said differently - and never a default.
    assert!(read_stdout("claude: command not found").is_err());
    assert!(read_stdout("").is_err());
}

/// A decision word outside the set is refused rather than read as the nearest one: a typo must not
/// land a branch, and `accept` is the word that would cost the most.
#[test]
fn a_decision_outside_the_set_is_refused_by_name() {
    let out = r#"{"structured_output":{"decision":"looks fine","reasons":[]}}"#;
    let why = read_stdout(out).expect_err("a word outside the set");
    assert!(why.contains("looks fine"), "{why}");
    for word in Decision::ALL.iter().map(|d| d.as_str()) {
        assert!(why.contains(word), "the sentence names `{word}`: {why}");
    }
    let none = r#"{"structured_output":{"reasons":["x"]}}"#;
    assert!(read_stdout(none).unwrap_err().contains("`decision`"));
}

/// The headless door is asked the same question the native reviewer is (R557): an answer on every
/// test the change deletes, renames or rewrites. The field is in the schema, carries the two words,
/// and each item must name the test it answers - while staying OPTIONAL, so a change with nothing
/// flagged is not asked to invent an answer.
#[test]
fn the_schema_asks_for_an_answer_on_each_changed_test() {
    let s = schema();
    let items = &s["properties"]["test_changes"]["items"];
    let words: Vec<&str> = items["properties"]["verdict"]["enum"]
        .as_array()
        .expect("an enum of the answers")
        .iter()
        .map(|v| v.as_str().expect("a word"))
        .collect();
    assert_eq!(
        words,
        letibot_tools::gatekeeper::TestAnswer::ALL
            .iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        items["required"].as_array().expect("required").len(),
        2,
        "an answer names its test and says which: {items}"
    );
    assert_eq!(items["additionalProperties"], false, "{items}");
    let top: Vec<&str> = s["required"]
        .as_array()
        .expect("the required fields")
        .iter()
        .map(|v| v.as_str().expect("a field name"))
        .collect();
    assert!(
        !top.contains(&"test_changes"),
        "a change that flags nothing answers nothing: {top:?}"
    );
}

/// The answers come back with the verdict, keyed on the id the reviewer was handed. A run that says
/// nothing about them has answered nothing, which is read as an empty list and NOT as `keep_change`.
#[test]
fn the_per_test_answers_come_back_with_the_verdict() {
    let out = r#"{"structured_output":{"decision":"accept","reasons":["done"],"files":[],
        "commands":["git diff base...head"],
        "test_changes":[{"test":"crates/x.rs#a_deleted_one","verdict":"keep_change",
        "why":"the behaviour is gone by design"},
        {"test":"crates/y.sh#the case name","verdict":"restore","why":"person-facing"}]}}"#;
    let answer = read_stdout(out).expect("a verdict");
    let said = &answer.verdict.test_verdicts;
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(said[0].test, "crates/x.rs#a_deleted_one");
    assert_eq!(
        said[0].answer,
        letibot_tools::gatekeeper::TestAnswer::KeepChange
    );
    assert_eq!(
        said[1].answer,
        letibot_tools::gatekeeper::TestAnswer::Restore
    );
    assert_eq!(said[1].why, "person-facing");

    // The same run with no `test_changes` at all: nothing answered, nothing invented.
    let plain = read_stdout(
        r#"{"structured_output":{"decision":"accept","reasons":[],"files":[],"commands":[]}}"#,
    )
    .expect("a verdict");
    assert!(plain.verdict.test_verdicts.is_empty());
}

/// A word outside the two answers is refused for the whole run rather than read as `keep_change`:
/// that is the answer that lets a test's removal through, so a typo must cost an attempt, not a
/// landing. The refusal names the test it was about and the words it may say.
#[test]
fn an_answer_word_outside_the_set_refuses_the_run() {
    let out = r#"{"structured_output":{"decision":"accept","reasons":[],"files":[],"commands":[],
        "test_changes":[{"test":"crates/x.rs#a_deleted_one","verdict":"maybe"}]}}"#;
    let why = read_stdout(out).expect_err("a word outside the set");
    assert!(why.contains("crates/x.rs#a_deleted_one"), "{why}");
    assert!(why.contains("maybe"), "{why}");
    for word in letibot_tools::gatekeeper::TestAnswer::ALL
        .iter()
        .map(|a| a.as_str())
    {
        assert!(why.contains(word), "the sentence names `{word}`: {why}");
    }
    // An item that names no test cannot be matched to a flag, and is refused the same way.
    let nameless = r#"{"structured_output":{"decision":"accept","reasons":[],"files":[],
        "commands":[],"test_changes":[{"verdict":"keep_change"}]}}"#;
    assert!(read_stdout(nameless).unwrap_err().contains("`test`"));
}

/// `--output-format json` prints one object, but a run started by hand or on a stream leaves the
/// result among other lines: the newest object that carries the answer is the one read.
#[test]
fn the_answer_is_read_out_of_a_stream_and_not_only_a_single_object() {
    let out = "starting up\n{\"type\":\"system\",\"session_id\":\"cc-9\"}\n\
               {\"type\":\"result\",\"session_id\":\"cc-9\",\
               \"structured_output\":{\"decision\":\"accept\",\"reasons\":[\"done\"],\
               \"files\":[],\"commands\":[\"git log\"]}}\n";
    let answer = read_stdout(out).expect("the last object");
    assert_eq!(answer.verdict.decision, Decision::Accept);
    assert_eq!(answer.session_id.as_deref(), Some("cc-9"));
}
