//! The ten verbs, and the map of sessions the bridge holds (`docs/claude-code-bridge.md`).
//! `leticode_start` keeps the head, `leticode_attach` joins and does not start, and
//! `leticode_answer` sends the protocol's `Answer` so the decision is attributed, and says what the
//! daemon did with it. Nothing here talks to a model.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use letibot_sessionlog::PromptDelivery;
use letibot_tools::builtins::task::{ModelWhen, Placement};
use letibot_tools::lifecycle::ItemRefusal;
use letibot_tools::remote::Hosts;

use crate::daemon;
use crate::diff;
use crate::head::{self, Attention, CardSettled, Head, Turn};

/// The default approval point. `writes-allowed` is the point whose grant scope is
/// *session*, so an approval a person gives once covers that class of call - and exec,
/// the network and the always-ask list still ask, which is what the bridge is for.
pub const DEFAULT_MODE: &str = "writes-allowed";

/// The default page size of `leticode_events`. Fifty is a screenful of progress: a turn
/// that produced more has produced more than a caller reads in one go.
pub const EVENTS_LIMIT: usize = 50;

/// How long `leticode_mode` waits for the confirmation it asked for. Two minutes: long
/// enough for a person to read the card and answer it, short enough that a tool call does not
/// look hung. Past it the question is taken back (`ClientFrame::ModeWithdraw`), so nothing is
/// left open for a retry or a late answer to settle.
pub const MODE_PATIENCE: Duration = Duration::from_secs(120);

/// How long the bridge keeps asking the store to record a session's starter, measured from the
/// start that opened it. The row it is written on is the daemon WORKER's, and the answer to a
/// new-session is the registry's: on this box the row lands 4 to 6 seconds after the id does, so
/// the writer runs off the caller's thread and this bound is generous rather than a deadline
/// anybody waits on. See [`Bridge::record_starter`].
const STARTER_PATIENCE: Duration = Duration::from_secs(300);

/// How long the writer waits between two attempts: long enough that a slow open costs a handful of
/// reads, short enough that the record lands within a fraction of a second of the row it needs.
const STARTER_STEP: Duration = Duration::from_millis(250);

/// How long `leticode_status` waits for the daemon's settings answer before it says null.
const IDLE_EXIT_PATIENCE: Duration = Duration::from_millis(500);

/// A package's worktree is cut for ONE session, so a second live session in it is a second writer
/// on its branch. That happened on 2026-12-29: `s-1798502828391357028` was started as a "restart"
/// of package 16623634 while its original `s-1798403753216623634` was still live in the same tree.
/// A start that would do it is refused under this prefix, naming the holder; `takeover: true`
/// stops the holder instead. See [`clear_worktree`].
pub const REJECT_WORKTREE_HELD: &str = "worktree held by a live session";

/// The warning a start carries when it stopped a live session to take the worktree: the stop is the
/// caller's act, and its answer says whose work it interrupted.
pub const WORKTREE_TAKEN_OVER: &str = "worktree_taken_over";

/// How long a takeover waits for the daemon to take the close it already acked. The ack says the
/// close was taken; the live list is where it has taken effect.
const TAKEOVER_PATIENCE: Duration = Duration::from_secs(30);

/// How long `leticode_todo` waits for the board to show its rows; the daemon writes them between turns.
const TODO_PATIENCE: Duration = Duration::from_secs(30);

/// What the bridge holds: one attached head per session it started or joined, by session id.
/// A `HashMap` behind a mutex rather than an actor: the tools are called one at a time, and the
/// only concurrency here is each head's own collecting thread.
pub struct Bridge {
    heads: Arc<Mutex<HashMap<String, Arc<Head>>>>,
    /// The `claude-code` seat on the host coordinator, opened on first use.
    rooms: crate::rooms::RoomLink,
    /// Push the room's messages to the client as channel notifications (set by `letibot-mcp`).
    stream_rooms: bool,
    /// The store and folder session names are read from, instead of this process's own. Set by
    /// a test; a running bridge asks `daemon::resolve` for the folder it was started in.
    names_from: Option<(std::path::PathBuf, std::path::PathBuf)>,
    /// Where held sessions' events go once the client can take channel notifications.
    push: Mutex<Option<std::sync::mpsc::Sender<serde_json::Value>>>,
    /// One channel per held session: the records a client has not taken yet, and the cursor it
    /// has been told up to. Kept apart from `push` because a client that connects again is
    /// handed what it missed rather than starting a second watcher that repeats the lot.
    channels: Arc<Mutex<HashMap<String, Arc<crate::push::Outbox>>>>,
    /// Sessions whose daemon ended them, dropped from `heads`: the last state for a call that
    /// names one, and the outbox still owed to a client.
    gone: Arc<Mutex<HashMap<String, Gone>>>,
    /// Whether this folder's queues are already being followed: a client that initializes twice
    /// must not leave a second follower saying the same move again.
    queue: Mutex<bool>,
    /// This seat's todo board, opened on first use - by a todo tool, or by the watcher the client
    /// starts when it initializes.
    seat: Mutex<Option<Arc<crate::seat::Seat>>>,
    /// How long the seat sits quiet before the plan check comes due - [`crate::seat::NAG_AFTER`]
    /// in every bridge, and a field for a test that must drive a delivery without the minute.
    seat_window: Duration,
    /// How long a stop waits for the daemon's settle of a placement before fetching the branch
    /// itself - [`letibot_tools::remote::SETTLE_PATIENCE`] in every bridge, a field for a test that
    /// must reach the fallback without the minute.
    settle_wait: Duration,
    /// Claude Code's own permission prompts: off unless `[bridge] permission_relay` says so, and
    /// the same flag that declares the capability.
    relay: Arc<crate::relay::Relay>,
    permission_relay: bool,
    /// The relay's observer is on the room link: a client that initializes twice must not leave a
    /// second one reading the same verdicts.
    watching: Mutex<bool>,
    /// This folder's plugin layers, built on the first call that needs one: the `tool_`
    /// layers a client may call and the `push_channel` rule. `Layers` remembers that it tried, so a
    /// folder with nothing to load is not scanned again.
    plugins: Mutex<crate::plugins::Layers>,
    /// The push rule, built once from those layers and shared by every watcher and the room stream.
    rules: Mutex<Option<Arc<crate::push::Rules>>>,
    /// The sessions `start` opened: their caller is this bridge's client, so they close with it.
    leased: Mutex<std::collections::HashSet<String>>,
    /// The age of each package this bridge opened: how many items it has taken, when the first
    /// landed, when it last turned. The prompt door refuses the items past the bounds from here, and
    /// the seat's watcher reads the same ledger for the one alert a silent package earns.
    packages: Arc<crate::package_age::Ledger>,
    /// The session this bridge serves, asked once: the local half of its own seat, which is the
    /// Claude Code conversation a session it makes is FOR. `Some(None)` remembers that nothing named
    /// one, so a folder's records are read once rather than on every call.
    caller: Mutex<Option<Option<String>>>,
    /// The seat id this process speaks as - `<host>/cc-<conversation>` - asked once and kept: a
    /// session this bridge starts records it (`session.starter`), so a bridge that starts again
    /// under the same seat re-derives its holds instead of finding them gone.
    seat_id: Mutex<Option<String>>,
}

/// A session dropped because its daemon ended it, with what a reopen needs.
/// The session a bridge whose seat is `seat` speaks for: the seat's own local half when that seat is
/// a bridge's (`<host>/cc-<Claude Code session id>`), and nothing for a seat that is not one - a
/// bridge that cannot say who asked leaves the session a root, which is what that is.
fn seated_caller(seat: &str) -> Option<String> {
    let id = letibot_room::SeatId::parse(seat)?;
    id.is_bridge().then_some(id.local)
}

/// How long a head that lost a race to hold its session waits for the daemon to see it go.
const LET_GO_PATIENCE: Duration = Duration::from_secs(5);

struct Gone {
    said: String,
    outbox: Option<Arc<crate::push::Outbox>>,
    worktree: std::path::PathBuf,
    placement: Option<Placement>,
    watch_only: bool,
}

impl Default for Bridge {
    fn default() -> Bridge {
        Bridge {
            heads: Arc::default(),
            rooms: crate::rooms::RoomLink::default(),
            stream_rooms: false,
            names_from: None,
            push: Mutex::new(None),
            channels: Arc::default(),
            gone: Arc::default(),
            queue: Mutex::new(false),
            seat: Mutex::new(None),
            // Written out rather than derived: a derived `Duration` is zero, and a zero window is
            // a bridge that nags the moment a row is written.
            seat_window: crate::seat::NAG_AFTER,
            settle_wait: letibot_tools::remote::SETTLE_PATIENCE,
            relay: Arc::new(crate::relay::Relay::new()),
            permission_relay: false,
            watching: Mutex::new(false),
            plugins: Mutex::new(crate::plugins::Layers::default()),
            rules: Mutex::new(None),
            leased: Mutex::default(),
            packages: Arc::default(),
            caller: Mutex::new(None),
            seat_id: Mutex::new(None),
        }
    }
}

impl Bridge {
    pub fn new() -> Bridge {
        crate::exe_stamp::take();
        Bridge::default()
    }

    /// A bridge whose room seat connects to `socket`.
    pub fn with_room_socket(socket: impl Into<std::path::PathBuf>) -> Bridge {
        Bridge {
            rooms: crate::rooms::RoomLink::at(socket),
            ..Bridge::default()
        }
    }

    /// A bridge that resolves session names in `folder` from `store`.
    pub fn with_names(
        mut self,
        store: impl Into<std::path::PathBuf>,
        folder: impl Into<std::path::PathBuf>,
    ) -> Bridge {
        self.names_from = Some((store.into(), folder.into()));
        self
    }

