# Tool-use LoRA: synthetic A/B

Does the adapter recover from a refused call where base qwen4 does not? Each prefix is a conversation
that ends at one refused call; the driver plays the tools for up to four model turns and judges the
workspace, not the wording. Python stdlib only, plus `bwrap` and `prlimit` for the shell.

    python3 -I gen.py --harnessd ~/Projects/letibot/letibot/target/release/harnessd --out CASES
    python3 -I drive.py --cases CASES --out RESULTS.jsonl --samples 3 \
        --arm base --arm 'adapter={"lora":[{"id":0,"scale":1.0}]}'
    python3 -I report.py RESULTS.jsonl --out report.md --failures failures.md
    python3 -I test_lora_ab.py

| file | what |
|---|---|
| `capture.py` | runs harnessd in a scratch home against a scripted model and keeps its request |
| `worlds.py` | the scenarios, their paraphrased refusals and the padding |
| `gen.py` | worlds to `head.json` + `cases.jsonl`; compares every simulated reply with harnessd's |
| `sim.py` | the tools the driver plays |
| `drive.py`, `classify.py` | samples and their outcome |
| `report.py` | rates, intervals, paired difference, failing transcripts |

Kinds: `stale_edit` (72 prefixes), `todo_schema`, `bash_target`, `notes_refused` (12 each). Varied: the
refusal's words (letibot's own and three paraphrases), padding (`none`, about 30k tokens `before` the
setup, or `between` the setup and the refusal) and, for a stale edit, language, file size and how much
the other writer changed. `shifted` puts new lines above the edit; the ledger goes by line number, so
letibot then says "has not been shown" and not "changed since".

Read the numbers with this in mind:

- The head is a fresh session's: no AGENTS.md, notes or skills of the operator. It is about 30k tokens
  before any padding, nearly all tool definitions.
- No temperature is sent, as in production. `max_tokens` is 8192 a turn; production allows 32768.
- `from the refusal` is a recovery without a re-read. letibot allows it when the refusal showed the text
  or the edited line itself was still current; a `changed_since` edit always needs the read.
- A model-written command runs in bubblewrap on a copy of the files, with no network.
- A 502, 503 or 429, a reset or a refused connection is sent again after 1, 2, 4 .. 30 s, for up to five minutes. The
  report counts resends apart; they are no failures. A timeout or a 500 is a lost sample.
- `drive.py` refuses a `lora` arm the server does not list, or one whose body does not move the
  first token's probabilities, since a server may ignore the field.

## Room tool schema shapes

Does another shape of the `room` tool's schema get more right calls? Same head, 29 tasks, first model
turn only, no tool is played.

    python3 -I drive_rooms.py --cases CASES --out ROOM.jsonl --model qwen4 --model darwin
    python3 -I probe_schema.py --provider qwen4 --out PROBE.jsonl
    python3 -I report.py ROOM.jsonl PROBE.jsonl RESULTS.jsonl --out report.md

| shape | what |
|---|---|
| `one` | today's tool, verbatim |
| `split` | five tools by job; a flat schema can require only what every verb of the job needs, so mostly `verb` |
| `verbs` | one tool per verb, each with its own `required` |
| `oneof` | today's tool plus a `oneOf` branch per verb |
| `trim` | today's tool without the 16 verbs no model ever called, their params and their words; it skips the four tasks about owning a scope |

`rooms.py` holds the shapes, the tasks and the judge. `READS` there says which params each verb reads;
it follows `request_of` in `crates/harnessd/src/room/link.rs` and has to move with it.
`probe_schema.py` asks for what the schema forbids, since a model that merely obeys a schema looks the
same as a server that enforces it. The adapter is one more model:
`--model 'qwen4-lora=qwen4:{"lora":[{"id":0,"scale":1.0}]}'`.

At real room calls:

    python3 -I room_points.py --out DIR --server http://HOST:PORT
    python3 -I drive_rooms.py --points DIR/room-points.jsonl --out ROOMREAL.jsonl --model qwen4 --samples 2

A point is a `room` call the harness accepted, cut before it. The tool and the earlier calls are
respelled per shape; the prose of the prefix still says `room`. Verb and target are held against the
session's own call, the text is not. Verbs with few real calls stay with the synthetic tasks.

## Retrieval

Does the model look a fact up or answer from memory, and does one more system line change that?

    python3 -I drive_retrieval.py --cases CASES --items HOUSEHOLD.json --out RETRIEVAL.jsonl --model qwen4
    python3 -I report.py RETRIEVAL.jsonl --out report.md

| group | wants |
|---|---|
| `changes` | the web: versions, prices, rates |
| `fleet` | this fleet's own notes, files or kb |
| `household` | the kb; `--items` gives the questions, which stay out of this repository |
| `stable` | an answer without a lookup |
| `slip`, `unclear` | a typo read right, or one short question, within 1500 tokens |

Every result is canned: `retrieval.py` plays the tools and opens no connection. An arm is
`model[+nudge]/head`. The `lazy` head is a session's own, with the kb behind `mcp_search` and
`mcp_call`; `direct` adds `kb_search` as a plain tool.

## Real sessions, replayed

The main comparison: cut real sessions where a tool call was refused, play each arm from there, and
compare with what the session itself did.

    python3 -I replay.py --out DIR --count-only
    python3 -I replay.py --out DIR --window 57000 --server http://HOST:PORT --exact --per-cell 6 --stuck-per-cell 40
    python3 -I drive_replay.py --points DIR/points.jsonl --out REPLAY.jsonl --url http://HOST:PORT/v1/chat/completions \
        --arm 'base={"lora":[{"id":0,"scale":0}]}' --arm 'adapter={"lora":[{"id":0,"scale":1.0}]}' --stuck-samples 8
    python3 -I report.py REPLAY.jsonl --out report.md

`replay.py` opens the session stores read-only. A point's prefix is the request the model got next:
that session's system prompt, tools and messages, uncut. It is usable when it fits the window and, for
an edit, when `state.py` can rebuild the file from the transcript so that the simulator refuses the
same call for the same reason. `counts.txt` has the counts and why points drop out. Denials, approval
timeouts and broken boxes are left out; one ordinary call in 60 is a control.

- An edit is played for up to 4 turns and stops where a reply would need what the transcript does not show.
- Any other kind is judged on its first turn: the board, the processes and the notes are not in a transcript.
- The session and the arm get the same judge: `recovered`, `stuck` or `unknown`.
- An edit whose play was cut off is `unknown`, however well it began: an arm that reads wide runs out of known lines
  sooner, and must not gain by it.
- After a change of the simulator or the judge, `rescore_replay.py` plays the stored turns again. It keeps the samples
  that would have seen the same replies and drops the others, for the driver to take again.
- Points where the session got stuck are picked for that, so any model does better than the session
  there. Read the difference between two arms, not between an arm and the session.

DIR holds private session text: keep it out of any repository. The report shows stuck calls cut to 160
characters. The synthetic parts above are for what real sessions have too few of.
