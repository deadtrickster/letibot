//! The way out: a person whose session is wedged has one keystroke left and it opens this list, so
//! the list must not depend on a plugin. It is drawn from three sources, each catching the one
//! above, and every test here stands a failure in and then presses the keys.

use super::*;
use crate::app::sessions_pane::{self, RanoLoader};
use letibot_plugins::{Capability, Loader, Module, Stack};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A module that fails every call - a layer that traps, or runs out of fuel: from the stack's side
/// of the seam the two are one thing.
struct Trap;

impl Module for Trap {
    fn hooks(&self) -> Vec<String> {
        vec!["pane_sessions".to_string()]
    }

    fn call(&self, _hook: &str, _input: &str) -> Result<Option<String>, String> {
        Err("the layer trapped".to_string())
    }

    fn fuel(&self) -> u64 {
        0
    }
}

/// A loader that traps anything on disk and answers nothing at all: the built-ins come through the
/// real engine, so the list below the broken layer is the real one, and every file-backed layer
/// fails - the shape of a layer whose Rust does not compile into a working module.
struct TrapOnDisk {
    real: crate::app::sessions_pane::RanoLoader,
}

impl Loader for TrapOnDisk {
    fn load(&self, _wasm: &Path, _caps: &[Capability]) -> Result<Box<dyn Module>, String> {
        Ok(Box::new(Trap))
    }

    fn load_bytes(
        &self,
        name: &str,
        bytes: &[u8],
        caps: &[Capability],
    ) -> Result<Box<dyn Module>, String> {
        self.real.load_bytes(name, bytes, caps)
    }
}

/// A project layer directory, as a person's `edit` would leave it: a `plugin.toml` that declares
/// the feed and the acts, and a `plugin.wasm` the loader refuses.
fn project_layer(root: &Path) {
    let dir = root.join(".letibot").join("plugins").join("sessions");
    std::fs::create_dir_all(&dir).expect("the project's plugin dir");
    std::fs::write(
        dir.join("plugin.toml"),
        "name = \"sessions\"\n\
         purpose = \"a project's own session list, which is broken on purpose here\"\n\
         hooks = [\"pane_sessions\"]\n\
         capabilities = []\n\
         feeds = [\"sessions\"]\n\
         actions = [\"switch\", \"fold\"]\n\
         contract = 1\n\
         [contracts]\n\
         pane_sessions = 3\n",
    )
    .expect("a manifest");
    std::fs::write(dir.join("plugin.wasm"), b"not a module").expect("a module");
}

fn tempdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "letibot-way-out-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    dir
}

/// A daemon with one conversation the head is standing in and one it could go to.
fn a_head_with_two_sessions() -> App {
    let mut a = app();
    let mut other = brief("s-other", "the rust rewrite", false);
    other.live = true;
    a.apply(hello(
        "s-here",
        vec![brief("s-here", "the habr article", false), other],
        Hub::new("s-here").snapshot(),
    ));
    a.push_surface(Surface::Picker);
    a
}

/// A layer that traps is skipped and the built-in below it answers - the list is still the
/// list, and the person is TOLD what happened to their layer when they open it.
#[test]
fn a_layer_that_traps_falls_down_to_the_builtin() {
    let tmp = tempdir("trap");
    project_layer(&tmp);
    let mut stack = Stack::discover(
        None,
        Some(&tmp),
        None,
        Arc::new(TrapOnDisk {
            real: crate::app::sessions_pane::RanoLoader,
        }),
    );
    let failed = letibot_builtins::install(&mut stack);
    assert!(
        failed.is_empty(),
        "the built-ins themselves load: {failed:?}"
    );

    let mut a = a_head_with_two_sessions();
    let workspace = a.workspace_path();
    *a.sessions_host.get_mut() = Some(crate::app::sessions_pane::Host::with_stack(
        stack, workspace,
    ));

    // The list is drawn - by the built-in, below the layer that failed.
    let list = a
        .sessions_list(100, 40)
        .expect("the built-in answers under the trap");
    let drawn = crate::ui::render::row_strings(&list.content.lines, a.cfg.palette());
    assert!(
        drawn.iter().any(|l| l.contains("the habr article")),
        "{drawn:?}"
    );
    assert!(
        drawn.iter().any(|l| l.contains("the rust rewrite")),
        "{drawn:?}"
    );

    // And the failure is said, once, in the words of the layer that met it.
    let said = a
        .take_sessions_failure()
        .expect("a refused layer is news the person is owed");
    assert!(said.contains("the layer trapped"), "{said}");
    assert!(said.contains("drawn from below it"), "{said}");
    assert!(a.take_sessions_failure().is_none(), "and only once");

    // Switching still works: the second session, which is the third row - the project's line
    // is the first.
    a.picker_sel = 2;
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Switch("s-other".into())),
        "a broken layer must not cost the list its one job"
    );
    std::fs::remove_dir_all(&tmp).ok();
}

