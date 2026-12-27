//! A fold that cuts a turn is followed by a round that goes on with the work, with nothing said
//! to the session in between - whether `[rolling_compaction]` is off, or is written to
//! `leticode.toml` while the fold runs. No GGUF: the byte vocabulary and a fake door.

use super::*;
use std::sync::{Arc, Mutex};

/// A scratch directory with a config home of its own. It holds the env lock: `leticode.toml` is
/// found through the environment.
struct Scratch {
    path: PathBuf,
    env: letibot_testenv::EnvGuard,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(path.join("config/letibot")).unwrap();
        let mut env = letibot_testenv::EnvGuard::lock();
        env.set("HOME", &path);
        env.set("XDG_CONFIG_HOME", path.join("config"));
        env.remove("LETIBOT_ROLLING_COMPACTION");
        Scratch { path, env }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = &self.env;
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// A live round the door answered with a tool call.
    Tool,
    Summary,
    /// A live round the door answered with words.
    Words,
}

/// Answers the first live round with `reads` calls of `read` on the big file, and every other one
/// with `finished`. A summary turn first writes `flip` when there is one: the switch thrown mid-fold.
struct Door {
    asked: Arc<Mutex<Vec<Asked>>>,
    reads: usize,
    big: PathBuf,
    flip: Option<PathBuf>,
}

