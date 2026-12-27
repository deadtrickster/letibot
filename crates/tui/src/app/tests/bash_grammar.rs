//! Which command's output is drawn as code: one file's own text and nothing else. A chain prints
//! errors, logs and a unit file into one payload, and no one grammar reads that.

use super::*;
use rano::style::Palette;

/// The operator's command: four programs, one of which reads a unit file.
const CHAIN: &str = "tr '\\0' '\\n' </proc/4242/environ | grep -E 'WAYLAND|DISPLAY'; \
    systemctl --user show-environment | grep -E 'WAYLAND|DISPLAY'; \
    cat /etc/systemd/system/egpu-rebind.service; \
    systemctl status egpu-rebind.service --no-pager";

const CHAIN_OUT: &str = "\
/bin/bash: line 1: /proc/4242/environ: No such file or directory
DISPLAY=:0
WAYLAND_DISPLAY=wayland-0
[Unit]
Description=Rebind the eGPU after resume
After=suspend.target

[Service]
Type=oneshot
ExecStart=/usr/local/bin/egpu-rebind 0000:04:00.0

[Install]
WantedBy=suspend.target
● egpu-rebind.service - Rebind the eGPU after resume
     Loaded: loaded (/etc/systemd/system/egpu-rebind.service; enabled; preset: enabled)
     Active: inactive (dead) since Sat 2026-12-26 23:14:08 CET; 11h ago
   Main PID: 3817 (code=exited, status=0/SUCCESS)
        CPU: 12ms

Dec 26 23:14:08 xmg1 egpu-rebind[3817]: driver = nvidia, state = bound
Dec 26 23:14:08 xmg1 systemd[1]: Finished egpu-rebind.service - Rebind the eGPU after resume.";

const STATUS_OUT: &str = "\
● egpu-rebind.service - Rebind the eGPU after resume
     Loaded: loaded (/etc/systemd/system/egpu-rebind.service; enabled; preset: enabled)
   Main PID: 3817 (code=exited, status=0/SUCCESS)
[Unit]
driver = nvidia";

const TOML: &str = "[package]\nname = \"egpu\"\nedition = 2024\n";

/// The two spellings of a bash call: the claude engine's `Bash`, which sends a description beside
/// the command, and letibot's own `bash`.
const TOOLS: [&str; 2] = ["Bash", "bash"];

fn arguments(tool: &str, command: &str) -> String {
    if tool == "Bash" {
        serde_json::json!({"command": command, "description": "Look at Cargo.toml and x.rs"})
    } else {
        serde_json::json!({"command": command, "timeout_s": 20})
    }
    .to_string()
}

fn unfolded() -> App {
    let mut a = App::new(RenderConfig {
        width: 140,
        color: true,
        ..RenderConfig::default()
    });
    a.tools = Fold::Open;
    a
}

/// A head with one settled, unfolded call: the assistant row that proposed it and its result row.
fn head(tool: &str, command: &str, payload: &str) -> App {
    let mut a = unfolded();
    let call = TranscriptItem::Assistant {
        text: String::new(),
        tool_calls: vec![letibot_transcript::ToolCall {
            id: "c1".into(),
            name: tool.into(),
            arguments: arguments(tool, command),
        }],
        truncated: false,
    };
    let result = TranscriptItem::ToolResult {
        call_id: "c1".into(),
        name: tool.into(),
        outcome: letibot_transcript::ToolOutcome::Ok,
        payload: payload.into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    };
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    for (seq, id, kind, item) in [
        (2, "a.0", "assistant", call),
        (4, "i1", "tool_result", result),
    ] {
        a.apply(ServerFrame::Event(env(seq, testing::appended(id, kind))));
        a.apply(ServerFrame::Event(env(
            seq + 1,
            SessionEvent::TranscriptContent {
                item_id: id.into(),
                item: Box::new(item),
            },
        )));
    }
    a
}

/// The payload's lines whose row does not carry them as one run with no syntax role.
fn cut_lines<'a>(a: &mut App, payload: &'a str) -> Vec<&'a str> {
    let rows = a.screen(140, 50);
    payload
        .lines()
        .filter(|l| !l.is_empty())
        .filter(|l| {
            // The last match: the header may name what the payload says.
            let row = rows
                .iter()
                .rfind(|r| seen(r).contains(*l))
                .unwrap_or_else(|| panic!("{l:?} is not on the screen: {rows:#?}"));
            let syntax = [
                Role::Keyword,
                Role::StringLit,
                Role::NumberLit,
                Role::TypeName,
            ];
            !row.contains(*l)
                || syntax
                    .iter()
                    .any(|r| row.contains(&Palette::Colour.open(*r)))
        })
        .collect()
}

#[test]
fn a_chained_commands_output_is_drawn_plain() {
    for tool in TOOLS {
        let cut = cut_lines(&mut head(tool, CHAIN, CHAIN_OUT), CHAIN_OUT);
        assert!(cut.is_empty(), "{tool}: coloured as code: {cut:#?}");
    }
}

/// Alone, a status or a journal is a log too, whatever unit its argument names.
#[test]
fn a_status_and_a_journal_are_drawn_plain() {
    for command in [
        "systemctl status egpu-rebind.service --no-pager",
        "journalctl -u egpu-rebind.service -n 20",
        "ssh xmg1 cat /etc/systemd/system/egpu-rebind.service",
    ] {
        for tool in TOOLS {
            let cut = cut_lines(&mut head(tool, command, STATUS_OUT), STATUS_OUT);
            assert!(cut.is_empty(), "{tool} {command}: {cut:#?}");
        }
    }
}

/// The claude engine's description names two other files, and is not what ran.
#[test]
fn one_files_text_is_still_drawn_in_its_grammar() {
    for command in [
        "cat Cargo.toml",
        "head -n 20 Cargo.toml",
        "sed -n '1,20p' Cargo.toml",
        "cd egpu && cat Cargo.toml",
    ] {
        for tool in TOOLS {
            let cut = cut_lines(&mut head(tool, command, TOML), TOML);
            assert!(
                cut.contains(&"name = \"egpu\"") && cut.contains(&"edition = 2024"),
                "{tool} {command}: the keys in TOML's roles, got {cut:?}"
            );
        }
    }
}

/// A `!` line is the person's own bash call: its command is on the row above it.
#[test]
fn a_bang_line_follows_the_same_rule() {
    for (line, payload, plain) in [
        ("! cat Cargo.toml", TOML, false),
        (
            "! cat Cargo.toml; systemctl status egpu-rebind.service",
            CHAIN_OUT,
            true,
        ),
    ] {
        let mut a = unfolded();
        bang_rows(&mut a, 2, "i1", line, payload);
        let cut = cut_lines(&mut a, payload);
        assert_eq!(cut.is_empty(), plain, "{line}: {cut:#?}");
    }
}

/// `TUI_BASH_GRAMMAR_SHOTS=<dir>` writes the frames for `scripts/tui-reflow-png.sh`.
#[test]
fn write_the_bash_grammar_frames() {
    let Some(dir) = std::env::var_os("TUI_BASH_GRAMMAR_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    for (name, command, payload) in [
        ("chain", CHAIN, CHAIN_OUT),
        ("toml", "cat Cargo.toml", TOML),
    ] {
        let rows = head("Bash", command, payload).screen(140, 36);
        std::fs::write(
            dir.join(format!("{name}.html")),
            super::reflow_shot::page(&rows, 140, 36),
        )
        .unwrap();
    }
}
