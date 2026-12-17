//! Bounded directory sizes, and the background cache an MCP request path reads instead.
//!
//! A request handler must not walk a build tree: an owner's `target/` and `wt/` are gigabytes
//! across hundreds of thousands of files, and the bridge serves status on a five-second cadence.
//! The cache answers `None` until its worker has measured the path, then answers the last
//! measurement with its age, refreshing at most once per [`REFRESH_MS`] per path. A directory
//! whose modification time has not moved is not walked again: its size cannot have changed by
//! anything the directory itself records.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// How long a path's cached size stays fresh before the background worker may measure it again.
pub const REFRESH_MS: i64 = 5 * 60 * 1000;

/// The background walk's own bounds: it is off the request path, but still finite.
const CACHE_WALK_DEADLINE_MS: u64 = 2_000;
const CACHE_WALK_MAX_ENTRIES: usize = 200_000;

/// How many directory totals the mtime memo keeps before it is dropped rather than grown for ever.
const MEMO_MAX: usize = 4096;

/// What one cached measurement says, and how old it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CachedSize {
    pub bytes: Option<u64>,
    pub complete: bool,
    /// Milliseconds since the measurement was taken, or `None` before the first one.
    pub age_ms: Option<u64>,
}

#[derive(Default)]
struct Entry {
    bytes: Option<u64>,
    complete: bool,
    measured_ms: Option<i64>,
    mtime_ns: Option<u128>,
    next_refresh_ms: i64,
    pending: bool,
}

#[derive(Default)]
struct State {
    entries: HashMap<PathBuf, Entry>,
    queue: VecDeque<PathBuf>,
}

struct Worker {
    state: Mutex<State>,
    wake: Condvar,
}

static WORKER: OnceLock<Arc<Worker>> = OnceLock::new();
static WALKS: AtomicU64 = AtomicU64::new(0);

/// How many bounded walks this process has started: the counter the status path's test watches
/// to prove that a request only reads the cache.
pub fn walks() -> u64 {
    WALKS.load(Ordering::Relaxed)
}

pub(super) fn note_walk() {
    WALKS.fetch_add(1, Ordering::Relaxed);
}

fn worker() -> &'static Arc<Worker> {
    WORKER.get_or_init(|| {
        let w = Arc::new(Worker {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
        });
        let running = w.clone();
        let _ = std::thread::Builder::new()
            .name("letibot-size-cache".into())
            .spawn(move || run(running));
        w
    })
}

/// The cached size for `path`, never walking on this thread. A path that has never been measured
/// (or whose refresh interval has passed) is queued for the background worker and answers what
/// is already known - `None` on the first call.
pub fn cached(path: &Path) -> CachedSize {
    let w = worker();
    let now = super::now_ms();
    let mut st = w.state.lock().unwrap_or_else(|e| e.into_inner());
    let entry = st.entries.entry(path.to_path_buf()).or_default();
    let due = !entry.pending && (entry.measured_ms.is_none() || now >= entry.next_refresh_ms);
    if due {
        entry.pending = true;
    }
    let answer = CachedSize {
        bytes: entry.bytes,
        complete: entry.complete,
        age_ms: entry
            .measured_ms
            .map(|at| now.saturating_sub(at).max(0) as u64),
    };
    if due {
        st.queue.push_back(path.to_path_buf());
        w.wake.notify_one();
    }
    answer
}

