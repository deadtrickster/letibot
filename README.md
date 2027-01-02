# letibot

A local-first coding-agent harness. `harnessd` owns the sessions, the hash-chained ledger, the
model connection and the permission gate; a head attaches over a unix socket, so closing the
terminal mid-turn does not stop the turn.

![letibot's TUI, mid-turn](docs/screenshot.jpg)

## Why it exists

Most of what a coding agent does is invisible: what the model was told, what a tool call was allowed
to do and on whose word, what compaction threw away. letibot makes those facts visible, and makes
each of them a decision somebody took.

- A tool call is checked before it runs, and what the gate was shown is stored with the decision.
- Context is summarised in levels, and each level says what it cost and what it dropped.
- The wire carries facts, not summaries of facts, so a head attaching to a session hours into a run
  draws it correctly.

## What it does

- Local models through llama.cpp, or DeepSeek, GLM and Grok, per session and per subagent.
- Subagents as real sessions: attachable, steerable mid-run, each in its own git worktree or a
  firecode VM.
- A merge queue: a finished branch is reviewed by a gatekeeper that never sees the author's report,
  rebased onto the target's tip, run through the repository's own gate, then landed.
- Background jobs and monitors that settle into the conversation; `!cmd` for a shell line, `!term`
  for a terminal pane that survives detaching, `ctrl-e` for an editor pane.

## Quickstart

```sh
curl -fsSL https://raw.githubusercontent.com/deadtrickster/letibot/main/install.sh | sh
letibot
```

The default install is cloud-only - DeepSeek, GLM, Grok or any OpenAI-compatible endpoint, no
llama.cpp linked. `LETIBOT_LOCAL=1 sh install.sh` adds local models, `install.sh --plan` says which
build this machine gets. Nothing answers a turn until a model is reachable: the first message opens
the `/models` chooser. A cloud key is saved mode 0600, never in the session log.
[docs/install.md](docs/install.md) covers the archive, the host library it expects and the source
build (Rust 1.98).

From Claude Code the `leticode` plugin carries the bridge - MCP tools, channel, room waiter and
skills ([claude-plugin/](claude-plugin/README.md)):

```text
/plugin install leticode --marketplace deadtrickster/letibot
```

Channel events need `claude --dangerously-load-development-channels plugin:leticode@leticode`,
since custom channels are not on Claude Code's allowlist; without the flag the tools and the waiter
work. `letibot-acp` is an Agent Client Protocol agent on stdio, so Zed and Neovim hold a letibot
session whose turns outlive the editor ([docs/acp.md](docs/acp.md)).

## Supported, and not

Supported: Linux (x86_64, aarch64) and macOS on Apple silicon, one person's box, with llama.cpp
locally or a cloud provider.

Not supported: musl - the published binaries are glibc - a Windows host, several users sharing one
daemon, and any model inside the archive. On macOS there is no namespace boundary, so the confined
seats (`runner`, `coder`) refuse to start and the default `leticode` seat runs on the host
([docs/firecode-on-macos.md](docs/firecode-on-macos.md)).

## Documentation

[docs/STATUS.md](docs/STATUS.md) says what works and what is broken,
[docs/design-brief.md](docs/design-brief.md) is the thesis. The gate and the socket behind it:
[docs/boundary-and-adjudication.md](docs/boundary-and-adjudication.md),
[docs/socket.md](docs/socket.md). The merge gate: [docs/gate.md](docs/gate.md) and
[AGENTS.md](AGENTS.md). Also [docs/compaction.md](docs/compaction.md),
[docs/closed-loop.md](docs/closed-loop.md), [docs/skills.md](docs/skills.md),
[docs/providers.md](docs/providers.md), [docs/room.md](docs/room.md),
[docs/plugins-plan.md](docs/plugins-plan.md), [docs/cookbook.md](docs/cookbook.md),
[docs/remote-hosts.md](docs/remote-hosts.md),
[docs/github-reviewer.md](docs/github-reviewer.md).

## Licence

Apache-2.0. `crates/ui` contains material ported from upstream projects; see `NOTICE` for the
attribution and for the files that carry modification notices.
