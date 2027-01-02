//! The process: a socket, a registry of sessions, one worker, and a clean shutdown.
//!
//! ```text
//!   head ──unix socket──> serve ──> Registry ──next_command──> worker ──> Harness::submit
//!                                    │  Hub per session                        │
//!                                    └────────────── events ───────────────────┘
//! ```
//!
//! # One worker over many sessions
//!
//! The loop below is a dispatcher, and every session has a reader of its own
//! ([`Sessions::serve_each_on_its_own_thread`] arms it, `Court` is the shape), because a
//! prompt to the second session must not wait for the first one's three-minute turn.
//!
//! # Why there is no async runtime and no timer
//!
//! The daemon spawns no timer or poll loop for message delivery. [`Hub::take_own_work`] blocks on a condvar until something is pushed and the accept
//! loop blocks on `accept`; a stop arrives on a self-pipe, because a signal handler may
//! `write(2)` but may not take a mutex. One `poll` exists, and only after a signal.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::Registry;
use letibot_sessionlog::server::{ServerHandle, serve_registry, serve_registry_rooted};

use crate::harness::HarnessError;
use letibot_sessionlog::registry::{Work, WorkOrIdle};

use crate::sessions::{Outcome, OutcomeSaid, ReplySink, Sessions};

/// The write end of the self-pipe, for the signal handler. An `AtomicI32` because
/// that is what a handler may touch; `-1` means no handler is installed.
static SIGNAL_FD: AtomicI32 = AtomicI32::new(-1);

/// Signals the handler has seen, and whether the signal thread has woken for the first. A
/// second signal the thread never answered exits from the handler, so a dead or wedged thread
/// cannot leave a daemon that only SIGKILL stops.
static SIGNALS_SEEN: AtomicU32 = AtomicU32::new(0);
static SIGNAL_HEARD: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(sig: libc::c_int) {
    if SIGNALS_SEEN.fetch_add(1, Ordering::SeqCst) >= 1 && !SIGNAL_HEARD.load(Ordering::SeqCst) {
        // On the record first: this exit has no return for anything else to say it.
        crate::start_record::write_raw(crate::start_record::RAW_SECOND_SIGNAL);
        // SAFETY: `_exit` is async-signal-safe and runs no destructors.
        unsafe { libc::_exit(130) };
    }
    let fd = SIGNAL_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        // The NUMBER, not a bare byte: the thread below says which signal it was, and Ctrl-C
        // and a `--stop` read differently to a person looking at the log.
        let byte = [sig as u8];
        // SAFETY: `write` is async-signal-safe and `byte` outlives the call. The result is ignored:
        // a full pipe already means a shutdown is pending.
        unsafe {
            libc::write(fd, byte.as_ptr() as *const libc::c_void, 1);
        }
    }
}

/// How long a one-shot may take to come back from its interrupted turn before it goes
/// anyway. Long enough for the killed command's result and the turn's rows to be written
/// short enough that a person who pressed Ctrl-C is not left wondering.
pub const ONE_SHOT_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a serving daemon's orderly stop may take after the first signal before it exits
/// anyway. The stop itself spends about ten seconds at most (gates, subagent threads).
pub const SERVE_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether a one-shot's last step has returned, set by `cli` the moment its run of steps is over
/// the grace in [`stop_on_signal`] is for a turn that has NOT come back, and a one-shot that spent
/// its own orderly tail would otherwise be killed by its own watchdog, with a false report.
static ONE_SHOT_STEPS_DONE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Say that a one-shot's run of steps is over, so its grace no longer applies.
pub fn one_shot_steps_done() {
    ONE_SHOT_STEPS_DONE.store(true, Ordering::SeqCst);
}

/// The last act before a forced exit: every booted guest comes down and everything a placed session started on a host ends, each line saying where copy-out landed or how many processes went.
/// A forced exit closes no backend, so a VM or placed shell would otherwise outlive the daemon.
fn bring_guests_down() {
    for said in letibot_tools::remote::placements_down() {
        eprintln!("harnessd: {said}");
    }
    for said in letibot_tools::remote::guests_down() {
        eprintln!("harnessd: {said}");
    }
}