    /// The store and folder this bridge resolves names from, when a caller named them: what
    /// `holds` reads its folder's owners from without a daemon on the socket.
    pub fn names_source(&self) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
        self.names_from.clone()
    }

    /// The session a tool's `session` argument means: an id as given, else the conversation of
    /// that name (title or slug) in the bridge's folder, the folders of the sessions it holds and
    /// `folder` when the call names one. A name that fits several is refused with them listed.
    pub fn resolve_session(&self, raw: &str, folder: Option<&str>) -> Result<String, String> {
        let raw = raw.trim();
        if self.held(raw).is_some()
            || self
                .gone
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(raw)
        {
            return Ok(raw.to_string());
        }
        let (store, mut folders) = match &self.names_from {
            Some((store, folder)) => (store.clone(), vec![folder.clone()]),
            None => {
                let mut folders = Vec::new();
                let here = std::env::current_dir().map_err(|e| e.to_string())?;
                let d = daemon::resolve(&here)?;
                folders.push(d.workspace);
                let held: Vec<std::path::PathBuf> = self
                    .heads
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .values()
                    .map(|h| h.worktree.clone())
                    .collect();
                for w in held {
                    if let Ok(w) = daemon::workspace_of(&w) {
                        folders.push(w);
                    }
                }
                (d.store, folders)
            }
        };
        if let Some(f) = folder.map(str::trim).filter(|f| !f.is_empty())
            && let Ok(w) = daemon::workspace_of(Path::new(f))
        {
            folders.push(w);
        }
        folders.sort();
        folders.dedup();
        crate::names::resolve(&store, &folders, raw)
    }

    /// Deliver the room's `to_me` messages to the MCP client once it has initialized.
    pub fn streaming_rooms(mut self) -> Bridge {
        self.stream_rooms = true;
        self
    }

    /// Relay this session's own permission prompts to the operator: the capability is declared at
    /// `initialize`, a request is asked in the room, and the operator's `yes <id>` is the verdict.
    /// Off unless the user's `leticode.toml` says `[bridge] permission_relay = true`.
    pub fn relaying(mut self) -> Bridge {
        self.permission_relay = true;
        self
    }

    /// The relay's open ids, unpruned - what the operator was asked about and has not answered.
    pub fn relay_open(&self) -> Vec<String> {
        self.relay.open()
    }

    /// Does this bridge declare `claude/channel/permission` and take verdicts?
    pub fn relays_permissions(&self) -> bool {
        self.permission_relay
    }

    /// A `permission_request` from Claude Code: keep the id and DM the operator what the call is.
    /// The DM goes out on a thread of its own, because this is a notification and the client's next
    /// line must not wait on the room's round trip.
    pub fn permission_request(&self, params: &Value) {
        if !self.permission_relay {
            return;
        }
        let Some(text) = self.relay.asked(params) else {
            return;
        };
        let link = self.rooms.clone();
        std::thread::spawn(move || {
            if let Err(why) = crate::rooms::dm(&link, letibot_room::OPERATOR, &text) {
                eprintln!("letibot-mcp: the permission prompt did not reach the operator: {why}");
            }
        });
    }

    /// Read every room message for a verdict from now on, and put the ones that are one on `push`:
    /// the client's own writer, so a verdict is written by the thread that owns stdout. Installed
    /// once, at `notifications/initialized`, which is when the client may be told anything at all.
    pub fn watch_permissions(&self, push: std::sync::mpsc::Sender<Value>) {
        if !self.permission_relay {
            return;
        }
        {
            let mut watching = self.watching.lock().unwrap_or_else(|e| e.into_inner());
            if *watching {
                return;
            }
            *watching = true;
        }
        let relay = self.relay.clone();
        let link = self.rooms.clone();
        let hook: crate::rooms::Hook =
            Arc::new(move |m, _names_you| on_message(&relay, &link, &push, m));
        self.rooms.observe(hook);
    }

    pub fn rooms(&self) -> &crate::rooms::RoomLink {
        &self.rooms
    }

    /// A bridge whose seat is already opened - a test's door, and the one that names the handle
    /// and the window instead of taking them from the room's name and the minute.
    pub fn with_seat(mut self, seat: crate::seat::Seat) -> Bridge {
        self.seat = Mutex::new(Some(Arc::new(seat)));
        self
    }

    /// A bridge whose plan check comes due `window` after the seat goes quiet - the tests' door,
    /// for `TodoNagClock::with_window`'s reason.
    pub fn with_nag_window(mut self, window: Duration) -> Bridge {
        self.seat_window = window;
        self
    }

    /// A bridge whose stop waits `wait` for the daemon's settle of a placement - the tests' door to
    /// the fallback collect, which production reaches only when the daemon never settles.
    pub fn with_settle_wait(mut self, wait: Duration) -> Bridge {
        self.settle_wait = wait;
        self
    }

    /// This seat's todo board, opened on first use: the handle the room knows it by (`cc@<project>`)
    /// and the store of the folder this bridge serves.
    pub fn seat(&self) -> Result<Arc<crate::seat::Seat>, String> {
        let mut g = self.seat.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(seat) = g.as_ref() {
            return Ok(seat.clone());
        }
        let (store, folder) = match &self.names_from {
            Some((store, folder)) => (store.clone(), folder.clone()),
            None => {
                let here = std::env::current_dir().map_err(|e| e.to_string())?;
                let daemon = daemon::resolve(&here)?;
                (daemon.store, daemon.workspace)
            }
        };
        let seat = Arc::new(
            // The id is what the board is stored under; the handle is what the room hears. A
            // reconnect mints a new handle and keeps the id, so the board is one board.
            crate::seat::Seat::new(
                crate::rooms::handle(),
                crate::rooms::seat(),
                store,
                self.heads.clone(),
            )
            .with_window(self.seat_window)
            .with_folder(folder)
            .with_packages(self.packages.clone())
            .speaking_for(crate::rooms::speaks_for()),
        );
        *g = Some(seat.clone());
        Ok(seat)
    }

    /// Push this seat's nags on `tx` from now on: the channel the client opened at `initialize`,
    /// and the only moment a notification is legal.
    pub fn push_seat(&self, tx: std::sync::mpsc::Sender<serde_json::Value>) {
        if let Ok(seat) = self.seat() {
            crate::seat::Seat::watch(&seat, tx);
        }
    }

    /// Tell the room what this seat is on: the folder it works in (which the room keeps as its
    /// project's root), the repository, the branch, and the row its board has in progress. A
    /// Claude Code bridge is a seat with no daemon, so nothing else says any of it - and a peer's
    /// roster without it draws a bare id, no project and `(no branch)`.
    ///
    /// Best effort: a room that is not running is an ordinary state, and a room this build cannot
    /// speak is already said once by the link itself.
    pub fn say_what_im_on(&self) {
        let folder = self.folder();
        let task = self.seat().map(|s| s.in_progress_row()).unwrap_or_default();
        let _ = self.rooms.say_what_im_on(&folder, &task);
    }

    /// A call that does work is the seat working: it is not idle, and the plan check waits for its
    /// end. Never opens the seat - a bridge that has never served a todo tool has no board to re-arm.
    pub fn touch_seat(&self) {
        let g = self.seat.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(seat) = g.as_ref() {
            seat.touch();
        }
    }

    pub fn stream_rooms(&self) -> bool {
        self.stream_rooms
    }

    /// The folder whose plugin scopes this bridge reads: the one a test named, else the working
    /// directory the client started the server in - the same folder `leticode_start` resolves.
    pub fn folder(&self) -> std::path::PathBuf {
        match &self.names_from {
            Some((_, folder)) => folder.clone(),
            None => std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        }
    }

    /// The session a call this bridge serves is made FOR, or `None` when nothing names one: the
    /// local half of this bridge's seat, `cc-<the Claude Code session id>`, the id the
    /// conversation's transcript is imported under. Asked once, then kept. Derived from
    /// [`Bridge::seat_id`] so the starter row and the parent edge [`Bridge::started`] reads always
    /// name one seat.
    pub fn caller(&self) -> Option<String> {
        let mut g = self.caller.lock().unwrap_or_else(|e| e.into_inner());
        g.get_or_insert_with(|| seated_caller(&self.seat_id()))
            .clone()
    }

    /// The same, said rather than asked. A test's bridge has no Claude Code session behind it, and
    /// minting a seat would read and write the operator's own data directory.
    pub fn with_caller(self, who: Option<&str>) -> Bridge {
        *self.caller.lock().unwrap_or_else(|e| e.into_inner()) = Some(who.map(str::to_string));
        self
    }

    /// This bridge's seat id, which is the record a session it starts is filed under. Asked once
    /// and kept; a process that has to mint one writes the folder's seat down, which is why the
    /// callers are the ones doing REAL work and never a handshake.
    pub fn seat_id(&self) -> String {
        if let Some(id) = self.known_seat() {
            return id;
        }
        let id = crate::rooms::seat();
        *self.seat_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.clone());
        id
    }

    /// The same, said rather than asked - a test's door, for [`Bridge::with_caller`]'s reason.
    pub fn with_seat_id(self, id: &str) -> Bridge {
        *self.seat_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.to_string());
        self
    }

    /// The seat this process already speaks as, without minting one: the id a test said, else the
    /// conversation Claude Code named (`CLAUDE_CODE_SESSION_ID`), else the seat this folder was
    /// given before. `None` when answering would WRITE a new seat down - and a reconnect's
    /// re-derivation, or a client's handshake, is no place to decide a folder's identity.
    fn known_seat(&self) -> Option<String> {
        if let Some(id) = self
            .seat_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Some(id);
        }
        let id = crate::rooms::known_seat()?;
        *self.seat_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.clone());
        Some(id)
    }

    /// This folder's plugin stack, built on first use. `None` when nothing could be loaded, which is
    /// what a box with no engine or an unreadable plugins directory comes to.
    pub fn plugin_stack(&self) -> Option<Arc<letibot_plugins::Stack>> {
        let folder = self.folder();
        let mut g = self.plugins.lock().unwrap_or_else(|e| e.into_inner());
        g.stack(&folder)
    }

    /// The rule every push goes through: this folder's stack, or none when there is no layer to ask.
    pub fn push_rules(&self) -> Arc<crate::push::Rules> {
        let mut g = self.rules.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rules) = g.as_ref() {
            return rules.clone();
        }
        let rules = Arc::new(match self.plugin_stack() {
            Some(stack) => crate::push::Rules::with(stack),
            None => crate::push::Rules::none(),
        });
        *g = Some(rules.clone());
        rules
    }

    /// A bridge whose layers are `stack`, for a test that must not compile one: its `tool_` layers
    /// are listed and called, and its `push_channel` answer is the one asked.
    pub fn with_plugins(mut self, stack: Option<Arc<letibot_plugins::Stack>>) -> Bridge {
        self.plugins = Mutex::new(crate::plugins::Layers::with(stack));
        self.rules = Mutex::new(None);
        self
    }

    /// This folder's plugin layers, discovered from disk on first use: the server's door, and the
    /// only one that reads the operator's config directory.
    pub fn with_layers_from_disk(mut self) -> Bridge {
        self.plugins = Mutex::new(crate::plugins::Layers::of_disk());
        self.rules = Mutex::new(None);
        self
    }

    /// The provider this start names, resolved to its preset and key, asked whether the ACCOUNT
    /// behind it can serve at all. A name this build cannot resolve is left to the daemon, whose
    /// own sentence a caller already knows.
    fn account_refusal(model: &str) -> Option<String> {
        // One string, one meaning: `deepseek` is the door and the model it sends, the same answer
        // `models_choice` gives a `/models` line.
        let (choice, _notes) =
            letibot_harnessd::slash::models_choice_named(model, None, None).ok()?;
        let letibot_harnessd::slash::ModelChoice::Metered(pc) = choice else {
            return None;
        };
        letibot_harnessd::account::refusal(&pc.name, pc.model.as_deref(), pc.api_key.as_deref())
    }

    /// Start leticode on a worktree. A daemon this call started already holds its first
    /// session, so the brief runs there; a daemon already up is somebody else's, so a new
    /// session is created and attached by id. Each argument is a `leticode_start` schema field.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &self,
        worktree: &str,
        brief: &str,
        model: Option<&str>,
        mode: &str,
        host: Option<&str>,
        vm: Option<bool>,
        package: Option<&str>,
    ) -> Result<Value, String> {
        self.start_with_base(worktree, brief, model, mode, host, vm, package, None, false)
    }

    /// [`Bridge::start`] with the package's `base` argument: `target` (default), `head`, or a ref,
    /// and its `standing` flag - see [`Bridge::start_with_needs`].
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_base(
        &self,
        worktree: &str,
        brief: &str,
        model: Option<&str>,
        mode: &str,
        host: Option<&str>,
        vm: Option<bool>,
        package: Option<&str>,
        base: Option<&str>,
        standing: bool,
    ) -> Result<Value, String> {
        self.start_with_takeover(
            worktree, brief, model, mode, host, vm, package, base, false, standing,
        )
    }

    /// [`Bridge::start_with_base`] with `takeover`: a package session already live in `worktree`
    /// is stopped first, instead of this start being refused under [`REJECT_WORKTREE_HELD`]. The
    /// stop is the caller's act, so it is said back in the answer as a warning naming whom it
    /// stopped. `standing` is the package's own kind of life - see [`Bridge::start_with_needs`].
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_takeover(
        &self,
        worktree: &str,
        brief: &str,
        model: Option<&str>,
        mode: &str,
        host: Option<&str>,
        vm: Option<bool>,
        package: Option<&str>,
        base: Option<&str>,
        takeover: bool,
        standing: bool,
    ) -> Result<Value, String> {
        crate::exe_stamp::refuse_if_replaced()?;
        if brief.trim().is_empty() {
            return Err("`brief` is empty: a session with no brief runs no turn".into());
        }
        // The point, the account and the NAME, before any daemon or session: see `check_start`.
        let model = check_start(mode, model)?;
        // A package is its own worktree and its own branch, made HERE and row first: the owner row
        // and its root are written before anything exists to leak, and the session is opened on
        // the id already written down.
        let prepared = match package {
            Some(name) => Some(package_worktree(
                &crate::holds::store_of(self)?,
                worktree,
                name,
                base,
                standing,
            )?),
            None => None,
        };
        let worktree = match &prepared {
            Some(p) => p.path.display().to_string(),
            None => worktree.to_string(),
        };
        let id = prepared.as_ref().map(|p| p.id.clone());
        // ONE WRITER PER PACKAGE TREE, before anything is placed or started: a package's tree is cut
        // for one session, and a second live session in it writes the same branch from two places.
        let took_over = clear_worktree(Path::new(&worktree), id.as_deref(), takeover)?;
        // The host is checked before anything is done: a name this file does not declare is
        // refused by the operator's rule, listing the names it does, and no daemon is started
        // for it. And where this session runs comes with it: a package has no head, so
        // `[seat] default` places it - a VM unless the file says otherwise - with this machine
        // as the fallback and one warning saying why.
        let (placement, fell_back) = place_start(Path::new(&worktree), model.as_deref(), host, vm)?;
        let d = daemon::ensure_with(
            Path::new(&worktree),
            model.as_deref(),
            mode,
            &placement,
            id.as_deref(),
        )?;
        // A section in the user's `leticode.toml` this build skipped is a fact about every
        // session the daemon opens, and no other line of this answer carries it. A level that
        // did not parse and kept its last good copy is the same kind of fact: the session runs
        // on settings the file no longer says, and the caller is owed the warning once.
        let (skipped, config_fallbacks) = config_notes(Path::new(&worktree));
        // From here on, a failure is the daemon's doing when it has ended in the meantime, and
        // is said with how it ended.
        let mut started = Self::start_on(
            &For::Bridge(self),
            &d,
            prepared.as_ref(),
            &worktree,
            "",
            Some(brief),
            model.as_deref(),
            mode,
            &placement,
            fell_back,
            &skipped,
            &config_fallbacks,
        )
        .map_err(|why| daemon::saying_how_it_ended(&d.socket, why))?;
        if let Some(holder) = took_over {
            crate::placement::warn(
                &mut started,
                WORKTREE_TAKEN_OVER,
                &format!(
                    "`{holder}` was live in {worktree} and was stopped to start this session \
                     there: the caller asked for `takeover`."
                ),
            );
        }
        Ok(started)
    }

    /// A start by `needs`: the box's placement service picks the door and the place, and the
    /// start runs there. A named `model`, `host` or `vm` is the operator's pin and bypasses it.
    /// `standing` is the package's own kind of life: the reaper's hard bound never closes it.
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_needs(
        &self,
        worktree: &str,
        brief: &str,
        needs: &Value,
        hold: Option<&str>,
        pin: (Option<&str>, Option<&str>, Option<bool>),
        mode: &str,
        package: Option<&str>,
        base: Option<&str>,
        takeover: bool,
        standing: bool,
    ) -> Result<Value, String> {
        use crate::placement::{self as pl, Asked};
        letibot_placement::Needs::parse(needs)
            .map_err(|why| format!("nothing was started: {why}"))?;
        let (model, host, vm) = pin;
        if model.is_some() || host.is_some() || vm.is_some() {
            let mut v = self.start_with_takeover(
                worktree, brief, model, mode, host, vm, package, base, takeover, standing,
            )?;
            pl::warn(
                &mut v,
                pl::PINNED,
                "`model`, `host` or `vm` was named, so `needs` was not asked of the placement \
                 service: the start went where it was pinned",
            );
            return Ok(v);
        }
        let socket = pl::socket();
        let asked = match hold {
            Some(h) => pl::by_hold(&socket, h),
            None => pl::ask(&socket, worktree, needs, mode, &self.seat_id()),
        };
        match asked {
            Asked::Away(said) => {
                let mut v = self.start_with_takeover(
                    worktree, brief, None, mode, None, None, package, base, takeover, standing,
                )?;
                pl::warn(&mut v, pl::AWAY, &said);
                Ok(v)
            }
            Asked::Refused(why) => Err(format!("nothing was started: {why}")),
            Asked::Queued(a) => {
                let asked_by_hold = hold.is_some();
                let hold = a.hold.clone().unwrap_or_default();
                let words = pl::row_words(&hold, brief);
                // The row waits on the hold; the follower frees it when the hold is placed.
                let row = match self.seat() {
                    // Asked again by its hold: the row and its follower are already there.
                    Ok(_) if asked_by_hold => None,
                    Ok(seat) => {
                        seat.placement_queued(&hold, &words, a.position.unwrap_or(0));
                        pl::follow(seat, socket.clone(), hold.clone());
                        Some(words)
                    }
                    Err(_) => None,
                };
                Ok(json!({
                    "session": null,
                    "queued": true,
                    "hold": hold,
                    "position": a.position,
                    "why": a.why,
                    "line": a.line,
                    "row": row,
                    "next": format!(
                        "nothing runs yet. This seat is told when `{hold}` is placed; then call \
                         `leticode_start` with `hold: \"{hold}\"` and the same worktree and brief"
                    ),
                }))
            }
            Asked::Placed(a) => {
                let hold = a.hold.clone().unwrap_or_default();
                let started = self.start_with_takeover(
                    worktree,
                    &pl::brief_for(brief, &a),
                    a.door.as_deref(),
                    mode,
                    a.host.as_deref(),
                    a.vm,
                    package,
                    base,
                    takeover,
                    standing,
                );
                match started {
                    Ok(mut v) => {
                        if let Some(session) = v["session"].as_str() {
                            pl::started(&socket, &hold, session);
                            if let Ok(seat) = self.seat() {
                                seat.placement_started(&hold, session);
                            }
                        }
                        v["placed_by"] = pl::answer_field(&a);
                        Ok(v)
                    }
                    Err(why) => {
                        pl::cancel(&socket, &hold);
                        Err(why)
                    }
                }
            }
        }
    }

    /// The second half of a start, once the daemon is up, for `leticode_start` ([`For::Bridge`])
    /// and head-api's `POST /v1/sessions` ([`For::Chat`]) alike: open or join the session, set its
    /// model and its point, and send the brief when there is one.
    #[allow(clippy::too_many_arguments)]
    fn start_on(
        who: &For<'_>,
        d: &daemon::Daemon,
        prepared: Option<&Prepared>,
        worktree: &str,
        title: &str,
        brief: Option<&str>,
        model: Option<&str>,
        mode: &str,
        placement: &Placement,
        fell_back: Option<(String, String)>,
        skipped: &[String],
        fallbacks: &[String],
    ) -> Result<Value, String> {
        let id = prepared.map(|p| p.id.as_str());
        // WHOSE WORK THIS IS: a bridge's session has the caller's conversation for its parent, and
        // only when this call made it - a daemon this call STARTED opened the seat's own package
        // from its command line. head-api's is the operator's own: a root either way.
        let parent = who.parent(d);
        let (session, opened) = if d.started {
            // The daemon opened its own first session, and a package's was told which id to use.
            (head::open_default(d)?, "daemon")
        } else {
            let title = prepared
                .map(|p| p.name.clone())
                .unwrap_or_else(|| title.to_string());
            (
                head::create_session_named(
                    d,
                    who.identity(),
                    &title,
                    worktree,
                    id,
                    "",
                    parent.as_deref(),
                )?,
                "new",
            )
        };
        if let Some(want) = id
            && session != want
        {
            // A daemon from a build that ignores the id would write the transcript under a name
            // nothing of this package is recorded against: said, not papered over.
            let branch = letibot_tools::lifecycle::branch_name(
                want,
                prepared.map(|p| p.name.as_str()).unwrap_or_default(),
            );
            return Err(format!(
                "the daemon on {} opened `{session}` and this package is recorded as `{want}`: \
                 its owner row, its worktree and the branch `{branch}` are named by the id, so a \
                 daemon that mints its own is one this call cannot use. Its log is {}.",
                d.socket.display(),
                d.log.display()
            ));
        }
        let h = Arc::new(Head::attach_named(d, &session, who.identity())?);
        // WHOSE HOLD THIS IS, for a bridge: the lease here and the starter on the store's row, which
        // is the daemon worker's to write seconds later and so goes off this thread. head-api holds
        // nothing: the session is the operator's and outlives the request.
        who.opened(&h);
        if let Err(why) = placed_as_asked(placement, h.placement.as_ref()) {
            // Held and briefless: a VM session whose tools would run here must not start work.
            who.done(&h);
            return Err(format!(
                "`{session}` was opened and no brief was sent: {why}"
            ));
        }
        let mut answer = json!({
            "session": session,
            "worktree": d.workspace.display().to_string(),
            "socket": d.socket.display().to_string(),
            "model": model,
            "daemon_started": d.started,
            // Which of the two sessions this is, because the two look the same in an id
            // and a caller that expected to have opened one should be able to see that it
            // inherited the daemon's.
            "session_opened": opened,
            // Whose work this is, as the session's own row says it: the session that asked for it,
            // or null for one the daemon opened from its own command line.
            "parent": parent,
            // Where this session's tools run, from the daemon's own record and not from the
            // argument: the fact is the daemon's, and a head that cannot tell would report a
            // package's work as being somewhere it is not.
            "placement": placement_json(h.placement.as_ref()),
            // The same thing in a sentence, because this is the field a model reads to answer
            // *where is my work happening* - and the half that matters as much is what did NOT
            // move: the model, the store and the gate are this box's.
            "tools_run": tools_run(h.placement.as_ref()),
        });
        // A package's branch, the commit it started at, and where that commit came from.
        if let Some(p) = prepared {
            answer["branch"] = json!(p.branch);
            answer["base_sha"] = json!(p.base_sha);
            answer["base_from"] = json!(p.base_from);
        }
        // A placement this machine could not give is a WARNING and not a failure: the session is
        // up and its brief is running, and what a reader is owed is which fact put it on the host.
        let mut warnings: Vec<Value> = Vec::new();
        for said in skipped {
            eprintln!("  letibot-mcp: {said}");
            warnings.push(json!({ "code": "config_section_skipped", "said": said }));
        }
        for said in fallbacks {
            eprintln!("  letibot-mcp: {said}");
            warnings.push(json!({ "code": "config_fallback", "said": said }));
        }
        if let Some((code, said)) = &fell_back {
            eprintln!("  letibot-mcp: {said}");
            warnings.push(json!({ "code": code, "said": said }));
        }
        if !warnings.is_empty() {
            answer["warnings"] = json!(warnings);
        }
        // Who this session is filed under, said back: a caller that reconnects is the same
        // seat, and this is the id it can look itself up by.
        answer["started_by"] = json!(who.starter());
        // Each session's model is its own: the daemon's `--provider` is only the default. A session
        // whose tools run elsewhere is QUEUED, not waited for; model, mode and brief go in that
        // order, which the daemon applies in arrival order.
        let placed = placement.is_vm() || placement.host().is_some();
        let mut queued: Vec<&str> = Vec::new();
        if let Some(m) = model {
            let words = match who {
                For::Chat {
                    max_turns: Some(n), ..
                } => format!("{m} max_turns={n}"),
                _ => m.to_string(),
            };
            // A session that has answered nothing yet has no turn to end, so the moment is the next
            // request whatever word is spelled; `turn-end` is the word the tool itself defaults to.
            let set = if placed {
                h.queue_model(&words, ModelWhen::TurnEnd)
            } else {
                h.set_model(&words, ModelWhen::TurnEnd).map(|said| {
                    answer["model_said"] = json!(said);
                })
            };
            match set {
                Ok(()) => {
                    answer["model"] = json!(m);
                    if placed {
                        answer["model_queued"] = json!(true);
                        queued.push("model");
                    }
                }
                Err(why) => {
                    // Held: the session exists and a caller that wants to ask why must be able to
                    // reach it by the id it was told, and no brief was sent, so nothing ran on a
                    // model nobody asked for.
                    who.done(&h);
                    return Err(format!(
                        "`{session}` was opened, and its model could not be set to `{m}`, so the \
                         brief was not sent: {why}. \nThe model is a fact of the SESSION, so this \
                         works over a daemon already serving another provider: pass a provider \
                         this box has a key for (`deepseek`, `glm`, `grok`), or call \
                         `leticode_send` on `{session}` and let the daemon's own model answer"
                    ));
                }
            }
        }
        // Before the brief, so the first tool call runs at the asked point. This seat owns a
        // session it started (its parent edge), so the daemon may set its mode at start,
        // `allow-all` included, without a head; the claim rides `ModeConfirm`. A VM or remote
        // worker still opening queues it behind the model and ahead of the brief.
        let seat = who.starter();
        let set = if d.started || placement.is_vm() {
            h.set_mode(mode)
        } else if placement.host().is_some() {
            h.queue_mode_ask(mode, &seat)
        } else {
            h.ask_mode(mode, MODE_PATIENCE, &seat).and_then(|settled| {
                if settled.applied {
                    Ok(())
                } else {
                    Err(settled.said)
                }
            })
        };
        if let Err(why) = set {
            // Held and briefless, as for the model: the daemon's own point may be wider.
            who.done(&h);
            return Err(format!(
                "`{session}` was opened, and its mode could not be set to `{mode}`, so the \
                 brief was not sent: {why}"
            ));
        }
        answer["mode"] = json!(mode);
        if placed {
            queued.push("mode");
        }
        // A chat's prompt goes on the lane a completion sends one on: queued behind a running
        // turn, exactly as another head's line is.
        let sent = brief.map(|b| match who {
            For::Bridge(_) => h.prompt(b),
            For::Chat { .. } => h.prompt_on(b, PromptDelivery::Queue),
        });
        // Held even when there was no send or it failed: the session exists, and a caller that
        // wants to ask why must be able to reach it by the id it was told.
        who.done(&h);
        if let Some(Err(why)) = sent {
            return Err(why);
        }
        if placed && brief.is_some() {
            queued.push("brief");
            answer["queued"] = json!(queued);
            // The sentence a caller reads instead of polling: the three went out in the order the
            // daemon applies them, so no further call is needed to send the brief.
            answer["state"] = json!(if placement.is_vm() {
                "queued until the VM is up: the model, the mode and the brief are applied in that \
                 order when the session's worker opens"
            } else {
                "queued until the session is open there: the model, the mode and the brief are \
                 applied in that order when its worker opens"
            });
        }
        Ok(answer)
    }

    /// The caller is gone: close every session `start` opened that this bridge still holds.
    /// Closed, not deleted, so `leticode_attach` can reopen one. Returns the ids closed.
    pub fn release_leases(&self) -> Vec<String> {
        let leased: Vec<String> =
            std::mem::take(&mut *self.leased.lock().unwrap_or_else(|e| e.into_inner()))
                .into_iter()
                .collect();
        let mut closed = Vec::new();
        for session in leased {
            let held = self
                .heads
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&session);
            let Some(h) = held else { continue };
            match h.stop() {
                Ok(()) => closed.push(session),
                Err(why) => eprintln!("letibot-mcp: `{session}` outlives its caller: {why}"),
            }
        }
        closed
    }

    /// Hold `h` and answer the head now held. Two calls that reopened one session at once each
    /// attached a head: a live one already held is kept and `h` lets go, so every held head has
    /// its reaper. A held head whose connection is closed is replaced.
    fn hold(&self, h: &Arc<Head>) -> Arc<Head> {
        let mut g = self.heads.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(held) = g.get(&h.session).cloned() {
            if Arc::ptr_eq(&held, h) {
                return held;
            }
            if !held.is_closed() {
                drop(g);
                h.let_go_within(LET_GO_PATIENCE);
                return held;
            }
        }
        g.insert(h.session.clone(), h.clone());
        drop(g);
        // A channel left by a head of this session that ended is not this head's watcher.
        self.gone
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&h.session);
        self.channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&h.session);
        if let Some(tx) = self.push.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            self.channel(h).attach(tx);
        }
        self.reap_when_closed(h);
        h.clone()
    }

    /// Drop `h` once its daemon has closed the connection: after its watcher recorded the end, so
    /// the outbox holds it for a client, and with its socket closed by the head's own drop.
    fn reap_when_closed(&self, h: &Arc<Head>) {
        let heads = Arc::downgrade(&self.heads);
        let channels = Arc::downgrade(&self.channels);
        let gone = Arc::downgrade(&self.gone);
        let me = Arc::downgrade(h);
        h.when_closed(move || {
            let (Some(heads), Some(channels), Some(gone), Some(me)) = (
                heads.upgrade(),
                channels.upgrade(),
                gone.upgrade(),
                me.upgrade(),
            ) else {
                return;
            };
            // `me` outlives the watcher's last pass; its drop then closes the socket.
            if let Some(outbox) = retire(&heads, &channels, &gone, &me) {
                outbox.wait_ended(crate::push::LAST_PASS);
            }
        });
    }

    /// The channel a session's events are recorded in, started on first use: one per session,
    /// because a second watcher on one head would say every event twice.
    fn channel(&self, h: &Arc<Head>) -> Arc<crate::push::Outbox> {
        let mut g = self.channels.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(channel) = g.get(&h.session) {
            return channel.clone();
        }
        let channel = crate::push::watch(h, self.push_rules());
        g.insert(h.session.clone(), channel.clone());
        channel
    }

    /// Push every held session's events on `tx` from now on, those held already included.
    pub fn push_sessions(&self, tx: std::sync::mpsc::Sender<serde_json::Value>) {
        *self.push.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx.clone());
        let heads: Vec<Arc<Head>> = self
            .heads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        for h in heads {
            // A new client, or the first one: either way what was recorded while nobody was
            // reading goes now, and a channel that never existed starts at the state it sees.
            self.channel(&h).attach(tx.clone());
        }
        let ended: Vec<Arc<crate::push::Outbox>> = self
            .gone
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter_map(|g| g.outbox.clone())
            .collect();
        for outbox in ended {
            outbox.attach(tx.clone());
        }
    }

    /// Push the queues' moves for this bridge's folder on `tx` from now on: the same channel as
    /// the held sessions', because a landing and a verdict are what an orchestrator waits for.
    pub fn push_queue(&self, tx: std::sync::mpsc::Sender<serde_json::Value>) {
        // The store and folder a test names win, exactly as `resolve_session` takes them; a
        // running bridge asks the daemon of the folder it was started in.
        let (store, folder, socket) = match &self.names_from {
            Some((store, folder)) => (store.clone(), folder.clone(), None),
            None => match std::env::current_dir()
                .map_err(|e| e.to_string())
                .and_then(|here| daemon::resolve(&here))
            {
                Ok(d) => (d.store, d.workspace, Some(d.socket)),
                // A folder with no daemon yet has no queue to follow; the tools still work, and
                // `leticode_start` will start one.
                Err(_) => return,
            },
        };
        {
            let mut following = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if *following {
                return;
            }
            *following = true;
        }
        crate::queue::watch(&store, &folder, socket.as_deref(), tx);
    }

    /// Join a session this bridge did not start - `leticode_attach`. With the folder's daemon
    /// down it starts it only to reopen a session the store has for this folder. `watch_only` is
    /// the default: the session keeps the head that holds it, and this one only watches.
    pub fn attach(&self, worktree: &str, session: &str, watch_only: bool) -> Result<Value, String> {
        self.attach_placed(worktree, session, watch_only, None)
    }

    /// [`Bridge::attach`], reopening a stored session of this folder when its daemon is down:
    /// the daemon is started on that id and resumes its transcript. `placement` is the one the
    /// session last ran under, when this bridge held it.
    fn attach_placed(
        &self,
        worktree: &str,
        session: &str,
        watch_only: bool,
        placement: Option<&Placement>,
    ) -> Result<Value, String> {
        let (d, session) = daemon_for_session(worktree, session, placement)?;
        // A second attach to a session this bridge already holds is refused. The map is keyed
        // by session id, so a second entry would silently replace the first: the socket that
        // answers its cards would shut down and a `since` cursor would read a stream going back.
        if let Some(held) = self.held(&session) {
            return Err(format!(
                "this bridge already holds `{session}` ({}); an attach would replace that head \
                 and restart the progress ring `leticode_events` counts from. `leticode_list` \
                 says what is held",
                if held.watch_only {
                    "watching it"
                } else {
                    "driving it"
                }
            ));
        }
        let attach = || {
            if watch_only {
                Head::attach_watching(&d, &session)
            } else {
                Head::attach(&d, &session)
            }
        };
        let h = Arc::new(match attach() {
            // The daemon is up and closed this session: it is resumed there, which does nothing to
            // one that is live, and then attached.
            Err(why) if !d.started && stored_here(&d, &session) => {
                head::resume_session_under(&d, &session, "")
                    .map_err(|e| format!("{why}; resuming it from the store failed: {e}"))?;
                attach()?
            }
            other => other?,
        });
        let s = h.snapshot();
        let answer = json!({
            "session": session,
            "worktree": d.workspace.display().to_string(),
            "socket": d.socket.display().to_string(),
            // True only when the folder's daemon was down and was started to reopen this id.
            "daemon_started": d.started,
            "watch_only": watch_only,
            "can_decide": !watch_only,
            // A session somebody else opened: where ITS daemon runs the tools is the one fact
            // an orchestrator following it from here has no other way to learn.
            "placement": placement_json(h.placement.as_ref()),
            "state": s.word(),
            "pending_asks": s.asks.iter().map(|a| a.req_id.clone()).collect::<Vec<_>>(),
            // The same asks typed - `approval`, `question`, `other` - with who asked each.
            "pending": s.asks.iter().map(|a| a.pending(&session)).collect::<Vec<_>>(),
            "last_message": first_line(s.last_message()),
        });
        self.hold(&h);
        Ok(answer)
    }

    /// The head this bridge already holds for a session, if any.
    /// One whose daemon is over is retired here rather than handed out: its reaper runs only when
    /// the connection's reader ends, and a call must not wait on that.
    fn held(&self, session: &str) -> Option<Arc<Head>> {
        let h = self
            .heads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .cloned()?;
        if h.is_closed() {
            retire(&self.heads, &self.channels, &self.gone, &h);
            return None;
        }
        Some(h)
    }

    /// A line into a session the bridge holds. Steered into a running turn at its next step
    /// boundary, as a head's own prompt is - the daemon never rejects it.
    pub fn send(&self, session: &str, text: &str) -> Result<Value, String> {
        self.send_because(session, text, None, PromptDelivery::Steer)
    }

    /// [`Bridge::send`] that also reaches a session this bridge does not hold, citing `because`,
    /// the seq of the operator's message it acts on, when the session is another project's, and on
    /// the lane asked for: `Queue` waits for the running turn to end and opens one of its own.
    ///
    /// A line that begins with a verb is a COMMAND, not a prompt: its words are meant for the
    /// daemon, and delivering them as a turn's next row asks a model to read an instruction nobody
    /// sent it. See [`slash_line`] for which verbs run and which are refused.
    pub fn send_because(
        &self,
        session: &str,
        text: &str,
        because: Option<u64>,
        delivery: PromptDelivery,
    ) -> Result<Value, String> {
        self.send_as(
            session,
            text,
            because.map(letibot_room::PromptBasis::Operator),
            &crate::rooms::handle(),
            delivery,
            false,
        )
    }

    /// [`Bridge::send_because`] where the line hands the package a NEW ITEM: work of its own, not a
    /// word about the work it is already carrying. Only a declared item is counted against
    /// [`letibot_tools::lifecycle::PACKAGE_ITEM_CAP`] and the window that opens with the first, and
    /// the brief that opened the package is item one.
    ///
    /// The caller says it and the bridge never guesses. A follow-up - an answer to the package's own
    /// ask, "rebase onto main", "the check is green", "fix fmt" - is a manager talking while the
    /// package works, and counting those would shut the manager out of its own conversation after
    /// three lines, which is the opposite of what a bound on WORK is for.
    pub fn send_item(
        &self,
        session: &str,
        text: &str,
        because: Option<u64>,
        delivery: PromptDelivery,
    ) -> Result<Value, String> {
        self.send_as(
            session,
            text,
            because.map(letibot_room::PromptBasis::Operator),
            &crate::rooms::handle(),
            delivery,
            true,
        )
    }

    /// A prompt a SCHEDULE row is sending, where `schedule` is `<project>/<name>`: the row IS the
    /// operator's word, so it stands in place of a message seq, and it is also who the session sees
    /// as the author. The room only takes it from the process that row started.
    ///
    /// A row beginning with a verb is refused rather than run: a schedule has no head to ride, and
    /// a daemon verb is not what a `prompt:` field was written to mean.
    pub fn send_from_schedule(
        &self,
        session: &str,
        text: &str,
        schedule: &str,
        delivery: PromptDelivery,
    ) -> Result<Value, String> {
        match slash_line(text) {
            SendLine::Prompt => {}
            SendLine::Refuse => return Err(SLASH_NOT_HERE.into()),
            SendLine::Run(line) => {
                return Err(format!(
                    "a schedule's `prompt:` cannot run the `{}` verb: it holds no session, and a \
                     schedule asks for a turn rather than a command",
                    line.split_whitespace().next().unwrap_or("")
                ));
            }
        }
        // One word for both halves: what the room decides on and what the session reads as the
        // author are the same name, spelled the same way.
        let word = format!("{}{}", letibot_room::SCHEDULE_BASIS_PREFIX, schedule);
        self.send_as(
            session,
            text,
            Some(letibot_room::PromptBasis::Schedule(word.clone())),
            &word,
            delivery,
            // A schedule row is the operator's word, not a manager handing over work: it carries no
            // item, whatever its `prompt:` field says.
            false,
        )
    }

    /// [`Bridge::send_because`] with the consent and the author spelled out. The author is what the
    /// session's transcript files the line under, and the consent is what the room decides with -
    /// the two are separate because a schedule's name is both and a bridge's handle is neither.
    ///
    /// `item` says whether the line hands the package NEW work: see [`Bridge::send_item`] and
    /// [`Bridge::refuses_an_item`].
    fn send_as(
        &self,
        session: &str,
        text: &str,
        because: Option<letibot_room::PromptBasis>,
        from: &str,
        delivery: PromptDelivery,
        item: bool,
    ) -> Result<Value, String> {
        if text.trim().is_empty() {
            return Err("`text` is empty: an empty prompt starts no turn".into());
        }
        // Decided before the session is reached, so a refusal costs no round trip and needs no head:
        // the line is what is wrong with it, not the session.
        match slash_line(text) {
            SendLine::Prompt => {}
            SendLine::Refuse => return Err(SLASH_NOT_HERE.into()),
            SendLine::Run(line) => return self.run_command(session, line),
        }
        // A package's own bounds, judged at the door a NEW ITEM comes through: three items, and two
        // hours from the first. Said back as a refusal with a way out, because the alternative is a
        // branch that quietly becomes a queue. A line that declares no item is not judged here: it
        // is a word about work the package already carries. This sits BEFORE the reopen below, so a
        // package at its cap is refused rather than reopened and loaded with a fourth item.
        if let Some(refusal) = self.refuses_an_item(session, because.as_ref(), delivery, item) {
            return Err(refusal.words());
        }
        let h = match self.head(session) {
            Ok(h) => h,
            Err(why) => match self.reopen_own(session)? {
                Some(h) => h,
                None => {
                    return self
                        .send_unheld(session, text, because, from, delivery)
                        .map_err(|e| format!("{why}. {e}"));
                }
            },
        };
        h.prompt_on(text, delivery)?;
        // Carried. Only a declared item fills the package: a follow-up is the manager's word about
        // work already counted. And only a package this bridge opened has an entry to count in; every
        // other session is none of this ledger's business.
        if item {
            self.packages.took_item(session);
        }
        Ok(json!({
            "queued": true,
            "session": session,
            "lane": lane_word(delivery),
        }))
    }

    /// Whether a line handing the package NEW work (`item: true` at `leticode_send`) is one item too
    /// many: [`letibot_tools::lifecycle::PACKAGE_ITEM_CAP`] items and
    /// [`letibot_tools::lifecycle::PACKAGE_ITEM_WINDOW_MS`] from the first, because a package is one
    /// branch one person can hold in their head and a fourth item is different work wearing the old
    /// item's branch. The brief that opened the package is item one.
    ///
    /// A line that does not declare an item is never refused here and never counted. A follow-up -
    /// an answer to the package's ask, "rebase onto main", "the check is green", "fix fmt" - is a
    /// manager talking while the package works, and three of those say nothing about how much work
    /// the branch carries.
    ///
    /// Two declared items are still let through, because refusing them would be the bridge turning
    /// away a person rather than a manager loading a package:
    /// - one whose basis is a person's word - an operator's message seq, or a schedule row;
    /// - a STEER into a turn already running, which lands inside an item already carried.
    ///
    /// A session this bridge did not open has no entry in the ledger and is capped by nothing here.
    fn refuses_an_item(
        &self,
        session: &str,
        because: Option<&letibot_room::PromptBasis>,
        delivery: PromptDelivery,
        item: bool,
    ) -> Option<ItemRefusal> {
        if !item {
            return None;
        }
        if because.is_some() {
            return None;
        }
        if delivery == PromptDelivery::Steer && self.turn_running(session) {
            return None;
        }
        self.packages.refuses_item(session)
    }

    /// Whether this session's turn is in flight as this bridge last saw it. `false` for a session it
    /// does not hold, and for one whose head cannot be read: a line to either opens a turn of its
    /// own, which is what makes it an item.
    fn turn_running(&self, session: &str) -> bool {
        self.heads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .is_some_and(|h| matches!(h.snapshot().turn, Turn::Running))
    }

    /// Run one of the daemon's verbs for a seat and say what it answered - the same door a head's
    /// typed line rides. A session whose worker is still opening queues it, as a model switch does.
    fn run_command(&self, session: &str, line: &str) -> Result<Value, String> {
        let verb = line.split_whitespace().next().unwrap_or("").to_string();
        let h = self.head_or_child(session)?;
        if in_a_vm(&h) {
            h.queue_slash(line)?;
            return Ok(json!({
                "session": session,
                "command": verb,
                "queued": true,
                "said": "queued until the daemon takes the line; `leticode_status` says what it did",
            }));
        }
        match h.run_slash_or_queued(line, head::ACK_PATIENCE)? {
            Some(said) => Ok(json!({ "session": session, "command": verb, "said": said })),
            None => Ok(json!({
                "session": session,
                "command": verb,
                "queued": true,
                "said": QUEUED_SAID,
            })),
        }
    }

    /// A prompt into a session another head drives, through its own daemon, stored as `from`'s line.
    /// The room decides consent, so a prompt needs what a dm to that seat needs: the operator's
    /// message, or the schedule whose run is asking.
    fn send_unheld(
        &self,
        session: &str,
        text: &str,
        because: Option<letibot_room::PromptBasis>,
        from: &str,
        delivery: PromptDelivery,
    ) -> Result<Value, String> {
        let store = match &self.names_from {
            Some((store, _)) => store.clone(),
            None => daemon::default_store()?,
        };
        let row = crate::store::open_read(&store, "session", None)
            .and_then(|s| s.session(session).map_err(|e| e.to_string()))?
            .ok_or_else(|| format!("the store has no session `{session}` to prompt"))?;
        let d = daemon::resolve(Path::new(&row.workspace_root))?;
        if !daemon::is_up(&d.socket) {
            return Err(format!(
                "`{session}`'s daemon is not running ({}); this bridge does not start another \
                 folder's daemon to prompt it",
                d.socket.display()
            ));
        }
        let mut ask = json!({
            "type": "may_prompt",
            "id": self.rooms.id(),
            "to": session,
            "project": crate::rooms::project_of(Path::new(&row.workspace_root)),
        });
        // The basis is the wire's own shape - a number for a seq, a `schedule:` word for a row - so
        // the frame says what it means rather than the server guessing from its type.
        if let Some(b) = because {
            ask["because"] = serde_json::to_value(b).map_err(|e| e.to_string())?;
        }
        self.rooms.request(&ask)?;
        let seq = crate::fleet::prompt_once(
            &d.socket,
            session,
            text,
            from,
            crate::fleet::ATTACH_TIMEOUT,
            delivery,
        )?;
        Ok(json!({
            "queued": true,
            "session": session,
            "held": false,
            "seq": seq,
            "lane": lane_word(delivery),
            // The folder the session's own daemon answers for: whoever waits for this turn to say
            // something asks that daemon, not the one of the folder the prompt came from.
            "worktree": row.workspace_root,
        }))
    }

    /// Rows on a held session's board under this seat's handle: created, moved to the order given,
    /// or given a new status. The session's model is told at its next turn.
    pub fn todo(&self, session: &str, rows: &Value) -> Result<Value, String> {
        let rows: Vec<letibot_sessionlog::event::TodoState> = serde_json::from_value(rows.clone())
            .map_err(|e| {
                format!(
                    "`rows` is a list of `{{content, status}}`, status one of pending, \
                     in_progress, completed, postponed, cancelled: {e}"
                )
            })?;
        if rows.is_empty() {
            return Err("`rows` is empty: name at least one row".into());
        }
        let h = self.head(session)?;
        let todos = h.driver_todos(rows, TODO_PATIENCE)?;
        Ok(json!({
            "session": session,
            "todos": serde_json::to_value(&todos).unwrap_or(Value::Null),
        }))
    }

    fn is_gone(&self, session: &str) -> bool {
        self.gone
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(session)
    }

    /// Reopen a session this bridge held until its daemon ended it, as the head it had.
    fn reopen_gone(&self, session: &str) -> Result<Arc<Head>, String> {
        let (worktree, placement, watch_only, said) = {
            let g = self.gone.lock().unwrap_or_else(|e| e.into_inner());
            let gone = g
                .get(session)
                .ok_or_else(|| format!("no session `{session}` was held by this bridge"))?;
            (
                gone.worktree.display().to_string(),
                gone.placement.clone(),
                gone.watch_only,
                gone.said.clone(),
            )
        };
        self.attach_placed(&worktree, session, watch_only, placement.as_ref())
            .map_err(|e| {
                format!("`{session}` was dropped because {said}, and reopening it failed: {e}")
            })?;
        self.head(session)
    }

    /// Drive a session this seat started and does not hold: one its daemon ended, or one a bridge
    /// before this one held. `None` for a session that is not this seat's.
    fn reopen_own(&self, session: &str) -> Result<Option<Arc<Head>>, String> {
        if self.is_gone(session) {
            return self.reopen_gone(session).map(Some);
        }
        let Some(worktree) = self.own_worktree(session)? else {
            return Ok(None);
        };
        match self.attach_placed(&worktree, session, false, None) {
            Ok(_) => self.head(session).map(Some),
            // Another call of this bridge attached it first.
            Err(why) => match self.held(session) {
                Some(h) => Ok(Some(h)),
                None => Err(format!(
                    "`{session}` is this seat's, and reopening it failed: {why}"
                )),
            },
        }
    }

    /// The folder of a session this seat started, by its own row: the starter, or a parent that is
    /// this seat's conversation. Archived rows count, unlike in [`Bridge::started`]: a closed
    /// session is archived, and naming it is asking for it back. A seat read off the folder proves
    /// nothing, since two bridges share it: `may_prompt` stays the door there.
    fn own_worktree(&self, session: &str) -> Result<Option<String>, String> {
        let Some(seat) = self
            .known_seat()
            .filter(|s| !crate::rooms::is_folder_seat(s))
        else {
            return Ok(None);
        };
        let at = crate::holds::store_of(self)?;
        if !crate::store::exists(&at) {
            return Ok(None);
        }
        let store = crate::store::open_read(&at, "session", None)?;
        let unread = |e| format!("`{session}` could not be read from {}: {e}", at.display());
        let Some(row) = store.session(session).map_err(unread)? else {
            return Ok(None);
        };
        let local = letibot_room::SeatId::parse(&seat).map(|id| id.local);
        let child = local.is_some() && row.parent_session_id == local;
        let mine =
            child || store.session_starter(session).map_err(unread)?.as_deref() == Some(&*seat);
        Ok((mine && !daemon_helper(&row)).then_some(row.workspace_root))
    }

    /// What the session is doing, in the words the orchestrator branches on.
    pub fn status(&self, session: &str) -> Result<Value, String> {
        let h = self.head(session)?;
        let s = h.snapshot();
        let turn = match &s.turn {
            Turn::Idle => json!("idle"),
            Turn::Running => json!("running"),
            Turn::Failed(why) => json!({ "state": "failed", "why": why }),
        };
        let mut out = json!({
            "session": session,
            "state": s.word(),
            // This bridge's own build, and `stale` once a deploy replaced it on disk.
            "bridge": crate::exe_stamp::watch().status(),
            // What answers this session's turns, as `/models` spells it: read off the last round the
            // daemon sent. Empty is *not known* - a session that has never run a turn under this head -
            // and not `local`, which is a model and not a guess.
            "model": if s.model.is_empty() {
                Value::Null
            } else {
                json!(s.model)
            },
            // The last time the provider itself was in trouble, in the daemon's own words: the kind,
            // the reset time it gave, and where the daemon moved the session if it did. `null` is a
            // session whose provider has not failed since this head attached.
            "last_trouble": s
                .last_trouble
                .as_ref()
                .map(|t| t.to_json())
                .unwrap_or(Value::Null),
            // Where this session's tools run - `host`, or `host:NAME`, or null when the
            // daemon recorded nothing this build can read. A caller reading a diff or a test
            // result needs it: the same words mean one thing here and another on a machine.
            "placement": placement_json(h.placement.as_ref()),
            // Whether this head may act on the session at all: a caller that cannot
            // see the difference asks twice why `leticode_send` refused.
            "watch_only": h.watch_only,
            "turn": turn,
            "turn_id": s.turn_id,
            "todos": serde_json::to_value(&s.todos).unwrap_or(Value::Null),
            "last_message": s.last_message(),
            "cost_usd": s.meter.cost_micros_usd.map(|m| m as f64 / 1_000_000.0),
            "tokens": {
                "prompt": s.meter.prompt_tokens,
                "cached": s.meter.cached_tokens,
                "predicted": s.meter.predicted_tokens,
            },
            // The package so far: every round this head watched, summed. `cost_usd`
            // and `tokens` above are the last round only.
            "spent": {
                "cost_usd": s.spent.cost_micros_usd.map(|m| m as f64 / 1_000_000.0),
                "prompt": s.spent.prompt_tokens,
                "cached": s.spent.cached_tokens,
                "predicted": s.spent.predicted_tokens,
                "rounds": s.rounds,
            },
            // The model's own background jobs still running: each ends in a turn that says so, so an
            // idle session holding one is waiting rather than done, unless the model parked it with
            // `wake: "later"`; the daemon's `activity` answers that and this list does not.
            "jobs_open": s.jobs_open.iter().collect::<Vec<_>>(),
            // And the same jobs with what their cgroups hold, from the kernel: a job whose host pid
            // is invisible from a sandboxed seat still has 75 processes and 17 GiB, and a model that
            // reads only `jobs_open` has to guess. An empty clause is a host with no cgroup.
            "jobs": s
                .jobs_open
                .iter()
                .map(|h| json!({
                    "handle": h,
                    "cgroup": s.jobs_cgroup.get(h).cloned().unwrap_or_default(),
                }))
                .collect::<Vec<_>>(),
            // What the DAEMON says the session is waiting on (`PROTOCOL_VERSION` 52), instead of
            // timed settle windows. `waiting_on` is the list
            // in a reader's words and `activity` is the value itself, so a caller can branch on it.
            "activity": serde_json::to_value(&s.activity).unwrap_or(Value::Null),
            "waiting_on": s.waiting_on(),
            // Whether an unfinished todo needs one of the running jobs, from the daemon's own list.
            // `wait` holds on the daemon's activity, not this; the key stays for callers that ask.
            "waiting_on_jobs": s.waiting_on_jobs(),
            "pending_asks": s.asks.iter().map(|a| a.req_id.clone()).collect::<Vec<_>>(),
            // The same asks typed - `approval`, `question`, `other` - with who asked each.
            "pending": s.asks.iter().map(|a| a.pending(session)).collect::<Vec<_>>(),
            // What the daemon said to the last frame it refused. An answer that arrives after
            // its card closed is refused rather than applied, and an orchestrator that could not
            // see the refusal would keep believing it answered.
            "last_rejection": s.rejection,
            "seq": s.seq,
            // Non-null when the daemon is another build than this bridge. An OLDER daemon is said
            // plainly - both builds, and that a restart of the session picks up the new build -
            // because after a deploy that skew is expected and everything it sends is read. A NEWER
            // daemon keeps the sentence about skipped frames, which is what the caller must know.
            "protocol_skew": s.skew_said(),
            // Lines from the daemon this build could not read and skipped.
            "unreadable_frames": s.unreadable,
            // What keeps the daemon from its idle exit, `nothing holds it`, or null for a daemon
            // that never idles out or did not answer in time.
            "idle_exit": h.idle_exit_within(IDLE_EXIT_PATIENCE),
            // What this session holds on disk, for the operator and for the agent that made the
            // leftovers: `holds: scope 3 processes, 1.2 GiB now of a 32.0 GiB cap · idle 12m`.
            // Null for a session this build never recorded an owner row for.
            "holds": crate::holds::status_line(self, session),
        });
        // What the last ending measured, which is the question: `prefix_check` says whether
        // zero reuse was a slot that did not hold the history or a prompt that diverged, and the
        // dialect's sha says which template produced it. Keys named once, in `State`.
        for (key, value) in s.measured_keys() {
            out[key] = value;
        }
        // The brief's report, when the last message is one. Absent, not empty, when it is
        // not. The newest report rather than the last message, because a run that reports and is
        // then woken by its own jobs ends on *nothing new in them*; `report_is_last` says which.
        if let Some(report) = crate::report::parse(s.last_message()) {
            out["report"] = report.to_json();
            out["report_is_last"] = json!(true);
        } else if let Some(report) = s.last_report.as_deref().and_then(crate::report::parse) {
            out["report"] = report.to_json();
            out["report_is_last"] = json!(false);
        }
        Ok(out)
    }

    /// The progress since a cursor: tool calls, results, jobs, turns, asks, warnings and the
    /// first line of what was said. A cursor older than the ring is answered with what remains
    /// *and* a `dropped` count, because a caller that believes it has the whole story cannot tell.
    pub fn events(
        &self,
        session: &str,
        since: Option<u64>,
        limit: Option<u64>,
    ) -> Result<Value, String> {
        let h = self.head(session)?;
        let limit = limit
            .unwrap_or(EVENTS_LIMIT as u64)
            .clamp(1, head::RING as u64) as usize;
        let page = h.events(since.unwrap_or(0), limit);
        let mut out = json!({
            "session": session,
            "entries": page.entries.iter().map(|e| e.to_json()).collect::<Vec<_>>(),
            "next": page.next,
        });
        if page.dropped > 0 {
            out["dropped"] = json!(page.dropped);
        }
        Ok(out)
    }

    /// The cards still owed an answer, with the ladder each offers.
    pub fn asks(&self, session: &str) -> Result<Value, String> {
        let h = self.head(session)?;
        let asks = h.asks();
        Ok(json!({
            "session": session,
            "asks": asks.iter().map(|a| a.to_json()).collect::<Vec<_>>(),
        }))
    }

    /// Answer a card. The option must be one the ask offered; anything else is refused
    /// with the list, because an answer to a question nobody asked is input from nowhere.
    /// `answered` is the daemon's own word, not the fact that the frame was sent: an ask past its
    /// deadline comes back `expired: true`, with when and what the model was told.
    pub fn answer(
        &self,
        session: &str,
        ask: &str,
        option: &str,
        note: Option<&str>,
    ) -> Result<Value, String> {
        let h = self.head(session)?;
        let mut out = json!({ "session": session, "ask": ask, "option": option });
        match h.answer(ask, option, note)? {
            crate::head::Answered::Took { said } => {
                out["answered"] = json!(true);
                out["said"] = json!(said);
            }
            crate::head::Answered::Expired { said } => {
                out["answered"] = json!(false);
                out["expired"] = json!(true);
                out["said"] = json!(said);
            }
        }
        Ok(out)
    }

    /// The worktree's branch against its merge base.
    pub fn diff(&self, session: &str, full: bool) -> Result<Value, String> {
        let h = self.head(session)?;
        let mut out = diff::diff(&h.worktree, full);
        out["session"] = json!(session);
        Ok(out)
    }

    /// The conversation itself, from a cursor, as the daemon serves it to a head. Not the
    /// store: one SQLite file is shared by every daemon on the box, and a reader there sees
    /// sessions it was never told about. A watched session answers this too: reading is not acting.
    pub fn transcript(
        &self,
        session: &str,
        since: Option<u64>,
        limit: Option<u64>,
        reasoning: bool,
    ) -> Result<Value, String> {
        let h = self.head(session)?;
        let limit = limit.unwrap_or(crate::rows::LIMIT as u64).clamp(1, 1000) as usize;
        let snap = h.rows(&h.session, head::PEEK_PATIENCE)?;
        let mut out = crate::rows::page(&snap, since.unwrap_or(0), limit, reasoning);
        out["session"] = json!(session);
        Ok(out)
    }

    /// Move the session's approval point, and ask a PERSON for the one that needs them -
    /// `leticode_mode`. The bridge never consents: a program that sent `consented: true` for
    /// `allow-all` would be the lie the consent exists to prevent.
    ///
    /// A CHILD of a held session is a session of its own here, and its point is its own
    /// (`Harness::point_is_own`). It moves ONE session: `scope: "session"` in the answer separates
    /// it from the PROJECT's standing mode, which is the operator's `/mode` to set.
    pub fn set_mode(&self, session: &str, mode: &str) -> Result<Value, String> {
        self.set_mode_within(session, mode, MODE_PATIENCE)
    }

    /// [`Bridge::set_mode`] with the caller's own patience for the confirmation. The tool waits
    /// [`MODE_PATIENCE`]; a test of what a timeout leaves behind waits less.
    pub fn set_mode_within(
        &self,
        session: &str,
        mode: &str,
        patience: Duration,
    ) -> Result<Value, String> {
        if mode.trim().is_empty() {
            return Err("`mode` is empty: name the approval point, e.g. `writes-allowed`".into());
        }
        let h = self.head_or_child(session)?;
        // Inside a VM the guest IS the boundary, so `allow-all` needs nobody, and before the worker
        // opens there is nobody to ask: the point is queued instead. The guest's daemon holds only
        // this session and its store goes with the VM, so `scope` reads the same as the ask door's
        // answer.
        if in_a_vm(&h) {
            h.set_mode(mode.trim())?;
            return Ok(json!({
                "session": session,
                "mode": mode.trim(),
                "queued": true,
                "answer": "nobody",
                "scope": "session",
                "said": "queued: a firecode VM is the boundary, so `allow-all` inside one needs no \
                         confirmation. It is applied, in order behind the model, when the session's \
                         worker opens. This session's point; `/mode` in a head is what records a \
                         project's",
            }));
        }
        let settled = h.ask_mode(mode.trim(), patience, &self.seat_id())?;
        Ok(json!({
            "session": session,
            "mode": settled.name,
            "applied": settled.applied,
            // Who settled it, in one word: `yes` (a person in a head), `no` (a person in a
            // head), `nobody` (no person had to be asked), or `restored` (the operator's earlier
            // confirm on this seat's session is on record - `said` names when it was given).
            "answer": settled.answer,
            // The ask door moves the session and no project row (`Harness::move_session_point`).
            "scope": "session",
            "said": settled.said,
        }))
    }

    /// Move the session's model, at the next turn boundary - `leticode_model`. The daemon's
    /// `/models` verb is per session and writes its row, so a restart restores it; a mid-turn
    /// switch takes at the turn's end. A `…-sub-…` CHILD id answers too, through the door
    /// `leticode_mode` uses.
    pub fn set_model(
        &self,
        session: &str,
        model: &str,
        when: Option<&str>,
    ) -> Result<Value, String> {
        let model = model.trim();
        if model.is_empty() {
            return Err(
                "`model` is empty: name what should answer, e.g. `deepseek/deepseek-chat`, or \
                 `local` for this box's own server"
                    .into(),
            );
        }
        // The moment BEFORE the session is looked up: a word that names no moment is the caller's
        // mistake and is answered as one, not after a round trip. The four words are the same four a
        // head's `/models <name> <when>` takes, and the door behind is the same one.
        let when = match when {
            None => ModelWhen::TurnEnd,
            Some(w) => ModelWhen::of_word(w).ok_or_else(|| {
                format!(
                    "`when` is `{w}`: name one of {}, or leave it out for `{}`",
                    ModelWhen::WORDS.join(", "),
                    ModelWhen::TurnEnd.word()
                )
            })?,
        };
        let h = self.head_or_child(session)?;
        // The same rule as the mode: a session whose worker is opening cannot answer `/models`, and
        // giving up on it is how a package's brief came to run on the daemon's own model.
        if in_a_vm(&h) {
            h.queue_model(model, when)?;
            return Ok(json!({
                "session": session,
                "model": model,
                "when": when.word(),
                "queued": true,
                "said": "queued until the VM is up: the switch is applied, in order, when the \
                         session's worker opens. `leticode_status` names the model it is on",
            }));
        }
        let Some(said) = h.set_model_or_queued(model, when, head::ACK_PATIENCE)? else {
            return Ok(json!({
                "session": session,
                "model": model,
                "when": when.word(),
                "queued": true,
                "said": QUEUED_SAID,
            }));
        };
        Ok(json!({
            "session": session,
            "model": model,
            // The moment the caller asked for, beside the daemon's own sentence saying which moment
            // it read: `turns go to … when this turn ends`, or the next request, between turns.
            "when": when.word(),
            "said": said,
        }))
    }

    /// Lift a session's consecutive-refusal circuit breaker so its calls are asked again -
    /// `leticode_breaker`. Only the seat that STARTED that session may, and the daemon
    /// checks the name the line carries, so a bridge that cannot name its own seat refuses HERE
    /// rather than sending the bare line: that spelling is a person at a head's, and sending it
    /// would spend the operator's permission on a seat's behalf.
    pub fn reopen_breaker(&self, session: &str) -> Result<Value, String> {
        // Asked first, because the answer does not depend on the session: a bridge that cannot
        // name itself never holds this door, whatever it names after. A child session's breaker
        // belongs to the seat that started its parent, and the daemon walks the parent edge to
        // find that seat - this call names itself and lets the daemon decide.
        let seat = Bridge::breaker_claim(self.known_seat().as_deref(), session)?;
        let h = self.head_or_child(session)?;
        match h.reopen_breaker_or_queued(&seat, head::ACK_PATIENCE)? {
            Some(said) => Ok(json!({ "session": session, "seat": seat, "said": said })),
            None => Ok(json!({
                "session": session,
                "seat": seat,
                "queued": true,
                "said": QUEUED_SAID,
            })),
        }
    }

    /// The seat a breaker request may carry: this bridge's own, or the reason it holds no claim on
    /// any session's breaker. Read on its own because whether [`Bridge::known_seat`] finds an id
    /// depends on the folder and the environment a process runs in, and this answer does not.
    fn breaker_claim(known: Option<&str>, session: &str) -> Result<String, String> {
        known.map(str::to_string).ok_or_else(|| {
            format!(
                "this bridge cannot name the seat it speaks as, so it cannot ask to reopen \
                 `{session}`'s breaker: that verb belongs to the seat that started the session, \
                 and the line that names nobody is the operator's own at a head (`/gate reopen`)."
            )
        })
    }

    /// Interrupt, then close the session here and leave: a placement settles as it closes, so the
    /// branch a host session worked on comes home now. The rows stay on disk, so any head can
    /// reopen it.
    pub fn stop(&self, session: &str) -> Result<Value, String> {
        let h = self.head(session)?;
        // The record a settle leaves is what says the daemon's close has finished, so the one an
        // earlier close left must not be read as this one's: it goes before the close is sent.
        let host = h
            .placement
            .as_ref()
            .and_then(Placement::host)
            .map(str::to_string);
        if host.is_some() {
            letibot_tools::remote::forget_settle_record(&h.worktree, session);
        }
        h.stop()?;
        self.leased
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session);
        let mut g = self.heads.lock().unwrap_or_else(|e| e.into_inner());
        g.remove(session);
        drop(g);
        // The watcher goes with the head, and the records it never delivered stay in the file: a
        // session started again on this folder is the same channel, resumed where it stopped.
        self.channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session);
        let mut answer = json!({ "stopped": true, "session": session, "closed": true });
        // The daemon's own line carries the commit, and the head cannot read it - so it names the
        // branch the caller must look at, on the one rule the placement itself uses.
        if let Some(host) = host {
            let branch = letibot_tools::remote::back_branch_for(&host, session);
            // The daemon's own fetch on close is not seen from here, so the settle it leaves is
            // awaited first, and a branch that is not there after that is collected now.
            let vm = matches!(h.placement, Some(Placement::RemoteVm(_)));
            let repo = h.worktree.clone();
            let collect = || {
                let hosts = Hosts::load();
                let declared = hosts
                    .get(&host)
                    .ok_or_else(|| hosts.refusal(&host).to_string())?;
                letibot_tools::remote::collect(&letibot_tools::remote::CollectSpec {
                    host: declared.clone(),
                    session: session.to_string(),
                    repo: repo.clone(),
                    ssh: None,
                    paths: letibot_tools::remote::Paths::from_env(),
                    vm,
                    // The box's own store: this collect runs right after a stop, and the row says
                    // whether that stop has actually settled the session's compute.
                    store: None,
                })
                .map_err(|e| e.to_string())
            };
            stop_branch(
                &mut answer,
                &h.worktree,
                &branch,
                session,
                &host,
                self.settle_wait,
                collect,
            );
        }
        // Where the scratch is, and until when. A stop took the scratch dir with the session until
        // 2026-12-30, when a finished audit package lost 194 screenshots and their metrics this
        // way; the answer names the kept directory so the caller reads it instead of re-running
        // the work. A session placed on another host wrote its scratch there - no directory here.
        if let Some((dir, until)) =
            letibot_tools::lifecycle::kept_scratch_here(session, letibot_tools::lifecycle::now_ms())
        {
            answer["scratch"] = json!({
                "path": dir.display().to_string(),
                "kept_until_ms": until,
                "said": format!(
                    "kept at {} until {}; what you must keep goes to a durable folder you name in \
                     your report, not here",
                    dir.display(),
                    letibot_tools::lifecycle::stamp_of(until),
                ),
            });
        }
        Ok(answer)
    }

    /// Put a session this bridge holds out of sight (`leticode_archive`): the daemon closes it and
    /// writes the row, and opening the id brings it back into the list. The head goes with the
    /// session, so it is dropped from the map as `stop` does.
    pub fn archive(&self, session: &str, reason: &str) -> Result<Value, String> {
        let h = self.head(session)?;
        h.archive(reason)?;
        let mut g = self.heads.lock().unwrap_or_else(|e| e.into_inner());
        g.remove(session);
        drop(g);
        self.channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session);
        Ok(json!({
            "session": session,
            "archived": true,
            "closed": true,
            "reason": reason,
            // The door back, said because it is not this tool: the session is out of SIGHT, not
            // gone, and a caller told only `archived: true` would think it had been deleted.
            "said": format!(
                "{session} is out of the list now and nothing is deleted: `letibot --sessions \
                 --archived` lists it, and opening it by id puts it back"
            ),
        }))
    }

    /// Collect a session that is already stopped. A placement's branch comes home as its session
    /// closes, which `letibot --stop` or a dead daemon skips. Collected by the names the placement
    /// was made from: session id, host and repository.
    pub fn collect(
        &self,
        session: &str,
        host: &str,
        folder: Option<&str>,
        vm: bool,
    ) -> Result<Value, String> {
        let session = session.trim();
        // Item 3: a package placed in a VM on THIS box is collected by firecode's own answer, not
        // by an ssh to a host - there is no host to name, and where the work IS decides whether
        // "collected" is true.
        if let Ok(h) = self.head(session)
            && matches!(h.placement, Some(Placement::Firecode))
        {
            return firecode_collect(session);
        }
        // The id is the caller's, and this box's own row is the one fact here that says whether that
        // session's compute is standing. Asked before anything else, because a collect of a session
        // still running is the wrong order and the sweep it ends in takes the checkout it works in.
        if let Some(state) = letibot_tools::remote::owner_state_here(None, session)
            && matches!(
                state,
                letibot_tokencore::store::OwnerState::Live
                    | letibot_tokencore::store::OwnerState::Closing
            )
        {
            return Err(format!(
                "`{session}` is `{}` in this box's own record, so its compute is still on the \
                 host: a collect would sweep the checkout it works in. `leticode_stop` it first, \
                 then collect - nothing was fetched.",
                state.word()
            ));
        }
        let hosts = Hosts::load();
        let name = host.trim();
        let Some(declared) = hosts.get(name) else {
            return Err(format!(
                "{} `leticode_collect` checks a `host` the same way `where: host:{name}` does, \
                 and nothing was fetched.",
                hosts.refusal(name)
            ));
        };
        // The folder is where the branch comes home: this process's own when the caller names none,
        // because an MCP server is started in the project it serves.
        let repo = match folder.map(str::trim).filter(|f| !f.is_empty()) {
            Some(folder) => std::path::PathBuf::from(folder),
            None => std::env::current_dir().map_err(|e| {
                format!(
                    "no `folder` was given and this process has no working directory to collect \
                     into: {e}"
                )
            })?,
        };
        let session = session.trim();
        let said = letibot_tools::remote::collect(&letibot_tools::remote::CollectSpec {
            host: declared.clone(),
            session: session.to_string(),
            repo,
            ssh: None,
            paths: letibot_tools::remote::Paths::from_env(),
            vm,
            // The box's own store. The id is the caller's, so this row is the only proof here that
            // the session it names has stopped: `collect` frees nothing while it says otherwise.
            store: None,
        })
        .map_err(|e| e.to_string())?;
        Ok(json!({
            "session": session,
            "host": name,
            // The branch, named here because the sentence is the daemon's own words and a caller
            // wants the ref it can diff.
            "branch": letibot_tools::remote::back_branch_for(name, session),
            "said": said,
        }))
    }

    /// What this bridge is holding, and what each of them is doing. The seat's own sessions are
    /// re-derived from the store first (`reclaim`): a person reading the list after a reconnect must
    /// see what the seat can act on, not what this process happens to have attached yet.
    pub fn list(&self) -> Value {
        let reclaimed = self.reclaim();
        let heads: Vec<Arc<Head>> = {
            let g = self.heads.lock().unwrap_or_else(|e| e.into_inner());
            g.values().cloned().collect()
        };
        let mut rows: Vec<Value> = heads
            .iter()
            .map(|h| {
                let s = h.snapshot();
                json!({
                    "session": h.session,
                    "worktree": h.worktree.display().to_string(),
                    "socket": h.socket.display().to_string(),
                    "placement": placement_json(h.placement.as_ref()),
                    "watch_only": h.watch_only,
                    "state": s.word(),
                    "pending_asks": s.asks.len(),
                    "pending": letibot_transcript::pending::kinds(
                        &s.asks.iter().map(|a| a.pending(&h.session)).collect::<Vec<_>>(),
                    ),
                    "last_message": first_line(s.last_message()),
                    "closed": s.closed,
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            a["session"]
                .as_str()
                .unwrap_or_default()
                .cmp(b["session"].as_str().unwrap_or_default())
        });
        json!({
            "seat": reclaimed["seat"].clone(),
            "sessions": rows,
            // The ids this very call took back from the store, and the ones it could not (§
            // `reclaim`): a held session whose daemon is stopped is still the seat's, and the
            // answer says which those are instead of leaving them out.
            "reclaimed": reclaimed["reclaimed"].clone(),
            "elsewhere": reclaimed["elsewhere"].clone(),
        })
    }

    /// Say, in the store, that this seat started `session`: the durable half of the hold, which a
    /// restarted bridge re-derives from ([`Bridge::reclaim`]).
    ///
    /// Off the caller's thread: the row belongs to the daemon worker and lands seconds after the
    /// id, so the writer retries up to [`STARTER_PATIENCE`] and says so if the row never lands.
    /// [`Bridge::started`] also reads the parent edge, so a reconnect does not depend on this
    /// write.
    fn record_starter(&self, session: &str) {
        let seat = self.seat_id();
        let store_at = match crate::holds::store_of(self) {
            Ok(p) => p,
            Err(why) => {
                eprintln!(
                    "letibot-mcp: `{session}` is not recorded as `{seat}`'s ({why}), so a bridge \
                     that starts again finds it only by the parent edge"
                );
                return;
            }
        };
        let session = session.to_string();
        let named = session.clone();
        let seat_named = seat.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("mcp-starter-{session}"))
            .spawn(move || {
                let store = match crate::store::open(&store_at, "session", None) {
                    Ok(s) => s,
                    Err(why) => {
                        eprintln!(
                            "letibot-mcp: `{session}` is not recorded as `{seat}`'s: the store at \
                             {} ({why})",
                            store_at.display()
                        );
                        return;
                    }
                };
                if let Err(why) = record_starter_in(&store, &session, &seat, STARTER_PATIENCE) {
                    eprintln!(
                        "letibot-mcp: `{session}` is not recorded as `{seat}`'s: {why}, \
                         so a bridge that starts again finds it only by the parent edge"
                    );
                }
            });
        if let Err(e) = spawned {
            eprintln!("letibot-mcp: no thread to record `{named}` as `{seat_named}`'s: {e}");
        }
    }

    /// The holds this seat's sessions are, re-derived from the store: what a bridge does when it
    /// starts again, because a reconnect is a new process under the same seat id and nothing in
    /// RAM says which sessions are its. Answers what it took back and what it could not, by id,
    /// because a hold that is not re-derived is a session the seat can no longer act on.
    pub fn reclaim(&self) -> Value {
        let Some(seat) = self.known_seat() else {
            return json!({
                "seat": Value::Null,
                "reclaimed": [],
                "held": [],
                "elsewhere": [],
                "said": "this process cannot say which seat it is - neither `CLAUDE_CODE_SESSION_ID` \
                          nor a seat this folder was given before is here - so nothing is re-derived",
            });
        };
        let mut out = json!({"seat": seat, "reclaimed": [], "held": [], "elsewhere": []});
        let rows = match self.started(&seat) {
            Ok(rows) => rows,
            // What could not be read is SAID, because an empty list and a store that would not
            // open look the same from here and mean opposite things to the seat that reconnected.
            Err(why) => {
                out["said"] = json!(format!(
                    "the store could not be read for `{seat}`'s sessions, so nothing is re-derived: \
                     {why}"
                ));
                return out;
            }
        };
        for row in rows {
            if self.held(&row.id).is_some() {
                push(&mut out["held"], &row.id);
                continue;
            }
            match self.reattach(&row.id, Path::new(&row.workspace)) {
                Ok(_) => push(&mut out["reclaimed"], &row.id),
                Err(why) => push(&mut out["elsewhere"], &format!("{}: {why}", row.id)),
            }
        }
        out
    }

    /// Every session this seat started, from the store: the `session.starter` row
    /// ([`Bridge::record_starter`]) or the parent edge to this seat's own conversation (`cc-<id>`),
    /// which the daemon writes with the session row, so a hold is re-derivable before the starter
    /// write lands. The local half is unique to one conversation, so no other seat's session
    /// matches.
    ///
    /// `Err` when the store would not open, which is not the same fact as nothing recorded.
    /// Archived sessions are left out: the operator put them out of sight.
    fn started(&self, seat: &str) -> Result<Vec<letibot_tokencore::store::Started>, String> {
        let store_at = crate::holds::store_of(self)?;
        if !crate::store::exists(&store_at) {
            return Ok(Vec::new());
        }
        let store = crate::store::open_read(&store_at, "session", None)
            .map_err(|why| format!("{}: {why}", store_at.display()))?;
        let mut rows = store
            .sessions_started_by(seat)
            .map_err(|why| format!("{}: {why}", store_at.display()))?;
        if let Some(local) = letibot_room::SeatId::parse(seat).map(|id| id.local)
            && let Ok(children) = store.children_of(&local)
        {
            for row in children {
                if row.archived_ms.is_some() || rows.iter().any(|r| r.id == row.id) {
                    continue;
                }
                // A hold is on a conversation. The tree's shadow of a session this seat started
                // is parented to it and is nobody's to continue, so it is no more a hold than it
                // is a subagent - see `letibot_sessionlog::is_daemon_helper`.
                if daemon_helper(&row) {
                    continue;
                }
                rows.push(letibot_tokencore::store::Started {
                    id: row.id,
                    workspace: row.workspace_root,
                    created_ms: row.created_ms,
                    archived: false,
                });
            }
        }
        rows.retain(|r| !r.archived);
        Ok(rows)
    }

    /// Is `session` one this seat started, by either trace the store keeps ([`Bridge::started`])?
    /// A read and nothing else - the door that ATTACHES is [`Bridge::reclaim`].
    fn ours(&self, session: &str) -> Result<bool, String> {
        let Some(seat) = self.known_seat() else {
            return Ok(false);
        };
        Ok(self.started(&seat)?.iter().any(|r| r.id == session))
    }

    /// Put a full head back on a session of this seat's - one that may prompt and answer, not a
    /// watcher: the whole point of a re-derived hold is that its verbs work again.
    fn reattach(&self, session: &str, workspace: &Path) -> Result<Arc<Head>, String> {
        let d = daemon::resolve(workspace)
            .map_err(|why| format!("its folder's daemon cannot be found: {why}"))?;
        if !daemon::is_up(&d.socket) {
            return Err(crate::known_issue::append(
                "no_daemon",
                format!(
                    "no daemon is serving {} - it is stopped, and a `leticode_start` on that worktree \
                     opens one",
                    d.workspace.display()
                ),
            ));
        }
        let h = Arc::new(Head::attach(&d, session)?);
        Ok(self.hold(&h))
    }

    /// One held session, or a refusal naming the ones it does hold - a caller that mistyped
    /// an id should not have to ask `leticode_list` to find out.
    fn head(&self, session: &str) -> Result<Arc<Head>, String> {
        if let Some(h) = self.held(session) {
            return Ok(h);
        }
        // Not held HERE, and this door deliberately does not attach one: holds are re-derived in
        // `notifications/initialized` and `leticode_list` ([`Bridge::reclaim`]). A folder's seat id
        // is the FOLDER's without `CLAUDE_CODE_SESSION_ID`, so attaching on a store lookup could
        // take a live session another bridge drives, skipping the `may_prompt` consent
        // `send_unheld` asks.
        let store_said = match self.ours(session) {
            // It IS this seat's and not held here: the re-derivation has not run, or did not land.
            // The one call that re-derives it is named rather than done behind the caller's back.
            Ok(true) => "`leticode_list` re-derives this seat's holds from the store, and this \
                 session is one of them"
                .to_string(),
            Ok(false) => String::new(),
            // A store that could not be read is a fact the caller is owed, because *it holds none*
            // would be a wrong answer about a live conversation.
            Err(why) => why,
        };
        let held: Vec<String> = self
            .heads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
        let ended = self
            .gone
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .map(|g| format!(". `{session}` was dropped because {}", g.said))
            .unwrap_or_default();
        let asked = if store_said.is_empty() {
            String::new()
        } else {
            format!(". {store_said}")
        };
        Err(crate::known_issue::append(
            "no_session",
            format!(
                "no session `{session}` is held by this bridge; it holds {}{ended}{asked}",
                if held.is_empty() {
                    "none — `leticode_start` opens one".to_string()
                } else {
                    held.join(", ")
                }
            ),
        ))
    }

    /// The head a verb about a session's OWN approval point speaks through: a held session, one
    /// this seat started, or a CHILD of a held one. A started session's parent is the SEAT, which
    /// is never a held session, so it is asked for before the parent is. A child's head is not
    /// held, so the verb leaves `leticode_list`'s holds as they were.
    fn head_or_child(&self, session: &str) -> Result<Arc<Head>, String> {
        if let Some(h) = self.held(session) {
            return Ok(h);
        }
        if let Some(h) = self.reopen_own(session)? {
            return Ok(h);
        }
        // Not a child of anything the store knows: the held-session refusal, whole.
        let Some(parent) = parent_of(self, session)? else {
            return self.head(session);
        };
        let held_parent = self.held(&parent).ok_or_else(|| {
            format!(
                "`{session}` is a subagent of `{parent}`, which this bridge does not hold: a \
                 child's point is set through the session that started it, and that one is not \
                 held here"
            )
        })?;
        if held_parent.watch_only {
            return Err(format!(
                "`{parent}` is watched, not held, so its child `{session}` is not this bridge's to \
                 move: attach with `watch_only: false` if you mean to drive it"
            ));
        }
        let d = daemon::resolve(&held_parent.worktree)
            .map_err(|why| format!("its parent's daemon cannot be found: {why}"))?;
        Ok(Arc::new(Head::attach(&d, session)?))
    }
}

