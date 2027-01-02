//! Opening a session: `Harness::open_with_registry` and the pieces it assembles (provider,
//! vocabulary, roles, surroundings), plus the import of an existing conversation from opencode or
//! Claude Code.
use super::*;

/// Whether a verbatim reseat's carry can be sent: see [`Harness::reingest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerbatimFit {
    /// It fits with a turn's room beside it.
    Fits,
    /// It fits, short of a turn's room: as close to the window as it was before the reseat,
    /// and the compaction before the next turn makes the room.
    Tight,
    /// It is more than the window holds: nothing could be sent, so the reseat is refused.
    Over,
}

/// The rule: refused only over the window. A schema change moves a conversation by a few thousand
/// tokens, and refusing it for the headroom a turn needs kept a session on its stale prompt at
/// exactly the size it was already running at.
pub fn verbatim_fit(carried: u64, window: u64, headroom: u64) -> VerbatimFit {
    if carried >= window {
        VerbatimFit::Over
    } else if carried + headroom >= window {
        VerbatimFit::Tight
    } else {
        VerbatimFit::Fits
    }
}

/// What a VM-placed child copies, or why it cannot be placed: `Ok(None)` is the session's own copy source
/// (`Config::vm_copy_source`). A `task_start` child copies its own worktree; a plain VM child of a session holding
/// several repositories is refused, because a VM holds one.
pub fn vm_copy_for(
    in_vm: bool,
    has_worktree: bool,
    named: Option<&std::path::Path>,
    workspace: &std::path::Path,
) -> Result<Option<std::path::PathBuf>, String> {
    if !in_vm {
        return Ok(named.map(std::path::Path::to_path_buf));
    }
    if let Some(n) = named {
        let full = if n.is_absolute() {
            n.to_path_buf()
        } else {
            workspace.join(n)
        };
        return match crate::mergequeue::git::repo_root(&full) {
            Ok(top) => Ok(Some(top)),
            Err(_) => Err(format!(
                "`{}` is not a git repository, so there is no one tree for the VM to copy. Name \
                 one of the session's repositories with `repo`.",
                n.display()
            )),
        };
    }
    if has_worktree || crate::mergequeue::git::repo_of_workspace(workspace).is_some() {
        return Ok(None);
    }
    let many = crate::mergequeue::git::repos_of_workspace(workspace);
    if many.len() > 1 {
        let names: Vec<String> = many
            .iter()
            .filter_map(|r| r.file_name().map(|n| format!("`{}`", n.to_string_lossy())))
            .collect();
        return Err(format!(
            "a VM holds one repository, and this session is one project of {} — {}. Name the one \
             it copies with `repo`; nothing was spawned.",
            many.len(),
            names.join(", ")
        ));
    }
    Ok(None)
}

/// The mode a placement puts a session in. A VM is the boundary, so a session inside one runs
/// at allow-all: `Firecode` boots one here, `RemoteVm` boots it on the declared host, and a session
/// attached to an ancestor's VM is inside that VM too.
pub fn mode_in_vm(
    asked: letibot_tools::mode::Mode,
    placement: &letibot_tools::builtins::task::Placement,
    attached: bool,
) -> letibot_tools::mode::Mode {
    if placement.is_vm() || attached {
        letibot_tools::mode::Mode::ALLOW_ALL
    } else {
        asked
    }
}

/// A renderer over this box's vocabulary, with no session behind it: for a caller that needs to turn
/// a prompt into tokens and nothing else. Built the way `open` builds its engine, so what it renders
/// is what a session would.
pub fn engine_for(parts: &Parts, cfg: &Config) -> Result<TurnEngine, HarnessError> {
    TurnEngine::new(
        parts.vocab.clone(),
        parts.wiring.renderer.clone(),
        parts.wiring.parser.clone(),
        cfg.endpoint.clone(),
        letibot_backend::BackendCaps::OWN_SERVER,
        cfg.model.clone(),
        cfg.sampling.clone(),
    )
    // The session this engine speaks for, so a request it makes names it: a tokenized prompt sent
    // to a fleet of the same weights is still this conversation's.
    .map(|e| e.with_session(&cfg.session_id))
    .map_err(|e| HarnessError::Setup(format!("the dialect does not fit this vocabulary: {e}")))
    .map(|mut e| {
        // The endpoint's media marker, from `/props`: `None` for a metered provider or a server
        // without `mtmd`, and then a prompt carrying an image is sent without it. The same seven
        // arguments as `Harness::open`'s own construction, two lines apart in this file.
        e.media_marker = cfg.media_marker.clone();
        e
    })
}

/// The tool names in a rendered schema list: both shapes one is rendered in, and a schema whose name
/// cannot be read is left out rather than guessed at. A description's first sentence, for a
/// one-line-per-tool listing: the full text is the model's, this is the operator's reminder.
pub(crate) fn first_sentence(d: &str) -> String {
    let one = d.split_once(". ").map(|(a, _)| a).unwrap_or(d);
    if one.chars().count() > 76 {
        format!("{}…", one.chars().take(75).collect::<String>())
    } else {
        one.to_string()
    }
}

/// The tail as the wire carries it: role and text, in order. Only the two item kinds that are words
/// somebody said, because the wire's `CompactionTurn` is `{role, text}` and a tool result is not a
/// turn; the payload stays in the transcript and `tail_items` counts it.
pub(crate) fn wire_turns(
    items: &[TranscriptItem],
) -> Vec<letibot_sessionlog::event::CompactionTurn> {
    use letibot_sessionlog::event::CompactionTurn;
    items
        .iter()
        .filter_map(|it| match it {
            TranscriptItem::User { parts, .. } => {
                let text = parts
                    .iter()
                    .filter_map(|p| match p {
                        UserPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (!text.is_empty()).then(|| CompactionTurn {
                    role: "operator".into(),
                    text,
                })
            }
            // Reasoning is deliberately NOT a turn: it is the model thinking, not its answer. A tail
            // is the literal recent past, and the reasoning block is the one part nothing reads.
            TranscriptItem::Assistant { text, .. } if !text.is_empty() => Some(CompactionTurn {
                role: "agent".into(),
                text: text.clone(),
            }),
            _ => None,
        })
        .collect()
}

pub(crate) fn tool_names(tools_json: &[String]) -> std::collections::BTreeSet<String> {
    tool_schemas(tools_json).into_keys().collect()
}

/// The capabilities a skill's `requires`/`unless` is checked against: this seat's tool names,
/// which are the REGISTRY's (what this seat can call), not the head's fixed schema set.
pub(crate) fn skill_seat(names: &[String]) -> std::collections::BTreeSet<String> {
    // Lowercased, because a skill's names are: `mcp__Server__x` and `mcp__server__x` are one
    // capability, and a second spelling is a second answer.
    names.iter().map(|t| t.to_ascii_lowercase()).collect()
}

/// The tool schemas by name, verbatim: the same read as [`tool_names`], keeping the schema text. The
/// extra half is what lets a schema that GREW be named, since a tool whose parameters gained a field
/// is in neither the added set nor the gone set.
pub(crate) fn tool_schemas(tools_json: &[String]) -> std::collections::BTreeMap<String, String> {
    tools_json
        .iter()
        .filter_map(|j| {
            let v: serde_json::Value = serde_json::from_str(j).ok()?;
            let n = v
                .pointer("/function/name")
                .or_else(|| v.get("name"))?
                .as_str()?;
            Some((n.to_string(), j.clone()))
        })
        .collect()
}

/// The head's tools JSON: the build's fixed built-in schema set, and then a project's own foreign
/// tools (plugin layers and mounted MCP tools) after that stable cut, sorted by name. A seat's role and a box's flags narrow
/// what can be CALLED, not what the head advertises; an unseated call refuses by name.
///
/// `room` is the `room` tool's parameter shape, from [`room_shape`]: the one entry of the fixed set
/// a door may ask for in another shape, and the only difference a door can put in the head.
pub(crate) fn head_tools_json(
    wiring: &crate::dialect::Wiring,
    registry: &letibot_tools::Registry,
    room: letibot_tools::builtins::room::RoomShape,
) -> Vec<String> {
    let mut out = wiring.tools_json(&letibot_tools::head::schemas_with_room(room));
    let mut foreign = registry.foreign_head_schemas();
    foreign.sort_by(|a, b| a.name.cmp(&b.name));
    out.extend(wiring.tools_json(&foreign));
    out
}

/// Which parameter shape this session's head carries for the `room` tool: what its door says
/// (`[provider.NAME] room_schema`, or the `[model."NAME"]` block of the fleet entry it is seated
/// on), and `today` for every door that says nothing - which is every door until the operator writes
/// the line, and every cloud model and Claude seat for as long as they do not.
///
/// The door and not the model name is what decides, because a door is the fact `providers.toml`
/// states and a model name in code is a hardcoded exception: the shape is measured on one model, and
/// the operator says which door that is. A session with no door (the daemon's own local route) gets
/// `today`: nothing here reaches for the daemon's launch arguments to guess at one.
pub(crate) fn room_shape(cfg: &Config) -> letibot_tools::builtins::room::RoomShape {
    let Some(pc) = cfg.provider.as_ref() else {
        return letibot_tools::builtins::room::RoomShape::Today;
    };
    room_shape_for(cfg, &pc.name)
}

/// The same question for a named entry rather than for the door the session was seated on: the
/// `[model."NAME"]` block's word when it said one, the `[provider.NAME]` door's otherwise, `today`
/// when neither did. This is the half a `/models` switch to a fleet entry uses, because the entry it
/// is about to answer on is not the door the session opened with.
pub(crate) fn room_shape_for(cfg: &Config, name: &str) -> letibot_tools::builtins::room::RoomShape {
    tools_room_shape(letibot_provider::registry::room_schema(
        name,
        cfg.providers_file.as_deref(),
    ))
}

/// The door's word for the `room` shape, as the shape the builder takes. Exhaustive on purpose: a
/// third shape is a compile error here, not a silent `today`.
pub(crate) fn tools_room_shape(
    shape: letibot_provider::presets::RoomSchema,
) -> letibot_tools::builtins::room::RoomShape {
    match shape {
        letibot_provider::presets::RoomSchema::Today => {
            letibot_tools::builtins::room::RoomShape::Today
        }
        letibot_provider::presets::RoomSchema::OneOf => {
            letibot_tools::builtins::room::RoomShape::OneOf
        }
    }
}

/// The instructions a prompt carries, as a stale check compares them: without the standing notes,
/// which are re-read at every fork, and with the scratch directory's pid masked, or every restart
/// would read as a changed prompt for every session on the box.
pub fn instructions_of(system: &str) -> String {
    let text = crate::standing_notes::replace(system, None);
    const AT: &str = "/scratch-";
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(i) = rest.find(AT) {
        let (head, tail) = rest.split_at(i + AT.len());
        out.push_str(head);
        let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            out.push('N');
        }
        rest = &tail[digits..];
    }
    out.push_str(rest);
    out
}

/// The fingerprint of a session's FROZEN prefix: the instructions, the tool schemas and the seat,
/// and nothing else. The standing notes are stripped here and hashed apart by [`notes_fingerprint`],
/// so the stored column stays comparable across builds. A hash, because equal text must compare equal.
pub fn prefix_fingerprint(seat: Seat, prefix: &StablePrefix) -> String {
    let mut h = Sha256::new();
    h.update(seat.as_str().as_bytes());
    h.update([0]);
    h.update(instructions_of(&prefix.system).as_bytes());
    h.update([0]);
    for tool in &prefix.tools_json {
        h.update(tool.as_bytes());
        h.update([0]);
    }
    hex32(&h.finalize().into())
}

/// The standing-notes section's own fingerprint: skill pins and notes, which `prefix_fingerprint`
/// strips. An automatic session reseats on it; a person is not carded for every note written.
pub fn notes_fingerprint(prefix: &StablePrefix) -> String {
    let mut h = Sha256::new();
    h.update(
        crate::standing_notes::carried(&prefix.system)
            .unwrap_or("")
            .as_bytes(),
    );
    hex32(&h.finalize().into())
}

/// The operator's skill pins as the prompt carries them: the pinned rows and the pins nothing
/// answers to. Not the counts, so installing an unpinned skill moves nothing.
pub fn pins_fingerprint(prefix: &StablePrefix) -> String {
    let mut h = Sha256::new();
    let section = crate::standing_notes::carried(&prefix.system).unwrap_or("");
    if let Some(at) = section.find("\n### skills — ") {
        let block = &section[at + 1..];
        let block = block[1..]
            .find("\n### ")
            .map_or(block, |end| &block[..end + 1]);
        for line in block.lines().skip(1) {
            if line.starts_with("- ") || line.starts_with("pinned `") {
                h.update(line.as_bytes());
                h.update(b"\n");
            }
        }
    }
    hex32(&h.finalize().into())
}

/// The directories a session's role names in `guidance:`, normalised. The open and every rebuild
/// read the notes with them, or a rebuild would drop them from the prompt.
pub(crate) fn role_guidance(cfg: &Config) -> Vec<String> {
    crate::harness::guidance::named(
        &cfg.seat_overlay
            .as_ref()
            .and_then(|o| o.profile.as_ref())
            .map(|p| p.guidance.clone())
            .unwrap_or_default(),
    )
}

/// The sentence a head is told when a resumed session speaks a prompt this daemon would not compose
/// now: one function, so the TUI's one-line card (`stale_card`) can be pinned against it.
pub fn stale_prefix_sentence(
    session_id: &str,
    seated: &str,
    moved: &[&str],
    added: &[String],
    gone: &[String],
    grew: &[String],
) -> String {
    // Neither moved and the hash still differs: the seat's own name is the third input, and it is in
    // the address precisely so that this case has a sentence rather than an empty list.
    let (what, verb) = match moved {
        [] => ("the seat".to_string(), "has"),
        [one] => ((*one).to_string(), "have"),
        [a, b] => (format!("{a} and {b}"), "have"),
        many => (many.join(", "), "have"),
    };
    let mut say = format!(
        "session {} was seated {} with a prompt this daemon would not \
         compose now: {what} {verb} changed since. This session keeps the \
         prefix it was created with — message 0 is frozen, and rewriting it \
         is a full cold re-prefill — so the model cannot call a tool seated \
         since, and a schema that grew is one it has never been told about",
        session_id, seated,
    );
    if !added.is_empty() {
        say.push_str(&format!(
            ". Seated here but not in this conversation's prompt, so the \
             model cannot call them: {}",
            added.join(", ")
        ));
    }
    if !gone.is_empty() {
        say.push_str(&format!(
            ". In the prompt but not seated here, so a call to them refuses: {}",
            gone.join(", ")
        ));
    }
    if !grew.is_empty() {
        say.push_str(&format!(
            ". Seated on both sides with a different schema, so the model is \
             working from the older one: {}",
            grew.join(", ")
        ));
    }
    say.push_str(
        ". `/reseat` rebuilds the prompt from what is seated now, carrying \
         this conversation across as it is; a new session gets the seated one \
         from the start.",
    );
    say
}

/// What the MODEL is told about a stale prompt: what it can and cannot call, and
/// whose the decision is. The head's sentence names the session and the clock it was seated at,
/// and a model can act on neither, so this is its own sentence over the same lists.
pub fn stale_prompt_for_the_model(added: &[String], gone: &[String], grew: &[String]) -> String {
    let mut said: Vec<String> = Vec::new();
    if !added.is_empty() {
        said.push(format!(
            "{} exist but you cannot call them",
            added.join(", ")
        ));
    }
    if !gone.is_empty() {
        said.push(format!("{} will refuse", gone.join(", ")));
    }
    if !grew.is_empty() {
        said.push(format!("{} changed", grew.join(", ")));
    }
    if said.is_empty() {
        said.push("the instructions changed".into());
    }
    format!(
        "[stale prompt] Your tool list is out of date: {}. Updating it is the person's call: \
         don't ask. Mention a missing tool only when you need it.",
        said.join("; ")
    )
}

/// When a session was seated, in the launcher's own spelling: `10-08 21:14`. An unreadable clock is
/// SAID rather than rendered as the epoch, because `0` is *nobody recorded when*.
pub(crate) fn seated_at(ms: i64) -> String {
    if ms <= 0 {
        return "an unrecorded time".into();
    }
    let secs = (ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `localtime_r` writes into `tm` and reads `secs`; both are owned here. The
    // `_r` form is the one that does not hand back a shared static, which matters because
    // a harness is opened from more than one thread.
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    if !ok {
        return "an unrecorded time".into();
    }
    format!(
        "{:02}-{:02} {:02}:{:02}",
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

/// How long a turn waits for a busy store before its persist gives up. Every contention measured
/// on this box cleared inside seven minutes, so a store still locked after this is wedged rather
/// than busy, and saying so is the useful act.
pub(crate) const STORE_BUSY_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Whether the store already holds this transcript row. A `SELECT` through the escape hatch, because
/// the append-only guarantees are triggers, so a read here cannot weaken them.
fn transcript_exists(store: &Store, transcript_id: &str) -> bool {
    store
        .connection_of("transcript")
        .query_row(
            "SELECT 1 FROM transcript WHERE id = ?1",
            [transcript_id],
            |r| r.get::<_, i64>(0),
        )
        .is_ok()
}

/// The most recent daemon stop in the store, whatever session's rows named it: the down time is a
/// fact about the BOX, so it looks at every `daemon_life` row with a stop and answers the latest.
/// Intermediate restarts are counted, and the gap is between the LAST stop and THIS start.
pub(crate) fn latest_box_stop(store: &Store) -> crate::restart::Stopped {
    let latest = store
        .lives()
        .ok()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|l| l.stopped_ms.map(|at_ms| (at_ms, l.instance)))
        .max_by_key(|(at_ms, _)| *at_ms);
    match latest {
        // The instance is only `max_by_key`'s tie-breaker: `Stopped::At` says when the BOX stopped,
        // and which session's row told us is not part of that fact.
        Some((at_ms, _)) => crate::restart::Stopped::At {
            at_ms,
            estimated_from: None,
        },
        None => crate::restart::Stopped::Unknown { seen_ms: 0 },
    }
}

/// What an open learns from the store before it builds anything: the connection, the corpus beside
/// it, this session's own row and the claim on its transcript.
struct Opening {
    store: Option<Store>,
    corpus_sink: Option<std::sync::Arc<dyn letibot_tools::CorpusSink>>,
    /// Where the corpus sink finds the shadow once it opens: `Harness::shadow_cell`.
    shadow_cell: crate::shadow::permission::Cell,
    corpus_counts: Option<letibot_tokencore::store::CorpusCounts>,
    stored: Option<letibot_tokencore::store::StoredSession>,
    writer: Option<crate::writer::Claim>,
}

/// Where a session's tools run and what bounds them, with the home, promote channel and scratch
/// directory every backend is handed before it is boxed.
struct Placed {
    backend: Box<dyn letibot_tools::backend::ExecBackend>,
    described: String,
    writable: bool,
    monitors: Option<Arc<Monitors>>,
    /// The roots the operator granted this session writable, read at each ask off the view that
    /// runs - empty for a placement whose view is another machine's or a VM's own tree.
    granted_roots: letibot_tools::view::GrantedRoots,
    surroundings: letibot_tools::Surroundings,
    confined: bool,
    /// The tools run over the whole host: nothing was asked for that this platform can build,
    /// or a boundary was asked for and failed. Not the same as `!confined`, which a file-tool-only
    /// backend also is.
    whole_host: bool,
    /// Where a stdio MCP server's process is started: this session's boundary, or none. `None` for
    /// a placement whose commands are not on this box, which starts its servers the daemon's way.
    mcp_spawn: Option<Arc<dyn letibot_tools::exec::Spawn>>,
}

/// Where a point came from when no row named one.
const FLAG_SOURCE: &str = "daemon flag / default";

/// What [`Harness::place_the_tools`] hands back before it is destructured: the boxed backend, its
/// description and writability, its monitors, the roots the operator granted, and where a stdio MCP
/// server of this session's is started.
type PlacedBackend = (
    Box<dyn letibot_tools::backend::ExecBackend>,
    String,
    bool,
    Option<Arc<Monitors>>,
    letibot_tools::view::GrantedRoots,
    Option<Arc<dyn letibot_tools::exec::Spawn>>,
);

/// Whether a parent holds its children under its mode. A Claude Code conversation (`cc-<id>`, the
/// caller a bridge names) has no letibot mode, so it holds nothing.
fn sets_a_ceiling(parent: &str) -> bool {
    !parent.starts_with("cc-")
}

/// A session's point from its rows, for a parent that is not open here: its own row, held under its
/// own parent's, else its project's row, else `base`. The chain stops at a depth no spawn reaches.
pub(super) fn stored_point(
    store: &crate::modes::ModeStore,
    registry: &letibot_sessionlog::registry::Registry,
    session: &str,
    base: letibot_tools::mode::Mode,
    workspace: &std::path::Path,
) -> letibot_tools::mode::Mode {
    use letibot_tools::mode::Mode;
    // A row marked INHERITED is the record of the point a parent handed this session, not a word of
    // its own — so it is read as nothing HERE too, down the whole chain and not only for the session
    // asking. Read as a ceiling, a child's stale copy narrows its own descendants after the parent it
    // copied from has widened, which is the same symptom the open's own row guard exists to end.
    let chosen = |id: &str| {
        store.session(id).map(|(m, when)| match when {
            Some(_) if m.name == Mode::ALLOW_ALL.name => Mode::ALLOW_ALL_HERE,
            _ => m,
        })
    };
    let own = |id: &str| {
        if store
            .point_from(id)
            .is_some_and(|w| crate::modes::was_inherited(&w))
        {
            return None;
        }
        chosen(id)
    };
    let mut started_by_a_seat = false;
    let mut chain = vec![session.to_string()];
    while chain.len() < 16 {
        let Some(up) = registry.parent_of(chain.last().expect("never empty")) else {
            break;
        };
        if !sets_a_ceiling(&up) {
            started_by_a_seat = true;
            break;
        }
        if chain.contains(&up) {
            break;
        }
        chain.push(up);
    }
    let root = chain.pop().expect("never empty");
    let ws = registry.wiring(&root).workspace;
    let ws = if ws.is_empty() {
        workspace.to_path_buf()
    } else {
        std::path::PathBuf::from(ws)
    };
    // Nobody handed this root its mode, so a mark that says it was inherited hides nothing.
    let of_the_root = if started_by_a_seat {
        chosen(&root)
    } else {
        own(&root)
    };
    let mut point = of_the_root.unwrap_or_else(|| {
        if !store.is_set(&ws) {
            return base;
        }
        match (store.for_project(&ws), store.consent(&ws)) {
            (m, Some(_)) if m.name == Mode::ALLOW_ALL.name => Mode::ALLOW_ALL_HERE,
            (m, _) => m,
        }
    });
    for id in chain.iter().rev() {
        if let Some(m) = own(id).filter(|m| m.no_wider_than(point)) {
            point = m;
        }
    }
    point
}

impl Harness {
    /// Open a session: resolve the dialect against the vocabulary, seat the tools, render the
    /// stable prefix and record it. Every failure raised here is one that would otherwise be silent
    /// at runtime, which is why none of them waits for the first turn.
    pub fn open(parts: &Parts, cfg: Config, hub: Arc<Hub>) -> Result<Self, HarnessError> {
        Self::open_with(parts, cfg, hub, None, None)
    }

    /// As [`Harness::open`], with an adjudicator and an extra tool. Uses a fresh empty session
    /// registry, so a caller reaching this without one gets a `task` tool that cannot spawn: the
    /// honest state for a session nobody registered.
    pub fn open_with(
        parts: &Parts,
        cfg: Config,
        hub: Arc<Hub>,
        adjudicator: Option<Box<dyn Adjudicator>>,
        extra_tool: Option<Box<dyn Tool>>,
    ) -> Result<Self, HarnessError> {
        Self::open_with_registry(
            parts,
            cfg,
            hub,
            adjudicator,
            extra_tool,
            letibot_sessionlog::registry::Registry::new(),
        )
    }

    /// [`Harness::open_with`] plus the daemon's session registry, so `task` spawns a real session: an attachable hub and a resumable store row. Tests pass a fresh one.
    /// Opens the store first (it may change the config, hence `&mut`): connection, corpus, the session's row and transcript claim, and the workspace, title and seat that row decides.
    fn open_the_stored(cfg: &mut Config, notes: &mut Vec<String>) -> Result<Opening, HarnessError> {
        // A `[embeddings]` section the box WROTE and did not get is said here, once per session:
        // silently scoring the words alone would leave nobody able to fix the key.
        if let Some(why) = cfg.embedder.fault() {
            notes.push(format!(
                "the `[embeddings]` section did not produce an embedder, so every score this \
                 session makes is the words alone: {why}"
            ));
        }
        // The store opens first because it may change the configuration: a stored session carries its
        // own workspace root, and its tools must be confined to that tree, not the daemon's cwd. One
        // handle covers both files of a split set.
        let at = cfg.store_at();
        let store = match &at {
            None => None,
            Some(at) => Some(
                at.open()
                    .map_err(|e| HarnessError::Store(format!("opening {}: {e}", at.display())))?,
            ),
        };
        // A handle onto the connection `store` holds, not a second one, since the store became one
        // connection per file per process. A corpus that will not open is reported and not fatal: a
        // harness that will not start because its telemetry will not is a worse harness.
        let opened_corpus = at
            .as_ref()
            .and_then(|at| crate::corpus::StoreCorpus::open(at).ok())
            .map(std::sync::Arc::new);
        // Job handles must be above every one the store has seen, or the first job after a restart
        // is an old `j7` to every reader. Seeded on every open, because a session can arrive from a
        // daemon that minted higher handles.
        if let Some(s) = &store
            && let Ok(n) = s.max_job_number()
        {
            letibot_tools::exec::JobId::seed_above(n);
        }
        // As the table holds it, including every earlier run's rows.
        let corpus_counts = opened_corpus.as_ref().map(|c| c.counts().0);
        let corpus_sink: Option<std::sync::Arc<dyn letibot_tools::CorpusSink>> =
            opened_corpus.map(|c| c as std::sync::Arc<dyn letibot_tools::CorpusSink>);
        // The permission job reads what the gate decides, beside the corpus and never instead of it.
        let shadow_cell: crate::shadow::permission::Cell = Default::default();
        let corpus_sink = if cfg.shadow.is_on(crate::shadow::Job::Permission) {
            Some(std::sync::Arc::new(crate::shadow::permission::ShadowSink {
                inner: corpus_sink,
                cell: shadow_cell.clone(),
                rules: crate::shadow::permission::rules_of(&cfg.permission),
                workspace: cfg.workspace.clone(),
                home: std::env::var_os("HOME").map(Into::into).unwrap_or_default(),
            })
                as std::sync::Arc<dyn letibot_tools::CorpusSink>)
        } else {
            corpus_sink
        };
        let stored = match &store {
            None => None,
            Some(s) => s
                .session(&cfg.session_id)
                .map_err(|e| HarnessError::Store(e.to_string()))?,
        };
        // One process appends to one transcript, and this is where that is decided: the claim is a
        // row naming this process, taken before a single row is written. A session another live
        // process holds is refused by name; one whose live copy is elsewhere is never claimed.
        let moved = stored
            .as_ref()
            .and_then(|s| s.lives_on.clone())
            .filter(|s| !s.is_empty());
        let writer = match (&store, moved.is_some()) {
            (Some(s), false) => {
                Some(crate::writer::claim(s, &cfg.session_id).map_err(HarnessError::Setup)?)
            }
            _ => None,
        };
        if let Some(st) = &stored {
            // A copy that lives somewhere else is not opened: `--migrate` marks the copy it leaves,
            // and a turn in a marked copy writes into a conversation nobody else will see. A
            // refusal rather than a note, because the note lands in the transcript the model answers in.
            if let Some(on) = st.lives_on.as_ref().filter(|s| !s.is_empty()) {
                return Err(HarnessError::Setup(format!(
                    "session {} lives on `{on}`, not here — it was moved there and the copy in \
                 this store is not being appended to. Nothing was opened. `letibot --session \
                 {}` attaches to where it is (re-establishing the forwarded socket if it \
                 dropped), and `letibot --migrate {} --to local` brings it back here.",
                    cfg.session_id, cfg.session_id, cfg.session_id
                )));
            }
            // Opening by id is the way back: an archived session is out of sight, not out of reach.
            unarchive_on_open(store.as_ref(), st, notes);
            let stored_ws = letibot_tokencore::store::canonical_folder(&st.workspace_root);
            let started_ws =
                letibot_tokencore::store::canonical_folder(&cfg.workspace.to_string_lossy());
            if !st.workspace_root.is_empty() && stored_ws != started_ws {
                notes.push(format!(
                    "the workspace is {} — this session's own, from the store — not {}, \
                 which is where this daemon was started. A resumed session's tools \
                 are confined to the tree the conversation is about.",
                    st.workspace_root,
                    cfg.workspace.display()
                ));
                // Keep the row's own spelling: what is published and recorded is the
                // operator's path, and only the comparison above resolves symlinks.
                cfg.workspace = PathBuf::from(&st.workspace_root);
            }
            if let Some(t) = st.title.as_ref().filter(|t| !t.is_empty()) {
                cfg.title = t.clone();
            }
            // The seat comes from the session too, and it must land HERE, because `cfg.seat`
            // decides which backend is built below. Unparseable is an error and not a fallback to
            // the daemon's role: either way the tools and the backend would disagree.
            if let Some(name) = st.role.as_ref().filter(|r| !r.is_empty()) {
                let seat = Seat::parse(name).map_err(|e| {
                HarnessError::Setup(format!(
                    "session {} records the role `{name}`, which this build does not know: {e}. Refusing rather than re-seating the conversation with the daemon's own role, which would change its tools without saying so.",
                    cfg.session_id
                ))
            })?;
                if seat != cfg.seat {
                    notes.push(format!(
                        "the role is `{}` — this session's own, from the store — not \
                     `{}`, which is what this daemon was started with. The tools \
                     AND the backend follow the session's role, or they would \
                     disagree about what it may write.",
                        seat.as_str(),
                        cfg.seat.as_str()
                    ));
                    cfg.seat = seat;
                }
            }
        }

        // An opencode session is seated in ITS directory: the conversation happened there, and a
        // session at the wrong root is the `--session` defect. Read before the backend is built,
        // because the root is baked into it.
        if stored.is_none()
            && let Some(oc_id) = cfg.session_id.strip_prefix("oc-").map(str::to_string)
            && let Some(db) = letibot_opencode::default_db_path()
            && let Ok(src) = letibot_opencode::Source::open(&db)
            && let Ok(dir) = src.directory(&oc_id)
            && !dir.is_empty()
        {
            cfg.workspace = PathBuf::from(dir);
        }

        // And the same for a Claude Code transcript, except that a root which is NOT there is not a
        // seat: its `cwd` is a memory that may since have been deleted, and a session seated at one
        // fails on its first tool call instead of at startup.
        if stored.is_none()
            && let Some(cc_id) =
                letibot_claude::import_target(false, &cfg.session_id).map(str::to_string)
            && let Some(dir) = letibot_claude::default_projects_dir()
            && let Ok(src) = letibot_claude::Source::open(&dir)
            && let Ok(cwd) = src.directory(&cc_id)
            && !cwd.is_empty()
            && std::path::Path::new(&cwd).is_dir()
        {
            cfg.workspace = PathBuf::from(cwd);
        }

        // A `claude-<id>` session runs on Claude Code from its first turn, resuming that same
        // conversation, so the model keeps its own context. A reopen restores it from the row.
        if stored.is_none()
            && let Some(cc_id) = letibot_claude::continued(&cfg.session_id)
        {
            cfg.engine = crate::claude_engine::Engine::Claude;
            cfg.claude = crate::claude_engine::Choice {
                model: None,
                session: Some(cc_id.to_ascii_lowercase()),
            };
        }

        // And the same for a Codex rollout: its `cwd` seats the session, but only when that
        // directory is still there, for the reason the Claude Code transcript gives.
        if stored.is_none()
            && let Some(cx_id) =
                letibot_codex::import_target(false, &cfg.session_id).map(str::to_string)
            && let Some(home) = cfg
                .codex_home
                .clone()
                .or_else(letibot_codex::default_codex_home)
            && let Ok(src) = letibot_codex::Source::open(&home)
            && let Ok(cwd) = src.directory(&cx_id)
            && !cwd.is_empty()
            && std::path::Path::new(&cwd).is_dir()
        {
            cfg.workspace = PathBuf::from(cwd);
        }

        // A `codex-<id>` session runs on Codex from its first turn, resuming that thread, so the
        // model keeps the context Codex already holds for it.
        if stored.is_none()
            && let Some(cx_id) = letibot_codex::continued(&cfg.session_id)
        {
            cfg.engine = crate::claude_engine::Engine::Codex;
            cfg.codex = crate::codex_engine::Choice {
                model: None,
                thread: Some(cx_id.to_ascii_lowercase()),
            };
        }
        Ok(Opening {
            store,
            corpus_sink,
            shadow_cell,
            corpus_counts,
            stored,
            writer,
        })
    }

    /// This session's point and the two facts that ride the config: the per-project point (longest ancestor wins, recorded consent disclosed), whether the session is unconfined, and whose child it is.
    /// Answers where the point came from.
    fn resolve_the_point(
        parts: &Parts,
        cfg: &mut Config,
        store: &Option<Store>,
        stored: Option<&letibot_tokencore::store::StoredSession>,
        session_registry: &Arc<letibot_sessionlog::registry::Registry>,
        notes: &mut Vec<String>,
    ) -> (String, Option<letibot_tools::mode::Mode>, bool) {
        // Whose child this is, first: every open of a child resolves its ceiling here, and the
        // spawn is only one of the doors that opens one.
        cfg.parent_session_id = session_registry.parent_for(
            &cfg.session_id,
            cfg.parent_session_id.clone(),
            stored.as_ref().and_then(|s| s.parent_session_id.as_deref()),
        );
        // Frozen here: a head attaching later may rewrite the registry's origin, and the shadow
        // must not appear or vanish with it.
        cfg.session_origin = session_registry.origin_of(&cfg.session_id);
        let mut parent_point = None;
        // Whose point it is, filled where the rows are read: a root's own always, a child's only
        // when its own row is narrower than the ceiling it stands under.
        let point_is_own: bool;
        // The mode is a session property, resolved after the workspace is final: the per-project
        // point is looked up now (longest ancestor wins), so a project with no row keeps the
        // daemon's default and one with a row takes its own.
        let mut mode_source = String::from(FLAG_SOURCE);
        {
            // Read fresh: another daemon may have written a row since this one started.
            let mut store = parts.mode_store.write().unwrap();
            store.refresh();
            let store = &*store;
            // The session's own point, until somebody moves it by name. The project's row says where
            // later sessions open and the argv is a new session's default, so neither overrules it.
            // A row that is there and unreadable is not an absence, so it is said.
            let (recorded, unreadable) = store.session_row(&cfg.session_id);
            if let Some(why) = unreadable {
                notes.push(format!(
                    "this session's recorded point could not be read ({why}) — the row is still \
                     there, so nothing here guesses what it said, and `/mode` writes a readable one"
                ));
            }
            // Whose point it is held under: the session it was given (`Config::point_of`, a
            // reviewer's owner) before its parent, which is every other child's.
            let held_under = cfg
                .point_of
                .clone()
                .or_else(|| cfg.parent_session_id.clone())
                .filter(|whose| sets_a_ceiling(whose));
            let own = match recorded {
                // A CHILD's row that says `inherited` is the record of the point its parent handed
                // it, not a choice: read as nothing here, so a reopen recomputes it from the
                // ceiling rather than turning a seat's clamp into the child's own word.
                Some(_)
                    if held_under.is_some()
                        && store
                            .point_from(&cfg.session_id)
                            .is_some_and(|w| crate::modes::was_inherited(&w)) =>
                {
                    None
                }
                Some((m, when, _)) => Some((m, when)),
                None => None,
            };
            // A child's ceiling is its parent's point: live when the parent is open in this daemon,
            // else the one its rows give. Its own row counts only when no wider than that; the
            // seat's clamp comes later, where the seat's supplies exist.
            // Under no ceiling the session opens at the point it was started with.
            let own = match &held_under {
                Some(whose) => {
                    let ceiling = parts.trees.point_of(whose).unwrap_or_else(|| {
                        stored_point(store, session_registry, whose, cfg.mode, &cfg.workspace)
                    });
                    parent_point = Some(ceiling);
                    cfg.mode = ceiling;
                    own.filter(|(m, _)| m.no_wider_than(ceiling))
                }
                _ => own,
            };
            // Whose point it is: a child's only when its own row is NARROWER than the ceiling it
            // stands under - a row equal to the ceiling says nothing a parent's later move should
            // be stopped by, and one wider was dropped above. A root's is its own: nothing holds it.
            point_is_own = match (&own, parent_point) {
                (_, None) => true,
                (Some((m, _)), Some(ceiling)) => m.name != ceiling.name,
                (None, Some(_)) => false,
            };
            if let Some((own, when)) = own {
                cfg.mode = own;
                mode_source = "this session's own (set with /mode)".into();
                if own.name == letibot_tools::mode::Mode::ALLOW_ALL.name
                    && let Some(when) = when
                {
                    cfg.mode = letibot_tools::mode::Mode::ALLOW_ALL_HERE;
                    mode_source = format!("this session's own, at your word of {when}");
                    notes.push(format!(
                        "`allow-all` for this session — {}, because you said so on {when}. `/mode \
                         <other>` takes it back.",
                        super::consent_stands(!Self::commands_run_unbounded(cfg))
                    ));
                } else {
                    notes.push(format!(
                        "mode is `{}` for this session (set with /mode)",
                        cfg.mode.name
                    ));
                }
            } else if let Some(owner) = &cfg.point_of {
                mode_source = format!("inherited from `{owner}`");
            } else if cfg.parent_session_id.is_some() {
                mode_source = child_mode_source(None);
            } else if store.is_set(&cfg.workspace) {
                let before = cfg.mode.name;
                cfg.mode = store.for_project(&cfg.workspace);
                mode_source = "project store".into();
                // And the recorded consent, when the row names the point that needs one: the
                // operator's answer is in the store so a restart stops throwing it away, and it is
                // DISCLOSED here, because a point that came back silently is the failure.
                if cfg.mode.name == letibot_tools::mode::Mode::ALLOW_ALL.name
                    && let Some(when) = store.consent(&cfg.workspace)
                {
                    cfg.mode = letibot_tools::mode::Mode::ALLOW_ALL_HERE;
                    mode_source = format!("project store, at your word of {when}");
                    notes.push(format!(
                        "`allow-all` for {} — {}, because you said so on {when}. Nothing is asked \
                     here and the always-ask list is admitted; `/mode <other>` takes it back and \
                     forgets the answer.",
                        cfg.workspace.display(),
                        super::consent_stands(!Self::commands_run_unbounded(cfg))
                    ));
                } else if cfg.mode.name != before {
                    notes.push(format!(
                    "mode is `{}` for {} (from the project store), not the daemon default `{before}`",
                    cfg.mode.name, cfg.workspace.display()
                ));
                }
            }
        }

        // leticode's opencode parity, and a subagent's inheritance of it, is a fact of the SESSION and
        // not of the seat: a subagent re-seats to `coder`, so the seat alone would re-confine it. It
        // is also read back from the store, because the row a spawn leaves says only the SEAT.
        cfg.unconfined = cfg.unconfined
            || cfg.seat == Seat::Leticode
            || match (&store, &stored) {
                (Some(store), Some(st)) => unconfined_by_inheritance(store, st),
                _ => false,
            };
        (mode_source, parent_point, point_is_own)
    }

    /// A session whose tools run over the whole host says so, on the hub the head draws and in
    /// the daemon's log. It is the session with no command in it: one that seats a shell gets a
    /// boundary, and a boundary that was asked for and could not be built says that instead.
    fn say_no_boundary(hub: &Arc<Hub>) {
        let said = "this session runs UNCONFINED: it seats no shell, so there is no command for a \
                    boundary to go in front of — a `leticode` seat asks for none, and the wide seat \
                    wraps commands: the Seatbelt one on a Mac, bubblewrap on Linux. Its FILE TOOLS \
                    are held to the session's perimeter instead, at the level its \
                    `[perimeter.<name>]` table names: a credential store, letibot's own store and \
                    every `[boundary]` or `[perimeter]` hide are refused to them, and what else \
                    they reach is the level's. What a file tool reads it can copy into the \
                    transcript. `docs/boundary-and-adjudication.md` §4k has the long form."
            .to_string();
        eprintln!("letibot: {said}");
        hub.warn(UNCONFINED_SESSION, said);
    }

    /// Whether this session's commands run with NO boundary at all: the point admits everything and
    /// nothing else bounds them - not a guest (the guest IS the boundary), and not a review-queue
    /// seat, whose clone IS its boundary. A placed session on another host is the operator's machine
    /// too: allow-all builds no view there either, and `SshBackend::place` is told `confine: Some(false)`.
    ///
    /// One computation, read by the arm that chooses the substrate and by the two stored-row
    /// disclosures in `resolve_the_point`, so `consent_stands` cannot claim what this denies. A
    /// reviewer that inherited its point from a session at `allow-all` here (`point_of` set)
    /// stands as that session does.
    fn commands_run_unbounded(cfg: &Config) -> bool {
        cfg.mode.admits_everything()
            && !cfg.in_a_guest()
            && (!is_review_seat(cfg) || cfg.point_of.is_some())
    }

    /// A session at a point that admits everything says what it runs on: no boundary at all, on
    /// this box, because the operator selected that. Same warning code as the other whole-host
    /// session, because it is the same fact and a person reads one class of line for it.
    fn say_unbounded(hub: &Arc<Hub>) {
        let said = "this session runs UNCONFINED: `allow-all` builds no boundary at all - no \
                    bubblewrap, no Seatbelt, no fence on the file tools. Its commands run as this \
                    user over the whole host, with this home, this environment and this network, \
                    exactly as your own shell does. What still holds is not a permission: every \
                    command runs in a cgroup of its own, so it can be killed and its memory is \
                    accounted, and a secret copied into the transcript is still refused. \
                    `docs/boundary-and-adjudication.md` §4e has the long form."
            .to_string();
        eprintln!("letibot: {said}");
        hub.warn(UNCONFINED_SESSION, said);
    }

    /// Whether this daemon must withhold the shell seat, saying so once when it does. No cgroup
    /// means no command with a lifetime, so the session opens without `bash` rather than refused.
    fn withhold_shell_without_scope(cfg: &mut Config, hub: &Arc<Hub>) -> bool {
        // The tree's own measurement - a real `mkdir` in this daemon's cgroup - and its root is
        // taken back before the answer is read, so opening a session leaves no directory behind.
        let why = match letibot_tools::exec::host_tree() {
            Ok(tree) => {
                tree.prune();
                return false;
            }
            Err(e) => e.to_string(),
        };
        cfg.allow_bash = false;
        let said = format!(
            "this session seats no `bash`: a command runs in a cgroup of its own, and this daemon \
             cannot make one here - {why}. Nothing else is withheld: its file tools, its model and \
             this conversation are unchanged, and a session that cannot run commands can still be \
             talked to. The usual cause is the user manager refusing `systemd-run --user --scope` \
             (a unit limit, or a manager that has stopped answering), which `scripts/letibot` \
             prints in the manager's own words - fix that, then `letibot --stop` and start again."
        );
        eprintln!("letibot: {said}");
        // A child inherits the same state, and its parent was told already.
        if cfg.parent_session_id.is_none() {
            hub.warn(SHELL_WITHHELD, said);
        }
        true
    }

    /// A wide seat that could not be built is a REFUSAL, not a fallback, on every platform: the
    /// alternative is the whole host with the operator's keys readable. Says it, then hands back
    /// the sentence.
    fn say_wide_seat_refused(hub: &Arc<Hub>, e: &dyn std::fmt::Display) -> String {
        let said = format!(
            "this session asks for the wide seat and no boundary could be built for it: {e}\n\n\
             It is refused rather than opened UNCONFINED, which would give a command this user's \
             rights over the whole host with the operator's keys readable. The wide seat is \
             bubblewrap around this machine's own filesystem with the credential stores masked, \
             and it needs {BOUNDARY_NEEDS} A session that seats no shell needs no boundary at \
             all."
        );
        eprintln!("letibot: {said}");
        hub.warn(BOUNDARY_ABSENT, said.clone());
        said
    }

    /// The seat a session's FILE TOOLS are held to where no substrate measured a view for its
    /// commands: a `leticode` seat asks for no boundary and seats no shell, so its file tools
    /// would otherwise reach the whole host. The perimeter is the view instead.
    fn fence_seat(cfg: &Config) -> Result<letibot_tools::exec::seat::SeatView, HarnessError> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let p = cfg.perimeter.as_deref().ok_or_else(|| {
            HarnessError::Setup(
                "this session has no perimeter, so there is nothing to hold its file tools to; \
                 it is resolved before any backend is chosen"
                    .to_string(),
            )
        })?;
        crate::perimeter::seat_for_fence(p, &cfg.mode, &cfg.workspace, &home)
            .map_err(HarnessError::Setup)
    }

    /// The view this machine's confined commands are threaded with: the session's own perimeter
    /// over what exists under the operator's home, plus `[boundary]`. A config that is refused
    /// refuses the seat.
    fn local_seat(cfg: &Config) -> Result<letibot_tools::exec::seat::SeatView, HarnessError> {
        use letibot_tools::exec::seat;
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let r = crate::perimeter::resolved(&cfg.workspace, &home).map_err(HarnessError::Setup)?;
        let p = crate::perimeter::of(cfg).map_err(HarnessError::Setup)?;
        let view = p
            .render(
                &cfg.mode,
                "this machine",
                &seat::present_under(&home),
                &home,
                &p.secret_values(&home).0,
            )
            .map_err(HarnessError::Setup)?;
        Ok(letibot_tools::exec::boundary::apply(view, &r))
    }

    /// The default seat's view: the session's own perimeter - wide for a top-level session, tight
    /// for a child - with `[boundary]` applied. The secrets it carries are asked for once, here,
    /// outside the boundary; a child carries none unless its perimeter names one.
    fn default_seat(
        cfg: &Config,
        hub: &Arc<Hub>,
    ) -> Result<letibot_tools::exec::seat::SeatView, HarnessError> {
        use letibot_tools::exec::seat;
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        // Refused before a secret is asked for: a bad config opens nothing.
        let r = crate::perimeter::resolved(&cfg.workspace, &home).map_err(HarnessError::Setup)?;
        let p = crate::perimeter::of(cfg).map_err(HarnessError::Setup)?;
        let (secrets, said) = p.secret_values(&home);
        for w in said {
            hub.warn("gh_token_absent", w);
        }
        let view = p
            .render(
                &cfg.mode,
                "this machine",
                &seat::present_under(&home),
                &home,
                &secrets,
            )
            .map_err(HarnessError::Setup)?;
        Ok(letibot_tools::exec::boundary::apply(view, &r))
    }

    /// The default local seat for a `leticode` session: commands inside the seat's boundary over the
    /// checkout, file tools rooted at `/`. `None` where the seat asks for no command; with no boundary
    /// Linux fails closed and a Mac runs unconfined. Returned with the backend: file tools obey it.
    fn wide_seat(
        cfg: &Config,
        hub: &Arc<Hub>,
        may_exec: bool,
    ) -> Result<Option<(HostBackend, letibot_tools::exec::seat::SeatView)>, HarnessError> {
        if !(cfg.unconfined && cfg.allow_bash && may_exec) {
            return Ok(None);
        }
        let seat = Self::default_seat(cfg, hub)?;
        let built = HostBackend::confined_over(
            "/",
            &cfg.workspace,
            confined_grants(cfg, cfg.landing_root.as_deref()),
            seat.clone(),
        )
        .and_then(|b| b.with_cwd(&cfg.workspace));
        match built {
            Ok(b) => Ok(Some((b, seat))),
            Err(e) => Err(HarnessError::Setup(Self::say_wide_seat_refused(hub, &e))),
        }
    }

    /// The machine's own backend, for the `host` tool of a seat whose commands run elsewhere. A VM
    /// seat's commands leave this box entirely, so the one thing it cannot do for itself is change
    /// this box - ssh keys, a shell profile - and this is that door. `None` on a host seat, where
    /// `bash` already runs here, and on a machine whose daemon has no process host of its own: a
    /// door with no command behind it refuses by name rather than pretending.
    fn host_seat_backend(
        cfg: &Config,
    ) -> Option<std::sync::Arc<dyn letibot_tools::backend::ExecBackend>> {
        let may_exec = !cfg.downgrade.denies(letibot_tools::schema::Access::Exec);
        if !cfg.placement.is_vm() || !cfg.allow_bash || !may_exec {
            return None;
        }
        let host = HostBackend::executable(&cfg.workspace)
            .and_then(|b| b.with_cwd(&cfg.workspace))
            .ok()?;
        // A run this door starts is recorded as this session's, so the gate can refuse another
        // seat's attempt to destroy it: `docs/check-run-ownership.md`.
        host.set_run_owner(
            cfg.session_id.clone(),
            letibot_tools::runowner::ledger_file(),
        );
        Some(std::sync::Arc::new(host) as std::sync::Arc<dyn letibot_tools::backend::ExecBackend>)
    }

    /// Where this session's tools run and what bounds them: host backend, firecode VM, or remote checkout, then the shared home, promote channel and scratch directory.
    /// The one place a downgrade, placement or missing boundary is decided.
    fn place_the_tools(
        cfg: &mut Config,
        hub: &Arc<Hub>,
        session_registry: &Arc<letibot_sessionlog::registry::Registry>,
    ) -> Result<Placed, HarnessError> {
        // The backend the seat needs, and the constructor is the disclosure: choosing
        // `HostBackend::executable` would be choosing no boundary, which no daemon may do on an
        // operator's behalf, and a downgrade closes doors here too. leticode roots at `/`.
        use letibot_tools::schema::Access as Cls;
        // A spawn that was stopped before its seat was placed: nothing below is worth doing for it,
        // and a VM would be booted for a child that is already over.
        if cfg.stop.hit() {
            return Err(HarnessError::Setup(
                letibot_tools::builtins::task::stopped_while_opening(
                    "placing this session's tools",
                ),
            ));
        }
        // The perimeter this session's commands run in, resolved once: the table its config names,
        // else the one its parent's spawn composed for it, else its level's default. Resolved
        // BEFORE the seat, because a config that is refused must refuse the session.
        if cfg.perimeter.is_none() {
            let p = crate::perimeter::of(cfg).map_err(HarnessError::Setup)?;
            cfg.perimeter = Some(Arc::new(p));
        }
        // And the record of what the operator granted into the view mid-session. Made HERE rather
        // than at the gate, because a child is built from this config: a registry the gate alone
        // held would be one record per session, and five siblings ask one question five times.
        if cfg.view_grants.is_none() {
            cfg.view_grants = Some(Arc::new(letibot_tools::view::ViewGrants::new()));
        }
        if let Some(record) = &cfg.view_grants {
            for (path, writable, _) in &cfg.kept_views {
                record.record(path, *writable);
            }
            // And the other way round: what the tree's record holds and no row this config read
            // does. A grant answered on a sibling's card a moment ago is in the record the whole
            // tree shares, and a child opened now would otherwise come up with a view that lacked
            // it - the gate would call the path covered while the mount never bound it.
            for (path, writable) in record.entries() {
                if cfg.kept_views.iter().any(|(had, _, _)| *had == path) {
                    continue;
                }
                cfg.kept_views.push((
                    path,
                    writable,
                    "granted into this session's tree, from a card".to_string(),
                ));
            }
        }
        let may_exec = !cfg.downgrade.denies(Cls::Exec);
        let may_write = !cfg.downgrade.denies(Cls::Write);
        // `[dotenv]`, read once per open: whether a command starts with the project's `.env`, and
        // which machines a placement carries those files to. Read here rather than in `tools`
        // because a host list is the operator's, and a session's config is resolved above it.
        let dotenv = letibot_tools::dotenv::Settings::load();
        // Set by the arms that hand the session the whole host, so the prompt and the head both
        // say it: silence here is how a session reads as confined when nothing bounds it.
        let mut whole_host = false;
        // A VM on THIS box, which is the local firecode backend's door. A VM on a declared
        // host is booted by that host's own `firecode` over ssh, so it goes through the
        // placement below instead.
        let local_vm = cfg.vm_attach.is_some()
            || cfg.placement == letibot_tools::builtins::task::Placement::Firecode;
        // A VM placement is the boundary, so the mode inside is allow-all, and the downgrade still
        // composes on top because it is the caller's explicit ask.
        let in_vm = cfg.placement.is_vm() || cfg.vm_attach.is_some();
        cfg.mode = mode_in_vm(cfg.mode, &cfg.placement, cfg.vm_attach.is_some());
        // Where these tools run when it is another machine: not a boundary, so not an allow-all,
        // and the name is resolved here so a session reopened after the file changed fails with a
        // sentence rather than with a bare "command not found".
        let remote = match cfg.placement.host() {
            Some(name) => {
                let hosts = letibot_tools::remote::Hosts::load();
                let Some(host) = hosts.get(name).cloned() else {
                    return Err(HarnessError::Setup(hosts.refusal(name)));
                };
                Some(host)
            }
            None => None,
        };
        // A point that admits everything runs with NO boundary here, because that is what the
        // operator selected - the reason, and the three cases that still bound it, are in
        // `commands_run_unbounded`, which the disclosures of a consent read from the same place.
        let unbounded = Self::commands_run_unbounded(cfg);
        // `unconfined` is "rooted at the whole host", which is exactly this. Set here rather than
        // read from the flag because a point resolved out of the store may be the one asking.
        cfg.unconfined |= unbounded;
        // A session opening on a workspace that is gone says so, by that name: every backend below
        // roots itself there and would otherwise fail with a bare ENOENT, or with a paragraph
        // blaming the cgroup and bwrap first.
        if !cfg.workspace.is_dir() {
            let said = workspace_gone(&cfg.workspace);
            hub.warn(WORKSPACE_GONE, said.clone());
            return Err(HarnessError::Setup(said));
        }
        // The perimeter's `env` pairs, for remote and VM substrates, which have no seat on this box to
        // read them from. Only `env`: a `secrets` grant stays the seat's injection. A value that could
        // not be read is said, not dropped.
        let (placement_env, placement_secrets) = if local_vm || remote.is_some() {
            let home = std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_default();
            let p = crate::perimeter::of(cfg).map_err(HarnessError::Setup)?;
            let pairs = p.env_pairs(&home);
            let (mut spelled, secrets) = (pairs.spelled, pairs.secret);
            // `[boundary] env` is every level's too, and it is constants only: the seat applies it
            // after the perimeter's own pairs, so it comes last here for the same reason.
            let r =
                crate::perimeter::resolved(&cfg.workspace, &home).map_err(HarnessError::Setup)?;
            spelled.extend(r.env.iter().map(|(k, v, _)| (k.clone(), v.clone())));
            for note in pairs.said {
                hub.warn(REMOTE_PLACEMENT, note);
            }
            (spelled, secrets)
        } else {
            (Vec::new(), Vec::new())
        };
        // And the `[boundary]` and `[perimeter.<name>]` paths it grants, since a remote placement builds
        // its own view. `[boundary]` grants are read on both machines; one the probe finds missing is a
        // line on the notes, not a failed open.
        let placement_grants = if remote.is_some() {
            let home = std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_default();
            let p = crate::perimeter::of(cfg).map_err(HarnessError::Setup)?;
            crate::perimeter::grants_for_placement(&p, &cfg.workspace, &home)
                .map_err(HarnessError::Setup)?
        } else {
            Vec::new()
        };

        // Set by the two arms whose commands run inside a boundary on this box: the seat that
        // fence was built from, so the file tools are fenced with the same one.
        let mut seat: Option<letibot_tools::exec::seat::SeatView> = None;
        // A shell that cannot be given a cgroup is a shell this daemon does not seat: the session
        // opens without one rather than being refused over a tool. Asked before the
        // wide seat is built, because the seat's own failure would name bubblewrap either way.
        let withheld =
            if cfg.unconfined && cfg.allow_bash && may_exec && !local_vm && remote.is_none() {
                Self::withhold_shell_without_scope(cfg, hub)
            } else {
                false
            };
        // `backend_confined` is the VM's and nothing else here, and it stops being a guess the line
        // after the substrate is chosen. A remote placement confines nothing by itself, so claiming
        // it did made `Prereq::Confinement` pass for a session that had no boundary.
        let backend: HostBackend = if local_vm {
            // A placeholder the VM arm below replaces; the host tree is not touched by a
            // session whose tools run elsewhere, and this read-only view is never used.
            HostBackend::new(&cfg.workspace)
                .map_err(|e| HarnessError::Setup(format!("workspace {:?}: {e}", cfg.workspace)))?
        } else if remote.is_some() {
            // The same placeholder, and nothing measured yet: the question is settled by
            // `SshBackend::place` below, which probes the host.
            HostBackend::new(&cfg.workspace)
                .map_err(|e| HarnessError::Setup(format!("workspace {:?}: {e}", cfg.workspace)))?
        } else if !unbounded && let Some((b, seat_of)) = Self::wide_seat(cfg, hub, may_exec)? {
            seat = Some(seat_of);
            b
        } else if cfg.unconfined {
            // A `leticode` seat asks for no boundary, and this session seats no shell for one to
            // go in front of, so it gets the whole host. Said on the hub and in the prompt; the
            // mode is what decides each command, and it is not a boundary.
            whole_host = true;
            // Said by the top-level session; a child inherits the same state. A boundary asked for
            // and refused, and a shell withheld for want of a cgroup, have each said so already.
            if cfg.parent_session_id.is_none() {
                if unbounded {
                    Self::say_unbounded(hub);
                } else if !(cfg.allow_bash && may_exec) && !withheld {
                    Self::say_no_boundary(hub);
                }
            }
            // The file tools are still this session's, so they are held to its perimeter -
            // what `read`, `write`, `edit`, `grep` and `glob` reach is the view its commands would
            // have had, taken from the table rather than from a substrate nothing asked to build.
            // At a point that admits everything there is no fence either: a fence is a boundary
            // under another name, and the operator selected a session with none.
            if !unbounded {
                seat = Some(Self::fence_seat(cfg)?);
            }
            if cfg.allow_bash && may_exec {
                HostBackend::executable("/")
            } else if may_write {
                HostBackend::writable("/")
            } else {
                HostBackend::new("/")
            }
            .map_err(|e| HarnessError::Setup(format!("whole-host backend: {e}")))?
            // Reaching the whole host is not the same as starting at its root: a
            // relative path, and a command's `cwd`, start in the workspace.
            .with_cwd(&cfg.workspace)
            .map_err(|e| {
                HarnessError::Setup(format!("workspace {:?} as cwd: {e}", cfg.workspace))
            })?
        } else if cfg.seat.needs_exec_backend() && may_exec {
            let seat_of = Self::local_seat(cfg)?;
            let built = HostBackend::confined_granting(
                &cfg.workspace,
                confined_grants(cfg, cfg.landing_root.as_deref()),
                seat_of.clone(),
            );
            match built {
                Ok(b) => {
                    seat = Some(seat_of);
                    b
                }
                Err(e) => {
                    let said = format!(
                        "the `{}` role needs a confined execution backend and one could not be \
                     built over {:?}: {e}.\n\nThis is a refusal, not a degradation: the \
                     alternative is `HostBackend::executable`, which gives a process the \
                     cgroup that bounds its lifetime and NO boundary on what it can read \
                     — the operator's whole filesystem, with a banner that would have to \
                     say so. It needs {BOUNDARY_NEEDS} The error above says which is \
                     missing. Another thing the message above may \
                     name instead: the project root itself. Both `runner` and `coder` \
                     root their view at the workspace, so a workspace that is a file, \
                     a dangling symlink or absent fails here and no boundary is the \
                     wrong thing to blame. Seat `--role orchestrator` for a session \
                     with no exec path at all.",
                        cfg.seat.as_str(),
                        cfg.workspace
                    );
                    eprintln!("letibot: {said}");
                    hub.warn(BOUNDARY_ABSENT, said.clone());
                    return Err(HarnessError::Setup(said));
                }
            }
        } else if cfg.seat.needs_writable_backend() && may_write {
            HostBackend::writable(&cfg.workspace)
                .map_err(|e| HarnessError::Setup(format!("workspace {:?}: {e}", cfg.workspace)))?
        } else {
            HostBackend::new(&cfg.workspace)
                .map_err(|e| HarnessError::Setup(format!("workspace {:?}: {e}", cfg.workspace)))?
        };
        // The home the backend expands `~` against is the session's, read once from
        // the surroundings the gate will also carry - so a `~` and the gate's own
        // `region_of` agree about where the operator lives.
        let surroundings = surroundings_for(cfg);
        let backend = backend.with_home(
            surroundings
                .home
                .clone()
                .map(std::path::PathBuf::from)
                .unwrap_or_default(),
        );
        // `[dotenv] load`: whether this session's commands start with the project's `.env` and
        // `.env.local`. Read once, at open, so a change takes effect with the next session - the
        // same rule every other key of this file keeps.
        let backend = backend.with_dotenv(dotenv.load);
        // A head's Ctrl+B reaches the `bash` wait loop through the hub's promote
        // channel, so the request is honoured while the worker is blocked inside it.
        let backend = backend.with_promote_channel(hub.promote_channel());
        // Esc on the operator's own `!` run reaches the run's wait loop the same way: the job the
        // head named, on a channel the loop takes, so it owes the SIGINT, the grace and the SIGKILL
        // while the thread that read the frame has already written the interrupt character.
        let backend = backend.with_run_interrupt_channel(hub.run_interrupt_channel());
        // A stop reaches the same loop by a peek at the hub's queue; the turn still takes it after
        // the call returns. Weak, so the backend does not keep the hub alive.
        let stops = Arc::downgrade(hub);
        let backend = backend.with_interrupt_probe(move || {
            stops.upgrade().is_some_and(|h| h.has_queued_interrupt())
        });
        // The owner's memory share, on the cgroup this session's commands join: one throttle for
        // everything the owner runs, chosen once at open so a job's cap is not the only bound.
        let backend = backend.with_owner_memory_high(crate::memory_high::owner_high());
        // Whose runs this session's commands start, written at the spawn into the ledger every
        // gate on this box reads. One hook, at the place a process gets its pid: a run whose
        // owner was written down later is a run anybody could claim.
        backend.set_run_owner(
            cfg.session_id.clone(),
            letibot_tools::runowner::ledger_file(),
        );
        // The session's scratch directory and the `/tmp` a confined command gets, both under this
        // owner's root on disk. Not the runtime dir: it is RAM, and job temp dirs there can fill it for
        // every session. The runtime dir keeps sockets and records.
        let places = letibot_tools::lifecycle::Places::here();
        let (scratch, session_tmp) =
            letibot_tools::lifecycle::session_dirs(&places, &cfg.session_id).unwrap_or_else(|e| {
                // An owner root that cannot be made is said, and the fallback is named as the risk
                // it is: the daemon's scratch is on the runtime tmpfs.
                let said = format!(
                    "this session's own temp directory could not be made ({e}); its `/tmp` is the \
                     daemon's scratch directory instead, which is on the runtime tmpfs"
                );
                eprintln!("letibot: {said}");
                hub.warn("owner_root_absent", said);
                let fallback = scratch_dir().join("tmp").join(&cfg.session_id);
                (scratch_dir(), fallback)
            });
        // 0700, not the umask's default: `create_dir_all` cannot take a mode, and 0755 would leave
        // the scratch world-readable wherever the parent already existed. The mode applies to every
        // component this creates; the ones that exist were 0700 when they were made.
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut b = std::fs::DirBuilder::new();
            b.mode(0o700).recursive(true);
            if let Err(e) = b.create(&scratch) {
                // stderr rather than a log framework: this crate has none, and a
                // scratch that cannot be made is a start-up fact the operator sees
                // beside the daemon's own banner or nowhere.
                eprintln!("letibot: scratch dir {}: {e}", scratch.display());
            }
        }
        let backend = backend.with_scratch_dir(&scratch);
        // Every session's commands resolve a bare `tmux` to a server of its OWN: `TMUX_TMPDIR`
        // points into a directory of this session's, and no `TMUX` crosses, so `tmux kill-server`
        // cannot take the operator's server. One door per exec path: the host below starts the
        // bash tool, a job and a monitor alike.
        let backend = backend.with_tmux_env(letibot_tools::exec::tmux::own_server(
            &scratch,
            Some(&session_tmp),
        ));
        // Every directory the session was placed in or pointed at is in its view at its own path,
        // and the pairs that point a build at the owner root reach its commands.
        let own =
            letibot_tools::lifecycle::own_view(&places, &cfg.session_id, &scratch, &session_tmp);
        if let Some(seat) = seat.as_mut() {
            seat.env.extend(own.env.iter().cloned());
        }
        let backend = backend
            .with_own_view(&session_tmp, own)
            .map_err(|e| HarnessError::Setup(format!("this session's /tmp: {e}")))?;
        // The file tools obey the perimeter the shell's view draws, so a path a command cannot reach is
        // refused to `read` and `write` in the same words. A seat with no measured view gets the same
        // fence from its perimeter. The store is reachable only at this session's `sessions/<id>/`.
        let backend = match (&seat, backend.boundary()) {
            (Some(seat_of), measured) => {
                let view = match measured {
                    Some(m) => m.view.clone(),
                    None => {
                        let mut v = letibot_tools::exec::confine::ViewSpec::of_seat(
                            &cfg.workspace,
                            seat_of,
                        );
                        for g in confined_grants(cfg, cfg.landing_root.as_deref()) {
                            v = v.granting(g);
                        }
                        v
                    }
                };
                let mut fence = letibot_tools::exec::fence::FileFence::of(seat_of, &view)
                    .allowing(&scratch)
                    .allowing(&session_tmp);
                if let Some(store) = crate::mergequeue::git::letibot_data_dir() {
                    fence = fence.owning(&store, &cfg.session_id);
                }
                backend.with_file_fence(fence)
            }
            _ => backend,
        };
        if backend.boundary().is_some() {
            cfg.session_scratch = Some(session_tmp.clone());
        }
        // One boxed backend from here on, whichever substrate: the host one built
        // above, or a firecode VM booted on a copy of the tree `Config::vm_copy_source` names.
        let placed: PlacedBackend = if local_vm {
            // The tree the VM is booted on, and it is NOT always the workspace: `vm_copy_source`
            // is the one spelling of the decision, so a session seated above its repositories does
            // not push the whole folder through `copy_tree`.
            let fc = if let Some(project) = &cfg.vm_attach {
                letibot_tools::firecode::FirecodeBackend::attach(
                    None,
                    project.clone(),
                    may_write,
                    may_exec,
                )
                .map_err(|e| {
                    HarnessError::Setup(format!("running this session in its parent's VM: {e}"))
                })?
            } else {
                // `--vm` on a Mac: the workspace itself, mounted read-write, every repository in
                // it - not a copy of one. A copy otherwise, as before.
                let mounts = cfg.vm_mounts_workspace();
                let mut spec = letibot_tools::firecode::FirecodeSpec::for_box(
                    if mounts {
                        cfg.workspace.clone()
                    } else {
                        cfg.vm_copy_source()
                    },
                    &cfg.session_id,
                );
                spec.mount_rw = mounts;
                spec.writable = may_write;
                spec.exec = may_exec;
                // A VM's own switch: the operator's second decision, on top of naming a host. A
                // copy that was not carried has the files removed from it, and a mounted folder
                // is the operator's own tree and is left alone.
                spec.dotenv_carry_vm = dotenv.carry_to_vm;
                spec.up_args = cfg.vm_args.clone();
                spec.verify = cfg.vm_verify.clone();
                // And the spawn's own stop: the copy and the boot ask it at every step they can
                // leave, so a child killed while opening does not spend five minutes delivering a
                // VM nobody is waiting for.
                spec.stop = cfg.stop.clone();
                // The owner stamp item 1 asks every run to carry: the session, the project it
                // works in, and what it is for - a queue reviewer's VM is the one the pool may
                // hand to the next review.
                spec.owner = Some(cfg.session_id.clone());
                spec.purpose = if cfg.seat == Seat::Gatekeeper {
                    letibot_tools::firecode::cli::Purpose::Reviewer
                } else {
                    letibot_tools::firecode::cli::Purpose::Session
                };
                // Item 4: a reviewer takes a pooled VM of its own purpose before booting one.
                spec.pool_take = spec.purpose == letibot_tools::firecode::cli::Purpose::Reviewer;
                letibot_tools::firecode::FirecodeBackend::up(&spec).map_err(|e| {
                    HarnessError::Setup(format!("placing this session in a firecode VM: {e}"))
                })?
            };
            // The perimeter's pairs reach the guest's own shell: `firecode in` has no env flag, so a
            // spelled pair goes in front of the command it wraps.
            let fc = fc.with_env(placement_env.clone(), placement_secrets.clone());
            // A boot that queued for a slot or was given a longer deadline says so on the session.
            if let Some(note) = fc.boot_note() {
                hub.warn(VM_BOOT, note.to_string());
            }
            // A promoted run's output has a file here too: the drain is this process's, so the
            // file lands in this daemon's scratch directory, where the model's `read` can open it.
            if let Some(h) = fc.host_processes() {
                h.set_scratch_dir(&scratch);
                // And a tmux server of its own, from THIS box's directory: the guest is another
                // machine, but a monitor's `command` is not - [`letibot_tools::exec::monitor::CommandCondition`]
                // spawns it here, through this host's `command_env`, so without these pairs a VM
                // session's `monitor command "tmux kill-server"` would reach the operator's socket.
                // A `bash` call of the same session runs in the guest, whose own `/tmp` is nobody's.
                h.set_tmux_env(letibot_tools::exec::tmux::own_server(
                    &scratch,
                    Some(&session_tmp),
                ));
                // A VM's jobs cannot outlive the VM, so a restart says so and ends them; a plain
                // stop leaves them to the VM's own teardown, as before.
                let running = Arc::clone(h);
                let registry = Arc::downgrade(session_registry);
                let sid = cfg.session_id.clone();
                let said = hub.clone();
                session_registry.watch_runs(
                    &cfg.session_id,
                    Arc::new(move || {
                        if !registry.upgrade().is_some_and(|r| r.is_restarting()) {
                            return;
                        }
                        let Some(sentence) = crate::kept_jobs::end_in_vm(running.as_ref()) else {
                            return;
                        };
                        eprintln!("  stopping: {sid} {sentence}");
                        said.warn("restart_vm_jobs", sentence);
                    }),
                );
            }
            let described = fc.describe();
            let writable = fc.is_writable();
            let monitors = fc.host_processes().and_then(|h| h.monitors().cloned());
            // A VM's boundary is the copy it boots on, so the host's grants are not its reach.
            (
                Box::new(fc),
                described,
                writable,
                monitors,
                letibot_tools::view::GrantedRoots::default(),
                // Nor is the guest's: it is another machine, and a server started here would run
                // on this box without the boundary the session's commands have.
                None,
            )
        } else if let Some(host) = &remote {
            // The ssh placement: the repository's HEAD goes over as a bundle, the session works in
            // a checkout there, and its commits come back when it ends. A non-allow-all placement
            // probes that host for its own boundary; allow-all asks for none there as on this box.
            let spec = letibot_tools::remote::SshSpec {
                host: host.clone(),
                name: cfg.session_id.clone(),
                // The repository this session is about, by the one resolution the tree placement
                // already uses: `SshBackend::place` refuses by name a source that is not one.
                source: cfg.vm_copy_source(),
                writable: may_write,
                exec: may_exec && (cfg.allow_bash || cfg.seat.needs_exec_backend()),
                ssh: None,
                // The operator's own home and config directory: which key a host connects with,
                // and which host keys have been accepted for letibot, are the running session's
                // facts and not the caller's.
                paths: None,
                // The bound every call that is not a command carries ([`STEP_BOUND`]): a session's
                // tools must not be able to hold the daemon on a host that has stopped answering.
                bound: None,
                // The bound an arranging step carries ([`PLACE_STEP_BOUND`], a minute): these run
                // while that machine may be building, and four placements died at 20 s there.
                place_bound: cfg.place_bound,
                egress: letibot_tools::exec::seat::network_rule(
                    letibot_tools::exec::seat::Level::of(cfg.parent_session_id.as_deref()),
                    &cfg.mode,
                    &host.name,
                ),
                // A non-allow-all placement probes the host once (cached), and a host that cannot
                // answer runs unconfined with the reason on the session's notes. Allow-all builds
                // no boundary at all, so the host is not probed for one.
                confine: if unbounded { Some(false) } else { None },
                // the same placement, with a VM booted on that host. `--host NAME
                // --vm` places the tools in a firecode guest there; the probe and the boot are
                // `SshBackend::place`'s, and a host that cannot boot one is refused by name.
                vm: cfg.placement.is_vm(),
                env: placement_env.clone(),
                env_secrets: placement_secrets.clone(),
                // The operator's `[boundary]` and `[perimeter.<name>]` grants, for the view built on
                // that machine: what a local seat gets from `boundary::apply`, unexpanded.
                grants: placement_grants.clone(),
                // `[dotenv]`: a host the operator named gets the project's `.env` files, and a VM
                // there gets them only under its own switch.
                dotenv,
                // Where a plain `sudo` on that machine asks for its password: this daemon's
                // askpass-only door, forwarded over this very connection. A VM placement carries
                // none - the guest is a second machine behind the host, and this socket is not
                // there - so `SshBackend::place` drops it for one.
                askpass: Some(letibot_tools::remote::AskpassForward::new(
                    letibot_sessionlog::server::askpass_socket_path(&cfg.socket),
                    cfg.session_id.clone(),
                )),
            };
            // The spawn's stop rides the connection: a child killed while its checkout is being
            // sent stops at the next step rather than after the whole placement.
            let sb = letibot_tools::remote::SshBackend::place_until(&spec, cfg.stop.clone())
                .map_err(|e| HarnessError::Setup(e.to_string()))?
                // The workspace as this box spells it is the same tree: the prompt and a brief name
                // it, and a tool call under it is read as the checkout.
                .spelled_here(&cfg.workspace);
            // A stalled host call is on the head while it stalls, not only when it fails.
            {
                let hub = hub.clone();
                sb.on_slow(std::sync::Arc::new(move |code: &str, detail: String| {
                    hub.warn(code, detail);
                }));
            }
            // Where the session is, and what was left behind. Published rather than
            // logged: a tree the operator is not looking at has to say so on the surface
            // they read, including the local edits that were NOT carried.
            for note in sb.placement_notes() {
                hub.warn(REMOTE_PLACEMENT, note.clone());
            }
            let described = sb.describe();
            let writable = sb.is_writable();
            // No monitor mechanism on this host: a `monitor` call refuses by name rather
            // than watching something nothing reaps. And a grant on THIS host's view is not
            // this session's reach, so it has none of them.
            (
                Box::new(sb),
                described,
                writable,
                None,
                letibot_tools::view::GrantedRoots::default(),
                // A server started here would run on THIS box, outside the boundary its session
                // holds on that one, so the client starts it the daemon's way as it always has.
                None,
            )
        } else {
            let described = backend.describe();
            let writable = backend.is_writable();
            // What this daemon manages, declared before any tool runs: the model server it talks
            // to. `pkill` refuses it by name and a `process` monitor never finds it.
            if let Some(h) = backend.host_processes() {
                // The only clock a background job has: it is ended when it is DEAD, never at an
                // age. `[exec] job_dead_after_seconds`, the project's over the user's.
                h.set_dead_after(crate::leticode_config::job_dead_after(
                    &cfg.leticode_user,
                    &cfg.workspace,
                    cfg.read_project_config,
                ));
                // `[exec]` io keys: the per-job `io.max`, the disk floor and the pressure throttle.
                h.set_io_policy(crate::leticode_config::io_policy(
                    &cfg.leticode_user,
                    &cfg.workspace,
                    cfg.read_project_config,
                ));
                // The process cap a fork loop meets: `[exec] tasks_max`, the project's over the
                // user's. Every job's scope carries it, so one session's loop cannot fill the box.
                h.set_tasks_max(crate::leticode_config::tasks_max(
                    &cfg.leticode_user,
                    &cfg.workspace,
                    cfg.read_project_config,
                ));
                h.protect_model_server(
                    cfg.endpoint.port,
                    format!(
                        "the model server this session talks to, on {}",
                        cfg.endpoint.authority()
                    ),
                    true,
                );
                // What every command carries: the daemon's VISIBLE socket - the one that serves a
                // peer's words and `sudo`'s ask and no operator door - `HOME`, and a `sudo` shim
                // ahead of `PATH` when the helper is beside this binary.
                let mut env = vec![
                    (
                        "LETIBOT_SOCKET".to_string(),
                        letibot_sessionlog::server::peer_socket_path(&cfg.socket)
                            .display()
                            .to_string(),
                    ),
                    ("LETIBOT_SESSION".to_string(), cfg.session_id.clone()),
                ];
                if let Ok(home) = std::env::var("HOME") {
                    env.push(("HOME".to_string(), home));
                }
                // The user's systemd bus. A top-level session is the operator's own,
                // on this machine, where the bus socket is theirs and nothing masks it —
                // and a project rule that runs its servers under `systemd-run --user` needs
                // the address to dial. Standing pairs cross `--clearenv` into a wide bwrap
                // seat (`carried` in the host) and reach an unconfined session directly; a
                // child keeps neither, because a tight view's `/run` is fresh and holds no
                // socket to point at. `user_bus_env` computes the path from the uid, so a
                // scratch `XDG_RUNTIME_DIR` on the daemon (the gate's) is not what ships.
                if cfg.parent_session_id.is_none() {
                    env.extend(
                        letibot_tools::exec::confine::user_bus_env()
                            .into_iter()
                            .map(|(k, v)| (k.to_string(), v)),
                    );
                }
                match crate::sudo::install() {
                    Ok(plumbing) => {
                        // One helper, four names: `sudo`, `ssh` and `git` all run a program the
                        // same way (the prompt on argv, the value on stdout), and
                        // `letibot-secret` is the same door for anything else.
                        let helper = plumbing.askpass.display().to_string();
                        env.push(("SUDO_ASKPASS".to_string(), helper.clone()));
                        env.push(("SSH_ASKPASS".to_string(), helper.clone()));
                        // Without this ssh asks a tty, and a session has none: the prompt is
                        // exactly what must reach the head instead.
                        env.push(("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()));
                        env.push(("GIT_ASKPASS".to_string(), helper));
                        // Where the generic helper is, for a command that names it outright and
                        // for the `secret` shim beside the `sudo` one on `PATH`.
                        env.push((
                            "LETIBOT_SECRET".to_string(),
                            plumbing.secret.display().to_string(),
                        ));
                        h.set_path_prefix(Some(plumbing.shims.display().to_string()));
                        // The `ssh` shim in that directory is written from `hosts.toml`, which the
                        // operator edits under a running session: brought up to date wherever the
                        // prefix is handed out, so a host added needs no restart.
                        h.set_keep_shims_fresh(Some(Arc::new(crate::sudo::refresh)));
                    }
                    Err(why) => {
                        eprintln!(
                            "letibot: sudo, ssh and git will have no way to ask for a password: \
                             {why}"
                        )
                    }
                }
                // And the pairs this session's spawn gave it, so a worktree child's builds share
                // the main tree's cache. After the daemon's own, so a spawn's word wins; never
                // `PATH`, which the host pins.
                env.extend(cfg.build_env.iter().cloned());
                h.set_standing_env(env);
                // A stop ends the runs this session has in flight: the worker inside a run has not
                // reached `next_command`, so the thread that took the `Stop` kills the cgroup here.
                // `kill_job_as` makes the run's own row say the daemon was stopping.
                let id = cfg.session_id.clone();
                // What this session can SAY is running, without ending it, so the announcement
                // comes before the `Bye` a kill that takes seconds would otherwise follow.
                {
                    let host = Arc::clone(h);
                    let registry = Arc::downgrade(session_registry);
                    session_registry.name_runs(
                        &id,
                        Arc::new(move || {
                            // A restart names only what it ends: the jobs it keeps go on.
                            let restarting = registry.upgrade().is_some_and(|r| r.is_restarting());
                            host.jobs()
                                .into_iter()
                                .filter(|v| v.state.is_running())
                                .filter(|v| !(restarting && host.keeps_on_restart(&v.id)))
                                .map(|v| format!("`{}` (`{}`)", v.command, v.id))
                                .collect()
                        }),
                    );
                }
                let running = Arc::clone(h);
                let registry = Arc::downgrade(session_registry);
                let store_at = cfg.store_at();
                let sid = id.clone();
                session_registry.watch_runs(
                    &id,
                    Arc::new(move || {
                        if registry.upgrade().is_some_and(|r| r.is_restarting()) {
                            crate::kept_jobs::keep_this_sessions_jobs(
                                running.as_ref(),
                                store_at.as_ref(),
                                &sid,
                            );
                            return;
                        }
                        // The reason travels into the run's own state and out onto the row a
                        // head would have drawn: `killed by the daemon stopping`. What the stop
                        // says out loud was named before this ran - see `name_runs` above.
                        let _ = running.end_running("the daemon stopping");
                    }),
                );
                // The boundary this session's `!term` pane runs inside, read off this host at the
                // moment the pane opens so a grant made since is in it. A session with no host
                // registers nothing.
                let host = Arc::clone(h);
                session_registry.bound_panes(
                    &id,
                    Arc::new(move |cwd: &std::path::Path, env: &[(String, String)]| {
                        host.terminal_wrap(cwd, env).map_err(|e| e.to_string())
                    }),
                );
            }
            let monitors = backend.host_processes().and_then(|h| h.monitors().cloned());
            // The roots the operator granted this session, read at each ask off the view that
            // runs: the gate and the shadow judge by it, so a grant answered or revoked
            // mid-session moves with them instead of freezing at open.
            let granted = match backend.host_processes() {
                Some(host) => {
                    let host = host.clone();
                    letibot_tools::view::GrantedRoots::live(move || {
                        host.current_view().map(|v| v.granted()).unwrap_or_default()
                    })
                }
                None => letibot_tools::view::GrantedRoots::default(),
            };
            let spawn = backend.host_processes().map(|h| h.spawner());
            (
                Box::new(backend),
                described,
                writable,
                monitors,
                granted,
                spawn,
            )
        };
        let (backend, backend_described, backend_writable, monitors, granted_roots, mcp_spawn) =
            placed;

        // `backend_confined`, asked of the backend that was actually built: a VM is a boundary by
        // construction, and a host or ssh backend is one only where a confinement was measured. A
        // remote session whose probe failed is unconfined, which is what its `describe` says.
        let backend_confined = in_vm || backend.boundary().is_some();

        // The workspace layer A places a path against is where THIS backend puts the session's
        // tree, not where the daemon's own repository is: over ssh the two differ (a fixed name in
        // the view, another on the machine), and a gate told the wrong one asks about every write
        // to the session's own checkout.
        let mut surroundings = surroundings;
        if let Some(where_it_works) = backend.workspace_path() {
            surroundings.workspace = Some(where_it_works);
        }

        Ok(Placed {
            backend,
            described: backend_described,
            writable: backend_writable,
            monitors,
            granted_roots,
            surroundings,
            confined: backend_confined,
            whole_host,
            mcp_spawn,
        })
    }

    /// The conversation this session opens on: the stored one resumed as it stands, forked onto this build's prompt when the stored rendering or vocabulary moved, repaired onto the prefix its rows chain from when it will not rebuild, else a fresh one.
    /// Answers transcript id, session, stored row count, resume rebuild, seat prefix and store id, and the attach sentence when the prompt is one this daemon would not compose now.
    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    fn open_the_conversation(
        store: &Option<Store>,
        stored: &Option<letibot_tokencore::store::StoredSession>,
        engine: &mut TurnEngine,
        parts: &Parts,
        cfg: &Config,
        prefix: &StablePrefix,
        dialect_sha: &str,
        notes: &mut Vec<String>,
    ) -> Result<
        (
            String,
            Session,
            usize,
            Option<ResumeReport>,
            StablePrefix,
            String,
            Option<String>,
            Option<String>,
            letibot_plugin::lifecycle::Stale,
        ),
        HarnessError,
    > {
        // A session already in the store is RESUMED, not opened a second time. Deciding it here rather than on a flag
        // is what makes the two entry points agree, since a restart and a head asking a running daemon are the same act.
        let resumed = match (&store, &stored) {
            (Some(s), Some(st)) if st.items > 0 => {
                let transcript_id = st.transcript_id.clone().ok_or_else(|| {
                    HarnessError::Store(format!(
                        "session {} has {} row(s) but no transcript row to hang them on; \
                     this store was written by something else",
                        st.id, st.items
                    ))
                })?;
                Some((s, transcript_id))
            }
            _ => None,
        };

        Ok(match resumed {
            Some((s, transcript_id)) => {
                let loaded = s
                    .load_transcript(&transcript_id)
                    .map_err(|e| HarnessError::Store(e.to_string()))?;

                // The refusal that has to stay: the tokens were produced by one renderer against one vocabulary, and
                // appending with another dialect would put two templates' bytes in one prompt with nothing downstream
                // able to see it, since the chain still verifies.
                let stored_meta = s
                    .stable_prefix_meta(&loaded.stable_prefix_id)
                    .map_err(|e| HarnessError::Store(e.to_string()))?;
                let stored_sha = stored_meta
                    .as_ref()
                    .map(|m| m.dialect_sha.clone())
                    .unwrap_or_default();
                // And the vocabulary that cut the stored ids: a resume replays them as numbers, so ids from another
                // vocabulary are valid numbers that mean other text. Same remedy as a dialect change, from the same
                // record; two GGUFs are compared nowhere here.
                let stored_vocab = stored_meta
                    .as_ref()
                    .map(|m| m.vocab_source.clone())
                    .unwrap_or_default();
                let vocab_moved = vocab_differs(&stored_vocab, parts.vocab.source());
                // A rendering that cannot be reused is not a conversation that cannot be continued:
                // `item_json` is dialect-neutral, so the items are the record and the tokens are a
                // cache. It forks rather than rewriting, and the cost is one cold prefill, stated.
                if stored_sha != dialect_sha || vocab_moved {
                    let store = s;
                    let items: Vec<letibot_transcript::TranscriptItem> =
                        loaded.items.iter().map(|(i, _, _)| i.clone()).collect();

                    let probe = engine
                        .open(&format!("{transcript_id}#reprefill-probe"), prefix)
                        .map_err(|e| {
                            HarnessError::Setup(format!("rendering the new prompt: {e}"))
                        })?;
                    let rec = StablePrefixRecord {
                        dialect_sha: dialect_sha.to_string(),
                        system: prefix.system.clone(),
                        tools_json: prefix.tools_json.clone(),
                        tokens: probe.ledger.prefix_tokens().to_vec(),
                        h_init: probe.ledger.h_init(),
                        vocab_source: parts.vocab.source().to_string(),
                        effort: cfg.effort.clone(),
                    };
                    drop(probe);
                    let new_prefix_id = store
                        .put_stable_prefix(&rec)
                        .map_err(|e| HarnessError::Store(e.to_string()))?;

                    // `#tN`, N counted the way `fork_to_summary` counts it, so the
                    // two forks cannot collide on an id.
                    let n: i64 = store
                        .connection_of("transcript")
                        .query_row(
                            "SELECT COUNT(*) FROM transcript WHERE session_id = ?1",
                            [cfg.session_id.as_str()],
                            |r| r.get(0),
                        )
                        .map_err(|e| HarnessError::Store(e.to_string()))?;
                    let new_id = format!("{}#t{}", cfg.session_id, n);

                    let mut rebuilt = engine
                        .open(&new_id, prefix)
                        .map_err(|e| HarnessError::Setup(format!("opening the fork: {e}")))?;
                    // Each item rendered against the history as it stood before it,
                    // which is `render_incremental`'s contract and what keeps the
                    // ledger rows aligned with the items.
                    rebuilt
                        .append_items(engine, &items, &mut letibot_turn::events::NullSink)
                        .map_err(|e| {
                            HarnessError::Setup(format!(
                                "re-rendering this conversation under {}: {e}",
                                parts.wiring.spec().name
                            ))
                        })?;

                    // Unsealed until every row is in: a daemon that dies while
                    // the rows go in reopens on the stored transcript, whole, not on part of
                    // this one. Sealed after the rows, and the fingerprint follows the seal.
                    store
                        .put_fork_unsealed(
                            &new_id,
                            &cfg.session_id,
                            &new_prefix_id,
                            &transcript_id,
                            items.len() as u32,
                        )
                        .map_err(|e| HarnessError::Store(e.to_string()))?;

                    // Written before the head attaches, so a daemon that dies now leaves a fork
                    // that resumes. A chunk per `BEGIN IMMEDIATE` transaction, because one
                    // autocommit per row held every daemon's write lock for minutes.
                    let rows = rebuilt.ledger.rows();
                    let mut run = Vec::with_capacity(rows.len());
                    for (i, row) in rows.iter().enumerate() {
                        let tokens = rebuilt.ledger.item_tokens(i).ok_or_else(|| {
                            HarnessError::Store(format!("no tokens for re-rendered row {i}"))
                        })?;
                        run.push((&rebuilt.items[i], row, tokens));
                    }
                    store
                        .append_items(&new_id, 0, run)
                        .map_err(|e| HarnessError::Store(format!("re-rendered rows: {e}")))?;
                    store
                        .seal_transcript(&new_id)
                        .map_err(|e| HarnessError::Store(e.to_string()))?;
                    // The session now speaks the prefix this daemon composes, and the column says
                    // so: left alone, it would report itself stale on its very next resume, having
                    // just been re-rendered onto exactly the prompt the comparison would compose.
                    store
                        .set_prefix_fingerprint(
                            &cfg.session_id,
                            &prefix_fingerprint(cfg.seat, prefix),
                        )
                        .map_err(|e| HarnessError::Store(e.to_string()))?;

                    let before: usize = loaded.items.iter().map(|(_, _, t)| t.len()).sum();
                    let recorded_under = if vocab_moved {
                        format!(
                            "the vocabulary `{}` and this daemon tokenizes with `{}`",
                            stored_vocab,
                            parts.vocab.source()
                        )
                    } else {
                        format!(
                            "dialect template {} and this daemon renders {}",
                            &stored_sha[..16.min(stored_sha.len())],
                            &dialect_sha[..16]
                        )
                    };
                    notes.push(format!(
                        "this conversation was recorded under {recorded_under}. Its {} item(s) \
                     were RE-RENDERED for this one — \
                     the stored tokens are a cache of the other rendering, the items \
                     themselves are the record, and nothing was detokenized to do it. \
                     {} token(s) became {}, which is one cold prefill, once, on the next \
                     turn. The old transcript {} keeps its tokens and its chain; this is \
                     a fork, and nothing stored was rewritten.",
                        items.len(),
                        before,
                        rebuilt.ledger.len(),
                        transcript_id,
                    ));

                    let rows = rebuilt.ledger.rows().len();
                    let report = ResumeReport {
                        transcript_id: new_id.clone(),
                        rows,
                        tokens: rebuilt.ledger.len(),
                        head: rebuilt.ledger_head(),
                        workspace: cfg.workspace.display().to_string(),
                        notes: std::mem::take(notes),
                    };
                    // Every row was written above, so none is pending.
                    (
                        new_id,
                        rebuilt,
                        rows,
                        Some(report),
                        prefix.clone(),
                        new_prefix_id,
                        // Re-rendered onto the prefix this daemon composes, so the session
                        // speaks it: nothing to say to a head that attaches.
                        None,
                        None,
                        // And a repaired session is not a re-seat either: the same prompt written
                        // again, so there is nothing a lifecycle layer could name as changed.
                        Default::default(),
                    )
                } else {
                    // A transcript whose rows do not rebuild is repaired, not refused for ever:
                    // `prefix_repair` forks onto the prefix the rows were really written under and
                    // leaves the old transcript untouched. Anything else keeps its refusal.
                    let mut transcript_id = transcript_id;
                    // The prefix the conversation is seated with - the row's own, or the one a
                    // repair found the rows chaining from.
                    let mut seated_prefix_id = loaded.stable_prefix_id.clone();
                    let mut repaired = false;
                    let session = match Session::restore(&loaded) {
                        Ok(session) => session,
                        Err(e) => match prefix_repair::rows_on_another_prefix(
                            s,
                            &cfg.session_id,
                            &loaded,
                            &e,
                        )
                        .map_err(|e| HarnessError::Store(e.to_string()))?
                        {
                            Some(fixed) => {
                                transcript_id = fixed.transcript_id;
                                seated_prefix_id = fixed.prefix_id;
                                repaired = true;
                                notes.push(fixed.note);
                                fixed.session
                            }
                            None => {
                                return Err(HarnessError::Store(format!(
                                    "session {}: {e}",
                                    cfg.session_id
                                )));
                            }
                        },
                    };
                    // What a head attaching to this session should be told, or `None` when the
                    // session speaks the prompt this daemon would compose now - and the same
                    // finding in the model's own voice, set and cleared with it.
                    let mut stale: Option<String> = None;
                    let mut stale_for_model: Option<String> = None;
                    // The same facts as a LIST, for a lifecycle layer: a layer that names the tool
                    // that arrived cannot get it out of a sentence.
                    let mut stale_facts = letibot_plugin::lifecycle::Stale::default();

                    // The prefix the session's own tokens came from - the store's
                    // record, not the daemon's current render. A compaction fork keeps
                    // it, exactly as the resume itself does.
                    let own = s
                        .stable_prefix_record(&seated_prefix_id)
                        .map_err(|e| HarnessError::Store(e.to_string()))?;
                    let own_prefix = StablePrefix {
                        system: own.system,
                        tools_json: own.tools_json,
                    };
                    let own_fingerprint = prefix_fingerprint(cfg.seat, &own_prefix);
                    // The fingerprint follows the transcript: a repair forked onto another prompt,
                    // so a column left behind would report this session stale against a prompt
                    // nobody is speaking.
                    if repaired {
                        s.set_prefix_fingerprint(&cfg.session_id, &own_fingerprint)
                            .map_err(|e| HarnessError::Store(e.to_string()))?;
                    }

                    // Message 0 is frozen, held up here against what this daemon would seat now: a build that changed
                    // the instructions, the schemas or the seat composes a prompt the session will never speak, and says
                    // nothing. The comparison is `prefix_fingerprint`'s, with the stored row as the fallback.
                    let seated = match repaired {
                        true => own_fingerprint.clone(),
                        false => stored
                            .as_ref()
                            .and_then(|r| r.prefix_fingerprint.clone())
                            .unwrap_or_else(|| own_fingerprint.clone()),
                    };
                    // A shadow's record is display-only (no model loop, no tools), so a moved prompt is no finding
                    // and nothing reseats. Pins are compared on their own: frozen in message 0 too, the column above
                    // hashes them out. A note alone waits for a base rebuild.
                    let pins_moved = pins_fingerprint(&own_prefix) != pins_fingerprint(prefix);
                    if cfg.seat != Seat::Shadow
                        && (seated != prefix_fingerprint(cfg.seat, prefix) || pins_moved)
                    {
                        let (was, is) = (
                            tool_schemas(&own_prefix.tools_json),
                            tool_schemas(&prefix.tools_json),
                        );
                        let mut added: Vec<String> = Vec::new();
                        let mut gone: Vec<String> = Vec::new();
                        // A schema that GREW is named as one, and it is not the same finding as a tool that arrived:
                        // it is in both lists, so the added/gone pair is silent about it, and a grown schema is exactly
                        // the case that started this.
                        let mut grew: Vec<String> = Vec::new();
                        for (name, schema) in &is {
                            match was.get(name) {
                                None => added.push(name.clone()),
                                Some(old) if old != schema => grew.push(name.clone()),
                                Some(_) => {}
                            }
                        }
                        for name in was.keys() {
                            if !is.contains_key(name) {
                                gone.push(name.clone());
                            }
                        }
                        let instructions =
                            instructions_of(&own_prefix.system) != instructions_of(&prefix.system);
                        let mut moved: Vec<&str> = Vec::new();
                        if instructions {
                            moved.push("the system instructions");
                        }
                        if !added.is_empty() || !gone.is_empty() || !grew.is_empty() {
                            moved.push("the tool schemas");
                        }
                        if pins_moved {
                            moved.push("the skill pins");
                        }
                        let say = stale_prefix_sentence(
                            &cfg.session_id,
                            &seated_at(stored.as_ref().map(|r| r.created_ms).unwrap_or(0)),
                            &moved,
                            &added,
                            &gone,
                            &grew,
                        );
                        // On the session's own log, and said AT ATTACH rather than here: a warning published before a
                        // head attaches is filed `Placed::Before` and not drawn. So it goes into the registry, which also
                        // tells a head already watching. The model gets its own, shorter sentence.
                        stale = Some(say);
                        stale_for_model = Some(stale_prompt_for_the_model(&added, &gone, &grew));
                        let mut tools: Vec<String> = added
                            .iter()
                            .chain(gone.iter())
                            .chain(grew.iter())
                            .cloned()
                            .collect();
                        tools.sort();
                        tools.dedup();
                        stale_facts = letibot_plugin::lifecycle::Stale {
                            prompt: stale.clone(),
                            tools,
                        };
                    }

                    let rows = session.ledger.rows().len();
                    let report = ResumeReport {
                        transcript_id: transcript_id.clone(),
                        rows,
                        tokens: session.ledger.len(),
                        head: session.ledger_head(),
                        workspace: cfg.workspace.display().to_string(),
                        notes: std::mem::take(notes),
                    };
                    (
                        transcript_id,
                        session,
                        rows,
                        Some(report),
                        own_prefix,
                        seated_prefix_id,
                        stale,
                        stale_for_model,
                        stale_facts,
                    )
                }
            }
            None => {
                let transcript_id = format!("{}#t0", cfg.session_id);
                let session = engine
                    .open(&transcript_id, prefix)
                    .map_err(|e| HarnessError::Setup(format!("opening the session: {e}")))?;
                let mut prefix_id = String::new();
                if let Some(s) = &store {
                    let rec = StablePrefixRecord {
                        dialect_sha: dialect_sha.to_string(),
                        system: prefix.system.clone(),
                        tools_json: prefix.tools_json.clone(),
                        tokens: session.ledger.prefix_tokens().to_vec(),
                        h_init: session.ledger.h_init(),
                        vocab_source: parts.vocab.source().to_string(),
                        effort: cfg.effort.clone(),
                    };
                    prefix_id = s
                        .put_stable_prefix(&rec)
                        .map_err(|e| HarnessError::Store(e.to_string()))?;
                    // `INSERT OR IGNORE`-shaped by hand: a session row may already be here with no rows behind it, so
                    // re-opening it is a resume of an empty conversation rather than a collision.
                    if stored.is_none() {
                        // Nothing is refused here: a package, shadow, reviewer, restore and test all
                        // write a row through this door, and the store DASHES a title another live
                        // session of the folder holds. Only a name a person typed is refused.
                        s.put_session(&SessionRecord {
                            id: cfg.session_id.clone(),
                            title: Some(cfg.title.clone()).filter(|t| !t.trim().is_empty()),
                            // Who answers, not what the vocabulary binds: `cfg.model` is the local alias whose tokenizer renders
                            // the prompt, while the turns may go to a provider. This row is what the picker draws. `Sessions::wiring`
                            // is the same fact from one expression.
                            model_id: cfg.prompt_model_name(),
                            dialect_sha: dialect_sha.to_string(),
                            workspace_root: cfg.workspace.display().to_string(),
                            owner: cfg.owner.clone(),
                            // Record it, so a later resume seats what this
                            // conversation was built with rather than whatever the
                            // daemon is running as then.
                            role: Some(cfg.seat.as_str().to_string()),
                            approvers: vec![],
                            parent_session_id: cfg.parent_session_id.clone(),
                        })
                        .map_err(|e| HarnessError::Store(e.to_string()))?;
                    }
                    if !transcript_exists(s, &transcript_id) {
                        s.put_transcript(&transcript_id, &cfg.session_id, &prefix_id)
                            .map_err(|e| HarnessError::Store(e.to_string()))?;
                        // The fingerprint of what this session was seated with, written where its transcript row is: a
                        // fork re-seats a session long after its creation and rewrites this, which is why it is not a field
                        // on the record above.
                        s.set_prefix_fingerprint(
                            &cfg.session_id,
                            &prefix_fingerprint(cfg.seat, prefix),
                        )
                        .map_err(|e| HarnessError::Store(e.to_string()))?;
                    } else if s
                        .item_count(&transcript_id)
                        .map_err(|e| HarnessError::Store(e.to_string()))?
                        == 0
                        && s.transcript_prefix_id(&transcript_id)
                            .map_err(|e| HarnessError::Store(e.to_string()))?
                            .as_deref()
                            != Some(prefix_id.as_str())
                    {
                        // An empty transcript on ANOTHER prompt is re-seated onto the one this daemon composes: with no rows
                        // there is no chain to rebuild and no cache to keep, so the old prefix would cost a new conversation a
                        // message 0 that cannot call the tools seated since. A transcript that HOLDS rows is untouched.
                        s.set_transcript_prefix(&transcript_id, &prefix_id)
                            .map_err(|e| HarnessError::Store(e.to_string()))?;
                        // And the fingerprint follows, for the reason its column exists: a session still describing the
                        // old prompt would report itself stale on the next resume, having just been re-seated.
                        s.set_prefix_fingerprint(
                            &cfg.session_id,
                            &prefix_fingerprint(cfg.seat, prefix),
                        )
                        .map_err(|e| HarnessError::Store(e.to_string()))?;
                        notes.push(format!(
                            "this session's transcript `{transcript_id}` was seated earlier with a \
                         prompt this daemon does not compose (a different build wrote its \
                         prefix row) and had no rows in it, so it has been re-seated onto the \
                         prompt this daemon composes. Nothing was lost: an empty transcript \
                         has no tokens whose chain depends on message 0. The work is done now \
                         and not at the first turn, which is where it used to fail — see \
                         `Store::set_transcript_prefix`."
                        ));
                    }
                }
                (
                    transcript_id,
                    session,
                    0,
                    None,
                    prefix.clone(),
                    prefix_id,
                    None,
                    None,
                    Default::default(),
                )
            }
        })
    }

    /// The embedder's start-up facts on the session's hub, which a head draws: the launcher
    /// sends daemon stderr nowhere, and the model-facing note alone leaves the operator blind.
    fn say_the_embedder(hub: &Hub, cfg: &Config) {
        if let Some(said) = cfg.embedder.take_fetch_note() {
            hub.warn("embedder_fetching", said);
        }
        if let Some(why) = cfg.embedder.fault() {
            hub.warn(
                "embedder_unavailable",
                format!("no embedder, so every score is the words alone: {why}"),
            );
        }
    }

    /// What kind of owner this session is: a child is a subagent, a
    /// daemon the bridge started for a brief is a package, the merge queue's reviewer is a gate run,
    /// and anything else is an interactive session nothing closes for idleness.
    fn owner_kind(cfg: &Config) -> letibot_tokencore::store::OwnerKind {
        use letibot_tokencore::store::OwnerKind;
        if cfg.parent_session_id.is_some() {
            OwnerKind::Subagent
        } else if cfg.seat == Seat::Gatekeeper {
            OwnerKind::Gate
        } else if cfg.parent_seat.is_some() {
            // The Claude Code seat whose package this daemon serves: `leticode_start`'s sessions.
            OwnerKind::Package
        } else {
            OwnerKind::Session
        }
    }

    /// Write this session's owner row and its root. Idempotent: a resume finds the row it left,
    /// with the operator's hold and the landing kept, and goes back to `live` on it.
    fn record_owner(
        store: &letibot_tokencore::store::Store,
        cfg: &Config,
    ) -> Result<(), letibot_tokencore::store::StoreError> {
        let now = letibot_metrics::now_ms() as i64;
        let mut owner = letibot_tools::lifecycle::owner_for_open(
            store,
            &cfg.session_id,
            Self::owner_kind(cfg),
            Some(cfg.workspace.display().to_string()),
            now,
        )?;
        owner.parent_id = cfg.parent_session_id.clone();
        // This daemon is the owner's own: its pid and start time are what the daemon-gone trigger
        // reads, so it never reads another daemon of the same repo as this one's.
        owner.daemon_pid = Some(std::process::id());
        owner.daemon_start = letibot_tools::exec::procs::read(std::process::id()).map(|p| p.start);
        let places = letibot_tools::lifecycle::Places::here();
        letibot_tools::lifecycle::register(store, &places, &owner)
    }

    /// The close this harness was opened out of, and the owner row's word for why it happened:
    /// `Some` when a stop had closed the session before this open. `Sessions` reads it to keep a
    /// closed session from being put to work; `restore_after_restart` reads it to restore nothing.
    pub fn closed_by_a_stop(&self) -> Option<&str> {
        self.closed_by_a_stop.as_deref()
    }

    pub fn open_with_registry(
        parts: &Parts,
        mut cfg: Config,
        hub: Arc<Hub>,
        adjudicator: Option<Box<dyn Adjudicator>>,
        extra_tool: Option<Box<dyn Tool>>,
        session_registry: Arc<letibot_sessionlog::registry::Registry>,
    ) -> Result<Self, HarnessError> {
        let mut notes: Vec<String> = Vec::new();
        // This session's hub joins the daemon's list, and can reach every other one: a card raised
        // while the operator's head is looking at a sibling session is answered by THAT head. The
        // list is pruned as it is read, so a closed session costs nothing after the next open.
        {
            let mut hubs = parts.hubs.lock().unwrap_or_else(|e| e.into_inner());
            hubs.retain(|h| h.strong_count() > 0);
            hubs.push(std::sync::Arc::downgrade(&hub));
        }
        hub.share_peers(parts.hubs.clone());
        // The store first, because it may change the configuration: a session already in it
        // carries its own workspace and seat, and the backend built below follows those.
        let Opening {
            store,
            corpus_sink,
            shadow_cell,
            corpus_counts,
            stored,
            writer,
        } = Self::open_the_stored(&mut cfg, &mut notes)?;
        // The shadow's answering state, shared by its oracle on the gate and its relay annotator.
        let shadow_answering = crate::shadow::permission::Answering::open(
            cfg.shadow.answers_anything(),
            cfg.store_at().map(|at| (at, cfg.session_id.clone())),
        );
        // How many blocks it takes before the operator is asked instead: `[automode]`, defaulting
        // to the numbers the tree shipped with.
        shadow_answering.with_block_limits(
            cfg.leticode
                .automode
                .blocks_in_a_row
                .unwrap_or(crate::shadow::permission::BLOCKS_IN_A_ROW),
            cfg.leticode
                .automode
                .blocks_per_session
                .unwrap_or(crate::shadow::permission::BLOCKS_A_SESSION),
        );
        // Whose shadow a card is offered to: this session's own when it is an oracle, else the one
        // its tree's ROOT handed down - a child has no shadow of its own (`shadow::watches`). Read
        // here because the point's prerequisites and the gate both ask it.
        let tree_shadow = match crate::shadow::is_oracle(&cfg) {
            true => Some(crate::shadow::TreeShadow::of(
                &cfg,
                shadow_cell.clone(),
                shadow_answering.clone(),
            )),
            false => parts.tree_shadow.clone(),
        };
        Self::say_the_embedder(&hub, &cfg);
        // Whether a stop closed this session before this open. This is the only moment the fact is
        // readable: `record_owner` below writes the row back to `live` and keeps only its close
        // timestamps. Carried on the harness for `restore_after_restart`, which does nothing for a
        // session whose work a close ended - see `crate::restart::closed_by_a_stop`.
        let closed_by_a_stop = match &store {
            Some(s) => crate::restart::closed_by_a_stop(s, &cfg.session_id),
            None => None,
        };
        // The owner row and its root, before anything this session creates: a row with no resource is
        // harmless, a resource with no row is a leak. A store that refuses leaves a note rather than
        // failing the open.
        if let Some(store) = &store
            && let Err(e) = Self::record_owner(store, &cfg)
        {
            notes.push(format!(
                "this session's owner row was not written ({e}), so `letibot gc` cannot attribute \
                 what it creates here"
            ));
        }

        // What the operator granted this session's TREE, or its review queue, before a restart. A
        // view grant is kept at the tree's root, so this reads a sibling's or the parent's answer
        // as well as its own.
        let tree_root = match &store {
            Some(s) => {
                crate::grants::tree_root(s, &cfg.session_id, cfg.parent_session_id.as_deref())
            }
            None => cfg.session_id.clone(),
        };
        cfg.kept_views = match &store {
            Some(s) => crate::grants::kept_views(s, &cfg),
            None => Vec::new(),
        };

        let (mut mode_source, parent_point, point_is_own) = Self::resolve_the_point(
            parts,
            &mut cfg,
            &store,
            stored.as_ref(),
            &session_registry,
            &mut notes,
        );

        let Placed {
            backend,
            described: backend_described,
            writable: backend_writable,
            monitors,
            granted_roots,
            surroundings,
            confined: backend_confined,
            whole_host: backend_whole_host,
            mcp_spawn,
        } = Self::place_the_tools(&mut cfg, &hub, &session_registry)?;
        // What the model is told about where it works, and what a path means to its tools: the tree as
        // it is spelled there, whenever the tools run elsewhere. On this box the workspace itself.
        cfg.tools_workspace = if cfg.in_a_guest() || cfg.placement.host().is_some() {
            surroundings.workspace.clone()
        } else {
            None
        };
        // The owner's home on that machine is a holding of this owner, on that host: the row this
        // box marks `lost` when the host stops answering, and the one the plan shows. The host's
        // own reaper reads the `owner.json` the placement wrote beside it.
        if let (Some(store), Some(name)) = (&store, cfg.placement.host()) {
            let hosts = letibot_tools::remote::Hosts::load();
            if let Some(host) = hosts.get(name) {
                let home = letibot_tools::remote::owner_home(&host.root, &cfg.session_id);
                let ledger = letibot_tools::remote::owner_ledger(&host.root, &cfg.session_id);
                for (kind, handle, stamp) in [
                    (
                        letibot_tools::lifecycle::REMOTE_HOME,
                        home,
                        "owner.json there names the owner",
                    ),
                    (
                        letibot_tools::lifecycle::REMOTE_JOBS,
                        ledger,
                        "the placement's own ledger, named as its home is",
                    ),
                ] {
                    let _ = store.put_holding(
                        &letibot_tokencore::store::HoldingRow::new(
                            &cfg.session_id,
                            kind,
                            letibot_tokencore::store::HoldingClass::Cache,
                            &handle,
                            stamp,
                            letibot_metrics::now_ms() as i64,
                        )
                        .on_host(Some(host.name.clone())),
                    );
                }
            }
        }
        let backend_boundary = backend.boundary();
        let backend_boundary_refusal = backend.boundary_refusal();

        // Retrieval is inert and stays inert: `ask_code` and `ask_corpus` abstain, and nothing is
        // behind them. A stub that answered would be the failure this design exists to prevent.
        let retrieval: Arc<dyn letibot_tools::builtins::retrieval::Retrieval> =
            Arc::new(letibot_tools::builtins::retrieval::Unavailable);
        // The web, the forge and MCP are REGISTERED rather than absent, so the registry is a
        // superset and the role decides what a prompt carries. Nothing is attached unless the
        // operator attached it: a search provider is egress and a credential.
        let mut external = letibot_tools::ExternalBackends::unattached();
        if let Some(name) = cfg.web_search.as_deref() {
            use letibot_websearch::{Mode, SearchConfig, Source};
            let lect = &cfg.leticode.web_search;
            let sources_for = |override_sources: Option<Vec<Source>>| -> Vec<Source> {
                override_sources.unwrap_or_else(|| match &lect.sources {
                    Some(v) => v.iter().filter_map(|s| Source::parse(s).ok()).collect(),
                    None => SearchConfig::default().sources,
                })
            };
            let lect_mode = match lect.mode {
                Some(crate::leticode_config::WebSearchMode::Blend) => Some(Mode::Blend),
                Some(crate::leticode_config::WebSearchMode::Fallback) => Some(Mode::Fallback),
                None => None,
            };
            let config = match name {
                "auto" => SearchConfig {
                    sources: sources_for(None),
                    mode: lect_mode.unwrap_or(Mode::Blend),
                },
                "blend" => SearchConfig {
                    sources: sources_for(None),
                    mode: Mode::Blend,
                },
                "fallback" => SearchConfig {
                    sources: sources_for(None),
                    mode: Mode::Fallback,
                },
                "brave" => SearchConfig {
                    sources: vec![Source::Brave],
                    mode: Mode::Blend,
                },
                "deepseek" => SearchConfig {
                    sources: vec![Source::DeepSeek],
                    mode: Mode::Blend,
                },
                other => {
                    return Err(HarnessError::Setup(format!(
                        "--web-search {other}: use auto, blend, fallback, brave or deepseek"
                    )));
                }
            };
            match letibot_websearch::attach(&config) {
                Ok(p) => external.search = p,
                // Refuse at open, not at the first search: a 401 three seconds into a turn
                // names neither the key nor the file it is missing from.
                Err(why) => {
                    return Err(HarnessError::Setup(format!("--web-search {name}: {why}")));
                }
            }
        }
        if cfg.web_fetch {
            let curl = match letibot_webfetch::CurlFetcher::attach() {
                Ok(f) => f,
                // Refuse at open, not at the first fetch: a missing curl into a turn names
                // neither the binary nor the flag that would have attached it.
                Err(why) => return Err(HarnessError::Setup(format!("--web-fetch: {why}"))),
            };
            let wf = &cfg.leticode.web_fetch;
            let policy = letibot_webfetch::WebFetchPolicy {
                fallback: wf.fallback_enabled(),
                prefer_deepseek: wf.prefers_deepseek(),
            };
            // The solver is the operator's own service and opt-in. A bad address is refused here,
            // where the sentence names the key, rather than on the first page a bot check blocks.
            let solver = match wf.solver.as_deref() {
                Some(addr) => {
                    let budget = wf.timeout().unwrap_or(letibot_webfetch::TIMEOUT);
                    match letibot_webfetch::SolverFetcher::new(addr, budget) {
                        Ok(s) => Some(s),
                        Err(why) => return Err(HarnessError::Setup(format!("--web-fetch: {why}"))),
                    }
                }
                None => None,
            };
            // A blocked page is worth saying what this box does about it, in the order it does it:
            // the solver first when one is set, the paid fallback after it.
            let mut tries: Vec<String> = Vec::new();
            if solver.is_some() {
                tries.push(format!(
                    "the challenge solver at {}",
                    wf.solver.as_deref().unwrap_or("")
                ));
            }
            if policy.fallback {
                tries.push("DeepSeek's Fetch API".to_string());
            }
            let curl = match tries.is_empty() {
                true => curl,
                false => {
                    curl.with_bot_hint(format!("this box then tries {}", tries.join(", and then ")))
                }
            };
            let curl = match wf.timeout() {
                Some(t) => curl.with_timeout(t),
                None => curl,
            };
            // A bad key refuses the session here: an unsigned fetch would pass as signed.
            let curl = match wf
                .signing()
                .map_err(|why| HarnessError::Setup(format!("--web-fetch: {why}")))?
            {
                Some((key, agent)) => match letibot_webfetch::BotAuth::load(key, agent) {
                    Ok(signer) => curl.with_signer(signer),
                    Err(why) => return Err(HarnessError::Setup(format!("--web-fetch: {why}"))),
                },
                None => curl,
            };
            // The DeepSeek fallback runs inside this tool under the same gate and call.
            external.fetch = letibot_webfetch::attach_with_solver(curl, policy, solver);
        }
        // MCP servers from the user file, and a checkout's `.mcp.json` only where the user file
        // trusts it; a project leticode.toml's `[mcp]` is named and not started.
        // Attached even when empty, so a `/mcp reload` that adds a server reaches the doors. A
        // stdio server starts through this session's boundary, where it has one.
        let mcp_spawn = mcp_spawn.unwrap_or_else(|| Arc::new(letibot_tools::exec::Literal));
        let (mcp, mcp_warnings) = crate::mcp::Live::open_with(&cfg, mcp_spawn);
        for line in mcp_warnings {
            hub.warn("mcp_server", line);
        }
        external.mcp = mcp.catalog();
        if cfg.read_project_config
            && let Some(path) = crate::leticode_config::LeticodeConfig::discover(&cfg.workspace)
        {
            let loaded = crate::leticode_config::LeticodeConfig::load_keeping_last_good(
                &path,
                crate::leticode_config::Level::Project,
            );
            for w in &loaded.warnings {
                hub.warn("mcp_server", w);
            }
            if !loaded.config.mcp.is_empty() {
                let names: Vec<&str> = loaded.config.mcp.keys().map(String::as_str).collect();
                hub.warn(
                    "mcp_server",
                    format!(
                        "{} declares MCP server(s) {} and a project file does not start processes. \
                         Move the tables to the user leticode.toml to use them.",
                        path.display(),
                        names.join(", ")
                    ),
                );
            }
        }
        let external = external;
        // Both halves of the intent ledger are built for every session: not attaching them makes
        // every completion `NoEncoder`, which is a state whose reason is ours.
        let intent = Arc::new(IntentLedger::new());
        // The question slot: the wiring is built before the gate, and the `Answers` it waits on is
        // built WITH the gate as one act with the hub's answer sink. So the gate fills the slot and
        // the tool reads it when called, which is also when a head is attached.
        let question_head: Arc<
            std::sync::Mutex<Option<Arc<dyn letibot_tools::builtins::intent::Questioner>>>,
        > = Default::default();
        let intent_wiring = intent_tools::Wiring {
            ledger: intent.clone(),
            questioner: Arc::new(crate::answers::SlotQuestioner(question_head.clone())),
            ..intent_tools::Wiring::standalone()
        };
        // `--role planner` IS plan mode, so the state says so: otherwise `PlanMode::active` is
        // false for the seat whose whole name is plan mode. The turn and call ids are this seat
        // rather than a decision, because inventing a call id would point a refusal at nobody.
        if cfg.seat == Seat::Planner {
            intent_wiring
                .plan
                .enter("open", &format!("--role {}", cfg.seat.as_str()));
        }

        let mut registry: Registry = letibot_tools::read_only_tools(retrieval.clone())
            .map_err(|e| HarnessError::Setup(format!("registering the M1 tool set: {e}")))?;
        // The session's todo list, restored before the tool that writes it is seated: a resume comes
        // back with the plan the model was working from. A storeless run still gets the tool, it just
        // has nowhere to persist the list.
        let todo_board = Arc::new(TodoBoard::new(
            store
                .as_ref()
                .map(|s| s.todos(&cfg.session_id).unwrap_or_default())
                .unwrap_or_default(),
        ));
        // And registered in the daemon's board map, root or child alike: the one place a parent's
        // `todo_write` with a `target` can find this session's board, so what a parent told a child
        // survives the restart.
        parts
            .child_boards
            .register(&cfg.session_id, todo_board.clone());
        // The slot a child of this session reads to join the tree. Declared
        // here, before the runner that holds it, and filled once `job_watch` exists
        // below - see `HarnessTaskRunner::tree_watch`.
        let tree_watch_slot: Arc<std::sync::Mutex<Option<Arc<crate::jobwatch::JobWatchers>>>> =
            Default::default();
        // The slot a child of this session reads to reach the head's answers, seeded with what THIS
        // session inherited: a child's card is answered by its tree's root, so a child with its own
        // answers would answer into a hub no head is attached to.
        let head_answers_slot: Arc<std::sync::Mutex<Option<Arc<crate::answers::Answers>>>> =
            Arc::new(std::sync::Mutex::new(parts.tree_head.clone()));
        // The daemon's own server window, shared with the runner: a spawn may ask for `model:
        // "local"` while this session is on a cloud provider, and then the child plans against the
        // SERVER's window, which is this cell.
        let local_window_cell: Arc<std::sync::Mutex<Option<Option<u64>>>> = Default::default();
        // This session's point, in a cell its own runner can see: `base` is a clone taken at open
        // and nothing updates it, so a cell is the only way a spawn reads the point the session is
        // AT. Its value is written below, where the point is final.
        let point_cell: Arc<std::sync::Mutex<letibot_tools::mode::Mode>> =
            Arc::new(std::sync::Mutex::new(cfg.mode));
        // A child's ceiling: the point `resolve_the_point` found it under, followed live through
        // the tree table for as long as that session is open in this daemon. Its parent's, unless
        // it was given another's (`Config::point_of`, a reviewer under the one that put its branch up).
        // A Claude Code caller (`cc-<id>`) owns the session but has no letibot point to hold it under.
        let parent_ceiling = cfg
            .point_of
            .clone()
            .or_else(|| cfg.parent_session_id.clone())
            .filter(|parent| sets_a_ceiling(parent))
            .map(|parent| {
                crate::harness::trees::Ceiling::new(
                    parent.clone(),
                    parts.trees.clone(),
                    parent_point.unwrap_or(cfg.mode),
                )
            });
        // The slot a child of this session hands its survivors to - this session's process host,
        // filled once the backend has one, `tree_watch_slot`'s reason: a child's estate is settled
        // against the session that outlives it, and a leftover with nowhere to go is an orphan.
        let heir_slot: Arc<std::sync::Mutex<Option<Arc<dyn letibot_tools::exec::ProcessHost>>>> =
            Default::default();
        // Where this session's plugin host lands, filled by the daemon once it opens the session's
        // layers and read by a child of this session for what it inherits. Declared here, before the
        // runner that holds it, `tree_watch_slot`'s reason.
        let plugin_slot: Arc<std::sync::Mutex<Option<Arc<crate::plugins::PluginHost>>>> =
            Default::default();
        // The model this session is RUNNING on, for a child that names none of its own: the same
        // slot shape, for the runner's `base` reason - `base` is a clone from here, and a fallback
        // that moves the session later never reaches it. Seeded with the opening choice; the
        // harness writes it where the fact changes (`set_provider_now`), a restored switch included.
        let live_model: Arc<std::sync::Mutex<Option<crate::config::ProviderConfig>>> =
            Arc::new(std::sync::Mutex::new(cfg.provider.clone()));
        // The model this session's SUBAGENTS run on, when the operator chose one: seeded from the
        // session's own row, which is where `/models NAME --subagents` wrote it, so a restart brings
        // the choice back with the session. `None` is *no choice* and the tree's `[subagents] model`
        // decides, which is what every session did before there was a choice to make.
        let subagent_choice: Arc<std::sync::Mutex<Option<String>>> =
            Arc::new(std::sync::Mutex::new(
                store
                    .as_ref()
                    .and_then(|s| s.subagent_model(&cfg.session_id).ok())
                    .flatten(),
            ));
        // This session's handle list, in one place: the runner is what `task` and `task_result`
        // ask, and the tree entry is what the daemon's worker asks when it runs a parked child's
        // turn - see `crates::trees`. One map, or the two would hand out different children.
        let tree_slots: crate::harness::children::TaskSlots =
            parts.tree_slots.clone().unwrap_or_default();
        // The cap on this tree's RUNNING subagents, seeded the same way from the session's own row:
        // `/subagents N` wrote it, so a restart brings the number back with the session. A row that
        // says nothing means the config's `[subagents] max_running` is in force, and `fresh` - this
        // open CREATED the tree - makes even that nothing a write: a tree's key is a pointer address,
        // and a new tree must not inherit the cap a dead one left at the same address.
        parts.trees.admission.open_tree(
            crate::harness::admission::tree_key(&tree_slots),
            parts.tree_slots.is_none(),
            store
                .as_ref()
                .and_then(|s| s.subagent_cap(&cfg.session_id).ok())
                .flatten(),
        );
        // The one connection onto this session's store that the runner opens lazily, shared here
        // because TWO doors need it: the children's records, and the answer a `job_wait` on a job
        // the live table no longer holds is given (`JobFates`).
        let run_store_cell: Arc<std::sync::Mutex<Option<Store>>> =
            Arc::new(std::sync::Mutex::new(None));
        let task_runner: Arc<dyn letibot_tools::builtins::task::TaskRunner> =
            Arc::new(HarnessTaskRunner {
                vocab: parts.vocab.clone(),
                wiring: parts.wiring.clone(),
                mode_store: parts.mode_store.clone(),
                registry: session_registry.clone(),
                heir: heir_slot.clone(),
                base: cfg.clone(),
                tasks: parts.tasks.clone(),
                skills: parts.skills.clone(),
                lsp: parts.lsp.clone(),
                child_boards: parts.child_boards.clone(),
                // And the daemon's review desk, for the same reason: the child's own harness
                // registers `review_verdict` bound to its own session id, and the desk it submits to
                // has to be the one this session opened the review on.
                reviews: parts.reviews.clone(),
                claude: parts.claude.clone(),
                slots: tree_slots.clone(),
                trees: parts.trees.clone(),
                // Filled below, once this harness has built its own `job_watch`.
                tree_watch: tree_watch_slot.clone(),
                // Filled as this session's gate is built: a root's own answers, or the ones
                // its tree inherited (see `HarnessTaskRunner::head_answers`).
                head_answers: head_answers_slot.clone(),
                // Whose shadow a child's cards are offered to, read where the gate read it.
                tree_shadow: tree_shadow.clone(),
                local_window: local_window_cell.clone(),
                point: point_cell.clone(),
                foreign_vocabs: Default::default(),
                placed: Arc::new(std::sync::Mutex::new(Vec::new())),
                merge_store: run_store_cell.clone(),
                plugin_slot: plugin_slot.clone(),
                live_model: live_model.clone(),
                subagent_choice: subagent_choice.clone(),
                // Nothing read yet: the first spawn of this session reads the two levels and fills it.
                spawn_files: Default::default(),
                hubs: parts.hubs.clone(),
                provider_troubles: parts.provider_troubles.clone(),
            });
        // Cloned before `with_session_tools` takes it: `digest` folds its findings through the same
        // subagent runner `task` uses, or a digest would be a subagent tree `task_result` cannot show.
        let digest_runner = task_runner.clone();
        // The daemon half of `todo_write`'s `target`, bound to THIS session as the caller: the author
        // stamp and the parentage check are the daemon's facts and never the call's claim.
        let child_todos: Arc<dyn letibot_tools::builtins::todo::ChildTodos> =
            Arc::new(crate::child_todos::ParentTodos::new(
                cfg.session_id.clone(),
                session_registry.clone(),
                parts.child_boards.clone(),
            ));
        // And it is the session's holder of subagent handles, for the watchers and `job_kill`
        // both. Cloned because `task_runner` is moved into the registry next, and all three must
        // see one runner: a second would hand out handles its sibling cannot collect or stop.
        let subagent_runner = task_runner.clone();
        // The merge queue, from the model's side, registered before the session tools so the real
        // desk is the one seated. Bound to THIS session, so every move is recorded as
        // `agent:<session>`; a daemon with no store gets the tool that says so.
        let queue_desk: Arc<dyn letibot_tools::builtins::queue::QueueDesk> = match cfg.store_at() {
            Some(at) => Arc::new(crate::mergequeue::desk::SessionQueue::new(
                // The queue's tables are the shared file's, and a desk reads nothing else. The
                // connection is opened by this session's first queue verb and held to its last:
                // it is the desk's, not the verb's. That is a CPU saving, not a write cut: this
                // daemon has held the same file through its supervisor since start, so a verb
                // dropping a freshly opened handle was never closing the last one
                // (`desk::SessionQueue::held`, TODO R440).
                at.path("merge_queue"),
                cfg.session_id.clone(),
                cfg.workspace.clone(),
                session_registry.clone(),
            )),
            None => Arc::new(letibot_tools::builtins::queue::NoQueue),
        };
        // `queue enqueue`'s `todo`: the row a caller names waits on the queue row the call
        // answered with, and the idle check closes it when the branch lands.
        let attach: Arc<dyn letibot_tools::builtins::queue::TodoAttach> =
            Arc::new(crate::harness::nags::SessionTodos {
                board: todo_board.clone(),
            });
        registry
            .register(Box::new(
                letibot_tools::builtins::queue::QueueTool::new(queue_desk).with_todos(attach),
            ))
            .map_err(|e| HarnessError::Setup(format!("registering the queue tool: {e}")))?;
        // The plugin loop: a pane written, built, tested and loaded at run time. The host does not
        // exist yet (the daemon builds it when it opens a session), so the desk holds a SLOT the
        // daemon fills; scaffold and build need no host at all.
        let plugin_desk: Arc<dyn letibot_tools::builtins::plugin::PluginDesk> =
            Arc::new(crate::plugins::desk::SessionPlugins::new(
                cfg.session_id.clone(),
                crate::plugins::session_plugins_dir(&cfg.session_id),
                plugin_slot.clone(),
                hub.clone(),
            ));
        registry
            .register(Box::new(letibot_tools::builtins::plugin::PluginTool::new(
                plugin_desk.clone(),
            )))
            .and_then(|_| {
                registry.register(Box::new(
                    letibot_tools::builtins::plugin::PluginHooksTool::new(plugin_desk),
                ))
            })
            .map_err(|e| HarnessError::Setup(format!("registering the plugin tools: {e}")))?;
        // The model's own verbs on its own session: each one lands in this session's own queue,
        // so a re-seat happens at the end of the turn that asked for it with no head and no tmux.
        let self_desk: std::sync::Arc<dyn letibot_tools::builtins::session_self::SessionSelf> =
            std::sync::Arc::new(crate::selfverbs::SessionAsks::new(
                cfg.session_id.clone(),
                hub.clone(),
            ));
        letibot_tools::register_self_verbs(&mut registry, self_desk)
            .map_err(|e| HarnessError::Setup(format!("registering the self verbs: {e}")))?;
        // `task_resume`: registered here rather than in `with_session_tools` because only the
        // daemon's runner records children to bring back, and a registry without one has nothing
        // for the verb to act on.
        registry
            .register(Box::new(
                letibot_tools::builtins::task::TaskResumeTool::new(task_runner.clone()),
            ))
            .map_err(|e| HarnessError::Setup(format!("registering task_resume: {e}")))?;
        // The host's room, registered before `with_session_tools` so the real link is the one
        // seated: when a coordinator exists on this box and this session is top-level, since a
        // subagent speaks through its parent. A tag's agent is the exception.
        //
        // A package (a session a Claude/MCP seat started) is the second exception: it is in its
        // project's room only, where its seat and siblings are (`docs/room.md`, *A package's
        // room*), not the box's host room.
        let top_level = crate::room::is_top_level(&cfg);
        //
        // A connection that cannot be made is said once and is not fatal: a session whose room is
        // unreachable is a session that works, and its `room` tool refuses by name.
        let mut room_connector: Option<crate::room::link::Connector> = None;
        let room_late = std::sync::Arc::new(crate::room::link::LateRoom::default());
        let seat = crate::room::seat::SeatCell::new(cfg.workspace.clone(), Some(hub.clone()));
        // The tree, which the room cannot see for itself. One roster per open: the link the session
        // may get is the only reader, and every answer it asks for is cut once per registry change.
        // The open itself LISTS NOTHING - `seat_of` and `room_key_of` answer from the store's index,
        // one `lookup` per hop of this session's chain - so the store's first full listing is the
        // link's first ask for a room's members, not this line (an open scans nothing).
        let roster = crate::room::roster::Roster::new(session_registry.clone());
        let seat_parent = if cfg.room {
            None
        } else {
            roster.seat_of(
                &cfg.session_id,
                cfg.parent_session_id.as_deref(),
                cfg.parent_seat.as_deref(),
            )
        };
        // Which room this session is in: the project its chain hangs from, keyed the way the rest of
        // the tree keys a folder - a package's included, whose chain ends in the seat that started it
        // and therefore in the project it works in. The coordinator's own sessions serve every
        // project, so they are in the host room only.
        let project = if cfg.room {
            String::new()
        } else {
            roster.room_key_of(
                &cfg.session_id,
                cfg.parent_session_id.as_deref(),
                &cfg.workspace.display().to_string(),
            )
        };
        let room = match (
            cfg.room_link,
            top_level || seat_parent.is_some(),
            crate::room::socket_path(),
        ) {
            // A package is in its project's room and nowhere else, so one whose workspace is no
            // project has no room at all rather than the box's.
            (true, true, _) if !top_level && project.is_empty() => {
                room_late.explaining(no_room_sentence(&cfg));
                None
            }
            (true, true, Some(socket)) => {
                let bell: std::sync::Arc<dyn Fn(&str) + Send + Sync> = {
                    let bell = std::sync::Arc::clone(session_registry.bell());
                    std::sync::Arc::new(move |session: &str| bell.ring_wake(session))
                };
                // Who may restart the room on this session's behalf: the launcher, on the daemon's
                // own path, and nobody on a fixture or on the coordinator itself. A box with no
                // launcher gets `None`, so the pane offers no key rather than one that refuses.
                let supervisor: Option<std::sync::Arc<dyn crate::room::supervise::RoomSupervisor>> =
                    crate::room::supervise::Launcher::found()
                        .filter(|_| cfg.restart_room)
                        .map(|l| std::sync::Arc::new(l) as _);
                // Which room this session is in, from the one answer above.
                let roster: std::sync::Arc<dyn crate::room::roster::RosterSource> = roster;
                let session = cfg.session_id.clone();
                let path = socket.clone();
                let here = project.clone();
                let seat = seat.clone();
                // A package's seat is its project's: the room it joins, and no other. `top_level`
                // is false here only for a session whose chain hangs from a seat.
                let package = (!top_level).then_some(seat_parent.clone()).flatten();
                // The queue's rows the `read` claim check looks up: the store THIS daemon opened,
                // which a link without one reports as a check it could not make.
                let db = store
                    .as_ref()
                    .and_then(|s| s.path())
                    .map(|p| p.to_path_buf());
                let connect: crate::room::link::Connector = Box::new(move || {
                    let room = crate::room::link::SessionRoom::connect(
                        &session,
                        &path,
                        &here,
                        Some(roster.clone()),
                        bell.clone(),
                        supervisor.clone(),
                    )?;
                    room.set_seat(seat.clone());
                    room.set_store(db.clone());
                    if let Some(seat) = &package {
                        room.only_the_projects_room(seat.clone());
                    }
                    Ok(room)
                });
                // No socket yet is not an error: the coordinator may start after this session, and
                // the room pass tries again.
                let first = if socket.exists() {
                    connect()
                } else {
                    Err(String::new())
                };
                room_connector = Some(connect);
                match first {
                    Ok(room) => {
                        room_late.set(room.clone());
                        Some(room)
                    }
                    Err(why) if why.is_empty() => {
                        room_late.explaining(format!(
                            "this session has no room yet: the coordinator is a daemon of its own \
                             (`harnessd --room`, which `letibot --room` starts) and nothing is \
                             listening at {} yet. Its room is `{}`; it joins by itself once that \
                             answers",
                            socket.display(),
                            room_words(&project)
                        ));
                        None
                    }
                    Err(why) => {
                        room_late.explaining(format!(
                            "this session has no room: the coordinator at {} refused the \
                             connection ({why}), and its room is `{}`. Nothing can be posted, \
                             claimed or held until that answers - which it retries once a second",
                            socket.display(),
                            room_words(&project)
                        ));
                        notes.push(format!(
                            "the room at {} could not be reached ({why}), so `room` will refuse \
                             until it is: the coordinator is a daemon of its own (`harnessd \
                             --room`)",
                            socket.display()
                        ));
                        None
                    }
                }
            }
            // A session that is in no room, and the true reason for each, rather than one
            // sentence blaming the coordinator.
            (true, false, _) => {
                room_late.explaining(no_room_sentence(&cfg));
                None
            }
            (true, true, None) => {
                room_late.explaining(format!(
                    "this session has no room yet: the coordinator is a daemon of its own (`harnessd \
                     --room`, which `letibot --room` starts) and this box has no socket for one \
                     (`{}` is unset and there is no runtime directory to put one in). Its room is \
                     `{}`; it joins by itself once that answers",
                    crate::room::SOCKET_ENV,
                    room_words(&project),
                ));
                None
            }
            (false, _, _) => {
                room_late.explaining(
                    "this session has no room: the daemon opened it with rooms off (`[room] off`, \
                     or a fixture), so nothing here can post, claim or hold"
                        .to_string(),
                );
                None
            }
        };
        // Registered whatever the answer above was: this session's `room` tool then refuses in the
        // words of its OWN case - a subagent, a box with no coordinator, a coordinator that refused
        // the connection - instead of one sentence that blamed the coordinator for all three.
        {
            registry
                .register(Box::new(letibot_tools::builtins::room::RoomTool::new(
                    room_late.clone(),
                )))
                .map_err(|e| HarnessError::Setup(format!("registering the room tool: {e}")))?;
            // The seat's own standing rule, over the same link: a watch is filed by the room, so a
            // session whose coordinator has not answered yet is told that rather than believed.
            registry
                .register(Box::new(
                    letibot_tools::builtins::room_watch::RoomWatchTool::new(room_late.clone()),
                ))
                .map_err(|e| {
                    HarnessError::Setup(format!("registering the room watch tool: {e}"))
                })?;
        }
        // The host's own changelog, written: a change to this machine's settings is done by a
        // `bash` call and recorded here, so the reason and the operator's words outlive the
        // conversation. Registered before `with_session_tools`, which seats a stub only where none is.
        registry
            .register(Box::new(
                letibot_tools::builtins::changelog::HostChangelogTool::new(std::sync::Arc::new(
                    crate::changelog_scope::ConfigChangelog::new(cfg.session_id.clone()),
                )),
            ))
            .map_err(|e| HarnessError::Setup(format!("registering the host changelog: {e}")))?;
        // This box's own settings, in the platform's vocabulary: a `set` reads the current value,
        // applies the platform's command and appends the changelog line, so the record's `before`
        // is a measurement. It carries the channel because a root setting goes through `sudo -A`.
        registry
            .register(Box::new(
                letibot_tools::builtins::host_config::HostConfigTool::new(std::sync::Arc::new(
                    crate::changelog_scope::ConfigChangelog::new(cfg.session_id.clone()),
                ))
                .with_channel(letibot_tools::builtins::host_config::Channel::new(
                    cfg.socket.clone(),
                    cfg.session_id.clone(),
                )),
            ))
            .map_err(|e| HarnessError::Setup(format!("registering the host config: {e}")))?;
        // Letibot's own configuration, from the model's side. The config dir stays masked inside
        // the session - a model that edits its own boundary grants itself anything - so what is
        // registered is a door: a read the operator allows, and a proposal they answer. Registered
        // before `with_session_tools`, which seats a stub only where none is.
        registry
            .register(Box::new(letibot_tools::builtins::config::ConfigTool::new(
                std::sync::Arc::new(crate::config_desk::SessionConfig::here()),
            )))
            .map_err(|e| HarnessError::Setup(format!("registering the config tool: {e}")))?;
        let seat_cell = letibot_tools::builtins::skill::Seat::new();
        // The per-session tool facts: the doors, the roles this seat may start and a reach
        // restriction all ride in the late tier, so the head's tool schemas are one fixed text
        // per build.
        let task_doors = task_runner.doors();
        let task_child_default = task_runner.children_default();
        let reach = crate::profiles::reach(&cfg, &crate::profiles::table(&cfg));
        let task_note = letibot_tools::builtins::task::config_context(
            &reach.roles,
            &task_doors,
            task_child_default.as_deref(),
        );
        let reach_note = letibot_tools::builtins::task::reach_context(&reach).unwrap_or_default();
        registry = letibot_tools::with_session_tools(
            registry,
            todo_board.clone(),
            Some(child_todos),
            // The room's half of `todo_write`: a row that waits on another session's answer. It is
            // the same slot the `room` tool talks through, so a link made after the open reaches
            // both - and a box with no coordinator refuses the ask by name.
            Some(room_late.clone()),
            // And the store's half: a row that waits on ANOTHER board - a seat's, another
            // session's of this project - read by name in the call that writes the wait.
            Some(std::sync::Arc::new(crate::seat_boards::SeatBoards::new(
                cfg.store_at(),
                cfg.workspace.to_string_lossy(),
            ))
                as std::sync::Arc<dyn letibot_tools::builtins::todo::Boards>),
            task_runner,
            parts.skills.clone(),
            // Filled below, once the prefix is composed: only then is this session's tool list
            // final, and `skill` reads a skill's `requires` against exactly that list.
            seat_cell.clone(),
            parts.lsp.clone(),
            // What this seat may reach through the `task` family: the roles its profile lets it
            // start - listed in `task`'s description and enforced at the spawn - and, for the
            // queue's own session, the reviewers it was handed and no other session.
            reach,
            cfg.leticode.todo_write_partial(),
        )
        .map_err(|e| HarnessError::Setup(format!("registering the todo tool: {e}")))?;
        registry
            .register(Box::new(letibot_tools::builtins::write::Write))
            .and_then(|_| registry.register(Box::new(letibot_tools::builtins::edit::Edit)))
            .map_err(|e| HarnessError::Setup(format!("registering the write tools: {e}")))?;
        // The reviewer's own door, registered for EVERY session: a role that names a tool the
        // registry does not hold is refused at resolve. What makes it usable is the desk, which
        // answers only a child whose review the queue opened. The id is bound here, not read.
        registry
            .register(Box::new(
                letibot_tools::builtins::verdict::ReviewVerdictTool::new(
                    parts.reviews.clone(),
                    cfg.session_id.clone(),
                ),
            ))
            .map_err(|e| HarnessError::Setup(format!("registering the review verdict: {e}")))?;
        // Standing notes, scoped to the stored workspace and the box-wide dir. Registered for every session; the role decides who seats it.
        // The near-copy gate scores with the box's second tier, so a paraphrased duplicate is refused.
        registry
            .register(Box::new(
                letibot_tools::builtins::notes::NotesTool::new(std::sync::Arc::new(
                    crate::notes_scope::ConfigNotes::of(&cfg),
                ))
                .with_tier(cfg.tier()),
            ))
            .map_err(|e| HarnessError::Setup(format!("registering the notes tool: {e}")))?;
        registry
            // The box-wide `[memory]` under the session's project's own: the
            // project is this session's workspace, settled above, not the daemon's.
            .register(Box::new(
                letibot_tools::builtins::bash::Bash::with_memory(
                    crate::leticode_config::memory_policy(
                        cfg.memory,
                        &cfg.leticode_user,
                        &cfg.workspace,
                        cfg.read_project_config,
                    ),
                )
                .with_foreground(crate::leticode_config::foreground_policy(
                    &cfg.leticode_user,
                    &cfg.workspace,
                    cfg.read_project_config,
                ))
                .with_firecode_route(firecode_route(&cfg))
                .refusing_whole_suites(refuses_whole_suites(&cfg)),
            ))
            // The way home from a VM seat: one command on this machine, adjudicated as a host
            // seat's. Registered only where there is such a door - a role naming a tool the
            // registry does not hold is refused at resolve, so the two must agree.
            .and_then(|_| match cfg.placement.is_vm() {
                true => registry.register(Box::new(letibot_tools::builtins::host::Host)),
                false => Ok(()),
            })
            // `sync_out`: the other way a VM seat reaches this box, and a narrower one - it runs
            // no command, it carries the session's own branch into the worktree it was cut from.
            // Seated with `in_a_guest`, the one spelling of that question, so the registry and the
            // role table cannot disagree about who has the door.
            .and_then(|_| match cfg.in_a_guest() {
                true => registry.register(Box::new(letibot_tools::builtins::sync_out::SyncOut)),
                false => Ok(()),
            })
            // The runner goes in with the listing: a parent's `job_list` shows what its RUNNING
            // children hold, and only the runner knows which children are still here.
            .and_then(|_| {
                registry.register(Box::new(
                    letibot_tools::builtins::jobs::JobList::with_tasks(subagent_runner.clone()),
                ))
            })
            .and_then(|_| registry.register(Box::new(letibot_tools::builtins::jobs::JobOutput)))
            .and_then(|_| registry.register(Box::new(letibot_tools::builtins::jobs::JobExtend)))
            .and_then(|_| registry.register(Box::new(letibot_tools::builtins::jobs::JobResume)))
            .and_then(|_| registry.register(Box::new(letibot_tools::builtins::jobs::JobWait)))
            .and_then(|_| {
                registry.register(Box::new(
                    letibot_tools::builtins::jobs::JobKill::with_tasks(subagent_runner.clone()),
                ))
            })
            .and_then(|_| {
                // The monitor tool, recorded - each declaration's own arguments go to the
                // store, so a daemon restart can make the same call again (`crate::restart`).
                registry.register(Box::new(crate::restart::RecordingMonitor {
                    inner: letibot_tools::builtins::monitor::Monitor,
                    at: cfg.store_at(),
                    session_id: cfg.session_id.clone(),
                    instance: session_registry.instance().to_string(),
                }))
            })
            .and_then(|_| registry.register(Box::new(letibot_tools::builtins::pkill::Pkill)))
            .and_then(|_| registry.register(Box::new(letibot_tools::builtins::ps::Ps)))
            .and_then(|_| {
                // The session id is how `screen tab` finds the tab the operator allowed it.
                registry.register(Box::new(
                    letibot_tools::builtins::screen::ScreenTool::new()
                        .with_session(cfg.session_id.clone()),
                ))
            })
            .map_err(|e| HarnessError::Setup(format!("registering the exec tools: {e}")))?;
        // Work across hosts: `fanout` and `scenario`, with the daemon's own process book behind
        // them, so a branch on ANOTHER machine is a supervised process a restart finds. A session
        // with no store gets the tool that works and writes nothing.
        let process_book: std::sync::Arc<dyn letibot_tools::fleet::ProcessBook> = match cfg
            .store_at()
        {
            Some(at) => {
                std::sync::Arc::new(crate::supervise::StoreBook::new(at, cfg.session_id.clone()))
            }
            None => std::sync::Arc::new(letibot_tools::fleet::NoBook),
        };
        // Resource leases: the block of a shared host's ports this session may use, and the prefix
        // its containers are named under, behind the same store. With no store the tool refuses a
        // `ready: {"port": "lease"}` with a sentence rather than starting against port 0.
        let leases = cfg
            .store_at()
            .map(|at| std::sync::Arc::new(crate::leases::blocks(&at, &cfg.session_id)));
        registry
            .register(Box::new({
                let mut tool =
                    letibot_tools::builtins::fanout::Fanout::new().with_book(process_book.clone());
                if let Some(leases) = &leases {
                    tool = tool.with_leases(std::sync::Arc::clone(leases));
                }
                tool
            }))
            .and_then(|_| {
                let mut tool =
                    letibot_tools::builtins::scenario::Scenario::new().with_book(process_book);
                if let Some(leases) = &leases {
                    tool = tool.with_leases(std::sync::Arc::clone(leases));
                }
                registry.register(Box::new(tool))
            })
            .map_err(|e| HarnessError::Setup(format!("registering the fleet tools: {e}")))?;
        let mut registry = letibot_tools::external_tools(registry, &external).map_err(|e| {
            HarnessError::Setup(format!("registering the outside-world tools: {e}"))
        })?;
        intent_tools::register_into(&mut registry, &intent_wiring)
            .map_err(|e| HarnessError::Setup(format!("registering the intent tools: {e}")))?;
        if let Some(t) = extra_tool {
            registry
                .register(t)
                .map_err(|e| HarnessError::Setup(format!("registering an extra tool: {e}")))?;
        }
        // The `harness` view is read-only and is seated for every session, a subagent included, because it is the one most likely to guess.
        let disclosure_slot: crate::facts::DisclosureSlot = Default::default();
        // The live door: what the turns go to now, seeded once the harness exists and
        // rewritten by every door that moves the model.
        let model_door: crate::facts::ModelDoorSlot = Default::default();
        if registry.get("harness").is_none() {
            // The doors, read at the call from the session's own providers file, and what a
            // child of this session runs on when nobody names one - the tree's `[subagents] model`,
            // which is the `subagent_model` an operator means when they say "use X subagents".
            let doors_file = cfg.providers_file.clone();
            let doors: std::sync::Arc<dyn Fn() -> String + Send + Sync> =
                std::sync::Arc::new(move || {
                    letibot_provider::doors::seated_line(doors_file.as_deref())
                });
            let child_default = cfg.leticode.spawn_model("subagent").map(str::to_string);
            let facts = std::sync::Arc::new(
                crate::facts::DaemonFacts::new(
                    hub.clone(),
                    disclosure_slot.clone(),
                    model_door.clone(),
                )
                .with_doors(doors, child_default),
            );
            registry
                .register(Box::new(
                    letibot_tools::builtins::harness_view::HarnessView::new(facts),
                ))
                .map_err(|e| HarnessError::Setup(format!("registering the harness view: {e}")))?;
        }
        // The session can read its own conversation, including the parts compaction replaced: after
        // a compaction the rows are not in the context at all and the store is the only copy. A tool
        // that is absent reads as a capability this build lacks, so it refuses by name instead.
        if registry.get("transcript").is_none() {
            let src: Arc<dyn letibot_tools::builtins::transcript::TranscriptSource> =
                match cfg.store_at() {
                    Some(at) => {
                        match crate::transcript_source::StoreTranscripts::open(
                            &at,
                            cfg.session_id.clone(),
                        ) {
                            Ok(s) => Arc::new(s),
                            // A store the daemon writes to but this reader cannot
                            // open is worth saying out loud once; the tool then
                            // refuses by name rather than reporting no history.
                            Err(e) => {
                                hub.warn("transcript_store", e);
                                Arc::new(letibot_tools::builtins::transcript::NoTranscript)
                            }
                        }
                    }
                    None => Arc::new(letibot_tools::builtins::transcript::NoTranscript),
                };
            let digest: Arc<dyn letibot_tools::builtins::digest::DigestRunner> = Arc::new(
                letibot_tools::builtins::digest::SubagentDigest::new(digest_runner).with_roles({
                    // The part reader's role comes from the list the spawn enforces.
                    let cfg = cfg.clone();
                    Arc::new(move || crate::profiles::startable(&cfg))
                }),
            );
            // The gate's own record, by the same argument and from the same file: a model must not
            // derive the storage, its format, or where it lives.
            let decisions: Arc<dyn letibot_tools::builtins::decisions::DecisionSource> =
                match cfg.store_at() {
                    Some(at) => match crate::decision_source::StoreDecisions::open(
                        &at,
                        cfg.session_id.clone(),
                    ) {
                        Ok(s) => Arc::new(s),
                        Err(e) => {
                            hub.warn("decision_corpus", e);
                            Arc::new(letibot_tools::builtins::decisions::NoDecisions)
                        }
                    },
                    None => Arc::new(letibot_tools::builtins::decisions::NoDecisions),
                };
            registry
                .register(Box::new(
                    letibot_tools::builtins::transcript::TranscriptTool::new(src.clone()),
                ))
                .and_then(|_| {
                    // The digest ranks the matched rows against the question through the box's
                    // second tier, the same one notes and skills are scored through.
                    registry.register(Box::new(
                        letibot_tools::builtins::digest::DigestTool::new(src, digest)
                            .with_tier(cfg.tier()),
                    ))
                })
                .and_then(|_| {
                    registry.register(Box::new(
                        letibot_tools::builtins::decisions::DecisionsTool::new(decisions),
                    ))
                })
                .map_err(|e| {
                    HarnessError::Setup(format!("registering the transcript tools: {e}"))
                })?;
        }

        // The role comes from the SESSION when it has one: `cfg.seat` already IS the session's role,
        // taken from the store at the top of this function where it still had time to reach the
        // backend. One read, one seat, where two separate resolutions could disagree.
        let role = role_for(&cfg);
        let registry = registry
            .resolve_role(&role)
            .map_err(|e| {
                HarnessError::Setup(format!("seating the `{}` role: {e}", cfg.seat.as_str()))
            })?
            // The downgrade, applied to what is SEATED: a denied class's tools leave
            // the prompt, so the model is not told it has what the gate would refuse.
            .without_access(&cfg.downgrade.deny);
        // And a skill that declares `allowed-tools` may only NARROW this seat: read over the skills this session was
        // STARTED with, since a session's tool list is its prompt and message zero is frozen.
        let ceiling = parts.skills.tool_ceiling(&cfg.skills);
        let mut registry = match &ceiling {
            Some(allowed) => {
                let before: std::collections::BTreeSet<String> =
                    registry.schemas().iter().map(|s| s.name.clone()).collect();
                let narrowed = registry.only_tools(allowed);
                let gone: Vec<&String> = before.difference(allowed).collect();
                if !gone.is_empty() {
                    let names: Vec<String> = gone.iter().map(|n| format!("`{n}`")).collect();
                    notes.push(format!(
                        "a skill this session was started with declares `allowed-tools`, so {} \
                         {} not seated here — a skill may narrow a session and never widen it",
                        names.join(", "),
                        if names.len() == 1 { "is" } else { "are" },
                    ));
                }
                narrowed
            }
            None => registry,
        };
        // And the tools this session's PLUGIN LAYERS declare: after the role, since a layer's tool is a seat the
        // project added and `resolve_role` would refuse a role naming it. Only a layer IN FORCE counts, not a built-in's
        // own table, and a tool that cannot be seated says why once in a `plugin_layer` warning.
        let mut not_seated: Vec<String> = Vec::new();
        let declared = crate::plugins::declared_tools(&cfg.session_id, &cfg.workspace);
        let mut plugin_tools = 0usize;
        for decl in declared {
            let name = decl.tool.name.clone();
            if registry.get(&name).is_some() {
                not_seated.push(format!(
                    "`{name}` (layer `{}`) is already the name of a tool this seat has",
                    decl.layer
                ));
                continue;
            }
            let access = crate::plugins::tool::PluginTool::access(&decl.capabilities);
            if cfg.downgrade.deny.contains(&access) {
                not_seated.push(format!(
                    "`{name}` (layer `{}`) is a {access:?} tool and this session's downgrade \
                     denies that class",
                    decl.layer
                ));
                continue;
            }
            if plugin_tools >= crate::plugins::tool::MAX_TOOLS {
                not_seated.push(format!(
                    "`{name}` (layer `{}`) is past the {} tools a session seats from its layers",
                    decl.layer,
                    crate::plugins::tool::MAX_TOOLS
                ));
                continue;
            }
            // Somebody else's prose, so `register_foreign`: the lint's findings are recorded on the registry rather
            // than refusing the tool, since a layer's description is a file a person wrote and `plugin test` is where
            // the wording is reported back to the model that can fix it.
            registry
                .register_foreign(Box::new(crate::plugins::tool::PluginTool::new(
                    decl,
                    cfg.session_id.clone(),
                    cfg.workspace.clone(),
                    plugin_slot.clone(),
                    hub.clone(),
                )))
                .map_err(|e| {
                    HarnessError::Setup(format!("seating the plugin tool `{name}`: {e}"))
                })?;
            plugin_tools += 1;
        }
        if !not_seated.is_empty() {
            hub.warn(
                "plugin_layer",
                format!(
                    "a layer declares a tool this session did not seat: {}. The layer is still \
                     loaded; `plugin {{\"action\":\"stack\"}}` lists what is in force.",
                    not_seated.join("; ")
                ),
            );
        }
        let schemas = registry.schemas();
        let head_tools = head_tools_json(&parts.wiring, &registry, room_shape(&cfg));
        let seated: Vec<String> = schemas.iter().map(|s| s.name.clone()).collect();
        // What the prompt is composed from: the tools actually seated, after the role and the
        // downgrade, and the scratch directory the backend actually reaches. Read here, where both
        // are facts, and not off the role's intention before open.
        let seat_facts = crate::config::SeatFacts {
            tools: seated.iter().cloned().collect(),
            scratch: cfg
                .session_scratch
                .as_ref()
                .map(|p| p.display().to_string())
                .or_else(|| backend.scratch_dir()),
            subagent: cfg.parent_session_id.is_some(),
            // A linked worktree's `.git` is a file naming the main repository's gitdir.
            worktree: cfg.workspace.join(".git").is_file(),
            // What a command here can reach, measured rather than assumed: `None` for a backend
            // with no view, so an unconfined session's prompt is the bytes it always was.
            view: view_brief(backend_boundary.as_ref())
                .or_else(|| backend_whole_host.then(whole_host_brief)),
        };

        use letibot_tools::schema::Access;
        let has_write_tools = schemas.iter().any(|s| s.access == Access::Write);
        let has_exec_tools = schemas.iter().any(|s| s.access == Access::Exec);
        let has_network_tools = schemas.iter().any(|s| s.access == Access::Network);
        // The gate is reachable from any class that is not unattended, not from `write` alone: a
        // seat with `web_fetch` and no writes still has a code path to a question, and asking only
        // about writes would call that session unattended when it is not.
        let gated = has_write_tools || has_exec_tools || has_network_tools;
        // A person's root carries the gate even when nothing it seats reaches it: the mode lives
        // there, its children follow that mode, and an engine's own tools are judged at it.
        let carries_gate = gated
            || (cfg.parent_session_id.is_none()
                && !matches!(
                    cfg.seat,
                    Seat::Runner | Seat::Gatekeeper | Seat::NotesKeeper
                ));

        // The refusal that has to come before the banner: a seat that can reach the gate with
        // nobody behind it would start, print, and refuse every call with `not_run` one turn later.
        // The check is on the adjudicator's own answer, so both spellings of nobody are one check.
        if gated
            && let Some(adj) = &adjudicator
            && adj.describe().starts_with("none")
        {
            let gated_tools: Vec<&str> = schemas
                .iter()
                .filter(|s| !s.access.is_unattended())
                .map(|s| s.name.as_str())
                .collect();
            return Err(HarnessError::Setup(format!(
                "the `{}` role seats {} tool(s) that must be adjudicated — {} — and the \
                 adjudicator attached is `{}`.\n\nThis refuses to open rather than \
                 opening and refusing every call. Failing closed is right and it is not \
                 a substitute for saying so before anything runs: a session in that \
                 state prints a banner, takes a prompt, and returns `not_run` — nobody \
                 decided — one turn later, having meanwhile told the model in its stable \
                 prefix that it has tools it cannot use.\n\nAttach an adjudicator, or \
                 seat `--role orchestrator`, which does not carry these tools at all.",
                cfg.seat.as_str(),
                gated_tools.len(),
                gated_tools.join(", "),
                adj.describe()
            )));
        }

        // The point's prerequisites, checked before anything opens: `Mode::check` refuses by name
        // and hands back no weaker point, because an operator who asked for one point and silently
        // got another finds out one wasted turn later. What is available is READ, never assumed.
        let supplies: Option<(Vec<letibot_tools::mode::Prereq>, letibot_tools::mode::Seats)> = {
            use letibot_tools::mode::Prereq;
            let mut have: Vec<Prereq> = Vec::new();
            if backend_writable {
                have.push(Prereq::WritableBackend);
            }
            // A reachable adjudicator, by its own account. `HeadAdjudicator::describe`
            // says "none attached right now" when no head can answer, and that string
            // is the honest reading of *reachable* rather than *attached*.
            let reachable = adjudicator
                .as_ref()
                .map(|a| {
                    let d = a.describe();
                    !d.starts_with("none") && !d.contains("none attached")
                })
                // No adjudicator was handed in, so the harness builds one from
                // `cfg.adjudicator`, and both values it can build reach a person.
                .unwrap_or(true);
            if reachable {
                have.push(Prereq::ReachableAdjudicator);
            }
            if has_exec_tools && backend_confined {
                have.push(Prereq::Confinement);
            }
            // The guard model when an endpoint is known, or the shadow once `answer_reads` is set -
            // including a CHILD's, whose shadow is the one its tree's root opened. Reachability is
            // not probed here, since a probe at open would wait on another box.
            if cfg.oracle.is_some() || tree_shadow.is_some() {
                have.push(Prereq::Oracle);
            }
            // What the role actually seated, read off the resolved schemas rather than off its
            // name: a read-only seat needs no writable backend however strict the point is, and
            // requiring one unconditionally stopped every read-only session from opening.
            let seats = letibot_tools::mode::Seats {
                write: has_write_tools,
                exec: has_exec_tools,
                network: has_network_tools,
            };
            // `--mode allow-all` is the same act as `/mode allow-all` answered yes, and what that
            // act selects is `ALLOW_ALL_HERE` - the point whose boundary is the operator's word.
            // The test is `in_a_guest`, not whether this box can build a sandbox, or a consented
            // `allow-all` is spelled as the VM's point and children are clamped out of it. Only
            // the flag takes this door - a stored row has its own consent record.
            if cfg.parent_session_id.is_none()
                && mode_source == FLAG_SOURCE
                && cfg.mode.name == letibot_tools::mode::Mode::ALLOW_ALL.name
                && !cfg.in_a_guest()
            {
                cfg.mode = letibot_tools::mode::Mode::ALLOW_ALL_HERE;
                // What the note claims about confinement is the SUBSTRATE's fact, in the one
                // sentence every door that lands a confirmed `allow-all` uses. The unbounded arm
                // keeps its colour, because a person choosing this should know what is exposed.
                let bounded = backend_confined;
                mode_source = format!(
                    "{FLAG_SOURCE}, on this box {}",
                    if bounded {
                        "at your word"
                    } else {
                        "with nothing confining it"
                    }
                );
                notes.push(format!(
                    "`allow-all` from the command line, at your word: nothing is asked, the \
                     always-ask list included; {}.{} `/mode <other>` takes it back.",
                    super::consent_stands(bounded),
                    if bounded {
                        String::new()
                    } else {
                        " No fence on the file tools either - your own home and network exactly as \
                         your own shell."
                            .to_string()
                    }
                ));
            }
            // A child's point is its parent's, clamped by this seat: `seats` and `have` do not
            // exist any earlier, which is why the clamp is not beside the mode-store lookup. It is
            // a clamp and not a refusal because a child's point is not a choice anybody makes.
            if cfg.parent_session_id.is_some() {
                let inherited = cfg.mode.inherited_by(&have, seats, cfg.seat.as_str());
                if let Some(why) = inherited.why() {
                    cfg.mode = inherited.mode();
                    // The row says where the point came from AND that it was clamped - a
                    // child silently at a different point than its parent is the state
                    // that made this a bug hunt in the first place.
                    mode_source = match &cfg.point_of {
                        Some(owner) => format!(
                            "inherited from `{owner}`, clamped to what this seat can carry: {why}"
                        ),
                        None => child_mode_source(Some(why)),
                    };
                    // And the same sentence on the open notes, which is where a reader
                    // looks when the settings row is not in front of them.
                    notes.push(why.to_string());
                }
            }
            // A stored row this session cannot carry is not the operator's word for this open:
            // it falls to the nearest point it can carry, and says so. A flag still refuses.
            if cfg.parent_session_id.is_none()
                && mode_source != FLAG_SOURCE
                && cfg.mode.check(&have, seats).is_err()
            {
                let fallback = cfg.mode.inherited_by(&have, seats, cfg.seat.as_str());
                let said = format!(
                    "the stored `{}` ({mode_source}) cannot be carried here, so this session \
                     opens at `{}`: {}",
                    cfg.mode.name,
                    fallback.mode().name,
                    cfg.mode.check(&have, seats).unwrap_err()
                );
                cfg.mode = fallback.mode();
                mode_source = format!("{mode_source}, fallen back");
                notes.push(said);
            }
            // And the same for the DEFAULT, which is nobody's word: a project nobody configured
            // opens at `automode`, and a box with no oracle would otherwise never open a session at
            // all. It falls to the nearest point it can carry and says so in one line; a stored row
            // or a `/mode` is a person's word and still refuses.
            if cfg.parent_session_id.is_none()
                && mode_source == FLAG_SOURCE
                && cfg.mode.name == letibot_tools::mode::UNSEEN_PROJECT.name
                && cfg.mode.check(&have, seats).is_err()
            {
                let fallback = cfg.mode.inherited_by(&have, seats, cfg.seat.as_str());
                let missing: Vec<&str> = cfg
                    .mode
                    .requires_given(seats)
                    .into_iter()
                    .filter(|p| !have.contains(p))
                    .map(|p| p.as_str())
                    .collect();
                notes.push(format!(
                    "mode is `{}`: this box cannot carry `{}`, the default for a project nobody \
                     configured (missing {}), so the session opens at the nearest point it can. \
                     `/mode automode` says what to attach.",
                    fallback.mode().name,
                    cfg.mode.name,
                    missing.join(", ")
                ));
                cfg.mode = fallback.mode();
                mode_source = format!("{mode_source}, fallen back");
            }
            if let Err(why) = cfg.mode.check(&have, seats) {
                return Err(HarnessError::Setup(why));
            }
            // Kept for `/mode` mid-session: what this session CAN supply is fixed at open, and a
            // point the operator moves to later is checked against the same list.
            Some((have, seats))
        };
        // The point a spawn reads, written once the point is final: the flag's substitution and
        // the seat's clamp are the last two things that move it, and a child clamps what it is
        // handed. Filled with the ASKED point, the cell narrowed every `--mode allow-all` child.
        *point_cell.lock().unwrap_or_else(|e| e.into_inner()) = cfg.mode;

        // `--mode allow-all` is this session's until somebody narrows it, and the daemon that
        // reopens it is given another `--mode`, so the point is kept as the session's own. Never
        // over a row that is there, readable or not, and not for a review seat, which nobody
        // started: its flag is the daemon's.
        if cfg.parent_session_id.is_none()
            && !is_review_seat(&cfg)
            && cfg.mode.name == letibot_tools::mode::Mode::ALLOW_ALL_HERE.name
            && mode_source.starts_with(FLAG_SOURCE)
        {
            let modes = parts.mode_store.read().unwrap_or_else(|e| e.into_inner());
            if matches!(modes.session_row(&cfg.session_id), (None, None))
                && let Err(e) = modes.set_session(&cfg.session_id, cfg.mode, None)
            {
                notes.push(format!(
                    "this session's `allow-all` could not be recorded, so a restart will not \
                     bring it back: {e}"
                ));
            }
        }

        // And a CHILD's opening point is written on its own row, with whose it is: a child's mode
        // is its parent's live mode at spawn, consent included, and the store must be able to say
        // what a child ran at. It is a record, not a choice, so a later open reads it as a copy
        // of the ceiling and a parent that narrows still narrows the child.
        // Under no ceiling the row is the session's only record, so one that is there is left alone.
        let recorded_alone = parent_point.is_none()
            && !matches!(
                parts
                    .mode_store
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .session_row(&cfg.session_id),
                (None, None)
            );
        if cfg.parent_session_id.is_some() && !recorded_alone {
            let from = match (parent_point, point_is_own) {
                // Its own row, narrower than the ceiling: the child's own word.
                (Some(_), true) => crate::modes::POINT_OWN,
                // Neither its own nor the ceiling's own point: the seat could not carry it.
                (Some(ceiling), false) if cfg.mode.name != ceiling.name => {
                    crate::modes::POINT_INHERITED_CLAMPED
                }
                _ => crate::modes::POINT_INHERITED,
            };
            // The consent's own instant, passed down rather than stamped now: a row dated to this
            // open would quote a moment nobody answered at. A parent whose point came from a flag
            // has no row to quote, and `stored_row` dates it to this record. A point that is the
            // child's OWN is dated from the child's own row: quoting the parent's instant there
            // would rewrite a word the person gave about this session.
            let when = if cfg.mode.name == letibot_tools::mode::Mode::ALLOW_ALL_HERE.name {
                let whose = if from == crate::modes::POINT_OWN {
                    Some(cfg.session_id.clone())
                } else {
                    cfg.point_of
                        .clone()
                        .or_else(|| cfg.parent_session_id.clone())
                };
                whose.and_then(|whose| {
                    parts
                        .mode_store
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .session(&whose)
                        .and_then(|(_, when)| when)
                })
            } else {
                None
            };
            if let Err(e) = parts
                .mode_store
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .record_inherited(&cfg.session_id, cfg.mode, when.as_deref(), from)
            {
                // Not fatal: the session runs, and the record is what a restart reads.
                notes.push(format!(
                    "this session's point could not be recorded (`{}`, {from}), so a restart will \
                     recompute it rather than read it: {e}",
                    cfg.mode.name
                ));
            }
        }

        let trail = Arc::new(TrailMirror::default());
        // What this session will hold, and the ceiling it states for itself - see
        // `crate::footprint` for the arithmetic. Built here, before the struct literal, because
        // the ceiling is the CONFIG's window and the literal is a list of values.
        let footprint_gauges =
            crate::footprint::Gauges::new(crate::footprint::ceiling_for(cfg.context_window));
        let injected: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let monitor_cursor = Arc::new(AtomicUsize::new(0));
        // What this session's questions and their answers are recorded in, created before the
        // gate: the questioner that fills it is built with the gate and the harness that reads it
        // after, and it is the same `Arc` the `HeadQuestioner` is handed.
        let asked: crate::answers::AskLog = Default::default();

        // Where a gate admission nobody was asked about waits to be said. Created before the gate
        // for the reason `asked` is: the gate runs inside the runtime, where the harness is not in
        // hand, so the sentence is handed over rather than spoken.
        let gate_admissions: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();

        // The gate, built here so the three seams cannot be skipped. See
        // `open_with`'s docs for why this is not a parameter.
        let (gate, trail_installed, denials_surfaced): (Box<dyn Gate>, bool, bool) = match (
            adjudicator,
            carries_gate,
        ) {
            // Nothing can reach it, so there is no gate to hold.
            // A caller who attached an adjudicator to a read-only seat meant it, so that falls
            // through below and gets a real gate that nothing ever calls.
            (None, false) if cfg.adjudicator != AdjudicatorChoice::Head => {
                (Box::new(NoBoundary), false, false)
            }
            // A read-only seat still ASKS: `ask_user_question`, the limit hook and a switch's
            // "when" go through the same question slot, so the answer path is installed here as one
            // act with the sink - with no gate over it, since nothing is ever adjudicated.
            (None, false) => {
                let answers = Arc::new(crate::answers::Answers::new());
                hub.set_answer_sink(answers.clone());
                *head_answers_slot.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(answers.clone());
                *question_head.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(
                    crate::answers::HeadQuestioner::new(hub.clone(), answers.clone())
                        .with_ask_log(asked.clone())
                        .with_workspace(cfg.workspace.clone()),
                ));
                (Box::new(NoBoundary), false, false)
            }
            (adj, _) => {
                let adj: Box<dyn Adjudicator> = match (adj, cfg.adjudicator) {
                    // A handed adjudicator - every real child, which carries its own
                    // `SubagentAdjudicator`. The question path is still this session's to fill: a
                    // child's `ask_user_question` and a switch's "when" card go through
                    // `question_head`, and empty they would go `Headless`. The tree's answers are
                    // reused: `head_answers_slot` is seeded with the tree's root
                    // (`parts.tree_head`), which answers a child's card, so only the question slot
                    // is filled here.
                    (Some(a), _) => {
                        if let Some(answers) = head_answers_slot
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone()
                        {
                            *question_head.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(Arc::new(
                                    crate::answers::HeadQuestioner::new(hub.clone(), answers)
                                        .with_ask_log(asked.clone())
                                        .with_workspace(cfg.workspace.clone()),
                                ));
                        }
                        a
                    }
                    // The answer path, installed as one act: the sink has to be on the hub before
                    // the adjudicator can be asked anything, since it posts to that hub and then
                    // waits. Separating the two lines is a session that asks nobody can answer.
                    (None, AdjudicatorChoice::Head) => {
                        let answers = Arc::new(crate::answers::Answers::new());
                        hub.set_answer_sink(answers.clone());
                        // And the tree can reach it: a subagent's card is posted on a ROOT's hub
                        // and settled through that sink, so this is what makes a child's ask
                        // answerable. Recorded with the sink, because the two are one act.
                        *head_answers_slot.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(answers.clone());
                        // And `ask_user_question` reaches the same head, in the same act: one more
                        // slot filled elsewhere would be a second path to a person.
                        *question_head.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(
                            crate::answers::HeadQuestioner::new(hub.clone(), answers.clone())
                                .with_ask_log(asked.clone())
                                .with_workspace(cfg.workspace.clone()),
                        ));
                        Box::new(
                            crate::answers::HeadAdjudicator::new(hub.clone(), answers)
                                .with_gate(crate::shadow::permission::asker_gate(
                                    &cfg.permission,
                                    &cfg.workspace,
                                ))
                                .with_unattended(cfg.leticode.automode.unattended()),
                        )
                    }
                    (None, AdjudicatorChoice::Console) => {
                        Box::new(letibot_tools::ConsoleAdjudicator::stdio(cfg.owner.clone()))
                    }
                    (None, AdjudicatorChoice::Model) => {
                        // The model decides; when it cannot, the person does: an oracle timeout
                        // is a hand-off, not a refusal. The answer sink is installed as one act
                        // with the adjudicator that uses it, the pair rule the Head arm spells out.
                        let model =
                            model_adjudicator(&cfg, "`--adjudicator model`", Some(hub.clone()))?;
                        let answers = Arc::new(crate::answers::Answers::new());
                        hub.set_answer_sink(answers.clone());
                        // The tree's route to a person, recorded with the sink - a subagent's
                        // card reaches the same answer path the root's own escalation does.
                        *head_answers_slot.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(answers.clone());
                        // And a question's route, in the same act: under `--adjudicator model` the
                        // head is still where a question goes. A question is not an adjudication,
                        // so it is never handed to the oracle first.
                        *question_head.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(
                            crate::answers::HeadQuestioner::new(hub.clone(), answers.clone())
                                .with_ask_log(asked.clone())
                                .with_workspace(cfg.workspace.clone()),
                        ));
                        Box::new(crate::answers::EscalateOnTimeout::new(
                            std::sync::Arc::from(model),
                            std::sync::Arc::new(
                                crate::answers::HeadAdjudicator::new(hub.clone(), answers)
                                    .with_gate(crate::shadow::permission::asker_gate(
                                        &cfg.permission,
                                        &cfg.workspace,
                                    ))
                                    .with_unattended(cfg.leticode.automode.unattended()),
                            ),
                        ))
                    }
                };
                // The guard model, attached whenever there is one: built from `--oracle` and NOT
                // from the mode, which is what makes `/supervise` a toggle. `None` is not a
                // failure; a session without one runs as before and `/supervise` refuses by name.
                // `[gatekeeper] via` decides which of the two guards answers, and with both
                // configured the endpoint goes first and the shadow answers when it does not.
                let endpoint_guard =
                    || -> Result<Option<std::sync::Arc<dyn Adjudicator>>, HarnessError> {
                        Ok(match &cfg.oracle {
                            Some(_) => Some(
                                model_adjudicator(&cfg, "`--oracle`", Some(hub.clone()))?.into(),
                            ),
                            None => None,
                        })
                    };
                let shadow_guard = || -> Option<std::sync::Arc<dyn Adjudicator>> {
                    tree_shadow
                        .as_ref()
                        .map(|t| t.adjudicator(&cfg, granted_roots.clone()))
                };
                let advisor: Option<std::sync::Arc<dyn Adjudicator>> = match cfg.guard_via() {
                    crate::guard_via::Via::Endpoint => endpoint_guard()?.or_else(shadow_guard),
                    // The shadow first: a box with no local guard, and a provider doing the
                    // judging. An endpoint the operator also configured still answers when no
                    // stage is promoted, so turning the stages off never silences the guard.
                    crate::guard_via::Via::Shadow => shadow_guard().or(endpoint_guard()?),
                    crate::guard_via::Via::Both => match (endpoint_guard()?, shadow_guard()) {
                        (Some(e), Some(s)) => Some(std::sync::Arc::new(
                            crate::guard_via::EndpointThenShadow::new(e, s),
                        )),
                        (e, s) => e.or(s),
                    },
                };
                let trail_for_gate = trail.clone();
                let g = AdjudicatedGate::new(adj)
                    .with_identity(cfg.session_id.clone(), cfg.owner.clone())
                    // Where this project sits: without this the gate is at `UNSEEN_PROJECT`,
                    // which is the fail-closed default and not what the operator recorded.
                    .with_mode(cfg.mode)
                    // exec follows the mode (so `allow-all` admits `bash`) rather than the rule
                    // that exec always asks; off for the confined seats, which keep the rule.
                    .with_exec_follows_mode(cfg.unconfined)
                    // A review-queue seat's exec follows the operator's point, inside its clone.
                    .with_reviewer_limits(is_review_seat(&cfg))
                    // opencode's `permission` config, so the allow/deny/ask rules govern before
                    // the mode; a subagent inherits them.
                    .with_permission(downgraded_ruleset(
                        &cfg.permission,
                        &cfg.downgrade,
                        &schemas,
                    ))
                    // *Always allow* is written to the operator's file, so it is a
                    // preapproval every later daemon starts with.
                    .with_permission_sink(std::sync::Arc::new(|rule| {
                        let path = letibot_tools::permission::file_path()
                            .ok_or_else(|| "no $HOME, so no permission file".to_string())?;
                        letibot_tools::permission::append_to_file(&path, rule)
                    }))
                    // Layer A needs to know where it is standing: undeclared means
                    // `ShellTrust::Unknown`, under which a bare command name is unresolved and the
                    // call is `not_run`, which is the fail-closed direction.
                    .with_surroundings(surroundings)
                    // And the same tree under the placement's other name, if it has one: a host
                    // with `stable_paths` has the checkout in two places at once, and a write to
                    // either spelling is the session doing its own work.
                    .with_owned_roots(backend.workspace_aliases())
                    // And the temp directory THIS substrate made for this session. The fence lets
                    // the file tools write there and `Config::model_scratch` is what the model is
                    // told to use, so a `write` into it asked about the session's own workspace
                    //. From the backend and not from `cfg.session_scratch`, because a placed
                    // session's scratch field is this box's path while its tools run elsewhere -
                    // see [`letibot_tools::backend::ExecBackend::session_tmp`].
                    .with_session_tmpdir(backend.session_tmp())
                    // And the spill directory the SAME substrate made - `<owner root>/tmp/spill`,
                    // which the view holds read-write and the fence allows, so the session's tool
                    // overflow and any file it puts beside it are its own work. From the
                    // backend for the same reason: a placement that runs the tools elsewhere
                    // answers `None` rather than naming a directory of this box's.
                    .with_session_spilldir(backend.scratch_dir())
                    // Which tools this seat actually holds: the own-job-poll refusal names the verbs
                    // that read or wait on a job, and a seat narrowed below them (a skill's
                    // `allowed-tools`, a downgrade) is owed the sentence it can act on.
                    .with_seat(letibot_tools::runtime::Seat::of_names(
                        schemas.iter().map(|s| s.name.as_str()),
                    ))
                    // The machine, when it is not this one: a fact of the card, and never part of
                    // the workspace string a relative argument is joined to.
                    .with_host_label(backend.host_label())
                    // Without this the trail is `NotCollected`, which is not the same fact as an
                    // empty trail.
                    .with_trail_source(move |_call: &GateCall<'_>| trail_for_gate.trail())
                    // The sentence this session opened with, unclipped. `rm -rf` of a path
                    // the brief named by name was refused with *nothing in the trail asks for
                    // this* — the trail a model is shown is the last few utterances, and the brief
                    // left it (and arrived as a peer's line besides, which the oracle's rule cannot
                    // cite). So the gate is given the brief and matches the PATH, exactly, at its
                    // 4c; see `letibot_tools::briefed`. Nothing else about a call is read out of
                    // this sentence, and a gate nobody wires admits nothing on this ground.
                    .with_brief_source({
                        let t = trail.clone();
                        move || t.brief()
                    })
                    // Where the tools actually run: a card tells the truth about the boundary, and
                    // a host with none asks about the project's own code. Read off the backend
                    // above, never probed here - the gate takes the fact it is handed.
                    .with_boundary(backend_boundary, backend_boundary_refusal)
                    // Where the session may work beyond its workspace: the operator's grants,
                    // as the boundary binds them.
                    .with_granted_roots(granted_roots.clone())
                    // What the agent says it is doing, so the guard can connect the operator's
                    // words to a call that does not repeat them. Outside the trail's numbering, so
                    // it can never be what an `ALLOW <n>` cites.
                    .with_agent_claim({
                        let t = trail.clone();
                        move || t.claim()
                    })
                    // Without this a denial reaches the model and stops there.
                    .with_denial_sink(Box::new(HubDenials::new(hub.clone())))
                    // And the other direction: a call the gate admitted without asking
                    // is told, not only recorded - see [`Harness::flush_gate_admissions`].
                    .with_admission_sink(Box::new(HubAdmissions::new(gate_admissions.clone())))
                    // The `adjudicate_` floor: the one seam that can raise a tier after layer A, and
                    // a slot for the same reason `on_tool_call`'s is one - the daemon fills it when it
                    // opens this session's layers, so a session nobody serves decides as it did.
                    .with_floor_hook(std::sync::Arc::new(crate::plugins::FloorHooks::new(
                        plugin_slot.clone(),
                        hub.clone(),
                    )))
                    // What this tree was already granted into its view, so a second ask for a
                    // path a grant covers is not a question at all.
                    .with_tree_root(tree_root.clone())
                    .with_view_grants(match &cfg.view_grants {
                        Some(g) => Arc::clone(g),
                        None => Arc::new(letibot_tools::view::ViewGrants::new()),
                    })
                    // And whose call an ask is, when it is not this session's own: a subagent's
                    // card is drawn at the tree's root, where nobody sees which child asked.
                    .with_asker(
                        cfg.parent_session_id
                            .is_some()
                            .then(|| cfg.session_id.clone()),
                    )
                    // The door out of a VM seat: `host` runs one command on this box, and work that
                    // needs the host is not for a VM - at allow-all the gate refuses it with the
                    // placement it needs rather than putting it to a person. Nothing on a host seat,
                    // where the shell is already here.
                    .with_host_seat_tool(
                        cfg.in_a_guest()
                            .then(|| letibot_tools::builtins::host::HOST_TOOL.to_string()),
                    )
                    // Whose run is whose, on this box: a destroy aimed at another session's
                    // check run is refused here rather than asked, whatever the asking model
                    // calls it. See `docs/check-run-ownership.md`.
                    .with_run_ledger(letibot_tools::runowner::ledger_file());
                let g = match advisor {
                    // A point whose decider is the MODEL starts supervised: `Decider::Model` is the
                    // whole content of the point, and a session that opened at automode with the
                    // guard attached and never consulted is the banner-says-one-thing state.
                    Some(a) => g.with_advisor(a).start_supervised(
                        cfg.supervise || cfg.mode.decider == letibot_tools::mode::Decider::Model,
                    ),
                    None => g,
                };
                // Session and queue grants, kept so a restart re-applies them.
                let g = match cfg.store_at() {
                    Some(at) => g.with_grant_ledger(
                        Arc::new(
                            crate::grants::StoreLedger::new(at)
                                .with_queue_ttl(crate::grants::queue_ttl(&cfg)),
                        ),
                        crate::grants::queue_for(&cfg),
                    ),
                    None => g,
                };
                // The corpus: without it the gate's rows die with the daemon, including the
                // labelled ones. It writes through the session store's own connection.
                let g = match corpus_sink.clone() {
                    Some(sink) => g.with_corpus_sink(sink),
                    None => g,
                };
                // The shape cache, warm: it lived on the gate and died with the process, and the operator restarts a
                // session exactly when one has gone wrong. Seeded from the store and re-checked at every lookup; a store
                // that cannot answer is a note rather than a refusal to start.
                let mut g = g;
                if let Some(st) = &store {
                    let ws = cfg.workspace.display().to_string();
                    match st.approved_shapes(&ws) {
                        Ok(rows) => {
                            let n = g.seed_shapes(rows);
                            if n > 0 {
                                notes.push(format!(
                                    "{n} command shape{} you approved for the session in this project are remembered — they will not be asked again at a point that keeps session grants",
                                    if n == 1 { "" } else { "s" }
                                ));
                            }
                        }
                        Err(e) => notes.push(format!(
                            "the shape cache could not be warmed ({e}), so shapes you approved before will be asked again"
                        )),
                    }
                }
                (Box::new(g), true, true)
            }
        };

        // The encoder, attached once for the life of the session, since constructing `IntentSink` is what tells the
        // ledger an encoder exists. And the background-job watcher, which rings the bell so a settlement arrives as an
        // unprompted turn, built whether or not this session can start a process: `task` needs no host.
        let bell = Some(Arc::clone(session_registry.bell()));
        let processes = backend.processes_arc();
        // The heir's slot, filled the moment the host exists: a child that ends hands its survivors
        // here, and a slot filled later is a child whose estate had nowhere to go.
        *heir_slot.lock().unwrap_or_else(|e| e.into_inner()) = processes.clone();
        let job_watch = match &processes {
            Some(h) => JobWatchers::new(h, &hub, bell),
            None => JobWatchers::watching_tasks(&hub, bell),
        };
        // And the session's subagents settle through it too: `task` returns the same `Backgrounded` outcome `bash`
        // does, and a watcher without the runner asked the host about a name it had never heard, spun on it until the
        // session closed and leaked a thread per call.
        let job_watch = Some(job_watch.with_tasks(&subagent_runner));
        // And a child joins its PARENT's set: the watching bookkeeping, the level above, and the ROOT where a
        // permission card is posted. The RING is not among them, since it names the session that OWNS a settlement, and
        // the queue is not joined either: a child drains its own, and one that arrives after its turn is handed up.
        let job_watch = match (&parts.tree_watch, job_watch) {
            (Some(tree), Some(w)) => Some(w.shares_tree(tree)),
            (_, other) => other,
        };
        // And this session's own set is what ITS children will join, filled after the join above so the value a
        // child reads is already the joined one: that is how the ROOT stays the tree's root at every depth.
        if let Some(w) = &job_watch {
            *tree_watch_slot.lock().expect("tree watch") = Some(Arc::clone(w));
            // And the tree table hears it, so the daemon's worker can settle this session's
            // children while this session runs on another thread: a parked child's later turn is
            // the worker's, and its slot and queue are this session's own.
            parts.trees.register(
                &cfg.session_id,
                crate::harness::trees::Tree {
                    watch: Arc::clone(w),
                    slots: tree_slots.clone(),
                    point: point_cell.clone(),
                },
            );
            // The tree this session belongs to. A secret the person keeps is scoped by it, so a
            // subagent shares its parent's window and a session of another tree shares nothing;
            // the parent's own hub already knows the answer, which is what makes the walk one
            // hop at every depth.
            let root = match &cfg.parent_session_id {
                Some(parent) => session_registry
                    .get(parent)
                    .map(|h| h.tree_root())
                    .unwrap_or_else(|| parent.clone()),
                None => cfg.session_id.clone(),
            };
            hub.set_tree_root(root.clone());
            // And what this tree has already been given: a session that opens after the card was
            // answered must not be able to print the value either.
            if let Some(procs) = &processes {
                parts.trees.secrets.adopt(&cfg.session_id, &root, procs);
            }
            // Where a settlement gets written down: the watcher threads cannot be handed this harness's `Store`, so
            // they get the store it came from and open a handle onto the process's one connection. This session's own id
            // and not the tree's, since a job a child backgrounded is the child's row.
            if let Some(at) = cfg.store_at() {
                w.record_jobs_into(
                    at,
                    cfg.session_id.clone(),
                    session_registry.instance(),
                    // Where this session's jobs run, which is what the record's `host` column says, and what decides
                    // how a job's identity is spelled: a pid on this box, a command marker on another machine.
                    match &cfg.placement {
                        letibot_tools::builtins::task::Placement::Remote(name) => {
                            Some(name.clone())
                        }
                        _ => None,
                    },
                );
            }
        }
        // And the jobs a daemon that died was still running: the record is what outlived it, and adopting it puts
        // the job back in this host's table so every reader works as before. A job whose process is already gone
        // settles as `Dead`, never as an exit of zero. A record this backend cannot adopt is left alone.
        let mut kept_jobs = Vec::new();
        if let (Some(procs), Some(store)) = (processes.as_ref(), store.as_ref()) {
            // The jobs a restart kept first: each is taken back on its own proof, or said lost.
            let (taken, watch) = crate::kept_jobs::take_back(
                procs.as_ref(),
                store,
                &cfg.session_id,
                session_registry.instance(),
            );
            if let Some(w) = &job_watch {
                for handle in watch {
                    w.watch(handle);
                }
            }
            kept_jobs = taken;
            for rec in store.processes_of(&cfg.session_id).unwrap_or_default() {
                // A kept job went through `take_back` above: nothing is adopted twice.
                if !rec.state.is_open() || rec.state.is_kept() {
                    continue;
                }
                let adopted = letibot_tools::exec::Adopted {
                    handle: rec.handle.clone(),
                    command: rec.command.clone(),
                    slug: None,
                    cwd: rec.cwd.clone(),
                    pid: rec.pid,
                    identity: rec.identity.clone(),
                    scope: rec.scope.clone(),
                    // A record from a daemon that died: the cgroup it names died with that
                    // process, so the directory has to be made again from the name.
                    scope_dir: None,
                    owner_dir: None,
                };
                if let Ok(id) = procs.adopt(&adopted)
                    && let Some(w) = &job_watch
                {
                    w.watch(id.0.clone());
                }
            }
        }
        let tool_sink = JobWatchSink::new(
            IntentSink::new(intent.clone(), ToolLogSink::new(hub.clone())),
            job_watch.clone(),
        )
        .noting_edits(seat.clone());

        // Read, never asserted: the backend's own answers and the schemas that were actually seated, not which role
        // was requested. Four instances of one defect were paid for to learn that distinction.
        let firecode = seated
            .iter()
            .any(|n| n == "task" || n == "task_start")
            .then(letibot_tools::firecode::installed)
            .flatten();
        let wiring = GateWiring {
            adjudicator: gate.describe(),
            backend_writable,
            has_write_tools,
            external: letibot_tools::ExternalWiring::read(retrieval.as_ref(), &external, &schemas),
            role: role.name.clone(),
            seated,
            has_exec_tools,
            has_network_tools,
            backend: backend_described,
            denials_surfaced,
            trail_installed,
            // The ledger's own answer, not the fact that a line above meant to
            // attach one.
            intent_encoder: intent.encoder(),
            // A wake needs three things and this reads all three: a monitor registry, the `monitor` tool seated, and
            // `Sessions::watch` having armed the waiter, which the daemon stamps and a harness a test drives honestly
            // answers `Unarmed`.
            monitor_wake: crate::config::MonitorWake::Unarmed,
            // Read from the sink, not from the config: `--store` being set is not the same fact as a corpus
            // connection having opened, and the counts come from the table rather than from a count this process kept.
            corpus: corpus_counts,
            // Asked once, here, and only where a subagent can be started - FIRECODE-NOTES
            // item 4: a VM placement's preconditions were found out at spawn, one refusal per
            // attempt. The banner says them up front.
            firecode,
        };

        let spiller = build_spiller(&cfg)?;
        // Where a compaction's evicted bodies go: the handle the runtime's `recall` tool asks through, so ids the map prints are ids a model can open.
        // Built before the runtime because the tool is seated at open.
        let recall = std::sync::Arc::new(letibot_tools::Recall::new(cfg.planning_window()));
        // The question a long tool asks before spending another minute: for the whole of a `digest` or a `job_wait`
        // nothing polls the head, so the hub's answer goes down into the runtime and a tool about to spend real time can
        // find out the operator is waiting and stop.
        let waiting_hub = hub.clone();
        // And the fact that closes the gap: `job_wait` on a job the daemon is already watching returns at once rather
        // than blocking on an answer in flight. Wired to the same watcher set the sink feeds, so there is one fact read
        // in two places. `None` when the backend cannot start processes.
        let delivering = job_watch.clone();
        // And the other half of that fact: a wait, a promoted call or `wake: "now"`
        // tells the same set the result is wanted the moment it ends, so it is not held for the
        // next break. See `crate::delivery`.
        let wanting = job_watch.clone();
        // And the same set again for the model READING an ended job's output through `job_output`:
        // that read is the delivery, and the store is what a restart reads it back from.
        let reading = job_watch.clone();
        // And where a spawned job's change snapshot goes, read by the same set at the settlement.
        let sweeping = job_watch.clone();
        // Policy skills the prompt already carries whole (pinned or declared) are held from the
        // start; any other is delivered once, at the first call its trigger matches.
        let policy_held = crate::policy_skills::Delivered::default();
        for s in parts.skills.pinned_policies() {
            policy_held.mark(&s.name);
        }
        for name in &cfg.skills {
            policy_held.mark(name);
        }
        let runtime = ToolRuntime::new(registry, backend)
            .with_spiller(spiller)
            // The lines this session was shown, kept beside its other records: a resumed
            // session, a restored child and a daemon reopened all come back holding them, so an
            // `edit` after a restart is not an edit of a file nobody read. A fold needs nothing
            // here: it replaces the conversation, and the runtime is not the conversation.
            .with_shown_journal(cfg.daemon_logs().join(letibot_tools::files::JOURNAL_FILE))
            .with_recall(recall.clone())
            .with_gate(gate)
            // A seat whose tools run in a VM keeps ONE door home: `host` runs a command here, and
            // this is the machine's own backend it runs it through. On a host seat the machine is
            // already the session's, and the tool says so rather than running it twice.
            .with_host_seat(Self::host_seat_backend(&cfg))
            // `[tools] parallel`: a round's independent calls run at once unless a `leticode.toml`
            // turned it off. Read here, at open, so the switch is a file rather than a build.
            .with_parallel_reads(cfg.leticode.parallel_reads())
            // What this session's own commands may see, so a spawn starts from it and the operator
            // can be asked for anything beyond: `task`'s `widen` is one card, and no mode decides it.
            .with_perimeter(std::sync::Arc::new(
                crate::perimeter::of(&cfg).map_err(HarnessError::Setup)?,
            ))
            // And the plugin layer that sees a call before the gate, and the one a `monitor` call can arm a condition
            // from: both backed by the slot the `plugin` tool asks through, so a session nobody fills the slot for runs
            // its calls exactly as it always did.
            .with_call_hook(std::sync::Arc::new(crate::policy_skills::PolicyHook::new(
                parts.skills.clone(),
                policy_held.clone(),
                Some(std::sync::Arc::new(crate::plugins::CallHooks::new(
                    plugin_slot.clone(),
                    hub.clone(),
                ))),
            )))
            // And the layer that sees an output before the spill budgets it: the digest is what the
            // model's context pays for, so it rides the same slot as the call hook.
            .with_digest_hook(std::sync::Arc::new(crate::plugins::DigestHooks::new(
                plugin_slot.clone(),
                hub.clone(),
            )))
            // A one-shot's session tells its tools so, which is what makes `bash` refuse
            // `background: true`: there is no later head and no daemon left watching when that
            // job's result arrives. See `InvokeCtx::one_shot`.
            .with_one_shot(cfg.one_shot)
            // A child's answer is its parent's, and a job it leaves running holds that answer back
            // (`children.rs::waiting_on_jobs`), so every sentence about a running job tells a child
            // which hold it is under rather than a root session's version.
            .with_child(cfg.is_child())
            // Who wrote a layer's bytes, recorded at the write: a `write` or an `edit` landing a `plugin.toml` appends
            // to the trust book, so who put this here is a fact on disk rather than a guess from a path.
            .with_provenance(std::sync::Arc::new(crate::plugins::Provenance::new(
                cfg.session_id.clone(),
            )))
            .with_operator_waiting(std::sync::Arc::new(move || waiting_hub.has_queued_prompt()))
            .with_completion_delivered(std::sync::Arc::new(move |job: &str| {
                delivering.as_ref().is_some_and(|w| w.delivering(job))
            }))
            .with_completion_wanted(std::sync::Arc::new(
                move |job: &str, why: letibot_tools::runtime::WantedNow| {
                    if let Some(w) = &wanting {
                        w.want_now(job, why);
                    }
                },
            ))
            // And the reading that closes the other end: `job_output` on a job that has ENDED hands
            // the model its result, so the same set records that delivery and a restart does not
            // list the job as one nobody was told about.
            .with_completion_read(std::sync::Arc::new(move |job: &str| {
                if let Some(w) = &reading {
                    w.read_job(job);
                }
            }))
            // What this session's RECORD says became of a job its LIVE table no longer holds:
            // after a restart a job the daemon never adopted is a `lost at restart` row and nothing
            // in the process table, so `job_wait` answered `no job called …` and the model kept
            // retrying the handle. Asked only once the live table has missed, so the one answer to
            // *does this job run now* is still the process host's.
            .with_job_fates({
                let cell = run_store_cell.clone();
                let at = cfg.store_at();
                let sid = cfg.session_id.clone();
                std::sync::Arc::new(move |job: &str| {
                    let at = at.as_ref()?;
                    let mut cell = cell.lock().unwrap_or_else(|e| e.into_inner());
                    if cell.is_none() {
                        *cell = at.open_existing().ok();
                    }
                    cell.as_ref()?
                        .jobs(&sid)
                        .ok()?
                        .into_iter()
                        .find(|r| r.handle == job)
                        .map(|r| r.state)
                })
            })
            // The snapshot a background job's `bash` call takes at the spawn, handed to the set that
            // settles it: only the watcher sees both ends of a job, so only it can read the change
            // back. `None` when the backend cannot start processes, and then nothing is kept.
            .with_job_sweeps(sweeping.as_ref().map(|w| w.sweeps()))
            // The operator's own run can be ANSWERED: the object is installed on the registry here because this is
            // the half that has the pipe, the write end of the operator's stdin having come out of the job the tool
            // spawned. Keyed by session, since a pipe belongs to one session's run.
            .with_operator_runs({
                let prompts = crate::prompt::Prompts::new(&cfg.session_id, hub.clone());
                session_registry.set_prompt(&cfg.session_id, prompts.clone());
                let runs = prompts.clone();
                std::sync::Arc::new(
                    move |what: letibot_tools::runtime::OperatorRun<'_>| match what {
                        letibot_tools::runtime::OperatorRun::Answerable {
                            job,
                            command,
                            stdin,
                        } => runs.opened(job, command, stdin),
                        letibot_tools::runtime::OperatorRun::Waiting { job, question } => {
                            runs.asking(job, question)
                        }
                        letibot_tools::runtime::OperatorRun::Ended { job } => runs.ended(job),
                        letibot_tools::runtime::OperatorRun::Unreadable { job, quiet } => {
                            runs.unreadable(job, quiet)
                        }
                    },
                )
            });

        // And the plugin conditions this session's monitors may arm, installed on the process host's own `Monitors`,
        // because that is what the `monitor` tool asks for everything else. The runtime is shared from here on, so the
        // monitors hold the same gate the session's calls do: two gates would be two answers to what may run.
        let runtime = std::sync::Arc::new(runtime);
        if let Some(processes) = runtime.backend.processes()
            && let Some(monitors) = processes.monitors()
        {
            let look_gate: std::sync::Arc<dyn crate::plugins::conditions::Unasked> =
                runtime.clone();
            monitors.set_plugin_conditions(crate::plugins::conditions::HostConditions::new(
                plugin_slot.clone(),
                hub.clone(),
                Some(look_gate),
            ));
            // And the store, for every ENDING: a monitor that is over - fired, broke, expired,
            // retired, owner gone - leaves the restore set the moment it stops watching, so a
            // restart cannot re-arm a watch that is already done.
            crate::restart::record_monitor_ends(monitors, cfg.store_at(), &cfg.session_id);
        }

        let mut engine = TurnEngine::new(
            parts.vocab.clone(),
            parts.wiring.renderer.clone(),
            parts.wiring.parser.clone(),
            cfg.endpoint.clone(),
            // A llama.cpp server we run: token ids in, per-stage cache accounting,
            // a wall-clock meter, and a structural prefix guarantee - so the
            // prefix post-flight assertion is allowed to run rather than being skipped.
            letibot_backend::BackendCaps::OWN_SERVER,
            cfg.model.clone(),
            cfg.sampling.clone(),
        )
        // This session's own id: every request it makes names the conversation, for a router
        // balancing several instances of these weights.
        .map(|e| e.with_session(&cfg.session_id))
        .map_err(|e| {
            HarnessError::Setup(format!(
                "the dialect does not fit this vocabulary: {e}. \
                 Every control token and stop literal must resolve to exactly one \
                 vocab entry; a mismatch here is a model/dialect pairing error, and \
                 it is raised now because at runtime it is silent."
            ))
        })?;
        // And this endpoint's media marker - see `engine_for`, whose construction this duplicates.
        engine.media_marker = cfg.media_marker.clone();

        // Standing notes are composed here at open, not only at a base rebuild, so a fresh session's message zero carries them, plus the skills it started with.
        // A pin that answers to nothing is the operator's typo: said once, with the name typed.
        let unknown = parts.skills.unknown_pins();
        if !unknown.is_empty() {
            hub.warn(
                SKILLS_PIN,
                format!(
                    "a pinned skill nothing on this box answers to: {}. `[skills] pin` takes the \
                     names `skill list` reports; the rest of the pins are in force.",
                    unknown
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        }
        let mute = cfg.leticode.queue_mute();
        if !mute.is_empty() {
            let keys = crate::mergequeue::repositories_of_workspace(&cfg.workspace);
            let unknown = crate::mergequeue::unknown_mutes(&keys, mute);
            if !unknown.is_empty() {
                hub.warn(
                    QUEUE_MUTE,
                    format!(
                        "`[queue] mute` names no repository of this workspace: {}. A name is a \
                         repository's directory name or key; the rest of the mutes are in force.",
                        unknown
                            .iter()
                            .map(|n| format!("`{n}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                );
            }
        }
        let declared = crate::standing_notes::preloaded(parts.skills.as_ref(), &cfg.skills);
        // A declared skill's scripts run from its own folder, so the folder joins the view now.
        for name in &cfg.skills {
            if let Ok(skill) = parts.skills.load_any(name)
                && let Some(why) = skill.bind_base_dir(&*runtime.backend)
            {
                hub.warn("skill_dir_unbound", why);
            }
        }
        // The directories this session's ROLE names in `guidance:`, normalised once: they are read
        // into the prompt here AND closed over below, so a later tool call in one of them says
        // nothing twice.
        let named_guidance = role_guidance(&cfg);
        // Read before the session is built, because `cfg` moves into it: a child reads the tree's
        // instruction files as it touches them, and a root session does not.
        let reads_guidance = cfg.parent_session_id.is_some();
        // Through the backend the session's tools use: a placed session's instruction files are on
        // that host, and this is the first prompt they have to reach.
        let notes_files = crate::standing_notes::Reader::new(&*runtime.backend, &cfg.workspace)
            .with_notes(cfg.project_notes())
            .with_guidance(named_guidance.clone());
        let standing = crate::standing_notes::section_tiers(
            &notes_files,
            &cfg.global_notes(),
            &cfg.box_dirs,
            parts.vocab.as_ref(),
            Some(parts.skills.as_ref()),
            declared.as_deref(),
        );
        // And the base prompt is composed here when the session asked for it: tiers 1 and 2 in the
        // shared prefix, tier 3 (view, scratch, workspace, notes listing, session-specific own
        // lines) late.
        // The seat's tool-policy block is pinned on the session's row: a resumed session
        // speaks the bytes it was seated with - a deploy's new wording and the box's doors wait
        // for a re-seat - while the notes still refresh from disk.
        let mut tool_notes_to_pin: Option<String> = None;
        let skills_block = standing.skills.as_deref();
        let late_lines = match cfg.seat_overlay.clone() {
            Some(mut overlay) => {
                let bash_note = letibot_tools::builtins::bash::head_context(
                    &crate::leticode_config::foreground_policy(
                        &cfg.leticode_user,
                        &cfg.workspace,
                        cfg.read_project_config,
                    ),
                    &crate::leticode_config::memory_policy(
                        cfg.memory,
                        &cfg.leticode_user,
                        &cfg.workspace,
                        cfg.read_project_config,
                    ),
                );
                let room_beats =
                    letibot_tools::builtins::room::RoomLink::beats_on_my_behalf(room_late.as_ref());
                let package = !top_level && seat_parent.is_some();
                let room_note = letibot_tools::builtins::room::head_context(room_beats, package);
                let tool_notes: Vec<String> = [bash_note, task_note, reach_note, room_note]
                    .into_iter()
                    .filter(|s| !s.trim().is_empty())
                    .collect();
                let fresh = (!tool_notes.is_empty()).then(|| tool_notes.join("\n\n"));
                let stored = store
                    .as_ref()
                    .and_then(|s| s.late_tool_notes(&cfg.session_id).ok().flatten());
                if stored.is_none() {
                    tool_notes_to_pin = fresh.clone();
                }
                let mut sent = overlay.clone();
                sent.tool_notes = stored.or(fresh.clone());
                overlay.tool_notes = fresh;
                cfg.seat_overlay = Some(overlay);
                cfg.compose_for_seat_tiers(
                    &seat_facts,
                    &sent,
                    standing.shared.as_deref(),
                    standing.late.as_deref(),
                );
                cfg.late_system_for(&seat_facts, &sent, skills_block, None)
            }
            None => {
                // No seat overlay still gets a fixed head (the build's head, or an explicit
                // `--system`), and every standing note - the instruction index and the notes
                // listing alike - rides in the late tier, never in the head.
                cfg.system_shared = cfg.system.clone();
                cfg.system_late = cfg.late_for_no_overlay(
                    &seat_facts,
                    standing.shared.as_deref(),
                    standing.late.as_deref(),
                );
                cfg.late_for_no_overlay(&seat_facts, skills_block, None)
            }
        };
        let late_lines = late_pin::lines_of(&late_lines);
        cfg.seat_facts = Some(seat_facts);
        let prefix = StablePrefix {
            system: cfg.system.clone(),
            tools_json: head_tools,
        };
        // This session's tools are final here, so `skill` can now tell a skill's `requires` from
        // the seat it is asked in - the same set the listing and the offer are filtered by.
        let skill_names: Vec<String> = schemas.iter().map(|s| s.name.clone()).collect();
        seat_cell.set(skill_seat(&skill_names));
        let dialect_sha = hex32(&parts.wiring.spec().template_sha);

        let (
            transcript_id,
            mut session,
            persisted,
            resume,
            prefix,
            prefix_id,
            stale,
            stale_for_model,
            stale_facts,
        ) = Self::open_the_conversation(
            &store,
            &stored,
            &mut engine,
            parts,
            &cfg,
            &prefix,
            &dialect_sha,
            &mut notes,
        )?;
        // The prompt this session SPEAKS is `prefix`, and `cfg.system` is made to say the same thing:
        // on a resume that is the STORED head bytes. The composition itself is kept: it is what the
        // next stale check compares against.
        let base_system = cfg.system.clone();
        cfg.system = prefix.system.clone();
        // The late tier is the first user turn: a conversation with rows under it speaks the bytes
        // it was sent, and `late_news` says what moved since.
        let pinned = store
            .as_ref()
            .filter(|_| resume.is_some())
            .and_then(|s| s.late_pin(&transcript_id).ok().flatten())
            .and_then(|json| serde_json::from_str::<late_pin::LatePin>(&json).ok());
        let was_pinned = pinned.is_some();
        // A conversation with rows and no recorded late tier is one whose bytes this build cannot
        // know: what it sends now is this build's composition, and the rows behind it re-prefill.
        // The one transition the pin cannot undo — a session opened before it existed pays it on
        // the first turn after the update that wrote it — so the watch says it, once.
        let late_unpinned = persisted > 0 && !was_pinned;
        let (late_system, late_told) = match pinned {
            Some(pin) => (pin.text, pin.told),
            None => (
                cfg.system_late.clone(),
                late_pin::Told {
                    files: standing.files,
                    lines: late_lines.clone(),
                },
            ),
        };
        cfg.system_late = late_system.clone();
        if !late_system.trim().is_empty() {
            session
                .set_late(
                    &engine,
                    vec![TranscriptItem::System {
                        text: late_system.clone(),
                        origin: SystemOrigin::Update,
                    }],
                )
                .map_err(|e| HarnessError::Setup(format!("rendering the late prompt: {e}")))?;
        }
        // Pin the tool-policy block this session was first seated with, so a restart speaks the
        // same bytes until a re-seat pins the build's own. Written after the row exists, which
        // `open_the_conversation` above made.
        if let (Some(notes), Some(store)) = (&tool_notes_to_pin, &store) {
            let _ = store.set_late_tool_notes(&cfg.session_id, Some(notes));
        }
        // Where the tools were placed, for the daemon that reopens this session. A write that fails
        // refuses the open: the next restart would run the tools on another machine.
        if let Some(store) = &store {
            store
                .set_session_placement(&cfg.session_id, &cfg.placement.as_str())
                .map_err(|e| HarnessError::Store(format!("recording the placement: {e}")))?;
        }
        // The sentence is left in the registry at the END of `open`, after the stored
        // conversation has been republished - see the comment there.

        // The window this session plans its compaction against, written down: otherwise the number was knowable
        // only at the moment it was used, and a child that ran past its wall left nothing saying which wall it had.
        // Written for a root and a child alike. After the match above, because the row it updates is created there.
        // A session whose engine is Claude Code or Codex plans against the window its engine
        // reports, never letibot's config window; leave the stored one as the engine last reported it.
        let engine_holds_its_window = matches!(
            cfg.engine,
            crate::claude_engine::Engine::Claude | crate::claude_engine::Engine::Codex
        ) || store.as_ref().is_some_and(|s| {
            s.provider_choice(&cfg.session_id)
                .ok()
                .flatten()
                .is_some_and(|c| {
                    crate::claude_engine::Choice::parse(&c).is_some()
                        || crate::codex_engine::Choice::parse(&c).is_some()
                })
        });
        if let Some(store) = &store
            && !engine_holds_its_window
            && let Err(e) = store.set_window(&cfg.session_id, cfg.context_window)
        {
            // A bookkeeping write failing is not a reason to refuse a session, and it is
            // not silent either: `notes` is what the operator reads at startup, and this is
            // the one place a reader would look for why the store cannot answer the question.
            notes.push(format!(
                "the window this session plans against could not be written to the store \
                 (`{e}`). It is in force for this run; after a restart nothing on disk says \
                 which window it was."
            ));
        }

        // The trail is seeded from what was restored, and it says what it lost: a resumed session's `User` rows are
        // indistinguishable, since the operator's prompts, a head's steering and this harness's own notices are all
        // the same item. Seeding them as the operator's is the permissive direction for authorisation, so it is a note.
        let mut resume = resume;
        if resume.is_some() {
            trail.seed(&session.items, cfg.parent_session_id.is_some());
            let user_rows = session
                .items
                .iter()
                .filter(|i| matches!(i, TranscriptItem::User { .. }))
                .count();
            if let Some(r) = resume.as_mut()
                && carries_gate
            {
                r.notes.push(format!(
                    "the authorisation trail was seeded from {user_rows} restored user \
                     row(s), all read as the OPERATOR's words and none with a clock. The \
                     store does not record which user rows this harness injected — a \
                     steering message and a §5.7 notice are the same shape as a prompt — \
                     so a rebuilt trail is the permissive reading. Everything said from \
                     now on is recorded with its real speaker and its real distance."
                ));
            }
        }

        // The standing choice is resolved by the DAEMON, not here: reading `providers.toml` made opening a harness
        // depend on a file outside its config, and every test inherited the operator's live choice - two `compact` tests
        // billed four turns to a real provider. A key that does not resolve is asked for; any other failure refuses.
        let mut key_wanted = None;
        // What this session's provider has learned about pictures, restored from its own row: one
        // session's refusal must not re-render another session's history, and a restart must not
        // earn the same 400 again. Marks this build cannot parse are none, which costs one refusal.
        let picture_marks = std::sync::Arc::new(std::sync::Mutex::new(
            store
                .as_ref()
                .and_then(|s| s.session_marks(&cfg.session_id).ok().flatten())
                .and_then(|json| letibot_provider::marks::Marks::from_json(&json))
                .unwrap_or_default(),
        ));
        let marks_for_provider = picture_marks.clone();
        // The queues this session's requests join, read at every request: a head attaches after this
        // point, and a summary runs inside a turn somebody is watching.
        let waiting = crate::waiting::PersonWaiting::new(hub.clone());
        // `/priority`, if the operator said one for this session: the row is the record, the door
        // reads the live copy, so the word survives a restart without a store read per request. A
        // child's row is its own - a parent's background never makes a child's turn background.
        waiting.set_priority(
            store
                .as_ref()
                .and_then(|s| s.priority_set(&cfg.session_id).ok())
                .flatten()
                .as_deref()
                .and_then(crate::waiting::PrioritySet::of_word)
                .unwrap_or(crate::waiting::PrioritySet::Auto),
        );
        let provider: Option<Box<dyn letibot_backend::MessagesBackend>> = match &cfg.provider {
            None => None,
            Some(pc) => match build_provider(
                pc,
                cfg.providers_file.as_deref(),
                provider_notes(&hub),
                cfg.deadlines_for(Some(pc)),
                cfg.effort.as_deref(),
                Some(provider_refusals(&cfg)),
                cfg.image_budget_for(Some(pc)),
                // The session this harness IS: a self-hosted door's cache key, and a child's own
                // id here rather than the parent's, because this config is the child's.
                Some(cfg.session_id.as_str()),
                // This door carries the session's own turn - the conversation, not a call made
                // about it. The router journals the word; nothing is placed by it.
                Some("agent"),
                // `interactive` only while somebody is waiting on it: a head attached, or a
                // person's own line opening the turn.
                waiting.reading(),
                delta_turns(&cfg),
            ) {
                Ok(p) => Some(scoped_provider(
                    p,
                    marks_for_provider,
                    Some(persist_marks(cfg.store_at(), cfg.session_id.clone())),
                )),
                Err(_) if key_is_missing(pc, cfg.providers_file.as_deref()) => {
                    key_wanted = Some(pc.clone());
                    None
                }
                Err(e) => return Err(HarnessError::Setup(e)),
            },
        };
        // The ledger-to-provider pair survives a restart because it is already in the store: `context_tokens` is the
        // provider's count for the last prompt and `context_ledger` this box's count for the SAME prompt, so the pair is
        // recovered rather than recomputed. A row written before the column existed is refused rather than guessed at.
        let mut wall_anchor = None;
        // The stored pair is the SENT prompt's count and this box's sent-sized ledger for the
        // same prompt, so the validity bound is the prompt as the next request will send it.
        let sent_now =
            crate::harness::stored::sent_len_of(&parts.vocab, &session, cfg.provider.is_some())
                as usize;
        if cfg.provider.is_some()
            && cfg.ledger_scale.is_none()
            && let Some(store) = &store
            && let Ok(Some(row)) = store.session(&cfg.session_id)
            && let Some((ledger, provider)) =
                recovered_scale(row.context_tokens, row.context_ledger, sent_now)
        {
            cfg.ledger_scale = Some((ledger, provider));
            wall_anchor = Some(WallAnchor {
                transcript: session.transcript_id.clone(),
                ledger,
                provider,
                measured: true,
                scale: sent_scale(
                    &session.ledger,
                    &session.items,
                    &crate::harness::stored::sent_sizes_of(
                        &parts.vocab,
                        &session,
                        cfg.provider.is_some(),
                    ),
                    ledger,
                    session.late_tokens().len() as u64,
                    provider,
                    true,
                    !tool_names(&prefix.tools_json).is_empty(),
                ),
            });
        }
        // A byte ledger's ids are bytes, not tokens: a row written before a measured pair existed may
        // hold the byte count in `context_tokens`. Store the four-bytes estimate instead, so the
        // head's context meter cannot show the ledger's bytes as the model's token count.
        if cfg.vocab_gguf.is_none()
            && cfg.scale().is_none()
            && let Some(store) = &store
            && let Ok(Some(row)) = store.session(&cfg.session_id)
            && row.context_tokens.is_some()
        {
            let estimate = crate::config::estimated_before_a_scale(None, sent_now as u64, true);
            let _ = store.set_context(&cfg.session_id, Some(estimate), None, None);
        }
        // Fill the harness view's slot, now that there is something to disclose: the tool was registered before the
        // gate and the backend existed, to be in the prompt, and this is the first point where its disclosures exist.
        *disclosure_slot.lock().unwrap_or_else(|e| e.into_inner()) = cfg
            .disclosures(&wiring)
            .into_iter()
            .map(|d| (d.subject, d.state, d.detail))
            .collect();
        // What `/models local` returns to, captured from the pre-move `cfg` and `parts`: the daemon's own server,
        // vocabulary and dialect. A switch to other weights replaces the engine wholesale, so back to local is a re-seat
        // of this pair and a re-render, not a field flip.
        let own_server = OwnServer {
            endpoint: cfg.endpoint.clone(),
            model: cfg.model.clone(),
            vocab_gguf: cfg.vocab_gguf.clone(),
            dialect: cfg.dialect,
            media_marker: cfg.media_marker.clone(),
            sampling: cfg.sampling.clone(),
            vocab: parts.vocab.clone(),
            wiring: parts.wiring.clone(),
        };
        let limit_episodes = limit_hook::load(&cfg);
        // The one "when to switch?" a turn in flight may have open: the question slot and the bell
        // are the gate's own, so the card reaches the same head and the same worker as everything else.
        let switch_ask = Arc::new(SwitchAsk::new(
            question_head.clone(),
            session_registry.bell().clone(),
            cfg.session_id.clone(),
            cfg.providers_file.clone(),
            session_registry.clone(),
        ));
        // The rows published at open are `providers.toml`'s as it stands: the stamp the follow
        // compares against, so a picker opened before any edit finds nothing to do.
        let providers_seen = Mutex::new(Some(crate::file_stamp::Stamp::of(
            &cfg.providers_file_path(),
        )));
        // The door's own gate on the same file: the session started on the window the file
        // said and the client was built from the door it said, so between rounds there is nothing
        // to do until the file moves.
        let door_seen = Mutex::new(Some(crate::file_stamp::Stamp::of(
            &cfg.providers_file_path(),
        )));
        // And what that client was built from, as the file describes the door: the record behind
        // `follow_the_client`, since a client says nothing about its key or its protocol. `None`
        // when the file cannot be read as this door at all - then the follow re-seeds before it
        // acts on anything but the address, which it reads off the client itself.
        // The files the deadlines came from, as the daemon read them; a caller that set
        // `leticode` itself is taken to have read the files as they are now.
        let leticode_seen = cfg
            .leticode_read
            .clone()
            .unwrap_or_else(|| cfg.leticode_files());
        let door_built = Mutex::new(
            cfg.provider
                .as_ref()
                .and_then(|pc| crate::harness::read_door(pc, cfg.providers_file.as_deref()).ok())
                .and_then(|reading| match reading {
                    crate::harness::DoorReading::Here(facts) => Some(facts),
                    _ => None,
                }),
        );
        let reseat_at_compaction = store
            .as_ref()
            .and_then(|s| s.reseat_at_compaction(&cfg.session_id).ok())
            .unwrap_or(false);
        // Every call not run by `bash` is moved to the background at this mark, counted from the
        // proposal: the same `[exec]` policy that decides when a command is promoted.
        let background_after = {
            let fg = crate::leticode_config::foreground_policy(
                &cfg.leticode_user,
                &cfg.workspace,
                cfg.read_project_config,
            );
            fg.auto_background.then_some(fg.threshold)
        };
        let claude_tasks = crate::harness::claude_turn::task_table(&cfg, &hub, &session_registry);
        let mut h = Harness {
            mode_store: parts.mode_store.clone(),
            // The claim on this session's transcript, held for the harness's life - see
            // `crate::writer`. Dropped with the harness, which is what gives the session back to
            // whoever opens it next; never read, and named `_` because of that.
            _writer: writer,
            closed_by_a_stop,
            deliverable: None,
            // no prompt yet: the first `TurnStarted` after a prompt stamps it
            turn_began_ms: None,
            prompt_in_flight: Arc::new(AtomicBool::new(false)),
            turn_open: false,
            call_pool: turns::CallPool::new(),
            background_after,
            session_registry: session_registry.clone(),
            asks_as: None,
            tasks: parts.tasks.clone(),
            mode_source,
            point_is_own,
            wiring,
            cfg,
            engine,
            note_vocab: parts.vocab.clone(),
            skills: parts.skills.clone(),
            policy_held,
            session,
            runtime,
            hub,
            store,
            corpus: corpus_sink,
            transcript_id,
            prefix,
            base_system,
            late_system,
            late_told,
            late_lines,
            prefix_id,
            persisted,
            row_times: Default::default(),
            system_updates: 0,
            last_turn_id: String::new(),
            resumed: resume,
            lifecycle_facts: stale_facts.clone(),
            compacting: false,
            folded: false,
            swept_calls: Default::default(),
            wall_anchor,
            prefill_rate: None,
            // No door has served this conversation yet as far as this daemon knows, so an estimated
            // bar starts from a whole prompt to read - which is also what a switch leaves behind.
            door_cache: None,
            // Nothing has reported yet. A restart recovers the pair instead - the stored row is the same
            // provider count - so the estimate starts from bytes a token only on a session nobody kept.
            reported: None,
            render: parts.wiring.clone(),
            supplies,
            open_notes: notes,
            new_title: None,
            bang_seq: 0,
            // Attached by `Sessions` right after open - see the field. `None` until
            // then is unreachable in a daemon, and harmless in a bare-harness test.
            bang: None,
            trail,
            footprint_gauges,
            asked,
            gate_admissions,
            usage_said: Default::default(),
            price_said: Default::default(),
            todos: todo_board,
            todos_version: 0,
            asks_said: Vec::new(),
            nag_choice: None,
            nag_clock: Default::default(),
            operator_added_at: None,
            nag_next: None,
            nag_for_the_record: false,
            stale_told: None,
            monitor_told: Default::default(),
            auto_reseat_refused: None,
            // No door of its own — `prefix_door` reads the config and the provider the turn
            // actually goes through, so a `/models` switch needs no refresh here.
            prefix_cache: None,
            restart_read: None,
            prefix_warm_answer: None,
            cold_probed: None,
            reseat_at_compaction,
            prompt_sent: None,
            rules_move: None,
            late_unpinned,
            unsealed_fork: None,
            meter: Default::default(),
            wall_hit: None,
            intent,
            injected,
            // A subagent's per-directory `AGENTS.md`, never a root's. What the role already put in the
            // prompt is closed over, so a call in one of those directories says nothing twice.
            guidance: crate::harness::guidance::Guidance::new(reads_guidance, named_guidance),
            handed_back: Default::default(),
            intents: Default::default(),
            stopped: Default::default(),
            stalled: Default::default(),
            unsaved: Default::default(),
            monitors,
            monitor_cursor,
            room,
            room_late,
            room_connector,
            asks_carried: Default::default(),
            seat,
            tool_sink,
            job_watch,
            // The same `Arc` the tool registry has, cloned before it was moved in - see the
            // field: an interrupt has to be able to stop this session's children.
            subagents: subagent_runner,
            reviews: parts.reviews.clone(),
            claude: parts.claude.clone(),
            gatekeepers: Default::default(),
            restart_notices: Vec::new(),
            board_notices: Vec::new(),
            mcp,
            restart_owed: Vec::new(),
            kept_jobs,
            workspace_gone_said: false,
            late_scope_said: false,
            cheap_turn: false,
            monitors_seen_live: Vec::new(),
            gate_told: Default::default(),
            outage: None,
            doors_sent: Default::default(),
            warm: None,
            rolling: Default::default(),
            provider,
            waiting,
            first_byte_ending: None,
            connect_ending: None,
            retry_request: None,
            claude_cap_hit: false,
            claude_tasks,
            provider_down: None,
            claude_drops: 0,
            provider_troubles: parts.provider_troubles.clone(),
            retry_round: None,
            retry_quiet: false,
            picture_marks,
            key_wanted,
            // Filled on the first switch away from local, never at open: a session
            // that started on a provider has no local window to go back to, and
            // `None` here says exactly that.
            local_window: None,
            claude_window: None,
            codex_window: None,
            local_window_cell: local_window_cell.clone(),
            point_cell: point_cell.clone(),
            parent_point: parent_ceiling,
            // Captured from the pre-move `cfg` and `parts` above: everything `/models local` returns to, held before
            // the first switch can overwrite it. A return needs a record and cannot re-derive.
            own_server,
            // Nothing to go back to until a switch has been made.
            switch_back: None,
            // Nothing waiting: a switch asked for between turns takes effect at once.
            pending_switch: None,
            move_fold_failed: false,
            refused_door: None,
            providers_seen,
            door_seen,
            door_built,
            leticode_seen,
            switch_ask,
            head_answers: Arc::new(std::sync::RwLock::new(head_slash::HeadAnswers::default())),
            immediate_modes: Arc::new(Mutex::new(Vec::new())),
            turn_tools: None,
            // And no turn owed: only a fallback ever arms one.
            fallback_continuation: None,
            continuation_of_fallback: false,
            // No fallback move stands until a refusal makes one.
            fallback_home: None,
            // No run of troubles until a round meets one.
            trouble_kind: String::new(),
            trouble_count: 0,
            // Filled by `Sessions::open_plugins` for a session the daemon serves; `None` reads
            // `plugin scaffold`/`build` only, and says so by name (see the field).
            plugin_slot: plugin_slot.clone(),
            live_model: live_model.clone(),
            model_door: model_door.clone(),
            subagent_choice,
            tree_slots: tree_slots.clone(),
            // The daemon's running-children allowance, for the one fact of it that is this session's
            // rather than the config's: `/subagents` moves its tree's cap through here, and the
            // settings row reads the number in force from here. The same `Arc` the runner admits
            // through, so the verb and the spawn see one number.
            admission: parts.trees.admission.clone(),
            // Nothing has asked for a confirmation yet - and a request outlives no restart by
            // design: a card is about now, and the head that was waiting for the answer is a
            // process that stopped with the daemon.
            mode_confirm: None,
            recall,
            // Nothing evicted yet: a session's first compaction is what fills this.
            recall_map: Vec::new(),
            // No limit until the provider puts a time on one, and nothing limited to filter by.
            limit_park: None,
            refused_run: (0, None),
            limited: Default::default(),
            limit_return: None,
            limit_probing: Default::default(),
            limit_record: None,
            limit_saved: None,
            limit_row: Default::default(),
            limit_episodes,
            question_slot: question_head.clone(),
            shadow: Default::default(),
            shadow_held: None,
            turn_monitors: Default::default(),
            shadow_counted: (0, 0),
            shadow_fed: 0,
            shadow_cell,
            shadow_answering,
            shadow_during: Default::default(),
            tree_shadow,
        };
        // The live door starts at the model this session opens on, before a switch moves it.
        h.note_the_model_door();
        h.install_head_sink();
        if !was_pinned {
            h.pin_late();
        }
        h.announce_the_open(stale, stale_for_model);
        h.import_the_foreign_conversation();
        Ok(h)
    }

    /// Say that the session is open, once everything it is made of exists: the board's first settings, the activity
    /// and footprint sources, the reads a head attaches for, and the resume's own republish. Split out so the last step
    /// is a sentence rather than a hundred lines between the struct literal and `Ok`.
    fn announce_the_open(&mut self, stale: Option<String>, stale_for_model: Option<String>) {
        // The recovered anchor rolled forward to the ledger as rebuilt, so the pair
        // every `Config` reader converts with is the count of THIS conversation from the
        // first thing that reads it - a `/reseat` before any turn included.
        self.measure_resident();
        // The operator's `/nag pause`, from the session's own row - before the settings are
        // first published, so the first `nags` row a head reads is already the true one.
        self.restore_nag_pause();
        // What the board already waits on the operator for is the state, not news: the settings row
        // says it, and only a question asked from here on is announced.
        self.asks_said = crate::operator_ask::waiting(&self.todos.snapshot());
        self.publish_settings();
        self.publish_jobs();
        // What this session is waiting on, and how to work it out again: registered here because this is the first
        // point where the hub, the watcher set, the monitor table and the board exist together. From here on the hub
        // re-derives after any event that can have moved it, so only the changes no event announces are said.
        self.hub.set_activity_source(crate::activity::source(
            self.job_watch.clone(),
            self.monitors.clone(),
            self.monitor_cursor.clone(),
            self.prompt_in_flight.clone(),
            self.limit_row.clone(),
        ));
        self.publish_activity();
        // And what this session's harness HOLDS - the half of a session's memory that is
        // not on the hub at all. Registered here, where the harness, its transcript, its ledger
        // and its trail all exist, and read by the memory watchdog's census.
        self.restate_footprint();
        self.hub.set_footprint(crate::footprint::source(
            self.footprint_gauges.clone(),
            self.trail.clone(),
        ));
        // And the notes source, which is read rather than pushed - a head's `ListNotes`
        // is answered from it, so it has to be installed before a head can attach. See
        // `Harness::install_notes_source`.
        self.install_notes_source();
        // And the skills source, for the same reason: a head's `ListSkills` is answered from
        // it, and it has to be in place before a head can attach.
        self.install_skills_source();
        // And the live job-output read, for the same reason and with the same timing: the
        // jobs pane's Enter is answered from it while a turn holds the worker. See
        // `Harness::install_job_output_source`.
        self.install_job_output_source();
        if self.resumed.is_some() {
            // The RESUME's own sentence, and it is not the carry's: a resume re-announces stored rows so a head can draw
            // the conversation it already had, while the carry's wording was read here and asked why a prompt was rebuilt.
            // It also restores the CONVERSATION, which a compaction splits across transcripts.
            let before = self.ancestor_tail();
            self.republish_after(letibot_sessionlog::RESTORING_ROWS, before);
        }
        // What a head attaching here should be told, left in the registry for `seat_in`. After the
        // republish, so the note is filed at its seam, not above the whole conversation. A session set
        // to reseat is not told; otherwise the update is the person's call.
        let stale_for_model =
            stale_for_model.filter(|_| self.cfg.on_stale() != crate::config::OnStale::Reseat);
        if self.reseat_at_compaction {
            self.session_registry
                .set_reseat_at_compaction(&self.cfg.session_id, true);
        }
        // A session that asks is not asked about a prompt its own server holds nothing of: the
        // next turn prefills the conversation anyway and re-seats with it (`auto_reseat_before_turn`).
        // And a session whose operator chose to wait for the fold keeps that state, not the card.
        let (stale, stale_for_model) =
            if stale.is_some() && (self.cold_cache_reseats() || self.reseat_at_compaction) {
                (None, None)
            } else {
                (stale, stale_for_model)
            };
        // A child with nothing running is not a session anybody reseats into: `/reseat` would run
        // nothing, since what the model carries on with is the child's own `[parent]` brief. So no
        // card; the sentence is filed under its code and the prompt moves at the next run.
        let idle = self.idle_child();
        let (stale, stale_for_model) = match (idle, stale) {
            (true, Some(said)) => {
                self.hub.warn("prefix_stale_idle", said);
                (None, None)
            }
            (_, stale) => (stale, stale_for_model),
        };
        self.session_registry
            .set_stale_prefix(&self.cfg.session_id, stale, stale_for_model);
    }

    /// The `open` lifecycle event, or `reseat`, since a resume may have moved the prompt under the
    /// conversation. Asked once the layers exist (`Sessions::open_plugins`), after the open has
    /// happened, so no answer can decide whether the session opened.
    pub(crate) fn announce_lifecycle(&mut self) {
        let event = if self.resumed.is_some() {
            "reseat"
        } else {
            "open"
        };
        let facts = self.lifecycle_facts.clone();
        self.lifecycle(event, facts);
    }

    /// One lifecycle event, asked with this session's facts and its acts performed: `say` (a
    /// sentence the model sees), `add_todo`, `arm` and `room_say`. Each is the host's own door; an
    /// act it lacks is said by name, not dropped.
    pub(crate) fn lifecycle(&mut self, event: &str, stale: letibot_plugin::lifecycle::Stale) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        let rows = self
            .todos
            .snapshot()
            .into_iter()
            .map(|t| letibot_plugin::lifecycle::Row {
                id: t.content.clone(),
                content: t.content,
                // The wire's own words, because a layer reads this beside a pane's rows.
                status: word(&t.status),
                by: word(&t.by),
                needs: Vec::new(),
            })
            .collect();
        let input = letibot_plugin::lifecycle::Input {
            v: letibot_plugin::V,
            event: event.to_string(),
            session: self.cfg.session_id.clone(),
            stale,
            rows,
            now_ms: Some(letibot_sessionlog::event::now_ms()),
        };
        let Ok(input) = serde_json::to_value(&input) else {
            return;
        };
        let out = host.lifecycle(&self.hub, event, &input);
        for (verb, args) in out.acts {
            match verb.as_str() {
                "say" => {
                    let text = args
                        .get("text")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if text.is_empty() {
                        continue;
                    }
                    // Both doors: the log, so a person watching the session sees it, and the model,
                    // because a `say` is a sentence for it.
                    self.hub.warn(format!("lifecycle_{event}"), text.clone());
                    let _ = self.note_to_model(&text);
                }
                "add_todo" => {
                    let content = args
                        .get("content")
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if content.is_empty() {
                        continue;
                    }
                    let added = self.todos.upsert_model(&[(
                        content,
                        letibot_tokencore::store::TodoStatus::Pending,
                        Vec::new(),
                    )]);
                    if added > 0 {
                        self.flush_todos_or_say(&format!("the row `{event}` added"));
                    }
                }
                "arm" => {
                    let arm = letibot_plugin::tool_result::Arm::new(
                        args.get("plugin")
                            .and_then(|p| p.as_str())
                            .unwrap_or_default(),
                        args.get("args").cloned().unwrap_or(serde_json::Value::Null),
                    );
                    let said = self.arm_plugin_monitor(&arm);
                    let _ = self.note_to_model(said.trim());
                }
                "room_say" => {
                    let text = args.get("text").and_then(|t| t.as_str()).unwrap_or("");
                    let Some(room) = self.room.clone() else {
                        self.hub.warn(
                            "lifecycle_refused",
                            format!(
                                "`lifecycle_{event}` asked for a room message, and this session \
                                 has no room: nothing was said"
                            ),
                        );
                        continue;
                    };
                    let mut said = serde_json::Map::new();
                    said.insert("text".into(), serde_json::Value::String(text.to_string()));
                    if let Err(why) = room.call("say", &serde_json::Value::Object(said)) {
                        self.hub
                            .warn("lifecycle_refused", format!("`lifecycle_{event}`: {why}"));
                    }
                }
                other => {
                    self.hub.warn(
                        "lifecycle_refused",
                        format!(
                            "`lifecycle_{event}` asked for `{other}`, and an event performs \
                             `say`, `add_todo`, `arm` and `room_say`: nothing was done"
                        ),
                    );
                }
            }
        }
    }

    /// A session whose id marks somebody else's conversation reads it in - an opencode
    /// one or a Claude Code transcript (Package H), never a resume of either.
    fn import_the_foreign_conversation(&mut self) {
        // A session whose id marks an opencode conversation reads it in: `oc-` is the namespace mark and the rest is
        // opencode's id. Only for a session that is not a resume, which is the idempotency rule. The import never fails
        // the session, since by the time it is read the head is already a working head with a screen.
        if self.resumed.is_none()
            && let Some(oc_id) = self.cfg.session_id.strip_prefix("oc-").map(str::to_string)
        {
            self.import_opencode(&oc_id);
        }
        // And a `cc-` session reads a Claude Code transcript in, by the same rule in one place
        // (`letibot_claude::import_target`), so a resumed session imports nothing and a re-run finds the stored one.
        if let Some(cc_id) =
            letibot_claude::import_target(self.resumed.is_some(), &self.cfg.session_id)
                .map(str::to_string)
        {
            self.import_claude(&cc_id);
            if letibot_claude::continued(&self.cfg.session_id).is_some()
                && let Err(why) = self.persist_provider_choice()
            {
                self.hub.warn(
                    "child_door_unrecorded",
                    format!("{why}. A restart reopens this session on letibot's own model."),
                );
            }
        }
        // And a `cx-` session reads a Codex rollout in, by the same rule in one place
        // (`letibot_codex::import_target`), and a `codex-` one continues it on the engine.
        if let Some(cx_id) =
            letibot_codex::import_target(self.resumed.is_some(), &self.cfg.session_id)
                .map(str::to_string)
        {
            self.import_codex(&cx_id);
            if letibot_codex::continued(&self.cfg.session_id).is_some()
                && let Err(why) = self.persist_provider_choice()
            {
                self.hub.warn(
                    "child_door_unrecorded",
                    format!("{why}. A restart reopens this session on letibot's own model."),
                );
            }
        }
    }

    /// Read an opencode conversation into this session: the half that turns the source's rows into THIS
    /// session's rows and keeps the screen live, never failing the session. The read is on the worker because
    /// `append_items` is the worker's, and the screen is up first because a head attaches to the registry's hub.
    fn import_opencode(&mut self, oc_id: &str) {
        let Some(path) = letibot_opencode::default_db_path() else {
            self.import_note(
                "import_no_db",
                "no $HOME, so no opencode database path to read. The session stays up and \
                 empty."
                    .into(),
            );
            return;
        };
        let source = match letibot_opencode::Source::open(&path) {
            Ok(s) => s,
            Err(e) => {
                self.import_note(
                    "import_no_db",
                    format!(
                        "{e}\n\nThe session stays up: prompt it like any other and it runs on \
                         this head's own model."
                    ),
                );
                return;
            }
        };
        let tree = match source.tree(oc_id) {
            Ok(t) => t,
            Err(e) => {
                self.import_note(
                    "import_no_session",
                    format!("{e}\n\nThe session stays up and empty."),
                );
                return;
            }
        };

        // Rule 1, said where a reader will see it: these are another agent's rows, under another provider, and a
        // reader who cannot tell whose they are cannot weigh them. The origin goes on the log the head reads.
        self.import_note("imported", tree.root.origin());
        let total = tree.parts;
        // The unit is the reader's own: `part` rows in a v1 database, stored messages in a v2 one.
        let unit = tree.unit_plural();
        const WHAT: &str = "importing an opencode conversation";
        self.filling(WHAT, unit, 0, total);

        let mut failure: Option<String> = None;
        let mut since_persist = 0u64;
        // The run of tool results the read is inside: `render_items` closes a tool turn at the end
        // of every batch, so a batch boundary inside a run is a turn the rows do not have.
        let mut held: Vec<TranscriptItem> = Vec::new();
        let report = source.read_tree(oc_id, &mut |ev| match ev {
            letibot_opencode::Event::Progress { done, .. } => {
                // Throttled: one tick per 64 parts is a live bar, and one per part is
                // thousands of publishes for a quarter-second read.
                if done % 64 == 0 {
                    self.filling(WHAT, unit, done, total);
                }
            }
            letibot_opencode::Event::Row(r) => {
                if failure.is_some() {
                    return;
                }
                if let Err(e) = self.import_row(r.item, &mut held) {
                    failure = Some(e.to_string());
                    return;
                }
                since_persist += 1;
                if since_persist >= 512 {
                    since_persist = 0;
                    if let Err(e) = self.persist() {
                        failure = Some(e.to_string());
                    }
                }
            }
            letibot_opencode::Event::Scrap(s) => self.import_note("import_scrap", s.said),
        });
        if failure.is_none()
            && let Err(e) = self.flush_imported(&mut held)
        {
            failure = Some(e.to_string());
        }

        match (failure, report) {
            (Some(e), _) => self.import_note(
                "import_failed",
                format!(
                    "the import stopped part-way: {e}. What arrived is on the screen and in \
                     the store; the rest did not."
                ),
            ),
            (None, Err(e)) => self.import_note(
                "import_failed",
                format!(
                    "reading opencode's database stopped part-way: {e}. What arrived is on the \
                     screen and in the store; the rest did not."
                ),
            ),
            (None, Ok(report)) => {
                let _ = self.persist();
                // The last tick clears the head's line; the summary is the durable
                // residue, and it carries the spend rule 2 is about.
                self.filling(WHAT, unit, total, total);
                self.import_note("imported_summary", report.summary());
            }
        }
    }

    /// Read a Claude Code conversation into this session (Package H): the same split and the same refusal to fail
    /// the session as `import_opencode`. The counter is BYTES here, because a transcript is a file whose length is
    /// known from `stat`, and counting its lines first would be a second pass over it: the bar is a fact about the file.
    fn import_claude(&mut self, cc_id: &str) {
        let Some(dir) = letibot_claude::default_projects_dir() else {
            self.import_note(
                "import_no_db",
                "no $HOME, so no Claude Code transcript directory to read. The session stays up \
                 and empty."
                    .into(),
            );
            return;
        };
        let source = match letibot_claude::Source::open(&dir) {
            Ok(s) => s,
            Err(e) => {
                self.import_note(
                    "import_no_db",
                    format!(
                        "{e}\n\nThe session stays up: prompt it like any other and it runs on \
                         this head's own model."
                    ),
                );
                return;
            }
        };
        let tree = match source.tree(cc_id) {
            Ok(t) => t,
            Err(e) => {
                self.import_note(
                    "import_no_session",
                    format!("{e}\n\nThe session stays up and empty."),
                );
                return;
            }
        };

        // Rule 1, said where a reader will see it - the uuid, the directory, the branch,
        // the model and the Claude Code version. Another agent's rows under another vendor's
        // model; a reader who cannot tell whose they are cannot weigh them.
        self.import_note("imported", tree.root.origin());
        let total = tree.root.bytes;
        const WHAT: &str = "importing a Claude Code conversation";
        self.filling(WHAT, "bytes", 0, total);

        let mut failure: Option<String> = None;
        let mut since_persist = 0u64;
        // A run of tool results is one batch, for the reason the opencode import gives.
        let mut held: Vec<TranscriptItem> = Vec::new();
        let report = source.read(cc_id, &mut |ev| match ev {
            letibot_claude::Event::Progress { bytes, .. } => {
                // Throttled to about one tick a megabyte: a live bar, and not thousands of
                // publishes for a read that takes a second.
                if bytes / (1 << 20) != (bytes.saturating_sub(64 * 1024)) / (1 << 20) {
                    self.filling(WHAT, "bytes", bytes, total);
                }
            }
            letibot_claude::Event::Row(r) => {
                if failure.is_some() {
                    return;
                }
                if let Err(e) = self.import_row(r.item, &mut held) {
                    failure = Some(e.to_string());
                    return;
                }
                since_persist += 1;
                if since_persist >= 512 {
                    since_persist = 0;
                    if let Err(e) = self.persist() {
                        failure = Some(e.to_string());
                    }
                }
            }
            letibot_claude::Event::Scrap(s) => self.import_note("import_scrap", s.said),
        });
        if failure.is_none()
            && let Err(e) = self.flush_imported(&mut held)
        {
            failure = Some(e.to_string());
        }

        match (failure, report) {
            (Some(e), _) => self.import_note(
                "import_failed",
                format!(
                    "the import stopped part-way: {e}. What arrived is on the screen and in \
                     the store; the rest did not."
                ),
            ),
            (None, Err(e)) => self.import_note(
                "import_failed",
                format!(
                    "reading the Claude Code transcript stopped part-way: {e}. What arrived is \
                     on the screen and in the store; the rest did not."
                ),
            ),
            (None, Ok(report)) => {
                let _ = self.persist();
                self.filling(WHAT, "bytes", total, total);
                self.import_note("imported_summary", report.summary());
            }
        }
    }

    /// Read a Codex rollout into this session: the same split and the same refusal to fail the
    /// session as `import_claude`. The counter is BYTES for the same reason: the rollout's own
    /// length is known from `stat`, so the bar is a fact about the file.
    fn import_codex(&mut self, cx_id: &str) {
        let Some(home) = self
            .cfg
            .codex_home
            .clone()
            .or_else(letibot_codex::default_codex_home)
        else {
            self.import_note(
                "import_no_db",
                "no $CODEX_HOME and no $HOME, so no Codex rollout directory to read. The session \
                 stays up and empty."
                    .into(),
            );
            return;
        };
        let source = match letibot_codex::Source::open(&home) {
            Ok(s) => s,
            Err(e) => {
                self.import_note(
                    "import_no_db",
                    format!(
                        "{e}\n\nThe session stays up: prompt it like any other and it runs on \
                         this head's own model."
                    ),
                );
                return;
            }
        };
        let tree = match source.tree(cx_id) {
            Ok(t) => t,
            Err(e) => {
                self.import_note(
                    "import_no_session",
                    format!("{e}\n\nThe session stays up and empty."),
                );
                return;
            }
        };

        // Rule 1, said where a reader will see it - the uuid, the directory, the branch, the
        // model and Codex's version. Another agent's rows under another vendor's model.
        self.import_note("imported", tree.root.origin());
        let total = tree.root.bytes;
        const WHAT: &str = "importing a Codex conversation";
        self.filling(WHAT, "bytes", 0, total);

        let mut failure: Option<String> = None;
        let mut since_persist = 0u64;
        // A run of tool results is one batch, for the reason the opencode import gives.
        let mut held: Vec<TranscriptItem> = Vec::new();
        let report = source.read(cx_id, &mut |ev| match ev {
            letibot_codex::Event::Progress { bytes, .. } => {
                // Throttled to about one tick a megabyte, as the Claude Code import is.
                if bytes / (1 << 20) != (bytes.saturating_sub(64 * 1024)) / (1 << 20) {
                    self.filling(WHAT, "bytes", bytes, total);
                }
            }
            letibot_codex::Event::Row(r) => {
                if failure.is_some() {
                    return;
                }
                if let Err(e) = self.import_row(r.item, &mut held) {
                    failure = Some(e.to_string());
                    return;
                }
                since_persist += 1;
                if since_persist >= 512 {
                    since_persist = 0;
                    if let Err(e) = self.persist() {
                        failure = Some(e.to_string());
                    }
                }
            }
            letibot_codex::Event::Scrap(s) => self.import_note("import_scrap", s.said),
        });
        if failure.is_none()
            && let Err(e) = self.flush_imported(&mut held)
        {
            failure = Some(e.to_string());
        }

        match (failure, report) {
            (Some(e), _) => self.import_note(
                "import_failed",
                format!(
                    "the import stopped part-way: {e}. What arrived is on the screen and in \
                     the store; the rest did not."
                ),
            ),
            (None, Err(e)) => self.import_note(
                "import_failed",
                format!(
                    "reading the Codex rollout stopped part-way: {e}. What arrived is on the \
                     screen and in the store; the rest did not."
                ),
            ),
            (None, Ok(report)) => {
                let _ = self.persist();
                self.filling(WHAT, "bytes", total, total);
                self.import_note("imported_summary", report.summary());
            }
        }
    }

    /// One progress tick for a named operation, from the daemon's own counter. The head draws a bar from this and
    /// from nothing else, since deriving one from body-less rows would mean inferring the operation from the symptom.
    pub(crate) fn filling(&self, what: &str, unit: &str, done: u64, total: u64) {
        self.hub.publish(letibot_sessionlog::SessionEvent::Filling {
            what: what.to_string(),
            unit: unit.to_string(),
            done,
            total,
        });
    }

    /// Put the restored conversation back on the session's log: a resumed harness holds the transcript and the hub does
    /// not, so each row is announced as a live one is and both the snapshot and attached paths get it free. Not re-renders
    /// and not re-runs, so no turn events and no timings no clock measured. `what` is the caller's words.
    fn ancestor_tail(&self) -> Vec<(String, TranscriptItem, [u8; 32])> {
        let Some(store) = self.store.as_ref() else {
            return Vec::new();
        };
        let bound = letibot_sessionlog::view::ViewBounds::default().items;
        let mut room = bound.saturating_sub(self.session.ledger.rows().len());
        let mut chunks: Vec<Vec<(String, TranscriptItem, [u8; 32])>> = Vec::new();
        let mut cursor = store.parent_of(&self.transcript_id).ok().flatten();
        while room > 0 {
            let Some(id) = cursor.take() else { break };
            let Ok(t) = store.load_transcript(&id) else {
                break;
            };
            // A `/fork`'s parent is another session's whole conversation, which the fork's own rows
            // already copy up to the point.
            if t.session_id != self.cfg.session_id {
                break;
            }
            let n = t.items.len();
            let take = n.min(room);
            chunks.push(
                t.items
                    .into_iter()
                    .skip(n - take)
                    .map(|(item, row, _)| (row.item_id, item, row.h_k))
                    .collect(),
            );
            room -= take;
            cursor = t.parent_transcript_id;
        }
        // Collected newest-parent first; published oldest first, so the view reads in order.
        chunks.into_iter().rev().flatten().collect()
    }

    /// When each re-announced row was written, read from the store: a row id is `<transcript>.<seq>`, so one
    /// query per transcript. A row the store cannot date is missing and is announced at now.
    fn rows_written_at(
        &self,
        rows: &[(String, TranscriptItem, [u8; 32])],
    ) -> std::collections::HashMap<String, u64> {
        let mut out = std::collections::HashMap::new();
        let Some(store) = self.store.as_ref() else {
            return out;
        };
        let mut seen = std::collections::HashSet::new();
        for (item_id, _, _) in rows {
            let Some((transcript, _)) = item_id.rsplit_once('.') else {
                continue;
            };
            if seen.insert(transcript.to_string())
                && let Ok(times) = store.item_times(transcript)
            {
                out.extend(times);
            }
        }
        out
    }

    fn republish_after(&self, what: &str, before: Vec<(String, TranscriptItem, [u8; 32])>) {
        let current = self
            .session
            .ledger
            .rows()
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                self.session
                    .items
                    .get(i)
                    .map(|item| (row.item_id.clone(), item.clone(), row.h_k))
            });
        let rows: Vec<(String, TranscriptItem, [u8; 32])> =
            before.into_iter().chain(current).collect();
        let total = rows.len() as u64;
        let written = self.rows_written_at(&rows);
        for (i, (item_id, item, h_k)) in rows.iter().enumerate() {
            // One progress tick per row is a flood, and the flood is what breaks the bar: ~2000 events over a head's
            // capped queue demotes it and the bar freezes at its last tick. So a tick every `FILLING_STRIDE` rows, with
            // the first and last always ticking, and the stride on the TICK only: skipping the row lost the conversation.
            if i % FILLING_STRIDE == 0 || (i as u64 + 1) == total {
                self.filling(what, "rows", i as u64 + 1, total);
            }
            self.hub.append_row_at(
                item_id,
                letibot_tokencore::store::item_kind(item),
                &hex32(h_k),
                item,
                written.get(item_id).copied(),
            );
            self.publish_citations(item_id, item);
        }
        // The walk ending is the operation ending, so say so: a row with no matching item ends the walk below
        // `total`, and a bar with no completing tick vanishes because a timer ran out rather than because the work
        // finished. Published unconditionally, so it ends by fact. This is the second time this shape has been measured.
        self.filling(what, "rows", total, total);
    }

    /// The last `n` rows of this session's STORED transcript, as compact text: the durable record, since the store is
    /// what survives a restart. `None` when there is no store or no transcript, said as itself rather than as an empty
    /// tail, because I could not look and there was nothing there are different facts.
    pub(crate) fn stored_tail(&self, n: usize) -> String {
        let Some(store) = self.store.as_ref() else {
            return "The store is not open, so the logs could not be read.".into();
        };
        let loaded = match store.load_transcript(&self.transcript_id) {
            Ok(l) => l,
            Err(e) => return format!("The logs could not be read: {e}"),
        };
        let items = &loaded.items;
        let start = items.len().saturating_sub(n);
        let mut out = String::from("the last rows of this session's own log:\n");
        for (item, _, _) in &items[start..] {
            let line = match item {
                TranscriptItem::User { parts, .. } => {
                    let text: String = parts
                        .iter()
                        .map(|p| match p {
                            UserPart::Text { text } => text.clone(),
                            _ => "[non-text part]".into(),
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!("  user: {}", one_line(&text, 90))
                }
                TranscriptItem::Assistant {
                    text, tool_calls, ..
                } => {
                    if text.trim().is_empty() && !tool_calls.is_empty() {
                        format!(
                            "  assistant: (no prose) -> {} call(s): {}",
                            tool_calls.len(),
                            tool_calls
                                .iter()
                                .map(|c| c.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    } else {
                        format!("  assistant: {}", one_line(text, 90))
                    }
                }
                TranscriptItem::ToolResult {
                    name,
                    outcome,
                    payload,
                    ..
                } => format!("  {name} -> {outcome:?}: {}", one_line(payload, 70)),
                TranscriptItem::System { text, .. } => format!("  system: {}", one_line(text, 80)),
                TranscriptItem::Notice { text, .. } => format!("  notice: {}", one_line(text, 80)),
                // The two that carry no facts about the RUN: reasoning is the model thinking and a segment mark is
                // the head's boundary between runs. A log tail looking for what happened to this call names neither.
                TranscriptItem::Reasoning { .. }
                | TranscriptItem::SegmentMark { .. }
                | TranscriptItem::Offer { .. } => continue,
            };
            out.push_str(&line);
            out.push('\n');
        }
        out
    }
}

/// Read a GGUF's vocabulary - llama.cpp's job, so only in a build with the `local`
/// feature. Without it the answer is a sentence saying so, and a cloud provider still works.
#[cfg(feature = "local")]
pub(crate) fn load_gguf(path: &std::path::Path) -> Result<Vocab, letibot_tokencore::VocabError> {
    letibot_llama::load(path)
}

#[cfg(not(feature = "local"))]
pub(crate) fn load_gguf(path: &std::path::Path) -> Result<Vocab, letibot_tokencore::VocabError> {
    Err(letibot_tokencore::VocabError::NoLlama {
        path: path.display().to_string(),
    })
}

/// The GGUF's own file name, which is what two servers holding one model agree on even when the
/// directories differ. A split GGUF's `-00001-of-00006` suffix is kept: two servers that disagree
/// about the shard count are not serving the same file.
pub(crate) fn vocab_basename(p: &std::path::Path) -> String {
    p.file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Sampling as one short line for a reply the operator reads, in the file's own order.
pub(crate) fn render_sampling(s: &serde_json::Map<String, serde_json::Value>) -> String {
    s.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A provider backend from its config; a missing key is refused naming variable and file. The
/// one place a protocol is chosen: the preset names the wire, and every client takes the same
/// switches. `notes` keeps the provider below the session log; `effort` is `--effort`,
/// `refusals` is where a refused answer is kept whole, `budget` is how many pictures this
/// door's requests may carry, and `session` is the SESSION this provider serves - what a door
/// whose `hosting = "self"` keys its cache on, and the caller's own id rather than a parent's.
/// `class` is what that door's requests are to a router, and `waiting` is read at every request to
/// say which of its queues they join.
#[allow(clippy::too_many_arguments)] // one argument per fact a provider is built from, and each is a different caller's
pub fn build_provider(
    pc: &crate::config::ProviderConfig,
    profiles: Option<&std::path::Path>,
    notes: letibot_provider::openai::Notes,
    deadlines: crate::leticode_config::Deadlines,
    effort: Option<&str>,
    refusals: Option<letibot_provider::refusals::RefusalLog>,
    budget: letibot_provider::budget::Budget,
    session: Option<&str>,
    class: Option<&str>,
    waiting: letibot_provider::priority::Waiting,
    delta: Option<letibot_provider::delta_turns::DeltaTurns>,
) -> Result<Box<dyn letibot_backend::MessagesBackend>, String> {
    let preset = letibot_provider::registry::lookup(&pc.name, profiles)?;
    // The pictures this door's requests carry: its own `max_images`, else the operator's
    // `[provider] max_images`, else - for a door the operator hosts - the count its llama.cpp
    // server refuses a request above. See `letibot_provider::budget::picture_budget`.
    let budget = letibot_provider::budget::picture_budget(
        budget,
        preset.budget.images.map(|n| n as u32),
        pc.self_hosted(profiles),
    );
    let creds = letibot_provider::keys::resolve(preset, pc.api_key.as_deref(), profiles)
        .map_err(|e| format!("provider {}: {e}", pc.name))?;
    let sampling = cloud_sampling(preset, pc, profiles, &notes);
    match preset.protocol {
        letibot_provider::Protocol::ChatCompletions => {
            let mut p = letibot_provider::OpenAiProvider::new(preset, pc.model.as_deref(), creds)
                .with_notes(notes)
                .with_effort(effort)
                // `hosting = "self"`: the door asks for `return_progress`, so its own stream
                // carries the prefill and nothing polls an endpoint for it.
                .with_self_hosted(pc.self_hosted(profiles))
                // The door's own `max_concurrent`, read at every request: every completion this
                // box posts holds one of those seats end to end, so the daemon can never hold
                // more requests on the door than its key allows - rounds, resends, fold passes
                // and chunk summaries alike, since every request this crate makes is built here.
                .with_seat(&pc.name, profiles)
                // Whether a system message after the first may go as a `system` turn: what the
                // file says, else the protocol's default, else (on a door we host) its own
                // `/props` template - see `letibot_provider::mid_system`.
                .with_mid_system(pc.mid_system(profiles))
                // The session's own id: a `hosting = "self"` door sends it as `prompt_cache_key`,
                // so a router in front of the fleet keeps this conversation on the instance that
                // holds its prefix.
                .with_session_if_named(session)
                // `agent`, `guard`, `judge`: what the router journals, so a fleet's request log can
                // tell a session's own turn from a call made about it. See `OpenAiProvider::with_class`.
                .with_class(class.unwrap_or(""))
                // `interactive` or `batch`: which of the replica's queues this request joins.
                .with_waiting(waiting)
                // `priority` in providers.toml, when the operator pinned this door's queue.
                .with_priority(pc.priority(profiles))
                // `delta_turns = true`: only the session's own turn continues a chain.
                .with_delta_turns(delta.filter(|_| pc.delta_turns(profiles)))
                .with_first_byte(deadlines.first_byte)
                .with_stream_silence(deadlines.stream_silence)
                .with_response_timeout(deadlines.answer)
                .with_image_budget(budget);
            p.thinking = pc.thinking;
            p.sampling = sampling;
            Ok(Box::new(match refusals {
                Some(sink) => p.with_refusal_log(sink),
                None => p,
            }))
        }
        letibot_provider::Protocol::AnthropicMessages => {
            let mut p =
                letibot_provider::AnthropicProvider::new(preset, pc.model.as_deref(), creds)
                    .with_notes(notes)
                    .with_effort(effort)
                    .with_first_byte(deadlines.first_byte)
                    .with_stream_silence(deadlines.stream_silence)
                    .with_response_timeout(deadlines.answer);
            p.thinking = pc.thinking;
            p.sampling = sampling;
            Ok(Box::new(match refusals {
                Some(sink) => p.with_refusal_log(sink),
                None => p,
            }))
        }
        letibot_provider::Protocol::Responses => {
            let mut p =
                letibot_provider::ResponsesProvider::new(preset, pc.model.as_deref(), creds)
                    .with_notes(notes)
                    .with_effort(effort)
                    .with_first_byte(deadlines.first_byte)
                    .with_stream_silence(deadlines.stream_silence)
                    .with_response_timeout(deadlines.answer);
            p.thinking = pc.thinking;
            p.sampling = sampling;
            Ok(Box::new(match refusals {
                Some(sink) => p.with_refusal_log(sink),
                None => p,
            }))
        }
        letibot_provider::Protocol::GenAi => {
            let mut p =
                letibot_provider::gemini::GeminiProvider::new(preset, pc.model.as_deref(), creds)
                    .with_notes(notes)
                    .with_first_byte(deadlines.first_byte)
                    .with_stream_silence(deadlines.stream_silence)
                    .with_response_timeout(deadlines.answer)
                    .with_effort(effort);
            p.thinking = pc.thinking;
            p.sampling = sampling;
            Ok(Box::new(match refusals {
                Some(sink) => p.with_refusal_log(sink),
                None => p,
            }))
        }
    }
}

/// The session's delta-turn chain, and where each turn's row goes. Only the session's own door
/// gets one; a side call through it would replace the conversation's link.
pub(crate) fn delta_turns(
    cfg: &crate::config::Config,
) -> Option<letibot_provider::delta_turns::DeltaTurns> {
    let session = cfg.session_id.clone();
    Some(letibot_provider::delta_turns::DeltaTurns {
        chain: letibot_provider::delta_turns::Chain::at(delta_chain_path(cfg)),
        resend_on_miss: true,
        sink: Some(std::sync::Arc::new(
            move |t: &letibot_provider::delta_turns::Turn| {
                crate::instruments::delta_turn(&session, t)
            },
        )),
    })
}

/// Where a session's delta-turn chain is kept.
pub(crate) fn delta_chain_path(cfg: &crate::config::Config) -> std::path::PathBuf {
    cfg.daemon_logs()
        .join(letibot_provider::delta_turns::CHAIN_FILE)
}

/// Where a refusal's whole answer goes: the session's own log, one JSON line each. The body and
/// the ANSWER's headers, never the request's - that one carries the key.
pub(crate) fn provider_refusals(
    cfg: &crate::config::Config,
) -> letibot_provider::refusals::RefusalLog {
    crate::model_refusals::log_at(&cfg.daemon_logs(), &cfg.session_id)
}

/// A provider as ONE session's backend: its requests are assembled under that session's marks, so
/// what a refusal teaches is learned by this conversation - and `learned` writes the mark down.
pub(crate) fn scoped_provider(
    inner: Box<dyn letibot_backend::MessagesBackend>,
    marks: std::sync::Arc<std::sync::Mutex<letibot_provider::marks::Marks>>,
    learned: Option<letibot_provider::marks::Learned>,
) -> Box<dyn letibot_backend::MessagesBackend> {
    letibot_provider::marks::scoped(inner, marks, learned)
}

/// Where a learned mark goes: the session's own row, which is what makes it survive a restart. By
/// store rather than by handle, because a store hands one connection per file, and a refusal is rare.
pub(crate) fn persist_marks(
    store: Option<impl Into<crate::config::StoreAt>>,
    session_id: String,
) -> std::sync::Arc<dyn Fn(&letibot_provider::marks::Marks) + Send + Sync> {
    let store: Option<crate::config::StoreAt> = store.map(Into::into);
    std::sync::Arc::new(move |marks: &letibot_provider::marks::Marks| {
        let Some(at) = &store else { return };
        if let Ok(s) = at.open_existing() {
            let _ = s.set_session_marks(&session_id, &marks.to_json());
        }
    })
}

/// Where a provider's own note reaches the operator: the session's hub, one crate up. One closure, so a fact the
/// provider learns arrives as the warning a head already draws, and the provider keeps needing no session log.
pub(crate) fn provider_notes(
    hub: &std::sync::Arc<letibot_sessionlog::Hub>,
) -> letibot_provider::openai::Notes {
    let hub = hub.clone();
    // The CODE is the daemon's, not the provider's: the provider says which fact it learned and
    // this is the table it is filed under.
    std::sync::Arc::new(
        move |heard: letibot_provider::openai::Heard, said: String| {
            if let letibot_provider::openai::Heard::QueueWait(report) = &heard {
                super::prefill_watch::door_place_over(&hub.session_id(), &report.host);
                crate::instruments::queue_wait(&hub.session_id(), report);
                return;
            }
            match heard {
                letibot_provider::openai::Heard::RefusedImages => {
                    hub.warn("model_refused_images", said)
                }
                // Once per door per daemon: the flip is learned by the first refusal and the door
                // keeps the answer, so a second session on it never reaches this arm.
                letibot_provider::openai::Heard::MidSystem => {
                    hub.warn("model_refused_mid_system", said)
                }
                // A history built on another door, refused for a missing `reasoning_content`: the
                // round went again once in the shape this door takes, and keeps sending it.
                letibot_provider::openai::Heard::Reasoning => {
                    hub.warn("model_refused_reasoning", said)
                }
                // A tool-call block the round could not read: the call did not run, and the block
                // is left in the answer where the person can see what was asked for.
                letibot_provider::openai::Heard::CallMarkup => hub.warn("model_call_markup", said),
                letibot_provider::openai::Heard::FullReprefill => {
                    hub.warn("model_full_reprefill", said)
                }
                // The door's word for this request's place: the wait row's clause, live only.
                letibot_provider::openai::Heard::Queue(place) => {
                    super::prefill_watch::door_said_its_place(&hub.session_id(), &place);
                    hub.publish(door_queue_event(place))
                }
                letibot_provider::openai::Heard::QueueWait(_) => unreachable!("filed above"),
            };
        },
    )
}

/// A queue place as the event a head draws. `queued` keeps its old meaning for a head that reads
/// nothing else: non-zero while in line, zero once the request is out of it.
pub(crate) fn door_queue_event(
    place: letibot_provider::queue_position::Place,
) -> letibot_sessionlog::SessionEvent {
    use letibot_provider::queue_position::Seen;
    use letibot_sessionlog::DoorPlace;
    let (queued, place_now) = match place.seen {
        Seen::Queued {
            position,
            depth,
            eta_ms,
        } => (
            position.max(1),
            Some(DoorPlace::Queued {
                position,
                depth,
                eta_ms,
            }),
        ),
        Seen::Restoring { tier, done, total } => {
            (0, Some(DoorPlace::Restoring { tier, done, total }))
        }
        Seen::Seated => (0, None),
    };
    letibot_sessionlog::SessionEvent::DoorQueue {
        host: place.host,
        queued,
        place: place_now,
    }
}

/// A cloud model's sampling: its own `[model."<id>"]` profile, then `[model."<preset>/<id>"]` over
/// it, else nothing. Never the session's, which is the local server's. Keys the door fixes are
/// dropped, and the operator is told which.
pub(crate) fn cloud_sampling(
    preset: &letibot_provider::Preset,
    pc: &crate::config::ProviderConfig,
    profiles: Option<&std::path::Path>,
    notes: &letibot_provider::openai::Notes,
) -> serde_json::Value {
    let model = pc.model.clone().unwrap_or_else(|| {
        letibot_provider::name::default_model(
            preset,
            profiles,
            &letibot_provider::catalogue::Catalogue::load(),
        )
    });
    let scoped = format!("{}/{model}", preset.name);
    let profile = letibot_provider::keys::model_profile(&model, &scoped, profiles);
    let serde_json::Value::Object(mut sampling) =
        provider_sampling(&serde_json::Value::Object(profile.sampling))
    else {
        return serde_json::json!({});
    };
    let dropped = preset.drop_fixed_sampling(&mut sampling);
    if !dropped.is_empty() {
        notes(
            letibot_provider::openai::Heard::RefusedImages,
            format!(
                "{}/{model}: not sending {} from providers.toml - this door fixes those keys and \
             refuses any other value",
                preset.name,
                dropped.join(" ")
            ),
        );
    }
    serde_json::Value::Object(sampling)
}

/// The sampling the operator configured, as a provider's body fields. The local
/// server's knobs (`top_k`, `seed`, llama.cpp's own names) are not the API's;
/// only what the OpenAI shape carries goes through.
fn provider_sampling(sampling: &serde_json::Value) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    if let Some(obj) = sampling.as_object() {
        for k in [
            "temperature",
            "top_p",
            "seed",
            "max_tokens",
            "presence_penalty",
            "frequency_penalty",
        ] {
            if let Some(v) = obj.get(k) {
                out.insert(k.to_string(), v.clone());
            }
        }
    }
    serde_json::Value::Object(out)
}

/// The parent's ruleset plus a `deny` per tool of a denied class: the tools are not seated either, so this holds if
/// a name reaches the gate anyway, since last rule wins and these are last. The seated schemas by class, plus the
/// well-known names of each class whether seated or not, so a tool registered later is refused by name.
pub(crate) fn downgraded_ruleset(
    parent: &letibot_tools::permission::Ruleset,
    downgrade: &letibot_tools::schema::Downgrade,
    seated: &[letibot_tools::schema::ToolSchema],
) -> letibot_tools::permission::Ruleset {
    use letibot_tools::permission::{Action, Rule};
    use letibot_tools::schema::Access;
    let mut rules = parent.clone();
    if downgrade.is_none() {
        return rules;
    }
    let well_known: &[(Access, &[&str])] = &[
        // `notes` is in the `Write` arm on purpose: a standing note is written to the operator's tree and read into
        // every later session's prompt, which makes it a more persistent write than a file edit, so a subagent denied
        // `write` must not be able to plant one either.
        (Access::Write, &["write", "edit", "exit_plan_mode", "notes"]),
        (Access::Exec, &["bash", "monitor", "job_kill", "lsp"]),
        (
            Access::Network,
            &["web_search", "web_fetch", "forge", "mcp"],
        ),
    ];
    let mut names: Vec<String> = Vec::new();
    for (class, known) in well_known {
        if downgrade.denies(*class) {
            names.extend(known.iter().map(|n| n.to_string()));
        }
    }
    names.extend(
        seated
            .iter()
            .filter(|s| downgrade.denies(s.access))
            .map(|s| s.name.clone()),
    );
    names.sort();
    names.dedup();
    for name in names {
        rules.push(Rule::new(&name, "*", Action::Deny));
    }
    rules
}

/// Opening a session by id brings it back from the archive. The row is cleared at the one door
/// every open takes, so a CLI resume and a head's `ResumeSession` both count. A refusing store is
/// said, or the next listing would archive it again unseen.
pub(crate) fn unarchive_on_open(
    store: Option<&Store>,
    stored: &StoredSession,
    notes: &mut Vec<String>,
) {
    if stored.archived_ms.is_none() {
        return;
    }
    let reason = stored
        .archived_reason
        .as_deref()
        .filter(|r| !r.is_empty())
        .map(|r| format!(" ({r})"))
        .unwrap_or_default();
    match store.map(|s| s.set_archived(&stored.id, false, None)) {
        Some(Ok(renamed)) => notes.push(match renamed {
            None => format!(
                "this session was archived{reason} — opening it by id took it back into the list"
            ),
            // An archived session FREES its name, so one that comes back to a name a live session
            // has taken in the meantime comes back under the counter.
            Some(name) => format!(
                "this session was archived{reason} — opening it by id took it back into the list \
                 as {name:?}, because the name it had is a live session's now"
            ),
        }),
        Some(Err(e)) => notes.push(format!(
            "this session was archived{reason}, and the row could not be cleared ({e}) — it stays \
             out of the listing until an unarchive reaches it"
        )),
        None => notes.push(format!(
            "this session was archived{reason} and this daemon has no store to take it back"
        )),
    }
}

/// A turn given to a session this daemon already holds is a door that never OPENS it, so the row is
/// cleared here: an archive written by another process (`letibot gc`, another daemon's verb) would
/// otherwise have the session working out of sight for as long as it keeps turning. The same rule
/// [`unarchive_on_open`] keeps, off the store alone, so a session the CLI opens and one a head
/// prompts agree about what being used means. Answers the note a head reads, if any.
pub(crate) fn unarchive_on_turn(store: Option<&Store>, id: &str) -> Option<String> {
    let store = store?;
    let row = match store.session(id) {
        Ok(Some(row)) => row,
        // No row is no archive to clear: a session the store has not seen is being created by this
        // very turn, and there is nothing out of sight about it.
        Ok(None) => return None,
        // A row that cannot be read is not a row that says archived - and one this build cannot
        // check is one the next listing would put away unseen, so it is said.
        Err(e) => {
            return Some(format!(
                "this session could not be read from the store ({e}), so whether it was archived \
                 is unknown; it stays as the listing has it"
            ));
        }
    };
    let reason = row.archived_ms.is_some().then(|| {
        row.archived_reason
            .as_deref()
            .filter(|r| !r.is_empty())
            .map(|r| format!(" ({r})"))
            .unwrap_or_default()
    })?;
    match store.set_archived(id, false, None) {
        Ok(renamed) => Some(match renamed {
            None => format!(
                "this session was archived{reason} — a turn is being run in it, so it is back in the list"
            ),
            Some(name) => format!(
                "this session was archived{reason} — a turn is being run in it, so it is back in the \
                 list as {name:?}, because the name it had is a live session's now"
            ),
        }),
        Err(e) => Some(format!(
            "this session was archived{reason}, and the row could not be cleared ({e}) — it works \
             out of sight until an unarchive reaches it"
        )),
    }
}

/// Did this session inherit a whole-host standing from an ancestor? The store records only the SEAT, which is not
/// the same fact for these sessions, so it is read back up the parent chain the row carries. A row the walk cannot
/// read is not an answer and not an error: an unproven standing is the confined one.
fn unconfined_by_inheritance(store: &Store, from: &StoredSession) -> bool {
    // The cap is [`Config::max_subagent_depth`]'s order of magnitude and not its value: the
    // chain is a real parent tree, so this only bounds a cycle a corrupted store could have.
    const MAX_ANCESTORS: usize = 32;
    let mut parent = from.parent_session_id.clone();
    let mut seen = 0usize;
    while let Some(id) = parent {
        seen += 1;
        if seen > MAX_ANCESTORS {
            return false;
        }
        let Ok(Some(row)) = store.session(&id) else {
            return false;
        };
        if row.role.as_deref() == Some(Seat::Leticode.as_str()) {
            return true;
        }
        parent = row.parent_session_id.clone();
    }
    false
}

/// A todo's state or author as the wire spells it: a lowercase word, or the author string itself
/// (`Parent <id>`). Serialised rather than matched, so a fifth author needs no edit here.
fn word<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

#[cfg(test)]
mod unconfined_by_inheritance_tests {
    use super::unconfined_by_inheritance;
    use letibot_tokencore::store::{SessionRecord, Store};

    /// A store holding `rows` - `(id, role, parent)`, in order - and the id of the LAST
    /// one, which is the session the walk is asked about.
    fn chain(tag: &str, rows: &[(&str, Option<&str>, Option<&str>)]) -> (Store, String) {
        let path = std::env::temp_dir().join(format!(
            "letibot-inherit-{tag}-{}-{}.db",
            std::process::id(),
            letibot_sessionlog::registry::now_ms()
        ));
        let store = Store::open(&path).expect("a store");
        for (id, role, parent) in rows {
            store
                .put_session(&SessionRecord {
                    id: (*id).to_string(),
                    title: None,
                    model_id: "a model".into(),
                    dialect_sha: "a dialect".into(),
                    workspace_root: "/tmp".into(),
                    owner: "dead".into(),
                    approvers: Vec::new(),
                    role: role.map(str::to_string),
                    parent_session_id: parent.map(str::to_string),
                })
                .expect("the row");
        }
        let last = rows.last().expect("at least one row").0.to_string();
        (store, last)
    }

    fn stands(store: &Store, id: &str) -> bool {
        let row = store
            .session(id)
            .expect("the store answers")
            .expect("the row is there");
        unconfined_by_inheritance(store, &row)
    }

    /// A subagent's standing is its ancestors', and the row says only the seat: a `coder` child of a leticode
    /// session is unconfined, and so is ITS child, which is what a reopened session has to be given back.
    #[test]
    fn a_coder_child_of_a_leticode_session_stands_where_its_root_stood() {
        let (store, child) = chain(
            "subagent",
            &[
                ("s-root", Some("leticode"), None),
                ("s-root-sub-1", Some("coder"), Some("s-root")),
            ],
        );
        assert!(
            stands(&store, &child),
            "a coder child of leticode is unconfined"
        );
        let (store, grandchild) = chain(
            "grandchild",
            &[
                ("s-root", Some("leticode"), None),
                ("s-root-sub-1", Some("coder"), Some("s-root")),
                ("s-root-sub-1-sub-2", Some("coder"), Some("s-root-sub-1")),
            ],
        );
        assert!(
            stands(&store, &grandchild),
            "the standing travels the whole chain, not one level"
        );
    }

    /// A coder session's child stays confined, which is the other half of the rule the
    /// spawn applies (see `Config::unconfined`): its parent is, so it is.
    #[test]
    fn a_child_of_a_coder_session_stays_confined() {
        let (store, child) = chain(
            "confined",
            &[
                ("s-root", Some("coder"), None),
                ("s-root-sub-1", Some("coder"), Some("s-root")),
            ],
        );
        assert!(!stands(&store, &child));
    }

    /// A chain the store cannot answer for is not an answer. An ancestor whose row is
    /// gone leaves the standing unproven, and unproven is confined - the state every
    /// session that predates this had, and not a reason to refuse an open.
    #[test]
    fn an_ancestor_the_store_does_not_hold_is_not_unconfined() {
        let (store, child) = chain(
            "orphan",
            &[(
                "s-root-sub-1",
                Some("coder"),
                Some("s-a-parent-that-is-gone"),
            )],
        );
        assert!(!stands(&store, &child));
    }
}

/// The role a seat resolves to, with `bash` removed when it was not asked for: a SESSION decision, since `m2_runner`
/// is nine tools and a session that took eight is still that role. Dropping the name is the only way to seat a runner
/// without a shell, since leaving it in would put `bash` in the prompt.
pub(crate) fn role_for(cfg: &Config) -> Role {
    role_for_seat(cfg.seat, cfg)
}

/// The same table, reached from a seat the store named rather than from `cfg`. `cfg` is still needed for `allow_bash`,
/// which is a daemon-wide flag and deliberately not per session: a shell is not the session's to record.
pub(crate) fn role_for_seat(seat: Seat, cfg: &Config) -> Role {
    let mut r = base_role_for_seat(seat, cfg);
    // A role profile narrows the seat's own table only, never the universal doors added below. The
    // parent's table is a second ceiling, so a profile cannot hand a child a tool its parent lacks.
    if let Some(profile) = cfg.seat_overlay.as_ref().and_then(|o| o.profile.as_ref()) {
        let ceiling = cfg
            .seat_overlay
            .as_ref()
            .and_then(|o| o.parent_tools.as_deref());
        r.tools = profile.narrow(&r.tools, ceiling);
        if r.max_tools > r.tools.len() {
            r.max_tools = r.tools.len();
        }
    }
    // The model's own verbs on its own session, on every seat that runs a conversation, children
    // included. Native, so no seat lacks them: a session told its prompt moved needs a verb to act.
    if !matches!(seat, Seat::Runner | Seat::NotesKeeper) {
        for verb in letibot_plugin::command::SELF_VERBS {
            r.tools.push((*verb).to_string());
        }
        r.max_tools += letibot_plugin::command::SELF_VERBS.len();
    }
    // `host`: the one door back to this machine from a seat whose commands run in a VM. Registered
    // only for a VM placement, so the role and the registry agree; a host seat needs no door home.
    if cfg.in_a_guest()
        && cfg.allow_bash
        && !matches!(seat, Seat::Runner | Seat::NotesKeeper)
        && r.tools.iter().any(|t| t == "bash")
    {
        r.tools
            .push(letibot_tools::builtins::host::HOST_TOOL.into());
        r.max_tools += 1;
    }
    // `sync_out`: the other door out of a VM seat, and a narrower one - it runs no command on this
    // box, it carries the session's own branch into the host worktree the copy was cut from, so a
    // check there can judge commits the VM is still holding. Seated with the tools that MAKE
    // commits: a seat that can neither shell nor write has nothing of its own to carry out.
    if cfg.in_a_guest()
        && cfg.allow_bash
        && !matches!(seat, Seat::Runner | Seat::NotesKeeper)
        && r.tools.iter().any(|t| t == "bash" || t == "write")
    {
        r.tools
            .push(letibot_tools::builtins::sync_out::SYNC_OUT_TOOL.into());
        r.max_tools += 1;
    }
    // `web_search` is seated only when something is behind it, and a subagent inherits that. Conditional because a
    // tool schema is prompt bytes, so seating it unconditionally would re-prefill every stored conversation to add a
    // tool that refuses. A reviewer reads the references, so the gatekeeper seats the two web tools.
    if cfg.web_search.is_some() && !matches!(seat, Seat::Runner | Seat::NotesKeeper) {
        r.tools.push("web_search".into());
        r.max_tools += 1;
    }
    // `web_fetch` seats on the same rule as `web_search`: only when
    // something is behind it, so a session started without `--web-fetch` is
    // byte-identical to one from before the flag existed.
    if cfg.web_fetch && !matches!(seat, Seat::Runner | Seat::NotesKeeper) {
        r.tools.push("web_fetch".into());
        r.max_tools += 1;
    }
    // The MCP doors seat on the same rule: only with a server configured, so a session without
    // `[mcp]` keeps its prefix. A reviewer does not get them.
    if crate::mcp::configured(&crate::mcp::servers(cfg).0)
        && !matches!(seat, Seat::Runner | Seat::NotesKeeper | Seat::Gatekeeper)
    {
        for door in [
            letibot_tools::builtins::external::mcp::SEARCH,
            letibot_tools::builtins::external::mcp::CALL,
        ] {
            r.tools.push(door.into());
        }
        r.max_tools += 2;
    }
    r
}

/// The shell, and only the shell, leaves a role that was refused one. **The job verbs stay**: they
/// read and shape output a no-shell seat may still be shown (its own from an earlier open, a
/// child's), and `crates/harnessd/tests/wired.rs`
/// (`the_runner_role_does_not_seat_bash_without_its_own_flag`) holds that they belong on a runner
/// with no `--bash` - which is also what keeps `has_exec_tools` true, so the gate is consulted
/// instead of the session counting as unattended.
pub(crate) fn strip_the_shell(r: &mut Role) {
    r.tools.retain(|t| t != "bash");
}

pub(crate) fn base_role_for_seat(seat: Seat, cfg: &Config) -> Role {
    // The review queue's own session is nobody's seat at a keyboard: its prompt prescribes reading
    // and correcting the reviewers the queue's clock starts, so it holds `task_result` and
    // `task_message` and neither a child of its own nor a shell. By id, because its seat is default.
    if crate::sessions::gatekeeper::is_the_queue_session(cfg) {
        return roles::review_queue();
    }
    match seat {
        Seat::Orchestrator => roles::m1_orchestrator(),
        Seat::Planner => roles::planner(),
        Seat::Researcher => roles::m3_researcher(),
        Seat::Coder => {
            let mut r = roles::m2_coder();
            // Same rule as the runner below: the role lists `bash`, the flag seats it. The job
            // verbs stay without it - they read and shape output, and `wired.rs` pins that for the
            // runner; a seat that can start nothing still may be shown a job.
            if !cfg.allow_bash {
                strip_the_shell(&mut r);
            }
            r
        }
        Seat::Runner => {
            let mut r = roles::m2_runner();
            if !cfg.allow_bash {
                // The shell goes, the job verbs stay: `wired.rs`
                // (`the_runner_role_does_not_seat_bash_without_its_own_flag`) is that decision.
                strip_the_shell(&mut r);
            }
            r
        }
        // The reviewer: read-only by construction, `bash` only behind the daemon's flag  -
        // without it the gatekeeper reads the files and cannot diff, and says so in its verdict.
        Seat::Gatekeeper => {
            let mut r = roles::gatekeeper();
            if !cfg.allow_bash {
                strip_the_shell(&mut r);
            }
            r
        }
        // The notes keeper: the read tools and `notes`, and no exec path at all, so there is no flag to strip. A repair
        // goes through `notes`, the one writer that keeps a note a note, and nothing on this seat can touch code.
        Seat::NotesKeeper => roles::notes_keeper(),
        Seat::Shadow => roles::shadow(),
        Seat::Leticode => {
            let mut r = roles::leticode();
            if !cfg.allow_bash {
                // The whole exec surface is behind the flag: `bash` and the job verbs it feeds, `monitor`, and `fanout`
                // and `scenario`, which start commands on other machines. A session with no shell has nothing to wait on and
                // nothing it may start elsewhere either.
                r.tools.retain(|t| {
                    !matches!(
                        t.as_str(),
                        "bash"
                            | "job_list"
                            | "job_output"
                            | "job_wait"
                            | "job_extend"
                            | "job_kill"
                            | "job_resume"
                            | "monitor"
                            | "pkill"
                            | "ps"
                            | "screen"
                            | "fanout"
                            | "scenario"
                    )
                });
            }
            r
        }
    }
}

/// Where layer A is standing, and what this daemon can claim about it: the pin is honest only where the spawn
/// `env_clear()`s and filters `BASH_ENV` and its three companions, which `HostProcesses` does. A seat with no exec
/// backend spawns no shell, so `Unknown` stays and a bare command is unresolved. The root and `$HOME` are filled in.
pub fn scratch_dir() -> std::path::PathBuf {
    // The head's own rule, applied to the daemon's half: a world-readable name in `temp_dir()` would not do, as
    // it holds what the jobs write and the model read. `$XDG_RUNTIME_DIR` is per-user, 0700 and tmpfs, and the fallback
    // creates its directory at 0700. Still per daemon process, so the one place that cleans it up can find it.
    let pid = std::process::id();
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) => std::path::PathBuf::from(d)
            .join("letibot")
            .join(format!("scratch-{pid}")),
        None => std::env::temp_dir()
            .join(format!("letibot-{}", unsafe { libc::getuid() }))
            .join(format!("scratch-{pid}")),
    }
}

/// What a confined session's view holds beyond its project: the operator's `--grant-ro` paths and the merge queue's
/// landing tree, READ-ONLY, since the next gate runs in it, and created empty so the bind has something to bind. The
/// build cache is the main tree's `target/` for an UNCONFINED child only, since the bwrap view does not hold it.
pub fn worktree_build_env(
    placement: &letibot_tools::builtins::task::WorktreePlacement,
) -> Option<(String, String)> {
    if placement.main_tree {
        return None;
    }
    let common = git_in(
        &placement.path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok()?;
    let main = std::path::Path::new(common.trim()).parent()?;
    Some((
        "CARGO_TARGET_DIR".to_string(),
        main.join("target").display().to_string(),
    ))
}

pub fn confined_grants(
    cfg: &Config,
    landing_root: Option<&std::path::Path>,
) -> Vec<letibot_tools::exec::confine::Grant> {
    use letibot_tools::exec::confine::Grant;
    let mut out: Vec<Grant> = Vec::new();
    // A child reads its repository's MAIN checkout, always: the tree it was cut from is the
    // canonical source. FIRST, because a renderer applies mounts in order — the writable bind of
    // `<main>/.git` below has to land ON TOP of this read-only one or `git commit` breaks.
    let level = match &cfg.perimeter {
        Some(p) => p.level,
        None => letibot_tools::exec::seat::Level::of(cfg.parent_session_id.as_deref()),
    };
    if let Some(g) = crate::perimeter::main_checkout_grant(level, &cfg.workspace) {
        out.push(g);
    }
    out.extend(cfg.grants_ro.iter().map(|p| Grant::ReadOnly {
        path: p.clone(),
        why: "granted on the command line with --grant-ro".into(),
    }));
    // A landing tree per repository of the workspace - one, or each of a one-org project
    // folder's, since the queue serves every one of them there.
    let landings: Vec<PathBuf> = landing_root
        .map(|root| {
            crate::mergequeue::git::guard_not_real(root);
            crate::mergequeue::git::repos_of_workspace(&cfg.workspace)
                .iter()
                .map(|repo| crate::mergequeue::git::landing_dir_in(root, repo))
                .filter(|dir| std::fs::create_dir_all(dir).is_ok())
                .collect()
        })
        .unwrap_or_default();
    for dir in landings {
        if out.iter().any(|g| g.path() == dir) {
            continue;
        }
        out.push(Grant::ReadOnly {
            path: dir,
            why: "the merge queue's landing tree for this repository, where its gate runs: \
                  readable so the gate's evidence can be inspected, never writable"
                .into(),
        });
    }
    for g in letibot_tools::exec::seat::worktree_git_grants(&cfg.workspace) {
        if !out.iter().any(|h| h.path() == g.path()) {
            out.push(g);
        }
    }
    for (path, writable, why) in &cfg.kept_views {
        out.retain(|g| g.path() != path.as_path() || !*writable);
        if out.iter().any(|g| g.path() == path.as_path()) {
            continue;
        }
        out.push(match writable {
            true => Grant::ReadWrite {
                path: path.clone(),
                why: why.clone(),
            },
            false => Grant::ReadOnly {
                path: path.clone(),
                why: why.clone(),
            },
        });
    }
    out
}

/// The view the prompt states, taken from the boundary the backend measured and never from a
/// canned sentence: a session that lost its confinement is told nothing about a view.
pub(crate) fn view_brief(boundary: Option<&letibot_tools::exec::Boundary>) -> Option<String> {
    boundary.map(|b| b.model_brief())
}

/// What the prompt says when there is no boundary at all, which is a measured fact and not a
/// silence: a session whose tools run on this host with nothing in front of them.
pub(crate) fn whole_host_brief() -> String {
    "There is NO boundary on this session: it is not confined to the workspace. A command here \
     runs as this user over this whole host, so every file they can read (their home, their keys, \
     other projects) is readable and their processes are reachable. The FILE TOOLS are held to \
     this session's perimeter instead: a credential store, letibot's own store and every path a \
     `[boundary] hide` or a `[perimeter.<name>] hide` names are refused to them, naming the key, \
     and beyond that they reach what the perimeter's level allows - the machine for a top-level \
     session; for a child its own tree, the toolchain, and the main checkout of the repository \
     that worktree belongs to, that one read-only. Nothing refuses a path outside the \
     workspace, so one is somebody's property and not absent. The gate decides each call on what \
     it does, and that is not a boundary."
        .to_string()
}

pub fn surroundings_for(cfg: &Config) -> letibot_tools::Surroundings {
    // WHICH MACHINE the tools run on decides what a path means. In a VM the filesystem is the
    // guest's: nothing of this box's is on it but the cargo sources a VM binds read-only, `~` is
    // the guest's home, and the store table has nothing to say - see `Surroundings::guest`. The
    // placement is what chose the backend, so this is read from it and from nowhere else.
    let mut env = if cfg.placement.is_vm() {
        letibot_tools::Surroundings::in_a_guest(cfg.workspace.display().to_string())
    } else {
        letibot_tools::Surroundings::from_env(cfg.workspace.display().to_string())
            .with_known_hosts()
    };
    // The operator's own fleet: `ssh <host> '<read>'` to a machine declared in `hosts.toml` is a
    // read this session was given, not a use of the key to ask about. Both branches, because a
    // child in a guest VM asks the host to run the command and the host's table is the one that
    // knows the fleet. A box with no file declares no hosts, and keeps every ask.
    env = env.with_fleet_hosts();
    // The gate places a path by region, and the scratch is its own region - see
    // `Region::Scratch`. Without this it reads as shared `/tmp`, and destruction
    // there is an ask. A guest has the host's scratch path in no sense at all.
    if !env.guest {
        env.scratch = Some(scratch_dir().display().to_string());
    }
    // The shell is pinned whenever the backend can start a process: both the confined and the unconfined backend spawn
    // through `HostProcesses`, which `env_clear`s and fixes `PATH`, so a bare command resolves through a pinned PATH and
    // the `Unknown` that refused `echo` was the wrong claim for an unconfined seat.
    let may_exec = !cfg.downgrade.denies(letibot_tools::schema::Access::Exec);
    let pinned = (cfg.seat.needs_exec_backend() || (cfg.unconfined && cfg.allow_bash)) && may_exec;
    if pinned {
        env = env.with_pinned_shell(
            "the exec backend spawns /bin/sh -c, non-interactive, with the \
             environment cleared before its own pairs; PATH is the one fixed at \
             seat time and BASH_ENV, ENV, SHELLOPTS, BASHOPTS are never set",
        );
    }
    // The environment every command gets, read from the same places `spawn` reads, so nothing is inferred from command text.
    // `Host` only where the command runs in this process's view (a VM, remote host or confined session is another disk),
    // since only then does this process compose the environment.
    let on_this_box = matches!(
        cfg.placement,
        letibot_tools::builtins::task::Placement::Host
    );
    if pinned && on_this_box {
        let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
        let mut pairs: Vec<(String, String)> = vec![("PATH".to_string(), path.clone())];
        if let Some(home) = &env.home {
            pairs.push(("HOME".to_string(), home.clone()));
        }
        pairs.extend(cfg.build_env.iter().cloned());
        // And the keep-list a boundary passes through: `KEEP_ENV` is what a bwrap'd command keeps from THIS process, so
        // those values are what it really starts with.
        for name in letibot_tools::exec::confine::KEEP_ENV {
            if *name == "PATH" {
                continue;
            }
            if let Ok(value) = std::env::var(name) {
                pairs.push(((*name).to_string(), value));
            }
        }
        // The user-bus pair, for the same session the spawn hands it to (the open
        // path gates it on the same test), so the seed stays true by construction — and
        // says nothing of a child, which is given neither. `seeded` drops the bus ADDRESS
        // itself: `unix:path=…` carries an `=` and the one-plain-word grammar holds no such
        // value, so the reading names the runtime dir and the address travels only in the
        // spawn's own pairs.
        if cfg.parent_session_id.is_none() {
            pairs.extend(
                letibot_tools::exec::confine::user_bus_env()
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v)),
            );
        }
        env.session = letibot_tools::intent::env::SessionEnv::seeded(pairs);
        env.shell_path = Some(path);
        if !cfg.seat.needs_exec_backend() {
            env.programs = letibot_tools::intent::ProgramLookup::Host;
        }
    }
    env
}

pub(crate) fn build_spiller(cfg: &Config) -> Result<letibot_tools::Spiller, HarnessError> {
    use letibot_tools::{MemoryStore, Spiller};
    let budget: Box<dyn letibot_tools::InlineBudget> = Box::new(cfg.output_cap());
    // One store per project, not per session: a spill outlives the session's daemon and its
    // archive, and only the project's budget evicts it.
    let store: Box<dyn letibot_tools::SpillStore> = match (cfg.spill_dir(), &cfg.spill_storage) {
        (Some(dir), crate::config::SpillStorage::Dir(root)) => {
            if let Some(spills) = &cfg.spill_roots
                && let Err(e) = letibot_tools::spill::record_root(spills, root)
            {
                eprintln!("letibot: spill root {root:?} not recorded for `letibot holds`: {e}");
            }
            // New spills are blobs; the project directory is only read, for a 16-hex hash an
            // older row names.
            let mut legacy = letibot_tools::spill::DirStore::new(dir, cfg.spill_budget());
            if let Some(old) = cfg.legacy_spill_dir() {
                legacy = legacy.with_legacy(old);
            }
            let blob_dir = crate::config::blob_dir_of(root);
            // A request reads a picture's bytes back by id; this store may not be the data dir's.
            letibot_transcript::blob::register_root(&blob_dir);
            let blobs = letibot_blob::Store::open(blob_dir);
            Box::new(
                letibot_tools::spill::BlobSpill::new(blobs)
                    .with_legacy(legacy)
                    .with_session(&cfg.session_id),
            )
        }
        _ => Box::new(MemoryStore::new()),
    };
    Ok(Spiller::new(budget, store))
}

#[cfg(test)]
mod prefix_fingerprint_tests {
    use super::{
        Seat, StablePrefix, notes_fingerprint, pins_fingerprint, prefix_fingerprint, seated_at,
    };

    fn prefix(system: &str, tools: &[&str]) -> StablePrefix {
        StablePrefix {
            system: system.to_string(),
            tools_json: tools.iter().map(|t| (*t).to_string()).collect(),
        }
    }

    /// The three inputs are all in the address, and the one that must not be is not. Each assertion is a different way
    /// the comparison could be wrong: a seat ignored, an instruction ignored, a schema ignored, or a note counted that
    /// would report every session stale the moment anybody wrote one.
    #[test]
    fn the_frozen_three_are_in_the_address_and_the_live_one_is_not() {
        let one = prefix("instructions", &["{\"name\":\"read\"}"]);
        let other_system = prefix("instructions, edited", &["{\"name\":\"read\"}"]);
        let other_tools = prefix(
            "instructions",
            &["{\"name\":\"read\"}", "{\"name\":\"bash\"}"],
        );
        assert_eq!(
            prefix_fingerprint(Seat::Coder, &one),
            prefix_fingerprint(Seat::Coder, &one),
            "the same prefix hashes the same, or nothing downstream can compare"
        );
        assert_ne!(
            prefix_fingerprint(Seat::Coder, &one),
            prefix_fingerprint(Seat::Runner, &one),
            "the seat is part of what a session was seated with"
        );
        assert_ne!(
            prefix_fingerprint(Seat::Coder, &one),
            prefix_fingerprint(Seat::Coder, &other_system),
            "the instructions are"
        );
        assert_ne!(
            prefix_fingerprint(Seat::Coder, &one),
            prefix_fingerprint(Seat::Coder, &other_tools),
            "the tool schemas are"
        );

        // And a schema that GREW moves it with the list unchanged - `todo_write`'s
        // `target`, which is the case this whole feature was written for and the one an
        // added/gone comparison of tool NAMES cannot see.
        let before = prefix(
            "instructions",
            &["{\"name\":\"todo_write\",\"parameters\":[]}"],
        );
        let after = prefix(
            "instructions",
            &["{\"name\":\"todo_write\",\"parameters\":[{\"name\":\"target\"}]}"],
        );
        assert_ne!(
            prefix_fingerprint(Seat::Coder, &before),
            prefix_fingerprint(Seat::Coder, &after),
            "a grown schema is a changed prompt, and the names are identical"
        );

        // The standing-notes section, by its own markers, is stripped before hashing  -
        // see `standing_notes::replace`, which is what does the stripping.
        let with_a = prefix(
            "instructions\n\n[standing-notes-begin]\nnote one\n[standing-notes-end]",
            &["{\"name\":\"read\"}"],
        );
        let with_b = prefix(
            "instructions\n\n[standing-notes-begin]\nnote two\n[standing-notes-end]",
            &["{\"name\":\"read\"}"],
        );
        assert_eq!(
            prefix_fingerprint(Seat::Coder, &with_a),
            prefix_fingerprint(Seat::Coder, &with_b),
            "the notes are re-read at every base rebuild; counting them would make every \
             session stale on every note"
        );
        assert_eq!(
            prefix_fingerprint(Seat::Coder, &with_a),
            prefix_fingerprint(
                Seat::Coder,
                &prefix("instructions", &["{\"name\":\"read\"}"])
            ),
            "and stripping them leaves exactly the composed prompt"
        );
    }

    /// The pins are the pinned rows and the unanswered pins, not the notes or the counts.
    #[test]
    fn the_pin_fingerprint_reads_the_pinned_rows_only() {
        let notes = |body: &str| {
            prefix(
                &format!("instructions\n\n[standing-notes-begin]\n{body}\n[standing-notes-end]"),
                &["{\"name\":\"read\"}"],
            )
        };
        let skills = |count: &str, rows: &str| {
            format!("### skills — {count}; `skill` loads a body\n{rows}… and 3 more\n")
        };
        let a = notes(&format!(
            "note one\n\n{}",
            skills("1 pinned of 4", "- x  [box]  d\n")
        ));
        let b = notes(&format!(
            "note two\n\n{}",
            skills("1 pinned of 5", "- x  [box]  d\n")
        ));
        let c = notes(&format!(
            "note one\n\n{}",
            skills("1 pinned of 4", "- y  [box]  d\n")
        ));
        let d = notes(&format!(
            "note one\n\n{}",
            skills("0 pinned of 4", "pinned `x` names no skill on this box\n")
        ));
        assert_eq!(
            pins_fingerprint(&a),
            pins_fingerprint(&b),
            "a note or a count is no pin"
        );
        assert_ne!(
            pins_fingerprint(&a),
            pins_fingerprint(&c),
            "another pinned row is"
        );
        assert_ne!(
            pins_fingerprint(&a),
            pins_fingerprint(&d),
            "and so is a pin nothing answers"
        );
        assert_ne!(
            notes_fingerprint(&a),
            notes_fingerprint(&b),
            "the notes hash sees the note"
        );
    }

    /// The seated time is a time, and a missing clock is not the epoch: `0` is nobody recorded when, and a sentence
    /// reading seated 01-01 00:00 about a session nobody dated is the class of lie the notice exists to avoid.
    #[test]
    fn an_unrecorded_time_is_said_and_a_recorded_one_is_the_launchers_spelling() {
        assert_eq!(seated_at(0), "an unrecorded time");
        assert_eq!(seated_at(-1), "an unrecorded time");
        // 2026-10-08 21:14 UTC is 2026-10-08 in every zone this runs in except a +3h one
        // crossing midnight - so the assertion is the SHAPE, which is what the launcher's
        // `%m-%d %H:%M` fixes, and not a zone's arithmetic.
        let said = seated_at(1_791_500_040_000);
        assert_eq!(said.len(), 11, "{said}");
        assert!(
            said.chars().enumerate().all(|(i, c)| match i {
                2 => c == '-',
                5 => c == ' ',
                8 => c == ':',
                _ => c.is_ascii_digit(),
            }),
            "`MM-DD HH:MM`, the launcher's own spelling: {said}"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod mac_default_seat_tests {
    use super::*;

    fn checkout() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("letibot-macseat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a checkout");
        dir.canonicalize().expect("a checkout path")
    }

    fn placed(allow_bash: bool) -> (Placed, bool) {
        placed_in(allow_bash, None)
    }

    fn placed_in(allow_bash: bool, mode: Option<letibot_tools::mode::Mode>) -> (Placed, bool) {
        let dir = checkout();
        let mut cfg = Config::for_this_box(&dir);
        if let Some(m) = mode {
            cfg.mode = m;
        }
        cfg.seat = Seat::Leticode;
        cfg.unconfined = true;
        cfg.allow_bash = allow_bash;
        cfg.session_id = format!("mac-seat-{allow_bash}");
        let hub = Hub::new(&cfg.session_id);
        let head = hub
            .attach("h", "tui", letibot_sessionlog::protocol::Caps::default(), 0)
            .head_id;
        let registry = letibot_sessionlog::registry::Registry::new();
        let p = Harness::place_the_tools(&mut cfg, &hub, &registry).expect("places");
        hub.close();
        let warned = match hub.next_batch(&head, 256) {
            letibot_sessionlog::hub::Delivery::Events(b) => b.events().iter().any(|e| {
                matches!(&e.event, SessionEvent::Warning { code, .. } if code == BOUNDARY_ABSENT)
            }),
            _ => false,
        };
        (p, warned)
    }

    fn probe_works() -> bool {
        let view = letibot_tools::exec::confine::ViewSpec::project_only(checkout());
        letibot_tools::exec::confine::probe(view, letibot_tools::exec::confine::Egress::Denied)
            .is_ok()
    }

    #[test]
    fn the_default_seat_with_bash_runs_inside_the_seatbelt_boundary() {
        if !probe_works() {
            return letibot_tokencore::apparatus::absent("a seatbelt boundary the probe accepts");
        }
        let (p, warned) = placed(true);
        assert!(p.confined, "no boundary: {}", p.described);
        assert!(p.backend.boundary().is_some());
        assert!(!warned, "a boundary was built and still warned");
    }

    #[test]
    fn its_commands_write_the_checkout_and_are_refused_outside_it() {
        if !probe_works() {
            return letibot_tokencore::apparatus::absent("a seatbelt boundary the probe accepts");
        }
        let (p, _) = placed(true);
        let dir = checkout();
        let outside =
            std::env::temp_dir().join(format!("letibot-macseat-out-{}", std::process::id()));
        std::fs::create_dir_all(&outside).expect("a directory outside the checkout");
        let run = |script: String| {
            p.backend
                .run(&letibot_tools::backend::Command {
                    argv: vec!["/bin/sh".into(), "-c".into(), script],
                    cwd: String::new(),
                    env: Vec::new(),
                })
                .expect("the backend runs a command")
                .exit
        };
        assert_eq!(run("touch inside.txt".to_string()), 0);
        assert!(dir.join("inside.txt").exists());
        assert_ne!(run(format!("touch '{}/outside.txt'", outside.display())), 0);
        assert!(!outside.join("outside.txt").exists());
    }

    #[test]
    fn the_seat_gets_the_network_when_its_mode_seats_network_calls_and_not_otherwise() {
        if !probe_works() {
            return letibot_tokencore::apparatus::absent("a seatbelt boundary the probe accepts");
        }
        use letibot_tools::mode::Mode;
        let egress = |m: Mode| {
            placed_in(true, Some(m))
                .0
                .backend
                .boundary()
                .expect("a boundary")
                .egress
        };
        assert!(egress(Mode::WRITES_ALLOWED).allowed(), "writes-allowed");
        assert!(!egress(Mode::READ_ONLY).allowed(), "read-only");
    }

    #[test]
    fn a_grant_into_the_view_keeps_the_sessions_network() {
        if !probe_works() {
            return letibot_tokencore::apparatus::absent("a seatbelt boundary the probe accepts");
        }
        let (p, _) = placed_in(true, Some(letibot_tools::mode::Mode::WRITES_ALLOWED));
        let extra = std::env::temp_dir().join(format!("letibot-macseat-g-{}", std::process::id()));
        std::fs::create_dir_all(&extra).expect("a directory to grant");
        p.backend
            .grant_into_view(&extra.canonicalize().expect("path"), false, "test")
            .expect("the grant takes");
        assert!(p.backend.boundary().expect("a boundary").egress.allowed());
    }

    #[test]
    fn the_model_is_told_the_in_view_scratch_and_not_the_daemons_root() {
        if !probe_works() {
            return letibot_tokencore::apparatus::absent("a seatbelt boundary the probe accepts");
        }
        let dir = checkout();
        let mut cfg = Config::for_this_box(&dir);
        cfg.seat = Seat::Leticode;
        cfg.unconfined = true;
        cfg.allow_bash = true;
        cfg.session_id = "mac-scratch".into();
        let hub = Hub::new(&cfg.session_id);
        let registry = letibot_sessionlog::registry::Registry::new();
        let p = Harness::place_the_tools(&mut cfg, &hub, &registry).expect("places");
        let told = cfg.model_scratch();
        assert_ne!(told, scratch_dir());
        assert!(told.starts_with(scratch_dir()));
        let run = p
            .backend
            .run(&letibot_tools::backend::Command {
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    format!("echo x > '{}/m.txt'", told.display()),
                ],
                cwd: String::new(),
                env: Vec::new(),
            })
            .expect("runs");
        assert_eq!(run.exit, 0, "the scratch the model is told is writable");
        let root_write = p
            .backend
            .run(&letibot_tools::backend::Command {
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    format!("echo x > '{}/m.txt'", scratch_dir().display()),
                ],
                cwd: String::new(),
                env: Vec::new(),
            })
            .expect("runs");
        assert_ne!(
            root_write.exit, 0,
            "the daemon's scratch root stays outside"
        );
    }

    #[test]
    fn the_default_seat_without_bash_asks_for_no_boundary() {
        let (p, _) = placed(false);
        assert!(!p.confined);
    }
}

#[cfg(test)]
mod embedder_warning_tests {
    use super::*;
    use letibot_sessionlog::event::SessionEvent;

    fn codes(hub: &Hub) -> Vec<(String, String)> {
        hub.retained()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::Warning { code, detail, .. } => Some((code.clone(), detail.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_failed_embedder_and_a_first_fetch_are_warnings_on_the_hub() {
        let base = std::env::temp_dir().join(format!("embedder-warn-{}", std::process::id()));
        std::fs::create_dir_all(&base).expect("a scratch dir");
        let cfg = Config::for_this_box(&base);

        let quiet = Hub::new("s-quiet");
        Harness::say_the_embedder(&quiet, &cfg);
        assert!(codes(&quiet).is_empty(), "no section, nothing to say");

        cfg.embedder
            .set_fault("fetching model.safetensors: boom".to_string());
        cfg.embedder
            .set_fetch_note("fetching the embeddings model (87 MiB)".to_string());
        let hub = Hub::new("s-fault");
        Harness::say_the_embedder(&hub, &cfg);
        let got = codes(&hub);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0].0, "embedder_fetching");
        assert_eq!(got[1].0, "embedder_unavailable");
        assert!(got[1].1.contains("boom"), "{got:?}");
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod no_boundary_tests {
    use super::*;

    /// A `leticode` seat asks for no boundary, and this session seats no shell for a wide one to
    /// go in front of. The session must not read as confined because nobody said otherwise: the
    /// head gets a warning and the prompt gets the whole-host sentence.
    #[test]
    fn a_session_with_no_boundary_says_so_on_the_hub_and_in_its_brief() {
        let dir = std::env::temp_dir().join(format!("letibot-noboundary-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a fixture workspace");
        let mut cfg = Config::for_this_box(&dir);
        cfg.seat = Seat::Leticode;
        // The whole-host arm a `leticode` seat takes: no shell, so the test needs no cgroup, and
        // the file tools still reach every path this user can.
        cfg.unconfined = true;
        cfg.allow_bash = false;
        cfg.session_id = "no-boundary-test".into();
        let hub = Hub::new(&cfg.session_id);
        let head = hub
            .attach("h", "tui", letibot_sessionlog::protocol::Caps::default(), 0)
            .head_id;
        let registry = letibot_sessionlog::registry::Registry::new();
        let placed =
            Harness::place_the_tools(&mut cfg, &hub, &registry).expect("an unconfined session");
        let warned = match hub.next_batch(&head, 256) {
            letibot_sessionlog::hub::Delivery::Events(b) => b.events().iter().any(|e| {
                matches!(&e.event, SessionEvent::Warning { code, .. } if code == UNCONFINED_SESSION)
            }),
            _ => false,
        };
        hub.close();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(
            placed.whole_host,
            "the whole-host arm must say it is one: {}",
            placed.described
        );
        assert!(
            placed.backend.boundary().is_none(),
            "nothing bounds a whole-host backend"
        );
        assert!(warned, "the head was told nothing about it");
        let brief = whole_host_brief();
        assert!(brief.contains("NO boundary"), "{brief}");
        assert!(brief.contains("not confined"), "{brief}");
        // And the view a confined session would state is still absent, so the two cannot read
        // alike: `whole_host_brief` is chosen by the flag and not by a missing boundary.
        assert_eq!(view_brief(None), None);
    }

    /// A session with no shell still holds its file tools to its `[perimeter.<name>]` table: the
    /// credential stores and letibot's store are refused in a command's sentence, a `[perimeter]
    /// hide` names its key, and the workspace is untouched.
    #[test]
    fn a_session_with_no_shell_has_its_file_tools_held_to_its_perimeter() {
        use letibot_tools::exec::boundary::{Entry, Origin};
        use letibot_tools::exec::perimeter::Perimeter;
        use letibot_tools::exec::seat::Level;
        // The test reads `$HOME` and so does the backend it places: held still, or a test that
        // moves it between the two reads fences another home than the one asserted.
        let _env = letibot_testenv::EnvGuard::lock();
        let dir = std::env::temp_dir().join(format!("letibot-noshell-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a fixture workspace");
        std::fs::write(dir.join("main.rs"), "fn main() {}\n").expect("a source file");
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let hidden = home.join("dataset-of-the-operator");
        let mut p = Perimeter::default_for(Level::Wide);
        p.hide.push(Entry {
            value: hidden.display().to_string(),
            from: Origin {
                file: home.join(".config/letibot/leticode.toml"),
                line: 7,
                user: true,
            },
        });

        let mut cfg = Config::for_this_box(&dir);
        cfg.seat = Seat::Leticode;
        cfg.unconfined = true;
        cfg.allow_bash = false;
        cfg.session_id = "noshell-fence".into();
        cfg.perimeter = Some(std::sync::Arc::new(p));
        let hub = Hub::new(&cfg.session_id);
        let registry = letibot_sessionlog::registry::Registry::new();
        let placed =
            Harness::place_the_tools(&mut cfg, &hub, &registry).expect("an unconfined session");
        hub.close();
        let _ = std::fs::remove_dir_all(&dir);

        let backend = &placed.backend;
        assert!(
            backend.boundary().is_none(),
            "nothing confines a seat that runs no command: {}",
            placed.described
        );
        // A credential store: the never-grant sentence, and no key is offered for it.
        let why = backend
            .file_refusal(&home.join(".ssh/id_ed25519").display().to_string())
            .expect("a credential store is refused to a file tool");
        assert!(why.contains("`~/.ssh` is never granted"), "{why}");
        assert!(!why.contains("grants_ro"), "no key reaches it: {why}");
        // A `[perimeter.top-level] hide`: refused, naming the table that wrote it and the line.
        let why = backend
            .file_refusal(&hidden.join("x.parquet").display().to_string())
            .expect("a perimeter's hide is refused to a file tool");
        assert!(
            why.contains("`[perimeter.top-level] hide`") && why.contains("leticode.toml:7"),
            "{why}"
        );
        // The row's own example: the letibot store was reachable to these tools through `/`.
        let store = crate::mergequeue::git::letibot_data_dir().expect("a data dir");
        let why = backend
            .file_refusal(&store.join("sessions.db").display().to_string())
            .or_else(|| backend.file_refusal(&store.join("keys/k").display().to_string()))
            .expect("the store is refused to a file tool");
        assert!(why.contains("the letibot store"), "{why}");
        // And nothing else is: the whole host is readable, which is what its commands have.
        assert_eq!(
            backend.file_refusal(&home.join("notes.txt").display().to_string()),
            None,
            "a wide perimeter reaches the rest of the machine"
        );
    }

    /// A grant made in a session covers its subagents: the record is made once, at the session's
    /// open, and a child's config is the parent's (`children.rs` spreads `..self.base.clone()`),
    /// so five siblings ask one question once rather than five times.
    #[test]
    fn a_child_is_built_with_its_parents_view_grants() {
        use letibot_tools::view::ViewAccess;
        let dir = std::env::temp_dir().join(format!("letibot-viewgrants-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a fixture workspace");
        let mut cfg = Config::for_this_box(&dir);
        cfg.seat = Seat::Leticode;
        cfg.unconfined = true;
        cfg.allow_bash = false;
        cfg.session_id = "s-view-parent".into();
        let hub = Hub::new(&cfg.session_id);
        let registry = letibot_sessionlog::registry::Registry::new();
        Harness::place_the_tools(&mut cfg, &hub, &registry).expect("the parent's tools are placed");
        let parent = cfg.view_grants.clone().expect("a record at open");

        // The child's config as `children.rs` assembles it: the parent's, with its own id and
        // parent, and no field of its own for the record.
        let mut child = Config {
            session_id: "sub-1794122961532460811".into(),
            parent_session_id: Some("s-view-parent".into()),
            ..cfg.clone()
        };
        Harness::place_the_tools(&mut child, &hub, &registry)
            .expect("the child's tools are placed");
        let theirs = child
            .view_grants
            .clone()
            .expect("a record at the child's open");
        assert!(
            std::sync::Arc::ptr_eq(&parent, &theirs),
            "a child was opened with a record of its own, so it asks again what its parent answered"
        );
        // The same record, either way round: the grant one of them gets is the other's.
        theirs.record(std::path::Path::new("/build"), false);
        assert_eq!(
            parent.covers(
                std::path::Path::new("/build/letibot-r114/review"),
                ViewAccess::Read
            ),
            Some(false)
        );
        hub.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One card, answered: every view card is granted read-only, and the count says how many were
    /// raised - a second card is the defect, so the count is half the assertion.
    struct Card {
        count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl letibot_tools::adjudicate::Adjudicator for Card {
        fn decide(
            &self,
            req: &letibot_tools::adjudicate::AdjudicationRequest,
        ) -> letibot_tools::adjudicate::AdjudicationDecision {
            self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            letibot_tools::adjudicate::AdjudicationDecision::selected(
                req,
                "grant_ro",
                "human:dead",
                "because",
            )
        }

        fn describe(&self) -> String {
            "asked at the head: a test".into()
        }
    }

    /// A `leticode` session's config, seated as the daemon seats one: no shell, so no boundary is
    /// built and this test is about grants rather than about bubblewrap.
    fn tree_base(dir: &std::path::Path, id: &str) -> Config {
        let mut cfg = Config::for_this_box(dir);
        cfg.seat = Seat::Leticode;
        cfg.unconfined = true;
        cfg.allow_bash = false;
        cfg.session_id = id.to_string();
        cfg
    }

    /// A session of `base`'s tree, opened as `Harness::open_with_registry` opens one: its stored
    /// grants read first, then its tools placed.
    fn open_a_session(
        base: &Config,
        id: &str,
        parent: Option<&str>,
        store: &letibot_tokencore::store::Store,
        hub: &Arc<Hub>,
        registry: &Arc<letibot_sessionlog::registry::Registry>,
    ) -> Config {
        let mut cfg = Config {
            session_id: id.to_string(),
            parent_session_id: parent.map(str::to_string),
            ..base.clone()
        };
        cfg.kept_views = crate::grants::kept_views(store, &cfg);
        Harness::place_the_tools(&mut cfg, hub, registry).expect("the tools are placed");
        cfg
    }

    /// Whether the MOUNT this config builds binds `path`: the view `ls` and a command read, which
    /// is a different fact from what the gate believes.
    fn binds(cfg: &Config, path: &std::path::Path) -> bool {
        let key = letibot_tools::view::key(path);
        confined_grants(cfg, None)
            .iter()
            .any(|g| g.path() == key.as_path())
    }

    /// Lead 60, the live path: a grant answered on ONE child's card is in the view of a sibling
    /// opened afterwards - in the record, and in the mount, which is what `ls` reads. The record
    /// was already the tree's; the mount was built from the session's own stored rows, so a path
    /// the gate called covered was never bound and read as absent.
    #[test]
    fn a_child_sees_a_view_grant_answered_on_its_siblings_card() {
        use letibot_tools::Gate as _;
        use letibot_tools::runtime::ViewGrant;
        use letibot_tools::view::ViewAccess;
        let dir = std::env::temp_dir().join(format!("letibot-treegrant-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pg-fuzz")).expect("the folder a card granted");
        let at = crate::config::StoreAt::File(dir.join("store.db"));
        let store = at.open().expect("a store");
        let hub = Hub::new("s-tree");
        let registry = Arc::new(letibot_sessionlog::registry::Registry::new());
        let parent = open_a_session(
            &tree_base(&dir, "s-tree"),
            "s-tree",
            None,
            &store,
            &hub,
            &registry,
        );
        let record = parent
            .view_grants
            .clone()
            .expect("a record at the parent's open");

        // Child A, and the operator's answer on its card.
        let a = open_a_session(&parent, "s-tree-a", Some("s-tree"), &store, &hub, &registry);
        assert!(
            std::sync::Arc::ptr_eq(&record, a.view_grants.as_ref().expect("a record")),
            "a child is built with its parent's record"
        );
        let cards = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut gate = letibot_tools::AdjudicatedGate::new(Box::new(Card {
            count: cards.clone(),
        }))
        .with_identity("s-tree-a", "agent")
        .with_tree_root("s-tree")
        .with_view_grants(record.clone())
        .with_grant_ledger(
            std::sync::Arc::new(crate::grants::StoreLedger::new(at.clone())),
            None,
        );
        let granted = dir.join("pg-fuzz");
        assert_eq!(
            gate.grant_view(&granted, "bash", ViewAccess::Read),
            ViewGrant::Granted { writable: false }
        );
        assert_eq!(cards.load(std::sync::atomic::Ordering::SeqCst), 1);
        drop((a, gate));

        // Child B, opened after: the tree's record covers the path, and so does its mount.
        let b = open_a_session(&parent, "s-tree-b", Some("s-tree"), &store, &hub, &registry);
        let theirs = b
            .view_grants
            .clone()
            .expect("a record at the sibling's open");
        assert_eq!(
            theirs.covers(&granted.join("run.rs"), ViewAccess::Read),
            Some(false),
            "one record per tree, or five siblings ask one question five times"
        );
        assert!(
            binds(&b, &granted),
            "the gate calls this covered and the mount does not bind it, so `ls` shows the sibling \
             nothing: that is the regression, and `{}` is not in the view",
            granted.display()
        );
        // And the sibling is not asked about it again.
        let mut theirs_gate = letibot_tools::AdjudicatedGate::new(Box::new(Card {
            count: cards.clone(),
        }))
        .with_identity("s-tree-b", "agent")
        .with_tree_root("s-tree")
        .with_view_grants(theirs)
        .with_grant_ledger(
            std::sync::Arc::new(crate::grants::StoreLedger::new(at.clone())),
            None,
        );
        assert_eq!(
            theirs_gate.grant_view(&granted, "bash", ViewAccess::Read),
            ViewGrant::Covered { writable: false }
        );
        assert_eq!(
            cards.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "no card"
        );
        drop(theirs_gate);
        hub.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Lead 60, the restart path: a child opened in a new daemon reads its TREE's stored grants,
    /// not only the rows under its own id. Nothing is in memory here: the store is the whole of it.
    #[test]
    fn a_child_reopened_after_a_restart_binds_its_trees_kept_views() {
        use letibot_tools::grant_ledger::{GrantLedger as _, Kept, Scope};
        let dir = std::env::temp_dir().join(format!("letibot-treerestart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dbtest")).expect("the folder a card granted");
        let at = crate::config::StoreAt::File(dir.join("store.db"));
        // The row another session of the tree left, kept where the gate keeps one.
        crate::grants::StoreLedger::new(at.clone())
            .keep(
                &Scope::Session("s-restart".into()),
                &Kept::View {
                    path: letibot_tools::view::key(&dir.join("dbtest")),
                    writable: false,
                },
                "granted into the view by an answer to a card",
                "human:dead",
            )
            .expect("the grant is kept");
        let store = at.open().expect("a store");
        let hub = Hub::new("s-restart-b");
        let registry = Arc::new(letibot_sessionlog::registry::Registry::new());
        let b = open_a_session(
            &tree_base(&dir, "s-restart-b"),
            "s-restart-b",
            Some("s-restart"),
            &store,
            &hub,
            &registry,
        );
        assert!(
            binds(&b, &dir.join("dbtest")),
            "a child reopened after a restart is in the view its parent's tree was granted"
        );
        assert!(
            b.view_grants
                .as_ref()
                .and_then(|r| r.covers(
                    &dir.join("dbtest/x.sql"),
                    letibot_tools::view::ViewAccess::Read
                ))
                .is_some(),
            "and the gate reads the same grant, so it is not asked about again"
        );
        hub.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The operator's row, end to end: a card whose every construct only reads offers the
    /// DIRECTORY, and taking it puts that directory in the next open's view READ-ONLY - the row
    /// `confined_grants` renders as `Grant::ReadOnly`, which `confine` writes as `--ro-bind-try`,
    /// the same door a `--grant-ro` on the command line takes.
    #[test]
    fn a_read_only_card_grants_its_directory_read_only_into_the_next_opens_view() {
        use letibot_tools::Gate as _;
        use letibot_tools::exec::confine::Grant;
        let dir = std::env::temp_dir().join(format!("letibot-readgrant-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("home/Library/Logs/letibot");
        std::fs::create_dir_all(&logs).expect("the log directory");
        std::fs::create_dir_all(dir.join("work")).expect("a workspace beside the home");
        std::fs::write(logs.join("run.log"), "one line\n").expect("a log file");
        let at = crate::config::StoreAt::File(dir.join("store.db"));
        let store = at.open().expect("a store");
        let hub = Hub::new("s-logs");
        let registry = Arc::new(letibot_sessionlog::registry::Registry::new());
        let base = tree_base(&dir, "s-logs");

        // The session's gate, over this machine and the store every open reads its grants from.
        let cards = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut gate = letibot_tools::AdjudicatedGate::new(Box::new(ReadCard {
            count: cards.clone(),
        }))
        .with_identity("s-logs", "agent")
        // A person at the cards: automode admits a call whose every effect lands in what the
        // session owns - and a fixture under `$TMPDIR` owns its own temp - without asking.
        .with_mode(letibot_tools::mode::Mode::WRITES_ALLOWED)
        .with_tree_root("s-logs")
        .with_surroundings(letibot_tools::intent::Surroundings {
            home: Some(dir.join("home").display().to_string()),
            // Beside the home and not above it: a workspace that held `home/` would make every
            // read in it a read of the session's own tree, which is a different card entirely.
            workspace: Some(dir.join("work").display().to_string()),
            shell: letibot_tools::intent::ShellTrust::Pinned {
                how: "test fixture".into(),
            },
            ..Default::default()
        })
        .with_grant_ledger(
            std::sync::Arc::new(crate::grants::StoreLedger::new(at.clone())),
            None,
        );
        let args = serde_json::json!({
            "command": "ls ~/Library/Logs/letibot && tail -n 5 ~/Library/Logs/letibot/run.log"
        });
        let ws = dir.display().to_string();
        let call = letibot_tools::GateCall {
            name: "bash",
            access: letibot_tools::Access::Exec,
            args: &args,
            turn_id: "t1",
            call_id: "c1",
            workspace: &ws,
            target_exists: None,
            scripts: &[],
            preview: &[],
        };
        let ladder = gate.request_for(&call).options;
        assert!(
            ladder.iter().any(|o| o.id == "grant_read"),
            "the card offers `grant read of <dir>`: {ladder:?}"
        );
        assert_eq!(gate.admit(&call), letibot_tools::GateDecision::Admit);
        assert_eq!(
            cards.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "one card"
        );
        // What the runtime takes, to bind before the call runs: the directory, once.
        let (granted, why) = gate
            .read_grant_taken()
            .expect("the answer names the directory");
        assert_eq!(
            letibot_tools::view::key(&granted),
            letibot_tools::view::key(&logs),
            "the directory the reads named, not the file - at its canonical key, because that is \
             what the record and the mount are keyed on (`/var` and `/private/var` are one path)"
        );
        assert!(why.contains("granted READ"), "{why}");
        assert_eq!(
            gate.read_grant_taken(),
            None,
            "one answer widens one view once"
        );
        drop(gate);

        // The next open, from the store alone: the mount the boundary builds holds it READ-ONLY.
        let after = open_a_session(&base, "s-logs", None, &store, &hub, &registry);
        let key = letibot_tools::view::key(&logs);
        let held = confined_grants(&after, None)
            .into_iter()
            .find(|g| g.path() == key.as_path())
            .unwrap_or_else(|| panic!("the next open binds `{}`", key.display()));
        assert!(
            matches!(held, Grant::ReadOnly { .. }),
            "granted READ, so the mount is `--ro-bind-try` and never a write: {held:?}"
        );
        hub.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Answers a read-only command card by granting the directory, and counts the cards.
    struct ReadCard {
        count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl letibot_tools::adjudicate::Adjudicator for ReadCard {
        fn decide(
            &self,
            req: &letibot_tools::adjudicate::AdjudicationRequest,
        ) -> letibot_tools::adjudicate::AdjudicationDecision {
            self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            letibot_tools::adjudicate::AdjudicationDecision::selected(
                req,
                "grant_read",
                "human:dead",
                "one log directory is what the reads named",
            )
        }

        fn describe(&self) -> String {
            "asked at the head: a test".into()
        }
    }

    /// The other half: a card answered INSIDE a child keeps its row at the tree's root, which is
    /// what every session of the tree reads. The asker's own id is not where that row belongs.
    #[test]
    fn a_view_grant_answered_inside_a_child_is_kept_at_the_trees_root() {
        use letibot_tools::Gate as _;
        use letibot_tools::grant_ledger::Scope;
        use letibot_tools::view::ViewAccess;
        let dir = std::env::temp_dir().join(format!("letibot-treewriter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pg-fuzz")).expect("the folder a card granted");
        let at = crate::config::StoreAt::File(dir.join("store.db"));
        let store = at.open().expect("a store");
        let cards = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut gate = letibot_tools::AdjudicatedGate::new(Box::new(Card {
            count: cards.clone(),
        }))
        .with_identity("s-writer-child", "agent")
        .with_tree_root("s-writer")
        .with_view_grants(std::sync::Arc::new(letibot_tools::view::ViewGrants::new()))
        .with_grant_ledger(
            std::sync::Arc::new(crate::grants::StoreLedger::new(at.clone())),
            None,
        );
        gate.grant_view(&dir.join("pg-fuzz"), "bash", ViewAccess::Read);
        drop(gate);
        assert_eq!(
            crate::grants::load(&store, &Scope::Session("s-writer".into()))
                .expect("the tree's rows")
                .len(),
            1,
            "kept where every session of the tree reads it"
        );
        assert!(
            crate::grants::load(&store, &Scope::Session("s-writer-child".into()))
                .expect("the asker's rows")
                .is_empty(),
            "and not under the asker's own id, where its siblings never look"
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_wide_seat_tests {
    use super::*;

    fn warned(hub: &Hub, code: &str) -> Vec<String> {
        hub.retained()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::Warning {
                    code: c, detail, ..
                } if c == code => Some(detail.clone()),
                _ => None,
            })
            .collect()
    }

    /// A `leticode` session with a shell on Linux is bounded by the wide seat or refused, never given
    /// this user's rights over the whole host. A daemon with no delegated cgroup withholds the shell
    /// and opens with one line naming cause and fix. Every ending is asserted.
    #[test]
    fn a_leticode_session_with_a_shell_is_bounded_or_refused_and_never_whole_host() {
        let dir = std::env::temp_dir().join(format!("letibot-linuxwide-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a fixture workspace");
        let mut cfg = Config::for_this_box(&dir);
        cfg.seat = Seat::Leticode;
        cfg.unconfined = true;
        cfg.allow_bash = true;
        cfg.session_id = "linux-wide-seat".into();
        let hub = Hub::new(&cfg.session_id);
        let registry = letibot_sessionlog::registry::Registry::new();
        let placed = Harness::place_the_tools(&mut cfg, &hub, &registry);
        let refused = warned(&hub, BOUNDARY_ABSENT);
        let unconfined = warned(&hub, UNCONFINED_SESSION);
        let withheld = warned(&hub, SHELL_WITHHELD);
        hub.close();

        match placed {
            Ok(p) if !cfg.allow_bash => {
                // This daemon could make no cgroup, so no command of its could have a
                // lifetime - so it seated no shell and said why, once.
                assert_eq!(
                    withheld.len(),
                    1,
                    "one line, naming the cause: {withheld:?}"
                );
                let line = &withheld[0];
                assert!(line.contains("cgroup"), "the cause: {line}");
                assert!(line.contains("no `bash`"), "what was withheld: {line}");
                assert!(
                    line.contains("letibot --stop"),
                    "the fix, which a person can do: {line}"
                );
                assert!(refused.is_empty(), "nothing was refused: {refused:?}");
                assert!(
                    unconfined.is_empty(),
                    "the withheld line is the one it is told, not both: {unconfined:?}"
                );
                // No shell seat, in the very list the prompt is built from: the exec surface is
                // behind `allow_bash`, so `bash` and the job verbs are not in the role.
                let seat = role_for(&cfg);
                for tool in ["bash", "job_wait", "monitor"] {
                    assert!(
                        !seat.tools.iter().any(|t| t.as_str() == tool),
                        "`{tool}` is behind the shell flag: {:?}",
                        seat.tools
                    );
                }
                // And it opened: the whole host by design - the
                // session can be talked to, and the file tools have their fence.
                assert!(p.whole_host, "{}", p.described);
                assert!(p.backend.boundary().is_none(), "{}", p.described);
                assert!(!p.confined, "{}", p.described);
            }
            Ok(p) => {
                assert!(p.confined, "a wide seat is a boundary: {}", p.described);
                assert!(!p.whole_host, "{}", p.described);
                assert!(refused.is_empty(), "a boundary was built: {refused:?}");
                assert!(
                    unconfined.is_empty(),
                    "it is not unconfined: {unconfined:?}"
                );
                assert!(
                    withheld.is_empty(),
                    "a boundary was built, so no shell was withheld: {withheld:?}"
                );
                let boundary = p.backend.boundary().expect("a measured boundary");
                assert!(boundary.view.wide, "the view is the machine itself");
                assert!(
                    matches!(boundary.view.home, letibot_tools::exec::HomeView::Dir(_)),
                    "the wide seat's $HOME is a real directory"
                );
                assert!(
                    !boundary.view.masked.is_empty(),
                    "the stores are the fence, and there are some"
                );
                let brief = view_brief(Some(&boundary)).expect("the view a model is told");
                assert!(brief.contains("AROUND this machine"), "{brief}");
                assert!(!brief.contains("not on this machine's disk"), "{brief}");
            }
            Err(e) => {
                let m = format!("{e}");
                assert!(
                    m.contains("wide seat") && m.contains("UNCONFINED"),
                    "a refusal has to say what it refused: {m}"
                );
                assert!(
                    !refused.is_empty(),
                    "the head is told the boundary was not built: {m}"
                );
                assert!(
                    unconfined.is_empty(),
                    "a refused session never says it runs unconfined: {unconfined:?}"
                );
                assert!(
                    withheld.is_empty(),
                    "a cgroup this box HAS is not a reason to withhold the shell: {withheld:?}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `[boundary]` that does not parse, or asks for `~/.ssh`, refuses the session with the
    /// file and line. It never opens the unconfigured view.
    #[test]
    fn a_boundary_config_that_is_refused_refuses_the_seat() {
        for (n, body, want) in [
            ("syntax", "[boundary\nhide = []\n", "leticode.toml"),
            (
                "ssh",
                "[boundary]\ngrants_ro = [\"~/.ssh\"]\n",
                "leticode.toml:2: [boundary] grants_ro",
            ),
        ] {
            let dir = std::env::temp_dir().join(format!(
                "letibot-boundary-refused-{n}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("a fixture workspace");
            std::fs::write(dir.join("leticode.toml"), body).expect("a config");
            let mut cfg = Config::for_this_box(&dir);
            cfg.seat = Seat::Leticode;
            cfg.unconfined = true;
            cfg.allow_bash = true;
            cfg.session_id = format!("boundary-refused-{n}");
            let hub = Hub::new(&cfg.session_id);
            let registry = letibot_sessionlog::registry::Registry::new();
            let placed = Harness::place_the_tools(&mut cfg, &hub, &registry);
            hub.close();
            match placed {
                Ok(_) => panic!("{n}: a refused config opened a session"),
                Err(e) => assert!(format!("{e}").contains(want), "{n}: {e}"),
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(test)]
mod floor_layer_tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};

    use letibot_sessionlog::Registry;
    use letibot_sessionlog::client::{HeadClient, Inbound, pump};
    use letibot_sessionlog::event::SessionEvent;
    use letibot_sessionlog::protocol::{Caps, ServerFrame};
    use letibot_sessionlog::server::serve_registry;
    use letibot_tools::{Access, GateCall, GateDecision};

    use crate::config::{Config, ProviderConfig, Seat};
    use crate::sessions::Sessions;

    /// How long a card may take. The head adjudicator's own budget is longer, so a wait that runs
    /// out here is this fixture failing rather than the product timing out.
    const PATIENCE: Duration = Duration::from_secs(20);

    /// A scratch workspace, carrying the committed `prod-floor` layer in the PROJECT scope when
    /// `with_layer` - `.letibot/plugins` is where a project's reviewed policy lives.
    fn workspace(tag: &str, with_layer: bool) -> PathBuf {
        let dir = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-floor-{tag}-{}-{}",
            std::process::id(),
            letibot_sessionlog::registry::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a workspace");
        if with_layer {
            let layer = dir.join(".letibot/plugins/prod-floor");
            std::fs::create_dir_all(&layer).expect("the layer's directory");
            let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/floor-layer");
            for file in ["plugin.toml", "plugin.wasm"] {
                std::fs::copy(fixture.join(file), layer.join(file)).expect("the fixture");
            }
        }
        dir
    }

    /// The config `plugins_tool.rs` opens with: the byte vocabulary, a provider that is named and
    /// never called, and the point that admits a write inside the workspace without asking.
    fn config(session: &str, ws: &Path) -> Config {
        let mut cfg = Config::for_this_box(ws);
        cfg.seat = Seat::Leticode;
        cfg.session_id = session.to_string();
        cfg.vocab_gguf = None;
        cfg.provider = Some(ProviderConfig {
            name: "deepseek".into(),
            model: None,
            api_key: Some("sk-not-used".into()),
            thinking: false,
        });
        cfg.web_search = None;
        cfg.permission = Vec::new();
        cfg.mode = letibot_tools::mode::Mode::WRITES_ALLOWED;
        // Per process: two test runs on one box would otherwise share the store and the claim.
        let scratch = letibot_sessionlog::testing::scratch_root();
        let pid = std::process::id();
        cfg.store = Some(scratch.join(format!("{session}-{pid}.db")));
        cfg.socket = scratch.join(format!("{session}-{pid}.sock"));
        cfg
    }

    /// A session the daemon opened, its config, and the registry its socket is served from. The
    /// `Parts` is leaked because a `Sessions` borrows it for its whole life, which is the shape the
    /// daemon's own loop has: there is one, and it outlives every session.
    fn opened(tag: &str, with_layer: bool) -> (Sessions<'static>, Config, Arc<Registry>) {
        let ws = workspace(tag, with_layer);
        let cfg = config(&format!("s-floor-{tag}"), &ws);
        let parts: &'static crate::Parts = Box::leak(Box::new(
            crate::Parts::load(&cfg).expect("the byte vocabulary loads"),
        ));
        let registry = Registry::new();
        registry
            .create(cfg.session_id.clone(), "", Sessions::wiring(&cfg))
            .expect("a fresh registry");
        let sessions =
            Sessions::open_first(parts, cfg.clone(), registry.clone()).expect("the session opens");
        (sessions, cfg, registry)
    }

    /// The call both tests make: a write inside the session's own workspace, which at
    /// `writes allowed` is settled by the point and asks nobody.
    fn a_write(ws: &Path) -> (String, serde_json::Value) {
        let path = ws.join("notes.md").display().to_string();
        (ws.display().to_string(), serde_json::json!({"path": path}))
    }

    /// Wait for a card and answer it with `option`, handing back the event it was posed as.
    fn answer_a_card(rx: &Receiver<Inbound>, head: &mut HeadClient, option: &str) -> SessionEvent {
        let deadline = Instant::now() + PATIENCE;
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(inbound) => {
                    let ServerFrame::Event(envelope) = inbound.frame() else {
                        continue;
                    };
                    if let SessionEvent::DecisionRequested { req_id, .. } = &envelope.event {
                        head.answer(req_id, option)
                            .expect("the head answers the card");
                        return envelope.event;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(e) => panic!("the head's pump died: {e}"),
            }
            assert!(
                Instant::now() < deadline,
                "no card arrived within {PATIENCE:?}"
            );
        }
    }

    /// The floor at a session the daemon opened: the project's layer says its production hosts ask,
    /// and a write the point would have settled becomes a card a head answers.
    #[test]
    fn a_project_layers_floor_raises_a_daemon_sessions_call_to_a_card() {
        let (sessions, cfg, registry) = opened("card", true);
        let server = serve_registry(registry, &cfg.socket).expect("the socket binds");
        let caps = Caps {
            can_decide: true,
            ..Caps::default()
        };
        let (mut head, _hello, reader) =
            HeadClient::attach(&cfg.socket, &cfg.session_id, 0, "tui", "dead", caps)
                .expect("a head attach");
        let (tx, rx) = channel();
        std::thread::spawn(move || pump(reader, tx));
        // The head's half on its own thread: the gate's is the one that blocks on the answer.
        let answering = std::thread::spawn(move || answer_a_card(&rx, &mut head, "deny"));

        let h = sessions
            .harness_of(&cfg.session_id)
            .expect("the session the daemon holds");
        let (workspace, args) = a_write(&cfg.workspace);
        let call = GateCall {
            name: "write",
            access: Access::Write,
            args: &args,
            turn_id: "t1",
            call_id: "c1",
            workspace: &workspace,
            target_exists: Some(true),
            scripts: &[],
            preview: &[],
        };
        let decision = h
            .runtime
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .admit(&call);
        assert!(
            matches!(decision, GateDecision::Refuse { .. }),
            "the head denied the card the floor raised: {decision:?}"
        );

        let Some(SessionEvent::DecisionRequested {
            kind,
            options,
            summary,
            ..
        }) = Some(answering.join().expect("the head's thread"))
        else {
            panic!("the floor's raise was not posed as a permission card");
        };
        assert_eq!(kind, "permission", "a raised call is a permission card");
        let ids: Vec<&str> = options.iter().map(|o| o.option_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["allow_once", "deny", "deny_and_tell"],
            "the always-ask ladder, which is what a floor at `ask` merges to"
        );
        assert!(
            summary.contains("notes.md"),
            "the card names the file it is about: {summary}"
        );
        drop(server);
    }

    /// And the control: the same session, the same call, no layer - the point settles it, nobody is
    /// asked, and the gate's own answer is what it was before this seam existed. A session whose
    /// gate asked anyway would fail here, because its adjudicator is a head and no head is attached.
    #[test]
    fn a_session_with_no_floor_layer_decides_as_it_did() {
        let (sessions, cfg, _registry) = opened("bare", false);
        let h = sessions
            .harness_of(&cfg.session_id)
            .expect("the session the daemon holds");
        assert!(
            h.plugin_host().is_some(),
            "the daemon's own host is on the slot, which is what the floor is read through"
        );
        let (workspace, args) = a_write(&cfg.workspace);
        let call = GateCall {
            name: "write",
            access: Access::Write,
            args: &args,
            turn_id: "t1",
            call_id: "c1",
            workspace: &workspace,
            target_exists: Some(true),
            scripts: &[],
            preview: &[],
        };
        let decision = h
            .runtime
            .gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .admit(&call);
        assert_eq!(
            decision,
            GateDecision::Admit,
            "no layer, no floor: the point settles a write inside the workspace"
        );
    }
}

/// The room a `project` key names, in the words a model reads: `project/<key>`, or the box's own
/// room for a session that is in none.
fn room_words(project: &str) -> String {
    if project.is_empty() {
        letibot_room::HOST_ROOM.to_string()
    } else {
        letibot_room::project_room(project)
    }
}

/// Why a session has no room, in its own terms. Two reasons survive: a subagent, which speaks
/// through the session that started it, and a package whose workspace is no project, which has no
/// project room to be in. Neither of them is the coordinator's fault.
pub(crate) fn no_room_sentence(cfg: &Config) -> String {
    if let Some(parent) = cfg.parent_session_id.as_deref() {
        return format!(
            "this session has no room: it is a subagent of `{parent}`, and a subagent speaks \
             through the session that started it - `task_message` from there, and its `task_result` \
             is what that session reads. It is in that session's room as a row of its tree, not as a \
             seat of its own"
        );
    }
    if let Some(seat) = cfg.parent_seat.as_deref() {
        return format!(
            "this session has no room: it is a package `{seat}` started, and its workspace `{}` is \
             in no project - a package's seat is its PROJECT's room and the box's host room is not \
             its to speak in, so with no project there is nothing to post to, claim or hold. `{seat}` \
             reaches this session through the bridge; a package run in a project's checkout joins \
             that project's room by itself",
            cfg.workspace.display()
        );
    }
    "this session has no room: it hangs from neither a session nor a seat, so there is no tree it \
     could be in. It has no parent edge, so it is in its project's room only if one was opened for \
     it"
    .to_string()
}

/// `[boundary] firecode_only` as a route for a session whose commands run on this machine; one in
/// a VM or without the key has none. A reviewer's seat refuses whole-suite runs (the gate runs
/// them) unless `[queue] reviewers_run_suites = true`; an unparsable `[queue]` keeps the refusal.
pub(crate) fn refuses_whole_suites(cfg: &Config) -> bool {
    if !is_review_seat(cfg) {
        return false;
    }
    let opted_in = cfg.read_project_config
        && crate::mergequeue::settings::for_repository(&cfg.workspace)
            .is_ok_and(|s| s.reviewers_run_suites);
    !opted_in
}

/// The review queue's seats: the gatekeeper and its reviewers.
pub(crate) fn is_review_seat(cfg: &Config) -> bool {
    let role = crate::profiles::for_session(cfg).name;
    matches!(role.as_str(), "reviewer" | "gatekeeper")
}

fn firecode_route(cfg: &Config) -> Option<letibot_tools::firecode_route::FirecodeRoute> {
    if cfg.placement.is_vm() || cfg.vm_attach.is_some() {
        return None;
    }
    let only = crate::perimeter::load(&cfg.workspace).ok()?.firecode_only;
    (!only.is_empty()).then(|| {
        letibot_tools::firecode_route::production(
            only,
            cfg.workspace.clone(),
            cfg.session_id.clone(),
        )
    })
}
