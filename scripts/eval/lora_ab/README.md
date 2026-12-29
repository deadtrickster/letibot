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
- `drive.py` refuses a `lora` arm the server does not list, or one whose body does not move the
  first token's probabilities, since a server may ignore the field.
