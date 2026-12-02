# Cost-aware placement

One design for four kinds of capacity and one question: *which door runs this piece of work, now
or later?* The operator reads this first; the code comes after. Rows are the queue's.

**Status: a proposal, not a decision.** Sections marked **(decide)** are the operator's. Everything
else describes what the box already has, measured at `0e95cb977`, and what would be built on it.

## 0. The correction that shapes everything

**No plan's windows are written into this design or into code.** Not the Claude plan's, not the GLM
coding plan's, not DeepSeek's. Each plan's windows - which exist, how long, the remaining share, the
reset time - are read from that plan's own usage data at runtime (`crates/provider/src/usage_poll.rs`:
`windows(body) -> Vec<Window>` with `reset_ms`, `busiest`, `door_readings()`). The Claude plan today
has a weekly window and no five-hour one; yesterday it had both; tomorrow it may have neither. The
design must handle a plan with one window, several, or a different set tomorrow, **without a code
change** - a plan is a list of windows the usage endpoint answers, and nothing else.

The one thing that is data and not code, and is allowed to name hours, is **pricing** (§2.4): a
door's peak and off-peak windows come from the provider's published pricing, dated, and are a fact
about the door rather than about a plan.

## 1. The four kinds of capacity

| kind | what bounds it | how the box reads it | what it is good at |
|---|---|---|---|
| **Claude plan** | its own windows (whatever they are today) | the plan's usage endpoint, per window: used share, `reset_ms` | the strongest reviewer; scarce |
| **GLM coding plan** | its own windows | the same door, a different preset | bulk coding, children |
| **local darwin** (`hosting = "self"`, one GPU pair) | KV, not tokens: `/slots` gives `n_prompt_tokens`, processed, cache; `/props` the window | `prefill_watch::slot_reading` | unlimited calls, slower, one request pair at a time; a long context costs minutes of prefill |
| **DeepSeek** (metered) | money; peak/off-peak pricing per model | the provider's pricing data, dated (§2.4) | cheap off-peak; **never** the expensive window for work that can wait |

A door that answers none of these reads is **unknown**, and unknown is never chosen for work that
can wait.

## 2. The inputs, each already a fact of the box

1. **Urgency**, per piece of work: `now` (the operator's turn, an ask's answer, a stop), `today` (a
   review, a queue gate), `whenever` (a summary turn that can follow a compaction, a shadow verdict
   nobody is waiting on, a non-urgent child).
2. **Context size vs window**: the work's prompt against each door's context window - the
   `over_the_window(resident, headroom, window)` arithmetic `wall.rs` already has, and the reserve
   `compaction-reserve-per-round` landed (pending results + the max output).
3. **Each plan's remaining window and reset time**, from its usage data - never from a table.
4. **DeepSeek's price window**, from the pricing data (§2.4), in the box's local time.
5. **Local KV headroom**, from `/slots`: a slot still prefilling, the cache a session's own prefix
   would reuse (`session-key` landed: `prompt_cache_key` is the session id, so a door can keep the
   prefix warm), and the model's window against the work's context.

## 3. The pieces of work, and what each may wait for

| work | urgency today | may be deferred to | may never |
|---|---|---|---|
| the main session's turn | `now` | nothing | - |
| a child the operator just asked for | `now` | nothing | - |
| a review of a branch in the queue | `today` (a gate waits) | a plan's reset, off-peak, local capacity | - |
| a compaction summary turn | `whenever` (the turn it folds is already ended) | off-peak, local KV | a door that cannot hold the tail |
| a shadow verdict / an oracle answer | `today` | a plan's reset | nothing (an oracle that does not answer is a refusal, `reviewers-inherit-allow-all`) |
| a non-urgent child (a sweep, a notes pass) | `whenever` | any of the three | - |

## 4. The outcomes

- **Run now on the cheapest door that fits** - cheapest by the order: a plan with room, then
  local if the context fits its KV, then DeepSeek off-peak, then DeepSeek peak **only** when the
  policy allows it (§6).
- **Defer, durably**: the work is written as a `pending_intent` row (the table `a-message-to-a-queued-
  child-waits-for-it` landed, with its exactly-once delivery mark) with a **`due`** - the instant
  the reason ends: a plan's `reset_ms`, the next off-peak boundary, a local KV poll - and the
  daemon's existing due-park pass (`resume_due_limits`) picks it up. Shown on the board with its
  **start time and the reason**: `waits for glm-coding's window · resets 18:17`.
