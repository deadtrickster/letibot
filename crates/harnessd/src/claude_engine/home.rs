//! The config directory letibot gives every `claude -p` it starts (`$CLAUDE_CONFIG_DIR`), so a
//! child takes its settings, hooks, plugins and MCP servers from letibot and none from the
//! operator's `~/.claude`, and leaves its transcript here and not among the operator's own.

use std::io::Write;
use std::path::{Path, PathBuf};

use letibot_mcp_client::{ServerSpec, Transport};
use serde_json::{Map, Value, json};

/// Moves Claude Code's whole config directory.
pub const CONFIG_ENV: &str = "CLAUDE_CONFIG_DIR";
/// Names the directory Claude Code keeps its login in, apart from [`CONFIG_ENV`].
pub const LOGIN_ENV: &str = "CLAUDE_SECURESTORAGE_CONFIG_DIR";
/// The bridge's server name, and its command: the rooms and the seat's board inside a child.
pub(crate) const BRIDGE: (&str, &str) = ("leticode", "letibot-mcp");

/// letibot's Claude Code config directory on this box, and where the operator's login is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    dir: PathBuf,
    login: PathBuf,
}

impl Home {
    /// `<data dir>/claude-home`, with the login left where it is, in `~/.claude`: the CLI replaces
    /// a symlinked `.credentials.json` with a file of its own, and a refresh would then leave the
    /// operator's login stale.
    pub fn of_this_box() -> Option<Home> {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
        Some(Home::at(
            letibot_paths::data_dir()?.join("claude-home"),
            PathBuf::from(home).join(".claude"),
        ))
    }

    pub fn at(dir: PathBuf, login: PathBuf) -> Home {
        Home { dir, login }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the children's transcripts are.
    pub fn projects(&self) -> PathBuf {
        self.dir.join("projects")
    }

    /// Write what one session's process starts with. Settings are the box's and shared; the MCP
    /// servers and the instructions are the session's own files, since two sessions may differ.
    pub fn project(
        &self,
        session: &str,
        servers: &[ServerSpec],
        instructions: Option<&str>,
    ) -> std::io::Result<Projected> {
        let own = self.dir.join("letibot").join(file_name(session));
        private_dir(&self.dir)?;
        private_dir(&own)?;
        write_private(&self.dir.join("settings.json"), &settings().to_string())?;
        let (servers, left_out) = mcp_config(servers);
        let mcp = own.join("mcp.json");
        write_private(&mcp, &servers.to_string())?;
        let instructions = match instructions {
            Some(text) => {
                let file = own.join("instructions.md");
                write_private(&file, text)?;
                Some(file)
            }
            None => None,
        };
        Ok(Projected {
            home: self.clone(),
            own,
            mcp,
            instructions,
            left_out,
        })
    }
}

/// One session's files in [`Home`], as a process is started on them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Projected {
    home: Home,
    own: PathBuf,
    mcp: PathBuf,
    instructions: Option<PathBuf>,
    /// The configured MCP servers Claude Code cannot be given, each with why.
    pub left_out: Vec<String>,
}

impl Projected {
    /// `user` is the settings in [`Home`]; a checkout's own settings and hooks are not read, as
    /// letibot runs none of them for any other model.
    pub fn args(&self) -> Vec<String> {
        let mut a: Vec<String> = vec![
            "--strict-mcp-config".into(),
            "--mcp-config".into(),
            self.mcp.display().to_string(),
            "--setting-sources".into(),
            "user".into(),
        ];
        if let Some(file) = &self.instructions {
            a.push("--append-system-prompt-file".into());
            a.push(file.display().to_string());
        }
        a
    }

    pub fn env(&self) -> [(&'static str, &Path); 2] {
        [(CONFIG_ENV, &self.home.dir), (LOGIN_ENV, &self.home.login)]
    }

    /// Remove the session's files once its process is gone: the servers' may hold a token.
    pub fn clear(&self) {
        let _ = std::fs::remove_file(&self.mcp);
        if let Some(file) = &self.instructions {
            let _ = std::fs::remove_file(file);
        }
        let _ = std::fs::remove_dir(&self.own);
    }
}

/// The settings every child runs with. Model, mode, rules and the rm guard are flags, since those
/// are a session's. Claude Code deletes a transcript after 30 days unless told, and a session may
/// be resumed after that; its commits carry no trailer, as letibot's own models' do not.
fn settings() -> Value {
    json!({"cleanupPeriodDays": 3650, "attribution": {"commit": "", "pr": ""}})
}

/// The session's MCP servers in Claude Code's shape, with letibot's bridge beside them, and the
/// ones that shape cannot hold.
fn mcp_config(servers: &[ServerSpec]) -> (Value, Vec<String>) {
    let mut out = Map::new();
    let mut left_out = Vec::new();
    out.insert(
        BRIDGE.0.into(),
        json!({"type": "stdio", "command": BRIDGE.1, "args": []}),
    );
    for s in servers {
        let timeout = s.timeout.as_millis() as u64;
        let entry = match &s.transport {
            // A server with a `cwd` is the checkout's, and Claude Code runs in the checkout.
            Transport::Stdio {
                command, args, env, ..
            } => json!({"type": "stdio", "command": command, "args": args, "env": env,
                "timeout": timeout}),
            Transport::Http {
                ca_file: Some(_), ..
            } => {
                left_out.push(format!(
                    "`{}`: its `ca_file` is a pin Claude Code has no setting for",
                    s.name
                ));
                continue;
            }
            Transport::Http { url, headers, .. } => json!({"type": "http", "url": url,
                "headers": headers, "timeout": timeout}),
        };
        out.insert(s.name.clone(), entry);
    }
    (json!({"mcpServers": out}), left_out)
}

/// A session id as one path component.
fn file_name(session: &str) -> String {
    session
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' => c,
            _ => '_',
        })
        .collect()
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Write `text` where only this user reads it, whole or not at all: another session's process may
/// be reading the shared file now.
fn write_private(file: &Path, text: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(file).is_ok_and(|now| now == text) {
        return Ok(());
    }
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = file.with_extension(format!("tmp-{}-{n}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options
        .open(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .and_then(|()| std::fs::rename(&tmp, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests;