/// What one signal does and what a second one does, on its own thread because `Hub::close`
/// takes a mutex and a handler may not. The first names itself and closes the registry
/// which interrupts the turn before it kills the runs holding it
fn stop_on_signal(
    registry: Arc<Registry>,
    fd: std::os::fd::RawFd,
    one_shot: bool,
    marker: Option<std::path::PathBuf>,
) {
    let mut buf = [0u8; 1];
    // Blocks. No timer, no poll: the byte arrives or it does not. An EINTR is not the end.
    loop {
        // SAFETY: `buf` is one valid, writable byte and the length passed is 1.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, 1) };
        if n > 0 {
            break;
        }
        if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return;
    }
    SIGNAL_HEARD.store(true, Ordering::SeqCst);
    let what = match libc::c_int::from(buf[0]) {
        libc::SIGINT => "SIGINT (Ctrl-C)",
        libc::SIGTERM => "SIGTERM",
        _ => "a signal",
    };
    // `letibot --restart` and the reaper leave the marker before their signal; taking it makes
    // this stop keep the host jobs. An older daemon never looks, so the launcher can tell it ended
    // them.
    let restart = marker.is_some_and(|m| std::fs::remove_file(m).is_ok());
    let keeping = if restart {
        ", keeping the host jobs"
    } else {
        ""
    };
    if restart {
        eprintln!(
            "harnessd: {what} with the restart marker - interrupting the turn and stopping, keeping \
             the host jobs for the next daemon; a second one exits now"
        );
    } else {
        eprintln!("harnessd: {what} — interrupting the turn and stopping; a second one exits now");
    }
    // The record names the signal too.
    crate::start_record::say(format!("signal: {what}, stopping{keeping}"));
    // On its own thread: a close that blocks on a wedged session must not keep this one from
    // the grace and the second signal.
    let started = std::time::Instant::now();
    let closing = registry.clone();
    let close = move |r: &Registry| {
        if restart {
            r.close_for_restart()
        } else {
            r.close()
        }
    };
    if std::thread::Builder::new()
        .name("harnessd-close".into())
        .spawn(move || close(&closing))
        .is_err()
    {
        close(&registry);
    }
    loop {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // Polls in slices so the grace expires; the thread dies with the process it belongs to.
        let grace = if one_shot {
            ONE_SHOT_EXIT_GRACE
        } else {
            SERVE_EXIT_GRACE
        };
        let left = grace.saturating_sub(started.elapsed());
        let wait_ms = (left.as_millis().min(200) as i32).max(1);
        // SAFETY: `pfd` is one initialised pollfd and the count passed is 1.
        let ready = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
        if ready > 0 {
            let mut again = [0u8; 1];
            // SAFETY: `again` is one valid, writable byte and the length passed is 1.
            let n = unsafe { libc::read(fd, again.as_mut_ptr() as *mut libc::c_void, 1) };
            if n > 0 {
                eprintln!(
                    "harnessd: a second {} — exiting now (every row the run enders settled is \
                     written; the turn's own rows are not)",
                    if again[0] == libc::SIGTERM as u8 {
                        "SIGTERM"
                    } else {
                        "Ctrl-C"
                    }
                );
                crate::start_record::exiting(130, "a second signal: exiting now");
                bring_guests_down();
                std::process::exit(130);
            }
        }
        if one_shot
            && !ONE_SHOT_STEPS_DONE.load(Ordering::SeqCst)
            && started.elapsed() >= ONE_SHOT_EXIT_GRACE
        {
            eprintln!(
                "harnessd: the turn did not come back within {}s of {what} — exiting anyway; the \
                 store is consistent to the last settled row",
                ONE_SHOT_EXIT_GRACE.as_secs()
            );
            crate::start_record::exiting(130, "the turn did not come back within the grace");
            bring_guests_down();
            std::process::exit(130);
        }
        if !one_shot && started.elapsed() >= SERVE_EXIT_GRACE {
            eprintln!(
                "harnessd: the stop did not finish within {}s of {what} - exiting anyway; the \
                 store is consistent to the last settled row",
                SERVE_EXIT_GRACE.as_secs()
            );
            crate::start_record::exiting(130, "the stop did not finish within its grace");
            bring_guests_down();
            std::process::exit(130);
        }
    }
}

