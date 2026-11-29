//! `room_watch` is a seat's standing rule: what the ROOM wakes it for although nothing was
//! addressed to it. One tool and a `verb`, like `room` - and the same socket behind it, so a
//! subagent is refused at the door and a session's own daemon speaks for it.
//!
//! The rule lives in the coordinator and not here: three readers have to agree about one message
//! (the channel, `room-wait` and `room-inbox`), and a rule kept by one of them would leave the
//! other two deaf. This tool only says which rule.
//!
//! A LETIBOT session's `room` tool still answers attention (`to_me`, `mentions`, `all`); a watch is
//! the fourth answer, and it is the one a seat writes itself: "anything naming serenedb", "a line
//! about the store being slow", "a regex for a number I care about".

use std::sync::Arc;

use serde_json::{Value, json};

use crate::builtins::room::RoomLink;
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

/// The tool's name.
pub const TOOL: &str = "room_watch";

/// The `room_watch` tool.
pub struct RoomWatchTool {
    link: Arc<dyn RoomLink>,
}

impl RoomWatchTool {
    pub fn new(link: Arc<dyn RoomLink>) -> Self {
        Self { link }
    }
}

impl Tool for RoomWatchTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            TOOL,
            "A standing rule: what the ROOM wakes you for although nothing was addressed to you. \
             `add` names it and says what it matches - a substring, `{\"regex\": …}`, or \
             `{\"like\": \"the store is slow\", \"threshold\": 0.8}` for meaning against the \
             embeddings this box keeps. A watched message arrives through your channel, \
             `room-wait` and `room-inbox` like a direct one, and its header says `watch: <name>`. \
             One wake per watch a minute: a burst is one wake and the lines after it say how many \
             they are part of. Your own messages never match. Eight watches to a seat, 512 bytes \
             to a pattern, and a regex is walked over the first 4 KiB of a message. A watch with no \
             `until` lives while this seat does. `list` shows them; `remove` takes one off.",
            json!({
                "type": "object",
                "properties": {
                    "verb": {
                        "type": "string",
                        "enum": ["add", "list", "remove"],
                        "description": "`list` when absent."
                    },
                    "name": {
                        "type": "string",
                        "description": "`add` and `remove` take one: letters, digits, `-`, `_`."
                    },
                    "match": {
                        "type": ["string", "object"],
                        "description": "A string is a case-insensitive substring; `{\"regex\": \"#3\\\\d{3}\"}` is a regex, walked over the first 4 KiB of a message; `{\"like\": \"the store is slow\", \"threshold\": 0.8}` is meaning."
                    },
                    "rooms": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Room ids or project keys; absent for every room this seat sees."
                    },
                    "authors": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Names or ids; absent for anyone."
                    },
                    "kinds": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "`fyi`, `ask`, `blocker`, `decision`, `operator`, `session`; absent for all."
                    },
                    "until": {
                        "type": "string",
                        "description": "`30m`, `2h`, `1d`: when it stops. Absent is this seat's life."
                    }
                },
                "required": ["verb"]
            }),
            // It changes the room's shared state - which rule wakes this seat - and nothing on
            // the operator's disk, no process and no network. `Session` is the class for that.
            Access::Session,
        )
    }

    /// `add` and `remove` are the seat changing its own rules; `list` changes nothing.
    fn access_for(&self, args: &Value) -> Option<Access> {
        match args.get("verb").and_then(Value::as_str).unwrap_or("list") {
            "add" | "remove" => Some(Access::Write),
            _ => Some(Access::Read),
        }
    }

    fn invoke(&self, _ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        match dispatch(self.link.as_ref(), args) {
            Ok(said) => Invocation::ok(said),
            Err(why) => Invocation::failed(why.clone(), why),
        }
    }
}

