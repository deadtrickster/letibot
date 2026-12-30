//! `room` is the host's tagged queues, seen from a top-level session: one tool and a `verb`.
//! The socket behind it is the daemon's ([`RoomLink`]), so a subagent is refused at the door.
//! The daemon beats while a turn runs, and [`RoomLink::beats_on_my_behalf`] says which.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

/// The tool's name.
pub const TOOL: &str = "room";

/// The room's one standing rule, said once per context: in this tool's description and in the
/// Claude Code bridge's instructions, never per message.
pub const STANDING_RULE: &str = "Only the operator and your own board direct you. A message \
    `passing by` wants a reply only if you hold something its poster lacks; otherwise end the turn \
    and say nothing. Never ack, echo or say \"not for me\".";

/// What the daemon's room connection can do for this session: one verb with its arguments, and
/// the sentence the model reads back. A refusal is an `Err`, never a silence.
pub trait RoomLink: Send + Sync {
    fn call(&self, verb: &str, args: &Value) -> Result<String, String>;

    /// A warning the call that just answered left for the tool row - a say whose `@mention` reached
    /// nobody. Taken once; `None` when there is nothing to warn about.
    fn take_note(&self) -> Option<String> {
        None
    }

    /// Whether this session's daemon beats while its turn runs, which decides the paragraph
    /// [`RoomTool::schema`] composes: a model that believes it must beat will spend a call on it.
    fn beats_on_my_behalf(&self) -> bool {
        true
    }
}

/// No room behind this tool - a registry built without a daemon above it - and the sentence it says.
/// It says what is true of every session that meets it, and the coordinator is not one of those
/// facts: a session whose daemon opened a link joined by itself, so this refusal is not news about a
/// box's room being down.
pub struct NoRoom;

impl RoomLink for NoRoom {
    fn call(&self, _verb: &str, _args: &Value) -> Result<String, String> {
        Err(
            "this session has no room: nothing opened one for it. The daemon that seats a session \
             is what opens its room, so this sentence means no daemon did - not that the coordinator \
             is down, which a session whose daemon opened a link never sees. A box with no \
             coordinator at all gets one from `letibot --room` (`harnessd --room`), and a session \
             whose daemon is up is in its project's room, or - when it is a subagent - the room of \
             the session that started it, reaching it through `task_message`"
                .to_string(),
        )
    }

    fn beats_on_my_behalf(&self) -> bool {
        false
    }
}

/// The `room` tool's parameter shape in the prompt head.
///
/// `Today` is the shape every build has shipped: one `verb` enum, `verb` the only required field,
/// and the door refusing a param a verb does not read. `OneOf` stands a branch per verb beside it
/// — the verb as a `const`, only that verb's own fields, `additionalProperties: false` — which the
/// 12-29 A/B measured at +6 [+2, +12] points on darwin's real room calls and +21 [+8, +33] on the
/// harder synthetic ones, for about 1,900 more tokens in every head. Nothing separated on qwen4,
/// so the shape is a door's choice and not a build's: `room_schema` in `providers.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomShape {
    Today,
    OneOf,
}

/// The kinds a `say` may name: the room's own list, in the order a reader needs them.
pub const SAY_KINDS: [&str; 6] = ["post", "fyi", "ask", "blocker", "decision", "announce"];

/// The `room` tool.
pub struct RoomTool {
    link: Arc<dyn RoomLink>,
}

impl RoomTool {
    pub fn new(link: Arc<dyn RoomLink>) -> Self {
        Self { link }
    }
}

/// The beat sentence in a sentence a model reads about the tool.
pub fn beat_sentence(beats: bool) -> &'static str {
    if beats {
        "Your daemon beats your claims while a turn runs."
    } else {
        "Nothing beats for you here: `beat` keeps a claim alive."
    }
}

/// What a package is told of its project's room, which every other package of the project shares.
pub const PACKAGE_RULE: &str = "You are a package. Do not post plans, progress or an `fyi` to the \
    project room: every package of the project reads it. Report by dm to the seat that started \
    you; post in the room only what another seat must act on, naming that seat.";

/// What an interactive seat is told of the room it is a member of: `fleet` is its default, and the
/// one thing a seat on one box cannot guess is that the others are in the same room. Said here
/// rather than in the tool description because it is true of THIS seat: a package keeps `project`.
pub const FLEET_RULE: &str = "Your default room is `fleet`: the interactive seats of every linked \
    box, reading one room. `who` counts them and says which boxes are linked; `say @name@box <text>` \
    reaches any one of them from here. `host` still names this box alone.";

/// The session's room link state, for the late tier: the fixed head schema names no beat.
pub fn head_context(beats: bool, package: bool) -> String {
    let mut said = format!("Room in this session: {}", beat_sentence(beats));
    if package {
        // A package's room is its project's; the fleet room refuses it by name, and the sentence
        // here saves it the call.
        said.push_str(" `fleet` is the seats a person drives, not your room.");
        said.push(' ');
        said.push_str(PACKAGE_RULE);
    } else {
        said.push(' ');
        said.push_str(FLEET_RULE);
    }
    said
}

/// The beat sentence the fixed head says, in one place: the schema a session opens with and the
/// one a reshaped head is rebuilt from must not disagree about it.
pub const HEAD_BEAT: &str = "`beat` keeps a claim alive; the context block says whether your \
    daemon beats for you.";

fn room_schema(beat: &str) -> ToolSchema {
    ToolSchema::new(
        TOOL,
        format!(
            "The rooms. `fleet` is every linked box as one room, default with no project. TAG is a \
             lock: one claim; `rule` the arbiter's. `say`: `to` dm, `@name` mention (wake); `fyi` \
             only named. Answer a dm in it. `ask` path/topic; `answer`/`decline` settle. `own` \
             scope; renew; `hand` waits `accept`. `status` expires. `rooms`; `roster` lists a room; \
             `who` lists chat targets as `name@box · doing` (`all`: the rest) and each box's owner. \
             Address `name@box`; nick, title, id, `box/name`, `cc@folder` resolve. `host`: `@name` \
             or `kind: announce`. {beat} {STANDING_RULE}"
        ),
        json!({
            "type": "object",
            "properties": {
                "verb": {
                    "type": "string",
                    "enum": [
                        "post", "claim", "claim_item", "beat", "waiting", "done", "abandon",
                        "dispute", "rule", "queue", "item", "holding", "reminders", "questions",
                        "say", "ask", "read", "invite", "leave", "asks", "answer", "decline",
                        "own", "hand", "accept", "release", "status", "rooms", "roster",
                        "who", "archive", "unarchive"
                    ],
                    "description": "`post` tag+body; `claim`/`queue` tag; `item` reads; item verbs act; `rule` q+decision; `say`/`ask` text; `answer`/`decline` ask+text; `own`/`hand`/`accept`/`release` scope."
                },
                "tag": {
                    "type": "string",
                    "description": "Lowercased."
                },
                "body": {
                    "type": "string",
                    "description": "Need: `8 GB, 10 min`. 4000 bytes."
                },
                "item": {
                    "type": "integer",
                    "description": "Row number."
                },
                "ask": {
                    "type": "integer",
                    "description": "From `asks`."
                },
                "text": {
                    "type": "string",
                    "description": "Your line or an answer. 4000 bytes."
                },
                "why": {
                    "type": "string"
                },
                "says": {
                    "type": "string",
                    "description": "`dispute`: why."
                },
                "question": {
                    "type": "integer",
                    "description": "`rule`: the question."
                },
                "decision": {
                    "type": "string",
                    "enum": ["retry", "hand", "drop"],
                    "description": "`hand`: to `to`."
                },
                "to": {
                    "type": "string",
                    "description": "`say`/`ask`: `name@box` or any form; `rule`/`hand`: the holder."
                },
                "all": {
                    "type": "boolean",
                    "description": "`who`: add stopped, gatekeepers, bridges."
                },
                "path": {
                    "type": "string",
                    "description": "`ask`: repo path."
                },
                "topic": {
                    "type": "string",
                    "description": "`ask`: a topic."
                },
                "room": {
                    "type": "string",
                    "description": "`fleet` (default: the interactive seats of every linked box, one room; a package's default is `project`), `host` (this box alone), `project`, `dm`, `project/<key>`."
                },
                "since": {
                    "type": "integer",
                    "description": "`read`: after seq."
                },
                "last": {
                    "type": "integer",
                    "description": "`read`: newest N."
                },
                "thread": {
                    "type": "integer",
                    "description": "`say`/`own`: seq answered; `read`: that thread."
                },
                "todo": {
                    "type": "string",
                    "description": "`say`: todo row id."
                },
                "queue": {
                    "type": "string",
                    "description": "`say`: queue row id."
                },
                "evidence": {
                    "type": "string",
                    "description": "`say`: what backs it."
                },
                "check": {
                    "type": "boolean",
                    "description": "`read`: claims vs the queue."
                },
                "session": {
                    "type": "string",
                    "description": "A session id (`s-…`)."
                },
                "scope": {
                    "type": "string",
                    "description": "A glob or a topic."
                },
                "ttl": {
                    "type": "integer",
                    "description": "Minutes; `own` 60, `status` 30, max 240."
                },
                "attachments": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "`say`: up to 4 files, 8 MiB each."
                },
                "kind": {
                    "type": "string",
                    "enum": ["post", "fyi", "ask", "blocker", "decision", "announce"],
                    "description": "`ask` needs `to`; `blocker` rings operator + lead."
                }
            },
            "required": ["verb"]
        }),
        // It changes the host's shared state - who holds what - and nothing on the operator's
        // disk, no process and no network. `Session` is the class for that, and it is
        // unattended: a card per room verb would be a room nobody uses.
        Access::Session,
    )
}

