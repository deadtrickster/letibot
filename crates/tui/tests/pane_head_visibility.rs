//! A head parked on a `!term` pane still says whether a person can see it.
//!
//! While a pane owns the keyboard the read goes to the program as bytes, and the decoded `Key`s —
//! the head's own reading of the SAME read — are dropped. Dropping them dropped the terminal's
//! reports about ITSELF with them: `ClientFrame::HeadVisibility` is what decides which of the
//! daemon's queues this session's next model request joins (`interactive` while a person is
//! waiting, `batch` otherwise), so a head nobody is looking at kept the priority of one somebody
//! was. These drive the driver's own loop against a daemon drawn on the wire and assert on the
//! frames it read.

use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use letibot_sessionlog::ScrubReport;
use letibot_sessionlog::protocol::{ClientFrame, PROTOCOL_VERSION, ServerFrame};
use letibot_sessionlog::registry::SessionWiring;
use letibot_sessionlog::wire::{FrameReader, FrameWriter};

use letibot_tui::app::App;
use letibot_tui::app::{Key, key_of};
use letibot_tui::driver::Link;
use letibot_tui::ui::render::RenderConfig;

const SESSION: &str = "s-pane-vis";

fn socket_path(tag: &str) -> PathBuf {
    let mut p = letibot_sessionlog::testing::scratch_root();
    p.push(format!("letibot-panevis-{tag}-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

fn hello() -> ServerFrame {
    ServerFrame::Hello {
        protocol_version: PROTOCOL_VERSION,
        session_id: SESSION.into(),
        head_id: "h1".into(),
        dropped: 0,
        snapshot: None,
        resumed_from: None,
        scrubbed: ScrubReport::default(),
        wiring: SessionWiring::default(),
        sessions: Vec::new(),
    }
}

/// A daemon drawn on the wire: `TermOpen` gets a numbered pane and a screen, `TermStatus` gets what
/// it is holding. Every frame the head sent is handed back to the test, in the order it arrived.
fn scripted_daemon(path: PathBuf) -> Receiver<ClientFrame> {
    let (tx, rx) = std::sync::mpsc::channel();
    let listener = UnixListener::bind(&path).expect("the socket binds");
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("the attach");
        let mut r = FrameReader::new(stream.try_clone().unwrap());
        let mut w = FrameWriter::new(stream);
        w.write(&hello()).unwrap();
        let mut running: Option<String> = None;
        while let Ok(f) = r.read::<ClientFrame>() {
            match &f {
                ClientFrame::TermOpen { line, .. } => {
                    running = Some(
                        line.strip_prefix("!term ")
                            .unwrap_or(line)
                            .trim()
                            .to_string(),
                    );
                    w.write(&ServerFrame::TermAttached {
                        pane: 1,
                        command: running.clone().unwrap_or_default(),
                        opened: true,
                    })
                    .unwrap();
                    w.write(&ServerFrame::TermOutput {
                        pane: 1,
                        bytes: b"\x1b[2J\x1b[Hnano's screen\r\n".to_vec(),
                    })
                    .unwrap();
                }
                ClientFrame::TermStatus => {
                    w.write(&ServerFrame::TermStatus {
                        panes: running
                            .clone()
                            .map(|command| letibot_sessionlog::PaneBrief { pane: 1, command })
                            .into_iter()
                            .collect(),
                    })
                    .unwrap();
                }
                _ => {}
            }
            let _ = tx.send(f);
        }
    });
    rx
}

fn app() -> App {
    App::new(RenderConfig {
        width: 100,
        color: false,
        ..RenderConfig::default()
    })
}

/// The keys this head reads from `raw`, exactly as the head's reader does: rano decodes the bytes,
/// [`key_of`] says what they mean. A focus report and a surface report are keys here, and this is
/// the read the pane's program is handed as well.
fn decode(raw: &[u8]) -> Vec<Key> {
    rano::term::decode(raw)
        .into_iter()
        .filter_map(key_of)
        .collect()
}

/// One pass of the driver's loop, with the bytes and the keys one terminal read produced from
/// them. A test has no terminal, so the drawing goes to a sink.
fn step(link: &mut Link, a: &mut App, raw: &[u8]) {
    let mut sink = |_lines: &[String], _cursor| {};
    link.tick(a, (100, 30), &decode(raw), raw, &mut sink);
}

/// How long a wait for a fact about two threads in THIS process may take before it is a hang: the
/// head and the scripted daemon are both here, so a frame is one socket write and one wake-up.
const PATIENCE: Duration = Duration::from_secs(60);

/// How long the daemon is given to forward frames the head has already written. An absence can
/// only be watched for, and the head's write is synchronous, so this window is the daemon thread's
/// chance to read what was written — the one wait here that is a window and not a condition.
const ABSENCE_WINDOW: Duration = Duration::from_secs(2);

/// Pump the driver's loop until the head has got where the test is going: ticking until passes
/// change nothing is a bet that the daemon thread is scheduled within a hundred milliseconds.
fn settle_until(link: &mut Link, a: &mut App, what: &str, ready: impl Fn(&mut App) -> bool) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        step(link, a, &[]);
        if ready(a) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "waited {PATIENCE:?} for {what}; the screen is {:?}",
            a.screen(100, 30)
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Everything the daemon read, up to the frame `ready` names — so *this reached the daemon* waits
/// for the frame instead of for a pause. Returns what it collected, so a failure prints them.
fn frames_until(
    frames: &Receiver<ClientFrame>,
    what: &str,
    mut ready: impl FnMut(&[ClientFrame]) -> bool,
) -> Vec<ClientFrame> {
    let deadline = Instant::now() + PATIENCE;
    let mut out: Vec<ClientFrame> = Vec::new();
    loop {
        match frames.recv_timeout(Duration::from_millis(20)) {
            Ok(f) => out.push(f),
            // The daemon's thread is gone, which is a fact about the fixture and not a wait.
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return out,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if ready(&out) {
            return out;
        }
        assert!(
            Instant::now() < deadline,
            "waited {PATIENCE:?} for {what}; the daemon read {out:?}"
        );
    }
}

/// Whatever is already in the channel, without waiting.
fn clear(frames: &Receiver<ClientFrame>) -> Vec<ClientFrame> {
    let mut out = Vec::new();
    while let Ok(f) = frames.try_recv() {
        out.push(f);
    }
    out
}

/// Drain a window, so that what the next read collects is that read's and nothing else: the
/// attach's own report and the pane's open were written by the ticks above, and this is only the
/// daemon's chance to forward them. See [`ABSENCE_WINDOW`].
fn quiet(frames: &Receiver<ClientFrame>) {
    let deadline = Instant::now() + ABSENCE_WINDOW;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if left.is_zero() {
            break;
        }
        if frames.recv_timeout(left).is_err() {
            break;
        }
    }
    let _ = clear(frames);
}

/// Wait until the head and the daemon have met.
///
/// The `Hello` is taken the way `head::run` takes it: off the reader, ahead of the loop, and said
/// back with `seated_by`. That is not ceremony. `HeadClient::start_attach` leaves the peer version
/// at 0, and a client that believes the daemon speaks 0 sends nothing the version gate holds - the
/// visibility report among them - so the fixture answers it on the head's own first-attach path.
/// The drain now takes the same seating from any `Hello` it reads, which is the reconnect's path,
/// and `tests/reconnect.rs` is what holds that one.
fn attach(link: &mut Link, a: &mut App, frames: &Receiver<ClientFrame>) {
    let hello = link
        .frames()
        .recv_timeout(PATIENCE)
        .expect("the Hello arrives")
        .frame();
    link.seated_by(&hello);
    a.apply(hello);
    // A `TermStatus` in the channel is a full round trip, since the `Hello` was on the socket
    // before it. The loop is pumped while it waits, because the ask is queued by the `Hello` and
    // written by the next `tick`.
    let deadline = Instant::now() + PATIENCE;
    loop {
        step(link, a, &[]);
        if clear(frames)
            .iter()
            .any(|f| matches!(f, ClientFrame::TermStatus))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "waited {PATIENCE:?} for the attach's own TermStatus; the screen is {:?}",
            a.screen(100, 30)
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The head's own word, if this frame is one.
fn said_visible(f: &ClientFrame) -> Option<bool> {
    match f {
        ClientFrame::HeadVisibility { visible } => Some(*visible),
        _ => None,
    }
}

/// One read of the outer terminal, and the word the head owed the daemon for it. The channel was
/// quiet before the read (see [`quiet`]) and one report moves the head's answer at most once, so
/// the report collected here is this read's.
fn one_word(link: &mut Link, a: &mut App, frames: &Receiver<ClientFrame>, raw: &[u8]) -> bool {
    step(link, a, raw);
    let got = frames_until(frames, "the head's word about a terminal report", |fs| {
        fs.iter().any(|f| said_visible(f).is_some())
    });
    let said: Vec<bool> = got.iter().filter_map(said_visible).collect();
    assert_eq!(
        said.len(),
        1,
        "{} is one report and owes one word: {got:?}",
        String::from_utf8_lossy(raw)
    );
    // Anything the pane was sent stays out of the way: this asserts only on the head's own word.
    let _ = clear(frames);
    said[0]
}

/// The reports, in order, and the word the head sent for each - with the keyboard held by a
/// `!term` pane or by the composer. `nano` is the pane's program and never asks for focus events,
/// which is what decides the BYTES; the head's word is decided by the same two reports either way.
fn words(tag: &str, with_pane: bool) -> Vec<bool> {
    let path = socket_path(tag);
    let frames = scripted_daemon(path.clone());
    let mut a = app();
    let mut link = Link::open(&path, SESSION, 0, "tui", tag).expect("attach");
    attach(&mut link, &mut a, &frames);
    if with_pane {
        step(&mut link, &mut a, b"!term nano\r");
        settle_until(&mut link, &mut a, "the pane to own the keyboard", |a| {
            a.pane_open()
        });
    }
    quiet(&frames);
    [
        b"\x1b[O".as_slice(),       // `?1004`: the window lost the keyboard
        b"\x1b[?999;2n".as_slice(), // mode 2033: its pixels are off screen
        b"\x1b[?999;1n".as_slice(), // mode 2033: on screen again
        b"\x1b[I".as_slice(),       // `?1004`: and it has the keyboard back
    ]
    .into_iter()
    .map(|raw| one_word(&mut link, &mut a, &frames, raw))
    .collect()
}

/// The four reports, and the answer to each: hidden by the focus-out, still hidden by the surface
/// going on screen while the keyboard is elsewhere, visible again when both are positive. Every
/// one of them is a word the daemon weighs - which queue this session's next request joins.
#[test]
fn a_head_parked_on_a_pane_says_when_the_person_stops_looking() {
    assert_eq!(
        words("parked", true),
        vec![false, false, false, true],
        "a pane owning the keyboard does not make the head blind to its own window"
    );
}

/// The same four reports with no pane at all, and the same four words: the pane takes the
/// keystrokes and the mouse, and nothing else. This is the other half of the claim - the fix is
/// the two paths agreeing, not one path inventing a rule of its own.
#[test]
fn the_same_reports_say_the_same_words_with_no_pane_open() {
    assert_eq!(
        words("no-pane", false),
        vec![false, false, false, true],
        "the composer owning the keyboard is not a different rule"
    );
}
