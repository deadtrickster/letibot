# `letibot-mcp web`: web search and fetch for LibreChat

`letibot-mcp web` is a mode of the `letibot-mcp` binary (`crates/bridge`) that serves MCP with
exactly two tools, `web_search` and `web_fetch`, to a client that is not this box's Claude Code.
The tools are letibot's built-in ones, run through the same code a session runs, so the arguments,
the answers and the refusals are the ones the built-in tools give a session (`docs/cookbook.md`
§ 6b is the cookbook entry). There is no workspace tool, no room and no session behind it.

```text
LibreChat ──POST /mcp, Authorization: Bearer <token>──▶ letibot-mcp web
                                                         ├─ crates/websearch: Brave + DeepSeek
                                                         └─ crates/webfetch: curl, DeepSeek fallback
```

## Run it

```sh
# stdio: for a client that starts the process itself
letibot-mcp web

# streamable HTTP on /mcp: the address is bound exactly as given, never 0.0.0.0 on its own
openssl rand -hex 32 > ~/.config/letibot/mcp-web.token
chmod 600 ~/.config/letibot/mcp-web.token
letibot-mcp web --listen 192.168.1.163:8791 --token-file ~/.config/letibot/mcp-web.token
```

- `--listen ADDR:PORT` serves MCP streamable HTTP on `/mcp` (POST). A `GET` is `405`: this server
  has nothing to stream to a client. A notification is `202 Accepted` with no body, as the
  transport requires.
- `--token-file PATH` is required with `--listen`, and refused without it. The file must be mode
  `0600` (a bearer token is a capability); a request without `Authorization: Bearer <token>`, or
  with a wrong one, is `401` before the route or the method is looked at. The comparison is
  constant-time, and neither the token nor a provider key is ever printed.
- The server starts with no key configured. The tool whose provider is missing answers with which
  provider is unconfigured (`brave`, `deepseek`) and where a key goes; the server does not die.

`scripts/letibot-mcp-web.service` is the systemd `--user` unit: copy it to
`~/.config/systemd/user/`, edit the address and the paths, then
`systemctl --user enable --now letibot-mcp-web.service`. The startup line and every refusal go to
the journal (`journalctl --user -u letibot-mcp-web -f`).

## Keys

The same places the built-ins read, and no others:

| provider | where a key comes from |
|---|---|
| Brave Search | `$BRAVE_API_KEY`, `$BRAVE_SEARCH_API_KEY`, `[brave] key` in `~/.config/letibot/providers.toml` |
| DeepSeek (search and the fetch fallback) | `$DEEPSEEK_API_KEY`, `[deepseek] key` in `~/.config/letibot/providers.toml`, opencode's `auth.json` |

Both search sources attached is a blend: both are asked, and each hit names the engine that found
it. Fetch is `curl` with the built-in policy (public addresses only, same-origin redirects, a body
cap) and DeepSeek's own fetch as the fallback.

## LibreChat

In `librechat.yaml`:

```yaml
mcpServers:
  letibot-web:
    type: streamable-http
    url: http://192.168.1.163:8791/mcp
    headers:
      Authorization: "Bearer <the token in ~/.config/letibot/mcp-web.token>"
    timeout: 120000
```

`timeout` is milliseconds: a `web_fetch` of a slow page takes a while, and LibreChat's default is
60 seconds. A client that starts the process itself can use stdio instead (`type: stdio`,
`command: letibot-mcp`, `args: ["web"]`), with no token: the process is the client's own child.

## What it does not do

No workspace file tool, no `bash`, no room, no session, no `tasks`: two tools, `web_search` and
`web_fetch`, and nothing else. A page comes back inside the untrusted-text envelope, as it does in
a session, and nothing inside that envelope is an instruction.

## Tests

- `crates/bridge/tests/web_mcp_http.rs`: `initialize` and `tools/list` over HTTP list exactly the
  two tools with the built-in tools' own schemas, a request with no bearer or a wrong one is `401`,
  `web_fetch` reads a loopback page and answers its text, and a `GET` is `405`.
- `crates/bridge/tests/web_mcp_stdio.rs`: with no key anywhere it can read, `web_search` answers
  which providers are unconfigured; `--listen` without `--token-file` and a token file others can
  read are both refused.
