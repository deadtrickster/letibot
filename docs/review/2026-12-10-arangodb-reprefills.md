# The arangodb tree's re-prefills on darwin, 13:25–16:25 on 2026-12-10 (R502)

Analysis only; nothing was sent to darwin and no model was loaded. Inputs read: `~/logs/darwin-0.log`,
`~/logs/darwin-1.log`, `~/.config/llama-router/requests.jsonl`, and this tree. Asked by mac1 #4461
on the operator's behalf, after the Mac's arangodb session tree (a main session plus ~5 children, all
on `darwin` at `lab2x1:8083`) re-prefilled heavily through the afternoon.

## 0. How darwin's clock was mapped to wall time

**darwin's leading field is `minutes.seconds.milliseconds.microseconds` since that server process
started — not `HH.MM.SS.mmm` and not hours.** Three measurements settle it:

- One process lifetime runs from its banner at `0.00.619` to its last line at `114.22.09x`, and that
  lifetime is 1 h 54 m of wall clock (anchored below) — 114 units are minutes, not hours, which for
  a server that came up this afternoon would be impossible.
- Inside the fields, seconds and milliseconds move 1:1 with the wall (two reads 20.4 s apart:
  `112.10.890.585` → `112.31.084.849`, i.e. seconds +21 with the milliseconds wrapping 890 → 084,
  +21.194 s, and microseconds +264), while the leading field moves with the minute.
- Every restart prints `Running as unit: qwen-slots-restore-darwin@N.service` and resets the field
  to `0.00.xxx`, so each process lifetime has its own zero and the log file holds several lifetimes.

The mapping per lifetime therefore needs one anchor, and the router log supplies it: a darwin
`operator(): … (N tokens)` line is the request's prompt, and `requests.jsonl` carries the same
`prompt_tokens` with `ts_ms` (the request's **start** — verified against a release line: task 87891
starts at clock `109.57.100` and its row is `ts_ms 1796916437440` = 16:27:17.1). Taking the mode of
`ts_ms − clock` over every such pair gives one dominant offset per lifetime (574, 398, 931 and 189
hits at the winning bin, next bin 2–18 hits), i.e. five seconds of certainty:

| log | process | wall clock of clock 0 | covers |
|---|---|---|---|
| darwin-0 | lines 3505449–3571535 | **12:23:10** | until 14:37:13 |
| darwin-0 | lines 3571536– | **14:37:20** | to end of window |
| darwin-1 | lines 5231813–5307744 | **12:44:10** | until 16:01:17 |
| darwin-1 | lines 5307745– | **16:01:25** | to end of window |

`wall = offset + clock` throughout this report. The window 13:25–16:25 is covered by exactly these
four lifetimes, so no line in it is unplaced.

**The two restarts.** darwin-0 was stopped at `134.03.5` (**14:37:13**, `stop: cancel task` for its
three live tasks) and came back at clock 0 = **14:37:20**; darwin-1 was stopped at 16:01:17 and came
back at 16:01:25. **There is no darwin restart at 14:32** — darwin-0 was still serving at 14:35:48
(it spilled 120 947 tokens of a conversation to disk on the way down) and darwin-1 never restarted
until 16:01. If the operator's "14:32 restart" was a restart of the Mac's daemon or the sessions,
it left no darwin restart and no prompt-shape change (a session that came back with a different
`$TMPDIR` would diverge at the `/tmp/spill` line; none did at 14:32).

## 1. Census and classification

Window: **1 576 requests, 8 385 645 prompt tokens prefilled** (Σ `prompt_tokens − cached_tokens`,
both replicas). An event is counted as a **re-prefill** when the cache lost at least one 8 192-token
block (`of − lcp ≥ 8192` from the `log_diverge` line) or when nothing was cached at all
(`cached_tokens 0`). Below that, the prefill is the turn's own new rows and is not counted.