fn run(w: Arc<Worker>) {
    loop {
        let path = {
            let mut st = w.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(path) = st.queue.pop_front() {
                    break path;
                }
                st = w.wake.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let previous = {
            let st = w.state.lock().unwrap_or_else(|e| e.into_inner());
            st.entries
                .get(&path)
                .map(|e| (e.bytes, e.complete, e.mtime_ns))
        };
        let measured = measure(&path, previous);
        let now = super::now_ms();
        let mut st = w.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = st.entries.entry(path).or_default();
        entry.pending = false;
        entry.bytes = measured.0;
        entry.complete = measured.1;
        entry.mtime_ns = measured.2;
        entry.measured_ms = Some(now);
        entry.next_refresh_ms = now + REFRESH_MS;
    }
}

/// Measure `path`, reusing the previous number when the root directory's mtime is unchanged.
fn measure(
    path: &Path,
    previous: Option<(Option<u64>, bool, Option<u128>)>,
) -> (Option<u64>, bool, Option<u128>) {
    let mtime = root_mtime_ns(path);
    if let Some((Some(bytes), true, Some(old))) = previous
        && mtime == Some(old)
    {
        return (Some(bytes), true, mtime);
    }
    let (bytes, complete) = walk_bounded(
        path,
        Duration::from_millis(CACHE_WALK_DEADLINE_MS),
        CACHE_WALK_MAX_ENTRIES,
    );
    (bytes, complete, mtime)
}

fn root_mtime_ns(path: &Path) -> Option<u128> {
    std::fs::metadata(path).ok().and_then(|m| mtime_ns(&m))
}

fn mtime_ns(meta: &std::fs::Metadata) -> Option<u128> {
    meta.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos())
}

// ---------------------------------------------------------------- the bounded walk itself

/// One directory's own total, remembered while its mtime is unchanged.
static MEMO: OnceLock<Mutex<HashMap<PathBuf, (u128, u64)>>> = OnceLock::new();

fn memo_for() -> &'static Mutex<HashMap<PathBuf, (u128, u64)>> {
    MEMO.get_or_init(|| Mutex::new(HashMap::new()))
}

fn memo_get(path: &Path, mtime: u128) -> Option<u64> {
    let memo = memo_for().lock().unwrap_or_else(|e| e.into_inner());
    memo.get(path)
        .filter(|(at, _)| *at == mtime)
        .map(|(_, bytes)| *bytes)
}

fn memo_put(path: &Path, mtime: u128, bytes: u64) {
    let mut memo = memo_for().lock().unwrap_or_else(|e| e.into_inner());
    if memo.len() >= MEMO_MAX && !memo.contains_key(path) {
        memo.clear();
    }
    memo.insert(path.to_path_buf(), (mtime, bytes));
}

struct WalkCtx {
    deadline: Instant,
    max_entries: usize,
    entries: usize,
}

impl WalkCtx {
    fn expired(&self) -> bool {
        self.entries > self.max_entries || Instant::now() > self.deadline
    }
}

/// How big a path is, and whether the walk finished. Bounded by both a deadline and an entry
/// count, and memoized per directory while that directory's mtime is unchanged.
pub(super) fn walk_bounded(
    path: &Path,
    budget: Duration,
    max_entries: usize,
) -> (Option<u64>, bool) {
    note_walk();
    let mut ctx = WalkCtx {
        deadline: Instant::now() + budget,
        max_entries,
        entries: 0,
    };
    let (bytes, complete) = walk_dir(path, &mut ctx, 0);
    (Some(bytes), complete)
}

const MAX_DEPTH: usize = 64;

fn walk_dir(dir: &Path, ctx: &mut WalkCtx, depth: usize) -> (u64, bool) {
    if depth > MAX_DEPTH {
        return (0, false);
    }
    if ctx.expired() {
        return (0, false);
    }
    let Some(mtime) = root_mtime_ns(dir) else {
        return (0, true);
    };
    if let Some(bytes) = memo_get(dir, mtime) {
        return (bytes, true);
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, true);
    };
    let mut total = 0u64;
    let mut complete = true;
    for entry in rd.flatten() {
        ctx.entries += 1;
        if ctx.expired() {
            complete = false;
            break;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            let (bytes, whole) = walk_dir(&entry.path(), ctx, depth + 1);
            total += bytes;
            complete &= whole;
        } else {
            total += meta.len();
        }
    }
    if complete && root_mtime_ns(dir) == Some(mtime) {
        memo_put(dir, mtime, total);
    }
    (total, complete)
}
