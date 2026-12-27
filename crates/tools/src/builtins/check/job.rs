//! One running check, as the session's job table holds it: the script in a process group of its own,
//! its output as it comes, and the verdict when it ends.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::carry::Carried;
use super::settings::{Settings, Target};
use super::verdict;
use crate::exec::jobs::{Capture, DEADLINE_KILL};
use crate::exec::{Aggregate, JobId, JobState, OutputSlice, Reaped};
use crate::rpc::kill_group;

/// How much of the script's output is kept. It prints a summary, not the build.
const OUTPUT_BYTES: usize = 1024 * 1024;
/// Past this the script is hung, not slow: it gives each crate an hour of its own.
const CEILING: Duration = Duration::from_secs(6 * 3600);
/// How long an ended script's pipes may stay open under something it left behind.
const PIPE_GRACE: Duration = Duration::from_secs(5);
/// How many of the last lines a run with no verdict is reported by.
const TAIL_LINES: usize = 15;

/// Checks this daemon has running, by box: what a call that names no box is placed by.
static RUNNING: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One check's place on a box, given back when dropped.
pub struct Place(String);

impl Place {
    /// `asked`, or the box with the fewest checks and then the first by name.
    pub fn take(asked: Option<&str>, boxes: &BTreeMap<String, Target>) -> Option<Place> {
        let mut running = lock(&RUNNING);
        let name = match asked {
            Some(name) => boxes.contains_key(name).then(|| name.to_string())?,
            None => boxes
                .keys()
                .min_by_key(|n| running.get(*n).copied().unwrap_or(0))?
                .clone(),
        };
        *running.entry(name.clone()).or_default() += 1;
        Some(Place(name))
    }

    pub fn name(&self) -> &str {
        &self.0
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        if let Some(n) = lock(&RUNNING).get_mut(&self.0) {
            *n = n.saturating_sub(1);
        }
    }
}

pub struct CheckJob {
    pub handle: JobId,
    slug: String,
    on: String,
    head: String,
    crates: Vec<String>,
    started: Instant,
    inner: Mutex<Inner>,
    settled: Condvar,
    capture: Mutex<Capture>,
}

#[derive(Default)]
struct Inner {
    /// The script's process group, while it is there to signal.
    pid: Option<u32>,
    stopped: Option<String>,
    state: Option<JobState>,
    took: Option<Duration>,
    report: String,
}

impl CheckJob {
    /// Start the script. `carried` and `place` are held until it ends.
    pub fn start(
        settings: &Settings,
        crates: Vec<String>,
        carried: Carried,
        place: Place,
        slug: String,
    ) -> Result<Arc<CheckJob>, String> {
        let target = settings
            .boxes
            .get(place.name())
            .ok_or_else(|| format!("`{}` is not a configured box", place.name()))?;
        let mut child = spawn(settings, target, &carried.repo(), &crates)?;
        let job = Arc::new(CheckJob {
            handle: JobId::next(),
            slug,
            on: place.name().to_string(),
            head: carried.head.clone(),
            crates,
            started: Instant::now(),
            inner: Mutex::new(Inner {
                pid: Some(child.id()),
                ..Inner::default()
            }),
            settled: Condvar::new(),
            capture: Mutex::new(Capture::new(OUTPUT_BYTES)),
        });
        let mut pumps = Vec::new();
        pumps.extend(child.stdout.take().map(|p| job.pump(p)));
        pumps.extend(child.stderr.take().map(|p| job.pump(p)));
        let me = Arc::clone(&job);
        std::thread::spawn(move || {
            let ended = me.watch(&mut child, pumps);
            // Given back before the settlement, so a session woken by it can start the next check.
            drop(carried);
            drop(place);
            me.finish(ended);
        });
        Ok(job)
    }

