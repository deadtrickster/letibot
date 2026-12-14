//! A session's whole daemon, on another machine - and back (`docs/remote-hosts.md`).
//!
//! One move with a source and a destination, and `local` is an endpoint like any other.
//!
//! ```text
//!   letibot --migrate SESSION --to lab2x1     laptop  -> lab2x1
//!   letibot --migrate SESSION --to local      lab2x1  -> laptop
//!   letibot --migrate SESSION --to lubuntu1   lab2x1  -> lubuntu1   (relayed through here)
//! ```
//!
//! # What moves, and why it is four things
//!
//! | what | how |
//! |---|---|
//! | the session | the store's rows, out of `letibot_tokencore::store::transfer` into a file, carried, and read in - with the same hash-chain check a resume makes |
//! | the tree | three ways, by what the workspace IS: `git` bundles the source checkout's `HEAD` and clones it on the far side onto a branch `remote/<short id>` (nothing uncommitted is carried, and the list of what was left behind is printed); `rsync` copies a plain folder that is no repository; `there` copies nothing, because the folder is already on that box |
//! | the daemon | `harnessd --session ID` on the destination, built there from a bundle of this tree at this commit (`cargo build --release --offline`) |
//! | the socket | `ssh -N -L <local>:<remote>`, recorded beside the launcher's own daemon records so a head finds it where it finds any daemon |
//!
//! # Exactly one copy is live, and the marker says which
//!
//! A move does not delete the source: it marks it - `session.lives_on` - with the name of the
//! endpoint holding the live copy, so `--sessions` says *lives on lab2x1 since …* rather than
//! offering a conversation nobody is appending to. The local store is the index of record:
//! every move rewrites the row here too, whatever hop the session took, because this is where
//! the operator's `--sessions` and `--continue` are typed. That is what makes `lab2x1 ->
//! lubuntu1` possible at all - the row here names lab2x1, so that is where the live copy is read
//! from.
//!
//! # A still copy, and the two ways of making one
//!
//! Step one is quiesce: attach to the session's daemon and wait until
//! [`Activity`](letibot_sessionlog::activity::Activity) is quiet - nothing in flight, nothing
//! owed, no monitor about to fire. A session stopped on a card is refused rather than waited
//! out: the only thing that would clear it is a person, and a verb that silently waited for one
//! would look like a hang.
//!
//! Then the source is shut, and which verb that is depends on a real difference rather than on
//! taste: a host's daemon was started by a move, serves exactly this session, and is stopped
//! (`Stop`); a local daemon serves the operator's other conversations, so only this session
//! is closed (`CloseSession`, protocol 53). After that nothing can append and the export is the
//! last word.
//!
//! # Host to host is relayed through here
//!
//! `A -> B` reads A's rows over ssh into a file on this box and writes that file to B. A direct
//! A→B pipe would be one connection fewer and one more thing that can fail where neither store's
//! refusals can describe it; the relay costs a temp file and buys the same verification at both
//! ends. The tree is relayed the same way, for the same reason.
//!
//! # Remote tools are a different thing
//!
//! Remote sessions run a session's TOOLS on a host with the daemon staying here; this moves the
//! daemon. They share `hosts.toml` and the git layout `root/<repo>/<short id>` - which is a
//! placement, and a folder moved with `--tree rsync` or `--tree there` does not live in it: the
//! workspace stays at the path its operator keeps it at, on both boxes.

use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use letibot_metrics::now_ms;
use letibot_sessionlog::activity::Activity;
use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, NOTE_SESSION_CLOSED, ServerFrame};
use letibot_tokencore::store::split::{LEGACY_FILE, PROJECTS_DIR, SHARED_FILE};
use letibot_tokencore::store::{ImportInto, SessionTransfer, Store};
// One `hosts.toml` reader and one ssh argv, shared with remote sessions: a migration reads
// about a host only what `crates/tools` reads about it.
use letibot_tools::remote::{Host, Hosts, Paths, Ssh};
use letibot_tools::rpc::{Outcome, Retried};

use letibot_bridge::daemon as bridge_daemon;
use letibot_bridge::exe_stamp;

/// The name `local` has in this vocabulary - it is an endpoint like any other, and the marker
/// column spells it the way a host is spelled.
pub const LOCAL: &str = "local";

/// How long a move waits for a session to go quiet before refusing. A minute: a tool call or
/// a model round can be long. Past it the operator is told what the session is still waiting on,
/// rather than being left with a verb that never returns.
pub const QUIESCE_PATIENCE: Duration = Duration::from_secs(60);

/// How long the far side's `cargo build` is given, when the operator does not say. Thirty
/// minutes: every other step on a host belongs inside `STEP_BOUND`, while a cold `cargo build
/// --release` of this tree is tens of minutes. `--build-timeout SECS` is the door for more, and
/// it is also the bound on a folder copy ([`Tree::Rsync`]), which is the other step whose length
/// is the machine's and the link's rather than ours.
pub const BUILD_BOUND: Duration = Duration::from_secs(30 * 60);

/// How often a running build says the last thing it said. Ten seconds: long enough not to fill a
/// scrollback, short enough that a person watching a move can tell *still working* from *wedged*.
const BUILD_PROGRESS: Duration = Duration::from_secs(10);

// --- hosts.toml -----------------------------------------------------------------------------
// Read by `letibot_tools::remote::Hosts`: one file read one way on this box, whether it is a
// session's tools or its daemon that goes to the host.

// -------------------------------------------------------------------------------------------
// An endpoint: a store, a checkout and a daemon, reached directly or over ssh
// -------------------------------------------------------------------------------------------

/// One place a session can live. `local` is this box; anything else is a host from
/// `hosts.toml`. Every step below is written ONCE against this type, which is what makes host to
/// host the same code path. The ssh is `letibot_tools::remote::Ssh` - one policy in this tree.
#[derive(Debug, Clone)]
pub struct Endpoint {
    /// `local`, or the host's table name - the spelling the marker column stores.
    pub name: String,
    /// `None` for this box.
    pub ssh: Option<Ssh>,
    /// The store's path, as spelled on that box: absolute here, and on a host a path inside
    /// `root` that this process never opens directly. For a host this is its OWN data directory
    /// - the store that box's daemons, launcher and `letibot --session ID` all read.
    pub store: String,
    /// Every store a READ on that box may answer from, in order: `store` first, then
    /// `{root}/.letibot/sessions.db` when that file is there - what this verb wrote until it was
    /// shown to be a store nothing on the box opens. A candidate to read and never one to write,
    /// so a session an older build parked there can still come home. Empty for a local endpoint.
    pub read_stores: Vec<String>,
    /// `root`, resolved to an absolute path on that box. Empty for local, whose checkouts are
    /// wherever the operator made them.
    pub root: String,
    /// Where the move runs this endpoint's `harnessd` and `letibot-multi`: `None` for the build
    /// the move makes in the migration root, `Some(dir)` for the host's own installed one when
    /// it is this build ([`Move::ensure_build`]). Only a step that RUNS a program reads it, and
    /// it is resolved before the first one, because a host that already has this build has no
    /// reason to compile it a second time.
    pub bin: Option<String>,
}

impl Endpoint {
    pub fn is_local(&self) -> bool {
        self.ssh.is_none()
    }

    /// The stores a read on this endpoint may answer from, in the order to try them. Never empty:
    /// a endpoint that named no list is asked about its own store alone.
    pub fn read_list(&self) -> Vec<String> {
        if self.read_stores.is_empty() {
            return vec![self.store.clone()];
        }
        self.read_stores.clone()
    }

    /// The ssh destination, `user@hostname`.
    fn target(&self) -> String {
        self.ssh
            .as_ref()
            .expect("only a host is ssh'd to")
            .destination()
    }

    /// The daemon's unix socket on that box. For a host it is inside the migration root and
    /// named by the session, because a moved session's daemon serves exactly that session.
    pub fn daemon_socket(&self, session: &str) -> String {
        assert!(
            !self.is_local(),
            "a local daemon's socket is its checkout's"
        );
        format!("{}/.letibot/{session}.sock", self.root)
    }

    /// The socket the session's daemon listens on, for either kind of endpoint. A local
    /// daemon is the folder's - `<rundir>/<key(workspace)>.sock`, `bridge::daemon`'s rule, so
    /// the workspace is an argument here and not a lookup.
    pub fn daemon_socket_for(&self, session: &str, workspace: &str) -> String {
        if self.is_local() {
            // One spelling of a socket's name: the key is the bridge's, because a second
            // derivation here names a path no daemon ever bound.
            return bridge_daemon::rundir()
                .join(format!("{}.sock", bridge_daemon::key(Path::new(workspace))))
                .display()
                .to_string();
        }
        self.daemon_socket(session)
    }

    /// The binary directory a move builds on this endpoint.
    pub fn bin_dir(&self) -> String {
        format!("{}/.letibot/bin", self.root)
    }

    /// The directory the move runs `harnessd` and `letibot-multi` from: the host's installed one
    /// when it is this build, else the one this verb builds.
    pub fn harness_dir(&self) -> String {
        self.bin.clone().unwrap_or_else(|| self.bin_dir())
    }

    /// A command that runs `script` on this endpoint, with stdio as the caller sets it. The
    /// script is one argv element, so everything it names goes through [`sh_quote`], and it is
    /// wrapped by [`Ssh::remote_command`] - the host's `path`, login shell and `mise exec`.
    fn command(&self, script: &str) -> Command {
        if self.is_local() {
            let mut c = Command::new("sh");
            c.arg("-c").arg(script);
            return c;
        }
        let ssh = self.ssh.as_ref().expect("only a host is ssh'd to");
        let mut c = Command::new(ssh.program());
        c.args(ssh.argv(&ssh.remote_command(script)));
        c
    }

    /// Run a shell script and capture it, inside its own bound - [`STEP_BOUND`] on this box's
    /// clock, because a verb whose next step is a 226 MB export must not sit on a host that stopped
    /// answering.
    fn run(&self, script: &str) -> Result<std::process::Output, String> {
        self.run_classed(script, Retried::Never, letibot_tools::remote::STEP_BOUND)
    }

