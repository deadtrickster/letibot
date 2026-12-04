//! R408: an always-ask card nobody answers ends the call as timed out, with a sentence the model can
//! act on, and an answer that arrives after the deadline is refused as `expired` - to a head over
//! the session socket, saying when it expired and what the model was told - rather than dropped.
//! The call is a real one through the gate and the runtime, so "nothing ran" is read off the disk.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use letibot_harnessd::answers::{Answers, HeadAdjudicator};
use letibot_sessionlog::Registry;
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::{DecisionOutcome, SessionEvent};
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::protocol::{Caps, REJECT_EXPIRED_DECISION, ServerFrame};
use letibot_sessionlog::server::serve_registry;
use letibot_tools::adjudicate::AdjudicatedGate;
use letibot_tools::events::{RecordingToolSink, ToolEvent};
use letibot_tools::{
    Access, HostBackend, Invocation, InvokeCtx, Registry as ToolRegistry, Tool, ToolRuntime,
    ToolSchema,
};
use letibot_transcript::{ToolCall, ToolOutcome};
use serde_json::{Value, json};

/// How long a card stays open in the late-answer test. Short: the deadline is this test's to wait
/// out, and the product's 300 s is the same code path with another number.
const BUDGET: Duration = Duration::from_millis(300);

/// How long a wait for the daemon's word may take. One round trip, so a wait that runs out is this
/// fixture failing rather than the product being slow.
const PATIENCE: Duration = Duration::from_secs(20);

/// A write the ladder always asks about, with something on disk to show for having run.
struct Stamp {
    ran: Arc<AtomicBool>,
    marker: PathBuf,
}

impl Tool for Stamp {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "stamp",
            "Write the session's marker file.",
            json!({"type": "object", "properties": {}, "required": []}),
            Access::Write,
        )
    }

    fn invoke(&self, _ctx: &mut InvokeCtx<'_>, _args: &Value) -> Invocation {
        self.ran.store(true, Ordering::SeqCst);
        match std::fs::write(&self.marker, b"ran") {
            Ok(()) => Invocation::ok("stamped"),
            Err(e) => Invocation::failed("marker", e.to_string()),
        }
    }
}

/// The session, its answer sink, a head on the socket, and a runtime whose gate asks that head.
struct World {
    hub: Arc<Hub>,
    socket: PathBuf,
    // Held to the end of the test: the sink and the socket go with it.
    _answers: Arc<Answers>,
    _server: letibot_sessionlog::server::ServerHandle,
    head: HeadClient,
    frames: Receiver<Inbound>,
    runtime: ToolRuntime,
    ran: Arc<AtomicBool>,
    marker: PathBuf,
}

fn world(tag: &str, budget: Duration) -> World {
    let socket = letibot_sessionlog::testing::scratch(&format!("letibot-expired-{tag}"))
        .with_extension("sock");
    let _ = std::fs::remove_file(&socket);
    let workspace = letibot_sessionlog::testing::scratch(&format!("letibot-expired-ws-{tag}"));
    std::fs::create_dir_all(&workspace).expect("the workspace directory");
    let marker = workspace.join("marker");

    let hub = Hub::new("s-expired");
    let answers = Arc::new(Answers::new());
    hub.set_answer_sink(answers.clone());
    let server = serve_registry(Registry::of(hub.clone()), &socket).expect("the socket binds");
    let (head, _hello, reader) = HeadClient::attach(&socket, "s-expired", 0, "tui", "dead", caps())
        .expect("a head attaches");
    let (tx, frames) = channel();
    std::thread::spawn(move || pump(reader, tx));

    let gate = AdjudicatedGate::new(Box::new(
        HeadAdjudicator::new(hub.clone(), answers.clone()).with_budget(budget),
    ))
    .with_identity("s-expired", "agent")
    .with_denial_sink(Box::new(letibot_harnessd::harness::HubDenials::new(
        hub.clone(),
    )));
    let ran = Arc::new(AtomicBool::new(false));
    let mut tools = ToolRegistry::new();
    tools
        .register(Box::new(Stamp {
            ran: ran.clone(),
            marker: marker.clone(),
        }))
        .expect("the tool registers");
    let backend = HostBackend::new(&workspace).expect("a host backend over the workspace");
    let runtime = ToolRuntime::new(tools, Box::new(backend)).with_gate(Box::new(gate));
    World {
        hub,
        socket,
        _answers: answers,
        _server: server,
        head,
        frames,
        runtime,
        ran,
        marker,
    }
}