    /// Whole lines, so the two streams never cut one of the script's own in half.
    fn pump(self: &Arc<Self>, pipe: impl Read + Send + 'static) -> JoinHandle<()> {
        let me = Arc::clone(self);
        std::thread::spawn(move || {
            let mut pipe = BufReader::new(pipe);
            let mut line = Vec::new();
            while pipe.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                lock(&me.capture).push(&line);
                line.clear();
            }
        })
    }

    fn watch(&self, child: &mut Child, pumps: Vec<JoinHandle<()>>) -> std::io::Result<ExitStatus> {
        let group = child.id();
        let ended = loop {
            {
                // Reaped under the lock `kill` takes, so a kill never signals a recycled pid.
                let mut g = lock(&self.inner);
                match child.try_wait() {
                    Ok(None) => {}
                    Ok(Some(status)) => {
                        g.pid = None;
                        break Ok(status);
                    }
                    Err(e) => {
                        g.pid = None;
                        break Err(e);
                    }
                }
            }
            if self.started.elapsed() >= CEILING {
                self.kill(DEADLINE_KILL);
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let until = Instant::now() + PIPE_GRACE;
        while pumps.iter().any(|p| !p.is_finished()) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        // A group with a member left keeps its number, so this reaches only what the script left.
        if pumps.iter().any(|p| !p.is_finished()) {
            kill_group(group);
        }
        ended
    }

    fn finish(&self, ended: std::io::Result<ExitStatus>) {
        use std::os::unix::process::ExitStatusExt;
        let out = lock(&self.capture).slice(0, OUTPUT_BYTES).text();
        let mut g = lock(&self.inner);
        let on = format!("check of {} on {}", short(&self.head), self.on);
        let tail = || {
            let lines: Vec<&str> = out.lines().collect();
            lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n")
        };
        let (state, report) = match (&g.stopped, ended) {
            (Some(by), _) => (
                JobState::Killed { by: by.clone() },
                format!(
                    "{on}: stopped by {by}. No verdict. The remote half ends when its ssh does.\n{}",
                    tail()
                ),
            ),
            (None, Ok(status)) if status.success() => {
                let v = verdict::read(&out, &self.crates);
                let word = if v.green { "GREEN" } else { "RED" };
                (
                    JobState::Exited {
                        code: i32::from(!v.green),
                    },
                    format!(
                        "{on}: {word}{}\n  `job_output` with job=\"{}\" reads the script's whole output",
                        v.text, self.handle
                    ),
                )
            }
            (None, Ok(status)) => {
                let state = match (status.code(), status.signal()) {
                    (Some(code), _) => JobState::Exited { code },
                    (None, Some(signal)) => JobState::Signalled { signal },
                    (None, None) => JobState::Dead,
                };
                let report = format!(
                    "{on}: the script {} and gave no verdict\n{}",
                    state.word(),
                    tail()
                );
                (state, report)
            }
            (None, Err(e)) => (
                JobState::Dead,
                format!("{on}: the script could not be waited on ({e})\n{}", tail()),
            ),
        };
        g.state = Some(state);
        g.took = Some(self.started.elapsed());
        g.report = report;
        drop(g);
        self.settled.notify_all();
    }
}

/// The script with a short, fixed environment: this daemon's own holds provider keys, and the
/// script's children include an ssh to another box.
fn spawn(
    settings: &Settings,
    target: &Target,
    repo: &Path,
    crates: &[String],
) -> Result<Child, String> {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(&settings.script);
    cmd.arg(repo)
        .arg(&target.ip)
        .arg(&target.alias)
        .arg(crates.join(" "))
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for name in ["HOME", "PATH", "USER", "LOGNAME", "LANG", "TMPDIR"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    for (name, value) in [
        ("RCHECK_JOBS", settings.jobs),
        ("RCHECK_NICE", settings.nice),
    ] {
        if let Some(value) = value {
            cmd.env(name, value.to_string());
        }
    }
    cmd.spawn()
        .map_err(|e| format!("{}: {e}", settings.script.display()))
}

pub fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

impl Aggregate for CheckJob {
    fn command(&self) -> String {
        format!(
            "check: {} at {} on {}",
            self.crates.join(" "),
            short(&self.head),
            self.on
        )
    }

    fn slug(&self) -> Option<String> {
        Some(self.slug.clone())
    }

    fn state(&self) -> JobState {
        lock(&self.inner).state.clone().unwrap_or(JobState::Running)
    }

    fn elapsed(&self) -> Duration {
        self.ran_for().unwrap_or_else(|| self.started.elapsed())
    }

    fn ran_for(&self) -> Option<Duration> {
        lock(&self.inner).took
    }

    fn produced(&self) -> u64 {
        lock(&self.capture).produced()
    }

    fn since_last_output(&self) -> Option<Duration> {
        lock(&self.capture).since_last()
    }

    fn output(&self, from: u64, limit: usize) -> OutputSlice {
        lock(&self.capture).slice(from, limit)
    }

    fn wait(&self, within: Duration) -> Option<JobState> {
        let g = lock(&self.inner);
        let (g, _) = self
            .settled
            .wait_timeout_while(g, within, |g| g.state.is_none())
            .unwrap_or_else(|e| e.into_inner());
        g.state.clone()
    }

    fn kill(&self, by: &str) -> Vec<Reaped> {
        let mut g = lock(&self.inner);
        let Some(pid) = g.pid else {
            return Vec::new();
        };
        g.stopped.get_or_insert_with(|| by.to_string());
        kill_group(pid);
        vec![Reaped {
            pid,
            comm: format!("check@{}", self.on),
            cmdline: self.crates.join(" "),
        }]
    }

    fn report(&self) -> String {
        lock(&self.inner).report.clone()
    }
}
