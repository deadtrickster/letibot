//! The daemon watching its own memory, so a daemon that grows until the kernel kills it leaves
//! lines about memory in its log.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::hub::HubCensus;
use letibot_sessionlog::registry::Registry;
use letibot_tools::exec::human_bytes;

// ===== 1. The allocator =====

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static LARGE: AtomicU64 = AtomicU64::new(0);
static LARGE_THRESHOLD: AtomicUsize = AtomicUsize::new(64 << 20);

thread_local! {
    /// Set while this thread is logging a large allocation: the log line and its backtrace
    /// allocate, and an allocator that logged its own logging would not stop.
    static LOGGING: Cell<bool> = const { Cell::new(false) };
}

/// The system allocator, counted. See the module docs. One `fetch_add` and one `fetch_max`
/// per allocation; the large-allocation path is taken only above the threshold.
pub struct Counting;

/// Below this many bytes nothing is logged, whatever the setting says: a threshold of a few
/// bytes would log every allocation and the daemon would do nothing else.
const LARGE_FLOOR: usize = 1 << 20;

/// Log any single allocation of `bytes` or more. Read from `LETIBOT_LARGE_ALLOC` at start.
pub fn set_large_threshold(bytes: usize) {
    LARGE_THRESHOLD.store(bytes.max(LARGE_FLOOR), Ordering::Relaxed);
}

/// Bytes the program holds from the allocator right now, the most it ever held, and how many
/// single allocations reached the threshold.
pub fn heap() -> (usize, usize, u64) {
    (
        LIVE.load(Ordering::Relaxed),
        PEAK.load(Ordering::Relaxed),
        LARGE.load(Ordering::Relaxed),
    )
}

fn grew(n: usize) {
    let live = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

fn large(size: usize, how: &str) {
    if size < LARGE_THRESHOLD.load(Ordering::Relaxed) {
        return;
    }
    LARGE.fetch_add(1, Ordering::Relaxed);
    // The count stands whatever the level says - `heap()` answers with it - but the line and
    // its backtrace are the `debug` class, and the backtrace is the expensive half: captured
    // and thrown away at the default level, it is the daemon spending cycles on a log nobody
    // is reading. One atomic load gates both.
    if !crate::loglevel::at_least(crate::loglevel::Level::Debug) {
        return;
    }
    // `try_with`: during a thread's teardown its locals may be gone, and an allocation then is
    // counted and not logged rather than a panic inside the allocator.
    let _ = LOGGING.try_with(|busy| {
        if busy.get() {
            return;
        }
        busy.set(true);
        let bt = std::backtrace::Backtrace::force_capture();
        eprintln!(
            "memwatch: LARGE {how} of {} ({size} bytes); heap live {}\n{bt}",
            human_bytes(size as u64),
            human_bytes(LIVE.load(Ordering::Relaxed) as u64)
        );
        busy.set(false);
    });
}

// SAFETY: every call is forwarded to `System` with the same arguments; the counters and the log
// line are side effects that neither touch the returned memory nor change its layout.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            grew(l.size());
            large(l.size(), "alloc");
        }
        p
    }

    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            grew(l.size());
            large(l.size(), "alloc");
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, l: Layout) {
        unsafe { System.dealloc(ptr, l) };
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, l, new) };
        if !p.is_null() {
            let old = l.size();
            if new >= old {
                grew(new - old);
                // A `Vec` doubling past the threshold is exactly what this is for, and each
                // doubling above it is its own line - rare by construction.
                large(new, "realloc");
            } else {
                LIVE.fetch_sub(old - new, Ordering::Relaxed);
            }
        }
        p
    }
}

// ===== 2. The C allocator =====

/// glibc's `mallopt` parameters and `malloc_trim`, declared here rather than pulled in: the
/// `libc` crate does not name the parameters, and they are glibc's own numbers.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod glibc {
    /// `M_TRIM_THRESHOLD`, `M_MMAP_THRESHOLD` and `M_ARENA_MAX` from `malloc.h`.
    pub const MMAP_THRESHOLD: i32 = -3;
    pub const ARENA_MAX: i32 = -8;

    // SAFETY: both declarations match the C library's prototypes in `malloc.h`.
    unsafe extern "C" {
        pub fn mallopt(param: i32, value: i32) -> i32;
        pub fn malloc_trim(pad: usize) -> i32;
    }
}

/// What [`bound_malloc`] asks glibc for: `(arena_max, mmap_threshold_bytes)`, where `0` leaves
/// glibc's own value. Read from `LETIBOT_MALLOC_ARENA_MAX` (a count, default the cores up to
/// 16) and `LETIBOT_MALLOC_MMAP_THRESHOLD` (bytes, default 4 MiB).
pub fn malloc_bounds() -> (i32, usize) {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let arenas = match std::env::var("LETIBOT_MALLOC_ARENA_MAX") {
        Ok(v) => v.trim().parse::<i32>().unwrap_or(0),
        Err(_) => i32::try_from(cores.min(16)).unwrap_or(16),
    };
    let mmap = match std::env::var("LETIBOT_MALLOC_MMAP_THRESHOLD") {
        Ok(v) => letibot_tools::exec::memory::Amount::parse(&v)
            .map(|a| a.resolve(0) as usize)
            .unwrap_or(0),
        Err(_) => 4 << 20,
    };
    (arenas.max(0), mmap)
}

/// Bound what glibc keeps after a free, before the daemon spawns a thread.
///
/// The resident a daemon creeps with is not the Rust heap: `heap` counts what is LIVE, and the C
/// allocator keeps what it freed. Measured on this box (glibc 2.43, C control, 29 Dec): a `free`
/// returns only the top of a heap - 256 MiB touched and the top half freed came straight back to
/// 130 MiB - while the same numbers with the MIDDLE freed held 257 MiB, and a heap that ends up
/// empty is not released at all until somebody walks it. Each thread that contends for malloc gets
/// an arena of its own, growing in 64 MiB heaps, so a daemon with sixty threads accumulates dozens
/// of them: 0.3 to 1.5 GiB on the 12-28 sweep against a 200 MiB live heap, and the 24-thread
/// control ran to 1.5 GiB with 0.77 GiB held over its live set.
///
/// `M_ARENA_MAX` caps how many heaps can exist; a fixed `M_MMAP_THRESHOLD` keeps a multi-megabyte
/// buffer out of a heap altogether (glibc raises its dynamic one up to 32 MiB, and an mmap'd buffer
/// is munmap'd on free, so it strands nothing). Neither one returns what is already stranded -
/// [`reclaim`] does that.
pub fn bound_malloc() {
    let (arenas, mmap) = malloc_bounds();
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        if arenas > 0 {
            // SAFETY: mallopt takes two ints and touches only glibc's own tunables.
            unsafe { glibc::mallopt(glibc::ARENA_MAX, arenas) };
        }
        if mmap > 0 {
            // SAFETY: as above. The value is in bytes and glibc caps it at 32 MiB.
            unsafe { glibc::mallopt(glibc::MMAP_THRESHOLD, mmap as i32) };
        }
        if arenas > 0 || mmap > 0 {
            eprintln!(
                "memwatch: malloc bounds - arenas {} · mmap threshold {} · \
                 `LETIBOT_MALLOC_ARENA_MAX=0 LETIBOT_MALLOC_MMAP_THRESHOLD=0` leaves glibc's own",
                if arenas > 0 {
                    arenas.to_string()
                } else {
                    "glibc's".to_string()
                },
                if mmap > 0 {
                    human_bytes(mmap as u64)
                } else {
                    "glibc's".to_string()
                },
            );
        }
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let _ = (arenas, mmap);
}

