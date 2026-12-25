# The placement training log (R735)

`~/.local/share/letibot/placement/YYYY-MM-DD.jsonl` is a numbers-only log of where this box sends a
model request and what came back, written so a placement policy can be learned from real traffic.
One line per model request (every round, said at the moment the round was decided), one line per
turn outcome, and, from the placement service (R743), one line per placed start and per move. It is
OFF unless the operator puts a salt in a file, and it never holds a prompt, a session id in clear,
or an address.

The code is `crates/harnessd/src/placement.rs` (the salt, the key, the rows, the day file, the
rotation), `crates/harnessd/src/harness/placement.rs` (the two rows only the harness can write) and
one line each at the round's decision point (`take_the_round`) and the turn's end
(`instruments::turn_ends`).

## 1. Why a second log, when `metrics.db` exists

`metrics.db` records what happened to a turn, one row per round and per turn, and it is the right
place for that question. It cannot answer the placement question, for three reasons:

* it records the door that answered, never the doors that were **considered** and what was known
  about them at the moment of the decision — which is the whole training signal;
* its rows are keyed on the session id in clear, so it cannot leave the box;
* it is a SQLite file the worker must not touch on the request path.

So this log is small, append-only, keyed on a one-way hash, and written where the decision is made.
It is not a replacement for metrics and copies none of its columns: the two are joined by `key` and
the wall clock, and neither re-derives the other's numbers.

## 2. The salt, and what turns the log off

Every row's `key` is the first 16 hex characters of `sha256(salt + "\n" + session_id)`. The salt is
one file:

```
~/.config/rt-trace/salt     64 hex characters, mode 600
```

It is read **once, at daemon start**, and nothing in this tree writes it, copies it or prints it —
not the log, not a warning, not a test. The model servers keep a matching step trace and read the
same file to key their half; that is why it lives outside `~/.config/letibot`.

The log is off, and the daemon's own log says so once, when:

| condition | the sentence says |
|---|---|
| the file does not exist | where the file should be |
| it is not 64 hex characters | how many characters it held |
| its mode is readable beyond the owner (`& 0o077`) | the mode, as digits |
| it cannot be read at all | the IO error |
| the daemon has no store directory | that there is no store |

A file readable by anybody but its owner is treated as no salt at all, not as a weaker one: the
hash's only privacy is that file's secrecy, so the choice is between a key nobody else can join and
no log. Nothing ever logs the salt's contents, including these failures.

To turn the log on:

```sh
install -m 600 /dev/null ~/.config/rt-trace/salt   # then put 64 hex characters in it
```

## 3. Where the rows live

`<store>/placement/YYYY-MM-DD.jsonl`, the **UTC** day, appended with `O_APPEND`, mode `0600`, in a
directory created mode `0700`. `<store>` is the daemon's own store directory (`--store`), so a
test's store keeps its own log; with no `--store` it is `~/.local/share/letibot`.

A day closes on the date boundary. The first write of a new day compresses the previous day's file
with zstd, in-process, to `YYYY-MM-DD.jsonl.zst` (also `0600`) and removes the plain file. A daemon
that was down across midnight closes yesterday at start instead of appending to it, and a day that
wrote nothing is removed rather than left as an empty archive.

## 4. A request row

Said at the last point a round could still have gone elsewhere: after the door is final and the
seat has been had or overrun, before a byte is sent. A retried attempt is another request and writes
another row.

```json
{"kind":"request","ts_ms":1766000000123,"key":"1b5ab4337aa37b98","class":"interactive",
 "door":"glm-coding","reason":"sticky","round":2,"ctx_tokens":41230,"ctx_growth":812,
 "candidates":[{"door":"glm-coding","seats_taken":2,"seats_cap":3,"tps":38.4},
               {"door":"deepseek","seats_taken":null,"seats_cap":null,"tps":null}]}
```

| field | what it is |
|---|---|
| `kind` | `request`. |
| `ts_ms` | wall clock at the decision, milliseconds. |
| `key` | the salted hash of the session id. Never the id. |
| `class` | `interactive` or `batch`: the queue the request claims, the same reading its `X-Llama-Priority` header carries. |
| `door` | provider name of the door chosen — a name the operator gave it, never an address. |
| `reason` | why this door: `sticky`, `window`, `fallback` or `switch` (§6). |
| `round` | the round's index inside its turn, 0-based. |
| `ctx_tokens` | the conversation's size at the decision, in the daemon's own ledger tokens. The provider's count of the prompt is not known yet; that one is the outcome row's. |
| `ctx_growth` | `ctx_tokens` minus the size on the first round of the **previous turn**, so it is the whole turn's growth, tool output included. `null` for the first turn this daemon has seen for that session. |
| `candidates` | the door chosen first, then every door the `[fallback]` chain would offer, de-duplicated by provider name. |

A candidate's nulls, and which question each one is:

* `seats_taken` / `seats_cap` — from the server's own `/metrics` gauges, falling back to `/slots`.
  Null when the door states no `max_concurrent` in `providers.toml`, or when it answers neither.
  The capacity is the operator's cap, held down by `/props` `parallel_max` when the server publishes
  one. These are the SERVER's numbers, so a fleet's other hosts are counted.
