//! A mid-turn `/models NAME when` line is answered with what will happen: a door whose server says
//! every seat is working is refused where the line is taken (R711), not promised at the ask and
//! refused at the moment. The operator's report, 2027-01-02: a running session on darwin was
//! switched to deepseek41 at `next-round` and `now`, the daemon answered "turns go to deepseek41 at
//! the next round", and every later round stayed on darwin - deepseek41 was full (4/4 seats).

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

/// `plain` states no seats, `capped` promises one of them on the same server.
fn doors(url: &str) -> String {
    format!(
        "[provider.plain]\nprotocol = \"chat-completions\"\nurl = \"{url}\"\nkey = \"k\"\n\
         model = \"m-plain\"\n\n\
         [provider.capped]\nprotocol = \"chat-completions\"\nurl = \"{url}\"\nkey = \"k\"\n\
         model = \"m-capped\"\nmax_concurrent = 1\n"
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

/// RED before the fix: the poll answered `model_switch_pending` ("turns go to capped/m-capped at
/// the next round") for a door with no seat free, and the refusal came later at the boundary.
#[test]
fn a_mid_turn_switch_to_a_full_door_is_refused_at_the_ask() {
    use letibot_turn::steering::SteeringSource;
    let (url, busy) = seat_server(1, 1);
    let (mut h, _bx) = open_on_plain("mid-turn-full", &doors(&url));

    mid_turn(&mut h, "models capped/m-capped next-round");
    let mut st = h.steering();
    assert!(st.try_next().is_none(), "nothing is said as an interrupt");
    assert!(
        said(&h, "model_switch_pending").is_empty(),
        "THE DEFECT: a switch the door will refuse was promised: {:?}",
        said(&h, "model_switch_pending")
    );
    let refused = said(&h, "slash_refused");
    assert!(
        refused
            .iter()
            .any(|s| s.contains("capped/m-capped is not switched to: all 1 of its seats are working (1/1 busy on the server)")),
        "the refusal is the answer the asker waits on, with the numbers: {refused:?}"
    );
    assert_eq!(h.model_name(), "plain/m-plain", "the session did not move");
    assert!(h.pending_switch.is_none(), "nothing waits for a moment");
    assert!(
        h.switch_ask.pending_row().is_none(),
        "no pending row is drawn for a switch that will not be made"
    );

    // `now` on a full door neither cancels the call in flight nor arms the abort for the next one.
    mid_turn(&mut h, "models capped/m-capped now");
    assert!(
        st.try_next().is_none(),
        "the call in flight is not cancelled for a switch that cannot be made"
    );
    assert!(
        !h.switch_ask.take_abort(),
        "no abort is armed for the next round either"
    );
    assert!(
        said(&h, "model_switch_pending").is_empty(),
        "still no promise: {:?}",
        said(&h, "model_switch_pending")
    );
    assert_eq!(
        said(&h, "slash_refused").len(),
        2,
        "both lines answered with the refusal: {:?}",
        said(&h, "slash_refused")
    );

    // A seat frees: the same line is taken, promised, and stands at the next round.
    *busy.lock().unwrap_or_else(|e| e.into_inner()) = (1, 0);
    letibot_provider::seats::forget();
    mid_turn(&mut h, "models capped/m-capped next-round");
    assert!(st.try_next().is_none(), "the line is stashed, not urgent");
    assert!(
        said(&h, "model_switch_pending")
            .iter()
            .any(|s| s.contains("turns go to capped/m-capped at the next round")),
        "the promise is said once a seat is free: {:?}",
        said(&h, "model_switch_pending")
    );
    h.read_the_asked_switch(crate::harness::switch_ask::ReadAs::Boundary)
        .expect("the boundary reads it");
    assert_eq!(
        h.model_name(),
        "capped/m-capped",
        "the switch stands at the next round"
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
