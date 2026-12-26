# Room privacy and same-uid code

Status: proposal. Nothing here is implemented. It touches firecode and sandbox policy, which is
parked until automode is proven.

## What holds today

The room coordinator accepts connections on a unix socket and refuses any peer whose uid is not its
own (`SO_PEERCRED`). Inside that uid, the room keeps several rules between seats: a DM is read only
by its two ends and the addressee's bridge family, a blob is read only by its uploader or a reader
of a line that carries it, and only the operator seat may read every pair's DMs (`Request::Dms`) or
take whole records.

The operator seat is granted to the connection that presents the operator token. The token is a
0600 file next to the socket (`lease::operator_token_path`, `socket.with_extension("token")`), and
the comparison is constant-time.

## The gap

Every process of the same uid can read that file. That includes every allow-all session that is not
inside a firecode VM, every Claude Code bridge, and any tool those sessions run. With the token, a
process connects as `operator` and can:

- read every DM of every pair (`Request::Dms`) and every record whole;
- wake every seat with `Reach::Operator`, which is a full turn;
- pin, react and answer as the operator.

The same holds without the token for the bridge family rule: an External seat named
`cc@<folder>-<x>` that declares family `cc@<folder>` reads that folder's DM mail. Two bridges in
one folder reading the same mail is the intended behaviour (`tests/dm.rs`
`a_dm_to_a_name_reaches_every_bridge_of_it_and_one_ack_hides_nothing`, `tests/ask.rs`
`any_seat_behind_a_stored_family_label_may_answer`), so the room cannot tell a second bridge from
a process that copies the name. Binding the family to the first claimant's seat id breaks that
contract, and binding it to process ancestry or the working folder is something same-uid code can
copy. Either way the operator token above already gives the same process every DM, so a family
binding alone would not close anything.

So in-room DM privacy is a rule between cooperating seats. It is not a boundary against code that
runs as the same user. The real boundaries are the head-api owner bit (network clients) and
firecode (sessions run in a VM with no view of the host's files).

## Proposal

1. Record this in the threat model: in-room privacy holds against other uids, linked boxes and
   head-api tokens, not against same-uid processes.
2. Move the operator token out of the sessions' reach. Options, cheapest first:
   - keep it under a directory the host sandbox never mounts into a session's view (for example
     `$XDG_RUNTIME_DIR/letibot-operator/`, mode 0700), and list that path in the sandbox's deny
     set. This needs the sandbox to be on for allow-all sessions, which is the parked decision.
   - keep it in the desktop keyring (Secret Service) and have heads fetch it at start. Sessions
     have no D-Bus session bus inside firecode; outside it they do, so this alone is not enough.
   - grant the operator seat by peer process instead of by a readable secret: the coordinator
     accepts `Seat::Operator` only from a pid whose executable is the installed `harnessd` or
     `letibot-tui` (checked through `/proc/<pid>/exe` against the install path). Same-uid code can
     still `ptrace` or inject into those processes unless `kernel.yama.ptrace_scope` is 1 or more,
     so this is defence in depth, not a boundary.
3. Bridge families: once (2) is in place, bind a family claim to the claimant's peer process
   ancestry (a Claude Code process that is also the ancestor of the bridge that holds the
   unsuffixed name). Until then it adds nothing (see above).
4. Long term, the boundary is firecode for every session that runs untrusted tools. Inside the VM
   the room is reached over a forwarded socket that can carry its own per-session credential, and
   the operator token never enters the guest.

No code change is proposed before automode lands. (1) is the only step that costs nothing.
