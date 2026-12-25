# The leticode plugin for Claude Code

One installable plugin around the leticode bridge (`crates/bridge`, `docs/claude-code-bridge.md`).
It replaces two things a seat used to need: `claude mcp add` for every project, and a shell alias
around `claude` that registered the server by hand.

It carries eleven pieces:

| piece | what it is |
|---|---|
| the MCP server `leticode` | `letibot-mcp` from `PATH` — the session tools, the room tools and the seat's todo board |
| the guide | the server's `instructions`: one page on how a seat behaves, handed at `initialize`. A tool's description is one line, because the rules are here |
| the documents | three MCP resources read on demand: `letibot://rooms`, `letibot://peering` and `letibot://leticode` |
| the channel | `capabilities.experimental["claude/channel"]`, which the server declares; each turn end, ask, failure and provider trouble of a held session is pushed as `notifications/claude/channel` |
| the room waiter | a plugin monitor: `letibot-mcp room-wait --attention to_me` in a loop, so a message for this seat reaches the session without the channel flag — and the loop sleeps an hour when the waiter answers 40, which means the channel has it covered |
| the todo nag | a plugin monitor: `letibot-mcp todo-wait` in a loop, so the seat's plan check reaches the session without the channel flag |
| the `leticode` skill | brief a child, wait for it, read it, answer its asks, stop or collect it |
| the `room-waiter` skill | what arrives, and the waiter that wakes the session; the rules are the guide's |
| the `send-to-letibot` skill | get a page behind a bot check from the operator's browser: one card naming the URL, then the dm with the page attached |
| the `/leticode:nick` command | `commands/nick.md`: take the label this seat is drawn by in the rooms (`room_nick`). The label is display; the seat's id, `<host>/cc-<Claude Code session id>`, is what a wait and an ask key on |
| the panes | `hooks/register.tsx`, beside the chat: the packages this bridge holds (`/packages`; click a name to follow its transcript), remote runs from `rrun` (`/runs`), and this seat's todo board (`/leticode-todos`) |

## Install

In a Claude Code session:

```text
/plugin install leticode --marketplace deadtrickster/letibot
```

That is one line, and it adds the marketplace too (Claude Code 2.1.275 or later). The long form,
if you prefer to add the marketplace first, is `/plugin marketplace add deadtrickster/letibot` and
then `/plugin install leticode@leticode`. From a checkout, `/plugin marketplace add ./` inside it
does the same against the working tree.

`install.sh` puts `letibot-mcp` in `~/.local/bin` with the daemon and the head, so the server the
plugin names is on `PATH` already; Claude Code must be started with that directory on its `PATH`
for both the server and the waiter. `install.sh` then runs `scripts/claude-plugin-sync.sh` for you,
which is the next section.

## Getting a change onto a box