/// Below this the gap between the resident and the live heap is not worth a walk of every
/// arena: a reading moves by pages, and a trim that freed a page would be noise.
pub const TRIM_FLOOR: u64 = 64 << 20;

/// Above this a trim says itself at the default level. A daemon that strands and reclaims a few
/// tens of megabytes a minute is doing normal work; one that just gave back a quarter of a gigabyte
/// is the case the operator wants in the log without turning on `debug`.
pub const TRIM_LOUD: u64 = 256 << 20;

/// Give back what the C allocator holds and nothing lives in, as `(was, now)` resident.
///
/// `rss` minus `live` is the memory the allocator does not count: the holes left by a free that was
/// not at a heap's top, the heaps that ended up empty, and what the C libraries hold (see
/// [`bound_malloc`]). `malloc_trim(0)` walks every arena, releases the heaps holding nothing live
/// and trims each heap's top - the one call that makes a daemon's resident follow its live heap
/// back down. Measured: 192 MiB stranded by a middle free, 191 MiB returned by the trim
/// (`tests/stranded_memory.rs`). `None` when the gap is under `floor` or the trim released nothing.
pub fn reclaim(rss: u64, live: usize, floor: u64) -> Option<(u64, u64)> {
    if rss.saturating_sub(live as u64) < floor {
        return None;
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: malloc_trim(0) returns free pages of glibc's own arenas to the kernel and
        // touches no pointer this program holds.
        if unsafe { glibc::malloc_trim(0) } == 0 {
            return None;
        }
        Some((rss, resident().rss))
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        let _ = (rss, live, floor);
        None
    }
}

// ===== 3. The watchdog =====

/// The first resident-memory step that triggers a census; each after it is double the last.
const FIRST_STEP: u64 = 1 << 30;

/// One minute, unless `LETIBOT_MEMWATCH_SECS` says otherwise.
pub const DEFAULT_EVERY: Duration = Duration::from_secs(60);

/// Start the watchdog. `leaf` is the daemon's own cgroup when it runs in a delegated scope
/// (`exec::delegate_memory`), for the `memory.high` throttle count.
pub fn spawn(registry: Arc<Registry>, every: Duration, leaf: Option<PathBuf>) {
    let spawned = std::thread::Builder::new()
        .name("memwatch".into())
        .spawn(move || watch(registry, every, leaf));
    if let Err(e) = spawned {
        eprintln!(
            "memwatch: the watchdog did not start ({e}); this daemon's memory goes unwatched"
        );
    }
}

fn watch(registry: Arc<Registry>, every: Duration, leaf: Option<PathBuf>) {
    let mut next_step = FIRST_STEP;
    let mut said: HashSet<(String, &'static str)> = HashSet::new();
    let mut throttled_seen = 0u64;
    let mut tick = 0u64;
    let mut before: Option<BTreeMap<String, i64>> = None;
    let mut floor = Floor::default();
    let mut creep_alarm = Creep::default();
    loop {
        std::thread::sleep(every);
        tick += 1;
        let mut held = resident();
        let (live, peak, large_n) = heap();
        // The resident minus the live heap is what the C allocator kept after the free. Give it
        // back before the reading is taken, so the numbers below are what the daemon holds.
        if let Some((was, now)) = reclaim(held.rss, live, TRIM_FLOOR) {
            let freed = was.saturating_sub(now);
            let line = format!(
                "memwatch: TRIM - the allocator gave back {} (rss {} -> {}, heap live {})",
                human_bytes(freed),
                human_bytes(was),
                human_bytes(now),
                human_bytes(live as u64),
            );
            if freed >= TRIM_LOUD {
                eprintln!("{line}");
            } else {
                log_debug!("{line}");
            }
            held = resident();
        }
        let rss = held.rss;
        let census = registry.census();
        let threads = thread_names();
        // The per-minute reading is the `debug` class: every daemon wrote one a minute whatever
        // it was doing, and on a box with a dozen daemons that is the log - the 20 MB one this
        // demotion answers was 99.9% these lines. The readings still go to the instruments
        // (the metrics DB) whatever the level says; the alarms below still print.
        log_debug!(
            "memwatch: {}",
            summary(
                rss,
                held.anon,
                live,
                peak,
                large_n,
                threads.values().sum(),
                &census
            )
        );
        // What MOVED since the last line, because a total that is the same every minute says a leak
        // is not happening and a total that climbs says nothing about which term climbed.
        let now = terms(rss, held.anon, live, threads.values().sum(), &census);
        if let Some(was) = &before {
            let grew = creep(was, &now);
            if !grew.is_empty() {
                log_debug!("memwatch: grew {grew}");
            }
        }
        // The creep is judged on the FLOOR, not on this reading. The trim above has already given
        // back whatever the allocator was holding free, so a resident that climbs and falls back
        // to the same place is a working set - and that sawtooth is what a busy daemon looks
        // like. The rule this replaces counted consecutive readings higher than the one before,
        // which said a creep 18 598 times in this box's metrics database against 445 for the
        // high-water mark, on daemons whose live heap was flat. What is said now is the bottom
        // rising window over window with nothing in the census to account for it: the shape that
        // took a daemon to 113 GB and left no line in its log about it.
        match floor
            .reading(rss, &now)
            .filter(|rose| unaccounted(&rose.was, &now))
        {
            Some(rose) => {
                if creep_alarm.says(rose.run, true, tick) {
                    let detail = creep_detail(&rose, rss, held.anon, live, &creep(&rose.was, &now));
                    eprintln!("memwatch: MEMORY CREEP - {detail}");
                    registry.broadcast(SessionEvent::warning("memory_creep", detail));
                }
            }
            // A floor that came back down, or a rise the census accounts for: the episode is
            // over, and the next one earns its notices from the start.
            None => {
                creep_alarm.says(0, false, tick);
            }
        }
        before = Some(now);
        // The number over time: every fifth line - five minutes at the default - and at every
        // census step below.
        if tick % 5 == 1 || rss >= next_step {
            crate::instruments::mem_sample(
                rss,
                held.anon,
                live,
                peak,
                threads.values().sum(),
                &census,
            );
        }

        // The bounds, asserted.
        for (c, _) in &census {
            for (kind, broken) in broken_bounds(c) {
                if said.insert((c.session_id.clone(), kind)) {
                    eprintln!("memwatch: BOUND BROKEN in {}: {broken}", c.session_id);
                    if let Some(h) = registry.get(&c.session_id) {
                        h.warn(
                            "memory_bound_broken",
                            format!(
                                "this session's {broken}. A bound the daemon relies on to keep \
                                 its memory flat did not hold; the daemon's log has the census."
                            ),
                        );
                    }
                }
            }
        }

        // The throttle, when the daemon is past its own `memory.high`.
        if let Some(n) = leaf.as_ref().and_then(|l| throttle_events(l))
            && n > throttled_seen
        {
            eprintln!(
                "memwatch: THROTTLED — the daemon is past its memory.high ({} times so far); the \
                 kernel is reclaiming from it and it will be slow",
                n
            );
            throttled_seen = n;
        }

        // A step crossed: the census, and a word to every session.
        if rss >= next_step {
            while rss >= next_step {
                next_step = next_step.saturating_mul(2);
            }
            let report = full_census(rss, live, peak, &census, &threads);
            eprintln!("memwatch: CENSUS at {}\n{report}", human_bytes(rss));
            registry.broadcast(SessionEvent::warning(
                "memory_high",
                format!(
                    "the daemon now holds {} resident (heap {}). That is not normal for a \
                     daemon; the census is in its log. Restarting the daemon frees it; saying \
                     so to the operator is the right move if you see this.",
                    human_bytes(rss),
                    human_bytes(live as u64)
                ),
            ));
        }
    }
}

/// The daemon's own resident memory, from `/proc/self/status`: what it holds, how much of it is
/// anonymous, and how much the kernel has swapped out.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Resident {
    pub rss: u64,
    pub anon: u64,
    pub swap: u64,
}

