# Media

What a call made that is not text, and how its bytes reach a client. The rule in one line: the fence
names the item, the route brings the bytes, and no byte of media ever rides a completion.

## Why not inline

IS: a base64 picture written into a completion goes
through every renderer, every log line and every scrollback between the daemon and the browser, and
the session's row already holds it once. So the fence carries no byte and no path. Names below without
a path are items of `crates/bridge/src/head_api/media.rs`.

## The fence

IS. One `letibot-media` fence right after the tool fence of the call that made it, in call order
(`::block`). It is opt-in: a request that names `letibot-media` in `letibot.fences` gets it, and any
other chat gets the fallback line alone, with no fence and no id (`::plain`). **At most one item per
call**: the row's own media wins over the file the arguments name, because for a `read` of a PNG
both speak of the same bytes and two cards for one picture is one card too many - the list is there
so a call that grows a second output needs no new contract, only a second slot (`::items_with`):

```json
{"version":1,"call_id":"call_…","items":[{"id":"m-3f1a2b4c5d6e7f8091a2b3c4","kind":"image",
 "mime":"image/png","name":"shot.png","bytes":18412,"width":1024,"height":768,"available":true}]}
```

The keys are `crates/wire/src/contract.rs::MediaItem`.

| key | rule |
|---|---|
| `kind` | `image`, `model`, `video` or `file` |
| `mime` | the type the row sniffed from the bytes, or, for a file the call only named, the type its extension claims |
| `name` | the file's own name and **never its path**: a completion is readable by every token that may chat, and the workspace layout is not a fact for it |
| `bytes` | the file's size; **absent when it could not be measured, and absent is not 0** |
| `width`, `height` | a picture's pixels, and only a picture's; a model has none to claim |
| `available` | whether the route can answer the bytes now. Always written: `false` for a blob this box does not hold and for a file that could not be measured. It does not foresee the `413` or the `403` below |
| `blob` | the 64-hex blob id of the bytes, when they are one. A client may fetch `/v1/sessions/{model}/blobs/{id}` instead and cache by it |
| `poster`, `duration_ms` | a video blob's poster frame, its own blob id, and its length |
| `proposal` | in the contract for an item offered as an edit. head-api writes none today |
| `id` | `m-` and the first 24 hex characters of a SHA-256 over the domain-separation line, the session id, the call id and the item's slot. Not a path, carries none of one, and it is another string in every session (`::id`) |

The fallback line says the same in one line:
`> media: shot.png - image image/png, 1024×768, 17 KiB`.

### Where an item comes from

IS, in this order (`::items_with`):

1. the bytes the call's row carries in its own `media` field, which is what `read`, `screen` and an
   attached file put there (a picture or a PDF). A row
   whose media holds a blob id in place of the bytes makes a blob item;
2. when the row has no `media`, the first blob it names that is not text: a video, a model or a file;
3. when it names none, the file the call's **arguments** name whose extension is one of the
   media kinds.

A model or a video is never in the row's `media`: that field rides the model's multimodal payload, so
a CAD server's STL reaches the session as a blob the row names, or as a path in the arguments and
nothing else (`docs/media-viewer.md`). A name whose extension is none of them makes **no item at all**:
the tool fence already names that file, and its diff. A call that
did not end `ok` makes none (`::find`).

## The byte route

IS. `GET /v1/sessions/{model}/media/{id}` (`crates/bridge/src/head_api.rs::media_route`), owner-only
like every route under `/v1/sessions/`. A token whose line carries scopes also needs `media:read`
(`auth.md`), or the answer is `403 insufficient_scope`. The bytes are not JSON, so no golden holds
them.

The response is the file as it is, with the item's own `Content-Type`, a `Content-Length` and an
`inline` `Content-Disposition` carrying its name. A PNG comes back as a PNG. The rest depends on where
the bytes are:

