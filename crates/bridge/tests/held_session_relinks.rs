//! A session this bridge holds outlives its daemon. A restart on the same socket says `Bye`, and
//! the next `leticode_send` reattaches the same role and goes through.
//!
//! The restart happens while two sends are in flight, both waiting on a daemon that has bound its
//! socket but not answered yet, as a daemon resuming a long session does. Each of them reattaches,
//! and the bridge must end with one head it can reap. The daemon then restarts once more, and a send
//! after that must reach it rather than the closed head.

#[path = "support/world.rs"]
mod world;

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use letibot_bridge::tools::{self, Bridge};
use letibot_sessionlog::testing::wait_until;
use serde_json::{Value, json};
use world::World;

const PATIENCE: Duration = Duration::from_secs(60);

/// A head may not be attached from a tool call's process group (`peer::in_daemon_tree`), and a
/// fixture run from inside a session is in one.
fn leave_the_tools_process_group() {
    // SAFETY: `setsid` takes no arguments and returns -1 where it cannot; a failure leaves this
    // process where it was.
    unsafe {
        libc::setsid();
    }
}

/// The socket the bridge dials, in front of the daemon's. Shut, it accepts and keeps each head's
/// first frame: a daemon that is bound and not answering yet.
struct Door {
    path: PathBuf,
    state: Arc<(Mutex<(bool, usize)>, Condvar)>,
}

impl Door {
    fn open(daemon: &Path, path: PathBuf) -> Door {
        let listener = UnixListener::bind(&path).expect("bind the door");
        let state: Arc<(Mutex<(bool, usize)>, Condvar)> =
            Arc::new((Mutex::new((true, 0)), Condvar::new()));
        let shared = state.clone();
        let daemon = daemon.to_path_buf();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else { return };
                let (shared, daemon) = (shared.clone(), daemon.clone());
                std::thread::spawn(move || pass(client, &daemon, &shared));
            }
        });
        Door { path, state }
    }

    fn shut(&self) {
        self.state.0.lock().unwrap().0 = false;
    }

    fn unshut(&self) {
        self.state.0.lock().unwrap().0 = true;
        self.state.1.notify_all();
    }

    /// Heads that sent their first frame while the door was shut.
    fn waiting(&self) -> usize {
        self.state.0.lock().unwrap().1
    }
}

/// One connection through the door. A connect with nothing sent is `is_up`'s probe.
fn pass(mut client: UnixStream, daemon: &Path, state: &(Mutex<(bool, usize)>, Condvar)) {
    let mut first = [0u8; 65536];
    let n = match client.read(&mut first) {
        Ok(0) | Err(_) => return,
        Ok(n) => n,
    };
    {
        let mut g = state.0.lock().unwrap();
        if !g.0 {
            g.1 += 1;
            while !g.0 {
                g = state.1.wait(g).unwrap();
            }
        }
    }
    let deadline = Instant::now() + PATIENCE;
    let mut up = loop {
        match UnixStream::connect(daemon) {
            Ok(s) => break s,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => panic!("the daemon behind the door: {e}"),
        }
    };
    if up.write_all(&first[..n]).is_err() {
        return;
    }
    let (mut c2, mut u2) = (client.try_clone().unwrap(), up.try_clone().unwrap());
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut c2, &mut u2);
        let _ = u2.shutdown(std::net::Shutdown::Write);
    });
    let _ = std::io::copy(&mut up, &mut client);
    let _ = client.shutdown(std::net::Shutdown::Both);
}

fn held(bridge: &Bridge) -> Vec<String> {
    bridge.list()["sessions"]
        .as_array()
        .expect("a list")
        .iter()
        .filter_map(|s| s["session"].as_str().map(str::to_string))
        .collect()
}

/// The bridge's `leticode_list` row for `session`, while it holds one.
fn row(bridge: &Bridge, session: &str) -> Option<Value> {
    bridge.list()["sessions"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|s| s["session"] == session)
        .cloned()
}

fn send(bridge: &Bridge, session: &str, text: &str) -> Result<Value, String> {
    tools::call(
        bridge,
        "leticode_send",
        &json!({ "session": session, "text": text }),
    )
}

fn reached(world: &World, text: &str) -> bool {
    world.fake.requests().iter().any(|b| b.contains(text))
}

#[test]
fn a_held_session_is_driven_again_after_its_daemon_restarts() {
    leave_the_tools_process_group();
    let mut world = World::start("relink");
    let door = Door::open(&world.socket, world.dir.path().join("door.sock"));
    // SAFETY: one test per binary, set before the bridge resolves a daemon.
    unsafe { std::env::set_var("LETIBOT_SOCKET", &door.path) };
    let bridge = Arc::new(Bridge::new());
    let worktree = world.worktree();
    let session = world.session.clone();

    let attached = bridge
        .attach(&worktree, &session, false)
        .expect("the bridge drives the session");
    assert_eq!(attached["watch_only"], json!(false), "{attached}");
    send(&bridge, &session, "first-marker: one").expect("a send before any restart");
    wait_until("the first line to reach the model", || {
        reached(&world, "first-marker")
    });

    // A restart whose daemon is bound and not answering while two sends reattach.
    door.shut();
    world.restart();
    wait_until("the head the old daemon said Bye to is still held", || {
        !held(&bridge).contains(&session)
    });
    let racers: Vec<_> = ["race-a-marker: two", "race-b-marker: two"]
        .into_iter()
        .map(|text| {
            let (bridge, session) = (bridge.clone(), session.clone());
            std::thread::spawn(move || send(&bridge, &session, text))
        })
        .collect();
    wait_until("both sends to reach the door", || door.waiting() == 2);
    door.unshut();
    for r in racers {
        r.join()
            .expect("the send thread")
            .expect("a send after the restart");
    }
    wait_until("both lines to reach the model", || {
        reached(&world, "race-a-marker") && reached(&world, "race-b-marker")
    });

    // And once more: whichever head the bridge kept is the one this `Bye` reaches.
    world.restart();
    wait_until("the bridge to see the second Bye", || {
        row(&bridge, &session).is_none_or(|r| !r["closed"].is_null())
    });
    send(&bridge, &session, "after-marker: three").expect("a send after the second restart");
    wait_until(
        "the line after the second restart to reach the model",
        || reached(&world, "after-marker"),
    );
    let row = row(&bridge, &session).expect("the session is held again");
    assert!(row["closed"].is_null(), "held on a closed link: {row}");
    assert_eq!(row["watch_only"], json!(false), "driving, as before: {row}");
}
