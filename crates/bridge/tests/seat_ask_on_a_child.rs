//! A seat's own operator question is not an ask on the child its row waits for. The daemon
//! is real and in-process, started as the bridge starts a seat's child (`--parent-seat`), over a
//! store that already holds the seat's board: the daemon's first idle pass is the one that relayed
//! it. A `wait` on the child then answered exit 10 with the seat's question, addressed back to the
//! seat - a card the seat could answer for the operator.

#[path = "support/world.rs"]
mod world;

use std::time::{Duration, Instant};

use letibot_bridge::rooms;
use letibot_bridge::tools::{self, Bridge};
use letibot_room::Room;
use letibot_room::server::Server;
use letibot_tokencore::store::{TodoBy, TodoItem, TodoNeed, TodoStatus};
use serde_json::json;
use world::World;

const SEAT: &str = "lab2x1/cc-r404";
const ROW: &str = "Esc during a `!` run";
const QUESTION: &str = "Esc during a `!` run: interrupt it?";

/// Long enough for the daemon's first idle pass, which runs the moment the daemon opens, and short
/// enough that a child with nothing to say times out rather than ending the wait another way.
const WAIT: Duration = Duration::from_secs(4);

/// The row of the report: waiting on a child the seat started AND on the operator.
fn asking_a_child_and_the_operator(child: &str) -> TodoItem {
    TodoItem {
        content: ROW.into(),
        status: TodoStatus::InProgress,
        by: TodoBy::Model,
        when: None,
        needs: vec![
            TodoNeed::Child { id: child.into() },
            TodoNeed::Operator {
                question: QUESTION.into(),
                options: vec!["interrupt it".into(), "let it run".into()],
            },
        ],
        priority: None,
        raised_by: None,
    }
}

#[test]
fn a_wait_on_the_child_does_not_wake_on_the_seats_own_question() {
    let child = "mcp-seat-ask".to_string();
    let world =
        World::start_a_seats_child("seat-ask", SEAT, &[asking_a_child_and_the_operator(&child)]);
    assert_eq!(world.session, child);

    let (code, said) = tools::wait(&world.worktree(), &child, Instant::now() + WAIT);
    assert_ne!(
        code, 10,
        "the seat's own question is not an ask on its child: {said}"
    );

    let hub = world.registry.get(&child).expect("the child's hub");
    let open: Vec<String> = hub
        .snapshot()
        .open_decisions
        .into_iter()
        .map(|d| d.req_id)
        .collect();
    assert!(open.is_empty(), "the child holds no card: {open:?}");
    assert!(
        !hub.relayed_ids()
            .iter()
            .any(|id| id.starts_with("seat-ask:")),
        "and no relayed one: {:?}",
        hub.relayed_ids()
    );

    // And the seat's own view of what it may answer: the room holds no ask of it.
    let room_socket = world.dir.path().join("room.sock");
    let coordinator = Server::serve(&room_socket, Room::new()).expect("a coordinator");
    // SAFETY: one test per binary, and before the bridge reads either.
    unsafe {
        std::env::set_var("LETIBOT_ROOM_SOCKET", &room_socket);
        std::env::set_var(rooms::NAME_ENV, "cc@r404");
    }
    let bridge = Bridge::with_room_socket(room_socket);
    let asks = rooms::call(bridge.rooms(), "room_asks", &json!({})).expect("the room answers");
    assert_eq!(asks["type"], json!("asks"), "{asks}");
    assert!(
        asks["of_me"].as_array().is_none_or(|a| a.is_empty()),
        "nothing asks the seat: {asks}"
    );
    coordinator.stop();
}