/// The head's `room` schema in the shape a door asked for. `Today` is the bytes every build has
/// shipped; `OneOf` is those bytes with a branch per verb added beside them, and nothing else —
/// the description, the property list and the top-level `required` stay exactly as they are, so a
/// head on the other shape differs in one key and every other tool's entry is untouched.
pub fn head_schema_in(shape: RoomShape) -> ToolSchema {
    let mut schema = room_schema(HEAD_BEAT);
    if shape == RoomShape::OneOf {
        let branches = one_of_branches(&schema.parameters);
        schema.parameters["oneOf"] = Value::Array(branches);
    }
    schema
}

/// The `oneOf` branches, one per verb in [`READS`]: the verb as a `const`, the fields that verb
/// reads and no other, its required list, and `additionalProperties: false`. Each field definition
/// is the flat schema's stripped to the keys that decide what a call may hold: the prose each one
/// carries names the OTHER verbs, which a branch has no use for, and paying it 32 times over is
/// most of the ~1,900 tokens this shape costs the head.
fn one_of_branches(parameters: &Value) -> Vec<Value> {
    let props = parameters
        .get("properties")
        .and_then(|p| p.as_object())
        .expect("the room schema declares its properties");
    READS
        .iter()
        .map(|(verb, reads)| {
            let needs = needs_of(verb);
            let mut fields = serde_json::Map::new();
            fields.insert("verb".to_string(), json!({"type": "string", "const": verb}));
            for key in needs
                .iter()
                .chain(reads.iter().filter(|k| !needs.contains(k)))
            {
                // A param the door reads but the flat schema never declared (`read`'s `before`) has
                // no definition to carry, and a branch may not invent one. The gap is the flat
                // schema's, and `a_branch_carries_the_fields_the_verb_reads_and_no_other` names it.
                if let Some(def) = props.get(*key) {
                    fields.insert((*key).to_string(), bare_definition(def));
                }
            }
            let mut required: Vec<Value> = vec![json!("verb")];
            required.extend(needs.iter().map(|k| json!(*k)));
            json!({
                "type": "object",
                "properties": fields,
                "required": required,
                "additionalProperties": false
            })
        })
        .collect()
}

/// One property definition with its prose off: the keys that say what a call may hold.
fn bare_definition(def: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in ["type", "enum", "items"] {
        if let Some(v) = def.get(key) {
            out.insert(key.to_string(), v.clone());
        }
    }
    Value::Object(out)
}

impl Tool for RoomTool {
    fn schema(&self) -> ToolSchema {
        // The beat sentence comes from the link: a model told the wrong one loses its claim.
        room_schema(beat_sentence(self.link.beats_on_my_behalf()))
    }

    fn head_schema(&self) -> ToolSchema {
        room_schema(HEAD_BEAT)
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let workspace = ctx.backend.workspace_path().map(PathBuf::from);
        match dispatch(self.link.as_ref(), args, workspace.as_deref()) {
            Ok(said) => self.ok_with_note(said),
            Err(failure) => failure,
        }
    }
}

impl RoomTool {
    /// An ok result with whatever warning the link left for it, so a posted say whose mention
    /// reached nobody still says so on the tool row.
    fn ok_with_note(&self, said: String) -> Invocation {
        let inv = Invocation::ok(said);
        match self.link.take_note() {
            Some(note) => inv.with_note(note),
            None => inv,
        }
    }
}

/// The mime the room takes for a file, by name: one table, because the daemon and the bridge
/// both ask and two answers would drift. The five of `letibot_room::blob::MIMES`; `None` is a kind
/// the room does not take, so the caller refuses before uploading.
pub fn mime_of(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "txt" | "text" | "log" => "text/plain",
        _ => return None,
    })
}

/// The largest one attachment may be, and the bytes one `put_blob` part carries: the coordinator's
/// own numbers, restated because a bridge names only the protocol number from the room crate.
/// `the_attachment_table_is_the_rooms_allowlist` (harnessd) pins both to `letibot_room::blob`.
pub const MAX_ATTACHMENT: usize = 8 * 1024 * 1024;
pub const PART_BYTES: usize = 512 * 1024;

/// The words a message carries once its files are on the room: a body names a picture
/// `![alt](blob:ID)`, so a file the sender did not name is referenced on its own line. A reference
/// the text already carries is left alone - the sender's words are not rewritten twice.
pub fn referenced(text: &str, files: &[(String, String)]) -> String {
    let mut out = text.to_string();
    for (id, name) in files {
        if out.contains(&format!("blob:{id}")) {
            continue;
        }
        out.push_str(&format!("\n![{name}](blob:{id})"));
    }
    out
}

/// The files a `say` names, resolved against the workspace this session works in. A path outside it
/// is refused here: the daemon reads these bytes on the session's behalf, and it may read no further
/// than the session itself may.
fn attachments_of(args: &Value, workspace: Option<&Path>) -> Result<Vec<String>, String> {
    let Some(v) = args.get("attachments").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let paths = v
        .as_array()
        .ok_or("`attachments` must be an array of file paths")?;
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let Some(workspace) = workspace else {
        return Err(
            "this session has no workspace, so there is no directory an attachment may be read \
             from — nothing was uploaded"
                .to_string(),
        );
    };
    let root = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let mut out = Vec::new();
    for p in paths {
        let raw = p
            .as_str()
            .ok_or("`attachments` must be an array of file paths")?;
        if raw.trim().is_empty() {
            return Err("`attachments` holds an empty path — nothing was uploaded".to_string());
        }
        let full = root.join(raw);
        // Canonicalised where the file is there, so a symlink out of the workspace is the path it
        // really names; a path that does not exist fails the `is_file` below either way.
        let full = full.canonicalize().unwrap_or(full);
        if !full.starts_with(&root) {
            return Err(format!(
                "`{raw}` is outside this session's workspace `{}`, so it is not a file this \
                 session may send — nothing was uploaded",
                root.display()
            ));
        }
        if !full.is_file() {
            return Err(format!(
                "`{raw}` is not a file this session can read — nothing was uploaded"
            ));
        }
        if mime_of(raw).is_none() {
            return Err(format!(
                "`{raw}` is not a kind the room carries: a picture (`png`, `jpeg`, `gif`, `webp`) \
                 or a text file — nothing was uploaded"
            ));
        }
        out.push(full.to_string_lossy().into_owned());
    }
    Ok(out)
}

