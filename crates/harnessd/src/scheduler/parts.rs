//! The engine's three doors to the world - processes, the room and the board - as traits, so the
//! clock's rules are tested against fakes and the real doors stay thin.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use letibot_tools::exec::procs;

/// How a run ended: its exit code, or `None` when it was a signal or not our child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exit {
    pub code: Option<i32>,
}

pub trait Handle: Send {
    fn pid(&self) -> u32;
    fn start(&self) -> u64;
    /// `Some` once the process has ended.
    fn poll(&mut self) -> Option<Exit>;
    /// The whole process group: a run's children go with it.
    fn signal(&mut self, kill: bool);
}

pub trait Runner: Send {
    fn spawn(&self, dir: &Path) -> Result<Box<dyn Handle>, String>;
    /// A run a previous coordinator started, found again by pid and start time.
    fn adopt(&self, pid: u32, start: u64) -> Box<dyn Handle>;
}

pub trait Notify: Send {
    /// One `fyi` to `to`. The engine has no other way to speak, so it cannot announce.
    fn fyi(&self, to: &str, text: &str) -> Result<(), String>;
}

/// One board row: the words, and whether it is still running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub content: String,
    pub running: bool,
}

pub trait Board: Send {
    fn load(&self) -> Vec<Row>;
    fn write(&self, rows: &[Row]);
}

/// What became of the session a run started, from whoever can say. The engine asks when the
/// process watching a run ended and left no result: the work it started may well still be going.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEnd {
    /// Still working, so the run that started it is not over.
    Live,
    /// Over, and its own record says how: whether the last turn ended on an answer, and its words.
    Ended { ok: bool, said: String },
    /// Nobody can say. `why` names which half is missing - no daemon answers, or the one that does
    /// does not know the session - because the failure a person can act on is the one that says
    /// what is missing.
    Unknown { why: String },
}

/// The engine's fourth door: the session a run started. A run is keyed on the session, not on the
/// process that watched it: a coordinator dies - an update, a kill, the unit that hosts it
/// restarting - and the session it prompted goes on working.
pub trait Watch: Send {
    fn session_end(&self, asked: &super::RunSession) -> SessionEnd;
}

/// Spawns `argv + [run dir]` in its own process group, output to `<run dir>/log`.
pub struct ProcessRunner {
    argv: Vec<String>,
}

impl ProcessRunner {
    pub fn new(argv: Vec<String>) -> ProcessRunner {
        ProcessRunner { argv }
    }
}

struct ChildHandle {
    child: Child,
    start: u64,
}

struct Adopted {
    pid: u32,
    start: u64,
}

fn killpg(pid: u32, kill: bool) {
    let sig = if kill { libc::SIGKILL } else { libc::SIGTERM };
    // SAFETY: a plain syscall on a group this engine started; a stale group answers ESRCH.
    unsafe {
        libc::killpg(pid as libc::pid_t, sig);
    }
}

impl Handle for ChildHandle {
    fn pid(&self) -> u32 {
        self.child.id()
    }
    fn start(&self) -> u64 {
        self.start
    }
    fn poll(&mut self) -> Option<Exit> {
        match self.child.try_wait() {
            Ok(Some(st)) => Some(Exit { code: st.code() }),
            Ok(None) => None,
            Err(_) => Some(Exit { code: None }),
        }
    }
    fn signal(&mut self, kill: bool) {
        killpg(self.child.id(), kill);
    }
}

impl Handle for Adopted {
    fn pid(&self) -> u32 {
        self.pid
    }
    fn start(&self) -> u64 {
        self.start
    }
    fn poll(&mut self) -> Option<Exit> {
        (!procs::alive(self.pid, self.start)).then_some(Exit { code: None })
    }
    fn signal(&mut self, kill: bool) {
        if procs::alive(self.pid, self.start) {
            killpg(self.pid, kill);
        }
    }
}