/// Is this row one of the harness's own agents - a shadow, a reviewer, the notes keeper?
fn daemon_helper(row: &letibot_tokencore::store::StoredSession) -> bool {
    letibot_sessionlog::origin::is_daemon_helper(&letibot_sessionlog::GroupRow {
        id: &row.id,
        parent: row.parent_session_id.as_deref(),
        origin: row
            .origin
            .as_deref()
            .and_then(letibot_sessionlog::SessionOrigin::parse)
            .unwrap_or_default(),
        role: row.role.as_deref(),
        title: row.title.as_deref().unwrap_or(""),
    })
}

/// The parent a session hangs off, from the store's own row: `None` for a root, and an `Err` only
/// when the store could not be read - which is not the same fact as *no parent*.
fn parent_of(bridge: &Bridge, session: &str) -> Result<Option<String>, String> {
    let at = crate::holds::store_of(bridge)?;
    if !crate::store::exists(&at) {
        return Ok(None);
    }
    let store = crate::store::open_read(&at, "session", None)?;
    match store.session(session) {
        Ok(Some(row)) => Ok(row.parent_session_id.filter(|p| !p.is_empty())),
        Ok(None) => Ok(None),
        Err(e) => Err(format!(
            "`{session}` could not be read from {}: {e}",
            at.display()
        )),
    }
}

