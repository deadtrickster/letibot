//! The memory `memory_creep` could not name: a daemon whose resident climbs while its live heap
//! does not. The cause on the 2026-12-28 sweep was the C allocator - each thread that contends for
//! malloc gets an arena of its own, and a heap of one that ends up holding nothing live stays
//! mapped until somebody walks it - so the shared daemon stood at 2.3 GiB against a 200 MiB live
//! heap. This file measures that gap with the daemon's own counting allocator and checks the two
//! things the fix claims: that the census term `stranded` names it, and that [`memwatch::reclaim`]
//! gives it back.
//!
//! ONE test, its phases in order, because every reading here is the whole process's: `Counting`
//! counts every allocation in the binary and `resident()` reads `/proc/self/status`, so a second
//! test running in parallel would move the very numbers being asserted.
//!
//! The shape is measured, not assumed (2026-12-29, lab2x1, glibc 2.43): freeing a contiguous run at
//! the TOP of the heap is returned by `free` itself - 256 MiB touched, the top half freed, resident
//! straight back to 130 MiB. What strands is a run in the MIDDLE, with a live chunk above it: the
//! same numbers, middle freed, held 257 MiB, and `malloc_trim(0)` took it to 66 MiB. Both phases
//! therefore free the middle.

use letibot_harnessd::memwatch::{self, Counting};

