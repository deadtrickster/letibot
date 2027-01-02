//! One run's directory: copies of the module and the manifest it was started with, the journal, the
//! lock of the one process that drives it, and a directory per attempt of a step.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use letibot_workflow::{Event, Outcome, Scheduled};
use sha2::{Digest, Sha256};

use crate::grant::{FILE, Manifest};
use crate::journal::{Ended, Entry, Journal, Record, Started, Trigger};
use crate::{Proc, now_ms, write_atomic};

const MODULE: &str = "module.wasm";
const JOURNAL: &str = "journal.ndjson";

/// What a run is started with.
pub struct New<'a> {
    pub module: &'a [u8],
    pub manifest: &'a str,
    pub args: Vec<String>,
    pub folder: &'a Path,
}

/// One step as the journal has it.
#[derive(Debug, Clone, PartialEq)]
pub struct StepState {
    pub asked: Scheduled,
    /// Attempts handed to a runner. 0 is a step still waiting for a free place.
    pub attempts: u32,
    /// When the newest attempt was handed over, from the journal's own clock. `None` until the step
    /// has been taken up: a step that never ran has no time of its own to report.
    pub dispatched_ms: Option<u64>,
    pub outcome: Option<Outcome>,
}

/// The journal folded: the steps in the order they were asked for, the outcomes in the order they
/// came, and how the run stands.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub started: Started,
    pub started_ms: u64,
    pub driver: Proc,
    pub steps: Vec<StepState>,
    pub history: Vec<Event>,
    pub parked: Option<String>,
    pub ended: Option<Ended>,
    /// When the journal last said anything. A reader's `updated` is this and not the moment it
    /// looked: a run that has moved is the fact, and a read is not.
    pub last_ms: u64,
}

impl State {
    pub fn of(records: &[Record]) -> Result<State, String> {
        let Some((first, rest)) = records.split_first() else {
            return Err("the journal is empty: the run never started".into());
        };
        let Entry::Started(started) = &first.entry else {
            return Err("the journal does not begin with `started`".into());
        };
        let mut state = State {
            started: started.clone(),
            started_ms: first.at_ms,
            driver: started.driver,
            steps: Vec::new(),
            history: Vec::new(),
            parked: None,
            ended: None,
            last_ms: first.at_ms,
        };
        for r in rest {
            state.apply(r)?;
        }
        Ok(state)
    }

    pub fn step(&self, key: &str) -> Option<usize> {
        self.steps.iter().position(|s| s.asked.key == key)
    }

    fn apply(&mut self, record: &Record) -> Result<(), String> {
        self.last_ms = record.at_ms;
        let at = |s: &State, key: &str| {
            s.step(key)
                .ok_or_else(|| format!("record {}: no step `{key}`", record.seq))
        };
        match &record.entry {
            Entry::Started(_) => {
                return Err(format!("record {}: a second `started`", record.seq));
            }
            Entry::Scheduled(asked) => self.steps.push(StepState {
                asked: asked.clone(),
                attempts: 0,
                dispatched_ms: None,
                outcome: None,
            }),
            Entry::Dispatched { key, attempt } => {
                let i = at(self, key)?;
                self.steps[i].attempts = *attempt;
                self.steps[i].dispatched_ms = Some(record.at_ms);
            }
            Entry::Outcome { key, outcome } => {
                let i = at(self, key)?;
                self.steps[i].outcome = Some(outcome.clone());
                self.history.push(Event {
                    key: key.clone(),
                    digest: self.steps[i].asked.step.digest(),
                    at_ms: record.at_ms,
                    outcome: outcome.clone(),
                });
            }
            Entry::Resumed { driver } => {
                self.driver = *driver;
                self.parked = None;
            }
            Entry::Parked { why } => self.parked = Some(why.clone()),
            Entry::Ended(ended) => self.ended = Some(ended.clone()),
        }
        Ok(())
    }
}

/// A run this process drives. The lock is held until it is dropped.
pub struct Run {
    pub dir: PathBuf,
    pub manifest: Manifest,
    pub module: Vec<u8>,
    pub state: State,
    journal: Journal,
    _lock: File,
}

impl Run {
    pub fn create(root: &Path, new: New<'_>) -> Result<Run, String> {
        let manifest = Manifest::parse(new.manifest)?;
        let folder = new
            .folder
            .to_str()
            .ok_or_else(|| format!("{}: not a UTF-8 path", new.folder.display()))?;
        let runs = root.join("runs");
        std::fs::create_dir_all(&runs).map_err(|e| format!("{}: {e}", runs.display()))?;
        let (id, dir) = fresh(&runs, &manifest.name)?;
        let lock = lock(&dir)?;
        write_atomic(&dir.join(MODULE), new.module)?;
        write_atomic(&dir.join(FILE), new.manifest.as_bytes())?;
        let mut journal = Journal::create(&dir.join(JOURNAL))?;
        let first = journal.append(Entry::Started(Started {
            run: id,
            workflow: manifest.name.clone(),
            module_sha256: sha256(new.module),
            manifest_sha256: sha256(new.manifest.as_bytes()),
            args: new.args,
            folder: folder.to_string(),
            driver: Proc::me(),
            trigger: Trigger::me(),
        }))?;
        Ok(Run {
            dir,
            manifest,
            module: new.module.to_vec(),
            state: State::of(&[first])?,
            journal,
            _lock: lock,
        })
    }