* **A blob item** is answered as the blob route answers it
  (`crates/bridge/src/head_api/blobs.rs::answer`): `ETag`, `Accept-Ranges: bytes`,
  `Cache-Control: private, max-age=31536000, immutable`, `304` on `If-None-Match`, `206` and `416` on
  `Range`, and `HEAD`. It is streamed and has no size cap.
* **Any other item** is answered whole with `Cache-Control: no-store`. `Range` is not read and `HEAD`
  is `405`.

| case | answer | cite |
|---|---|---|
| the row's own media | answered out of the row, so it does not depend on the file still being there | `::read` |
| a file that resolves outside the session's workspace (an absolute path that is not under it, a `..` that walks out, a symlink that points there) | `403 outside_workspace`, and it is **not read at all**; the refusal does not echo the path | `::NoBytes`, golden `media-403-outside.json` |
| a row's bytes or a file over **64 MiB** (`::MAX_MEDIA_BYTES`). A blob item is not capped | `413 too_large` naming both numbers; the cap is the file's size at that moment, not what the fence measured | `::NoBytes`, golden `media-413-too-large.json` |
| an id the session's rows hold no media for | `404 no_media`: the id is re-derived from those rows rather than kept in a table, so another session's id is simply not here | `::find`, golden `media-404-no-media.json` |
| a file the fence named that is gone | `404 no_media` | `::read` |
| a blob that was deleted, or one that is still on another host | `404 blob_gone`, `503 blob_on_host` | `head_api/blobs.rs::refusal` |
| a workspace or file that could not be read at all | `502 no_media` | `::NoBytes` |
| a model no exposed session answers to | `404 no_session` | `media_route` |
| a daemon that will not answer the read | `502 no_daemon` | `media_route` |

The fence still names a file that lives outside the workspace: naming what the tool touched is the
fence's job, and holding the boundary is the route's.

## The id is derived, not issued

IS. There is no media table. `id` is `m-` and the first 12 bytes, hex, of a SHA-256 over
`"letibot-media v1\n"`, the session id, `"\n"`, the call id, `"\n"` and the item's slot (`::id`),
and the route recomputes it from the session's rows to find the item (`::find`). So the golden's id
is `m-` plus 24 hex characters. Three properties follow, and a client should rely on all three:

* an id is not a path and leaks none;
* the same id in another session is not a route: it resolves to nothing;
* a media item exists exactly as long as the session's rows hold the call that made it, which means a
  compaction that drops the row drops the id.

The golden placeholder is `m-<media_id>` because the hash is over the session id and so is another
string on every run; a mock must build it, not replay it
(`crates/bridge/tests/support/golden.rs::MEDIA_ID`).

## PROPOSED

1. **A scope for the bytes.** `media:read` IS, on top of the owner bit and the session's own exposure.
   PROPOSED: `sessions:read` covers the
   fence, and the bytes keep needing `media:read`, because a picture a tool read is often the
   most sensitive thing in the turn. It is a **narrowing** of `sessions:read`, not a new door: the
   route can never reach a session the token may not address. `auth.md` puts it in the table;
   `OPEN-QUESTIONS.md` Q13.
2. **Range requests.** A phone app showing a video wants `Accept-Ranges` and `206`. IS for a blob
   item. PROPOSED for a file read by path and for bytes in the row. This is a pure addition: no key
   changes, no fence changes. `OPEN-QUESTIONS.md` Q14.
3. **A thumbnail route.** `…/media/{id}?width=N` or `…/thumbs/{id}` for a grid. PROPOSED only as a
   placeholder for the decision it hides: whether head-api is allowed to transcode, or whether it
   serves only what the session holds. `OPEN-QUESTIONS.md` Q14.
4. **A cap the client can see.** `available` IS in the fence, and says `false` for bytes that are not
   here. PROPOSED: it also says `false` for an item over the 64 MiB cap or outside the workspace, so
   a client does not draw a broken image for a file the route refuses. No version move needed.