/// The tool's whole decision with no context, which is what the tests drive: the rule that a
/// verb without its field never reaches the room cannot be asserted through an `InvokeCtx`.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn dispatch(
    link: &dyn RoomLink,
    args: &Value,
    workspace: Option<&Path>,
) -> Result<String, Invocation> {
    let verb = args
        .get("verb")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    // A `kind` with no `verb` is a say: the caller said what KIND of line it wanted and left the
    // verb out. Only a say kind counts - any other word with no verb is still no verb.
    let verb = match verb.is_empty() {
        false => verb,
        true => match args.get("kind").and_then(|v| v.as_str()).map(str::trim) {
            Some(k) if SAY_KINDS.contains(&k) => "say".to_string(),
            _ => String::new(),
        },
    };
    if verb.is_empty() {
        // One call to copy when the params already carry a line: `say` is the verb whose whole job
        // is one. With nothing to say there is no call to guess, and no list of verbs to pick from.
        if nonempty(args, "text") || nonempty(args, "body") {
            let mut guess = args.clone();
            guess["verb"] = json!("say");
            return Err(Invocation::failed("no verb", send(&guess, &[], &[])));
        }
        return Err(Invocation::failed(
            "no verb",
            "the `room` tool needs a `verb`, and this call carries no line to put one on: the verbs \
             and their fields are in its schema - nothing was sent to the room.",
        ));
    }
    // `dm` is the verb two models reached for and the MCP door most used: it says a line in the
    // channel between two seats, so it is a `say` whose room is the dm. The daemon sees the `say`
    // it has always seen, and every rule below that reads `room: dm` reads this call too.
    let verb_was_dm = verb == DM;
    let verb = if verb_was_dm { "say".to_string() } else { verb };
    // `say` carries `text` and `post` carries `body`. A caller that writes the other word means
    // the same line, so the door copies it into the field the room reads: the frame the daemon
    // sees is the one it has always seen.
    let mut rewritten = text_alias(&verb, args);
    if verb_was_dm {
        let mut as_dm = rewritten.take().unwrap_or_else(|| args.clone());
        as_dm["room"] = json!(DM);
        rewritten = Some(as_dm);
    }
    let args = match rewritten.as_ref() {
        Some(a) => a,
        None => args,
    };
    // A param whose whole job is to carry words, on a verb that does not read it, is the line under
    // the wrong name: a `says` on a `say`, a `question` on an `ask`. It is folded into the verb's
    // own words field and said - the usage report counted 45 calls that answered ok and lost part
    // of the message exactly this way. Only a param that points at a thing is refused, below.
    let folded = fold_words(&verb, args);
    let args = match &folded {
        Some(f) => &f.call,
        None => args,
    };
    // The required field of each verb, checked here so a model that forgot one is told
    // which, in the room's own words, rather than by a refusal from three layers down.
    let missing = match verb.as_str() {
        "post" if !nonempty(args, "tag") => Some("tag"),
        "post" if !nonempty(args, "body") => Some("body"),
        "claim" | "queue" if !nonempty(args, "tag") => Some("tag"),
        "claim_item" | "beat" | "done" | "item" => {
            if item_of(args).is_none() {
                Some("item")
            } else {
                None
            }
        }
        "waiting" => {
            if item_of(args).is_none() {
                Some("item")
            } else {
                None
            }
        }
        "abandon" => {
            if item_of(args).is_none() {
                Some("item")
            } else if !nonempty(args, "why") {
                Some("why")
            } else {
                None
            }
        }
        "dispute" => {
            if item_of(args).is_none() {
                Some("item")
            } else if !nonempty(args, "says") {
                Some("says")
            } else {
                None
            }
        }
        "say" if room_is_dm(args) && !nonempty(args, "to") => {
            // `dm` is not a room to post in: it is the channel between two seats, and the other
            // one is `to`. `UnknownChatRoom` from three layers down read as a bad room name.
            return Err(Invocation::failed(
                "a dm needs `to` - the seat it is for",
                send(args, &[], &["to"]),
            ));
        }
        "say" if !nonempty(args, "text") => Some("text"),
        "ask" if !nonempty(args, "text") => Some("text"),
        "say"
            if args.get("kind").and_then(|v| v.as_str()).map(str::trim) == Some("ask")
                && !nonempty(args, "to") =>
        {
            // The kind is what needs `to`, not `say`; the sentence is one and the call is one.
            return Err(Invocation::failed(
                "an ask (`kind: ask`) needs `to` - the one who owes the answer",
                send(args, &[], &["to"]),
            ));
        }
        "own" | "accept" | "release" | "hand" if !nonempty(args, "scope") => Some("scope"),
        "hand" if !nonempty(args, "to") => Some("to"),
        "answer" | "decline" => {
            if args.get("ask").and_then(|v| v.as_u64()).is_none() {
                Some("ask")
            } else if !nonempty(args, "text") {
                Some("text")
            } else {
                None
            }
        }
        "invite" if !nonempty(args, "room") => Some("room"),
        "invite" if !nonempty(args, "session") => Some("session"),
        "leave" if !nonempty(args, "room") => Some("room"),
        "rule" => {
            if args.get("question").and_then(|v| v.as_u64()).is_none() {
                Some("question")
            } else if !nonempty(args, "decision") {
                Some("decision")
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(field) = missing {
        return Err(Invocation::failed(
            format!("`{verb}` needs `{field}`"),
            send(args, &[], &[field]),
        ));
    }
    if verb == "ask" && !(nonempty(args, "path") || nonempty(args, "topic") || nonempty(args, "to"))
    {
        return Err(Invocation::failed(
            "`ask` names who to ask",
            send(args, &[], &["to"]),
        ));
    }
    // A param the verb reads nowhere and cannot fold is one the room has no use for. It is refused
    // - an ok answer that dropped it is the failure the usage report counted 74 times - and the
    // refusal is one sentence and the one call that works.
    if let Some(unread) = unread_of(&verb, args) {
        return Err(unread);
    }
    let files = match attachments_of(args, workspace) {
        Ok(files) => files,
        Err(why) => return Err(Invocation::failed("`attachments` was not uploaded", why)),
    };
    // The daemon reads the bytes, so it is given paths resolved against this workspace and nothing
    // it has to guess a directory from.
    let with;
    let args = if files.is_empty() {
        args
    } else {
        with = {
            let mut a = args.clone();
            a["attachments"] = json!(files);
            a
        };
        &with
    };
    link.call(&verb, args)
        .map(|said| match &folded {
            // The words it would have lost are named, so the caller knows the line it sent.
            Some(f) => format!(
                "{said} — folded {} into `{}`",
                f.names
                    .iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", "),
                f.into
            ),
            None => said,
        })
        .map_err(|why| Invocation::failed(format!("the room refused `{verb}`"), why))
}

fn nonempty(args: &Value, key: &str) -> bool {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

/// The dm channel's room name, which is `letibot_room::chat::DM_ROOM`; the room crate is above
/// this one, so the word is repeated rather than the dependency added.
const DM: &str = "dm";

/// Is the room this call names the dm channel?
fn room_is_dm(args: &Value) -> bool {
    args.get("room")
        .and_then(|v| v.as_str())
        .map(|r| r.trim() == DM)
        .unwrap_or(false)
}

/// `say` takes `text` and `post` takes `body`. When the caller filled the other one and left this
/// one out, the call's `text`/`body` is moved to the field the room reads, so the wire keeps its
/// shape; `None` when there is nothing to move.
fn text_alias(verb: &str, args: &Value) -> Option<Value> {
    let (want, alias) = match verb {
        "say" => ("text", "body"),
        "post" => ("body", "text"),
        _ => return None,
    };
    if nonempty(args, want) || !nonempty(args, alias) {
        return None;
    }
    let mut moved = args.clone();
    moved[want] = args[alias].clone();
    Some(moved)
}

fn item_of(args: &Value) -> Option<u64> {
    args.get("item").and_then(|v| v.as_u64())
}

/// Every verb this tool knows and the params it reads, as the daemon's `request_of` reads them.
/// `claim` and `claim_item` read `text` because the daemon acks the claim with it. `body` on a
/// `say` and `text` on a `post` are the alias above, so they are read too. A verb missing here is
/// one the room refuses by name, which is a better sentence than a param list invented for it.
const READS: &[(&str, &[&str])] = &[
    ("post", &["tag", "body", "text"]),
    ("claim", &["tag", "text"]),
    ("claim_item", &["item", "text"]),
    ("beat", &["item"]),
    ("waiting", &["item", "text"]),
    ("done", &["item"]),
    ("abandon", &["item", "why"]),
    ("dispute", &["item", "says"]),
    ("rule", &["question", "decision", "to", "why"]),
    ("queue", &["tag"]),
    ("item", &["item"]),
    ("holding", &["session"]),
    ("reminders", &[]),
    ("questions", &[]),
    (
        "say",
        &[
            "room",
            "text",
            "body",
            "to",
            "thread",
            "todo",
            "queue",
            "evidence",
            "attachments",
            "kind",
        ],
    ),
    ("ask", &["room", "to", "path", "topic", "text"]),
    (
        "read",
        &["room", "since", "last", "thread", "before", "check"],
    ),
    ("answer", &["ask", "text"]),
    ("decline", &["ask", "text"]),
    ("asks", &[]),
    ("rooms", &[]),
    ("roster", &["room"]),
    ("who", &["all"]),
    ("invite", &["room", "session"]),
    ("leave", &["room", "session"]),
    ("archive", &["room"]),
    ("unarchive", &["room"]),
    ("own", &["scope", "ttl", "thread"]),
    ("hand", &["scope", "to", "text"]),
    ("accept", &["scope"]),
    ("release", &["scope"]),
    ("status", &["text", "ttl"]),
];

/// What each verb refuses the call without, in the order the `missing` check in [`dispatch`] asks,
/// one entry per verb in [`READS`]. The `oneOf` head's branch requires exactly these, and
/// `a_branch_requires_what_the_verb_refuses_without` reads both tables out of the door itself: for
/// every verb it takes one field out of a complete call and asks whether `dispatch` refuses it and
/// by which name, so neither table can drift from the check.
///
/// Three refusals are not one field and so are not here: a `say` whose `room` is the dm needs `to`,
/// an `ask` must name who to ask (`path`, `topic` or `to`), and a `post` whose line was written in
/// `text` is folded into `body` before the check runs. A branch cannot say a conditional in one
/// `required` list, so the door keeps refusing the first two, and the `post` branch is stricter than
/// the door in the one call where the alias would have saved it.
const NEEDS: &[(&str, &[&str])] = &[
    ("post", &["tag", "body"]),
    ("claim", &["tag"]),
    ("claim_item", &["item"]),
    ("beat", &["item"]),
    ("waiting", &["item"]),
    ("done", &["item"]),
    ("abandon", &["item", "why"]),
    ("dispute", &["item", "says"]),
    ("rule", &["question", "decision"]),
    ("queue", &["tag"]),
    ("item", &["item"]),
    ("holding", &[]),
    ("reminders", &[]),
    ("questions", &[]),
    ("say", &["text"]),
    ("ask", &["text"]),
    ("read", &[]),
    ("answer", &["ask", "text"]),
    ("decline", &["ask", "text"]),
    ("asks", &[]),
    ("rooms", &[]),
    ("roster", &[]),
    ("who", &[]),
    ("invite", &["room", "session"]),
    ("leave", &["room"]),
    ("archive", &[]),
    ("unarchive", &[]),
    ("own", &["scope"]),
    ("hand", &["scope", "to"]),
    ("accept", &["scope"]),
    ("release", &["scope"]),
    ("status", &[]),
];

/// The fields `verb` refuses a call without.
fn needs_of(verb: &str) -> &'static [&'static str] {
    NEEDS
        .iter()
        .find(|(v, _)| *v == verb)
        .map(|(_, f)| *f)
        .unwrap_or(&[])
}

/// The params `verb` reads; `None` for a verb this tool does not know, which is the room's to
/// refuse.
fn reads_of(verb: &str) -> Option<&'static [&'static str]> {
    READS.iter().find(|(v, _)| *v == verb).map(|(_, p)| *p)
}

/// The one call to send instead of the refused one: these params with the ones the verb cannot use
/// taken out, and any field the verb needs shown as the hole to fill. One call, never a list of
/// alternatives to choose between - a confused model picks the wrong one and asks again.
fn send(args: &Value, drop: &[&str], fill: &[&str]) -> String {
    let mut call = args.clone();
    if let Some(fields) = call.as_object_mut() {
        for key in drop {
            fields.remove(*key);
        }
        for key in fill {
            fields.entry(*key).or_insert_with(|| json!("..."));
        }
    }
    format!(
        "Send `{}`.",
        serde_json::to_string(&call).unwrap_or_else(|_| String::from("{}"))
    )
}

/// Whether a param carries something the caller meant to say. `null`, a blank string, an empty
/// array and an empty object carry nothing that could be lost, so they are not refused.
fn carries_words(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    }
}

