//! No tool call holds the stdio loop. A request that takes its time must not delay the
//! answer to the next line, because a client answers that with a dropped connection.
//!
//! The seam is the wire itself: two requests on ONE stdin, and the order their answers come back
//! on. A serial loop can only answer the first before the second; a served-in-parallel one answers
//! whichever finishes first, and each answer still carries the id its caller pairs it by.
//!
//! One test per binary: the fixture writes its own config and data directories before anything
//! reads one.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_bridge::mcp;
use letibot_bridge::tools::Bridge;
use letibot_plugins::{Capability, Loader, Module, Stack};
use serde_json::{Value, json};

/// The tool the fixture's layer declares, and how long answering it takes. Long enough that no
/// serial loop can answer the next line first by luck, short enough that the file costs a second.
const SLOW: &str = "slow_report";
const SLOW_MS: u64 = 600;

/// A directory of its own per test, removed when it ends.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = letibot_sessionlog::testing::scratch_root()
            .join(format!("letibot-mcp-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("temp dir");
        Dir(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The folder's own layer, declaring the one tool: the manifest the stack reads to list it, and a
/// file where a module would be (the loader below never looks at it).
fn layer(root: &Path, tool: &str) {
    let dir = root.join(".letibot").join("plugins").join("slow");
    std::fs::create_dir_all(&dir).expect("the layer's directory");
    let manifest = format!(
        "name = \"slow\"\npurpose = \"a tool that takes its time\"\n\
         hooks = [\"tool_{tool}\"]\ncapabilities = []\ncontract = 1\n\n\
         [[tools]]\nname = \"{tool}\"\ndescription = \"a report that takes a while to make\"\n\n\
         [tools.schema]\ntype = \"object\"\n\n\
         [tools.schema.properties.what]\ntype = \"string\"\ndescription = \"what to report on\"\n"
    );
    std::fs::write(dir.join("plugin.toml"), manifest).expect("plugin.toml");
    std::fs::write(dir.join("plugin.wasm"), b"a table, not a module").expect("plugin.wasm");
    let parsed = letibot_plugins::Manifest::read(&dir).expect("the fixture's manifest");
    assert!(parsed.tools.iter().any(|t| t.name == tool), "{parsed:?}");
}

/// A loader that answers with a module which sleeps: the engine is what a real layer costs, and
/// the cost this test is about is time, not wasm.
struct Sleeper;

impl Loader for Sleeper {
    fn load(&self, _wasm: &Path, _caps: &[Capability]) -> Result<Box<dyn Module>, String> {
        Ok(Box::new(Slept))
    }
}

struct Slept;

impl Module for Slept {
    fn hooks(&self) -> Vec<String> {
        vec![format!("tool_{SLOW}")]
    }

    fn call(&self, _hook: &str, _input: &str) -> Result<Option<String>, String> {
        std::thread::sleep(Duration::from_millis(SLOW_MS));
        Ok(Some(
            json!({ "outcome": "ok", "payload": "the slow report" }).to_string(),
        ))
    }

    fn fuel(&self) -> u64 {
        1
    }
}

/// One tool call that takes its time, then a `ping`: the ping is answered while the call is still
/// running, and both answers carry the id they were asked under.
#[test]
fn a_slow_tool_call_does_not_hold_the_next_answer() {
    let dir = Dir::new("mcp-concurrency");
    layer(&dir.0, SLOW);
    // SAFETY: this test binary runs one test, and the variables are set before the bridge exists.
    // The box's own plugin directory must not decide what this file's bridge serves.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", dir.0.join("config"));
        std::env::set_var("XDG_DATA_HOME", dir.0.join("data"));
        std::env::set_var(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(&dir.0),
        );
        std::env::set_var("XDG_CACHE_HOME", dir.0.join("cache"));
    }
    let stack = Stack::discover(None, Some(dir.0.as_path()), None, Arc::new(Sleeper));
    let bridge = Bridge::new()
        .with_names(dir.0.join("sessions.db"), dir.0.clone())
        .with_plugins(Some(Arc::new(stack)));

    let asked = [
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{SLOW}","arguments":{{}}}}}}"#
        ),
        r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#.to_string(),
    ];
    let mut out: Vec<u8> = Vec::new();
    let began = Instant::now();
    mcp::serve(
        Cursor::new((asked.join("\n") + "\n").into_bytes()),
        &mut out,
        &bridge,
    )
    .expect("serve");
    let elapsed = began.elapsed();

    let answers: Vec<Value> = String::from_utf8(out)
        .expect("utf-8")
        .lines()
        .map(|l| serde_json::from_str(l).expect("every answer is one JSON line"))
        .collect();
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert_eq!(
        answers[0]["id"],
        json!(2),
        "the ping was answered while the tool call was still running: {answers:?}"
    );
    assert_eq!(
        answers[1]["id"],
        json!(1),
        "and the tool call is answered too, under its own id: {answers:?}"
    );
    let said = answers[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        said.contains("the slow report"),
        "the slow call's own answer survived the trip: {said}"
    );
    assert!(
        elapsed >= Duration::from_millis(SLOW_MS),
        "the slow call really did run rather than being cut short: {elapsed:?}"
    );
}