/// The file `letibot --restart` and the reaper leave beside the socket before they signal: the
/// stop it asks for keeps the host jobs ([`Registry::close_for_restart`]).
pub fn restart_marker(socket: &std::path::Path) -> std::path::PathBuf {
    letibot_tools::lifecycle::restart_marker(socket)
}

/// A running daemon.
pub struct Daemon {
    server: ServerHandle,
    /// Kept alive for the life of the daemon: dropping the read end would make the
    /// shutdown thread's `read` return 0 forever.
    _pipe: Option<(OwnedFd, OwnedFd)>,
}

/// Due-at-once idle passes in a row before the next one is spaced by [`SPIN_FLOOR`].
const SPIN_FLOOR_AFTER: u32 = 3;
/// Due-at-once idle passes in a row before the stuck clocks are named in the log, once.
const SPIN_NAMED_AFTER: u32 = 50;
/// The least gap between idle passes once a clock stays due: a work item still wakes the loop
/// at once, so this delays only a clock that was not spent.
const SPIN_FLOOR: std::time::Duration = std::time::Duration::from_millis(200);

impl Daemon {
    /// Bind the socket and start serving every session in `registry`.
    pub fn serve(registry: Arc<Registry>, socket: &std::path::Path) -> io::Result<Daemon> {
        if let Some(parent) = socket.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let server = serve_registry(registry, socket)?;
        Ok(Daemon {
            server,
            _pipe: None,
        })
    }

    /// Bind the socket for a daemon with exactly one session, which is what
    /// `letibot-m1` and the loop test have.
    pub fn serve_one(hub: Arc<Hub>, socket: &std::path::Path) -> io::Result<Daemon> {
        Daemon::serve(Registry::of(hub), socket)
    }

    /// [`Daemon::serve`] with the tree a connection is judged by named instead of this process, for
    /// a test that serves in-process and runs a head as its own child: otherwise the daemon refuses
    /// the child as a tool call. Production never calls this.
    pub fn serve_rooted(
        registry: Arc<Registry>,
        socket: &std::path::Path,
        tree_root: i32,
    ) -> io::Result<Daemon> {
        if let Some(parent) = socket.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let server = serve_registry_rooted(registry, socket, tree_root)?;
        Ok(Daemon {
            server,
            _pipe: None,
        })
    }

    pub fn socket(&self) -> &std::path::Path {
        self.server.path()
    }

    pub fn registry(&self) -> &Arc<Registry> {
        self.server.registry()
    }

    /// Install SIGINT/SIGTERM handlers that close every session. Closing the registry ends
    /// everything else: every hub closes, `next_command` returns `None`, every attached head
    /// wakes with `Closed` and the worker loop falls out.
    pub fn catch_signals(&mut self, one_shot: bool) -> io::Result<()> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `pipe` writes two fds into a two-element array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let (read, write) = (to_owned(fds[0]), to_owned(fds[1]));
        SIGNAL_FD.store(write.as_raw_fd(), Ordering::SeqCst);

