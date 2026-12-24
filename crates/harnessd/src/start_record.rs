//! The start record: what a daemon writes about itself before anything that can fail, and how it
//! ended whenever it ends early. A daemon killed outright leaves the start line and the last step
//! with no end after them, which is itself a fact; the parent that reaped it has the status.
//! One file, one process: [`OPEN`] is how the hook, the handler and the exit paths reach it.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Instant;

/// The record's descriptor once it is open, for a handler that may take no lock: `-1` for none.
static FD: AtomicI32 = AtomicI32::new(-1);

/// The record of this process, once begun.
static OPEN: Mutex<Option<Open>> = Mutex::new(None);

struct Open {
    file: File,
    at: Instant,
}

/// Whether the panic hook is in place: once per process.
static HOOKED: AtomicBool = AtomicBool::new(false);

/// This run's record, armed before anything that can fail and written as soon as the run is
/// known to be a daemon's.
#[derive(Clone, Debug)]
pub struct Record {
    /// The first session's own log directory. `None` when there is none, or when this process
    /// may not write the one there is: a debug build keeps out of the default data directory.
    dir: Option<PathBuf>,
    session: String,
    /// `--session` named the id, so the parser gives the daemon the same one.
    named: bool,
}

/// The session `--session` names on a command line, read as the parser reads it, or `None` when
/// no flag does. Read before the parser runs, so a line the parser refuses has its directory.
pub fn session_on(args: &[String]) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == "--session")
        .map(|w| w[1].as_str())
        .filter(|v| !v.is_empty() && !v.starts_with("--"))
        .map(|v| crate::room::session_named(v).unwrap_or_else(|| v.to_string()))
}

/// Arm this run's record. A line that names its session begins the record at once; one that
/// does not gets an id minted here - the daemon's own, since its log directory is named by it -
/// and begins once it turns out to be a daemon's ([`Record::begun`]).
pub fn arm(args: &[String]) -> Record {
    let named = session_on(args);
    let session = named
        .clone()
        .unwrap_or_else(letibot_sessionlog::registry::new_id);
    // The store doors' rule: a process under test keeps out of the default data directory.
    let dir = letibot_paths::session_logs_dir(&session).filter(|dir| {
        letibot_paths::refusal_at(
            dir,
            letibot_paths::data_dir().as_deref(),
            letibot_paths::refuses_default_store(),
        )
        .is_none()
    });
    let record = Record {
        dir,
        session,
        named: named.is_some(),
    };
    if record.named {
        record.begun(args);
    }
    record
}

impl Record {
    /// The id this daemon's first session has: the one the line named, or the one minted here.
    pub fn session(&self) -> &str {
        &self.session
    }

    /// Whether `--session` named the id.
    pub fn named(&self) -> bool {
        self.named
    }

    /// Begin the record: the directory, the start line and the argv line, the panic hook and the
    /// early signal handlers. Once per process; a record that cannot be written is said on stderr
    /// and the daemon goes on.
    pub fn begun(&self, args: &[String]) {
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        if open.is_some() {
            return;
        }
        let Some(dir) = &self.dir else {
            return;
        };
        // The file is visible before the handlers exist; a stop signal in between would end the
        // daemon with no line. Held pending until `FD` and the handlers are both in place.
        let held = HeldStops::now();
        let file = match open_record(dir) {
            Ok(file) => file,
            Err(e) => {
                eprintln!(
                    "harnessd: no start record in {}: {e} — a daemon that ends early will leave \
                     nothing here to say why",
                    dir.display()
                );
                return;
            }
        };
        FD.store(file.as_raw_fd(), Ordering::SeqCst);
        *open = Some(Open {
            file,
            at: Instant::now(),
        });
        drop(open);
        install_hook();
        catch_early_signals();
        drop(held);
        // SAFETY: `getppid` cannot fail.
        let by = unsafe { libc::getppid() };
        let cwd = std::env::current_dir()
            .map(|c| c.display().to_string())
            .unwrap_or_else(|e| format!("(no working directory: {e})"));
        let exe = std::env::current_exe()
            .map(|e| e.display().to_string())
            .unwrap_or_else(|_| "(not known)".to_string());
        say(format!(
            "start: pid {}, started by {by}, session {}, in {cwd}, exe {exe}",
            std::process::id(),
            self.session
        ));
        say(format!("argv: {}", args.join(" ")));
        seam();
    }

