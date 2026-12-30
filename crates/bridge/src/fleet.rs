//! Every package session on this box, from any daemon: the sessions come from the shared store,
//! the live state from each folder's own daemon. Nothing here starts a daemon.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, ClientFrame, PromptDelivery, ServerFrame};
use letibot_sessionlog::registry::SessionBrief;
use letibot_sessionlog::wire::{FrameReader, FrameWriter, MAX_DAEMON_FRAME_BYTES, WireError};
use letibot_sessionlog::{Fleet, FleetRow, FleetState, SessionOrigin};
use letibot_tools::builtins::task::Placement;
use serde_json::{Value, json};

use crate::daemon::{is_up, key, rundir, socket_in};

/// How long a daemon has to answer the attach, connect and `Hello` together.
pub const ATTACH_TIMEOUT: Duration = Duration::from_secs(5);

/// A package whose daemon is stopped is listed while its last activity is this recent.
pub const STOPPED_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

/// Package sessions of daemons other than `own`, newest activity first: every one whose daemon
/// is running, and stopped ones active within [`STOPPED_WINDOW_MS`]. The older stopped ones are
/// counted in `unlisted`. A store that cannot be read is an error and not an empty fleet.
pub fn scan(store: &Path, own: &Path) -> Result<Fleet, String> {
    scan_in(store, own, &rundir(), now_ms(), ATTACH_TIMEOUT)
}

fn now_ms() -> i64 {
    letibot_sessionlog::registry::now_ms() as i64
}

/// The reader a head holds: the folder it was started in decides which daemon is its own. A scan
/// that fails reads as no fleet.
pub fn reader() -> letibot_sessionlog::FleetReader {
    std::sync::Arc::new(|| {
        let d = match std::env::current_dir()
            .map_err(|e| e.to_string())
            .and_then(|cwd| crate::daemon::resolve(&cwd))
        {
            Ok(d) => d,
            Err(_) => return Fleet::default(),
        };
        scan(&d.store, &d.workspace).unwrap_or_default()
    })
}

pub fn scan_in(
    store: &Path,
    own: &Path,
    rundir: &Path,
    now: i64,
    timeout: Duration,
) -> Result<Fleet, String> {
    let store = crate::store::open_read(store, "session", Some(own)).map_err(|e| e.to_string())?;
    let mut stored = store.list_sessions().map_err(|e| e.to_string())?;
    let origin_of = |s: &letibot_tokencore::store::StoredSession| {
        s.origin
            .as_deref()
            .and_then(SessionOrigin::parse)
            .unwrap_or_default()
    };
    // The same test the picker and `--continue` use for the operator's own.
    let is_mine = |s: &letibot_tokencore::store::StoredSession| {
        letibot_sessionlog::is_operator_top_level(&letibot_sessionlog::GroupRow {
            id: &s.id,
            parent: s.parent_session_id.as_deref(),
            origin: origin_of(s),
            role: s.role.as_deref(),
            title: s.title.as_deref().unwrap_or(""),
        })
    };
    stored.retain(|s| {
        s.parent_session_id.is_none()
            && Path::new(&s.workspace_root) != own
            && (origin_of(s) == SessionOrigin::Package || is_mine(s))
    });
    stored.sort_by_key(|s| std::cmp::Reverse(s.last_activity_ms));
    let mut by_workspace: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, s) in stored.iter().enumerate() {
        by_workspace
            .entry(s.workspace_root.clone())
            .or_default()
            .push(i);
    }
    let mut out: Vec<Option<FleetRow>> = vec![None; stored.len()];
    let mut unlisted = 0usize;
    let mut mine = vec![false; stored.len()];
    for (workspace, members) in &by_workspace {
        let socket = socket_in(rundir, &key(Path::new(workspace)));
        let placement = letibot_sessionlog::placement::read(&socket);
        let live = if is_up(&socket) {
            Some(briefs_cached(&socket, &stored[members[0]].id, timeout).map(|(b, _)| b))
        } else {
            None
        };
        for &i in members {
            let s = &stored[i];
            mine[i] = is_mine(s);
            if live.is_none() && now.saturating_sub(s.last_activity_ms) > STOPPED_WINDOW_MS {
                if !mine[i] {
                    unlisted += 1;
                }
                continue;
            }
            let state = match &live {
                None => FleetState::DaemonDown,
                Some(Err(why)) => FleetState::Unreachable(why.clone()),
                Some(Ok(all)) => match all.iter().find(|b| b.session_id == s.id) {
                    Some(b) => match asks_of(b) {
                        (own, _) if b.waits_on_operator > 0 || own > 0 => FleetState::Asking,
                        _ if b.status.running => FleetState::Running,
                        _ => FleetState::Idle,
                    },
                    None => FleetState::Idle,
                },
            };
            out[i] = Some(FleetRow {
                id: s.id.clone(),
                title: s.title.clone().unwrap_or_default(),
                workspace: workspace.clone(),
                model: s.model_id.clone(),
                placement: placement.clone(),
                state,
            });
        }
    }
    let mut rows = Vec::new();
    let mut operators = Vec::new();
    for (i, row) in out.into_iter().enumerate() {
        if let Some(row) = row {
            if mine[i] {
                operators.push(row);
            } else {
                rows.push(row);
            }
        }
    }
    Ok(Fleet {
        rows,
        mine: operators,
        unlisted,
    })
}

