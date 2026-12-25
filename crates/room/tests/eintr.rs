//! A signal that lands mid-read is not the end of a connection. Every thread of this process is
//! signalled through a handler installed without `SA_RESTART`, so each blocking read and write on
//! both ends of the socket can fail with `EINTR`, as a socket with a timeout does under any signal.
//! Its own binary: the handler is process-wide.
#![cfg(target_os = "linux")]

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{Event, HOST_ROOM, Message, Request, Response, Room, SayKind, Speaker};

mod support;

use support::wait_until;

static CAUGHT: AtomicU64 = AtomicU64::new(0);

extern "C" fn caught(_: libc::c_int) {
    CAUGHT.fetch_add(1, Ordering::Relaxed);
}

/// SIGUSR1 caught with no `SA_RESTART`: an interrupted call returns `EINTR` instead of resuming.
fn catch_without_restart() {
    // SAFETY: a zeroed sigaction with a handler that touches one atomic.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = caught as *const () as libc::sighandler_t;
        sa.sa_flags = 0;
        libc::sigemptyset(&mut sa.sa_mask);
        assert_eq!(libc::sigaction(libc::SIGUSR1, &sa, std::ptr::null_mut()), 0);
    }
}

/// Signals every thread of this process until dropped. A process-directed `kill` would mostly
/// reach the main thread, which reads nothing.
struct Spray(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);

impl Spray {
    fn start() -> Spray {
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let h = std::thread::spawn(move || {
            // SAFETY: `gettid` takes no arguments.
            let me = unsafe { libc::gettid() };
            let pid = std::process::id() as libc::pid_t;
            while !done.load(Ordering::Relaxed) {
                for t in std::fs::read_dir("/proc/self/task").into_iter().flatten() {
                    let Some(tid) = t
                        .ok()
                        .and_then(|t| t.file_name().to_str()?.parse::<libc::pid_t>().ok())
                    else {
                        continue;
                    };
                    if tid != me {
                        // SAFETY: integer arguments only; a thread gone since the listing gets ESRCH.
                        unsafe { libc::syscall(libc::SYS_tgkill, pid, tid, libc::SIGUSR1) };
                    }
                }
                std::thread::sleep(Duration::from_micros(200));
            }
        });
        Spray(stop, Some(h))
    }
}

impl Drop for Spray {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
        if let Some(h) = self.1.take() {
            let _ = h.join();
        }
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn chatty(server: &Server, session: &str) -> (Client, mpsc::Receiver<Message>) {
    let wake = Arc::new(|_: &Event| {});
    let c = Client::connect(server.path(), Speaker::top_level(session), wake)
        .unwrap_or_else(|e| panic!("`{session}` must connect: {e}"));
    let (tx, heard) = mpsc::channel();
    let tx = Mutex::new(tx);
    c.on_chat(Arc::new(move |m: &Message, _| {
        let _ = tx.lock().expect("the heard lock").send(m.clone());
    }));
    (c, heard)
}

#[test]
fn signals_mid_read_drop_no_room_connection() {
    catch_without_restart();
    let scratch =
        Scratch(std::env::temp_dir().join(format!("letibot-room-eintr-{}", std::process::id())));
    std::fs::create_dir_all(&scratch.0).expect("a scratch directory");
    let server = Server::serve(&scratch.0.join("room.sock"), Room::new()).expect("a socket");
    server.with_budget(10_000);

    // The control: a raw read on a quiet socket does see `EINTR` while the spray runs, so the
    // room's readers below are interrupted too.
    let (mut quiet, mut far) = UnixStream::pair().expect("a pair");
    let raw = std::thread::spawn(move || {
        let mut interrupted = 0u64;
        let mut b = [0u8; 1];
        loop {
            match quiet.read(&mut b) {
                Err(e) if e.kind() == ErrorKind::Interrupted => interrupted += 1,
                _ => return interrupted,
            }
        }
    });

    let spray = Spray::start();
    let (listener, heard) = chatty(&server, "s-listener");
    let (poster, _) = chatty(&server, "s-poster");
    const SAID: usize = 300;
    for i in 0..SAID {
        let answer = poster
            .request(&Request::Say {
                id: format!("s{i}"),
                room: HOST_ROOM.to_string(),
                text: format!("line {i}"),
                to: None,
                thread: None,
                refs: Vec::new(),
                attachments: Vec::new(),
                kind: SayKind::Announce,
            })
            .unwrap_or_else(|e| panic!("say {i}: {e}"));
        assert!(matches!(answer, Response::Said { .. }), "{answer:?}");
        // Handshakes run under the spray too: the hello read has a timeout on both ends.
        if i % 30 == 0 {
            let (fresh, _) = chatty(&server, &format!("s-fresh-{i}"));
            drop(fresh);
        }
    }
    let mut got = 0;
    while got < SAID {
        heard
            .recv_timeout(support::PATIENCE)
            .unwrap_or_else(|_| panic!("only {got} of {SAID} lines reached the listener"));
        got += 1;
    }
    drop(spray);
    far.write_all(b"x").expect("the control's end");
    let interrupted = raw.join().expect("the control");

    assert!(
        CAUGHT.load(Ordering::Relaxed) > 0 && interrupted > 0,
        "the spray must interrupt reads: {} signals, {interrupted} EINTRs on the control",
        CAUGHT.load(Ordering::Relaxed)
    );
    assert_eq!(
        listener.last_failure(),
        None,
        "the listener's connection held"
    );
    assert_eq!(poster.last_failure(), None, "the poster's connection held");
    wait_until("the fresh clients to be gone", || server.connections() == 2);
    drop(listener);
    drop(poster);
    server.stop();
}