    /// The run has returned: the record says how, and how long the daemon lasted. `Err` is the
    /// refusal `bin/harnessd.rs` prints before it exits 1, in the same words.
    pub fn ended(&self, out: &Result<i32, String>) {
        match out {
            Ok(code) => say(format!("exit {code} after {}", ran_since_start())),
            Err(why) => say(format!(
                "exit 1 after {}: {}",
                ran_since_start(),
                first_line(why)
            )),
        }
    }
}

/// The first line of a refusal, and how many more it has: a record line is one line, and the
/// whole of the refusal is on stderr.
fn first_line(why: &str) -> String {
    let mut lines = why.lines();
    let first = lines.next().unwrap_or_default();
    let more = lines.count();
    if more == 0 {
        first.to_string()
    } else {
        format!("{first} (+{more} lines, on stderr)")
    }
}

/// `<logs root>/<session>/` is the session's own log directory, made here before any record
/// stream needs it.
fn open_record(dir: &std::path::Path) -> std::io::Result<File> {
    std::fs::create_dir_all(dir)?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(letibot_paths::START_RECORD))
}

/// One line on the record, stamped. Nothing while no record is begun.
pub fn say(line: impl std::fmt::Display) {
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(open) = open.as_mut() else {
        return;
    };
    let _ = writeln!(open.file, "{} {line}", letibot_flowy::seat::rfc3339_now());
}

/// A step of the start: the last one on the record is where a daemon that was killed outright
/// was when it died.
pub fn step(what: impl std::fmt::Display) {
    say(format!("step: {what}"));
}

/// The daemon ends here by its own hand, where `std::process::exit` has no return for
/// [`Record::ended`] to see.
pub fn exiting(code: i32, why: impl std::fmt::Display) {
    say(format!("exit {code} after {}: {why}", ran_since_start()));
}

fn ran_since_start() -> String {
    let open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    open.as_ref().map(ran).unwrap_or_default()
}

/// `0.0s`, `6.4s`, `2m 3s`, `1h 2m`.
fn ran(since: &Open) -> String {
    let secs = since.at.elapsed().as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let secs = secs as u64;
        let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
        if h > 0 {
            format!("{h}h {m}m")
        } else {
            format!("{m}m {s}s")
        }
    }
}

/// `line` on the record as it is, for a signal handler: `write(2)` and nothing else - no lock,
/// no clock, no allocation.
pub fn write_raw(line: &[u8]) {
    write_all(FD.load(Ordering::SeqCst), line);
}

/// The whole of `line`, or a stop at the first error that is not EINTR: a handler's write.
fn write_all(fd: libc::c_int, line: &[u8]) {
    let mut at = 0;
    while at < line.len() {
        // SAFETY: `line[at..]` is one valid buffer and the count passed is its length.
        let n = unsafe {
            libc::write(
                fd,
                line[at..].as_ptr() as *const libc::c_void,
                line.len() - at,
            )
        };
        if n < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        at += n as usize;
    }
}

/// A fixed line with no stamp: a handler formats nothing, and the line above it has the time
/// the daemon got to.
const EARLY_SIGTERM: &[u8] =
    b"\nsignal SIGTERM before the stop handlers were installed: the daemon ended by it\n";
const EARLY_SIGINT: &[u8] =
    b"\nsignal SIGINT before the stop handlers were installed: the daemon ended by it\n";

extern "C" fn early_signal(sig: libc::c_int) {
    write_all(
        FD.load(Ordering::SeqCst),
        if sig == libc::SIGINT {
            EARLY_SIGINT
        } else {
            EARLY_SIGTERM
        },
    );
    // SAFETY: `signal` and `raise` are async-signal-safe, and the default action is what the
    // signal meant before this handler: the daemon ends by the signal, the line already written.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// The line a second signal writes before its own `_exit`, from a handler (`daemon::on_signal`).
pub const RAW_SECOND_SIGNAL: &[u8] =
    b"\na second signal before the stop thread answered: _exit(130), nothing settled\n";

/// SIGINT and SIGTERM blocked on this thread until dropped, then the mask as it was: a mask
/// inherited with them blocked stays blocked (`Daemon::catch_signals` lifts it).
struct HeldStops(libc::sigset_t);

impl HeldStops {
    fn now() -> HeldStops {
        // SAFETY: both sets live on this stack frame and `pthread_sigmask` only reads and writes
        // them and this thread's mask.
        unsafe {
            let mut stops: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut stops);
            libc::sigaddset(&mut stops, libc::SIGINT);
            libc::sigaddset(&mut stops, libc::SIGTERM);
            let mut was: libc::sigset_t = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, &stops, &mut was);
            HeldStops(was)
        }
    }
}

