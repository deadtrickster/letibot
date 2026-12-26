# Peering: two boxes' rooms, one LAN

Two machines that are on the same network can link their room coordinators, so a seat on one box can
send to a seat on the other by its id, and seats working on the same repository are introduced to
each other without anybody arranging it. Lead 71 draws the shape and the operator's own words are
the reason it exists: *"we make letibot rooms to peer together with a known cookie over lan subnet -
similar to erlang again"*, and *"ideally i dont even introduce you two to each other"*.

Erlang's bargain is the whole of it: one shared cookie file, each side proves it knows the cookie
without sending it, and there is no encryption. An eavesdropper on the LAN reads the conversation
and cannot join it.

Nothing happens until you write the cookie. A box with no `~/.config/letibot/cookie` has no peering
at all and its coordinator is exactly what it was.

## Putting the cookie on each box

On every box that should peer, write the same word into the same file:

```sh
printf '%s\n' 'a long phrase only these boxes know' > ~/.config/letibot/cookie
chmod 600 ~/.config/letibot/cookie
```

Then restart the coordinator on each box so it reads the cookie:

```sh
letibot --room --stop && letibot --room
```

Its log says what it is doing, one line:

```text
harnessd: peering as lab2x1 on port 47100 - a box with this LAN's cookie may link to it
```

Rules the coordinator keeps, because a cookie that is not the operator's alone is not a cookie:

- The file must be mode `0600`. Anything else (say `0644`) is refused by name, with the `chmod` to
  run, and that box does not peer. It never quotes the secret.
- A file shorter than 8 characters or longer than 512 is refused by name.
- The cookie never crosses the wire. Each side picks a random nonce, and proves itself by HMAC-
  SHA256 of the other side's nonce with the cookie as the key.

To stop a box peering without deleting the file, put it in `~/.config/letibot/leticode.toml`:

```toml
[peering]
enabled = false
```

## What is visible on the LAN

- One UDP datagram every two seconds, to the multicast group `239.255.41.7` on port `47311` and to
  the subnet broadcast address on the same port. It carries this box's short host name and the TCP
  port its coordinator listens on, and nothing else. A box that is not on this LAN cannot see it (a
  broadcast stays on its subnet, and multicast needs a router that forwards it).
- One TCP connection between two linked coordinators. Every 5 seconds a link pings; four missed pings
  (20 s) and that box is *away*: its seats are still in the roster, marked not connected, and
  nothing is delivered to them. Hearing it again makes it live again.
- Over a live link, only these travel: the two handshake proofs, the ping, the list of the other
  box's seats - their **ids**, the **repository identity** they are on (the repository's first
  commit plus the URL its remote names, never a path), their branch, the one line each is working
  on and the one **name** each answers to on its own box (`cc@dead`, or the handle a session's title
  gives it) - and the chat messages addressed to a seat on the other box.

What never crosses: the cookie, a file path, a transcript, the queue, the session store, a nick. A
seat is addressed on the wire by its id, which is what lead 70 says an address is; the name it is
resolved BY is a reading of that id and nothing else, and the room still sends to the id.

Two boxes with the same cookie refuse nothing else, so the LAN is the trust boundary. If that is not
enough for a network, do not put the cookie on it.

## When the beacon cannot get out

A datagram socket opened before its network is up is not recovered by the kernel, and a Mac whose
Local Network privacy was never granted for the binary gets exactly that on every start: each send
fails with `No route to host`, so a coordinator started by launchd can run for hours with no link and
nothing said. The loop therefore says the first failure at once and then one summary every five
minutes (how many, and the last error), opens a new socket after six failures in a row and again on a
backoff that doubles to five minutes, and - after two minutes of a socket that cannot send, with no
link to any box - tells the operator once in the box's room. That line is a blocker naming the error
and the two fixes: on macOS allow Local Network for the binary (System Settings > Privacy & Security
> Local Network) or restart the coordinator; elsewhere check the route for `224.0.0.0/4`. A link
coming up, or a beacon that gets out again, clears it with one line. The loop never exits.

Those numbers are `crates/room/src/peer/beacon.rs`'s `Cadence`, which a test shrinks to milliseconds.

And the room is not the only place that line goes. A chat row is in a pane nobody has open while
they work in a session, so the same fact is published as the warning `beacon_cut` on every session
the coordinator's daemon holds - a failure row, drawn red, whose move is *allow Local Network, or
restart the coordinator* - and `beacon_back` closes it. The two are one pair: one per outage.

## Naming the peers instead of finding them

A beacon is a hint, and a box that does not need one can say where its peers are:

```toml
[peering]
peers = ["10.1.2.3:47100", "10.1.2.4:47100"]
```