/// Append to one of a summary's list fields, if it still is one: `reclaim`'s answer is built as
/// JSON, and a field it renamed would otherwise take an id silently into nothing.
fn push(into: &mut Value, what: &str) {
    if let Value::Array(rows) = into {
        rows.push(json!(what));
    }
}

/// Is `session` one of this folder's stored sessions? A reopen starts a daemon on the id, and a
/// typo'd id must not start one that opens a new session under it.
fn stored_here(d: &daemon::Daemon, session: &str) -> bool {
    let Ok(store) = crate::store::open_read(&d.store, "session", Some(&d.workspace)) else {
        return false;
    };
    let Ok(Some(row)) = store.session(session) else {
        return false;
    };
    let root = Path::new(&row.workspace_root);
    root == d.workspace || daemon::workspace_of(root).is_ok_and(|w| w == d.workspace)
}

/// Where the session's row says its tools last ran. `None` is no record, or one this build cannot
/// read: the daemon asks the same row at its start, and refuses there with the reason.
fn recorded_placement(d: &daemon::Daemon, session: &str) -> Option<Placement> {
    let store = crate::store::open_read(&d.store, "session", Some(&d.workspace)).ok()?;
    let recorded = store.session_placement(session).ok()??;
    Placement::parse(&recorded).ok()
}

/// Move a head whose connection the daemon closed from the held map to `gone`, so the next call on its session
/// reopens it. Only `me`: a newer head may hold the id. A session `stop` closed is not retired.
/// Answers the head's outbox when it was retired.
fn retire(
    heads: &Mutex<HashMap<String, Arc<Head>>>,
    channels: &Mutex<HashMap<String, Arc<crate::push::Outbox>>>,
    gone: &Mutex<HashMap<String, Gone>>,
    me: &Arc<Head>,
) -> Option<Arc<crate::push::Outbox>> {
    if me.stopped_by_bridge() {
        return None;
    }
    let mut g = heads.lock().unwrap_or_else(|e| e.into_inner());
    if !g.get(&me.session).is_some_and(|held| Arc::ptr_eq(held, me)) {
        return None;
    }
    g.remove(&me.session);
    drop(g);
    let outbox = channels
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&me.session);
    gone.lock().unwrap_or_else(|e| e.into_inner()).insert(
        me.session.clone(),
        Gone {
            said: last_state(me),
            outbox: outbox.clone(),
            worktree: me.worktree.clone(),
            placement: me.placement.clone(),
            watch_only: me.watch_only,
        },
    );
    outbox
}

/// The daemon of `worktree` and the session id it names, starting that daemon on `session` when
/// it is down and the store has the session for this folder. `placement` is the one a session
/// this bridge held last ran under; `None` is the one its row records. One daemon per folder is
/// harnessd's own folder claim, so a start that races another one is refused there and not here.
pub(crate) fn daemon_for_session(
    worktree: &str,
    session: &str,
    placement: Option<&Placement>,
) -> Result<(daemon::Daemon, String), String> {
    crate::exe_stamp::refuse_if_replaced()?;
    // The daemon first, because the name `gatekeeper` resolves against ITS workspace key:
    // the review queue's session id is per folder, so a name resolved to a constant would
    // join whichever daemon spelled it rather than the one this call is about.
    let mut d = daemon::resolve(Path::new(worktree))?;
    let session = session_name(session, &d.key)?;
    // The right daemon, and the right BUILD of it: one up on an older build than this bridge runs,
    // and holding no live session of its own, is stopped so the reopen below happens on the
    // installed one. `daemon::retire_for_build_once` says why it joins instead, and is asked once
    // per install rather than once per verb, because this function runs on every one.
    let mut up = daemon::is_up(&d.socket);
    if up {
        up = !daemon::retire_for_build_once(&d);
    }
    if !up {
        if !stored_here(&d, &session) {
            return Err(format!(
                "no daemon is up for {}: nothing is accepting on {}, and the store has no \
                 session `{session}` of this folder to reopen. `leticode_start` opens a new one",
                d.workspace.display(),
                d.socket.display()
            ));
        }
        let at = placement
            .cloned()
            .or_else(|| recorded_placement(&d, &session))
            .unwrap_or(Placement::Host);
        d = daemon::ensure_with(Path::new(worktree), None, DEFAULT_MODE, &at, Some(&session))?;
    }
    Ok((d, session))
}

/// A head's last known state, in the sentence a call naming its ended session is answered with.
fn last_state(h: &Head) -> String {
    let s = h.snapshot();
    let why = s
        .boot_failed
        .clone()
        .or(s.closed.clone())
        .unwrap_or_default();
    format!(
        "its daemon ended it ({why}); it was `{}` and last said: {}",
        s.word(),
        first_line(s.last_message())
    )
}

/// The session an attach names. `gatekeeper` resolves through the workspace key, because the
/// review queue is one session per daemon (`s-gatekeeper-<workspace key>`) and every daemon on
/// the box shares one store, so two appending to one transcript is silent corruption.
fn session_name(raw: &str, key: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(
            "`session` is empty: an attach has to name the session it joins — an id, or \
                    `gatekeeper` for the review queue's"
                .into(),
        );
    }
    Ok(match raw {
        "gatekeeper" => letibot_sessionlog::gatekeeper_session_for_key(key),
        other => other.to_string(),
    })
}

/// The one fact about this box's firecode taps a start needs BEFORE it commits to a boot: the
/// sentence naming the shortage when every tap is held, `None` when one is free or the box
/// cannot be read - no facts never refuse, and a wrong refusal stops work.
///
/// Only a VM on THIS box is asked. On `host:NAME:vm` the taps belong to that machine, and
/// reading this box's would be a guess about another's.
fn no_free_tap() -> Option<String> {
    let c = letibot_tools::firecode::taps::here()?;
    if !c.full() {
        return None;
    }
    let mut said = format!("no free firecode tap: {}", c.busy_line());
    let holders = c.holders();
    if !holders.is_empty() {
        said.push_str(&format!("; held by {}", holders.join("; ")));
    }
    Some(said)
}

/// The first line of a message, for a listing row - a status line is one line, and a
/// report of forty lines in a table is a table nobody reads.
fn first_line(text: &str) -> String {
    text.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default()
        .trim()
        .chars()
        .take(160)
        .collect()
}

/// The checks a start makes before anything exists, so nothing is left open or runs at a point
/// nobody asked for: an unknown point, an account that cannot serve, a model name this box
/// cannot answer to. The model comes back resolved.
fn check_start(mode: &str, model: Option<&str>) -> Result<Option<String>, String> {
    letibot_tools::mode::Mode::parse(mode)
        .map_err(|why| format!("nothing was started and no brief was sent: {why}"))?;
    // Claude Code is an engine, not a door: the word goes to the session's `/models` as it is,
    // because the provider resolver reads `claude` as the metered API.
    if let Some(choice) =
        model.and_then(|m| letibot_harnessd::claude_engine::Choice::parse(m.trim()))
    {
        return Ok(Some(choice.name()));
    }
    // Codex is an engine too: the word goes to the session's `/models` as it is.
    if let Some(choice) =
        model.and_then(|m| letibot_harnessd::codex_engine::Choice::parse(m.trim()))
    {
        return Ok(Some(choice.name()));
    }
    if let Some(model) = model
        && let Some(said) = Bridge::account_refusal(model)
    {
        return Err(format!("nothing was started: {said}"));
    }
    Ok(match model.filter(|m| !m.trim().is_empty()) {
        Some(want) => Some(
            letibot_harnessd::slash::resolved_model_name(want, None)
                .map_err(|why| format!("nothing was started and no brief was sent: {why}"))?,
        ),
        None => None,
    })
}

/// The placement a start runs at, and the daemon already holding the folder with its tools
/// elsewhere: refused here, before anything is spawned, in the daemon module's own sentence.
fn place_start(
    worktree: &Path,
    model: Option<&str>,
    host: Option<&str>,
    vm: Option<bool>,
) -> Result<(Placement, Option<(String, String)>), String> {
    let (placement, fell_back) = match claude_placement(model, host, vm)? {
        Some(here) => (here, None),
        None => seat_placement(
            &worktree.display().to_string(),
            host,
            vm,
            &Hosts::load(),
            &letibot_harnessd::seat_default::Doctor,
        )?,
    };
    // A VM somebody PINNED is refused here rather than booted: with every tap held the boot
    // queues for minutes and dies in `firecode up`, which leaves the caller with a crash log
    // instead of a choice. The ask is not moved in silence either - the offer is this box, by
    // name, and the shortage says who is holding the taps.
    if placement == Placement::Firecode
        && let Some(shortage) = no_free_tap()
    {
        return Err(format!(
            "nothing was started: {shortage}. Nothing was booted and nothing was queued: wait \
             for one of those VMs to come down, or run it on this box with `vm: false`",
        ));
    }
    if let Ok(d) = daemon::resolve(worktree)
        && daemon::is_up(&d.socket)
        && d.placement.as_ref() != Some(&placement)
    {
        return Err(daemon::placed_elsewhere(&d, &placement));
    }
    Ok((placement, fell_back))
}

/// An engine start's placement: this box, since Claude Code and Codex run their own tools where
/// their daemon runs. A VM or another host is refused rather than silently ignored, and the seat
/// default (a VM for a package) is not consulted. `None` for any other model.
fn claude_placement(
    model: Option<&str>,
    host: Option<&str>,
    vm: Option<bool>,
) -> Result<Option<Placement>, String> {
    let named = model.map(str::trim).and_then(|m| {
        letibot_harnessd::claude_engine::Choice::parse(m)
            .map(|c| (c.name(), "Claude Code"))
            .or_else(|| {
                letibot_harnessd::codex_engine::Choice::parse(m).map(|c| (c.name(), "Codex"))
            })
    });
    let Some((name, engine)) = named else {
        return Ok(None);
    };
    let elsewhere = host.map(str::trim).filter(|h| !h.is_empty());
    if vm == Some(true) || elsewhere.is_some() {
        return Err(format!(
            "nothing was started: `{name}` runs {engine}, which runs its own tools on this box, so \
             it cannot be placed {}. Leave `host` and `vm` out.",
            match elsewhere {
                Some(h) => format!("on `{h}`"),
                None => "in a VM".to_string(),
            }
        ));
    }
    Ok(Some(Placement::Host))
}

/// The `leticode.toml` sections this build skipped, then the levels that kept a last good copy:
/// facts about every session the daemon opens that no other line of an answer carries.
fn config_notes(worktree: &Path) -> (Vec<String>, Vec<String>) {
    let loaded_user = letibot_harnessd::leticode_config::load_user_keeping_last_good();
    let mut fallbacks = loaded_user.warnings;
    if let Some(path) = letibot_harnessd::leticode_config::LeticodeConfig::discover(worktree) {
        fallbacks.extend(
            letibot_harnessd::leticode_config::LeticodeConfig::load_keeping_last_good(
                &path,
                letibot_harnessd::leticode_config::Level::Project,
            )
            .warnings,
        );
    }
    (loaded_user.config.skipped_sections, fallbacks)
}