impl letibot_backend::MessagesBackend for Door {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "fleet"
    }
    fn model(&self) -> &str {
        "fleet-180b"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        let bodies: Vec<String> = req
            .items
            .iter()
            .chain(req.tail.iter())
            .map(letibot_sessionlog::view::body_of)
            .collect();
        let bytes = req.system.len()
            + req.tools_json.iter().map(String::len).sum::<usize>()
            + bodies.iter().map(String::len).sum::<usize>();
        let mut asked = self.asked.lock().unwrap();
        let mut tool_calls = Vec::new();
        let text = if bodies.iter().any(|b| b.contains("Do not call tools")) {
            if let Some(file) = &self.flip {
                std::fs::write(file, "[rolling_compaction]\ndoors = [\"fleet\"]\n").unwrap();
            }
            asked.push(Asked::Summary);
            "## Objective\n- read the big file\n"
        } else if self.reads > 0 && asked.is_empty() {
            asked.push(Asked::Tool);
            tool_calls.extend((0..self.reads).map(|i| letibot_transcript::ToolCall {
                id: format!("c-{i}"),
                name: "read".into(),
                arguments: serde_json::json!({ "path": self.big }).to_string(),
            }));
            ""
        } else {
            asked.push(Asked::Words);
            "finished"
        };
        let finish = match tool_calls.is_empty() {
            true => letibot_backend::Finish::Stop,
            false => letibot_backend::Finish::ToolCalls,
        };
        Ok(letibot_backend::Completion {
            text: text.into(),
            reasoning: String::new(),
            tool_calls,
            finish,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: bytes as u64 / 4,
                cached_tokens: 0,
                generated_tokens: 20,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

struct Case {
    h: Harness,
    asked: Arc<Mutex<Vec<Asked>>>,
    dir: Scratch,
}

/// A self-hosted session with about 500 KB of history, whose next live round calls `read` `reads` times.
fn session(tag: &str, reads: usize, flip: bool) -> Case {
    let dir = Scratch::new(tag);
    let root = dir.path.clone();
    let big = root.join("big.txt");
    std::fs::write(
        &big,
        format!("{}\n", "a line of it ".repeat(15)).repeat(200),
    )
    .unwrap();
    let providers = root.join("providers.toml");
    std::fs::write(
        &providers,
        "[provider.fleet]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\n\
         model = \"fleet-180b\"\nwindow = 1000000\nhosting = \"self\"\n",
    )
    .unwrap();
    let mut cfg = Config::for_this_box(&root);
    at_always_ask(&mut cfg);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = tag.into();
    cfg.vocab_gguf = None;
    cfg.web_search = None;
    cfg.http_retries = 0;
    cfg.auto_compact = false;
    cfg.store = Some(root.join("sessions.db"));
    cfg.logs_root = Some(root.join("logs"));
    cfg.notes_home = Some(root.join("notes"));
    cfg.providers_file = Some(providers);
    cfg.provider = Some(crate::config::ProviderConfig {
        name: "fleet".into(),
        model: Some("fleet-180b".into()),
        api_key: None,
        thinking: false,
    });
    cfg.context_window = Some(1_000_000);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(tag);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    let asked = Arc::new(Mutex::new(Vec::new()));
    let door = |reads, flip| {
        Box::new(Door {
            asked: asked.clone(),
            reads,
            big: big.clone(),
            flip,
        })
    };
    h.provider = Some(door(0, None));
    for i in 0..60 {
        h.submit_as_a_normal_session(
            Speaker::Operator,
            &format!("step {i}. {}", "keep to the rule. ".repeat(460)),
        )
        .expect("the turn runs");
    }
    asked.lock().unwrap().clear();
    h.provider = Some(door(reads, flip.then(crate::leticode_config::user_path)));
    assert!(!h.rolling_compaction_now(), "the switch starts off");
    h.cfg.auto_compact = true;
    Case { h, asked, dir }
}

/// The work goes on after the fold: a live round follows the last summary turn and ends the turn.
fn went_on(c: &Case, reply: &Reply, flip: bool) {
    let asked = c.asked.lock().unwrap().clone();
    let last = asked.iter().rposition(|a| *a == Asked::Summary);
    let last = last.unwrap_or_else(|| panic!("a fold ran: {asked:?}"));
    assert_eq!(asked[last + 1..], [Asked::Words], "{asked:?}");
    assert_eq!(reply.text, "finished", "{asked:?}");
    assert_eq!(c.h.rolling_on(), flip, "the switch as the fold left it");
    assert!(c.dir.path.exists());
}

/// The tool results fill the window. One leaves a turn's headroom and the round folds where it
/// stands; three do not, and the turn stops at the wall to be continued.
fn a_fold_inside_a_tool_loop(tag: &str, reads: usize, flip: bool) {
    let mut c = session(tag, reads, flip);
    let r = c.h.measure_resident().tokens;
    c.h.cfg.context_window = Some((r + 6_000) * 8 / 7);
    let reply =
        c.h.submit_as_a_normal_session(Speaker::Operator, "read the big file and finish")
            .expect("the turn ends on its answer");
    assert_eq!(c.asked.lock().unwrap()[0], Asked::Tool, "cut mid-loop");
    let stopped =
        c.h.hub()
            .retained()
            .iter()
            .any(|e| format!("{e:?}").contains("context_wall_continued"));
    assert_eq!(stopped, reads > 1, "the wall the fixture was sized for");
    c.h.follow_leticode();
    went_on(&c, &reply, flip);
}

/// The turn was cut by a restart, and the turn that carries on starts at the wall.
fn a_fold_before_the_turn_a_restart_owes(tag: &str, flip: bool) {
    let mut c = session(tag, 0, flip);
    let r = c.h.measure_resident().tokens;
    c.h.cfg.context_window = Some(r * 8 / 7);
    let reply = crate::turn_tail::run_turn(
        &mut c.h,
        &mut crate::turn_tail::Bare,
        crate::turn_tail::Door::Prompt,
        |h| {
            h.continue_after_restart("[restart] Carry on with that work now.")
                .map(Some)
        },
    )
    .expect("a turn ran")
    .expect("the turn ends on its answer");
    assert_eq!(c.asked.lock().unwrap()[0], Asked::Summary, "folds first");
    c.h.follow_leticode();
    went_on(&c, &reply, flip);
}

#[test]
fn a_tool_loop_cut_by_a_fold_goes_on_by_itself() {
    a_fold_inside_a_tool_loop("fold-loop-off-1", 1, false);
    a_fold_inside_a_tool_loop("fold-loop-off-3", 3, false);
}

#[test]
fn a_tool_loop_goes_on_when_rolling_is_switched_on_mid_fold() {
    a_fold_inside_a_tool_loop("fold-loop-flip-1", 1, true);
    a_fold_inside_a_tool_loop("fold-loop-flip-3", 3, true);
}

#[test]
fn a_restarts_turn_goes_on_after_the_fold_it_opens_with() {
    a_fold_before_the_turn_a_restart_owes("fold-restart-off", false);
}

#[test]
fn a_restarts_turn_goes_on_when_rolling_is_switched_on_mid_fold() {
    a_fold_before_the_turn_a_restart_owes("fold-restart-flip", true);
}