impl Runner for ProcessRunner {
    fn spawn(&self, dir: &Path) -> Result<Box<dyn Handle>, String> {
        let log = std::fs::File::create(dir.join("log"))
            .map_err(|e| format!("{}: {e}", dir.join("log").display()))?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        let (program, args) = self
            .argv
            .split_first()
            .ok_or_else(|| "no runner program".to_string())?;
        let child = Command::new(program)
            .args(args)
            .arg(dir)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(err)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("starting `{program}`: {e}"))?;
        let start = procs::read(child.id()).map(|p| p.start).unwrap_or(0);
        Ok(Box::new(ChildHandle { child, start }))
    }

    fn adopt(&self, pid: u32, start: u64) -> Box<dyn Handle> {
        Box::new(Adopted { pid, start })
    }
}

/// The scheduler's seat in the room: an external named `scheduler`, connected on first use.
pub struct RoomNotify {
    socket: PathBuf,
    room: String,
    id: String,
    client: Mutex<Option<letibot_room::client::Client>>,
}

impl RoomNotify {
    pub fn new(socket: PathBuf, room: String, here: &str) -> RoomNotify {
        RoomNotify {
            socket,
            room,
            id: format!("{here}/{}", super::SEAT),
            client: Mutex::new(None),
        }
    }
}

/// The one frame the scheduler sends: an `fyi` to the owner in the host room.
pub fn fyi_request(n: u64, to: &str, text: &str) -> letibot_room::Request {
    letibot_room::Request::Say {
        id: format!("sched-{n}"),
        room: String::new(),
        text: text.to_string(),
        to: Some(to.to_string()),
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind: letibot_room::SayKind::Fyi,
    }
}

impl Notify for RoomNotify {
    fn fyi(&self, to: &str, text: &str) -> Result<(), String> {
        let mut g = self.client.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_none_or(|c| !c.connected()) {
            let wake: letibot_room::client::Wake = std::sync::Arc::new(|_| {});
            let c = letibot_room::client::Client::connect_seated(
                &self.socket,
                letibot_room::Speaker::top_level(super::SEAT),
                self.room.clone(),
                letibot_room::chat::Seat::External,
                self.id.clone(),
                super::SEAT,
                wake,
            )
            .map_err(|e| e.0)?;
            *g = Some(c);
        }
        let c = g.as_ref().expect("connected above");
        match c.request(&fyi_request(super::now_ms(), to, text)) {
            Ok(letibot_room::Response::Refused { why, .. }) => Err(format!("{why:?}")),
            Ok(_) => Ok(()),
            Err(e) => Err(e.0),
        }
    }
}

/// The seat's board in the box store, where head-api's `/v1/seats` reads every seat's.
pub struct StoreBoard {
    store: Option<PathBuf>,
    seat: String,
}

impl StoreBoard {
    pub fn new(store: Option<PathBuf>, here: &str) -> StoreBoard {
        StoreBoard {
            store,
            seat: format!("{here}/{}", super::SEAT),
        }
    }

    fn open(&self) -> Option<letibot_tokencore::store::Store> {
        let dir = self.store.as_ref()?;
        letibot_tokencore::store::Store::open_set_existing(dir, "000000000000").ok()
    }
}

impl Board for StoreBoard {
    fn load(&self) -> Vec<Row> {
        let Some(s) = self.open() else {
            return Vec::new();
        };
        s.seat_todos(&self.seat)
            .unwrap_or_default()
            .into_iter()
            .map(|t| Row {
                running: t.status == letibot_tokencore::store::TodoStatus::InProgress,
                content: t.content,
            })
            .collect()
    }

    fn write(&self, rows: &[Row]) {
        let Some(s) = self.open() else { return };
        let items: Vec<letibot_tokencore::store::TodoItem> = rows
            .iter()
            .filter_map(|r| {
                serde_json::from_value(serde_json::json!({
                    "content": r.content,
                    "status": if r.running { "in_progress" } else { "completed" },
                }))
                .ok()
            })
            .collect();
        if let Err(e) = s.put_seat_todos(&self.seat, &items) {
            eprintln!("scheduler: the board did not save: {e}");
        }
    }
}