    /// [`Endpoint::run`] for a step that cannot have changed anything: asked once more when the
    /// first attempt does not answer ([`Retried::Once`] - the rule the backend follows, applied
    /// here so the two callers of an ssh call retry by the same class).
    fn read_step(&self, script: &str) -> Result<String, String> {
        let out = self.run_classed(script, Retried::Once, letibot_tools::remote::STEP_BOUND)?;
        if !out.status.success() {
            return Err(format!(
                "`{}` on {} failed: {}",
                first_line(script),
                self.name,
                tail(&String::from_utf8_lossy(&out.stderr))
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// [`Endpoint::run`] requiring success, with stdout as text.
    fn run_ok(&self, script: &str) -> Result<String, String> {
        self.run_ok_within(script, letibot_tools::remote::STEP_BOUND)
    }

    /// [`Endpoint::run_ok`] with a bound of its own - the build gets minutes, not seconds.
    fn run_ok_within(&self, script: &str, within: Duration) -> Result<String, String> {
        let out = self.run_classed(script, Retried::Never, within)?;
        if !out.status.success() {
            return Err(format!(
                "`{}` on {} failed: {}",
                first_line(script),
                self.name,
                tail(&String::from_utf8_lossy(&out.stderr))
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// One script on this endpoint, bounded, recorded, and inside the breaker - rules 5, 7 and
    /// the retry class. Here rather than at the call sites because a caller that has to remember
    /// them is a caller that will forget one, and this module has twelve call sites.
    fn run_classed(
        &self,
        script: &str,
        retry: Retried,
        within: Duration,
    ) -> Result<std::process::Output, String> {
        let step = first_line(script).to_string();
        let host = &self.name;
        let mut attempt = 0;
        loop {
            attempt += 1;
            // A local endpoint is not a connection and has no breaker: `local` failing is this
            // box's own state, which no cooldown improves.
            let pass = match &self.ssh {
                Some(_) => letibot_tools::rpc::before(host)?,
                None => letibot_tools::rpc::Pass { probe: false },
            };
            let command = self.command(script);
            let program = PathBuf::from(command.get_program());
            let args: Vec<String> = command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let began = Instant::now();
            let ended = letibot_tools::rpc::run_bounded(&program, &args, within);
            let took = began.elapsed();
            // One retry, and only for a step that cannot have changed anything.
            let again = retry == Retried::Once && attempt == 1;
            let lost = match ended {
                letibot_tools::rpc::Ended::Unstartable(e) => {
                    letibot_tools::rpc::record(host, &step, took, Outcome::Unknown);
                    letibot_tools::rpc::after(host, pass, false);
                    return Err(format!("{e} on {host}"));
                }
                letibot_tools::rpc::Ended::TimedOut => {
                    letibot_tools::rpc::record(host, &step, took, Outcome::TimedOut);
                    letibot_tools::rpc::after(host, pass, false);
                    format!(
                        "`{step}` on {host} got no answer within {} s: it was killed rather than \
                         waited on, so nothing here is waiting on that machine any more.",
                        within.as_secs()
                    )
                }
                letibot_tools::rpc::Ended::Answered(out) => {
                    // ssh's own failure is 255 with nothing from the command. Of those, a
                    // REFUSAL is definite - the machine answered and will go on answering the
                    // same way - and the rest are lost connections.
                    let dropped = out.status.code() == Some(255) && out.stdout.is_empty();
                    if !dropped {
                        letibot_tools::rpc::record(host, &step, took, Outcome::Ok);
                        letibot_tools::rpc::after(host, pass, true);
                        return Ok(out);
                    }
                    if let Some(ssh) = &self.ssh
                        && let Some(refusal) = ssh.refusal(&step, &out.stderr)
                    {
                        // Definite, so it is never retried and never opens the breaker.
                        letibot_tools::rpc::record(host, &step, took, Outcome::Refused);
                        letibot_tools::rpc::after(host, pass, true);
                        return Err(refusal);
                    }
                    letibot_tools::rpc::record(host, &step, took, Outcome::Dropped);
                    letibot_tools::rpc::after(host, pass, false);
                    format!(
                        "`{step}` on {host} lost the connection before it answered ({}). What it \
                         did is unknown — check before doing it again.",
                        tail(&String::from_utf8_lossy(&out.stderr))
                    )
                }
            };
            if again {
                continue;
            }
            return Err(lost);
        }
    }

    /// Write a local file's bytes to `path` on this endpoint, streamed: a bundle runs to
    /// hundreds of megabytes and does not belong in memory. Base64 on stdin, decoded on the far
    /// side - no scp, no second protocol, and nothing shaped like a path inside the data.
    fn write_from(&self, local: &Path, path: &str) -> Result<(), String> {
        if self.is_local() {
            return std::fs::copy(local, path)
                .map(|_| ())
                .map_err(|e| format!("writing {path}: {e}"));
        }
        let quoted = sh_quote(path)?;
        let input =
            std::fs::File::open(local).map_err(|e| format!("opening {}: {e}", local.display()))?;
        let began = Instant::now();
        let mut child = self
            .command(&format!("base64 -d > {quoted}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("writing to {}: {e}", self.name))?;
        let stdin = child.stdin.take().expect("piped");
        let mut encoder = Command::new("base64")
            .stdin(Stdio::from(input))
            .stdout(Stdio::from(stdin))
            .spawn()
            .map_err(|e| format!("base64: {e}"))?;
        // The bound comes first, the join second. `encoder.wait()` blocks until the encoder has
        // written every byte into the ssh's stdin, so waiting for it before the deadline check is
        // how a hang gets in front of the rule that forbids one.
        let bounded = self.await_within(&mut child, "the write", letibot_tools::remote::GIT_BOUND);
        let _ = encoder.wait();
        let out = child
            .wait_with_output()
            .map_err(|e| format!("finishing the write to {}: {e}", self.name))?;
        letibot_tools::rpc::record(
            &self.name,
            "writing a file there",
            began.elapsed(),
            if bounded.is_err() {
                Outcome::TimedOut
            } else {
                Outcome::Ok
            },
        );
        bounded?;
        if !out.status.success() {
            return Err(format!(
                "writing {path} on {}: {}",
                self.name,
                tail(&String::from_utf8_lossy(&out.stderr))
            ));
        }
        Ok(())
    }

    /// Read `path` on this endpoint into a local file, streamed.
    fn read_to(&self, path: &str, local: &Path) -> Result<(), String> {
        if self.is_local() {
            return std::fs::copy(path, local)
                .map(|_| ())
                .map_err(|e| format!("reading {path}: {e}"));
        }
        let quoted = sh_quote(path)?;
        // Into a `.part` file, then renamed over `local`. A caller can hand the same path for
        // both ends - a bundle made on the source and pulled back through a temp file named the
        // same - and creating `local` first would truncate the very file being read.
        let part = local.with_extension("part");
        let out_file = std::fs::File::create(&part)
            .map_err(|e| format!("creating {}: {e}", part.display()))?;
        let began = Instant::now();
        let mut child = self
            // `base64 < file`, not `base64 file` - BSD's base64 (a Mac, and a Mac is one of
            // the two ends of a move) takes no file argument at all.
            .command(&format!("base64 < {quoted}"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("reading {path} from {}: {e}", self.name))?;
        let stdout = child.stdout.take().expect("piped");
        let mut decoder = Command::new("base64")
            .arg("-d")
            .stdin(Stdio::from(stdout))
            .stdout(Stdio::from(out_file))
            .spawn()
            .map_err(|e| format!("base64 -d: {e}"))?;
        // The bound first, the joins second: see [`Endpoint::write_from`].
        let bounded = self.await_within(&mut child, "the read", letibot_tools::remote::GIT_BOUND);
        let _ = decoder.wait();
        let out = child
            .wait_with_output()
            .map_err(|e| format!("finishing the read from {}: {e}", self.name))?;
        letibot_tools::rpc::record(
            &self.name,
            "reading a file there",
            began.elapsed(),
            if bounded.is_err() {
                Outcome::TimedOut
            } else {
                Outcome::Ok
            },
        );
        bounded?;
        if !out.status.success() {
            let _ = std::fs::remove_file(&part);
            return Err(format!(
                "reading {path} on {}: {}",
                self.name,
                tail(&String::from_utf8_lossy(&out.stderr))
            ));
        }
        std::fs::rename(&part, local).map_err(|e| format!("{}: {e}", local.display()))?;
        Ok(())
    }

    /// Wait for a streamed transfer, or kill it at the deadline. Pipes are not
    /// [`letibot_tools::rpc::run_bounded`]'s shape, but this is still an ssh connection to another
    /// machine, and a transfer nobody bounds is the hang the contract's rule 1 is about.
    fn await_within(
        &self,
        child: &mut std::process::Child,
        what: &str,
        within: Duration,
    ) -> Result<(), String> {
        let began = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return Ok(()),
                Ok(None) if began.elapsed() >= within => {
                    // The group, not the child: a killed `ssh` leaves the local `base64` writing
                    // into a pipe nobody reads, and this side then waits for it.
                    let _ = Command::new("kill")
                        .args(["-KILL", &format!("-{}", child.id())])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "{what} on {} got no answer within {} s: it was killed rather than waited \
                         on. Nothing here is waiting on that machine any more.",
                        self.name,
                        within.as_secs()
                    ));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{what} on {}: {e}", self.name));
                }
            }
        }
    }

    /// Start an ssh of ours that outlives this command. A forward has to be here an hour
    /// later, when a head attaches from another terminal, so the child is left running: it ends
    /// when its ssh does, and that is a fact about a socket somebody else may be using.
    fn spawn_detached(&self, argv_extra: &[String], say: &mut Say<'_>) -> Result<(), String> {
        let ssh = self.ssh.as_ref().expect("only a host is ssh'd to");
        // The flags, then what makes this a forward, then the destination - a forward carries no
        // remote command, which is the one shape `Ssh::argv` does not spell.
        let mut full = vec![ssh.program().display().to_string()];
        full.extend(ssh.flags());
        full.extend_from_slice(argv_extra);
        full.push(self.target());
        let child = Command::new(&full[0])
            .args(&full[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("starting `{}`: {e}", full[0]))?;
        std::mem::forget(child);
        say(&format!(
            "{}: {} {}",
            self.name,
            full[0],
            full[1..].join(" ")
        ));
        Ok(())
    }

    /// The transport rsync dials with: this connection's own ssh program and every flag letibot's
    /// ssh runs with - `-F /dev/null`, letibot's own known hosts, one multiplexed master, one
    /// identity ([`letibot_tools::remote::flags`]). rsync splits the string on spaces and honours
    /// quotes, so EVERY token is quoted: a `ControlPath` is one token and an unquoted one with a
    /// space in it would be two, on a machine that then dials somewhere else.
    fn rsync_transport(&self) -> Result<String, String> {
        let ssh = self.ssh.as_ref().ok_or_else(|| {
            format!(
                "`{}` has no ssh connection to carry a folder copy",
                self.name
            )
        })?;
        let mut tokens = Vec::new();
        for token in std::iter::once(ssh.program().display().to_string()).chain(ssh.flags()) {
            tokens.push(sh_quote(&token)?);
        }
        Ok(tokens.join(" "))
    }

    /// A path on this endpoint the way rsync spells a remote one: `user@host:/path`. The path is
    /// not quoted here - rsync quotes what it hands to the remote shell, and quoting it twice is
    /// how a path arrives with two pairs of marks around it.
    fn rsync_spec(&self, path: &str) -> Result<String, String> {
        let ssh = self.ssh.as_ref().ok_or_else(|| {
            format!(
                "`{}` has no ssh connection to carry a folder copy",
                self.name
            )
        })?;
        Ok(format!("{}:{}", ssh.destination(), path))
    }
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect()
}

/// Single-quote a string for a shell, refusing one that cannot be quoted - a path with a `'` in
/// it is not one this verb has to support, and mangling it silently is worse than saying so.
fn sh_quote(s: &str) -> Result<String, String> {
    if s.contains('\'') {
        return Err(format!(
            "`{s}` has a single quote in it, and nothing this verb runs may: quoting it safely \
             through ssh is not worth the hiding place. Nothing was moved."
        ));
    }
    Ok(format!("'{s}'"))
}

/// The first line of a script, for a refusal - the whole of it is noise and the first line names
/// the act.
fn first_line(script: &str) -> &str {
    script
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or(script)
        .trim()
}

/// The last few lines of a command's stderr: the tail is where a failure is.
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines
        .iter()
        .rev()
        .take(4)
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ")
}

// -------------------------------------------------------------------------------------------
// Which build runs the session on a host
// -------------------------------------------------------------------------------------------

/// Where a host's installed binaries are, spelled for the host's OWN shell: `install.sh`'s
/// destination (its `BINARIES=` line) is `$HOME/.local/bin`, and so is a fleet deploy's. Spliced
/// into a script in double quotes, because `~` and `$HOME` are the host's and a single-quoted
/// `$HOME` is a directory named `$HOME`.
pub const INSTALLED_BIN: &str = "$HOME/.local/bin";

/// What an endpoint says about the binaries it holds for this session, in the one answer of
/// [`build_probe`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct HostBinaries {
    /// The commit of the build a move made in the migration root, when its `harnessd` is there.
    built: Option<String>,
    /// The host's own installed daemon: its directory, and the first line `--version` answered.
    installed: Option<(String, String)>,
}

/// The one question an endpoint is asked about its binaries. One round trip rather than two,
/// because both facts are read before anything moves and every step that gets no answer is a
/// refusal the operator waits out. Running `harnessd --version` is what `install-gate-build.sh`
/// does for the same reason: it proves the binary runs and says which build it is, and it needs
/// no socket, store or model. It is asked only of a host ([`Move::ensure_build`]), never here.
fn build_probe(endpoint: &Endpoint) -> Result<String, String> {
    let bin = sh_quote(&format!("{}/harnessd", endpoint.bin_dir()))?;
    let stamp = sh_quote(&format!("{}/.letibot/build-commit", endpoint.root))?;
    Ok(format!(
        "if [ -x {bin} ]; then printf 'built\\t%s\\n' \"$(cat {stamp} 2>/dev/null)\"; fi\n\
         if [ -x \"{there}/harnessd\" ] && [ -x \"{there}/letibot-multi\" ]; then \
         printf 'installed\\t%s\\t%s\\n' \"{there}\" \
         \"$(\"{there}/harnessd\" --version 2>/dev/null | head -1)\"; fi\n",
        there = INSTALLED_BIN,
    ))
}

/// The probe's answer. An unrecognised line is ignored rather than a failure: a login banner on
/// a host's stdout is one line away from failing every step of a move, and the only thing this
/// answer decides is whether to compile.
fn parse_build_probe(text: &str) -> HostBinaries {
    let mut out = HostBinaries::default();
    for line in text.lines() {
        let mut field = line.splitn(3, '\t');
        match (field.next(), field.next(), field.next()) {
            (Some("built"), Some(commit), _) if !commit.trim().is_empty() => {
                out.built = Some(commit.trim().to_string());
            }
            (Some("installed"), Some(dir), Some(answer)) if !dir.trim().is_empty() => {
                out.installed = Some((dir.trim().to_string(), answer.trim().to_string()));
            }
            _ => {}
        }
    }
    out
}

/// Whether the host's installed `harnessd` IS the build this move would otherwise compile there,
/// so that nothing is built and the session runs on what the box already has.
///
/// `want` is `(version, commit)` of the tree the move bundles - the build this verb exists to put
/// on the host. `installed` is the host's binary directory and the first line its `harnessd
/// --version` answered; `None` is a host with no such pair to ask. `Ok(dir)` is that directory,
/// to run the session from; `Err(why)` means build, and `why` is what the operator is told - a
/// host that has to compile is a normal ending, so it is said rather than left to be inferred
/// from silence.
///
/// A daemon that names NO commit is not a match, and that is the load-bearing rule: `harnessd
/// --version` printed a bare version until this row, so an install from before it answers the
/// same words for two different commits. A session run on a daemon that cannot read its rows is
/// the failure this whole check exists to avoid, so an unprovable build is a build.
pub fn use_installed_harnessd<'a>(
    want: (&str, &str),
    installed: Option<(&'a str, &str)>,
) -> Result<&'a str, String> {
    let Some((dir, answer)) = installed else {
        return Err(format!(
            "no harnessd installed at {INSTALLED_BIN} to ask what it is"
        ));
    };
    // The same reader `letibot doctor` uses for a `--version` line: one spelling of the answer,
    // one reader of it, so the two surfaces cannot disagree about what a host said.
    let Some((version, commit)) = crate::doctor::parse_version(answer) else {
        return Err(format!(
            "the harnessd at {dir} answers {answer:?}, which names no build"
        ));
    };
    let Some(commit) = commit else {
        return Err(format!(
            "the harnessd at {dir} says {version} and names no commit - a build from before \
             binaries carried one, so it cannot be proved to be this one"
        ));
    };
    if version != want.0 {
        return Err(format!(
            "the installed harnessd is version {version} and this is {}",
            want.0
        ));
    }
    if !same_commit(&commit, want.1) {
        return Err(format!(
            "the installed harnessd is {} and this tree is {}",
            short_commit(&commit),
            short_commit(want.1)
        ));
    }
    Ok(dir)
}

/// Two spellings of one commit: either may be the short form of the other, and anything shorter
/// than seven characters is not a commit but a coincidence.
fn same_commit(a: &str, b: &str) -> bool {
    let (a, b) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    a.len() >= 7 && b.len() >= 7 && (a.starts_with(&b) || b.starts_with(&a))
}

// -------------------------------------------------------------------------------------------
// Which way the tree goes
// -------------------------------------------------------------------------------------------

/// How the workspace gets to the other box. Three answers, because there are three kinds of
/// workspace and one verb: a repository has a HEAD worth carrying, a plain folder has nothing but
/// its bytes, and a workspace the operator keeps at one path on two boxes needs neither - the copy
/// on the far side is theirs, put there by whatever put it there, and the move has no business
/// overwriting it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tree {
    /// A `git bundle` of `HEAD`, cloned on the far side onto `remote/<short id>`. The default for
    /// a repository, and the only way a branch crosses.
    Git,
    /// `rsync -a` over the same ssh every other step uses. The default for a folder that is not a
    /// repository: it has no HEAD, so its bytes are what there is to carry.
    Rsync,
    /// Nothing: the folder is already on the destination. The path is checked there and the row is
    /// rewritten to it. This is also what a move home does by default, because the folder a session
    /// comes home to is the one this box never lost.
    There,
}

impl Tree {
    /// The flag's word, or a refusal that says what each word means - so a typo is answered by the
    /// choice the operator was trying to make.
    fn parse(word: &str) -> Result<Tree, String> {
        match word {
            "git" => Ok(Tree::Git),
            "rsync" => Ok(Tree::Rsync),
            "there" => Ok(Tree::There),
            other => Err(format!(
                "--tree {other} is not a way to move a tree: `git` bundles a repository's HEAD, \
                 `rsync` copies a plain folder, `there` says the folder is already on the other \
                 box and copies nothing."
            )),
        }
    }
}

/// Which way when the operator did not say. A repository's HEAD is a branch, and `git` is the only
/// way that carries it. A plain folder has no HEAD, so it is copied - except on the way home, where
/// the destination is the folder this box still has and a copy over it would be a verb discarding
/// the operator's own bytes for a remote one. `--tree rsync` is what says otherwise.
fn decide_tree(source_is_repo: bool, going_home: bool) -> Tree {
    match (source_is_repo, going_home) {
        (true, _) => Tree::Git,
        (false, true) => Tree::There,
        (false, false) => Tree::Rsync,
    }
}

/// What a folder copy leaves out: `target/` - gigabytes, and rebuilt where it lands - and anything
/// the workspace's own `.letibotignore` names. `.git` is NOT in the list: a folder that is no
/// repository has none to exclude, and one that is a repository moved with `--tree rsync` on
/// purpose keeps its history, which is the only reason to choose `rsync` for it.
fn rsync_excludes(ignore: &str) -> Vec<String> {
    let mut out = vec!["target/".to_string()];
    out.extend(letibotignore_lines(ignore));
    out
}

/// The `.letibotignore` at a workspace's root as rsync exclude patterns: one per line, blanks and
/// `#` comments dropped, each pattern kept exactly as written - `build/` means "a directory named
/// build" in rsync's own language and that is not this verb's business to rewrite.
fn letibotignore_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// The rsync argv for one folder copy: a trailing slash on BOTH names, which is how rsync means
/// "the contents of this directory, into that one", so the destination directory IS the workspace
/// rather than a directory nested inside it. `--rsh` is this connection's own ssh with every flag
/// letibot's ssh carries, so the copy multiplexes over the same master as the rows do instead of
/// opening a second handshake to the same box.
fn rsync_argv(transport: &str, from: &str, to: &str, excludes: &[String]) -> Vec<String> {
    let mut argv = vec!["-a".to_string(), "--rsh".to_string(), transport.to_string()];
    for pattern in excludes {
        argv.push(format!("--exclude={pattern}"));
    }
    argv.push(with_slash(from));
    argv.push(with_slash(to));
    argv
}

/// Exactly one trailing `/`. A workspace path spelled without one by the operator, the store or
/// `--host-path` is the same directory, and rsync reads the slash as the whole difference between
/// copying a folder and copying into it.
fn with_slash(path: &str) -> String {
    if path.ends_with('/') {
        path.to_string()
    } else {
        format!("{path}/")
    }
}

/// A build stamp's commit half: `exe_stamp` carries `v<version>+<commit>`, and the commit is the
/// thing a host's installed `harnessd` is compared with. `None` for the `+unknown` of a build made
/// from an archive with no `.git`, which names no build and proves nothing - the same rule that
/// refuses a host daemon naming no commit.
fn commit_in_stamp(stamp: &str) -> Option<String> {
    let sha = stamp.split_once('+')?.1;
    (sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit())).then(|| sha.to_string())
}

// -------------------------------------------------------------------------------------------
// The move
// -------------------------------------------------------------------------------------------

/// Everything the move needs to know about the session, read once from the source's store.
#[derive(Debug, Clone)]
pub struct Facts {
    pub id: String,
    pub workspace: String,
    pub items: u32,
    pub model: String,
    pub provider: Option<String>,
    pub role: Option<String>,
    /// How the source RAN it, which is what the destination's daemon has to be handed.
    pub seat: Seat,
}

/// How the box holding a session records that it was run: the point it stood at, and the seat its
/// launcher handed the daemon. Both are READ — the store's `session_mode` / `project_mode` rows and
/// the record `scripts/letibot` writes beside its socket — because a daemon started with neither
/// opens the session at `harnessd`'s own default and with no shell at all, which is a session that
/// cannot run a command (arangodb1 #4700: the moved session had no `bash`, no `monitor`, and a
/// point nobody had chosen for the box it landed on).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seat {
    /// The point, in a name this build's `Mode::parse` accepts — never the raw row, which a newer
    /// build may have written in words this one has no point for.
    pub mode: Option<String>,
    /// Which record answered: `session` (put on this session), `project` (the folder's row) or
    /// `record` (how the folder's daemon was started). For the line the operator reads, nothing else.
    pub mode_from: Option<String>,
    /// Whether that folder's daemon was started with `--bash`. `None` is a box with no record of
    /// one, which the line says out loud rather than deciding in silence.
    pub bash: Option<bool>,
    /// The read-only grants handed with the shell. The launcher names them (`--grant-ro`) rather
    /// than compiling them in, and a confined view with no `~/.cargo` cannot build.
    pub grants_ro: Vec<String>,
    /// A recorded point this build cannot name, kept to be SAID. Never passed on: `harnessd` refuses
    /// a `--mode` it cannot parse, and a daemon that will not start is worse than one at the box's
    /// default with the reason in the output.
    pub mode_unreadable: Option<String>,
}

/// What the box holding this session records about how it was run. The local path and the far path
/// both call this — `--describe-session` runs it on the far box — so the same rows and the same
/// record file are read wherever the session happens to be.
fn seat_of(store: &Store, workspace: &str, session: &str) -> Seat {
    let mut seat = Seat::default();
    match store.session_mode(session) {
        Ok(Some((row, _))) => match letibot_tools::mode::Mode::parse(&row) {
            Ok(m) => {
                seat.mode = Some(m.name.to_string());
                seat.mode_from = Some("session".into());
            }
            Err(why) => seat.mode_unreadable = Some(format!("its own row says `{row}`: {why}")),
        },
        // Nobody ever moved this session: the folder's row is the answer, as it is for a daemon
        // started with no `--mode`.
        Ok(None) => {}
        Err(e) => seat.mode_unreadable = Some(format!("its recorded point could not be read: {e}")),
    }
    if seat.mode.is_none()
        && let Some(row) = project_row_for(store, workspace)
    {
        match letibot_tools::mode::Mode::parse(&row.mode) {
            Ok(m) => {
                seat.mode = Some(m.name.to_string());
                seat.mode_from = Some("project".into());
            }
            Err(why) => {
                seat.mode_unreadable = Some(format!("the folder's row says `{}`: {why}", row.mode));
            }
        }
    }
    if let Some(rec) = folder_record(workspace) {
        seat.bash = rec.get("bash").and_then(|v| v.as_bool());
        seat.grants_ro = rec
            .get("grants")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|g| g.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        // A point handed on the command line (`letibot --mode allow-all`) is written in no row: the
        // record of what the daemon was started with is where it lives. Last, because a row is a
        // decision about the session and this is only how a process was launched.
        if seat.mode.is_none()
            && let Some(row) = rec.get("mode").and_then(|v| v.as_str())
            && !row.trim().is_empty()
        {
            match letibot_tools::mode::Mode::parse(row) {
                Ok(m) => {
                    seat.mode = Some(m.name.to_string());
                    seat.mode_from = Some("record".into());
                }
                Err(why) => {
                    seat.mode_unreadable =
                        Some(format!("its daemon was started with `{row}`: {why}"));
                }
            }
        }
    }
    seat
}

/// The folder's own point row, longest ancestor wins — the rule `harnessd`'s `ModeStore` uses, so
/// the point read here is the point that daemon would have answered with for the same folder.
fn project_row_for(
    store: &Store,
    workspace: &str,
) -> Option<letibot_tokencore::store::ProjectMode> {
    let root = std::fs::canonicalize(workspace).unwrap_or_else(|_| PathBuf::from(workspace));
    store
        .project_modes()
        .ok()?
        .into_iter()
        .filter(|row| root.starts_with(row.root.as_str()))
        .max_by_key(|row| row.root.len())
}

/// The record `scripts/letibot` leaves beside its socket for a folder's daemon: what that daemon was
/// STARTED with, which is the only place the shell and its grants are written down. Called on the
/// box that holds the folder — the far verb runs it there — so `rundir` and the folder key are that
/// box's own. A record that is missing or half-written is no record: the seat is then said to be
/// unknown rather than guessed at.
fn folder_record(workspace: &str) -> Option<serde_json::Value> {
    let path =
        bridge_daemon::rundir().join(format!("{}.json", bridge_daemon::key(Path::new(workspace))));
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The row `--describe-session` answers, read as [`Facts`] — the same reading the local path makes
/// of its own store, so a move treats a host's session exactly as it treats this box's.
fn facts_of(v: &serde_json::Value) -> Facts {
    let s = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string()
    };
    Facts {
        id: s("id"),
        workspace: s("workspace_root"),
        items: v.get("items").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        model: s("model_id"),
        provider: v
            .get("provider_choice")
            .and_then(|x| x.as_str())
            .map(String::from),
        role: v.get("role").and_then(|x| x.as_str()).map(String::from),
        seat: seat_of_json(v),
    }
}

/// The seat as `--describe-session` answers it. A box on an older build answers no `seat` object,
/// which is [`Seat::default()`]: no point, no recorded shell — said in the output, not invented.
fn seat_of_json(v: &serde_json::Value) -> Seat {
    let Some(seat) = v.get("seat") else {
        return Seat::default();
    };
    let word = |k: &str| seat.get(k).and_then(|x| x.as_str()).map(str::to_string);
    Seat {
        mode: word("mode"),
        mode_from: word("mode_from"),
        bash: seat.get("bash").and_then(|x| x.as_bool()),
        grants_ro: seat
            .get("grants_ro")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|g| g.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        mode_unreadable: word("mode_unreadable"),
    }
}

/// What a move landed: the checkout on the destination, and the branch in it.
#[derive(Debug, Clone)]
pub struct Landed {
    pub workspace: String,
    pub branch: String,
}

/// One line per thing that happened, in the operator's words.
type Say<'a> = dyn FnMut(&str) + 'a;

/// Where a move is going to and from, and the knobs.
#[derive(Debug, Clone)]
pub struct Move {
    pub session: String,
    pub from: Endpoint,
    pub to: Endpoint,
    /// This box's endpoint, even when neither end of the move is here: the local row is the
    /// index of record, so a host-to-host hop that left it naming the first host would send the
    /// next attach and the next `--sessions` to a machine the session has left.
    pub local: Endpoint,
    pub patience: Duration,
    /// Copy `~/.config/letibot/providers.toml` to the destination when it has none.
    pub copy_keys: bool,
    /// How long the destination's `cargo build` may take - [`BUILD_BOUND`] unless the operator
    /// said (`--build-timeout`). A field rather than a constant read at the call, because a test
    /// that watched a real build would not be a test.
    pub build_bound: Duration,
    /// The tree to build on a host: what is bundled and compiled there. `None` is not an error -
    /// it is a box with no checkout above the installed binary - and it is asked for only when a
    /// build is actually needed, because a host that already runs this build needs no tree at all.
    pub src: Option<PathBuf>,
    /// How the workspace gets to the other box, or `None` for "whatever this folder is": a
    /// repository goes as a branch, a plain folder as a copy ([`Tree`]).
    pub tree: Option<Tree>,
    /// Where the workspace lives on the destination, when the operator named it. Otherwise the same
    /// absolute path there - and on a move home, the folder this session's row names here.
    pub host_path: Option<String>,
}

impl Move {
    /// Do it. Every step says what it did; every refusal says what it will not do.
    pub fn run(&self, say: &mut Say<'_>) -> Result<(), String> {
        if self.from.name == self.to.name {
            return Err(format!(
                "{} is already on `{}` — a move needs two endpoints. Nothing was moved.",
                self.session, self.to.name
            ));
        }
        // The two endpoints AS THE MOVE RUNS THEM: copies with `bin` filled in by the two
        // `ensure_build` calls below, which is the one question each answers - does this box
        // already have this build, or does the move have to put it there. A step that runs a
        // PROGRAM on an endpoint uses these; a step that only reads its store or reaches its
        // socket does not care where the binaries live and reads `self.from` / `self.to`.
        let mut from = self.from.clone();
        let mut to = self.to.clone();
        // The source's own build first, when the source is a host. Everything below reads
        // that box's store through its own binary (this process cannot open a file over ssh), and
        // a host that was moved TO has one - built by the move that put it there, or installed by
        // the fleet and matched here.
        if !from.is_local() {
            from.bin = self.ensure_build(&from, say)?;
        }
        let facts = self.facts(&from)?;
        say(&format!(
            "{} lives on `{}` — {} rows, workspace {}, model {}{}",
            self.session,
            from.name,
            facts.items,
            facts.workspace,
            facts.model,
            match &facts.provider {
                Some(p) => format!(" (via {p})"),
                None => " (local)".to_string(),
            }
        ));

        // The tree's way, decided and checked BEFORE the session is shut: a move that cannot place
        // the workspace has no business stopping the one that is running.
        let tree = self.plan_tree(&facts, say)?;

        // Quiesce and shut, before anything is copied. What the copy is worth is exactly what
        // the quiet of this moment is worth.
        self.quiesce_and_shut(&facts, say)?;

        // The destination's build before its rows: the import on a host is run by that host's
        // own binary, so the binary has to be there before there is anything for it to read.
        if !to.is_local() {
            self.check_providers(say)?;
            to.bin = self.ensure_build(&to, say)?;
        }

        // The tree, then the rows: a session whose workspace did not arrive would open onto a
        // folder nobody has, and its rows would describe work in a directory that is not there.
        let landed = self.move_tree(tree, &facts, say)?;
        let transfer = self.export(&from)?;
        say(&format!(
            "{}: {} transcript(s), {} item(s), {} todo(s), {} job(s), {} decision(s)",
            self.session,
            rows(&transfer, "transcript"),
            rows(&transfer, "transcript_item"),
            rows(&transfer, "todo"),
            rows(&transfer, "job"),
            rows(&transfer, "adjudication"),
        ));
        self.import(&transfer, &landed, &to)?;
        say(&format!(
            "read into {} ({})",
            to.name,
            if to.is_local() {
                to.store.clone()
            } else {
                format!("{}:{}", to.name, to.store)
            }
        ));

        // The daemon, and the socket a head reaches it on. A LOCAL daemon is the launcher's to
        // start - it is the folder's daemon, and starting one from here would be a second answer
        // to *which daemon does this folder have*.
        if !to.is_local() {
            self.start_daemon(&landed, &facts, &to, say)?;
            self.forward(&to, &self.session, say)?;
        }
        self.record(&landed, &facts, say)?;

        // Exactly one copy is live, and both stores say which. The destination's copy is live
        // (`None`); the source's says where it went.
        self.mark(&to, None)?;
        self.mark(&from, Some(&to.name))?;
        // And the laptop's row, when the move did not touch this box: it is the row
        // `--sessions` and `--continue` read here, so leaving it naming the first host would be a
        // signpost to a machine the session has left.
        if !from.is_local() && !to.is_local() {
            self.mark(&self.local, Some(&to.name))?;
        }
        say(&format!(
            "{} now lives on `{}`. The rows on `{}` stay, marked — a move back has something to \
             come back to.",
            self.session, to.name, from.name
        ));
        say(&format!("attach with `letibot --session {}`", self.session));
        Ok(())
    }

    /// The session's row, from whichever store it lives in.
    fn facts(&self, endpoint: &Endpoint) -> Result<Facts, String> {
        if endpoint.is_local() {
            let store = open_store(Path::new(&endpoint.store), Some(&self.session))
                .map_err(|e| format!("opening {}: {e}", endpoint.store))?;
            let row = store
                .session(&self.session)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| self.nowhere(endpoint))?;
            let seat = seat_of(&store, &row.workspace_root, &self.session);
            return Ok(Facts {
                id: row.id,
                workspace: row.workspace_root,
                items: row.items,
                model: row.model_id,
                provider: row.provider_choice,
                role: row.role,
                seat,
            });
        }
        let json = self.far(
            endpoint,
            &format!("--describe-session {}", sh_quote(&self.session)?),
        )?;
        let v: serde_json::Value =
            serde_json::from_str(json.trim()).map_err(|e| format!("reading the row: {e}"))?;
        if v.is_null() {
            return Err(self.nowhere(endpoint));
        }
        Ok(facts_of(&v))
    }

    fn nowhere(&self, endpoint: &Endpoint) -> String {
        // This box's own store can answer the question the operator is really asking - is the
        // session here at all, and in which project file - so the refusal says it.
        if endpoint.is_local() {
            return no_session(Path::new(&endpoint.store), &self.session);
        }
        format!(
            "no session {} in {} ({}). Nothing was moved. `letibot session list` here prints where \
             a session lives, if it is somewhere else.",
            self.session, endpoint.name, endpoint.store
        )
    }

    /// Wait until it is quiet, then make it still.
    fn quiesce_and_shut(&self, facts: &Facts, say: &mut Say<'_>) -> Result<(), String> {
        // A host's daemon is reached through the forwarded socket, so the forward has to exist
        // before it can be talked to - and it is the same forward a head uses, so establishing it
        // here is not extra machinery.
        if !self.from.is_local() {
            self.forward(&self.from, &self.session, say)?;
        }
        let socket = PathBuf::from(self.from.daemon_socket_for(&self.session, &facts.workspace));
        if !socket_reachable(&socket) {
            say(&format!(
                "no daemon is holding {} on `{}` — nothing is appending, so nothing waits",
                self.session, self.from.name
            ));
            return Ok(());
        }
        let (client, frames) = quiesce(&socket, &self.session, self.patience, say)?;
        if self.from.is_local() {
            // The folder's daemon serves the operator's other conversations: close this one and
            // leave the rest (protocol 53).
            close_session(client, frames, &self.session, say)
        } else {
            // A host's daemon was started by a move and serves exactly this session, so the
            // daemon-level stop is the narrower act here.
            stop_daemon(client, frames, &self.session, say)
        }
    }

    // --- the tree -----------------------------------------------------------------------

    /// Which way the tree goes, and the two things about a folder worth knowing before the session
    /// is shut rather than after: that a path `--tree there` promises is on the far box, and that
    /// every box a copy touches has an `rsync` on it. A refusal that arrives here costs the
    /// operator nothing; the same refusal after `quiesce_and_shut` has stopped their conversation.
    fn plan_tree(&self, facts: &Facts, say: &mut Say<'_>) -> Result<Tree, String> {
        let tree = match self.tree {
            Some(t) => t,
            None => {
                let repo = self.is_repo(&facts.workspace)?;
                let tree = decide_tree(repo, self.to.is_local());
                if !repo {
                    say(&format!(
                        "{} is not a git repository, so the workspace {}",
                        facts.workspace,
                        match tree {
                            Tree::There =>
                                "is taken as already here (`--tree there`); say \
                                            `--tree rsync` to copy it over this box's folder",
                            _ =>
                                "goes as a copy of the folder (`--tree rsync`); say `--tree \
                                 there` if it is already on that box",
                        }
                    ));
                }
                tree
            }
        };
        if tree == Tree::Git {
            if self.host_path.is_some() {
                return Err(
                    "--host-path names nothing for `--tree git`: a git move lands where the move \
                     puts a checkout - `<root>/<repo>/<short>` on a host, and the folder the row \
                     names coming home. Drop one of the two flags."
                        .to_string(),
                );
            }
            return Ok(tree);
        }
        let dest = self.folder_destination(facts)?;
        self.check_folder(tree, &dest)?;
        Ok(tree)
    }

    /// Is this path a git work tree ON ITS ENDPOINT - the box the workspace is on, not this one.
    /// One read, and it decides both the tree's way and whether `git` is possible at all.
    fn is_repo(&self, path: &str) -> Result<bool, String> {
        let ws = sh_quote(path)?;
        let inside = self.from.read_step(&format!(
            "cd {ws} 2>/dev/null && git rev-parse --is-inside-work-tree 2>/dev/null || true"
        ))?;
        Ok(inside.trim() == "true")
    }

    /// The workspace's path on the destination: `--host-path` when the operator named one; on a
    /// move home, the folder this session's row names HERE, which is the one they were working in
    /// when it left; and otherwise the SAME absolute path the source has - the shape of a workspace
    /// an operator keeps at one path on two boxes, which is what a folder session usually is.
    fn folder_destination(&self, facts: &Facts) -> Result<String, String> {
        if let Some(p) = &self.host_path {
            return Ok(p.clone());
        }
        if self.to.is_local() {
            let store = open_store(Path::new(&self.to.store), Some(&self.session))
                .map_err(|e| format!("opening {}: {e}", self.to.store))?;
            return store
                .session_workspace(&self.session)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| {
                    format!(
                        "this store has no row for {}, so there is no folder here to open it in. \
                         Name one with --host-path DIR.",
                        self.session
                    )
                });
        }
        Ok(facts.workspace.clone())
    }

