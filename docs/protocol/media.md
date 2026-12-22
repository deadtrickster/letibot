# Media

What a call made that is not text, and how its bytes reach a client. The rule in one line: the fence
names the item, the route brings the bytes, and no byte of media ever rides a completion.

## Why not inline

IS, and it is stated in the code and the docs: a base64 picture written into a completion goes
through every renderer, every log line and every scrollback between the daemon and the browser, and
the session's row already holds it once (`docs/remote-control.md:559-561`). So the fence carries no
byte and no path (`head_api.rs:130-139`).

## The fence

IS. One `letibot-media` fence right after the tool fence of the call that made it, in call order
(`docs/remote-control.md:548-556`, builder `head_api/media.rs:207-222`). **At most one item per call**:
the row's own media wins over the file the arguments name, because for a `read` of a PNG both speak of
the same bytes and two cards for one picture is one card too many - the list is there so a call that
grows a second output needs no new contract, only a second slot (`media.rs:115-121`):

```json
{"version":1,"call_id":"call_…","items":[{"id":"m-3f1a2b4c5d6e7f8091a2b3c4","kind":"image",
 "mime":"image/png","name":"shot.png","bytes":18412,"width":1024,"height":768}]}
```

| key | rule | cite |
|---|---|---|
| `kind` | `image`, `model`, `video` or `file` | `docs/remote-control.md:564` |
| `mime` | the type the row sniffed from the bytes, or, for a file the call only named, the type its extension claims | `docs/remote-control.md:565-566` |
| `name` | the file's own name and **never its path**: a completion is readable by every token that may chat, and the workspace layout is not a fact for it | `docs/remote-control.md:566-568` |
| `bytes` | the file's size; **absent when it could not be measured, and absent is not 0** | `docs/remote-control.md:569-570` |
| `width`, `height` | a picture's pixels, and only a picture's; a model has none to claim | `docs/remote-control.md:571` |
| `id` | `m-` and the first 24 hex characters of a SHA-256 over the domain-separation line, the session id, the call id and the item's slot. Not a path, carries none of one, and it is another string in every session | `docs/remote-control.md:575-577`, `media.rs:98-113` |

The fallback line says the same in one line:
`> media: shot.png - image image/png, 1024×768, 17 KiB` (`docs/remote-control.md:572`).

### Where an item comes from

IS, in this order (`docs/remote-control.md:574-583`):

1. the bytes the call's row carries in its own `media` field, which is what `read`, `screen` and an
   attached file put there (a picture or a PDF);
2. when the row carries none, the file the call's **arguments** name whose extension is one of the
   media kinds.

A model or a video is never in the row's `media`: that field rides the model's multimodal payload, so
a CAD server's STL reaches the session as a path and nothing else, and the path in the arguments is
all the session keeps (the same rule the TUI's viewer follows, `docs/media-viewer.md`, cited at
`docs/remote-control.md:577-582`). A name whose extension is none of them makes **no item at all**:
the tool fence already names that file, and its diff (`docs/remote-control.md:577-578`). A call that
did not end `ok` makes none (`fixtures/head_api/README.md`).

## The byte route

IS. `GET /v1/sessions/{model}/media/{id}` (`head_api.rs:3056-3068`), owner-only like every route
under `/v1/sessions/`. This is the one answer that is not JSON, so no golden can hold it
(`fixtures/head_api/README.md`, formats).

The response is the file as it is, with the item's own `Content-Type`, a `Content-Length`,
`Cache-Control: no-store` and an `inline` `Content-Disposition` carrying its name
(`docs/remote-control.md:585-589`). A PNG comes back as a PNG.

| case | answer | cite |
|---|---|---|
| the row's own media | answered out of the row, so it does not depend on the file still being there | `docs/remote-control.md:591` |
| a file that resolves outside the session's workspace (an absolute path that is not under it, a `..` that walks out, a symlink that points there) | `403 outside_workspace`, and it is **not read at all**; the refusal does not echo the path | `docs/remote-control.md:592-595`, `media.rs:242`, `fixtures/media-403-outside.json` |
| a file over **64 MiB** (`MAX_MEDIA_BYTES`) | `413 too_large` naming both numbers; the cap is the file's size at that moment, not what the fence measured | `docs/remote-control.md:596-598`, `media.rs:243`, `fixtures/media-413-too-large.json` |
| an id the session's rows hold no media for | `404 no_media`: the id is re-derived from those rows rather than kept in a table, so another session's id is simply not here | `docs/remote-control.md:599-601`, `media.rs:180-206`, `fixtures/media-404-no-media.json` |
| a file the fence named that is gone | `404 no_media` | `docs/remote-control.md:596-598` |
| a workspace or file that could not be read at all | `502 no_media` | `media.rs:244` |
| a model no exposed session answers to | `404 no_session` | `docs/remote-control.md:601` |
| a daemon that will not answer the read | `502 no_daemon` | `docs/remote-control.md:601` |

The fence still names a file that lives outside the workspace: naming what the tool touched is the
fence's job, and holding the boundary is the route's (`docs/remote-control.md:595-596`).

## The id is derived, not issued

IS. There is no media table. `id` is `m-` and the first 12 bytes, hex, of a SHA-256 over
`"letibot-media v1\n"`, the session id, `"\n"`, the call id, `"\n"` and the item's slot
(`media.rs:98-113`), and the route recomputes it from the session's rows to find the item
(`docs/remote-control.md:575-577`, `:599-601`, `media.rs:180-206`). So the golden's id is
`m-` plus 24 hex characters. Three properties follow, and a client should rely on all three:

* an id is not a path and leaks none;
* the same id in another session is not a route: it resolves to nothing;
* a media item exists exactly as long as the session's rows hold the call that made it, which means a
  compaction that drops the row drops the id.

The golden placeholder is `m-<media_id>` because the hash is over the session id and so is another
string on every run; a mock must build it, not replay it (`fixtures/head_api/README.md`,
`crates/bridge/tests/support/golden.rs:66-70`).

## PROPOSED

1. **A scope for the bytes.** `GET …/media/{id}` today is gated by the same owner bit as everything
   under `/v1/sessions/`, and by the session's own exposure. PROPOSED: `sessions:read` covers the
   fence, and the bytes additionally need `media:read`, because a picture a tool read is often the
   most sensitive thing in the turn. It is a **narrowing** of `sessions:read`, not a new door: the
   route can never reach a session the token may not address. `auth.md` puts it in the table;
   `OPEN-QUESTIONS.md` Q13.
2. **Range requests.** A phone app showing a video wants `Accept-Ranges` and `206`. The route answers
   the whole file today. This is a pure addition: no key changes, no fence changes.
   `OPEN-QUESTIONS.md` Q14.
3. **A thumbnail route.** `…/media/{id}?width=N` or `…/thumbs/{id}` for a grid. PROPOSED only as a
   placeholder for the decision it hides: whether head-api is allowed to transcode, or whether it
   serves only what the session holds. `OPEN-QUESTIONS.md` Q14.
4. **A cap the client can see.** The 64 MiB cap is in the docs and in the refusal. PROPOSED: the
   media fence carries `available: true|false` for an item the route will refuse, so a client does
   not draw a broken image for a file it cannot fetch. Additive to v1; no version move needed.
