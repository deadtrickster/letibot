//! A session that is over is released on the doors we host that it used: `DELETE
//! /v1/sessions/<X-Session-Id>`, once per end, never on a remote door.

use std::path::{Path, PathBuf};

use letibot_backend::{MessagesBackend, StreamFlow, TurnRequest};
use letibot_transcript::{TranscriptItem, UserPart};

use super::{HeldDoors, Outcome, Releaser, session_url};
use crate::delta_turns::{Chain, DeltaTurns};
use crate::openai::OpenAiProvider;
use crate::registry;
use crate::testing::delta_door::{self, Deleted, DeltaDoor, STATE_BYTES};

const SESSION: &str = "s-1798403362059374776";

struct Box_ {
    dir: PathBuf,
}

impl Box_ {
    fn new(tag: &str) -> Box_ {
        let dir =
            std::env::temp_dir().join(format!("letibot-release-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Box_ { dir }
    }

    fn providers(&self, text: &str) -> PathBuf {
        let f = self.dir.join("providers.toml");
        std::fs::write(&f, text).unwrap();
        f
    }

    fn held(&self) -> HeldDoors {
        HeldDoors::at(self.dir.join("held-doors.json"))
    }
}

impl Drop for Box_ {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn entry(name: &str, url: &str, more: &str) -> String {
    format!(
        "[provider.{name}]\nprotocol = \"chat-completions\"\nmodel = \"m\"\nurl = \"{url}\"\n{more}\n"
    )
}

/// One turn of [`SESSION`] on `name`, as the daemon builds the client.
fn turn(name: &str, file: &Path, held: &HeldDoors) {
    let preset = registry::lookup(name, Some(file)).expect("the door is in the file");
    let creds = crate::keys::resolve(preset, None, Some(file)).expect("a key, or none");
    let p = OpenAiProvider::new(preset, None, creds)
        .with_self_hosted(registry::self_hosted(name, Some(file)))
        .with_session(SESSION)
        .with_held_doors(Some(held.clone()));
    ask(&p, &[user("hi")]);
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn ask(p: &OpenAiProvider, items: &[TranscriptItem]) {
    let req = TurnRequest {
        system: "be terse",
        tools_json: &[],
        items,
        tail: &[],
        max_output_tokens: Some(64),
        thinking: None,
        json: false,
    };
    p.complete(&req, &mut |_| StreamFlow::Continue)
        .expect("the door answers");
}

fn paths(door: &DeltaDoor) -> Vec<String> {
    door.deleted().into_iter().map(|d| d.path).collect()
}

#[test]
fn an_ended_session_is_released_once_under_the_id_its_turns_carried() {
    let (b, door) = (Box_::new("once"), delta_door::start());
    let file = b.providers(&entry("lab", &door.url, "hosting = \"self\""));
    turn("lab", &file, &b.held());

    let mut r = Releaser::default();
    let said = r.ended(&b.held(), SESSION, Some(&file));
    assert_eq!(said.len(), 1, "{said:?}");
    let Outcome::Freed(freed) = &said[0].outcome else {
        panic!("{said:?}");
    };
    assert_eq!(
        (freed.seats, freed.bytes_freed, freed.deferred),
        (1, STATE_BYTES, false),
        "the door finds the state by the id the turn carried"
    );
    assert_eq!(
        door.deleted(),
        vec![Deleted {
            path: format!("/v1/sessions/{SESSION}"),
            authorization: None,
        }]
    );

    assert!(r.ended(&b.held(), SESSION, Some(&file)).is_empty());
    assert_eq!(door.deleted().len(), 1, "one end, one release");

    turn("lab", &file, &b.held());
    assert_eq!(r.ended(&b.held(), SESSION, Some(&file)).len(), 1);
    assert_eq!(
        door.deleted().len(),
        2,
        "a turn after the release is a new end"
    );
}

/// The ids a released session held are gone, so a session taken up again falls back to the full
/// body in the same turn and continues from the new state.
#[test]
fn a_session_resumed_after_its_release_sends_the_full_body() {
    let (b, door) = (Box_::new("resume"), delta_door::start());
    let file = b.providers(&entry("lab", &door.url, "hosting = \"self\""));
    let preset = registry::lookup("lab", Some(&file)).unwrap();
    let creds = crate::keys::resolve(preset, None, Some(&file)).unwrap();
    let p = OpenAiProvider::new(preset, None, creds)
        .with_self_hosted(true)
        .with_session(SESSION)
        .with_held_doors(Some(b.held()))
        .with_delta_turns(Some(DeltaTurns {
            chain: Chain::at(b.dir.join("delta-chain.json")),
            sink: None,
            resend_on_miss: true,
        }));
    let say = |n: usize| {
        let items: Vec<TranscriptItem> = (0..n).map(|i| user(&format!("line {i}"))).collect();
        ask(&p, &items);
    };
    say(1);
    say(2);
    assert!(door.posted()[1].previous.is_some(), "a delta turn");

    let said = Releaser::default().ended(&b.held(), SESSION, Some(&file));
    assert_eq!(said[0].outcome.word(), "freed", "{said:?}");
    say(3);
    say(4);
    let posted = door.posted();
    assert_eq!(posted.len(), 5, "{posted:#?}");
    assert!(posted[2].id.is_empty(), "the old id is not held");
    assert_eq!(posted[3].previous, None, "the full body follows");
    let texts = posted[3]
        .conversation
        .iter()
        .filter(|m| m["role"] == "user");
    assert_eq!(texts.count(), 3);
    assert_eq!(posted[4].previous.as_ref(), Some(&posted[3].id));
    assert!(posted.iter().all(|p| p.session.as_deref() == Some(SESSION)));
}

#[test]
fn a_door_left_by_a_model_switch_is_released_with_the_session() {
    let (b, old, new) = (
        Box_::new("switch"),
        delta_door::start(),
        delta_door::start(),
    );
    let file = b.providers(&format!(
        "{}{}",
        entry("old", &old.url, "hosting = \"self\""),
        entry("new", &new.url, "hosting = \"self\"\nkey = \"k-1\"")
    ));
    turn("old", &file, &b.held());
    turn("new", &file, &b.held());
    assert!(
        old.deleted().is_empty(),
        "the switch itself releases nothing"
    );

    Releaser::default().ended(&b.held(), SESSION, Some(&file));
    assert_eq!(old.deleted().len(), 1);
    assert_eq!(
        new.deleted()[0].authorization.as_deref(),
        Some("Bearer k-1")
    );
}

#[test]
fn a_remote_door_and_a_door_turned_off_are_never_asked() {
    let (b, remote, off) = (Box_::new("never"), delta_door::start(), delta_door::start());
    let file = b.providers(&format!(
        "{}{}",
        entry("cloud", &remote.url, "key = \"k\""),
        entry(
            "off",
            &off.url,
            "hosting = \"self\"\nrelease_on_end = false"
        )
    ));
    turn("cloud", &file, &b.held());
    assert!(b.held().load().is_empty(), "a remote door is not recorded");
    turn("off", &file, &b.held());
    // A record that says otherwise does not make a remote door one of ours.
    b.held().note("cloud", &remote.url);

    let mut r = Releaser::default();
    assert!(r.ended(&b.held(), SESSION, Some(&file)).is_empty());
    assert!(r.by_hand(&b.held(), SESSION, Some(&file)).is_empty());
    assert!(remote.deleted().is_empty() && off.deleted().is_empty());
}

#[test]
fn a_failure_is_retried_once_and_a_dead_door_stays_on_the_record() {
    let (b, door) = (Box_::new("retry"), delta_door::start());
    let file = b.providers(&entry("lab", &door.url, "hosting = \"self\""));

    turn("lab", &file, &b.held());
    door.refuse_deletes(&[0]);
    let said = Releaser::default().ended(&b.held(), SESSION, Some(&file));
    assert_eq!(said[0].outcome.word(), "freed", "{said:?}");
    assert_eq!(door.deleted().len(), 2);

    turn("lab", &file, &b.held());
    door.refuse_deletes(&[503, 503]);
    let mut r = Releaser::default();
    let said = r.ended(&b.held(), SESSION, Some(&file));
    assert_eq!(said[0].outcome, Outcome::Failed("HTTP 503".into()));
    assert_eq!(door.deleted().len(), 4, "one retry and no more");
    assert_eq!(b.held().load().len(), 1, "the next end asks again");

    let said = r.ended(&b.held(), SESSION, Some(&file));
    assert_eq!(said[0].outcome.word(), "failed", "{said:?}");
    assert_eq!(
        door.deleted().len(),
        4,
        "a door that is down is not asked again at once"
    );
}

#[test]
fn a_server_without_the_route_is_left_alone() {
    let (b, door) = (Box_::new("route"), delta_door::start());
    let file = b.providers(&entry("lab", &door.url, "hosting = \"self\""));
    for status in [404, 405] {
        turn("lab", &file, &b.held());
        door.refuse_deletes(&[status]);
        let said = Releaser::default().ended(&b.held(), SESSION, Some(&file));
        assert_eq!(said[0].outcome, Outcome::Unsupported(status));
        assert!(b.held().load().is_empty());
    }
    assert_eq!(door.deleted().len(), 2, "no retry");
}

#[test]
fn a_release_by_hand_needs_no_record() {
    let (b, door) = (Box_::new("hand"), delta_door::start());
    let file = b.providers(&entry("lab", &door.url, "hosting = \"self\""));
    let said = Releaser::default().by_hand(&b.held(), "s-old", Some(&file));
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(paths(&door), vec!["/v1/sessions/s-old"]);
}

#[test]
fn release_on_end_is_true_false_or_refused() {
    let b = Box_::new("key");
    let url = "http://127.0.0.1:9/v1/chat/completions";
    let file = b.providers(&entry(
        "lab",
        url,
        "hosting = \"self\"\nrelease_on_end = maybe",
    ));
    let why = registry::lookup("lab", Some(&file)).unwrap_err();
    assert!(why.contains("release_on_end"), "{why}");
}

#[test]
fn the_release_url_is_the_doors_own_base() {
    let at = |url, id| session_url(url, id);
    let want = Some("http://h:8084/v1/sessions/s-1-sub-2".to_string());
    assert_eq!(at("http://h:8084/v1/chat/completions", "s-1-sub-2"), want);
    assert_eq!(at("http://h:8084/chat/completions", "s-1-sub-2"), want);
    assert_eq!(
        at("http://h/ds/v1/chat/completions", "s-1").as_deref(),
        Some("http://h/ds/v1/sessions/s-1")
    );
    for bad in ["", "..", "a/b", "a?keep=x", "a b"] {
        assert_eq!(at("http://h/v1/chat/completions", bad), None, "{bad:?}");
    }
}
