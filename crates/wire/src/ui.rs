//! The component language (`letibot-ui`): a closed vocabulary of components an agent writes as JSON,
//! and the dashboard spec that binds a dashboard's tiles to sources a supervisor reads. One field
//! table per component; the TypeScript, the JSON schema and both validators come from these tables.
//!
//! Rules every component follows: `type` first, `id` second and unique in the document, snake_case
//! props that are never renamed, unknown props ignored, no HTML and no colours (`tone` words only).
//! `ui` moves only when a key changes meaning, never for an addition.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::contract::{Entry, Field, Ty, f, opt};

pub const UI_VERSION: u64 = 1;

pub const TONES: &[&str] = &["good", "warn", "bad", "dim", "accent"];
pub const GAPS: &[&str] = &["s", "m", "l"];
pub const LIVE_STATES: &[&str] = &["live", "final", "orphan"];

/// One component: its `type` word and the described type that holds its fields.
#[derive(Debug, Clone, Copy)]
pub struct Node {
    pub ty: &'static str,
    pub name: &'static str,
    /// The keys whose values are child components, walked by the validator.
    pub children: &'static [&'static str],
}

/// Every component's leading keys, then its own, then the tile keys when it is a dashboard tile.
macro_rules! fields {
    ($ty:literal; $($fld:expr),* $(,)?) => {
        &[
            f("type", Ty::OneOf(&[$ty])),
            f("id", Ty::Str),
            opt("alt", Ty::Str),
            opt("wide", Ty::Bool),
            opt("bind", Ty::Any),
            $($fld,)*
        ]
    };
    (tile $ty:literal; $($fld:expr),* $(,)?) => {
        fields!($ty;
            $($fld,)*
            opt("at", Ty::Str),
            opt("expect_s", Ty::Num),
            opt("stale_after_s", Ty::Num),
            opt("source", Ty::Str),
        )
    };
}

const fn ty(name: &'static str, fields: &'static [Field]) -> Entry {
    Entry {
        name,
        fence: None,
        fields,
    }
}

const TONE: Ty = Ty::OneOf(TONES);

/// What a button, a form or controls do on an explicit press: exactly one of `prompt`, `tool`,
/// `link`.
const ACTION: Entry = ty(
    "UiAction",
    &[
        opt("prompt", Ty::Str),
        opt("tool", Ty::Str),
        opt("args", Ty::Any),
        opt("link", Ty::Str),
    ],
);

