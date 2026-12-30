//! Bounded directory sizes, and the background cache an MCP request path reads instead.
//!
//! A request handler must not walk a build tree: an owner's `target/` and `wt/` are gigabytes
//! across hundreds of thousands of files, and the bridge serves status on a five-second cadence.
//! The cache answers `None` until its worker has measured the path, then answers the last
//! measurement with its age, refreshing at most once per [`REFRESH_MS`] per path. A directory
//! whose modification time has not moved is not walked again: its size cannot have changed by
//! anything the directory itself records.
//!
//! A walk that hits its bound answers a lower bound and not a size. Such an entry is retried after
//! [`PARTIAL_RETRY_MS`] instead of waiting the full refresh, and a retry resumes where the last one
//! stopped, because every subtree a walk finished sits in the mtime memo. The reader draws the
//! number as `>= 4 MiB` (`plan::HoldingView::size`), so a `holds:` line never passes a partial
//! measurement off as the tree.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// How long a path's cached size stays fresh before the background worker may measure it again.
pub const REFRESH_MS: i64 = 5 * 60 * 1000;

/// How soon a walk that hit its bound is measured again. Its number is only a lower bound until it
/// finishes, so the wait is short; it doubles with every attempt that ends truncated, up to
/// [`REFRESH_MS`], so a tree that never fits inside the bound is not walked for ever.
pub const PARTIAL_RETRY_MS: i64 = 10_000;

/// The background walk's own bounds: it is off the request path, but still finite.
const CACHE_WALK_DEADLINE_MS: u64 = 2_000;
const CACHE_WALK_MAX_ENTRIES: usize = 200_000;

/// The bounds the cache worker measures with. [`Bounds::default`] is the box's own answer; a test
/// replaces them so it never depends on a real 2 s walk finishing on a loaded box: a generous
/// deadline rules truncation out, and `max_entries: 1` forces it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    /// How long one walk may run before it stops and calls its number a lower bound.
    pub deadline_ms: u64,
    /// How many entries one walk may visit before it stops the same way.
    pub max_entries: usize,
    /// How long a whole measurement stays fresh.
    pub refresh_ms: i64,
    /// How soon a truncated measurement is retried, before the backoff.
    pub retry_ms: i64,
}

impl Bounds {
    /// The box's own bounds: what a daemon walks with when nobody has replaced them.
    const fn production() -> Bounds {
        Bounds {
            deadline_ms: CACHE_WALK_DEADLINE_MS,
            max_entries: CACHE_WALK_MAX_ENTRIES,
            refresh_ms: REFRESH_MS,
            retry_ms: PARTIAL_RETRY_MS,
        }
    }
}

impl Default for Bounds {
    fn default() -> Bounds {
        Self::production()
    }
}

static BOUNDS: Mutex<Bounds> = Mutex::new(Bounds::production());

fn bounds() -> Bounds {
    *BOUNDS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Set the cache's bounds for the duration of a test. The worker reads them per walk, so one test
/// can force a truncation or rule it out whatever the box is doing. Process-global: one such test
/// at a time, and restore [`Bounds::default`] when it ends.
#[doc(hidden)]
pub fn set_bounds_for_test(b: Bounds) {
    *BOUNDS.lock().unwrap_or_else(|e| e.into_inner()) = b;
}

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
    /// How many walks of this one have ended truncated in a row: what backs the retry off.
    partial_tries: u32,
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
        let b = bounds();
        let mut st = w.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = st.entries.entry(path).or_default();
        entry.pending = false;
        entry.bytes = measured.0;
        entry.complete = measured.1;
        entry.mtime_ns = measured.2;
        entry.measured_ms = Some(now);
        entry.partial_tries = if measured.1 {
            0
        } else {
            entry.partial_tries.saturating_add(1)
        };
        entry.next_refresh_ms = now + next_refresh_delay_ms(measured.1, entry.partial_tries, &b);
    }
}

