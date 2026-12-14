# What a fresh session's first request is made of, and why it was 114k tokens

2026-12-15, R542 (item 2), filed from mac1 #4565. Base `3100a6a8b` (`main`), worktree
`wt/refused-and-first-turn-size`.

Reported: the first turn of a fresh session, the prompt `exit`, sent **114,000 tokens**. This is
the measurement of what fills that request on lab2x1 with the box's real config, the cut, and the
budget the first request now has.

## Method

A session opened on the operator's own configuration — `Config::for_the_daemon` over this
repository, the user and project `leticode.toml`, `prompts.toml`, the box's notes checkout, the
box's skills and every tool the root seat is given — and tokenised with the box's vocabulary
(`~/models/qwen3.8-flash-next/Qwen3.8-Flash-Next-UD-Q6_K_XL-00001-of-00006.gguf`, the tokenizer
this box's `llama-server` counts prompts with). "Fresh" means: no history, one user row (`exit`,
1 token), and the prefix the harness composes at open.

The sections are the ones the harness itself composes: `Prompts::compose` (the base prompt), the
standing-notes section (`standing_notes::section_with_skills`: the instruction files, the
box-wide notes, the project notes' index, the skills index, the pinned policy skills' bodies) and
`prefix.tools_json` (one JSON schema per seated tool). The counting was done by a temporary test
in `crates/harnessd/src/harness/tests/prompt_size.rs`, deleted before the commit; the numbers
below are its output on the tree before (`147,350`) and after (`20,632`).

## The breakdown, before (main `3100a6a8b`)

