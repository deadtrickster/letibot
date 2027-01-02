//! Which warnings are routine, and which are failures.
//! Routine: something that worked or was asked for; deleting it leaves the reader no worse off.
//!
//! The five severity roles a head has are picked here and nowhere else: [`Class::role`] is the
//! table's own answer, and a head that hard-codes a colour for a code is a second answer.

// The severity vocabulary a role is drawn from is the pane wire's, so the log, the head and a
// layer all name one set of words rather than three.
use crate::pane;

/// A warning's register, for how it is drawn. `Refused` and `Warned` sit between the two ends.
///
/// A mistyped `/qwe` must not draw the red of `ledger_chain_mismatch`. Seven codes are the reader
/// asking for something that is not there, and they fire while the operator is typing:
///
/// ```text
/// slash_refused        the verb they typed is not one
/// mode_unknown         the mode they named does not exist
/// mode_set_refused     the mode exists and this session cannot carry it
/// job_output_refused   there is no job by that id here
/// reseat_refused       there is nothing to re-seat (or the attempt did not land)
/// import_no_session    there is no such session in the other store
/// import_no_db         there is nothing to import from
/// ```
///
/// `Refused` is the answer to something the reader just did; the fix is theirs and nothing but
/// the typed line is at stake. A `Failure` is a fact about the session that typing cannot fix.
/// `mode_unpersisted` and `title_not_stored` are `Failure`: the line worked, the durable half
/// did not. Nothing moved to `Routine`, because deleting a refusal leaves the reader believing
/// a command took effect.
///
/// `Warned` is the fourth: a fact about the harness that is worth being seen and is not a thing
/// that failed. `memory_creep` is its first member. It was a `Failure` while the rule behind it
/// counted consecutive readings that rose, which every busy daemon does: 18 598 rows in the
/// metrics database against 445 for `memory_high`, 86 of them inside six hours across 24 of 62
/// daemons, on daemons whose live heap was flat while their resident fell back to the same
/// 400 MiB every few minutes. A register that fires on normal work is not a signal, and a reader
/// who sees a failure a day learns to ignore failures; deleting the notice was the other option
/// and was refused, because a floor that really rises has to stay visible. So it is drawn in the
/// warning register, kept out of the red, and still reaches the developer log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Housekeeping, a command's own answer, or a hiccup being handled. Drawn in the
    /// dim register - no mark, no red.
    Routine,
    /// The reader asked for something that is not there, and the fix is theirs. Drawn
    /// in the notice register - a mark, no red - because it is the *answer* to what they
    /// typed, and the sentence already says what to do instead.
    Refused,
    /// Something did not work, did not happen, or could not be checked, and what is at
    /// risk is the session rather than the line. Drawn as a failure: red, prefixed `!`.
    Failure,
    /// The harness measuring itself and the number is not where it should be: worth being
    /// seen, drawn in the amber, and not a fault - no act of anybody's failed and no reader
    /// has a move. `memory_creep`, the daemon's resident floor rising.
    Warned,
}

impl Class {
    pub fn is_routine(self) -> bool {
        matches!(self, Class::Routine)
    }

    /// The red one. What a reader is being asked to *stop for* - and the reason the
    /// middle register exists is so this answer stays rare enough to carry that weight.
    pub fn is_failure(self) -> bool {
        matches!(self, Class::Failure)
    }

    /// The reader's own line coming back. It is answered on the status line, since the answer
    /// to what somebody just typed is not a turn of the conversation.
    pub fn is_refused(self) -> bool {
        matches!(self, Class::Refused)
    }

    /// Worth being seen, and not a fault. The register `memory_creep` sits in: the daemon's own
    /// measurement of a floor that is rising, said as a warning because a daemon does not fail
    /// by holding memory it has not given back, and said at all because a floor that keeps
    /// rising is how a daemon ends up killed by the kernel.
    pub fn is_warned(self) -> bool {
        matches!(self, Class::Warned)
    }

    /// The role this register is drawn in - the one place a warning's class picks a colour.
    /// `Routine` asks nothing of the reader, so it is [`pane::Role::Info`]; `Refused` and
    /// `Warned` are both worth knowing and neither is a fault, so both take the amber; only a
    /// real failure spends the red.
    pub fn role(self) -> pane::Role {
        match self {
            Class::Routine => pane::Role::Info,
            Class::Refused => pane::Role::Warning,
            Class::Warned => pane::Role::Warning,
            Class::Failure => pane::Role::Failure,
        }
    }
}

/// What a code asks of the reader - the second half of every drawn line, which is
/// "what happened - what to do".
///
/// A code with no move a person can make is not the operator's: it is a developer's diagnostic,
/// and it belongs in the daemon's log and in `/notes` rather than in the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// The move, in the reader's own words. Short, because it is drawn after the fact on one line.
    Do(&'static str),
    /// Nothing is asked: a report of something that worked or was asked for.
    Nothing,
    /// No reader can act on it - the harness measuring itself. Never drawn as a row.
    Developer,
}