/// Every described type of the language, nested types before the types that hold them.
pub const TYPES: &[Entry] = &[
    ACTION,
    ty(
        "UiItem",
        &[
            f("src", Ty::Str),
            opt("alt", Ty::Str),
            opt("w", Ty::Num),
            opt("h", Ty::Num),
            opt("caption", Ty::Str),
            opt("thumb", Ty::Str),
        ],
    ),
    ty("UiTab", &[f("label", Ty::Str), opt("children", Ty::Nodes)]),
    ty(
        "UiColumn",
        &[
            f("key", Ty::Str),
            opt("label", Ty::Str),
            opt("align", Ty::OneOf(&["left", "center", "right"])),
            opt("format", Ty::Str),
        ],
    ),
    ty(
        "UiChartSeries",
        &[
            f("name", Ty::Str),
            f("values", Ty::NumList),
            opt("tone", TONE),
        ],
    ),
    ty(
        "UiMarker",
        &[f("lat", Ty::Num), f("lng", Ty::Num), opt("label", Ty::Str)],
    ),
    ty(
        "UiLive",
        &[
            opt("state", Ty::OneOf(LIVE_STATES)),
            opt("at", Ty::Str),
            opt("expect_s", Ty::Num),
            opt("reason", Ty::Str),
            opt("owner", Ty::Str),
        ],
    ),
    ty(
        "UiStat",
        &[
            f("label", Ty::Str),
            opt("value", Ty::Any),
            opt("tone", TONE),
        ],
    ),
    ty(
        "UiSegment",
        &[
            opt("label", Ty::Str),
            f("value", Ty::Num),
            opt("tone", TONE),
        ],
    ),
    ty(
        "UiCell",
        &[f("text", Ty::Str), opt("tone", TONE), opt("title", Ty::Str)],
    ),
    ty("UiMatrixRow", &[f("label", Ty::Str), f("cells", Ty::Any)]),
    ty(
        "UiSquaresRow",
        &[opt("label", Ty::Str), f("cells", Ty::List("UiCell"))],
    ),
    ty(
        "UiSquaresGroup",
        &[opt("label", Ty::Str), f("rows", Ty::List("UiSquaresRow"))],
    ),
    ty(
        "UiLogLine",
        &[
            opt("at", Ty::Str),
            opt("level", Ty::Str),
            f("text", Ty::Str),
        ],
    ),
    ty(
        "UiSpan",
        &[
            f("id", Ty::Str),
            opt("parent", Ty::Str),
            f("name", Ty::Str),
            f("start_us", Ty::Num),
            f("dur_us", Ty::Num),
            opt("status", Ty::Str),
        ],
    ),
    ty(
        "UiFormField",
        &[
            f("name", Ty::Str),
            opt("label", Ty::Str),
            f(
                "kind",
                Ty::OneOf(&["text", "number", "select", "toggle", "date", "textarea"]),
            ),
            opt("options", Ty::StrList),
            opt("required", Ty::Bool),
            opt("value", Ty::Any),
            opt("min", Ty::Num),
            opt("max", Ty::Num),
        ],
    ),
    ty("UiControlButton", &[f("id", Ty::Str), f("label", Ty::Str)]),
    // Layout
    ty(
        "UiStack",
        fields!("stack";
            opt("direction", Ty::OneOf(&["column", "row"])),
            opt("gap", Ty::OneOf(GAPS)),
            opt("children", Ty::Nodes),
        ),
    ),
    ty(
        "UiGrid",
        fields!("grid";
            opt("min_width", Ty::Num),
            opt("gap", Ty::OneOf(GAPS)),
            opt("children", Ty::Nodes),
        ),
    ),
    ty(
        "UiTabs",
        fields!("tabs"; f("tabs", Ty::List("UiTab")), opt("start", Ty::Num)),
    ),
    ty(
        "UiCard",
        fields!("card";
            opt("title", Ty::Str),
            opt("subtitle", Ty::Str),
            opt("pill", Ty::Str),
            opt("tone", TONE),
            opt("media", Ty::Obj("UiItem")),
            opt("body", Ty::Str),
            opt("actions", Ty::Nodes),
            opt("children", Ty::Nodes),
        ),
    ),
    // Content
    ty("UiText", fields!("text"; f("markdown", Ty::Str))),
    ty(
        "UiImage",
        fields!("image";
            f("src", Ty::Str),
            opt("w", Ty::Num),
            opt("h", Ty::Num),
            opt("caption", Ty::Str),
            opt("zoom", Ty::Bool),
        ),
    ),
    ty(
        "UiGallery",
        fields!("gallery";
            f("items", Ty::List("UiItem")),
            opt("layout", Ty::OneOf(&["grid", "strip"])),
            opt("start", Ty::Num),
            opt("lightbox", Ty::Bool),
        ),
    ),
    ty(
        "UiCarousel",
        fields!("carousel";
            f("items", Ty::List("UiItem")),
            opt("start", Ty::Num),
            opt("loop", Ty::Bool),
            opt("autoplay_s", Ty::Num),
        ),
    ),
    ty(
        "UiCompare",
        fields!("compare";
            f("before", Ty::Obj("UiItem")),
            f("after", Ty::Obj("UiItem")),
            opt("mode", Ty::OneOf(&["slider", "side"])),
            opt("labels", Ty::StrList),
        ),
    ),
    ty(
        "UiTable",
        fields!("table";
            f("columns", Ty::List("UiColumn")),
            f("rows", Ty::Any),
            opt("sort", Ty::Str),
            opt("max_rows", Ty::Num),
        ),
    ),
    ty(
        "UiChart",
        fields!("chart";
            f("kind", Ty::OneOf(&["line", "bar", "area", "scatter"])),
            opt("x", Ty::Any),
            f("series", Ty::List("UiChartSeries")),
            opt("unit", Ty::Str),
            opt("y_min", Ty::Num),
            opt("y_max", Ty::Num),
        ),
    ),
    ty(
        "UiCode",
        fields!("code";
            opt("lang", Ty::Str),
            f("text", Ty::Str),
            opt("filename", Ty::Str),
            opt("highlight", Ty::Str),
        ),
    ),
    ty(
        "UiDiff",
        fields!("diff";
            opt("lang", Ty::Str),
            opt("patch", Ty::Str),
            opt("before", Ty::Str),
            opt("after", Ty::Str),
            opt("filename", Ty::Str),
        ),
    ),
    ty(
        "UiMap",
        fields!("map";
            f("center", Ty::NumList),
            opt("zoom", Ty::Num),
            opt("markers", Ty::List("UiMarker")),
            opt("tiles", Ty::Str),
        ),
    ),
    ty(
        "UiMedia",
        fields!("media";
            f("src", Ty::Str),
            opt("kind", Ty::OneOf(&["audio", "video"])),
            opt("poster", Ty::Str),
            opt("captions", Ty::Str),
        ),
    ),
    ty(
        "UiNotice",
        fields!("notice"; opt("tone", TONE), f("text", Ty::Str)),
    ),
    // Dashboard
    ty(
        "UiDashboard",
        fields!("dashboard";
            opt("eyebrow", Ty::Str),
            opt("title", Ty::Str),
            opt("lede", Ty::Str),
            opt("live", Ty::Obj("UiLive")),
            opt("tiles", Ty::Nodes),
        ),
    ),
    ty(
        "UiNumber",
        fields!(tile "number";
            f("label", Ty::Str),
            opt("value", Ty::Any),
            opt("unit", Ty::Str),
            opt("delta", Ty::Any),
            opt("tone", TONE),
            opt("state", Ty::OneOf(&["measured", "inferred", "unknown"])),
        ),
    ),
    ty(
        "UiSeries",
        fields!(tile "series";
            f("label", Ty::Str),
            opt("points", Ty::NumList),
            opt("unit", Ty::Str),
            opt("top", Ty::Num),
        ),
    ),
    ty(
        "UiGauge",
        fields!(tile "gauge";
            f("label", Ty::Str),
            opt("value", Ty::Num),
            opt("min", Ty::Num),
            opt("max", Ty::Num),
            opt("warn", Ty::Num),
            opt("crit", Ty::Num),
            opt("unit", Ty::Str),
        ),
    ),
    ty(
        "UiStatus",
        fields!(tile "status";
            f("title", Ty::Str),
            opt("pill", Ty::Str),
            opt("tone", TONE),
            opt("blurb", Ty::Str),
            opt("stats", Ty::List("UiStat")),
            opt("trend", Ty::NumList),
            opt("note", Ty::Str),
        ),
    ),
    ty(
        "UiProgress",
        fields!(tile "progress";
            f("label", Ty::Str),
            opt("value", Ty::Num),
            opt("max", Ty::Num),
            opt("caption", Ty::Str),
            opt("rate", Ty::Str),
            opt("eta_s", Ty::Num),
            opt("segments", Ty::List("UiSegment")),
        ),
    ),
    ty(
        "UiMatrix",
        fields!(tile "matrix";
            opt("cols", Ty::StrList),
            f("rows", Ty::List("UiMatrixRow")),
        ),
    ),
    ty(
        "UiSquares",
        fields!(tile "squares"; f("groups", Ty::List("UiSquaresGroup"))),
    ),
    ty(
        "UiLog",
        fields!(tile "log"; opt("label", Ty::Str), opt("lines", Ty::List("UiLogLine"))),
    ),
    ty(
        "UiTrace",
        fields!(tile "trace"; f("spans", Ty::List("UiSpan"))),
    ),
    // Input
    ty(
        "UiButton",
        fields!("button";
            f("label", Ty::Str),
            f("action", Ty::Obj("UiAction")),
            opt("style", Ty::OneOf(&["primary", "secondary", "danger"])),
            opt("confirm", Ty::Str),
        ),
    ),
    ty(
        "UiForm",
        fields!("form";
            f("fields", Ty::List("UiFormField")),
            opt("submit", Ty::Str),
            f("action", Ty::Obj("UiAction")),
        ),
    ),
    ty(
        "UiControls",
        fields!("controls";
            opt("layout", Ty::OneOf(&["dpad", "buttons", "dpad+buttons", "stick"])),
            opt("buttons", Ty::List("UiControlButton")),
            opt("keys", Ty::StrList),
            opt("repeat_ms", Ty::Num),
            f("action", Ty::Obj("UiAction")),
        ),
    ),
    // The dashboard spec: a dashboard bound to sources, which a supervisor keeps current.
    ty(
        "DashSource",
        &[
            f("kind", Ty::OneOf(SOURCE_KINDS)),
            opt("expect_s", Ty::Num),
            opt("pid", Ty::Int),
            opt("start", Ty::Any),
            opt("path", Ty::Str),
            opt("parse", Ty::Any),
            opt("url", Ty::Str),
            opt("fields", Ty::Any),
            opt("timeout_s", Ty::Num),
            opt("seat", Ty::Str),
            opt("handle", Ty::Str),
            opt("session", Ty::Str),
            opt("content", Ty::Str),
            opt("name", Ty::Str),
            opt("log", Ty::Str),
            opt("store", Ty::Str),
        ],
    ),
    ty(
        "DashboardSpec",
        &[
            f("id", Ty::Str),
            f("title", Ty::Str),
            opt("project", Ty::Str),
            opt("owner", Ty::Str),
            opt("exit_file", Ty::Str),
            f("sources", Ty::Any),
            opt("heartbeat_s", Ty::Num),
            opt("min_publish_s", Ty::Num),
            opt("ttl_s", Ty::Num),
            opt("keep_versions", Ty::Int),
            opt("attention", Ty::StrList),
            opt("notify", Ty::Str),
            f("doc", Ty::Obj("UiDashboard")),
        ],
    ),
];

