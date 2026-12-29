//! Tools this build no longer offers. A stored transcript may still name one, so a call to it is
//! answered with what replaced it rather than as a misspelling.

/// The retired tool names. Both spoke to a flowy node; `crates/flowy` and `intent::chat` keep the
/// code.
pub const RETIRED: &[&str] = &["flowy", "say"];

/// Whether `name` is a tool this build used to offer.
pub fn is_retired(name: &str) -> bool {
    RETIRED.contains(&name)
}

/// What a call to a retired tool is told, or `None` for any other name. `instead` is the caller's
/// own sentence about the room, because each door reaches it under another name.
pub fn note(name: &str, instead: &str) -> Option<String> {
    is_retired(name).then(|| {
        format!("`{name}` is retired: no session has it, and nothing was sent or read. {instead}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_head_announces_no_retired_tool() {
        for name in RETIRED {
            assert!(
                !crate::head::is_head_tool(name),
                "`{name}` is in the prompt head"
            );
        }
        assert!(crate::head::is_head_tool("room"), "and the room still is");
    }

    #[test]
    fn a_retired_name_is_matched_whole() {
        assert!(note("flowy", "x").is_some());
        assert!(note("flowy_status", "x").is_none());
        assert!(note("room", "x").is_none());
    }
}
