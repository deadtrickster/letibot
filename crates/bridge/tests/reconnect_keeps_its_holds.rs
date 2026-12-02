//! A bridge's hold is its SEAT's, not its process's. `/mcp` reconnect starts `letibot-mcp` again
//! under the same seat id, and the sessions the previous process started are still that seat's -
//! so `leticode_send` and `leticode_stop` work again with no `leticode_attach`.
//!
//! The reconnect here is the real door: a second `mcp::serve` over a whole handshake, on a new
//! `Bridge`, with the store as the only thing the two processes share.

#[path = "support/world.rs"]
mod world;

use letibot_bridge::mcp;
use letibot_bridge::tools::Bridge;
use serde_json::{Value, json};
use world::World;

/// The seat a bridge speaks as: `<host>/cc-<the Claude Code conversation>`.
const SEAT: &str = "lab2x1/cc-7c1f4a2b";

/// A head may not be attached from a tool call's process group (`peer::in_daemon_tree`), and a
/// fixture run from inside a session is in one. A session of its own is the guard's own escape.
fn leave_the_tools_process_group() {
    // SAFETY: `setsid` takes no arguments and returns -1 where it cannot; a failure leaves this
    // process where it was, and the attach then says whatever the daemon thinks of it.
    unsafe {
        libc::setsid();
    }
}

/// Drive one MCP conversation in and hand back the lines it answered, one JSON value each.
fn handshake(bridge: &Bridge, calls: &[(&str, Value)]) -> Vec<Value> {
    let mut lines: Vec<String> = vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}).to_string(),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string(),
    ];
    for (at, (tool, args)) in calls.iter().enumerate() {
        lines.push(
            json!({
                "jsonrpc": "2.0",
                "id": 2 + at,
                "method": "tools/call",
                "params": { "name": tool, "arguments": args },
            })
            .to_string(),
        );
    }
    let input = lines.join("\n") + "\n";
    let mut out: Vec<u8> = Vec::new();
    mcp::serve(std::io::Cursor::new(input.into_bytes()), &mut out, bridge).expect("serve");
    String::from_utf8(out)
        .expect("utf-8")
        .lines()
        .map(|l| serde_json::from_str(l).expect("every answer is one JSON line"))
        .collect()
}

/// The tool result an answer carries: the JSON a tool said, or the sentence it refused with.
fn result_of(answer: &Value) -> Value {
    let text = answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("a tool result is one text block: {answer}"));
    serde_json::from_str(text).unwrap_or_else(|_| json!(text))
}

#[test]
fn a_reconnected_bridge_keeps_the_holds_its_seat_started() {
    leave_the_tools_process_group();
    let world = World::start("reconnect");
    // The first process: a seat that starts a session. Its caller goes away without a clean end -
    // the process is killed, which is what a `/mcp` reconnect looks like from the daemon's side -
    // so nothing closes the session and nothing carries the hold across.
    let session = {
        let first = Bridge::new()
            .with_seat_id(SEAT)
            .with_caller(Some("cc-7c1f4a2b"));
        let started = first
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
        assert_eq!(
            started["started_by"].as_str(),
            Some(SEAT),
            "the start says the seat the session is filed under: {started}"
        );
        let session = started["session"].as_str().expect("an id").to_string();
        assert!(
            world.registry.get(&session).is_some(),
            "the session is open at the daemon"
        );
        // WHOSE IT IS, in the store, before the seat exists as a process again. The row it is written
        // on is the daemon WORKER's and lands seconds after the id does (4 to 6 s here), so the
        // bridge writes it off the caller's thread and this waits for the record - a start that
        // returns at once must not mean a hold that is never written down.
        let recorded = || {
            let store = letibot_bridge::store::open_read(&world.store(), "session", None).ok()?;
            store.session_starter(&session).ok().flatten()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while recorded().as_deref() != Some(SEAT) {
            assert!(
                std::time::Instant::now() < deadline,
                "`{session}` is not recorded as `{SEAT}`'s in the store: {:?}",
                recorded()
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        session
    };
    // A NEW process under the same seat, and nothing but the store between them.
    let second = Bridge::new().with_seat_id(SEAT);
    assert!(
        second.reclaim()["reclaimed"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r == &json!(session))),
        "the reconnect took the hold back before any call named it: {}",
        second.reclaim()
    );

    // `leticode_send` with no `leticode_attach` - through the wire, as the client sends it.
    let answers = handshake(
        &second,
        &[(
            "leticode_send",
            json!({ "session": session, "text": "second-process-marker: carry on" }),
        )],
    );
    let send = answers.last().expect("an answer to the call");
    assert_eq!(
        send["result"]["isError"], false,
        "a reconnected seat can prompt its own session: {send}"
    );
    assert_eq!(
        result_of(send)["queued"],
        json!(true),
        "the prompt went through the held head: {send}"
    );

    // And `leticode_list` names it, so a person can see what the seat can act on.
    let listed = second.list();
    assert!(
        listed["sessions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["session"] == json!(session))),
        "the list names the held session after the reconnect: {listed}"
    );
    assert_eq!(listed["seat"].as_str(), Some(SEAT), "{listed}");

    // `leticode_stop` too, still with no `attach`.
    let answers = handshake(&second, &[("leticode_stop", json!({ "session": session }))]);
    let stop = answers.last().expect("an answer to the call");
    assert_eq!(
        stop["result"]["isError"], false,
        "a reconnected seat can stop its own session: {stop}"
    );
    assert_eq!(result_of(stop)["stopped"], json!(true), "{stop}");
}