/// Whose session a start opens - the one thing `leticode_start` and head-api answer differently.
pub(crate) enum For<'a> {
    /// `leticode_start`: the bridge's caller's child, filed under the bridge's seat and held by
    /// the bridge for the caller.
    Bridge(&'a Bridge),
    /// head-api: the operator's own session, a root opened under `librechat:<label>` and held by
    /// nobody, because it must outlive the request that opened it.
    /// `max_turns` is the chat's own Claude Code turn cap.
    Chat {
        identity: &'a str,
        max_turns: Option<u32>,
    },
}

impl For<'_> {
    /// The identity the opening head attaches under, which the daemon files as the new session's
    /// ORIGIN: the bridge's own makes a package, any other the operator's own.
    fn identity(&self) -> &str {
        match self {
            For::Bridge(_) => crate::daemon::IDENTITY,
            For::Chat { identity, .. } => identity,
        }
    }

    /// Who the store says started the session, and the seat a mode ask rides.
    fn starter(&self) -> String {
        match self {
            For::Bridge(b) => b.seat_id(),
            For::Chat { identity, .. } => identity.to_string(),
        }
    }

    /// The session that asked for this one, when one did.
    fn parent(&self, d: &daemon::Daemon) -> Option<String> {
        match self {
            For::Bridge(b) if !d.started => b.caller(),
            _ => None,
        }
    }

    /// The session exists: a bridge takes its lease and records its starter off the caller's
    /// thread; head-api holds nothing and records its starter once the row is there.
    fn opened(&self, h: &Arc<Head>) {
        if let For::Bridge(b) = self {
            b.leased
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(h.session.clone());
            b.record_starter(&h.session);
            // The brief that opened it is item ONE, and this is the moment its window starts. A
            // head-api session is the operator's own, not a package anyone manages, so it is not
            // written down here.
            b.packages.opened(&h.session, Some(h.worktree.clone()));
        }
    }

    /// The start is done with the head: a bridge keeps holding it for its caller, and a chat's
    /// lets go as a completion does, because the session must outlive the request.
    fn done(&self, h: &Arc<Head>) {
        match self {
            For::Bridge(b) => {
                b.hold(h);
            }
            For::Chat { .. } => h.let_go_within(Duration::from_secs(5)),
        }
    }
}

/// Write `who` as the session's starter on its own row, waiting for the row the daemon's worker
/// writes - up to `patience`, in [`STARTER_STEP`]s. The bridge runs this off the caller's thread
/// ([`Bridge::record_starter`]); head-api waits for the row anyway and runs it in line.
pub(crate) fn record_starter_in(
    store: &letibot_tokencore::store::Store,
    session: &str,
    who: &str,
    patience: Duration,
) -> Result<(), String> {
    use letibot_tokencore::store::StoreError;
    let deadline = Instant::now() + patience;
    loop {
        match store.set_session_starter(session, who) {
            Ok(()) => return Ok(()),
            Err(StoreError::NotFound(_)) if Instant::now() < deadline => {
                std::thread::sleep(STARTER_STEP);
            }
            Err(why) => return Err(why.to_string()),
        }
    }
}

/// The live session holding this worktree, off the daemon's own list: a session it holds live whose
/// opener was a program rather than a person's terminal - what [`letibot_sessionlog::SessionOrigin`]
/// spells PACKAGE. A daemon that answers nothing is read as holding nothing, the way every other
/// scan of this socket reads it: a start is not held up by a socket that will not say.
fn live_package_holder(d: &daemon::Daemon) -> Option<letibot_sessionlog::registry::SessionBrief> {
    if !daemon::is_up(&d.socket) {
        return None;
    }
    crate::fleet::briefs(&d.socket, "", crate::fleet::ATTACH_TIMEOUT)
        .unwrap_or_default()
        .into_iter()
        .find(|b| b.live && b.origin == letibot_sessionlog::SessionOrigin::Package)
}

/// How far above a worktree its owner root may sit. The box writes a package's tree at
/// `<gc>/<box>/<owner>/wt/<name>`, two levels under the root that carries the stamp; the few extra
/// steps are for a `[gc] root` with a tree of its own under it, and the bound is so that a start in
/// an ordinary checkout does not walk to `/` looking for a stamp on every call.
const OWNER_ROOT_WALK: usize = 5;

/// The package whose tree `worktree` is, as the box's own record says it: the nearest directory from
/// the folder upward that carries an `owner.json` of kind `package` - the stamp a package's owner
/// root is written with ([`letibot_tools::lifecycle::Stamp`]). `None` for a folder nobody owns: an
/// ordinary checkout, a scratch tree, a test's temp dir. This is the fact the one-writer rule needs,
/// and it is NOT the session's origin: [`letibot_sessionlog::SessionOrigin::Package`] means "a
/// program opened this session", which is every session the bridge starts, in every folder.
fn package_owner_of(worktree: &Path) -> Option<letibot_tools::lifecycle::Stamp> {
    use letibot_tokencore::store::OwnerKind;
    let mut dir = Some(worktree);
    for _ in 0..OWNER_ROOT_WALK {
        let Some(at) = dir else { break };
        if let Ok(text) = std::fs::read_to_string(at.join(letibot_tools::lifecycle::OWNER_JSON))
            && let Ok(stamp) = serde_json::from_str::<letibot_tools::lifecycle::Stamp>(&text)
            && stamp.kind == OwnerKind::Package.word()
        {
            return Some(stamp);
        }
        dir = at.parent();
    }
    None
}

/// Make `worktree` free for one new session, before anything is placed or started there. The rule
/// is about a PACKAGE's tree: a package is one branch cut for one session, and a second live session
/// in it writes that branch from two places. A folder that is nobody's package answers `Ok(None)` at
/// once - several live sessions in one daemon and one checkout is a shape the harness sanctions.
///
/// `own_id` is the id this start is minting, when it mints one: the id equals the tree's owner for a
/// start that IS the package, and that start is the tree's own, so it is never refused. `Ok(None)`:
/// nothing live held it. `Ok(Some(id))`: the caller asked to take the worktree over and the session
/// named was stopped, so the branch has one writer again. `Err`: a live package session holds it and
/// this start was not given `takeover`, so the refusal names the holder and what would have the
/// worktree anyway.
fn clear_worktree(
    worktree: &Path,
    own_id: Option<&str>,
    takeover: bool,
) -> Result<Option<String>, String> {
    let Some(owner) = package_owner_of(worktree) else {
        return Ok(None);
    };
    if own_id.is_some_and(|id| id == owner.owner) {
        return Ok(None);
    }
    let d = daemon::resolve(worktree)?;
    let Some(holder) = live_package_holder(&d) else {
        return Ok(None);
    };
    let title = if holder.title.is_empty() {
        String::new()
    } else {
        format!(" \"{}\"", holder.title)
    };
    let who = format!("`{}{title}`", holder.session_id);
    if !takeover {
        return Err(crate::known_issue::append(
            "worktree_held",
            format!(
                "{REJECT_WORKTREE_HELD}: {who} is live in {}. A package's worktree is that session's \
                 own, so a second live session here would write the same branch from two places. Stop \
                 it (`leticode_stop` on `{}`), or start again with `takeover: true` to stop it and \
                 take the worktree.",
                worktree.display(),
                holder.session_id,
            ),
        ));
    }
    let not_stopped = |why: String| {
        format!(
            "{who} is live in {} and stopping it did not finish: {why}. Nothing was started.",
            worktree.display()
        )
    };
    let h = Head::attach_named(&d, &holder.session_id, daemon::IDENTITY)
        .map_err(|why| not_stopped(format!("the head to stop it could not attach: {why}")))?;
    h.stop()
        .map_err(|why| not_stopped(format!("its close was refused: {why}")))?;
    let deadline = Instant::now() + TAKEOVER_PATIENCE;
    while live_package_holder(&d).is_some() {
        if Instant::now() >= deadline {
            return Err(not_stopped(format!(
                "the daemon still says it is live {}s after acking the close",
                TAKEOVER_PATIENCE.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(Some(holder.session_id))
}

/// A package's own worktree, row first: the owner row and root, then branch `pk/<sid8>/<name>`
/// and the tree, stamped with both. The id is minted here because all three are named by it and
/// exist before the session does. `store_at` is the store the owner row goes in; `standing` is
/// written on that row, which is the one place the reaper and every later daemon read it from.
fn package_worktree(
    store_at: &Path,
    source: &str,
    name: &str,
    base: Option<&str>,
    standing: bool,
) -> Result<Prepared, String> {
    use letibot_tokencore::store::{ChangeState, OwnerKind, PackageChange, PackageRow};
    let dir = letibot_tools::lifecycle::package_dir(name)?;
    let repo = letibot_tools::git::repo_of_worktree(Path::new(source)).ok_or_else(|| {
        format!(
            "`package` makes a worktree of the repository `worktree` names, and {source} is \
             not in one"
        )
    })?;
    // The cut is the repository's queue target (default), the folder's HEAD, or a named ref.
    // Resolved before the owner row: a base that cannot be read leaves nothing behind.
    let cut = letibot_harnessd::mergequeue::base::resolve(&repo, Path::new(source), base)?;
    let store = crate::store::open(store_at, "owner", Some(&repo))
        .map_err(|e| format!("a package is recorded before it exists, and {e}"))?;
    let places = letibot_tools::lifecycle::Places::here();
    let id = letibot_sessionlog::registry::new_id();
    let now = letibot_tools::lifecycle::now_ms();
    let mut row = letibot_tools::lifecycle::owner_for_open(
        &store,
        &id,
        OwnerKind::Package,
        Some(repo.display().to_string()),
        now,
    )
    .map_err(|e| format!("no owner row for {id}: {e}"))?;
    // Said once, here, by whoever asked for the package. The row outlives every daemon that serves
    // it, and `owner_for_open` carries the flag across a reopen, so no later open can lose it.
    row.standing = standing;
    // THE ROW FIRST: a row with no resource is harmless, a resource with no row is the leak
    // this whole lifecycle exists to stop.
    letibot_tools::lifecycle::register(&store, &places, &row)
        .map_err(|e| format!("no root for {id}: {e}"))?;
    // The package's record too, for the same reason: it says which branch is about to be cut.
    let repo_at = repo.display().to_string();
    let record = PackageRow {
        id: id.clone(),
        name: dir.clone(),
        milestone: None,
        created_ms: now,
        updated_ms: now,
        changes: vec![PackageChange {
            project: crate::head_api::projects::name_of_repo(&repo_at),
            repo: repo_at.clone(),
            branch: letibot_tools::lifecycle::branch_name(&id, &dir),
            base_sha: cut.sha.clone(),
            state: ChangeState::Briefed,
            created_ms: now,
            updated_ms: now,
        }],
    };
    let made = store
        .put_package(&record)
        .map_err(|e| format!("no package record for {id}: {e}"))
        .and_then(|()| {
            letibot_tools::lifecycle::make_worktree_from(
                &places, &id, &repo, name, &cut.sha, &cut.from,
            )
        });
    let made = match made {
        Ok(made) => made,
        Err(why) => {
            store
                .set_package_change_state(&id, &repo_at, ChangeState::Closed, now)
                .ok();
            store
                .set_owner_state(
                    &id,
                    letibot_tokencore::store::OwnerState::Closed,
                    &format!("the worktree could not be made: {why}"),
                    now,
                )
                .ok();
            return Err(why);
        }
    };
    Ok(Prepared {
        id,
        name: dir,
        path: made.path,
        branch: made.branch,
        base_sha: cut.sha,
        base_from: cut.from,
    })
}

/// A session started for a chat through head-api's `POST /v1/sessions`: `leticode_start`'s own
/// chain with [`For::Chat`] - the session the operator's own (so a daemon this start opens is given
/// no parent seat), and the first prompt optional. `package` is a package's name and the store its
/// owner row goes in: the session then opens in a worktree cut from `worktree`'s repository.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_from_chat(
    worktree: &str,
    model: Option<&str>,
    mode: &str,
    host: Option<&str>,
    vm: Option<bool>,
    prompt: Option<&str>,
    max_turns: Option<u32>,
    identity: &str,
    package: Option<(&str, &Path)>,
    takeover: bool,
) -> Result<Value, String> {
    crate::exe_stamp::refuse_if_replaced()?;
    let model = check_start(mode, model)?;
    let prepared = match package {
        Some((name, store)) => Some(package_worktree(store, worktree, name, None, false)?),
        None => None,
    };
    let worktree = match &prepared {
        Some(p) => p.path.display().to_string(),
        None => worktree.to_string(),
    };
    let worktree = worktree.as_str();
    // The same one-writer rule as `leticode_start`: a package session live here is stopped first
    // only when the body asked, and the refusal names it.
    clear_worktree(
        Path::new(worktree),
        prepared.as_ref().map(|p| p.id.as_str()),
        takeover,
    )?;
    let (placement, fell_back) = place_start(Path::new(worktree), model.as_deref(), host, vm)?;
    let d = daemon::ensure_as(
        Path::new(worktree),
        model.as_deref(),
        mode,
        &placement,
        prepared.as_ref().map(|p| p.id.as_str()),
        None,
    )?;
    let (skipped, config_fallbacks) = config_notes(Path::new(worktree));
    // Past here a failure is the daemon's doing when it has ended in the meantime.
    Bridge::start_on(
        &For::Chat {
            identity,
            max_turns,
        },
        &d,
        prepared.as_ref(),
        worktree,
        "",
        prompt,
        model.as_deref(),
        mode,
        &placement,
        fell_back,
        &skipped,
        &config_fallbacks,
    )
    .map_err(|why| daemon::saying_how_it_ended(&d.socket, why))
}

/// The `host` argument, as a placement, checked before anything is started. A name is checked
/// against the operator's `hosts.toml` here, with the same refusal.
///
/// The answer is `None` when NOBODY asked, which is not the same fact as `Placement::Host`: a
/// start that named nothing is the one `[seat] default` answers. `vm` carries the same
/// distinction - `Some(false)` is a caller who asked for this box.
fn placement_arg(
    host: Option<&str>,
    vm: Option<bool>,
    hosts: &Hosts,
) -> Result<Option<Placement>, String> {
    let Some(name) = host.map(str::trim).filter(|n| !n.is_empty()) else {
        // `vm` with no host is a VM on this box, which is the same placement `--vm` asks
        // for and needs no name from the operator's file.
        return Ok(vm.map(|want| {
            if want {
                Placement::Firecode
            } else {
                Placement::Host
            }
        }));
    };
    if hosts.get(name).is_none() {
        return Err(format!(
            "{} A `host` on `leticode_start` is the same check as `where: host:{name}`, and \
             nothing was started. Call the `hosts` tool (or read that file) for the machines \
             this box has, or leave `host` out to run the session's tools on this box.",
            hosts.refusal(name)
        ));
    }
    // A host was named, so this is a placement whatever `vm` says: `host` alone is that machine
    // and `host` with `vm: true` is a guest on it. `None` there means the plain machine.
    Ok(Some(if vm == Some(true) {
        Placement::RemoteVm(name.to_string())
    } else {
        Placement::Remote(name.to_string())
    }))
}

/// Where a session this bridge starts runs its tools: the caller's ask when there is one, else
/// `[seat] default` for a seat with no head - which a package is, and a Claude Code session is,
/// since no letibot head is attached to it and no card could be answered.
fn seat_placement(
    worktree: &str,
    host: Option<&str>,
    vm: Option<bool>,
    hosts: &Hosts,
    ready: &dyn letibot_harnessd::seat_default::Ready,
) -> Result<(Placement, Option<(String, String)>), String> {
    use letibot_harnessd::seat_default;
    let asked = placement_arg(host, vm, hosts)?;
    let (default, unreadable) = seat_default::default_for(Path::new(worktree), true);
    // A daemon already holding this folder decides, when the caller did not: joining it is the
    // only way to run here at all, and refusing would make the default a way to stop work.
    let up = match asked {
        Some(_) => None,
        None => crate::daemon::placement_here(Path::new(worktree)),
    };
    // The file asked for a VM and nobody said otherwise: a box whose taps are every one held is
    // the same kind of fact as a box with no firecode at all, so it gets the same fallback - the
    // session runs here with one sentence. Asked only when no daemon has already booted the VM
    // this session would join, which needs no tap of its own.
    let no_tap = match (&asked, &up, default) {
        (None, None, seat_default::SeatDefault::Vm) => no_free_tap(),
        _ => None,
    };
    Ok(seat_placement_with(
        asked,
        default,
        unreadable,
        up,
        ready,
        no_tap.as_deref(),
    ))
}

/// The decision itself, with every input in hand: [`seat_placement`] reads the config and the
/// daemon's record, and this is what both of them were read for.
fn seat_placement_with(
    asked: Option<Placement>,
    default: letibot_harnessd::seat_default::SeatDefault,
    unreadable: Option<String>,
    up: Option<Placement>,
    ready: &dyn letibot_harnessd::seat_default::Ready,
    no_tap: Option<&str>,
) -> (Placement, Option<(String, String)>) {
    use letibot_harnessd::seat_default::{self, Seat};
    let decided = seat_default::decide(asked.clone(), Seat::Headless, default, ready);
    // One warning, not three: the first fact that decided the placement, in the order a reader
    // can act on. A file that would not parse is only worth saying when nothing else is.
    let mut said = decided.warning;
    if said.is_none() {
        said = unreadable.map(|why| (seat_default::FELL_BACK.to_string(), why));
    }
    let mut placement = decided.placement;
    if asked.is_none()
        && let Some(up) = &up
        && *up != placement
    {
        said = Some((
            seat_default::FELL_BACK.to_string(),
            format!(
                "a daemon already holds this folder and its tools run on {}, so this session's \
                 run there too. `vm: true` on the start is how you ask for the other, and it \
                 needs that daemon stopped first",
                match up.host() {
                    Some(h) => format!("`{h}`"),
                    None => "this box".to_string(),
                },
            ),
        ));
        placement = up.clone();
    }
    // The last fact of this box: every tap held means no VM for this start either. Not a
    // refusal - the same fallback as a machine with no firecode, and the one line names which
    // fact made it so. An ASK is still not moved: `vm: true` keeps its refusal in `place_start`.
    if asked.is_none()
        && up.is_none()
        && placement == Placement::Firecode
        && let Some(shortage) = no_tap
    {
        return (
            Placement::Host,
            Some((
                seat_default::FELL_BACK.to_string(),
                format!(
                    "{shortage}. The session's tools run on this box instead; a VM is worth \
                     asking for again once a tap frees"
                ),
            )),
        );
    }
    (placement, said)
}

/// Whether this session's tools run in a VM. Two facts ride on it: the guest IS a boundary, so
/// `allow-all` inside one needs no person, and a worker that is booting one cannot answer a verb
/// about its own mode or model - so both are queued rather than waited for.
fn in_a_vm(h: &Head) -> bool {
    matches!(
        h.placement,
        Some(Placement::Firecode) | Some(Placement::RemoteVm(_))
    )
}

/// Where a held session's tools run, as an answer's field. `host` for this box and
/// `host:NAME` for a machine - the spellings [`Placement::parse`] reads back. `null` when the
/// daemon recorded nothing this build can read: *not known*, not *here*.
fn placement_json(placement: Option<&Placement>) -> Value {
    match placement {
        Some(p) => json!(p.as_str()),
        None => Value::Null,
    }
}

/// A start that asked for a VM is refused when the daemon's own record says its tools run
/// anywhere else.
fn placed_as_asked(asked: &Placement, recorded: Option<&Placement>) -> Result<(), String> {
    if asked.is_vm() && !recorded.is_some_and(Placement::is_vm) {
        return Err(format!(
            "a VM was asked for (`{}`) and the daemon records `{}`, so its tools would not run \
             in a VM",
            asked.as_str(),
            recorded
                .map(Placement::as_str)
                .unwrap_or_else(|| "nothing".into())
        ));
    }
    Ok(())
}

/// The same fact as a sentence, for the answer a model reads: where the work happens, and what
/// stayed on this box.
fn tools_run(placement: Option<&Placement>) -> String {
    match placement {
        Some(Placement::Firecode) => "inside a firecode VM on this box: this session's bash, \
             read, write, edit and jobs run in the guest, on a copy of the tree, while its model, \
             the store and the gate stay outside it. What it commits comes back when the VM stops"
            .to_string(),
        Some(Placement::RemoteVm(host)) => format!(
            "inside a firecode VM on `{host}`: this session's bash, read, write, edit and jobs \
             run in the guest while its model, the store and the gate stay here. What it commits \
             comes back as the branch `remote/{host}/<short id>` when the VM stops"
        ),
        _ => match placement.and_then(Placement::host) {
            Some(host) => format!(
                "on `{host}`: this session's bash, read, write, edit and jobs run there, in a \
                 checkout of `worktree` on that machine — `worktree` is where the branch was cut and \
                 where it comes home, not a path its tools can read; the session is told the \
                 checkout's own path. Its model, the store and the gate stay here. What it commits \
                 comes back as the branch `remote/{host}/<short id>` when the session ends"
            ),
            None => "on this box".to_string(),
        },
    }
}

/// The ten tools, exactly as the design's table names them. The schemas are JSON Schema
/// objects because MCP requires `inputSchema` to be one, and `required` is stated rather than
/// inferred: a client that omits a field should be told which, not have it defaulted.
pub fn list() -> Value {
    let mut tools = vec![
        tool(
            "leticode_start",
            "Start a leticode session on a worktree, send the brief as its first prompt and hold \
             it: answers the session id every other tool takes.",
            json!({
                "type": "object",
                "properties": {
                    "worktree": { "type": "string", "description": "Absolute path to the checkout the work happens in." },
                    "brief": { "type": "string", "description": "The task, in full: what to build, the hard rules, and what to report." },
                    "model": { "type": "string", "description": "What answers this session's turns: a provider name (`deepseek`, `glm`, `grok`), `provider/model`, a local model alias, or `claude[/model]` for Claude Code (`claude -p`, auto mode, tools on this box, never a VM). Omitted: the daemon's choice." },
                    "mode": { "type": "string", "description": "The approval point. Default `writes-allowed`." },
                    "host": { "type": "string", "description": "A machine from `hosts.toml` (or the `hosts` tool), where this session's tools run. Omitted: on this box." },
                    "package": { "type": "string", "description": "A name: make this a package, a worktree of that repository on its own branch, cut from the repository's queue target (default), the HEAD of `worktree` (`base: head`), or `base`'s ref. Omitted: run in `worktree` as it is." },
                    "base": { "type": "string", "description": "For `package`: where the branch is cut from - `target` (default, the repository's queue target: `origin/<target>` after a fetch, else the local branch), `head` (the HEAD of `worktree`), or a ref." },
                    "standing": { "type": "boolean", "description": "For `package`: this one is meant to keep running - a monitor, a watcher. Its owner row is exempt from the 24 h hard bound and from the wall-clock bound on its daemon, so nothing closes it for age; it is still closed when it goes idle for half an hour with no head on it, and `leticode_stop` and a person's hold work on it as on any package. A day's work is a package, not a standing one: this is for the watch that has no end. Written once, at the start, and kept across every reopen." },
                    "vm": { "type": "boolean", "description": "Run this session's tools inside a firecode VM. Omitted: `[seat] default`, which is a VM for a session with no head; `false` runs them on this box (or on `host`), and a machine that cannot start a VM falls back to this box with a warning saying why." },
                    "needs": { "type": "object", "description": "What the work needs, instead of `model` and `host`: the box's placement service picks the door and the machine. Keys: `window` (tokens, `512k`), `vision`, `builds` (`none`|`rust`), `jobs`, `staging` (a service to bring up), `host` {`only`, `avoid`, `class`}, `priority` (`interactive`|`batch`), `by` (ISO-8601 UTC). With `model`, `host` or `vm` the pin wins. When nothing fits now the start is queued: the answer has `hold`, and a board row waits on it." },
                    "hold": { "type": "string", "description": "A placement hold (`p-…`) a queued `needs` start answered: start it now that it is placed." },
                    "takeover": { "type": "boolean", "description": "Take `worktree` from the package session live in it: that session is stopped first, so the branch has one writer and not two. Omitted: the start is refused and the refusal names the session that holds the worktree. A worktree nothing live holds starts the same either way." }
                },
                "required": ["worktree", "brief"]
            }),
        ),
        tool(
            "leticode_attach",
            "Hold a session that is already running, without a brief: a watching head unless \
             `watch_only` is false.",
            json!({
                "type": "object",
                "properties": {
                    "worktree": { "type": "string", "description": "Absolute path to a folder of the checkout whose daemon holds the session — the daemon is found by the workspace's hash, so a worktree of the same repository is the same daemon." },
                    "session": { "type": "string", "description": "The session id, or the name `gatekeeper` for THIS folder's review queue — one session per daemon now, so the name resolves through the folder it attaches to (`s-gatekeeper-<workspace key>`)." },
                    "watch_only": { "type": "boolean", "description": "Default true: watch and never act — no prompt, no answer, no interrupt. False drives the session as `leticode_start` would, and takes over answering its asks." }
                },
                "required": ["worktree", "session"]
            }),
        ),
        tool(
            "leticode_send",
            "Send a line into a session as this seat's: steer the running turn, or `queue` it for \
             a turn of its own after that one. A line starting with a slash runs as a command, \
             never as a prompt.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The id `leticode_start` answered, or the session's name (the `/rename` title or its slug) in this folder. Another folder's session by id." },
                    "text": { "type": "string", "description": "What to say to the session. A line starting with `/models` is RUN as the daemon's verb and its answer comes back; another verb the daemon knows (`/gate`, `/queue`, `/note`) is refused, being a person's own command at a head. A line that only starts with a path (`/home/dead/x is broken`) is an ordinary prompt." },
                    "queue": { "type": "boolean", "description": "Omitted, the line steers: a running turn takes it at its next step boundary. True, it waits for that turn to end and opens a turn of its own. Nothing changes when no turn is running." },
                    "item": { "type": "boolean", "description": "True: this line hands the package a NEW PIECE OF WORK of its own. Omitted or false, it is a word about the work the package already carries - an answer to its ask, \"rebase onto main\", \"the check is green\", \"fix fmt\" - and it is neither counted nor refused for the package's age. A package carries three items and two hours from its first (the brief that opened it is item one); a declared item past either bound is refused with the reason and the way out." },
                    "because": { "type": "integer", "description": "The seq of the operator's message this acts on: needed for a session of another project that this bridge does not hold. A `schedule:` name is NOT accepted here - only the process a schedule started may stand on one." }
                },
                "required": ["session", "text"]
            }),
        ),
        tool(
            "leticode_todo",
            "Write rows on the board of a session this bridge drives, under this seat's handle.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The id `leticode_start` answered, or the session's name in this folder." },
                    "rows": {
                        "type": "array",
                        "description": "This seat's rows, in the order they should stand.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "postponed", "cancelled"] }
                            },
                            "required": ["content", "status"]
                        }
                    }
                },
                "required": ["session", "rows"]
            }),
        ),
        tool(
            "leticode_status",
            "What the session is doing: state, last message, todos, pending asks, provider \
             trouble, placement and cost.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id, or its name (the `/rename` title or its slug) in this folder." }
                },
                "required": ["session"]
            }),
        ),
        tool(
            "leticode_events",
            "The session's progress since a cursor, one line per call, job, turn, ask, child, \
             warning or failure.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id, or its name (the `/rename` title or its slug) in this folder." },
                    "since": { "type": "integer", "minimum": 0, "description": "The `next` cursor of the last answer. Omitted: everything the ring still holds." },
                    "limit": { "type": "integer", "minimum": 1, "description": "How many entries to answer with. Default 50; the ring holds 500." }
                },
                "required": ["session"]
            }),
        ),
        tool(
            "leticode_asks",
            "The asks this session is still owed an answer for, with the options each offers.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id, or its name (the `/rename` title or its slug) in this folder." }
                },
                "required": ["session"]
            }),
        ),
        tool(
            "leticode_answer",
            "Answer an open ask: a permission's option id, or a question's choice, \
             `free:<words>` or `abstain`. An ask past its deadline answers `expired`.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id, or its name (the `/rename` title or its slug) in this folder." },
                    "ask": { "type": "string", "description": "The ask id from `leticode_asks` (its `ask` field)." },
                    "option": { "type": "string", "description": "For a permission: one option id it offered (`allow_once`, `allow_session`, `allow_always`, `reject_once`, `reject_always` — the ask says which). For a question: a choice's text or number, `free:<words>`, or `abstain`." },
                    "note": { "type": "string", "description": "What the model is told: for a `deny_and_tell` option, or a qualification of a question's chosen option." }
                },
                "required": ["session", "ask", "option"]
            }),
        ),
        tool(
            "leticode_diff",
            "The worktree's branch against its merge base: its commits and the shape of the \
             change.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id; its worktree is where git runs." },
                    "full": { "type": "boolean", "description": "Include the whole diff. Default false." }
                },
                "required": ["session"]
            }),
        ),
        tool(
            "leticode_transcript",
            "The session's conversation row by row, from a cursor, with full call arguments and \
             results.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id, or its name (the `/rename` title or its slug) in this folder." },
                    "since": { "type": "integer", "minimum": 0, "description": "The `next` cursor of the last answer — how many rows you have already read. Omitted: from the oldest row the daemon still holds (which says `dropped` for the ones it does not)." },
                    "limit": { "type": "integer", "minimum": 1, "description": "How many rows to answer with. Default 100, at most 1000." },
                    "reasoning": { "type": "boolean", "description": "Include the model's own reasoning blocks as rows. Default false: they are the one part of a transcript nothing downstream reads." }
                },
                "required": ["session"]
            }),
        ),
        tool(
            "leticode_mode",
            "Move ONE session's approval point, which `allow-all` makes the operator's to \
             confirm. It writes that session's row only; the project's standing point is `/mode` \
             in a head to record.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id, or its name (the `/rename` title or its slug) in this folder." },
                    "mode": { "type": "string", "description": "The approval point: `writes-allowed`, `read-only`, `allow-all`, … The daemon's own set decides which; a name it does not know is refused by name." }
                },
                "required": ["session", "mode"]
            }),
        ),
        tool(
            "leticode_model",
            "Move a running session to another model without restarting it, at the end of its \
             current turn unless `when` names another moment.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id, or its name (the `/rename` title or its slug) in this folder." },
                    "model": { "type": "string", "description": "What should answer from now on: a provider name (`deepseek`, `glm`, `grok`), `provider/model`, `local` for this box's own server, or `claude[/model]` for Claude Code. A name this box cannot serve is refused by name and nothing changes." },
                    "when": { "type": "string", "enum": ["turn-end", "next-round", "now", "on-compaction"], "description": "The MOMENT the switch stands - the same four words a head's `/models <name> <when>` takes, through the same door. Default `turn-end`: the turn in flight finishes on the model it started on. `next-round` takes it at that turn's next round, `now` cancels the call in flight and asks again on the new model, `on-compaction` waits for the next fold. Asked while no turn runs, every word means the next request. The reply says which moment the session took." }
                },
                "required": ["session", "model"]
            }),
        ),
        tool(
            "leticode_breaker",
            "Lift a session's refusal circuit breaker so its calls are asked again. Only the seat \
             that started it may; another seat is refused, and the refusal names the seat that \
             may.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id, or its name (the `/rename` title or its slug) in this folder. A subagent's breaker is the seat that started its parent's to lift." }
                },
                "required": ["session"]
            }),
        ),
        tool(
            "leticode_stop",
            "Interrupt the turn, close the session here and detach; waits for the settle.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id, or its name (the `/rename` title or its slug) in this folder." }
                },
                "required": ["session"]
            }),
        ),
        tool(
            "leticode_archive",
            "Put a session this bridge holds out of sight and let go of it, deleting nothing.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id, or its name (the `/rename` title or its slug) in this folder." },
                    "reason": { "type": "string", "description": "Why it is being put away, in a short line: it is stored on the row and printed beside the session in an `--archived` listing." }
                },
                "required": ["session"]
            }),
        ),
        tool(
            "leticode_collect",
            "Fetch what a stopped session committed on its host, as the branch \
             `remote/<host>/<short id>`.",
            json!({
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "The session id - the one `leticode_start` answered, or any recorded for a run that is over." },
                    "host": { "type": "string", "description": "The machine it was placed on, as `hosts.toml` names it. Checked here, and an undeclared name is refused with the list." },
                    "folder": { "type": "string", "description": "The repository the branch comes home to. Left out, this process's own working directory is used." },
                    "vm": { "type": "boolean", "description": "The placement ran in a firecode guest, so its commits are in that checkout and not in the mirror (default false)." }
                },
                "required": ["session", "host"]
            }),
        ),
        tool(
            "leticode_list",
            "The sessions this SEAT holds, with state, pending asks, placement and whether each is \
             watched; a reconnect re-derives them from the store first.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "holds",
            "What the owners of this folder hold on disk, read off the kernel and the \
             filesystem: counts per owner unless `full`.",
            json!({
                "type": "object",
                "properties": {
                    "owner": { "type": "string", "description": "One owner: a session id, `s-…`. Omitted: every owner in this folder's store." },
                    "full": { "type": "boolean", "description": "The rows themselves, not only the counts: every holding with its stamp, state, size and verdict. Megabytes for an owner of a build folder." }
                }
            }),
        ),
        tool(
            "gc_plan",
            "What `letibot gc` would reap for this folder, as counts, the biggest rows and what \
             was left out.",
            json!({
                "type": "object",
                "properties": {
                    "owner": { "type": "string", "description": "One owner, `s-…`. Omitted: the whole folder." },
                    "class": { "type": "string", "description": "One class to count and list: `compute`, `work`, `cache` or `record`. Omitted: every class." },
                    "limit": { "type": "integer", "minimum": 1, "description": "How many of the biggest rows to list. Default 20, at most 500." },
                    "offset": { "type": "integer", "minimum": 0, "description": "Skip this many of the biggest rows, so `left_out.ask` names the next page." }
                }
            }),
        ),
    ];
    tools.push(crate::queue_desk::definition());
    tools.push(crate::queue_desk::verb_definition());
    tools.extend(crate::rooms::tool_list());
    tools.extend(todo_list());
    json!({ "tools": tools })
}

