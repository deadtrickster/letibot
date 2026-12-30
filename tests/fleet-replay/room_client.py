#!/usr/bin/env python3
"""The fixture's room client: one External seat on the coordinator's wire.

The wire is one JSON frame per line - a `Request` out, a `Response` in
(`crates/room/src/wire.rs`). An External seat's name is `speaker.session`, so a script can be
`cc@gpu-owner` without a daemon, a worktree or a model behind it. That is the cheapest owner
seat the replay can have: its replies are a fixed string, so the measurement never depends on
what a model decided to say.

    room_client.py ping   SOCKET                      is a coordinator answering, and what it calls this box
    room_client.py who    SOCKET                      the live seats, one per line
    room_client.py mesh   SOCKET                      the peering links, as JSON
    room_client.py dm     SOCKET TO TEXT              send one dm from a throwaway External seat
    room_client.py serve  SOCKET LOG NAME [NICK]       the scripted owner seat

`serve` appends one TSV row per line it is delivered (ts_ms, seq, room, author, seat kind,
names_you, names_owner, `to`, text) and answers the author with `ack`, an fyi dm. It never
exits on its own: the harness stops it by pid.
"""

import json
import os
import socket
import sys
import time
import uuid

PROTOCOL = 19


class Room:
    """One connection to a coordinator: `call` for a round trip, `pushes` for what it sends."""

    def __init__(self, path, name, nick="", timeout=10.0):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(timeout)
        self.sock.connect(path)
        self.buf = b""
        self.hello(name, nick)

    def patient(self):
        """Wait as long as it takes: a seat that reads a room has no deadline of its own."""
        self.sock.settimeout(None)

    def hello(self, name, nick):
        self.send(
            {
                "type": "hello",
                "protocol": PROTOCOL,
                "speaker": {"session": name, "parent": None},
                "room": "",
                "seat": "external",
                "token": None,
                "share": False,
                "id": "",
                "nick": nick,
            }
        )
        first = self.recv()
        if first is None or first.get("type") != "welcome":
            raise SystemExit(f"no welcome from the coordinator: {first}")
        self.welcome = first

    def send(self, frame):
        self.sock.sendall((json.dumps(frame) + "\n").encode())

    def recv(self):
        """The next frame, or None when the coordinator closed the connection."""
        while True:
            nl = self.buf.find(b"\n")
            if nl >= 0:
                line, self.buf = self.buf[:nl], self.buf[nl + 1 :]
                if line.strip():
                    return json.loads(line)
            chunk = self.sock.recv(65536)
            if not chunk:
                return None
            self.buf += chunk

    def call(self, frame, pushes=None):
        """One round trip. Pushed frames met on the way are handed to `pushes` and skipped."""
        self.send(frame)
        while True:
            reply = self.recv()
            if reply is None:
                return {"type": "closed"}
            if reply.get("type") in ("chat", "event", "mark_moved"):
                if pushes is not None:
                    pushes(reply)
                continue
            return reply


def one(mode, argv):
    path = argv[0]
    room = Room(path, f"cc@fixture-{mode}")
    if mode == "ping":
        got = room.call({"type": "rooms"})
        names = [r.get("id") for r in got.get("rows", [])]
        print(
            json.dumps(
                {
                    "protocol": room.welcome.get("protocol"),
                    "identity": room.welcome.get("identity", ""),
                    "instance": room.welcome.get("instance"),
                    "rooms": names,
                },
                ensure_ascii=False,
            )
        )
        return 0
    if mode == "who":
        got = room.call({"type": "who", "all": True})
        for row in got.get("rows", []):
            print(json.dumps(row, ensure_ascii=False))
        return 0
    if mode == "mesh":
        got = room.call({"type": "mesh"})
        print(json.dumps(got, ensure_ascii=False))
        return 0
    if mode == "dm":
        # The fixture's own self-test: a dm from this box to a named seat on another. A reply of
        # `said` means the coordinator accepted it; the owner seat's log says whether it arrived.
        to, text = argv[1], argv[2]
        got = room.call(
            {
                "type": "say",
                "id": str(uuid.uuid4()),
                "room": "",
                "to": to,
                "text": text,
                "kind": "fyi",
            }
        )
        print(json.dumps(got, ensure_ascii=False))
        return 0
    raise SystemExit(f"unknown mode {mode}")


def owner_label(name):
    """The word a line has to contain to be said to name the owner: `cc@gpu-owner` -> `gpu-owner`."""
    return name.rsplit("@", 1)[-1] if "@" in name else name


def serve(argv):
    path, log_path, name = argv[0], argv[1], argv[2]
    nick = argv[3] if len(argv) > 3 else ""
    label = owner_label(name)
    room = Room(path, name, nick)
    room.patient()
    # The seat is only a seat once the coordinator holds the connection: say so in the log so a
    # reader can tell "the owner never got it" from "the owner was never there".
    with open(log_path, "a", encoding="utf-8") as log:
        stamp = int(time.time() * 1000)
        log.write(
            "\t".join(
                [str(stamp), "0", "-", name, "seat-open", "n", "n", "", room.welcome.get("identity", "")]
            )
            + "\n"
        )
        log.flush()
        while True:
            frame = room.recv()
            if frame is None:
                return 1
            if frame.get("type") != "chat":
                continue
            msg = frame.get("message", {})
            text = " ".join((msg.get("text") or "").split())
            to = msg.get("to") or ""
            author = msg.get("author", "")
            names_owner = "y" if (label in text.lower() or label in to.lower()) else "n"
            names_you = "y" if frame.get("names_you") else "n"
            log.write(
                "\t".join(
                    [
                        str(int(time.time() * 1000)),
                        str(msg.get("seq", 0)),
                        msg.get("room", ""),
                        author,
                        msg.get("kind", ""),
                        names_you,
                        names_owner,
                        to,
                        text,
                    ]
                )
                + "\n"
            )
            log.flush()
            # Ack the author privately. A line the owner itself said is not answered: that would
            # be a conversation with nobody in it.
            if author and author != name:
                room.send(
                    {
                        "type": "say",
                        "id": str(uuid.uuid4()),
                        "room": "",
                        "to": author,
                        "text": f"ack from {name}",
                        "kind": "fyi",
                    }
                )


def main(argv):
    if len(argv) < 2:
        raise SystemExit(__doc__)
    mode = argv[0]
    if mode == "serve":
        return serve(argv[1:])
    return one(mode, argv[1:])


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