* `tps` — decode tokens per second on that door **as this daemon last measured it**, the mean of its
  last twenty rounds there. Null until this daemon has decoded anything on that door. The metrics
  table is a separate store and is deliberately not read here: a placement decision must not become
  a SQL query.

## 5. An outcome row

Said once when the turn closes, for every turn that ran — including the ones that failed, which are
the ones a placement policy most needs.

```json
{"kind":"outcome","ts_ms":1766000004567,"key":"1b5ab4337aa37b98","door":"glm-coding","turn":7,
 "ttft_ms":820,"decode_tps":41.2,"prompt_tokens":41230,"cached_tokens":39000,"output_tokens":512,
 "reprefill_tokens":2230,"retries":0,"fail":null}
```

| field | what it is |
|---|---|
| `turn` | how many turns this daemon has closed for that session. A daemon restart restarts the count: the row describes one turn's shape, not which turn of the conversation it was. |
| `door` | the door the **last** round went to. A turn that moved is an outcome of the door that answered it. |
| `ttft_ms` | time to the first generated token, from the request: a queue at the server is inside it. Null when nothing was generated. |
| `decode_tps` | output tokens per second of *generating* time across the turn's rounds, so a turn that queued for a minute and decoded at forty is a forty-per-second door with a queue in front of it. Null when nothing decoded. |
| `prompt_tokens`, `cached_tokens`, `output_tokens` | the provider's own counts, summed over the turn's rounds. |
| `reprefill_tokens` | `prompt_tokens - cached_tokens`: what the server had to read again. The number a placement policy is really for — a move that costs a re-prefill costs the operator's own hardware. |
| `retries` | the retry ladder's attempts during the turn, the same count `turn.end` carries. |
| `fail` | the one word for why the turn did not finish (`wall`, `stalled`, `loop-bound`, `failed`, `length`, `aborted`), or `null`. A whitelist, not "anything that is not `eos`": the finish word also carries the server's own string, and `stop` and `tool_calls` are how an OpenAI-compatible door ends a clean turn — a tool call included — so they are `null`. The word is taken from the same mapping as `turn.end`'s outcome, so the two files cannot say one turn ended two different ways. |

## 6. The four reasons

`reason` is derived at the decision from what this box can actually see, not read from a scheduler
that does not exist yet:

* `sticky` — the same door as this session's previous request. Also the first request this daemon
  saw for a session, where there was no earlier door to keep.
* `window` — a different door, and the turn before it ended at the context wall.
* `fallback` — a different door after a turn that failed, or any request inside a fallback
  continuation.
* `switch` — a different door and nothing else explains it: an operator's `/models` line, a pending
  switch, a restart onto another door.

The rule is `placement::reason_of`, a pure function with its own tests, so it is measurable on a box
with no model and no server.

## 7. Start and move rows (the placement service)

The placement service in the room coordinator writes a `start` row when a placed start binds to its
session (`placement.started`), and a `move` row instead when that session already held a placement.
Same salt, same key, same directory.

```json
{"kind":"start","ts_ms":1766000000000,"key":"1b5ab4337aa37b98","class":"batch","need":"build",
 "door":"darwin","host":"lab1x2","vm":null,"rule":"default","decided_by":"qwen4",
 "candidates":[{"door":"darwin","host":"lab1x1"},{"door":"darwin","host":"lab1x2"}],
 "ladder":{"door":"darwin","host":"lab1x1"},"brain":"darwin lab1x2","cargo_jobs":24,"waited_ms":120}
```

| field | what it is |
|---|---|
| `need` | the start's need class: `build`, `staging`, `vision`, `window` or `plain`, the most specific. |
| `host` | the host the tools run on, by its `hosts.toml` name; this box by its own name. Never an address. |
| `rule`, `decided_by` | the ladder rule that placed it, and `ladder`, `qwen4` or `default`. |
| `candidates` | the close call's pairs when rule 10 saw one, else the chosen pair. |
| `ladder` | rule 9's own pick when qwen4 chose another candidate, else `null`. |
| `brain` | qwen4's raw line (64 characters at most), or why it was not heeded: `qwen4_absent`, `qwen4_off`, `qwen4_unavailable`, `qwen4_none`, `qwen4_off_list: ...`. `null` when there was no close call. |
| `waited_ms` | from the placement to the start. |
| `from_door`, `from_host` | `move` rows only: where the session ran before. |

The service reads the last two days back every 30 s. Per door: `tps` is the mean of the last 20
decode rates, and the fail share (`wall`, `stalled`, `loop-bound`, `failed`, `length`; `aborted` is
not counted) is read over the last 50 turns once 5 were seen, door-wide and per need class through
the start row's `key`. A share at 0.5 or past it drops the door at the budget rule for that class.
qwen4's choices that disagreed with rule 9 are scored by the session's next turn, and two that ended
badly in a row turn qwen4 off for that need class until `placement.rearm`.

## 8. What is never in a row

No prompt text, no tool output, no message shape. No session id, transcript id or turn id in clear —
only `key`. No port or URL: the door is a provider name. A host appears only in start and move rows,
by its `hosts.toml` name, never its address. No salt, and no failure message
that quotes the salt. No file path. `crates/harnessd/src/placement.rs`'s own tests scan a written row
for the session id, a slash and an address, and assert the file and its directory are owner-only.

The rows describe one person's work even so: the directory is `0700` and every file in it `0600`.
