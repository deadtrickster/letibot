//! One mark per seat PER ATTENTION. The plugin's waiter is a loop that restarts this binary for
//! every message, and a seat that asks for `all` after one that asked for `to_me` must not skip the
//! unaddressed rows the first waiter never delivered: a mark is one attention's cursor, not the
//! seat's.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use letibot_bridge::rooms::PROTOCOL;
use serde_json::{Value, json};

/// The two rows: an operator line addressed to this seat, and a session's line nobody addressed.
/// The fake filters by the attention it is ASKED for, as the room does - `to_me` gets the addressed
/// one, `all` gets both - and the unaddressed one is above nothing, so a shared mark would eat it.
fn coordinator(path: &Path) -> std::thread::JoinHandle<()> {
    let listener = UnixListener::bind(path).expect("the fake room listens");
    std::thread::spawn(move || {
        let mut serving = Vec::new();
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let mut writer = stream.try_clone().expect("a writer");
            serving.push(std::thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let _ = writeln!(
                    writer,
                    "{}",
                    json!({"type": "welcome", "protocol": PROTOCOL, "lease_ms": 0,
                        "beat_every_ms": 0, "threshold": 0, "identity": "fake", "missed": 0,
                        "missed_since_ms": 0, "instance": 1})
                );
                for line in reader.lines().map_while(Result::ok) {
                    let f: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                    if f["type"] != "inbox" {
                        let _ = writeln!(writer, "{}", json!({"type": "acked", "cursor": 0}));
                        continue;
                    }
                    let addressed = json!({"seq": 5, "ts": 0, "room": "host",
                        "author": "operator", "kind": "operator", "to": "cc@serenedb-review",
                        "thread": null, "refs": [], "text": "the retriage of #3013"});
                    let unaddressed = json!({"seq": 3, "ts": 0, "room": "host",
                        "author": "s-serenedb", "kind": "say", "to": null, "thread": null,
                        "refs": [], "text": "a retriage line nobody addressed"});
                    let rows = match f["attention"].as_str() {
                        Some("all" | "mentions") => json!([unaddressed, addressed]),
                        _ => json!([addressed]),
                    };
                    let _ = writeln!(
                        writer,
                        "{}",
                        json!({"type": "inbox", "skipped": 0, "cursor": 0, "head": 5, "rows": rows})
                    );
                }
            }));
            // Two waiters ask; a third connection is one this test never made.
            if serving.len() == 2 {
                break;
            }
        }
        for t in serving {
            let _ = t.join();
        }
    })
}

fn scratch(tag: &str) -> PathBuf {
    // A short root: a socket path has a length limit and a Mac's temp dir is a long one.
    let root = match Path::new("/tmp").is_dir() {
        true => PathBuf::from("/tmp"),
        false => std::env::temp_dir(),
    };
    let root = root.join(format!(
        "bos-wait-marks-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 100_000
    ));
    std::fs::create_dir_all(&root).expect("a scratch root");
    root
}

/// One `room-wait` behind a shell of its own, as the plugin runs it: the shell is the parent, so a
/// mark named after the process that waited would be a new one for every run.
fn run(socket: &Path, data: &Path, folder: &Path, attention: &str, timeout: &str) -> (i32, String) {
    let out = letibot_testenv::command("sh")
        .arg("-c")
        .arg(format!(
            "exec \"$0\" room-wait --attention {attention} --timeout {timeout}"
        ))
        .arg(env!("CARGO_BIN_EXE_letibot-mcp"))
        .env("LETIBOT_ROOM_SOCKET", socket)
        .env("XDG_DATA_HOME", data)
        .env(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(data),
        )
        .env_remove("LETIBOT_ROOM_NAME")
        .env_remove(letibot_bridge::rooms::SESSION_ENV)
        .current_dir(folder)
        .output()
        .expect("the waiter runs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
    )
}

fn marks(data: &Path) -> Vec<PathBuf> {
    let mut kept: Vec<PathBuf> = std::fs::read_dir(data.join("letibot").join("waiters"))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    kept.sort();
    kept
}

/// A seat's `to_me` waiter delivered a row, then the same seat asked for
/// `all` and the unaddressed retriage line below it was never seen.
#[test]
fn a_to_me_waiter_does_not_move_the_all_waiters_mark() {
    let root = scratch("attention");
    let socket = root.join("room.sock");
    let data = root.join("data");
    let folder = root.join("work");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    let room = coordinator(&socket);

    let (code, said) = run(&socket, &data, &folder, "to_me", "10s");
    assert_eq!(
        code, 0,
        "the addressed line wakes the `to_me` waiter: {said:?}"
    );
    assert!(said.contains("the retriage of #3013"), "{said}");

    let (code, said) = run(&socket, &data, &folder, "all", "10s");
    assert!(
        said.contains("a retriage line nobody addressed"),
        "the `all` waiter was handed the unaddressed row too: {said:?}"
    );
    assert_eq!(code, 0, "and it woke on it: {said:?}");

    let kept = marks(&data);
    assert_eq!(
        kept.len(),
        2,
        "one mark per seat and attention, not one per seat: {kept:?}"
    );
    let _ = room.join();
    let _ = std::fs::remove_dir_all(&root);
}