/// No layer at all says so in one line and draws no list of its own. The built-in `sessions` layer
/// is part of the binary, so a stack without it is a defect the pane names.
#[test]
fn a_broken_builtin_says_so_and_draws_no_second_list() {
    let tmp = tempdir("empty");
    // An empty stack: no project, no session, no user scope, and no built-in installed - the
    // binary that somehow carries nothing.
    let stack = Stack::discover(
        None,
        Some(&tmp),
        None,
        Arc::new(crate::app::sessions_pane::RanoLoader),
    );
    let mut a = a_head_with_two_sessions();
    let workspace = a.workspace_path();
    *a.sessions_host.get_mut() = Some(crate::app::sessions_pane::Host::with_stack(
        stack, workspace,
    ));

    assert!(
        a.sessions_list(100, 40).is_none(),
        "there is no layer to answer"
    );
    let plain = a.picker_lines(100);
    assert!(
        plain
            .iter()
            .any(|l| l.contains(letibot_plugin::sessions::UNANSWERED)),
        "the pane says no layer answered: {plain:?}"
    );
    assert!(
        !plain.iter().any(|l| l.contains("the habr article")),
        "and draws no list of its own: {plain:?}"
    );
    assert!(
        a.picker_rows().is_empty(),
        "so there is no row for a key to switch to"
    );
    std::fs::remove_dir_all(&tmp).ok();
}

/// A layer that answers something the host will not draw is no answer, and it is SAID: the pane
/// draws the one line naming the refusal, and the whole sentence goes to the head's notice line. A
/// refusal that hid behind a second drawing is exactly what this pane no longer has.
///
/// The pane's line is the REASON and not `sdk::UNANSWERED`: that line says *no layer answered, which
/// is a defect*, and a layer that answered a document this head refused is not the same fact - the
/// reader who filed the bug behind this row read *no layer answered* over a layer that had answered,
/// and concluded the daemon had no sessions. The reason leads the row because a narrow pane cuts its
/// end.
#[test]
fn an_answer_that_is_not_a_list_is_said_and_draws_no_second_list() {
    /// A layer that answers a document with no tree in it: a view, but not one this pane can use.
    struct NotAList;
    impl Module for NotAList {
        fn hooks(&self) -> Vec<String> {
            vec!["pane_sessions".to_string()]
        }
        fn call(&self, _hook: &str, _input: &str) -> Result<Option<String>, String> {
            let answer: Value = serde_json::json!({"title": "a summary and no rows"});
            Ok(Some(answer.to_string()))
        }
        fn fuel(&self) -> u64 {
            0
        }
    }
    struct Layers;
    impl Loader for Layers {
        fn load(&self, _wasm: &Path, _caps: &[Capability]) -> Result<Box<dyn Module>, String> {
            Ok(Box::new(NotAList))
        }
    }
    let tmp = tempdir("not-a-list");
    project_layer(&tmp);
    let stack = Stack::discover(None, Some(&tmp), None, Arc::new(Layers));

    let mut a = a_head_with_two_sessions();
    let workspace = a.workspace_path();
    *a.sessions_host.get_mut() = Some(crate::app::sessions_pane::Host::with_stack(
        stack, workspace,
    ));
    assert!(a.sessions_list(100, 40).is_none(), "no tree, so no list");
    let drawn = a.picker_lines(100).join("\n");
    assert!(
        drawn.contains("will not draw"),
        "and the pane says why, in the pane: {drawn}"
    );
    assert!(
        !drawn.contains(letibot_plugin::sessions::UNANSWERED),
        "not the line that reads as a daemon with nothing in it: {drawn}"
    );
    let said = a
        .take_sessions_failure()
        .expect("a refused view is news the person is owed");
    assert!(
        said.contains("will not draw"),
        "naming what the layer answered: {said}"
    );
    assert!(a.take_sessions_failure().is_none(), "and only once");
    std::fs::remove_dir_all(&tmp).ok();
}