/// The split. One row per code; a code that is not here is drawn quiet (`Class::Routine`) and
/// asks nothing (`Action::Nothing`). Routine first; each row carries the reason it is where it is,
/// the register it is drawn in, and what the reader can do about it.
pub const TABLE: &[(&str, Class, Action)] = &[
    // ───────────────────────── routine ─────────────────────────
    //
    // Housekeeping the session does by design: nothing here is the reader's line answered.
    ("auto_compact", Class::Routine, Action::Nothing),
    ("compacted", Class::Routine, Action::Nothing),
    // Codex folded its own thread: no transcript forks, so the notice alone marks the place.
    ("codex_compacted", Class::Routine, Action::Nothing),
    // A compact layer's pin past the budget was cut, and the cut said: the budget doing its job.
    ("compaction_pin_cut", Class::Routine, Action::Nothing),
    // A fold about to run, and why: the wall, a refusal for length, which fold was chosen. A
    // head keeps it as the state behind the progress line, so one compaction leaves one row;
    // a head that does not know the code draws the sentence, as it did before.
    ("compacting", Class::Routine, Action::Nothing),
    // A fold whose own estimate said its base fitted and whose measurement said otherwise, with the
    // items the base spends the room on named. Its own code because that comparison is news the
    // `auto_compact` escalation does not carry, and because the next rung is chosen for it already -
    // the operator's move is needed only if it repeats. Said once per fold.
    (
        "compaction_estimate_missed",
        Class::Failure,
        Action::Do("lower the tail share, or raise the window"),
    ),
    // The summary turn answered with no text, so the fold was refused and nothing was dropped.
    // The window it was to free is still full, which is the reader's to act on.
    (
        "compaction_empty_summary",
        Class::Failure,
        Action::Do("`/compact` tries again"),
    ),
    // A compaction asked for mid-turn, waiting for that turn to end. State behind the status row.
    ("compaction_pending", Class::Routine, Action::Nothing),
    // The built-in embedding model is being fetched for the first time; said once at start.
    ("embedder_fetching", Class::Routine, Action::Nothing),
    // A plugin or a model misbehaved and the harness handled it: a layer that failed while
    // the one below answered, a candidate the shadow gate refused, a pane whose view the host
    // refused, a model that refused an image. Hiccups handled, nothing at risk.
    ("plugin_layer", Class::Routine, Action::Nothing),
    ("plugin_refused", Class::Routine, Action::Nothing),
    ("plugin_view_refused", Class::Routine, Action::Nothing),
    ("model_refused_images", Class::Routine, Action::Nothing),
    // A door whose own chat template refuses a system message after the conversation's start: the
    // summary turn's instruction is the usual one, and the door is flipped to send later system
    // items as user turns for the rest of the daemon's life. Handled - the refusal is the door
    // teaching the daemon its shape - and the operator can say it in `providers.toml` instead.
    ("model_refused_mid_system", Class::Routine, Action::Nothing),
    // A door that requires `reasoning_content` on the history it is sent, refusing a conversation
    // built on another door. Handled - the round went again once in this door's shape, and every
    // later request sends that shape - so the operator is told what changed and why.
    ("model_refused_reasoning", Class::Routine, Action::Nothing),
    // A delta-turn door re-prefilled the whole conversation: the server lost the state, did not
    // take the delta, or the history changed. Handled - the full body went once - and said so the
    // cost of the slow turn has a reason.
    ("model_full_reprefill", Class::Routine, Action::Nothing),
    // A model wrote its tool call as DSML text and this daemon could not read it as a call, so the
    // call did not run and the turn stopped with the intention left in the answer. The block is
    // quoted there; what has to change is on the door — its parser, or the model's own markup.
    (
        "model_call_markup",
        Class::Failure,
        Action::Do("fix the door's tool-call parsing"),
    ),
    // A lifecycle layer's `say` (`lifecycle_<event>`, read by its family): the sentence is also
    // sent to the model as a note, so it is that note restated.
    ("lifecycle", Class::Routine, Action::Nothing),
    // A lifecycle layer asked for an act this session cannot perform: nothing was done, and the
    // layer is the one that has to change.
    (
        "lifecycle_refused",
        Class::Routine,
        Action::Do("fix the layer, or `plugin disable`"),
    ),
    // A look a plugin declared that the gate would not run: the layer is told through its
    // look result and the session once per (layer, program, reason). The gate did its job and
    // the layer is the one that has to change.
    (
        "plugin_look",
        Class::Routine,
        Action::Do("fix the look, or `plugin disable`"),
    ),
    // A layer that was pinned and is not any more: its bytes changed after the pin, so
    // every call it makes is adjudicated again until somebody pins what is there now. Said
    // once per (layer, bytes), never per poll.
    (
        "plugin_untrusted",
        Class::Routine,
        Action::Do("pin it as it is now, or disable it"),
    ),
    // The fold saying what it is doing while it does it: the half, its items and its
    // tokens to read, and then what the half answered. Deleting it loses only the reason a
    // silent wait was minutes long.
    ("compact_half", Class::Routine, Action::Nothing),
    // The operator's own call ran, with the size disclosure: the count of context they
    // just chose to buy, said while they can still act on it.
    ("operator_call_ran", Class::Routine, Action::Nothing),
    // The operator's mark was taken (`/fb`, alt-g / alt-b) - the confirmation
    // both heads draw. Routine: it answers what the operator just did, and it worked.
    ("feedback", Class::Routine, Action::Nothing),
    // The operator's own `!` line ran, and the note says what it put in the conversation.
    // The command's own failure, if it had one, is on the `ToolResult` row it produced.
    ("operator_shell_ran", Class::Routine, Action::Nothing),
    // The `!` line ran but its rows could not be recorded. A failure, and the same one
    // the door's `operator_call_abandoned` is: the work happened and the record of it is
    // what is missing.
    (
        "operator_shell_failed",
        Class::Failure,
        Action::Do("run it again; its rows were lost"),
    ),
    // The daemon cannot tell whether the operator's own run is waiting for a line: one of
    // its processes belongs to another user, so no card can be raised. A check that did not
    // happen - the way in is `!send`.
    (
        "operator_run_unreadable",
        Class::Failure,
        Action::Do("use `!send` to answer it"),
    ),
    // The operator's own acts that failed: a door call not
    // admitted or not runnable, and a `!` line holding the daemon's one worker.
    (
        "operator_call_failed",
        Class::Failure,
        Action::Do("send the line again when it is free"),
    ),
    (
        "operator_shell_on_worker",
        Class::Failure,
        Action::Do("let this run end first"),
    ),
    // The review queue's session did not open - so nothing in the merge queue is reviewed by
    // this daemon, and from a head that looks exactly like a queue with nothing to review. Said
    // once per reason (`Sessions::ensure_gatekeeper`), on the daemon's own session.
    (
        "review_queue_not_open",
        Class::Failure,
        Action::Do("restart the daemon"),
    ),
    // The merge queue could not reach its store (`database is locked`, or a table it
    // cannot read). The queue waits, retries and says this once per reason; nothing moves
    // while it stands.
    (
        "merge_queue_store_error",
        Class::Failure,
        Action::Do("restart the daemon if it stands"),
    ),
    // The harness's half of the same report: a tool call the idle sweep closed out because
    // its executor was gone, and a plan the store did not take - the durable half missing, and
    // a fired condition left unwritten fires again after a restart.
    (
        "calls_abandoned",
        Class::Failure,
        Action::Do("call the tool again"),
    ),
    (
        "todos_not_stored",
        Class::Failure,
        Action::Do("write the plan again"),
    ),
    // An MCP server that did not start, a project file's servers left unstarted, or an
    // `.mcp.json` that would not parse: tools the reader configured are not offered.
    (
        "mcp_server",
        Class::Failure,
        Action::Do("fix the server's table, or trust the checkout"),
    ),
    // Three ways something did not land where it was meant to: words a turn took and did
    // not read (they ride the next turn), a round's context measurement the store refused, and
    // a fork whose rows are not all stored.
    ("steering_carried", Class::Failure, Action::Nothing),
    ("context_not_stored", Class::Failure, Action::Nothing),
    // The limit hook failed, so the fixed rules decide the episode; or its state or notice row
    // was not written, so a restart loses what it decided.
    (
        "limit_hook_fallback",
        Class::Failure,
        Action::Do("fix the limit hook, or `plugin disable`"),
    ),
    (
        "limit_hook_unsaved",
        Class::Failure,
        Action::Do("check the session's logs directory"),
    ),
    // The session row's limit state was not written or not read back, so a restart loses a park.
    (
        "limit_state_unsaved",
        Class::Failure,
        Action::Do("check the session store"),
    ),
    (
        "limit_state_unread",
        Class::Failure,
        Action::Do("check the session store"),
    ),
    // A limit fork took none of the prompts the session had not read: they stay here, not lost.
    (
        "limit_new_session_queue_not_carried",
        Class::Failure,
        Action::Do("send them again in the new session"),
    ),
    (
        "fork_unstored",
        Class::Failure,
        Action::Do("check the transcript"),
    ),
    // The context a conversation was first sent is not in the store: a restart composes it anew.
    (
        "late_unpinned",
        Class::Failure,
        Action::Do("check the session store"),
    ),
    // A background job's row did not land, so a `when: job` todo row may not be released
    // after a restart; and the merge queue could not be read for a pane - an empty pane
    // that means *unread*.
    (
        "job_not_recorded",
        Class::Failure,
        Action::Do("wait by the call's own handle"),
    ),
    (
        "merge_queue_unreadable",
        Class::Failure,
        Action::Do("reopen the pane, or restart"),
    ),
    // Refused, both: the reader's own act, answered. A `/todo` move naming a row the model
    // has since rewritten, and a command a subagent does not run - its parent owns them.
    (
        "todo_move_unresolved",
        Class::Refused,
        Action::Do("read the board and move that row"),
    ),
    // A driving head's board write the session would not take: the head's own act, answered.
    (
        "driver_todos_refused",
        Class::Refused,
        Action::Do("read the board and write the rows again"),
    ),
    (
        "child_door_refused",
        Class::Refused,
        Action::Do("ask the parent session instead"),
    ),
    // The compaction also picked up the tools this daemon now seats, and the second
    // summary turn `/reseat` would have cost was not paid. It is a *report of a
    // repair that succeeded* - the compaction's own second half.
    ("reseated", Class::Routine, Action::Nothing),
    // `/clear` landed: the operator's own act, answered - the conversation was replaced by a
    // fresh one for the same session, and this is the boundary row where the old one ended. A
    // report of a fork that succeeded, `reseated`'s register one verb along.
    ("cleared", Class::Routine, Action::Nothing),
    // The evidence for a refused frame was written where somebody can read it. The
    // refusal is the failure and it is said elsewhere; this is the capture working.
    ("frame_capture_written", Class::Routine, Action::Developer),
    // Capture is switched off, so nothing was written. A disclosure of configuration  -
    // the code above, one branch along.
    ("frame_capture_disabled", Class::Routine, Action::Developer),
    // A provider's refusal or limit, its status, code and message kept with keys redacted: the
    // daemon log holds it past a restart, so the next diagnosis reads it instead of inferring it.
    ("provider_refusal_body", Class::Routine, Action::Developer),
    // A breaker lifted, by whom and which directions stopped being refused: a verb typed and
    // answered, in the same family as `mode_set`. The session can ask again, which is the news.
    ("breaker_reopened", Class::Routine, Action::Nothing),
    // A command the operator typed, answered: `mode_set` where the point moved, and
    // `mode_set_next_session_only` where it moved for *later* sessions because this one cannot
    // carry it.
    ("mode_set", Class::Routine, Action::Nothing),
    (
        "mode_set_next_session_only",
        Class::Routine,
        Action::Nothing,
    ),
    // A consented `allow-all` is this session's and was deliberately NOT written to the
    // project row. Consent is the thing working; the row not moving is the point.
    ("mode_session_only", Class::Routine, Action::Nothing),
    // A confirmation another head asked for, and its two answers: `mode_confirmed` is the
    // person agreeing and `mode_declined` a person declining - the card working, not a fault.
    // `mode_unconfirmed` stays a Failure: a yes the session could not carry.
    ("mode_confirmed", Class::Routine, Action::Nothing),
    ("mode_declined", Class::Routine, Action::Nothing),
    (
        "mode_unconfirmed",
        Class::Failure,
        Action::Do("`/mode` again from a head"),
    ),
    // A confirmation nobody could be asked about: a program wanted the point and the
    // session has no other head, so nothing was attempted. `mode_consent_refused` is the other
    // half - an answer from a head that was not asked.
    ("mode_confirm_refused", Class::Routine, Action::Nothing),
    // An `allow-all` put back on a session whose earlier confirm is already on record: the record
    // working exactly as it should, with nothing left for anyone to do.
    ("mode_restored", Class::Routine, Action::Nothing),
    // A take-back of a confirmation already settled, or not the asker's own: the answer came
    // first, or the id was wrong. Nothing moved.
    ("mode_withdraw_refused", Class::Routine, Action::Nothing),
    (
        "mode_consent_refused",
        Class::Refused,
        Action::Do("`/mode` again from here"),
    ),
    // A usage limit the provider put a time on: the session is parked until the reset and the turn
    // is owed again there. Nothing failed and nothing was lost - the wait IS the handling.
    ("limit_park", Class::Routine, Action::Nothing),
    // A self-hosted door is down and the turn is waiting for it: the wait IS the handling.
    ("self_door_waiting", Class::Routine, Action::Nothing),
    // The door answered again and the turn goes on; the wait's notice comes down with it.
    ("self_door_back", Class::Routine, Action::Nothing),
    // A provider that had a trouble notice standing answered a request or a probe: it comes down.
    ("provider_answered", Class::Routine, Action::Nothing),
    // The door stayed down for the whole restart window: the turn ended, the session keeps watching.
    ("self_door_down", Class::Failure, Action::Nothing),
    // The door answered after the turn ended: the offer to resume it, one tap on a head.
    (
        "provider_back",
        Class::Routine,
        Action::Do("`/retry` resumes the turn it stopped"),
    ),
    // The reset came, and the turn the park stopped went on by itself.
    ("limit_resumed", Class::Routine, Action::Nothing),
    // A switch a limit forced was undone once the limited model's own instant had passed.
    ("limit_returned", Class::Routine, Action::Nothing),
    // Esc on a parked session: the parked turn ended before the reset, its rows kept.
    ("limit_park_interrupted", Class::Routine, Action::Nothing),
    // A park's early re-try was answered: the limit cleared before the reset it named.
    ("limit_cleared_early", Class::Routine, Action::Nothing),
    // A re-try was answered and the reset was never the provider's own instant: the limit is over.
    ("limit_cleared", Class::Routine, Action::Nothing),
    // The plan still reports the window spent, so the parked turn is held rather than sent again.
    ("limit_park_held", Class::Routine, Action::Nothing),
    // A switch off the parked model: the parked turn goes on there without waiting for the reset.
    ("limit_unparked", Class::Routine, Action::Nothing),
    // A rate limit that named no instant: the long beat before the round is taken again. Past the
    // few the config allows, the turn fails under its own name.
    ("limit_retry", Class::Routine, Action::Nothing),
    // A door's published price window turned - the expensive hours began, or the off-peak ones did.
    // Nothing failed and nothing is asked of the reader: it is a fact about the hour they are
    // working in, said once, and the fix (if there is one) is to do the cheap work later.
    ("price_window", Class::Routine, Action::Nothing),
    // A `limit_decide` layer's answer to a refusal, the end of its episode, and the new session
    // it asked for: the hook deciding is the handling, as the fixed rules' park is.
    ("limit_hook", Class::Routine, Action::Nothing),
    ("limit_hook_done", Class::Routine, Action::Nothing),
    ("limit_new_session", Class::Routine, Action::Nothing),
    // A park kept across a daemon restart: the parked turn is owed again at the same reset.
    ("limit_park_restored", Class::Routine, Action::Nothing),
    // Three of the provider's four troubles, as a type (`SessionEvent::ProviderTrouble`): the wait
    // IS the handling and nothing is at risk. While one is being handled it is one LIVE line and no
    // row at all, so these rows are only what a head reads when one arrives outside a ladder. The
    // fourth, `provider_quota`, is a failure - no wait lifts a spent account.
    ("provider_rate_limit", Class::Routine, Action::Nothing),
    // The claude engine's own: its usage limit is the provider's in other words, and the next
    // prompt resumes a process the reaper closed.
    ("claude_limit", Class::Routine, Action::Nothing),
    ("claude_reaped", Class::Routine, Action::Nothing),
    // A request Claude Code sends again by itself: the wait is the handling.
    ("claude_retry", Class::Routine, Action::Nothing),
    // Claude Code ended a turn on `--max-turns`: the bound the operator set did its job, and the
    // sentence says how to go on.
    ("claude_turn_cap", Class::Routine, Action::Nothing),
    // The build's rules moved under a seated session: the bytes it was seated with stay in force
    // and the new wording lands at its next fold or an explicit `/reseat`. By design, nothing at
    // risk, and the sentence says which - so the box's own hum is not painted as a fault.
    ("rules_move_deferred", Class::Routine, Action::Nothing),
    // The prompt this turn sends against the one the turn before sent: wherever the two part, every
    // row behind the cut re-prefills, and this one line says so - once per turn, whatever moved the
    // bytes (a re-seat allowed, a late tier re-read, a `/model` switch). Records only; the decision
    // is `auto_reseat_before_turn`'s, so it is no fault of the reader's.
    ("prefix_break", Class::Routine, Action::Nothing),
    // Codex's own notices - `warning`, `configWarning`, the `error` status notice - passed
    // through. A turn that truly fails ends on its own red line, so these stay said-once news.
    ("codex", Class::Routine, Action::Nothing),
    // An approval Codex raised, declined by the standing refusal because letibot has no approval
    // cards for Codex yet: the sandbox stays read-only and the turn goes on, so it is news, not
    // a fault, until the cards exist.
    ("codex_approval", Class::Routine, Action::Nothing),
    // The stop the operator asked for did not happen; the sentence carries Claude Code's reason.
    ("claude_task_stop_refused", Class::Refused, Action::Nothing),
    ("provider_timeout", Class::Routine, Action::Nothing),
    ("provider_stall", Class::Routine, Action::Nothing),
    // The ladder is out and the session moved to the first name in `[fallback]` that answers: a
    // move, said once, with the refusal that caused it in the sentence.
    (
        "model_fallback",
        Class::Routine,
        Action::Do("`/models` moves the session back"),
    ),
    // A `[fallback]` name the session could not take, with the reason: the ladder is still trying,
    // so this is why it is not going *there* rather than a fault of its own.
    ("model_fallback_skip", Class::Routine, Action::Nothing),
    // The account a `[fallback]` move moved off ANSWERED again, so the move is over and the session
    // went back to the model its person chose. Said because a move nobody says ends reads as a
    // permanent change of model - which is how a topped-up key left a session on its fallback door.
    ("fallback_home", Class::Routine, Action::Nothing),
    // `max_concurrent` on this door and the server says every seat is working: the round
    // waits for one, said once per wait with the numbers. The wait IS the handling.
    ("model_seat_wait", Class::Routine, Action::Nothing),
    // The door has a seat limit and the server answered no `/slots`, so nothing is known about its
    // seats and the round goes anyway - said once per server, not once per round.
    ("model_seat_unknown", Class::Routine, Action::Nothing),
    // The seat wait's bound is spent and the round is sent into the full server rather than park
    // the session: slower than a seat, and said, which a silent queue is not.
    ("model_seat_overrun", Class::Routine, Action::Nothing),
    // A MOVE onto a door whose seats are all working is refused with the numbers: the session
    // stays where it was rather than join a queue nobody can see.
    (
        "model_seat_full",
        Class::Refused,
        Action::Do("`/models` names a door with a seat free, or `[fallback]`"),
    ),
    // The ladder is spent, the server is still retryable and there is no other name to move to: the
    // wait before the round is taken again, one step per `[provider] endpoint_waits`. The wait IS
    // the handling; `model_endpoint_retry` is the red half, for when the last wait is spent too.
    ("endpoint_wait", Class::Routine, Action::Nothing),
    // The session store was busy and a turn is waiting to write its rows: the wait IS the
    // handling, nothing is lost (the rows are in memory), and if the store stays wedged the
    // turn fails under its own name.
    ("store_busy_wait", Class::Routine, Action::Nothing),
    // Another session of this daemon is waiting on the store, so this one waits behind it:
    // the same wait seen from the next session in line.
    ("store_busy_queue", Class::Routine, Action::Nothing),
    // The operator typed a provider key on the masked card and it was saved - the ask
    // working, said once so the file it went to is on the record.
    ("provider_key_saved", Class::Routine, Action::Nothing),
    // The key card was closed with no key: the operator's own answer, and the turn says
    // what happens instead.
    (
        "provider_key_refused",
        Class::Refused,
        Action::Do("send the key from the card"),
    ),
    // A provider that has not started answering, said while it is still silent: nothing
    // failed, the request is open and the round is still running. Filing it as a failure would
    // mark a session as having gone wrong for the crime of waiting.
    ("model_slow_first_byte", Class::Routine, Action::Nothing),
    // The same silence on a stream that had BEGUN answering: the round produced tokens and then the
    // door stopped sending. Routine for the same reason as the row above - the request is open.
    ("model_stream_stalled", Class::Routine, Action::Nothing),
    // The same silence, at the moment it cost the round: the prompt is being sent AGAIN, with a
    // longer first-byte deadline than the attempt that just expired. Said once per retry,
    // and bounded - an unbounded version of this sentence is exactly the bug it reports.
    ("first_byte_retry", Class::Routine, Action::Nothing),
    // The daemon could not fetch models.dev. Nothing the reader did, and nothing they can do:
    // the cache that is there is what every session goes on planning against, and the task tries
    // again within the hour. Said once a day rather than once an hour - see `catalogue_refresh`.
    ("catalogue_refresh_failed", Class::Failure, Action::Nothing),
    // A refresh moved a provider's default to a newer model: news, not a fault, and nothing to do
    // unless the person wants the old one back with a `model =` line.
    ("catalogue_default_moved", Class::Routine, Action::Nothing),
    // `providers.toml` will not parse, or names a door it cannot build: the model list keeps the rows
    // it had, so a door the operator just added is not on the picker until the file is fixed. Said
    // once per edit - see `Harness::follow_providers`.
    (
        "providers_file_refused",
        Class::Failure,
        Action::Do("fix the file; the list follows at the next /models"),
    ),
    // A `[provider.<name>]` key this build has never heard of: the file a NEWER build wrote, read by
    // an older daemon. Nothing was refused - the door loads and every key this build reads is
    // used, only this one is not - so it is routine beside the red one above, said by the same
    // follow, once per edit.
    (
        "provider_keys_ignored",
        Class::Routine,
        Action::Do("update letibot, or drop the key; the door loads without it"),
    ),
    // `providers.toml` moved the door this session is on - its address, its protocol or its key -
    // and the client was built again from the file, so the NEXT request goes to the new door.
    // News, not a fault: the file is followed instead of frozen at daemon start. The re-prefill is
    // named because the operator reads it exactly when the next answer is slow.
    ("provider_door_moved", Class::Routine, Action::Nothing),
    // `leticode.toml` moved this session's deadlines or picture caps, and the client was built
    // again with them: the next request is given the file's numbers. News, not a fault.
    ("provider_deadlines_moved", Class::Routine, Action::Nothing),
    // A `leticode.toml` level that will not parse: the read keeps the last clean copy, or the
    // built-in defaults when there is none, so the session runs on settings the file no longer
    // says. The copy standing in is a degradation the operator has to see and fix, not housekeeping.
    (
        "config_fallback",
        Class::Failure,
        Action::Do("fix or remove the line; the next read follows it"),
    ),
    // The provider refused a model it does not carry: the turn did not run, and the person picks
    // one the message lists or sets a `model =` line.
    (
        "model_not_carried",
        Class::Failure,
        Action::Do("pick a model the provider carries (/models)"),
    ),
    // Their interrupt and their promote arrived between turns, so there was nothing to
    // stop or move. The operator's own act, and a no-op.
    ("interrupt_idle", Class::Routine, Action::Nothing),
    // A stop took the session's children with it: the downward edge of a supervision tree,
    // reporting an act somebody asked for. See `stop_children_first`.
    ("subagents_stopped", Class::Routine, Action::Nothing),
    // And the messages kept for a child stopped before it started went with it: one that never
    // opens never reads them, and the stop's own answer carries the count.
    ("task_message_dropped", Class::Routine, Action::Nothing),
    // What a child's estate became: the jobs and monitors it still held ended with it, and
    // the ones in an `explicit` scope are the parent's now - or one could not be handed over and
    // is running unwatched. That last clause is why this is not the quiet register.
    (
        "subagent_left_over",
        Class::Failure,
        Action::Do("watch the one left running"),
    ),
    // A child was woken for a settlement and the turn that would have read it failed: the
    // settlement is still queued and the next wake finds it, but a notice it was owed did not
    // reach it.
    ("wake_failed", Class::Failure, Action::Nothing),
    // A child was due its idle plan-check and the turn that carries it failed: the check is
    // spent rather than lost, but the sentence saying its plan is unfinished did not reach the
    // model, and a child has no worker to report that.
    (
        "todo_check_failed",
        Class::Failure,
        Action::Do("read the plan yourself"),
    ),
    // A model said its context is full again, after the harness told it the measured fill:
    // the first time it is told and the turn continues; the second goes to the operator,
    // because a correction repeated is a loop and not a correction.
    (
        "context_claim_repeated",
        Class::Failure,
        Action::Do("`/compact` the session by hand"),
    ),
    ("promote_idle", Class::Routine, Action::Nothing),
    // A promote routed, not answered here: the operator's Ctrl+O arrived while their own
    // run is in flight, so the worker leaves the flag for that run's wait loop to take.
    ("promote_in_flight", Class::Routine, Action::Nothing),
    // The operator's Esc reached a daemon whose run had already ended: their own act, a no-op.
    ("nothing_to_interrupt", Class::Routine, Action::Nothing),
    // A parent's message to a subagent that had already finished: the runner refuses these
    // by name, so this is the race it cannot close. Nothing went wrong - the parent's next
    // `task_result` reads a finished child and says so.
    ("message_idle", Class::Routine, Action::Nothing),
    // A refusing verdict that reached NOBODY: the row is written and the message carrying
    // the complaints could not be sent to the child that wrote the branch or the root that
    // enqueued it, so the entry waits for a person. A refusal that reached the root is not this.
    (
        "refusal_undelivered",
        Class::Failure,
        Action::Do("read the refusal here"),
    ),
    // A finished `task_start` child's branch is in the merge queue, said to the parent that
    // started it: it reports something that worked and says where the work went. The same fact
    // is on the queue pane and in `task_result`.
    ("merge_queued", Class::Routine, Action::Nothing),
    // A finished child's branch could NOT be enqueued: the store would not open, or this
    // daemon has no `--store`. The branch is safe in its worktree and nothing will land it,
    // which the reader cannot fix by typing something else.
    (
        "merge_not_queued",
        Class::Failure,
        Action::Do("enqueue the branch by hand"),
    ),
    // The merge queue serving again after `merge_queue_store_error` - see that row.
    ("merge_queue_recovered", Class::Routine, Action::Nothing),
    // The model proposing the project's queue target (`propose_target`): the
    // exact `[queue] target = "…"` lines for the operator to choose. A proposal, not a fault  -
    // nothing failed, and the decision it asks for is the operator's.
    (
        "queue_target_proposed",
        Class::Routine,
        Action::Do("pick a line and put it in `[queue]`"),
    ),
    // The two queues' raises. A review or landing that cannot run, a target RED, a reviewer
    // that cannot decide, a `[queue]` table that does not parse, a build that does not match the
    // store: nothing moves while they stand. `queue_lease_lost` is Routine - still served.
    (
        "queue_blocked",
        Class::Failure,
        Action::Do("fix what the sentence names"),
    ),
    (
        "target_red",
        Class::Failure,
        Action::Do("fix the target's branch"),
    ),
    (
        "queue_needs_human",
        Class::Failure,
        Action::Do("answer the queue's question"),
    ),
    (
        "queue_settings_unreadable",
        Class::Failure,
        Action::Do("fix the `[queue]` table"),
    ),
    (
        "queue_wrong_build",
        Class::Failure,
        Action::Do("restart on the store's build"),
    ),
    ("queue_lease_lost", Class::Routine, Action::Nothing),
    // A target the gate could not judge: its own setup failed, or its step was killed before
    // it judged the code. Nothing lands until it is gated again, and never as `target_red`,
    // because the code was not judged red.
    (
        "gate_setup_failed",
        Class::Failure,
        Action::Do("fix the setup and `regate`"),
    ),
    (
        "gate_killed",
        Class::Failure,
        Action::Do("`regate` the target"),
    ),
    // Queue failures: a gate that timed out or could not judge for
    // another cause, a branch that does not rebase or whose landing gate failed, a push or an
    // install that failed. `target_green` and `queue_branch_kept` are Routine: reports.
    (
        "target_timed_out",
        Class::Failure,
        Action::Do("`regate`, or raise the timeout"),
    ),
    (
        "target_unjudged",
        Class::Failure,
        Action::Do("`regate` the target"),
    ),
    (
        "merge_conflict",
        Class::Failure,
        Action::Do("rebase the branch and enqueue it"),
    ),
    (
        "merge_failed",
        Class::Failure,
        Action::Do("fix what the gate's log names"),
    ),
    (
        "queue_push_failed",
        Class::Failure,
        Action::Do("enqueue the branch again"),
    ),
    (
        "queue_install_failed",
        Class::Failure,
        Action::Do("read its log and `regate`"),
    ),
    ("target_green", Class::Routine, Action::Nothing),
    ("queue_branch_kept", Class::Routine, Action::Nothing),
    // A row whose branch somebody put on the target by hand: the queue settles it instead of
    // gating work that is already there. Routine - it is the author's own landing, reported.
    ("queue_already_on_target", Class::Routine, Action::Nothing),
    // A session's workspace is gone - said when it opens or wakes on a directory
    // that no longer exists. A Failure: nothing the session runs can work until somebody acts.
    (
        "workspace_gone",
        Class::Failure,
        Action::Do("give it a workspace that exists"),
    ),
    // A session the daemon could not open: nothing runs in it until it is opened again. Its rows
    // are kept, so the fix is to deal with the named cause and reopen it.
    (
        "open_failed",
        Class::Failure,
        Action::Do("fix the cause it names, then reopen the session"),
    ),
    // A session asked for a boundary and did not get one: on a Mac it runs unconfined and every
    // command that runs code is decided per command, on Linux the seat is refused. The fix is the
    // operator's.
    (
        "boundary_absent",
        Class::Failure,
        Action::Do("run it where a boundary is possible"),
    ),
    // A session whose shell was withheld because this daemon holds no delegated cgroup: the
    // session opens (it can be talked to) and cannot run a command until the operator fixes the
    // user manager or the box's cgroup delegation. A Failure, for `boundary_absent`'s reason.
    (
        "shell_withheld",
        Class::Failure,
        Action::Do("fix the user manager's cgroup delegation, then restart"),
    ),
    // A session that runs unconfined by design: a `leticode` seat that seats no command, said once
    // by the top-level session. A disclosure of the state the session was asked to be in, so Routine.
    ("unconfined_session", Class::Routine, Action::Nothing),
    // The seat opened without a GitHub token: `gh auth token` gave none, so `git push` and `gh`
    // cannot authenticate. The fix is the operator's (`gh auth login`).
    (
        "gh_token_absent",
        Class::Failure,
        Action::Do("`gh auth login`, then restart"),
    ),
    // A message between sessions that the turn did not read, and the durable half of it:
    // `message_carried` are words written into the transcript instead of riding the next turn,
    // and `message_not_stored` is those words not landing in the transcript at all.
    ("message_carried", Class::Failure, Action::Nothing),
    (
        "message_not_stored",
        Class::Failure,
        Action::Do("say it again if it still matters"),
    ),
    // A message sent on a child's queue but not written to the store: the child hears it live,
    // and a daemon restart before it does loses it.
    (
        "task_message_not_kept",
        Class::Failure,
        Action::Do("say it again if a restart interrupts the child"),
    ),
    // A queued prompt the journal has not saved: a daemon restart before the save loses it.
    (
        "prompt_not_saved",
        Class::Failure,
        Action::Do("keep a copy until it runs"),
    ),
    // A file the operator chipped into a prompt was not there when it was sent: the model
    // read a sentence naming a file it was never given. Only the operator can put it back, and
    // the row says which one.
    (
        "attachment_refused",
        Class::Failure,
        Action::Do("attach the file and send again"),
    ),
    // The daemon's boot: each step from the socket's bind to the worker's start, and the
    // start itself, are Routine - a head draws them as the tail's line. A boot that failed
    // after the socket was bound is a Failure: the session will not run.
    ("daemon_starting", Class::Routine, Action::Nothing),
    ("daemon_started", Class::Routine, Action::Nothing),
    (
        "daemon_start_failed",
        Class::Failure,
        Action::Do("read the log and start it again"),
    ),
    // This daemon's binary is older than the store it is serving, and it went on serving it:
    // the store's reader floor says older code still reads it, and `letibot --stop` is the fix.
    // Drawn as STATE on the status row, said on every attach.
    (
        "store_newer",
        Class::Failure,
        Action::Do("restart: `letibot --stop`"),
    ),
    // A review waiting for a free VM slot: the row went back to `waiting` and is asked
    // again, said once per wait. Past thirty minutes it is `queue_vm_slots_exhausted`, a Failure
    // - slots are not freeing on their own.
    ("queue_waiting_for_vm", Class::Routine, Action::Nothing),
    (
        "queue_vm_slots_exhausted",
        Class::Failure,
        Action::Do("free a slot, or raise `vm_slots`"),
    ),
    // A review waiting for the MODEL it reviews with: the reviewer refused with a usage limit that
    // has a reset, so the row waits instead of spending an attempt. Said once per wait; the reset
    // is in the sentence, and the queue re-asks the door until it says it has room.
    ("queue_reviewer_limited", Class::Routine, Action::Nothing),
    // A claim about the corpus rather than about the session: an operator's own call was
    // admitted and the head that asked went away before reporting what it did. The session is
    // fine, and a claim on the record is not.
    (
        "operator_call_abandoned",
        Class::Failure,
        Action::Do("make the call from a head"),
    ),
    // Somebody asked this daemon to stop. The session is on disk and `/continue` reopens
    // it; the sentence exists so that a session ending is not a session disappearing.
    (
        "daemon_stopping",
        Class::Routine,
        Action::Do("`/continue` reopens the session"),
    ),
    // What the stop ended on its way out: a command was in flight, so it was ended rather
    // than waited for. The operator asked for this, so it is not a fault.
    ("daemon_stopping_runs", Class::Routine, Action::Nothing),
    // A turn ended itself because its daemon was leaving on the package scope's age bound, at the
    // round boundary rather than in the middle of one. Nothing failed and nothing was lost: the
    // rows to the boundary are kept, and the next message starts the session again.
    (
        "scope_age_break",
        Class::Routine,
        Action::Do("`/continue`, or the lead's next message, starts it again"),
    ),
    // A restart of a VM-placed session ended its jobs: a VM's processes cannot outlive it.
    ("restart_vm_jobs", Class::Routine, Action::Nothing),
    // The store's own notes about what opening or resuming did - the workspace it took
    // from the row, the title, the seat. Facts about where you are.
    ("resume_note", Class::Routine, Action::Nothing),
    ("open_note", Class::Routine, Action::Nothing),
    // A skill's own folder could not join the confined view, so its scripts will not run.
    ("skill_dir_unbound", Class::Failure, Action::Nothing),
    // What a daemon restart brought back, or only reminded the model of: a fact about where
    // the session stands after a restart the operator made. A child that could not come back is
    // said in the detail and is not a fault of this session.
    ("restart_restored", Class::Routine, Action::Nothing),
    (
        "restart_reminded",
        Class::Routine,
        Action::Do("bring back only what matters"),
    ),
    // A restart that had nothing to restore, said for the clock: the daemon came back at a
    // time and what was running was nothing. Its own word, because `restart_reminded` over an
    // empty list would draw *"reminded: nothing"*.
    ("restart_nothing", Class::Routine, Action::Nothing),
    // The daemon re-executed onto the build installed over it, and this session was reopened.
    ("daemon_updated", Class::Routine, Action::Nothing),
    // The session's message 0 is not the one this daemon would compose now: a session keeps
    // the prefix it was created with, and the remedy is a verb the operator has (`/reseat`).
    // Written by `Harness::open` through `prefix_fingerprint`.
    (
        "prefix_stale",
        Class::Routine,
        Action::Do("`/reseat` rebuilds the prompt"),
    ),
    // The operator chose to wait for the next compaction rather than re-seat now: live state on
    // the status row, taken down by the fold that moves the prompt.
    ("reseat_at_compaction", Class::Routine, Action::Nothing),
    // The same finding for a child nothing is running. No reseat card: `/reseat` on a stopped child
    // would rebuild the prompt and run no turn; the prompt moves when the session runs again.
    ("prefix_stale_idle", Class::Routine, Action::Nothing),
    // A wall the prompt goes on past - compacted, room for the next turn, continuations
    // left: one routine line, not a red failure. The wall that
    // ends the prompt is still `turn_failed`.
    ("context_wall_continued", Class::Routine, Action::Nothing),
    // A verbatim reseat that went ahead under the window but short of a turn's room - as
    // close to the window as the session already was; compaction makes the room, as before.
    ("reseat_tight", Class::Routine, Action::Nothing),
    // A reseat of a child nothing is running: the carry landed and no turn ran, since it would only
    // take its own `[parent]` brief again. Said because a silent reseat looks dropped.
    ("reseat_idle", Class::Routine, Action::Nothing),
    // And the end of it: the session has been moved onto the prompt this daemon seats, so
    // the notice above has stopped being true. A head takes this as the signal to take its
    // reseat card down.
    ("prefix_current", Class::Routine, Action::Nothing),
    // The re-seat a restart would have run was held back because the server still held the
    // conversation's prompt and the operator said keep it. `/reseat` moves it.
    ("reseat_cache_kept", Class::Routine, Action::Nothing),
    // The other half of the same question: they said re-seat anyway, and the next turn does it. Said
    // so the spend is on the record as their choice and not the daemon's.
    ("reseat_cache_approved", Class::Routine, Action::Nothing),
    // And the third: warm, and nobody could be asked - no head, no answer, or words that chose
    // neither. The prompt is kept (no yes is no) and the question is not put twice.
    ("reseat_cache_unasked", Class::Routine, Action::Nothing),
    // A re-seat that refused after taking the prompts sent during it put them back on the queue.
    // Said because a prompt that left the composer but is not in the transcript looks dropped.
    ("reseat_prompts_kept", Class::Routine, Action::Nothing),
    // The same prompts with nowhere to go back to: this session's log is closed, so the words are
    // gone and no typing recovers them. Red, because it is the one case in this register where the
    // operator's message does not survive the failure.
    ("reseat_prompts_nowhere", Class::Failure, Action::Nothing),
    // A question nobody answered in time, and the model's own default taken: a fact for the
    // operator to review later. Nothing is broken, and the sentence names the choice so it can
    // be undone.
    (
        "auto_decision",
        Class::Routine,
        Action::Do("the choice is named: undo it if wrong"),
    ),
    // This head's own: it got its connection back. Filed at a real seam as it
    // happens, so it is news rather than history.
    ("reattached", Class::Routine, Action::Nothing),
    // A slash command's answer. `slash_refused` is the same channel with the other
    // verdict, and it is a failure.
    ("slash", Class::Routine, Action::Nothing),
    // The same answer when the verb lists (`/tools`, `/models`, `/job`): a head opens it as a
    // listing whatever its length.
    ("slash_listing", Class::Routine, Action::Nothing),
    // The operator paused this session's plan-check, and the pause ended: their own act, or
    // its own deadline. The row is the event; the head's resident line while the `nags` row
    // says `paused` is the state.
    ("nags_paused", Class::Routine, Action::Nothing),
    ("nags_resumed", Class::Routine, Action::Nothing),
    // The plan-check ran and had nothing for the MODEL to do - the plan is parked on a
    // person's answer, or every row waits on a wait that reports its own ending. The line is the
    // record of the check; no turn was spent reading it, which is what this row exists to say.
    ("todo_check_quiet", Class::Routine, Action::Nothing),
    // A todo row waits on the operator - the one sentence here whose whole point is that
    // the reader acts, so it is red on purpose. Its settling is Routine; an answer the board
    // would not take is a Failure.
    (
        "waiting_on_operator",
        Class::Failure,
        Action::Do("answer the row on the board"),
    ),
    ("operator_question_settled", Class::Routine, Action::Nothing),
    // A question nobody answered in 7 days stopped holding an otherwise settled session: the
    // session was archived and the question is still on its board, so this line names both.
    (
        "operator_ask_expired",
        Class::Routine,
        Action::Do("reopen the session if the question still matters"),
    ),
    (
        "todo_answer_refused",
        Class::Failure,
        Action::Do("answer the row again"),
    ),
    // A row waiting on ANOTHER session's answer, and what became of it: an answer that landed is
    // the plan moving and is quiet, while a target whose session was deleted releases the row with
    // no answer at all - the one ending a person has to stop for.
    ("ask_settled", Class::Routine, Action::Nothing),
    (
        "ask_lost",
        Class::Failure,
        Action::Do("ask another session, or do it"),
    ),
    // An import's three routine notes: whose rows these are, what could not be a row
    // (an unknown tag, a patch, a compaction - *counted and said, never dropped*), and
    // the count and spend it left behind.
    ("imported", Class::Routine, Action::Nothing),
    ("import_scrap", Class::Routine, Action::Nothing),
    ("imported_summary", Class::Routine, Action::Nothing),
    // The operator's steering prompt arrived, so the turn was aborted to take it. Their
    // own act, and the interruption itself is drawn where interruptions go.
    ("steering_urgent", Class::Routine, Action::Nothing),
    // The prefix check did not run, so nothing was found and nothing is wrong: the reason travels
    // in the detail and the metrics row keeps the verdict. Drawn red it taught a reader to skim the
    // register that holds our actual defects.
    ("prefix_check_skipped", Class::Routine, Action::Developer),
    // A diagnostic of the server's prefix cache: the prompts are proven identical over
    // the span, so this is llama.cpp resuming from a checkpoint and snapping `n_past`
    // back. Off the screen unless the debug channel is on.
    ("cache_reuse_shortfall", Class::Routine, Action::Developer),
    // The one line a session's developer diagnostics get: the codes themselves are filed beside
    // the conversation and written to the daemon's log (see [`Action::Developer`]).
    ("diagnostics", Class::Routine, Action::Nothing),
    // The `testing` module's helper, and there is no production fact behind it. It has a
    // row because the guard reads the tree and this is a code literal in it.
    ("test", Class::Routine, Action::Developer),
    // ───────────────────────── failure ─────────────────────────
    //
    // At risk here is the session, not the line. Grouped by where the code COMES FROM.
    (
        "turn_failed",
        Class::Failure,
        Action::Do("read it, then send the turn again"),
    ),
    // The model endpoint did not answer and the ladder is spent: the ONE row an outage ends in,
    // with the count and the provider's own sentence behind the click. While the ladder is still
    // trying this is a live line and not a row, and an endpoint that came back leaves nothing -
    // a retry that worked is not a finding.
    (
        "model_endpoint_retry",
        Class::Failure,
        Action::Do("check the provider, or `/models` to another"),
    ),
    // The door was not there at all - a refused connection, a name that does not resolve, an
    // address no route reaches. Said on the attempt that found it, because this is the one failure
    // a reader can fix in a second and every wait in the tree is a wait for somebody else to start
    // a server. A failure and not a routine wait: the round cannot answer whatever the deadline.
    (
        "endpoint_refused",
        Class::Failure,
        Action::Do("start what serves that address, or `/models` to another"),
    ),
    // The account behind the key cannot pay: no wait lifts it, so the session cannot go on with
    // this model whatever the ladder does.
    (
        "provider_quota",
        Class::Failure,
        Action::Do("top the account up, or `/models` to another"),
    ),
    // The `[provider.<name>]` entry this session is on left the file. The session keeps answering
    // from the endpoint it resolved - a section deleted by hand must not stop a conversation - but
    // it is now pinned to a door nothing on this box describes, which is what the operator has to
    // see and either put back or move off. Said once per edit by `Harness::follow_door`.
    (
        "provider_gone_from_file",
        Class::Failure,
        Action::Do("put the entry back, or `/models` to a door in the file"),
    ),
    // A written `[embeddings]` section produced no embedder (fetch failed, bad key): scores
    // are lexical until the operator fixes it.
    (
        "embedder_unavailable",
        Class::Failure,
        Action::Do("fix the `[embeddings]` section"),
    ),
    // A tier that stopped answering MID-session - the same loss as the row above and a different
    // cause, which `docs/embeddings.md` spells with this code.
    (
        "embeddings_unavailable",
        Class::Failure,
        Action::Do("fix the tier, or `/embed` back"),
    ),
    // The common-English list did not fetch or verify: skill offers fall back to names and
    // keywords as evidence, said once.
    (
        "wordfreq_unavailable",
        Class::Failure,
        Action::Do("check `[wordfreq]` in leticode.toml"),
    ),
    (
        "context_wall",
        Class::Failure,
        Action::Do("`/compact` makes the room"),
    ),
    // *At* the wall, and nothing was compacted because automatic compaction is off for
    // this session. Exactly the sentence an operator has to read: `/compact` does it by
    // hand.
    (
        "auto_compact_skipped",
        Class::Failure,
        Action::Do("`/compact` by hand"),
    ),
    // Compaction ran and left the summary within the headroom of the window, so
    // automatic compaction is off rather than looping once a turn. *"Start a fresh
    // session, or raise --context-window."*
    (
        "auto_compact_no_progress",
        Class::Failure,
        Action::Do("start fresh, or raise the window"),
    ),
    (
        "auto_compact_failed",
        Class::Failure,
        Action::Do("`/compact` by hand"),
    ),
    // A compaction asked for by hand or by the model did not land; the conversation is unchanged.
    (
        "compact_failed",
        Class::Failure,
        Action::Do("`/compact` again"),
    ),
    // The summary turn proposed tool calls, so it was refused and its rows taken back: the session
    // is still over budget and `/compact` is the move. A row and not a hint, because a refusal
    // nobody saw reads as a compaction that never ran.
    (
        "summary_refused",
        Class::Failure,
        Action::Do("`/compact` again"),
    ),
    // The fold's prompt was refused for length by the door answering it - the model the session
    // moved to, not the one the resident was measured on. Said because the fold is asking again
    // with a smaller plan: a fold quiet about a refusal reads as one that hung.
    ("fold_refused_smaller", Class::Routine, Action::Nothing),
    // The door answering a rolling fold's PASS refused it for length: that pass is planned again
    // under the door's own count, the passes before it kept. Routine for the same reason as above.
    ("fold_pass_refused", Class::Routine, Action::Nothing),
    // A door whose whole window cannot hold a fold: nothing was compacted, and another attempt is
    // not the way out - a wider model is.
    (
        "fold_refused_no_room",
        Class::Failure,
        Action::Do("switch to a model with a larger window"),
    ),
    // The turn was cut short at the length limit, or the batch of calls was truncated so
    // none of them ran, or it stopped with the reasoning block still open.
    (
        "length_empty_turn",
        Class::Failure,
        Action::Do("send the turn again"),
    ),
    // A reply the door cut at its cap, and the turn is asking it for the rest of ITSELF now. Handled,
    // and said so the person watching knows the answer is still coming rather than stopped: the bug
    // this line exists against is a continuation nobody could tell from a hang, and a turn that ended
    // mid-sentence with no word that anything was missing.
    ("length_cut_continued", Class::Routine, Action::Nothing),
    // A reply the door cut at its cap, asked for the rest of, and the rest never came. What was
    // written is kept, so the answer is INCOMPLETE rather than absent - and this line is the part
    // that must never be silent: the turn that stopped mid-sentence at the door's 2000-token
    // default ended with no word that anything was missing.
    (
        "length_cut_unfinished",
        Class::Failure,
        Action::Do("ask again, saying what it was writing"),
    ),
    // A door answered twice with nothing in the answer and no call in it, and the turn ended on
    // that reply. Drawn, because a blank screen reads as an answer.
    (
        "empty_reply_kept",
        Class::Failure,
        Action::Do("send the turn again"),
    ),
    // A door answered with nothing in it once, and the harness asked the round again after saying
    // so in its own voice. Handled - the recovery is the ask - and Routine for the same reason as
    // `model_refused_images`: a door that misbehaved and was worked around. Named because the door
    // is the fact worth counting: three sessions on one door did this and ended idle.
    ("empty_reply_reasked", Class::Routine, Action::Nothing),
    (
        "length_batch_refused",
        Class::Failure,
        Action::Do("send the calls again, fewer"),
    ),
    (
        "ended_in_reasoning",
        Class::Failure,
        Action::Do("send the turn again"),
    ),
    // A guard fired. The note on this register: *a guard nobody notices is a guard
    // nobody wrote* - and both of these are a turn that was going nowhere, stopped.
    (
        "repetition_collapse",
        Class::Failure,
        Action::Do("steer it: say what to do instead"),
    ),
    (
        "reasoning_stall",
        Class::Failure,
        Action::Do("stop it and say what it missed"),
    ),
    // The prompt this box rebuilt diverged from what the server was sent - the code's own comment
    // calls it *our defect*. A check that did not run found nothing and is no defect: see
    // `prefix_check_skipped` in the routine half.
    // A Claude Code subagent's row that did not reach its child session: the rows are still in
    // Claude Code's own subagent file.
    ("claude_child_unstored", Class::Failure, Action::Developer),
    // The switch onto Claude Code could not record that the conversation is still owed to it: the
    // next turn of this run carries it, and a restart before that turn loses the carry, so the
    // reader's move is to let a turn run.
    (
        "claude_carry_unrecorded",
        Class::Failure,
        Action::Do("let a turn run on Claude Code before restarting"),
    ),
    ("prefix_divergence", Class::Failure, Action::Developer),
    // The process died under its turn, with its last stderr lines in the sentence.
    (
        "claude_exit",
        Class::Failure,
        Action::Do("prompt again: the next turn starts it anew"),
    ),
    (
        "claude_login",
        Class::Failure,
        Action::Do("run `claude auth login` in a terminal"),
    ),
    // A configured MCP server Claude Code has no way to be given as configured.
    (
        "claude_mcp_left_out",
        Class::Failure,
        Action::Do("change its `[mcp]` table, or use another model"),
    ),
    // The room would not give a Claude-engine seat its Claude Code name: a dm by that name misses
    // it until the bridge inside `claude -p` connects, and a dm by the session id still lands.
    (
        "claude_room_name",
        Class::Failure,
        Action::Do("dm the session by its id"),
    ),
    // The Codex process died under its turn, with its last stderr lines in the sentence.
    (
        "codex_exit",
        Class::Failure,
        Action::Do("prompt again: the next turn starts it anew"),
    ),
    // The thread id did not reach the store: the turn lives, but a restart cannot resume it and
    // opens a fresh thread instead.
    (
        "codex_thread",
        Class::Failure,
        Action::Do("expect a fresh thread if the session restarts"),
    ),
    // Codex's MCP server asked an interactive elicitation that is not a tool approval; letibot
    // declined it, so that MCP call did not run.
    (
        "codex_mcp_elicitation",
        Class::Failure,
        Action::Do("disable the MCP server's prompts, or use another engine"),
    ),
    // The token chain does not agree with the ledger, or rows are missing from the
    // store's coverage, or a row a round reports was never announced to the head.
    ("ledger_chain_mismatch", Class::Failure, Action::Developer),
    ("row_coverage_gap", Class::Failure, Action::Developer),
    ("record_item_pairing", Class::Failure, Action::Developer),
    // A caveat that a check could not be made: the carry was not verified against the
    // window, and the monitors will be polled rather than woken.
    ("reseat_unchecked", Class::Failure, Action::Nothing),
    // A daemon-run session's prompt is stale and its automatic reseat was refused; it runs on
    // the old prompt and the same target is not retried.
    ("auto_reseat_failed", Class::Failure, Action::Nothing),
    ("monitor_wake_not_armed", Class::Failure, Action::Nothing),
    // Refused: the dominant case is *there is nothing to re-seat*, and the other branch
    // leaves the transcript unchanged with *"try again"*. Both put nothing at risk but the
    // attempt.
    (
        "reseat_refused",
        Class::Refused,
        Action::Do("`/reseat` again"),
    ),
    // The capture of a refused frame did not happen, which is the one branch of that
    // trio that is not the mechanism working.
    ("frame_capture_failed", Class::Failure, Action::Developer),
    // An answer to a password prompt arrived with nothing waiting for it - the helper had
    // given up, or another head answered first - so the call that needed the password did
    // not get one.
    (
        "secret_late",
        Class::Failure,
        Action::Do("answer the next prompt with `!send`"),
    ),
    // A line for the operator's own run found nothing waiting: the card was raised for a
    // command that has since ended, or another head answered it first. The person typed an
    // answer and the command did not get it.
    (
        "prompt_late",
        Class::Failure,
        Action::Do("run the line again"),
    ),
    // There was no command of the operator's own to send to: `!send` with nothing running,
    // or with the run already ended. The act had nothing to act on.
    (
        "nothing_to_send_to",
        Class::Refused,
        Action::Do("start the run with `!`"),
    ),
    // Refused, and it must be read: the mode they named does not exist, or the session
    // cannot carry it, so the point did NOT move and the fix is their next line.
    // `mode_unpersisted` stays a Failure: the mode moved and the next session will not carry it.
    (
        "mode_unknown",
        Class::Refused,
        Action::Do("`/mode` one `/status` lists"),
    ),
    (
        "mode_set_refused",
        Class::Refused,
        Action::Do("`/mode` another, or a new session"),
    ),
    (
        "mode_unpersisted",
        Class::Failure,
        Action::Do("set it again in the next session"),
    ),
    // A fork's point was not recorded, so reopening the fork re-derives it from its parent.
    (
        "fork_point_unpersisted",
        Class::Failure,
        Action::Do("`/mode` again in the fork"),
    ),
    // A fork could not be given the name it continues, so it is unnamed until somebody says one:
    // the conversation is intact and `-r NAME` finds only the parent.
    (
        "fork_unnamed",
        Class::Failure,
        Action::Do("`/rename` the fork"),
    ),
    // A seat is attached to this session and nothing said on the fabric can wake it.
    (
        "flowy_not_seated",
        Class::Failure,
        Action::Do("seat the session on the fabric"),
    ),
    // An answer reached the queue with nothing waiting for it - one of the two branches
    // says outright that this is a defect.
    ("answer_unclaimed", Class::Failure, Action::Nothing),
    // A command handed to its own reader a second time: a loop the hub broke, and a defect.
    ("handed_on_twice", Class::Failure, Action::Nothing),
    // Refused, and the clearest case in the table: one channel's two verdicts belong in one
    // register, and a red `slash_refused` is the code that taught a reader to skim red.
    (
        "job_output_refused",
        Class::Refused,
        Action::Do("`job_list` names the live handles"),
    ),
    (
        "slash_refused",
        Class::Refused,
        Action::Do("`/` lists the verbs"),
    ),
    // `/gate reopen` naming a seat that is not the one that started the session: the reader's own
    // line, well formed, and the refusal sentence names the seat that may - so the fix is a
    // different seat, or a head, rather than a guess at which of theirs holds it.
    (
        "breaker_reopen_refused",
        Class::Refused,
        Action::Do("the seat that started it, or a head with no seat named"),
    ),
    // A key on the room's pane that the room would not take: the person's own act, answered
    // with the room's sentence. A key that said nothing would be indistinguishable from a key
    // that was not pressed.
    (
        "room_act_refused",
        Class::Refused,
        Action::Do("its sentence says why: try again"),
    ),
    // The room was restarted, and this is the outcome said out loud: the control is a
    // daemon lifetime rather than a queue act, and the room is empty afterwards.
    ("room_restarted", Class::Routine, Action::Nothing),
    // A restart asked for and not made: no launcher on the box, a launcher that refused, a
    // supervisor that overran. The reader's own act answered with the reason.
    (
        "room_restart_refused",
        Class::Refused,
        Action::Do("read why, and start it another way"),
    ),
    // The first round on a newly chosen model was refused by its provider: the turn failed,
    // and the notice names the model before it and the command back.
    (
        "model_switch_refused",
        Class::Failure,
        Action::Do("`/models` the one before it"),
    ),
    // A `/models` the operator typed while a turn was running, waiting for that turn to
    // end: the request was accepted and the sentence says when it takes, and the head draws
    // it on the status line until the switch lands.
    ("model_switch_pending", Class::Routine, Action::Nothing),
    // The switch that was waiting for the turn, applied: the sentence names the model and
    // says it stands now. The other verdict of the same channel, one line up, and Routine for the
    // same reason `slash` is.
    ("model_switch_applied", Class::Routine, Action::Nothing),
    // A switch's background warm-up filled the new door's prompt cache: recorded as a warm-up,
    // never as a turn, and nothing was appended to the transcript.
    ("model_warm", Class::Routine, Action::Nothing),
    // The session's model moved, said to the heads already attached: the head takes it as the
    // name the header draws, and nothing is wrong - a switch is what somebody asked for.
    ("model_set", Class::Routine, Action::Nothing),
    // The operator asked for a model and did not get it: the pending switch could not be
    // made, and the session is left on a model that works.
    (
        "model_switch_not_applied",
        Class::Refused,
        Action::Do("`/models` again after the turn"),
    ),
    // A `/models` waiting for the turn, not written to the store: the switch still waits in
    // memory, and a daemon restart before the turn ends forgets it.
    (
        "model_switch_not_kept",
        Class::Failure,
        Action::Do("`/models` again after a restart"),
    ),
    // A server's chat template matched no dialect this tree drives, so the switch took the family
    // of the vocabulary this session tokenizes for. It is red rather than routine because a
    // guess that works is still a guess: the template needs fixing or the dialect pinned.
    (
        "dialect_family_fallback",
        Class::Failure,
        Action::Do("pin it with `dialect`, or fix the template"),
    ),
    // This session was closed so it could move to another machine (`letibot --migrate`): the
    // operator asked for it, nothing is deleted, and the row says where the live copy is now  -
    // news about where the session lives, not something that went wrong.
    ("session_closed", Class::Routine, Action::Nothing),
    // The operator put this session out of sight (`letibot --archive`): the rows stay and it
    // opens again by id, so the row is news, not something that went wrong.
    ("session_archived", Class::Routine, Action::Nothing),
    // A package that has been quiet for its idle TTL is about to be closed: the heads are told
    // five minutes ahead, and `letibot hold` is the only thing that stops it. Live state, so the
    // status line - the conversation keeps no row it did not ask for.
    (
        "idle_closing",
        Class::Routine,
        Action::Do("`letibot hold` keeps it"),
    ),
    // And it was closed: no compute is left, the rows are untouched, and `leticode_send` reopens
    // it. News about a lifetime rather than a fault, which is why it is Routine.
    ("idle_closed", Class::Routine, Action::Nothing),
    // The store, in every way it can fail to do its job: the session does not open, the
    // transcript cannot be written, the corpus cannot be consulted, the title cannot be
    // recorded, a resume fails, an import stops part-way.
    (
        "session_unavailable",
        Class::Failure,
        Action::Do("open the session's folder again"),
    ),
    // A ring nobody could serve: a settlement arrived for a session this daemon is not
    // holding, so no turn could run for it. The settlement is a row the next open says; *a wake
    // went nowhere* has no other witness.
    (
        "wake_undelivered",
        Class::Failure,
        Action::Do("`/continue` wakes the session"),
    ),
    (
        "transcript_store",
        Class::Failure,
        Action::Do("read why and retry"),
    ),
    (
        "decision_corpus",
        Class::Failure,
        Action::Do("ask again: the decision is unmade"),
    ),
    ("title_not_stored", Class::Failure, Action::Nothing),
    // A child's own row refused the door it is running on, so a restart brings it back on
    // whatever its parent is then running. The child is running and on the right door NOW - which
    // is why it asks nothing - and the loss is one restore's fidelity, `title_not_stored`'s shape.
    ("child_door_unrecorded", Class::Failure, Action::Nothing),
    // The monitor's finding is in the ledger but the store refused its row; the next write carries it.
    ("monitor_row_not_stored", Class::Failure, Action::Nothing),
    // A helper on one seat asked for a secret in another session; refused and shown nowhere.
    ("secret_wrong_session", Class::Failure, Action::Developer),
    // The shadow's offer or verdict rows reached the ledger and not the store.
    ("offer_rows_not_stored", Class::Failure, Action::Nothing),
    // A shadow job's model stopped answering, said once when it happened and once when it came
    // back: a blind shadow is not a fault in the session, but a reader who is told nothing would
    // read its silence as "checked, and fine".
    (
        "shadow_not_answering",
        Class::Routine,
        Action::Do("the job's fallback runs meanwhile; `/shadow` says which"),
    ),
    ("shadow_answering", Class::Routine, Action::Nothing),
    (
        "resume_failed",
        Class::Failure,
        Action::Do("`/continue` again, or by id"),
    ),
    // Refused: there is nothing to import from, or no session by that name in the other
    // store. `import_failed` stays a Failure - an import that stopped part-way is a half-filled
    // transcript.
    (
        "import_no_db",
        Class::Refused,
        Action::Do("name the store to import from"),
    ),
    (
        "import_no_session",
        Class::Refused,
        Action::Do("check the name in that store"),
    ),
    (
        "import_failed",
        Class::Failure,
        Action::Do("import again, or read what landed"),
    ),
    (
        "fabric_refresh_failed",
        Class::Failure,
        Action::Do("`/rooms` again once it answers"),
    ),
    // This head's own failure, and it is about the reader: the row a scrolled viewport was
    // holding is gone, because a compaction, a resync or a snapshot replaced it, so the thing
    // they were reading is not there and they have to be told.
    (
        "anchor_lost",
        Class::Failure,
        Action::Do("scroll to where the end is now"),
    ),
    // This head's own failures: events that never reached it, a frame it could not read, a
    // daemon that disagrees about the protocol, a row's content with no row to land on, and a
    // password prompt that settled with nobody giving one.
    (
        "log_gap",
        Class::Failure,
        Action::Do("re-attach so the rows come again"),
    ),
    ("unreadable_frame", Class::Failure, Action::Nothing),
    (
        "protocol_skew",
        Class::Failure,
        Action::Do("restart both ends on one build"),
    ),
    // A head that outlives its daemon, and does not notice: the registry is in memory, so
    // the answers still on the screen were a predecessor's. The session is fine and the head is
    // what is wrong.
    (
        "daemon_replaced",
        Class::Failure,
        Action::Do("re-attach the head"),
    ),
    ("orphan_body", Class::Failure, Action::Nothing),
    ("sudo", Class::Failure, Action::Do("run it without `sudo`")),
    // A command of the operator's own, answered or not: `answer sent by WHO` is the feature
    // working, and `nothing sent (WHY)` is a line that did not reach a program waiting for it.
    // A register is per code, so the case that settles it is the one that was not delivered.
    (
        "prompt",
        Class::Failure,
        Action::Do("answer the next one with `!send`"),
    ),
    // A head that was told something is edge-bound and has nowhere to put it: the
    // diagnostic reaches neither the record nor the triangle, so a reader not told has been
    // told nothing at all.
    ("alarm_only_unregistered", Class::Failure, Action::Developer),
    // The daemon's resident memory crossed a step: what is at risk is every session this
    // daemon holds, a daemon that keeps growing is killed by the kernel with all of them, and
    // restarting it is the remedy.
    (
        "memory_high",
        Class::Failure,
        Action::Do("restart: `letibot --stop`"),
    ),
    // A floor that will not come back down: the daemon's own measurement, no reader has a move,
    // and no act of anybody's failed - which is why this is a warning and not the red. It was a
    // `Failure` while the rule counted consecutive rising readings, a rule that fired 18 598
    // times in the metrics database on daemons whose heap was flat; see `Class::Warned`.
    ("memory_creep", Class::Warned, Action::Developer),
    // A bound the daemon relies on to keep its memory flat did not hold. The same shape as
    // `memory_high` and reported beside it: the harness, not the session, is what is failing.
    ("memory_bound_broken", Class::Failure, Action::Developer),
    // The session's own temp directory could not be made under its owner root, so its `/tmp` is
    // on the runtime tmpfs: the session runs, and a big one can fill RAM for every other session.
    (
        "owner_root_absent",
        Class::Failure,
        Action::Do("make the `[gc] root` directory writable"),
    ),
    // A tool call somebody DECIDED to refuse - the head's `denied:<request id>` note, looked
    // up under `denied` for every id. The call did not happen and only the operator can lift it.
    (
        "denied",
        Class::Failure,
        Action::Do("ask the operator to allow it"),
    ),
    // A mac whose coordinator is not granted Local Network, or any box whose route to 224.0.0.0/4
    // is gone: the box still runs, and every seat on another box is unreachable from it. The move
    // is spelt out because nothing else on the box says so.
    (
        "beacon_cut",
        Class::Failure,
        Action::Do("allow Local Network, or restart the coordinator"),
    ),
    // The other half: the beacon is getting out again. A report, and nothing is asked.
    ("beacon_back", Class::Routine, Action::Nothing),
    // The switch card asked when to switch and got no answer: each of the three ways that can
    // happen says so once, and the switch waits - nothing was moved on nobody's word.
    ("model_switch_not_asked", Class::Routine, Action::Nothing),
    ("model_switch_defaulted", Class::Routine, Action::Nothing),
    // A `now` the operator asked for could not cancel a call that had already finished.
    ("model_switch_cancelled", Class::Routine, Action::Nothing),
    // The guard behind the gate did not answer when the daemon started, asked once there: every
    // call it would judge comes back refused until it does, so the reader is told at the start and
    // not on a reviewer's card days later (`oracle::say_the_silent_at_start`).
    (
        "oracle_silent",
        Class::Failure,
        Action::Do("start the unit, or point `[gatekeeper]` at one that answers"),
    ),
    // Codes that exist only in fixtures in this tree: the guard reads every `code:` literal
    // under `crates/`, which is where the tests that use them live.
    ("gate", Class::Failure, Action::Nothing),
    ("gate_timeout", Class::Failure, Action::Nothing),
    ("gap", Class::Failure, Action::Nothing),
    ("guard.empty", Class::Failure, Action::Nothing),
    // The head's own note that a call was not run: nobody refused it and the tool's result row
    // one above already says why, so the note keeps the quiet register. See `Note::NotRun`.
    ("not_run", Class::Routine, Action::Nothing),
];