/// The sources a dashboard spec may bind to. `proc`, `file` and `http` read the box; the rest read
/// letibot's own store, so a dashboard follows work letibot already tracks.
pub const SOURCE_KINDS: &[&str] = &[
    "proc", "file", "http", "seat_job", "job", "session", "row", "monitor",
];

/// The fields each source kind needs.
pub fn source_requires(kind: &str) -> &'static [&'static str] {
    match kind {
        "proc" => &["pid"],
        "file" => &["path"],
        "http" => &["url"],
        "seat_job" => &["seat", "handle"],
        "job" => &["session", "handle"],
        "session" => &["session"],
        "row" => &["content"],
        "monitor" => &["session", "name"],
        _ => &[],
    }
}

/// The components, by `type`, with the keys that hold children.
pub const NODES: &[Node] = &[
    n("stack", "UiStack", &["children"]),
    n("grid", "UiGrid", &["children"]),
    n("tabs", "UiTabs", &[]),
    n("card", "UiCard", &["actions", "children"]),
    n("text", "UiText", &[]),
    n("image", "UiImage", &[]),
    n("gallery", "UiGallery", &[]),
    n("carousel", "UiCarousel", &[]),
    n("compare", "UiCompare", &[]),
    n("table", "UiTable", &[]),
    n("chart", "UiChart", &[]),
    n("code", "UiCode", &[]),
    n("diff", "UiDiff", &[]),
    n("map", "UiMap", &[]),
    n("media", "UiMedia", &[]),
    n("notice", "UiNotice", &[]),
    n("dashboard", "UiDashboard", &["tiles"]),
    n("number", "UiNumber", &[]),
    n("series", "UiSeries", &[]),
    n("gauge", "UiGauge", &[]),
    n("status", "UiStatus", &[]),
    n("progress", "UiProgress", &[]),
    n("matrix", "UiMatrix", &[]),
    n("squares", "UiSquares", &[]),
    n("log", "UiLog", &[]),
    n("trace", "UiTrace", &[]),
    n("button", "UiButton", &[]),
    n("form", "UiForm", &[]),
    n("controls", "UiControls", &[]),
];