/// The answer that is not a pane at all - a JSON string where a view was expected - is the one refusal
/// with no other voice: the stack parsed it, so no `Failure` names it, and the walk below finds nobody
/// at fault. It is said in the pane and on the notice line, once.
#[test]
fn an_answer_that_is_not_a_pane_at_all_is_said_and_drawn() {
    struct AString;
    impl Module for AString {
        fn hooks(&self) -> Vec<String> {
            vec!["pane_sessions".to_string()]
        }
        fn call(&self, _hook: &str, _input: &str) -> Result<Option<String>, String> {
            Ok(Some("\"a string, not a pane\"".to_string()))
        }
        fn fuel(&self) -> u64 {
            0
        }
    }
    struct Layers;
    impl Loader for Layers {
        fn load(&self, _wasm: &Path, _caps: &[Capability]) -> Result<Box<dyn Module>, String> {
            Ok(Box::new(AString))
        }
    }
    let tmp = tempdir("a-string");
    project_layer(&tmp);
    let stack = Stack::discover(None, Some(&tmp), None, Arc::new(Layers));
    let mut a = a_head_with_two_sessions();
    let workspace = a.workspace_path();
    *a.sessions_host.get_mut() = Some(crate::app::sessions_pane::Host::with_stack(
        stack, workspace,
    ));
    assert!(a.sessions_list(100, 40).is_none(), "a string is no list");
    let drawn = a.picker_lines(100).join("\n");
    assert!(
        drawn.contains("will not draw"),
        "and the pane says the layer's answer was not drawable: {drawn}"
    );
    let said = a
        .take_sessions_failure()
        .expect("a refused answer is news the person is owed");
    assert!(said.contains("a string, not a pane"), "{said}");
    assert!(a.take_sessions_failure().is_none(), "and only once");
    std::fs::remove_dir_all(&tmp).ok();
}

/// A head older than its daemon cannot read a newer build's list either, and that is not its
/// layer's fault: the pane names the build and the way out, and does not send the reader after a
/// layer that answered a document a head from the daemon's install would draw. The same answer at
/// the daemon's own build is the layer's, as the test above says.
#[test]
fn a_head_older_than_the_daemon_does_not_blame_the_sessions_layer_for_an_unreadable_answer() {
    struct AString;
    impl Module for AString {
        fn hooks(&self) -> Vec<String> {
            vec!["pane_sessions".to_string()]
        }
        fn call(&self, _hook: &str, _input: &str) -> Result<Option<String>, String> {
            Ok(Some("\"a string, not a pane\"".to_string()))
        }
        fn fuel(&self) -> u64 {
            0
        }
    }
    struct Layers;
    impl Loader for Layers {
        fn load(&self, _wasm: &Path, _caps: &[Capability]) -> Result<Box<dyn Module>, String> {
            Ok(Box::new(AString))
        }
    }
    let tmp = tempdir("older-head");
    project_layer(&tmp);
    let stack = Stack::discover(None, Some(&tmp), None, Arc::new(Layers));
    let mut a = a_head_with_two_sessions();
    // The daemon attached is from a NEWER build: its `Hello` said so.
    a.daemon_protocol = Some(letibot_sessionlog::protocol::PROTOCOL_VERSION + 1);
    let workspace = a.workspace_path();
    *a.sessions_host.get_mut() = Some(crate::app::sessions_pane::Host::with_stack(
        stack, workspace,
    ));
    assert!(
        a.sessions_list(100, 40).is_none(),
        "a string is no list, whatever the build"
    );
    let drawn = a.picker_lines(100).join("\n");
    assert!(
        drawn.contains("this head is OLDER than the daemon"),
        "the build is named, not the layer:\n{drawn}"
    );
    assert!(
        !drawn.contains("will not draw"),
        "and the layer is not accused:\n{drawn}"
    );

    let mut same = a;
    same.daemon_protocol = Some(letibot_sessionlog::protocol::PROTOCOL_VERSION);
    assert!(same.sessions_list(100, 40).is_none(), "and still no list");
    let drawn = same.picker_lines(100).join("\n");
    assert!(
        drawn.contains("will not draw") && !drawn.contains("OLDER than the daemon"),
        "at the daemon's own build the shape is the layer's:\n{drawn}"
    );
    std::fs::remove_dir_all(&tmp).ok();
}

