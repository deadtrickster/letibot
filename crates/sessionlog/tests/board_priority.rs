//! A board row's two new words: `priority` - 0 urgent, 3 low, absent the ordinary
//! row - and `raised_by`, the seat that raised the row on a board that is not its own.
//!
//! Both are additive `serde(default)` keys, and the four things that have to stay true are here:
//! the words round-trip, a row pushed on the daemon's board frame carries them, a row written
//! before them reads back exactly as it did, and a head written before them parses every byte this
//! daemon sends it.

use letibot_sessionlog::event::{
    SessionEvent, TODO_PRIORITY_LOW, TODO_PRIORITY_URGENT, TodoBy, TodoEntry, TodoStatus,
};
use letibot_sessionlog::protocol::{ClientFrame, ServerFrame, TODO_PRIORITY_SINCE};
use letibot_sessionlog::testing::wire_corpus;

fn row(priority: Option<u8>, raised_by: Option<&str>) -> TodoEntry {
    TodoEntry {
        content: "land the corpus".into(),
        status: TodoStatus::InProgress,
        by: TodoBy::Peer("cc@rano".into()),
        when: None,
        needs: Vec::new(),
        priority,
        raised_by: raised_by.map(str::to_string),
    }
}

/// Both words round-trip, and an unset one is not in the bytes at all: a board of ordinary rows is
/// the same JSON it was before the keys existed, which is what lets every head, every fixture and
/// the staging mock go untouched. Only a row that carries a word grows a key for it.
#[test]
fn a_rows_priority_and_raiser_round_trip_through_the_wire() {
    let cases = [
        (
            row(Some(TODO_PRIORITY_URGENT), Some("cc@rano")),
            [Some(r#""priority":0"#), Some(r#""raised_by":"cc@rano""#)],
        ),
        (
            row(Some(TODO_PRIORITY_LOW), None),
            [Some(r#""priority":3"#), None],
        ),
        (
            row(None, Some("cc@letibot")),
            [None, Some(r#""raised_by":"cc@letibot""#)],
        ),
    ];
    for (r, want) in cases {
        let json = serde_json::to_string(&SessionEvent::TodosUpdated {
            todos: vec![r.clone()],
        })
        .expect("a board encodes");
        for (key, word) in [("priority", want[0]), ("raised_by", want[1])] {
            match word {
                Some(w) => assert!(json.contains(w), "{w} is not in {json}"),
                // The whole point of the skip: an ordinary row does not grow a key to say so.
                None => assert!(
                    !json.contains(&format!(r#""{key}""#)),
                    "{key} is in the bytes of a row that has none: {json}"
                ),
            }
        }
        let back: SessionEvent = serde_json::from_str(&json).expect("a board decodes");
        assert_eq!(
            back,
            SessionEvent::TodosUpdated { todos: vec![r] },
            "and comes back as the row that went in"
        );
    }
}

/// A row written before either key existed - the bytes every store blob and every log line holds
/// today - reads back as the plain row it always was. Absent is NORMAL, not the lowest number: a
/// migration that wrote `Some(3)` would move every board on the box to the bottom of the head's
/// order, which is the opposite of what an old row means.
#[test]
fn a_row_written_before_the_two_keys_reads_back_as_the_plain_row() {
    let whole = r#"{"event":"todos_updated","todos":[{"content":"fix the flake","status":"in_progress","by":"model","when":null,"needs":[]}]}"#;
    let ev: SessionEvent =
        serde_json::from_str(whole).expect("the row from before the keys decodes");
    let SessionEvent::TodosUpdated { todos } = ev else {
        panic!("not the board event: {ev:?}");
    };
    // The row's own words back, and neither new key: absent on both halves, and not a number.
    assert_eq!(
        todos,
        vec![TodoEntry {
            content: "fix the flake".into(),
            status: TodoStatus::InProgress,
            by: TodoBy::Model,
            when: None,
            needs: Vec::new(),
            priority: None,
            raised_by: None,
        }],
        "byte for byte the row it was"
    );
    // And the shortest row an older writer ever sent: neither of the old optional keys either.
    let short: TodoEntry =
        serde_json::from_str(r#"{"content":"fix the flake","status":"pending"}"#).expect("decodes");
    assert_eq!(
        (short.priority, short.raised_by, short.status),
        (None, None, TodoStatus::Pending),
        "absent reads as absent, not as a value"
    );
}

/// The head one version below this build, as a reader: the fields it had and no others. Two things
/// have to hold: the board this daemon sends such a head is the plain board it already parsed - an
/// ordinary row carries neither key - and a row that DOES carry the words parses through that
/// reader too, because the keys are none of its business. The version comes from the const, so the
/// test survives the number moving.
#[test]
fn a_head_written_before_the_bump_parses_what_this_build_sends_it() {
    #[derive(serde::Deserialize, Debug, PartialEq)]
    struct RowBefore {
        content: String,
        status: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(tag = "event")]
    enum EventBefore {
        #[serde(rename = "todos_updated")]
        TodosUpdated { todos: Vec<RowBefore> },
    }

    let at_before: Vec<ServerFrame> = wire_corpus::server_frames(TODO_PRIORITY_SINCE - 1)
        .expect("the corpus capture")
        .iter()
        .map(|l| {
            serde_json::from_str(l).unwrap_or_else(|e| panic!("a frame this build sends: {e}"))
        })
        .collect();
    let board = at_before.iter().find_map(|f| match f {
        ServerFrame::Event(env) => match &env.event {
            SessionEvent::TodosUpdated { todos } => Some(todos.clone()),
            _ => None,
        },
        _ => None,
    });
    let board = board.expect("the corpus exchange publishes a board");
    let sent = serde_json::to_value(&board).expect("a board is JSON");
    let first = sent[0].as_object().expect("a row is an object");
    assert!(
        !first.contains_key("priority") && !first.contains_key("raised_by"),
        "an ordinary row sent to a head at {} is the bytes it always read, with no key grown to \
         say the row is ordinary: {sent}",
        TODO_PRIORITY_SINCE - 1
    );

    // And the same bytes through a reader that stops at the row's older shape: the two keys are
    // none of its business, exactly as an older head reads this daemon's every other frame.
    let raw = serde_json::to_string(&SessionEvent::TodosUpdated {
        todos: board.clone(),
    })
    .expect("a board encodes");
    let EventBefore::TodosUpdated { todos } =
        serde_json::from_str::<EventBefore>(&raw).expect("the older reader parses the newer row");
    // What the old head sees is the row's own words: the same board, read with the keys it has.
    let seen: Vec<RowBefore> = board
        .iter()
        .map(|r| RowBefore {
            content: r.content.clone(),
            status: serde_json::to_value(r.status)
                .expect("a status is a word")
                .as_str()
                .expect("a status is a string word")
                .to_string(),
        })
        .collect();
    assert_eq!(
        todos, seen,
        "the old head reads the row it knows and nothing else"
    );

    // And the row that does carry the words, through the same reader: it takes the row and leaves
    // the two keys it has never heard of, which is the whole of what a skew costs it.
    let with_words = serde_json::to_string(&SessionEvent::TodosUpdated {
        todos: vec![row(Some(TODO_PRIORITY_URGENT), Some("cc@rano"))],
    })
    .expect("a board encodes");
    assert!(with_words.contains(r#""priority":0"#), "{with_words}");
    let EventBefore::TodosUpdated { todos } =
        serde_json::from_str::<EventBefore>(&with_words).expect("the older reader parses the row");
    assert_eq!(todos.len(), 1, "and reads one row, the one it knows");
}

/// The frame a head pushes its own half of the board on: both words are in the bytes the daemon
/// reads, and they come back on the way out. This is the door an operator's row enters the store
/// through, so a key missing here is gone before anything persists it - and a row the head pushes
/// without them must not find a priority invented for it on the far side.
#[test]
fn a_head_pushing_its_half_sends_both_words_and_gets_them_back() {
    let push = |items: Vec<TodoEntry>| ClientFrame::SetOperatorTodos {
        client_request_id: "req-1".into(),
        expected_seq: 0,
        items,
        moved: Vec::new(),
    };
    let urgent = row(Some(TODO_PRIORITY_URGENT), Some("cc@rano"));
    let plain = row(None, None);

    let json = serde_json::to_string(&push(vec![urgent.clone(), plain.clone()]))
        .expect("the push encodes");
    assert!(
        json.contains(r#""priority":0,"raised_by":"cc@rano""#),
        "the words are in the bytes a daemon reads: {json}"
    );
    let back: ClientFrame = serde_json::from_str(&json).expect("the push decodes");
    let ClientFrame::SetOperatorTodos { items, .. } = back else {
        panic!("not the board push");
    };
    assert_eq!(
        items,
        vec![urgent, plain],
        "and both rows come back as they went"
    );
}