fn caps() -> Caps {
    Caps {
        can_decide: true,
        ..Caps::default()
    }
}

/// The call the model proposed: the one gated tool, with nothing to it but its name.
fn the_call() -> ToolCall {
    ToolCall {
        id: "c1".into(),
        name: "stamp".into(),
        arguments: "{}".into(),
    }
}

/// Wait for the card to be up, and hand back its id.
fn the_card(hub: &Hub) -> String {
    let end = Instant::now() + PATIENCE;
    loop {
        if let Some(d) = hub.snapshot().open_decisions.first() {
            return d.req_id.clone();
        }
        assert!(Instant::now() < end, "no card came up within {PATIENCE:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The daemon's reply to one head frame, by the id the head sent it under.
fn word_on(frames: &Receiver<Inbound>, id: &str) -> ServerFrame {
    let end = Instant::now() + PATIENCE;
    loop {
        match frames.recv_timeout(Duration::from_millis(20)) {
            Ok(inbound) => {
                let frame = inbound.frame();
                let mine = match &frame {
                    ServerFrame::Accepted {
                        client_request_id, ..
                    }
                    | ServerFrame::Rejected {
                        client_request_id, ..
                    } => client_request_id == id,
                    _ => false,
                };
                if mine {
                    return frame;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(e) => panic!("the head's pump died: {e}"),
        }
        assert!(
            Instant::now() < end,
            "the daemon said nothing about `{id}` within {PATIENCE:?}"
        );
    }
}

/// The card's id, off the session's own record of having posed it.
fn posed(hub: &Hub) -> String {
    hub.retained()
        .into_iter()
        .find_map(|e| match e.event {
            SessionEvent::DecisionRequested { req_id, .. } => Some(req_id),
            _ => None,
        })
        .expect("a card was posed")
}

/// The deadline passed, the call ended there, and an `allow_once` that arrives a second late is
/// refused with when that was and what the model was told. Nothing ran at any point.
#[test]
fn a_card_nobody_answers_ends_the_call_as_timed_out_and_a_late_answer_is_refused_as_expired() {
    let mut w = world("late", BUDGET);
    let mut sink = RecordingToolSink::default();

    // The model's call. It holds for the card, and the card outlives the head's patience.
    let r = w.runtime.invoke("t1", &the_call(), &mut sink);
    assert!(
        matches!(&r.outcome, ToolOutcome::NotRun { .. }),
        "a card nobody answered is `not_run`, not `denied` and not `failed`: {:?}",
        r.outcome
    );
    assert!(
        !w.ran.load(Ordering::SeqCst) && !w.marker.exists(),
        "the tool ran with nobody answering: {r:?}"
    );

    // What the session's record says: the call ended as timed out, with a sentence to act on. The
    // `Finished` event is what the harness writes the call's transcript row from.
    let Some(ToolEvent::Finished { outcome, .. }) = sink.events.last() else {
        panic!("no ending for the call: {:?}", sink.kinds());
    };
    let ToolOutcome::NotRun { why } = outcome else {
        panic!("the call's ending is not `not_run`: {outcome:?}");
    };
    assert!(why.contains("timed out"), "{why}");
    assert!(
        why.contains(letibot_tools::authorise::ASK_AGAIN),
        "the row itself says what to do: {why}"
    );
    let said = r.render();
    assert!(
        said.contains("timed_out") && said.contains(letibot_tools::authorise::ASK_AGAIN),
        "the model's text does not say the approval timed out, or what to do: {said}"
    );
    let told = w
        .hub
        .retained()
        .into_iter()
        .find_map(|e| match e.event {
            SessionEvent::DecisionAnswered {
                outcome: DecisionOutcome::TimedOut,
                basis,
                ..
            } => Some(basis),
            _ => None,
        })
        .expect("the card is closed on the session's record as timed out");
    assert!(
        told.contains(letibot_tools::authorise::ASK_AGAIN),
        "the decision's basis is what the model and a late answerer both read: {told}"
    );
    assert!(
        w.hub.retained().iter().any(
            |e| matches!(&e.event, SessionEvent::DenialRaised { outcome, by, .. }
                if outcome == "timed_out" && by == "gate:timeout")
        ),
        "the refusal on the session's record is filed as the gate's timeout: {:?}",
        w.hub
            .retained()
            .iter()
            .map(|e| e.event.clone())
            .collect::<Vec<_>>()
    );

    // A second past the deadline, the operator answers: refused as expired, and told what happened.
    std::thread::sleep(Duration::from_secs(1));
    let card = posed(&w.hub);
    let sent = w
        .head
        .answer(&card, "allow_once")
        .expect("the head sends it");
    let ServerFrame::Rejected { reason, .. } = word_on(&w.frames, &sent) else {
        panic!("an answer to an expired card is refused, not accepted");
    };
    assert!(
        reason.starts_with(REJECT_EXPIRED_DECISION),
        "the refusal names the expiry: {reason}"
    );
    assert!(reason.contains("expired at"), "{reason}");
    assert!(
        reason.contains(&told),
        "the answerer reads what the model was told, in the model's own words: {reason}"
    );
    assert!(
        !w.ran.load(Ordering::SeqCst) && !w.marker.exists(),
        "a late allow ran a call that had already ended"
    );
    let settled = w.hub.snapshot().settled_decisions;
    assert_eq!(
        settled.len(),
        1,
        "a late answer settles nothing twice: {settled:?}"
    );
    assert!(matches!(settled[0].outcome, DecisionOutcome::TimedOut));
}

/// The same card answered in time: the answer is taken, the call runs, and the record says so.
#[test]
fn an_answer_before_the_deadline_runs_the_call() {
    let w = world("in-time", Duration::from_secs(20));
    // The operator's head, on its own thread: the tool thread is the one blocked on the answer.
    let socket = w.socket.clone();
    let hub = w.hub.clone();
    let operator = std::thread::spawn(move || {
        let (mut head, _hello, reader) =
            HeadClient::attach(&socket, "s-expired", 0, "tui", "operator", caps())
                .expect("the operator's head attaches");
        let (tx, rx) = channel();
        std::thread::spawn(move || pump(reader, tx));
        let card = the_card(&hub);
        head.answer(&card, "allow_once")
            .expect("the operator's head answers the card");
        drop(rx);
    });
    let mut sink = RecordingToolSink::default();
    let r = w.runtime.invoke("t1", &the_call(), &mut sink);
    operator.join().expect("the operator's thread");
    assert_eq!(r.outcome, ToolOutcome::Ok, "{r:?}");
    assert!(
        w.ran.load(Ordering::SeqCst),
        "the answered call did not run"
    );
    assert_eq!(
        std::fs::read_to_string(&w.marker).unwrap_or_default(),
        "ran"
    );
    assert!(
        matches!(sink.events.last(), Some(ToolEvent::Finished { outcome, .. }) if *outcome == ToolOutcome::Ok),
        "{:?}",
        sink.kinds()
    );
    assert!(
        w.hub
            .retained()
            .iter()
            .all(|e| !matches!(e.event, SessionEvent::DenialRaised { .. })),
        "an answered call raised a refusal"
    );
    let settled = w.hub.snapshot().settled_decisions;
    assert_eq!(
        settled.len(),
        1,
        "one decision, settled by the answer: {settled:?}"
    );
    assert!(matches!(
        settled[0].outcome,
        DecisionOutcome::Selected { .. }
    ));
}