/// The warning codes that restate an event the model was ALSO sent, each with the model-facing row
/// that carries it.
///
/// The conversation is one record: one event, one row, that row the model's. `Hub::warn`
/// publishes to heads and to no engine, so a warning whose event the model already has is a second
/// row for one event - and one the model never got. A code in this table is therefore filed BESIDE
/// the conversation: `/notes` lists the sentence, `/status` counts it, a refusal or a failure is
/// also said on the status line as it lands, and the MODEL's row is the one drawn. Every other code
/// is a daemon fact with no model twin, and draws normally.
///
/// A code belongs here only with the row the model got, named:
///
/// ```text
/// reseated          the `[reseat]` notice (`harness::reseated_for_the_model`)
/// compacted         the `System` row `Earlier conversation is replaced by this summary`
/// auto_compact      the same row, from the wall
/// cleared           the `[cleared]` orientation (`harness::clear`)
/// restart_*         the `[restart]` notice (`crate::restart::notice`)
/// lifecycle_*       a layer's `say`, sent to the model as a note (`harness::note_to_model`)
/// target_red        the session's `EMERGENCY - ` notice (`mergequeue::notices::health`)
/// gate_*            the same notice, for a tip the gate could not judge
/// ```
pub const TWIN: &[(&str, &str)] = &[
    (
        "reseated",
        "the `[reseat]` notice the model is sent (`harness::reseated_for_the_model`)",
    ),
    (
        "compacted",
        "the fork's own `System` row, `Earlier conversation is replaced by this summary`",
    ),
    (
        "auto_compact",
        "the same `System` row, written by the wall's own fold",
    ),
    (
        "cleared",
        "the `[cleared]` orientation the cleared conversation opens with (`harness::clear`)",
    ),
    (
        "restart_restored",
        "the `[restart]` notice (`crate::restart::notice`)",
    ),
    (
        "restart_reminded",
        "the same `[restart]` notice, for a stop nothing could be brought back from",
    ),
    (
        "restart_nothing",
        "the same `[restart]` notice - nothing was running, and the notice says so",
    ),
    (
        "lifecycle",
        "the layer's `say`, which the model is sent as a note (`harness::note_to_model`)",
    ),
    (
        "target_red",
        "the root session's `EMERGENCY - ` notice (`mergequeue::notices::health`)",
    ),
    (
        "gate_setup_failed",
        "the same `health` notice, for a tip the gate's setup never judged",
    ),
    (
        "gate_killed",
        "the same `health` notice, for a step killed before it judged the code",
    ),
    (
        "target_timed_out",
        "the same `health` notice, for a gate that ran out of time",
    ),
];

