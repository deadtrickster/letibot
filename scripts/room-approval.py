#!/usr/bin/env python3
"""The room message behind a test-change approval, read from the room's own log.

`scripts/check-test-changes.sh` refuses a landing that deletes, renames or rewrites a test. Since
the operator's ruling of 2027-01-01 the word that carries such a landing is not a sentence the
author writes: it is a citation of a room message - `approved #<seq>: <reason>` - and the seq must
resolve to a message a LEAD or the OPERATOR authored that names this branch. Three packages had
self-approved the same day, one of them attributing its own sentence to the operator.

Read-only, by construction: the room's append-only chat log is the same record `room_read` reads
back, and this opens it for reading only. No socket, no token, no lock, no write.

  room-approval.py resolve "<ok-wording>" [NAME...]   # read #<seq> out of the room log
  room-approval.py resolved [NAME...]                 # judge a pair a resolver already read

One line on stdout, tab-separated, and nothing else:

  approved<TAB><seq><TAB><author><TAB><where it was read><TAB><message text>   exit 0
  unapproved<TAB><why>                                                        exit 1

The room log is `$LETIBOT_ROOM_CHAT_LOG` (a log file, or a directory holding them) or
`$XDG_DATA_HOME`/letibot (default `~/.local/share`) `room-*.chat` with its rolled `.chat.N`
segments. Who may approve is `$LETIBOT_TEST_CHANGES_LEADS`, a comma- or space-separated list of
author names, and `operator` always: a seat's author string carries its box (`cc@letibot-d5d`), so
an entry matches that seat as well as the bare name.

The pair mode reads what a resolver that HAD the log passed along - `rcheck-iso.sh` resolves on
lab2x1 and sshes the answer, because a check box has no room store of its own. Its inputs are
`LETIBOT_TEST_CHANGES_ROOM_SEQ`, `_AUTHOR`, `_TEXT`, `_BRANCH` and `_RESOLVED_BY`. That pair is a
convenience, not a chain of trust: it is only ever as honest as the resolver that read the log,
and the record says who that was.
"""

import json
import os
import re
import sys

# The default lead seats. `cc@letibot` is this box's lead as a person names it; its author string
# in the room log carries the box's host (`cc@letibot-d5d`), which the suffix rule below matches.
DEFAULT_LEADS = "cc@letibot,letibot@lab2x1"
# `approved #1234: the reason`, with the colon optional and any case.
WORDING = re.compile(r"^\s*approved\s+#(\d+)\s*[:\-–—]?\s*(.*)$", re.IGNORECASE | re.DOTALL)
# A name shorter than this matches half the log by accident.
MIN_NAME = 3


def out_approved(seq: int, author: str, origin: str, text: str) -> int:
    print(f"approved\t{seq}\t{author}\t{origin}\t{' '.join(text.split())}")
    return 0


def out_unapproved(why: str) -> int:
    print(f"unapproved\t{why}")
    return 1


def leads() -> list:
    """Who may carry a landing: the configured lead seats, and the operator always."""
    raw = os.environ.get("LETIBOT_TEST_CHANGES_LEADS", DEFAULT_LEADS)
    names = [n.strip() for n in re.split(r"[,\s]+", raw)]
    return [n for n in names if n] + (["operator"] if "operator" not in names else [])


def author_allowed(author: str, allowed: list) -> bool:
    """The author is one of them: the name itself, or that name with its box suffixed."""
    for entry in allowed:
        if author == entry or author.startswith(entry + "-"):
            return True
    return False


def names_the_run(text: str, names: list) -> bool:
    """The message says which branch it is about: one of the names it was given appears in it."""
    low = text.lower()
    return any(n for n in names if len(n) >= MIN_NAME and n.lower() in low)


def segment_paths(base: str) -> list:
    """One log and the segments it rolled into, newest first: the file itself is the oldest and
    `.chat.N` is newer as N grows, so the highest N comes first and the base last."""
    segs = [(0, base)]
    n = 1
    while os.path.exists(f"{base}.{n}"):
        segs.append((n, f"{base}.{n}"))
        n += 1
    return [path for _, path in sorted(segs, key=lambda t: t[0], reverse=True)]


def newest_mtime(paths: list) -> float:
    """When the log was last written: the newest of its segments, since the live one is the one
    the room server is appending to."""
    times = []
    for path in paths:
        try:
            times.append(os.path.getmtime(path))
        except OSError:
            pass
    return max(times) if times else 0.0


def chat_logs() -> list:
    """Every room chat log this box holds, newest log first, each followed by its own segments."""
    where = os.environ.get("LETIBOT_ROOM_CHAT_LOG", "").strip()
    if not where:
        data = os.environ.get("XDG_DATA_HOME", "").strip() or os.path.expanduser("~/.local/share")
        where = os.path.join(data, "letibot")
    if os.path.isfile(where):
        return segment_paths(where)
    if not os.path.isdir(where):
        return []
    bases = []
    for name in os.listdir(where):
        # A `room-*.chat` and nothing else: `.chat.signals` and `.chat.state` live beside the log
        # and hold no message record, and a rolled `.chat.N` belongs to the base above it.
        if re.fullmatch(r"room-.*\.chat", name):
            bases.append(os.path.join(where, name))
    logs = []
    for base in bases:
        segs = segment_paths(base)
        logs.append((newest_mtime(segs), segs))
    logs.sort(key=lambda t: t[0], reverse=True)
    return [path for _, segs in logs for path in segs]