    /// The folder-mode checks, on the destination and on the boxes a copy would run across.
    fn check_folder(&self, tree: Tree, dest: &str) -> Result<(), String> {
        if tree == Tree::There {
            let at = self.to.read_step(&format!(
                "test -d {} && echo yes || echo no",
                sh_quote(dest)?
            ))?;
            if at.trim() != "yes" {
                return Err(format!(
                    "{dest} is not a directory on `{}`, and `--tree there` copies nothing, so the \
                     session would open onto a folder nobody has. Nothing was moved - put the \
                     folder there, or move it with `--tree rsync`, which copies it.",
                    self.to.name
                ));
            }
            return Ok(());
        }
        // A copy needs an `rsync` on every box it touches, and rsync's own failure about a missing
        // remote one names neither the box nor the fix.
        for endpoint in self.copy_ends() {
            let has =
                endpoint.read_step("command -v rsync >/dev/null 2>&1 && echo yes || echo no")?;
            if has.trim() != "yes" {
                return Err(format!(
                    "`{}` has no rsync, so a workspace folder cannot be copied {}. Nothing was \
                     moved - install rsync there, or use `--tree there` if the folder is already \
                     at its path.",
                    endpoint.name,
                    if endpoint.name == self.to.name {
                        "to it"
                    } else {
                        "from it"
                    }
                ));
            }
        }
        Ok(())
    }

    /// The boxes a folder copy needs an `rsync` on: this one, because the copy is driven from here
    /// in every direction, plus each endpoint that is not this one. A host-to-host hop is relayed,
    /// so that is three.
    fn copy_ends(&self) -> Vec<&Endpoint> {
        let mut ends = vec![&self.local];
        if !self.from.is_local() {
            ends.push(&self.from);
        }
        if !self.to.is_local() {
            ends.push(&self.to);
        }
        ends
    }

    /// The tree, however it goes: as a branch, as a copy of a folder, or not at all.
    fn move_tree(&self, tree: Tree, facts: &Facts, say: &mut Say<'_>) -> Result<Landed, String> {
        match tree {
            Tree::Git => self.move_checkout(facts, say),
            tree => self.move_folder(tree, facts, say),
        }
    }

    /// A workspace that is a folder rather than a checkout: copied, or already there. There is no
    /// branch to name, so `Landed` carries an empty one and the row on the destination points at
    /// the folder itself.
    fn move_folder(&self, tree: Tree, facts: &Facts, say: &mut Say<'_>) -> Result<Landed, String> {
        let dest = self.folder_destination(facts)?;
        match tree {
            Tree::There if self.to.is_local() => say(&format!(
                "{dest}: this box still has the folder, so nothing was copied back and the copy on \
                 `{}` stays as it is. `--tree rsync` copies it home over the top of this one.",
                self.from.name
            )),
            Tree::There => say(&format!(
                "{dest} is already a folder on `{}` — nothing was copied, and the copy on `{}` is \
                 untouched.",
                self.to.name, self.from.name
            )),
            _ => self.copy_folder(&facts.workspace, &dest, say)?,
        }
        Ok(Landed {
            workspace: dest,
            branch: String::new(),
        })
    }

    /// The folder copy, in whichever direction this move is: here to a host, a host to here, or
    /// host to host relayed through here - the same reason the rows are relayed, that a pipe
    /// between two hosts is a thing that fails where neither side's refusals describe it.
    fn copy_folder(&self, from: &str, to: &str, say: &mut Say<'_>) -> Result<(), String> {
        let excludes = rsync_excludes(&self.ignore_file(from)?);
        say(&format!(
            "copying {} ({} KiB) to `{}` with rsync, leaving out {} - a large folder takes minutes, \
             and `--build-timeout SECS` is the bound on it.",
            from,
            self.source_kib(from),
            self.to.name,
            excludes.join(", ")
        ));
        let began = Instant::now();
        if self.from.is_local() || self.to.is_local() {
            let (src, dst, through) = if self.to.is_local() {
                (self.from.rsync_spec(from)?, to.to_string(), &self.from)
            } else {
                (from.to_string(), self.to.rsync_spec(to)?, &self.to)
            };
            self.run_rsync(through, &src, &dst, &excludes, say)?;
        } else {
            let staging = temp_path("folder")?;
            std::fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
            let here = staging.display().to_string();
            say(&format!(
                "  host to host: through {} here, then on to `{}`",
                here, self.to.name
            ));
            let pulled = self.from.rsync_spec(from)?;
            self.run_rsync(&self.from, &pulled, &here, &excludes, say)?;
            let onward = self.to.rsync_spec(to)?;
            self.run_rsync(&self.to, &here, &onward, &excludes, say)?;
            let _ = std::fs::remove_dir_all(&staging);
        }
        // The copy is what the session opens, so it has to be there before the row points at it.
        let at = self
            .to
            .read_step(&format!("test -d {} && echo yes || echo no", sh_quote(to)?))?;
        if at.trim() != "yes" {
            return Err(format!(
                "rsync said it copied {from} to {to} and there is no directory there now. Nothing \
                 was imported; the rows are still on `{}`.",
                self.from.name
            ));
        }
        say(&format!("copied in {} s", began.elapsed().as_secs().max(1)));
        Ok(())
    }

    /// One rsync, bounded and watched like the build - the same `--build-timeout` clock, because a
    /// folder of a few gigabytes over a link is the other step whose length is not ours to guess.
    /// `through` is the far endpoint's connection: the copy rides its ssh, master and all.
    fn run_rsync(
        &self,
        through: &Endpoint,
        from: &str,
        to: &str,
        excludes: &[String],
        say: &mut Say<'_>,
    ) -> Result<(), String> {
        let transport = through.rsync_transport()?;
        let mut cmd = Command::new("rsync");
        cmd.args(rsync_argv(&transport, from, to, excludes));
        let out = self.run_watched(
            cmd,
            &format!("the rsync of {from} to {to}"),
            &format!(
                "Nothing was imported; the rows and the workspace are still on `{}`.",
                self.from.name
            ),
            say,
        )?;
        if !out.status.success() {
            return Err(format!(
                "rsync {from} → {to} failed: {}\nNothing was imported; the rows and the workspace \
                 are still on `{}`.",
                tail(&String::from_utf8_lossy(&out.stderr)),
                self.from.name
            ));
        }
        Ok(())
    }