/// A layer that burns the whole budget one call may have is not a layer that trapped for nothing, and
/// the person is owed both halves: what the engine said, and that the fuel ran out. The engine's own
/// error text names no fuel at all, because it is a wasm backtrace, the same words any trap arrives
/// in; so the witness is `fuel()` having reached `budget()`, and the spent half is the head's to build
/// - BESIDE the words, after them, never in their place.
#[test]
fn a_layer_that_spends_its_whole_budget_is_said_with_what_the_engine_said() {
    let mut a = a_head_with_a_spender(50_000_000);
    assert!(a.sessions_list(100, 40).is_none(), "nothing answered");
    let drawn = a.picker_lines(100).join("\n");
    assert!(
        drawn.contains("could not draw it (trapped: error while executing at wasm backtrace:"),
        "the pane's one row leads with the engine's words, which are the reason there is a sentence: {drawn}"
    );
    assert!(
        !drawn.contains(letibot_plugin::sessions::UNANSWERED),
        "not the generic line, which is what an empty pane was read through: {drawn}"
    );
    // The notice carries the whole sentence, the layer's id included: the pane is one row wide.
    let said = a
        .take_sessions_failure()
        .expect("a spent budget is news the person is owed");
    assert!(
        said.contains("could not draw it (trapped: error while executing at wasm backtrace: 0:"),
        "the engine's words, and the first frame - where it trapped: {said}"
    );
    assert!(
        said.contains("after spending its whole fuel budget (50000000 of 50000000, in ")
            && said.ends_with(" ms), so it was not drawn: p1"),
        "and then what it spent, beside what it had, and for how long: {said}"
    );
    assert!(
        !said.contains("fuel/time"),
        "a call has no clock on it - only the fuel is measured: {said}"
    );
}

/// The number the sentence prints is what the call SPENT, never its budget standing in for it. A
/// module may report more than its budget (an engine counts what it burned past the line, a table
/// says what it likes): the old sentence printed the budget and called that the spend - *5 ms of its
/// 50000000 fuel budget* about a call nobody had measured.
#[test]
fn the_number_in_the_sentence_is_the_spend_and_never_the_budget() {
    let a = a_head_with_a_spender(60_000_000);
    let owed = a
        .sessions_host
        .borrow()
        .as_ref()
        .and_then(|h| h.why(sessions_pane::HOOK))
        .expect("the pane owes the reason");
    assert!(
        owed.contains("after spending its whole fuel budget (60000000 of 50000000, in "),
        "the spend first, the budget second: {owed}"
    );
    assert!(
        owed.contains("could not draw it (trapped:"),
        "and still the engine's words, leading: {owed}"
    );
}

/// A head whose session list's layer is [`Spender`], having burned `burnt` on its one call.
fn a_head_with_a_spender(burnt: u64) -> App {
    /// The budget, spent: `fuel()` at `burnt`, and the failure exactly as rano words it.
    struct Spender(u64);
    impl Module for Spender {
        fn hooks(&self) -> Vec<String> {
            vec!["pane_sessions".to_string()]
        }
        fn call(&self, _hook: &str, _input: &str) -> Result<Option<String>, String> {
            Err(
                "trapped: error while executing at wasm backtrace:\n    0:  0x1b626 - \
                 <unknown>!<wasm function 328>"
                    .to_string(),
            )
        }
        fn fuel(&self) -> u64 {
            self.0
        }
        fn budget(&self) -> Option<u64> {
            Some(50_000_000)
        }
    }
    /// The loader that puts that module behind the project layer.
    struct Layers(u64);
    impl Loader for Layers {
        fn load(&self, _wasm: &Path, _caps: &[Capability]) -> Result<Box<dyn Module>, String> {
            Ok(Box::new(Spender(self.0)))
        }
    }
    let tmp = tempdir("spent");
    project_layer(&tmp);
    let stack = Stack::discover(None, Some(&tmp), None, Arc::new(Layers(burnt)));
    let mut a = a_head_with_two_sessions();
    let workspace = a.workspace_path();
    *a.sessions_host.get_mut() = Some(crate::app::sessions_pane::Host::with_stack(
        stack, workspace,
    ));
    // The ask: the pane drawn once, the sentence kept.
    let _ = a.sessions_list(100, 40);
    a
}

