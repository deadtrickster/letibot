//! `hosts`: which machines the operator declared, and which of them is least loaded. A tool
//! rather than a line in the prompt: the file changes without a restart, and a prompt is a
//! cached prefix. No arguments lists them from two file reads; `probe: true` asks each host.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::remote::{Facts, Host, Hosts, Paths, hosts_file, identity_for, probe};
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

/// The name this tool is registered and seated by.
pub const TOOL: &str = "hosts";

/// How long the whole probe may take, whatever the machines do: the tool returns inside this,
/// with a host that did not answer reported as timed out. [`HOST_BOUND`] is the per-host share,
/// and the collecting loop enforces the total.
pub const PROBE_TOTAL: Duration = Duration::from_secs(10);

/// The bound on one host's probe. Under [`PROBE_TOTAL`] on purpose, so a slow host's own bound
/// fires before the whole probe's does and the report says *that host* timed out.
pub const HOST_BOUND: Duration = Duration::from_secs(8);

pub struct HostsTool {
    /// The file to read. `None` is [`hosts_file`] asked at the call, which is what makes a call see
    /// a file edited a second ago; a test names one rather than setting the variable, which would
    /// race every other test in the process.
    file: Option<PathBuf>,
    /// letibot's own ssh material (the keys, the known-hosts file), when the caller says. `None`
    /// is [`Paths::from_env`].
    paths: Option<Paths>,
    /// The ssh program, when the caller names one (a test's fake).
    ssh: Option<PathBuf>,
    total: Duration,
    per_host: Duration,
}

impl Default for HostsTool {
    fn default() -> Self {
        HostsTool {
            file: None,
            paths: None,
            ssh: None,
            total: PROBE_TOTAL,
            per_host: HOST_BOUND,
        }
    }
}

impl HostsTool {
    pub fn new() -> HostsTool {
        HostsTool::default()
    }

    /// Read this file instead of the operator's - a test's door.
    pub fn with_file(mut self, file: impl Into<PathBuf>) -> HostsTool {
        self.file = Some(file.into());
        self
    }

    /// Check keys and host keys against this ssh material instead of this box's.
    pub fn with_paths(mut self, paths: Paths) -> HostsTool {
        self.paths = Some(paths);
        self
    }

    /// Run this program instead of `ssh` - a test's fake, which never touches a network.
    pub fn with_ssh(mut self, program: impl Into<PathBuf>) -> HostsTool {
        self.ssh = Some(program.into());
        self
    }

    /// Shorten the wall clock on a probe. Production never calls it; a test with a fake ssh that
    /// never answers should measure a second, not ten.
    pub fn with_bounds(mut self, total: Duration, per_host: Duration) -> HostsTool {
        self.total = total;
        self.per_host = per_host;
        self
    }

    fn file(&self) -> PathBuf {
        self.file.clone().unwrap_or_else(hosts_file)
    }

    fn paths(&self) -> Paths {
        self.paths.clone().unwrap_or_else(Paths::from_env)
    }
}

impl Tool for HostsTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            TOOL,
            "The machines this box may place work on — the operator's `hosts.toml`, read now, so \
             a host added a minute ago is here. No arguments: one line per host (name, \
             user@hostname, root), whether its key and host key are in place (no connection) and \
             what the operator said about sharing it: `reserve` (cores held back), \
             `flags` (`heavy`, `tmpfs`), `never_touch` (names letibot must never signal, stop or \
             remove), `owner` (the seat to ask about that box's hardware and services) and \
             `stable_paths` (one fixed name per tree: a shared cache). \
             `probe: true`: one bounded connection per host, in parallel, and the \
             live facts — cores, load, the SPARE cores (`cores − load − reserve`), memory, disk, \
             `git`, the mise version and its pins — or the refusal. `names` narrows either answer. \
             Read-only: nothing is written anywhere. This is how `where: \"host:NAME\"` is chosen.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "probe": {"type": "boolean", "description": "Connect to each host and report its live facts — cores, load average, memory, free disk, `git`, and the mise version with the tool versions it pins — or the refusal or timeout sentence, plus the last few ssh calls this process made to it. Off by default: a listing needs no connection and works with every machine off."},
                    "names": {"type": "array", "items": {"type": "string"}, "description": "Only these hosts, by the name `where: \"host:NAME\"` takes."},
                    "timeout_s": {"type": "integer", "description": "With `probe`: how long the whole probe may take, in seconds. Never more than the tool's own bound (10 s); hosts that have not answered by then are reported as timed out."}
                }
            }),
            // Reads the operator's file and letibot's known-hosts file, and asks machines
            // questions. It cannot change anything anywhere, so there is nothing to gate.
            Access::Read,
        )
    }

    fn invoke(&self, _ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        self.answer(args)
    }
}

