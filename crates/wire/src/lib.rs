//! The head-api contract, defined once: fence names and versions, the protocol number and floor,
//! and the stable route names `/v1/info` answers. The bridge writes from these constants, and
//! letichat's TypeScript is generated from them, so the two cannot name different versions.

pub mod contract;
pub mod corpus;
pub mod fence;
pub mod generate;
pub mod proposal;
pub mod ui;

/// `X-Letibot-Protocol` and `/v1/info`'s `protocol`. On L3 a change a client must know about moves
/// this number (`docs/protocol/versioning.md` PROPOSED 6).
pub const HEAD_API_PROTOCOL: &str = "1";
/// The oldest client this server still answers.
pub const HEAD_API_OLDEST_CLIENT: &str = "1";

/// The stable names of the routes head-api answers. Names, never paths, so a path can move under a
/// client that knows the name. The `/.well-known/` documents are fixed by their RFCs and not named.
pub const ROUTE_NAMES: &[&str] = &[
    "info",
    "chat.completions",
    "models.list",
    "cards.list",
    "cards.answer",
    "cards.secret",
    "sessions.list",
    "sessions.start",
    "sessions.wake",
    "sessions.status",
    "sessions.modes",
    "sessions.history",
    "sessions.queue",
    "sessions.queue.withdraw",
    "sessions.children",
    "child.transcript",
    "sessions.todos",
    "sessions.verbs",
    "sessions.verb",
    "sessions.model",
    "sessions.mode",
    "sessions.visibility",
    "sessions.selection",
    "sessions.interrupt",
    "tool.payload",
    "media.bytes",
    "blobs.read",
    "blobs.upload",
    "hosts.list",
    "folders.list",
    "projects.list",
    "projects.get",
    "rooms.list",
    "rooms.read",
    // What a `#<seq>` names: the line, its room, its thread, the page this box shows it on.
    "rooms.ref",
    "rooms.say",
    "rooms.events",
    "rooms.who",
    "rooms.pins",
    "rooms.pin",
    "rooms.react",
    "rooms.search",
    "rooms.announcements",
    "seats.list",
    "seats.todos",
    "seats.messages",
    "seats.message",
    "seats.events",
    "seats.todo",
    "seats.todo.answer",
    "seats.todo.move",
    "claudecode.sessions",
    "claudecode.history",
    "claudecode.events",
    "rooms.marks",
    "attention.list",
    "pair.start",
    "pair.poll",
    "pair.cancel",
    "operator.pair.lookup",
    "operator.pair.approve",
    "operator.pair.deny",
    "operator.links",
    "operator.revoke",
];

/// What head-api sends a chat unasked. `notify` is the POST to the chat's `/api/letibot/notify`
/// when a card opens or settles with no completion attached.
pub const PUSHES: &[&str] = &["notify"];

/// `/v1/info`'s `fences`: each fence's name and the version its writer emits.
pub fn fence_versions() -> serde_json::Value {
    serde_json::Value::Object(
        fence::FENCES
            .iter()
            .map(|f| (f.name.to_string(), serde_json::Value::from(f.version)))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_names_are_unique_and_dotted_lowercase() {
        let mut sorted = ROUTE_NAMES.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ROUTE_NAMES.len());
        for n in ROUTE_NAMES {
            assert!(n.chars().all(|c| c.is_ascii_lowercase() || c == '.'), "{n}");
        }
    }

    #[test]
    fn the_floor_is_not_above_the_protocol() {
        let floor: u32 = HEAD_API_OLDEST_CLIENT.parse().unwrap();
        let now: u32 = HEAD_API_PROTOCOL.parse().unwrap();
        assert!(floor <= now);
    }

    #[test]
    fn fence_versions_names_every_fence() {
        let v = fence_versions();
        assert_eq!(v.as_object().unwrap().len(), fence::FENCES.len());
        assert_eq!(v[fence::TOOL], 1);
    }
}
