//! The two doors onto one set of waits: a `needs` entry on a row, and a `wait_on` key. These tests
//! derive both vocabularies from what the model is TOLD and what the door TAKES and hold them to
//! each other: a kind added to one and not the other fails here.

use super::*;

const PACKAGE: &str = "collect the package — its turn end is the wait";
const ROW: &str = "wait for the package";

/// A tool with every resolver a wait can need - children, a room to ask in, another board, a
/// running job - so an accepted wait is measured as accepted rather than as "refused for want of a
/// fixture". The board it writes to holds the two rows a `row` wait names.
fn seated() -> (TodoWriteTool, Arc<TodoBoard>) {
    let board = Arc::new(TodoBoard::new(vec![
        item(ROW, TodoStatus::Pending),
        item("another row", TodoStatus::Pending),
    ]));
    let children = Arc::new(FakeChildren {
        board: Arc::new(TodoBoard::new(Vec::new())),
    });
    let room = Arc::new(FakeRoom {
        asked: Default::default(),
        seen: Default::default(),
        board: None,
    });
    let tool = TodoWriteTool::with_children(board.clone(), children)
        .with_asks(room)
        .with_boards(Arc::new(FakeBoards));
    (tool, board)
}

fn running() -> Vec<crate::exec::JobView> {
    vec![running_job("j7")]
}

fn ok(inv: &Invocation) -> bool {
    inv.outcome == ToolOutcome::Ok
}

fn said(inv: &Invocation) -> String {
    format!("{:?} {}", inv.outcome, inv.payload)
}

/// Whether `content`'s row carries any edge at all - the wait a probe wrote landed somewhere.
fn landed(board: &Arc<TodoBoard>, content: &str) -> bool {
    board
        .snapshot()
        .iter()
        .any(|row| row.content == content && !row.needs.is_empty())
}

/// One `needs` entry of each kind, written the way the schema's own description says. A kind with
/// no line here fails the test that calls it, and a kind in the list this table has not got is a
/// kind nobody taught the door.
fn need_as_written(kind: &str) -> Value {
    match kind {
        "row" => json!({"kind": "row", "content": "another row"}),
        "child" => json!({"kind": "child", "id": "s-1-sub-2"}),
        "job" => json!({"kind": "job", "handle": "j7"}),
        "monitor" => json!({"kind": "monitor", "name": "soak-reminder"}),
        "operator" => {
            json!({"kind": "operator", "question": "go?", "options": ["go", "hold"]})
        }
        "external" => json!({"kind": "external", "what": "a review on a forge"}),
        "pid" => json!({"kind": "pid", "pid": std::process::id()}),
        "todo" => json!({"kind": "todo", "seat": "cc@etcd-a36", "content": PACKAGE}),
        "queue" => json!({"kind": "queue", "id": "m-rv-1"}),
        other => panic!("no `needs` entry is written for the kind `{other}`"),
    }
}

/// The same wait through the OTHER door, by the key that must exist for it. `ask` is here and not
/// above: a question to another session is a side effect, and only `wait_on` may make one.
fn wait_as_written(key: &str) -> Value {
    match key {
        "row" => json!({"row": "another row"}),
        "child" => json!({"child": "s-1-sub-2"}),
        "job" => json!({"job": "j7"}),
        "monitor" => json!({"monitor": "soak-reminder"}),
        "operator" => json!({"operator": {"question": "go?", "options": ["go", "hold"]}}),
        "external" => json!({"external": "a review on a forge"}),
        "pid" => json!({"pid": std::process::id()}),
        "todo" => json!({"todo": {"seat": "cc@etcd-a36", "content": PACKAGE}}),
        "queue" => json!({"queue": "m-rv-1"}),
        "ask" => json!({"ask": {"session": "lab2x1/s-seren", "question": "is it green?"}}),
        other => panic!("no `wait_on` entry is written for the key `{other}`"),
    }
}

/// The kinds the SCHEMA tells a model a `needs` entry may carry, sorted.
fn needs_kinds(s: &ToolSchema) -> Vec<String> {
    let items = &s.parameters["properties"]["todos"]["items"]["properties"]["needs"]["items"];
    let mut out: Vec<String> = items["anyOf"]
        .as_array()
        .expect("`needs` is a string or a tagged object")
        .iter()
        .find_map(|a| a["properties"]["kind"]["enum"].as_array())
        .expect("the tagged form names its kinds")
        .iter()
        .map(|k| k.as_str().expect("a kind is a word").to_string())
        .collect();
    out.sort();
    out
}

