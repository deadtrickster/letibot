//! `leticode_door`: hold one model provider's rounds on this box, for a router restart
//! (`docs/door-hold.md`). The hold is a file every daemon reads, so no session is told anything.

use letibot_provider::door_hold as hold;
use serde_json::{Value, json};

pub const TOOL: &str = "leticode_door";

/// The tool's schema, for `tools/list`.
pub fn definition() -> Value {
    json!({
        "name": TOOL,
        "description": "Hold one model provider's door for every session on this box: their next \
            round waits until `release` or the deadline, then they go oldest first.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "verb": { "type": "string", "enum": ["hold", "release", "list"] },
                "provider": { "type": "string", "description": "hold, release: the provider's name (`darwin`), or `local` for this box's own server. Not a model." },
                "for": { "type": "string", "description": "hold: the deadline as a span, `20m` or `1h30m`. Default 15m, at most 2h. A second hold replaces it." },
                "why": { "type": "string", "description": "hold: a few words, said on each waiting session's status line." }
            },
            "required": ["verb"]
        }
    })
}

/// `tools/call` for `leticode_door`.
pub fn call(args: &Value) -> Result<Value, String> {
    let root =
        hold::root().ok_or("this box has no data directory: neither HOME nor XDG_DATA_HOME")?;
    let word = |key: &str| match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(Some(s.trim())),
        Some(_) => Err(format!("`{key}` must be a non-empty string")),
    };
    let verb = word("verb")?;
    if verb != Some("hold")
        && let Some(extra) = ["for", "why"].iter().find(|k| args.get(**k).is_some())
    {
        return Err(format!("`{extra}` goes with `verb: \"hold\"` alone"));
    }
    let door = || -> Result<String, String> {
        let asked = word("provider")?.ok_or("`provider` is required")?;
        hold::door_named(asked, None)
    };
    match verb {
        Some("hold") => {
            let door = door()?;
            let span = hold::span_of(word("for")?)?;
            let why = word("why")?.unwrap_or_default();
            let held = hold::hold(&root, &door, &crate::rooms::handle(), why, span)?;
            Ok(answer(&held, hold::waiting(&root, &door)))
        }
        Some("release") => {
            let door = door()?;
            let waiting = hold::waiting(&root, &door);
            let held = hold::release(&root, &door)?;
            Ok(json!({
                "released": held.door,
                "held_by": held.by,
                "waiting": waiting,
                "said": format!("{waiting} waiting round(s) go now, oldest first"),
            }))
        }
        Some("list") => Ok(json!({
            "held": hold::list(&root)
                .iter()
                .map(|(held, waiting)| answer(held, *waiting))
                .collect::<Vec<_>>(),
        })),
        _ => Err("`verb` is \"hold\", \"release\" or \"list\"".into()),
    }
}

fn answer(held: &hold::Hold, waiting: usize) -> Value {
    json!({
        "provider": held.door,
        "by": held.by,
        "why": held.why,
        "until_ms": held.until_ms,
        "waiting": waiting,
        "said": held.line(waiting),
    })
}