impl HostsTool {
    /// The whole tool, without a call context: it reads two files here and asks machines questions
    /// there, so there is nothing a backend, a gate or a session could add to the answer.
    pub fn answer(&self, args: &Value) -> Invocation {
        let file = self.file();
        // Read at the call, never cached. The file is the operator's and they edit it while a
        // session is running: a cache would be a wrong answer with no symptom, and a prompt would
        // be the same thing with a slower refresh.
        let hosts = match std::fs::read_to_string(&file) {
            Ok(text) => match Hosts::parse(&text) {
                Ok(h) => h,
                // A file that does not parse is a real answer and has to name the line: a typo in
                // this file places a session on a machine nobody named.
                Err(why) => {
                    return Invocation::failed(
                        "the hosts file does not parse",
                        format!(
                            "{}: {why}. Nothing can be placed until the file parses; the grammar \
                             is `[host.NAME]` with `hostname`, `user`, `key`, `path` and `root`.",
                            file.display()
                        ),
                    );
                }
            },
            Err(_) => Hosts::default(),
        };
        let paths = self.paths();

        // The names asked for, or all of them. A name that is not in the file is refused with
        // the ones that are, the same sentence a `where: "host:…"` gives - one refusal, in one
        // shape, so a model reads one thing twice rather than two things once.
        let wanted: Option<Vec<String>> = args
            .get("names")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .filter(|v: &Vec<String>| !v.is_empty());
        let mut chosen: Vec<Host> = Vec::new();
        for name in wanted.iter().flatten() {
            match hosts.get(name) {
                Some(h) => chosen.push(h.clone()),
                None => {
                    return Invocation::failed(
                        "there is no such host",
                        format!("{}. Nothing was probed.", hosts.refusal(name)),
                    );
                }
            }
        }
        if wanted.is_none() {
            for name in hosts.names() {
                if let Some(h) = hosts.get(&name) {
                    chosen.push(h.clone());
                }
            }
        }

        if hosts.is_empty() && wanted.is_none() {
            return Invocation::ok(format!(
                "No hosts are declared. {} does not exist, or has no `[host.…]` blocks. A \
                 host is declared by the operator, in that file and never in a project:\n\n    \
                 [host.lab2x1]\n    hostname = \"lab2x1\"      # what ssh connects to\n    user     \
                 = \"dead\"\n    key      = \"~/.config/letibot/keys/lab2x1\"   # the default\n    \
                 path     = [\"~/.cargo/bin\"]                   # in front of the remote PATH\n    \
                 root     = \"~/letibot-remote\"                 # where remote worktrees live\n\n\
                 Until then every child runs in your own boundary: leave `where` out.",
                file.display()
            ));
        }

        let probe_it = args.get("probe").and_then(|v| v.as_bool()).unwrap_or(false);
        if !probe_it {
            return Invocation::ok(listing(&file, &chosen, &paths));
        }
        let total = args
            .get("timeout_s")
            .and_then(|v| v.as_u64())
            .map(|s| Duration::from_secs(s.clamp(1, PROBE_TOTAL.as_secs())))
            .unwrap_or(self.total);
        Invocation::ok(self.probe(&file, &chosen, total, &paths))
    }
}