/// The keys the schema tells a model one `wait_on` entry may carry, sorted - the argument's own
/// list and the one an entry carries, which must be the same vocabulary.
fn wait_on_keys(at: &Value) -> Vec<String> {
    let mut out: Vec<String> = at["items"]["properties"]
        .as_object()
        .expect("a `wait_on` entry has properties")
        .keys()
        .cloned()
        .collect();
    out.sort();
    out
}

/// Whether a sentence a model reads names `key` as a word of the vocabulary: the schema's own
/// descriptions spell one with backticks, the refusals quote them with double quotes.
fn names(sentence: &str, key: &str) -> bool {
    sentence.contains(&format!("`{key}`")) || sentence.contains(&format!("\"{key}\""))
}

/// What a `needs` entry may carry is what a `wait_on` entry may name, minus the two keys that are
/// not waits (`content`, `detach`) and plus `ask`, which only `wait_on` may write.
#[test]
fn every_needs_kind_has_a_wait_on_key() {
    let s = TodoWriteTool::new(Arc::new(TodoBoard::new(Vec::new()))).schema();
    let mut kinds = needs_kinds(&s);
    let top = wait_on_keys(&s.parameters["properties"]["wait_on"]);
    let inner =
        wait_on_keys(&s.parameters["properties"]["todos"]["items"]["properties"]["wait_on"]);
    assert_eq!(top, inner, "an entry's `wait_on` takes the argument's keys");

    let mut waited: Vec<String> = top
        .iter()
        .filter(|k| !matches!(k.as_str(), "content" | "detach"))
        .cloned()
        .collect();
    assert!(
        waited.iter().any(|k| k == "ask"),
        "the one door that may ask: {waited:?}"
    );
    waited.retain(|k| k != "ask");
    kinds.sort();
    assert_eq!(
        waited, kinds,
        "the waits a row may name and the keys `wait_on` takes are one set"
    );

    // And the door that answers has to take every one of them, not merely list it: an arm missing
    // from `parse_waits` is a key the schema offers and the call refuses.
    for kind in &kinds {
        let (tool, board) = seated();
        let r = tool.write(
            &json!({"todos": [{"content": "a step", "status": "pending",
                               "needs": [need_as_written(kind)]}]}),
            Some(&running()),
        );
        assert!(ok(&r), "`needs` refuses the kind `{kind}`: {}", said(&r));
        assert!(
            landed(&board, "a step"),
            "the `{kind}` edge landed on the row"
        );

        let (tool, board) = seated();
        let mut entry = wait_as_written(kind);
        entry["content"] = json!(ROW);
        let r = tool.wait_on(&json!([entry]), Some(&running()));
        assert!(ok(&r), "`wait_on` has no `{kind}` key: {}", said(&r));
        assert!(landed(&board, ROW), "the `{kind}` wait landed on the row");
    }
    for key in top
        .iter()
        .filter(|k| !matches!(k.as_str(), "content" | "detach"))
    {
        let (tool, board) = seated();
        let mut entry = wait_as_written(key);
        entry["content"] = json!(ROW);
        let r = tool.wait_on(&json!([entry]), Some(&running()));
        assert!(ok(&r), "`wait_on` has no `{key}` key: {}", said(&r));
        assert!(landed(&board, ROW), "the `{key}` wait landed on the row");
    }

    // A word in neither list is refused by both doors, so neither loop above passes by accepting
    // anything at all.
    let (tool, _board) = seated();
    let r = tool.wait_on(&json!([{"content": ROW, "steps": 1}]), Some(&running()));
    assert!(
        said(&r).contains("unknown field `steps`"),
        "an unknown key is named: {}",
        said(&r)
    );
    let (tool, _board) = seated();
    let r = tool.write(
        &json!({"todos": [{"content": "a step", "status": "pending",
                           "needs": [{"kind": "steps"}]}]}),
        Some(&running()),
    );
    assert!(
        said(&r).contains("kind `steps`"),
        "an unknown kind is named: {}",
        said(&r)
    );
}

