//! `leticode_door` holds a provider's rounds for every daemon on the box, and refuses what it
//! cannot hold. What a held round does is `harnessd`'s `seat_limit` tests.

use letibot_bridge::tools::{self, Bridge};
use letibot_provider::door_hold;
use serde_json::{Value, json};

fn door(args: Value) -> Result<Value, String> {
    tools::call(&Bridge::new(), "leticode_door", &args)
}

#[test]
fn a_seat_holds_a_door_lists_it_and_releases_it() {
    letibot_testenv::isolate();
    let held = door(json!({
        "verb": "hold", "provider": "glm", "for": "20m", "why": "router restart"
    }))
    .expect("held");
    assert_eq!(held["provider"], "glm");
    assert_eq!(held["why"], "router restart");

    // The file is what a daemon reads before a round: the same root, the same name.
    let root = door_hold::root().expect("a data directory");
    let read = door_hold::standing(&root, &door_hold::door_of(Some("glm"), None))
        .expect("a daemon on this box sees the hold");
    let left = read.left(door_hold::now_ms()).as_secs();
    assert!((19 * 60..=20 * 60).contains(&left), "{left}");

    let _place = door_hold::Place::take(&root, "glm").expect("a waiting round");
    let listed = door(json!({"verb": "list"})).expect("listed");
    assert_eq!(listed["held"][0]["waiting"], 1, "{listed}");

    let released = door(json!({"verb": "release", "provider": "glm"})).expect("released");
    assert_eq!(released["waiting"], 1, "{released}");
    assert!(door_hold::standing(&root, "glm").is_none());
    let again = door(json!({"verb": "release", "provider": "glm"})).expect_err("already released");
    assert!(again.contains("not held"), "{again}");

    for refused in [
        json!({}),
        json!({"verb": "hold"}),
        json!({"verb": "hold", "provider": "no-such-door"}),
        json!({"verb": "hold", "provider": "glm", "for": "3h"}),
        json!({"verb": "hold", "provider": "glm", "for": "20"}),
        json!({"verb": "hold", "provider": "glm", "for": 20}),
        json!({"verb": "release", "provider": "glm", "for": "20m"}),
    ] {
        assert!(door(refused.clone()).is_err(), "{refused}");
    }
    assert_eq!(
        door(json!({"verb": "list"})).expect("listed")["held"],
        json!([])
    );
}