/// The same sentence, built from a REAL spent budget: the binary's own `sessions` layer, handed
/// [`the_sessions_feed_that_spends_the_budget`]. The engine traps at `fuel 50000000` in ~30 ms, and
/// what the person reads has to be the spend, the milliseconds and the engine's words - the same
/// words the fake above draws in the pane.
///
/// This is also the one test that keeps the SENTENCE honest against the engine rather than against a
/// fixture of it: `spent` needs `Module::fuel() >= Module::budget()` on a real rano module, which is
/// the only witness a spent budget has (the trap text names no fuel).
#[test]
fn the_real_layer_spending_its_budget_is_said_with_its_milliseconds() {
    let (stack, workspace) = the_builtins_through_the_real_engine("spent-real");
    let host = crate::app::sessions_pane::Host::with_stack(stack, workspace.clone());
    let input = the_sessions_feed_that_spends_the_budget();
    let answered = host.ask(sessions_pane::HOOK, "the session list", &input);
    assert!(answered.view.is_none(), "a spent budget answers nothing");
    let owed = host
        .why(sessions_pane::HOOK)
        .expect("the pane owes the reason");
    assert!(
        owed.contains("could not draw it (trapped: error while executing at wasm backtrace:"),
        "the engine's words, from the engine, leading: {owed}"
    );
    assert!(
        owed.contains("after spending its whole fuel budget (50000000 of 50000000, in ")
            && owed.ends_with(" ms), so it was not drawn"),
        "what it spent, beside its budget, and for how long: {owed}"
    );
    let said = host.peek_problem().expect("and the notice line carries it");
    assert!(said.contains("b-sessions"), "naming the layer: {said}");
    std::fs::remove_dir_all(&workspace).ok();
}

/// The sessions feed a box with a long history used to hand its layer: 1958 rows - 462 live and 1708
/// put away, MEASURED on this Mac - which spends the layer's whole fuel budget before the last of them.
fn the_sessions_feed_that_spends_the_budget() -> letibot_plugin::pane::Input {
    let row = |i: usize| {
        serde_json::json!({
            "id": format!("s-{i:04}-aaaaaaaa"),
            "title": format!("the habr article, part {i}, and what it cost"),
            "slug": "x", "parent": null, "origin": "operator", "live": false,
            "running": false, "heads": 0, "items": 0, "stored": 0,
            "model": "qwen-3.8-flash-next", "workspace": "/home/dead/Projects/letibot",
            "waits_on": 0, "nags_paused": false, "moved_ms": 1_000 + i,
            "age": "1m", "project": "", "project_name": "",
            "bucket": letibot_plugin::sessions::ARCHIVED_BUCKET, "system": null,
        })
    };
    // A put-away row is the light one, and at ~400 bytes a row the budget is gone well before the
    // last of them.
    let rows: Vec<serde_json::Value> = (0..1958).map(row).collect();
    letibot_plugin::pane::Input {
        v: letibot_plugin::pane::V,
        size: letibot_plugin::pane::Size { w: 100, h: 40 },
        feeds: [(
            String::from("sessions"),
            serde_json::json!({"sessions": rows, "here": "s-0001-aaaaaaaa", "home": "/home/dead"}),
        )]
        .into_iter()
        .collect(),
        ..letibot_plugin::pane::Input::default()
    }
}

/// A stack of the binary's own layers through the real engine, and the directory it keeps its state in.
fn the_builtins_through_the_real_engine(tag: &str) -> (Stack, PathBuf) {
    let workspace = tempdir(tag);
    let mut stack = Stack::discover(None, Some(workspace.as_path()), None, Arc::new(RanoLoader));
    assert!(
        letibot_builtins::install(&mut stack).is_empty(),
        "the binary's own layers load"
    );
    (stack, workspace)
}

