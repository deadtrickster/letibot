//! A row that waits on the OPERATOR's answer written into an artifact's data document: the sweep
//! reads that document, holds the row while the key holds nothing, and frees it with the answer the
//! moment the page writes one. The reader is the process's own - one per process, by design - so
//! these tests aim it once at one fake artifactd whose documents are keyed by artifact, which is
//! what lets them run in parallel and still each read its own page.

use super::*;
use letibot_tokencore::store::{TodoNeed, TodoStatus};
use letibot_tools::builtins::todo::decisions::Artifactd;
use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, OnceLock};

const ROW: &str = "land the page the operator vetted";

/// One fake artifactd for this file. `GET /api/artifact/{id}/data/{doc}` answers `{"value": …}` for
/// a document somebody wrote here and 404 for one nobody did, which is the pair a real artifactd
/// answers with; every read goes out, uncached, so a test writes a document and the next sweep of
/// the board sees it.
struct FakeArtifactd {
    docs: Arc<Mutex<BTreeMap<String, serde_json::Value>>>,
}

impl FakeArtifactd {
    /// The document beside an artifact, as the page writes it.
    fn put(&self, artifact: &str, doc: &str, value: serde_json::Value) {
        self.docs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(format!("{artifact}/{doc}"), value);
    }
}

/// The fake, started once, and the seam that points the sweep at it for the rest of the process.
fn artifactd() -> &'static FakeArtifactd {
    static FAKE: OnceLock<FakeArtifactd> = OnceLock::new();
    FAKE.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let base = format!("http://{}", listener.local_addr().expect("its address"));
        let docs: Arc<Mutex<BTreeMap<String, serde_json::Value>>> = Default::default();
        let served = docs.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let docs = served.clone();
                std::thread::spawn(move || answer(stream, &docs));
            }
        });
        Artifactd::set_shared(Ok(Artifactd::for_test(&base)));
        FakeArtifactd { docs }
    })
}

/// One document read: the path is `/api/artifact/{id}/data/{doc}`, and the answer is the envelope
/// artifactd answers with - the value, or a 404 that means nobody has written this page yet.
fn answer(mut stream: TcpStream, docs: &Mutex<BTreeMap<String, serde_json::Value>>) {
    let mut request = String::new();
    let mut buf = [0u8; 1024];
    while !request.contains("\r\n\r\n") {
        let Ok(n) = stream.read(&mut buf) else { return };
        if n == 0 {
            break;
        }
        request.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    let key = request
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .trim_start_matches('/')
        .strip_prefix("api/artifact/")
        .and_then(|rest| rest.split_once("/data/"))
        .map(|(id, doc)| format!("{id}/{doc}"));
    let found = key.as_deref().and_then(|k| {
        docs.lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(k)
            .cloned()
    });
    let (status, body) = match found {
        Some(value) => (
            "200 OK",
            serde_json::to_string(&serde_json::json!({"value": value, "rev": 1}))
                .unwrap_or_default(),
        ),
        None => (
            "404 Not Found",
            r#"{"error":"no such document"}"#.to_string(),
        ),
    };
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes());
    let _ = stream.flush();
}

/// A directory of its own per test, removed when it ends.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            letibot_sessionlog::registry::now_ms()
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

/// A session on a store of its own, on the byte vocabulary, with an endpoint that refuses at once:
/// every subject here is the board and a document, never a round.
fn a_harness(dir: &Scratch, id: &str) -> Harness {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens")
}

/// The row, in progress, waiting on one key of one artifact's document. An empty `doc` is
/// artifactd's own `decisions`; a named one is whatever document that page keeps its answers in.
fn wait_on_decision(h: &mut Harness, artifact: &str, doc: &str, key: &str, keys: &[&str]) {
    h.todos.upsert_model(&[(
        ROW.to_string(),
        TodoStatus::InProgress,
        vec![TodoNeed::Decision {
            artifact: artifact.to_string(),
            doc: doc.to_string(),
            key: key.to_string(),
            keys: keys.iter().map(|k| (*k).to_string()).collect(),
            group: String::new(),
            progress: None,
        }],
    )]);
}

