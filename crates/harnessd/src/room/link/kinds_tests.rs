//! What a `say`'s kind does to the wake path: an `fyi`, an `announce`, a `decision` and a `blocker`
//! are notes to the room they are said in and an ADDRESS to the reader they name, and an ordinary
//! line keeps waking as before. The `announce` case is the reported one: a session whose own room is
//! elsewhere met a host-room announcement with a turn of its own, for a line that asked it nothing.
//! The `blocker` case is the other one (#9239, #9265): a blocker said to a room of idle packages
//! woke every seat in it, each spending a turn to say the block was not its.

use super::*;

use serde_json::json;

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let p = std::env::temp_dir().join(format!(
            "letibot-room-kinds-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).expect("a scratch directory");
        Scratch(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The room's own reader thread, waited for as the fact it is: a note that has not landed yet is
/// not a note this test can judge, and how long a push takes is not something to guess.
fn a_note_is_waiting(session: &str) -> bool {
    crate::testing::wait_until(crate::testing::PATIENCE, || wake::waiting(session) > 0)
}

/// The room has the session's seen mark, so the ack for what it was pushed has landed: a server
/// stopped before that closes the connection under an ack and the session waits ten seconds for an
/// answer nobody will give.
fn the_ack_landed(server: &letibot_room::Server, session: &str) {
    assert!(
        crate::testing::wait_until(crate::testing::PATIENCE, || server
            .seen(session)
            .unwrap_or(0)
            > 0),
        "`{session}`'s seen mark never reached the room"
    );
}

/// The tool's list of kinds and the room's are one list: a word the schema offers is a word the
/// room answers to, and the other way round. Two crates, so the pin is here.
#[test]
fn the_tools_kind_list_is_the_rooms_own() {
    let mine: Vec<&str> = letibot_room::SayKind::NAMED
        .iter()
        .map(|k| k.word())
        .collect();
    assert_eq!(
        mine,
        letibot_tools::builtins::room::SAY_KINDS.to_vec(),
        "the room's kinds and the tool's are the same words in the same order"
    );
    for word in mine {
        assert_ne!(
            letibot_room::SayKind::of(word),
            letibot_room::SayKind::Other,
            "`{word}` is a word this build knows"
        );
    }
}

#[test]
fn an_fyi_and_a_blocker_ring_only_the_reader_they_name() {
    let scratch = Scratch::new("wake");
    let path = scratch.0.join("room.sock");
    let server =
        letibot_room::Server::serve(&path, letibot_room::Room::new()).expect("a room to talk to");
    let me_id = "s-a-kinds";
    let other_id = "s-b-kinds";
    let rung: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let bell: Arc<dyn Fn(&str) + Send + Sync> = {
        let rung = Arc::clone(&rung);
        Arc::new(move |session: &str| rung.lock().unwrap().push(session.to_string()))
    };
    let _me = SessionRoom::connect(me_id, &path, "f4f4f4f4f4f4", None, bell.clone(), None)
        .expect("this session connects");
    let other = SessionRoom::connect(other_id, &path, "f4f4f4f4f4f4", None, bell, None)
        .expect("the peer connects");

    // An `fyi` that NAMES this session is an address: the bell rings for it and the note is a full
    // turn, even when said in another room.
    other
        .call(
            "say",
            &json!({"room": "host", "text": "@s-a-kinds the port moved to 5433", "kind": "fyi"}),
        )
        .expect("an fyi");
    let deadline = std::time::Instant::now() + crate::testing::PATIENCE;
    while std::time::Instant::now() < deadline && !rung.lock().unwrap().iter().any(|s| s == me_id) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        rung.lock().unwrap().iter().any(|s| s == me_id),
        "an fyi that names a session did not ring it: {:?}",
        rung.lock().unwrap()
    );
    let noted = wake::take_wake(me_id);
    assert!(
        noted.text().iter().any(|l| l.contains("the port moved")),
        "the fyi was not noted at all: {noted:?}"
    );
    assert!(!noted.cheap, "a mention woke a cheap turn: {noted:?}");
    rung.lock().unwrap().clear();

    // And an `fyi` that names nobody is a note for a cheap turn: no bell, nothing taking the whole
    // of a turn. It goes to the project room, where an unaddressed line is allowed at all.
    other
        .call(
            "say",
            &json!({"text": "the cache key moved", "kind": "fyi"}),
        )
        .expect("an fyi");
    // The note is the fact: a note that has not landed yet is not one this test can judge, and the
    // bell it did NOT ring is read once the note is there.
    assert!(
        a_note_is_waiting(me_id),
        "the unnamed fyi never reached `{me_id}`'s queue"
    );
    assert!(
        !rung.lock().unwrap().iter().any(|s| s == me_id),
        "an fyi that names nobody rang the bell: {:?}",
        rung.lock().unwrap()
    );
    let noted = wake::take_wake(me_id);
    assert!(
        noted
            .text()
            .iter()
            .any(|l| l.contains("the cache key moved")),
        "the unnamed fyi was not noted at all: {noted:?}"
    );
    assert!(noted.cheap, "an fyi woke a full turn: {noted:?}");
    rung.lock().unwrap().clear();

    // A `blocker` that names nobody is a NOTE for a session that is not waiting on it: the person's
    // connection and the poster's lead are rung, and an idle package of the room takes the line with
    // its next turn instead of spending one on it. It goes to the project room: `host` takes only
    // what names somebody, and a blocker names the state of the box rather than a reader.
    other
        .call(
            "say",
            &json!({"text": "the disk is full on lubuntu1", "kind": "blocker"}),
        )
        .expect("a blocker");
    assert!(
        a_note_is_waiting(me_id),
        "the unnamed blocker never reached `{me_id}`'s queue"
    );
    assert!(
        !rung.lock().unwrap().iter().any(|s| s == me_id),
        "a blocker that names nobody rang the bell: {:?}",
        rung.lock().unwrap()
    );
    let taken = wake::take_wake(me_id);
    let line = taken
        .text()
        .into_iter()
        .find(|l| l.contains("the disk is full"))
        .unwrap_or_else(|| panic!("the blocker was not noted: {taken:?}"));
    assert!(
        taken.cheap,
        "a blocker that names nobody woke a full turn: {taken:?}"
    );
    assert!(line.contains(", blocker"), "{line}");
    assert!(
        line.contains("passing by"),
        "a bystander is not told the blocker passes it by: {line}"
    );
    rung.lock().unwrap().clear();

    // The blocker that DOES name this session is the one that waits on it: the bell rings, and the
    // note is a full turn with no `passing by` in it.
    other
        .call(
            "say",
            &json!({
                "text": "@s-a-kinds your gate is stuck until the disk is freed",
                "kind": "blocker"
            }),
        )
        .expect("a blocker that names this session");
    let deadline = std::time::Instant::now() + crate::testing::PATIENCE;
    while std::time::Instant::now() < deadline && !rung.lock().unwrap().iter().any(|s| s == me_id) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        rung.lock().unwrap().iter().any(|s| s == me_id),
        "a blocker that names a session did not ring it: {:?}",
        rung.lock().unwrap()
    );
    let taken = wake::take_wake(me_id);
    let line = taken
        .text()
        .into_iter()
        .find(|l| l.contains("the disk is freed"))
        .unwrap_or_else(|| panic!("the named blocker was not noted: {taken:?}"));
    assert!(
        !taken.cheap,
        "a blocker that names a session woke a cheap turn: {taken:?}"
    );
    assert!(
        !line.contains("passing by"),
        "the seat a blocker waits on reads it as passing by: {line}"
    );
    the_ack_landed(&server, me_id);
    server.stop();
}

/// An `announce` reaches every seat of the room and starts a turn in nobody it did not name: a
/// session whose own room is elsewhere holds the line for its next turn, and rings no bell. The
/// line it holds says what it was - an announcement, and passing by - so a model stays quiet on it.
#[test]
fn an_announcement_is_not_host_chatter_between_others() {
    let scratch = Scratch::new("announce");
    let path = scratch.0.join("room.sock");
    let server =
        letibot_room::Server::serve(&path, letibot_room::Room::new()).expect("a room to talk to");
    let me_id = "s-a-announce";
    let rung: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let bell: Arc<dyn Fn(&str) + Send + Sync> = {
        let rung = Arc::clone(&rung);
        Arc::new(move |session: &str| rung.lock().unwrap().push(session.to_string()))
    };
    let _me = SessionRoom::connect(me_id, &path, "f4f4f4f4f4f4", None, bell.clone(), None)
        .expect("this session connects");
    let other = SessionRoom::connect("s-b-announce", &path, "f4f4f4f4f4f4", None, bell, None)
        .expect("the peer connects");

    // The host room: the one room on the box every seat shares, and the one this session is NOT in
    // by default - its project is `f4f4f4f4f4f4`.
    other
        .call(
            "say",
            &json!({"room": "host", "text": "the box restarts at six", "kind": "announce"}),
        )
        .expect("an announcement is said in the host room by anyone who is in it");

    assert!(
        a_note_is_waiting(me_id),
        "the announcement never reached `{me_id}`'s queue: read as ordinary host chatter between others"
    );
    assert!(
        !rung.lock().unwrap().iter().any(|s| s == me_id),
        "an announcement rang the bell, which is a turn for every idle session it reached: {:?}",
        rung.lock().unwrap()
    );
    // The door's take, which does not ack: a line is acked when a turn has it in front of the
    // model, and a take that no turn opened is handed back. An acked line is said for good, so
    // the hand-back below has to come before the ack, as it does in the harness.
    let taken = wake::hold(me_id);
    let noted = taken.text();
    let line = noted
        .iter()
        .find(|line| line.contains("the box restarts at six"))
        .unwrap_or_else(|| panic!("the announcement was not noted: {taken:?}"));
    assert!(line.contains(", announce"), "{line}");
    assert!(
        line.contains(", passing by"),
        "an announcement asks nothing of its reader, so it is a note like any other: {line}"
    );
    assert!(
        taken.cheap,
        "an announcement made the wake a full turn, which is what spent a session's context on \
         nothing: {taken:?}"
    );
    // It is a passing-by note, so a cheap turn already running may say it at its next poll: it is
    // not addressed to the session and asks nothing of it. The poll takes it unacked, the row it
    // writes is what acks.
    wake::put_back(me_id, taken.lines);
    let polled = wake::take_if_cheap(me_id);
    assert!(
        !polled.is_empty(),
        "a cheap turn passed over a note that asked nothing"
    );
    wake::ack_through(me_id, polled.ack);
    the_ack_landed(&server, me_id);
    server.stop();
}

/// An ordinary line still wakes its room, as it did before kinds: the kind mechanism did not take
/// the old wake away.
#[test]
fn an_ordinary_line_still_wakes_the_room_it_is_said_in() {
    let scratch = Scratch::new("plain");
    let path = scratch.0.join("room.sock");
    let server =
        letibot_room::Server::serve(&path, letibot_room::Room::new()).expect("a room to talk to");
    let me_id = "s-a-plain";
    let other_id = "s-b-plain";
    let rung: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let bell: Arc<dyn Fn(&str) + Send + Sync> = {
        let rung = Arc::clone(&rung);
        Arc::new(move |session: &str| rung.lock().unwrap().push(session.to_string()))
    };
    let _me = SessionRoom::connect(
        me_id,
        &path,
        // Not `DEFAULT_PROJECT`: that project's room IS the host room, whose etiquette refuses a
        // session's unaddressed line - so it cannot carry an ordinary one.
        "dddddddddddd",
        None,
        bell.clone(),
        None,
    )
    .expect("this session connects");
    let other = SessionRoom::connect(other_id, &path, "dddddddddddd", None, bell, None)
        .expect("the peer connects");
    other
        .call(
            // The room this session sits in, said to the room: an ordinary line, which is what this
            // test is about. Not an `announce` - that kind now says what it is and is owed to every
            // seat of the room, so it cannot stand in for an ordinary line here.
            "say",
            &json!({"room": "project", "text": "the build is green"}),
        )
        .expect("a say");
    // The line is noted and then the bell is rung, from the reader's thread: wait for both, or the
    // read of the bell can land between the two.
    crate::testing::wait_until(crate::testing::PATIENCE, || {
        wake::waiting(me_id) > 0 && rung.lock().unwrap().iter().any(|s| s == me_id)
    });
    let taken = wake::take_wake(me_id);
    let line = taken
        .text()
        .into_iter()
        .find(|l| l.contains("the build is green"))
        .unwrap_or_else(|| panic!("the line was never noted: {taken:?}"));
    assert!(line.contains("passing by"), "{line}");
    assert!(
        rung.lock().unwrap().iter().any(|s| s == me_id),
        "an ordinary line did not wake the room's session: {:?}",
        rung.lock().unwrap()
    );
    the_ack_landed(&server, me_id);
    server.stop();
}
