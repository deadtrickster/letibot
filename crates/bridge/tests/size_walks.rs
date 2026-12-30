//! `leticode_status` answers from the background size cache instead of walking an owner's
//! worktree on the request thread. One test per binary, so the fixture's env is its own.

#[path = "support/world.rs"]
mod world;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use letibot_bridge::tools::{self, Bridge};
use letibot_tools::lifecycle::{self, Places};
use serde_json::{Value, json};
use world::World;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-size-walks-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).expect("scratch root");
        Scratch(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn status(bridge: &Bridge, session: &str) -> (Value, Duration) {
    let began = Instant::now();
    let answer = tools::call(bridge, "leticode_status", &json!({ "session": session }))
        .expect("leticode_status answers");
    (answer, began.elapsed())
}

#[test]
fn leticode_status_does_not_walk_and_shows_the_cached_size_after_refresh() {
    let scratch = Scratch::new();
    let gc = scratch.0.join("gc");
    let cache = scratch.0.join("cache");
    let home = scratch.0.join("home");
    let run = scratch.0.join("run");
    for d in [&gc, &cache, &home, &run] {
        std::fs::create_dir_all(d).expect("scratch dir");
    }
    // SAFETY: one test in this binary, set before the world or the bridge reads them.
    unsafe {
        std::env::set_var("LETIBOT_GC_ROOT", &gc);
        std::env::set_var("XDG_CACHE_HOME", &cache);
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_RUNTIME_DIR", &run);
        std::env::set_var("DOCKER_HOST", "unix:///nonexistent-docker-for-size-walks");
    }
    let world = World::start_a_seats_child("size-walks", "lab2x1/cc-size-walks", &[]);
    let places = Places::here();
    assert_eq!(places.gc_root, gc, "the test uses its own gc root");
    let owner_root = places.owner_root(&world.session);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !owner_root.join(lifecycle::OWNER_JSON).is_file() {
        assert!(
            Instant::now() < deadline,
            "the daemon never registered {}",
            owner_root.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // A package worktree holding many files, in the scratch tree and no real target.
    let wt = owner_root.join("wt").join("pkg");
    std::fs::create_dir_all(wt.join(".git")).expect("worktree git dir");
    let mut expected_bytes = 0u64;
    for d in 0..40 {
        let sub = wt.join("src").join(format!("d{d:02}"));
        std::fs::create_dir_all(&sub).expect("source dir");
        for f in 0..100 {
            std::fs::write(sub.join(format!("f{f:03}.txt")), [b'x'; 1024]).expect("a file");
            expected_bytes += 1024;
        }
    }
    let expected = lifecycle::human_bytes(expected_bytes);
    assert_eq!(expected, "4 MiB", "the fixture's size is a round number");

    // The walk's own bound is not what this test is about. On a loaded box a 4000-file tree did
    // not finish inside the worker's 2 s, and `holds:` answered the truncated number as if it were
    // the size (gap 12-30). Give the worker bounds this fixture always fits.
    lifecycle::sizes::set_bounds_for_test(lifecycle::sizes::Bounds {
        deadline_ms: 60_000,
        max_entries: 1_000_000,
        ..Default::default()
    });

    let bridge = Bridge::new().with_names(world.store(), world.worktree());
    bridge
        .attach(&world.worktree(), &world.session, true)
        .expect("the package session is watched");
    let bound = Duration::from_millis(1000);

    let (first, first_elapsed) = status(&bridge, &world.session);
    assert!(
        first_elapsed < bound,
        "first leticode_status took {first_elapsed:?}: {first}"
    );

    // The size appears once the background worker has measured the tree.
    let deadline = Instant::now() + Duration::from_secs(10);
    let holds = loop {
        let (answer, elapsed) = status(&bridge, &world.session);
        assert!(
            elapsed < bound,
            "leticode_status took {elapsed:?}: {answer}"
        );
        let holds = answer["holds"].as_str().unwrap_or_default().to_string();
        if holds.contains(&expected) {
            break holds;
        }
        assert!(
            Instant::now() < deadline,
            "the worktree's size never appeared in the holds line: {holds}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(holds.contains("wt pkg"), "{holds}");
    assert!(
        holds.contains("ago"),
        "a cached size states its age: {holds}"
    );

    // A status call after the cache is warm reads it and walks nothing.
    let walks = lifecycle::size_walks();
    let (again, elapsed) = status(&bridge, &world.session);
    assert!(
        elapsed < bound,
        "warm leticode_status took {elapsed:?}: {again}"
    );
    assert_eq!(
        lifecycle::size_walks(),
        walks,
        "leticode_status walked a tree instead of reading the cache"
    );
    let again_holds = again["holds"].as_str().unwrap_or_default();
    assert!(again_holds.contains(&expected), "{again_holds}");
    assert!(again_holds.contains("ago"), "{again_holds}");
    assert!(
        !again_holds.contains(">="),
        "a truncated walk's lower bound was drawn as the size: {again_holds}"
    );
    println!(
        "leticode_status: first {first_elapsed:?}, warm {elapsed:?}, walks {walks}->{}; {again_holds}",
        lifecycle::size_walks()
    );
}