const fn n(ty: &'static str, name: &'static str, children: &'static [&'static str]) -> Node {
    Node { ty, name, children }
}

/// A component's described type, by its `type` word.
pub fn node(ty: &str) -> Option<&'static Entry> {
    let name = NODES.iter().find(|n| n.ty == ty)?.name;
    TYPES.iter().find(|e| e.name == name)
}

/// One problem with a document, at a JSON pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub path: String,
    pub message: String,
}

impl std::fmt::Display for Issue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path = if self.path.is_empty() {
            "/"
        } else {
            &self.path
        };
        write!(f, "{path}: {}", self.message)
    }
}

fn issue(out: &mut Vec<Issue>, path: &str, message: impl Into<String>) {
    out.push(Issue {
        path: path.to_string(),
        message: message.into(),
    });
}

/// Is `id` a component id: `[a-z0-9_-]{1,40}`.
pub fn id_ok(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Every problem in a component document, as JSON pointers. Empty means it renders as written.
/// The same checks as the renderer's `validate`, from the same tables.
pub fn validate(doc: &Value) -> Vec<Issue> {
    let mut out = Vec::new();
    if !doc.is_object() {
        issue(&mut out, "", "a document is a JSON object");
        return out;
    }
    if doc["ui"] != UI_VERSION {
        issue(&mut out, "/ui", format!("ui must be {UI_VERSION}"));
    }
    let mut seen = BTreeSet::new();
    walk(doc, "", &mut seen, &mut out);
    out
}

fn walk(v: &Value, path: &str, seen: &mut BTreeSet<String>, out: &mut Vec<Issue>) {
    if !v.is_object() {
        issue(out, path, "a component is a JSON object");
        return;
    }
    let ty = v["type"].as_str().unwrap_or("");
    let (Some(spec), Some(entry)) = (NODES.iter().find(|n| n.ty == ty), node(ty)) else {
        let known: Vec<&str> = NODES.iter().map(|n| n.ty).collect();
        issue(
            out,
            &format!("{path}/type"),
            format!("unknown type {}; known: {}", v["type"], known.join(", ")),
        );
        return;
    };
    match v["id"].as_str() {
        Some(id) if id_ok(id) => {
            if !seen.insert(id.to_string()) {
                issue(out, &format!("{path}/id"), format!("id {id} is used twice"));
            }
        }
        _ => issue(
            out,
            &format!("{path}/id"),
            "id is required, [a-z0-9_-]{1,40}",
        ),
    }
    fields(entry, v, path, out);
    rules(ty, v, path, out);
    for key in spec.children {
        if let Some(kids) = v[*key].as_array() {
            for (i, k) in kids.iter().enumerate() {
                walk(k, &format!("{path}/{key}/{i}"), seen, out);
            }
        }
    }
    if ty == "tabs" {
        for (t, tab) in v["tabs"].as_array().into_iter().flatten().enumerate() {
            for (i, k) in tab["children"].as_array().into_iter().flatten().enumerate() {
                walk(k, &format!("{path}/tabs/{t}/children/{i}"), seen, out);
            }
        }
    }
}

/// The field table's check, with a pointer per problem. Children are walked by the caller.
fn fields(e: &Entry, v: &Value, path: &str, out: &mut Vec<Issue>) {
    fields_but(e, v, path, &[], out);
}

fn fields_but(e: &Entry, v: &Value, path: &str, skip: &[&str], out: &mut Vec<Issue>) {
    let Some(o) = v.as_object() else {
        issue(out, path, "must be an object");
        return;
    };
    for fld in e.fields.iter().filter(|f| !skip.contains(&f.name)) {
        let at = format!("{path}/{}", fld.name);
        let Some(x) = o.get(fld.name).filter(|x| !x.is_null()) else {
            if !fld.optional {
                issue(out, &at, format!("{} is required", fld.name));
            }
            continue;
        };
        match fld.ty {
            Ty::Str if !x.is_string() => issue(out, &at, format!("{} must be a string", fld.name)),
            Ty::Int if !x.is_u64() => {
                issue(out, &at, format!("{} must be a whole number", fld.name))
            }
            Ty::Num if !x.as_f64().is_some_and(f64::is_finite) => {
                issue(out, &at, format!("{} must be a number", fld.name))
            }
            Ty::Bool if !x.is_boolean() => {
                issue(out, &at, format!("{} must be true or false", fld.name))
            }
            Ty::StrList if !x.as_array().is_some_and(|a| a.iter().all(Value::is_string)) => {
                issue(out, &at, format!("{} must be a list of strings", fld.name))
            }
            Ty::NumList
                if !x
                    .as_array()
                    .is_some_and(|a| a.iter().all(|n| n.is_null() || n.is_number())) =>
            {
                issue(out, &at, format!("{} must be a list of numbers", fld.name))
            }
            Ty::OneOf(words) if !x.as_str().is_some_and(|s| words.contains(&s)) => issue(
                out,
                &at,
                format!("{} must be one of {}", fld.name, words.join(", ")),
            ),
            Ty::Nodes if !x.is_array() => issue(out, &at, format!("{} must be a list", fld.name)),
            Ty::Obj(n) => {
                if let Some(t) = TYPES.iter().find(|t| t.name == n) {
                    fields(t, x, &at, out);
                }
            }
            Ty::List(n) => match x.as_array() {
                None => issue(out, &at, format!("{} must be a list", fld.name)),
                Some(items) => {
                    if let Some(t) = TYPES.iter().find(|t| t.name == n) {
                        for (i, item) in items.iter().enumerate() {
                            fields(t, item, &format!("{at}/{i}"), out);
                        }
                    }
                }
            },
            _ => {}
        }
    }
    if e.name == ACTION.name {
        let set = ["prompt", "tool", "link"]
            .iter()
            .filter(|k| o.get(**k).is_some_and(|x| !x.is_null()))
            .count();
        if set != 1 {
            issue(
                out,
                path,
                "an action is exactly one of prompt, tool or link",
            );
        }
    }
}

/// The rules a field table cannot say: a gauge with half a scale, or a value off its own scale, is
/// refused rather than clamped.
fn rules(ty: &str, v: &Value, path: &str, out: &mut Vec<Issue>) {
    let num = |k: &str| v[k].as_f64();
    match ty {
        "gauge" => {
            let (min, max) = (num("min"), num("max"));
            if min.is_some() != max.is_some() {
                issue(out, path, "gauge needs both min and max, or neither");
            }
            if let (Some(min), Some(max)) = (min, max) {
                if max <= min {
                    issue(out, path, "gauge max must be above min");
                }
                if num("value").is_some_and(|x| x < min || x > max) {
                    issue(
                        out,
                        &format!("{path}/value"),
                        "gauge value is off its own scale",
                    );
                }
            }
        }
        "progress" => {
            if let (Some(x), Some(max)) = (num("value"), num("max"))
                && x > max
            {
                issue(out, &format!("{path}/value"), "progress value is above max");
            }
        }
        "table" if !v["rows"].is_array() => {
            issue(out, &format!("{path}/rows"), "rows must be a list")
        }
        "map" if v["center"].as_array().is_some_and(|c| c.len() != 2) => {
            issue(out, &format!("{path}/center"), "center is [lat, lng]")
        }
        _ => {}
    }
}

/// Is `id` an artifact id, which a dashboard's id is published as.
pub fn artifact_id_ok(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')
        })
}