/// The daemon's own counting allocator, so `memwatch::heap()` is this process's live heap exactly.
#[global_allocator]
static ALLOC: Counting = Counting;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod arenas {
    use super::*;
    use std::hint::black_box;

    use letibot_sessionlog::hub::HubCensus;
    use letibot_tools::exec::human_bytes;

    /// Bytes per block. Below glibc's 128 KiB default `M_MMAP_THRESHOLD`, so a block is served from a
    /// heap rather than its own mapping - the difference between a free that returns pages and one that
    /// does not.
    const BLOCK: usize = 64 * 1024;

    /// glibc's heap: the arena grows in these, and one that ends up empty is what the trim releases.
    const HEAP: usize = 64 << 20;

    /// Blocks in the single-arena phase: four heaps' worth.
    const BLOCKS: usize = 4 * HEAP / BLOCK;

    /// The lowest block stays live: the arena's first heap cannot be released under it.
    const PIN: usize = 1;

    /// The highest quarter stays live too, so the arena's top chunk is live and `free` cannot shrink
    /// the arena from the top. Everything between this and `PIN` - 191 MiB - is the stranded part.
    const TOP: usize = BLOCKS / 4;

    /// Threads in the per-thread-arena phase, and the blocks each holds (32 MiB).
    const THREADS: usize = 8;
    const PER_THREAD: usize = 512;

    /// The floor this file asks a reclaim to clear before it bothers.
    const FLOOR: u64 = 16 << 20;

    /// At least this much has to be stranded for the measurement to mean anything, and at least this
    /// much has to come back for the reclaim to be worth having. Both are well under what the shape
    /// actually holds (191 MiB stranded, 191 MiB returned), so the test says what it claims without
    /// depending on the last byte of a heap layout.
    const WORTH_SAYING: u64 = 64 << 20;

    /// Write to every page, so the kernel commits it: an untouched `vec![0; n]` costs no resident
    /// memory and would measure nothing.
    fn touch(block: &mut [u8]) {
        for page in block.chunks_mut(4096) {
            page[0] = 0xA5;
        }
    }

    /// `n` blocks of `BLOCK`, every page written.
    fn working_set(n: usize) -> Vec<Option<Vec<u8>>> {
        let mut blocks: Vec<Option<Vec<u8>>> = Vec::with_capacity(n);
        for _ in 0..n {
            let mut b = vec![0u8; BLOCK];
            touch(&mut b);
            blocks.push(Some(b));
        }
        blocks
    }

    /// Keep the `low` lowest-addressed blocks and the `high` highest-addressed ones, and give back the
    /// blocks that are freed: a contiguous hole with a live chunk on each side, which is the shape
    /// `free` cannot return and a walk of the heaps can.
    ///
    /// The order vector is sized before it is filled and dropped before anything is measured, so the
    /// only chunks this file leaves above the hole are the ones the caller keeps.
    fn free_the_middle(blocks: &mut [Option<Vec<u8>>], low: usize, high: usize) -> Vec<Vec<u8>> {
        let mut order: Vec<(usize, usize)> = Vec::with_capacity(blocks.len());
        order.extend(
            blocks
                .iter()
                .enumerate()
                .map(|(i, b)| (b.as_ref().unwrap().as_ptr() as usize, i)),
        );
        order.sort_unstable();
        let n = order.len();
        let mut keep: Vec<Vec<u8>> = Vec::with_capacity(low + high);
        for &(_, i) in order[..low].iter().chain(order[n - high..].iter()) {
            keep.push(blocks[i].take().unwrap());
        }
        drop(order);
        keep
    }

    /// Every page of every kept block, summed - so the blocks are read as well as written and nothing
    /// may decide they were never needed.
    fn checksum(keep: &[Vec<u8>]) -> usize {
        keep.iter()
            .map(|b| b.chunks(4096).map(|p| p[0] as usize).sum::<usize>())
            .sum()
    }

    /// The resident, the gap between it and the live heap, and the live heap.
    fn stranded() -> (u64, u64, u64) {
        let rss = memwatch::resident().rss;
        let (live, _, _) = memwatch::heap();
        (rss, rss.saturating_sub(live as u64), live as u64)
    }

    /// The resident climbs, the live heap does not, and the phases say what that is - and that the
    /// daemon can now give it back.
    #[test]
    fn the_stranded_resident_is_named_and_a_trim_gives_it_back() {
        let (rss0, gap0, live0) = stranded();
        free_at_the_middle_of_the_heap(gap0, live0);
        many_threads_many_arenas(live0);
        // Nothing of the measurement is left held when the test is done, so a later reading in this
        // binary is not stacked on this one's.
        memwatch::reclaim(memwatch::resident().rss, live0 as usize, FLOOR);
        let (rss_end, gap_end, _) = stranded();
        assert!(
            gap_end <= gap0 + FLOOR,
            "the process still holds {} more resident than its live heap at the end of the run, where \
         it started at {gap0} (rss {rss_end}, which started at {rss0})",
            human_bytes(gap_end),
        );
    }

    /// A working set with the middle of it released: the live heap back to a quarter of what it was,
    /// the resident still holding everything touched - and then given back.
    fn free_at_the_middle_of_the_heap(gap0: u64, live0: u64) {
        let mut blocks = working_set(BLOCKS);
        let keep = free_the_middle(&mut blocks, PIN, TOP);
        drop(blocks);

        let keep_bytes = (PIN + TOP) as u64 * BLOCK as u64;
        let (rss1, gap1, live1) = stranded();
        // The live heap is the kept blocks - plus this file's own reading, which is KiB, not MiB.
        assert!(
            live1 >= live0 + keep_bytes && live1 <= live0 + keep_bytes + FLOOR,
            "the live heap went from {live0} to {live1} across a keep of {}, so the count is not the \
         kept blocks",
            human_bytes(keep_bytes),
        );
        // The resident did not follow the free: 191 MiB of it is held with nothing live in it, and
        // `heap()` cannot see a byte of that.
        assert!(
            gap1 >= gap0 + WORTH_SAYING,
            "the free left only {} of resident above the live heap (rss {rss1}, live {live1}, gap \
         before {gap0}) - the shape this test exists for did not happen",
            human_bytes(gap1),
        );

        // The census term: `stranded` is exactly that gap - the number the creep alarm lacked.
        let empty: &[(HubCensus, usize)] = &[];
        let t = memwatch::terms(rss1, rss1, live1 as usize, THREADS, empty);
        assert_eq!(
            t.get("stranded").copied(),
            Some(rss1 as i64 - live1 as i64),
            "`stranded` must be the resident the heap count does not call live"
        );

        // The fix.
        let (was, now) = memwatch::reclaim(rss1, live1 as usize, FLOOR)
            .expect("a gap over the floor must release something");
        assert_eq!(was, rss1, "`reclaim` reports the resident it was given");
        let freed = was.saturating_sub(now);
        assert!(
            freed >= WORTH_SAYING,
            "the trim gave back {} of a {} gap; the resident still sits above the heap",
            human_bytes(freed),
            human_bytes(gap1),
        );
        let (_, gap2, _) = stranded();
        assert!(
            gap2 <= gap0 + FLOOR,
            "the gap went from {} to {}, where the process started at {} - the reclaim did not follow \
         the free down",
            human_bytes(gap1),
            human_bytes(gap2),
            human_bytes(gap0),
        );

        // The alarm's own words: it says how much is not counted live, instead of "nothing the census
        // holds" and no number for the reader to act on.
        let detail = memwatch::creep_detail(
            &memwatch::Rose {
                run: 3,
                from: live1,
                to: rss1,
                was: Default::default(),
            },
            rss1,
            rss1,
            live1 as usize,
            "",
        );
        assert!(
            detail.contains("the allocator does not count live")
                && detail.contains(&human_bytes(rss1.saturating_sub(live1))),
            "the creep alarm must name the stranded memory: {detail}"
        );

        assert_eq!(
            checksum(&keep),
            (PIN + TOP) * (BLOCK / 4096) * 0xA5,
            "the kept blocks are still held and still theirs"
        );
        black_box(&keep);
    }

    /// Many threads, many arenas: the shape the sweep found on the shared daemon - dozens of
    /// 64 MiB-aligned anonymous slots, and a resident far above the live heap. `heap()` cannot see any
    /// of it, which is why the alarm needs a term of its own rather than a heap count.
    fn many_threads_many_arenas(live0: u64) {
        // Start from a clean base: the previous phase left free pages behind, and this phase's claim is
        // about what ITS threads strand.
        memwatch::reclaim(memwatch::resident().rss, live0 as usize, FLOOR);
        let (_, gap_base, _) = stranded();
        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            handles.push(std::thread::spawn(|| {
                let mut blocks = working_set(PER_THREAD);
                // The free happens while the siblings still hold theirs: concurrent allocation is
                // what makes glibc hand each thread an arena of its own.
                let keep = free_the_middle(&mut blocks, PIN, PER_THREAD / 4);
                drop(blocks);
                (checksum(&keep), keep)
            }));
        }
        // The threads' kept blocks stay held through the reading: they are what pins the hole in each
        // arena, and a thread that gave them back on the way out would let its own free return pages.
        let mut kept: Vec<(usize, Vec<Vec<u8>>)> = Vec::with_capacity(THREADS);
        for h in handles {
            kept.push(
                h.join()
                    .expect("a thread of the multi-arena phase panicked"),
            );
        }

        let (rss, gap, live) = stranded();
        assert!(
            gap >= gap_base + WORTH_SAYING,
            "{THREADS} threads each holding {} and releasing the middle of it left only {} above the \
         live heap, over a base gap of {} (rss {rss}, live {live})",
            human_bytes(PER_THREAD as u64 * BLOCK as u64 / 2),
            human_bytes(gap),
            human_bytes(gap_base),
        );
        let sum: usize = kept.iter().map(|(c, _)| *c).sum();
        assert_eq!(
            sum,
            THREADS * (PIN + PER_THREAD / 4) * (BLOCK / 4096) * 0xA5,
            "every thread still holds what it kept"
        );
        drop(kept);
    }
}

/// Where glibc has no arenas, the trim has nothing to do and says so rather than pretending.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
#[test]
fn reclaim_is_a_no_op_without_glibc_arenas() {
    let (live, _, _) = memwatch::heap();
    assert!(
        memwatch::reclaim(1 << 30, live, 1).is_none(),
        "no glibc, no trim"
    );
}
