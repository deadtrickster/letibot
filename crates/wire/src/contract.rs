//! The bodies of the fences head-api writes, as types. The bridge builds each fence from these, and
//! the TypeScript types and JSON schema are generated from each type's field table, so a key one
//! head draws and another cannot see is visible in one place.
//!
//! Field order is wire order: with serde_json's `preserve_order` (on in the bridge) the bytes
//! follow it, and the goldens pin them.

use serde::Serialize;
use serde_json::Value;

/// A field's type, as much as the generated TypeScript and schema need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ty {
    Str,
    Int,
    Bool,
    StrList,
    /// Any JSON value: a tool's arguments, a route's request body.
    Any,
    /// One of these strings.
    OneOf(&'static [&'static str]),
    /// Another described type.
    Obj(&'static str),
    /// A list of another described type.
    List(&'static str),
    /// Any finite JSON number, signed or fractional.
    Num,
    /// A list of numbers, where `null` is a gap.
    NumList,
    /// One component of the `letibot-ui` language (`crate::ui`).
    Node,
    /// A list of components.
    Nodes,
}

/// One key of a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub name: &'static str,
    pub ty: Ty,
    /// Absent unless it applies. Additive keys are optional.
    pub optional: bool,
    /// Present, and may be `null`.
    pub nullable: bool,
}

pub(crate) const fn f(name: &'static str, ty: Ty) -> Field {
    Field {
        name,
        ty,
        optional: false,
        nullable: false,
    }
}

pub(crate) const fn opt(name: &'static str, ty: Ty) -> Field {
    Field {
        name,
        ty,
        optional: true,
        nullable: false,
    }
}

const fn null(name: &'static str, ty: Ty) -> Field {
    Field {
        name,
        ty,
        optional: false,
        nullable: true,
    }
}

/// A type with a field table.
pub trait Described: Serialize {
    const NAME: &'static str;
    /// The fence whose body this is, for the top-level types.
    const FENCE: Option<&'static str> = None;
    const FIELDS: &'static [Field];

    /// The JSON value, through `Value` so key order follows the build's serde_json features exactly
    /// as the `json!` builders did.
    fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("a contract serialises")
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

// --- letibot-card -------------------------------------------------------------------------------

/// The oracle's verdict on a permission, as a card carries it. `cites` stays even when empty: a
/// verdict that cites nothing must read as such.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Advice {
    pub consulted: bool,
    /// `admit`, `refuse`, `ask` or `unavailable`.
    pub would: String,
    pub by: String,
    pub basis: String,
    pub cites: Vec<String>,
    pub unsure: Option<String>,
    pub latency_ms: u64,
}

impl Described for Advice {
    const NAME: &'static str = "Advice";
    const FIELDS: &'static [Field] = &[
        f("consulted", Ty::Bool),
        f(
            "would",
            Ty::OneOf(&["admit", "refuse", "ask", "unavailable"]),
        ),
        f("by", Ty::Str),
        f("basis", Ty::Str),
        f("cites", Ty::StrList),
        null("unsure", Ty::Str),
        f("latency_ms", Ty::Int),
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CardOption {
    pub number: u64,
    pub label: String,
    /// The daemon's option id; `null` for a question's choice.
    pub option_id: Option<String>,
    /// `choice` for a question, else the daemon's option kind (`allow_once`, ...).
    pub kind: String,
    pub disabled: bool,
    /// The glob an own `allow_always` rung grants.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
}

impl Described for CardOption {
    const NAME: &'static str = "CardOption";
    const FIELDS: &'static [Field] = &[
        f("number", Ty::Int),
        f("label", Ty::Str),
        null("option_id", Ty::Str),
        f("kind", Ty::Str),
        f("disabled", Ty::Bool),
        opt("rule", Ty::Str),
    ];
}

/// A card: a permission, a question, or a value ask (`masked`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Card {
    pub version: u64,
    /// `permission`, `question`, `sudo` or `secret`.
    pub kind: String,
    /// Only on a value ask, and then always true.
    #[serde(skip_serializing_if = "is_false")]
    pub masked: bool,
    pub title: String,
    pub body: String,
    pub because: String,
    pub target: String,
    pub options: Vec<CardOption>,
    pub options_note: String,
    pub reply: bool,
    pub free_text: bool,
    pub settled: bool,
    pub note: String,
    /// When a value ask's helper gives up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advice: Option<Advice>,
    #[serde(flatten)]
    pub owner: Owner,
}