/// Every problem in a dashboard spec: its own keys, each source, the owner, each binding, and the
/// dashboard document it holds with its bindings still in place.
pub fn validate_spec(spec: &Value) -> Vec<Issue> {
    let mut out = Vec::new();
    let Some(entry) = TYPES.iter().find(|e| e.name == "DashboardSpec") else {
        return out;
    };
    if !spec.is_object() {
        issue(&mut out, "", "a dashboard spec is a JSON object");
        return out;
    }
    // The document is walked below, as a document, with its own pointers.
    fields_but(entry, spec, "", &["doc"], &mut out);
    if let Some(id) = spec["id"].as_str()
        && !artifact_id_ok(id)
    {
        issue(
            &mut out,
            "/id",
            "id is an artifact id: [a-z0-9][a-z0-9._-]{0,63}",
        );
    }
    let sources = spec["sources"].as_object();
    match sources {
        None => issue(
            &mut out,
            "/sources",
            "sources is an object of named sources",
        ),
        Some(s) if s.is_empty() => issue(&mut out, "/sources", "a dashboard needs a source"),
        Some(s) => {
            let src = TYPES.iter().find(|e| e.name == "DashSource");
            for (name, v) in s {
                let at = format!("/sources/{name}");
                if !id_ok(name) || name.contains('.') {
                    issue(&mut out, &at, "a source name is [a-z0-9_-]{1,40}");
                }
                if let Some(src) = src {
                    fields(src, v, &at, &mut out);
                }
                let kind = v["kind"].as_str().unwrap_or("");
                for need in source_requires(kind) {
                    if v.get(*need).is_none_or(Value::is_null) {
                        issue(
                            &mut out,
                            &format!("{at}/{need}"),
                            format!("a {kind} source needs {need}"),
                        );
                    }
                }
            }
        }
    }
    if let Some(owner) = spec["owner"].as_str()
        && !sources.is_some_and(|s| s.contains_key(owner))
    {
        issue(&mut out, "/owner", format!("owner {owner} names no source"));
    }
    let doc = &spec["doc"];
    if doc["type"] != "dashboard" {
        issue(&mut out, "/doc/type", "a spec's doc is a dashboard");
    }
    let mut bound = doc.clone();
    if let Some(o) = bound.as_object_mut() {
        o.insert("ui".into(), Value::from(UI_VERSION));
    }
    let mut binds = Vec::new();
    collect_binds(doc, "/doc", &mut binds);
    for (path, prop, reference) in binds {
        let Some((src, field)) = reference.split_once('.') else {
            issue(
                &mut out,
                &format!("{path}/bind"),
                format!("{prop} binds {reference:?}; a binding is source.field"),
            );
            continue;
        };
        if field.is_empty() || !sources.is_some_and(|s| s.contains_key(src)) {
            issue(
                &mut out,
                &format!("{path}/bind"),
                format!("{prop} binds {reference}, and there is no source {src}"),
            );
        }
    }
    for i in validate(&bound) {
        if i.path != "/ui" {
            out.push(Issue {
                path: format!("/doc{}", i.path),
                message: i.message,
            });
        }
    }
    out
}

