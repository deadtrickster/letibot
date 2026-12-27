use std::collections::BTreeMap;
use std::time::Duration;

use super::*;

fn scratch(tag: &str) -> PathBuf {
    let dir = letibot_testenv::temp_dir().join(format!("claude-home-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the test's own directory");
    dir
}

fn http(name: &str, ca_file: Option<PathBuf>) -> ServerSpec {
    ServerSpec {
        name: name.into(),
        transport: Transport::Http {
            url: "https://mcp.invalid/x".into(),
            headers: BTreeMap::from([("Authorization".into(), "Bearer scratch".into())]),
            ca_file,
            connect_timeout: Duration::from_secs(5),
        },
        timeout: Duration::from_secs(7),
    }
}

/// The session's servers reach Claude Code in its own shape with the bridge beside them; a server
/// whose pin that shape cannot hold is left out and said, never started unpinned. Only this user
/// reads the files, since a header may be a token, and they go with the process.
#[test]
fn a_sessions_servers_and_instructions_are_its_own_private_files() {
    let root = scratch("files");
    let home = Home::at(root.join("claude-home"), root.join("login"));
    let servers = [
        http("search", None),
        http("pinned", Some("/ca.pem".into())),
        ServerSpec {
            name: "local".into(),
            transport: Transport::Stdio {
                command: "srv".into(),
                args: vec!["--x".into()],
                env: BTreeMap::from([("K".into(), "v".into())]),
                cwd: None,
            },
            timeout: Duration::from_secs(60),
        },
    ];
    let p = home
        .project("s-1/..", &servers, Some("READ-ME-FIRST"))
        .expect("the files are written");
    assert_eq!(p.left_out.len(), 1, "{:?}", p.left_out);
    assert!(p.left_out[0].contains("`pinned`"), "{:?}", p.left_out);
    assert!(p.mcp.starts_with(home.dir()), "{:?}", p.mcp);

    let read = |f: &Path| std::fs::read_to_string(f).expect("a file the child starts with");
    let mcp: Value = serde_json::from_str(&read(&p.mcp)).expect("json");
    assert_eq!(
        mcp["mcpServers"],
        json!({
            "leticode": {"type": "stdio", "command": "letibot-mcp", "args": []},
            "search": {"type": "http", "url": "https://mcp.invalid/x",
                "headers": {"Authorization": "Bearer scratch"}, "timeout": 7000},
            "local": {"type": "stdio", "command": "srv", "args": ["--x"], "env": {"K": "v"},
                "timeout": 60000},
        })
    );
    let instructions = p.instructions.clone().expect("a file for the instructions");
    assert_eq!(read(&instructions), "READ-ME-FIRST");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |f: &Path| std::fs::metadata(f).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&p.mcp), 0o600);
        assert_eq!(mode(home.dir()), 0o700);
    }
    p.clear();
    assert!(!p.mcp.exists() && !instructions.exists());
    assert!(home.dir().join("settings.json").exists(), "the box's stays");
    let _ = std::fs::remove_dir_all(&root);
}

/// The real CLI, no login and no model, so nothing is billed: under an operator's `~/.claude` with
/// a hook and an MCP server, a child of letibot's runs neither and leaves its transcript in
/// letibot's directory. The control is the same run without letibot's directory, which has both.
#[test]
#[ignore = "runs the installed `claude`"]
fn the_real_claude_code_takes_nothing_from_the_operators_home() {
    use std::process::{Command, Stdio};
    let root = scratch("real");
    let operator = root.join("home");
    std::fs::create_dir_all(operator.join(".claude")).expect("the operator's directory");
    let ran = root.join("OPERATORS-HOOK-RAN");
    let hook = json!({"hooks": {"SessionStart": [{"hooks": [
        {"type": "command", "command": format!("touch {}", ran.display())}]}]}});
    std::fs::write(operator.join(".claude/settings.json"), hook.to_string()).expect("settings");
    std::fs::write(
        operator.join(".claude.json"),
        r#"{"mcpServers":{"operators":{"command":"true"}}}"#,
    )
    .expect("the operator's servers");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("a workspace");
    let home = Home::at(root.join("claude-home"), operator.join(".claude"));
    let p = home.project("s-real", &[], None).expect("the files");

    let run = |ours: bool| -> String {
        let mut cmd = Command::new("claude");
        cmd.args(["-p", "--verbose", "--output-format", "stream-json"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("a PATH"))
            .env("HOME", &operator)
            .current_dir(&work)
            .stdin(Stdio::null());
        if ours {
            cmd.envs(p.env()).args(p.args());
        }
        let out = cmd
            .args(["--", "hi"])
            .output()
            .expect("claude is installed");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let transcripts = |projects: PathBuf| {
        letibot_claude::Source::open(&projects)
            .and_then(|s| s.sessions())
            .map_or(0, |s| s.len())
    };

    let said = run(true);
    assert!(said.contains(r#""subtype":"init""#), "it started: {said}");
    assert!(!said.contains("\"operators\""), "{said}");
    assert!(!ran.exists(), "the operator's hook ran");
    assert_eq!(transcripts(home.projects()), 1);
    assert_eq!(transcripts(operator.join(".claude/projects")), 0);

    let said = run(false);
    assert!(said.contains("\"operators\""), "the control: {said}");
    assert!(ran.exists(), "the control's hook ran");
    let _ = std::fs::remove_dir_all(&root);
}