/// The model-facing row this warning restates, or `None` for a daemon fact the model was not told.
/// `Some` is the reason a head must file the sentence beside the conversation - see [`TWIN`].
pub fn twin(code: &str) -> Option<&'static str> {
    let code = family(code);
    TWIN.iter().find(|(c, _)| *c == code).map(|(_, why)| *why)
}

/// Where a warning's sentence goes, now that the conversation is one record: one row per event, and
/// that row is the model's. Every code in [`TABLE`] resolves to exactly one of these, and
/// [`destination`] is the only place that decides.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Go {
    /// The model was sent this event too, so the row drawn is its own and the sentence is only
    /// filed beside. See [`TWIN`].
    Model,
    /// Live state that changes while the session runs - a provider's trouble, the queue's, a stop
    /// on the way, a refusal of the line just typed: the status line, and `/notes` as well.
    Status,
    /// `/notes` alone, plus - for a [`Class::Refused`] or a [`Class::Failure`] - a count on the
    /// edge, so a fault is never only in a list nobody opened.
    #[default]
    Notes,
}

/// The codes whose sentence is live STATE on the status line rather than a line of the record:
/// everything that moves while the session runs and is over or changed by the next thing that
/// happens. A code not here goes to `/notes` - see [`Go`].
pub const STATUS: &[&str] = &[
    // The daemon is going, or gone and back.
    "daemon_stopping",
    "daemon_stopping_runs",
    // The merge queue: what it is doing now, and what it cannot do.
    "review_queue_not_open",
    "merge_queue_store_error",
    "queue_needs_human",
    "queue_blocked",
    "queue_waiting_for_vm",
    "queue_vm_slots_exhausted",
    "queue_reviewer_limited",
    "merge_queued",
    "refusal_undelivered",
    "gate_timeout",
    // An owner the reaper is about to close for idleness, and the close itself: news about a
    // lifetime, said where live state is said - the conversation keeps no row for it.
    "idle_closing",
    "idle_closed",
    // A model switch on the way, and how it went. A limit's return is the head's limit notice's
    // alone.
    "model_switch_pending",
    "model_switch_applied",
    "model_switch_not_applied",
    "model_switch_refused",
    "model_warm",
    // A self-hosted door the turn is waiting for, and the lift when it answers again.
    "self_door_waiting",
    "self_door_back",
    // Claude Code waiting to send a refused request again.
    "claude_retry",
    // A provider that had a trouble notice standing answered again: the notice comes down.
    "provider_answered",
    // The session's own switches, and the wall it is standing at.
    "auto_compact_no_progress",
    "nags_paused",
    "nags_resumed",
    "reseat_at_compaction",
    "turn_failed",
    "claude_turn_cap",
    // The reader's own line coming back: seven `Refused` codes, which answer something the person
    // just typed and are over as soon as the next one is.
    "slash",
    "slash_listing",
    "slash_refused",
    "mode_unknown",
    "mode_set_refused",
    "job_output_refused",
    "claude_task_stop_refused",
    "reseat_refused",
    "import_no_session",
    "import_no_db",
];

