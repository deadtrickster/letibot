//! The picker as it opens in a real terminal: the list on the pane's FIRST frame, or, opened while
//! its layer still compiles, one line saying how long, and never a list drawn and then drawn again.
//! `--demo` has no daemon, so the list is empty: which line is on screen is what is under test.

use std::time::{Duration, Instant};

use letibot_plugins::Loader;
use letibot_plugins_rano::RanoLoader;
use letibot_tools::builtins::screen::ScreenTool;
use letibot_tools::testing::{self, Harness};

/// The pane's title, drawn first, so the test knows the picker is what it is reading.
const TITLE: &str = "sessions in this daemon";
/// What the pane says while its layer is still compiling: the fixed part. The head adds the clock.
const LOADING: &str = "the session list's layer is still loading";
/// What the layer says when it has answered and the daemon holds nothing.
const EMPTY: &str = "none listed yet";
/// How many of the pane's first frames are kept whole: a pane that waits on a compile is read
/// thousands of times here, and a failure message quotes what is kept.
const KEPT: usize = 8;

/// What the tests read off the head after `ctrl-s`, until the layer's answer is on the glass.
#[derive(Debug, Default)]
struct Frames {
    /// The pane's first frames, in order.
    first: Vec<String>,
    /// How many pane frames were read in all: the index the two below are counted in.
    seen: usize,
    /// The first frame that said the layer was loading.
    loading_at: Option<usize>,
    /// The frame the layer's answer was on, and that frame.
    answer_at: Option<usize>,
    answer: Option<String>,
    /// How long the key waited for the list.
    waited: Option<Duration>,
}

/// The demo head under the screen tool, and the calls two tests make of it.
struct Demo {
    h: Harness,
    id: u64,
}

impl Demo {
    /// Start the head. Isolated first: it is a real process, and it reads the XDG dirs of whoever
    /// runs this. The head runs under the screen tool, out of reach of a spawn helper.
    fn start() -> Option<Demo> {
        letibot_testenv::isolate();
        let Ok(mut h) = testing::runner_harness() else {
            letibot_tokencore::apparatus::absent("a process host this user may use");
            return None;
        };
        h.rt.registry.register(Box::new(ScreenTool::new())).unwrap();
        let cmd = format!("{} --demo", env!("CARGO_BIN_EXE_letibot-tui"));
        let start = Self::call(
            &mut h,
            serde_json::json!({"action": "start", "cmd": cmd, "cols": 100, "rows": 30}),
        );
        let id = start
            .payload
            .split_whitespace()
            .nth(1)
            .and_then(|n| n.parse().ok())
            .expect("an id");
        Some(Demo { h, id })
    }

    fn call(h: &mut Harness, v: serde_json::Value) -> letibot_tools::ToolResult {
        h.call("screen", &v.to_string())
    }

    /// The screen, once it has been idle for `idle` ms and no later than `max`.
    fn read(&mut self, idle: u64, max: u64) -> String {
        Self::call(
            &mut self.h,
            serde_json::json!({"action": "read", "id": self.id, "idle_ms": idle, "max_ms": max}),
        )
        .payload
    }

    /// Wait for the hint bar that names the key the tests type. The demo replays paced, so it is
    /// not on the glass the instant the head is.
    fn wait_for_the_hint_bar(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !self.read(400, 2_000).contains("ctrl-s sessions") {
            if Instant::now() > deadline {
                return;
            }
        }
    }

    fn open_the_picker(&mut self) {
        Self::call(
            &mut self.h,
            serde_json::json!({"action": "keys", "id": self.id, "keys": "<C-s>"}),
        );
    }

    /// From the key on, until the layer's answer is on the glass.
    fn frames_until_the_list(&mut self) -> Frames {
        let pressed = Instant::now();
        let mut frames = Frames::default();
        // Generous: a head whose layers are not compiled builds them here, and under a workspace
        // test run that alone took over two minutes. These tests are about the frames, not the time.
        let deadline = pressed + Duration::from_secs(240);
        while Instant::now() < deadline {
            // A fast read: the frames BEFORE the answer are the subject, and a settled screen is
            // the answer already.
            let screen = self.read(20, 40);
            if !screen.contains(TITLE) {
                continue;
            }
            if screen.contains(LOADING) && frames.loading_at.is_none() {
                frames.loading_at = Some(frames.seen);
            }
            if screen.contains(EMPTY) {
                frames.answer_at = Some(frames.seen);
                frames.answer = Some(screen);
                frames.waited = Some(pressed.elapsed());
                return frames;
            }
            if frames.first.len() < KEPT {
                frames.first.push(screen);
            }
            frames.seen += 1;
        }
        frames
    }