- **Refuse**, when nothing can run it and nothing will be able to: with the reason, never a silent
  move to a dearer door.

## 5. What a placement says

Every placement, run or deferred or refused, says why in **one line**, in the model's own record and
on the board: `ran on local.darwin: fits the window, the plan is at 96%`, `deferred to 02:30:
off-peak on deepseek, nothing else fits the context`, `refused: self-hosted only (see §8)`.

## 6. Policy (`leticode.toml`) **(decide)**

Proposed shape, all optional, each default the conservative one:

```toml
[placement]
# never spend the expensive window on work that can wait
peak_metered_for_subagents = false     # a child never runs on a peak metered door
reviews_may_wait = "2h"                # a review may be deferred up to this; then it runs on the dearest door that fits
summaries = "off-peak-or-local"        # a compaction summary never runs on a peak metered door
local_min_kv_free = "40%"              # below this, local is not chosen for a new context
```

A key that is absent means the default, and the default is named in the generated config reference.

## 7. Order of work (each lands alone)

1. **The strict self-hosted-only mode (§8)** - it is independent of the rest, the operator wants it,
   and it is the simplest thing the design contains.
2. **The fact sheet** - one read-only module that answers, for this box, right now: each door's kind,
   its windows with remaining share and reset (from usage data), its price window (from pricing
   data), local KV headroom. No placement yet; shown in `/models` and the header. This is what makes
   every later step checkable.
3. **Placement for compaction summaries** - the one caller whose work is always `whenever`, so a
   wrong deferral costs minutes and nothing else.
4. **Placement for reviews**, with the deferral written durably and shown on the board.
5. **Non-urgent children**.
6. The main session's turn: **never deferred**; only its fallback order (§9) changes.

## 8. The strict self-hosted-only mode **(lands first)**

When on, **every model call of the session tree and of the box's queue goes only to models the
operator hosts**: own-server fleet entries and `hosting = "self"` doors.

- **Scope**: per session tree (`/mode`'s family, or a `leticode.toml` key), and box-wide - one
  switch for the daemon and its queue.
- **Who is bound**: the main session, subagents, reviewers and gatekeepers, the shadow and its
  oracle, compaction summary turns, the queue's census and every other background caller.
- **What happens to a call that would reach a metered or plan door**: it is **refused, with the
  reason** - never silently moved. `[fallback]` to remote doors is disabled for the mode's
  duration: a 402 or a 429 ends the turn with the sentence, it does not try the next door.
- **Shown**: in the header (`SELF-HOSTED ONLY`), and in `/models` (remote entries greyed, each with
  why).
- **Audited**: one row per refused call - who asked, which door, the mode's scope - so a mode that
  costs the operator an hour of "why did nothing run" explains itself.
- **Test**: with the mode on, a subagent spawn naming `deepseek`, a review, a shadow verdict and a
  compaction each run local or refuse, and a recording stub proves **zero requests reached a remote
  door**.

The one seam to find first: `build_provider` (`harness/open.rs`) is the single door every provider
is built through, and `subagent_model`/`spawn_model_named` the one a child's model is resolved
through; a refusal at those two doors covers every caller named above, and the audit row is written
beside the refusal.

## 9. What stays with the operator, forever **(decide)**

- The policy: which work may wait, and for how long.
- The main session's turn is never deferred and never moved to a dearer door without its fallback
  ladder saying so; the mode of §8 may refuse it, and then the operator sees why.
- A door's pricing windows are only ever the provider's published data. If a provider stops
  publishing them, the door says `flat` and nothing guesses.

## 10. Open questions **(decide)**

1. Is a deferred review's `due` a hard start (it runs on the dearest door that fits when the time
   comes), or a re-evaluation (it is placed again, and may defer again)? Proposed: re-evaluate once,
   then run.
2. Does a child the operator asked for inherit `now`, or may a child's own brief say `whenever`?
   Proposed: the brief may, and the spawn's reply says which it took.
3. Local KV: is "one request pair at a time" a placement input (a queue for the GPU) or only a
   headroom? Proposed: both - a second local call waits for the slot rather than failing.