    /// The workspace's own `.letibotignore`, from the box the copy starts on. A folder with no
    /// such file is the common case, so its absence is not a failure and costs no words.
    fn ignore_file(&self, from: &str) -> Result<String, String> {
        let at = format!("{}/.letibotignore", from.trim_end_matches('/'));
        let out = self
            .from
            .run(&format!("cat {} 2>/dev/null || true", sh_quote(&at)?))?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// How big the folder is, in KiB, as one number - what a person watching a copy of three
    /// gigabytes wants to have seen before it started, not after. A folder that cannot be measured
    /// says 0 and is no refusal: the copy reports what it could not read.
    fn source_kib(&self, from: &str) -> u64 {
        // A path that cannot be quoted is not measured here: the copy that follows refuses it, in
        // the words that say why.
        let Ok(at) = sh_quote(from) else {
            return 0;
        };
        self.from
            .run(&format!("du -sk {at} 2>/dev/null | head -1"))
            .ok()
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .split_whitespace()
                    .next()
                    .map(str::to_string)
            })
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    }

    /// The checkout moves as a git branch, and what is uncommitted stays behind.
    fn move_checkout(&self, facts: &Facts, say: &mut Say<'_>) -> Result<Landed, String> {
        let short = short_id(&self.session);
        // The repository's name, not the checkout's directory name. A session that has already
        // hopped once works in `<root>/<repo>/<short>`, so the last component is the SESSION's id
        // and taking it as the repository would nest every later hop one directory deeper.
        let repo = {
            let mut path = Path::new(&facts.workspace);
            if path.file_name().map(|n| n.to_string_lossy()) == Some(short.as_str().into())
                && let Some(parent) = path.parent()
            {
                path = parent;
            }
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "session".to_string())
        };
        let ws = sh_quote(&facts.workspace)?;

        // A folder that is not a repository has no HEAD to send. Reaching here with `--tree git`
        // said is the operator choosing this way for a folder that cannot go it; reaching it by
        // default cannot happen, because `decide_tree` asks the same question first.
        if !self.is_repo(&facts.workspace)? {
            return Err(format!(
                "{} is not a git repository, so there is no HEAD to carry. `--tree git` asks for a \
                 checkout; a plain folder goes with `--tree rsync`, and one that is already on `{}` \
                 goes with `--tree there`. Nothing was moved.",
                facts.workspace, self.to.name
            ));
        }
        let dirty = self
            .from
            .read_step(&format!("cd {ws} && git status --porcelain"))?;
        let dirty: Vec<&str> = dirty.lines().filter(|l| !l.trim().is_empty()).collect();
        if dirty.is_empty() {
            say(&format!(
                "{}: clean, HEAD carries everything",
                facts.workspace
            ));
        } else {
            say(&format!(
                "{}: {} uncommitted change(s) are NOT carried — commit them first if they belong \
                 on `{}`",
                facts.workspace,
                dirty.len(),
                self.to.name
            ));
            for line in dirty.iter().take(20) {
                say(&format!("    {line}"));
            }
            if dirty.len() > 20 {
                say(&format!("    … and {} more", dirty.len() - 20));
            }
        }

        // The bundle, through a temp file on this box. A session's HEAD can be hundreds of
        // megabytes, and holding one in memory to relay it would be a way to run out of it.
        let bundle = temp_path("tree")?;
        // Two paths, and they are deliberately different: a bundle made on a host is written
        // into that host's root and pulled back here, and naming the two the same would make the
        // cleanup below delete the copy just fetched on any machine whose "remote" is this one.
        let plant = if self.from.is_local() {
            bundle.display().to_string()
        } else {
            format!("{}/.letibot/{}.bundle", self.from.root, self.session)
        };
        let at = sh_quote(&plant)?;
        self.from.run_ok(&format!(
            "cd {ws} && rm -f {at} && git bundle create {at} HEAD >/dev/null 2>&1"
        ))?;
        if !self.from.is_local() {
            self.from.read_to(&plant, &bundle)?;
            let _ = self.from.run(&format!("rm -f {at}"));
        }
        let bytes = std::fs::metadata(&bundle).map(|m| m.len()).unwrap_or(0);
        say(&format!("HEAD bundled: {} KiB", bytes.div_ceil(1024)));

        let landed = if self.to.is_local() {
            // Back on a laptop, the branch is the result: `remote/<host>/<short>`, and
            // whether it is checked out is the operator's business - the parent reviews and
            // merges, as with any worktree package.
            let dest = self.local_checkout()?;
            let refname = format!("remote/{}/{}", sanitize(&self.from.name), short);
            // The LOCAL copy of the bundle, which is the one `git fetch` can open here - `at`
            // is the path the bundle was made at, and on a host that is the host's.
            let here = sh_quote(&bundle.display().to_string())?;
            self.to.run_ok(&format!(
                "cd {} && git fetch -q {here} '+HEAD:refs/heads/{refname}'",
                sh_quote(&dest)?,
            ))?;
            say(&format!(
                "{dest}: the branch came back as `{refname}` (not checked out — merge what you \
                 want)"
            ));
            Landed {
                workspace: dest,
                branch: refname,
            }
        } else {
            let dest = format!("{}/{repo}/{short}", self.to.root);
            let arriving = format!("{}/.letibot/{}.bundle", self.to.root, self.session);
            self.to.run_ok(&format!(
                "mkdir -p {}",
                sh_quote(&format!("{}/{repo}", self.to.root))?
            ))?;
            self.to.write_from(&bundle, &arriving)?;
            self.to.run_ok(&format!(
                "rm -rf {dest} && git clone -q {arriving} {dest} && \
                 git -C {dest} checkout -q -B remote/{short}",
                dest = sh_quote(&dest)?,
                arriving = sh_quote(&arriving)?,
            ))?;
            let _ = self.to.run(&format!("rm -f {}", sh_quote(&arriving)?));
            say(&format!("{dest}: checked out on `remote/{short}`"));
            Landed {
                workspace: dest,
                branch: format!("remote/{short}"),
            }
        };
        let _ = std::fs::remove_file(&bundle);
        Ok(landed)
    }

    /// Which local checkout a coming-home branch goes into. The source's row still names the
    /// folder this session was opened in, and that is where the branch belongs.
    fn local_checkout(&self) -> Result<String, String> {
        let store = open_store(Path::new(&self.to.store), Some(&self.session))
            .map_err(|e| format!("opening {}: {e}", self.to.store))?;
        match store
            .session_workspace(&self.session)
            .map_err(|e| e.to_string())?
        {
            Some(ws) if Path::new(&ws).is_dir() => Ok(ws),
            Some(ws) => Err(format!(
                "{ws} is where this session's checkout was and it is not here any more. Nothing \
                 was moved — check the folder out again, or move the session to a host."
            )),
            None => Err(format!(
                "this store has no row for {}, so there is nowhere for a coming-home branch to be \
                 fetched into. Nothing was moved.",
                self.session
            )),
        }
    }

    // --- the rows -----------------------------------------------------------------------

    /// The session, out of the source's store. Locally the store is opened here; on a host
    /// that box's own binary exports it and the file comes back over the same ssh.
    fn export(&self, from: &Endpoint) -> Result<SessionTransfer, String> {
        if from.is_local() {
            let store = open_store(Path::new(&from.store), Some(&self.session))
                .map_err(|e| format!("opening {}: {e}", from.store))?;
            return store
                .export_session(&self.session)
                .map_err(|e| e.to_string());
        }
        let json = self.far(
            from,
            &format!("--export-session {}", sh_quote(&self.session)?),
        )?;
        serde_json::from_str(&json)
            .map_err(|e| format!("reading the transfer file from `{}`: {e}", from.name))
    }

    /// And into the destination's, through the same two doors. `to` is the destination with its
    /// binaries resolved, because on a host the import is run by THAT box's own binary.
    fn import(
        &self,
        transfer: &SessionTransfer,
        landed: &Landed,
        to: &Endpoint,
    ) -> Result<(), String> {
        if to.is_local() {
            let store = open_store_for_import(
                Path::new(&to.store),
                &self.session,
                &letibot_tokencore::migrate_split::project_key(&landed.workspace),
            )
            .map_err(|e| format!("opening {}: {e}", to.store))?;
            store
                .import_session(
                    transfer,
                    &ImportInto {
                        workspace: landed.workspace.clone(),
                    },
                )
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
        let file = temp_path("transfer")?;
        std::fs::write(
            &file,
            serde_json::to_vec(transfer).map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("writing {}: {e}", file.display()))?;
        // The rows arrive on stdin, which is what `--import-session -` reads: no quoting of a
        // JSON document into a command line, and no size limit a shell argument would have.
        let script = format!(
            "{} --import-session - --store {} --workspace {}",
            sh_quote(&format!("{}/letibot-multi", to.harness_dir()))?,
            sh_quote(&to.store)?,
            sh_quote(&landed.workspace)?,
        );
        let answer = to
            .command(&script)
            .stdin(Stdio::from(
                std::fs::File::open(&file).map_err(|e| format!("{}: {e}", file.display()))?,
            ))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("importing on {}: {e}", to.name))?;
        let _ = std::fs::remove_file(&file);
        if !answer.status.success() {
            return Err(format!(
                "`{}` refused the import: {}",
                to.name,
                tail(&String::from_utf8_lossy(&answer.stderr))
            ));
        }
        Ok(())
    }

    /// The marker, on one store. `None` is *live here*; `Some(name)` is *its live copy is
    /// there*. Written on both ends of every move, which is what makes the local row the index.
    fn mark(&self, endpoint: &Endpoint, on: Option<&str>) -> Result<(), String> {
        if endpoint.is_local() {
            let store = open_store(Path::new(&endpoint.store), Some(&self.session))
                .map_err(|e| format!("opening {}: {e}", endpoint.store))?;
            return store
                .set_lives_on(&self.session, on)
                .map_err(|e| e.to_string());
        }
        let args = match on {
            Some(name) => format!(
                "--mark {} --lives-on {}",
                sh_quote(&self.session)?,
                sh_quote(name)?
            ),
            None => format!("--mark {} --home", sh_quote(&self.session)?),
        };
        self.far(endpoint, &args).map(|_| ())
    }

    /// Run an endpoint's own `letibot-multi` sub-verb against its own store - from wherever this
    /// move decided that binary lives ([`Endpoint::harness_dir`]). Every store it may answer from
    /// is named by its own `--store`, in order: a host holds its sessions in its data directory,
    /// and a session an older build left is in the file inside the migration root.
    fn far(&self, endpoint: &Endpoint, args: &str) -> Result<String, String> {
        let mut stores = String::new();
        for store in endpoint.read_list() {
            stores.push_str(&format!(" --store {}", sh_quote(&store)?));
        }
        endpoint.run_ok(&format!(
            "{} {}{stores}",
            sh_quote(&format!("{}/letibot-multi", endpoint.harness_dir()))?,
            args
        ))
    }

    // --- the destination's machine -------------------------------------------------------

    /// A daemon on a host with no keys opens the session and refuses every turn, which is a
    /// migration that looks like it worked until somebody types. So this is checked before a byte
    /// moves.
    fn check_providers(&self, say: &mut Say<'_>) -> Result<(), String> {
        let there = self
            .to
            .run("test -f \"$HOME/.config/letibot/providers.toml\" && echo yes || echo no")?;
        if String::from_utf8_lossy(&there.stdout).trim() == "yes" {
            say(&format!(
                "{}: ~/.config/letibot/providers.toml is there",
                self.to.name
            ));
            return Ok(());
        }
        if !self.copy_keys {
            return Err(format!(
                "`{}` has no ~/.config/letibot/providers.toml, so a daemon there would open this \
                 session and refuse every turn for want of a key. NOTHING WAS MOVED — the tree \
                 and the rows are still on `{}`.\n\
                 Fix it by putting that file there yourself (mode 600), or by re-running with \
                 `--copy-keys`, which copies THIS box's ~/.config/letibot/providers.toml and \
                 never prints it.",
                self.to.name, self.from.name
            ));
        }
        let local = Paths::from_env().config().join("providers.toml");
        let text = std::fs::read(&local).map_err(|e| {
            format!(
                "--copy-keys was asked for and {} cannot be read: {e}. Nothing was printed and \
                 nothing was copied.",
                local.display()
            )
        })?;
        let staged = temp_path("providers")?;
        std::fs::write(&staged, &text).map_err(|e| format!("{}: {e}", staged.display()))?;
        // The path is resolved ON THE HOST - `$HOME` is that machine's, and a `~` inside a
        // single-quoted argument would be a directory named `~`.
        let there = self.to.run_ok(
            "d=\"$HOME/.config/letibot\"; mkdir -p \"$d\" && chmod 700 \"$d\" && printf %s \
             \"$d/providers.toml\"",
        )?;
        let path = there.trim().to_string();
        if !path.starts_with('/') {
            return Err(format!(
                "`{}` did not say where its home is ({path:?}), so the file has nowhere to go. \
                 Nothing was copied.",
                self.to.name
            ));
        }
        self.to.write_from(&staged, &path)?;
        let _ = std::fs::remove_file(&staged);
        self.to.run_ok(&format!("chmod 600 {}", sh_quote(&path)?))?;
        say(&format!(
            "{}: copied providers.toml to {path} (mode 600, not printed)",
            self.to.name
        ));
        Ok(())
    }

    /// The host must run the SAME build as this one. A migrated session's rows were written by
    /// this build's schema, and a daemon from another commit would refuse them or write something
    /// this build cannot read back.
    ///
    /// A host that ALREADY has this build installed - `$HOME/.local/bin`, where `install.sh` and
    /// the fleet deploy put it - is used as it stands and nothing is compiled there. That is the
    /// difference between a move that takes seconds and one that waits out a cold `cargo build
    /// --release` on a box that was ready already; [`use_installed_harnessd`] is the decision, and
    /// the reason it could not be used is said either way.
    ///
    /// Returns the directory to run this endpoint's `harnessd` and `letibot-multi` from: `Some`
    /// for the host's installed one, `None` for the one this verb builds in the migration root.
    fn ensure_build(
        &self,
        endpoint: &Endpoint,
        say: &mut Say<'_>,
    ) -> Result<Option<String>, String> {
        let stamp = format!("{}/.letibot/build-commit", endpoint.root);
        // The migration root's directory, before anything else and whatever the ending is: the
        // bundle is dropped into it, the store is written there and the daemon's socket is bound
        // there, and on a host that has only ever been *deployed to* nothing has made it. The build
        // path used to make it as a step of building; an installed daemon builds nothing, so the
        // preparation is the step's own rather than a side effect of compiling.
        endpoint.run_ok(&format!(
            "mkdir -p {}",
            sh_quote(&format!("{}/.letibot", endpoint.root))?
        ))?;
        // No answer is the same knowledge as a host with nothing on it: this question exists to
        // SAVE a compile, so a probe that fails is not a reason to refuse a move - the step that
        // asked it would have to be made again by the build either way. The read that asked about
        // the marker tolerated this the same way.
        let have = parse_build_probe(
            &endpoint
                .read_step(&build_probe(endpoint)?)
                .unwrap_or_default(),
        );
        // The commit a build would put on this host, if any is knowable: `--src`'s HEAD, or this
        // binary's own build stamp when no tree is reachable. `None` is a box with nothing to
        // compare with, and it falls through to the build - which is where `--src` is asked for,
        // and where it is asked for ONLY. A host that already runs this build needs no tree, and a
        // verb that demanded one before it had asked the host anything made an installed binary
        // worthless.
        if let Some(want) = self.wanted_commit() {
            if have.built.as_deref() == Some(want.as_str()) {
                say(&format!(
                    "{} runs this build ({})",
                    endpoint.name,
                    short_commit(&want)
                ));
                return Ok(None);
            }
            match use_installed_harnessd(
                (env!("CARGO_PKG_VERSION"), &want),
                have.installed
                    .as_ref()
                    .map(|(dir, answer)| (dir.as_str(), answer.as_str())),
            ) {
                Ok(dir) => {
                    say(&format!(
                        "{}: using the host's installed harnessd {} ({}) at {dir} — nothing was \
                         built",
                        endpoint.name,
                        env!("CARGO_PKG_VERSION"),
                        short_commit(&want)
                    ));
                    return Ok(Some(dir.to_string()));
                }
                Err(why) => say(&format!(
                    "{}: {why} — building this tree there",
                    endpoint.name
                )),
            }
        }

        // A build, then - the one step that needs a tree, and the only place `--src` is asked for.
        let src = self.source_tree()?;
        let want = self.commit_at(&src)?;
        let bundle = temp_path("source")?;
        let made = Command::new("git")
            .arg("-C")
            .arg(&src)
            .arg("bundle")
            .arg("create")
            .arg(&bundle)
            .arg("HEAD")
            .output()
            .map_err(|e| format!("bundling this tree: {e}"))?;
        if !made.status.success() {
            return Err(format!(
                "bundling {} at HEAD: {}",
                src.display(),
                tail(&String::from_utf8_lossy(&made.stderr))
            ));
        }
        let arriving = format!("{}/.letibot/source.bundle", endpoint.root);
        endpoint.write_from(&bundle, &arriving)?;
        let _ = std::fs::remove_file(&bundle);
        say(&format!(
            "building this tree ({}) on `{}` — cargo build --release --offline, up to {} min",
            short_commit(&want),
            endpoint.name,
            self.build_bound.as_secs() / 60
        ));
        let script = format!(
            "set -e\n\
             mkdir -p {bin} {src}\n\
             if [ ! -d {src}/.git ]; then git init -q {src}; fi\n\
             git -C {src} fetch -q --update-head-ok {bundle} '+refs/heads/*:refs/heads/*' \
                '+HEAD:refs/rh4/head'\n\
             git -C {src} checkout -q -f refs/rh4/head\n\
             cd {src} && cargo build --release --offline -p letibot\n\
             cp target/release/letibot-multi {bin}/letibot-multi\n\
             ln -sf letibot-multi {bin}/harnessd\n\
             printf '%s' {want} > {stamp}\n",
            bin = sh_quote(&endpoint.bin_dir())?,
            src = sh_quote(&format!("{}/.letibot/src", endpoint.root))?,
            bundle = sh_quote(&arriving)?,
            stamp = sh_quote(&stamp)?,
            want = sh_quote(&want)?,
        );
        // The build is the one step whose duration is not ours to guess, so it gets its own
        // bound ([`BUILD_BOUND`], or `--build-timeout`) and progress: the last thing cargo
        // said is printed every ten seconds, which tells a working move from a wedged one.
        let build = self.build_on(endpoint, &script, say)?;
        if !build.status.success() {
            let err = String::from_utf8_lossy(&build.stderr);
            return Err(format!(
                "the build on `{}` failed. This verb never uses the network, so a host with no \
                 cargo registry cache cannot be built for:\n  {}\nNothing was moved; the rows and \
                 the tree are still on `{}`.",
                endpoint.name,
                tail(&err),
                self.from.name
            ));
        }
        say(&format!(
            "built {} on `{}` — {}/letibot-multi, {}/harnessd",
            short_commit(&want),
            endpoint.name,
            endpoint.bin_dir(),
            endpoint.bin_dir()
        ));
        Ok(None)
    }

    /// The far side's build: the same watched run as a folder copy, with the ssh command the
    /// endpoint's script makes and a refusal about binaries rather than about bytes.
    fn build_on(
        &self,
        endpoint: &Endpoint,
        script: &str,
        say: &mut Say<'_>,
    ) -> Result<std::process::Output, String> {
        let cmd = endpoint.command(script);
        self.run_watched(
            cmd,
            &format!("building on `{}`", endpoint.name),
            &format!(
                "The host's binaries are not this build's, and nothing was moved: the rows and the \
                 tree are still on `{}`.",
                self.from.name
            ),
            say,
        )
    }

    /// A long step, bounded and watched: [`Move::build_bound`] on the clock, the last thing the
    /// program said every [`BUILD_PROGRESS`], and the whole process group killed at the deadline.
    /// Two steps need this and neither length is ours to guess - the far side's `cargo build
    /// --release`, and an rsync of a workspace folder across a link - so one runner says *still
    /// working* for both, which is the difference between a slow move and a wedged one.
    fn run_watched(
        &self,
        mut cmd: Command,
        what: &str,
        fix: &str,
        say: &mut Say<'_>,
    ) -> Result<std::process::Output, String> {
        use std::io::Read;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = cmd.spawn().map_err(|e| format!("running {what}: {e}"))?;
        let pid = child.id();
        // stdout is what the step prints when it is done; stderr is its progress.
        let mut out_pipe = child.stdout.take().expect("piped");
        let mut err_pipe = child.stderr.take().expect("piped");
        let stdout = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out_pipe.read_to_end(&mut buf);
            buf
        });
        let (tx, rx) = mpsc::channel::<String>();
        let stderr = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match err_pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(last) = String::from_utf8_lossy(&chunk[..n])
                            .lines()
                            .rfind(|l| !l.trim().is_empty())
                        {
                            let _ = tx.send(last.trim().to_string());
                        }
                    }
                }
            }
            buf
        });

        let began = Instant::now();
        let mut last_said = Instant::now();
        let mut latest = String::new();
        let status = loop {
            while let Ok(line) = rx.try_recv() {
                latest = line;
            }
            if last_said.elapsed() >= BUILD_PROGRESS && !latest.is_empty() {
                say(&format!(
                    "  still {what} ({} s): {latest}",
                    began.elapsed().as_secs()
                ));
                last_said = Instant::now();
            }
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if began.elapsed() >= self.build_bound => {
                    let _ = Command::new("kill")
                        .args(["-KILL", &format!("-{pid}")])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("waiting for {what}: {e}"));
                }
            }
        };
        let said = stdout.join().unwrap_or_default();
        let err = stderr.join().unwrap_or_default();
        let Some(status) = status else {
            return Err(format!(
                "{what} was killed at its {} min bound, so it did not finish. {fix} Give it longer \
                 with `--build-timeout SECS` if the machine or the link is simply slow.",
                self.build_bound.as_secs() / 60
            ));
        };
        Ok(std::process::Output {
            status,
            stdout: said,
            stderr: err,
        })
    }

    /// The tree a host is compiled from: `--src`, then `$LETIBOT_SRC`, then the tree this binary
    /// was built from. Asked at the step that needs it, so a host that runs this build is never
    /// refused for a flag whose answer would not be used.
    fn source_tree(&self) -> Result<PathBuf, String> {
        // An empty `LETIBOT_SRC` names no tree: that is how a shell says *unset*, and building from
        // `""` would fail about a path rather than saying what is missing.
        let named = std::env::var_os("LETIBOT_SRC")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty());
        self.src
            .clone()
            .or_else(|| named.or_else(default_src))
            .ok_or_else(|| {
                "a build is needed and this cannot tell which letibot tree to build: pass --src \
                 DIR (the checkout this binary was built from), or set LETIBOT_SRC. Nothing was \
                 moved."
                    .to_string()
            })
    }

    /// The commit to compare a host's binaries with, and the best answer available: the tree the
    /// operator pointed at (by flag, by `$LETIBOT_SRC`, or the one above this binary), and otherwise
    /// this binary's own build stamp. `None` when neither names a commit - which leaves nothing to
    /// match, so the host is built and `--src` is asked for.
    fn wanted_commit(&self) -> Option<String> {
        self.source_tree()
            .ok()
            .and_then(|src| self.commit_at(&src).ok())
            .or_else(|| commit_in_stamp(exe_stamp::mine()))
    }

    /// A checkout's `HEAD`, refusing aloud for a directory that is not one: the commit the far side
    /// is built from, and the number written into its `build-commit` marker.
    fn commit_at(&self, src: &Path) -> Result<String, String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(src)
            .args(["rev-parse", "HEAD"])
            .output()
            .map_err(|e| format!("asking {} for its commit: {e}", src.display()))?;
        if !out.status.success() {
            return Err(format!(
                "{} is not a git checkout, so there is no commit to build a host from.",
                src.display()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// The session's daemon on the host - the same session id, so a head that knows the id
    /// finds it wherever it is. `to` carries the resolved binaries: the host's installed
    /// `harnessd` when it is this build, the one this move built otherwise. It is handed the seat
    /// the source recorded for the session ([`Seat`]), which is the whole of the point: a daemon
    /// started with no `--mode` and no `--bash` opens a moved session at a point nobody chose, with
    /// no shell in it.
    fn start_daemon(
        &self,
        landed: &Landed,
        facts: &Facts,
        to: &Endpoint,
        say: &mut Say<'_>,
    ) -> Result<(), String> {
        let socket = to.daemon_socket(&self.session);
        let log = format!("{}/.letibot/{}.log", to.root, self.session);
        // The door the session answers on, and only if that box's own file has it: a daemon handed
        // a provider the box does not know refuses to start, and a session with no daemon at all is
        // a worse outcome than one that opens on the box's default and is told why.
        let door = self.destination_door(facts.provider.as_deref(), to, say)?;
        let script = daemon_start_script(
            &Launch {
                dir: &format!("{}/.letibot", to.root),
                socket: &socket,
                log: &log,
                workspace: &landed.workspace,
                bin: &to.harness_dir(),
                store: &to.store,
                session: &self.session,
            },
            &facts.seat,
            door.as_deref(),
        )?;
        let out = to.run(&script)?;
        if !out.status.success() {
            return Err(format!(
                "starting the daemon on `{}`: {}",
                to.name,
                tail(&String::from_utf8_lossy(&out.stderr))
            ));
        }
        say(&format!(
            "{} daemon on `{}` for {} — socket {socket}, log {log}. `--no-queue`: the merge queue \
             belongs to the folder's daemon on the box you work from, not to a moved session. \
             `setsid` where the box has one, so a closed lid does not take it",
            if String::from_utf8_lossy(&out.stdout).contains("running") {
                "already a"
            } else {
                "started a"
            },
            self.to.name,
            self.session,
        ));
        say(&seat_line(
            &facts.seat,
            &self.from.name,
            &to.name,
            door.as_deref(),
        ));
        Ok(())
    }

    /// The provider to hand the destination's daemon: the one the session's own row pins, when that
    /// box declares the door. `None` is "it starts on what that box answers with", and the operator
    /// hears which of the two it is.
    fn destination_door(
        &self,
        provider: Option<&str>,
        to: &Endpoint,
        say: &mut Say<'_>,
    ) -> Result<Option<String>, String> {
        // `provider_choice` is `door` or `door/model`; the daemon is handed the door, and the
        // session's own row picks the model off it at open, as a resume does here.
        let Some(pinned) = provider.map(|p| p.split('/').next().unwrap_or(p).trim().to_string())
        else {
            return Ok(None);
        };
        if pinned.is_empty() {
            return Ok(None);
        }
        if provider_doors(to).iter().any(|d| d == &pinned) {
            return Ok(Some(pinned));
        }
        say(&format!(
            "`{pinned}` is not a door in `{}`'s ~/.config/letibot/providers.toml, so its daemon \
             starts on that box's own default. Put the `[{pinned}]` table there, or answer the \
             chooser the session opens with, for it to answer on `{pinned}`",
            to.name
        ));
        Ok(None)
    }

    /// The socket a head reaches that daemon on, forwarded to this box over `ssh -L`. A
    /// forward is a process started once and left: it does not belong to this verb's lifetime, and
    /// a dropped one is re-established by the next attach ([`Move::reattach`]).
    fn forward(&self, endpoint: &Endpoint, session: &str, say: &mut Say<'_>) -> Result<(), String> {
        if endpoint.is_local() {
            return Ok(());
        }
        let local = forward_socket(session);
        if socket_reachable(&local) {
            return Ok(());
        }
        // A socket file left by a forward that died: the path exists, nothing answers on it, and
        // ssh refuses to bind over it.
        let _ = std::fs::remove_file(&local);
        if let Some(dir) = local.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let remote = endpoint.daemon_socket(session);
        endpoint.spawn_detached(
            &[
                "-N".to_string(),
                "-o".to_string(),
                "ExitOnForwardFailure=yes".to_string(),
                "-L".to_string(),
                format!("{}:{}", local.display(), remote),
            ],
            say,
        )?;
        say(&format!(
            "the session's socket is at {} (forwarded from {}:{})",
            local.display(),
            endpoint.name,
            remote
        ));
        Ok(())
    }

    /// Where a moved session is recorded - beside the launcher's own daemon records, so a head
    /// finds it by looking in the rundir. Named by the SESSION, not by a workspace hash: a forward
    /// is not a folder's daemon, which may still be running for the sessions that stayed.
    fn record(&self, landed: &Landed, facts: &Facts, say: &mut Say<'_>) -> Result<(), String> {
        let path = record_path(&self.session);
        // A session that came home has no forward to record: leaving the record behind would
        // send the next attach to a socket nothing listens on and re-establish against a host that
        // no longer holds the session.
        if self.to.is_local() {
            match std::fs::remove_file(&path) {
                Ok(()) => say(&format!(
                    "{}: removed — the session is back, so there is no forward to find",
                    path.display()
                )),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("removing {}: {e}", path.display())),
            }
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let body = serde_json::json!({
            "workspace": landed.workspace,
            "socket": forward_socket(&self.session).display().to_string(),
            "host": if self.to.is_local() { LOCAL } else { &self.to.name },
            "session": self.session,
            "branch": landed.branch,
            // The seat the host's daemon was handed, in the launcher's own shape. `--ls` and
            // `--status` read these files, and a moved session with a shell listed as one without
            // is a wrong answer about the session the operator is about to open.
            "role": facts.role.as_deref().unwrap_or(""),
            "model": facts.model,
            "provider": facts.provider.as_deref().unwrap_or(""),
            "mode": facts.seat.mode.as_deref().unwrap_or(""),
            "answers": answers_word(facts),
            "dialect": "",
            "bash": facts.seat.bash_on(),
            "grants": facts.seat.grants_ro,
            "started": now_ms().to_string(),
        });
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&body).map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("writing {}: {e}", path.display()))?;
        say(&format!(
            "recorded {} — a head reads the socket from it",
            path.display()
        ));
        Ok(())
    }

    /// Bring a dropped forward back, and the daemon with it - what the launcher runs before it
    /// attaches to a session that lives elsewhere.
    pub fn reattach(&self, say: &mut Say<'_>) -> Result<(), String> {
        if self.to.is_local() {
            say(&format!(
                "{} lives here; there is nothing to re-establish",
                self.session
            ));
            return Ok(());
        }
        // Asked again, now: a box that has deployed a different build since the move is exactly
        // the case a stale decision would get wrong, and the question is one round trip on a path
        // that is already making several.
        let mut to = self.to.clone();
        to.bin = self.ensure_build(&to, say)?;
        let json = self.far(
            &to,
            &format!("--describe-session {}", sh_quote(&self.session)?),
        )?;
        let v: serde_json::Value =
            serde_json::from_str(json.trim()).map_err(|e| format!("reading the row: {e}"))?;
        let facts = facts_of(&v);
        if facts.workspace.is_empty() {
            return Err(format!(
                "{} is not in `{}`'s store any more. Nothing was re-established — run \
                 `letibot session list` here to see where it went.",
                self.session, to.name
            ));
        }
        let landed = Landed {
            workspace: facts.workspace.clone(),
            branch: format!("remote/{}", short_id(&self.session)),
        };
        self.start_daemon(&landed, &facts, &to, say)?;
        self.forward(&to, &self.session, say)?;
        self.record(&landed, &facts, say)
    }
}