/// The seat's board, as three tools: `todo_write` over the session's own schema, and the two the
/// bridge needs beside it, a read and the operator's answer.
fn todo_list() -> Vec<Value> {
    let session_tool = letibot_tools::builtins::todo::TodoWriteTool::new(std::sync::Arc::new(
        letibot_tools::builtins::todo::TodoBoard::new(Vec::new()),
    ));
    let schema = letibot_tools::runtime::Tool::schema(&session_tool);
    vec![
        // The schema is the session runtime's, so a row means the same thing in both. The
        // description is this page's: the guide says how the board behaves.
        tool(
            "todo_write",
            "Write this seat's plan: the whole list every time, in order, a row named again taking \
             its new status.",
            schema.parameters,
        ),
        tool(
            "todos",
            "This seat's todo board as it stands, with each row's waits: the rows that are work by \
             default, `{\"all\": true}` for finished rows too.",
            json!({
                "type": "object",
                "properties": {
                    "all": {"type": "boolean", "description": "Include completed and cancelled rows."}
                }
            }),
        ),
        tool(
            "todo_answer",
            "Record the operator's own words on the row that waits for them.",
            json!({
                "type": "object",
                "properties": {
                    "content": {"type": "string", "description": "The row, quoted exactly."},
                    "question": {"type": "string", "description": "The question it waits on."},
                    "reply": {"type": "string", "description": "What the operator answered, in their words."}
                },
                "required": ["content", "question", "reply"]
            }),
        ),
        tool(
            "seat_job_start",
            "Run a command as a job of this seat's own, under no shell, and answer its handle.",
            json!({
                "type": "object",
                "properties": {
                    "argv": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "The command and its arguments, each already a word: `[\"scripts/correctness_gate.sh\", \"--ratchet\", \"0\"]`. No shell, so a pipe or a `&&` is a word the program gets, not something this runs."
                    },
                    "cwd": {"type": "string", "description": "Where to run it. Omitted: the bridge's own working directory."},
                    "name": {"type": "string", "description": "A short name for the listing, so `seat_jobs` reads as work rather than as handles."}
                },
                "required": ["argv"]
            }),
        ),
        tool(
            "dashboard_start",
            "Keep a live dashboard for a long job, row or session: the box refreshes, stales and \
             freezes it, and answers the artifact id.",
            json!({
                "type": "object",
                "properties": {
                    "work": {
                        "type": "object",
                        "description": "What the page follows and ends with: `{\"seat_job\": \"j12\"}` (this seat's job), `{\"job\": \"j3\", \"session\": \"s-…\"}`, `{\"row\": \"<exact content>\"}` (this seat's board, or add `session`), `{\"session\": \"s-…\"}`, `{\"monitor\": \"name\", \"session\": \"s-…\"}`."
                    },
                    "title": {"type": "string"},
                    "parse": {"description": "How to read a job's log: `rsync-progress2`, `counter`, or `{\"regex\": \"(?<done>\\\\d+)/(?<total>\\\\d+)\"}` with named groups as fields."},
                    "expect_s": {"type": "number", "description": "How often the log should speak; silent past twice this, the page says stale and you are told once."},
                    "tiles": {"type": "array", "description": "Dashboard tiles instead of the defaults, binding `work.<field>`: `{\"type\": \"progress\", \"id\": \"p\", \"label\": \"Done\", \"bind\": {\"value\": \"work.percent\"}}`."},
                    "sources": {"type": "object", "description": "More named sources beside `work`: `{\"api\": {\"kind\": \"http\", \"url\": \"http://…\", \"fields\": {\"n\": \"/count\"}, \"expect_s\": 60}}` or `{\"kind\": \"file\", \"path\": …, \"parse\": …}`."},
                    "id": {"type": "string", "description": "The artifact id; defaults from the work item, and a second call with it replaces the page's spec."},
                    "project": {"type": "string"},
                    "ttl_s": {"type": "integer", "description": "How long a frozen page stays before it is deleted. Default 7 days."}
                },
                "required": ["work"]
            }),
        ),
        tool(
            "seat_jobs",
            "Every job this seat has started, with the state each ended in and the file its \
             output went to.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "seat_job_kill",
            "End one of this seat's own jobs.",
            json!({
                "type": "object",
                "properties": {
                    "job": {"type": "string", "description": "The handle `seat_job_start` answered, `j…`."}
                },
                "required": ["job"]
            }),
        ),
    ]
}

fn tool(name: &str, description: &str, schema: Value) -> Value {
    json!({ "name": name, "description": description, "inputSchema": schema })
}

/// Which tool names this build answers - the list `tools/list` publishes, and the one
/// `tools/call` checks against, so a name can never be in one and not the other.
pub fn names() -> Vec<&'static str> {
    let mut all = leticode_names();
    all.extend(LIFECYCLE_TOOLS);
    all.push(crate::queue_desk::TOOL);
    all.push(crate::queue_desk::VERB_TOOL);
    all.extend(crate::rooms::TOOLS);
    all.extend(TODO_TOOLS);
    all.push(DASHBOARD_TOOL);
    all
}

/// The one-call live dashboard (`letibot_dash::build`).
pub const DASHBOARD_TOOL: &str = "dashboard_start";

/// The lifecycle verbs: what this folder holds, and what would be reaped. Served to every agent
/// that loads this server, because a package's leftovers are the package's to see first.
pub const LIFECYCLE_TOOLS: [&str; 2] = ["holds", "gc_plan"];

/// The same list with this folder's `tool_` layers after it: what `tools/list` publishes and
/// `tools/call` checks, so a name a layer declares is in both or neither.
pub fn names_with(bridge: &Bridge) -> Vec<String> {
    let native: Vec<String> = names().iter().map(|n| n.to_string()).collect();
    let mut all = native.clone();
    all.extend(crate::plugins::names(&bridge.folder(), &native));
    all
}

/// The tool list, native first and the folder's plugin tools after them.
pub fn list_with(bridge: &Bridge) -> Value {
    let mut list = list();
    let native: Vec<String> = names().iter().map(|n| n.to_string()).collect();
    let declared = crate::plugins::tools(&bridge.folder(), &native);
    if declared.is_empty() {
        return list;
    }
    if let Some(tools) = list["tools"].as_array_mut() {
        tools.extend(declared);
    }
    list
}

/// The seat's own verbs, registered here and served by `crate::seat` and `crate::seat_jobs`.
pub const TODO_TOOLS: [&str; 6] = [
    "todo_write",
    "todos",
    "todo_answer",
    "seat_job_start",
    "seat_jobs",
    "seat_job_kill",
];

fn leticode_names() -> Vec<&'static str> {
    vec![
        "leticode_start",
        "leticode_attach",
        "leticode_send",
        "leticode_todo",
        "leticode_status",
        "leticode_events",
        "leticode_transcript",
        "leticode_mode",
        "leticode_model",
        "leticode_breaker",
        "leticode_asks",
        "leticode_answer",
        "leticode_diff",
        "leticode_stop",
        "leticode_archive",
        "leticode_collect",
        "leticode_list",
    ]
}

/// A package whose worktree was just made: the id its owner row, tree and branch are named by, the
/// package's own name on disk, and where the tree is.
struct Prepared {
    id: String,
    name: String,
    path: std::path::PathBuf,
    branch: String,
    base_sha: String,
    base_from: String,
}

/// What a line that reaches `leticode_send` is: a command to run, a command not to run, or the
/// words to say to the model.
enum SendLine<'a> {
    /// The daemon's verb line WITHOUT its slash - the shape `ClientFrame::Slash` carries, which is
    /// what a head's typed line arrives as and what the answer's echo is compared against.
    Run(&'a str),
    /// A verb the daemon knows that this door does not run. Refused, with nothing sent.
    Refuse,
    /// Not a command at all: the ordinary case, which includes a line opening with a path.
    Prompt,
}

/// A seat's verb the daemon took and has not answered within [`head::ACK_PATIENCE`]. It applies
/// in arrival order; a later refusal is a warning on the session, which `leticode_status` shows.
pub const QUEUED_SAID: &str = "queued; the session's worker is starting; it applies when it opens";

/// What a refused verb says. The rest of the daemon's verbs are a person's own commands - a grant,
/// a landing, a login, a `clear` - and the tree lets only a keystroke run one (`answers.rs` refuses
/// a card for them the same way). Running them from a model-driven seat would hand the seat what the
/// operator holds; delivering them as a prompt is worse, because it shows a model an instruction it
/// cannot act on and answers nothing.
const SLASH_NOT_HERE: &str = "a line that begins with a slash is a command, not a prompt, and this \
     door runs only `/models` and `/retry`. The rest (`/gate`, `/queue`, `/note`, `/login`, \
     `/clear`, ...) are the operator's own commands, typed at a head. Move the model with \
     `leticode_model`, which takes the same `when`; a line that only starts with a path \
     (`/home/dead/x is broken`) is an ordinary prompt and is not what this refuses.";

/// The rule, in one place. `/models` runs because moving the model is exactly what a seat is asked
/// to do and the daemon's door for it is per-session; every OTHER word the daemon lists as a verb
/// (`slash::VERBS`) is refused. A word it does not list is left alone: a path (`/home/dead/x`), a
/// URL, a line that opens with a slash by accident - none is a command, and swallowing a prompt is a
/// worse failure than letting one through.
fn slash_line(text: &str) -> SendLine<'_> {
    let Some(rest) = text.trim().strip_prefix('/') else {
        return SendLine::Prompt;
    };
    let rest = rest.trim();
    let Some(first) = rest.split_whitespace().next() else {
        return SendLine::Prompt;
    };
    if matches!(first, "models" | "retry" | "reconnect") {
        return SendLine::Run(rest);
    }
    if letibot_harnessd::slash::VERBS.contains(&first) {
        return SendLine::Refuse;
    }
    SendLine::Prompt
}

/// The daemon verbs a chat may run through head-api's verb route: an allow-list, because the
/// daemon's own `VERBS` holds a person's commands too (a login, a grant, a log level) and a chat's
/// typed text is always a prompt. `/restart` stays out: it needs the launcher.
pub const CHAT_VERBS: &[&str] = &[
    "auto-compact",
    "clear",
    "effort",
    "fork",
    "models",
    "note",
    "permissions",
    "priority",
    "queue",
    "remote-control",
    "retry",
    "subagents",
    "tools",
];

/// The verbs head-api answers itself, because the daemon has no slash reply for them: `/compact`
/// is the `CompactSession` frame the TUI's keystroke sends, and `rename`/`archive`/`close` are the
/// session frames a picker draws from.
pub const CHAT_HEAD_VERBS: &[&str] = &["archive", "close", "compact", "rename"];

/// The lane a send took, as the answer spells it back to the caller.
fn lane_word(delivery: PromptDelivery) -> &'static str {
    match delivery {
        PromptDelivery::Steer => "steer",
        PromptDelivery::Queue => "queue",
    }
}

/// A tool argument that must be a string, or a refusal naming the field.
fn arg_str(args: &Value, key: &str) -> Result<String, String> {
    match args.get(key) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(format!("`{key}` must be a string")),
        None => Err(format!("`{key}` is required")),
    }
}

/// A string argument that may be absent.
fn arg_opt_str(args: &Value, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        Some(Value::Null) | None => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

fn arg_bool(args: &Value, key: &str, default: bool) -> Result<bool, String> {
    match args.get(key) {
        Some(Value::Bool(b)) => Ok(*b),
        Some(Value::Null) | None => Ok(default),
        Some(_) => Err(format!("`{key}` must be a boolean")),
    }
}

/// The `because` a seat cites at `leticode_send`: an operator's message seq, as a number, or
/// nothing. A schedule's name is a basis as well, but only the process a schedule started presents
/// one - a seat that wrote one for itself would be writing its own consent.
fn because_arg(args: &Value) -> Result<Option<u64>, String> {
    match args.get("because") {
        Some(Value::Null) | None => Ok(None),
        Some(v @ Value::Number(n)) => v.as_u64().map(Some).ok_or_else(|| {
            format!("`because` is the seq of an operator's message: {n} is not one")
        }),
        Some(Value::String(s)) => Err(format!(
            "`because` is the seq of an operator's message, and `{s}` is not one: a schedule's \
             name is a basis only for the process that schedule started"
        )),
        Some(_) => Err("`because` must be the seq of an operator's message, as a number".into()),
    }
}

/// A yes/no the caller may leave out entirely, which is a different fact from `false`: an
/// argument nobody wrote is the config's to answer, and one written `false` is an ask.
fn arg_opt_bool(args: &Value, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(format!("`{key}` must be a boolean")),
    }
}

/// A whole-number argument that may be absent - a cursor, a limit.
fn arg_count(args: &Value, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        Some(Value::Null) | None => Ok(None),
        Some(Value::Number(n)) => match n.as_u64() {
            Some(v) => Ok(Some(v)),
            None => Err(format!("`{key}` must be a whole number, and `{n}` is not")),
        },
        Some(other) => Err(format!("`{key}` must be a whole number, not `{other}`")),
    }
}

/// The tools that only READ. A call to one says nothing about the seat's work, so it does not
/// postpone the plan check: this seat's own panes poll `todos` and `leticode_status` every five
/// seconds from `session.start`, and counting those as work meant no Claude Code seat was ever
/// nagged. A tool that is not here is work - a new read has to be added, a new writer needs nothing.
fn only_reads(name: &str) -> bool {
    // `leticode_list` is here although it may re-derive a hold (`Bridge::list` attaches what the
    // seat started and this process has not got yet): a pane polls it every few seconds, and a poll
    // that counted as WORK would hold the seat's plan check off for ever. That check is about a
    // person's conversation going quiet, and a pane reading a list is not that.
    matches!(
        name,
        "leticode_status"
            | "leticode_events"
            | "leticode_asks"
            | "leticode_diff"
            | "leticode_transcript"
            | "leticode_list"
            | "holds"
            | "gc_plan"
            | "todos"
            | "seat_jobs"
            | "rooms"
            | "room_read"
            | "room_roster"
            | "room_who"
            | "room_asks"
            | "room_inbox"
    )
}

/// Run one tool. `Err` is a caller's mistake (an argument, a session this bridge does
/// not hold); a tool that ran and failed says so in its answer with `isError`.
pub fn call(bridge: &Bridge, name: &str, args: &Value) -> Result<Value, String> {
    // A call that does work is the seat working: the plan check waits for it, exactly as a
    // session's waits for the end of a turn. A read is not work, and never moves that clock.
    if !only_reads(name) {
        bridge.touch_seat();
    }
    match name {
        "leticode_start" => {
            let worktree = arg_str(args, "worktree")?;
            let brief = arg_str(args, "brief")?;
            let model = arg_opt_str(args, "model")?;
            let mode = arg_opt_str(args, "mode")?.unwrap_or_else(|| DEFAULT_MODE.to_string());
            let host = arg_opt_str(args, "host")?;
            let vm = arg_opt_bool(args, "vm")?;
            let package = arg_opt_str(args, "package")?;
            let base = arg_opt_str(args, "base")?;
            let standing = arg_bool(args, "standing", false)?;
            let hold = arg_opt_str(args, "hold")?;
            let takeover = arg_bool(args, "takeover", false)?;
            let needs = args.get("needs").filter(|v| !v.is_null());
            if needs.is_some() || hold.is_some() {
                return bridge.start_with_needs(
                    &worktree,
                    &brief,
                    needs.unwrap_or(&json!({})),
                    hold.as_deref(),
                    (model.as_deref(), host.as_deref(), vm),
                    &mode,
                    package.as_deref(),
                    base.as_deref(),
                    takeover,
                    standing,
                );
            }
            bridge.start_with_takeover(
                &worktree,
                &brief,
                model.as_deref(),
                &mode,
                host.as_deref(),
                vm,
                package.as_deref(),
                base.as_deref(),
                takeover,
                standing,
            )
        }
        "leticode_attach" => {
            let worktree = arg_str(args, "worktree")?;
            let session = bridge.resolve_session(&arg_str(args, "session")?, Some(&worktree))?;
            let watch_only = arg_bool(args, "watch_only", true)?;
            bridge.attach(&worktree, &session, watch_only)
        }
        "leticode_send" => {
            let session = session_arg(bridge, args)?;
            let text = arg_str(args, "text")?;
            let because = because_arg(args)?;
            let delivery = if arg_bool(args, "queue", false)? {
                PromptDelivery::Queue
            } else {
                PromptDelivery::Steer
            };
            // `item` decides which of the two doors the line goes through: a package's bound is
            // judged only on a line that declares itself new work.
            if arg_bool(args, "item", false)? {
                bridge.send_item(&session, &text, because, delivery)
            } else {
                bridge.send_because(&session, &text, because, delivery)
            }
        }
        "leticode_todo" => bridge.todo(
            &session_arg(bridge, args)?,
            args.get("rows").ok_or("`rows` is required")?,
        ),
        "leticode_status" => bridge.status(&session_arg(bridge, args)?),
        "leticode_events" => {
            let session = session_arg(bridge, args)?;
            let since = arg_count(args, "since")?;
            let limit = arg_count(args, "limit")?;
            bridge.events(&session, since, limit)
        }
        "leticode_transcript" => {
            let session = session_arg(bridge, args)?;
            let since = arg_count(args, "since")?;
            let limit = arg_count(args, "limit")?;
            let reasoning = arg_bool(args, "reasoning", false)?;
            bridge.transcript(&session, since, limit, reasoning)
        }
        "leticode_mode" => {
            let session = session_arg(bridge, args)?;
            let mode = arg_str(args, "mode")?;
            bridge.set_mode(&session, &mode)
        }
        "leticode_model" => {
            let session = session_arg(bridge, args)?;
            let model = arg_str(args, "model")?;
            let when = arg_opt_str(args, "when")?;
            bridge.set_model(&session, &model, when.as_deref())
        }
        "leticode_asks" => bridge.asks(&session_arg(bridge, args)?),
        "leticode_answer" => {
            let session = session_arg(bridge, args)?;
            let ask = arg_str(args, "ask")?;
            let option = arg_str(args, "option")?;
            let note = arg_opt_str(args, "note")?;
            bridge.answer(&session, &ask, &option, note.as_deref())
        }
        "leticode_diff" => {
            let full = arg_bool(args, "full", false)?;
            bridge.diff(&session_arg(bridge, args)?, full)
        }
        "leticode_stop" => bridge.stop(&session_arg(bridge, args)?),
        "leticode_archive" => {
            let session = session_arg(bridge, args)?;
            let reason = arg_opt_str(args, "reason")?;
            bridge.archive(&session, reason.as_deref().unwrap_or(""))
        }
        "leticode_collect" => {
            let host = arg_str(args, "host")?;
            let folder = arg_opt_str(args, "folder")?;
            let session = bridge.resolve_session(&arg_str(args, "session")?, folder.as_deref())?;
            let vm = arg_bool(args, "vm", false)?;
            bridge.collect(&session, &host, folder.as_deref(), vm)
        }
        "leticode_list" => Ok(bridge.list()),
        "leticode_breaker" => bridge.reopen_breaker(&session_arg(bridge, args)?),
        "holds" => crate::holds::holds(
            bridge,
            arg_opt_str(args, "owner")?.as_deref(),
            arg_bool(args, "full", false)?,
        ),
        "gc_plan" => crate::holds::gc_plan(
            bridge,
            arg_opt_str(args, "owner")?.as_deref(),
            arg_opt_str(args, "class")?.as_deref(),
            arg_count(args, "limit")?,
            arg_count(args, "offset")?,
        ),
        "queue" => crate::queue_desk::call(bridge, args),
        "leticode_queue_verb" => crate::queue_desk::verb_call(bridge, args),
        "todo_write" => bridge.seat()?.write(args),
        "todos" => {
            // The read lists the rows that are work by default; `{"all": true}` reaches the
            // finished ones.
            let all = args.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
            let seat = bridge.seat()?;
            Ok(if all {
                seat.board_json()
            } else {
                seat.board_json_open()
            })
        }
        "todo_answer" => bridge.seat()?.answer(args),
        "seat_job_start" => {
            let Some(argv) = args.get("argv").and_then(|a| a.as_array()) else {
                return Err(
                    "`argv` is required: the command and its arguments, as a list of \
                            words"
                        .into(),
                );
            };
            let cwd = arg_opt_str(args, "cwd")?;
            let name = arg_opt_str(args, "name")?;
            bridge
                .seat()?
                .jobs()
                .start(argv, cwd.as_deref(), name.as_deref())
        }
        "seat_jobs" => Ok(json!({ "jobs": bridge.seat()?.jobs().listing() })),
        "dashboard_start" => {
            let seat = bridge.seat()?;
            let env = letibot_dash::Env::from_env()?;
            let ask = letibot_dash::build::Ask {
                work: args.get("work").unwrap_or(&Value::Null),
                seat: Some(seat.jobs().seat()),
                title: args.get("title").and_then(Value::as_str),
                id: args.get("id").and_then(Value::as_str),
                parse: args.get("parse"),
                expect_s: args.get("expect_s").and_then(Value::as_f64),
                tiles: args.get("tiles"),
                sources: args.get("sources"),
                project: args.get("project").and_then(Value::as_str),
                ttl_s: args.get("ttl_s").and_then(Value::as_u64),
                lede: None,
            };
            letibot_dash::build::start(&env.dir, &ask)
        }
        "seat_job_kill" => {
            let job = arg_str(args, "job")?;
            bridge.seat()?.jobs().kill(&job)
        }
        room if crate::rooms::TOOLS.contains(&room) => {
            crate::rooms::call_in(bridge.rooms(), room, args, &bridge.folder())
        }
        // A `tool_` layer of this folder's stack: listed after the native tools, and run
        // through the same hook the daemon's runtime calls.
        declared if names_with(bridge).iter().any(|n| n == declared) => {
            let stack = bridge.plugin_stack().ok_or_else(|| {
                format!(
                    "`{declared}` is declared by a plugin layer, and this bridge could not build \
                     the stack it answers from"
                )
            })?;
            crate::plugins::call(&stack, declared, args, &bridge.folder())
        }
        other => Err(format!(
            "unknown tool `{other}`; this build serves {}",
            names_with(bridge).join(", ")
        )),
    }
}

