//! `letibot-mcp web` over stdio, with no provider key on the box: it starts, lists the two
//! web tools, and a `web_search` answers with which providers are unconfigured. No test here
//! leaves this box: the config directory is an empty scratch one, so no key resolves.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// A scratch directory that removes itself.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = letibot_sessionlog::testing::scratch_root()
            .join(format!("letibot-mcp-web-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The server with no key anywhere it could read one: the scratch HOME and XDG directories hold
/// no `providers.toml` and no opencode store, and the key variables are gone.
fn server(dir: &TempDir, args: &[&str]) -> Command {
    let home = dir.0.join("home");
    let config = dir.0.join("config");
    let data = dir.0.join("data");
    for d in [&home, &config, &data] {
        std::fs::create_dir_all(d).expect("scratch dir");
    }
    let mut cmd = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-mcp"));
    cmd.arg("web")
        .args(args)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_DATA_HOME", &data)
        .env(
            "LETIBOT_ROOM_SHORT_DIR",
            letibot_sessionlog::testing::room_short_root(&dir.0),
        )
        .env_remove("BRAVE_API_KEY")
        .env_remove("BRAVE_SEARCH_API_KEY")
        .env_remove("DEEPSEEK_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// Solve the MCP handshake and ask for one `web_search`; the answers come back in order.
#[test]
fn a_web_search_with_no_keys_answers_which_providers_are_unconfigured() {
    let dir = TempDir::new("unconfigured");
    let mut child = server(&dir, &[]).spawn().expect("start letibot-mcp web");
    {
        let stdin = child.stdin.as_mut().expect("stdin is piped");
        for line in [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "web_search", "arguments": { "query": "ledger" } }
            }),
        ] {
            writeln!(stdin, "{line}").expect("write a request");
        }
        stdin.flush().expect("flush");
    }
    // Closing stdin is the client leaving, and the server exits with it.
    child.stdin.take();
    let mut answers: Vec<Value> = Vec::new();
    let out = child.stdout.take().expect("stdout is piped");
    for line in BufReader::new(out).lines() {
        let line = line.expect("read a line");
        assert!(!line.trim().is_empty(), "an empty line on the wire");
        answers.push(serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}")));
    }
    let status = child.wait().expect("wait");
    assert!(status.success(), "the server exited {status}");

    assert_eq!(
        answers.len(),
        3,
        "one answer per request, none per notification: {answers:?}"
    );
    assert_eq!(answers[0]["id"], 1);
    let names: Vec<&str> = answers[1]["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(
        names.contains(&"web_search") && names.contains(&"web_fetch"),
        "{names:?}"
    );
    assert_eq!(names.len(), 2, "no other tool is served: {names:?}");

    let result = &answers[2]["result"];
    assert_eq!(answers[2]["id"], 3, "{answers:?}");
    assert_eq!(result["isError"], true, "{result}");
    let said = result["content"][0]["text"].as_str().unwrap_or_default();
    for provider in ["brave", "deepseek"] {
        assert!(
            said.to_ascii_lowercase().contains(provider),
            "the answer names the provider that is not configured ({provider}): {said}"
        );
    }
}

/// Listening on an address other than loopback without a token is refused before it binds: the
/// bearer is the only thing between the LAN and a tool that fetches for whoever asks.
#[test]
fn listening_without_a_token_file_is_refused() {
    let dir = TempDir::new("no-token");
    let out = server(&dir, &["--listen", "192.0.2.1:8791"])
        .output()
        .expect("run letibot-mcp web");
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--token-file"), "{err}");
}

/// A token file nobody else may read: a mode with a group or other bit is refused, and the
/// refusal says the mode it found.
#[test]
fn a_token_file_others_can_read_is_refused() {
    let dir = TempDir::new("bad-mode");
    let token = dir.0.join("token");
    std::fs::write(&token, "secret-token\n").expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o644)).expect("0644");
    }
    let out = server(
        &dir,
        &[
            "--listen",
            "127.0.0.1:0",
            "--token-file",
            &token.to_string_lossy(),
        ],
    )
    .output()
    .expect("run letibot-mcp web");
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("0600"), "{err}");
    assert!(
        !err.contains("secret-token"),
        "the refusal leaks the token: {err}"
    );
}