    fn stop(&mut self) {
        Self::call(
            &mut self.h,
            serde_json::json!({"action": "stop", "id": self.id}),
        );
    }
}

/// Open the picker the moment the head can take the key. What follows is the loading line and then
/// the list, or the list at once (a head whose layers are compiled already) - and never a list that
/// is drawn and then drawn again. A loading line carries its clock, so the wait is not read as a hang.
#[test]
fn the_picker_never_swaps_a_list_for_another_and_says_while_it_loads() {
    let Some(mut demo) = Demo::start() else {
        return;
    };
    demo.wait_for_the_hint_bar();
    demo.open_the_picker();
    let frames = demo.frames_until_the_list();
    demo.stop();
    eprintln!(
        "the picker's first list came {} ms after ctrl-s, the loading line first on frame {:?}, \
         the answer on {:?} of {}",
        frames.waited.map(|d| d.as_millis()).unwrap_or(0),
        frames.loading_at,
        frames.answer_at,
        frames.seen + 1
    );

    let answered = frames
        .answer_at
        .unwrap_or_else(|| panic!("the layer's answer never reached the pane:\n{frames:#?}"));
    if let Some(loading) = frames.loading_at {
        assert!(
            loading < answered,
            "the list was drawn before the pane said it was loading - {} frame(s) of a swap:\n{frames:#?}",
            answered - loading
        );
        let line = frames.first.get(loading).or(frames.answer.as_ref());
        assert!(
            line.is_some_and(|line| line.contains(" ms)")),
            "the loading line has no clock in it:\n{frames:#?}"
        );
    }
    // And the answer, once it is there, is the layer's: the loading line never comes back.
    let last = frames.answer.as_deref().expect("the frame with the answer");
    assert!(
        !last.contains(LOADING),
        "the loading line is still on the screen under the list:\n{last}"
    );
}

/// How long the two pane layers take to compile on this box, cold, in THIS process - the head's
/// warm-up is the same work in a process of its own, started the moment the head opens. A few times
/// over: a box under load slows both by about the same factor, and only this half can be measured.
fn the_pane_layers_compile_in() -> Duration {
    let started = Instant::now();
    for name in ["sessions", "queue"] {
        let builtin = letibot_builtins::table()
            .iter()
            .find(|b| b.name == name)
            .unwrap_or_else(|| panic!("`{name}` is built in"));
        RanoLoader
            .load_builtin(builtin.name, builtin.wasm, &[])
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    let one = started.elapsed();
    let wait = one.saturating_mul(4).max(Duration::from_secs(20));
    eprintln!(
        "the two pane layers compile in {} ms here, cold; waiting {} ms",
        one.as_millis(),
        wait.as_millis()
    );
    wait
}

/// A head that has been open long enough has its layers compiled before anybody asks: the first
/// frame of the picker is the list, whatever a loading line would have said, and no frame says it is
/// loading. That is the whole point of warming them off the draw path, read off a real head.
#[test]
fn the_picker_opens_warm_on_a_head_that_has_been_open() {
    let warm_in = the_pane_layers_compile_in();
    let Some(mut demo) = Demo::start() else {
        return;
    };
    demo.wait_for_the_hint_bar();
    std::thread::sleep(warm_in);
    demo.open_the_picker();
    let frames = demo.frames_until_the_list();
    demo.stop();
    eprintln!(
        "a head {} ms past the same compiles' time x4: the picker's first list came {} ms after \
         ctrl-s, on frame {:?}",
        warm_in.as_millis(),
        frames.waited.map(|d| d.as_millis()).unwrap_or(0),
        frames.answer_at
    );
    let answered = frames
        .answer_at
        .unwrap_or_else(|| panic!("the layer's answer never reached the pane:\n{frames:#?}"));
    assert_eq!(
        answered,
        0,
        "the first frame of the picker is not the list, on a head {} ms past the same compiles' \
         time x4. It is:\n{}",
        warm_in.as_millis(),
        frames.first.first().map(String::as_str).unwrap_or_default()
    );
    assert!(
        frames.loading_at.is_none(),
        "the pane said it was loading:\n{frames:#?}"
    );
}