/// The listing: what is declared, and what would have to be true for a connection to work. No
/// connection is made (both checks are file reads), so this works with every machine off and says
/// why a placement would fail before anybody waits for a timeout.
fn listing(file: &std::path::Path, hosts: &[Host], paths: &Paths) -> String {
    let mut out = format!(
        "{} host(s) declared in {} — the operator's file, never a project's. No connection \
         was made; `probe: true` asks each one for its load and its toolchain.\n",
        hosts.len(),
        file.display()
    );
    for host in hosts {
        let key = identity_for(&host.name, host.key.as_deref(), paths);
        let known = crate::remote::host_key_known(&paths.known_hosts(), &host.hostname);
        out.push_str(&format!(
            "\n`{}`  {}  root {}\n  key:      {}\n  host key: {}\n",
            host.name,
            host.destination(),
            host.root,
            match &key {
                Ok(path) => format!("ok — {}", path.display()),
                // The whole refusal, on its own lines: it carries the two commands that make the
                // key, which is the only thing a caller can do about it.
                Err(why) => format!("NOT USABLE — {why}"),
            },
            if known {
                format!("ok — in {}", paths.known_hosts().display())
            } else {
                format!(
                    "not accepted — `{}` has no entry for `{}`. Add it once, yourself:\n    \
                     mkdir -p {} && ssh-keyscan -t ed25519 {} >> {}",
                    paths.known_hosts().display(),
                    host.hostname,
                    paths.config().display(),
                    host.hostname,
                    paths.known_hosts().display()
                )
            },
        ));
        // What the operator said about this machine's sharing - the keys that are not about
        // reaching it - and the build cache, which is a fact of the FILE too: no connection is
        // made, and whether the wrapper is really there is the placement's question.
        out.push_str(&format!(
            "  reserve:  {}\n  flags:    {}\n  never:    {}\n  owner:    {}\n  paths:    {}\n  \
             build:    {}\n",
            if host.reserve == 0 {
                "none held back for the owner".to_string()
            } else {
                format!("{} core(s) held back for the owner", host.reserve)
            },
            if host.flags.is_empty() {
                "none".to_string()
            } else {
                host.flags.join(", ")
            },
            if host.never_touch.is_empty() {
                "nothing — every process, container and compose project on it is fair game"
                    .to_string()
            } else {
                format!(
                    "letibot will never signal, stop or remove: {}",
                    host.never_touch.join(", ")
                )
            },
            // Whose hardware and long-running services this machine is: the seat a caller asks
            // about a GPU or a serving unit, instead of announcing into the box's own room.
            match (&host.owner, host.owns.is_empty()) {
                (None, _) => "none declared - ask the operator".to_string(),
                (Some(o), true) => format!("`{o}` owns this machine"),
                (Some(o), false) => format!("`{o}` owns {}", host.owns),
            },
            // The one key about the build rather than the machine: it decides whether two sessions
            // there can share compiled objects, so a host chosen for a build says it here.
            if host.stable_paths {
                format!(
                    "one fixed name for every session's tree ({} and {}), so two sessions share \
                     a build cache",
                    crate::remote::STABLE_WORK,
                    crate::remote::STABLE_TARGET
                )
            } else {
                "each session at its own paths, so two sessions share no compiled objects"
                    .to_string()
            },
            match (&host.rustc_wrapper, &host.sccache_dir) {
                (None, _) =>
                    "no `rustc_wrapper`: every build there compiles the tree cold".to_string(),
                (Some(w), None) => format!("{w}, writing whatever cache it names itself"),
                (Some(w), Some(d)) => format!("{w}, cache {d}"),
            },
        ));
    }
    out.push_str(
        "\nA host is usable when both say ok. To run work there: `task { where: \"host:NAME\", … }` \
         or `task_start`, and `leticode --host NAME` for a session of your own.",
    );
    out
}

impl HostsTool {
    /// Every chosen host asked at once, each bounded, and the whole thing bounded: a host that has
    /// not answered when the total passes is reported as timed out, and its thread ends at its own
    /// bound, so nothing is left running past the answer this returns.
    fn probe(
        &self,
        file: &std::path::Path,
        hosts: &[Host],
        total: Duration,
        paths: &Paths,
    ) -> String {
        let began = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel::<(String, Result<Facts, String>)>();
        let per_host = self.per_host.min(total);
        let mut handles = Vec::new();
        for host in hosts {
            let tx = tx.clone();
            let program = self.ssh.clone();
            let paths = paths.clone();
            let host = host.clone();
            handles.push(std::thread::spawn(move || {
                let answer = probe(&host, program, paths, per_host);
                let _ = tx.send((host.name.clone(), answer));
            }));
        }
        drop(tx);

        let mut answers: BTreeMap<String, Result<Facts, String>> = BTreeMap::new();
        while answers.len() < hosts.len() {
            let left = total.saturating_sub(began.elapsed());
            if left.is_zero() {
                break;
            }
            match rx.recv_timeout(left) {
                Ok((name, answer)) => {
                    answers.insert(name, answer);
                }
                Err(_) => break,
            }
        }
        let elapsed = began.elapsed();
        let reachable = hosts
            .iter()
            .filter(|h| matches!(answers.get(&h.name), Some(Ok(_))))
            .count();
        let not_reached = hosts
            .iter()
            .filter(|h| matches!(answers.get(&h.name), Some(Err(_))))
            .count();
        let timed_out = hosts.len().saturating_sub(reachable + not_reached);
        let mut out = format!(
            "{}\n",
            probe_headline(hosts, &answers, reachable, not_reached, timed_out, elapsed)
        );
        for host in hosts {
            match answers.remove(&host.name) {
                Some(Ok(facts)) => out.push_str(&format_facts(host, &facts)),
                Some(Err(why)) => out.push_str(&format!(
                    "\n`{}` ({})  NOT REACHED\n  {}\n",
                    host.name,
                    host.destination(),
                    why
                )),
                // The total passed with this one still out. Said as a timeout of the whole
                // probe rather than of the host, because that is what this side knows.
                None => out.push_str(&format!(
                    "\n`{}` ({})  TIMED OUT\n  no answer within {} s, so this call stopped \
                     waiting for it. Nothing on that machine was changed, and nothing is still \
                     being waited on here.\n",
                    host.name,
                    host.destination(),
                    total.as_secs_f32().max(0.0)
                )),
            }
        }
        for handle in handles {
            // A thread whose answer arrived has already ended; one that did not is inside its own
            // bound and will end on its own, so this never blocks past the total by more than the
            // per-host bound it was given.
            let _ = handle.join();
        }
        out.push_str(&format!(
            "\nRead from {}. Nothing was written on any of them.\nPick the least loaded one with \
             `git` and the disk for a build, and place work there with \
             `task {{ where: \"host:NAME\", … }}`.",
            file.display()
        ));
        out
    }
}