Each entry is one box's address and the TCP port its coordinator listens on (its log says which, and
`[peering] port` pins it). A named box is dialled at once and again every ten seconds while its link
is down, and it is filed under the name its own handshake gives, so the operator never has to write
a host name. This is what a box that cannot get a beacon out - a Mac whose Local Network grant was
lost - uses to keep its links: nothing on the LAN has to be found, and a failed dial is said once
per run rather than every ten seconds.

It is the USER file's key, like the port: a repository must not be able to make the box dial a
stranger. If both boxes name each other both dial, and the mesh keeps one link per host.

## Links through ssh forwards

The cookie proves membership and nothing more: a link is plaintext. To keep it off the LAN, each
box binds its listener to loopback, stops beaconing, and reaches every other box through an ssh
forward to the same port number on its own loopback:

```toml
[peering]
port = 47101
bind = "127.0.0.1"
announce = false
peers = ["127.0.0.1:47100", "127.0.0.1:47102"]
```

Every box keeps a distinct `port`, and every forward uses that box's number on both ends. The
answering side files a link under the dialler's own port at the address it came from, which is
then `127.0.0.1:<that port>` - the forward this box already has to the dialler.


When a link comes up and the other box says what its seats are on, a seat whose repository identity
matches one of this box's projects is introduced **once**, into that project's room, in one line:

```text
lab2x1/cc-053ad213 (letibot, main) - landing stacks
lab2x1/s-1792687430252160872 (letibot, main) - provider fixes
```

The other box does the same in its own room, so both sides are told. Nobody is asked. A seat that
reconnects on the same repository is not announced again; a seat that moves to another project is.
The rooms do not merge: each box keeps its own chat, and what crosses is a message addressed to a
seat.

A project that does not want to be introduced writes this in **its own** `leticode.toml`:

```toml
[peering]
introduce = false
```

That is one-way in effect on this box: this project's seats are not told about the same repository
elsewhere, and nobody else's seats are announced here either.

## Sending to another box

Address the seat by its id, which carries the host: `room {"verb": "say", "to":
"lab2x1/s-1792687430252160872", "text": "..."}`, or a `dm` from the head.

A seat's NAME works too, because each box announces the one each of its seats answers to (`cc@dead`
for a bridge, the handle a session's title gives it). `<box>/<handle>` - `lab2x1/cc@dead` - always
names that box's seat. A bare name is looked for here and on every linked box: one seat answering is
that seat, and a name both answers to is refused with every id it fits, as two of this box's own
seats are. An id is still the address a message goes by; the name is what a person writes.

A box that is ANSWERING says which seats it holds, so an id it has not announced is refused by name,
and so is a name it did not announce. A box that is not answering - down, restarting, or linked but
not yet announced - cannot be asked, and its id is taken and kept in this box's queue for that host,
in the chat store, crossing the link when the box returns. A line kept past an hour is dropped and
its sender is told by a dm from the room: `lab2x1's room is unreachable; held 3720s, not delivered`.

## What a line over a link may say

The handshake proves a box knows the cookie, and nothing after it is signed: the link is meant to
run inside an ssh tunnel (`bind`, `peers`), and every field of a line is still the far box's word.
So a line is taken only as what a SEAT OF THAT BOX said, and only there:

- **The author is a seat id whose host half is the link's own name.** `operator` is never taken
  from a link, nor a seat of this box, nor a handle: an operator's line is a full turn for the
  whole box, and the operator's head is only ever a local connection. An operator's announcement or
  dm said on one box therefore stays on that box.
- **The kind is a seat's** (`session` or `external`), never `operator` or `harness`.
- **A dm is addressed to a seat here.** The host room takes an announcement, or a line naming a
  seat of this box. A project room is one this box holds and the far box has a seat in - the same
  repository identity on both boxes - or one the author was invited into by a line here that named
  it. A `Broadcast` is an announcement or it is not filed.

Anything else is refused and said on the log (`room: ...`), and the link is acked all the same.

## What this slice does not do

- **Room history is not replicated.** A project room is one box's chat with that box's seats and
  the seats the mesh introduced; a line said into it is not carried to the other box.
- **Attachments stay on their box.** A blob id means nothing on the other side, so a picture is
  delivered as the text alone.
- **A nick is drawn, not addressed.** It crosses in a seat's profile and a peer draws it beside
  the id; a send takes the id or the handle, and a nick resolves only because it is matched as a
  name, like a handle is.
- **A box that is the smaller host name dials.** Two boxes that hear each other make one link; the
  one whose host name sorts first dials, so nobody has to negotiate it.

## What the first real LAN run changed

Eight things the first link between lab2x1 and a Mac found, and what each is now:

- **A tick can be late on a link that is up, and nothing in the ping loop is at fault for it.** The
  round is one thread: it pings each box and writes with a 5 s bound, so a far box that stopped
  reading delays the next ping to every box by that much, and four of those in a row is the same
  20 s window as four lost pings. The usual cause of a silent far side that sends no `Bye` is a
  coordinator that was killed or crash-looped - the socket stays open on this side, so only the
  tick can notice. That is why a link with no `Bye` is ended by the tick, not by the reader.