/// Where this code's sentence goes. The one answer a head asks for; `Go::Model` for a code in
/// [`TWIN`], `Go::Status` for a code in [`STATUS`], and `/notes` for every other one.
pub fn destination(code: &str) -> Go {
    let code = family(code);
    if twin(code).is_some() {
        Go::Model
    } else if STATUS.contains(&code) {
        Go::Status
    } else {
        Go::Notes
    }
}

/// Which register a code is drawn in. See [`TABLE`].
///
/// A code the table does not know is [`Class::Routine`]: an unclassified code is not evidence that
/// something failed, and red for every new code teaches a reader to skim the red.
pub fn class(code: &str) -> Class {
    let code = family(code);
    match TABLE.iter().find(|(c, _, _)| *c == code) {
        Some((_, class, _)) => *class,
        None => Class::Routine,
    }
}

/// What a code asks of the reader - the second half of its drawn line. See [`Action`].
///
/// A code the table does not know asks nothing: an unclassified code is not evidence that there is
/// anything to do about it.
pub fn action(code: &str) -> Action {
    let code = family(code);
    match TABLE.iter().find(|(c, _, _)| *c == code) {
        Some((_, _, action)) => *action,
        None => Action::Nothing,
    }
}

/// Whether this code is a developer's diagnostic rather than the operator's business.
pub fn is_developer(code: &str) -> bool {
    matches!(action(code), Action::Developer)
}