// -------------------------------------------------------------------------------------------
// The daemon the move starts on the host
// -------------------------------------------------------------------------------------------

impl Seat {
    /// Whether to hand the destination's daemon `--bash`. `harnessd`'s own default is NO shell
    /// (`allow_bash` is false), so a source that recorded nothing gets `scripts/letibot`'s default
    /// instead - a shell - and the line the operator reads says that is what happened rather than
    /// that a fact was found.
    fn bash_on(&self) -> bool {
        self.bash.unwrap_or(true)
    }
}

/// Where the daemon a move starts runs. Every field is a path on the HOST, where the script runs:
/// the script builder takes this instead of seven separate strings.
#[derive(Debug, Clone, Copy)]
struct Launch<'a> {
    dir: &'a str,
    socket: &'a str,
    log: &'a str,
    workspace: &'a str,
    bin: &'a str,
    store: &'a str,
    session: &'a str,
}

/// The script that starts a moved session's daemon. The flags the move decides on are written on
/// the daemon's own line, so the ssh log reads as the argv it is; the grants ride in the positional
/// parameters, because a path with a space in it survives `"$@"` and does not survive a `$VAR`.
/// Each grant is checked for existence where it will be read, which is what the launcher does
/// before passing one: a `--grant-ro` naming a directory that is not there is a daemon that refuses
/// to start.
fn daemon_start_script(
    at: &Launch<'_>,
    seat: &Seat,
    provider: Option<&str>,
) -> Result<String, String> {
    let Launch {
        dir,
        socket,
        log,
        workspace,
        bin,
        store,
        session,
    } = *at;
    let mut argv: Vec<&str> = vec![
        "--workspace",
        workspace,
        "--store",
        store,
        "--socket",
        socket,
        "--session",
        session,
        // Never idle out: this daemon is the session's home on a box nobody is logged into, and a
        // head reaches it over a forward that may sleep.
        "--idle-exit",
        "0",
        // The merge queue belongs to the folder's daemon on the box the operator works from.
        "--no-queue",
    ];
    // The point the session ran at. The destination's store has no row for a folder it has just
    // been handed, so without this it opens wherever that box's default says.
    if let Some(mode) = &seat.mode {
        argv.extend(["--mode", mode]);
    }
    if let Some(door) = provider {
        argv.extend(["--provider", door]);
    }
    // Without this the seat has NO shell (`allow_bash` is false in `harnessd`'s config), which is
    // the bug; a source that recorded no shell is honoured, because a move is not where a seat is
    // widened.
    if seat.bash_on() {
        argv.push("--bash");
    }
    let mut flags = String::new();
    for word in &argv {
        flags.push(' ');
        // The NAMES are this file's own literals and go on unquoted; only what came from a store or
        // a path is quoted. The ssh log then reads as the argv the daemon was handed.
        if word.starts_with("--") {
            flags.push_str(word);
        } else {
            flags.push_str(&sh_quote(word)?);
        }
    }
    let mut script = format!(
        "set -e\nmkdir -p {dir}\nif [ -S {sock} ]; then echo running; exit 0; fi\ncd {ws}\n\
         SETSID=$(command -v setsid 2>/dev/null || true)\nset --\n",
        dir = sh_quote(dir)?,
        sock = sh_quote(socket)?,
        ws = sh_quote(workspace)?,
    );
    for grant in &seat.grants_ro {
        let grant = sh_quote(grant)?;
        script.push_str(&format!(
            "if [ -e {grant} ]; then set -- \"$@\" --grant-ro {grant}; fi\n"
        ));
    }
    script.push_str(&format!(
        "$SETSID nohup {bin}/harnessd{flags} \"$@\" >>{log} 2>&1 </dev/null &\necho started\n",
        bin = sh_quote(bin)?,
        log = sh_quote(log)?,
    ));
    Ok(script)
}

/// The doors a box's `providers.toml` declares, as its `[name]` tables: the same reading the
/// launcher makes before it hands a `--provider` anywhere. One round trip, and only when there is a
/// door to check for. A file that cannot be read answers with no doors, which is the same outcome
/// as one with none in it: the daemon starts on the box's default and the operator is told.
fn provider_doors(endpoint: &Endpoint) -> Vec<String> {
    let script = "sed -n 's/^[[:space:]]*\\[\\([A-Za-z0-9_.-]*\\)\\].*/\\1/p' \
         \"$HOME/.config/letibot/providers.toml\" 2>/dev/null";
    endpoint
        .read_step(script)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(String::from)
        .collect()
}

/// The line that says what the moved session opens WITH, and where each answer came from. The
/// point, the shell and the grants are all read off a box the operator has just left, so a silent
/// default is exactly what made a moved session useless with nothing in the output to say why.
fn seat_line(seat: &Seat, from: &str, to: &str, door: Option<&str>) -> String {
    let mut parts: Vec<String> = vec![match (&seat.mode, seat.mode_from.as_deref()) {
        (Some(m), Some("session")) => {
            format!("point `{m}`, from its own row, which travels with the session")
        }
        (Some(m), Some("project")) => format!(
            "point `{m}`, from `{from}`'s row for that folder - the destination keeps no row for a \
             folder it has just been handed"
        ),
        (Some(m), Some("record")) => {
            format!("point `{m}`, from the record of how `{from}` started that folder's daemon")
        }
        (Some(m), Some(_)) => format!("point `{m}`, as the source recorded it"),
        (Some(m), None) => format!("point `{m}`"),
        (None, _) => format!(
            "NO POINT: nothing at the source records one, so the daemon starts with no `--mode` and \
             the session opens at `{to}`'s default for that folder. `/mode NAME` inside it chooses \
             one, and the next move carries it"
        ),
    }];
    parts.push(match seat.bash {
        Some(true) => "shell on, as its folder's daemon record says".into(),
        Some(false) => "shell OFF - its record says it ran without one".into(),
        None => "shell on, the launcher's default: nothing at the source recorded one".into(),
    });
    parts.push(match seat.grants_ro.len() {
        0 => "no read-only grants recorded - a build that needs `~/.cargo` in the view wants them \
              granted on that box"
            .into(),
        1 => "1 read-only grant, where the destination has the directory".into(),
        n => format!("{n} read-only grants, where the destination has the directories"),
    });
    if let Some(d) = door {
        parts.push(format!(
            "answering on `{d}`, the door the session chose and `{to}` has"
        ));
    }
    if let Some(why) = &seat.mode_unreadable {
        parts.push(format!("its recorded point was NOT passed: {why}"));
    }
    format!("its seat: {}", parts.join("; "))
}

/// The word for what answers the session's turns, in the shape the launcher's record uses: a cloud
/// door (`door` or `door/model`), or the model the row carries when the session never switched.
fn answers_word(facts: &Facts) -> String {
    match facts.provider.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => p.to_string(),
        _ => facts.model.clone(),
    }
}

fn rows(transfer: &SessionTransfer, table: &str) -> usize {
    transfer
        .tables
        .iter()
        .find(|t| t.table == table)
        .map_or(0, |t| t.rows.len())
}

fn short_commit(commit: &str) -> &str {
    &commit[..12.min(commit.len())]
}

// -------------------------------------------------------------------------------------------
// The socket: quiesce, close, stop
// -------------------------------------------------------------------------------------------

/// `<rundir>/migrated-<session>.sock` - the local end of a moved session's forward.
pub fn forward_socket(session: &str) -> PathBuf {
    bridge_daemon::rundir().join(format!("migrated-{session}.sock"))
}

/// `<rundir>/migrated-<session>.json` - the record a head reads to find that socket, in the same
/// shape as the launcher's own (`workspace`, `socket`, …) so one reader serves both.
pub fn record_path(session: &str) -> PathBuf {
    bridge_daemon::rundir().join(format!("migrated-{session}.json"))
}

fn socket_reachable(path: &Path) -> bool {
    UnixStream::connect(path).is_ok()
}

/// Wait until the session is quiet, or refuse by name, leaving the connection attached so the
/// caller can shut the session on the same one. It attaches as a head of kind `migration` and
/// reads [`Activity`] rather than timing anything; a session on a card is refused at once.
fn quiesce(
    socket: &Path,
    session: &str,
    patience: Duration,
    say: &mut Say<'_>,
) -> Result<(HeadClient, Receiver<ServerFrame>), String> {
    let (client, mut reader) =
        HeadClient::start_attach(socket, session, 0, "migration", "migrate", Caps::default())
            .map_err(|e| format!("attaching to {} to wait for it: {e}", socket.display()))?;
    let (tx, rx) = mpsc::channel::<ServerFrame>();
    std::thread::spawn(move || {
        while let Ok(frame) = reader.read() {
            let last = matches!(frame, ServerFrame::Bye { .. });
            if tx.send(frame).is_err() || last {
                return;
            }
        }
    });

    let deadline = Instant::now() + patience;
    let mut activity = Activity::Quiet;
    // `Quiet` above is a default, not an answer: nothing is decided until the daemon has said
    // what the session is doing.
    let mut heard = false;
    let mut said: Vec<String> = Vec::new();
    loop {
        // A frame that changes the answer, or 250 ms - whichever comes first. The timeout is not
        // the mechanism; it is what lets the deadline above be looked at.
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(ServerFrame::Hello { snapshot, .. }) => {
                if let Some(snap) = snapshot {
                    activity = snap.activity;
                    heard = true;
                }
            }
            Ok(ServerFrame::Resync { snapshot, .. }) => {
                activity = snapshot.activity;
                heard = true;
            }
            Ok(ServerFrame::Event(envelope)) => {
                if let letibot_sessionlog::SessionEvent::ActivityChanged { activity: a } =
                    envelope.event
                {
                    activity = a;
                }
            }
            Ok(ServerFrame::Bye { reason }) => {
                return Err(format!(
                    "the daemon closed the connection while this verb was waiting for {} to come \
                     to rest: {reason}. Nothing was moved.",
                    session
                ));
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(format!(
                    "the daemon's connection to {} ended while this verb was waiting for it to \
                     come to rest. Nothing was moved.",
                    session
                ));
            }
        }
        if !heard {
            if Instant::now() >= deadline {
                return Err(format!(
                    "the daemon did not say what {} is doing within {}s, so whether it is at rest \
                     is not known. Nothing was moved.",
                    session,
                    patience.as_secs()
                ));
            }
            continue;
        }
        if let Some(card) = activity.ask() {
            return Err(format!(
                "{} is stopped on a card (`{card}`), so it is waiting for a person and this verb \
                 will not wait with it. Answer the card (or interrupt the turn) and run the \
                 migration again. Nothing was moved.",
                session
            ));
        }
        if !activity.moves_by_itself() {
            return Ok((client, rx));
        }
        let line = activity.line();
        if !line.is_empty() && !said.contains(&line) {
            say(&format!(
                "{session} is busy — {line}; waiting for it to come to rest"
            ));
            said.push(line);
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{} did not come to rest within {}s — it is still {}. The copy would be a \
                 conversation with a hole in it, so nothing was moved.",
                session,
                patience.as_secs(),
                if activity.line().is_empty() {
                    "running".to_string()
                } else {
                    activity.line()
                }
            ));
        }
    }
}

/// Close this session and wait for the daemon's answer - the proof that it read the frame, not
/// merely that one was written.
fn close_session(
    mut client: HeadClient,
    frames: Receiver<ServerFrame>,
    session: &str,
    say: &mut Say<'_>,
) -> Result<(), String> {
    client
        .close_session(
            0,
            "migrate",
            "it is being carried to another machine (`letibot --migrate`)",
        )
        .map_err(|e| format!("asking the daemon to close {session}: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!(
                "the daemon did not answer the close of {session} within 10s, so nothing is known \
                 about whether it is still open. Nothing was moved."
            ));
        }
        match frames.recv_timeout(left) {
            Ok(ServerFrame::Accepted { note, .. }) if note == NOTE_SESSION_CLOSED => {
                say(&format!(
                    "{session} is closed on its daemon — nothing can append to it while it moves"
                ));
                return Ok(());
            }
            Ok(ServerFrame::Rejected { reason, .. }) => {
                return Err(format!("the daemon refused to close {session}: {reason}"));
            }
            Ok(_) => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // The session's hub closes as part of the close, so the connection ending IS the
                // answer for a session this daemon held - the frame's own doc says so.
                say(&format!(
                    "{session} is closed on its daemon — nothing can append to it while it moves"
                ));
                return Ok(());
            }
        }
    }
}

/// Stop the daemon a move started. It serves exactly this session, so the daemon-level stop is
/// the narrower act here - the opposite of the local case, and the module header says why.
fn stop_daemon(
    mut client: HeadClient,
    frames: Receiver<ServerFrame>,
    session: &str,
    say: &mut Say<'_>,
) -> Result<(), String> {
    client
        .stop(0, "migrate")
        .map_err(|e| format!("stopping the daemon holding {session}: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!(
                "the daemon holding {session} did not answer the stop within 10s. Its rows are \
                 exported and no marker has been written; stop it by hand before moving the \
                 session again."
            ));
        }
        match frames.recv_timeout(left) {
            Ok(ServerFrame::Accepted { .. }) => break,
            // The socket going is the stop, and it is the ordinary ending.
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Ok(_) => continue,
        }
    }
    say(&format!(
        "the daemon on the host is stopped — it serves only {session}, so nothing else goes with \
         it"
    ));
    Ok(())
}

/// The last eight characters of a session id - the branch and worktree suffix
/// (`docs/remote-hosts.md`'s `session-short-id`).
pub fn short_id(session: &str) -> String {
    let mut chars: Vec<char> = session.chars().collect();
    let from = chars.len().saturating_sub(8);
    let tail: String = chars.drain(from..).collect();
    if tail.is_empty() {
        "session".to_string()
    } else {
        tail
    }
}

fn temp_path(what: &str) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("letibot-migrate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir.join(format!("{what}-{}", now_ns())))
}

fn now_ns() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

// -------------------------------------------------------------------------------------------
// The verb
// -------------------------------------------------------------------------------------------

/// The sub-verbs the FAR SIDE of a move runs - a host's own `letibot-multi`, against its own store,
/// so the half of a move that touches another machine's store is done by THAT machine's binary at
/// THAT machine's commit, rather than by a second SQL implementation spoken over ssh.
pub const FAR_VERBS: [&str; 5] = [
    "--export-session",
    "--import-session",
    "--mark",
    "--describe-session",
    "--reattach",
];

/// Is this word one of [`FAR_VERBS`]? Asked by the dispatcher, which has no other way to tell a
/// migration flag from a mistyped role.
pub fn is_far_verb(word: &str) -> bool {
    FAR_VERBS.contains(&word)
}

/// A mistake is two lines, and the second is where the verb is explained. Both of these
/// printed the whole usage after one wrong word.
const WHERE_THE_FLAGS_ARE: &str =
    "         run `letibot migrate --help` for the flags, their defaults and one example";