/// Whose card it is. A board question names the seat that asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Owner {
    /// `session`, `board` or `elsewhere`.
    pub owner: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seat: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seat_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board_row: Option<String>,
}

impl Owner {
    pub fn session() -> Owner {
        Owner {
            owner: "session".into(),
            seat: None,
            seat_id: None,
            board_row: None,
        }
    }
}

impl Described for Card {
    const NAME: &'static str = "CardFence";
    const FENCE: Option<&'static str> = Some(crate::fence::CARD);
    const FIELDS: &'static [Field] = &[
        f("version", Ty::Int),
        f("kind", Ty::Str),
        opt("masked", Ty::Bool),
        f("title", Ty::Str),
        f("body", Ty::Str),
        f("because", Ty::Str),
        f("target", Ty::Str),
        f("options", Ty::List("CardOption")),
        f("options_note", Ty::Str),
        f("reply", Ty::Bool),
        f("free_text", Ty::Bool),
        f("settled", Ty::Bool),
        f("note", Ty::Str),
        opt("deadline_ms", Ty::Int),
        opt("advice", Ty::Obj("Advice")),
        f("owner", Ty::OneOf(&["session", "board", "elsewhere"])),
        opt("seat", Ty::Str),
        opt("seat_id", Ty::Str),
        opt("board_row", Ty::Str),
    ];
}

// --- letibot-tool -------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffLine {
    /// `context`, `add` or `del`.
    pub op: &'static str,
    /// The 1-based line on each side, `null` on the side that has none.
    pub old: Option<u64>,
    pub new: Option<u64>,
    pub text: String,
}

impl Described for DiffLine {
    const NAME: &'static str = "DiffLine";
    const FIELDS: &'static [Field] = &[
        f("op", Ty::OneOf(&["context", "add", "del"])),
        null("old", Ty::Int),
        null("new", Ty::Int),
        f("text", Ty::Str),
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hunk {
    /// `0` when this side has no lines, as `diff -u` spells it.
    pub old_start: u64,
    pub old_lines: u64,
    pub new_start: u64,
    pub new_lines: u64,
    pub lines: Vec<DiffLine>,
}

impl Described for Hunk {
    const NAME: &'static str = "Hunk";
    const FIELDS: &'static [Field] = &[
        f("old_start", Ty::Int),
        f("old_lines", Ty::Int),
        f("new_start", Ty::Int),
        f("new_lines", Ty::Int),
        f("lines", Ty::List("DiffLine")),
    ];
}

/// One file a call changed, with its hunks within the diff budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileDiff {
    pub path: String,
    pub created: bool,
    /// The whole change's counts, correct even when `truncated`.
    pub added: u64,
    pub removed: u64,
    pub truncated: bool,
    pub hunks: Vec<Hunk>,
    /// The call did not apply: the sides are what it proposed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Described for FileDiff {
    const NAME: &'static str = "FileDiff";
    const FIELDS: &'static [Field] = &[
        f("path", Ty::Str),
        f("created", Ty::Bool),
        f("added", Ty::Int),
        f("removed", Ty::Int),
        f("truncated", Ty::Bool),
        f("hunks", Ty::List("Hunk")),
        opt("note", Ty::Str),
    ];
}

/// One tool call: a preview of its arguments and output, each bounded.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tool {
    pub version: u64,
    pub id: String,
    /// The raw tool id, which a chat parses as the tool's identity.
    pub name: String,
    pub target: String,
    pub outcome: &'static str,
    pub summary: String,
    pub output: String,
    pub output_bytes: u64,
    pub output_truncated: bool,
    /// The object the model sent, or its text bounded as a string when it was cut.
    pub args: Value,
    pub args_bytes: u64,
    pub args_truncated: bool,
    /// [`FileDiff`] bodies, as the bridge's diff budget built them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<Value>,
    /// The spill store's 16-hex locator, when the result went there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spill: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The MCP server the tool was mounted from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// When the call started running, in epoch ms. Absent when no clock was recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<u64>,
    /// How long the call ran, start to result, in ms. Absent on refused calls and older rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

pub const TOOL_OUTCOMES: &[&str] = &[
    "ok",
    "abstained",
    "failed",
    "denied",
    "timeout",
    "not run",
    "backgrounded",
];