/// The `session` argument of a call, a name resolved to its id.
fn session_arg(bridge: &Bridge, args: &Value) -> Result<String, String> {
    bridge.resolve_session(&arg_str(args, "session")?, None)
}

/// How long the `wait` verb will wait when the caller named no `--timeout`.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);

/// The wake-up. Attach, wait for the first thing that needs a person, say which: the exit code
/// is the notification. The head is a watcher, so a session never waits on a card nobody could
/// answer. Codes: `0` ended, `10` ask, `20` failed, `30` deadline, `40` provider in trouble.
pub fn wait(worktree: &str, session: &str, deadline: Instant) -> (i32, String) {
    wait_with(worktree, session, deadline, false)
}

/// [`wait`], where `exit_on_stall` makes a provider stall end it with `40` instead of being ridden out.
pub fn wait_with(
    worktree: &str,
    session: &str,
    deadline: Instant,
    exit_on_stall: bool,
) -> (i32, String) {
    let d = match daemon::resolve(Path::new(worktree)) {
        Ok(d) => d,
        Err(e) => return (20, e),
    };
    // A daemon that ended while this call reached for it, or while the head waited, is said with
    // how it ended when this bridge started it.
    let h = match Head::attach_watching(&d, session) {
        Ok(h) => h,
        Err(e) => return (20, daemon::saying_how_it_ended(&d.socket, e)),
    };
    loop {
        match h.wait_with(deadline, exit_on_stall) {
            Attention::TurnEnded { message } => return (0, message),
            Attention::Ask(ask) => return (10, ask.to_json().to_string()),
            Attention::Failed { why } => return (20, daemon::saying_how_it_ended(&d.socket, why)),
            // The typed event itself, so a caller's next move - sleep until `reset_ms`, or switch the
            // session's model - needs no second call to ask what happened.
            Attention::Trouble(t) => return (40, t.to_json().to_string()),
            // The daemon under this session was replaced and the head sat back in it. The session is
            // open, the turn is where it was and this wait still has its deadline, so the wait does
            // not end here - it says the one line and keeps waiting for what it was asked for.
            Attention::Updated { build } => {
                eprintln!(
                    "letibot-mcp: {session}'s daemon was replaced by {} and this bridge sat back \
                     in it; still waiting",
                    build.as_deref().unwrap_or("the same build")
                );
                continue;
            }
            // The session closed or was archived. That is an ending with nothing wrong in it, which
            // is why it is `0` and not the `20` a dead daemon's goodbye gets.
            Attention::Closed { reason } => return (0, reason),
            Attention::Timeout => return (30, String::new()),
        }
    }
}

/// Wait for ONE open card to leave one session, rather than for the session itself: the card is
/// gone the moment somebody answers it, it expires, or the session withdraws it. The same codes as
/// [`wait`]: `0` the card is gone, `20` no daemon or the connection ended, `30` the deadline passed
/// with the card still open. A caller that routed the card to somebody else - a scheduler asking
/// its row's owner - waits here, so an open card is not a failure of the caller's making.
pub fn wait_card(worktree: &str, session: &str, req_id: &str, deadline: Instant) -> (i32, String) {
    let d = match daemon::resolve(Path::new(worktree)) {
        Ok(d) => d,
        Err(e) => return (20, e),
    };
    let h = match Head::attach_watching(&d, session) {
        Ok(h) => h,
        Err(e) => return (20, daemon::saying_how_it_ended(&d.socket, e)),
    };
    match h.wait_card(req_id, deadline) {
        CardSettled::Settled => (0, String::new()),
        CardSettled::Open => (30, String::new()),
        CardSettled::Gone(why) => (20, daemon::saying_how_it_ended(&d.socket, why)),
    }
}

/// Put `branch_home` (and why not) into a stop answer: the daemon's own settle has the last word
/// when its record arrives, and this stop's own collect is what runs when the daemon never settled.
/// The record is what keeps the collect from sweeping a checkout in the middle of that settle's own
/// marked ssh steps, whose pids it would then report as the session still running there.
fn stop_branch(
    answer: &mut Value,
    repo: &Path,
    branch: &str,
    session: &str,
    host: &str,
    wait: Duration,
    collect: impl FnOnce() -> Result<String, String>,
) {
    if let Some(rec) = letibot_tools::remote::wait_for_settle(repo, session, host, wait) {
        answer["branch"] = json!(branch);
        answer["branch_home"] = json!(rec.branch_home || branch_exists(repo, branch));
        answer["branch_said"] = json!(rec.said);
        answer["daemon_settled"] = json!(true);
        return;
    }
    answer["daemon_settled"] = json!(false);
    settle_branch(answer, repo, branch, collect);
}

/// Put `branch_home` (and why not) into a stop answer: true when `branch` is in `repo`, either
/// already or after `collect` fetched it; false with the reason when neither holds.
fn settle_branch(
    answer: &mut Value,
    repo: &Path,
    branch: &str,
    collect: impl FnOnce() -> Result<String, String>,
) {
    answer["branch"] = json!(branch);
    if branch_exists(repo, branch) {
        answer["branch_home"] = json!(true);
        return;
    }
    match collect() {
        Ok(said) if branch_exists(repo, branch) => {
            answer["branch_home"] = json!(true);
            answer["branch_said"] = json!(said);
        }
        Ok(said) => {
            answer["branch_home"] = json!(false);
            answer["branch_said"] = json!(format!(
                "the collect said `{said}` but `{branch}` is not in {}",
                repo.display()
            ));
        }
        Err(why) => {
            answer["branch_home"] = json!(false);
            answer["branch_said"] = json!(format!(
                "`{branch}` is not in {} and fetching it failed: {why}",
                repo.display()
            ));
        }
    }
}

/// One room message as the relay reads it: a verdict goes to the client's writer, which is the only
/// thread that speaks to it, and the one line that corrects the operator is a DM on its own thread.
fn on_message(
    relay: &crate::relay::Relay,
    link: &crate::rooms::RoomLink,
    push: &std::sync::mpsc::Sender<Value>,
    message: &Value,
) {
    match relay.see(message) {
        crate::relay::Reply::Nothing => {}
        crate::relay::Reply::Send(frame) => {
            let _ = push.send(frame);
        }
        crate::relay::Reply::Say(line) => {
            let link = link.clone();
            std::thread::spawn(move || {
                if let Err(why) = crate::rooms::dm(&link, letibot_room::OPERATOR, &line) {
                    eprintln!("letibot-mcp: the reply did not reach the operator: {why}");
                }
            });
        }
    }
}

fn branch_exists(repo: &Path, branch: &str) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/heads/{branch}"))
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Item 3: what "collected" means for a package this box placed in a firecode VM. The guest's work
/// has to be OUT (`extraction: out`, or nothing to extract) before anything says so; a release that
/// refuses is the collect saying what is missing, never a success.
fn firecode_collect(session: &str) -> Result<Value, String> {
    let Some(bin) = letibot_tools::firecode::cli::installed() else {
        return Err(format!(
            "`{session}` is placed in a firecode VM on this box and there is no `firecode` here to \
             say whether its work came out. Nothing was collected"
        ));
    };
    firecode_collect_with(&bin, session)
}

