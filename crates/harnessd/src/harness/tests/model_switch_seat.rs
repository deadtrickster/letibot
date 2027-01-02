//! A mid-turn `/models NAME when` line is answered with what will happen: an explicit switch always
//! applies (the operator's ruling, 2027-01-02: "revert it, if i told it to switch it must
//! switch"), so a door whose server says every seat is working is entered anyway and the answer
//! says the turn waits for a seat there. The operator's report: a running session on darwin was
//! switched to deepseek41 at `next-round` and `now`, and every later round stayed on darwin because
//! deepseek41's server said 4/4 seats busy.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::*;

/// A stand-in door server: `/slots` answers `slots` seats with `busy` of them working, every other
/// path is a 404. `busy` is the knob the test moves.
fn seat_server(slots: usize, busy: usize) -> (String, Arc<Mutex<(usize, usize)>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let said = Arc::new(Mutex::new((slots, busy)));
    let serving = said.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut first = String::new();
            if reader.read_line(&mut first).is_err() {
                continue;
            }
            let asked = first.split_whitespace().nth(1).unwrap_or("").to_string();
            let (status, body) = if asked == "/slots" {
                let (n, busy) = *serving.lock().unwrap_or_else(|e| e.into_inner());
                let list: Vec<String> = (0..n)
                    .map(|i| format!("{{\"id\":{i},\"is_processing\":{}}}", i < busy))
                    .collect();
                (200, format!("{{\"slots\":[{}]}}", list.join(",")))
            } else {
                (404, String::from("not found"))
            };
            let reason = if status == 200 { "OK" } else { "Not Found" };
            let head = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = conn.write_all(head.as_bytes());
            let _ = conn.write_all(body.as_bytes());
            let _ = conn.flush();
        }
    });
    (url, said)
}

/// `plain` states no seats, `capped` and `capped2` each promise one of them on the same server.
fn doors(url: &str) -> String {
    format!(
        "[provider.plain]\nprotocol = \"chat-completions\"\nurl = \"{url}\"\nkey = \"k\"\n\
         model = \"m-plain\"\n\n\
         [provider.capped]\nprotocol = \"chat-completions\"\nurl = \"{url}\"\nkey = \"k\"\n\
         model = \"m-capped\"\nmax_concurrent = 1\n\n\
         [provider.capped2]\nprotocol = \"chat-completions\"\nurl = \"{url}\"\nkey = \"k\"\n\
         model = \"m-capped2\"\nmax_concurrent = 1\n"
    )
}

fn on(name: &str) -> crate::config::ProviderConfig {
    crate::config::ProviderConfig {
        name: name.into(),
        model: Some(format!("m-{name}")),
        api_key: None,
        thinking: false,
    }
}

fn said(h: &Harness, code: &str) -> Vec<String> {
    h.hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            letibot_sessionlog::event::SessionEvent::Warning {
                code: c, detail, ..
            } if c == code => Some(detail.clone()),
            _ => None,
        })
        .collect()
}

/// A session on `plain` with a turn in flight, the facts a switch is priced from noted, and the
/// line a head or `leticode_model` queues: a `Slash` command on the hub.
fn mid_turn(h: &mut Harness, line: &str) {
    h.prompt_in_flight.store(true, Ordering::SeqCst);
    h.note_switch_facts();
    h.hub.submit_daemon(
        format!("agent:{}", h.cfg.session_id),
        "leticode_model",
        letibot_sessionlog::hub::CommandKind::Slash {
            line: line.to_string(),
        },
    );
}

fn open_on_plain(tag: &str, table: &str) -> (Harness, OwnBox) {
    let bx = OwnBox::new(tag, table);
    let session = format!("{tag}-session");
    let mut cfg = Config::for_this_box(bx.workspace());
    cfg.session_id = session.clone();
    at_always_ask(&mut cfg);
    cfg.providers_file = Some(bx.providers().to_path_buf());
    cfg.web_search = None;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let mut h = Harness::open(&parts, cfg, Hub::new(&session)).expect("the session opens");
    h.set_provider(Some(on("plain")))
        .expect("a door that states no seats is entered however busy its server");
    (h, bx)
}

