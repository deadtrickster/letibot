# `rano://` — the URL a file link carries

A head draws on a box and is read on another machine. A path on the screen is therefore a link to
a file the reader's machine does not have: `file://lab2x1/home/dead/letibot/crates/tui/src/app.rs`
opens on the laptop, where `lab2x1` does not resolve and the path is not there, in whatever browser
claimed the scheme. So a file link carries `rano://` instead, and the answer to a click is the
editor on the machine that holds the file — like tramp, but rano.

The head emits it; the reader's machine answers it. This file is the contract between the two.

## The grammar

```
rano:// HOST "/" PATH [ ":" LINE [ ":" COL ] ]
```

- **HOST** — the name the reader's `ssh` accepts: a `~/.ssh/config` alias, a short name, an FQDN, or
  `user@host`. The head takes it from `[links] host` in `~/.config/leticode/leticode.toml`, and
  from the first label of `uname -n` when that key is unset. It is a user's key, not a project's:
  a handler is a command runner, and a file a session can write must not choose which host a click
  connects to.
- **PATH** — the absolute path, percent-encoded the way rano's `term::links::uri_path` encodes it:
  every byte that is not `A-Za-z0-9` or one of `/-._~` arrives as `%XX`. A handler decodes those
  bytes back and works with the path, never with the encoding.
- **LINE**, **COL** — 1-based, as rano's own `file:LINE[:COL]` takes them. A link that names no line
  has no colon at all; the head emits a `LINE` and no `COL` today, and a handler that understands
  `COL` costs nothing.

The whole URL is one line and holds no whitespace and no `]`: the encoding covers both, and OSC 8
itself ends at `ST` or `BEL`.

Examples:

```
rano://lab2x1/home/dead/letibot/crates/tui/src/app.rs:120
rano://dead@10.0.0.5/Users/dead/notes/my%20note.md
rano://lab2x1.home.khaprov.com/build/letibot/docs/rano-links.md
```

## What the head does

`crates/tui/src/app/ranolinks.rs`, in the frame's last link pass:

- every `file://` URL the frame carries becomes `rano://HOST/PATH[:LINE]`, the path and the line
  kept byte for byte. A `file://` URL naming another machine keeps *that* machine's name, because
  the file is there and not here.
- every opener carries `id=` — the URL's own hash — so the rows one link was wrapped over are one
  link to the terminal, and a frame redraw does not move a link's id out from under a terminal that
  is tracking it. The closer is unchanged (`ESC ]8;;ST`).
- `https://` is left exactly as it is. An artifact at
  `https://chat.h.khaprov.com/artifacts/a/<id>` is a page, and a browser is the right answer for a
  page; a URL written in the text is a link through rano's `link_urls` and no mapping is involved.

A click inside the head never reaches a handler: this program takes the mouse, so `App::open_link`
reads the URL back to the path (`RanoLinks::local_file`) and opens the editor pane — the same rano
the URL would have started. The handler is for the glass itself: a terminal that opens links on its
own, a link copied out of the frame, a screen read through something other than this head.

## What the reader's handler runs

A `rano://` URL opens the file in rano on HOST, at LINE. On the Mac that is a new Ghostty window
running one command:

```
ssh -t HOST rano '<PATH>:<LINE>'
```

- `-t` because rano is a full-screen editor and needs a terminal on the far side.
- The path is **single-quoted as one argument to the remote shell**: a path with a space, a `(` or a
  `'` must open the file it names and not run a word of it. A `'` in the path becomes `'\''`. The
  handler passes the decoded path, and nothing else of the URL, to that command.
- With no LINE, the argument is the bare `'<PATH>'`.
- HOST is used as the URL carries it — it is already the reader's own `ssh` name, and the handler
  must not rewrite it.

A `rano --server` listening on HOST takes the file: `ssh -t HOST rano <path>` is the client form
rano answers there, so a running editor opens the buffer and no second editor starts. With no
server, the new window's `rano` is the editor. Both are the answer the link asks for; the handler
does not have to know which it got.

Registering the scheme with macOS — the `CFBundleURLTypes` entry, the app that owns it, and the
Ghostty invocation — is the Mac's own work and not this contract's. What this contract asks of it is
one thing: `rano://HOST/PATH[:LINE]` in, one new window running the command above out, and no shell
word of the path left unquoted.