/// The sentences that TELL a model what it may write name the same set as the door: a key the door
/// takes and the refusal never mentions is one nobody reaches for, and a kind missing from the
/// list of kinds reads as one the board has not got.
#[test]
fn the_refusals_name_every_key_and_every_kind() {
    let s = TodoWriteTool::new(Arc::new(TodoBoard::new(Vec::new()))).schema();
    let kinds = needs_kinds(&s);
    let top = wait_on_keys(&s.parameters["properties"]["wait_on"]);
    let waited: Vec<&String> = top
        .iter()
        .filter(|k| !matches!(k.as_str(), "content" | "detach"))
        .collect();

    // `wait_on`'s shape, the sentence every refusal of that argument ends with.
    let shape = TodoWriteTool::wait_shape();
    for key in &waited {
        assert!(
            names(&shape, key),
            "the shape does not name `{key}`: {shape}"
        );
    }
    // The one-key-per-entry refusal: two keys in one entry is refused, and both are named.
    let (tool, _board) = seated();
    let r = tool.wait_on(
        &json!([{"content": ROW, "job": "j7", "monitor": "soak-reminder"}]),
        Some(&running()),
    );
    let why = said(&r);
    for key in &waited {
        assert!(names(&why, key), "the refusal does not name `{key}`: {why}");
    }
    // And `needs`' refusal for a kind this build cannot evaluate lists every kind it can.
    let (tool, _board) = seated();
    let r = tool.write(
        &json!({"todos": [{"content": "a step", "status": "pending",
                           "needs": [{"kind": "steps"}]}]}),
        Some(&running()),
    );
    let why = said(&r);
    for kind in &kinds {
        assert!(
            names(&why, kind),
            "the kinds of need do not name `{kind}`: {why}"
        );
    }
}

/// Which door may write a need. A variant added to `TodoNeed` is a compile error in `door`, so a
/// new kind cannot reach a board without somebody saying which door writes it - and the assertion
/// below then holds that answer to the schema's two lists.
#[derive(Debug, PartialEq)]
enum Door {
    /// A `needs` entry may carry it, so a `wait_on` key must exist for it.
    Needs,
    /// Only `wait_on` may write it: asking is a side effect in a room, and a `todos` list is a
    /// restatement a model may replay.
    Ask,
    /// Neither door writes it: the operator answers it, the room owes it, or it is the board's own
    /// edge. `Unknown` is a kind a NEWER build wrote, which this one must not evaluate.
    Settled,
}

fn door(need: &TodoNeed) -> Door {
    match need {
        TodoNeed::Row { .. }
        | TodoNeed::Child { .. }
        | TodoNeed::Job { .. }
        | TodoNeed::Pid { .. }
        | TodoNeed::Monitor { .. }
        | TodoNeed::Operator { .. }
        | TodoNeed::External { .. }
        | TodoNeed::Todo { .. }
        | TodoNeed::Queue { .. }
        // The operator's verdict on a page: a model may say its row waits on one, and the sweep is
        // what reads the page. The model never writes the verdict itself.
        | TodoNeed::Decision { .. } => Door::Needs,
        TodoNeed::Ask { .. } => Door::Ask,
        // The bridge writes a placement wait for a queued start; no model door does.
        TodoNeed::Room { .. }
        | TodoNeed::Answered { .. }
        | TodoNeed::Owed { .. }
        | TodoNeed::Placement { .. }
        | TodoNeed::Unknown => Door::Settled,
    }
}

/// One of each variant, with the word its own serde tag gives it. The list and `door` above are the
/// wall: the compiler checks the match, and this test checks the words against the schema.
fn samples() -> Vec<TodoNeed> {
    vec![
        TodoNeed::Row {
            content: "x".into(),
        },
        TodoNeed::Child { id: "s-1".into() },
        TodoNeed::Job {
            handle: "j1".into(),
        },
        TodoNeed::Pid { pid: 1, start: 2 },
        TodoNeed::Monitor { name: "m".into() },
        TodoNeed::Operator {
            question: "q".into(),
            options: vec![],
        },
        TodoNeed::External {
            what: "w".into(),
            since_ms: None,
        },
        TodoNeed::Todo {
            seat: "s".into(),
            content: "c".into(),
        },
        TodoNeed::Queue { id: "m-1".into() },
        TodoNeed::Decision {
            artifact: "ui-vetting".into(),
            doc: String::new(),
            key: "tui-md-preview/read-card-mid-fence".into(),
            keys: vec![],
            group: String::new(),
            progress: None,
        },
        TodoNeed::Ask {
            ask: 1,
            of: "o".into(),
            room: "r".into(),
            question: "q".into(),
        },
        TodoNeed::Room {
            item: 1,
            working: false,
        },
        TodoNeed::Answered {
            question: "q".into(),
            reply: "r".into(),
            ask: None,
        },
        TodoNeed::Owed { ask: 1 },
        TodoNeed::Placement {
            id: "p-1".into(),
            door: String::new(),
            host: String::new(),
            position: 1,
        },
        TodoNeed::Unknown,
    ]
}

