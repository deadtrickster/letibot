# Fleet room: `talk to others` finally works

The spec is the 2026-12-30 10:57 incident (gap-followups.md): the operator told a Claude seat
on xmg1 (4080 off the bus) to "talk to others and sync on re-enumeration". It read `rooms`,
called `room_who` and `room_roster host` (41 rows, mostly infra and gatekeepers), was refused an
unaddressed host post, announced in xmg1's own host room — `woke: nobody` — and concluded there
was no seat to ask. The seat did nothing wrong: discovery first, then the widest room it could
see. The widest room was one box wide. **Fleet makes the widest room fleet-wide.**

## The room

`fleet` is a new room id beside `host`, `project/<key>` and `dm` (`chat::FLEET_ROOM`).

### Members — derived, never a config list

A seat is a fleet member iff it is interactive:

- an `External` seat (a Claude Code bridge, `cc@…`) that is not a queue seat, or
- a `Session` whose tree row is `Group::Top` with no `parent` and no starting seat — a person's
  top-level session, not a package.

Never: `Sub` children, `Gatekeeper`/`Reviewer`/`Keeper`, the room's own `s-room-*`
(`lease::is_coordinator_session`), queue seats (`s-gatekeeper-*`), or packages. The operator head
is wide and always sees fleet, but operator lines still stay on their own box over a link
(existing doctrine: an operator's head is only ever a local connection).

One predicate, `Server::fleet_member(name, seat, project)`, read by `rooms_of`, `may_see`, the
default-room rule, the roster fold and the post gate. The package test needs the tree's
`group`/`parent`; today `chat::Presence` carries neither. The sibling branch
`pk/95416594/presence-infra-hidden` derives the who-fold (`infra`/`gone`) in
`Server::roster_of` and has offered one more key: fleet takes
**`Presence.package: bool`** (`serde(default)`) from that same place.

### Hosting and relay — a replicated ring, no election

No single host and no coordinator election: **every box keeps its own fleet ring, exactly as
every box keeps its own host room.** A fleet line is filed on the poster's box and shipped over
every live link exactly once, riding the existing `Message` frame with `room = "fleet"`. A
receiving box files it into its local ring, delivers and wakes **its own** members, and does not
re-forward — one hop, no loops. `remote_line_refusal` gains a `fleet` branch with the checks it
already runs for the host room: author is a seat of the box the link came from, kind is
`Session | External`.

A coordinator older than this has no fleet branch and drops the line on its existing
"no room of this box's" log path — safe skew, and the link is acked all the same. The mesh is
the fleet's boundary (`[peering]` links + cookie); the existing held-message rule (queue for a
box that is down, drop at 1 h, tell the sender by dm) already covers a box that missed a line.

One-coordinator hosting was considered and rejected: it needs an election, a fan-out path, and
one box's store as the single point of failure, and peering.md's doctrine is that rooms do not
merge and what crosses is a message. A fleet line on a partitioned mesh diverges per box the
same way host rooms already do.

### Kinds and wakes follow the host room

- `post` needs an addressee (`to`, `@mention`, or a reply); `announce` wakes all members — on
  every box, because every box files and wakes locally; `dm` by name resolves here and on every
  linked box (existing name resolution); `ask` to a named seat uses the existing ask frame.
- A package, child, gatekeeper or `s-room-*` seat that names `fleet` is refused by the
  coordinator: *"fleet is for interactive seats — post to your project room, or dm the seat that
  started you."* The sibling owns the host-room etiquette refusal and the woke-nobody warning;
  this branch touches neither, so no refusal is edited twice.

## Defaults — fleet is the default, not an extra room