**The version in `.claude-plugin/plugin.json` is the cache key, and a version a box already holds
is never refreshed.** Claude Code copies the plugin into
`~/.claude/plugins/cache/leticode/leticode/<version>/` and loads *that* folder. Measured on 2.1.335:
at the version already installed, `claude plugin update` answers `nothing to update` and leaves the
folder's bytes alone, and `claude plugin install` answers `it loads in place from <folder>`; only a
**different** version copies the folder afresh, and `plugin list` follows the source folder while
the record still points at the stale copy. So a landing that changed a pane or a monitor without a
version bump reached nobody (R400's pane fix sat on lab2x1 for eleven days this way).

The version is therefore the workspace's version **plus a stamp of this directory's content** —
`0.7.2+<10 hex>`, as `scripts/claude-plugin-sync.sh` computes it, writes it, and does the sync:

```sh
sh scripts/claude-plugin-sync.sh --write-version   # on the branch, when you changed claude-plugin/
sh scripts/claude-plugin-sync.sh                   # on a box, after an rsync of the checkout
sh scripts/claude-plugin-sync.sh --check           # verify only: is the loaded copy this copy?
```

The stamp covers every file in `claude-plugin/` except the manifest, so a version bump never looks
stale, and an edit to `hooks/register.tsx` or a monitor moves it. **`tests/claude-plugin.sh` is red
when the manifest lags the content**, so forgetting `--write-version` is caught by the gate rather
than discovered on a box.

The sync asks Claude Code for the refresh (`marketplace update`, then `plugin update … -y`) and then
**verifies what the record points at**: a stale path is named, with both stamps and the command that
would have moved it. It never copies files into `~/.claude` itself. A box whose `leticode`
marketplace is registered somewhere other than this checkout is refused by name, with the
`marketplace remove` / `marketplace add` pair that fixes it; a box with no Claude Code is skipped,
because there is nothing to be stale.

## The flag, until the channel is allowlisted

**The plugin does not make the channel work on its own.** Custom channels are not on Claude Code's
approved allowlist — `claude-plugins-official`, or an organisation's own
`allowedChannelPlugins` — so a channel that publishes to this repository still has to be started
with the development flag, in an interactive session:

```text
claude --dangerously-load-development-channels plugin:leticode@leticode
```

`--channels plugin:leticode@leticode` is the form the flag becomes once it is allowlisted. Without
either, Claude Code drops the notifications silently and the tools still work: the room waiter
still wakes the session, and `letibot-mcp wait <worktree> <session> --until attention` is the
per-session wake as a background command.

A bare `claude mcp add` registration of the same server is bypassed with
`--dangerously-load-development-channels server:leticode` — the server name, for the case where
the plugin is not what registered it.

## The todo nag is a monitor, not a push

The seat's plan check — the `[todo check]` notice a session gets when it has stopped moving its
board — reaches the session the same way the room waiter does: the plugin's `todo-nag` monitor runs

```text
while :; do letibot-mcp todo-wait --timeout 1h || sleep 10; sleep 2; done
```

The bridge's own clock decides when the check is due, because the seat's idleness is what arms it;
the monitor only waits for that decision and prints the notice, which ends the command and wakes
the session. It needs no flag and no idle session. **The flag is `plugin:leticode@leticode`** — the
plugin's server is registered under that name, and `--dangerously-load-development-channels
server:leticode` names a server a bare `claude mcp add` made, which is not the plugin's; a session
started with that spelling, or with none, has every `notifications/claude/channel` frame dropped
silently. A nag is delivered once either way: while a `todo-wait` holds the seat the bridge writes
the notice for it and does not also push the frame.

## Permission relay, off by default

The bridge can relay this session's own permission prompts — the tool approvals you would answer at
the Claude Code terminal — to the operator as one room DM, and take `yes <id>` / `no <id>` back
(`docs/claude-code-bridge.md` § *Permission relay*). It is off until you ask for it, because
declaring the capability is a promise that a verdict will be answered:

```toml
# ~/.config/letibot/leticode.toml
[bridge]
permission_relay = true
```

Two things then have to hold for it to work at all: **the session must be started with a channel
flag** — `claude --dangerously-load-development-channels plugin:leticode@leticode` above, or
`--dangerously-load-development-channels server:leticode` where a bare `claude mcp add` registered
the server — and the room coordinator must be up. Without the flag Claude Code never sends a
prompt, and the terminal dialog is the only door, as it was. That dialog stays open either way:
whichever answer comes first wins, and an id older than 30 minutes is forgotten rather than
answered.

## What it does not do

- **Trust and MCP consent dialogs.** The relay covers tool approvals (`Bash`, `Write`, `Edit`);
  Claude Code does not relay the others.
- **Non-interactive sessions.** Plugin monitors do not start with `-p`, and the development flag
  is ignored there, so a headless run gets the tools and neither push.
- **The queue.** `leticode_queue`, `leticode_submit` and `wait-queue` (B5) are not built; land a
  child's branch the way the operator does.

## Checking a change to this directory

```sh
sh scripts/claude-plugin-sync.sh --write-version   # stamp the content into the version
claude plugin validate ./claude-plugin             # the manifest, its paths, and the MCP entry
sh tests/claude-plugin.sh                          # what can be checked without Claude Code
```

`tests/claude-plugin.sh` walks the two JSON files, the skills, `install.sh --help` and the
README, checks that the manifest carries this content's stamp, and runs in `cargo test` beside the
other shell suites (`crates/tools/tests/shell_suites.rs`). A change here that does not run
`--write-version` is red there.