def find_message(seq: int, logs: list):
    """The message record with this `seq`, walking the newest log first: a box that has run more
    than one room server has more than one log, and the live one is the newest."""
    for path in logs:
        try:
            with open(path, "r", encoding="utf-8", errors="replace") as handle:
                for line in handle:
                    if f'"seq":{seq}' not in line:
                        continue
                    try:
                        msg = json.loads(line)["msg"]["message"]
                    except (ValueError, KeyError, TypeError):
                        continue
                    if msg.get("seq") == seq:
                        return msg, path
        except OSError:
            continue
    return None, None


def resolve(wording: str, names: list) -> int:
    """The wording cites a room message; read it and judge it."""
    m = WORDING.match(wording or "")
    if not m:
        return out_unapproved(
            "no room message cited: the wording must be "
            '"approved #<seq>: <reason>", with #<seq> the message the lead or the operator said'
        )
    seq = int(m.group(1))
    logs = chat_logs()
    if not logs:
        return out_unapproved(
            "the room record is not readable from here and no resolved pair was passed; "
            "run the check where the log is, or resolve it there first (rcheck-iso.sh does)"
        )
    msg, path = find_message(seq, logs)
    if msg is None:
        return out_unapproved(f"no room message #{seq} in {len(logs)} room log(s), newest {logs[0]}")
    author = str(msg.get("author", ""))
    text = str(msg.get("text", ""))
    allowed = leads()
    if not author_allowed(author, allowed):
        return out_unapproved(
            f"message #{seq} is by {author}, who is neither the lead ({', '.join(allowed)}) "
            "nor the operator"
        )
    if not names_the_run(text, names):
        return out_unapproved(
            f"message #{seq} by {author} names none of: {', '.join(n for n in names if n)}"
        )
    return out_approved(seq, author, f"read from {path}", text)


def resolved(names: list) -> int:
    """Judge the pair a resolver that had the log passed along, and the seq the wording cites."""
    env = os.environ.get
    seq = (env("LETIBOT_TEST_CHANGES_ROOM_SEQ") or "").strip()
    author = (env("LETIBOT_TEST_CHANGES_ROOM_AUTHOR") or "").strip()
    text = env("LETIBOT_TEST_CHANGES_ROOM_TEXT") or ""
    branch = (env("LETIBOT_TEST_CHANGES_ROOM_BRANCH") or "").strip()
    by = (env("LETIBOT_TEST_CHANGES_RESOLVED_BY") or "").strip()
    if not (seq and author and by):
        return out_unapproved(
            "a passed resolution needs the seq, the author and who resolved it "
            "(LETIBOT_TEST_CHANGES_ROOM_SEQ, _AUTHOR, _RESOLVED_BY)"
        )
    if not seq.isdigit():
        return out_unapproved(f"the passed seq is not a number: {seq}")
    cited = WORDING.match(env("LETIBOT_TEST_CHANGES_OK") or "")
    if cited and int(cited.group(1)) != int(seq):
        return out_unapproved(
            f"the wording cites #{cited.group(1)} but the resolution passed is #{seq}"
        )
    allowed = leads()
    if not author_allowed(author, allowed):
        return out_unapproved(
            f"message #{seq} is by {author}, who is neither the lead ({', '.join(allowed)}) "
            "nor the operator"
        )
    # The branch the resolver read the approval for is the one the lead had to name, and a person
    # writes the package's own name rather than the whole ref - the same two names a hand run is
    # checked against. A remote checkout sits on `check`, which would match half the log, so this
    # run's own ref is only looked for when the pair names no branch at all.
    if branch:
        wanted = [branch, branch.rsplit("/", 1)[-1]]
    else:
        wanted = list(names)
    if not names_the_run(text, wanted):
        return out_unapproved(
            f"message #{seq} by {author} names none of: {', '.join(n for n in wanted if n)}"
        )
    return out_approved(
        int(seq),
        author,
        f"resolved by {by} for {branch or 'a branch this box does not name'}, "
        "where the room log is; this box has no room log to read it back from",
        text,
    )


def main(argv: list) -> int:
    if len(argv) < 2 or argv[1] in ("-h", "--help"):
        sys.stdout.write(__doc__)
        return 0 if len(argv) > 1 else 2
    mode, rest = argv[1], argv[2:]
    try:
        if mode == "resolve":
            if not rest:
                return out_unapproved("usage: room-approval.py resolve \"<ok-wording>\" [NAME...]")
            return resolve(rest[0], rest[1:])
        if mode == "resolved":
            return resolved(rest)
    except Exception as e:  # noqa: BLE001 - a resolver that crashes reads as an approval gone
        return out_unapproved(f"the room record could not be read: {type(e).__name__}: {e}")
    return out_unapproved(f"unknown mode {mode!r}: expected resolve or resolved")


if __name__ == "__main__":
    sys.exit(main(sys.argv))