/// The line a developer code leaves in the daemon's log, `None` for every other one. One shape,
/// so the daemon and the head cannot word a diagnostic two ways.
pub fn developer_log(code: &str, detail: &str) -> Option<String> {
    is_developer(code).then(|| format!("  diagnostic · {code}: {detail}"))
}

/// Whether a code's sentence is kept across a daemon restart: a failure filed in `/notes` whose
/// action says how to recover, or a Codex compaction, whose place in the rows nothing else records.
/// Live state and a refused line are over by the next daemon.
pub fn is_durable(code: &str) -> bool {
    code == "codex_compacted"
        || matches!(action(code), Action::Do(_))
            && class(code).is_failure()
            && destination(code) == Go::Notes
}

/// [`class`], as the role it is drawn in.
pub fn role(code: &str) -> pane::Role {
    class(code).role()
}

/// A code's FAMILY - the code without the id some of them carry. `denied:<request id>` is
/// one code per request: the id is the notice's identity, and what kind of thing it is is
/// `denied`. One answer to the second question, so the copies cannot drift.
pub fn family(code: &str) -> &str {
    if let Some(event) = code.strip_prefix(letibot_plugin::lifecycle::PREFIX)
        && letibot_plugin::lifecycle::EVENTS.contains(&event)
    {
        return "lifecycle";
    }
    match code.split_once(':') {
        Some(("denied", _)) => "denied",
        _ => code,
    }
}

/// [`class`], as the question a renderer asks about the quiet end.
pub fn is_routine(code: &str) -> bool {
    class(code).is_routine()
}

/// [`class`], as the question a renderer asks about the red end. `Refused` is neither.
pub fn is_failure(code: &str) -> bool {
    class(code).is_failure()
}

/// A slash verb's answer and its verdict: `Some(true)` for `slash` and `slash_listing`,
/// `Some(false)` for `slash_refused`, `None` for any other code.
pub fn slash_verdict(code: &str) -> Option<bool> {
    match code {
        "slash" | "slash_listing" => Some(true),
        "slash_refused" => Some(false),
        _ => None,
    }
}

/// The codes that belong on the edge (warning triangle and `/status`), never a row. The edge
/// is a pointer: a head files the daemon's sentence beside the conversation, so `/notes` lists it.
/// A `Failure` or a `Refused` can never be here (asserted below).
pub const ALARM_ONLY: &[&str] = &[
    // A slow first byte. The turn is running and nothing is wrong; the triangle is enough, and
    // the sentence stays in `/notes` because a count is not the diagnostic.
    "model_slow_first_byte",
];

/// Whether this code is drawn on the edge rather than in the conversation - see
/// [`ALARM_ONLY`], whose docstring is the rule.
pub fn to_the_alarm(code: &str) -> bool {
    ALARM_ONLY.contains(&code)
}