/// `letibot --migrate SESSION --to NAME`, `letibot migrate …`, `letibot --reattach SESSION`, and
/// the sub-verbs the far side of a move runs.
pub fn run(args: &[String]) -> ExitCode {
    match run_inner(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("letibot: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_inner(args: &[String]) -> Result<(), String> {
    let mut session: Option<String> = None;
    let mut to: Option<String> = None;
    let mut reattach = false;
    let mut copy_keys = false;
    let mut hosts: Option<PathBuf> = None;
    // Every `--store` named, in the order named. ONE is the normal case and is the store this verb
    // acts on; more than one is a host's endpoint asking a read question, and the answer is in the
    // first of them that holds the row.
    let mut stores: Vec<PathBuf> = Vec::new();
    let mut src: Option<PathBuf> = None;
    let mut tree: Option<Tree> = None;
    let mut host_path: Option<String> = None;
    let mut patience = QUIESCE_PATIENCE;
    let mut build_bound = BUILD_BOUND;
    // The far side's sub-verbs - internal, and flags so a host's `letibot-multi` reads its command line
    // like any other program.
    let mut export: Option<String> = None;
    let mut import: Option<String> = None;
    let mut workspace: Option<String> = None;
    let mut mark: Option<String> = None;
    let mut lives_on: Option<String> = None;
    let mut here = false;
    let mut describe: Option<String> = None;

    let mut it = args.iter().cloned();
    while let Some(arg) = it.next() {
        let mut next = |flag: &str| it.next().ok_or_else(|| format!("{flag} needs a value"));
        match arg.as_str() {
            "--to" => to = Some(next("--to")?),
            "--reattach" => reattach = true,
            "--copy-keys" => copy_keys = true,
            "--hosts" => hosts = Some(PathBuf::from(next("--hosts")?)),
            "--store" => stores.push(PathBuf::from(next("--store")?)),
            "--src" => src = Some(PathBuf::from(next("--src")?)),
            "--tree" => tree = Some(Tree::parse(&next("--tree")?)?),
            "--host-path" => host_path = Some(next("--host-path")?),
            "--patience" => {
                patience = Duration::from_secs(
                    next("--patience")?
                        .parse()
                        .map_err(|e| format!("--patience: {e}"))?,
                )
            }
            "--build-timeout" => {
                build_bound = Duration::from_secs(
                    next("--build-timeout")?
                        .parse()
                        .map_err(|e| format!("--build-timeout: {e}"))?,
                )
            }
            "--export-session" => export = Some(next("--export-session")?),
            "--import-session" => import = Some(next("--import-session")?),
            "--workspace" => workspace = Some(next("--workspace")?),
            "--mark" => mark = Some(next("--mark")?),
            "--lives-on" => lives_on = Some(next("--lives-on")?),
            "--home" => here = true,
            "--describe-session" => describe = Some(next("--describe-session")?),
            "--help" | "-h" => {
                println!("{}", usage());
                return Ok(());
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(format!(
                    "{other} is not a migration flag\n{WHERE_THE_FLAGS_ARE}"
                ));
            }
            other => {
                if session.is_some() {
                    return Err(format!(
                        "two sessions on one line (`{}` and `{other}`) — a move is about one.",
                        session.unwrap_or_default()
                    ));
                }
                session = Some(other.to_string());
            }
        }
    }

    let store_path = store_path_of(
        stores.first().cloned(),
        std::env::var_os("LETIBOT_STORE").as_deref(),
        &letibot_tools::lifecycle::data_dir(),
    );
    // The stores a READ verb may answer from. A caller that named one gets that one; a host's
    // endpoint names its own data directory and, when the file is there, the
    // `{root}/.letibot/sessions.db` an older build wrote - and a session parked in that file has to
    // be able to come home, so the read tries them in the order it was given.
    let read_stores: Vec<PathBuf> = if stores.len() > 1 {
        stores
    } else {
        vec![store_path.clone()]
    };

    // --- the far side's sub-verbs ---------------------------------------------------------
    if let Some(id) = export {
        let store = open_store_for_read(&read_stores, &id)
            .map_err(|e| format!("opening the session's store: {e}"))?;
        let transfer = store.export_session(&id).map_err(|e| e.to_string())?;
        println!(
            "{}",
            serde_json::to_string(&transfer).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if let Some(file) = import {
        let text = if file == "-" {
            let mut buf = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)
                .map_err(|e| format!("reading the transfer file on stdin: {e}"))?;
            buf
        } else {
            std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?
        };
        let transfer: SessionTransfer =
            serde_json::from_str(&text).map_err(|e| format!("{file}: {e}"))?;
        let workspace = workspace.ok_or_else(|| {
            "--import-session needs --workspace: the checkout this session works in HERE"
                .to_string()
        })?;
        let store = open_store_for_import(
            &store_path,
            &transfer.session_id,
            &letibot_tokencore::migrate_split::project_key(&workspace),
        )
        .map_err(|e| format!("opening {}: {e}", store_path.display()))?;
        let report = store
            .import_session(&transfer, &ImportInto { workspace })
            .map_err(|e| e.to_string())?;
        println!(
            "{}: {} transcript(s), {} item(s), {} todo(s), {} job(s), {} monitor(s), {} \
             decision(s), {} citation(s)",
            report.session_id,
            report.transcripts,
            report.items,
            report.todos,
            report.jobs,
            report.monitors,
            report.decisions,
            report.citations
        );
        return Ok(());
    }
    if let Some(id) = mark {
        let store = open_store_for_read(&read_stores, &id)
            .map_err(|e| format!("opening the session's store: {e}"))?;
        match (here, lives_on) {
            (true, None) => store.set_lives_on(&id, None).map_err(|e| e.to_string())?,
            (false, Some(name)) => store
                .set_lives_on(&id, Some(&name))
                .map_err(|e| e.to_string())?,
            _ => return Err("--mark takes exactly one of --lives-on NAME or --home".into()),
        }
        println!("{id}: marked");
        return Ok(());
    }
    if let Some(id) = describe {
        let store = open_store_for_read(&read_stores, &id)
            .map_err(|e| format!("opening the session's store: {e}"))?;
        let row = store.session(&id).map_err(|e| e.to_string())?;
        let body = match row {
            None => serde_json::Value::Null,
            Some(s) => {
                // How the session was RUN here, for the move that starts its daemon somewhere else:
                // the point from the rows, the shell and grants from the record this box's launcher
                // left beside its socket. A move reads them from here exactly as it reads its own.
                let seat = seat_of(&store, &s.workspace_root, &id);
                serde_json::json!({
                    "id": s.id,
                    "title": s.title,
                    "model_id": s.model_id,
                    "dialect_sha": s.dialect_sha,
                    "workspace_root": s.workspace_root,
                    "owner": s.owner,
                    "role": s.role,
                    "provider_choice": s.provider_choice,
                    "items": s.items,
                    "lives_on": s.lives_on,
                    "seat": {
                        "mode": seat.mode,
                        "mode_from": seat.mode_from,
                        "bash": seat.bash,
                        "grants_ro": seat.grants_ro,
                        "mode_unreadable": seat.mode_unreadable,
                    },
                })
            }
        };
        println!(
            "{}",
            serde_json::to_string(&body).map_err(|e| e.to_string())?
        );
        return Ok(());
    }

    // --- the move -------------------------------------------------------------------------
    let session = session.ok_or_else(|| format!("migrate needs SESSION\n{WHERE_THE_FLAGS_ARE}"))?;
    let local = Endpoint {
        name: LOCAL.to_string(),
        ssh: None,
        store: store_path.display().to_string(),
        read_stores: Vec::new(),
        root: String::new(),
        bin: None,
    };

    // Where the session lives NOW - the local row's marker, because the local store is the
    // index of record. This is what makes `--to lubuntu1` work for a session already on lab2x1.
    let local_store = open_store(&store_path, Some(session.as_str()))
        .map_err(|e| format!("opening {}: {e}", store_path.display()))?;
    let here_row = local_store
        .session(&session)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| no_session(&store_path, &session))?;
    let from_name = here_row
        .lives_on
        .clone()
        .unwrap_or_else(|| LOCAL.to_string());

    let hosts_file = hosts.unwrap_or_else(letibot_tools::remote::hosts_file);
    let hosts = Hosts::load_from(&hosts_file);
    let endpoint = |name: &str| -> Result<Endpoint, String> {
        if name == LOCAL {
            return Ok(local.clone());
        }
        let host = hosts.get(name).ok_or_else(|| {
            format!(
                "`{name}` is not a host in {}. Nothing was moved. {}",
                hosts_file.display(),
                match hosts.names().len() {
                    0 => "That file has no `[host.NAME]` tables at all.".to_string(),
                    _ => format!("It has: {}.", hosts.names().join(", ")),
                }
            )
        })?;
        remote_endpoint(host)
    };

    let from = endpoint(&from_name)?;
    let to = match (reattach, to) {
        (true, _) => from.clone(),
        (false, Some(name)) => endpoint(&name)?,
        (false, None) => {
            return Err(
                "--to names where the session goes: a host from hosts.toml, or `local`.".into(),
            );
        }
    };

    // `--src` is NOT resolved here. It is the tree a host is COMPILED from, and a host that
    // already runs this build compiles nothing - so `Move::source_tree` asks for it at the one
    // step that needs it, and the operator with an installed host and no checkout is not refused
    // for a flag whose answer would not be used.
    let mv = Move {
        session,
        from,
        to,
        local,
        patience,
        copy_keys,
        build_bound,
        src,
        tree,
        host_path,
    };
    let mut say = |line: &str| println!("{line}");
    if reattach {
        mv.reattach(&mut say)
    } else {
        mv.run(&mut say)
    }
}

/// A host's endpoint: its root resolved to an absolute path ON that box, once, so that every later
/// path is absolute and a `~` never has to survive a quoting layer.
fn remote_endpoint(host: &Host) -> Result<Endpoint, String> {
    // The connection first, because the two refusals it gives - a key that is missing or
    // inside the operator's own ssh directory, and a host key nobody has accepted for letibot  -
    // have to arrive before a byte moves, not after the store has been exported.
    let ssh = Ssh::connect(host.clone(), None, Paths::from_env())?;
    let probe = Endpoint {
        name: host.name.clone(),
        ssh: Some(ssh.clone()),
        store: String::new(),
        read_stores: Vec::new(),
        root: host.root.clone(),
        bin: None,
    };
    // `~` is the shell's, and this is the one place it is allowed: expanded to `$HOME/…`,
    // because a tilde inside double quotes is a literal character and `cd "~/x"` makes a directory
    // named `~` beside wherever the command ran.
    let root = match host.root.strip_prefix("~/") {
        Some(rest) => format!("\"$HOME/{rest}\""),
        None if host.root == "~" => "\"$HOME\"".to_string(),
        None => sh_quote(&host.root)?,
    };
    let out = probe.run_ok(&format!(
        "d={root}; mkdir -p \"$d\" 2>/dev/null; cd \"$d\" && pwd -P"
    ))?;
    let root = out.trim().to_string();
    if !root.starts_with('/') {
        return Err(format!(
            "`{}` did not answer with a path for its root ({root:?}), so nothing can be placed \
             there. Nothing was moved.",
            host.name
        ));
    }
    // WHERE THAT BOX KEEPS ITS SESSIONS, asked of the box itself. `~` is the shell's and
    // `XDG_DATA_HOME` is that machine's, so a path computed HERE would be the wrong home or the
    // wrong data directory. This is one read-only round trip, and it is asked before anything
    // moves, because a move that writes to the wrong store is a move that has to be undone.
    let said = probe.read_step(&far_store_probe(&root)?)?;
    let far = parse_far_store(&said).map_err(|why| {
        format!(
            "`{}` did not answer where its sessions are ({why}); nothing was moved.",
            host.name
        )
    })?;
    Ok(Endpoint {
        name: host.name.clone(),
        ssh: Some(ssh),
        store: far.write,
        read_stores: far.read,
        root,
        // Resolved by `ensure_build`, which is the only step that asks a host what it has.
        bin: None,
    })
}

/// Where one box's sessions are: the store a move WRITES, and the stores a move READS, in order.
struct FarStore {
    write: String,
    read: Vec<String>,
}

/// The shell that asks. The data directory is `letibot_paths`' rule spelled in sh - a relative
/// `XDG_DATA_HOME` is no value at all, as [`letibot_paths::absolute`] has it, and `~` is the
/// REMOTE home - because the box may not have a letibot binary on it yet to be asked in Rust.
///
/// Four lines: the root echoed back (so a reader of the ssh log sees what was asked about), the
/// data directory, whether it is already a split set, and whether a host store from an older move
/// is there. The third is for that reader: the far binary re-derives it from the files, which is
/// the only reading that can be right, and a move that acted on a stale answer here would be wrong
/// the moment a carve ran.
pub fn far_store_probe(root: &str) -> Result<String, String> {
    Ok(format!(
        r#"root={root}
data="${{XDG_DATA_HOME:-$HOME/.local/share}}/letibot"
case "$data" in
  /*) ;;
  *) data="$HOME/.local/share/letibot" ;;
esac
echo "$root"
echo "$data"
if [ -f "$data/shared.db" ]; then echo split; else echo unsplit; fi
if [ -f "$root/.letibot/{legacy}" ]; then echo legacy; else echo none; fi
"#,
        root = sh_quote(root)?,
        legacy = LEGACY_FILE
    ))
}

/// The four lines, into the two paths. The data directory is the answer that matters; the flags
/// say what is already in it.
fn parse_far_store(said: &str) -> Result<FarStore, String> {
    let mut lines = said.lines();
    let root = lines.next().unwrap_or_default().trim().to_string();
    let data = lines.next().unwrap_or_default().trim().to_string();
    if data.is_empty() {
        return Err("no data directory in the answer".to_string());
    }
    let legacy = lines.nth(1).is_some_and(|flag| flag.trim() == "legacy");
    Ok(far_stores(&root, &data, legacy))
}

/// The two paths for one box.
///
/// The WRITE is always the box's own data directory - the store that box's build opens for
/// `--store DIR` (crates/harnessd/src/config.rs `store_at`), which is the store its daemon, its
/// launcher and `letibot --session ID` read. `{root}/.letibot/sessions.db`, which is what this
/// verb used to write, is invisible to all three: mac1 #4664, where `--to arangodb1` carried 43
/// transcripts and 22401 items into a file arangodb1 then refused to open. A box whose ONLY store
/// is a legacy `sessions.db` is not migrated into it either - the move makes the set that box's
/// build reads, and the refusal says which file lacks which column.
///
/// The READ looks at that legacy file too, second: a session an OLDER build parked there is a
/// session that still has to be able to come home.
fn far_stores(root: &str, data: &str, legacy: bool) -> FarStore {
    let mut read = vec![data.to_string()];
    if legacy {
        read.push(format!("{root}/.letibot/{LEGACY_FILE}"));
    }
    FarStore {
        write: data.to_string(),
        read,
    }
}

/// Which store a verb acts on: the path it named, else the one the environment names, else this
/// box's data DIRECTORY. Not the `sessions.db` file beside it: on a split box that file is what
/// the set was carved out of and holds no session, and a default that points at it makes every
/// verb that runs without `--store` answer from an empty store. A path INSIDE the data directory
/// is still that store - [`open_store`] reads it as one.
fn store_path_of(
    named: Option<PathBuf>,
    from_env: Option<&std::ffi::OsStr>,
    data: &Path,
) -> PathBuf {
    named
        .or_else(|| {
            from_env
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| data.to_path_buf())
}

/// The store a verb opens, and which file of it the session's rows are in - decided by the
/// session's ID, never by a hash of the folder the verb was typed in.
///
/// Three shapes arrive here: a data directory, one of its files (`shared.db`, the `sessions.db`
/// a split was carved out of, or `projects/<key>.db` - which is what `letibot --migrate` used to
/// be handed, hashed from the cwd), and a single-file store (a pre-split box, and a host's).
///
/// For a set the project file is the one the session's OWN row names - `session.project` in
/// `shared.db`, the store of record. `project_key(workspace_root)` is NOT that key for a session
/// that has moved once (an import rewrites the workspace and keeps the key) or whose daemon was
/// opened in another folder, and the file that hash names answers *no such session* - or, worse,
/// exports a conversation with no transcript and says it carried nothing.
///
/// A `sessions.db` beside a `shared.db` is never opened as a store: the file is what the split
/// carved the set out of, and `Store::open` on a missing one would CREATE a full-schema file
/// beside the set that no daemon reads and that hides its sessions from `--sessions`.
pub(crate) fn open_store(path: &Path, session: Option<&str>) -> Result<Store, String> {
    open_store_at(path, session, None, false)
}

/// `open_store` for the one step that writes a session into a project file that may not exist
/// yet: an import. The set is created, and a session with no row here is filed under
/// `new_project` - the destination workspace's key, which is what the daemon started there
/// hashes to, so the rows and the daemon agree before the first turn.
pub(crate) fn open_store_for_import(
    path: &Path,
    session: &str,
    new_project: &str,
) -> Result<Store, String> {
    open_store_at(path, Some(session), Some(new_project), true)
}

/// The store a READ acts on, out of the candidates in the order they were given: the first that
/// opens AND holds the session. Two shapes make this a list rather than one path - a host keeps its
/// sessions in its data directory, and a session an older `--migrate` left is in the single file
/// inside its migration root. The order is the caller's, and the real store comes first.
///
/// When none of them holds it, the FIRST store that opened is the answer rather than a refusal:
/// `--describe-session` means *not here* by printing `null`, which is how a move reads a session
/// that is not on that box, and a mark of a session that is nowhere is the verb's own message to
/// give. A candidate that would not open at all (a box whose data directory has nothing in it yet)
/// is passed over, because that is not a reason to refuse a session its legacy file does hold.
fn open_store_for_read(paths: &[PathBuf], session: &str) -> Result<Store, String> {
    let mut opened: Option<Store> = None;
    let mut why = String::new();
    for path in paths {
        match open_store(path, Some(session)) {
            Ok(store) => {
                let holds = store
                    .session(session)
                    .map(|row| row.is_some())
                    .unwrap_or(false);
                if holds {
                    return Ok(store);
                }
                if opened.is_none() {
                    opened = Some(store);
                }
            }
            // The first refusal is the one worth reading: it is about the store the caller put
            // first, which is the one its own `--store` named.
            Err(e) if why.is_empty() => why = format!("{}: {e}", path.display()),
            Err(_) => {}
        }
    }
    match opened {
        Some(store) => Ok(store),
        None => Err(why),
    }
}

fn open_store_at(
    path: &Path,
    session: Option<&str>,
    new_project: Option<&str>,
    create: bool,
) -> Result<Store, String> {
    let Some(dir) = data_dir_of(path) else {
        // One file is one store: a pre-split box named its file, and a host's store is one.
        return Store::open(path).map_err(|e| e.to_string());
    };
    let shared = dir.join(SHARED_FILE);
    let legacy = dir.join(LEGACY_FILE);
    // A split set - or a directory mid-carve, where the old file is still there, projects are
    // carved, and `shared.db` is not written yet. Both are the set's door, which knows which
    // rows still live in the old file and which have moved out of it.
    if shared.is_file() || (legacy.is_file() && carved_projects(&dir)) {
        let key = project_key_of(&dir, session, new_project);
        return match create {
            true => Store::open_set(&dir, &key),
            false => Store::open_set_existing(&dir, &key),
        }
        .map_err(|e| e.to_string());
    }
    if legacy.is_file() {
        // Never carved: that file IS the store, and nothing is made beside it.
        return Store::open(&legacy).map_err(|e| e.to_string());
    }
    match create {
        // A destination with nothing in it yet: the first move to a box makes its store.
        true => Store::open_set(&dir, &project_key_of(&dir, session, new_project))
            .map_err(|e| e.to_string()),
        false => Err(format!(
            "{} holds no {SHARED_FILE} and no {LEGACY_FILE}, so there is no store there to read. \
             A move TO a box is the step that makes one.",
            dir.display()
        )),
    }
}

/// The data DIRECTORY a store path names, or `None` for a path that is a single store file.
/// A file INSIDE a data directory is read as the store it is inside rather than as a store of
/// its own: `shared.db` is that directory's index, the `sessions.db` beside it is what the set
/// was carved out of, and `projects/<key>.db` is one project of it - the shape the launcher used
/// to hand `letibot --migrate`, hashed from the folder the command was typed in.
fn data_dir_of(path: &Path) -> Option<PathBuf> {
    if path.is_dir() {
        return Some(path.to_path_buf());
    }
    let dir = path.parent()?;
    if dir.join(SHARED_FILE).is_file() {
        return Some(dir.to_path_buf());
    }
    // `projects/<key>.db`: the store is the directory ABOVE this one, when that is a data dir.
    if dir.file_name().is_some_and(|name| name == PROJECTS_DIR)
        && let Some(data) = dir.parent().filter(|data| data.join(SHARED_FILE).is_file())
    {
        return Some(data.to_path_buf());
    }
    // A path that is NOT THERE and is not named like a store FILE is a data directory with nothing
    // in it yet: the first move to a box, whose `~/.local/share/letibot` nobody has made. Read it as
    // a file and `Store::open` CREATES a store named `letibot` inside `~/.local/share`, which no
    // daemon reads and every later verb then answers from. The same reading `harnessd` applies to
    // `--store DIR` versus `--store FILE.db` (crates/harnessd/src/config.rs `store_at`).
    if !path.is_file() && path.extension().is_none_or(|ext| ext != "db") {
        return Some(path.to_path_buf());
    }
    None
}

/// Are there project files under `dir`? With the old `sessions.db` still there and no
/// `shared.db`, that is a carve in progress: a carved project's rows are OUT of the old file,
/// and reading only that file would answer a session with no history.
fn carved_projects(dir: &Path) -> bool {
    std::fs::read_dir(dir.join(PROJECTS_DIR))
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "db"))
        })
        .unwrap_or(false)
}

/// The project file a verb reads for `session`: the key its own row records in the index. When
/// the row names none - a session written before the column, or one no daemon claimed - the key
/// its folder hashes to is the best guess there is, because it is what the daemon that wrote the
/// row used. A session the index does not hold answers `new_project` (an import's destination
/// workspace) or [`NO_PROJECT`], and the set opens without that project file - which is what
/// makes the refusal honest.
fn project_key_of(dir: &Path, session: Option<&str>, new_project: Option<&str>) -> String {
    let unplaced = || new_project.unwrap_or(NO_PROJECT).to_string();
    let Some(id) = session else {
        return unplaced();
    };
    let Ok(index) = Store::open_reader(&dir.join(SHARED_FILE)) else {
        return unplaced();
    };
    match index.session_project(id).ok().flatten().or_else(|| {
        index
            .session_workspace(id)
            .ok()
            .flatten()
            .map(|workspace| letibot_tokencore::migrate_split::project_key(&workspace))
    }) {
        Some(key) => key,
        None => unplaced(),
    }
}

/// What to say when an id is not in the store the verb was pointed at: the file it was looked
/// for in, and what this box's index says about the id. `no session` alone sent an operator who
/// knew the session existed hunting for a store that was never the problem.
fn no_session(path: &Path, session: &str) -> String {
    let looked_in = match data_dir_of(path) {
        Some(dir) => dir,
        None => path.to_path_buf(),
    };
    let says = match data_dir_of(path) {
        Some(dir) => match Store::open_reader(&dir.join(SHARED_FILE)).ok() {
            Some(index) => match index.session_project(session).ok().flatten() {
                Some(key) => format!(
                    "{SHARED_FILE} there HAS its row, in project {key}, and the file it names is \
                     {file}.",
                    file = dir.join(PROJECTS_DIR).join(format!("{key}.db")).display()
                ),
                None => format!(
                    "{SHARED_FILE} there has no row for it at all - `letibot session list` prints \
                     the ids it does have."
                ),
            },
            None => format!("its {SHARED_FILE} is not there to read."),
        },
        None => format!(
            "{single} is a single-file store, so that file is the only one read.",
            single = path.display()
        ),
    };
    format!(
        "no session {session} in {here}. {says} Nothing was moved. (A session that lives on a \
         host has a row here saying where.)",
        here = looked_in.display()
    )
}

/// The key a caller with no session names: the one `letibot gc` uses for an owner that has no
/// repository, so an unplaceable question and an unplaceable act look at one file.
const NO_PROJECT: &str = "000000000000";

/// The checkout this binary was built from: walk up from the executable and take the first
/// directory that looks like this tree.
fn default_src() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent()?.to_path_buf();
    for _ in 0..4 {
        if dir.join("crates/harnessd").is_dir() && dir.join("Cargo.toml").is_file() {
            return Some(dir);
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

/// Every flag, its default, and one runnable example. The synopsis alone made a person read
/// the launcher's prose to learn that `--to local` is how a move comes back.
fn usage() -> String {
    "\
letibot migrate SESSION --to HOST [--tree git|rsync|there] [--host-path DIR]
                [--copy-keys] [--hosts FILE] [--store PATH]
                [--src DIR] [--patience SECS] [--build-timeout SECS]
  Moves a session's whole daemon - its rows, its workspace and a harnessd on the host -
  and leaves a marked copy here. `--to local` brings it back.

  A host whose installed harnessd (~/.local/bin, the fleet deploy) is THIS build runs
  the session as it stands and nothing is compiled there; why it could not be used is
  said either way, and the tree is then bundled and built with cargo, offline. `--src`
  is asked for only when a build is needed: no tree, and no flag for it, on a box that
  already runs this build.

  SESSION                 the session to move (`letibot session list` lists them)
  --to local|NAME         where it goes: `local`, or a `[host.NAME]` in the host table;
                          required, unless --reattach
  --tree git|rsync|there  how the workspace gets there. `git` bundles the repository's
                          HEAD and checks it out on the far side; `rsync` copies a plain
                          folder that is no repository (excluding `target/` and anything
                          the folder's own `.letibotignore` names); `there` copies
                          nothing and checks that the folder is already on that box.
                          Default: `git` for a repository, `rsync` for a folder going out,
                          and `there` for a folder coming home - a move back copies
                          nothing unless you say `--tree rsync`.
  --host-path DIR         where the workspace lives on the destination (default: the same
                          absolute path; coming home, the folder this session's row names
                          here). The moved session's workspace row is rewritten to it.
                          Names nothing with `--tree git`, which places its own checkout.
  --copy-keys             copy this box's providers.toml to the host, mode 600, never printed
  --hosts FILE            the host table (default $LETIBOT_HOSTS, else
                          ~/.config/letibot/hosts.toml)
  --store PATH            the store: a data directory, or any file inside one (default
                          $LETIBOT_STORE, else ~/.local/share/letibot - the DIRECTORY, never
                          the legacy sessions.db beside it). The session's own row in shared.db
                          says which project file its history is in; the folder this verb was
                          typed in says nothing. On a HOST the rows go into that box's own data
                          directory - the store its daemon and its `letibot --session` read - and
                          a box whose only store is a legacy sessions.db is refused rather than
                          migrated into a file nothing on it opens.
  --src DIR               the checkout to build on the host (default: the tree this binary
                          was built from, else $LETIBOT_SRC). Only needed when the host has
                          to compile.
  --patience SECS         how long to wait for the session to go quiet (default 60)
  --build-timeout SECS    how long the host's cargo build, or a folder copy, may take
                          (default 1800)

  example:
    letibot migrate s-1789919514688401228 --to lab2x1
    letibot migrate s-1789919514688401228 --to arangodb1 --tree there

letibot --reattach SESSION   re-establish a moved session's daemon and forwarded socket"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The script's arguments in the shape the tests read it by: the same call `start_daemon`
    /// makes, with the host's paths.
    fn script_for(seat: &Seat, provider: Option<&str>) -> String {
        daemon_start_script(
            &Launch {
                dir: "/h/.letibot",
                socket: "/h/.letibot/s-1789919514688401228.sock",
                log: "/h/.letibot/s-1789919514688401228.log",
                workspace: "/h/letibot-remote/letibot/123456789012",
                bin: "/h/.letibot/bin",
                store: "/h/.local/share/letibot",
                session: "s-1789919514688401228",
            },
            seat,
            provider,
        )
        .expect("a script from paths with no quote in them")
    }

    /// The daemon a move starts carries the seat the source RECORDED. `harnessd`'s own default is
    /// no shell (`allow_bash` is false) and a destination's store has no point row for a folder it
    /// has just been handed, so a script without these opens a session that cannot run a command -
    /// which is what a session moved to arangodb1 came back saying (#4700).
    #[test]
    fn the_daemon_script_carries_the_recorded_point_the_shell_and_the_grants() {
        let seat = Seat {
            mode: Some("writes allowed".into()),
            mode_from: Some("session".into()),
            bash: Some(true),
            grants_ro: vec!["/home/dead/.cargo".into(), "/home/dead/.rustup".into()],
            mode_unreadable: None,
        };
        let script = script_for(&seat, Some("kimi-code-global"));
        for want in [
            "--mode 'writes allowed'",
            "--provider 'kimi-code-global'",
            "--bash",
            "--grant-ro '/home/dead/.cargo'",
            "--grant-ro '/home/dead/.rustup'",
            "--idle-exit '0'",
            "--no-queue",
        ] {
            assert!(
                script.contains(want),
                "the daemon's argv lacks {want}:\n{script}"
            );
        }
        // A grant is only handed where the box has it: the launcher checks before it passes one,
        // and a `--grant-ro` for a missing directory is a daemon that refuses to start.
        assert!(
            script.contains("if [ -e '/home/dead/.cargo' ]; then"),
            "a grant is passed unconditionally:\n{script}"
        );
    }

    /// A source that recorded no shell is honoured: adding one would hand the session a tool the
    /// operator had taken away, and a move is not the place to widen a seat.
    #[test]
    fn a_source_that_recorded_no_shell_is_started_with_none() {
        let seat = Seat {
            bash: Some(false),
            ..Seat::default()
        };
        let script = script_for(&seat, None);
        assert!(
            !script.contains("--bash"),
            "a shell was added to a seat without one:\n{script}"
        );
        assert!(
            !script.contains("--mode"),
            "nothing recorded a point: {script}"
        );
        assert!(
            !script.contains("--provider"),
            "nothing pinned a door: {script}"
        );
    }

    /// A point this build cannot name is SAID and not passed: `harnessd` refuses a `--mode` it
    /// cannot parse, and a session whose daemon will not start is worse than one that opens at the
    /// box's default with the reason in the output.
    #[test]
    fn a_point_this_build_cannot_name_is_said_rather_than_passed() {
        let seat = Seat {
            mode_unreadable: Some("its own row says `hyperdrive`: no such point".into()),
            ..Seat::default()
        };
        let script = script_for(&seat, None);
        assert!(
            !script.contains("--mode"),
            "an unreadable point was passed on:\n{script}"
        );
        let line = seat_line(&seat, "lab2x1", "arangodb1", None);
        assert!(line.contains("NO POINT"), "{line}");
        assert!(line.contains("hyperdrive"), "{line}");
    }

    /// Where each answer came from is in the line, because all of them are read off a box the
    /// operator has just left - and an unrecorded shell is the launcher's default, not a fact.
    #[test]
    fn the_seat_line_names_where_each_answer_came_from() {
        let line = seat_line(
            &Seat {
                mode: Some("allow-all".into()),
                mode_from: Some("project".into()),
                bash: None,
                grants_ro: vec!["/home/dead/.cargo".into()],
                mode_unreadable: None,
            },
            "lab2x1",
            "arangodb1",
            Some("kimi-code-global"),
        );
        assert!(line.contains("`allow-all`"), "{line}");
        assert!(line.contains("lab2x1"), "{line}");
        assert!(line.contains("the launcher's default"), "{line}");
        assert!(line.contains("1 read-only grant"), "{line}");
        assert!(line.contains("kimi-code-global"), "{line}");
    }

    /// The far box answers the seat as an object; a box on an older build answers none, which reads
    /// as "nothing recorded" rather than as a crash or a guess.
    #[test]
    fn a_far_answer_carries_the_seat_and_an_older_box_carries_none() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"id":"s-1","workspace_root":"/h/r/1234","items":3,"model_id":"m",
                "provider_choice":"kimi-code-global/k3.1-pro",
                "seat":{"mode":"allow-all","mode_from":"project","bash":false,
                        "grants_ro":["/h/.cargo"],"mode_unreadable":null}}"#,
        )
        .unwrap();
        let facts = facts_of(&v);
        assert_eq!(facts.seat.mode.as_deref(), Some("allow-all"));
        assert_eq!(facts.seat.mode_from.as_deref(), Some("project"));
        assert_eq!(facts.seat.bash, Some(false));
        assert_eq!(facts.seat.grants_ro, vec!["/h/.cargo".to_string()]);
        assert_eq!(answers_word(&facts), "kimi-code-global/k3.1-pro");

        let older: serde_json::Value =
            serde_json::from_str(r#"{"id":"s-1","workspace_root":"/w"}"#).unwrap();
        assert_eq!(facts_of(&older).seat, Seat::default());
    }

    /// The file's grammar, and that a typo is refused rather than ignored - through the one
    /// reader this box has, `crates/tools`'s: a migration and a remote session
    /// must not read one file two ways.
    #[test]
    fn a_hosts_file_is_read_and_a_key_it_does_not_have_is_refused() {
        let hosts = Hosts::parse(
            "[host.lab2x1]\nhostname = \"lab2x1\"\nuser = \"dead\"\n\
             key = \"~/.config/letibot/keys/headless\"\npath = [\"~/.cargo/bin\"]\n\
             root = \"~/letibot-remote\"\n",
        )
        .expect("a well-formed file");
        let host = hosts.get("lab2x1").expect("the host");
        assert_eq!(host.hostname, "lab2x1");
        assert_eq!(host.user.as_deref(), Some("dead"));
        assert!(
            host.key
                .as_ref()
                .is_some_and(|k| k.ends_with("keys/headless")),
            "a `~` in a key is this machine's home: {:?}",
            host.key
        );
        assert_eq!(host.path, vec!["~/.cargo/bin".to_string()]);
        assert_eq!(host.root, "~/letibot-remote");
        // `root` is the one key with a default: a host that omits it places work where one that
        // says so does.
        let defaulted = Hosts::parse("[host.a]\nhostname = \"a\"\nuser = \"u\"\n").unwrap();
        assert_eq!(defaulted.get("a").unwrap().root, "~/letibot-remote");

        let why = Hosts::parse("[host.a]\nhostname = \"a\"\nuser = \"u\"\nkeyy = \"x\"\n")
            .expect_err("a key this file does not have");
        assert!(why.contains("keyy"), "{why}");
    }

    /// An empty or absent `[host]` table is no hosts, not an error: the file is the operator's and
    /// a fresh box has none.
    #[test]
    fn a_file_with_no_hosts_is_not_an_error() {
        assert_eq!(Hosts::parse("").unwrap().names().len(), 0);
        assert_eq!(Hosts::parse("[other]\nx = 1\n").unwrap().names().len(), 0);
    }

    /// The branch suffix is the id's tail, and a short id is still itself.
    #[test]
    fn the_short_id_is_the_tail_of_the_session_id() {
        assert_eq!(short_id("s-1789919514688401228"), "88401228");
        assert_eq!(short_id("s-1"), "s-1");
        assert_eq!(short_id(""), "session");
    }

    /// A path with a quote in it is refused rather than mangled - the one thing this module's
    /// quoting cannot carry.
    #[test]
    fn a_path_with_a_quote_cannot_be_quoted_and_says_so() {
        assert_eq!(sh_quote("/a/b c").unwrap(), "'/a/b c'");
        let why = sh_quote("/a/it's").expect_err("a quote cannot be quoted");
        assert!(why.contains("single quote"), "{why}");
    }

    /// The tail of a failure is what a refusal shows, and it is the LAST lines, not the first.
    #[test]
    fn a_failure_tail_is_the_end_of_it() {
        assert_eq!(tail("a\nb\nc\nd\ne\nf\n"), "c · d · e · f");
        assert_eq!(tail("\n\n"), "");
    }

    /// A split box is not given a second `sessions.db`: a path beside a `shared.db` opens the
    /// session's own project file, never a new full-schema file that hides the set from
    /// `--sessions`.
    #[test]
    fn a_split_box_is_not_given_a_stray_sessions_db() {
        let dir = std::env::temp_dir().join(format!(
            "letibot-migrate-split-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let workspace = "/w/here";
        let key = letibot_tokencore::migrate_split::project_key(workspace);
        let set = Store::open_set(&dir, &key).expect("a split set");
        set.put_session(&letibot_tokencore::store::SessionRecord {
            id: "s-1".into(),
            title: Some("a conversation".into()),
            model_id: "qwen".into(),
            dialect_sha: "aa".repeat(32),
            workspace_root: workspace.into(),
            owner: "op".into(),
            approvers: vec![],
            role: None,
            parent_session_id: None,
        })
        .unwrap();
        let legacy = dir.join("sessions.db");
        assert!(!legacy.exists());

        let store = open_store(&legacy, Some("s-1")).expect("the set opens");
        assert!(
            !legacy.exists(),
            "a full-schema sessions.db was created beside the set"
        );
        assert!(
            store.session("s-1").unwrap().is_some(),
            "the session is read through the set's own project file"
        );
        drop((set, store));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A split set holding one session filed under a key its folder does NOT hash to - which is
    /// what every moved session is, since an import rewrites `workspace_root` and keeps the row's
    /// `project`. The folder's own hash is a key with a real project file of its own (mac1's
    /// `77ef789ede8c` was the letibot checkout's), so reading the wrong file answers with a store
    /// that simply does not hold the session rather than with an error.
    fn a_set_where_the_row_and_the_folder_disagree(session: &str) -> (PathBuf, String, String) {
        let dir = std::env::temp_dir().join(format!(
            "letibot-migrate-row-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let key = letibot_tokencore::migrate_split::project_key;
        let recorded = key("/w/arangodb");
        let by_folder = key("/w/arangodb/planner-loop");
        assert_ne!(recorded, by_folder, "the two keys must disagree");
        let row = |id: &str, workspace: &str| letibot_tokencore::store::SessionRecord {
            id: id.into(),
            title: Some(id.into()),
            model_id: "qwen".into(),
            dialect_sha: "aa".repeat(32),
            workspace_root: workspace.into(),
            owner: "op".into(),
            approvers: vec![],
            role: None,
            parent_session_id: None,
        };
        {
            let set = Store::open_set(&dir, &recorded).expect("the session's own project");
            set.put_session(&row(session, "/w/arangodb/planner-loop"))
                .unwrap();
            let prefix = letibot_tokencore::store::StablePrefixRecord {
                dialect_sha: "aa".repeat(32),
                system: "you are a harness".into(),
                tools_json: vec![r#"{"name":"read"}"#.into()],
                h_init: letibot_tokencore::ledger::hash_tokens(&[1, 2, 3, 4]),
                tokens: vec![1, 2, 3, 4],
                vocab_source: "/models/x.gguf".into(),
                effort: None,
            };
            let prefix_id = set.put_stable_prefix(&prefix).unwrap();
            set.put_transcript("tr-1", session, &prefix_id).unwrap();
        }
        // The project the folder's hash names, holding a session of its own.
        let other = Store::open_set(&dir, &by_folder).expect("the folder's own project");
        other
            .put_session(&row("s-in-another-project", "/w/arangodb/planner-loop"))
            .unwrap();
        drop(other);
        (dir, recorded, by_folder)
    }

    /// mac1 #4632, measured at c2909d15c: `letibot migrate s-1796124070089117000 --to arangodb1`
    /// from `~/Projects/letibot/letibot` said `no session … in projects/77ef789ede8c.db`. The
    /// launcher handed the verb this folder's project file and the verb took the session's project
    /// from a hash of its workspace, so it opened a project that never held the session. The id is
    /// the whole question: its row in `shared.db` names the file.
    #[test]
    fn a_session_is_found_by_its_id_and_not_by_a_hash_of_its_folder() {
        let (dir, recorded, by_folder) = a_set_where_the_row_and_the_folder_disagree("s-1");
        let named = dir.join(PROJECTS_DIR).join(format!("{by_folder}.db"));
        assert!(
            named.is_file(),
            "the wrong file is a real project of the set"
        );
        let store = open_store(&named, Some("s-1")).expect("the store the id lives in");
        assert!(
            store.session("s-1").unwrap().is_some(),
            "the row names project {recorded} and a hash of the folder names {by_folder}: the row \
             answers"
        );
        let transfer = store.export_session("s-1").expect("the session exports");
        assert_eq!(
            rows(&transfer, "transcript"),
            1,
            "…with the history that is in the file the row names, not an empty conversation"
        );
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where the store is, as an operator spells it: the data directory, its index, the stale
    /// `sessions.db` beside it, or one project file of it. All four name the same store, and none
    /// of them makes the verb read the wrong session or create a file.
    #[test]
    fn every_way_of_naming_the_store_is_the_same_store() {
        let (dir, _recorded, by_folder) = a_set_where_the_row_and_the_folder_disagree("s-1");
        // A file from before the split, sitting beside the index: the thing mac1's `--store` found.
        let legacy = dir.join(LEGACY_FILE);
        std::fs::write(
            &legacy,
            "a store from before the split, holding nothing readable",
        )
        .unwrap();
        for path in [
            dir.clone(),
            dir.join(SHARED_FILE),
            legacy.clone(),
            dir.join(PROJECTS_DIR).join(format!("{by_folder}.db")),
        ] {
            let store = open_store(&path, Some("s-1"))
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert!(
                store.session("s-1").unwrap().is_some(),
                "{} names the store the session is in",
                path.display()
            );
            assert_eq!(
                rows(&store.export_session("s-1").unwrap(), "transcript"),
                1,
                "{}",
                path.display()
            );
            drop(store);
        }
        assert_eq!(
            std::fs::read_to_string(&legacy).unwrap(),
            "a store from before the split, holding nothing readable",
            "the stale file beside the set is never opened, let alone migrated"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A verb run without `--store` reads the data DIRECTORY. Not the `sessions.db` beside it: on
    /// a split box that file is what the set was carved out of, and a default that points at it
    /// answers every verb from an empty store - which is what `no such table: session` was.
    #[test]
    fn the_default_store_is_the_data_directory_not_a_file_beside_it() {
        use std::ffi::OsStr;
        let data = PathBuf::from("/home/op/.local/share/letibot");
        assert_eq!(store_path_of(None, None, &data), data);
        assert_ne!(
            store_path_of(None, None, &data),
            data.join(LEGACY_FILE),
            "the legacy file beside the set is not the default"
        );
        // An exported LETIBOT_STORE is honoured - it is how a box points its verbs elsewhere -
        // and an empty one is no answer at all rather than a store named "".
        assert_eq!(
            store_path_of(None, Some(OsStr::new("/else/where")), &data),
            PathBuf::from("/else/where")
        );
        assert_eq!(store_path_of(None, Some(OsStr::new("")), &data), data);
        // A path the operator typed beats both.
        assert_eq!(
            store_path_of(
                Some(PathBuf::from("/given")),
                Some(OsStr::new("/else/where")),
                &data
            ),
            PathBuf::from("/given")
        );
    }

    /// A directory of one test's own, with nothing in it.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "letibot-migrate-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The far box's own data directory, answered by the script rather than by Rust: the rule
    /// lives in `letibot_paths` and has to be spelled in sh, because the box may not have a
    /// letibot binary on it yet to be asked. Four readings of the XDG rule, run for real.
    #[test]
    fn the_far_probe_answers_the_data_dir_rule_in_shell() {
        let root = scratch("probe-root");
        let home = scratch("probe-home");
        let run = |xdg: Option<&str>| -> (String, String, String, String) {
            let mut cmd = std::process::Command::new("sh");
            cmd.arg("-c")
                .arg(far_store_probe(&root.display().to_string()).unwrap());
            cmd.env("HOME", &home);
            cmd.env_remove("XDG_DATA_HOME");
            if let Some(v) = xdg {
                cmd.env("XDG_DATA_HOME", v);
            }
            let out = cmd.output().expect("the probe script ran in sh");
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.to_string())
                .collect();
            assert_eq!(lines.len(), 4, "four answers, got {lines:?}");
            (
                lines[0].clone(),
                lines[1].clone(),
                lines[2].clone(),
                lines[3].clone(),
            )
        };

        // No `XDG_DATA_HOME`: `$HOME/.local/share/letibot`, the same path `letibot_paths` gives.
        let (said_root, data, split, legacy) = run(None);
        assert_eq!(
            PathBuf::from(&said_root),
            root.canonicalize().unwrap_or(root.clone())
        );
        assert_eq!(
            PathBuf::from(&data),
            letibot_paths::data_dir_in(&letibot_paths::Env {
                home: Some(home.as_os_str().to_os_string()),
                ..Default::default()
            })
            .expect("the same rule, from the resolver itself"),
            "the shell and `letibot_paths` answer one data directory"
        );
        assert_eq!(split, "unsplit", "nothing is there yet");
        assert_eq!(legacy, "none");

        // `XDG_DATA_HOME` set: under it, exactly as the resolver puts it.
        let (_, data, _, _) = run(Some("/srv/xdg"));
        assert_eq!(data, "/srv/xdg/letibot");

        // A RELATIVE `XDG_DATA_HOME` is unset, which is the XDG reading `absolute()` applies - a
        // relative one would resolve against whatever directory the ssh command landed in.
        let (_, data, _, _) = run(Some("relative"));
        assert_eq!(
            PathBuf::from(&data),
            home.join(".local/share/letibot"),
            "a relative XDG_DATA_HOME is no answer"
        );

        // The two flags, on a box that has a split store and a legacy host file.
        std::fs::create_dir_all(home.join(".local/share/letibot")).unwrap();
        std::fs::write(home.join(".local/share/letibot/shared.db"), "").unwrap();
        std::fs::create_dir_all(root.join(".letibot")).unwrap();
        std::fs::write(root.join(".letibot").join(LEGACY_FILE), "").unwrap();
        let (_, _, split, legacy) = run(None);
        assert_eq!(split, "split", "its index is there");
        assert_eq!(
            legacy, "legacy",
            "and so is a host store from an older move"
        );
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(home);
    }

    /// Which store a host's answers make. The WRITE is always the box's own data directory - the
    /// store that box's daemons read - and never the `{root}/.letibot/sessions.db` an older move
    /// wrote, because a daemon reading the split set cannot see a single file beside the root. A
    /// READ looks there too, in order: a session an older build parked there still has to be able
    /// to come home.
    #[test]
    fn a_host_writes_its_own_store_and_reads_the_legacy_file_too() {
        // No legacy host file: one store, the box's own, and nothing else to try. Whether that
        // directory already holds its index changes nothing here - the far binary reads the files.
        let far = far_stores("/srv/letibot-host", "/home/op/.local/share/letibot", false);
        assert_eq!(far.write, "/home/op/.local/share/letibot");
        assert_eq!(
            far.read,
            vec!["/home/op/.local/share/letibot"],
            "nothing else to try"
        );

        // A legacy host file as well: still written only to the real store, read from both.
        let far = far_stores("/srv/letibot-host", "/home/op/.local/share/letibot", true);
        assert_eq!(
            far.write, "/home/op/.local/share/letibot",
            "never into the legacy file"
        );
        assert_eq!(
            far.read,
            vec![
                "/home/op/.local/share/letibot".to_string(),
                format!("/srv/letibot-host/.letibot/{LEGACY_FILE}")
            ],
            "the real store first, the parked one second"
        );
    }

    /// A path that is not there and is not named like a store FILE is a data directory with no
    /// store in it yet - the same reading `harnessd` applies to `--store DIR` vs `--store FILE.db`.
    /// Opened as a file it would CREATE one: an empty store named `letibot` inside `~/.local/share`,
    /// which no daemon reads and which then makes every later verb answer from nothing.
    #[test]
    fn a_path_that_is_not_there_and_is_not_a_file_is_no_store_to_read() {
        let home = scratch("missing-store");
        let data = home.join(".local/share/letibot");
        assert_eq!(
            data_dir_of(&data),
            Some(data.clone()),
            "a directory, not yet"
        );
        let why = match open_store(&data, Some("s-1")) {
            Ok(_) => panic!("there is no store there to read"),
            Err(why) => why,
        };
        assert!(
            why.contains(SHARED_FILE),
            "the refusal says what it looked for: {why}"
        );
        assert!(
            !data.exists(),
            "and a question created a store where there was none"
        );
        // A `.db` name is still a file: a pre-split box, and a host's store, are one file.
        assert_eq!(data_dir_of(&home.join("elsewhere.db")), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The read finds the row wherever it is parked, and answers the FIRST store it opened when
    /// none of them holds it - which is what keeps `--describe-session` answering `null` (a move
    /// reads that as *not here*) instead of refusing over a store that opened fine.
    #[test]
    fn a_read_tries_the_stores_in_order_and_answers_the_first_it_opened() {
        let workspace = "/w/parked";
        let key = letibot_tokencore::migrate_split::project_key(workspace);
        let row = letibot_tokencore::store::SessionRecord {
            id: "s-parked".into(),
            title: Some("parked on a host".into()),
            model_id: "qwen".into(),
            dialect_sha: "aa".repeat(32),
            workspace_root: workspace.into(),
            owner: "op".into(),
            approvers: vec![],
            role: None,
            parent_session_id: None,
        };

        // The row is in the SECOND store - the legacy host file an older move wrote.
        let box_home = scratch("read-two");
        let data = box_home.join(".local/share/letibot");
        std::fs::create_dir_all(&data).unwrap();
        let empty_set = Store::open_set(&data, &key).expect("the box's own set, empty of it");
        drop(empty_set);
        let legacy = box_home.join("host-root/.letibot").join(LEGACY_FILE);
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        Store::open(&legacy)
            .expect("the legacy host store")
            .put_session(&row)
            .expect("the row the older move left");
        let found = open_store_for_read(&[data.clone(), legacy.clone()], "s-parked")
            .expect("the second store holds it");
        assert!(
            found.session("s-parked").unwrap().is_some(),
            "a session parked in the legacy file is still found"
        );
        assert_eq!(
            found.path(),
            Some(legacy.as_path()),
            "and the answer came from that file, not from the empty set"
        );

        // Neither holds it: the FIRST store is returned, so the verb's own refusal is the answer.
        let none = open_store_for_read(&[data.clone(), legacy.clone()], "s-nowhere")
            .expect("a store opens, and the verb says what it means");
        assert_eq!(
            none.path(),
            Some(data.join(SHARED_FILE).as_path()),
            "the first store is the one that answers"
        );

        // A first store that opens and does not hold it is passed over too: the row is the
        // question, and the store that answers it is the one the verb runs on.
        let second = open_store_for_read(&[box_home.join("empty.db"), legacy.clone()], "s-parked")
            .expect("the store that holds it answers");
        assert!(second.session("s-parked").unwrap().is_some());
        assert_eq!(second.path(), Some(legacy.as_path()));
        let _ = std::fs::remove_dir_all(&box_home);
    }

    /// `no session` alone sent an operator who KNEW the session existed hunting for a store that
    /// was never the problem. The refusal names the store it looked in and what the index there
    /// says about the id.
    #[test]
    fn a_missing_session_is_refused_with_what_the_index_says() {
        let (dir, recorded, by_folder) = a_set_where_the_row_and_the_folder_disagree("s-1");
        let why = no_session(
            &dir.join(PROJECTS_DIR).join(format!("{by_folder}.db")),
            "s-nope",
        );
        assert!(why.contains("s-nope"), "{why}");
        assert!(
            why.contains(&dir.display().to_string()),
            "names the store it looked in: {why}"
        );
        assert!(
            why.contains(SHARED_FILE) && why.contains("no row"),
            "says what the index says: {why}"
        );
        // An id the index DOES hold: the refusal points at the project file its row names.
        let why = no_session(&dir, "s-1");
        assert!(why.contains(&recorded), "{why}");
        assert!(why.contains(PROJECTS_DIR), "{why}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- which build runs the session on a host ---------------------------------------

    /// A commit, the way `build.rs` reads one: forty hex.
    const HERE: &str = "5ec7e66f8a1b2c3d4e5f60718293a4b5c6d7e8f9";
    const THERE: &str = "0123456789abcdef0123456789abcdef01234567";
    const VERSION: &str = "0.7.2";
    const DIR: &str = "/home/dead/.local/bin";

    /// The whole point of the row: a host that already has this build runs the session on it,
    /// and the answer is the directory to run it from.
    #[test]
    fn the_installed_harnessd_of_this_build_is_used_and_nothing_is_built() {
        let answer = format!("harnessd {VERSION} {HERE}");
        assert_eq!(
            use_installed_harnessd((VERSION, HERE), Some((DIR, &answer))),
            Ok(DIR),
            "the same version and the same commit is the same build"
        );
    }

    /// A host with nothing installed is the ordinary case, and it is a build - not a refusal.
    #[test]
    fn a_host_with_nothing_installed_builds_the_tree_and_says_why() {
        let why = use_installed_harnessd((VERSION, HERE), None).unwrap_err();
        assert!(why.contains("no harnessd installed"), "{why}");
    }

    /// A different commit is a different build, whatever the version says, and the sentence
    /// names both so the operator can see the gap.
    #[test]
    fn an_installed_harnessd_from_another_commit_builds_and_names_both() {
        let answer = format!("harnessd {VERSION} {THERE}");
        let why = use_installed_harnessd((VERSION, HERE), Some((DIR, &answer))).unwrap_err();
        assert!(
            why.contains(&short_commit(HERE).to_string())
                && why.contains(short_commit(THERE))
                && !why.contains(HERE),
            "both commits, short: {why}"
        );
    }

    /// The rule that makes the check worth having: a daemon that names NO commit cannot be
    /// proved to be this build - `harnessd --version` printed exactly this for every commit
    /// until R546 - so it is not used.
    #[test]
    fn an_installed_harnessd_that_names_no_commit_is_not_a_match() {
        let why =
            use_installed_harnessd((VERSION, HERE), Some((DIR, "harnessd 0.7.2"))).unwrap_err();
        assert!(why.contains("names no commit"), "{why}");
    }

    /// A `--version` that answers nothing (the flag refused, the binary broken) is the same
    /// ending, said differently.
    #[test]
    fn an_installed_harnessd_that_answers_nothing_is_not_a_match() {
        let why = use_installed_harnessd((VERSION, HERE), Some((DIR, ""))).unwrap_err();
        assert!(why.contains("names no build"), "{why}");
    }

    /// Same commit, another version: the tree moved under the install, and the rows the session
    /// carries are this version's.
    #[test]
    fn an_installed_harnessd_of_another_version_builds() {
        let answer = format!("harnessd 0.6.9 {HERE}");
        let why = use_installed_harnessd((VERSION, HERE), Some((DIR, &answer))).unwrap_err();
        assert!(why.contains("version 0.6.9"), "{why}");
    }

    /// Either side may spell the commit short - a build that baked twelve characters, a checkout
    /// that answers forty - and one commit is one commit.
    #[test]
    fn one_commit_spelled_two_ways_is_one_build() {
        let short = &HERE[..12];
        let answer = format!("harnessd {VERSION} {short}");
        assert_eq!(
            use_installed_harnessd((VERSION, HERE), Some((DIR, &answer))),
            Ok(DIR)
        );
        assert_eq!(
            use_installed_harnessd(
                (VERSION, short),
                Some((DIR, &format!("harnessd {VERSION} {HERE}")))
            ),
            Ok(DIR),
            "a forty-character answer matches a checkout naming twelve"
        );
    }

    /// The probe's two lines, with a login banner in front of them: what the move acts on is
    /// the two it asked for, and everything else is a host's own noise.
    #[test]
    fn the_probe_answer_is_read_and_its_noise_ignored() {
        let text = format!(
            "Last login: Thu Jan 1 00:00:00 2026\nbuilt\t{HERE}\ninstalled\t{DIR}\tharnessd {VERSION} {THERE}\n"
        );
        let have = parse_build_probe(&text);
        assert_eq!(have.built.as_deref(), Some(HERE));
        match &have.installed {
            Some((dir, answer)) => {
                assert_eq!(dir.as_str(), DIR, "the directory the two binaries are in");
                assert_eq!(answer.as_str(), format!("harnessd {VERSION} {THERE}"));
            }
            None => panic!("the installed line was not read: {text:?}"),
        }
        // A host with neither: no build, nothing installed, and no failure.
        let empty = parse_build_probe("");
        assert_eq!(empty, HostBinaries::default());
        // A build there whose marker is empty is not a build at this commit.
        assert_eq!(parse_build_probe("built\t\n").built, None);
    }

    // --- the tree's way -------------------------------------------------------------------

    /// A repository's HEAD is a branch whichever way it travels. A plain folder has no HEAD, so
    /// going out it is copied - and coming home it is NOT, because the folder it comes home to is
    /// the one this box never lost, and overwriting it would be the verb choosing the remote bytes.
    #[test]
    fn a_repository_goes_as_a_branch_and_a_plain_folder_as_a_copy() {
        assert_eq!(decide_tree(true, false), Tree::Git);
        assert_eq!(
            decide_tree(true, true),
            Tree::Git,
            "a checkout comes back as a branch"
        );
        assert_eq!(decide_tree(false, false), Tree::Rsync);
        assert_eq!(
            decide_tree(false, true),
            Tree::There,
            "a move home copies nothing"
        );
    }

    /// A word that is not a way is refused with the three that are: the flag is a choice, so the
    /// refusal answers the choice.
    #[test]
    fn a_tree_word_that_is_not_one_names_the_three_that_are() {
        assert_eq!(Tree::parse("git").unwrap(), Tree::Git);
        assert_eq!(Tree::parse("rsync").unwrap(), Tree::Rsync);
        assert_eq!(Tree::parse("there").unwrap(), Tree::There);
        let why = Tree::parse("copy").unwrap_err();
        for word in ["git", "rsync", "there"] {
            assert!(why.contains(word), "{word} is missing from {why}");
        }
        assert!(
            why.contains("--tree copy"),
            "the wrong word is quoted back: {why}"
        );
    }

    /// The copy leaves `target/` out always, and the folder's own `.letibotignore` lines besides:
    /// blanks and comments dropped, a pattern kept exactly as written - `build/` means "a directory
    /// named build" to rsync and `build` does not, so rewriting one is not this verb's business.
    /// `.git` is NOT excluded: a folder moved with `rsync` on purpose keeps its history.
    #[test]
    fn a_folder_copy_leaves_out_the_build_and_whatever_the_ignore_file_names() {
        let ignore = "# the planner's scratch\nscratch/\n\n  data.parquet  \n";
        assert_eq!(
            rsync_excludes(ignore),
            vec!["target/", "scratch/", "data.parquet"]
        );
        // A folder with no `.letibotignore` still leaves the build out, and nothing else.
        assert_eq!(rsync_excludes(""), vec!["target/"]);
        assert!(
            !rsync_excludes("").iter().any(|p| p.starts_with(".git")),
            "a folder that is a repository keeps its history when rsync is asked for by name"
        );
    }

    /// The argv, with the transport and the excludes in front of the two ends - each end carrying
    /// the trailing slash that says "the contents of this directory, into that one". Without it the
    /// workspace lands nested one directory deeper than the row says it lives.
    #[test]
    fn the_rsync_argv_carries_the_transport_the_excludes_and_two_slashed_ends() {
        let transport = "'/usr/bin/ssh' -o 'ControlPath=/run/letibot/m'";
        let argv = rsync_argv(
            transport,
            "/a/ws",
            "dead@lab2x1:/Users/dead/Projects/planner-loop",
            &["target/".to_string(), "scratch/".to_string()],
        );
        assert_eq!(argv[0], "-a");
        assert_eq!(argv[1], "--rsh");
        assert_eq!(
            argv[2], transport,
            "the connection's own ssh, quoted as rsync splits it"
        );
        assert_eq!(argv[3], "--exclude=target/");
        assert_eq!(argv[4], "--exclude=scratch/");
        assert_eq!(
            argv[5], "/a/ws/",
            "the source ends with the slash rsync reads"
        );
        assert_eq!(
            argv[6], "dead@lab2x1:/Users/dead/Projects/planner-loop/",
            "the destination is the workspace itself, not a directory inside it"
        );
        // An end already spelled with a slash is not given a second one.
        assert_eq!(with_slash("/a/ws/"), "/a/ws/");
    }

    /// The stamp's commit half is the number a host's installed `harnessd` is compared with when no
    /// tree is reachable, and `+unknown` names none - which proves nothing, the same rule that
    /// refuses a host daemon that cannot say what it was built from.
    #[test]
    fn a_build_stamp_that_names_no_commit_is_nothing_to_match() {
        assert_eq!(
            commit_in_stamp("v0.9.22+5ec7e66f8a1b2c3d4e5f60718293a4b5c6d7e8f9").as_deref(),
            Some("5ec7e66f8a1b2c3d4e5f60718293a4b5c6d7e8f9")
        );
        assert_eq!(commit_in_stamp("v0.9.22+unknown"), None);
        assert_eq!(
            commit_in_stamp("v0.9.22"),
            None,
            "a version alone names no build"
        );
        assert_eq!(
            commit_in_stamp("v0.9.22+deadbe"),
            None,
            "six characters is a coincidence"
        );
        assert_eq!(
            commit_in_stamp("v0.9.22+deadbeef").as_deref(),
            Some("deadbeef")
        );
    }
}