/// The first result line: plain and short, so the row reads at a glance. One host says which it
/// is, where ssh reached it and its cores; several say how many answered. No markdown emphasis,
/// because a tool result is plain text.
fn probe_headline(
    hosts: &[Host],
    answers: &BTreeMap<String, Result<Facts, String>>,
    reachable: usize,
    not_reached: usize,
    timed_out: usize,
    elapsed: Duration,
) -> String {
    let ms = elapsed.as_millis();
    if let [host] = hosts {
        return match answers.get(&host.name) {
            Some(Ok(facts)) => {
                let as_name = if facts.uname.is_empty() {
                    host.destination()
                } else {
                    facts.uname.clone()
                };
                let cores = if facts.cores == 0 {
                    String::new()
                } else {
                    format!(" · {} cores", facts.cores)
                };
                format!("{} reachable as {}{cores} · {ms}ms", host.name, as_name)
            }
            Some(Err(_)) => format!("{} not reached · {ms}ms", host.name),
            None => format!("{} timed out · {ms}ms", host.name),
        };
    }
    let mut said = format!("{} hosts probed", hosts.len());
    if reachable > 0 {
        said.push_str(&format!(" · {reachable} reachable"));
    }
    if not_reached > 0 {
        said.push_str(&format!(" · {not_reached} not reached"));
    }
    if timed_out > 0 {
        said.push_str(&format!(" · {timed_out} timed out"));
    }
    said.push_str(&format!(" · {ms}ms"));
    said
}

/// One host's line, from what it answered. Absent facts say *the host did not answer that* rather
/// than a zero, because a zero reads like a full disk.
fn format_facts(host: &Host, f: &Facts) -> String {
    let gib = |kb: Option<u64>| match kb {
        Some(kb) => format!("{:.1} GiB", kb as f64 / 1024.0 / 1024.0),
        None => "unknown".to_string(),
    };
    let free = match f.disk_free_kb {
        Some(kb) => format!(
            "{:.1} GiB free under {}",
            kb as f64 / 1024.0 / 1024.0,
            f.disk_path
        ),
        None => format!("free space under {} unknown", f.disk_path),
    };
    // The toolchain, and mise is what a toolchain means here: the line reports the mise version
    // and the versions it pins, which is what a model needs to decide can I build there, rather
    // than whether `cargo` is on `PATH`; a host with no mise falls back to that.
    let mut tools = String::new();
    match &f.git {
        Some(p) => tools.push_str(&format!("git {p}")),
        None => tools.push_str("no git on PATH"),
    }
    let mut extra = String::new();
    // The boundary: three answers, and they are three different facts - a boundary that really
    // runs, a host that was asked and cannot, and a host nobody has asked about in this process.
    match (&f.confine, &f.bwrap) {
        (Some(what), _) => extra.push_str(&format!("  confine:  {what}\n")),
        (None, Some(version)) => extra.push_str(&format!(
            "  confine:  {version} is installed here, and no placement has measured it in this \
             process yet — one does, once, and the answer is what a command's boundary is\n"
        )),
        (None, None) => extra.push_str(
            "  confine:  no `bwrap` on that machine, so a command there would run UNCONFINED\n",
        ),
    }
    match &f.mise {
        Some(version) => {
            tools.push_str(&format!(", mise {version}"));
            extra.push_str(&format!(
                "  mise:     {}\n",
                if f.mise_tools.is_empty() {
                    "no tool is pinned or installed globally here".to_string()
                } else {
                    f.mise_tools.join(", ")
                }
            ));
        }
        None => {
            // No mise: `PATH` is then the only door, so it is reported.
            match &f.cargo {
                Some(p) => tools.push_str(&format!(", cargo {p}")),
                None => tools.push_str(", no cargo on PATH and no mise"),
            }
        }
    }
    format!(
        "\n`{}` ({})  REACHABLE{}\n  cores:    {}\n  load:     {}\n  memory:   {} available of {}\n  \
         disk:     {}\n  tools:    {}\n{}{}{}{}",
        host.name,
        host.destination(),
        if f.uname.is_empty() {
            String::new()
        } else {
            format!("  as `{}`", f.uname)
        },
        if f.cores == 0 {
            "unknown".to_string()
        } else {
            f.cores.to_string()
        },
        if f.load.is_empty() {
            "unknown (no `/proc/loadavg`)".to_string()
        } else {
            f.load.clone()
        },
        gib(f.mem_avail_kb),
        gib(f.mem_total_kb),
        free,
        tools,
        spare_line(host, f),
        vm_slots_line(f),
        extra,
        // Rule 7, where a person reads it: what this host's calls have been doing lately.
        f.calls,
    )
}

