//! What the first draw of the session list costs on a cold head, and the warm-up that takes the
//! compile off it - measured and pinned on the head's own doors. A COLD number is honest only in a
//! process that compiled nothing before: run one `--exact` in a fresh process (nextest gives every
//! test its own). Where the compile is not the apparatus, the test says so.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::app::sessions_pane::{FIRST, HOOK, Host, RanoLoader, compile_the_rest};
use letibot_plugin::pane::{Feed, Input};
use letibot_plugin::sessions as sdk;
use letibot_plugins::{Capability, Loader, Module, Stack};

/// How many warm asks a cold one is worth at least: the compile against the call. A ratio and not
/// a number of milliseconds: the compile's cost is the build profile's and the box's load's, and no
/// bound in milliseconds holds across both.
const COLD_IS_TIMES_THE_WARM: u32 = 10;

/// The apparatus a cold measurement needs: a process where no test compiled a built-in before this
/// one. `None` once it has said so.
fn a_fresh_process() -> Option<()> {
    letibot_tokencore::apparatus::present(
        "a fresh process, in which no test before this one compiled a built-in (run it `--exact`; \
         nextest gives every test a process of its own)",
        RanoLoader::compiles() == 0,
    )
}

fn the_builtin(name: &str) -> &'static letibot_builtins::Builtin {
    letibot_builtins::table()
        .iter()
        .find(|b| b.name == name)
        .unwrap_or_else(|| panic!("`{name}` is built in"))
}

/// A folder of the test's own, so the stack reads nothing of the operator's: absent scopes are
/// empty ones, and the binary's layers are all it holds.
fn a_folder(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "letibot-host-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("a folder");
    dir
}

/// The session list's input: `rows` sessions of the shape the head feeds the layer.
fn the_feed(rows: usize) -> Input {
    let sessions: Vec<serde_json::Value> = (0..rows)
        .map(|i| {
            serde_json::json!({
                "id": format!("s-{i:04}-aaaaaaaa"), "title": format!("session number {i}"),
                "slug": "x", "parent": null, "origin": "user", "live": i % 3 == 0,
                "running": i % 7 == 0, "heads": i % 2, "items": 10, "stored": 10,
                "model": "glm", "workspace": format!("/p/repo/worktrees/w{}", i % 40),
                "waits_on": 0, "nags_paused": false, "moved_ms": 1_000 + i,
                "project": "/p/repo", "project_name": "repo", "bucket": "recent",
                "system": null,
            })
        })
        .collect();
    let mut feeds = BTreeMap::new();
    feeds.insert(
        Feed::Sessions.name().to_string(),
        serde_json::json!({
            "sessions": sessions, "fleet": [], "more": 0, "here": "s-0001-aaaaaaaa",
            "home": "/h", "filtered": false,
            "words": crate::i18n::prefixed("sessions."),
        }),
    );
    Input {
        v: letibot_plugin::pane::V,
        feeds,
        size: letibot_plugin::pane::Size { w: 100, h: 40 },
        ..Input::default()
    }
}

/// A compile the test holds: the build thread waits in the loader until [`Gate::open`].
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn wait(&self) {
        let (held, told) = &*self.0;
        let mut open = held.lock().unwrap_or_else(|e| e.into_inner());
        while !*open {
            open = told.wait(open).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn open(&self) {
        let (held, told) = &*self.0;
        *held.lock().unwrap_or_else(|e| e.into_inner()) = true;
        told.notify_all();
    }
}

/// The real engine behind every layer, with a compile the test holds and a layer the test breaks:
/// a build that stays in its second stage for as long as the test needs one to. Nothing here
/// depends on how long a real compile takes.
struct Held {
    held: BTreeMap<&'static str, Gate>,
    refuse: Option<&'static str>,
    die: Option<&'static str>,
}

impl Held {
    fn holding(held: BTreeMap<&'static str, Gate>) -> Arc<dyn Loader> {
        Arc::new(Held {
            held,
            refuse: None,
            die: None,
        })
    }
}

impl Loader for Held {
    fn load(&self, wasm: &std::path::Path, caps: &[Capability]) -> Result<Box<dyn Module>, String> {
        RanoLoader.load(wasm, caps)
    }

    fn load_bytes(
        &self,
        name: &str,
        bytes: &[u8],
        caps: &[Capability],
    ) -> Result<Box<dyn Module>, String> {
        RanoLoader.load_bytes(name, bytes, caps)
    }

    fn load_builtin(
        &self,
        name: &str,
        bytes: &[u8],
        caps: &[Capability],
    ) -> Result<Arc<dyn Module>, String> {
        if self.die == Some(name) {
            panic!("the test's engine died compiling `{name}`");
        }
        if self.refuse == Some(name) {
            return Err("no engine here (the test's refusal)".to_string());
        }
        if let Some(gate) = self.held.get(name) {
            gate.wait();
        }
        RanoLoader.load_builtin(name, bytes, caps)
    }
}

/// Every built-in that is not one of [`FIRST`], by name.
fn the_rest() -> Vec<&'static str> {
    letibot_builtins::table()
        .iter()
        .map(|b| b.name)
        .filter(|name| !FIRST.contains(name))
        .collect()
}