impl Drop for HeldStops {
    fn drop(&mut self) {
        // SAFETY: the mask saved by `now`, restored on the same thread.
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut());
        }
    }
}

/// Until `Daemon::catch_signals` installs the stop handlers, a signal would end the daemon
/// with a word to nobody.
fn catch_early_signals() {
    for sig in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: `early_signal` is `extern "C"` and touches one atomic and `write(2)`.
        unsafe {
            libc::signal(sig, early_signal as *const () as libc::sighandler_t);
        }
    }
}

/// A debug build's seam: with the variable set the daemon panics the moment its record is begun,
/// which is how `tests/start_record.rs` proves a panic is on the record. A release build has no
/// such door: every `LETIBOT_*` variable reaches each command a session spawns.
pub const SEAM: &str = "LETIBOT_START_RECORD_PANIC";

/// What the seam's panic says.
pub const SEAM_PANIC: &str = "a panic forced at the start, by the start record's own seam";

fn seam() {
    if cfg!(debug_assertions) && std::env::var_os(SEAM).is_some() {
        panic!("{SEAM_PANIC}");
    }
}

/// The message, where, and on which thread: a panic on a thread of its own ends that thread and
/// not the daemon, and the record must not read as the daemon's end.
fn panicked(info: &std::panic::PanicHookInfo<'_>) {
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic whose message is not text".to_string());
    let at = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "not known".to_string());
    let thread = std::thread::current();
    say(format!(
        "panic: {message}, at {at}, on thread `{}`",
        thread.name().unwrap_or("unnamed")
    ));
}