/// What is left of the machine for anyone else: `cores - load - reserve`, the number a model
/// choosing where to put a build needs. Three answers, not one: a number, a number with the
/// reservation named, and a refusal to compute, because a host that did not answer has no load.
fn spare_line(host: &Host, f: &Facts) -> String {
    let Some(n) = host.spare_cores(f.cores, &f.load) else {
        return "  spare:    unknown — the host did not say its cores or its load\n".to_string();
    };
    let held = if host.reserve == 0 {
        String::new()
    } else {
        format!(", {} held back for the owner", host.reserve)
    };
    format!(
        "  spare:    {n:.1} core(s) — cores {} − load {} − reserve{held}\n",
        f.cores,
        one_load(&f.load)
    )
}

/// The VM slots a start could boot there: how many taps the box made and how many a guest is
/// holding. Said only when the box answered - a machine with no `/sys/class/net` (a Mac) says
/// nothing about taps, and "unknown" there reads as a shortage to a model choosing a guest host.
fn vm_slots_line(f: &Facts) -> String {
    let Some(taps) = f.vm_taps else {
        return String::new();
    };
    let busy = f.vm_carrier.unwrap_or(0);
    let free = taps.saturating_sub(busy);
    let slots = if taps == 0 {
        "none — no tap was ever made here, or they are gone after a reboot".to_string()
    } else if free == 0 {
        format!("{taps}, none free — {busy} hold a guest")
    } else {
        format!("{taps}, {free} free")
    };
    format!("  vm slots: {slots}\n")
}