impl Described for Tool {
    const NAME: &'static str = "ToolFence";
    const FENCE: Option<&'static str> = Some(crate::fence::TOOL);
    const FIELDS: &'static [Field] = &[
        f("version", Ty::Int),
        f("id", Ty::Str),
        f("name", Ty::Str),
        f("target", Ty::Str),
        f("outcome", Ty::OneOf(TOOL_OUTCOMES)),
        f("summary", Ty::Str),
        f("output", Ty::Str),
        f("output_bytes", Ty::Int),
        f("output_truncated", Ty::Bool),
        f("args", Ty::Any),
        f("args_bytes", Ty::Int),
        f("args_truncated", Ty::Bool),
        opt("edits", Ty::List("FileDiff")),
        opt("spill", Ty::Str),
        opt("label", Ty::Str),
        opt("server", Ty::Str),
        opt("started_ms", Ty::Int),
        opt("duration_ms", Ty::Int),
    ];
}

// --- a branch, read against its base ------------------------------------------------------------

/// One file a branch changed against its base (`crate::branch`). `added` and `removed` are the
/// whole file's counts, correct even when `truncated` is set and the hunks were dropped; a binary
/// file has 0 and 0 and never hunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BranchFile {
    pub path: String,
    /// `added`, `modified` or `deleted`.
    pub status: &'static str,
    pub added: u64,
    pub removed: u64,
    pub binary: bool,
    /// Its hunks were over a budget (`crate::branch::MAX_FILE_LINES`) and are not here.
    pub truncated: bool,
    pub hunks: Vec<Hunk>,
}

impl Described for BranchFile {
    const NAME: &'static str = "BranchFile";
    const FIELDS: &'static [Field] = &[
        f("path", Ty::Str),
        f("status", Ty::OneOf(&["added", "modified", "deleted"])),
        f("added", Ty::Int),
        f("removed", Ty::Int),
        f("binary", Ty::Bool),
        f("truncated", Ty::Bool),
        f("hunks", Ty::List("Hunk")),
    ];
}

/// `GET /v1/sessions/{model}/diff`: what a worktree's branch did against its base, every file with
/// its counts and the hunks that travelled. `head` is what a note on a line is anchored to
/// (`crate::diffnotes`); when it has moved, the batch is refused rather than re-guessed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BranchDiff {
    pub worktree: String,
    /// `HEAD` when the worktree is detached.
    pub branch: String,
    /// The base's name: the upstream, or the branch whose merge base with the head was the newest.
    pub base: String,
    /// `upstream` or `branch`.
    pub base_from: &'static str,
    pub merge_base: String,
    pub head: String,
    pub commits: u64,
    pub added: u64,
    pub removed: u64,
    /// Some file's hunks were over a budget or cut by the byte cap and are not in the answer.
    pub truncated: bool,
    pub files: Vec<BranchFile>,
}

impl Described for BranchDiff {
    const NAME: &'static str = "BranchDiff";
    const FIELDS: &'static [Field] = &[
        f("worktree", Ty::Str),
        f("branch", Ty::Str),
        f("base", Ty::Str),
        f("base_from", Ty::OneOf(&["upstream", "branch"])),
        f("merge_base", Ty::Str),
        f("head", Ty::Str),
        f("commits", Ty::Int),
        f("added", Ty::Int),
        f("removed", Ty::Int),
        f("truncated", Ty::Bool),
        f("files", Ty::List("BranchFile")),
    ];
}

// --- letibot-files ------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileChange {
    pub path: String,
    pub added: u64,
    pub removed: u64,
    pub created: bool,
}

impl Described for FileChange {
    const NAME: &'static str = "FileChange";
    const FIELDS: &'static [Field] = &[
        f("path", Ty::Str),
        f("added", Ty::Int),
        f("removed", Ty::Int),
        f("created", Ty::Bool),
    ];
}

/// Every file a turn changed, once, in the order it first changed them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Files {
    pub version: u64,
    pub files: Vec<FileChange>,
}

impl Described for Files {
    const NAME: &'static str = "FilesFence";
    const FENCE: Option<&'static str> = Some(crate::fence::FILES);
    const FIELDS: &'static [Field] = &[f("version", Ty::Int), f("files", Ty::List("FileChange"))];
}

// --- letibot-media ------------------------------------------------------------------------------

pub const MEDIA_KINDS: &[&str] = &["image", "model", "video", "file"];