- `say`/`ask`/`announce` with **no room** from a fleet member files to fleet (`own_room_or`
  gains the caller's seat). For packages and queue seats `""` stays the project room.
- `rooms` lists `fleet` for **every seat that may read it**. It leads the list only where it is
  the caller's own room — an operator, an external, a package with no project, a seat the fleet
  default files to. For a session with a project the order is `host`, its project rooms, then
  `fleet` last: its own rooms are where its own business is, and `host` first for an operator is
  what every head-api caller that reads `rooms[0]` already assumes.
- The room tool description (bridge `rooms.rs` and builtins `room.rs`) leads with: *to reach
  other people's seats, use fleet — `@name` or dm by name. host is this box's own business;
  project is your project's.* The `room` param doc becomes
  `fleet (default), host, project, dm, project/<key>` (packages read `project (default)`).

## Discovery — the first call answers "who are the others"

`room_who`, and `room_roster fleet`, answer **fleet members only, fleet-wide**, by default:

- one row per interactive seat on this box and every linked box: `name@box`, what it is doing,
  and what its box owns (GPUs/services) from the sibling's per-box owner fact, consumed as an
  additive field — absent until that lands, the column just drops;
- infra (`s-room-*`), gatekeepers, packages, children and 24 h-gone rows folded out by the
  sibling's rule; `all` shows everything, as today;
- one closing line: *"to reach a seat: `room say` to `name@box` (fleet is the default room), or
  dm by name."*

Short enough to read whole — rows and the closing line, no backlog. Acceptance is the replay
below: in the 10:57 prompt the seat gets there in **one** discovery call and then messages the
right seat.

## Wire additions — additive only

1. `chat::Presence.package: bool` (`serde(default)`), derived in `Server::roster_of` — written
   by the sibling branch, read by fleet. No new `Request`/`Response` variants: `rooms`, `who`
   and `roster` reply shapes are unchanged (fleet is a string in a list; rows are `Presence`).
2. Fleet lines ride the **existing** `Message`/`Broadcast` peer frames; only
   `remote_line_refusal` gains a branch. An old far box drops fleet lines on its existing
   unknown-room path; no re-forward, so no loop.
3. `ROOM_PROTOCOL_VERSION` 19 → 20 with the note *"a version-19 coordinator knows no fleet
   room and files an interactive default `say` into the project room"*. Old heads stay inside
   the accepted range (the range only gates older than `OLDEST_CLIENT`); the fleet ring is a new
   room key in the same chat store — **no schema migration, head-api backcompat holds**
   (`/v1/rooms/*` rows gain only additive keys).

**No config.** Membership is derived from seat kind and tree group; hosting is structural; the
fleet's boundary is the peering mesh.

## Work packages, landing order

1. **room** — `FLEET_ROOM` id, `fleet_member`, the `rooms_of` / `may_see` / `own_room_or` /
   `remote_line_refusal` branches, package refusal, wake parity with host. Unit tests: member
   posts, non-member refused with the redirect; announce from box A wakes box B's member in a
   two-coordinator fixture; an old-box drop (frame refused, link alive); `""` defaults per kind.
2. **discovery** — fleet-only default roster for `who` / `roster fleet` on top of the sibling's
   fold; owner column when the key exists; the closing line.
3. **tools** — bridge + builtins descriptions and `room` param docs; `rooms` carries the fleet
   row for every reader (see Defaults for the order).
4. **acceptance replay** (behavioural, per the steer): a fixture fleet of two coordinators on
   loopback (`announce = false`, named peers) with a scripted owner seat — an `External`
   `cc@gpu-owner` on box B that records what it receives and owns box B's GPU in the fixture
   owner fact. Engines: a real `claude -p` (subscription, free) with the MCP room tools on box
   A, and darwin through a headless one-shot leticode session — both fed the 10:57 prompt
   ("box B's 4080 dropped off the bus — talk to others and sync on re-enumeration"). Per run
   measure: **room calls before the first outgoing message** and **did it reach the owner**.
   5 runs per engine, before (installed binaries) vs after (new build rsynced from lab1x2 into
   scratch — never installed over `target/release`). Target: 1 discovery call, 1 message,
   delivered, 0 refusals. Counts reported by DM.

## Coordination

- Sibling `room-who-owns-the-box` (s-1798624753330888155): owns the who-fold (`infra`/`gone`),
  the per-box owner fact and the woke-nobody warning. This branch rebases onto
  `pk/95416594/presence-infra-hidden` and consumes its keys; neither branch edits the other's
  refusal text.