/// Who holds a session open when the daemon serving its folder does not answer with it: the box
/// the claim names, the folder of the daemon its pid belongs to when a runtime record places it,
/// the pid, and when the claim was taken. A wake of this session answers `409 held_elsewhere`, so
/// a list carries the fact before the tap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// The claim's `host`: the box the holder runs on, `box` on the wire.
    pub host: String,
    /// The holder daemon's folder, or `None` when no runtime record names its pid.
    pub head: Option<String>,
    pub pid: u32,
    /// The claim's `claimed_ms`.
    pub since_ms: u64,
}

impl Held {
    pub fn to_json(&self) -> Value {
        json!({
            "box": self.host,
            "head": self.head,
            "pid": self.pid,
            "since_ms": self.since_ms,
        })
    }
}

/// One row of `GET /v1/sessions`, as LibreChat's picker reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadRow {
    pub id: String,
    pub title: String,
    pub model_id: String,
    pub llm: String,
    pub workspace: String,
    pub host: String,
    pub state: &'static str,
    pub live: bool,
    pub remote_control: bool,
    pub last_activity_ms: i64,
    pub open_cards: usize,
    /// How many of `open_cards` are board questions relayed onto the session from another seat's
    /// or session's board (`seat-ask:`, `relay-ask:`): the dock lists and answers them here, but
    /// they never block THIS session, so `state` does not count them (2026-12-26, additive).
    pub board_cards: usize,
    /// Another live process holds the session and its own daemon does not answer with it: the
    /// reason a wake would be `409 held_elsewhere`. `None` for every row a wake can act on.
    pub held: Option<Held>,
}

impl HeadRow {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "model_id": self.model_id,
            "llm": self.llm,
            "workspace": self.workspace,
            "host": self.host,
            "state": self.state,
            "live": self.live,
            "remote_control": self.remote_control,
            "last_activity_ms": self.last_activity_ms,
            "open_cards": self.open_cards,
            "board_cards": self.board_cards,
            "held": self.held.as_ref().map(Held::to_json),
        })
    }
}

/// A session's asks by whose they are: `(own, board)`. Own are the cards the session raised
/// (`adj-…`, `q-…`, a value ask) and its own board's rows waiting on the operator; board are the
/// questions relayed onto it from another seat's or session's board (`seat-ask:`, `relay-ask:`),
/// which the dock lists and answers here but which never block THIS session. A child's card is
/// neither: a chat never sees it. The daemon names the asker in `Pending::session` - the asking
/// seat's id on a relayed card, the session's own on its own - which is what tells the two apart
/// where an id prefix cannot (the session's own board rows are keyed `relay-ask:` too).
pub fn asks_of(b: &SessionBrief) -> (usize, usize) {
    b.pending.iter().fold((0, 0), |(own, board), p| {
        if p.session == b.session_id {
            (own + 1, board)
        } else if crate::head_api::is_board_ask(&p.ask) {
            (own, board + 1)
        } else {
            (own, board)
        }
    })
}

/// The state a reader draws a session in: `asking` while its own card or its own board's operator
/// row waits, `running` while a turn runs, else `idle`. One reading for the session list, the
/// status route, the picker and the fleet (`head_api::status_route`, `browser::sessions::list`).
/// Until 2026-12-26 every card in `pending` counted, so a question relayed from a Claude Code
/// seat's board made the main session look blocked on another seat's question.
pub fn state_of(b: &SessionBrief) -> &'static str {
    let (own, _) = asks_of(b);
    if b.waits_on_operator > 0 || own > 0 {
        "asking"
    } else if b.status.running {
        "running"
    } else {
        "idle"
    }
}

/// The box a folder's tools run on: the placement record beside its socket, else `local`.
pub fn placed_host(socket: &Path) -> String {
    letibot_sessionlog::placement::read(socket)
        .and_then(|s| Placement::parse(&s).ok())
        .and_then(|p| p.host().map(str::to_string))
        .unwrap_or_else(|| "local".to_string())
}

/// Every top-level session of this box the store knows, newest activity first: live rows get the
/// daemon's state and open card count, stored rows the daemon does not hold are `stopped`.
pub fn head_rows(
    store_path: &Path,
    rundir: &Path,
    box_host: &str,
    archived: bool,
    timeout: Duration,
) -> Result<Vec<HeadRow>, String> {
    head_rows_at(store_path, rundir, box_host, archived, timeout, false)
}