pub const MEDIA_PROPOSAL_STATES: &[&str] = &["proposed", "accepted", "rejected"];

/// A media item the model offers as an edit of something versioned, for the person to accept,
/// reject or edit. The answer goes back as `proposal::edit_line`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaProposal {
    /// The proposal's id, as its answer line names it.
    pub id: String,
    pub state: &'static str,
    /// The content version the edit was made on; accepting it on top of a later one asks first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_version: Option<u64>,
}

impl Described for MediaProposal {
    const NAME: &'static str = "MediaProposal";
    const FIELDS: &'static [Field] = &[
        f("id", Ty::Str),
        f("state", Ty::OneOf(MEDIA_PROPOSAL_STATES)),
        opt("base_version", Ty::Int),
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaItem {
    /// The opaque id the media route is asked by.
    pub id: String,
    pub kind: &'static str,
    pub mime: String,
    /// The file's name, never its path.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// The blob id the bytes are: a client fetches `…/blobs/{id}` and caches by it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    /// A video's poster frame, its own blob.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Whether the route can answer the bytes now. Always written; optional for older servers.
    pub available: bool,
    /// Set when the item is offered as an edit rather than made outright.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<MediaProposal>,
}

impl Described for MediaItem {
    const NAME: &'static str = "MediaItem";
    const FIELDS: &'static [Field] = &[
        f("id", Ty::Str),
        f("kind", Ty::OneOf(MEDIA_KINDS)),
        f("mime", Ty::Str),
        f("name", Ty::Str),
        opt("bytes", Ty::Int),
        opt("width", Ty::Int),
        opt("height", Ty::Int),
        opt("blob", Ty::Str),
        opt("poster", Ty::Str),
        opt("duration_ms", Ty::Int),
        opt("available", Ty::Bool),
        opt("proposal", Ty::Obj("MediaProposal")),
    ];
}

/// What one call made that a person can look at. No bytes: the media route brings them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Media {
    pub version: u64,
    pub call_id: String,
    pub items: Vec<MediaItem>,
}

impl Described for Media {
    const NAME: &'static str = "MediaFence";
    const FENCE: Option<&'static str> = Some(crate::fence::MEDIA);
    const FIELDS: &'static [Field] = &[
        f("version", Ty::Int),
        f("call_id", Ty::Str),
        f("items", Ty::List("MediaItem")),
    ];
}

// --- letibot-notice -----------------------------------------------------------------------------

/// The route a chat calls to pick a running turn up again.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NoticeFollow {
    pub method: &'static str,
    pub path: &'static str,
    pub body: Value,
}

impl Described for NoticeFollow {
    const NAME: &'static str = "NoticeFollow";
    const FIELDS: &'static [Field] =
        &[f("method", Ty::Str), f("path", Ty::Str), f("body", Ty::Any)];
}

pub const NOTICE_LEVELS: &[&str] = &["warn", "info", "error"];

/// One act a chat can take from a notice: a route and the JSON body it posts. The recovery offer's
/// one tap - the daemon never resumes the old turn by itself.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NoticeAction {
    /// A stable id a head keys its button on.
    pub id: String,
    /// The words on the button.
    pub label: String,
    pub method: &'static str,
    pub path: String,
    pub body: Value,
}

impl Described for NoticeAction {
    const NAME: &'static str = "NoticeAction";
    const FIELDS: &'static [Field] = &[
        f("id", Ty::Str),
        f("label", Ty::Str),
        f("method", Ty::Str),
        f("path", Ty::Str),
        f("body", Ty::Any),
    ];
}

/// One provider trouble, said to the person and never to the model.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Notice {
    pub version: u64,
    pub level: &'static str,
    pub code: String,
    pub text: String,
    /// `provider/model`, empty when the event names none.
    pub model: String,
    pub since_ms: u64,
    /// The notice's own identity, `code@ts`: a client dismisses the notice by it and keeps it
    /// dismissed until a new event gives a new one. Additive: an older daemon sends none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Only on `turn_continues`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow: Option<NoticeFollow>,
    /// Only on `provider_back`: the one tap that resumes the turn the outage stopped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<NoticeAction>,
}