/// [`firecode_collect`] with the CLI a caller names, so a test drives it with a stub rather than
/// `$FIRECODE_BIN`, which every other reader in the binary shares.
pub fn firecode_collect_with(bin: &Path, session: &str) -> Result<Value, String> {
    use letibot_tools::firecode::cli;
    let project = letibot_tools::firecode::FirecodeBackend::project_of(session);
    let released = cli::release(bin, cli::Which::Project(&project));
    match released {
        Ok(r) if r.work_is_out() => Ok(json!({
            "session": session,
            "vm": "firecode",
            "collected": true,
            "extraction": r.extraction.clone(),
            "bytes": r.bytes,
            "said": r.sentence(session),
        })),
        Ok(r) => Err(format!(
            "`{session}` is NOT collected: {} A collect that said so would be claiming work that \
             is still in the VM.",
            r.sentence(session)
        )),
        Err(e) => Err(format!(
            "`{session}` is NOT collected: {}. Nothing was claimed",
            e.sentence()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// leticode_start, head-api's start and a scheduled prompt all pass `check_start` and
    /// `place_start`: a Claude Code word stays the engine's and runs on this box.
    #[test]
    fn a_claude_start_keeps_its_word_and_runs_here() {
        assert_eq!(
            check_start("allow-all", Some("claude/opus")),
            Ok(Some("claude/opus".to_string()))
        );
        assert_eq!(
            check_start("writes-allowed", Some(" claude ")),
            Ok(Some("claude".to_string()))
        );
        assert_eq!(
            claude_placement(Some("claude"), None, None),
            Ok(Some(Placement::Host)),
            "the seat default's VM is not asked"
        );
        assert_eq!(
            claude_placement(Some("claude"), None, Some(false)),
            Ok(Some(Placement::Host))
        );
        let vm = claude_placement(Some("claude/opus"), None, Some(true)).unwrap_err();
        assert!(vm.contains("in a VM"), "{vm}");
        let there = claude_placement(Some("claude"), Some("lab1x2"), None).unwrap_err();
        assert!(there.contains("on `lab1x2`"), "{there}");
        assert_eq!(
            claude_placement(Some("deepseek"), None, Some(true)),
            Ok(None)
        );
    }

    /// The same for Codex: the bridge's model check accepts the engine word, keeps it as it is
    /// for the session's `/models`, and places it on this box.
    #[test]
    fn a_codex_start_keeps_its_word_and_runs_here() {
        assert_eq!(
            check_start("read-only", Some("codex")),
            Ok(Some("codex".to_string()))
        );
        assert_eq!(
            check_start("allow-all", Some(" codex/gpt-5.3-codex ")),
            Ok(Some("codex/gpt-5.3-codex".to_string()))
        );
        assert_eq!(
            claude_placement(Some("codex"), None, None),
            Ok(Some(Placement::Host)),
            "Codex runs its own tools on this box"
        );
        let vm = claude_placement(Some("codex"), None, Some(true)).unwrap_err();
        assert!(vm.contains("in a VM") && vm.contains("Codex"), "{vm}");
        let there =
            claude_placement(Some("codex/gpt-5.3-codex"), Some("lab1x2"), None).unwrap_err();
        assert!(there.contains("on `lab1x2`"), "{there}");
    }

    /// The session a bridge speaks for is the local half of its own seat, and nothing else: a seat
    /// that is not a bridge's names no session that asked.
    #[test]
    fn a_bridges_caller_is_its_own_seats_local_half() {
        assert_eq!(
            seated_caller("lab2x1/cc-b7b1c0de-4c2a-4c5e-9b8a-1b2c3d4e5f60").as_deref(),
            Some("cc-b7b1c0de-4c2a-4c5e-9b8a-1b2c3d4e5f60")
        );
        // A letibot session's seat is not a Claude Code conversation, and neither is nonsense.
        assert_eq!(seated_caller("lab2x1/s-1788987496351498881"), None);
        assert_eq!(seated_caller(""), None);
    }

    /// A bridge told who it speaks for says so, and one told nobody keeps answering nobody - the
    /// answer does not fall through to a seat this machine happens to have minted.
    #[test]
    fn a_caller_that_was_said_is_the_one_that_is_answered() {
        assert_eq!(
            Bridge::new()
                .with_caller(Some("cc-abc"))
                .caller()
                .as_deref(),
            Some("cc-abc")
        );
        assert_eq!(Bridge::new().with_caller(None).caller(), None);
    }

    fn a_repo(tag: &str) -> std::path::PathBuf {
        let dir = letibot_sessionlog::testing::scratch_root()
            .join(format!("stop-branch-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["commit", "-q", "--allow-empty", "-m", "x"],
        ] {
            assert!(
                letibot_testenv::git_in(&dir)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        dir
    }

    #[test]
    fn stop_fetches_a_branch_that_is_not_home_and_says_so_when_it_cannot() {
        let repo = a_repo("settle");
        let branch = "remote/lab/abc12345";
        let make = |repo: std::path::PathBuf| {
            move || {
                let ok = letibot_testenv::git_in(&repo)
                    .args(["branch", "remote/lab/abc12345"])
                    .status()
                    .unwrap()
                    .success();
                assert!(ok);
                Ok("fetched".to_string())
            }
        };
        // Absent: the collect runs and the branch is then home.
        let mut a = json!({});
        settle_branch(&mut a, &repo, branch, make(repo.clone()));
        assert_eq!(a["branch_home"], true, "{a}");
        assert_eq!(a["branch_said"], "fetched", "{a}");
        // Present: the collect is not run.
        let mut b = json!({});
        settle_branch(&mut b, &repo, branch, || panic!("already home"));
        assert_eq!(b["branch_home"], true, "{b}");
        // Absent and the fetch fails: said plainly.
        let mut c = json!({});
        settle_branch(&mut c, &repo, "remote/lab/none0000", || {
            Err("ssh refused".into())
        });
        assert_eq!(c["branch_home"], false, "{c}");
        let said = c["branch_said"].as_str().unwrap();
        assert!(
            said.contains("ssh refused") && said.contains("remote/lab/none0000"),
            "{said}"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// A stop of a placed session reports the settle the daemon left - the branch is home and the
    /// sweep's own sentence, freed or not, with the pids it read at its own end - and never runs a
    /// collect of its own beside it: that sweep is what read the settle's marked ssh steps on the
    /// host as a process of the session still running there.
    #[test]
    fn stop_reports_the_daemons_settle_and_falls_back_only_when_it_never_settles() {
        let repo = a_repo("daemon-settle");
        let session = "s-01abcdef";
        let host = "lab1x1";
        let branch = letibot_tools::remote::back_branch_for(host, session);
        let settled = "the session on lab1x1 ended. Its branch came back here as \
                       `remote/lab1x1/01abcdef` — 0 commit(s) on top of `main`, now at abc1234: diff \
                       it and take what you want. The checkout at /home/x/01abcdef is gone from that \
                       machine; freed 12 KiB of build output on lab1x1 (/home/x/.letibot-home/01abcdef/target)";
        assert!(letibot_tools::remote::write_settle_record(
            &repo,
            &letibot_tools::remote::SettleRecord {
                session: session.to_string(),
                host: host.to_string(),
                branch_home: true,
                said: settled.to_string(),
            }
        ));

        let mut a = json!({});
        stop_branch(
            &mut a,
            &repo,
            &branch,
            session,
            host,
            Duration::from_millis(200),
            || panic!("the collect must not run when the daemon settled"),
        );
        assert_eq!(a["daemon_settled"], true, "{a}");
        assert_eq!(a["branch_home"], true, "{a}");
        assert_eq!(a["branch"], branch.as_str(), "{a}");
        let said = a["branch_said"].as_str().unwrap_or_default();
        assert!(said.contains("freed") && said.contains("lab1x1"), "{said}");
        assert!(
            !said.contains("still runs there"),
            "the daemon's own sweep is the one that read the pids, so none are stale: {said}"
        );

        // A record for another host is another placement's: nothing is read for this one.
        let mut other = json!({});
        stop_branch(
            &mut other,
            &repo,
            &branch,
            session,
            "lab3x1",
            Duration::from_millis(100),
            || Ok("the collect ran and brought it home".to_string()),
        );
        assert_eq!(other["daemon_settled"], false, "{other}");

        // A daemon that never settled: the stop fetches the branch itself, as it always did.
        letibot_tools::remote::forget_settle_record(&repo, session);
        let mut b = json!({});
        stop_branch(
            &mut b,
            &repo,
            &branch,
            session,
            host,
            Duration::from_millis(100),
            || {
                let ok = letibot_testenv::git_in(&repo)
                    .args(["branch", &branch])
                    .status()
                    .unwrap()
                    .success();
                assert!(ok);
                Ok("fetched".to_string())
            },
        );
        assert_eq!(b["daemon_settled"], false, "{b}");
        assert_eq!(b["branch_home"], true, "{b}");
        assert_eq!(b["branch_said"], "fetched", "{b}");
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// Forty-four tools, each with a schema and a required list: the count and names the design's
    /// table fixes. Pairs `tools/list` against `call`, so a tool added to one and not the other
    /// fails.
    #[test]
    fn the_forty_one_tools_are_listed_with_schemas() {
        let listed = list();
        let tools = listed["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), 45, "{listed}");
        let mut named: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        named.sort_unstable();
        let mut want = names();
        want.sort_unstable();
        assert_eq!(named, want);
        for t in tools {
            let name = t["name"].as_str().expect("a name");
            let schema = &t["inputSchema"];
            assert_eq!(schema["type"], "object", "{name}: {schema}");
            assert!(
                schema["properties"].is_object(),
                "{name} has no properties: {schema}"
            );
            assert!(
                !t["description"].as_str().unwrap_or_default().is_empty(),
                "{name} has no description"
            );
        }
        // And `call` knows every name it publishes: an unknown tool is a refusal that lists
        // them, which is what a client sees when it asks for one that is not here.
        let e = call(&Bridge::new(), "leticode_nope", &json!({})).expect_err("unknown");
        assert!(e.contains("leticode_start"), "{e}");
    }

    /// A collect refuses a host the operator's file does not declare, before anything is
    /// fetched - the same check `where: host:NAME` makes, with the list of names that would work.
    /// A name nobody declared cannot reach a host, so this asks nothing of the network.
    #[test]
    fn a_collect_refuses_an_undeclared_host_by_name() {
        let name = format!("no-such-host-{}", std::process::id());
        let e = Bridge::new()
            .collect("s-01abcdef", &name, Some("."), false)
            .expect_err("an undeclared host is refused");
        assert!(
            e.contains(&name),
            "the refusal names the host asked for: {e}"
        );
        assert!(
            e.contains("nothing was fetched"),
            "and it says nothing happened: {e}"
        );
    }

    /// `leticode_breaker` is a seat's door, so a bridge that cannot name its own seat never
    /// sends the line that names nobody: that spelling belongs to the person at a head, and sending
    /// it would spend their permission on a seat's behalf. Read on the claim rather than through the
    /// call, because whether this process holds a seat is a fact about the folder and the
    /// environment, and this answer is not.
    #[test]
    fn a_bridge_that_cannot_name_its_seat_never_asks_to_reopen_a_breaker() {
        let e = Bridge::breaker_claim(None, "s-one").expect_err("no seat, no claim");
        assert!(e.contains("cannot name the seat"), "{e}");
        assert!(e.contains("`s-one`"), "which session it was for: {e}");
        assert!(e.contains("/gate reopen"), "and the head's own way: {e}");
        assert_eq!(
            Bridge::breaker_claim(Some("lab2x1/cc-ab12"), "s-one")
                .expect("a seat this process speaks as may ask"),
            "lab2x1/cc-ab12"
        );
    }

    /// `leticode_start` publishes `host`, and does not require it. A field a client cannot
    /// see is a feature nobody uses; a field in `required` is a call every existing caller
    /// would have to change to keep working on this box.
    #[test]
    fn the_start_schema_names_host_without_requiring_it() {
        let listed = list();
        let start = listed["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .find(|t| t["name"] == "leticode_start")
            .expect("leticode_start");
        let host = &start["inputSchema"]["properties"]["host"];
        assert_eq!(host["type"], "string", "{host}");
        let described = host["description"].as_str().unwrap_or_default();
        // The two halves a caller needs: where the names come from, and what moves.
        assert!(described.contains("hosts.toml"), "{described}");
        assert!(described.contains("`hosts` tool"), "{described}");
        assert!(
            start["inputSchema"]["required"]
                .as_array()
                .expect("required")
                .iter()
                .all(|v| v != "host"),
            "omitting `host` is a session on this box, and every earlier caller relies on it"
        );
    }

    /// A host name is checked before anything is started, with the tree's own refusal. The
    /// `Hosts` is built from text rather than from `$LETIBOT_HOSTS`, because a unit test that set
    /// a process-wide variable would race every other test in this binary.
    #[test]
    fn an_undeclared_host_is_refused_with_the_names_this_box_has() {
        let hosts = Hosts::parse("[host.lab2x1]\nhostname = \"lab2x1\"\n").expect("a hosts file");
        assert_eq!(
            placement_arg(None, Some(false), &hosts).expect("no host asked for"),
            Some(Placement::Host),
            "asking for this box is a placement, and it is this box"
        );
        assert_eq!(
            placement_arg(Some("  "), Some(false), &hosts).expect("an empty host is none"),
            Some(Placement::Host)
        );
        assert_eq!(
            placement_arg(Some("lab2x1"), Some(false), &hosts).expect("a declared host"),
            Some(Placement::Remote("lab2x1".into()))
        );
        // Nobody said: the placement is the config's to answer, so there is no ask to return.
        assert_eq!(
            placement_arg(None, None, &hosts).expect("nobody said"),
            None,
            "an absent `vm` is not `vm: false`"
        );
        // The typo: `lab2` is not `lab2x1`, and the refusal says so with the list.
        let e = placement_arg(Some("lab2"), Some(false), &hosts).expect_err("undeclared");
        assert!(e.contains("there is no host `lab2`"), "{e}");
        assert!(e.contains("it knows: lab2x1"), "{e}");
        assert!(
            e.contains("nothing was started"),
            "the caller has to know no daemon was begun on its behalf: {e}"
        );
        assert!(e.contains("hosts.toml"), "{e}");
    }

    /// `vm` is the second ask, and each of its three shapes is a different placement. A VM
    /// on a host is neither a session on that host nor a VM here, so the flag has to reach the
    /// daemon as both.
    #[test]
    fn the_vm_flag_turns_a_host_into_a_vm_on_that_host() {
        let hosts = Hosts::parse("[host.lab2x1]\nhostname = \"lab2x1\"\n").expect("a hosts file");
        assert_eq!(
            placement_arg(Some("lab2x1"), Some(true), &hosts).expect("a declared host"),
            Some(Placement::RemoteVm("lab2x1".into()))
        );
        assert_eq!(
            placement_arg(None, Some(true), &hosts).expect("a VM here"),
            Some(Placement::Firecode),
            "`vm` without a host is a VM on this box"
        );
        // A name nobody declared is still refused, whatever `vm` says.
        assert!(placement_arg(Some("lab2"), Some(true), &hosts).is_err());
    }

    /// A machine that can, or one that cannot, without a firecode anywhere: the placement
    /// decision is what is under test here, and a boot is minutes.
    struct Machine(Result<std::path::PathBuf, String>);

    impl letibot_harnessd::seat_default::Ready for Machine {
        fn ready(&self) -> Result<std::path::PathBuf, String> {
            self.0.clone()
        }
    }

    /// The four ways a start is placed: a headless seat is a VM, `vm: false` is this box, a
    /// machine that cannot start one runs here and says why, and a daemon already holding the
    /// folder decides when nobody asked.
    #[test]
    fn a_headless_start_is_a_vm_unless_it_says_otherwise() {
        use letibot_harnessd::seat_default::{FELL_BACK, SeatDefault};
        let can = Machine(Ok("/tmp/firecode".into()));
        let cannot = Machine(Err("there is no `firecode` on this host's PATH".into()));
        let (placement, said) = seat_placement_with(None, SeatDefault::Vm, None, None, &can, None);
        assert_eq!(placement, Placement::Firecode);
        assert_eq!(said, None, "the ask was met, so nothing is owed: {said:?}");

        // `vm: false`: an ask, and it is this box whatever the file says.
        let (placement, said) = seat_placement_with(
            Some(Placement::Host),
            SeatDefault::Vm,
            None,
            None,
            &can,
            None,
        );
        assert_eq!(placement, Placement::Host);
        assert_eq!(said, None);

        // The file says host: also this box, and nothing to say about it.
        let (placement, said) =
            seat_placement_with(None, SeatDefault::Host, None, None, &can, None);
        assert_eq!(placement, Placement::Host);
        assert_eq!(said, None);

        // No firecode here: the seat still starts, on this box, with ONE warning naming why.
        let (placement, said) =
            seat_placement_with(None, SeatDefault::Vm, None, None, &cannot, None);
        assert_eq!(placement, Placement::Host);
        let (code, why) = said.expect("a fallback is owed a sentence");
        assert_eq!(code, FELL_BACK);
        assert!(why.contains("cannot start one"), "{why}");
        assert!(why.contains("PATH"), "the doctor's own words: {why}");
    }

    /// A box with every firecode tap held is a second reason a VM cannot be had, and it is told
    /// the same way: the seat runs on this box with ONE warning naming the shortage, and a start
    /// that ASKED for the VM keeps its refusal instead of being moved in silence.
    #[test]
    fn a_box_with_no_free_tap_runs_the_unasked_seat_here_and_says_so() {
        use letibot_harnessd::seat_default::{FELL_BACK, SeatDefault};
        let can = Machine(Ok("/tmp/firecode".into()));
        let shortage = "no free firecode tap: 8 of 8 firecode taps are busy; none is free";

        // Nobody asked for a place: the file's VM becomes this box, with the shortage named.
        let (placement, said) =
            seat_placement_with(None, SeatDefault::Vm, None, None, &can, Some(shortage));
        assert_eq!(placement, Placement::Host);
        let (code, why) = said.expect("a fallback is owed a sentence");
        assert_eq!(code, FELL_BACK);
        assert!(
            why.contains(shortage),
            "the shortage, in the reader's words: {why}"
        );
        assert!(why.contains("this box instead"), "{why}");

        // The file already says host: nothing to say, because nothing was moved.
        let (placement, said) =
            seat_placement_with(None, SeatDefault::Host, None, None, &can, Some(shortage));
        assert_eq!(placement, Placement::Host);
        assert_eq!(said, None);

        // A caller who PINNED `vm: true` is not moved from here: this function answers the VM and
        // says nothing, and `place_start` is what refuses the boot with the shortage and `vm: false`.
        let (placement, said) = seat_placement_with(
            Some(Placement::Firecode),
            SeatDefault::Host,
            None,
            None,
            &can,
            Some(shortage),
        );
        assert_eq!(
            placement,
            Placement::Firecode,
            "an ask is never moved in silence"
        );
        assert_eq!(
            said, None,
            "the refusal is the caller's to receive: {said:?}"
        );

        // A session JOINING a VM that is already up needs no tap of its own.
        let (placement, said) = seat_placement_with(
            None,
            SeatDefault::Vm,
            None,
            Some(Placement::Firecode),
            &can,
            Some(shortage),
        );
        assert_eq!(placement, Placement::Firecode);
        assert_eq!(said, None, "the join was the ask: {said:?}");

        // And a box that IS read as having room keeps the VM.
        let (placement, _) = seat_placement_with(None, SeatDefault::Vm, None, None, &can, None);
        assert_eq!(placement, Placement::Firecode);
    }

    /// A daemon already up for the folder decides where a start it was given no placement for
    /// runs: joining it is the only way to run there, and the answer's warning says which fact.
    #[test]
    fn a_folder_whose_daemon_is_already_up_runs_where_that_daemon_does() {
        let can = Machine(Ok("/tmp/firecode".into()));
        // The daemon is on this box and the file asks for a VM: the session joins it.
        let (placement, said) = seat_placement_with(
            None,
            letibot_harnessd::seat_default::SeatDefault::Vm,
            None,
            Some(Placement::Host),
            &can,
            None,
        );
        assert_eq!(placement, Placement::Host);
        let (_, why) = said.expect("the join is worth a line");
        assert!(why.contains("already holds this folder"), "{why}");
        // An ASK is not overruled: `vm: true` on a host daemon is `placed_elsewhere`'s refusal.
        let (placement, said) = seat_placement_with(
            Some(Placement::Firecode),
            letibot_harnessd::seat_default::SeatDefault::Vm,
            None,
            Some(Placement::Host),
            &can,
            None,
        );
        assert_eq!(placement, Placement::Firecode);
        assert_eq!(said, None);
    }

    /// The placement an answer carries is the spelling a caller can ask for again, and
    /// *nothing recorded* is `null` rather than the word for *here*.
    #[test]
    fn a_placement_is_answered_in_the_words_it_is_asked_for() {
        assert_eq!(placement_json(Some(&Placement::Host)), json!("host"));
        assert_eq!(
            placement_json(Some(&Placement::Remote("lab2x1".into()))),
            json!("host:lab2x1")
        );
        assert_eq!(placement_json(None), Value::Null);
        // And the sentence says what moved AND what did not, because the second half is what
        // decides whether a result from that session can be read here.
        let remote = tools_run(Some(&Placement::Remote("lab2x1".into())));
        assert!(remote.contains("on `lab2x1`"), "{remote}");
        assert!(remote.contains("stay here"), "{remote}");
        // And that `worktree` is no path the tools can read: a caller that quoted it into the next
        // brief had its package `cd` into it on the host, where it does not exist.
        assert!(remote.contains("not a path its tools can read"), "{remote}");
        assert_eq!(tools_run(Some(&Placement::Host)), "on this box");
        let vm = tools_run(Some(&Placement::Firecode));
        assert!(vm.contains("inside a firecode VM"), "{vm}");
    }

    /// A start asking for a VM on a daemon whose record is not one is refused, not answered
    /// with tools running on this box.
    #[test]
    fn a_vm_start_on_a_daemon_that_is_not_one_is_refused() {
        let e = placed_as_asked(&Placement::Firecode, Some(&Placement::Host)).unwrap_err();
        assert!(e.contains("would not run in a VM"), "{e}");
        assert!(placed_as_asked(&Placement::Firecode, None).is_err());
        assert!(placed_as_asked(&Placement::Firecode, Some(&Placement::Firecode)).is_ok());
        assert!(placed_as_asked(&Placement::Host, Some(&Placement::Host)).is_ok());
    }

    /// `needs` is published, and a need nobody can read is refused before any daemon or socket.
    #[test]
    fn a_start_by_needs_is_published_and_a_bad_need_is_refused_first() {
        let listed = list();
        let start = listed["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .find(|t| t["name"] == "leticode_start")
            .expect("leticode_start");
        assert_eq!(
            start["inputSchema"]["properties"]["needs"]["type"],
            "object"
        );
        let b = Bridge::new();
        let e = call(
            &b,
            "leticode_start",
            &json!({ "worktree": "/tmp", "brief": "x", "needs": { "modle": "darwin" } }),
        )
        .expect_err("a need that is not one");
        assert!(
            e.contains("nothing was started") && e.contains("`needs.modle`"),
            "{e}"
        );
    }

    /// A missing or mistyped argument is refused by field name, before anything is sent.
    #[test]
    fn a_missing_argument_names_the_field() {
        let b = Bridge::new();
        let e = call(&b, "leticode_start", &json!({ "worktree": "/tmp" })).expect_err("no brief");
        assert!(e.contains("`brief`"), "{e}");
        let e = call(
            &b,
            "leticode_diff",
            &json!({ "session": "s-1", "full": "yes" }),
        )
        .expect_err("not a boolean");
        assert!(e.contains("`full`"), "{e}");
        // A cursor is a whole number, and a string or a negative one says which field it was
        // rather than being read as zero - a cursor silently read as zero re-sends a ring.
        for bad in [json!(-1), json!("12"), json!(1.5)] {
            let e = call(
                &b,
                "leticode_events",
                &json!({ "session": "s-1", "since": bad }),
            )
            .expect_err("not a whole number");
            assert!(e.contains("`since`"), "{bad}: {e}");
        }
        // The transcript's cursor is the same kind of number, and its `reasoning` flag is a
        // boolean: a client that sent `"true"` would otherwise get the default and be told
        // nothing about it.
        let e = call(
            &b,
            "leticode_transcript",
            &json!({ "session": "s-1", "since": "2" }),
        )
        .expect_err("not a whole number");
        assert!(e.contains("`since`"), "{e}");
        let e = call(
            &b,
            "leticode_transcript",
            &json!({ "session": "s-1", "reasoning": "yes" }),
        )
        .expect_err("not a boolean");
        assert!(e.contains("`reasoning`"), "{e}");
        // And `leticode_mode` names both of its fields, because neither can be defaulted: a
        // point nobody asked for and a session nobody named are two different refusals.
        let e = call(&b, "leticode_mode", &json!({ "session": "s-1" })).expect_err("no mode");
        assert!(e.contains("`mode`"), "{e}");
        let e = call(&b, "leticode_mode", &json!({ "mode": "read-only" })).expect_err("no session");
        assert!(e.contains("`session`"), "{e}");
        // An empty point is refused before anything is sent: it names no point at all.
        let e = b
            .set_mode("s-1", "  ")
            .expect_err("an empty point is not a point");
        assert!(e.contains("`mode` is empty"), "{e}");
    }

    /// A session this bridge does not hold is refused by name, and the refusal says what it
    /// does hold - the caller's next move is one call, not a listing.
    #[test]
    fn an_unknown_session_is_refused_with_what_is_held() {
        // A store of the test's own, or `reclaim`/`ours` read the box's live one and the
        // "holds none" answer comes back with the box's sessions in it.
        let dir = std::env::temp_dir().join(format!("letibot-bridge-holds-{}", std::process::id()));
        let b = Bridge::new().with_names(dir.join("sessions.db"), &dir);
        let e = b.status("s-nope").expect_err("not held");
        assert!(e.contains("s-nope"), "{e}");
        assert!(e.contains("leticode_start"), "{e}");
        // And an empty bridge lists empty, rather than failing: a listing is a question.
        assert_eq!(b.list()["sessions"].as_array().map(|v| v.len()), Some(0));
    }

    /// `leticode_archive` is published with its one required field, and a session this bridge does
    /// not hold is refused by the same door every other verb uses - the map, not a silence.
    #[test]
    fn archiving_a_session_the_bridge_does_not_hold_is_refused_by_name() {
        let tools = list();
        let archive = tools["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .find(|t| t["name"] == "leticode_archive")
            .expect("leticode_archive is published");
        assert_eq!(
            archive["inputSchema"]["required"],
            json!(["session"]),
            "a session is the one field with no default"
        );
        assert!(
            names().contains(&"leticode_archive"),
            "a name in the schema and not in the call table is a tool that fails on every call"
        );
        let b = Bridge::new();
        let e = b.archive("s-nope", "done with it").expect_err("not held");
        assert!(e.contains("s-nope"), "{e}");
        assert!(e.contains("leticode_start"), "{e}");
    }

    /// `gatekeeper` is the review queue's id, not a second spelling of it: the name
    /// resolves to THIS daemon's queue - one session per workspace. An id passes through, and an
    /// empty one is refused rather than read as "whatever the daemon calls current".
    #[test]
    fn the_gatekeeper_name_resolves_to_this_daemons_queue() {
        // The workspace key the caller resolved to find the daemon: `abc123def456` stands for the
        // twelve hex characters `launcher::key` derives from a folder.
        assert_eq!(
            session_name("gatekeeper", "abc123def456").expect("a name"),
            letibot_sessionlog::gatekeeper_session_for_key("abc123def456")
        );
        // And two folders' daemons get two ids, so a review queue is not one string on the box:
        // two daemons appending to one transcript is the corruption the store's append-only trigger then refuses.
        assert_ne!(
            session_name("gatekeeper", "abc123def456").expect("a name"),
            session_name("gatekeeper", "789abc012def").expect("a name")
        );
        assert_eq!(
            session_name(" s-1789 ", "abc123def456").expect("an id"),
            "s-1789"
        );
        let e = session_name("  ", "abc123def456").expect_err("an attach names a session");
        assert!(e.contains("`session` is empty"), "{e}");
        assert!(e.contains("gatekeeper"), "{e}");
    }

    /// The listing row is one line: a status table with a report inside it is a table nobody
    /// reads.
    #[test]
    fn a_listing_row_is_one_line() {
        assert_eq!(
            first_line("\n\n  hello there\nsecond line\n"),
            "hello there"
        );
        assert_eq!(first_line(""), "");
    }

    /// Item 3: a firecode-placed package is collected only when firecode says its work came out.
    /// `extraction: out` collects; a refusal is the collect naming what is missing, never a success.
    #[test]
    fn a_firecode_package_is_collected_only_when_its_work_is_out() {
        let root = letibot_sessionlog::testing::scratch_root()
            .join(format!("fc-collect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let bin = root.join("firecode");
        let write = |body: &str, code: i32| {
            letibot_tools::testing::write_stub(
                &bin,
                &format!("#!/bin/sh\n[ \"$#\" -eq 0 ] && exit 0\necho '{body}'\nexit {code}\n"),
            );
        };
        // `out`: collected, and the answer carries the extraction.
        write(
            "{\"released\":true,\"extraction\":\"out\",\"bytes\":131072}",
            0,
        );
        let ok = firecode_collect_with(&bin, "s-1794").expect("work is out");
        assert_eq!(ok["collected"], true);
        assert_eq!(ok["extraction"], "out");
        assert_eq!(ok["bytes"], 131072);

        // A release that refuses (exit 3) is a refusal to claim: what is missing is the answer.
        write(
            "{\"released\":false,\"reason\":\"its work was never copied out\",\
             \"unextracted\":true,\"hint\":\"firecode extract r1 --bundle b\"}",
            3,
        );
        let why = firecode_collect_with(&bin, "s-1794").expect_err("work never came out");
        assert!(why.contains("NOT collected"), "{why}");
        assert!(why.contains("never copied out"), "{why}");
        assert!(why.contains("firecode extract r1"), "{why}");
    }

    /// `leticode_mode` on a CHILD is the child's own point, and the store's parent edge is the
    /// whole of what makes a subagent a session this seat may speak for: a child whose parent this
    /// bridge does not hold is refused NAMING that parent, and a root keeps the held-session
    /// refusal. What is NOT covered here is the attach itself - that needs a live daemon, and
    /// `crates/bridge/tests/mode_consent.rs` is where a head exists.
    #[test]
    fn a_childs_mode_names_the_parent_that_has_to_hold_it() {
        let dir = letibot_sessionlog::testing::scratch_root()
            .join(format!("sub-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("sessions.db");
        let store = letibot_tokencore::Store::open(&db).expect("a store");
        for (id, parent) in [
            ("s-held", None),
            ("s-held-sub-1", Some("s-held")),
            ("s-other-sub-1", Some("s-other")),
            ("s-rootless", None),
        ] {
            store
                .put_session(&letibot_tokencore::store::SessionRecord {
                    id: id.into(),
                    title: None,
                    model_id: String::new(),
                    dialect_sha: String::new(),
                    workspace_root: dir.display().to_string(),
                    owner: "dead".into(),
                    approvers: Vec::new(),
                    role: None,
                    parent_session_id: parent.map(str::to_string),
                })
                .expect("a row");
        }
        drop(store);
        let b = Bridge::new().with_names(&db, &dir);

        // A child names the session that started it, so the operator learns which hold is missing
        // rather than that the id is unknown.
        let e = b
            .set_mode("s-other-sub-1", "read-only")
            .expect_err("its parent is not held");
        assert!(
            e.contains("`s-other-sub-1` is a subagent of `s-other`"),
            "{e}"
        );
        assert!(e.contains("which this bridge does not hold"), "{e}");

        // And a session with no parent keeps the refusal that names what it does hold.
        let e = b
            .set_mode("s-rootless", "read-only")
            .expect_err("nothing is held");
        assert!(
            e.contains("no session `s-rootless` is held by this bridge"),
            "{e}"
        );
    }

    /// `when` is the same four words a head's `/models <name> <when>` takes. A fifth word is
    /// the caller's mistake and is answered with the list - before the session is looked up, so a
    /// bridge holding nothing still says what is wrong with the CALL.
    #[test]
    fn a_when_word_that_names_no_moment_is_refused_with_the_list() {
        let e = Bridge::new()
            .set_model("s-1", "glm/glm-4.6", Some("sometime"))
            .expect_err("no such moment");
        assert!(e.contains("`when` is `sometime`"), "{e}");
        for w in ModelWhen::WORDS {
            assert!(e.contains(w), "the refusal names `{w}`: {e}");
        }
        assert!(e.contains("leave it out"), "it says the default too: {e}");
    }

    /// The slash decision is about the LINE, so it is made before the session is reached: a refusal
    /// costs no round trip, needs no head, and never names the session it was aimed at.
    #[test]
    fn a_verb_line_is_refused_as_a_verb_and_never_reaches_a_session() {
        let e = Bridge::new()
            .send_because("s-1", "/gate grant adj-1", None, PromptDelivery::Steer)
            .expect_err("a grant is a person's own command");
        assert!(e.contains("runs only `/models`"), "{e}");
        assert!(e.contains("leticode_model"), "it points at the door: {e}");
        assert!(!e.contains("s-1"), "the session was never looked up: {e}");
    }

    /// A package's bound is on its WORK, not on the manager's talk about that work. Four follow-ups
    /// go through and fill nothing; the brief plus two declared items fill the package; the fourth
    /// declared item is what is refused. Counting a follow-up is the bug this row exists to keep out:
    /// three lines of coordinator traffic - a rebase ask, a green check, a fmt fix - would otherwise
    /// shut a manager out of the package it is running.
    #[test]
    fn a_follow_up_fills_nothing_and_only_a_declared_item_is_refused() {
        let b = Bridge::new();
        b.packages.opened("s-1", None);
        for line in [
            "rebase onto origin/main",
            "the check is green",
            "fix fmt before the landing",
            "tell me the tip",
        ] {
            assert!(
                b.refuses_an_item("s-1", None, PromptDelivery::Queue, false)
                    .is_none(),
                "a follow-up is not an item and is never refused: {line}"
            );
        }
        assert_eq!(
            b.packages.peek("s-1").map(|e| e.items),
            Some(1),
            "four follow-ups carried nothing: the brief is still the only item"
        );
        for n in 2..=3 {
            assert!(
                b.refuses_an_item("s-1", None, PromptDelivery::Queue, true)
                    .is_none(),
                "item {n} is within the cap and is taken"
            );
            b.packages.took_item("s-1");
        }
        let e = b
            .refuses_an_item("s-1", None, PromptDelivery::Queue, true)
            .expect("a fourth item is one piece of work too many");
        assert!(matches!(e, ItemRefusal::Full { carried: 3 }), "{e:?}");
        assert!(e.words().contains("this one carries 3"), "{}", e.words());
        // A PERSON's word is not turned away at a full package's door, declared or not: a manager
        // that has filled its package says so to the operator instead of refusing the operator.
        assert!(
            b.refuses_an_item(
                "s-1",
                Some(&letibot_room::PromptBasis::Operator(7)),
                PromptDelivery::Queue,
                true,
            )
            .is_none(),
            "the operator's message is not what the cap is for"
        );
        // And a session this bridge did not open has no entry to be full of, item or no item.
        assert!(
            b.refuses_an_item("s-other", None, PromptDelivery::Queue, true)
                .is_none(),
            "a session the bridge did not open is capped by nothing here"
        );
    }

    /// Which lines are commands. `/models` runs - alone it is the listing, which asks nothing; every
    /// other verb the daemon lists is refused; and a word the daemon does not list is left alone.
    /// Swallowing a prompt is the worse failure, which is why the weight of this test is on the last
    /// four cases and not the first three.
    #[test]
    fn a_line_is_a_command_only_when_the_daemon_lists_the_verb() {
        assert!(
            matches!(
                slash_line("/models glm turn-end"),
                SendLine::Run("models glm turn-end")
            ),
            "the verb line arrives without its slash, as a head's typed line does"
        );
        assert!(matches!(slash_line("/models"), SendLine::Run("models")));
        assert!(matches!(slash_line("/queue approve m-1"), SendLine::Refuse));
        assert!(matches!(slash_line("/gate grant adj-1"), SendLine::Refuse));
        assert!(matches!(
            slash_line("/home/dead/x is broken"),
            SendLine::Prompt
        ));
        assert!(matches!(slash_line("//notes"), SendLine::Prompt));
        assert!(matches!(slash_line("/"), SendLine::Prompt));
        assert!(matches!(slash_line("glm please"), SendLine::Prompt));
    }

    /// A chat's allow-list is the daemon's verbs minus the person's own, and the head-side verbs
    /// are the ones the daemon does not list: the two lists never meet, and nothing on either is
    /// invented.
    #[test]
    fn the_chat_verbs_are_daemon_verbs_and_the_head_verbs_are_not() {
        for verb in CHAT_VERBS {
            assert!(
                letibot_harnessd::slash::VERBS.contains(verb),
                "{verb} is a daemon verb"
            );
        }
        for verb in CHAT_HEAD_VERBS {
            assert!(
                !letibot_harnessd::slash::VERBS.contains(verb),
                "{verb} is head-side"
            );
        }
        for (verb, why) in [
            ("login", "a person's own login"),
            ("logout", "a person's own logout"),
            ("gate", "a grant"),
            ("supervise", "the guard model"),
            ("shadow", "the shadow's door"),
            ("log-level", "the daemon's log"),
            ("restart", "needs the launcher"),
        ] {
            assert!(!CHAT_VERBS.contains(&verb), "{verb} is out: {why}");
            assert!(!CHAT_HEAD_VERBS.contains(&verb), "{verb} is out: {why}");
        }
    }

    /// A package's record is written with its worktree: one change, in the project the registry
    /// says its repository is, on the branch and the base that were cut.
    #[test]
    fn a_package_start_records_its_change() {
        use letibot_tokencore::store::ChangeState;
        let mut env = letibot_testenv::EnvGuard::lock();
        let dir = letibot_testenv::TempDir::new("letibot-package-record");
        let root = dir.path().canonicalize().expect("the scratch");
        let repo = root.join("checkout");
        std::fs::create_dir_all(&repo).unwrap();
        env.set("LETIBOT_GC_ROOT", root.join("gc"))
            .set("XDG_CONFIG_HOME", root.join("config"));
        let git = |args: &[&str]| {
            let out = letibot_testenv::git_in(&repo)
                .args(args)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        std::fs::create_dir_all(root.join("config/letibot")).unwrap();
        std::fs::write(
            root.join("config/letibot/projects.toml"),
            format!(
                "[project.demo]\nfolders = {{ {:?} = {:?} }}\n",
                crate::head_api::seats::seat_host(),
                repo.display().to_string()
            ),
        )
        .unwrap();
        let store_at = root.join("sessions.db");
        let made = package_worktree(
            &store_at,
            &repo.display().to_string(),
            "fix it",
            Some("head"),
            false,
        )
        .expect("the package's worktree");
        let store = crate::store::open(&store_at, "package", None).unwrap();
        let p = store.package(&made.id).unwrap().expect("the record");
        assert_eq!(p.name, "fix-it");
        assert_eq!(p.changes.len(), 1);
        let c = &p.changes[0];
        assert_eq!(c.project, "demo");
        assert_eq!(c.repo, repo.display().to_string());
        let head =
            std::fs::read_to_string(repo.join(".git/worktrees").join(&made.name).join("HEAD"))
                .expect("the worktree's HEAD");
        assert_eq!(head.trim(), format!("ref: refs/heads/{}", c.branch));
        assert_eq!(c.base_sha, made.base_sha);
        assert_eq!(c.state, ChangeState::Briefed);
    }

    /// A project of two repositories on this box owns a change in the second as in the first.
    #[test]
    fn a_change_in_a_projects_second_repo_is_recorded_under_the_project() {
        let mut env = letibot_testenv::EnvGuard::lock();
        let dir = letibot_testenv::TempDir::new("letibot-package-second-repo");
        let root = dir.path().canonicalize().expect("the scratch");
        env.set("LETIBOT_GC_ROOT", root.join("gc"))
            .set("XDG_CONFIG_HOME", root.join("config"));
        let repos = [root.join("first"), root.join("second")];
        for repo in &repos {
            std::fs::create_dir_all(repo).unwrap();
            for args in [
                &["init", "-q"][..],
                &["commit", "-q", "--allow-empty", "-m", "first"],
            ] {
                let out = letibot_testenv::git_in(repo)
                    .args(args)
                    .output()
                    .expect("git runs");
                assert!(out.status.success(), "{args:?}: {out:?}");
            }
        }
        std::fs::create_dir_all(root.join("config/letibot")).unwrap();
        std::fs::write(
            root.join("config/letibot/projects.toml"),
            format!(
                "[project.demo]\nrepos = {{ {:?} = [{:?}, {:?}] }}\n",
                crate::head_api::seats::seat_host(),
                repos[0].display().to_string(),
                repos[1].display().to_string()
            ),
        )
        .unwrap();
        let store_at = root.join("sessions.db");
        for repo in &repos {
            let made = package_worktree(
                &store_at,
                &repo.display().to_string(),
                "fix it",
                Some("head"),
                false,
            )
            .expect("the package's worktree");
            let store = crate::store::open(&store_at, "package", None).unwrap();
            let p = store.package(&made.id).unwrap().expect("the record");
            assert_eq!(p.changes.len(), 1);
            assert_eq!(p.changes[0].project, "demo");
            assert_eq!(p.changes[0].repo, repo.display().to_string());
        }
    }
}