/// The params whose whole job is to carry the message. A verb that reads none of them was handed
/// the line under the wrong name, so it is folded into the verb's own words field. A param that
/// points at a thing - `item`, `room`, `evidence` - is not words and stays refused.
const MESSAGE_WORDS: &[&str] = &["says", "body", "question", "topic"];

/// The field a verb's words ride in, for the verbs that carry a line.
fn words_field(verb: &str) -> Option<&'static str> {
    match verb {
        "say" | "ask" => Some("text"),
        "post" => Some("body"),
        _ => None,
    }
}

/// A call with its words folded in: the call to send, the field they went to, and the params that
/// gave them.
struct Folded {
    call: Value,
    into: &'static str,
    names: Vec<&'static str>,
}

/// Fold every message-text param `verb` does not read into its words field, after whatever the
/// caller already wrote there. `None` when there is nothing to fold.
fn fold_words(verb: &str, args: &Value) -> Option<Folded> {
    let into = words_field(verb)?;
    let reads = reads_of(verb)?;
    let mut names: Vec<&'static str> = Vec::new();
    let mut call = args.clone();
    for word in MESSAGE_WORDS {
        if reads.contains(word) || !nonempty(args, word) {
            continue;
        }
        let said = args[*word].as_str().unwrap_or("").trim().to_string();
        let had = call
            .get(into)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        call[into] = json!(match had.is_empty() {
            true => said,
            false => format!("{had} {said}"),
        });
        names.push(*word);
    }
    // Their new home is the words field, so the params themselves go: left in place, the call
    // below would carry a param the verb does not read and refuse the fold it just made.
    if let Some(fields) = call.as_object_mut() {
        for word in &names {
            fields.remove(*word);
        }
    }
    if names.is_empty() {
        return None;
    }
    Some(Folded { call, into, names })
}