/// The real door: a read-only head on the session's daemon, reading what it says about the
/// session. An attach is not a prompt - it writes nothing to the journal - so asking does not make
/// a session busy and does not hold that daemon's re-exec off, which reads the journal's last
/// event and not its heads.
pub struct SessionWitness {
    store: Option<PathBuf>,
}

impl SessionWitness {
    pub fn new(store: Option<PathBuf>) -> SessionWitness {
        SessionWitness { store }
    }

    /// The socket of the daemon holding `session`, for a run that recorded none: the writer row
    /// names the process, the launcher's runtime record names the socket that process answers on.
    fn socket_of(&self, session: &str) -> Option<PathBuf> {
        let store = self.store.as_ref().and_then(|d| {
            letibot_tokencore::store::Store::open_set_reader(d, "000000000000").ok()
        })?;
        let w = store.session_writer(session).ok().flatten()?;
        letibot_tools::lifecycle::daemon_records_in(&letibot_tools::lifecycle::rundir())
            .into_iter()
            .find(|(_, _, pid, _)| *pid == Some(w.pid))
            .map(|(_, _, _, sock)| PathBuf::from(sock))
            .filter(|p| !p.as_os_str().is_empty())
    }
}

impl Watch for SessionWitness {
    fn session_end(&self, asked: &super::RunSession) -> SessionEnd {
        let unknown = |why: String| SessionEnd::Unknown { why };
        let socket = if asked.socket.is_empty() {
            self.socket_of(&asked.session)
        } else {
            Some(PathBuf::from(&asked.socket))
        };
        let Some(socket) = socket else {
            return unknown(format!(
                "no daemon is recorded as holding {}",
                asked.session
            ));
        };
        // The daemon's OWN session, not the one asked about: the answer is in `sessions`, which
        // lists every session it holds and every one in its store, while an attach to a session it
        // has closed is refused instead of answered.
        let caps = letibot_sessionlog::protocol::Caps {
            can_decide: false,
            ..Default::default()
        };
        let (mut head, hello, _reader) = match letibot_sessionlog::client::HeadClient::attach(
            &socket,
            "",
            0,
            "remote",
            "scheduler",
            caps,
        ) {
            Ok(v) => v,
            Err(_) => {
                return unknown(format!("no daemon answers on {}", socket.display()));
            }
        };
        let _ = head.detach();
        let letibot_sessionlog::protocol::ServerFrame::Hello { sessions, .. } = hello else {
            return unknown(format!(
                "the daemon on {} answered with something but its sessions",
                socket.display()
            ));
        };
        let Some(b) = sessions.into_iter().find(|b| b.session_id == asked.session) else {
            return unknown(format!(
                "the daemon on {} does not know {}",
                socket.display(),
                asked.session
            ));
        };
        if b.status.running {
            return SessionEnd::Live;
        }
        // Nothing has happened in the session since the run's prompt went in: it is queued, or it
        // was lost. Neither is an ending, and the run's own deadline is the backstop on it.
        if asked.sent_ms > 0 && b.status.last_ms <= asked.sent_ms {
            return SessionEnd::Live;
        }
        match b.stored_end {
            Some(letibot_sessionlog::registry::StoredEnd::Answered { first_line }) => {
                SessionEnd::Ended {
                    ok: true,
                    said: first_line,
                }
            }
            Some(letibot_sessionlog::registry::StoredEnd::MidTurn) => SessionEnd::Ended {
                ok: false,
                said: "its last turn was cut rather than answered".into(),
            },
            None => SessionEnd::Ended {
                ok: false,
                said: "it has no rows at all: the prompt never reached it".into(),
            },
        }
    }
}