/// A need's own wire word, read off serde rather than off a literal in this file: a sample cannot
/// lie about what it is called. `Unknown` has no word - it is the absence of a tag.
fn word_of(need: &TodoNeed) -> Option<String> {
    match need {
        TodoNeed::Unknown => None,
        other => serde_json::to_value(other)
            .ok()
            .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(str::to_string)),
    }
}

/// Every kind of wait has ONE door named for it, and the two writable doors are exactly the schema's
/// lists. This is what makes a new kind impossible to add quietly: the match in `door` will not
/// compile until it is classified, and the classification then has to agree with the schema.
#[test]
fn every_kind_of_need_names_the_door_that_writes_it() {
    let s = TodoWriteTool::new(Arc::new(TodoBoard::new(Vec::new()))).schema();
    let kinds = needs_kinds(&s);
    let top = wait_on_keys(&s.parameters["properties"]["wait_on"]);
    let mut through_needs: Vec<String> = Vec::new();
    let mut through_wait_on: Vec<String> = Vec::new();
    let mut settled: Vec<String> = Vec::new();
    for need in samples() {
        let word = word_of(&need).unwrap_or_else(|| "unknown".to_string());
        let door = door(&need);
        match door {
            Door::Needs => through_needs.push(word),
            Door::Ask => through_wait_on.push(word),
            Door::Settled => settled.push(word),
        }
    }
    through_needs.sort();
    assert_eq!(
        through_needs, kinds,
        "a kind one door writes is a kind the schema must offer, and the other way round"
    );
    for word in &through_wait_on {
        assert!(top.contains(word), "`wait_on` has no `{word}` key: {top:?}");
    }
    assert!(
        settled.iter().any(|w| w == "answered"),
        "the operator's answer is nobody else's to write: {settled:?}"
    );
    for word in &settled {
        assert!(
            !kinds.contains(word) && !top.contains(word),
            "a settled need is not a door's to write, and `{word}` is: schema kinds {kinds:?}, keys {top:?}"
        );
    }
}

/// The THIRD door onto a board: a row written onto a CHILD's board (`target`). A `wait_on` cannot
/// ride with it - a wait is an edge on THIS board's rows and `target` writes a child's - but the
/// row's own `needs` does, and `monitor` has been a `needs` kind since the board had one, so this
/// door never refused it by name. What it DOES refuse, it refuses as a rule about boards and names
/// no field, so a `wait_on` there can never read as an unknown wait.
#[test]
fn a_monitor_need_reaches_a_childs_board_and_the_wait_on_door_names_no_field() {
    let own = Arc::new(TodoBoard::new(Vec::new()));
    let child = Arc::new(TodoBoard::new(Vec::new()));
    let tool = TodoWriteTool::with_children(
        own.clone(),
        Arc::new(FakeChildren {
            board: child.clone(),
        }),
    );
    let r = tool.write(
        &json!({"target": "s-1-sub-2",
                "todos": [{"content": "soak the parity run", "status": "pending",
                           "needs": [{"kind": "monitor", "name": "soak-reminder"}]}]}),
        Some(&running()),
    );
    assert!(ok(&r), "{}", said(&r));
    let row = child.snapshot().into_iter().next().expect("the row landed");
    assert_eq!(
        row.needs,
        vec![TodoNeed::Monitor {
            name: "soak-reminder".into()
        }],
        "the monitor is the edge the child's row carries"
    );
    assert!(own.snapshot().is_empty(), "and this board was not written");

    // The other spelling on this door is refused for what it is - one call, one board - and the
    // sentence names no key, so no wait can be read as unknown here.
    let r = tool.write(
        &json!({"target": "s-1-sub-2",
                "wait_on": [{"content": "soak the parity run", "monitor": "soak-reminder"}]}),
        Some(&running()),
    );
    assert!(
        !ok(&r),
        "a wait may not ride onto a child's board: {}",
        said(&r)
    );
    assert!(
        said(&r).contains("one call, one board"),
        "the refusal is the board rule: {}",
        said(&r)
    );
    assert!(
        !said(&r).contains("unknown field"),
        "a key this build takes is never named as unknown: {}",
        said(&r)
    );
}