/// Over the default hook: stderr still has what it always had. Nothing in it may panic.
fn install_hook() {
    if HOOKED.swap(true, Ordering::SeqCst) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        panicked(info);
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = letibot_sessionlog::testing::scratch(&format!("letibot-start-record-{tag}"));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        dir
    }

    /// A record of this process's own, in a scratch directory.
    fn a_record(dir: &std::path::Path) -> Record {
        Record {
            dir: Some(dir.to_path_buf()),
            session: "s-unit".into(),
            named: true,
        }
    }

    fn the_record(dir: &std::path::Path) -> String {
        std::fs::read_to_string(dir.join(letibot_paths::START_RECORD)).expect("the record")
    }

    /// The process has ONE record, so these tests take one lock and each start from none.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        let lock = ONE.lock().unwrap_or_else(|e| e.into_inner());
        *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        FD.store(-1, Ordering::SeqCst);
        lock
    }

    /// The word after the flag, a derived name through its derivation; another flag or nothing
    /// names no session.
    #[test]
    fn the_session_is_the_word_after_the_flag_as_the_parser_reads_it() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            session_on(&args(&["--session", "s-1"])).as_deref(),
            Some("s-1")
        );
        assert_eq!(
            session_on(&args(&["--store", "/x", "--session", "s-2"])).as_deref(),
            Some("s-2")
        );
        let host = crate::room::session_named("host").expect("the box's own agent is derivable");
        assert_eq!(session_on(&args(&["--session", "host"])), Some(host));
        assert_eq!(session_on(&args(&["--prompt", "hi"])), None);
        assert_eq!(session_on(&args(&["--session"])), None);
        assert_eq!(session_on(&args(&["--session", ""])), None);
        assert_eq!(session_on(&args(&["--session", "--bash"])), None);
    }

    /// Begun once: the pid and the session, the first call's argv, and how the run returned.
    #[test]
    fn a_begun_record_names_the_process_and_how_the_run_ended() {
        let _alone = alone();
        let dir = scratch("begun");
        let record = a_record(&dir);
        record.begun(&["--workspace".to_string(), "/w".to_string()]);
        record.begun(&["twice".to_string()]);
        let text = the_record(&dir);
        assert_eq!(
            text.lines().filter(|l| l.contains("start: pid ")).count(),
            1,
            "begun once:\n{text}"
        );
        assert!(
            text.contains(&format!("start: pid {},", std::process::id()))
                && text.contains("session s-unit,"),
            "{text}"
        );
        let argv: Vec<&str> = text.lines().filter(|l| l.contains("argv: ")).collect();
        assert_eq!(
            argv.len(),
            1,
            "the first call's argv, not the second's:\n{text}"
        );
        assert!(argv[0].contains("argv: --workspace /w"), "{text}");
        step("binding the socket");
        record.ended(&Err("a refusal".to_string()));
        let lines: Vec<String> = the_record(&dir).lines().map(str::to_string).collect();
        let last = lines.last().expect("a line");
        assert!(
            last.contains(" exit 1 after ") && last.ends_with(": a refusal"),
            "{last}"
        );
        assert!(
            lines[..lines.len() - 1]
                .iter()
                .any(|l| l.ends_with(" step: binding the socket")),
            "{lines:?}"
        );
        // A refusal of many lines is one: the cause, and how much more is on stderr.
        record.ended(&Err(
            "unknown argument --bogus\nusage line\nmore usage".to_string()
        ));
        let last = the_record(&dir).lines().last().expect("a line").to_string();
        assert!(
            last.ends_with(": unknown argument --bogus (+2 lines, on stderr)"),
            "{last}"
        );
        record.ended(&Ok(0));
        let last = the_record(&dir).lines().last().expect("a line").to_string();
        assert!(last.contains(" exit 0 after "), "{last}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A record with nowhere to be is no record: nothing is made and nothing fails.
    #[test]
    fn a_record_with_no_directory_writes_nothing() {
        let _alone = alone();
        let record = Record {
            dir: None,
            session: "s-nowhere".into(),
            named: true,
        };
        record.begun(&[]);
        step("nothing");
        record.ended(&Ok(0));
        exiting(130, "a test");
        write_raw(b"nothing\n");
        assert!(OPEN.lock().unwrap_or_else(|e| e.into_inner()).is_none());
    }

    /// With where it was and on which thread.
    #[test]
    fn a_panic_is_on_the_record_with_where_it_was() {
        let _alone = alone();
        let dir = scratch("panic");
        a_record(&dir).begun(&[]);
        install_hook();
        let here = std::thread::current();
        let thread = here.name().unwrap_or("unnamed").to_string();
        let caught = std::panic::catch_unwind(|| panic!("unit: a forced panic"));
        assert!(caught.is_err(), "the unwind happened");
        let text = the_record(&dir);
        let line = text
            .lines()
            .find(|l| l.contains("panic: "))
            .unwrap_or_else(|| panic!("no panic line:\n{text}"));
        assert!(
            line.contains("panic: unit: a forced panic, at ")
                && line.contains("start_record.rs")
                && line.ends_with(&format!(", on thread `{thread}`")),
            "{line}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole line, and nothing to a closed descriptor.
    #[test]
    fn a_raw_line_is_written_whole_and_nothing_goes_to_no_descriptor() {
        let _alone = alone();
        let dir = scratch("raw");
        a_record(&dir).begun(&[]);
        let len = || {
            std::fs::metadata(dir.join(letibot_paths::START_RECORD))
                .expect("the record")
                .len()
        };
        let before = len();
        write_raw(RAW_SECOND_SIGNAL);
        assert_eq!(len(), before + RAW_SECOND_SIGNAL.len() as u64);
        let saved = FD.swap(-1, Ordering::SeqCst);
        write_raw(b"nothing\n");
        FD.store(saved, Ordering::SeqCst);
        assert_eq!(len(), before + RAW_SECOND_SIGNAL.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_span_is_in_the_units_a_reader_cares_about() {
        let at = |secs: f64| Open {
            file: OpenOptions::new()
                .write(true)
                .open("/dev/null")
                .expect("/dev/null"),
            at: Instant::now() - std::time::Duration::from_secs_f64(secs),
        };
        assert_eq!(ran(&at(0.0)), "0.0s");
        assert_eq!(ran(&at(6.4)), "6.4s");
        assert_eq!(ran(&at(123.0)), "2m 3s");
        assert_eq!(ran(&at(3720.0)), "1h 2m");
    }
}