/// The params of this call that `verb` reads nowhere and `fold_words` could not place, as the
/// refusal naming one of them and the one call that works. `None` when every param is read.
fn unread_of(verb: &str, args: &Value) -> Option<Invocation> {
    let reads = reads_of(verb)?;
    let mut unread: Vec<&str> = args
        .as_object()?
        .iter()
        .filter(|(key, value)| {
            *key != "verb" && !reads.contains(&key.as_str()) && carries_words(value)
        })
        .map(|(key, _)| key.as_str())
        .collect();
    if unread.is_empty() {
        return None;
    }
    // The order the caller wrote them in is the map's, not the room's; sorting keeps one call
    // naming one param.
    unread.sort_unstable();
    let param = unread[0];
    Some(Invocation::failed(
        format!("`{verb}` reads no `{param}`, and nothing was sent to the room"),
        send(args, &unread, &[]),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A link that records what it was asked and answers in its own words - the tool's contract,
    /// with no daemon and no socket.
    struct Recorder {
        seen: Mutex<Vec<(String, Value)>>,
        answer: Result<String, String>,
        note: Option<String>,
    }

    impl Recorder {
        fn new(answer: Result<&str, &str>) -> Arc<Recorder> {
            Arc::new(Recorder {
                seen: Mutex::new(Vec::new()),
                answer: answer.map(|s| s.to_string()).map_err(|s| s.to_string()),
                note: None,
            })
        }

        fn noting(answer: Result<&str, &str>, note: &str) -> Arc<Recorder> {
            Arc::new(Recorder {
                seen: Mutex::new(Vec::new()),
                answer: answer.map(|s| s.to_string()).map_err(|s| s.to_string()),
                note: Some(note.to_string()),
            })
        }
    }

    impl RoomLink for Recorder {
        fn call(&self, verb: &str, args: &Value) -> Result<String, String> {
            self.seen
                .lock()
                .unwrap()
                .push((verb.to_string(), args.clone()));
            self.answer.clone()
        }

        fn take_note(&self) -> Option<String> {
            self.note.clone()
        }
    }

    fn invoke(link: Arc<dyn RoomLink>, args: Value) -> (bool, String) {
        invoke_in(link, args, None)
    }

    /// The same, with the workspace a session works in: an attachment is resolved against it.
    fn invoke_in(
        link: Arc<dyn RoomLink>,
        args: Value,
        workspace: Option<&std::path::Path>,
    ) -> (bool, String) {
        match dispatch(link.as_ref(), &args, workspace) {
            Ok(said) => (true, said),
            Err(failure) => (
                false,
                match &failure.outcome {
                    letibot_transcript::ToolOutcome::Failed { reason } => {
                        format!("{} — {}", reason, failure.payload)
                    }
                    other => format!("{other:?} — {}", failure.payload),
                },
            ),
        }
    }

    /// A session sends a picture it can read, and no other file on the disk: the daemon reads these
    /// bytes on the session's behalf, so the directory it may read from is the one it works in.
    #[test]
    fn an_attachment_outside_the_workspace_is_refused() {
        let root =
            std::env::temp_dir().join(format!("letibot-room-attach-tool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join("shots")).expect("a workspace");
        let shot = ws.join("shots/shot.png");
        std::fs::write(&shot, b"\x89PNG\r\n\x1a\n-ish").expect("a picture");
        let outside = root.join("outside.png");
        std::fs::write(&outside, b"x").expect("a file outside");

        // A path inside the workspace is resolved and handed on as the absolute file it names.
        let link = Recorder::new(Ok("said #1"));
        let (ok, text) = invoke_in(
            link.clone(),
            json!({"verb": "say", "text": "look", "attachments": ["shots/shot.png"]}),
            Some(&ws),
        );
        assert!(ok, "{text}");
        let seen = link.seen.lock().unwrap();
        let sent = seen[0].1["attachments"][0].as_str().unwrap_or("");
        assert_eq!(
            sent,
            shot.to_string_lossy(),
            "resolved against the workspace"
        );
        drop(seen);

        for (named, want) in [
            (outside.to_string_lossy().into_owned(), "outside"),
            ("../outside.png".to_string(), "outside"),
            ("/etc/passwd".to_string(), "outside"),
        ] {
            let link = Recorder::new(Err("never"));
            let (ok, text) = invoke_in(
                link.clone(),
                json!({"verb": "say", "text": "look", "attachments": [named]}),
                Some(&ws),
            );
            assert!(!ok, "{named} must be refused: {text}");
            assert!(
                text.contains(want) || text.contains("outside this session's workspace"),
                "{named}: {text}"
            );
            assert!(
                link.seen.lock().unwrap().is_empty(),
                "nothing is uploaded: {text}"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What backs a claim about the world is a `say`'s, and it reaches the room as it was written.
    /// Any other verb that carries one is refused before the room is asked, with the one call that
    /// works - the same call without the param it cannot use.
    #[test]
    fn evidence_is_a_say_thing_and_reaches_the_room() {
        let link = Recorder::new(Ok("said #1"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "say", "text": "landed", "evidence": "m-7"}),
        );
        assert!(ok, "{text}");
        assert_eq!(link.seen.lock().unwrap()[0].1["evidence"], "m-7");
        let link = Recorder::new(Err("never"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "post", "tag": "ram", "body": "8 GB", "evidence": "m-7"}),
        );
        assert!(!ok && text.contains("`post` reads no `evidence`"), "{text}");
        assert!(
            text.contains(r#"Send `{"verb":"post","tag":"ram","body":"8 GB"}`"#),
            "the one call that works: {text}"
        );
        assert!(
            link.seen.lock().unwrap().is_empty(),
            "the room was not asked"
        );
    }

    /// `check` is a `read`'s: it reaches the link with the read, and a `say` that carries one is
    /// refused with the call that drops it.
    #[test]
    fn check_is_a_read_thing_and_reaches_the_room() {
        let link = Recorder::new(Ok("#4 ...\ncheck: nothing to check"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "read", "room": "host", "check": true}),
        );
        assert!(ok, "{text}");
        assert_eq!(link.seen.lock().unwrap()[0].1["check"], true);
        let link = Recorder::new(Err("never"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "say", "text": "landed", "check": true}),
        );
        assert!(!ok && text.contains("`say` reads no `check`"), "{text}");
        assert!(
            text.contains(r#"Send `{"verb":"say","text":"landed"}`"#),
            "the one call that works: {text}"
        );
        assert!(
            link.seen.lock().unwrap().is_empty(),
            "the room was not asked"
        );
    }

    /// The case the usage report counted 34 times: a `say` that carries a `says`, which only
    /// `dispute` reads. Those are the message, so the door folds them into the line and says it
    /// sent them - one round, not a refusal the model has to work out.
    #[test]
    fn a_says_on_a_say_is_folded_into_the_line_and_said() {
        let link = Recorder::new(Ok("said #1"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "say", "text": "the port is 5433", "says": "still on it"}),
        );
        assert!(ok, "{text}");
        assert_eq!(
            link.seen.lock().unwrap()[0].1["text"],
            "the port is 5433 still on it",
            "appended after what the caller wrote"
        );
        assert!(text.contains("folded `says` into `text`"), "{text}");
        // With no `text` of its own the folded param IS the line.
        let link = Recorder::new(Ok("said #2"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "say", "says": "the port is 5433"}),
        );
        assert!(ok, "{text}");
        assert_eq!(link.seen.lock().unwrap()[0].1["text"], "the port is 5433");
    }

    /// A `question` on an `ask` and a `topic` on a `say` are the line under the wrong name; a
    /// param that points at a thing is not, and is refused with the call that drops it.
    #[test]
    fn a_words_param_the_verb_does_not_read_is_folded_and_a_thing_param_is_not() {
        for (args, want) in [
            (
                json!({"verb": "ask", "to": "rano", "question": "which port?"}),
                "which port?",
            ),
            (
                json!({"verb": "say", "topic": "the ram",
                       "text": "it is still short"}),
                "it is still short the ram",
            ),
            (
                json!({"verb": "post", "tag": "ram", "says": "8 GB free by friday"}),
                "8 GB free by friday",
            ),
        ] {
            let link = Recorder::new(Ok("said #1"));
            let (ok, text) = invoke(link.clone(), args.clone());
            assert!(ok, "{args}: {text}");
            let field = match args["verb"].as_str().unwrap_or("") {
                "post" => "body",
                _ => "text",
            };
            assert_eq!(link.seen.lock().unwrap()[0].1[field], want, "{args}");
        }
        // A number is not words: `dispute` reads no `question`, and the row it means is a thing.
        let link = Recorder::new(Err("never"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "dispute", "item": 7, "says": "not mine", "question": 12}),
        );
        assert!(
            !ok && text.contains("`dispute` reads no `question`"),
            "{text}"
        );
        assert!(
            !text.contains("\"question\""),
            "the corrected call drops it: {text}"
        );
        assert!(
            link.seen.lock().unwrap().is_empty(),
            "the room was not asked: {text}"
        );
    }

    /// Every param the verb reads goes through as written, an empty one is nothing to lose, and
    /// one it reads nowhere is refused with the call minus that param.
    #[test]
    fn every_param_the_verb_reads_is_accepted_and_the_rest_are_named() {
        for (args, want) in [
            // Read by other verbs, none of them this one: a thing, not words.
            (
                json!({"verb": "read", "room": "host", "item": 7}),
                "`read` reads no `item`",
            ),
            (
                json!({"verb": "answer", "ask": 1, "text": "5433", "room": "host"}),
                "`answer` reads no `room`",
            ),
            // A word no verb of the room reads at all.
            (
                json!({"verb": "say", "text": "landed", "host": "lab2x1"}),
                "`say` reads no `host`",
            ),
        ] {
            let link = Recorder::new(Err("never"));
            let (ok, text) = invoke(link.clone(), args);
            assert!(!ok, "{text}");
            assert!(text.contains(want), "`{want}` is not in it: {text}");
            assert_eq!(
                text.matches("Send `").count(),
                1,
                "one call, never a list: {text}"
            );
            assert!(
                link.seen.lock().unwrap().is_empty(),
                "the room was not asked: {text}"
            );
        }
        // An empty param carries nothing that could be lost, so it is neither folded nor refused.
        let link = Recorder::new(Ok("said #1"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "say", "text": "landed", "says": "  "}),
        );
        assert!(ok, "{text}");
        assert!(!text.contains("folded"), "nothing was folded: {text}");
        assert_eq!(link.seen.lock().unwrap()[0].1["text"], "landed");
        // `body` beside `text` is the alias, and the room gets the `text` the caller wrote.
        let link = Recorder::new(Ok("said #2"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "say", "text": "the port is 5433", "body": "the port is 5433"}),
        );
        assert!(ok, "{text}");
        assert!(!text.contains("folded"), "the alias is not a fold: {text}");
        assert_eq!(
            link.seen.lock().unwrap()[0].1["text"],
            "the port is 5433",
            "the alias did not overwrite it"
        );
    }

    /// `dm` is the verb two models reached for and the MCP door most used: it says a line in the
    /// channel between two seats, so it needs the addressee and reaches the room as a `say` whose
    /// room is the dm.
    #[test]
    fn dm_is_a_verb_that_says_in_the_dm_and_needs_a_to() {
        let link = Recorder::new(Ok("said #1 in [dm]"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "dm", "to": "rano", "text": "which port?"}),
        );
        assert!(ok, "{text}");
        {
            let seen = link.seen.lock().unwrap();
            assert_eq!(seen[0].0, "say", "the wire keeps the verb the room reads");
            assert_eq!(seen[0].1["room"], "dm", "and the room it names");
            assert_eq!(seen[0].1["to"], "rano");
        }
        // Its words may be in `body`, as a `say`'s may.
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "dm", "to": "rano", "body": "the port is 5433"}),
        );
        assert!(ok, "{text}");
        assert_eq!(link.seen.lock().unwrap()[1].1["text"], "the port is 5433");
    }

    /// A call with no addressee cannot be guessed at: it is refused, and the refusal is one
    /// sentence and ONE call - the hole shown, no alternatives to choose between.
    #[test]
    fn an_ambiguous_call_is_refused_with_one_corrected_call() {
        let link = Recorder::new(Err("never"));
        let (ok, text) = invoke(link.clone(), json!({"verb": "dm", "text": "which port?"}));
        assert!(!ok, "{text}");
        assert!(text.contains("a dm needs `to`"), "{text}");
        assert!(
            text.contains(r#"Send `{"verb":"dm","text":"which port?","room":"dm","to":"..."}`"#),
            "the one call, with the hole shown: {text}"
        );
        assert_eq!(
            text.matches("Send `").count(),
            1,
            "a refusal names one call: {text}"
        );
        assert!(!text.contains(" or "), "no alternatives: {text}");
        assert!(
            link.seen.lock().unwrap().is_empty(),
            "the room was not asked: {text}"
        );
    }

    #[test]
    fn the_description_is_clean_and_fits_the_prompt() {
        let tool = RoomTool::new(Arc::new(NoRoom));
        let s = tool.schema();
        assert_eq!(s.name, TOOL);
        assert_eq!(crate::schema::lint_description(&s.description), vec![]);
        assert_eq!(s.access, Access::Session);
        // The budgets the trim set: the whole schema is what a context pays for, every turn.
        let params = s.parameters.to_string().len();
        assert!(s.description.len() <= 800, "{} bytes", s.description.len());
        assert!(params <= 2450, "{params} bytes of parameters");
        assert!(!s.description.contains('\u{2014}'), "no em dash");
    }

    /// The host room's rule is said where a seat reads before its first call, and the box's owner
    /// is named as readable: a seat that found the rule by being refused spent a round trip in the
    /// box's room, and one that found no owner in `who` concluded that nobody owned the box.
    #[test]
    fn the_description_says_what_the_host_room_takes_and_where_the_owner_is() {
        let s = RoomTool::new(Arc::new(NoRoom)).schema();
        assert!(
            s.description.contains("`host`: name `@name`"),
            "{}",
            s.description
        );
        assert!(s.description.contains("else refused"), "{}", s.description);
        assert!(
            s.description.contains("`who` names each box's owner"),
            "{}",
            s.description
        );
    }

    /// The ownership verbs need their scope, and a hand its receiver, before the room is asked.
    #[test]
    fn ownership_verbs_need_a_scope_and_a_hand_its_receiver() {
        let link = Recorder::new(Ok("you own `docs/**`"));
        for verb in ["own", "accept", "release", "hand"] {
            let (ok, text) = invoke(link.clone(), json!({"verb": verb}));
            assert!(!ok && text.contains("`scope`"), "{verb}: {text}");
        }
        let (ok, text) = invoke(link.clone(), json!({"verb": "hand", "scope": "docs/**"}));
        assert!(!ok && text.contains("`to`"), "{text}");
        let (ok, _) = invoke(
            link.clone(),
            json!({"verb": "own", "scope": "docs/**", "ttl": 30}),
        );
        assert!(ok);
        let seen = link.seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "only the complete call reached the room");
        assert_eq!(seen[0].0, "own");
        let s = RoomTool::new(Arc::new(NoRoom)).schema();
        let verbs = s.parameters["properties"]["verb"]["enum"].to_string();
        for v in ["own", "hand", "accept", "release", "status"] {
            assert!(verbs.contains(&format!("\"{v}\"")), "{v} is in the schema");
        }
    }

    /// The standing rule is said once per context, here, and nowhere else in the schema.
    #[test]
    fn the_standing_rule_is_in_the_description_once() {
        let s = RoomTool::new(Arc::new(NoRoom)).schema();
        assert_eq!(s.description.matches(STANDING_RULE).count(), 1);
        assert!(!s.parameters.to_string().contains("end the turn"));
        assert!(STANDING_RULE.len() <= 220, "{} bytes", STANDING_RULE.len());
    }

    /// Only a package is told to keep its plans out of the project room.
    #[test]
    fn a_package_is_told_not_to_post_plans_to_the_project_room() {
        assert!(head_context(true, true).ends_with(PACKAGE_RULE));
        assert!(!head_context(true, false).contains("package"));
    }

    /// An ask is settled by its own verb and by nothing else: `answer` and `decline` name the ask and
    /// the words, and a call missing either never reaches the room.
    #[test]
    fn answering_needs_the_ask_and_the_words_and_is_named_in_the_schema() {
        let link = Recorder::new(Ok("ask #4211 settled"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "answer", "ask": 4211, "text": "5433"}),
        );
        assert!(ok, "{text}");
        assert_eq!(text, "ask #4211 settled");
        {
            let seen = link.seen.lock().unwrap();
            assert_eq!(seen[0].0, "answer");
            assert_eq!(seen[0].1["ask"], json!(4211));
        }
        for (args, field) in [
            (json!({"verb": "answer", "text": "5433"}), "ask"),
            (json!({"verb": "decline", "ask": 4211}), "text"),
        ] {
            let link = Recorder::new(Ok("never"));
            let (ok, text) = invoke(link.clone(), args);
            assert!(!ok, "{text}");
            assert!(text.contains(field), "{text}");
            assert!(
                link.seen.lock().unwrap().is_empty(),
                "nothing is sent to the room"
            );
        }
        // And the schema names them, so a model reading the tool knows the door exists.
        let schema = RoomTool::new(Arc::new(NoRoom)).schema();
        let verbs: Vec<&str> = schema.parameters["properties"]["verb"]["enum"]
            .as_array()
            .expect("an enum of verbs")
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        for want in ["asks", "answer", "decline"] {
            assert!(verbs.contains(&want), "`{want}` is not a verb: {verbs:?}");
        }
        assert!(schema.parameters["properties"]["ask"].is_object());
    }

    /// `ask` puts a question to an owner: a `path`, a `topic` or a session, and the words. A call
    /// that names nobody never reaches the room, and the schema says which fields there are.
    #[test]
    fn ask_names_a_scope_or_a_session_and_the_question() {
        let link = Recorder::new(Ok("ask #3 (`s-a`: \"which port?\") - open"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "ask", "path": "crates/room/src/server.rs", "text": "which port?"}),
        );
        assert!(ok, "{text}");
        {
            let seen = link.seen.lock().unwrap();
            assert_eq!(seen[0].0, "ask");
            assert_eq!(seen[0].1["path"], json!("crates/room/src/server.rs"));
        }
        let link = Recorder::new(Ok("ask #4 (`s-b`: \"which user?\") - open"));
        let (ok, _) = invoke(
            link.clone(),
            json!({"verb": "ask", "topic": "wire", "text": "which user?"}),
        );
        assert!(ok);
        assert_eq!(link.seen.lock().unwrap()[0].1["topic"], json!("wire"));
        // Nothing named, nothing sent - and the sentence says what to name.
        for args in [
            json!({"verb": "ask", "text": "anyone?"}),
            json!({"verb": "ask", "path": "crates/room/**"}),
        ] {
            let link = Recorder::new(Ok("never"));
            let (ok, text) = invoke(link.clone(), args);
            assert!(!ok, "{text}");
            assert!(
                link.seen.lock().unwrap().is_empty(),
                "the room was not asked"
            );
        }
        let schema = RoomTool::new(Arc::new(NoRoom)).schema();
        let verbs = schema.parameters["properties"]["verb"]["enum"].to_string();
        assert!(verbs.contains("\"ask\""), "{verbs}");
        for field in ["path", "topic", "to", "text"] {
            assert!(
                schema.parameters["properties"][field].is_object(),
                "`{field}` is a field"
            );
        }
    }

    /// A call with a line in it and no verb is refused with the one call that says it; a call with
    /// nothing in it is refused with a sentence, because there is no call to guess.
    #[test]
    fn the_no_verb_refusal_gives_one_call_or_points_at_the_schema() {
        let link = Recorder::new(Ok("never"));
        let (ok, text) = invoke(link.clone(), json!({}));
        assert!(!ok, "{text}");
        assert!(text.contains("its schema"), "{text}");
        assert_eq!(
            text.matches("Send `").count(),
            0,
            "nothing to correct into one call: {text}"
        );
        let link = Recorder::new(Ok("never"));
        let (ok, text) = invoke(link.clone(), json!({"body": "the port is 5433"}));
        assert!(!ok, "{text}");
        assert!(
            text.contains(r#"Send `{"body":"the port is 5433","verb":"say"}`"#),
            "the one call: {text}"
        );
        assert!(
            link.seen.lock().unwrap().is_empty(),
            "the room was not asked"
        );
    }

    /// `room: dm` is the channel between two seats, not a room to post in. The refusal three
    /// layers down said `dm is not a room you can see`, which reads as a room name to fix.
    #[test]
    fn a_dm_room_with_no_to_is_refused_as_a_missing_addressee() {
        let link = Recorder::new(Err("`dm` is not a room you can see"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "say", "text": "which port?", "room": "dm"}),
        );
        assert!(!ok, "{text}");
        assert!(text.contains("a dm needs `to`"), "{text}");
        assert!(!text.contains("not a room you can see"), "{text}");
        assert!(
            text.contains(r#"Send `{"verb":"say","text":"which port?","room":"dm","to":"..."}`"#),
            "the one call that works, still a dm: {text}"
        );
        assert!(
            link.seen.lock().unwrap().is_empty(),
            "the room was not asked: {text}"
        );
        // With the addressee it is a dm, and it reaches the room as one.
        let link = Recorder::new(Ok("said #1 in [dm]"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "say", "text": "which port?", "room": "dm", "to": "rano"}),
        );
        assert!(ok, "{text}");
        assert_eq!(link.seen.lock().unwrap()[0].1["room"], "dm");
    }

    /// `say` carries `text` and `post` carries `body`. A caller that fills the other word means the
    /// same line, so the door moves it and the frame the daemon reads keeps its shape.
    #[test]
    fn a_body_said_and_a_text_posted_reach_the_room_in_their_verbs_field() {
        let link = Recorder::new(Ok("said #1"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "say", "body": "the port is 5433"}),
        );
        assert!(ok, "{text}");
        {
            let seen = link.seen.lock().unwrap();
            assert_eq!(seen[0].0, "say");
            assert_eq!(seen[0].1["text"], "the port is 5433", "said as `text`");
        }
        let link = Recorder::new(Ok("posted #1 under `ram`"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "post", "tag": "ram", "text": "8 GB"}),
        );
        assert!(ok, "{text}");
        {
            let seen = link.seen.lock().unwrap();
            assert_eq!(seen[0].0, "post");
            assert_eq!(seen[0].1["body"], "8 GB", "posted as `body`");
        }
        // Neither verb takes an empty one of either: the refusal still names the field.
        for args in [
            json!({"verb": "say"}),
            json!({"verb": "say", "body": "  "}),
            json!({"verb": "post", "tag": "ram"}),
        ] {
            let link = Recorder::new(Ok("never"));
            let (ok, text) = invoke(link, args);
            assert!(!ok, "{text}");
        }
    }

    /// A `kind` with no `verb` is a say: the caller named what KIND of line it wanted. A word that
    /// is not a say kind is still no verb, and an `ask` kind still asks for its `to`.
    #[test]
    fn a_kind_with_no_verb_is_a_say() {
        for kind in SAY_KINDS {
            let link = Recorder::new(Ok("said #1"));
            let args = json!({"kind": kind, "text": "the port is 5433", "to": "rano"});
            let (ok, text) = invoke(link.clone(), args);
            assert!(ok, "{kind}: {text}");
            let seen = link.seen.lock().unwrap();
            assert_eq!(seen[0].0, "say", "{kind} was said");
            assert_eq!(seen[0].1["kind"], kind);
        }
        // Not a say kind: the no-verb refusal, not a say with a kind the room cannot read.
        let link = Recorder::new(Ok("never"));
        let (ok, text) = invoke(link.clone(), json!({"kind": "chatter", "text": "hi"}));
        assert!(!ok, "{text}");
        assert!(text.contains("no verb"), "{text}");
        assert!(
            link.seen.lock().unwrap().is_empty(),
            "the room was not asked"
        );
        // The ask kind keeps its own rule through the fallback.
        let link = Recorder::new(Ok("never"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"kind": "ask", "text": "which port?", "room": "host"}),
        );
        assert!(!ok, "{text}");
        assert!(text.contains("an ask (`kind: ask`) needs `to`"), "{text}");
        assert!(
            link.seen.lock().unwrap().is_empty(),
            "the room was not asked"
        );
    }

    /// The 4000-byte cap was learned by refusal, 43 of them: it is now in the schema, on both
    /// fields that carry a message.
    #[test]
    fn the_schema_names_the_message_cap() {
        let s = RoomTool::new(Arc::new(NoRoom)).schema();
        let params = s.parameters.to_string();
        assert!(params.contains("4000 bytes"), "{params}");
        for field in ["text", "body"] {
            assert!(
                s.parameters["properties"][field]["description"]
                    .as_str()
                    .is_some_and(|d| d.contains("4000 bytes")),
                "`{field}` does not say the cap: {}",
                s.parameters["properties"][field]
            );
        }
    }

    /// The beat paragraph is the link's, and the two links say opposite things: the sentence a
    /// model reads is chosen by the answer, so both answers are reachable and pinned here.
    #[test]
    fn the_description_says_whether_the_daemon_beats_on_my_behalf() {
        let none = RoomTool::new(Arc::new(NoRoom)).schema().description;
        assert!(
            none.contains("Nothing beats for you"),
            "a registry with no room must not promise a beat: {none}"
        );
        assert!(!none.contains("Your daemon beats"), "{none}");

        let real = RoomTool::new(Recorder::new(Ok("posted #1")) as Arc<dyn RoomLink>)
            .schema()
            .description;
        assert!(
            real.contains("Your daemon beats your claims while a turn runs"),
            "a real link is the daemon beating, and the model has to be told: {real}"
        );
        assert!(!real.contains("Nothing beats for you"), "{real}");
    }

    #[test]
    fn a_verb_is_handed_to_the_daemon_with_its_arguments() {
        let link = Recorder::new(Ok("posted #1 under `ram`"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "post", "tag": "ram", "body": "8 GB"}),
        );
        assert!(ok, "{text}");
        assert_eq!(text, "posted #1 under `ram`");
        let seen = link.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "post");
        assert_eq!(seen[0].1["tag"], "ram");
    }

    /// A room can be put away and found again from the model's own door: the listing carries the
    /// archive state, and the two verbs take no argument because the room is the session's own
    /// unless it names another.
    #[test]
    fn the_archive_verbs_and_the_listing_reach_the_room() {
        let link = Recorder::new(Ok("`project/ab12` is archived"));
        for verb in ["rooms", "archive", "unarchive"] {
            let (ok, text) = invoke(link.clone(), json!({"verb": verb}));
            assert!(ok, "{verb}: {text}");
        }
        let seen = link.seen.lock().unwrap();
        let verbs: Vec<&str> = seen.iter().map(|s| s.0.as_str()).collect();
        assert_eq!(verbs, vec!["rooms", "archive", "unarchive"]);
        assert!(
            seen[1].1.get("room").is_none(),
            "no room named is the session's own: {:?}",
            seen[1].1
        );
    }

    #[test]
    fn a_verb_missing_its_field_is_refused_here_and_nothing_is_sent() {
        for (args, field) in [
            (json!({"verb": "post", "tag": "ram"}), "body"),
            (json!({"verb": "claim"}), "tag"),
            (json!({"verb": "beat"}), "item"),
            (json!({"verb": "abandon", "item": 1}), "why"),
            (json!({"verb": "rule", "question": 1}), "decision"),
            (json!({"verb": ""}), "verb"),
        ] {
            let link = Recorder::new(Ok("never"));
            let (ok, text) = invoke(link.clone(), args);
            assert!(!ok, "a verb without its field must fail: {text}");
            assert!(text.contains(field), "it must name `{field}`: {text}");
            assert!(
                link.seen.lock().unwrap().is_empty(),
                "nothing reaches the room: {text}"
            );
        }
    }

    /// A `say`'s kind reaches the room, and an `ask` without a target never does: a question
    /// nobody was asked is not a held ask, so the model is told which field it is missing.
    #[test]
    fn a_kind_reaches_the_room_and_an_ask_names_its_target_first() {
        let link = Recorder::new(Ok("said"));
        for kind in ["fyi", "blocker", "decision", "announce", "post"] {
            let (ok, text) = invoke(
                link.clone(),
                json!({"verb": "say", "text": "the port is 5433", "kind": kind}),
            );
            assert!(ok, "{kind}: {text}");
        }
        let seen = link.seen.lock().unwrap();
        assert_eq!(seen.len(), 5, "each say reached the room once");
        for (i, kind) in ["fyi", "blocker", "decision", "announce", "post"]
            .iter()
            .enumerate()
        {
            assert_eq!(seen[i].1["kind"], json!(kind), "the kind is handed over");
        }
        drop(seen);
        let link = Recorder::new(Ok("never"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "say", "text": "which port?", "kind": "ask"}),
        );
        assert!(!ok && text.contains("`to`"), "{text}");
        assert!(
            link.seen.lock().unwrap().is_empty(),
            "the room was not asked"
        );
        let (ok, text) = invoke(
            link,
            json!({"verb": "say", "text": "which port?", "kind": "ask", "to": "serenedb"}),
        );
        assert!(ok, "{text}");
        // The schema names every kind a caller may write, and the tool's own list is the same.
        let s = RoomTool::new(Arc::new(NoRoom)).schema();
        let listed = s.parameters["properties"]["kind"]["enum"].to_string();
        for kind in super::SAY_KINDS {
            assert_eq!(kind, kind.trim());
            assert!(
                listed.contains(&format!("\"{kind}\"")),
                "{kind} is in the schema"
            );
        }
    }

    /// `roster` is how a session learns a handle without first being written to: it is in the
    /// schema, the description says so, and it reaches the room with the room named.
    #[test]
    fn roster_is_a_verb_the_description_names_and_it_reaches_the_room() {
        let s = RoomTool::new(Arc::new(NoRoom)).schema();
        let verbs = s.parameters["properties"]["verb"]["enum"].to_string();
        assert!(verbs.contains("\"roster\""), "{verbs}");
        assert!(
            s.description.contains("`roster` lists a room"),
            "{}",
            s.description
        );
        assert!(
            s.description
                .contains("`who` lists chat targets as `name@box · doing`"),
            "{}",
            s.description
        );
        let link = Recorder::new(Ok("in `host`, 2 member(s)"));
        let (ok, text) = invoke(link.clone(), json!({"verb": "roster", "room": "host"}));
        assert!(ok, "{text}");
        let seen = link.seen.lock().unwrap();
        assert_eq!(seen[0].0, "roster");
        assert_eq!(seen[0].1["room"], "host");
    }

    /// An ask with no `to` is refused for its kind and not for the verb: a model that read "`say`
    /// needs `to`" took it for the verb's rule and stopped saying anything in a room at all. The
    /// refusal is one sentence and the one call that adds the addressee.
    #[test]
    fn an_ask_without_to_names_the_kind_and_one_call() {
        let link = Recorder::new(Ok("never"));
        let (ok, text) = invoke(
            link.clone(),
            json!({"verb": "say", "text": "which port?", "kind": "ask", "room": "host"}),
        );
        assert!(!ok, "{text}");
        assert!(
            text.contains("an ask (`kind: ask`) needs `to` - the one who owes the answer"),
            "{text}"
        );
        assert!(
            text.contains(
                r#"Send `{"verb":"say","text":"which port?","kind":"ask","room":"host","to":"..."}`"#
            ),
            "the one call that works: {text}"
        );
        assert_eq!(
            text.matches("Send `").count(),
            1,
            "a refusal names one call: {text}"
        );
        assert!(!text.contains("`say` needs `to`"), "{text}");
        assert!(
            link.seen.lock().unwrap().is_empty(),
            "the room was not asked"
        );
    }

    /// A warning the link left rides the ok result as a note, not a refusal.
    #[test]
    fn a_note_the_link_left_rides_the_ok_result() {
        let link = Recorder::noting(
            Ok("said #1 in [host], woke: nobody; @arango reached nobody - nearest: rano-session"),
            "@arango reached nobody - nearest: rano-session",
        );
        let tool = RoomTool::new(link);
        let inv = tool.ok_with_note(
            "said #1 in [host], woke: nobody; @arango reached nobody - nearest: rano-session"
                .to_string(),
        );
        assert_eq!(inv.outcome, letibot_transcript::ToolOutcome::Ok);
        assert_eq!(
            inv.notes,
            vec!["@arango reached nobody - nearest: rano-session".to_string()]
        );
    }

    /// The ask refusal names the field once, in backticks, and does not say the same sentence
    /// twice: the model sees the reason and the payload one after the other.
    #[test]
    fn an_ask_without_to_names_the_field_once() {
        let link = Recorder::new(Ok("never"));
        let (ok, text) = invoke(
            link,
            json!({"verb": "say", "text": "which port?", "kind": "ask", "room": "host"}),
        );
        assert!(!ok, "{text}");
        assert_eq!(text.matches("needs `to`").count(), 1, "{text}");
        assert_eq!(text.matches("an ask (`kind: ask`)").count(), 1, "{text}");
    }

    /// A refusal the room sends back is said once too, not as the reason and the payload alike.
    #[test]
    fn a_room_refusal_is_not_repeated_as_the_reason_and_the_payload() {
        let link = Recorder::new(Err("tag `ram` is held by `s-b` on #2 for 40s"));
        let (ok, text) = invoke(link, json!({"verb": "claim", "tag": "ram"}));
        assert!(!ok, "{text}");
        assert_eq!(text.matches("held by `s-b`").count(), 1, "{text}");
    }

    #[test]
    fn a_refusal_from_the_room_is_a_refusal_and_not_a_failure_of_the_tool() {
        let link = Recorder::new(Err("tag `ram` is held by `s-b` on #2 for 40s"));
        let (ok, text) = invoke(link, json!({"verb": "claim", "tag": "ram"}));
        assert!(!ok);
        assert!(text.contains("held by `s-b`"), "{text}");
    }

    #[test]
    fn a_registry_with_no_room_says_so_in_words() {
        let (ok, text) = invoke(Arc::new(NoRoom), json!({"verb": "claim", "tag": "ram"}));
        assert!(!ok);
        assert!(text.contains("harnessd --room"), "{text}");
        assert!(!NoRoom.beats_on_my_behalf());
    }

    /// A session with no room is told how the box gets one, because the launcher starts a
    /// coordinator when none serves and a refusal that stopped naming it would send the model
    /// looking for a socket it cannot start.
    #[test]
    fn a_session_with_no_room_is_told_which_verb_starts_one() {
        let (ok, text) = invoke(Arc::new(NoRoom), json!({"verb": "queue", "tag": "ram"}));
        assert!(!ok);
        assert!(text.contains("letibot --room"), "{text}");
    }

    /// The refusal must not claim the socket was missing at open: on a box whose coordinator was
    /// up the whole time, a model reads that as *the room is down, wait*.
    #[test]
    fn a_refusal_does_not_blame_a_coordinator_that_is_running() {
        let (ok, text) = invoke(Arc::new(NoRoom), json!({"verb": "rooms"}));
        assert!(!ok);
        for wrong in [
            "no socket was there when this session opened",
            "A session opened after the coordinator starts has one",
            "the box's coordinator is a daemon of its own",
        ] {
            assert!(!text.contains(wrong), "`{wrong}` is not true of it: {text}");
        }
        // What IS true: nothing opened a room for it, and the doors that reach one.
        assert!(text.contains("nothing opened one for it"), "{text}");
        assert!(text.contains("its project's room"), "{text}");
        assert!(text.contains("`task_message`"), "{text}");
    }

    // --- the `oneOf` head shape -------------------------------------------------------------

    /// The verbs the flat schema offers, in its own order.
    fn schema_verbs(schema: &ToolSchema) -> Vec<String> {
        schema.parameters["properties"]["verb"]["enum"]
            .as_array()
            .expect("the room schema enumerates its verbs")
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    }

    /// The branches, or a failure that says the shape never landed.
    fn branches(schema: &ToolSchema) -> Vec<Value> {
        schema.parameters["oneOf"]
            .as_array()
            .unwrap_or_else(|| panic!("no `oneOf` in the room parameters"))
            .clone()
    }

    /// A call per verb that fills every field that verb reads, each with a value of the type the
    /// schema declares. The two tests below take one field out at a time, so the fixture being
    /// complete is what makes either half mean anything.
    fn complete_call(verb: &str) -> Value {
        let mut call = serde_json::Map::new();
        call.insert("verb".to_string(), json!(verb));
        for field in reads_of(verb).unwrap_or(&[]) {
            call.insert(
                field.to_string(),
                match *field {
                    "item" | "since" | "last" | "thread" | "question" | "ask" | "before" => {
                        json!(1)
                    }
                    "check" | "all" => json!(true),
                    "attachments" => json!([]),
                    "kind" => json!("fyi"),
                    "decision" => json!("retry"),
                    _ => json!("a line"),
                },
            );
        }
        // A `say`'s `body` and a `post`'s `text` are the alias of the field the verb needs, and the
        // door folds one into the other before it checks. A fixture carrying both could never show
        // what the verb refuses without, so the alias stays out of it; the narrowing it leaves on
        // the branch is said in `the_words_alias_is_looser_in_the_door_than_in_the_branch`.
        match verb {
            "say" => {
                call.remove("body");
            }
            "post" => {
                call.remove("text");
            }
            _ => {}
        }
        Value::Object(call)
    }

    #[test]
    fn the_oneof_head_stands_one_branch_per_verb() {
        let oneof = head_schema_in(RoomShape::OneOf);
        let got = branches(&oneof);
        // The schema's own verb list is the source: a verb with no branch is a call the grammar
        // cannot build, and a branch for no verb is dead weight in every head.
        let verbs = schema_verbs(&oneof);
        assert_eq!(got.len(), verbs.len(), "one branch per verb");
        let mut seen: Vec<&str> = got
            .iter()
            .map(|b| b["properties"]["verb"]["const"].as_str().unwrap())
            .collect();
        seen.sort_unstable();
        let mut want: Vec<&str> = verbs.iter().map(|v| v.as_str()).collect();
        want.sort_unstable();
        assert_eq!(
            seen, want,
            "each verb once, and none the enum does not offer"
        );
        for branch in &got {
            let verb = branch["properties"]["verb"]["const"].as_str().unwrap();
            assert_eq!(
                branch["type"],
                json!("object"),
                "`{verb}`'s branch is an object"
            );
            assert_eq!(
                branch["additionalProperties"],
                json!(false),
                "`{verb}` takes nothing its branch does not name"
            );
        }
    }

    /// The pin the shape is worth its ~1,900 tokens for: a branch requires a field for every verb
    /// that refuses a call without it, and for no other. Both directions go through `dispatch`, so
    /// the branch cannot drift from the door that answers the call.
    #[test]
    fn a_branch_requires_what_the_verb_refuses_without() {
        for branch in branches(&head_schema_in(RoomShape::OneOf)) {
            let verb = branch["properties"]["verb"]["const"].as_str().unwrap();
            let required: Vec<&str> = branch["required"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            let complete = complete_call(verb);
            // The fixture itself reaches the room, or the two halves below prove nothing.
            let (ok, text) = invoke(Recorder::new(Ok("said")), complete.clone());
            assert!(ok, "a complete `{verb}` must be accepted: {text}");
            for field in &required {
                if *field == "verb" {
                    continue;
                }
                let mut cut = complete.clone();
                cut.as_object_mut().unwrap().remove(*field);
                let link = Recorder::new(Ok("never"));
                let (ok, text) = invoke(link.clone(), cut);
                assert!(!ok, "`{verb}` without `{field}` must be refused");
                assert!(text.contains(field), "it must name `{field}`: {text}");
                assert!(
                    link.seen.lock().unwrap().is_empty(),
                    "nothing reaches the room: {text}"
                );
            }
            // And every field the branch does NOT require is one the door takes the call without.
            for key in complete.as_object().unwrap().keys() {
                if key == "verb" || required.contains(&key.as_str()) {
                    continue;
                }
                let mut cut = complete.clone();
                cut.as_object_mut().unwrap().remove(key);
                let (ok, text) = invoke(Recorder::new(Ok("said")), cut);
                assert!(
                    ok,
                    "`{verb}` without the optional `{key}` must be accepted: {text}"
                );
            }
        }
    }

    /// A branch carries its verb's own fields and nobody else's: the verb as a `const`, then the
    /// fields `READS` says that verb reads, each with the flat schema's definition minus the prose.
    #[test]
    fn a_branch_carries_the_fields_the_verb_reads_and_no_other() {
        let flat = head_schema_in(RoomShape::Today);
        let declared: Vec<&str> = flat.parameters["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(|k| k.as_str())
            .collect();
        let mut undeclared: Vec<String> = Vec::new();
        for (branch, (verb, reads)) in branches(&head_schema_in(RoomShape::OneOf))
            .iter()
            .zip(READS)
        {
            let props = branch["properties"].as_object().unwrap();
            let keys: Vec<&str> = props.keys().map(|k| k.as_str()).collect();
            let needs = needs_of(verb);
            let mut want: Vec<&str> = vec!["verb"];
            want.extend(needs.iter().copied());
            want.extend(
                reads
                    .iter()
                    .filter(|k| !needs.contains(k) && declared.contains(k)),
            );
            assert_eq!(
                keys, want,
                "`{verb}`'s branch carries its own fields, required first"
            );
            for field in *reads {
                if !declared.contains(field) {
                    undeclared.push(format!("{verb}.{field}"));
                }
            }
            // No branch carries prose: the flat description names the OTHER verbs, which a branch
            // has no use for, and paying it 32 times over is most of the cost the A/B measured.
            for (key, def) in props {
                assert!(
                    def.get("description").is_none(),
                    "`{verb}.{key}` carries no description"
                );
            }
        }
        // The one field the door reads that the flat schema never declared, named so it cannot grow
        // in silence: a branch may not invent a definition for it, so `read`'s `before` stays the
        // flat schema's gap rather than turning into a field the grammar refuses.
        assert_eq!(
            undeclared,
            vec!["read.before".to_string()],
            "`read`'s `before` is the only read the schema never declared"
        );
    }

    /// The shape adds one key. Everything else is the bytes every build has shipped, including the
    /// description's 800-byte budget and the runtime schema a seat validates with.
    #[test]
    fn the_oneof_shape_adds_one_key_and_touches_nothing_else() {
        let today = head_schema_in(RoomShape::Today);
        let oneof = head_schema_in(RoomShape::OneOf);
        assert_eq!(
            today.parameters.get("oneOf"),
            None,
            "the shipped shape has no `oneOf`"
        );
        assert_eq!(
            oneof.description, today.description,
            "the description is not the shape's to move"
        );
        // The 800-byte budget in `the_description_is_clean_and_fits_the_prompt` is the RUNTIME
        // schema's, and the head has never been inside it: `HEAD_BEAT` is 30 bytes longer than the
        // runtime sentence, so the head's description is 827 today. What the shape must not do is
        // move it, which is what the line above says; the head it must equal is the shipped one.
        assert_eq!(
            today.description,
            RoomTool::new(Arc::new(NoRoom)).head_schema().description,
            "today's shape is the head a seat opens with"
        );
        for key in ["type", "properties", "required"] {
            assert_eq!(
                oneof.parameters[key], today.parameters[key],
                "`{key}` stays the flat one"
            );
        }
        // A session's head and the runtime schema an MCP seat or the bridge advertises are Today's
        // bytes: the shape only reaches a head a door asked for, and nothing validates a call with
        // it — `crate::args` reads `properties` to salvage a malformed call and does not read
        // branches, which is one more reason the flat list stays exactly where it is.
        let tool = RoomTool::new(Arc::new(NoRoom));
        assert_eq!(tool.head_schema().parameters, today.parameters);
        assert_eq!(tool.schema().parameters, today.parameters);
    }

    /// The A/B measured the room tool at 1,109 tokens flat and 2,981 with the branches on the
    /// darwin tokenizer: about 2.7 times, ~1,900 tokens. Loose enough to survive a verb being added,
    /// tight enough that putting the descriptions back into every branch fails it.
    #[test]
    fn the_oneof_branches_cost_about_1900_tokens_and_no_prose() {
        let flat = head_schema_in(RoomShape::Today).parameters.to_string();
        let oneof = head_schema_in(RoomShape::OneOf).parameters.to_string();
        assert!(oneof.len() > flat.len(), "the branches cost something");
        assert!(oneof.len() <= 12_000, "{} bytes of parameters", oneof.len());
        // And the flat tool's own budget is untouched by any of this.
        assert!(flat.len() <= 2450, "{flat} bytes of parameters");
    }

    /// The narrowings the grammar imposes that the door does not, named rather than discovered by a
    /// model on such a head.
    #[test]
    fn the_words_alias_is_looser_in_the_door_than_in_the_branch() {
        let got = branches(&head_schema_in(RoomShape::OneOf));
        let say = got
            .iter()
            .find(|b| b["properties"]["verb"]["const"] == json!("say"))
            .unwrap();
        // The door takes a `say` whose line is in `body` and a `post` whose line is in `text`; the
        // branch requires the field it names, so on such a head the alias can no longer stand in.
        assert_eq!(
            say["required"],
            json!(["verb", "text"]),
            "a `say` branch requires `text`"
        );
        let post = got
            .iter()
            .find(|b| b["properties"]["verb"]["const"] == json!("post"))
            .unwrap();
        assert_eq!(post["required"], json!(["verb", "tag", "body"]));
        // The alias is still a field the verb reads, so it is in the branch beside the required one.
        assert!(
            say["properties"].get("body").is_some(),
            "`say` still reads `body`"
        );
        // `dm` is a verb the door accepts and the enum never offered, so it has no branch: one fewer
        // invented verb, and no lost way to reach the dm, which is `say` with `room: dm`.
        assert!(
            !got.iter()
                .any(|b| b["properties"]["verb"]["const"] == json!(DM)),
            "`dm` is not a branch"
        );
        let (ok, _) = invoke(
            Recorder::new(Ok("said")),
            json!({"verb": DM, "text": "x", "to": "a@b"}),
        );
        assert!(ok, "the door still takes `dm`");
    }
}