impl Described for Notice {
    const NAME: &'static str = "NoticeFence";
    const FENCE: Option<&'static str> = Some(crate::fence::NOTICE);
    const FIELDS: &'static [Field] = &[
        f("version", Ty::Int),
        f("level", Ty::OneOf(NOTICE_LEVELS)),
        f("code", Ty::Str),
        f("text", Ty::Str),
        f("model", Ty::Str),
        f("since_ms", Ty::Int),
        opt("id", Ty::Str),
        opt("follow", Ty::Obj("NoticeFollow")),
        opt("action", Ty::Obj("NoticeAction")),
    ];
}

// --- letibot-delivery ---------------------------------------------------------------------------

/// A steer joined a running turn: the first block of the steer's own stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Delivery {
    pub version: u64,
    /// Always `steer` today.
    pub delivery: &'static str,
    pub turn_id: String,
}

impl Described for Delivery {
    const NAME: &'static str = "DeliveryFence";
    const FENCE: Option<&'static str> = Some(crate::fence::DELIVERY);
    const FIELDS: &'static [Field] = &[
        f("version", Ty::Int),
        f("delivery", Ty::OneOf(&["steer"])),
        f("turn_id", Ty::Str),
    ];
}

/// One described type, for the generator.
#[derive(Debug, Clone, Copy)]
pub struct Entry {
    pub name: &'static str,
    pub fence: Option<&'static str>,
    pub fields: &'static [Field],
}

const fn entry<T: Described>() -> Entry {
    Entry {
        name: T::NAME,
        fence: T::FENCE,
        fields: T::FIELDS,
    }
}

/// Every described type, nested types before the types that hold them.
pub const TYPES: &[Entry] = &[
    entry::<Advice>(),
    entry::<CardOption>(),
    entry::<Card>(),
    entry::<DiffLine>(),
    entry::<Hunk>(),
    entry::<FileDiff>(),
    entry::<BranchFile>(),
    entry::<BranchDiff>(),
    entry::<Tool>(),
    entry::<FileChange>(),
    entry::<Files>(),
    entry::<MediaProposal>(),
    entry::<MediaItem>(),
    entry::<Media>(),
    entry::<NoticeFollow>(),
    entry::<NoticeAction>(),
    entry::<Notice>(),
    entry::<Delivery>(),
];

/// What is wrong with `v` as a body of the named type: a missing required key or a value of the
/// wrong JSON kind, checked down through nested types. Unknown keys are allowed.
pub fn check(name: &str, v: &Value) -> Result<(), String> {
    let e = find(name).ok_or_else(|| format!("no type {name}"))?;
    let o = v
        .as_object()
        .ok_or_else(|| format!("{name} is not an object"))?;
    for fld in e.fields {
        let Some(x) = o.get(fld.name) else {
            if fld.optional {
                continue;
            }
            return Err(format!("{name} has no {}", fld.name));
        };
        if x.is_null() && fld.nullable {
            continue;
        }
        let ok = match fld.ty {
            Ty::Str => x.is_string(),
            Ty::Int => x.is_u64(),
            Ty::Bool => x.is_boolean(),
            Ty::StrList => x.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
            Ty::Any => true,
            Ty::OneOf(words) => x.as_str().is_some_and(|s| words.contains(&s)),
            Ty::Obj(n) => {
                check(n, x)?;
                true
            }
            Ty::List(n) => {
                for item in x
                    .as_array()
                    .ok_or_else(|| format!("{name}.{} is not a list", fld.name))?
                {
                    check(n, item)?;
                }
                true
            }
            Ty::Num => x.as_f64().is_some_and(f64::is_finite),
            Ty::NumList => x
                .as_array()
                .is_some_and(|a| a.iter().all(|n| n.is_null() || n.is_number())),
            Ty::Node => {
                check_node(x)?;
                true
            }
            Ty::Nodes => {
                for item in x
                    .as_array()
                    .ok_or_else(|| format!("{name}.{} is not a list", fld.name))?
                {
                    check_node(item)?;
                }
                true
            }
        };
        if !ok {
            return Err(format!("{name}.{} is {x}", fld.name));
        }
    }
    Ok(())
}

/// A component, checked as the type its `type` names.
fn check_node(v: &Value) -> Result<(), String> {
    let ty = v["type"]
        .as_str()
        .ok_or_else(|| format!("a component has no type: {v}"))?;
    let e = crate::ui::node(ty).ok_or_else(|| format!("unknown component type {ty}"))?;
    check(e.name, v)
}

/// Every described type: the fence bodies, then the component language's.
pub fn all() -> impl Iterator<Item = &'static Entry> {
    TYPES.iter().chain(crate::ui::TYPES.iter())
}

