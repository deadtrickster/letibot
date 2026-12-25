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