/// The codes whose sentence is drawn in the conversation for a while and then taken down -
/// the third answer to *where does it go*. A code belongs here only when something else on the
/// screen carries the same fact, and a `Failure` or a `Refused` can never be here.
pub const FLEETING: &[&str] = &[
    // A finished `task_start` child's branch has entered the merge queue. The queue's
    // standings are what the bottom edge counts, so the sentence is news and the count is
    // the fact that stays. See `HarnessTaskRunner::enqueue_finished`, which publishes it.
    "merge_queued",
];

/// Whether this code's sentence is drawn for a while and then taken down - see
/// [`FLEETING`], whose docstring is the rule.
pub fn is_fleeting(code: &str) -> bool {
    FLEETING.contains(&code)
}

/// The `(code, detail)` an event files as a warning, for the view and the head alike: a `Warning` as
/// it is, and a spent account's `ProviderTrouble` as `provider_quota`. The other troubles are the
/// live line's, and a trouble that moved the session is said by `model_fallback`.
pub fn warned_of(event: &crate::event::SessionEvent) -> Option<(String, String)> {
    use crate::event::SessionEvent;
    match event {
        SessionEvent::Warning { code, detail, .. } => Some((code.clone(), detail.clone())),
        SessionEvent::ProviderTrouble {
            kind,
            model,
            detail,
            reset_ms,
            count,
            switched_to: None,
        } if kind == "quota" => Some((
            "provider_quota".into(),
            quota_sentence(model, detail, *reset_ms, *count),
        )),
        _ => None,
    }
}

/// A spent account's sentence. One spelling, so a head that hears the event live and again in a
/// snapshot holds one note.
pub fn quota_sentence(model: &str, detail: &str, reset_ms: Option<u64>, count: u32) -> String {
    let mut said = format!("{model}: {detail}");
    if let Some(at) = reset_ms.map(clock_time).filter(|at| !at.is_empty()) {
        said.push_str(&format!(", and the provider said its limit lifts at {at}"));
    }
    if count > 1 {
        said.push_str(&format!(" — {count} in a row"));
    }
    said
}

/// `HH:MM:SS` local time, or empty when the clock cannot be read.
fn clock_time(ms: u64) -> String {
    if ms == 0 {
        return String::new();
    }
    let secs = (ms / 1000) as libc::time_t;
    // SAFETY: `localtime_r` writes into `tm` and reads `secs`; both are owned here.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    if !ok {
        return String::new();
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// What a limit warning says and who it is about: the one line both heads draw for a move, a
/// park or a return, so the TUI's status row and a chat head's notice are one sentence and not
/// two readings of the daemon's detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitWords {
    pub text: String,
    /// The model the sentence names - the one that answers now for a move, the limited one for a
    /// park - or `None` when the shape was not read and nothing names one.
    pub model: Option<String>,
}

/// One line for a limit warning: `glm/glm-5.3 hit its limit (resets 07:15:00 UTC) - now on
/// deepseek/deepseek-flash`. A sentence of a shape not read here keeps its first clause, so a
/// reworded detail still says something true rather than nothing.
pub fn limit_words(code: &str, detail: &str) -> LimitWords {
    use letibot_plugin::card::readers::{flat, sentences, short};
    let flat = flat(detail);
    let read = match code {
        "model_fallback" => moved(&flat),
        "limit_park" => parked(&flat),
        "limit_returned" => returned(&flat),
        "limit_resumed" => resumed(&flat),
        _ => None,
    };
    match read {
        Some((text, model)) => LimitWords {
            text,
            model: Some(model),
        },
        None => LimitWords {
            text: short(sentences(&flat).into_iter().next().unwrap_or_default(), 160),
            model: None,
        },
    }
}

/// `[fallback] M reset AT is past wait_if_within W - on NEXT until then.`, or the outage's
/// `the model at M is out - ... session moves to NEXT, the first name ...`. The model kept is the
/// one that answers now, which is the one a reader of the notice is talking to.
fn moved(s: &str) -> Option<(String, String)> {
    if let Some(rest) = s.strip_prefix("[fallback] ") {
        let (model, rest) = rest.split_once(" reset ")?;
        let (at, rest) = rest.split_once(" is past wait_if_within ")?;
        let (_, rest) = rest.split_once(" - on ")?;
        let (next, _) = rest.split_once(" until then")?;
        return Some((
            format!("{model} hit its limit (resets {at}) - now on {next}"),
            next.to_string(),
        ));
    }
    let rest = s.strip_prefix("the model at ")?;
    let (model, _) = rest.split_once(" is out")?;
    let (_, rest) = rest.split_once("session moves to ")?;
    let (next, _) = rest.split_once(", the first name")?;
    Some((format!("{model} is out - now on {next}"), next.to_string()))
}

/// `M said `...`, so this session is WORDS. Nothing is lost ...`
fn parked(s: &str) -> Option<(String, String)> {
    let (model, rest) = s.split_once(" said `")?;
    let (_, rest) = rest.rsplit_once("`, so this session is ")?;
    let words = rest.split(". ").next()?.trim_end_matches('.');
    Some((
        format!("{model} hit its limit - {words}"),
        model.to_string(),
    ))
}

/// `the limit on M lifted, so the turn it stopped goes on ...`, or `M is asked again before its
/// reset at AT, so ...`.
fn resumed(s: &str) -> Option<(String, String)> {
    if let Some(rest) = s.strip_prefix("the limit on ") {
        let (model, _) = rest.split_once(" lifted, ")?;
        return Some((
            format!("{model}'s limit lifted - the turn goes on"),
            model.to_string(),
        ));
    }
    let (model, rest) = s.split_once(" is asked again before its reset at ")?;
    let (at, _) = rest.split_once(", so ")?;
    Some((
        format!("{model} is asked again before its reset at {at}"),
        model.to_string(),
    ))
}