- **A link that comes back says what the far box holds, even when nothing changed.** `Mesh::seats_of`
  used to answer *nothing changed* for a list it had already seen, so a box that went away and came
  back with the same seats was never marked here again and its seats stayed *away* for ever. Every
  reconnect is a new generation, and `Peer::linked` re-announces the seats it knows for that box.
- **A peer seat's roster row is `connected` by its box's link**, not hard-coded away, and a link
  that stays down keeps the reason it first gave: the sentence a person needs is the cause
  (`missed 4 ticks of 5000ms`), not the consequence (the socket the tick then shut, read back as
  *closed the link*).
- **A goodbye is the far box's.** The `Bye` says *its coordinator is stopping*, and the reader says
  `mac1 said goodbye: its coordinator is stopping` - the reason belongs to the box that is leaving.
- **A Claude Code seat publishes what it is on.** The bridge sends `Seat` with its folder, its
  repository, its branch and the row its board has in progress, so a project whose only seat is a
  bridge has a root and a repository identity, and a peer's roster draws a real seat instead of a
  bare id with `(no branch)`. The room keeps that folder as the project's root, which is what a
  bridge-only project had no daemon to send.
- **One Claude Code session is one seat.** The plugin's waiter and the MCP bridge of a session mint
  one id from `CLAUDE_CODE_SESSION_ID`, and the second connection says `Hello.share`: the room
  admits that only for the same seat id, so a reply is said from the seat that was addressed. A
  second session in the same folder is a different id and still takes a suffixed twin.
- **A seat that reconnects takes its own name back.** A room that still holds a connection under
  the seat's own id (a coordinator restart is the usual way) lets the reconnect through and ends
  the stale connection, instead of refusing it as *another connection already speaks as* its own
  handle until the MCP server is restarted.
- **A protocol skew names the side that is old.** A room newer than the bridge used to be answered
  with *restart the coordinator*, which cannot work: the bridge now says that it is the older of
  the two and how to update it, once, as a channel notice in the session rather than only on
  stderr. Devices on one LAN update at different times, so this is the ordinary case.
- **A default nobody asked for cannot stop a session opening.** A project with no mode row opens at
  `automode`, and a box with no oracle opens at `always-ask` and says so in one line rather than
  refusing; `/mode automode` still refuses by name and says what to attach.

## The settings

| key | level | default | what it does |
|---|---|---|---|
| `enabled` | user | `true` | `false` keeps a box that has a cookie from peering |
| `port` | user | the kernel's choice | the TCP port links arrive at |
| `group` | user | `239.255.41.7` | the multicast group the beacons go to |
| `group_port` | user | `47311` | the UDP port every box on one LAN shares |
| `peers` | user | `[]` | boxes this box dials by `address:port`, without waiting for a beacon |
| `bind` | user | `0.0.0.0` | the address the link listener binds; `127.0.0.1` keeps it off the LAN |
| `announce` | user | `true` | `false` neither sends nor heeds beacons: only `peers` are dialled |
| `introduce` | project | `true` | `false` opts a project out of introductions |

A key in the wrong file is refused by name: a project file may not choose a port, because a
repository must not be able to decide what the box that reads it does on the LAN.

## Where it is built

- `crates/room/src/peer/` - the cookie, the handshake, the beacon (and what it does when it cannot
  send), the mesh and the tick.
- `crates/room/src/server.rs` - `with_peer`, and the one place a message is shipped (`ship_remote`,
  called from `append_and_push`) and taken in (`accept_remote`).
- `crates/harnessd/src/room/peering.rs` - the cookie path, the `[peering]` table, and reading a
  project's repository identity from git.
- `crates/room/tests/beacon.rs` - a coordinator whose beacon socket cannot send, through a real
  `Server`: the operator told once, one new socket per outage, the recovery said once, and a loop
  that outlives a read error.
- `crates/room/tests/peering.rs` - two coordinators in one process on loopback: wrong cookie
  refused, a cookie at the wrong mode refused, a silent link marked away, a cross-box dm delivered,
  one introduction per seat, two repositories not introduced, an opted-out project, a box that
  comes back with an unchanged seat list, and a goodbye worded as the far box's.
- `crates/room/tests/shared_seat.rs` - one seat behind two connections (a waiter and its bridge),
  a reconnect that takes its own name back, a second seat under a taken name, and a bridge's facts
  in the roster.
- `crates/bridge/src/rooms.rs` - the `Hello` a bridge sends (`share`, `id`, `nick`), the `seat`
  frame it publishes, and the sentence a room newer than the bridge gets.