        for sig in [libc::SIGINT, libc::SIGTERM] {
            // SAFETY: `on_signal` is `extern "C"` and touches only an atomic and
            // `write(2)`, both of which are permitted in a handler.
            unsafe {
                libc::signal(sig, on_signal as *const () as libc::sighandler_t);
            }
        }
        // A signal MASK survives `exec`, and `letibot-mcp` blocks SIGTERM around the daemons it
        // starts: that daemon's SIGTERM stays pending for ever and only SIGKILL takes it. Unblocked
        // here, after the handlers and before the signal thread, which inherits it.
        unsafe {
            let mut unblock: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut unblock);
            libc::sigaddset(&mut unblock, libc::SIGTERM);
            libc::sigaddset(&mut unblock, libc::SIGINT);
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &unblock, std::ptr::null_mut());
        }

        let registry = self.registry().clone();
        let rfd = read.as_raw_fd();
        let marker = Some(restart_marker(self.socket()));
        std::thread::Builder::new()
            .name("harnessd-signal".into())
            .spawn(move || stop_on_signal(registry, rfd, one_shot, marker))?;
        self._pipe = Some((read, write));
        Ok(())
    }

    /// Run the daemon's own loop until the registry closes. Arming the session threads is the
    /// first thing it does
    pub fn run(
        &self,
        sessions: &mut Sessions<'_>,
        on_reply: impl Fn(&str, OutcomeSaid<'_>) + Send + Sync + 'static,
    ) {
        let sink: ReplySink = Arc::new(on_reply);
        sessions.serve_each_on_its_own_thread(sink.clone());
        // The worker's wait, with the clock as an input: `next_work_until` gives up at a deadline
        // and says so, which is what lets this loop act on a PAUSE and not only on an event. Three
        // clocks feed it and one never stands down
        // Idle passes whose deadline was already due again when the pass ended: a clock nobody
        // spends. Each pass opens the store, so a spun loop is a core; it is bounded and named.
        let mut spun = 0u32;
        loop {
            let mut deadline = sessions.daemon_idle_at();
            let now = std::time::Instant::now();
            if deadline.is_some_and(|d| d <= now) {
                spun = spun.saturating_add(1);
            } else {
                spun = 0;
            }
            if spun == SPIN_NAMED_AFTER {
                let due: Vec<&str> = sessions
                    .idle_clocks()
                    .iter()
                    .filter(|(_, at)| at.is_some_and(|a| a <= now))
                    .map(|(name, _)| *name)
                    .collect();
                eprintln!(
                    "  idle pass spinning: {} due again after every pass; passes are spaced {} ms",
                    if due.is_empty() {
                        "the idle exit's arming".to_string()
                    } else {
                        due.join(", ")
                    },
                    SPIN_FLOOR.as_millis()
                );
            }
            if spun >= SPIN_FLOOR_AFTER {
                deadline = deadline.map(|d| d.max(now + SPIN_FLOOR));
            }
            match self.registry().next_work_until(deadline) {
                // Nothing to do and the deadline is not here yet: the registry never answers
                // this while there is work, and a session with no check armed and no review clock
                // passes `None`, so this arm is reachable only when a clock is actually due.
                WorkOrIdle::Idle => {
                    // The per-session clocks belong to the sessions' own threads: each keeps its plan check
                    // its abandoned-call sweep and its child park THERE, on the one thread that may drive its
                    // harness.
                    if !sessions.each_on_its_own_thread() {
                        // A call nothing will answer is closed out HERE, on the idle pass, and the placement is
                        // the liveness test: the round loop is synchronous, so a round in flight would be holding
                        // this very thread and this line could not run.
                        let pass = std::time::Instant::now();
                        let swept = sessions.sweep_abandoned_calls();
                        crate::instruments::worker_pass("sweep", pass, swept);
                        if swept > 0 {
                            log_info!("  swept {swept} abandoned tool call(s)");
                        }
                        // And the room's reminders, onto the boards this daemon holds: before the plan check
                        // because that check reads the board and a row for an item this session has just released
                        // would otherwise be asked about for a whole window.
                        let pass = std::time::Instant::now();
                        let held = sessions.fill_room_boards();
                        crate::instruments::worker_pass("room", pass, held);
                        // And a seat's question to the person, onto this daemon's main session: a
                        // Claude Code seat has no head of its own, and its board is written by
                        // another process, so this pass is the only clock that notices one.
                        let pass = std::time::Instant::now();
                        let asked = sessions.relay_seat_asks();
                        crate::instruments::worker_pass("seat-ask", pass, asked);
                        if asked > 0 {
                            log_info!("  seat asks -> {asked} card(s) on the main session");
                        }
                        let pass = std::time::Instant::now();
                        let ran = sessions.deliver_due_nags();
                        crate::instruments::worker_pass("todo-check", pass, ran);
                        if ran > 0 {
                            log_info!("  todo check -> {ran} session(s)");
                        }
                        // And the doors' caches: a session waiting past its door's TTL is held open while
                        // the door's own numbers say a keep costs less than the re-prefill it replaces,
                        // and folded while the prefix is still cached where they do not. The keep is no
                        // turn; the fold is a compaction and says so on the hub.
                        let pass = std::time::Instant::now();
                        let kept = sessions.keep_warms_due();
                        crate::instruments::worker_pass("cache", pass, kept);
                        if kept > 0 {
                            log_info!("  cache -> {kept} session(s) kept warm or folded");
                        }
                        // And rolling compaction's chunk summaries, one piece per door, in pauses.
                        let pass = std::time::Instant::now();
                        let rolled = sessions.rolling_due();
                        crate::instruments::worker_pass("rolling", pass, rolled);
                        // And what each session's room pen holds, said to the heads (`N held`). It
                        // rings nothing: a line nothing rang for is a note, and rides the next turn.
                        let pass = std::time::Instant::now();
                        let said = sessions.say_held_rooms();
                        crate::instruments::worker_pass("room-held", pass, said);
                        // And the queue's stuck-row census, on the same idle arm and as a TURN one model call per
                        // interval per project while a row is stuck, because a notice reaches nobody. The clock is
                        // the plan check's, the daemon's clock being the only clock
                        let pass = std::time::Instant::now();
                        let rang = sessions.deliver_due_censuses();
                        crate::instruments::worker_pass("queue-census", pass, rang);
                        if rang > 0 {
                            log_info!("  queue census -> {rang} session(s)");
                        }
                        // And a reopened subagent idle past its window goes back to the store
                        // (`Config::child_park_after`), on this pass for the sweep's reason: no
                        // round is running, so nothing it holds is mid-call.
                        let pass = std::time::Instant::now();
                        let parked = sessions.park_idle_children();
                        crate::instruments::worker_pass("park", pass, parked);
                        if parked > 0 {
                            log_info!("  parked {parked} idle subagent(s) in the store");
                        }
                        // And the rows a stopped turn left in memory, which nothing else drives:
                        // they wait for the next store write, and a restart before it loses them.
                        let pass = std::time::Instant::now();
                        let owed = sessions.persist_owed();
                        crate::instruments::worker_pass("persist", pass, owed);
                        if owed > 0 {
                            log_info!("  stored the rows {owed} session(s) still owed");
                        }
                        // And the plugin tick: the hot-reload poll every two seconds, the panes whose `every_s`
                        // has come round, and the notices a layer owes its session's model. Never inside a turn
                        // so `plugin_tick` starts the gate (which runs `cargo`) on a thread and returns
                        sessions.plugin_tick();
                    }
                    // And a seat's question to the person, onto this daemon's main session: a
                    // Claude Code seat has no head of its own, and its board is written by another
                    // process, so this step is outside the per-session ones above and keeps its own
                    // clock while a seat waits (`Sessions::relay_seat_asks`).
                    let pass = std::time::Instant::now();
                    let asked = sessions.relay_seat_asks();
                    crate::instruments::worker_pass("seat-ask", pass, asked);
                    if asked > 0 {
                        log_info!("  seat asks -> {asked} card(s) on the main session");
                    }
                    // And the reviews this daemon's sessions host, read from the store: the
                    // durable half of the queue's ring, due on its own clock rather than on this
                    // pass's, because this arm is also entered for a nag or a sweep.
                    if sessions.reviews_due() {
                        // The review queue's own SESSION, started once and then nagged like any other
                        match sessions.ensure_gatekeeper() {
                            Ok(true) => eprintln!(
                                "  the review queue is session {} — attach to it and its board is the \
                                 queue",
                                sessions.review_session()
                            ),
                            Ok(false) => {}
                            Err(e) => eprintln!("  the review queue's session did not open: {e}"),
                        }
                        sessions.fill_gatekeeper_board();
                        let relayed = sessions.relay_queue_asks();
                        if relayed > 0 {
                            log_info!("  queue asks -> {relayed} card(s) on the main session");
                        }
                        let pass = std::time::Instant::now();
                        let served = sessions.serve_reviews();
                        crate::instruments::worker_pass("review", pass, served);
                        if served > 0 {
                            log_info!("  reviews -> {served} gatekeeper(s)");
                        }
                    }
                    // And the GitHub reviewer seat: a scope somebody attached is polled for
                    // on its own minute, on a thread of its own - a review is minutes of a
                    // member's work, and this pass is not where that waits.
                    if let Some(github) = self.registry().github()
                        && github.poll_due(letibot_metrics::now_ms())
                    {
                        log_info!("  github -> a poll pass started");
                    }
                    // And the daemon itself goes when nothing has needed it for its window
                    // (`Config::idle_exit_after`), last on the pass so a review or a nag the pass just started
                    // holds it.
                    if let Some(exe) = sessions.exe_replaced_exit_due() {
                        eprintln!(
                            "  {} was rebuilt and nothing holds this daemon - exiting so the next \
                             start runs the new build; every session is in the store",
                            exe.display()
                        );
                        crate::start_record::say(format!(
                            "exit: {} was rebuilt and nothing holds this daemon",
                            exe.display()
                        ));
                        self.registry().close();
                        break;
                    }
                    // A replaced build with only heads attached: re-execute onto it, keeping
                    // the pid and scope. The exec itself waits for the orderly stop below.
                    if let Some((exe, build)) = sessions.reexec_due() {
                        let held = sessions.reexec_sessions();
                        match crate::reexec::plan(&held, &exe, &build) {
                            Some(plan) => {
                                eprintln!(
                                    "  re-executing onto build {build} at {}, reopening {}",
                                    exe.display(),
                                    held.join(", ")
                                );
                                crate::start_record::say(format!(
                                    "exit: re-exec onto build {build}"
                                ));
                                crate::reexec::ask(plan);
                                // The goodbye names the build, so a head holding one of these
                                // sessions knows this is a handover and not a death.
                                self.registry()
                                    .close_for_restart_saying(crate::reexec::notice(&build));
                                break;
                            }
                            None => eprintln!(
                                "  build {build} is installed and this daemon cannot re-execute \
                                 (no session or command line to reopen)"
                            ),
                        }
                    }
                    // A bounded scope near its end: restart at this idle point, jobs kept, and
                    // the bridge reopens what it holds in a fresh scope.
                    //
                    // Past the forcing point this is no longer only an idle-point decision: the
                    // turns were already asked to end at their own round boundary, so a WORKING
                    // package reaches one and leaves under its own power rather than being
                    // SIGTERMed mid-round by the scope's `RuntimeMaxSec`. A daemon whose round never
                    // ends reaches no boundary and is still taken by the bound - that is the wedge
                    // the bound exists for.
                    sessions.ask_turns_to_break_for_age();
                    if let Some(age) = sessions.age_restart_due() {
                        let said = sessions.scope_age_said(age);
                        eprintln!(
                            "  scope is {} min old and nothing runs - restarting so the next start \
                             gets a fresh scope; jobs are kept and every session is in the store",
                            age.as_secs() / 60
                        );
                        crate::start_record::say(format!(
                            "exit: restart, scope {} min old",
                            age.as_secs() / 60
                        ));
                        self.registry().close_for_restart_saying(&said);
                        break;
                    }
                    if sessions.idle_exit_due() {
                        // Two reasons to leave at an idle point: the window ran out, or the last
                        // session this daemon was started for closed. They are different facts and
                        // the log answers different questions about each, so each gets its own.
                        match sessions.exit_said() {
                            Some(why) => {
                                eprintln!("  exiting: {why}; every session is in the store");
                                crate::start_record::say(format!("exit: {why}"));
                            }
                            None => {
                                eprintln!(
                                    "  idle for {} min: no head, turn, job, subagent, monitor or queue work \
                                     — exiting; every session is in the store",
                                    sessions.idle_window().map_or(0, |w| w.as_secs() / 60)
                                );
                                crate::start_record::say(format!(
                                    "exit: idle for {} min, nothing holding the daemon",
                                    sessions.idle_window().map_or(0, |w| w.as_secs() / 60)
                                ));
                            }
                        }
                        self.registry().close();
                        for line in sessions.checkpoint_store() {
                            eprintln!("  {line}");
                        }
                        break;
                    }
                    continue;
                }
                WorkOrIdle::Closed => break,
                WorkOrIdle::Work(work) => match work {
                    // A session was created, by a head's `/new` or by a `--continue` asking for one out of the
                    // store. Opened HERE, on the worker, rather than on the connection thread that asked
                    Work::Open(session_id) => {
                        match sessions.open(&session_id) {
                            // Said on the SESSION and not only on stderr: a worker that could not
                            // open it leaves a head attached to something that will never answer,
                            // and the sentence is the only thing that tells it why.
                            Err(e) => {
                                eprintln!("  {session_id} · not opened: {e}");
                                if let Some(hub) = self.registry().get(&session_id) {
                                    hub.warn(
                                        "open_failed",
                                        format!(
                                            "this session did not open, so nothing will run in \
                                             it: {e}. Nothing of it is lost — its rows are in \
                                             the store, and `letibot --session {session_id}` \
                                             opens it again"
                                        ),
                                    );
                                }
                            }
                            // Already open: the daemon's own first session, whose banner
                            // was printed at startup. Saying it twice would suggest two
                            // resumes happened.
                            Ok(false) => {}
                            Ok(true) => {
                                if let Some(r) = sessions.resume_report(&session_id) {
                                    eprintln!(
                                        "  {session_id} · resumed {} row(s), {} tokens, head {}",
                                        r.rows,
                                        r.tokens,
                                        &r.head[..16.min(r.head.len())]
                                    );
                                    for note in &r.notes {
                                        eprintln!("    note: {note}");
                                    }
                                } else {
                                    eprintln!("  {session_id} · opened, nothing to resume");
                                }
                            }
                        }
                    }
                    Work::Command(session_id, cmd) => {
                        // The sweep is armed BEFORE the turn runs: a turn can end with a tool call nothing
                        // answered, and only an idle pass closes such a call out. `turn_tail::run_turn` arms it
                        // which every door's turn goes through, so a door reached some other way cannot forget it.
                        let at = crate::instruments::Clock::now();
                        let outcome = sessions.dispatch(&session_id, &cmd);
                        crate::instruments::worker_cmd(&session_id, &cmd, at, &outcome);
                        sink(&session_id, OutcomeSaid::Command(&cmd, &outcome));
                    }
                    // The session a head closed is let go of here: the registry entry went on the connection's
                    // thread, and what is left is the harness, its backend and its children, which only
                    // `Sessions::close` knows how to drop.
                    Work::Close(session_id, by) => {
                        let by = crate::stop_cause::into_stop_by(by);
                        match sessions.close(&session_id, by) {
                            Some(said) if said.is_empty() => {
                                eprintln!("  {session_id} · closed; the store keeps its rows")
                            }
                            // A placement's branch and its commit, or why neither came: the operator
                            // has no other way to learn where the work landed.
                            Some(said) => {
                                eprintln!(
                                    "  {session_id} · closed; the store keeps its rows. {said}"
                                )
                            }
                            None => eprintln!(
                                "  {session_id} · closed (it was not open here); the store keeps \
                                 its rows"
                            ),
                        }
                    }
                    Work::Woken(session_id) => {
                        // A monitor fired while nothing was running, served on the worker like everything else and
                        // AFTER every queued command: a head that pressed enter is waiting, and a monitor is not.
                        // `Ignored` is a real and common outcome
                        match sessions.wake(&session_id) {
                            outcome @ Outcome::Replied(_) => {
                                sink(&session_id, OutcomeSaid::Wake(&outcome))
                            }
                            outcome @ Outcome::Failed(_) => {
                                sink(&session_id, OutcomeSaid::Wake(&outcome))
                            }
                            // A wake never compacts, and `Ignored`/`HandedOn` are the two answers
                            // that say nothing happened here: a settlement already taken at a round
                            // boundary, and a session whose own thread was handed it.
                            Outcome::Compacted(_) | Outcome::Ignored | Outcome::HandedOn => {}
                        }
                    }
                },
            }
        }
    }

    /// Stop accepting, wake every head with `Closed`, remove the socket.
    pub fn shutdown(self) {
        self.server.shutdown();
    }
}

/// SAFETY wrapper: turn a raw fd from `pipe(2)` into something `OwnedFd` accepts.
fn to_owned(fd: libc::c_int) -> std::os::fd::OwnedFd {
    // SAFETY: the caller has just created `fd` and transfers ownership here.
    unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) }
}

impl HarnessError {
    /// Whether the daemon should keep serving after this. A failed turn is not a failed daemon
    /// a failed turn is a recorded outcome. Only a setup or store failure ends the process
    /// because the next turn would fail the same way and the rows would stop being written.
    pub fn is_fatal(&self) -> bool {
        matches!(self, HarnessError::Setup(_) | HarnessError::Store(_))
    }
}