/// `the limit on M lifted: ...`, the switch back that took.
fn returned(s: &str) -> Option<(String, String)> {
    let rest = s.strip_prefix("the limit on ")?;
    let (model, _) = rest.split_once(" lifted: ")?;
    Some((
        format!("{model}'s limit lifted - back on {model}"),
        model.to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The line and the model it names, for the two heads that draw it: the TUI reads `text`, a
    /// chat head reads `model` as well, so its notice says which model the session is on now.
    #[test]
    fn limit_words_names_the_model_the_sentence_is_about() {
        let moved = limit_words(
            "model_fallback",
            "[fallback] glm/glm-5.4 reset 07:15:00 UTC is past wait_if_within 5m - on \n\
             deepseek/deepseek-flash until then.",
        );
        assert_eq!(
            moved.text,
            "glm/glm-5.4 hit its limit (resets 07:15:00 UTC) - now on deepseek/deepseek-flash"
        );
        assert_eq!(moved.model.as_deref(), Some("deepseek/deepseek-flash"));
        let parked = limit_words(
            "limit_park",
            "glm/glm-5.4 said `429`, so this session is parked until 07:15:00 UTC. Nothing is lost.",
        );
        assert_eq!(
            parked.text,
            "glm/glm-5.4 hit its limit - parked until 07:15:00 UTC"
        );
        assert_eq!(parked.model.as_deref(), Some("glm/glm-5.4"));
        // A detail of a shape this build has not read says its first clause and names nothing.
        let unread = limit_words("limit_park", "something the head has never read. And more.");
        assert_eq!(unread.text, "something the head has never read");
        assert_eq!(unread.model, None);
    }

    /// Nothing that is a fault may hide on the edge: a failure drawn only as a counter is a
    /// failure nobody reads. The table is checked against the class table rather than trusted.
    #[test]
    fn an_alarm_only_code_is_never_a_failure_or_a_refusal() {
        for code in ALARM_ONLY {
            assert_eq!(
                class(code),
                Class::Routine,
                "`{code}` is alarm-only and is not Routine — a fault or a refusal drawn \
                 only as a triangle is a fault nobody reads"
            );
            assert!(to_the_alarm(code), "the table is what `to_the_alarm` reads");
        }
        // And the rule was not widened to all of `Class::Routine`: these four change the
        // conversation, so the model's own row is the one that says so - and the fold's own
        // progress line is not one of them, which is why it is not in `TWIN`.
        for code in ["compacted", "auto_compact", "reseated", "cleared"] {
            assert!(
                !to_the_alarm(code),
                "`{code}` changes the conversation and belongs in the record"
            );
            assert!(
                twin(code).is_some(),
                "`{code}` changes the conversation, and the row that says so is the model's own"
            );
        }
        assert!(!to_the_alarm("compact_half"));
        assert_eq!(
            twin("compact_half"),
            None,
            "the fold's progress is not a model row"
        );
    }

    /// Nothing that is a fault, and nothing the operator did, may go quiet on a timer: a
    /// `Failure` or a `Refused` drawn for thirty seconds and then gone is a fault nobody reads.
    #[test]
    fn a_fleeting_code_is_never_a_failure_or_a_refusal() {
        // The vacuity guard: an empty set would satisfy the loop below and prove nothing.
        assert!(
            is_fleeting("merge_queued"),
            "the one code this table exists for has been removed, and the loop below \
             would then check nothing: {FLEETING:?}"
        );
        for code in FLEETING {
            assert_eq!(
                class(code),
                Class::Routine,
                "`{code}` is fleeting and is not Routine — a fault that goes quiet on a \
                 timer is a fault nobody sees"
            );
            assert!(is_fleeting(code), "the table is what `is_fleeting` reads");
        }
        // And the rule was not widened to all of `Class::Routine`. None of these is on
        // the edge, so none of them has a second place to be read: a compaction the operator
        // asked to watch, a session ending, and where the workspace came from.
        for code in [
            "compacted",
            "auto_compact",
            "daemon_stopping",
            "daemon_stopping_runs",
            "resume_note",
        ] {
            assert!(
                !is_fleeting(code),
                "`{code}` is not carried anywhere else, so its sentence has to stay"
            );
        }
    }

    /// The four the operator was met by, and the one that must never go quiet. A refusal is
    /// neither the quiet register nor the red one, and this test says so.
    #[test]
    fn the_complaint_is_routine_and_a_refusal_is_not() {
        for code in [
            "daemon_stopping",
            "daemon_stopping_runs",
            "compacted",
            "auto_compact",
            "reseated",
        ] {
            assert_eq!(class(code), Class::Routine, "{code}");
        }
        for code in ["turn_failed", "context_wall", "prefix_divergence"] {
            assert_eq!(class(code), Class::Failure, "{code}");
        }
        for code in ["slash_refused", "mode_unknown", "job_output_refused"] {
            assert_eq!(class(code), Class::Refused, "{code}");
        }
    }

    /// The safe direction. A code this table has never heard of is drawn quiet: classifying it
    /// red would make every forgotten code look like a fault, and would teach a reader to skim
    /// the register that is supposed to be rare.
    #[test]
    fn a_code_nobody_has_classified_is_quiet() {
        assert_eq!(class("a_code_from_next_week"), Class::Routine);
        assert_eq!(class("a_code_from_next_week").role(), pane::Role::Info);
    }

    /// Two rows for one code are two answers to one question, and the first would win
    /// silently.
    #[test]
    fn no_code_is_classified_twice() {
        let mut seen: Vec<&str> = Vec::new();
        for (code, _, _) in TABLE {
            assert!(!code.is_empty(), "an empty code");
            assert!(
                !seen.contains(code),
                "`{code}` has more than one row in the table"
            );
            seen.push(code);
        }
        // The floor, so a table that was emptied passes no test at all.
        assert!(seen.len() > 50, "{} codes classified", seen.len());
    }

    /// The conversation is one record: a code whose event the model was ALSO sent is filed beside the
    /// conversation, and the table names the model-facing row it twins. Every entry has to be a code
    /// the table classifies and has to name its row.
    #[test]
    fn a_warning_the_model_also_got_is_never_drawn() {
        for (code, why) in TWIN {
            assert!(
                TABLE.iter().any(|(c, _, _)| c == code),
                "`{code}` twins a model row and is not a code the table classifies"
            );
            assert!(
                why.len() > 20,
                "`{code}` is filed beside without naming the row the model got: {why:?}"
            );
            assert_eq!(twin(code), Some(*why), "the table is what `twin` reads");
        }
        for code in [
            "reseated",
            "compacted",
            "auto_compact",
            "cleared",
            "restart_restored",
            "restart_reminded",
            "restart_nothing",
            "target_red",
            "gate_setup_failed",
            "gate_killed",
            "target_timed_out",
        ] {
            assert!(
                twin(code).is_some(),
                "`{code}` drew a second row for an event the model already had"
            );
        }
        // A code with no model twin is untouched: a daemon fact the model was never told draws as
        // it always did.
        for code in [
            "boundary_absent",
            "prefix_stale",
            "queue_blocked",
            "plugin_layer",
        ] {
            assert_eq!(twin(code), None, "`{code}` has no model-facing row");
        }
        // A family code answers as its family, like every other question of a code.
        assert_eq!(twin("denied:r1"), twin("denied"));
    }

    /// Every warning the daemon can raise has exactly ONE destination, and the head asks for it
    /// rather than deciding for itself: `/notes` by default, the status line for live state, and the
    /// model's own row where the model was sent the event too. A code that is in none or in two
    /// fails here, which is what keeps a new code from quietly landing in the conversation.
    #[test]
    fn every_code_has_exactly_one_destination() {
        let mut counts = [0usize; 3];
        for (code, class, _) in TABLE {
            let go = destination(code);
            counts[match go {
                Go::Model => 0,
                Go::Status => 1,
                Go::Notes => 2,
            }] += 1;
            match go {
                Go::Model => assert!(
                    twin(code).is_some(),
                    "`{code}` is sent to the model's row and twins none"
                ),
                Go::Status => assert!(
                    twin(code).is_none() && STATUS.contains(code),
                    "`{code}` is live state and is not in `STATUS` (or twins a model row)"
                ),
                Go::Notes => assert!(
                    twin(code).is_none() && !STATUS.contains(code),
                    "`{code}` is filed to `/notes` and is also somewhere else"
                ),
            }
            // A fault or a refusal is never silent: `/notes` plus the edge, or the status line.
            if !class.is_routine() && matches!(go, Go::Notes) {
                assert!(
                    !to_the_alarm(code),
                    "`{code}` is a fault drawn only as a triangle and filed only in `/notes`"
                );
            }
        }
        assert!(counts[0] >= TWIN.len(), "{} twin rows", counts[0]);
        assert!(counts[2] > 100, "{} codes to `/notes`", counts[2]);
        // And the other direction: nothing in the status list is a code nobody can raise, and no
        // code is in both lists - a code in two places proves neither.
        for code in STATUS {
            assert!(
                TABLE.iter().any(|(c, _, _)| c == code),
                "`{code}` is in `STATUS` and is not a code the table classifies"
            );
            assert!(
                twin(code).is_none(),
                "`{code}` is both live state and the model's own row"
            );
        }
        // The families answer as their family, so a refusal's per-request id lands where it should.
        assert_eq!(destination("denied:r1"), destination("denied"));
        assert_eq!(destination("a_code_from_next_week"), Go::Notes);
    }

    /// Every warning says what a reader can do about it, and a row that says nothing is a report.
    /// A developer's diagnostic is spelled out rather than left blank, because it is the one
    /// answer that moves the code OUT of the conversation.
    #[test]
    fn every_row_answers_what_to_do_and_a_developer_code_is_named_as_one() {
        let mut developers: Vec<&str> = Vec::new();
        for (code, _class, action) in TABLE {
            match action {
                // An action is a move a person can type or do, and it is drawn after the fact on
                // one line: a sentence that is not short is a line cut to nothing else.
                Action::Do(said) => {
                    assert!(!said.is_empty(), "`{code}` has an empty action");
                    assert!(
                        said.len() <= 60,
                        "`{code}`'s action is {} bytes: {said}",
                        said.len()
                    );
                    assert!(
                        !is_developer(code),
                        "`{code}` is a developer code and asks a move too"
                    );
                }
                Action::Nothing => {
                    assert!(!is_developer(code), "`{code}` asks nothing and is a report")
                }
                Action::Developer => developers.push(code),
            }
        }
        // The floor: the codes the plan named are all here, so the routing cannot be emptied and
        // still pass.
        for code in [
            "memory_creep",
            "memory_bound_broken",
            "ledger_chain_mismatch",
            "prefix_divergence",
            "frame_capture_failed",
        ] {
            assert!(
                developers.contains(&code),
                "`{code}` is a developer code and is not one: {developers:?}"
            );
        }
        // A code the table never heard of asks nothing rather than asking something invented.
        assert_eq!(action("a_code_from_next_week"), Action::Nothing);
        assert!(!is_developer("a_code_from_next_week"));
    }

    /// The daemon's log carries a diagnostic and nothing else: a warning the operator is meant to
    /// A `lifecycle_<event>` code is read by its family, so the table classifies it: a layer's
    /// `say` is the model's note restated, and a refused act asks the layer's owner to fix it.
    #[test]
    fn a_lifecycle_code_is_classified_by_its_family() {
        for event in letibot_plugin::lifecycle::EVENTS {
            let code = letibot_plugin::lifecycle::hook(event);
            assert_eq!(family(&code), "lifecycle", "`{code}`");
            assert_eq!(destination(&code), Go::Model, "`{code}`");
            assert!(
                TABLE.iter().any(|(c, _, _)| *c == family(&code)),
                "`{code}`"
            );
        }
        assert_eq!(family("lifecycle_refused"), "lifecycle_refused");
        assert!(matches!(action("lifecycle_refused"), Action::Do(_)));
        assert_eq!(destination("lifecycle_refused"), Go::Notes);
    }

    /// act on is not copied into a log nobody reads.
    #[test]
    fn only_a_developer_code_reaches_the_daemons_log() {
        let said = developer_log("memory_creep", "grew on 3 readings").expect("a line");
        assert!(said.contains("memory_creep"), "{said}");
        assert!(said.contains("grew on 3 readings"), "{said}");
        for code in ["turn_failed", "compacted", "slash_refused"] {
            assert_eq!(developer_log(code, "x"), None, "`{code}`");
        }
    }
}

#[cfg(test)]
mod the_register_census {
    use super::*;
    use std::collections::BTreeSet;

    /// The seven codes the middle register exists for, named so a new code has to be
    /// classified deliberately rather than by copying the neighbour. This list is the finding,
    /// not a rule: the rule is `Class`'s discriminator.
    const READER_INPUT: &[&str] = &[
        // A command sent to a subagent that only its parent runs - the reader's
        // line, well formed, at a session that does not own the door it names.
        "child_door_refused",
        // `/job kill` on a Claude Code task that Claude Code would not end.
        "claude_task_stop_refused",
        "import_no_db",
        "import_no_session",
        "job_output_refused",
        "mode_set_refused",
        "mode_unknown",
        // A consent from a head that was not asked: the frame is well formed and the head is
        // not one the card reached, so the fix is that head's.
        "mode_consent_refused",
        // `!send` with nothing of yours running, or with the run already over: the act is
        // well formed, the thing it names is not there, and the fix is the reader's next line.
        "nothing_to_send_to",
        // A key on the room's pane that the room refused: well formed, the thing it names
        // will not take it, and the fix is the reader's next key.
        "room_act_refused",
        // A restart that was asked for and not made - the same shape as the four room keys':
        // the reader's own act, well formed, and the sentence says what stopped it (no launcher, a
        // launcher that refused, a supervisor that overran).
        "room_restart_refused",
        // A `/models` onto a door whose seats the server says are all working: the reader's own
        // line, well formed, and the move is refused because the box would queue inside itself.
        "model_seat_full",
        // A `/models` whose deferred switch could not be made at the turn's end - the same
        // shape as `mode_set_refused`: their line, well formed, and the session cannot carry it.
        "model_switch_not_applied",
        // The key card closed with no key - the reader's own answer to the daemon's
        // question, and the turn's sentence says what to do (send again, or set the
        // variable). The same shape as `slash_refused`: the act was theirs, not a fault.
        "provider_key_refused",
        // `/gate reopen` from a seat other than the one that started the session: the act was
        // theirs, the permission was not, and the sentence says whose it is.
        "breaker_reopen_refused",
        "reseat_refused",
        "slash_refused",
        // A `/todo` move naming a row that is not on the board - the model rewrote its plan
        // between the head's read and the write; the board published with it is the correction.
        "todo_move_unresolved",
        // A driving head's rows the session refused: the head's own write, answered.
        "driver_todos_refused",
    ];

    /// The census, pinned: a code moved or added without a thought fails here rather than silently
    /// changing what a reader is taught by the colour of the screen.
    #[test]
    fn the_table_is_159_routine_19_refused_1_warned_and_148_failures() {
        let count = |c: Class| TABLE.iter().filter(|(_, k, _)| *k == c).count();
        // The name above is the census too, so a register that moves fails twice.
        assert_eq!(TABLE.len(), 327, "the table's size");
        // 159: housekeeping, a command's own answer, and a hiccup already being handled.
        assert_eq!(count(Class::Routine), 159, "the limits are routine");
        assert_eq!(count(Class::Refused), 19, "the nineteen in READER_INPUT");
        // 1: `memory_creep`, the one code that is a measurement of the harness rather than a
        // fault. It came out of the failures below, which is why that number is 148 now.
        assert_eq!(count(Class::Warned), 1, "the one warning");
        // 148, and 159 + 19 + 1 + 148 is the 327 above: every row sits in exactly one register.
        assert_eq!(count(Class::Failure), 148);
        // A code with an id is read by its family.
        assert_eq!(class("denied:req-7"), Class::Failure);
        assert_eq!(class("memory_high"), Class::Failure);
        // The ratio the ruling turned on: the red register is most of the table and the middle
        // is a correction rather than a redefinition - most failures were already the right
        // kind of thing.
    }

    /// The register `memory_creep` moved to, and why it is not the red and not the dim one: a
    /// rising floor must stay visible (Routine would bury it, and the shape that took a daemon
    /// to 113 GB was found by exactly this notice's numbers), and a measurement of the harness
    /// is not a failure of anybody's act.
    #[test]
    fn a_rising_memory_floor_is_a_warning_and_not_a_failure() {
        assert_eq!(class("memory_creep"), Class::Warned);
        assert!(
            !class("memory_creep").is_failure(),
            "a resident that has not come back down is not a failed act"
        );
        assert!(
            !class("memory_creep").is_routine(),
            "and not housekeeping either: a real rising floor has to be seen"
        );
        assert!(class("memory_creep").is_warned());
        // It is drawn in the same amber a refusal is, never the red.
        assert_eq!(
            class("memory_creep").role(),
            crate::pane::Role::Warning,
            "the warning register is drawn in the amber, not the red"
        );
        // Still the developer's to read, in the developer's log - the class change did not
        // silence it.
        assert!(is_developer("memory_creep"));
        let said = developer_log("memory_creep", "the floor rose on 3 windows").expect("a line");
        assert!(said.contains("memory_creep"), "{said}");
        // The step over the high-water mark stays a failure: that one says the daemon is on its
        // way to being killed, which is a fact a reader can act on by restarting it.
        assert!(class("memory_high").is_failure());
        assert!(class("memory_bound_broken").is_failure());
    }

    /// A provider's trouble is weather while the ladder is handling it and a failure only when
    /// something is left to do: a rate limit, a timeout and a stall name a wait, a spent account
    /// ends the session's use of that model, and the row that says the ladder gave up is red.
    #[test]
    fn a_providers_trouble_is_red_only_where_a_person_can_act() {
        for kind in ["rate_limit", "timeout", "stall"] {
            let code = format!("provider_{kind}");
            assert_eq!(class(&code), Class::Routine, "`{code}` is a wait");
            assert_eq!(action(&code), Action::Nothing, "`{code}` asks nothing");
        }
        assert_eq!(class("provider_quota"), Class::Failure);
        assert_eq!(class("model_endpoint_retry"), Class::Failure);
        assert_eq!(
            class("model_fallback"),
            Class::Routine,
            "a move that worked is not a fault"
        );
    }

    /// A check that did not run has found nothing, so it is not a failure. The skip rode the red
    /// register beside the divergence it cannot rule out, and a backend that can never assert the
    /// invariant raised it every turn - which is what teaches a reader to skim that register.
    #[test]
    fn a_check_that_did_not_run_is_not_a_failure() {
        assert_eq!(class("prefix_check_skipped"), Class::Routine);
        assert_eq!(
            class("prefix_divergence"),
            Class::Failure,
            "and the defect the check exists to catch stays red"
        );
    }

    /// Every code in `READER_INPUT` is `Refused`, and every `Refused` code is in it. Both
    /// directions: a code that should have moved and did not keeps a red note on a typo, and
    /// one that moved without being named here is a register widened by accident.
    #[test]
    fn refused_is_exactly_the_readers_own_input() {
        let refused: BTreeSet<&str> = TABLE
            .iter()
            .filter(|(_, k, _)| *k == Class::Refused)
            .map(|(c, _, _)| *c)
            .collect();
        let named: BTreeSet<&str> = READER_INPUT.iter().copied().collect();
        assert_eq!(refused, named, "the refused set and READER_INPUT disagree");
    }

    /// The two emission sites that decided this are one channel's two verdicts, and they
    /// are in the same register on purpose: drawing them in two registers is what taught a
    /// reader that red sometimes means *you made a typo*.
    #[test]
    fn one_channels_two_verdicts_share_a_register() {
        for (ok, refused) in [("slash", "slash_refused"), ("mode_set", "mode_set_refused")] {
            assert_ne!(
                class(ok),
                Class::Failure,
                "`{ok}` is the acceptance half and was a Failure"
            );
            assert_eq!(
                class(refused),
                Class::Refused,
                "`{refused}` is the same emission as `{ok}` with the other verdict, and \\
                 red on a typo is the defect"
            );
        }
    }

    /// The three that look like the reader's act and are not, kept as failures on the
    /// discriminator: the durable half did not happen, or a privileged call did not run.
    #[test]
    fn what_is_at_risk_beyond_the_line_stays_a_failure() {
        for code in ["mode_unpersisted", "title_not_stored", "secret_late"] {
            assert_eq!(
                class(code),
                Class::Failure,
                "`{code}` is not the reader's input being wrong"
            );
        }
        // And the other direction: a code that is a fact about the session, however much the
        // reader prompted it, stays red.
        for code in [
            "context_wall",
            "ledger_chain_mismatch",
            "prefix_divergence",
            "turn_failed",
        ] {
            assert_eq!(class(code), Class::Failure, "`{code}`");
        }
    }

    /// The predicate still answers for the quiet end, and a code the table has never heard of is
    /// drawn quiet too: an unclassified code is not evidence of a fault.
    #[test]
    fn an_unknown_code_is_drawn_quiet() {
        assert!(is_routine("compacted"));
        assert!(
            !is_routine("slash_refused"),
            "a refusal is not housekeeping"
        );
        assert!(!is_failure("slash_refused"), "and it is not red either");
        assert_eq!(class("a_code_from_the_future"), Class::Routine);
        assert!(!is_failure("a_code_from_the_future"));
        assert_eq!(class("a_code_from_the_future").role(), pane::Role::Info);
    }
}