/// A described type by name.
pub fn find(name: &str) -> Option<&'static Entry> {
    all().find(|e| e.name == name)
}

/// The body type of a fence.
pub fn body_of(fence: &str) -> Option<&'static str> {
    all().find(|e| e.fence == Some(fence)).map(|e| e.name)
}

#[cfg(test)]
pub(crate) mod samples {
    //! Every type filled twice: each optional key present, and each absent. The field tables are
    //! checked against what serde writes for both.
    use super::*;
    use serde_json::json;

    pub fn full() -> Vec<(&'static str, Value)> {
        let advice = Advice {
            consulted: true,
            would: "admit".into(),
            by: "oracle".into(),
            basis: "asked for".into(),
            cites: vec!["run the gate".into()],
            unsure: Some("could_not_decide".into()),
            latency_ms: 12,
        };
        let option = CardOption {
            number: 1,
            label: "Allow".into(),
            option_id: Some("o1".into()),
            kind: "allow_always".into(),
            disabled: false,
            rule: Some("cargo *".into()),
        };
        let line = DiffLine {
            op: "add",
            old: Some(1),
            new: Some(2),
            text: "x".into(),
        };
        let hunk = Hunk {
            old_start: 1,
            old_lines: 1,
            new_start: 1,
            new_lines: 2,
            lines: vec![line.clone()],
        };
        let diff = FileDiff {
            path: "a.rs".into(),
            created: false,
            added: 1,
            removed: 0,
            truncated: false,
            hunks: vec![hunk.clone()],
            note: Some("not applied".into()),
        };
        let item = MediaItem {
            id: "m1".into(),
            kind: "image",
            mime: "image/png".into(),
            name: "a.png".into(),
            bytes: Some(3),
            width: Some(1),
            height: Some(1),
            blob: Some("b1".into()),
            poster: Some("b2".into()),
            duration_ms: Some(4),
            available: true,
            proposal: Some(MediaProposal {
                id: "p2".into(),
                state: "proposed",
                base_version: Some(3),
            }),
        };
        let follow = NoticeFollow {
            method: "POST",
            path: "/v1/chat/completions",
            body: json!({"stream": true}),
        };
        let action = NoticeAction {
            id: "retry".into(),
            label: "Resume the turn".into(),
            method: "POST",
            path: "/v1/sessions/s-1/verb".into(),
            body: json!({"line": "/retry"}),
        };
        vec![
            ("Advice", advice.to_value()),
            ("CardOption", option.to_value()),
            (
                "CardFence",
                Card {
                    version: 1,
                    kind: "sudo".into(),
                    masked: true,
                    title: "t".into(),
                    body: "b".into(),
                    because: String::new(),
                    target: String::new(),
                    options: vec![option],
                    options_note: String::new(),
                    reply: false,
                    free_text: false,
                    settled: false,
                    note: String::new(),
                    deadline_ms: Some(5),
                    advice: Some(advice),
                    owner: Owner {
                        owner: "board".into(),
                        seat: Some("s@b".into()),
                        seat_id: Some("b/s".into()),
                        board_row: Some("row".into()),
                    },
                }
                .to_value(),
            ),
            ("DiffLine", line.to_value()),
            ("Hunk", hunk.to_value()),
            ("FileDiff", diff.clone().to_value()),
            (
                "BranchFile",
                BranchFile {
                    path: "a.rs".into(),
                    status: "modified",
                    added: 1,
                    removed: 0,
                    binary: false,
                    truncated: false,
                    hunks: vec![hunk.clone()],
                }
                .to_value(),
            ),
            (
                "BranchDiff",
                BranchDiff {
                    worktree: "/w".into(),
                    branch: "topic".into(),
                    base: "main".into(),
                    base_from: "branch",
                    merge_base: "0".repeat(40),
                    head: "1".repeat(40),
                    commits: 1,
                    added: 1,
                    removed: 0,
                    truncated: false,
                    files: vec![BranchFile {
                        path: "a.rs".into(),
                        status: "modified",
                        added: 1,
                        removed: 0,
                        binary: false,
                        truncated: false,
                        hunks: vec![hunk],
                    }],
                }
                .to_value(),
            ),
            (
                "ToolFence",
                Tool {
                    version: 1,
                    id: "c1".into(),
                    name: "bash".into(),
                    target: "ls".into(),
                    outcome: "ok",
                    summary: String::new(),
                    output: String::new(),
                    output_bytes: 0,
                    output_truncated: false,
                    args: json!({}),
                    args_bytes: 2,
                    args_truncated: false,
                    edits: vec![diff.to_value()],
                    spill: Some("0123456789abcdef".into()),
                    label: Some("Bash".into()),
                    server: Some("srv".into()),
                    started_ms: Some(1_000),
                    duration_ms: Some(250),
                }
                .to_value(),
            ),
            (
                "FileChange",
                FileChange {
                    path: "a.rs".into(),
                    added: 1,
                    removed: 0,
                    created: true,
                }
                .to_value(),
            ),
            (
                "FilesFence",
                Files {
                    version: 1,
                    files: vec![],
                }
                .to_value(),
            ),
            (
                "MediaProposal",
                item.proposal.clone().expect("sample proposal").to_value(),
            ),
            ("MediaItem", item.clone().to_value()),
            (
                "MediaFence",
                Media {
                    version: 1,
                    call_id: "c1".into(),
                    items: vec![item],
                }
                .to_value(),
            ),
            ("NoticeFollow", follow.clone().to_value()),
            ("NoticeAction", action.clone().to_value()),
            (
                "NoticeFence",
                Notice {
                    version: 1,
                    level: "info",
                    code: "turn_continues".into(),
                    text: "t".into(),
                    model: String::new(),
                    since_ms: 1,
                    id: Some("turn_continues@1".into()),
                    follow: Some(follow),
                    action: Some(action),
                }
                .to_value(),
            ),
            (
                "DeliveryFence",
                Delivery {
                    version: 1,
                    delivery: "steer",
                    turn_id: "t-1".into(),
                }
                .to_value(),
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(v: &Value) -> Vec<&str> {
        v.as_object().unwrap().keys().map(String::as_str).collect()
    }

    #[test]
    fn every_type_has_a_sample_and_every_key_is_in_its_table() {
        let full = samples::full();
        assert_eq!(full.len(), TYPES.len());
        for (name, v) in &full {
            let e = TYPES.iter().find(|e| e.name == *name).expect(name);
            let mut want: Vec<&str> = e.fields.iter().map(|f| f.name).collect();
            let mut have = keys(v);
            want.sort_unstable();
            have.sort_unstable();
            assert_eq!(have, want, "{name}");
        }
    }

    #[test]
    fn an_absent_optional_is_skipped_and_a_required_key_never_is() {
        let card = Card {
            version: 1,
            kind: "question".into(),
            masked: false,
            title: String::new(),
            body: String::new(),
            because: String::new(),
            target: String::new(),
            options: vec![],
            options_note: String::new(),
            reply: true,
            free_text: true,
            settled: false,
            note: String::new(),
            deadline_ms: None,
            advice: None,
            owner: Owner::session(),
        }
        .to_value();
        let required: Vec<&str> = Card::FIELDS
            .iter()
            .filter(|f| !f.optional)
            .map(|f| f.name)
            .collect();
        let mut have = keys(&card);
        have.sort_unstable();
        let mut want = required.clone();
        want.sort_unstable();
        assert_eq!(have, want);
    }

    #[test]
    fn every_full_sample_passes_its_own_check() {
        for (name, v) in samples::full() {
            check(name, &v).unwrap_or_else(|e| panic!("{e}"));
        }
        let mut bad = samples::full().remove(0).1;
        bad["would"] = serde_json::json!("maybe");
        assert!(check("Advice", &bad).unwrap_err().contains("would"));
    }

    #[test]
    fn every_fence_has_one_body_type() {
        // A component document's body is any component (`crate::ui::NODES`), not one type.
        for fence in crate::fence::FENCES
            .iter()
            .filter(|f| f.name != crate::fence::UI)
        {
            let n = all().filter(|e| e.fence == Some(fence.name)).count();
            assert_eq!(n, 1, "{}", fence.name);
        }
    }

    #[test]
    fn nested_types_are_described_before_use() {
        let all: Vec<&Entry> = all().collect();
        for (i, e) in all.iter().enumerate() {
            for fld in e.fields {
                if let Ty::Obj(n) | Ty::List(n) = fld.ty {
                    let at = all.iter().position(|t| t.name == n).expect(n);
                    assert!(at < i, "{} uses {n} before it", e.name);
                }
            }
        }
    }
}