/// When a path is measured again. A whole walk buys the refresh. A truncated one is a lower bound,
/// so it is retried after [`Bounds::retry_ms`], doubled for every attempt that ended truncated and
/// capped at the refresh: a tree that never fits inside the bound falls back to the normal cadence
/// instead of being walked continuously. The retry is not a restart from nothing - every subtree
/// the last walk finished is in the mtime memo, so only what is left gets walked.
fn next_refresh_delay_ms(complete: bool, partial_tries: u32, b: &Bounds) -> i64 {
    if complete || partial_tries == 0 {
        return b.refresh_ms;
    }
    // The shift is capped and the product saturates so that the cap at `refresh_ms` is what ends
    // the backoff, not arithmetic: `retry_ms` doubled far past any refresh still waits the refresh.
    let doubled = b
        .retry_ms
        .saturating_mul(1i64 << (partial_tries - 1).min(30));
    doubled.min(b.refresh_ms).max(1)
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
    let b = bounds();
    let (bytes, complete) = walk_bounded(path, Duration::from_millis(b.deadline_ms), b.max_entries);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory tree of its own, removed when the test ends.
    struct Fixture(PathBuf);

    impl Fixture {
        fn new(tag: &str) -> Fixture {
            let p = std::env::temp_dir().join(format!(
                "letibot-size-cache-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&p).unwrap();
            Fixture(p)
        }

        /// `dirs` directories of `files` files of `size` bytes each, and the tree's own byte count.
        fn tree(&self, dirs: usize, files: usize, size: usize) -> u64 {
            let mut total = 0u64;
            for d in 0..dirs {
                let sub = self.0.join(format!("d{d}"));
                std::fs::create_dir_all(&sub).unwrap();
                for f in 0..files {
                    std::fs::write(sub.join(format!("f{f}")), vec![b'x'; size]).unwrap();
                    total += size as u64;
                }
            }
            total
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The bounds are process-global, so a test that changes them puts the box's own back.
    struct Restore;

    impl Drop for Restore {
        fn drop(&mut self) {
            set_bounds_for_test(Bounds::default());
        }
    }

    /// The cached reading once it says `what`, walking nothing on this thread.
    fn wait_for(path: &Path, what: impl Fn(&CachedSize) -> bool, within: Duration) -> CachedSize {
        let due = Instant::now() + within;
        loop {
            let reading = cached(path);
            if what(&reading) {
                return reading;
            }
            assert!(
                Instant::now() < due,
                "the cache never answered {reading:?} within {within:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A truncated walk is a lower bound, so it is due again soon, and the wait doubles with every
    /// attempt that ends truncated up to the refresh: a tree that never fits inside the bound must
    /// not be walked for ever (gap 12-30).
    #[test]
    fn a_truncated_walk_is_due_again_soon_and_backs_off_to_the_refresh() {
        let b = Bounds {
            deadline_ms: 2_000,
            max_entries: 10,
            refresh_ms: 300_000,
            retry_ms: 1_000,
        };
        assert_eq!(next_refresh_delay_ms(true, 0, &b), 300_000);
        assert_eq!(
            next_refresh_delay_ms(true, 3, &b),
            300_000,
            "a whole walk after truncated ones buys the refresh back"
        );
        assert_eq!(next_refresh_delay_ms(false, 1, &b), 1_000);
        assert_eq!(next_refresh_delay_ms(false, 2, &b), 2_000);
        assert_eq!(next_refresh_delay_ms(false, 3, &b), 4_000);
        assert_eq!(
            next_refresh_delay_ms(false, 40, &b),
            300_000,
            "the backoff never waits longer than the refresh"
        );
        assert!(
            next_refresh_delay_ms(false, 1, &Bounds::default()) < REFRESH_MS,
            "a lower bound must not wait the box's whole refresh"
        );
    }

    /// A walk that hit its bound is a lower bound, and it is retried soon rather than after the
    /// full refresh: the retry finishes the tree, so a `holds:` line stops reading a partial
    /// number as the size long before the next refresh (gap 12-30).
    #[test]
    fn a_truncated_cached_walk_is_retried_soon_and_ends_up_whole() {
        let _restore = Restore;
        let dir = Fixture::new("retry");
        let total = dir.tree(3, 4, 1024);
        // A bound no walk of this tree can fit, and a refresh far away: the only way the tree
        // ends up measured whole is a retry that is not the refresh.
        set_bounds_for_test(Bounds {
            deadline_ms: 60_000,
            max_entries: 1,
            refresh_ms: 300_000,
            retry_ms: 150,
        });

        let first = cached(&dir.0);
        assert!(
            first.bytes.is_none(),
            "the first call answers what is already known, which is nothing"
        );
        let partial = wait_for(&dir.0, |c| c.bytes.is_some(), Duration::from_secs(20));
        assert!(!partial.complete, "a bound walk claimed the tree was whole");
        assert!(
            partial.bytes.is_some_and(|b| b < total),
            "a truncated walk measured the whole tree: {partial:?} of {total}"
        );

        // Give the retry a bound it can fit: the number stops being a lower bound soon, and the
        // 300 s refresh is nowhere near. Nothing here waits on a real walk finishing quickly, so
        // a loaded box cannot make this test fail.
        set_bounds_for_test(Bounds {
            max_entries: 100_000,
            ..bounds()
        });
        let whole = wait_for(&dir.0, |c| c.complete, Duration::from_secs(10));
        assert_eq!(
            whole.bytes,
            Some(total),
            "the retried walk did not measure the tree whole"
        );
    }
}