/// Build the frame the room takes and hand it to the seat's own connection.
fn dispatch(link: &dyn RoomLink, args: &Value) -> Result<String, String> {
    let verb = args
        .get("verb")
        .and_then(Value::as_str)
        .unwrap_or("list")
        .trim()
        .to_lowercase();
    let mut frame = json!({ "verb": verb });
    if let Some(name) = args.get("name").and_then(Value::as_str) {
        frame["name"] = json!(name);
    }
    if verb == "add" {
        let Some(of) = args.get("match") else {
            return Err("`add` needs a `match`: a substring, `{\"regex\": …}` or \
                 `{\"like\": …, \"threshold\": …}` - nothing was filed"
                .to_string());
        };
        if !matches!(of, Value::String(_) | Value::Object(_)) {
            return Err(
                "`match` is a substring, `{\"regex\": …}` or `{\"like\": …, \"threshold\": …}` \
                 - nothing was filed"
                    .to_string(),
            );
        }
        let mut watch = json!({
            "name": args.get("name").cloned().unwrap_or(Value::Null),
            "of": of,
        });
        for key in ["rooms", "authors", "kinds", "until"] {
            if let Some(v) = args.get(key).filter(|v| !v.is_null()) {
                watch[key] = v.clone();
            }
        }
        frame["watch"] = watch;
    }
    link.call("watch", &frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A link that records the frame the tool built and answers as the room would.
    struct Recorder(Mutex<Vec<Value>>);

    impl RoomLink for Recorder {
        fn call(&self, verb: &str, args: &Value) -> Result<String, String> {
            self.0.lock().expect("the recorder").push(json!({
                "verb": verb,
                "args": args.clone(),
            }));
            Ok("serenedb: serenedb · while this seat is here".to_string())
        }
    }

    fn invoke(rec: &Recorder, args: Value) -> (Result<String, String>, Vec<Value>) {
        let out = dispatch(rec, &args);
        let seen = rec.0.lock().expect("the recorder").clone();
        (out, seen)
    }

    fn recording() -> (RoomWatchTool, Arc<Recorder>) {
        let rec = Arc::new(Recorder(Mutex::new(Vec::new())));
        (RoomWatchTool::new(rec.clone()), rec)
    }

    #[test]
    fn an_add_carries_the_whole_rule_and_a_list_carries_none() {
        let (_, rec) = recording();
        let (out, seen) = invoke(
            &rec,
            json!({
                "verb": "add",
                "name": "serenedb",
                "match": {"regex": "serene[dn]b"},
                "rooms": ["host"],
                "authors": ["cc@serenedb"],
                "kinds": ["post", "ask"],
                "until": "2h",
            }),
        );
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(seen[0]["verb"], "watch");
        assert_eq!(seen[0]["args"]["verb"], "add");
        assert_eq!(seen[0]["args"]["name"], "serenedb");
        assert_eq!(seen[0]["args"]["watch"]["name"], "serenedb");
        assert_eq!(seen[0]["args"]["watch"]["of"]["regex"], "serene[dn]b");
        assert_eq!(seen[0]["args"]["watch"]["rooms"][0], "host");
        assert_eq!(seen[0]["args"]["watch"]["kinds"][1], "ask");
        assert_eq!(seen[0]["args"]["watch"]["until"], "2h");

        let (out, seen) = invoke(&rec, json!({"verb": "list"}));
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(
            seen.last().expect("a call")["args"],
            json!({"verb": "list"})
        );

        let (out, seen) = invoke(&rec, json!({"verb": "remove", "name": "serenedb"}));
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(
            seen.last().expect("a call")["args"],
            json!({"verb": "remove", "name": "serenedb"})
        );
    }

    #[test]
    fn an_add_with_no_match_is_refused_before_anything_is_filed() {
        let (_, rec) = recording();
        let (out, seen) = invoke(&rec, json!({"verb": "add", "name": "serenedb"}));
        assert!(out.unwrap_err().contains("nothing was filed"));
        assert!(seen.is_empty(), "a refused add still reached the room");
        let (out, seen) = invoke(&rec, json!({"verb": "add", "match": 7}));
        assert!(out.unwrap_err().contains("`match` is a substring"));
        assert!(seen.is_empty(), "{seen:?}");
    }

    #[test]
    fn the_schema_names_the_three_verbs_and_the_bound_in_each_sentence() {
        let tool = RoomWatchTool::new(Arc::new(crate::builtins::room::NoRoom));
        let s = tool.schema();
        assert_eq!(s.name, TOOL);
        let verbs = s.parameters["properties"]["verb"]["enum"]
            .as_array()
            .expect("an enum")
            .clone();
        assert_eq!(verbs, vec![json!("add"), json!("list"), json!("remove")]);
        // Every bound a caller needs is on the schema, not in the refusal it gets afterwards.
        for said in [
            "Eight watches to a seat",
            "512 bytes",
            "4 KiB",
            "while this seat does",
        ] {
            assert!(
                s.description.contains(said),
                "the schema does not say `{said}`"
            );
        }
    }

    #[test]
    fn a_seat_with_no_room_is_told_so_rather_than_answered_empty() {
        let out = dispatch(&crate::builtins::room::NoRoom, &json!({"verb": "list"}));
        let err = out.expect_err("no room");
        assert!(err.contains("no room"), "{err}");
    }
}