/// The daemon's own reading of `/proc/self/status`. `anon` is what has no file behind it, which is
/// where the allocator's arenas and the C libraries live; `rss - anon` is the mapped binary and its
/// libraries, which nobody is leaking.
pub fn resident() -> Resident {
    let Ok(s) = std::fs::read_to_string("/proc/self/status") else {
        return Resident::default();
    };
    let mut out = Resident::default();
    for l in s.lines() {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let kb = v
            .split_whitespace()
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0);
        match k {
            "VmRSS" => out.rss = kb * 1024,
            "RssAnon" => out.anon = kb * 1024,
            "VmSwap" => out.swap = kb * 1024,
            _ => {}
        }
    }
    out
}

/// `memory.events`' `high` count for the daemon's leaf: how often it has been throttled.
fn throttle_events(leaf: &std::path::Path) -> Option<u64> {
    let s = std::fs::read_to_string(leaf.join("memory.events")).ok()?;
    s.lines()
        .find_map(|l| l.strip_prefix("high "))
        .and_then(|n| n.trim().parse().ok())
}

/// The terms one reading watches, by name, so two readings can be subtracted. A name is what the log
/// has to say to be actionable: `s-1 log` and not `logs`.
pub fn terms(
    rss: u64,
    anon: u64,
    live: usize,
    threads: usize,
    census: &[(HubCensus, usize)],
) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    out.insert("rss".into(), rss as i64);
    out.insert("rss anon".into(), anon as i64);
    out.insert("heap".into(), live as i64);
    // The memory the allocator does not count live: the free pages of its arenas and what the C
    // libraries hold. This is the term the daemon could not name before - `memory_creep` said
    // "nothing it can account for" and gave the reader no number to go with it.
    out.insert("stranded".into(), rss.saturating_sub(live as u64) as i64);
    out.insert("threads".into(), threads as i64);
    for (c, jobs) in census {
        let s = &c.session_id;
        for (what, n) in [
            ("log", c.log_bytes),
            ("events", c.log_events),
            ("view", c.view.items),
            ("settled", c.view.settled),
            ("warnings", c.view.warnings),
            ("subagents", c.view.subagents),
            ("jobs", *jobs),
            ("harness", c.footprint.total()),
        ] {
            out.insert(format!("{s} {what}"), n as i64);
        }
    }
    out
}

