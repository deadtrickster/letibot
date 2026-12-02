//! The hold is the SEAT's, and not everyone's: a second seat's bridge, in the same folder and over
//! the same store, does not see the first seat's sessions and cannot act on them. What makes that
//! true is `session.starter` - `reclaim` reads the rows its own seat id wrote, and nobody else's.

#[path = "support/world.rs"]
mod world;

use letibot_bridge::mcp;
use letibot_bridge::tools::Bridge;
use serde_json::{Value, json};
use world::World;

const ONE: &str = "lab2x1/cc-7c1f4a2b";
const ANOTHER: &str = "lab2x1/cc-0000beef";

/// A head may not be attached from a tool call's process group (`peer::in_daemon_tree`), and a
/// fixture run from inside a session is in one. A session of its own is the guard's own escape.
fn leave_the_tools_process_group() {
    // SAFETY: `setsid` takes no arguments and returns -1 where it cannot; a failure leaves this
    // process where it was, and the attach then says whatever the daemon thinks of it.
    unsafe {
        libc::setsid();
    }
}

/// One `tools/call` over a whole MCP conversation, as the client sends it.
fn call(bridge: &Bridge, tool: &str, args: Value) -> Value {
    let lines = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}).to_string(),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": tool, "arguments": args },
        })
        .to_string(),
    ];
    let mut out: Vec<u8> = Vec::new();
    mcp::serve(
        std::io::Cursor::new((lines.join("\n") + "\n").into_bytes()),
        &mut out,
        bridge,
    )
    .expect("serve");
    String::from_utf8(out)
        .expect("utf-8")
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["id"] == json!(2))
        .expect("an answer to the call")
}

/// The sentence a refused call carries: a tool that failed is `isError` with the words in its one
/// text block, not a JSON-RPC error.
fn refusal_of(answer: &Value) -> String {
    assert_eq!(
        answer["result"]["isError"],
        json!(true),
        "the call is refused: {answer}"
    );
    answer["result"]["content"][0]["text"]
        .as_str()
        .expect("the refusal is a sentence")
        .to_string()
}

#[test]
fn a_seat_does_not_hold_another_seats_sessions() {
    leave_the_tools_process_group();
    let world = World::start("two-seats");
    let session = {
        // The seat id alone: the caller half a session hangs off is the seat's own local half
        // (`Bridge::caller`), so this fixture cannot set the two facts of one seat to disagree.
        let mine = Bridge::new().with_seat_id(ONE);
        let started = mine
            .start(
                &world.worktree(),
                "brief-marker: say the one line",
                None,
                "writes-allowed",
                None,
                Some(false),
                None,
            )
            .expect("the session starts");
        let session = started["session"].as_str().expect("an id").to_string();
        // THE STORE CANNOT KNOW A SESSION BEFORE THE DAEMON OPENS IT, and the answer to a
        // new-session is the registry's, not the worker's: measured 4 to 6 s on this box for the
        // row to appear. Waiting for it is not the assertion - the seat's reach is - but asking
        // the store about a session it has not been told of yet would be measuring the clock.
        let stored = || {
            let store = letibot_bridge::store::open_read(&world.store(), "session", None).ok()?;
            store.session(&session).ok().flatten()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while stored().is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the daemon never wrote `{session}`'s row"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        session
    };

    // Another conversation in the same folder: same store, same daemon, another seat.
    let other = Bridge::new().with_seat_id(ANOTHER);
    let reclaimed = other.reclaim();
    assert_eq!(
        reclaimed["reclaimed"],
        json!([]),
        "nothing of the first seat's is re-derived: {reclaimed}"
    );
    assert_eq!(reclaimed["seat"].as_str(), Some(ANOTHER), "{reclaimed}");
    assert!(
        other.list()["sessions"]
            .as_array()
            .is_some_and(|rows| rows.is_empty()),
        "and the list holds nothing: {}",
        other.list()
    );

    // A call naming it is refused by name, and the refusal is the one that says what it does hold.
    let refused = refusal_of(&call(
        &other,
        "leticode_send",
        json!({ "session": session, "text": "not yours" }),
    ));
    assert!(
        refused.contains("is held by this bridge"),
        "the refusal names the hold it does not have: {refused}"
    );

    // The session is still open and still the first seat's: a refusal is not a stop.
    assert!(
        world.registry.get(&session).is_some(),
        "another seat's refused call left the session alone"
    );
    let mine = Bridge::new().with_seat_id(ONE);
    assert!(
        mine.list()["sessions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["session"] == json!(session))),
        "and its own seat still has it: {}",
        mine.list()
    );
}