/// What the row's decision edge carries after a sweep, which is the only place a person reads the
/// state of a vetting they are being asked to wait for.
fn progress_of(h: &Harness) -> String {
    let needs = h.todos.snapshot()[0].needs.clone();
    match needs.first() {
        Some(TodoNeed::Decision { progress, .. }) => progress.clone().unwrap_or_default(),
        other => panic!("the row still waits on a page, and on nothing else: {other:?}"),
    }
}

/// The vetting page: no document is an absence and not a verdict; a note beside a key is an
/// absence and not a verdict; and the verdict, with the words that came with it, IS the ending.
#[test]
fn a_row_waits_for_the_verdict_on_the_page_and_frees_with_the_words_beside_it() {
    let fake = artifactd();
    let dir = Scratch::new("decision-vetting-freed");
    let mut h = a_harness(&dir, "s-decision-vetted");
    let artifact = "harness-vetting-1";
    let key = "rc7/change-3/tui-room-rows";
    wait_on_decision(&mut h, artifact, "", key, &[]);

    // Nothing written at all: 404. A page that does not exist has decided nothing.
    assert_eq!(h.resolve_ended_waits().waits, 0, "nothing has been written");
    assert_eq!(h.todos.snapshot()[0].needs.len(), 1, "the wait stands");
    assert!(
        h.board_notices.is_empty(),
        "an absence says nothing to the session: {:?}",
        h.board_notices
    );
    assert!(
        progress_of(&h).contains("no decisions yet"),
        "the row says the page is empty rather than that it waits: {:?}",
        progress_of(&h)
    );

    // A note saved beside the key. `Save words` is not a verdict button, and the wait knows it.
    fake.put(
        artifact,
        "decisions",
        serde_json::json!({"schema": "ui-vetting/1",
            "decisions": {key: {"verdict": "", "words": "the fence at 40 is the one",
                                 "at": "2027-01-03T11:00:00Z"}}}),
    );
    assert_eq!(
        h.resolve_ended_waits().waits,
        0,
        "words without a verdict decide nothing"
    );
    let said = progress_of(&h);
    assert!(
        said.contains("0 of 1 decided") && said.contains("note saved: the fence at 40 is the one"),
        "the row counts the vetting and reads out the note: {said:?}"
    );

    // The click. The same entry, now with its verdict word.
    fake.put(
        artifact,
        "decisions",
        serde_json::json!({"schema": "ui-vetting/1",
            "decisions": {key: {"verdict": "approved", "words": "the fence at 40 is the one",
                                 "at": "2027-01-03T12:00:00Z"}}}),
    );
    let freed = h.resolve_ended_waits();
    assert_eq!(freed.waits, 1, "the verdict IS the ending");
    assert!(
        freed.wake,
        "the row can start now, so the note rides a turn and not a silent line"
    );
    let said = h.board_notices.join("\n");
    assert!(
        said.contains("the operator decided")
            && said.contains(key)
            && said.contains("approved")
            && said.contains("the fence at 40 is the one"),
        "the note is the verdict and the words beside it: {said}"
    );
    assert!(
        h.todos.snapshot()[0].needs.is_empty(),
        "the edge is off the row"
    );
}