/// What grew between two readings, biggest first, as the sentence the log prints. Empty when nothing
/// moved: a line that says `grew 0` every minute is one nobody reads.
pub fn creep(before: &BTreeMap<String, i64>, now: &BTreeMap<String, i64>) -> String {
    /// Below this a delta is noise: a page, a refill, one event's worth of a hub.
    const FLOOR: i64 = 128 << 10;
    /// Counts are not bytes, and one thread or one event is a fact at any size.
    const COUNT_FLOOR: i64 = 1;
    let counts = [
        "threads",
        "events",
        "view",
        "settled",
        "warnings",
        "subagents",
        "jobs",
    ];
    let is_count = |name: &str| {
        counts
            .iter()
            .any(|c| name == *c || name.ends_with(&format!(" {c}")))
    };
    let mut grew: Vec<(&String, i64)> = now
        .iter()
        .filter_map(|(name, v)| {
            let was = before.get(name).copied().unwrap_or(0);
            let delta = v - was;
            let floor = if is_count(name) { COUNT_FLOOR } else { FLOOR };
            (delta >= floor).then_some((name, delta))
        })
        .collect();
    grew.sort_by_key(|(_, d)| std::cmp::Reverse(*d));
    grew.iter()
        .take(6)
        .map(|(name, d)| {
            if is_count(name) {
                format!("{name} +{d}")
            } else {
                format!("{name} +{}", human_bytes(*d as u64))
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// How many readings a daemon gets before its growth can be creep. The first minutes of a daemon
/// are loading - the registry, the stores, the first session's rows - and the resident count climbs
/// while nothing the census names has grown yet. The 12-24 sweep saw `memory_creep` on a daemon
/// four minutes old, at 715 MiB, with nothing wrong; ten readings is the first age at which three
/// growing ones say something about a leak rather than about a start.
pub const WARMUP_READINGS: u64 = 10;

/// When a creep is news, kept by the watchdog: the first reading of an episode, and then each
/// time the run of growing readings has doubled. A notice per tick is a distinct note on every
/// head, and the head's list is short - the older diagnostics it holds go out with them.
#[derive(Default)]
pub struct Creep {
    /// The reading this episode was last said at; zero until it is said.
    said_at: u32,
}

impl Creep {
    /// Whether `creeping` rising floors in a row, with the census unable to account for them, are
    /// worth another notice. A window whose floor came back down ends the episode, and a daemon
    /// younger than [`WARMUP_READINGS`] has none to give: `tick` is the reading's number since the
    /// watchdog started, and `creeping` counts [`Floor`] windows, not readings.
    pub fn says(&mut self, creeping: u32, unaccounted: bool, tick: u64) -> bool {
        if creeping == 0 {
            self.said_at = 0;
            return false;
        }
        if tick < WARMUP_READINGS || creeping < 3 || !unaccounted {
            return false;
        }
        // Doubling, the rung `memory_high` climbs on: the second notice says the leak outlived the
        // first by as much again, which is a new fact, where "one more reading" is not.
        if self.said_at > 0 && creeping < self.said_at.saturating_mul(2) {
            return false;
        }
        self.said_at = creeping;
        true
    }
}

/// How many readings make a window the floor is judged over. One reading is a minute at the
/// default, so ten is long enough for a busy daemon's sawtooth to show both its peak and its
/// bottom, and short enough that a real climb is named inside the hour.
pub const FLOOR_WINDOW: u64 = 10;

/// The rise in the bottom of one window over the bottom of the last that is worth saying. Below
/// this, a floor that moved is one arena's worth of ordinary traffic: the daemon measured here
/// moved its bottom by hundreds of MiB a minute and came back, and a watch that called that a
/// creep is the one this file is about.
pub const FLOOR_STEP: u64 = 64 << 20;

/// The floor rose: the bottom of the window before, the bottom of this one, how many windows in a
/// row that has happened, and the census terms as they stood at the earlier bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rose {
    /// Windows running the floor has climbed in, 1 for the first.
    pub run: u32,
    /// What the resident fell back to in the window before this one.
    pub from: u64,
    /// What it has not gone below since.
    pub to: u64,
    /// The census at the earlier bottom, so the rise is compared with what the daemon held then
    /// and not with the minute the notice happens to be said in.
    pub was: BTreeMap<String, i64>,
}

/// The judge: the lowest resident of each window of [`FLOOR_WINDOW`] readings, against the lowest
/// of the window before.
///
/// Why the bottom and not the reading. A daemon's resident is the working set plus what glibc has
/// not handed back, and the working set of a box running twenty sessions is hundreds of MiB of
/// swing - the trim below already returns the freed pages every minute, so a reading higher than
/// the last one says the daemon was busy. A leak is the part that never comes back, and the only
/// reading of it that survives the swing is the low point: it climbs and stays climbed.
#[derive(Default)]
pub struct Floor {
    /// The lowest reading of the window being filled, with the census that came with it.
    low: Option<(u64, BTreeMap<String, i64>)>,
    /// Readings taken into the window being filled.
    seen: u64,
    /// The bottom of the last closed window.
    before: Option<(u64, BTreeMap<String, i64>)>,
    /// Windows running the bottom has risen in.
    rising: u32,
}

impl Floor {
    /// Take one reading. `Some` when a window has just closed and its bottom is at least
    /// [`FLOOR_STEP`] above the bottom of the window before; `None` every other time, including
    /// the first window, which has nothing to be compared with.
    pub fn reading(&mut self, rss: u64, census: &BTreeMap<String, i64>) -> Option<Rose> {
        if rss == 0 {
            // A reading the kernel did not give. Filing it as a floor would make the next real
            // reading look like a climb of the whole resident.
            return None;
        }
        match &mut self.low {
            None => self.low = Some((rss, census.clone())),
            Some((was, terms)) => {
                if rss < *was {
                    *was = rss;
                    *terms = census.clone();
                }
            }
        }
        self.seen += 1;
        if self.seen < FLOOR_WINDOW {
            return None;
        }
        self.seen = 0;
        let (low, terms) = self.low.take()?;
        let prev = self.before.replace((low, terms));
        let Some((from, was)) = prev else {
            self.rising = 0;
            return None;
        };
        if low < from.saturating_add(FLOOR_STEP) {
            // The floor held, or came down: the episode is over.
            self.rising = 0;
            return None;
        }
        self.rising += 1;
        Some(Rose {
            run: self.rising,
            from,
            to: low,
            was,
        })
    }
}

/// The sentence a rising floor says on every session and in the daemon's log. It names the two
/// numbers the floor moved between, because "grown on N readings" with no floor in it is the line
/// the 12-28 sweep got all day and could do nothing with. It says measurement and not fault - the
/// register the code is filed under, `Class::Warned`, says the same - and it ends with the one
/// move that frees the memory.
pub fn creep_detail(rose: &Rose, rss: u64, anon: u64, live: usize, grew: &str) -> String {
    let stranded = rss.saturating_sub(live as u64);
    format!(
        "the floor this daemon's resident falls back to has risen on {} window{} of {} readings \
         running: it bottomed out at {} and has not gone below {} since, and nothing the census \
         holds has grown with it. rss {} of which {} is anonymous, against a heap count of {} - so \
         {} is memory the allocator does not count live (freed arena pages and what the C \
         libraries hold). {}This is the daemon's own measurement and not a fault. The census is in \
         its log, and restarting the daemon frees it",
        rose.run,
        if rose.run == 1 { "" } else { "s" },
        FLOOR_WINDOW,
        human_bytes(rose.from),
        human_bytes(rose.to),
        human_bytes(rss),
        human_bytes(anon),
        human_bytes(live as u64),
        human_bytes(stranded),
        if grew.is_empty() {
            String::new()
        } else {
            format!("What moved over that span: {grew}. ")
        },
    )
}

/// Whether the resident growth is bigger than everything the census holds put together: the fact that
/// says the leak is in a structure no term names yet.
pub fn unaccounted(before: &BTreeMap<String, i64>, now: &BTreeMap<String, i64>) -> bool {
    /// Below this between two readings, growth is a page here and a refill there, and a watch that
    /// cried over it would be one nobody reads.
    const WORTH_SAYING: i64 = 4 << 20;
    let delta = |m: &BTreeMap<String, i64>, k: &str| m.get(k).copied().unwrap_or(0);
    let rss = delta(now, "rss") - delta(before, "rss");
    // `rss anon` and `stranded` are derived from the resident, so counting them as terms that
    // account for it would make every creep look explained and the alarm would never say.
    let held: i64 = now
        .keys()
        .filter(|k| {
            !matches!(
                k.as_str(),
                "rss" | "rss anon" | "stranded" | "threads" | "events"
            )
        })
        .map(|k| delta(now, k) - delta(before, k))
        .filter(|d| *d > 0)
        .sum();
    // A quarter of the growth is enough: the accounted terms are text and text is copied, so a term
    // that grew by X can be worth several X of resident memory without anything being lost.
    rss > WORTH_SAYING && held * 4 < rss
}

/// Every thread, grouped by its name with the per-instance part taken off -
/// `letibot-job-j12` and `letibot-job-j13` are one row - because a leak of threads is a
/// count that climbs under one name, and a list of 300 names hides it.
pub fn thread_names() -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    if let Ok(dir) = std::fs::read_dir("/proc/self/task") {
        for t in dir.flatten() {
            let name = std::fs::read_to_string(t.path().join("comm")).unwrap_or_default();
            *out.entry(thread_group(name.trim())).or_insert(0) += 1;
        }
    }
    out
}

/// `letibot-job-j12` → `letibot-job-#`; `monitor-wake-s-17914` → `monitor-wake-#`.
pub fn thread_group(name: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for part in name.split('-') {
        let digits = part.chars().filter(|c| c.is_ascii_digit()).count();
        if digits > 0 && digits * 2 >= part.len().max(1) {
            if parts.last().map(String::as_str) != Some("#") {
                parts.push("#".into());
            }
        } else {
            parts.push(part.to_string());
        }
    }
    parts.join("-")
}

/// The once-a-minute line.
pub fn summary(
    rss: u64,
    anon: u64,
    live: usize,
    peak: usize,
    large_n: u64,
    threads: usize,
    census: &[(HubCensus, usize)],
) -> String {
    let log_bytes: usize = census.iter().map(|(c, _)| c.log_bytes).sum();
    let log_events: usize = census.iter().map(|(c, _)| c.log_events).sum();
    let items: usize = census.iter().map(|(c, _)| c.view.items).sum();
    let heads: usize = census.iter().map(|(c, _)| c.heads).sum();
    let jobs: usize = census.iter().map(|(_, j)| j).sum();
    let harness: usize = census.iter().map(|(c, _)| c.footprint.total()).sum();
    format!(
        "rss {} (anon {}) · heap live {} (peak {}) · {large_n} large alloc(s) · {threads} threads · {} \
         sessions · logs {} / {log_events} events · view {items} items · {heads} heads · {jobs} \
         job rows · harness {}",
        human_bytes(rss),
        human_bytes(anon),
        human_bytes(live as u64),
        human_bytes(peak as u64),
        census.len(),
        human_bytes(log_bytes as u64),
        human_bytes(harness as u64),
    )
}

/// The bounds a hub claims, checked. Each entry is `(which bound, the sentence)`, the sentence
/// worded to follow "this session's", which the warning that carries it says. The slack
/// is the one event a log may hold over its bound between the push and the eviction, and a
/// head's queue may sit at its gap bound until the demotion that clears it.
pub fn broken_bounds(c: &HubCensus) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let log_slack = 1 << 20;
    if c.log_bytes > c.log_bound_bytes + log_slack {
        out.push((
            "log",
            format!(
                "event log holds {} against its {} bound",
                human_bytes(c.log_bytes as u64),
                human_bytes(c.log_bound_bytes as u64)
            ),
        ));
    }
    if c.head_queue_bound > 0 && c.head_queue_max > c.head_queue_bound + 1 {
        out.push((
            "head_queue",
            format!(
                "longest head queue holds {} events against its {} bound",
                c.head_queue_max, c.head_queue_bound
            ),
        ));
    }
    // What the session's HARNESS holds - the one term a growing daemon could not
    // name before this
    if c.footprint.over_ceiling() {
        let f = &c.footprint;
        out.push((
            "footprint",
            format!(
                "harness holds {} against its {} ceiling — transcript {} ({} \
                 rows), token region {} ({} tokens), trail {} ({} utterances)",
                human_bytes(f.total() as u64),
                human_bytes(f.ceiling_bytes as u64),
                human_bytes(f.items_text_bytes as u64),
                f.items,
                human_bytes(f.ledger_region_bytes as u64),
                f.ledger_tokens,
                human_bytes(f.trail_bytes as u64),
                f.trail_utterances,
            ),
        ));
    }
    // The view's lists with no bound of their own: a count this large is a list that only
    // grows. Not a bound the code claims - a tripwire for one it should.
    const UNBOUNDED_TRIP: usize = 10_000;
    for (kind, n) in [
        ("view_settled", c.view.settled),
        ("view_warnings", c.view.warnings),
        ("view_subagents", c.view.subagents),
        ("operator_calls", c.operator_calls),
    ] {
        if n > UNBOUNDED_TRIP {
            out.push((
                kind,
                format!("{kind} holds {n} entries — a list with no bound that only grew"),
            ));
        }
    }
    out
}

fn full_census(
    rss: u64,
    live: usize,
    peak: usize,
    census: &[(HubCensus, usize)],
    threads: &BTreeMap<String, usize>,
) -> String {
    let mut s = format!(
        "  rss {} · heap live {} · heap peak {} · stranded (resident the allocator does not count \
         live) {}\n",
        human_bytes(rss),
        human_bytes(live as u64),
        human_bytes(peak as u64),
        human_bytes(rss.saturating_sub(live as u64)),
    );
    let mut by_log: Vec<&(HubCensus, usize)> = census.iter().collect();
    by_log.sort_by_key(|(c, _)| std::cmp::Reverse(c.log_bytes));
    s.push_str(
        "  hubs holding most (log bytes / events · view items, settled, warnings, subagents · \
         heads, longest queue · job rows · harness: transcript, region, trail / ceiling):\n",
    );
    for (c, jobs) in by_log.iter().take(10) {
        let f = &c.footprint;
        s.push_str(&format!(
            "    {} — log {} / {} · view {} {} {} {} · heads {} q{} · jobs {} · harness {} \
             ({} + {} + {}) / {}\n",
            c.session_id,
            human_bytes(c.log_bytes as u64),
            c.log_events,
            c.view.items,
            c.view.settled,
            c.view.warnings,
            c.view.subagents,
            c.heads,
            c.head_queue_max,
            jobs,
            human_bytes(f.total() as u64),
            human_bytes(f.items_text_bytes as u64),
            human_bytes(f.ledger_region_bytes as u64),
            human_bytes(f.trail_bytes as u64),
            human_bytes(f.ceiling_bytes as u64),
        ));
    }
    // And the same list by what the HARNESS holds, because the two orders are different
    // questions: a hub with the longest log is not the session that grew.
    let mut by_footprint: Vec<&(HubCensus, usize)> = census.iter().collect();
    by_footprint.sort_by_key(|(c, _)| std::cmp::Reverse(c.footprint.total()));
    if by_footprint
        .first()
        .is_some_and(|(c, _)| c.footprint.total() > 0)
    {
        s.push_str("  sessions whose harness holds most (of its own ceiling):\n");
        for (c, _) in by_footprint.iter().take(10) {
            let f = &c.footprint;
            if f.total() == 0 {
                break;
            }
            s.push_str(&format!(
                "    {} — {} / {} · transcript {} ({} rows) · region {} ({} tokens) · trail {} \
                 ({} utterances)\n",
                c.session_id,
                human_bytes(f.total() as u64),
                human_bytes(f.ceiling_bytes as u64),
                human_bytes(f.items_text_bytes as u64),
                f.items,
                human_bytes(f.ledger_region_bytes as u64),
                f.ledger_tokens,
                human_bytes(f.trail_bytes as u64),
                f.trail_utterances,
            ));
        }
    }
    let mut ts: Vec<(&String, &usize)> = threads.iter().collect();
    ts.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
    s.push_str("  threads by name:\n");
    for (name, n) in ts.iter().take(15) {
        s.push_str(&format!("    {n:>5}  {name}\n"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A leak that runs for twenty readings is a handful of notices, not twenty: every tick would
    /// be a new note on every head (`note_key` is code, time and the detail's hash), and the older
    /// diagnostics - this one's reason among them - are what the head's list drops to hold them.
    #[test]
    fn a_creep_is_said_when_it_starts_and_again_only_when_it_doubles() {
        let mut c = Creep::default();
        let said: Vec<u32> = (1..=20)
            .filter(|n| c.says(*n, true, 100 + u64::from(*n)))
            .collect();
        assert_eq!(
            said,
            vec![3, 6, 12],
            "a notice on every reading churns every head's list"
        );

        // A reading that did not grow ends the episode, so the next one is news from its start.
        assert!(!c.says(0, true, 121));
        let again: Vec<u32> = (1..=3)
            .filter(|n| c.says(*n, true, 121 + u64::from(*n)))
            .collect();
        assert_eq!(again, vec![3], "a new episode is said at once");

        // And a creep the census accounts for is not a leak of anything unnamed: nothing is said.
        let mut quiet = Creep::default();
        assert!((1..=10).all(|n| !quiet.says(n, false, 100 + u64::from(n))));
    }

    /// The sweep's US-118: `memory_creep` on a daemon four minutes old, with nothing wrong. A
    /// young daemon's first readings all grow - it is loading - and the alarm waits for the
    /// warm-up whatever the run looks like.
    #[test]
    fn a_young_daemon_cannot_creep() {
        let mut c = Creep::default();
        for tick in 1..WARMUP_READINGS {
            let run = u32::try_from(tick).unwrap_or(u32::MAX);
            assert!(
                !c.says(run, true, tick),
                "reading {tick} of a young daemon said creep"
            );
        }
        // Past it, the same run is news.
        let run = u32::try_from(WARMUP_READINGS).unwrap_or(u32::MAX);
        assert!(c.says(run, true, WARMUP_READINGS));
    }

    #[test]
    fn thread_names_group_by_what_they_are_not_by_which_one() {
        assert_eq!(thread_group("letibot-job-j12"), "letibot-job-#");
        assert_eq!(thread_group("letibot-job-j1234"), "letibot-job-#");
        assert_eq!(thread_group("monitor-wake-s-17914"), "monitor-wake-s-#");
        assert_eq!(thread_group("memwatch"), "memwatch");
        assert_eq!(thread_group("harnessd-signal"), "harnessd-signal");
    }

    /// The asserts have to be able to fail, or they assert nothing: a log over its bound and a
    /// queue over its gap bound are each reported, and a hub inside both is not.
    #[test]
    fn a_broken_bound_is_named_and_a_kept_one_is_not() {
        let ok = HubCensus {
            session_id: "s".into(),
            log_bytes: 10 << 20,
            log_bound_bytes: 16 << 20,
            head_queue_max: 10,
            head_queue_bound: 5000,
            ..Default::default()
        };
        assert!(broken_bounds(&ok).is_empty());
        let bad = HubCensus {
            log_bytes: 40 << 20,
            head_queue_max: 9000,
            ..ok.clone()
        };
        let kinds: Vec<&str> = broken_bounds(&bad).iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds, vec!["log", "head_queue"]);
    }

    /// Seen 2027-01-02: "this session's this session's harness holds 78 MiB". The warning names the
    /// session in front of every sentence, so no sentence names it again.
    #[test]
    fn a_broken_bounds_sentence_leaves_the_session_to_the_warning_that_carries_it() {
        let all = HubCensus {
            session_id: "s".into(),
            log_bytes: 40 << 20,
            log_bound_bytes: 16 << 20,
            head_queue_max: 9000,
            head_queue_bound: 5000,
            operator_calls: 20_000,
            footprint: letibot_sessionlog::hub::Footprint {
                items_text_bytes: 5 << 20,
                ceiling_bytes: 4 << 20,
                ..Default::default()
            },
            ..Default::default()
        };
        let broken = broken_bounds(&all);
        assert_eq!(broken.len(), 4, "{broken:?}");
        for (kind, sentence) in broken {
            assert!(
                !sentence.contains("session's") && !sentence.starts_with("a "),
                "`{kind}` does not read after \"this session's\": {sentence}"
            );
        }
    }

    #[test]
    fn the_counters_move_with_what_is_allocated() {
        // The test binary does not install `Counting`, so drive the hooks directly.
        let before = LIVE.load(Ordering::Relaxed);
        grew(1000);
        assert!(LIVE.load(Ordering::Relaxed) >= before + 1000);
        assert!(PEAK.load(Ordering::Relaxed) >= before + 1000);
        LIVE.fetch_sub(1000, Ordering::Relaxed);
    }

    /// The census a person reads names the session AND the part that grew - 's whole
    /// ask. A total is not actionable
    #[test]
    fn the_census_names_the_session_and_the_part_that_grew() {
        let c = HubCensus {
            session_id: "s-the-one-that-grew".into(),
            footprint: letibot_sessionlog::hub::Footprint {
                items: 7,
                items_text_bytes: 2 << 20,
                ledger_region_bytes: 3 << 20,
                ledger_tokens: 786_432,
                trail_bytes: 1024,
                trail_utterances: 2,
                ceiling_bytes: 8 << 20,
            },
            ..Default::default()
        };
        let out = full_census(4 << 30, 1 << 30, 2 << 30, &[(c, 0)], &BTreeMap::new());
        for want in [
            "s-the-one-that-grew",
            "harness 5 MiB",
            "transcript 2 MiB",
            "region 3 MiB",
            "trail 1 KiB",
            "sessions whose harness holds most",
        ] {
            assert!(out.contains(want), "the census must say {want}:\n{out}");
        }
        // And a daemon whose hubs have no footprint prints no empty block.
        let bare = full_census(
            4 << 30,
            1 << 30,
            2 << 30,
            &[(
                HubCensus {
                    session_id: "s-plain".into(),
                    ..Default::default()
                },
                0,
            )],
            &BTreeMap::new(),
        );
        assert!(
            !bare.contains("sessions whose harness holds most"),
            "{bare}"
        );
    }

    /// The term could not name - a session's harness past the ceiling it states for
    /// itself is reported, and the sentence says which part grew. Three shapes, because the
    /// three have to be told apart
    #[test]
    fn a_harness_past_its_ceiling_is_named_and_one_inside_it_is_not() {
        let ceiling = 4 << 20;
        let inside = HubCensus {
            session_id: "s".into(),
            footprint: letibot_sessionlog::hub::Footprint {
                items: 12,
                items_text_bytes: 1 << 20,
                ledger_region_bytes: 1 << 20,
                ledger_tokens: 262_144,
                trail_bytes: 1024,
                trail_utterances: 3,
                ceiling_bytes: ceiling,
            },
            ..Default::default()
        };
        assert!(broken_bounds(&inside).is_empty());

        // A hub nobody registered a footprint on: no ceiling, so nothing to be over. The census
        // of every test hub and every head's hub takes this arm.
        let unregistered = HubCensus {
            session_id: "s".into(),
            footprint: letibot_sessionlog::hub::Footprint {
                items_text_bytes: 1 << 30,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(broken_bounds(&unregistered).is_empty());

        let over = HubCensus {
            footprint: letibot_sessionlog::hub::Footprint {
                items_text_bytes: 3 << 20,
                ledger_region_bytes: 2 << 20,
                ..inside.footprint
            },
            ..inside
        };
        let broken = broken_bounds(&over);
        let kinds: Vec<&str> = broken.iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds, vec!["footprint"]);
        let sentence = &broken[0].1;
        // `human_bytes` rounds whole MiB, so these are the words the operator would read.
        for named in ["5 MiB", "4 MiB", "transcript 3 MiB", "token region 2 MiB"] {
            assert!(
                sentence.contains(named),
                "the sentence must name {named}: {sentence}"
            );
        }
    }

    fn a_hub(session: &str, log: usize, view: usize) -> (HubCensus, usize) {
        (
            HubCensus {
                session_id: session.into(),
                log_bytes: log,
                log_events: log / 1024,
                view: letibot_sessionlog::view::ViewCensus {
                    items: view,
                    ..Default::default()
                },
                ..Default::default()
            },
            0,
        )
    }

    /// A flat daemon prints no grew line at all, and one whose log doubled names the log and the
    /// session it belongs to - a total cannot say either.
    #[test]
    fn the_grew_line_names_the_term_that_moved_and_not_the_total() {
        let still = terms(
            200 << 20,
            150 << 20,
            10 << 20,
            14,
            &[a_hub("s-1", 1 << 20, 40)],
        );
        assert_eq!(creep(&still, &still.clone()), "");

        let later = terms(
            206 << 20,
            150 << 20,
            11 << 20,
            14,
            &[a_hub("s-1", 3 << 20, 41)],
        );
        let said = creep(&still, &later);
        for want in ["rss +", "heap +", "s-1 log +2 MiB", "s-1 events +"] {
            assert!(said.contains(want), "the line must say {want}: {said}");
        }
        assert!(!said.contains("threads"), "nothing moved there: {said}");

        // A session that went away is not a negative in a list of what grew.
        let gone = terms(200 << 20, 150 << 20, 10 << 20, 14, &[]);
        let said = creep(&later, &gone);
        assert!(
            !said.contains("s-1"),
            "a closed session is not news: {said}"
        );
    }

    /// The sentence that says the growth is nowhere in the census: resident climbing with every term
    /// flat is the shape that took a daemon to 113 GB, and a term climbing with it is not.
    #[test]
    fn growth_with_nothing_accounted_for_it_is_what_the_watch_calls_creep() {
        let before = terms(
            200 << 20,
            150 << 20,
            10 << 20,
            14,
            &[a_hub("s-1", 1 << 20, 40)],
        );
        // Nothing the census holds moved, and the resident count rose by 40 MiB.
        let flat = terms(
            240 << 20,
            190 << 20,
            10 << 20,
            14,
            &[a_hub("s-1", 1 << 20, 40)],
        );
        assert!(
            unaccounted(&before, &flat),
            "20 MiB of growth and no term moved is the whole of the defect"
        );
        assert!(creep(&before, &flat).contains("rss +"));

        // The same growth with a log that grew by more than half of it is accounted for.
        let held = terms(
            240 << 20,
            190 << 20,
            10 << 20,
            14,
            &[a_hub("s-1", 12 << 20, 40)],
        );
        assert!(
            !unaccounted(&before, &held),
            "a log that grew by more than a quarter of the resident growth explains it"
        );

        // And a daemon that is not growing at all is never a creep.
        assert!(!unaccounted(&before, &before.clone()));
    }

    /// One window of readings on a base of `base` MiB: the same sawtooth every time, so the only
    /// thing that changes from window to window is where the daemon bottoms out.
    fn a_window(floor: &mut Floor, base: u64, census: &BTreeMap<String, i64>) -> Option<Rose> {
        let mut rose = None;
        for k in 0..FLOOR_WINDOW {
            let lift = [0u64, 120, 240, 120][(k % 4) as usize];
            if let Some(r) = floor.reading((base + lift) << 20, census) {
                rose = Some(r);
            }
        }
        rose
    }

    /// The defect, as the shape it mistook: a busy daemon's resident is a sawtooth, and the old
    /// rule counted consecutive readings higher than the one before, so it said a creep every
    /// three minutes over it - 18 598 rows in this box's metrics database, against 445 for the
    /// high-water mark, on daemons whose live heap was flat. A bottom that never moves is a
    /// working set and says nothing.
    #[test]
    fn a_resident_that_climbs_and_comes_back_to_the_same_floor_is_not_a_creep() {
        let mut floor = Floor::default();
        let census = terms(
            400 << 20,
            380 << 20,
            100 << 20,
            14,
            &[a_hub("s-1", 1 << 20, 40)],
        );
        for _ in 0..8 {
            for lift in [0u64, 120, 240, 300, 160, 40] {
                let rss = (400 + lift) << 20;
                assert!(
                    floor.reading(rss, &census).is_none(),
                    "a daemon that never fell below 400 MiB said a rise at {}",
                    human_bytes(rss)
                );
            }
        }
    }

    /// The shape that IS the leak: the resident still swings, and the bottom of each window sits
    /// higher than the last. The notice names both numbers, because "grown on N readings" is a
    /// thing a reader can do nothing with and "it used to fall back to 400 MiB and now will not
    /// go below 500 MiB" is a thing they can check.
    #[test]
    fn a_floor_that_rises_every_window_is_said_and_names_both_numbers() {
        let mut floor = Floor::default();
        let census = terms(
            500 << 20,
            480 << 20,
            100 << 20,
            14,
            &[a_hub("s-1", 1 << 20, 40)],
        );
        assert_eq!(
            a_window(&mut floor, 400, &census),
            None,
            "the first window has nothing to be compared with"
        );
        let mut runs = Vec::new();
        for base in [500u64, 600, 700, 800] {
            let rose = a_window(&mut floor, base, &census).expect("a rising floor is said");
            runs.push((rose.run, rose.from >> 20, rose.to >> 20));
        }
        assert_eq!(
            runs,
            vec![(1, 400, 500), (2, 500, 600), (3, 600, 700), (4, 700, 800)],
            "the run counts windows, and each pair is the bottom it left and the one it holds"
        );
    }

    /// A floor that lifts once and then holds is one step, not a leak: the run stops, and the
    /// next rise starts at one again. Without this the counter would climb forever on a daemon
    /// that grew once and has been steady since.
    #[test]
    fn a_floor_that_rises_once_and_then_holds_stops_being_said() {
        let mut floor = Floor::default();
        let census = terms(
            500 << 20,
            480 << 20,
            100 << 20,
            14,
            &[a_hub("s-1", 1 << 20, 40)],
        );
        a_window(&mut floor, 400, &census);
        assert!(
            a_window(&mut floor, 500, &census).is_some(),
            "the first rise is said"
        );
        assert!(
            a_window(&mut floor, 500, &census).is_none(),
            "the floor held at 500 MiB: there is nothing to say about a daemon that is steady"
        );
        let rose = a_window(&mut floor, 600, &census).expect("a new rise is a new episode");
        assert_eq!(rose.run, 1, "the episode counts from one, not from two");
    }

    /// The two judges together, which is what `watch` runs: three rising windows is the first
    /// notice, and the next one waits for the run to double. Three windows is thirty minutes and
    /// at least 192 MiB of floor that will not come back - the price of a notice, on a box where
    /// the old rule paid one every three minutes.
    #[test]
    fn three_rising_windows_is_the_first_notice_and_the_next_waits_for_the_run_to_double() {
        let mut floor = Floor::default();
        let mut alarm = Creep::default();
        let census = terms(
            500 << 20,
            480 << 20,
            100 << 20,
            14,
            &[a_hub("s-1", 1 << 20, 40)],
        );
        a_window(&mut floor, 400, &census);
        let mut said = Vec::new();
        for (n, base) in [500u64, 600, 700, 800, 900, 1000, 1100, 1200, 1300]
            .iter()
            .enumerate()
        {
            // The reading's number since the watchdog started: the window that just closed is
            // the (n+2)nd, ten readings each.
            let tick = (n as u64 + 2) * FLOOR_WINDOW;
            match a_window(&mut floor, *base, &census) {
                Some(rose) => {
                    if alarm.says(rose.run, true, tick) {
                        said.push(rose.run);
                    }
                }
                None => {
                    alarm.says(0, false, tick);
                }
            }
        }
        assert_eq!(
            said,
            vec![3, 6],
            "the first notice is at three windows and the next at six, not at every one"
        );
    }

    /// A floor rise the census explains is not a creep: the same judge and the same rise, with a
    /// hub whose log grew with it. `watch` filters on `unaccounted` before it asks the cadence,
    /// and the comparison is with the census at the earlier bottom, which is what `Rose` carries.
    #[test]
    fn a_floor_rise_the_census_explains_is_not_said() {
        let at = |base: u64, log: usize| {
            terms(
                base << 20,
                base << 20,
                100 << 20,
                14,
                &[a_hub("s-1", log, 40)],
            )
        };
        let mut floor = Floor::default();
        a_window(&mut floor, 400, &at(400, 1 << 20));
        let rose = a_window(&mut floor, 600, &at(600, 60 << 20)).expect("the floor rose");
        // The bottom lifted 200 MiB and the census holds 59 MiB more than it did: past the
        // quarter `unaccounted` accepts, so the daemon can say where the memory went.
        assert!(
            !unaccounted(&rose.was, &at(600, 60 << 20)),
            "a log that grew with the floor explains it"
        );
        // The same rise over a census that did not move is not explained, and is said.
        assert!(
            unaccounted(&rose.was, &at(600, 1 << 20)),
            "the same rise with nothing held back is the defect"
        );
    }

    /// The alarm names the floor it rose from, the floor it holds, and the memory the allocator
    /// does not count. It does not say the daemon failed: the register the code is filed under is
    /// `Warned`, and a line that reads `failed: memory_creep` on the edge twenty times a day is
    /// the thing this change is about.
    #[test]
    fn the_creep_names_the_floor_and_the_memory_the_allocator_does_not_count() {
        let rose = Rose {
            run: 3,
            from: 400 << 20,
            to: 620 << 20,
            was: BTreeMap::new(),
        };
        let said = creep_detail(&rose, 725 << 20, 700 << 20, 123 << 20, "stranded +590 MiB");
        for want in [
            "3 windows of 10 readings running",
            "bottomed out at 400 MiB",
            "has not gone below 620 MiB since",
            "rss 725 MiB",
            "700 MiB is anonymous",
            "heap count of 123 MiB",
            "602 MiB is memory the allocator does not count live",
            "What moved over that span: stranded +590 MiB",
            "The census is in its log",
            "restarting the daemon frees it",
        ] {
            assert!(said.contains(want), "the alarm must say {want}:\n{said}");
        }
        for not in ["failed", "failure"] {
            assert!(!said.contains(not), "the alarm must not say {not}:\n{said}");
        }
        // One window reads as one, and a span where the census named no grower says nothing
        // about what moved.
        let quiet = creep_detail(
            &Rose {
                run: 1,
                from: 300 << 20,
                to: 400 << 20,
                was: BTreeMap::new(),
            },
            400 << 20,
            380 << 20,
            100 << 20,
            "",
        );
        assert!(quiet.contains("1 window of 10 readings"), "{quiet}");
        assert!(!quiet.contains("What moved"), "nothing moved:\n{quiet}");
        assert!(quiet.contains("300 MiB is memory the allocator does not count live"));
    }

    /// The derived terms must not silence the alarm they explain: `rss anon` and `stranded` move
    /// with the resident, so counting them as terms that account for it would make every creep look
    /// explained.
    #[test]
    fn a_derived_term_does_not_account_for_the_resident_it_describes() {
        let before = terms(
            200 << 20,
            150 << 20,
            10 << 20,
            14,
            &[a_hub("s-1", 1 << 20, 40)],
        );
        let flat = terms(
            240 << 20,
            190 << 20,
            10 << 20,
            14,
            &[a_hub("s-1", 1 << 20, 40)],
        );
        assert!(
            unaccounted(&before, &flat),
            "the resident grew and only the terms derived from it moved"
        );
        assert!(
            creep(&before, &flat).contains("stranded +"),
            "the grew line names the stranded term: {}",
            creep(&before, &flat)
        );
    }

    /// The bounds the daemon asks glibc for are its own, and `0` is how an operator turns one off:
    /// both are read from the environment and neither is a hard-coded constant the operator cannot
    /// reach.
    #[test]
    fn the_malloc_bounds_are_read_from_the_environment() {
        let mut env = letibot_testenv::EnvGuard::lock();
        env.remove("LETIBOT_MALLOC_ARENA_MAX")
            .remove("LETIBOT_MALLOC_MMAP_THRESHOLD");
        let (arenas, mmap) = malloc_bounds();
        assert!(
            (1..=16).contains(&arenas),
            "the default arena cap: {arenas}"
        );
        assert_eq!(mmap, 4 << 20, "the default mmap threshold");

        env.set("LETIBOT_MALLOC_ARENA_MAX", "0")
            .set("LETIBOT_MALLOC_MMAP_THRESHOLD", "0");
        assert_eq!(malloc_bounds(), (0, 0), "zero leaves glibc's own value");

        env.set("LETIBOT_MALLOC_ARENA_MAX", "4")
            .set("LETIBOT_MALLOC_MMAP_THRESHOLD", "8M");
        assert_eq!(malloc_bounds(), (4, 8 << 20));
    }
}