/// Every `bind` in a document: the component's pointer, the prop and the `source.field` it reads.
pub fn collect_binds(v: &Value, path: &str, out: &mut Vec<(String, String, String)>) {
    match &v["bind"] {
        Value::String(r) => out.push((path.to_string(), "value".into(), r.clone())),
        Value::Object(m) => {
            for (prop, r) in m {
                out.push((
                    path.to_string(),
                    prop.clone(),
                    r.as_str().unwrap_or_default().to_string(),
                ));
            }
        }
        _ => {}
    }
    for key in ["tiles", "children", "actions"] {
        for (i, k) in v[key].as_array().into_iter().flatten().enumerate() {
            collect_binds(k, &format!("{path}/{key}/{i}"), out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_node_has_a_type_entry_whose_type_key_is_its_word() {
        for n in NODES {
            let e = node(n.ty).unwrap_or_else(|| panic!("{}", n.ty));
            assert_eq!(e.fields[0].name, "type");
            assert!(
                matches!(e.fields[0].ty, Ty::OneOf(w) if w == [n.ty]),
                "{}",
                n.ty
            );
            assert_eq!(e.fields[1].name, "id");
            for c in n.children {
                assert!(
                    e.fields.iter().any(|f| f.name == *c && f.ty == Ty::Nodes),
                    "{}.{c}",
                    n.ty
                );
            }
        }
        let mut words: Vec<&str> = NODES.iter().map(|n| n.ty).collect();
        words.sort_unstable();
        words.dedup();
        assert_eq!(words.len(), NODES.len());
    }

    #[test]
    fn a_gallery_document_validates() {
        let doc = json!({"ui": 1, "type": "stack", "id": "root", "children": [
            {"type": "text", "id": "intro", "markdown": "Garden snails, Sunday"},
            {"type": "gallery", "id": "snails", "items": [
                {"src": "blob:3fa9", "alt": "Snail on a leaf", "w": 4032, "h": 3024}]}]});
        assert_eq!(validate(&doc), vec![]);
    }

    #[test]
    fn problems_are_named_by_pointer() {
        let doc = json!({"ui": 2, "type": "stack", "id": "Root", "children": [
            {"type": "gauge", "id": "g", "label": "load", "value": 9, "min": 0, "max": 4},
            {"type": "gauge", "id": "g", "label": "half", "min": 0},
            {"type": "number", "id": "n"},
            {"type": "sparkle", "id": "s"},
            {"type": "button", "id": "b", "label": "Go", "action": {"prompt": "x", "link": "y"}},
            {"type": "notice", "id": "t", "tone": "red", "text": "hi"}]});
        let got: Vec<String> = validate(&doc).iter().map(ToString::to_string).collect();
        let want = [
            "/ui: ui must be 1",
            "/id: id is required, [a-z0-9_-]{1,40}",
            "/children/0/value: gauge value is off its own scale",
            "/children/1/id: id g is used twice",
            "/children/1: gauge needs both min and max, or neither",
            "/children/2/label: label is required",
        ];
        for w in want {
            assert!(got.iter().any(|g| g == w), "missing {w} in {got:#?}");
        }
        assert!(
            got.iter()
                .any(|g| g.starts_with("/children/3/type: unknown type"))
        );
        assert!(
            got.iter().any(
                |g| g == "/children/4/action: an action is exactly one of prompt, tool or link"
            )
        );
        assert!(
            got.iter()
                .any(|g| g.starts_with("/children/5/tone: tone must be one of"))
        );
    }

    #[test]
    fn tabs_children_are_walked() {
        let doc = json!({"ui": 1, "type": "tabs", "id": "t", "tabs": [
            {"label": "A", "children": [{"type": "text", "id": "t"}]}]});
        let got: Vec<String> = validate(&doc).iter().map(ToString::to_string).collect();
        assert!(
            got.contains(&"/tabs/0/children/0/id: id t is used twice".to_string()),
            "{got:?}"
        );
        assert!(got.contains(&"/tabs/0/children/0/markdown: markdown is required".to_string()));
    }

    fn spec() -> Value {
        json!({
            "id": "copy-j1", "title": "Copy", "owner": "job",
            "sources": {
                "job": {"kind": "seat_job", "seat": "cc@letibot", "handle": "j1", "expect_s": 15,
                         "parse": "rsync-progress2"}
            },
            "doc": {"type": "dashboard", "id": "dash", "title": "Copy", "tiles": [
                {"type": "progress", "id": "copy", "label": "Copied", "max": 100,
                 "bind": {"value": "job.percent", "rate": "job.rate"}},
                {"type": "log", "id": "tail", "bind": {"lines": "job.lines"}}]}
        })
    }

    #[test]
    fn a_spec_validates_and_its_bindings_must_name_a_source() {
        assert_eq!(validate_spec(&spec()), vec![]);
        let mut bad = spec();
        bad["owner"] = json!("nobody");
        bad["id"] = json!("Copy J1");
        bad["sources"]["web"] = json!({"kind": "http"});
        bad["doc"]["tiles"][0]["bind"]["value"] = json!("log.percent");
        let got: Vec<String> = validate_spec(&bad)
            .iter()
            .map(ToString::to_string)
            .collect();
        for w in [
            "/owner: owner nobody names no source",
            "/id: id is an artifact id: [a-z0-9][a-z0-9._-]{0,63}",
            "/sources/web/url: a http source needs url",
            "/doc/tiles/0/bind: value binds log.percent, and there is no source log",
        ] {
            assert!(got.iter().any(|g| g == w), "missing {w} in {got:#?}");
        }
    }

    #[test]
    fn every_source_kind_says_what_it_needs() {
        for k in SOURCE_KINDS {
            assert!(!source_requires(k).is_empty(), "{k}");
        }
    }
}
