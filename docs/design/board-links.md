# Links on board rows

A board row can name what it is about: a report, a page, a doc, a commit. A report published for a
row gets on the row by itself, and the report's page says which rows link to it.

## The row

`TodoItem.links` (and the wire's `TodoEntry.links`) is a list of `{kind, id?, url?, title?}`. `kind`
is `artifact`, `url`, `doc` or `commit`. The key is absent when the list is empty, so an older
reader and an older store see nothing new. No protocol bump.

`todo_write` takes `links` on an entry of `todos`, `update` and `operator`, and on a child's board
through `target`. Absent keeps the links the row has, a list replaces them, `[]` takes them off.
At most 8 per row. An `artifact` named by `id` alone gets its URL from `[artifacts] public_url`;
without that key the call is refused, because a link nobody can open is not a link.

An operator write from a head that does not know the field cannot drop links: `set_operator` keeps
them for a row that comes back without any.

## The row's id

A row's key is its words. For a command line and a tag that key is too long, so
`tokencore::store::row_id` derives one: `r-` and the first 10 hex digits of the SHA-256 of the
trimmed words. It is computed, never stored. `todo_read`, a seat's `todos` and the head-api's board
rows print it.

Two consequences. A reworded row has a new id: links already on it stay, a later publish must use
the new id. Two boards with a row of the same words share the id, and both rows get the link.

## Published for a row

`artifactd publish --row <id>` stores the tag `row:<id>` on the artifact, and `--tag row:<id>` does
the same on a server that does not know `--row`. The tag is the only record.

letibot reads, artifactd does not call. The process that owns a board is its only writer, so it is
also the one that adds the link: `harnessd` and the bridge each run one thread that reads
`GET /api/artifacts` every minute, and their existing wait sweep puts what it found on matching
rows. A daemon session with no clock armed never sweeps, so a list that moved also rings the sessions;
the wake takes the links and runs no turn for them. Nothing is lost when either side is down: the tag stays, and the next read finds it.

- The link's URL is the one artifactd answers, which is its own `public_url`.
- A link whose tag was removed stays on the row until somebody takes it off.
- A link taken off by hand comes back while the artifact still carries the tag.
- A private artifact is not in the list a reader gets, so it is not linked. Use `todo_write`.

Rejected: artifactd posting to letibot (a second writer of a board, a retry queue, and a write
token on another box); a table of links beside the boards (every reader would have to join it).

## Linked from

`GET /v1/links?kind=artifact&id=<id>` on the head-api answers the rows of this box's boards that
carry the link: `{"rows": [{"row_id", "content", "status", "board"}]}`, `content` cut to the row's
title. It takes an owner's token, or a token whose line says `scope=links:read`. A line with no
`scope=` and no `owner` is refused: row titles are the operator's.

artifactd reads it server-side with `letibot_url` and `letibot_token_file`, and its viewer shows
`linked from: <row title>`. Unset, the line is not shown. Whoever may open the artifact sees the
titles, so on an artifactd that is open to read, set it only if that is acceptable.

## Settings

```toml
[artifacts]                       # the user's leticode.toml
url = "http://192.168.1.163:8788" # what is polled; http only, no TLS in our client
public_url = "https://chat.example.com/artifacts" # links built from an id; default `url`
read_token_file = "~/.config/letibot/artifacts-read-token" # when artifactd wants one
```

No table, no polling.