/// The operator's ruling: an explicit switch always applies, and a full target door means the turn
/// waits for a seat there. RED on the base, which refused the line at the ask (R711).
#[test]
fn a_mid_turn_switch_to_a_full_door_switches_and_waits_for_a_seat() {
    use letibot_turn::steering::SteeringSource;
    let (url, busy) = seat_server(1, 1);
    let (mut h, _bx) = open_on_plain("mid-turn-full", &doors(&url));

    mid_turn(&mut h, "models capped/m-capped next-round");
    let mut st = h.steering();
    assert!(st.try_next().is_none(), "nothing is said as an interrupt");
    assert!(
        said(&h, "slash_refused").is_empty(),
        "an explicit switch is never refused: {:?}",
        said(&h, "slash_refused")
    );
    let promised = said(&h, "model_switch_pending");
    assert!(
        promised.iter().any(|s| {
            s.contains("turns go to capped/m-capped at the next round")
                && s.contains("it is 1/1 busy now, the turn waits for a seat")
        }),
        "the answer says the switch stands and the turn waits for a seat: {promised:?}"
    );
    assert_eq!(h.model_name(), "plain/m-plain", "not applied mid-call");
    assert!(
        h.switch_ask.pending_row().is_some(),
        "the switch waits for its moment on the pending row"
    );

    // The boundary takes it, full door or not: the session moves and never stays on the old one.
    h.read_the_asked_switch(crate::harness::switch_ask::ReadAs::Boundary)
        .expect("the boundary reads it");
    assert_eq!(
        h.model_name(),
        "capped/m-capped",
        "an explicit switch applies even when the target door is full"
    );
    let applied = said(&h, "model_switch_applied");
    assert!(
        applied
            .iter()
            .any(|s| s.contains("1/1 busy now, the turn waits for a seat")),
        "the line that says it applied says the round waits: {applied:?}"
    );

    // The round on the new door waits for a seat, said, and goes the moment one frees.
    let freeing = busy.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        *freeing.lock().unwrap_or_else(|e| e.into_inner()) = (1, 0);
    });
    assert_eq!(
        h.wait_for_a_seat().expect("the wait ends on a free seat"),
        crate::harness::seats::SeatWait::Free
    );
    let waits = said(&h, "model_seat_wait");
    assert_eq!(waits.len(), 1, "the wait is said once: {waits:?}");
    assert!(
        waits[0].contains("capped") && waits[0].contains("1/1"),
        "the trouble line names the door and its numbers: {waits:?}"
    );

    // `now` on another full door cancels the call in flight and applies at the cancelled round.
    *busy.lock().unwrap_or_else(|e| e.into_inner()) = (1, 1);
    letibot_provider::seats::forget();
    mid_turn(&mut h, "models capped2/m-capped2 now");
    assert!(st.try_next().is_none(), "the line is stashed, not urgent");
    let urgent = st.try_next().expect("the abort is the next poll's");
    assert!(urgent.urgent, "the call in flight is cancelled: {urgent:?}");
    h.read_the_asked_switch(crate::harness::switch_ask::ReadAs::Cancelled)
        .expect("the cancelled round reads it");
    assert_eq!(
        h.model_name(),
        "capped2/m-capped2",
        "`now` on a full door applies at the cancelled round"
    );
    assert!(
        said(&h, "slash_refused").is_empty(),
        "neither line was refused: {:?}",
        said(&h, "slash_refused")
    );

    // Between turns the rule is the same: a full door is entered and the answer says the next turn
    // waits for a seat there.
    h.prompt_in_flight.store(false, Ordering::SeqCst);
    let line = h
        .set_provider(Some(on("capped")))
        .expect("an explicit switch to a full door applies between turns too");
    assert!(
        line.contains("1/1 busy now, the turn waits for a seat"),
        "the answer says the wait: {line}"
    );
    assert_eq!(h.model_name(), "capped/m-capped");
}

/// The same ruling between turns: a bare `/models NAME` to a full door applies at once, the
/// answer says the next turn waits for a seat, and the round on the new door waits like any other.
#[test]
fn an_explicit_switch_between_turns_to_a_full_door_switches_and_waits_for_a_seat() {
    let (url, busy) = seat_server(1, 1);
    let (mut h, _bx) = open_on_plain("between-turns-full", &doors(&url));

    let line = h
        .set_provider(Some(on("capped")))
        .expect("an explicit switch to a full door applies between turns");
    assert_eq!(h.model_name(), "capped/m-capped");
    assert!(
        line.contains("1/1 busy now, the turn waits for a seat"),
        "the answer says the wait with the numbers: {line}"
    );

    let freeing = busy.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        *freeing.lock().unwrap_or_else(|e| e.into_inner()) = (1, 0);
    });
    assert_eq!(
        h.wait_for_a_seat().expect("the wait ends on a free seat"),
        crate::harness::seats::SeatWait::Free
    );
    let waits = said(&h, "model_seat_wait");
    assert_eq!(waits.len(), 1, "the wait is said once: {waits:?}");
    assert!(
        waits[0].contains("capped") && waits[0].contains("1/1"),
        "the trouble line names the door and its numbers: {waits:?}"
    );
}

/// The same path with a seat free: `next-round` stands at the boundary and `now` cancels the call
/// in flight and applies at once. Green today; the fix must leave it green.
#[test]
fn a_model_switch_mid_turn_takes_at_the_next_round() {
    use letibot_turn::steering::SteeringSource;
    let (url, _busy) = seat_server(1, 0);
    let (mut h, _bx) = open_on_plain("mid-turn-next", &doors(&url));

    mid_turn(&mut h, "models capped/m-capped next-round");
    let mut st = h.steering();
    assert!(st.try_next().is_none(), "the line is stashed, not urgent");
    assert!(
        said(&h, "model_switch_pending")
            .iter()
            .any(|s| s.contains("turns go to capped/m-capped at the next round")),
        "{:?}",
        said(&h, "model_switch_pending")
    );
    assert_eq!(h.model_name(), "plain/m-plain", "not applied mid-call");
    h.read_the_asked_switch(crate::harness::switch_ask::ReadAs::Boundary)
        .expect("the boundary reads it");
    assert_eq!(h.model_name(), "capped/m-capped", "the next round is there");

    // `now`: the call in flight is cancelled and the switch stands where the round comes back.
    mid_turn(&mut h, "models plain/m-plain now");
    assert!(st.try_next().is_none(), "stashed first");
    let urgent = st.try_next().expect("the abort is the next poll's");
    assert!(urgent.urgent, "the call in flight is cancelled: {urgent:?}");
    h.read_the_asked_switch(crate::harness::switch_ask::ReadAs::Cancelled)
        .expect("the cancelled round reads it");
    assert_eq!(h.model_name(), "plain/m-plain", "the re-ask goes there");
}