/// The first of the three load numbers, as the host printed it - the one a placement is about.
fn one_load(load: &str) -> String {
    load.split_whitespace().next().unwrap_or(load).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(name: &str) -> Host {
        Host {
            name: name.to_string(),
            hostname: format!("{name}.invalid"),
            user: Some("dead".to_string()),
            key: None,
            path: Vec::new(),
            root: "~/letibot-remote".to_string(),
            // A fixture's host is a fake on this box: no mise wrapper, so no probe and no
            // dependence on what this machine happens to have on its `PATH`.
            mise: Some(crate::remote::Mise::Off),
            ..Host::default()
        }
    }

    /// A test's own home, config directory and hosts file, with a key for the hosts that have one
    /// and both host keys accepted - or not, per `known`.
    fn fixture(tag: &str, file: &str, keys: &[&str], known: &[&str]) -> (PathBuf, Paths) {
        let dir = std::env::temp_dir().join(format!(
            "letibot-hosts-tool-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let paths = Paths::in_home(dir.join("home"));
        std::fs::create_dir_all(paths.keys()).expect("the keys directory");
        for name in keys {
            std::fs::write(paths.default_key(name), b"a dedicated key").expect("the key");
        }
        let entries: String = known
            .iter()
            .map(|n| format!("{n}.invalid ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI\n"))
            .collect();
        std::fs::write(paths.known_hosts(), entries).expect("the known hosts");
        let hosts = dir.join("hosts.toml");
        std::fs::write(&hosts, file).expect("a hosts file");
        (hosts, paths)
    }

    /// The listing names every host, and says which are ready without connecting.
    #[test]
    fn the_listing_names_each_host_and_what_is_missing() {
        let (file, paths) = fixture(
            "listing",
            "[host.lab2x1]\nhostname = \"lab2x1.invalid\"\nuser = \"dead\"\n\n\
             [host.lub1]\nhostname = \"lub1.invalid\"\nuser = \"dead\"\n",
            &["lab2x1"],
            &["lab2x1"],
        );
        let hosts = Hosts::parse(
            "[host.lab2x1]\nhostname = \"lab2x1.invalid\"\nuser = \"dead\"\n\n\
             [host.lub1]\nhostname = \"lub1.invalid\"\nuser = \"dead\"\n",
        )
        .expect("it parses");
        let chosen: Vec<Host> = hosts
            .names()
            .iter()
            .filter_map(|n| hosts.get(n).cloned())
            .collect();
        let said = listing(&file, &chosen, &paths);
        // Tool results are plain text, so no markdown emphasis on the header.
        assert!(said.contains("2 host(s) declared"), "{said}");
        assert!(said.contains("`lab2x1`"), "{said}");
        assert!(said.contains("`lub1`"), "{said}");
        assert!(said.contains("dead@lab2x1.invalid"), "{said}");
        assert!(said.contains("No connection was made"), "{said}");
        // The one with both in place, and the one without a key and without a host key.
        assert_eq!(said.matches("key:      ok").count(), 1, "{said}");
        assert!(said.contains("NOT USABLE"), "{said}");
        assert!(said.contains("no file there"), "{said}");
        assert!(
            said.contains("ssh-keyscan -t ed25519 lub1.invalid"),
            "{said}"
        );
        // Nothing that would connect is named as something this call did.
        assert!(!said.contains("REACHABLE"), "{said}");
        let _ = std::fs::remove_dir_all(file.parent().expect("a directory"));
    }

    /// `build:` in the listing is the file's two keys, with no connection made: the same rule the
    /// sharing keys follow, so a session can pick a host with a warm cache without a round trip.
    #[test]
    fn the_listing_reports_the_build_cache_the_file_declares() {
        let text = "[host.warm]\nhostname = \"warm.invalid\"\n\
                    rustc_wrapper = \"~/.cargo/bin/sccache-rustc\"\n\
                    sccache_dir = \"~/.cache/sccache\"\n\n\
                    [host.cold]\nhostname = \"cold.invalid\"\n";
        let (file, paths) = fixture("build-cache", text, &[], &[]);
        let hosts = Hosts::parse(text).expect("it parses");
        let chosen: Vec<Host> = hosts
            .names()
            .iter()
            .filter_map(|n| hosts.get(n).cloned())
            .collect();
        let said = listing(&file, &chosen, &paths);
        assert!(
            said.contains("build:    ~/.cargo/bin/sccache-rustc, cache ~/.cache/sccache"),
            "{said}"
        );
        assert!(
            said.contains("no `rustc_wrapper`: every build there compiles the tree cold"),
            "{said}"
        );
        let _ = std::fs::remove_dir_all(file.parent().expect("a directory"));
    }

    /// A host that rebinds its tree says so in the listing, because it is the one key that decides
    /// whether work placed on it can share compiled objects with another session there.
    #[test]
    fn a_host_that_rebinds_says_so_in_the_listing() {
        let (file, paths) = fixture(
            "stable",
            "[host.rebinds]\nhostname = \"a.invalid\"\nstable_paths = true\n\n\
             [host.plain]\nhostname = \"b.invalid\"\n",
            &[],
            &[],
        );
        let hosts = Hosts::parse(
            "[host.rebinds]\nhostname = \"a.invalid\"\nstable_paths = true\n\n\
             [host.plain]\nhostname = \"b.invalid\"\n",
        )
        .expect("it parses");
        let chosen: Vec<Host> = hosts
            .names()
            .iter()
            .filter_map(|n| hosts.get(n).cloned())
            .collect();
        let said = listing(&file, &chosen, &paths);
        assert_eq!(
            said.matches("one fixed name for every session's tree")
                .count(),
            1,
            "said of the host that rebinds, and of no other: {said}"
        );
        assert!(
            said.contains(crate::remote::STABLE_WORK),
            "and it names the path: {said}"
        );
        assert!(
            said.contains("each session at its own paths"),
            "and the other host is told plainly what it does not do: {said}"
        );
        let _ = std::fs::remove_dir_all(file.parent().expect("a directory"));
    }

    /// The tool reads the file at the call, which is the whole reason it is a tool: an edit
    /// between two calls is seen by the second.
    #[test]
    fn an_edit_between_two_calls_is_seen_by_the_second() {
        let (file, paths) = fixture(
            "fresh",
            "[host.one]\nhostname = \"one.invalid\"\n",
            &[],
            &[],
        );
        let tool = HostsTool::new().with_file(&file).with_paths(paths);
        let first = tool.answer(&serde_json::json!({})).payload;
        assert!(first.contains("`one`"), "{first}");
        assert!(!first.contains("`two`"), "{first}");

        std::fs::write(
            &file,
            "[host.one]\nhostname = \"one.invalid\"\n[host.two]\nhostname = \"two.invalid\"\n",
        )
        .expect("the file, edited");
        let second = tool.answer(&serde_json::json!({})).payload;
        assert!(
            second.contains("`two`"),
            "the file is read at the call: {second}"
        );
        // Plain text, no markdown emphasis on the header.
        assert!(second.contains("2 host(s) declared"), "{second}");
        let _ = std::fs::remove_dir_all(file.parent().expect("a directory"));
    }

    /// No host declared is an answer, not a failure - and it names the shape that would fix it.
    #[test]
    fn an_empty_file_says_the_file_is_the_place_a_host_is_declared() {
        let (file, paths) = fixture("empty", "", &[], &[]);
        let tool = HostsTool::new().with_file(&file).with_paths(paths);
        let said = tool.answer(&serde_json::json!({})).payload;
        assert!(said.contains("No hosts are declared"), "{said}");
        assert!(said.contains("[host.lab2x1]"), "{said}");
        assert!(said.contains("leave `where` out"), "{said}");
        let _ = std::fs::remove_dir_all(file.parent().expect("a directory"));
    }

    /// A file that does not parse is refused with the line, not reported as no hosts: a typo in
    /// this file is what would place a session on a machine nobody named.
    #[test]
    fn a_broken_file_names_the_line() {
        let (file, paths) = fixture(
            "broken",
            "[host.one]\nhostnam = \"one.invalid\"\n",
            &[],
            &[],
        );
        let tool = HostsTool::new().with_file(&file).with_paths(paths);
        let said = tool.answer(&serde_json::json!({}));
        assert!(
            matches!(said.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
            "a file that does not parse is a refusal: {:?}",
            said.outcome
        );
        assert!(said.payload.contains("hostnam"), "{}", said.payload);
        assert!(
            said.payload.contains("until the file parses"),
            "the refusal says what has to change: {}",
            said.payload
        );
        let _ = std::fs::remove_dir_all(file.parent().expect("a directory"));
    }

    /// A name that is not declared is refused with the ones that are - the same sentence a
    /// `where: "host:…"` gives.
    #[test]
    fn a_name_that_is_not_declared_is_refused_with_the_ones_that_are() {
        let (file, paths) = fixture(
            "wrongname",
            "[host.lab2x1]\nhostname = \"lab2x1.invalid\"\n",
            &[],
            &[],
        );
        let tool = HostsTool::new().with_file(&file).with_paths(paths);
        let said = tool.answer(&serde_json::json!({"names": ["lab2"]})).payload;
        assert!(said.contains("lab2x1"), "{said}");
        assert!(said.contains("Nothing was placed"), "{said}");
        let _ = std::fs::remove_dir_all(file.parent().expect("a directory"));
    }

    /// The first result line is plain and short - the host, where ssh reached it and its
    /// cores - and no result text carries markdown emphasis.
    #[test]
    fn the_probe_first_line_is_plain_and_names_the_host() {
        let (file, paths) = fixture(
            "probe-first-line",
            "[host.lubuntu3]\nhostname = \"lubuntu3.invalid\"\nuser = \"dead\"\nmise = false\n",
            &["lubuntu3"],
            &["lubuntu3"],
        );
        let fake = file.parent().expect("a directory").join("fake-ssh");
        crate::testing::write_exec(
            &fake,
            "#!/bin/sh\nprintf 'uname=lubuntu3.h.khaprov.com\\ncores=32\\nload=0.10 0.20 0.30\\n\
             mem_total_kb=65793512\\nmem_avail_kb=40265318\\ndisk_path=/home/dead\\n\
             disk_free_kb=214748364\\ngit=/usr/bin/git\\n'\n"
                .as_bytes(),
        );
        let tool = HostsTool::new()
            .with_file(&file)
            .with_paths(paths)
            .with_ssh(&fake)
            .with_bounds(Duration::from_secs(10), Duration::from_secs(8));
        let said = tool
            .answer(&serde_json::json!({"probe": true, "names": ["lubuntu3"]}))
            .payload;
        let first = said.lines().next().unwrap_or("");
        assert!(
            first.starts_with("lubuntu3 reachable as lubuntu3.h.khaprov.com · 32 cores · "),
            "{said}"
        );
        assert!(first.ends_with("ms"), "{said}");
        assert!(!said.contains("**"), "tool results are plain text: {said}");
        let _ = std::fs::remove_dir_all(file.parent().expect("a directory"));
    }

    /// The facts, as the host prints them - and a host that answers half of them.
    #[test]
    fn the_facts_are_read_from_key_value_lines() {
        let said = "uname=lab2x1\ncores=16\nload=0.42 0.31 0.22\nmem_total_kb=65793512\n\
                    mem_avail_kb=40265318\ndisk_path=/home/dead/letibot-remote\n\
                    disk_free_kb=214748364\ngit=/usr/bin/git\ncargo=/home/dead/.cargo/bin/cargo\n";
        let f = crate::remote::facts_of(said);
        assert_eq!(f.uname, "lab2x1");
        assert_eq!(f.cores, 16);
        assert_eq!(f.load, "0.42 0.31 0.22");
        assert_eq!(f.mem_total_kb, Some(65793512));
        assert_eq!(f.mem_avail_kb, Some(40265318));
        assert_eq!(f.disk_path, "/home/dead/letibot-remote");
        assert_eq!(f.disk_free_kb, Some(214748364));
        assert_eq!(f.cargo.as_deref(), Some("/home/dead/.cargo/bin/cargo"));
        // A host with nothing to say about a fact says nothing, and it is reported absent.
        let bare = crate::remote::facts_of("uname=x\ncores=0\nmem_total_kb=\ngit=\n");
        assert_eq!(bare.mem_total_kb, None);
        assert_eq!(bare.git, None);
        assert_eq!(bare.disk_free_kb, None);
        assert!(
            format_facts(&host("x"), &bare).contains("no git on PATH"),
            "an absent tool is said, not implied"
        );
    }

    /// The firecode taps are part of a probe because they decide a placement: the box has that
    /// many VM slots, and the ones with carrier are not free for a new guest. A machine with no
    /// `/sys/class/net` says nothing at all, which is not the same as zero taps.
    #[test]
    fn the_probe_reports_the_taps_a_start_needs_to_place_a_vm() {
        let f = crate::remote::facts_of("uname=lab1x1\nvm_taps=8\nvm_carrier=8\n");
        assert_eq!(f.vm_taps, Some(8));
        assert_eq!(f.vm_carrier, Some(8));
        let f = crate::remote::facts_of("uname=lab1x2\nvm_taps=8\nvm_carrier=2\n");
        assert_eq!(f.vm_carrier, Some(2));
        // A box that made no tap answers zero, and that is a fact; silence is not.
        let f = crate::remote::facts_of("uname=xmg\nvm_taps=0\nvm_carrier=0\n");
        assert_eq!(f.vm_taps, Some(0));
        let bare = crate::remote::facts_of("uname=spark\ncores=16\n");
        assert_eq!(bare.vm_taps, None, "no /sys/class/net, no answer");
        assert_eq!(bare.vm_carrier, None);
    }

    /// And the line a model reads when it picks a guest host: the count, the shortage, the box
    /// with no tap at all - and silence from a machine that has no `/sys/class/net` to answer.
    #[test]
    fn the_probe_says_the_vm_slots_in_words_a_placement_acts_on() {
        let full = crate::remote::facts_of("uname=lab1x1\ncores=32\nvm_taps=8\nvm_carrier=8\n");
        let said = format_facts(&host("lab1x1"), &full);
        assert!(
            said.contains("vm slots: 8, none free — 8 hold a guest"),
            "{said}"
        );
        let room = crate::remote::facts_of("uname=lab1x2\ncores=32\nvm_taps=8\nvm_carrier=2\n");
        assert!(
            format_facts(&host("lab1x2"), &room).contains("vm slots: 8, 6 free"),
            "a free tap is said as room"
        );
        let none = crate::remote::facts_of("uname=xmg\ncores=8\nvm_taps=0\nvm_carrier=0\n");
        assert!(
            format_facts(&host("xmg"), &none).contains("vm slots: none"),
            "no tap is not a shortage a wait fixes"
        );
        let mac = crate::remote::facts_of("uname=spark\ncores=10\n");
        assert!(
            !format_facts(&host("spark"), &mac).contains("vm slots"),
            "a box that answered nothing about taps is not told as one with none: {mac:?}"
        );
    }

    /// A host with mise reports the version and what it pins, and a host without falls back
    /// to `PATH` - because on that machine `PATH` is the only door there is.
    #[test]
    fn the_toolchain_line_is_mise_when_there_is_mise() {
        let said = crate::remote::facts_of(
            "uname=lab2x1\ngit=/usr/bin/git\ncargo=/usr/bin/cargo\n\
             mise=2025.10.3 macos-arm64\nmise_tools=cargo 1.90.0; node 22.4.1\n",
        );
        let line = format_facts(&host("lab2x1"), &said);
        assert!(line.contains("mise 2025.10.3 macos-arm64"), "{line}");
        assert!(line.contains("cargo 1.90.0, node 22.4.1"), "{line}");
        assert!(
            !line.contains("/usr/bin/cargo"),
            "with mise, `cargo on PATH` is the wrong question: {line}"
        );
        assert!(line.contains("git /usr/bin/git"), "{line}");
    }
}