    /// Take up a run another process left. One that ended is opened as it is.
    ///
    /// This is a driver's door: it takes the run's lock and writes `resumed`. Something that only
    /// means to look - [`View::peek`] - must not come through here.
    pub fn open(root: &Path, id: &str) -> Result<Run, String> {
        let dir = run_dir(root, id)?;
        let lock = lock(&dir)?;
        let (journal, records) = Journal::open(&dir.join(JOURNAL))?;
        let state = State::of(&records).map_err(|e| format!("{id}: {e}"))?;
        let pinned = |name: &str, sha: &str| -> Result<Vec<u8>, String> {
            let path = dir.join(name);
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            if sha256(&bytes) != sha {
                return Err(format!(
                    "{}: not the bytes this run was started with",
                    path.display()
                ));
            }
            Ok(bytes)
        };
        let module = pinned(MODULE, &state.started.module_sha256)?;
        let manifest = pinned(FILE, &state.started.manifest_sha256)?;
        let manifest = Manifest::parse(&String::from_utf8_lossy(&manifest))?;
        let mut run = Run {
            dir,
            manifest,
            module,
            state,
            journal,
            _lock: lock,
        };
        if run.state.ended.is_none() {
            run.record(Entry::Resumed { driver: Proc::me() })?;
        }
        Ok(run)
    }

    pub fn id(&self) -> &str {
        &self.state.started.run
    }

    /// Write a record, then hold it to be true.
    pub fn record(&mut self, entry: Entry) -> Result<(), String> {
        let record = self.journal.append(entry)?;
        self.state.apply(&record)
    }

    /// The directory of one attempt of the step at `index`.
    pub fn step_dir(&self, index: usize, attempt: u32) -> PathBuf {
        self.dir.join("steps").join(format!("{index}-{attempt}"))
    }
}

/// A run as it stands on disk, read by a process that does not drive it: no lock is asked for, and
/// nothing is written or cut off. A watcher looks at a run while its driver is in the middle of it,
/// which is the only time there is anything to see, so the driver's lock is exactly what a reader
/// may not take and the half line the driver is writing is exactly what a reader may not truncate.
#[derive(Debug, Clone)]
pub struct View {
    pub dir: PathBuf,
    pub manifest: Manifest,
    pub state: State,
}

impl View {
    /// `id` as it stands right now. The module is not read: a watcher draws the picture the driver
    /// wrote, and re-hashing the module every second is no part of that.
    pub fn peek(root: &Path, id: &str) -> Result<View, String> {
        let dir = run_dir(root, id)?;
        let state = state_of(&dir).map_err(|e| format!("{id}: {e}"))?;
        let manifest = std::fs::read_to_string(dir.join(FILE))
            .map_err(|e| format!("{}: {e}", dir.join(FILE).display()))?;
        Ok(View {
            dir,
            manifest: Manifest::parse(&manifest)?,
            state,
        })
    }

    pub fn id(&self) -> &str {
        &self.state.started.run
    }
}

/// The directory of one run. The id comes from a command line, and it names one directory of `runs`.
pub fn run_dir(root: &Path, id: &str) -> Result<PathBuf, String> {
    let dir = root.join("runs").join(id);
    if id.is_empty() || id.contains(['/', '\\']) || id.starts_with('.') || !dir.is_dir() {
        return Err(format!("no run `{id}` in {}", root.join("runs").display()));
    }
    Ok(dir)
}

/// One run folder's journal, folded. Read with no lock and nothing written: a last line with no end
/// is left out rather than cut off, because the process writing it may be one write away from
/// finishing it, and a reader that cut it off would have rewritten a run it does not own.
pub fn state_of(dir: &Path) -> Result<State, String> {
    State::of(&Journal::read(&dir.join(JOURNAL))?)
}

/// A run in a listing.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub id: String,
    /// The run's own directory, so a reader of a listing does not have to rebuild the path.
    pub dir: PathBuf,
    /// The run, or why its journal could not be read.
    pub state: Result<State, String>,
}

/// Every run under `root`, newest first. A listing reads and drives nothing: each run is folded the
/// way [`View::peek`] folds one, with no lock asked for and nothing written.
pub fn list(root: &Path) -> Vec<Listed> {
    let Ok(entries) = std::fs::read_dir(root.join("runs")) else {
        return Vec::new();
    };
    let mut out: Vec<Listed> = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .map(|e| Listed {
            id: e.file_name().to_string_lossy().into_owned(),
            dir: e.path(),
            state: state_of(&e.path()),
        })
        .collect();
    let started = |l: &Listed| l.state.as_ref().map_or(0, |s| s.started_ms);
    out.sort_by(|a, b| started(b).cmp(&started(a)).then(b.id.cmp(&a.id)));
    out
}

/// A directory nobody else has: two runs started in one millisecond get two names.
fn fresh(runs: &Path, name: &str) -> Result<(String, PathBuf), String> {
    let base = format!("wf-{name}-{}", now_ms());
    for n in 1..100 {
        let id = if n == 1 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        let dir = runs.join(&id);
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok((id, dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        }
    }
    Err(format!("{}: no free name for {base}", runs.display()))
}

const LOCK_PATIENCE: Duration = Duration::from_secs(1);

fn lock(dir: &Path) -> Result<File, String> {
    let path = dir.join("lock");
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // A child of a driver that just died holds this lock until it has exec'd, so a held lock is
    // asked again for a moment before it is believed.
    let asked = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if asked.elapsed() < LOCK_PATIENCE => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(format!(
                    "{} is being driven by another process",
                    dir.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(format!("{}: {e}", path.display()));
            }
        }
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