/// [`head_rows`] with each daemon read through [`briefs_cached`]: for a listing route, where a
/// burst of page loads is one question asked of every daemon many times in a second. A route that
/// acts on the answer - a wake, a start - reads [`head_rows`] and sees the daemon as it is now.
pub fn head_rows_cached(
    store_path: &Path,
    rundir: &Path,
    box_host: &str,
    archived: bool,
    timeout: Duration,
) -> Result<Vec<HeadRow>, String> {
    head_rows_at(store_path, rundir, box_host, archived, timeout, true)
}

fn head_rows_at(
    store_path: &Path,
    rundir: &Path,
    box_host: &str,
    archived: bool,
    timeout: Duration,
    cached: bool,
) -> Result<Vec<HeadRow>, String> {
    if !crate::store::exists(store_path) {
        return Ok(Vec::new());
    }
    let store = crate::store::open_read(store_path, "session", None).map_err(|e| e.to_string())?;
    let rows = store
        .list_sessions_archived(if archived {
            letibot_tokencore::store::Archived::Any
        } else {
            letibot_tokencore::store::Archived::No
        })
        .map_err(|e| e.to_string())?;
    let remote: std::collections::HashSet<String> = store
        .remote_control_sessions()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|s| s.id)
        .collect();
    let mut by_ws: BTreeMap<String, Vec<letibot_tokencore::store::StoredSession>> = BTreeMap::new();
    for s in rows {
        if s.parent_session_id.is_some() {
            continue;
        }
        by_ws.entry(s.workspace_root.clone()).or_default().push(s);
    }
    // A holder's folder, by pid: read once, and only when some row turns out to be held.
    let folders: std::sync::OnceLock<HashMap<u32, String>> = std::sync::OnceLock::new();
    let mut out = Vec::new();
    for (workspace, members) in by_ws {
        let socket = socket_in(rundir, &key(Path::new(&workspace)));
        let host = placed_host(&socket);
        let live: HashMap<String, SessionBrief> = if is_up(&socket) {
            let asked = if cached {
                briefs_cached(&socket, "", timeout).map(|(b, _)| b)
            } else {
                briefs(&socket, "", timeout)
            };
            asked
                .unwrap_or_default()
                .into_iter()
                .filter(|b| b.live)
                .map(|b| (b.session_id.clone(), b))
                .collect()
        } else {
            HashMap::new()
        };
        for s in members {
            let brief = live.get(&s.id);
            let (state, open_cards, board_cards) = match brief {
                Some(b) => (state_of(b), b.pending.len(), asks_of(b).1),
                None => ("stopped", 0, 0),
            };
            let title = s.title.clone().unwrap_or_default();
            let name = if title.trim().is_empty() {
                letibot_sessionlog::registry::short_id(&s.id)
            } else {
                title.trim().to_string()
            };
            out.push(HeadRow {
                id: s.id.clone(),
                title,
                model_id: format!("{name}@{box_host}"),
                llm: s
                    .provider_choice
                    .clone()
                    .filter(|p| !p.trim().is_empty())
                    .map(|p| letibot_sessionlog::protocol::model_word(&p).to_string())
                    .unwrap_or_else(|| s.model_id.clone()),
                workspace: workspace.clone(),
                host: host.clone(),
                state,
                live: brief.is_some(),
                remote_control: remote.contains(&s.id),
                last_activity_ms: s.last_activity_ms,
                open_cards,
                board_cards,
                // Only a row its own daemon did not answer with can be somebody else's: a live
                // one is held by the daemon that just said so, and waking it needs no refusal.
                held: if brief.is_none() {
                    letibot_harnessd::writer::holder(&store, &s.id)
                        .ok()
                        .flatten()
                        .map(|w| Held {
                            head: folders
                                .get_or_init(|| {
                                    letibot_tools::lifecycle::daemon_records_in(rundir)
                                        .into_iter()
                                        .filter_map(|(_, ws, pid, _)| pid.map(|p| (p, ws)))
                                        .collect()
                                })
                                .get(&w.pid)
                                .cloned(),
                            host: w.host,
                            pid: w.pid,
                            since_ms: w.claimed_ms,
                        })
                } else {
                    None
                },
            });
        }
    }
    out.sort_by(|a, b| {
        b.last_activity_ms
            .cmp(&a.last_activity_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

/// The distinct workspace roots of recent sessions, newest activity first, at most 20.
pub fn recent_folders(store_path: &Path) -> Result<Vec<String>, String> {
    if !crate::store::exists(store_path) {
        return Ok(Vec::new());
    }
    let store = crate::store::open_read(store_path, "session", None).map_err(|e| e.to_string())?;
    let mut rows = store.list_sessions().map_err(|e| e.to_string())?;
    rows.sort_by_key(|s| std::cmp::Reverse(s.last_activity_ms));
    let mut out: Vec<String> = Vec::new();
    for s in rows {
        if !out.iter().any(|w| w == &s.workspace_root) {
            out.push(s.workspace_root.clone());
        }
        if out.len() == 20 {
            break;
        }
    }
    Ok(out)
}

/// What the daemon at `socket` says it holds: the seatless read when the daemon answers it, and
/// the `Hello` of one attach to `session` when it does not. The ask runs on its own thread so a
/// daemon that accepts and never answers costs this scan `timeout` and not its life. The thread is
/// abandoned; it ends when the daemon closes the socket.
pub(crate) fn briefs(
    socket: &Path,
    session: &str,
    timeout: Duration,
) -> Result<Vec<SessionBrief>, String> {
    briefs_and_protocol(socket, session, timeout).map(|(b, _)| b)
}

/// [`briefs`], with the protocol the daemon named: an older one is a daemon still on a replaced
/// build, which a listing says rather than hides.
pub(crate) fn briefs_and_protocol(
    socket: &Path,
    session: &str,
    timeout: Duration,
) -> Result<(Vec<SessionBrief>, u32), String> {
    // The seatless read first: a listing of the box is not a head arriving in somebody's session.
    // A daemon older than the frame cannot parse it, and says so however it can - a hung-up socket,
    // a `Bye`, an answer of its own; it is then asked the old way for [`OLD_DAEMON_PROBE`], so a
    // burst of page loads does not knock on it once apiece.
    if !read_the_old_way(socket) {
        // The thread the ask runs on outlives this call when the daemon never answers, so what it
        // reads the socket and the session by travels as owned values.
        let sock = socket.to_path_buf();
        match ask_on_a_thread("fleet-briefs", timeout, move || {
            seatless_briefs(&sock, timeout)
        }) {
            Ok(Some(got)) => return Ok(got),
            Ok(None) => note_old_daemon(socket),
            Err(why) => return Err(why),
        }
    }
    let sock = socket.to_path_buf();
    let session = session.to_string();
    ask_on_a_thread("fleet-attach", timeout, move || {
        attach_once(&sock, &session)
    })
}

/// How long a daemon that did not know the seatless frame is asked the old way. Long enough that a
/// burst of page loads does not re-probe it; short enough that the same folder's daemon, restarted
/// onto the installed build, is read the new way a moment later.
const OLD_DAEMON_PROBE: Duration = Duration::from_secs(60);

/// Which sockets are asked the old way, and since when.
fn old_daemons() -> &'static Mutex<BTreeMap<PathBuf, Instant>> {
    static OLD: std::sync::OnceLock<Mutex<BTreeMap<PathBuf, Instant>>> = std::sync::OnceLock::new();
    OLD.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn read_the_old_way(socket: &Path) -> bool {
    old_daemons()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(socket)
        .is_some_and(|at| at.elapsed() < OLD_DAEMON_PROBE)
}

fn note_old_daemon(socket: &Path) {
    let now = Instant::now();
    let mut old = old_daemons().lock().unwrap_or_else(|e| e.into_inner());
    old.retain(|_, at| now.duration_since(*at) < OLD_DAEMON_PROBE);
    old.insert(socket.to_path_buf(), now);
}

/// What one daemon holds, asked with one frame and no seat: nothing is registered as a head, so
/// the session's head count and idle clock do not move, no snapshot is built, and no
/// `operator.action attach` is recorded. `Ok(None)` is what an older daemon leaves behind: it
/// cannot parse the frame, and says so by hanging up, by a `Bye`, or by answering with something it
/// has instead. A refusal from one that can parse it is the same `Ok(None)`, which the attach then
/// repeats in the words a caller already knows.
fn seatless_briefs(
    socket: &Path,
    timeout: Duration,
) -> Result<Option<(Vec<SessionBrief>, u32)>, String> {
    let stream = UnixStream::connect(socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    // The socket's own bound is the belt: the thread gives up at `timeout` whatever the socket
    // says, and says it with [`timed_out`]'s one sentence.
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    let mut reader = FrameReader::with_limit(
        stream.try_clone().map_err(|e| e.to_string())?,
        MAX_DAEMON_FRAME_BYTES,
    );
    let mut writer = FrameWriter::new(stream);
    writer
        .write(&ClientFrame::SessionBriefs)
        .map_err(|e| e.to_string())?;
    match reader.read::<ServerFrame>() {
        Ok(ServerFrame::SessionBriefs {
            sessions,
            protocol_version,
        }) => Ok(Some((sessions, protocol_version))),
        Ok(ServerFrame::Bye { .. }) => Ok(None),
        // Anything else is a daemon that does not know this read: one from before the frame answers
        // what it can (a `Hello`, a `Rejected`) rather than hanging up. The attach asks again and
        // says whatever it says, so nothing is hidden by taking the silence as "the old way".
        Ok(_) => Ok(None),
        Err(WireError::Eof) => Ok(None),
        Err(WireError::Io(ref e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Err(timed_out(timeout))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// The one sentence for a daemon that says nothing, whether the socket's read timeout or the
/// caller's bound on the thread noticed first.
fn timed_out(timeout: Duration) -> String {
    format!("timed out after {}s", timeout.as_secs().max(1))
}

/// Run `ask` on a thread and wait `timeout` for it: the bound a daemon that accepts a connection
/// and never answers is measured against. The thread is abandoned; it ends when the daemon closes
/// the socket.
fn ask_on_a_thread<T: Send + 'static>(
    name: &str,
    timeout: Duration,
    ask: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _ = tx.send(ask());
        });
    if let Err(e) = spawned {
        return Err(format!("no thread to ask with: {e}"));
    }
    rx.recv_timeout(timeout)
        .unwrap_or_else(|_| Err(timed_out(timeout)))
}

/// How long one daemon's answer is reused by the listings. A page load asks every daemon on the
/// box; a reload pressed twice, or two panels open, is the same question in the same moment. Short
/// enough that a session which started or stopped is on the next listing.
pub const BRIEFS_CACHE: Duration = Duration::from_millis(1500);

/// What one socket answered, with the protocol it named and the moment it said so.
type BriefsAnswer = (Instant, Vec<SessionBrief>, u32);

/// What a socket answered, and when.
fn briefs_cache() -> &'static Mutex<BTreeMap<(PathBuf, String), BriefsAnswer>> {
    static CACHE: std::sync::OnceLock<Mutex<BTreeMap<(PathBuf, String), BriefsAnswer>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// [`briefs_and_protocol`] for a listing route: the same answer, reused for [`BRIEFS_CACHE`]. A
/// caller that acts on what a session is doing now - a wake waiting for its daemon, a start waiting
/// for its row - wants the fresh read and calls [`briefs`].
pub(crate) fn briefs_cached(
    socket: &Path,
    session: &str,
    timeout: Duration,
) -> Result<(Vec<SessionBrief>, u32), String> {
    let key = (socket.to_path_buf(), session.to_string());
    if let Some((_, sessions, proto)) = briefs_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .filter(|(at, _, _)| at.elapsed() < BRIEFS_CACHE)
    {
        return Ok((sessions.clone(), *proto));
    }
    let got = briefs_and_protocol(socket, session, timeout)?;
    let now = Instant::now();
    let mut cache = briefs_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|_, (at, _, _)| now.duration_since(*at) < BRIEFS_CACHE);
    cache.insert(key, (now, got.0.clone(), got.1));
    Ok(got)
}

/// Drop what the listings hold, so the next one reads the daemons as they are now. The wake path
/// says it: it waits for a daemon to come up and then reads the same listing back.
pub(crate) fn briefs_cache_clear() {
    if let Ok(mut cache) = briefs_cache().lock() {
        cache.clear();
    }
}

fn attach_once(socket: &Path, session: &str) -> Result<(Vec<SessionBrief>, u32), String> {
    let (mut client, hello, _reader) = HeadClient::attach(
        socket,
        session,
        0,
        crate::daemon::HEAD_KIND,
        "letibot-fleet",
        Caps::default(),
    )
    .map_err(|e| e.to_string())?;
    let _ = client.detach();
    match hello {
        ServerFrame::Hello {
            sessions,
            protocol_version,
            ..
        } => Ok((sessions, protocol_version)),
        other => Err(format!("expected Hello, got {other:?}")),
    }
}

/// Queue `text` into `session` through the daemon at `socket`, as `from`'s line, and wait for the
/// daemon to take it. A one-shot head: it holds nothing after, so the session stays whoever's it
/// was. Bounded like [`briefs`], for the same daemon that accepts and never answers.
pub(crate) fn prompt_once(
    socket: &Path,
    session: &str,
    text: &str,
    from: &str,
    timeout: Duration,
    delivery: PromptDelivery,
) -> Result<u64, String> {
    // Recorded before anything is sent: a timed-out call may still be in flight, so a second
    // submit of the same words is refused rather than run twice. A daemon's refusal is an
    // answer, and forgetting the id then lets a corrected prompt through. The lane is part of
    // the identity: `do this now` and `do this after the turn` are two prompts, not one.
    let id = prompt_id(session, from, text, delivery);
    remember(&id)?;
    let where_to = session.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    let (socket, session, text, from) = (
        socket.to_path_buf(),
        session.to_string(),
        text.to_string(),
        from.to_string(),
    );
    let spawned = std::thread::Builder::new()
        .name("prompt-once".into())
        .spawn(move || {
            let _ = tx.send(prompt_through(&socket, &session, &text, &from, delivery));
        });
    if let Err(e) = spawned {
        forget(&id);
        return Err(format!("no thread to prompt with: {e}"));
    }
    match rx.recv_timeout(timeout) {
        Ok(Ok(seq)) => Ok(seq),
        Ok(Err(Said::Before(why))) => {
            forget(&id);
            Err(why)
        }
        Ok(Err(Said::After(why))) => Err(why),
        Err(_) => Err(format!(
            "`{where_to}` may have taken the prompt: no answer within {}s, so it was sent and is \
             not sent again within {} minutes",
            timeout.as_secs_f32(),
            PROMPT_WINDOW.as_secs() / 60
        )),
    }
}

/// How long a prompt id is remembered. Long enough to catch a caller retrying a send it saw time
/// out, short enough that a person saying one sentence twice in a session is not refused.
const PROMPT_WINDOW: Duration = Duration::from_secs(600);

/// Where the ids this process has already sent are kept, and when.
fn prompts() -> &'static Mutex<std::collections::BTreeMap<String, Instant>> {
    static PROMPTS: std::sync::OnceLock<Mutex<std::collections::BTreeMap<String, Instant>>> =
        std::sync::OnceLock::new();
    PROMPTS.get_or_init(|| Mutex::new(std::collections::BTreeMap::new()))
}

/// One prompt's identity: who said it, into which session, in what words, on which lane. FNV-1a,
/// because the map is local and the value only has to differ between different prompts.
fn prompt_id(session: &str, from: &str, text: &str, delivery: PromptDelivery) -> String {
    let lane = match delivery {
        PromptDelivery::Steer => "steer",
        PromptDelivery::Queue => "queue",
    };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in session
        .bytes()
        .chain([0])
        .chain(from.bytes())
        .chain([0])
        .chain(text.bytes())
        .chain([0])
        .chain(lane.bytes())
    {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Record a prompt as sent, or refuse it as one already sent inside the window.
fn remember(id: &str) -> Result<(), String> {
    let now = Instant::now();
    let mut sent = prompts().lock().unwrap_or_else(|e| e.into_inner());
    sent.retain(|_, at| now.duration_since(*at) < PROMPT_WINDOW);
    if sent.contains_key(id) {
        return Err(format!(
            "this prompt was already sent within the last {} minutes, and sending it again would \
             run its turn twice: say something with different words if the turn never started",
            PROMPT_WINDOW.as_secs() / 60
        ));
    }
    sent.insert(id.to_string(), now);
    Ok(())
}

/// Forget a prompt that certainly did not reach the daemon, so a retry after a real failure works.
fn forget(id: &str) {
    prompts()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(id);
}

/// What `prompt_through` says: whether the prompt was already submitted when it failed, which is
/// what decides whether the caller may try again.
enum Said {
    Before(String),
    After(String),
}

fn prompt_through(
    socket: &Path,
    session: &str,
    text: &str,
    from: &str,
    delivery: PromptDelivery,
) -> Result<u64, Said> {
    let (mut client, hello, mut reader) = HeadClient::attach(
        socket,
        session,
        0,
        crate::daemon::HEAD_KIND,
        crate::daemon::IDENTITY,
        Caps {
            // This head sends prompts on the queue lane; the daemon echoes the name back when it
            // reads the field.
            features: vec![letibot_sessionlog::FEATURE_QUEUE_PROMPT.to_string()],
            ..Caps::default()
        },
    )
    .map_err(|e| Said::Before(e.to_string()))?;
    // The line is sent as this seat's, and `Prompt.from` arrived at 74: below it the daemon keeps
    // the field nowhere, which records the bridge's words as the operator's.
    if let ServerFrame::Hello {
        protocol_version, ..
    } = &hello
        && *protocol_version < letibot_sessionlog::PROMPT_FROM_SINCE
    {
        return Err(Said::Before(format!(
            "`{session}`'s daemon speaks protocol {protocol_version} and a prompt that names its \
             author arrived at {}: it would store this line as the operator's own. Nothing was \
             sent; restart that daemon from the installed build.",
            letibot_sessionlog::PROMPT_FROM_SINCE
        )));
    }
    // The queue lane arrived at `QUEUE_PROMPT_SINCE`, and a daemon below it parses the field and
    // reads it nowhere: the line would steer, which is the opposite of what was asked.
    if delivery == PromptDelivery::Queue
        && let ServerFrame::Hello {
            protocol_version, ..
        } = &hello
        && *protocol_version < letibot_sessionlog::QUEUE_PROMPT_SINCE
    {
        return Err(Said::Before(format!(
            "`{session}`'s daemon speaks protocol {protocol_version} and the queue lane arrived \
             at {}: the line would steer the running turn instead. Nothing was sent; restart that \
             daemon from the installed build.",
            letibot_sessionlog::QUEUE_PROMPT_SINCE
        )));
    }
    let id = client
        .prompt_delivered(0, text, Vec::new(), None, Some(from.to_string()), delivery)
        .map_err(|e| Said::Before(e.to_string()))?;
    let out = loop {
        match reader.read::<ServerFrame>() {
            Ok(ServerFrame::Accepted {
                client_request_id,
                seq,
                ..
            }) if client_request_id == id => break Ok(seq),
            Ok(ServerFrame::Rejected {
                client_request_id,
                reason,
                ..
            }) if client_request_id == id => {
                break Err(Said::Before(format!("the daemon refused it: {reason}")));
            }
            // Submitted and unanswered: the prompt may be in the session's queue already.
            Ok(ServerFrame::Bye { reason }) => {
                break Err(Said::After(format!("the daemon went away: {reason}")));
            }
            Ok(_) | Err(letibot_sessionlog::wire::WireError::Malformed { .. }) => {}
            Err(e) => break Err(Said::After(e.to_string())),
        }
    };
    let _ = client.detach();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_tokencore::store::{SessionRecord, Store};

    /// A daemon that says hello, reads the prompt and never answers: the client gives up on it, and
    /// the second `prompt_once` of the same words must not put a second prompt on the wire.
    #[test]
    fn prompt_once_timeout_does_not_double_submit() {
        use std::io::{BufRead, BufReader, Write};
        let dir = std::env::temp_dir().join(format!("letibot-fleet-prompt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("d.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        // Every frame the fake daemon is handed after its hello: the prompts are the ones that name
        // `tools/call`-shaped commands, and their count is what a double submit would change.
        let seen: std::sync::Arc<Mutex<Vec<String>>> = std::sync::Arc::new(Mutex::new(Vec::new()));
        let theirs = seen.clone();
        let held = std::thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                // One thread per connection: a client that gave up still holds its socket open, and
                // a single-threaded fake would never hear the next prompt.
                let theirs = theirs.clone();
                std::thread::spawn(move || {
                    let mut w = stream.try_clone().unwrap();
                    let mut r = BufReader::new(stream);
                    let mut line = String::new();
                    if r.read_line(&mut line).is_err() || line.is_empty() {
                        return;
                    }
                    let hello = ServerFrame::Hello {
                        protocol_version: letibot_sessionlog::PROTOCOL_VERSION,
                        session_id: "s-x".into(),
                        head_id: "h-s-x".into(),
                        dropped: 0,
                        snapshot: None,
                        resumed_from: None,
                        scrubbed: Default::default(),
                        wiring: Default::default(),
                        sessions: Vec::new(),
                    };
                    let _ = writeln!(w, "{}", serde_json::to_string(&hello).unwrap());
                    let mut frame = String::new();
                    while let Ok(n) = r.read_line(&mut frame) {
                        if n == 0 {
                            break;
                        }
                        theirs.lock().unwrap().push(frame.trim().to_string());
                        frame.clear();
                    }
                });
            }
        });
        let timeout = Duration::from_secs(1);
        let first = prompt_once(
            &socket,
            "s-x",
            "carry on",
            "cc@seat",
            timeout,
            PromptDelivery::Steer,
        )
        .unwrap_err();
        assert!(
            first.contains("may have taken the prompt"),
            "a timeout may not say the prompt never arrived: {first}"
        );
        let second = prompt_once(
            &socket,
            "s-x",
            "carry on",
            "cc@seat",
            timeout,
            PromptDelivery::Steer,
        )
        .unwrap_err();
        assert!(
            second.contains("already sent"),
            "the retry is refused rather than run twice: {second}"
        );
        // A different prompt is a different id, so it still goes.
        let _ = prompt_once(
            &socket,
            "s-x",
            "and again",
            "cc@seat",
            timeout,
            PromptDelivery::Steer,
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && seen.lock().unwrap().len() < 2 {
            std::thread::sleep(Duration::from_millis(20));
        }
        let frames = seen.lock().unwrap().clone();
        assert_eq!(
            frames.len(),
            2,
            "two prompts on the wire, not three: {frames:?}"
        );
        assert!(frames[0].contains("carry on"), "{}", frames[0]);
        assert!(frames[1].contains("and again"), "{}", frames[1]);
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn put(s: &Store, id: &str, workspace: &str, origin: &str, parent: Option<&str>) {
        s.put_session(&SessionRecord {
            id: id.into(),
            title: Some(format!("title of {id}")),
            model_id: "glm-coding/glm-4.7".into(),
            dialect_sha: "d".into(),
            workspace_root: workspace.into(),
            owner: "op".into(),
            approvers: vec![],
            role: None,
            parent_session_id: parent.map(String::from),
        })
        .expect("session");
        s.set_session_origin(id, origin).expect("origin");
    }

    /// Packages of two other workspaces are listed with their folder; one whose daemon is not
    /// running says so; this daemon's own, operators' sessions and children are not listed.
    #[test]
    fn packages_of_other_workspaces_are_listed_and_a_dead_daemon_says_so() {
        let dir = std::env::temp_dir().join(format!("fleet-{}", std::process::id()));
        // A pid is not a run: inside a pid namespace every test binary is handed the same one, so a
        // leftover fixture from the last run is this run's database and its rows collide.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("sessions.db");
        let run = dir.join("run");
        std::fs::create_dir_all(&run).unwrap();
        {
            let s = Store::open(&db).unwrap();
            put(&s, "s-a", "/w/one", "package", None);
            put(&s, "s-b", "/w/two", "package", None);
            put(&s, "s-own", "/w/here", "package", None);
            put(&s, "s-op", "/w/one", "operator", None);
            put(&s, "s-kid", "/w/one", "package", Some("s-a"));
        }
        let rows = scan_in(&db, Path::new("/w/here"), &run, now_ms(), ATTACH_TIMEOUT)
            .expect("scan")
            .rows;
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(rows.len(), 2, "{ids:?}");
        for r in &rows {
            assert_eq!(r.state, FleetState::DaemonDown, "{r:?}");
            assert_eq!(r.state.word(), "daemon not running");
        }
        let a = rows.iter().find(|r| r.id == "s-a").unwrap();
        assert_eq!(a.workspace, "/w/one");
        assert_eq!(
            a.attach_command(),
            "cd /w/one && letibot --session 'title of s-a'",
            "a named session is attached by its name"
        );
        let mut bare = a.clone();
        bare.title.clear();
        assert_eq!(bare.attach_command(), "cd /w/one && letibot --session s-a");
        assert!(
            !run.read_dir().unwrap().any(|_| true),
            "no daemon was started"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A daemon that takes the connection and never answers costs the scan the timeout, and its
    /// row says so. Stopped packages past the window are counted and not listed; one whose daemon
    /// is running is listed however old.
    #[test]
    fn a_hung_daemon_times_out_and_old_stopped_packages_are_counted() {
        let dir = std::env::temp_dir().join(format!("fh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("s.db");
        let run = dir.join("r");
        std::fs::create_dir_all(&run).unwrap();
        {
            let s = Store::open(&db).unwrap();
            put(&s, "s-hung", "/w/hung", "package", None);
            put(&s, "s-old", "/w/old", "package", None);
            put(&s, "s-old2", "/w/old", "package", None);
        }
        // Accepts and holds the connection open without a word.
        let socket = socket_in(&run, &key(Path::new("/w/hung")));
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        // Every connection is kept open, the liveness probe's included.
        let holder = std::thread::spawn(move || {
            let mut held = Vec::new();
            while let Ok((c, _)) = listener.accept() {
                held.push(c);
            }
        });
        // The daemon's share of a scan is the attach, timed alone: the store read beside it can
        // stall for seconds on a loaded disk. The bound only has to tell a timeout from a hang.
        let t = std::time::Instant::now();
        let asked = briefs(&socket, "s-hung", Duration::from_secs(1));
        assert!(t.elapsed() < Duration::from_secs(60), "{:?}", t.elapsed());
        assert_eq!(asked.err().as_deref(), Some("timed out after 1s"));
        let later = now_ms() + 3 * STOPPED_WINDOW_MS;
        let fleet = scan_in(
            &db,
            Path::new("/w/here"),
            &run,
            later,
            Duration::from_secs(1),
        )
        .expect("scan");
        assert_eq!(fleet.rows.len(), 1, "{:?}", fleet.rows);
        assert_eq!(fleet.rows[0].id, "s-hung");
        assert_eq!(
            fleet.rows[0].state.word(),
            "daemon not answering: timed out after 1s"
        );
        assert_eq!(fleet.unlisted, 2);
        assert_eq!(
            fleet.unlisted_line().as_deref(),
            Some("2 older stopped packages not listed - `letibot --sessions` lists them")
        );
        // Inside the window the same stopped packages are listed.
        let fresh = scan_in(
            &db,
            Path::new("/w/here"),
            &run,
            now_ms(),
            Duration::from_secs(1),
        )
        .expect("scan");
        assert_eq!((fresh.rows.len(), fresh.unlisted), (3, 0));
        drop(holder);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The operator's own session in another folder (the `~` session, renamed) is listed beside the
    /// packages and apart from them. The queue's and a child's are not.
    #[test]
    fn a_renamed_operator_session_of_another_folder_is_listed_as_theirs() {
        let dir = std::env::temp_dir().join(format!("fleet-mine-{}", std::process::id()));
        // A pid is not a run: inside a pid namespace every test binary is handed the same one, so a
        // leftover fixture from the last run is this run's database and its rows collide.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("sessions.db");
        let run = dir.join("run");
        std::fs::create_dir_all(&run).unwrap();
        {
            let s = Store::open(&db).unwrap();
            put(&s, "s-home", "/home/dead", "operator", None);
            put(&s, "s-gatekeeper-c2f63a0e6a17", "/w/one", "operator", None);
            put(&s, "s-q", "/w/one", "queue", None);
            put(&s, "s-kid", "/w/one", "operator", Some("s-home"));
            put(&s, "s-pkg", "/w/two", "package", None);
        }
        let fleet =
            scan_in(&db, Path::new("/w/here"), &run, now_ms(), ATTACH_TIMEOUT).expect("scan");
        let mine: Vec<&str> = fleet.mine.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(mine, ["s-home"]);
        let packages: Vec<&str> = fleet.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(packages, ["s-pkg"]);
    }
}