**79 re-prefill events, 5 465 113 tokens prefilled (65.2 % of the window's prefill), of which
6 095 104 tokens had already been in a cache.**

| class | events | prefilled | cache lost | share of window prefill |
|---|---:|---:|---:|---:|
| (a) compaction fork | 8 | 461 405 | 989 665 † | 5.5 % |
| (b) restart (cold) | 5 | 281 105 | 281 105 | 3.4 % |
| (c) full miss, no cache (`cached 0`) | 9 | 1 000 904 | 1 000 904 | 11.9 % |
| (c) eviction / another conversation's seat | 35 | 1 714 794 | 1 105 106 | 20.5 % |
| (d) head drift — the notes index | 13 | 1 300 696 | 2 376 662 | 15.5 % |
| (d) head drift — the tool table | 1 | 193 345 | 24 235 | 2.3 % |
| (e) intra-session re-render (inside the last reply) | 8 | 512 864 | 317 427 | 6.1 % |
| ordinary turn growth (below one block) | — | 2 920 532 | — | 34.8 % |
| **total** | **79** | **5 465 113** | **6 095 104** | |

† a fold's "cache lost" is the conversation it deliberately replaced, not waste; it is in the table
because the same line is what says `prefill` had to run behind the record.

The five (b) events are darwin-1's restart at 16:01:25 (16:06–16:16). darwin-0's restart at 14:37:20
cost 205 463 tokens too, but it reads as (d): the L2 disk cache gave that first turn back a 4 422-token
prefix, so the cold miss and a notes edit arrived as one divergence — `14:42:27`, the largest single
event in the window.

By hour (events / prefilled): 13:25–13:59 15 / 811 822 · 14:00 20 / 1 412 577 · 15:00 30 / 2 050 754 ·
16:00 25 min 14 / 1 189 960.

### How each class was decided

The `log_diverge` line is the evidence: it prints the longest common prefix `lcp` between the
incoming prompt and the seat's cached one, the cached length (`of`), and the text on both sides of
the split (`cached before '…' after '…' | new before '…' after '…'`) — the fork's `log_diverge`,
`/build/tmp/port-lead/wt-gdn/tools/server/server-context.cpp:1014`, called from the prefill path at
`:9832` before any policy cap. So the class is what the *differing text* is, not a
guess from sizes:

- **(a)** the new side carries the fold's record row — `replaced by this summary`,
  `most recent messages follow verbatim`, `The verbatim part starts mid-exchange`
  (`crates/turn/src/compaction.rs` writes exactly this row).
- **(d)** the differing text is the standing-notes index (`notes/…md — N line(s), indexed: headings
  and line ranges only`) or the tool table — R499's head drift.
- **(b)** `cached_tokens 0` within 15 minutes of a process start.
- **(c)** everything the cache could not explain: `cached_tokens 0` away from a restart, or a
  divergence far below the conversation (before the previous reply began) whose text is another
  conversation's or another session's.
- **(e)** the divergence lands inside the previous reply (the model's own text re-tokenised
  differently) and costs under a block's worth of conversation.

### The events that cost most

| time | replica | class | prompt | cached | prefilled | cache lost |
|---|---|---:|---:|---:|---:|---:|
| 14:42:27 | 8180 | d notes | 209 885 | 4 422 | 205 463 | 125 413 |
| 15:29:28 | 8181 | c other session | 212 640 | 8 192 | 204 448 | 130 324 |
| 15:54:51 | 8180 | c cold | 198 375 | 0 | 198 375 | 198 375 |
| 16:03:27 | 8181 | d tools | 217 921 | 24 576 | 193 345 | 24 235 |
| 15:25:54 | 8180 | c other session | 198 980 | 8 192 | 190 788 | 130 324 |
| 14:27:51 | 8181 | c cold | 184 537 | 0 | 184 537 | 184 537 |
| 13:53:33 | 8181 | c cold | 181 836 | 0 | 181 836 | 181 836 |
| 15:30:22 | 8181 | a compaction | 204 550 | 24 576 | 179 974 | 215 185 |
| 14:32:23 | 8181 | d notes | 171 691 | 4 422 | 167 269 | 77 674 |
| 14:55:08 | 8180 | c other session | 170 697 | 8 192 | 162 505 | 94 248 |

Two behaviours in that table are worth naming because they compound:

- **A fold and a notes edit together empty the cache.** At 14:50:21 the session had just folded
  (198 292 → 61 584 tokens) and the notes index had also changed at token 12 350, so not even the
  ~12 k preamble was reusable: 57 162 tokens prefilled for a 61 584-token prompt.
- **`cached 4 422` is the whole cache story of a fold.** 4 422 is the preamble up to the notes
  index; a fold leaves the record directly after it, so everything behind it is cold by
  construction (`compaction.rs:1346-1351` says so in as many words).

## 2. Why the children compact every 25–45 minutes

**The trigger is `Config::pre_emptive_compact_a_round`, asked at every round boundary.**

- `crates/harnessd/src/harness/wall.rs:720` `compact_if_at_the_wall()` →
  `:734` `compact_at_the_wall(WallWhy::Tidy)`; the gate is `:749-758`
  `self.cfg.pre_emptive_compact_a_round(resident, self.provider.is_some(), reported, pending)`.
- `crates/harnessd/src/config.rs:1831` `pre_emptive_compact_a_round` → `:1812`
  `should_compact_a_round` → `:1795` `at_the_wall_for_a_round` →
  `crates/harnessd/src/harness/models.rs:2436` `over_the_window`:
  **`resident + reserve >= window`**.
- `resident` is the session's own ledger (`wall.rs:739`); `pending` is what has arrived since the
  last round — the tool results the round about to run will carry (`wall.rs:742`,
  `wall.rs:522 pending_since_the_last_round`); `reserve = round_reserve(pending) =
  max(pending + output_room, headroom)` (`config.rs:1651`).
- `headroom = window/16`, floored at 2 k and capped at a quarter (`config.rs:1423`);
  `output_room = window/8` on a door the operator runs (`config.rs:1430`).

For these sessions the window is darwin's per-conversation context, **262 144** (`n_ctx_slot =
262144` in the banner; the log holds a cached prompt of exactly 262 143 tokens at 14:47:24). So
`headroom = 16 384`, `output_room = 32 768`, and a round folds when

```
resident + max(pending + 32768, 16384) >= 262144      i.e. resident >= 229376 with nothing pending
```

The measured pre-fold prompts are 198 292 … 250 311, **median ≈ 224 000** — under 229 376 exactly as
`pending` says: a round carrying a 20 k tool result folds from ~209 k. That is the whole spread.

What a fold leaves is `prefix + record + tail`: prefix ≈ 12 350 (the measured `lcp`), record ≤ 12 000
(`MAX_SUMMARY_TOKENS`, `compaction.rs:81`), tail = `tail_budget_with_share` (`compaction.rs:1368`) =
`window × share`. **Most post-fold prompts sit at 59 438 … 68 494** (six of the eight folds), which
is 12 350 + 12 000 + ≈39 000 → the **150 ‰ LOCAL tail** (`compaction.rs:1342`, 39 322 tokens), not the 40 ‰ self-hosted
one (`compaction.rs:1352`, 10 486) the tree tuned for `[provider.darwin] hosting = "self"`. So
either these sessions reach darwin as the daemon's own local server (`provider = None` ⇒ 150 ‰) or
their `[provider.darwin] tail_share` is ~150; either way each fold re-prefills ~50 k tokens cold,
2.6× what the self-hosted default would.

**The cycle arithmetic.** A fold takes a session from ~229 k to ~60 k, so each cycle creates ~170 000
tokens of new context. At the observed 25–45 minutes that is 63–113 tokens/s of conversation growth
for a coding session whose tool results are 20–70 KB reads — consistent with the `print_timing` lines.

**Did the 14:32/14:37 restart push several over the threshold at once? No.** Compaction is decided
on `resident`, the session's own ledger count, which a restart of darwin does not touch — and darwin
had no restart at 14:32 at all (section 0). The clusters the operator saw are the children running in
lockstep on one brief, and they predate any restart:

- 12:44:19, 12:44:49, 12:45:40, 12:46:09 — four folds in 110 s (before the window, no restart);
- 13:39:32 and 13:40:44 — two folds 72 s apart (no restart);
- 14:50:21 → 14:50:46 → 14:52:37 — the cluster asked about — 3 folds in 2 min;
- 15:22:57 → 15:23:37 — two in 40 s.

Note the 14:50 cluster is 13 minutes *after* darwin-0 came back, and what made it expensive was not
the restart but the pool: 16 evictions in the five minutes 14:48–14:53, 1 781 668 tokens thrown
away (section 3).

## 3. Class (c): darwin's pool, or letibot?

**It is the pool, and the numbers are not close.**

darwin's seat pool in the window ran at 424 000–548 864 cells with `per-conv 262144` and `n_max = 2`
(the banners: `pool=786432 … per-conv 262144` on GPU 0, `pool=327680 …` on GPU 1, both grown at
runtime). Occupancy: median **77 %**, p90 **93 %**, p99 **100 %** of `kv_pool`, and 256 of 1 574
requests saw ≥ 90 %.

`seq_evict` in the window (both replicas, four lifetimes):

- **197 evictions, 28 580 930 tokens** of cached conversation thrown away in three hours;
- **140 of them evicted a conversation idle for under 60 s** (19 907 642 tokens), whose own rebuild
  estimate — darwin prints it — sums to **9 395 s** of prefill, 2.6 GPU-hours of work discarded
  within a minute of being produced;
- 191 of them within 15 minutes of last use; the median victim was **154 289 tokens**;
- examples: `14:50:09 … 256723 tokens, idle 169.6 s, rebuild 125.9 s`, `13:43:19 … 233605 tokens,
  idle 0.1 s, rebuild 113.5 s`.

Against six conversations each carrying 200–250 k tokens (≈1.2–1.5 M cells of want) a 531 k-cell pool
holds **two**. The pool is 2.5–3× undersized for this tree, and every turn of a child costs another
conversation its seat. The L2 disk cache absorbs most of it — that is why 28.6 M evicted tokens cost
"only" 5.5 M prefilled — but `pool_admit` shows the seam: `[pool] a new conversation (181765 tokens)
does not fit whole`, and `pool_admit: KV pool full: a prefill chunk waits (512 cells needed, 18 free)`.

**letibot's part is a sizing fact, not a bug.** It sends one prompt per round of the whole
conversation — the only thing a chat-completions client can do — and it names `max_tokens: 32768` on
every request (`Config::round_output_cap`, `config.rs:1641` = `output_room`), which asks darwin to
reserve a round's generation on top of the prompt. Six conversations at 200 k+ want ~1.2 M cells
where 531 k exist; no cache-key change fixes that.

**No plain letibot bug was found in the (c) events.** I looked for the shapes that would be one and
each spelled itself as a session boundary instead:

- the two prompts that diverge at token 26 537 disagree on the environment paragraph
  (`Commands here run inside a boundary AROUND this machine` vs `There is NO boundary on this
  session`) — a confined seat and an unconfined one, i.e. two conversations and one slot;
- the ones that diverge at the `/tmp/spill` line carry two different session ids in the path — the
  same, two sessions;
- the one "tool drift" event (16:03:27) differs where `web_search` and `flowy` swap places in the
  tool table: two seats with different tool sets, not one session whose tool list moved.

The genuine head-drift class — where *the same conversation* loses its whole prefix because a note
was edited — is (d), 14 events and 1 494 041 prefilled tokens, and R499 owns it. Its signature is the
divergence sitting at the notes index (`lcp` 12 342/12 351 — the preamble's end — or 29 233/29 287/29
398 when the index is longer) with the differing text being a note's line count
(`pr-prep-driver-contract.md — 21 line(s)` → `— 60 line(s)`) or a different note name, which shifts
every note after it in the index.

## 4. Recommendations

1. **Grow darwin's pool, or give the tree its own replica.** Two resident conversations against six
   is the single largest cause: 28.6 M evicted tokens per three hours, 9 395 s of rebuild estimated
   for conversations evicted while warm. Nothing in letibot can fix a 2.5× oversubscription — this
   is a `pool=` / `per-conv` / `n_max` decision, or a third replica for the arangodb family.
2. **Set the fold's tail share for this door to the self-hosted 40 ‰** (or name `tail_share` in its
   provider block). The post-fold prompt is ~60 k, of which ~39 k is a verbatim tail that is
   prefilled cold on every fold; at 40 ‰ the same fold costs ~35 k. R43x measured this exact trade
   on a `[provider.darwin]` door and left the local default at 150 ‰ (`compaction.rs:1342`,
   `:1352`) — these sessions are paying the local number.
3. **Land R499.** A single notes edit costs the whole prefix: 13 events, 2 376 662 tokens of cached
   prompt discarded, the largest single class by cache lost. The index is a per-turn-varying block
   sitting near the front of the prompt; any change to it invalidates everything behind it. Until
   it is fixed, writing a note mid-tree is an expensive act on this hardware.
4. **Do not fold a session that just folded** — the 14:50 cluster shows a fold landing on a
   notes-drift miss, so the session paid twice (fold to 61 k, then a cold 57 k prefill). A fold whose
   own result will be behind a changed index is better deferred by one round.
5. **For future audits, the two invariants that made this tractable**: darwin's clock is minutes
   since its process start, and `log_diverge`'s `lcp`/`of` pair is directly comparable to the
   router's `cached_tokens`/`prompt_tokens` — a row where `cached_tokens > lcp` is a mis-joined
   line, not a finding (it drops 4 of 434 lines here).

## 5. Method, for a re-run

- Lifetimes: split `~/logs/darwin-N.log` on `Running as unit: qwen-slots-restore-darwin@N.service`;
  each chunk's clock is minutes.since that banner.
- Offsets: join each chunk's `operator(): … (N tokens)` lines to `requests.jsonl` rows with the same
  `prompt_tokens` and take the mode of `ts_ms/1000 − clock` (a 5 s bin); one bin wins by 20–200×.
- Events: `requests.jsonl` rows in the window with `prompt_tokens − cached_tokens ≥ 10 000`, joined
  to the same chunk's task by `(prompt_tokens, ±20 min)`; class from the divergence text; cache lost
  = `of − lcp`, zero for a `cached_tokens 0` row.
- Pool: `seq_evict: evicting sequence …` lines carry tokens, idle seconds and darwin's own rebuild
  estimate; `kv_held`/`kv_pool` in `requests.jsonl` give occupancy.