/// A question page, which is not a vetting page: the answers ride an `answers` document, each one
/// `{choice, words, at}`, and what COUNTS as an answer is the document's own `answered_when` - not
/// a field name letibot was told about. The wait names five keys and clears when every one holds
/// an answer, including the one answered in prose where no option was picked.
#[test]
fn a_question_page_answers_in_its_own_fields_and_the_row_waits_for_every_key() {
    let fake = artifactd();
    let dir = Scratch::new("decision-answers");
    let mut h = a_harness(&dir, "s-decision-answers");
    let artifact = "cci-look-pages-plan";
    let wanted = ["order", "grouping", "links", "foldable", "theme"];
    wait_on_decision(&mut h, artifact, "answers", "", &wanted);

    // Two of five, each a `choice`. Letibot knows the word `verdict` and nobody told it `choice`:
    // the document declared `answered_when`, and that declaration is what reads these as answers.
    let page = |answered: &[&str], prose: Option<&str>| {
        let mut answers = serde_json::Map::new();
        for (i, k) in answered.iter().enumerate() {
            answers.insert(
                (*k).to_string(),
                serde_json::json!({"choice": format!("option {}", i + 1),
                                    "words": "",
                                    "at": format!("2027-01-03T12:0{i}:00Z")}),
            );
        }
        if let Some(k) = prose {
            answers.insert(
                k.to_string(),
                serde_json::json!({"choice": "",
                                    "words": "one page per question, no tabs",
                                    "at": "2027-01-03T12:09:00Z"}),
            );
        }
        serde_json::json!({"schema": "cci-look-pages/1",
            "answered_when": ["choice", "words"],
            "answers": answers,
            "order": wanted})
    };
    fake.put(artifact, "answers", page(&wanted[..2], None));
    assert_eq!(h.resolve_ended_waits().waits, 0, "three questions are open");
    let said = progress_of(&h);
    assert!(
        said.contains("2 of 5 decided") && said.contains("3/5 still waiting"),
        "the row counts the answers it read: {said:?}"
    );

    // Four of five: the row still waits, because a set clears when EVERY key holds an answer.
    fake.put(artifact, "answers", page(&wanted[..4], None));
    assert_eq!(h.resolve_ended_waits().waits, 0, "one question is open");
    assert!(
        progress_of(&h).contains("4 of 5 decided"),
        "the count moved: {:?}",
        progress_of(&h)
    );

    // The last one answered in PROSE, with no option picked. The declaration covers it.
    fake.put(artifact, "answers", page(&wanted[..4], Some("theme")));
    let freed = h.resolve_ended_waits();
    assert_eq!(freed.waits, 1, "the last answer, in words, is the ending");
    assert!(freed.wake);
    let said = h.board_notices.join("\n");
    assert!(
        said.contains("the operator decided")
            && said.contains("order")
            && said.contains("option 1"),
        "the note names the answers: {said}"
    );
    assert!(
        said.contains("(+2 more)"),
        "five answers are more than a note names: {said}"
    );
    assert!(h.todos.snapshot()[0].needs.is_empty());
}

/// A group wait: the page's `groups` list is the membership, a group nothing lists has no members,
/// and no members is nobody having decided - never everybody.
#[test]
fn a_group_waits_for_every_screen_it_lists_and_never_for_none_of_them() {
    let fake = artifactd();
    let dir = Scratch::new("decision-group");
    let mut h = a_harness(&dir, "s-decision-group");
    let artifact = "harness-vetting-2";
    h.todos.upsert_model(&[(
        ROW.to_string(),
        TodoStatus::InProgress,
        vec![TodoNeed::Decision {
            artifact: artifact.to_string(),
            doc: String::new(),
            key: String::new(),
            keys: Vec::new(),
            group: "rc9".to_string(),
            progress: None,
        }],
    )]);

    // The document lists three screens and decides one. The group is its members, not its heading.
    fake.put(
        artifact,
        "decisions",
        serde_json::json!({"schema": "ui-vetting/1",
            "groups": {"rc9": ["rc9/a", "rc9/b", "rc9/c"]},
            "decisions": {"rc9/a": {"verdict": "approved", "words": "", "at": "2027-01-04T09:00:00Z"}}}),
    );
    assert_eq!(
        h.resolve_ended_waits().waits,
        0,
        "two screens of the group are open"
    );
    assert!(
        progress_of(&h).contains("1 of 3 decided"),
        "the row counts the group's members: {:?}",
        progress_of(&h)
    );

    // A group the page does not list has NO members, and that is not a decided group.
    fake.put(
        artifact,
        "decisions",
        serde_json::json!({"schema": "ui-vetting/1",
            "decisions": {"unrelated": {"verdict": "approved", "words": "", "at": "2027-01-04T09:30:00Z"}}}),
    );
    assert_eq!(
        h.resolve_ended_waits().waits,
        0,
        "an empty group is nobody having decided, not everybody"
    );

    // The bulk bar on the group heading: one entry for the group covers every member, and the
    // sweep reads it as the three answers at once.
    fake.put(
        artifact,
        "decisions",
        serde_json::json!({"schema": "ui-vetting/1",
            "groups": {"rc9": ["rc9/a", "rc9/b", "rc9/c"]},
            "decisions": {"group:rc9": {"verdict": "approved", "words": "all three are fine",
                                         "at": "2027-01-04T10:00:00Z"}}}),
    );
    let freed = h.resolve_ended_waits();
    assert_eq!(freed.waits, 1, "the group's own verdict covers its members");
    let said = h.board_notices.join("\n");
    assert!(
        said.contains("approved") && said.contains("all three are fine"),
        "the note carries the group's verdict and its words: {said}"
    );
}