/// A head that builds on its own thread (not where it stands), seated in a folder of the test's
/// own, with nobody having asked for anything yet.
fn a_head_in_a_folder_of_its_own() -> (App, PathBuf) {
    let mut a = super::host_build::a_head_with_a_session();
    let workspace = a_folder("head");
    a.sessions[0].wiring.workspace = workspace.display().to_string();
    (a, workspace)
}

/// Tick the head until `landed`, without a pane or a verb asking for anything.
fn tick_until(a: &mut App, mut landed: impl FnMut(&App) -> bool, what: &str) {
    let mut now = 1_000;
    let deadline = Instant::now() + Duration::from_secs(300);
    while !landed(a) {
        assert!(
            Instant::now() < deadline,
            "{what} never landed on the head's ticks"
        );
        std::thread::sleep(Duration::from_millis(5));
        now += 120;
        a.clock(now);
    }
}

/// The clock in a loading line: the milliseconds before ` ms)`.
fn the_clock(line: &str) -> u128 {
    let at = line.find("loading (").expect("a loading line");
    let digits: String = line[at + "loading (".len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().expect("a number of milliseconds")
}

/// The layers the warm-up compiles first are in the table, or it would warm nothing and say so
/// nowhere: the pane would wait on the whole build again.
#[test]
fn the_pane_layers_the_warm_up_compiles_first_are_built_in() {
    for name in FIRST {
        let builtin = letibot_builtins::table().iter().find(|b| b.name == name);
        assert!(builtin.is_some(), "`{name}` is not in the built-in table");
    }
    assert!(
        FIRST.len() < letibot_builtins::table().len(),
        "and they are the first of the table, not all of it"
    );
}

/// A head with a loop warms its layers from its first tick, before any pane asks: the build is in
/// flight with no pane drawn and no verb typed, the ticks that follow seat both stages, and a head
/// that does not loop asks for nothing until something does.
#[test]
fn a_head_that_loops_warms_its_layers_from_its_first_tick_before_any_pane_asks() {
    let (mut a, workspace) = a_head_in_a_folder_of_its_own();
    assert!(
        !a.preload_layers.get(),
        "a test's head has no loop to warm in"
    );
    a.clock(1_000);
    assert!(
        a.host_build.borrow().is_none() && a.sessions_host.borrow().is_none(),
        "nobody asked, so nothing was built"
    );

    a.preload_layers.set(true);
    a.clock(1_120);
    assert!(
        a.host_build.borrow().is_some(),
        "the tick asked for this folder's stack"
    );
    assert_eq!(
        a.host_build.borrow().as_ref().map(|b| b.workspace.clone()),
        Some(workspace.clone()),
        "for the folder the head is in"
    );
    assert!(
        a.sessions_host.borrow().is_none(),
        "and the tick did not wait for it"
    );

    tick_until(&mut a, |a| a.sessions_host.borrow().is_some(), "stage one");
    {
        let seat = a.sessions_host.borrow();
        let host = seat.as_ref().expect("the host is seated");
        // How many of the rest have landed by now is the thread's business - in a test binary the
        // other tests have usually compiled every module, and the second stage is then over in
        // milliseconds. What holds at the first moment a host is seated is the panes' layers.
        let stacked = host.stacked();
        assert!(
            FIRST.len() <= stacked.len() && stacked.len() <= letibot_builtins::table().len(),
            "the panes' layers and no more than the table: {stacked:?}"
        );
        assert!(
            host.reader(HOOK, Feed::Sessions).is_some(),
            "the session list's layer is there the moment the host is"
        );
        assert_eq!(
            host.take_problem(),
            None,
            "and nothing was owed a sentence so far"
        );
    }
    tick_until(
        &mut a,
        |a| {
            a.sessions_host
                .borrow()
                .as_ref()
                .is_some_and(|h| h.stacked().len() == letibot_builtins::table().len())
        },
        "the rest of the table",
    );
    assert_eq!(
        a.sessions_host.borrow().as_ref().map(|h| h.stacked().len()),
        Some(letibot_builtins::table().len()),
        "the whole table, seated by ticks alone"
    );
    let _ = std::fs::remove_dir_all(&workspace);
}

/// The panes' layers are stacked first and the rest lands after: a build held in its second stage
/// hands over a host the session list already draws from, and the other eleven land at the next
/// ask - the whole table then, and nothing owed a sentence.
#[test]
fn the_pane_layers_are_stacked_first_and_the_rest_of_the_table_lands_after() {
    let (a, workspace) = a_head_in_a_folder_of_its_own();
    let gate = Gate::default();
    let held = the_rest()
        .into_iter()
        .map(|name| (name, gate.clone()))
        .collect();
    a.start_host_build_with(&workspace, Held::holding(held));

    assert!(
        a.wait_for_host_build(Duration::from_secs(300)),
        "stage one landed with the rest still held"
    );
    {
        let seat = a.sessions_host.borrow();
        let host = seat.as_ref().expect("the host is seated");
        let stacked = host.stacked();
        assert_eq!(
            stacked.len(),
            FIRST.len(),
            "only the panes' layers: {stacked:?}"
        );
        for name in FIRST {
            let id = format!("b-{name}");
            assert!(
                stacked.contains(&id),
                "{id} is not on the stack: {stacked:?}"
            );
        }
        assert_eq!(host.take_problem(), None, "nothing was owed a sentence yet");
    }
    // The pane is the layer's drawing already, with eleven layers still compiling.
    let lines = a.picker_lines(100).join("\n");
    assert!(
        lines.contains("the head's own conversation"),
        "the list is drawn while the rest compiles:\n{lines}"
    );
    assert!(
        !lines.contains(sdk::LOADING),
        "nothing is loading:\n{lines}"
    );

    gate.open();
    {
        let mut seat = a.sessions_host.borrow_mut();
        let host = seat.as_mut().expect("the host is seated");
        assert!(
            host.wait_for_the_rest(Duration::from_secs(300)),
            "the rest of the table landed"
        );
        let stacked = host.stacked();
        assert_eq!(
            stacked.len(),
            letibot_builtins::table().len(),
            "the whole table: {stacked:?}"
        );
        assert!(stacked.iter().any(|id| id == "b-todo"), "{stacked:?}");
        assert_eq!(host.take_problem(), None, "and nothing failed");
    }
    let lines = a.picker_lines(100).join("\n");
    assert!(
        lines.contains("the head's own conversation"),
        "the list still draws with the table whole:\n{lines}"
    );
    let _ = std::fs::remove_dir_all(&workspace);
}

/// A draw that arrives before the pane's layer is ready draws ONE line saying how long it has been
/// loading, with a clock that moves while the pane is open, and a later draw draws the list. The
/// compile is held by the test, so this is the order of frames and not a time.
#[test]
fn a_draw_before_the_layer_is_ready_says_how_long_and_a_later_draw_draws_the_list() {
    let (mut a, workspace) = a_head_in_a_folder_of_its_own();
    let gate = Gate::default();
    let held = [("sessions", gate.clone())].into_iter().collect();
    a.start_host_build_with(&workspace, Held::holding(held));
    assert!(!a.animating(), "nothing moves on an idle head");

    let first = a.picker_lines(100).join("\n");
    assert!(
        first.contains(sdk::LOADING),
        "the first frame says the layer is still loading:\n{first}"
    );
    assert!(first.contains(" ms)"), "and how long:\n{first}");
    assert!(
        !first.contains("the head's own conversation"),
        "and names no session: there is one drawing and it is not ready yet:\n{first}"
    );
    assert!(
        a.sessions_host.borrow().is_none(),
        "the frame did not wait for the layer"
    );
    assert!(
        !a.animating(),
        "and with no pane open, the head is still idle"
    );

    // The pane open, the clock in that line keeps the frame moving - this is the redraw.
    a.push_surface(Surface::Picker);
    assert!(
        a.animating(),
        "a pane waiting on its layer keeps the frame moving"
    );
    let early = the_clock(&a.picker_lines(100).join("\n"));
    std::thread::sleep(Duration::from_millis(40));
    assert!(
        the_clock(&a.picker_lines(100).join("\n")) > early,
        "the clock in the loading line moves"
    );

    // The layer lands: the next frame is the list's, and nothing is loading any more.
    gate.open();
    assert!(
        a.wait_for_host_build(Duration::from_secs(300)),
        "the build landed"
    );
    let second = a.picker_lines(100).join("\n");
    assert!(
        second.contains("the head's own conversation"),
        "the later draw is the list:\n{second}"
    );
    assert!(
        !second.contains(sdk::LOADING),
        "nothing is loading:\n{second}"
    );
    assert!(!a.animating(), "the pane has its list: nothing is loading");
    let _ = std::fs::remove_dir_all(&workspace);
}

/// A layer of the rest that would not load is said once, in the sentence that names it - and the
/// lazy path is what it was: the host stays, the other layers answer, nothing is rebuilt.
#[test]
fn a_layer_that_would_not_load_in_the_rest_is_said_once() {
    let (mut a, workspace) = a_head_in_a_folder_of_its_own();
    a.start_host_build_with(
        &workspace,
        Arc::new(Held {
            held: BTreeMap::new(),
            refuse: Some("cards"),
            die: None,
        }),
    );
    assert!(
        a.wait_for_host_build(Duration::from_secs(300)),
        "stage one landed"
    );
    let seated = {
        let mut seat = a.sessions_host.borrow_mut();
        let host = seat.as_mut().expect("seated");
        assert!(
            host.wait_for_the_rest(Duration::from_secs(300)),
            "the rest landed"
        );
        host.stacked().len()
    };
    assert_eq!(
        seated,
        letibot_builtins::table().len() - 1,
        "every layer but the one that would not load"
    );
    let said = a
        .take_sessions_failure()
        .expect("the layer that would not load is news");
    assert!(said.contains("built-in plugin layer"), "{said}");
    assert!(said.contains("cards"), "and it is named: {said}");
    assert_eq!(
        a.take_sessions_failure(),
        None,
        "and said once: the next frame has nothing more"
    );
    assert!(
        a.host_build.borrow().is_none() && a.sessions_host.borrow().is_some(),
        "nothing was rebuilt: the host it has is the one it keeps"
    );
    let _ = std::fs::remove_dir_all(&workspace);
}

/// A build thread that dies in its second stage is said once too, and the head keeps what landed.
#[test]
fn a_build_thread_that_dies_in_its_second_stage_is_said_once() {
    let (mut a, workspace) = a_head_in_a_folder_of_its_own();
    a.start_host_build_with(
        &workspace,
        Arc::new(Held {
            held: BTreeMap::new(),
            refuse: None,
            die: Some("cards"),
        }),
    );
    assert!(
        a.wait_for_host_build(Duration::from_secs(300)),
        "stage one landed"
    );
    {
        let mut seat = a.sessions_host.borrow_mut();
        let host = seat.as_mut().expect("seated");
        assert!(
            !host.wait_for_the_rest(Duration::from_secs(60)),
            "nothing came of the rest"
        );
        assert_eq!(
            host.stacked().len(),
            FIRST.len(),
            "and stage one is all there is"
        );
    }
    let _ = a.plugin_host();
    let said = a
        .take_sessions_failure()
        .expect("a thread that died is news");
    assert!(said.contains("did not all finish loading"), "{said}");
    assert_eq!(a.take_sessions_failure(), None, "and said once");
    assert!(
        a.sessions_list(100, 40).is_some(),
        "the session list still draws: its layer landed in stage one"
    );
    let _ = std::fs::remove_dir_all(&workspace);
}

/// The first ask of `pane_sessions` on a head NOBODY warmed is the layer's compile and then the
/// call; on a head whose warm-up completed it is the call alone. Both printed, the bounds wide.
#[test]
fn the_first_ask_is_a_compile_cold_and_milliseconds_warm() {
    let Some(_) = a_fresh_process() else {
        return;
    };
    let folder = a_folder("ask");
    let input = the_feed(250);

    // Cold: the stack is discovered and the layer compiled where the ask finds nothing stacked -
    // the door `Host::build` goes through (`Stack::register_builtin_bytes`), then the first ask.
    let started = Instant::now();
    let mut stack = Stack::discover(None, Some(&folder), None, Arc::new(RanoLoader));
    let sessions = the_builtin("sessions");
    stack
        .register_builtin_bytes(sessions.name, sessions.manifest, sessions.wasm)
        .expect("the built-in loads");
    let host = Host::with_stack(stack, folder.clone());
    let compiled = started.elapsed();
    let asked = Instant::now();
    let answered = host.ask(HOOK, "the session list", &input);
    let first = asked.elapsed();
    assert!(answered.view.is_some(), "the layer answered");
    assert_eq!(host.take_problem(), None, "and nothing failed");
    let cold = compiled + first;
    eprintln!(
        "cold first ask, 250 rows: `sessions` compiled in {} ms, the ask after it {} ms - {} ms to \
         the list",
        compiled.as_millis(),
        first.as_millis(),
        cold.as_millis()
    );

    // Warm: the same bytes are this process's module now, which is what a completed warm-up
    // leaves a head - so the ask is the guest's one call and the head's reading of it.
    let mut stack = Stack::discover(None, Some(&folder), None, Arc::new(RanoLoader));
    stack
        .register_builtin_bytes(sessions.name, sessions.manifest, sessions.wasm)
        .expect("the built-in loads");
    let host = Host::with_stack(stack, folder.clone());
    let asked = Instant::now();
    let answered = host.ask(HOOK, "the session list", &input);
    let warm = asked.elapsed();
    assert!(answered.view.is_some(), "the layer answered warm");
    eprintln!(
        "warm first ask, 250 rows: {} ms (fuel {})",
        warm.as_millis(),
        answered.fuel.unwrap_or(0)
    );
    assert!(
        warm * COLD_IS_TIMES_THE_WARM <= cold,
        "a warm first ask is the call and not the compile: {} ms warm against {} ms cold, and the \
         compile is worth at least {COLD_IS_TIMES_THE_WARM} calls",
        warm.as_millis(),
        cold.as_millis()
    );
    let _ = std::fs::remove_dir_all(&folder);
}

/// The two stages of a cold head, in one print: what the first `ctrl-s` waits for on a head that
/// did not warm, and what the rest of the table costs after it. What is asserted is the host's own
/// - which layers are on its stack - never the loader's compile count, which is the process's.
#[test]
fn the_two_stages_of_a_cold_head_and_what_the_first_pane_waits_for() {
    let Some(_) = a_fresh_process() else {
        return;
    };
    let folder = a_folder("stages");
    let loader: Arc<dyn Loader> = Arc::new(RanoLoader);

    let started = Instant::now();
    let (mut host, rest) = Host::open("s-none", &folder, loader.clone());
    let panes = started.elapsed();
    let stacked = host.stacked();
    assert_eq!(
        stacked.len(),
        FIRST.len(),
        "stage one is the panes' layers: {stacked:?}"
    );
    let asked = Instant::now();
    let answered = host.ask(HOOK, "the session list", &the_feed(250));
    let first = asked.elapsed();
    assert!(
        answered.view.is_some(),
        "the list draws with stage one alone"
    );
    // (The loader's compile COUNT is the process's, and other tests compile into it meanwhile;
    // what is this host's own is the stack above.)

    let started = Instant::now();
    host.finish(compile_the_rest(&rest, &loader));
    let others = started.elapsed();
    assert_eq!(
        host.stacked().len(),
        letibot_builtins::table().len(),
        "the whole table after stage two"
    );
    assert_eq!(host.take_problem(), None, "and nothing failed");
    eprintln!(
        "cold head: the panes' layers {} ms ({} compiles - the first ctrl-s waits this on a head \
         that did not warm), the first ask after them {} ms, the other {} layers {} ms",
        panes.as_millis(),
        FIRST.len(),
        first.as_millis(),
        letibot_builtins::table().len() - FIRST.len(),
        others.as_millis()
    );
    assert!(
        first * COLD_IS_TIMES_THE_WARM <= panes,
        "stage one is the compile: the first ask after it is {} ms and the two compiles {} ms, \
         worth at least {COLD_IS_TIMES_THE_WARM} calls",
        first.as_millis(),
        panes.as_millis()
    );
    let _ = std::fs::remove_dir_all(&folder);
}