`prefix_tokens` (the ledger's own count of the prefix): **147,350**, of which the recount by the
same vocabulary is 147,094 = system 139,302 + tools 7,792. (The 256-token difference is the
dialect's chat template around the prefix.)

| section | tokens | share |
|---|---:|---:|
| **project notes index** (314 notes of this repository) | **134,926** | **91.6%** |
| tool schemas (16 tools) | 7,792 | 5.3% |
| pinned policy skill body (`rust-builds`, sent whole) | 1,612 | 1.1% |
| `AGENTS.md` (indexed, 309 lines) | 1,147 | 0.8% |
| base prompt (the ten `default_section`s) | 643 | 0.4% |
| box-wide notes (`leticode.md`, sent whole) | 540 | 0.4% |
| standing-notes intro paragraph | 293 | 0.2% |
| skills index (1 pinned of 30) | 141 | 0.1% |
| first user message (`exit`) | 1 | 0.0% |

**It is one thing: the index of the project's notes.** `NOTES_BUDGET_TOKENS = 2,000` bounds what
is injected VERBATIM; nothing bounded the sum of the per-file indexes. The index of one file is
bounded (200 headings), the index of a directory is not, so the first request grew linearly with
the notes checkout — 314 files, 135k tokens here; the arangodb session's 114k on the Mac was the
same mechanism with a smaller notes directory.

Inside that 138,659-token standing-notes block (the 134,926 above plus the 2,000-odd of whole
files and the intro):

| line class | tokens | what it is |
|---|---:|---|
| heading rows, of which **leads** | 88,972 (57,681) | `  first-last  # heading — first sentence of the section` |
| entry headers | 26,943 | `### {path} — N line(s), indexed: headings and line ranges only. {door sentence}` |
| abstracts | 18,968 | `  abstract (derived): ...` |
| intro | 1,955 | the envelope's paragraph |

Three wastes are visible in those rows, before the budget question even comes up:

1. **The door sentence on every entry.** `\`notes\` action="read" with this path for the full
   text: this seat's \`read\` cannot open the file.` (or its `read` twin) was written 319 times —
   10,694 tokens — and the intro paragraph directly above the first entry already explains both
   doors in one sentence.
2. **The derived abstract is the first row's lead twice.** `abstract_of` derives a note's abstract
   from its first prose sentence when the author wrote no `<!-- abstract: -->` marker — which is
   the same sentence `index_entry` prints as the first heading row's lead. 300-odd of 314 notes
   carried the sentence twice.
3. **Leads capped at 240 characters.** `ABSTRACT_CHARS` is the abstract's cap and the lead was
   given the same room: 57,681 tokens of leads (42% of the block) against 31,291 of the author's
   own headings, each lead longer than the heading it previewed.

## The cut

In `crates/harnessd/src/standing_notes.rs`:

| change | effect on this box |
|---|---|
| `NOTES_INDEX_BUDGET_TOKENS = 8_000`: the index's own budget, spent in `gather`'s order (newest note first); past it a file is **counted**, not listed, and one sentence at the end says how many and names `notes list` / `notes search` | 134,926 → 8,755 (24 newest notes listed, 290 counted) |
| the door becomes one word in the heading: `### {path} — N line(s), indexed: headings and line ranges only, via notes` | −8.6k |
| the derived abstract is not printed (an authored `<!-- abstract: -->` is, unchanged) | the duplicate sentence is gone |
| a lead is cut at `LEAD_CHARS = 80` at a word boundary, with an ellipsis | 57,681 → 2,137 (over the 98 rows still listed) |

In `crates/tools/src/builtins/todo.rs`: the two sentences in `todos`/`update`'s descriptions that
restated the tool description's own first paragraph are gone (todo_write 2,672 → 2,628 tokens).

## After

| section | tokens |
|---|---:|
| project notes index (24 of 314 listed, 290 counted) | 8,755 |
| tool schemas | 7,748 |
| pinned policy skill body | 1,612 |
| `AGENTS.md` (indexed, leads now capped) | 815 |
| base prompt | 643 |
| box-wide notes (indexed, leads capped) | 369 |
| standing-notes intro | 293 |
| skills index | 141 |
| first user message | 1 |
| **prefix `prefix_tokens`** | **20,632** (system 12,628 + tools 7,748 + template) |

**147,350 → 20,632 tokens, 7.1×.** System bytes 449,482 → 40,997; tools 28,930 → 28,750.
The 290 notes that no longer fit are still reachable: `notes list` names every note, `notes search`
finds one by its text, the per-round note offer still proposes one by what the session is doing,
and the sentence in the prompt says so.

## Left, with the reason

- **Tool schemas, 7,748 tokens.** `todo_write` is 2,628 of them: its `wait_on` object is spelled
  twice by design (on the row and at the top level — one schema object cloned, R518/R498), and the
  field budgets (`≤240/60/90/45` words in `todo.rs`'s `r93` tests) are what hold the rest. Cutting
  the duplicated `wait_on` copy is a schema change to a model-facing contract and is not this row.
- **The pinned policy skill's body is sent whole (1,612 tokens).** That is what "pinned as policy"
  means (`policy_skills::pinned_block`); an index of it would defeat the pin.
- **The index budget is in the session's own tokens.** On the byte vocabulary (`vocab_gguf: None`,
  fixtures) one token is one byte, so `NOTES_INDEX_BUDGET_TOKENS` is 8,000 BYTES there — the same
  rule as `NOTES_BUDGET_TOKENS` ("the session's own counter, not an estimate").
- **The pane's two forms did not change.** A note counted out by the budget is still `Indexed` on
  the standing-notes pane (its text is not in the prompt, which is what the pane claims); the
  pane's legend now says the prompt lists the newest within the budget and counts the rest. A third
  wire `NoteForm` was judged not worth a protocol bump for a label.

## The pin

`crates/harnessd/src/harness/tests/prefix_pin.rs::a_fresh_sessions_first_request_is_bounded_whatever_the_notes_directory_holds`:
a fixture workspace with **300 project notes** and every tool seated, one turn, and the bytes the
provider stub was sent (system + tool schemas) under `FIRST_REQUEST_BYTES = 48,000` (the fixture
composes 39,657; before the budget it would compose ~160,000). It also asserts the count sentence
is present and that fewer than 60 entries reach the prompt. And in
`crates/harnessd/src/standing_notes/tests.rs`, the budget's own rules: the count sentence, the
newest-first order, and that a note past the budget is counted rather than dropped silently.