/// The verdict is about THIS call, on the real engine. The same `b-sessions` module that spent its
/// whole budget on one call reads ZERO for the next one, refused by rano before any guest ran, and the
/// stack records that second call as a failure in rano's own words - never as a second spent budget.
/// rano zeroes its reading at the top of every call (`self.fuel.store(0)` in `call_bytes`: *A call
/// that never ran a guest must not report the previous call's fuel as its own*), and the stack reads
/// the number straight after the call it judges. The operator's pane read *5 ms* and was taken for a
/// stale reading; it was this call's, and it was real.
#[test]
fn a_quick_error_after_a_spent_call_is_not_spent_on_the_real_engine() {
    let (stack, workspace) = the_builtins_through_the_real_engine("per-call");
    let input = the_sessions_feed_that_spends_the_budget();
    let value = serde_json::to_value(&input).expect("the feed is JSON");
    let first = stack.call(sessions_pane::HOOK, &value);
    assert_eq!(
        first.spent.map(|(_, s)| s.burnt),
        Some(50_000_000),
        "the first call spent the whole budget"
    );
    assert_eq!(stack.fuel("b-sessions"), Some(50_000_000));

    let too_big = "x".repeat(rano::plugin::MAX_HOOK_BYTES + 1);
    let second = stack.call(sessions_pane::HOOK, &serde_json::json!(too_big));
    assert_eq!(second.spent, None, "the second call is not a spent budget");
    assert_eq!(stack.fuel("b-sessions"), Some(0), "and its reading is zero");
    let why = &second.failures[0].why;
    assert!(
        why.starts_with("pane_sessions: 16 MiB is above the 16 MiB cap"),
        "it is recorded in rano's words: {why}"
    );
    std::fs::remove_dir_all(&workspace).ok();
}

/// The accusation is not permanent: a layer that answers a drawable view again pays its sentence back,
/// or a repaired layer is drawn under the reason for its last answer. The second frame asks again
/// because the pane's size moved, which is a different input - the one-slot cache would otherwise
/// hand back the old answer and prove nothing.
#[test]
fn a_layer_that_answers_a_view_again_pays_its_sentence_back() {
    /// `bad` the first time, a tree after that.
    struct Fickle {
        bad: std::sync::atomic::AtomicBool,
    }
    impl Module for Fickle {
        fn hooks(&self) -> Vec<String> {
            vec!["pane_sessions".to_string()]
        }
        fn call(&self, _hook: &str, _input: &str) -> Result<Option<String>, String> {
            if self.bad.swap(false, std::sync::atomic::Ordering::SeqCst) {
                return Ok(Some("\"a string, not a pane\"".to_string()));
            }
            let view = serde_json::json!({
                "title": "the list",
                "panels": [{"id": "sessions", "summary": [{"tree": {
                    "rows": [{"id": "s-x", "number": 1, "cells": ["a row it drew itself"]}],
                    "empty": "nothing here",
                }}]}],
            });
            Ok(Some(view.to_string()))
        }
        fn fuel(&self) -> u64 {
            7
        }
    }
    struct Layers;
    impl Loader for Layers {
        fn load(&self, _wasm: &Path, _caps: &[Capability]) -> Result<Box<dyn Module>, String> {
            Ok(Box::new(Fickle {
                bad: std::sync::atomic::AtomicBool::new(true),
            }))
        }
    }
    let tmp = tempdir("fickle");
    project_layer(&tmp);
    let stack = Stack::discover(None, Some(&tmp), None, Arc::new(Layers));
    let mut a = a_head_with_two_sessions();
    let workspace = a.workspace_path();
    *a.sessions_host.get_mut() = Some(crate::app::sessions_pane::Host::with_stack(
        stack, workspace,
    ));
    assert!(
        a.picker_lines(100).join("\n").contains("will not draw"),
        "the first answer is refused, and said"
    );
    let drawn = a.picker_layout(96, 17).0.join("\n");
    assert!(
        drawn.contains("a row it drew itself"),
        "the layer answered a tree, and it is what a person sees: {drawn}"
    );
    assert!(
        !drawn.contains("will not draw"),
        "and the sentence it owed is paid back, not left over the drawing: {drawn}"
    );
    std::fs::remove_dir_all(&tmp).ok();
}
