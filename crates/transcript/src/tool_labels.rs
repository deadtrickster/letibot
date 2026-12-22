//! A tool id's human words, once. The head-api fence and the TUI's tool row both word an id, and
//! two tables are two answers for one call.
//!
//! The rules mirror the LibreChat fork's `packages/chat/src/core/parts/toolLabels.ts` — the same
//! tables, the same humanize — so the chat and the head say one thing about one tool. The fork's
//! first sources have no counterpart here: the wire carries no advertised title (`McpToolSpec`
//! stores a name, a description and a schema) and no client localization catalogue.

/// The prefix a mounted MCP tool name carries, and the delimiter between its halves
/// (`tools::builtins::external::mcp::mounted_name` builds the id from these two).
pub const MCP_PREFIX: &str = "mcp__";
/// The delimiter between the two halves of a mounted MCP name.
pub const MCP_DELIMITER: &str = "__";

/// The ids that are not a phrase, and the phrase to show for them (the fork's `KNOWN_TOOL_LABELS`).
const KNOWN: [(&str, &str); 8] = [
    ("brave_web_search", "Web Search"),
    ("brave_local_search", "Local Search"),
    ("image_edit", "Edit image"),
    ("image_generate", "Create image"),
    ("generate_image", "Create image"),
    ("cad_edit", "Edit CAD model"),
    ("web_fetch", "Read web page"),
    ("web_search", "Web Search"),
];

/// The ids a catalogue words that its id does not say (the fork's friendly-name table), minus
/// `ask_user_question`: the head draws that row's exchange itself, and its id is the word a person
/// types at `/`, so rewording it would cost the row more than it gains.
const FRIENDLY: [(&str, &str); 18] = [
    ("execute_code", "Code"),
    ("run_tools_with_code", "Code"),
    ("run_tools_with_bash", "Code"),
    ("bash_tool", "Code"),
    ("check_background_task", "Background tasks"),
    ("web_search", "Web Search"),
    ("image_gen_oai", "Image Generation"),
    ("gemini_image_gen", "Image Generation"),
    ("image_edit_oai", "Image Edit"),
    ("file_search", "File Search"),
    ("retrieval", "File Search"),
    ("code_interpreter", "Code Analysis"),
    ("create_file", "Create File"),
    ("set_memory", "Save Memory"),
    ("edit_file", "Edit File"),
    ("delete_memory", "Delete Memory"),
    ("skill", "Skill"),
    ("read_file", "Read File"),
];

/// The server and the tool of a mounted MCP name. `None` for anything else, and for a name that
/// carries the prefix but no tool half: neither names a tool a person could read about.
pub fn mcp_parts(name: &str) -> Option<(&str, &str)> {
    let (server, tool) = name.strip_prefix(MCP_PREFIX)?.split_once(MCP_DELIMITER)?;
    (!server.is_empty() && !tool.is_empty()).then_some((server, tool))
}

/// The tables' words for an id, looked up by its tool half when it is a mounted MCP name — the
/// tool is what the call did; the server says where, and is told separately.
pub fn known_label(name: &str) -> Option<&'static str> {
    let tool = mcp_parts(name).map(|(_, tool)| tool).unwrap_or(name);
    KNOWN
        .iter()
        .chain(FRIENDLY.iter())
        .find(|(id, _)| *id == tool)
        .map(|(_, label)| *label)
}

/// The words for an id: the tables' when one names it, the id humanized otherwise. `None` when the
/// words would only repeat the id, which is a head's cue to draw the id itself.
pub fn tool_label(name: &str) -> Option<String> {
    let tool = mcp_parts(name).map(|(_, tool)| tool).unwrap_or(name);
    let words = known_label(name)
        .map(str::to_string)
        .unwrap_or_else(|| humanize_tool_name(tool));
    (words != name).then_some(words)
}

/// The fork's `humanizeToolName`: the camel splits, then a split on every separator, then a capital
/// on each word. The rest of a word is left exactly as it came — an acronym its author spelled is
/// their own, and `MCP` should not become `Mcp`.
pub fn humanize_tool_name(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    for (i, c) in chars.iter().enumerate() {
        let boundary = i > 0 && {
            let prev = chars[i - 1];
            // `createIssue` is `create Issue`.
            ((prev.is_lowercase() || prev.is_numeric()) && c.is_uppercase())
                // `HTTPServer` is `HTTP Server`: the last capital of a run opens the next word,
                // which is the one place a capital run is cut rather than left whole.
                || (prev.is_uppercase()
                    && c.is_uppercase()
                    && chars.get(i + 1).is_some_and(|n| n.is_lowercase()))
        };
        if !word.is_empty() && (boundary || is_separator(*c)) {
            words.push(std::mem::take(&mut word));
        }
        if !is_separator(*c) {
            word.push(*c);
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
        .iter()
        .map(|w| {
            let mut out = String::with_capacity(w.len() + 1);
            for (i, c) in w.chars().enumerate() {
                if i == 0 {
                    out.extend(c.to_uppercase());
                } else {
                    out.push(c);
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The separators the fork splits words on: `[_-\\s.:/]`.
fn is_separator(c: char) -> bool {
    matches!(c, '_' | '-' | '.' | ':' | '/') || c.is_whitespace()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The id the tools mount is the id a reader takes apart. A mounted name that names no tool is
    /// not parts rather than a part named nothing.
    #[test]
    fn a_mounted_name_is_its_server_and_its_tool() {
        assert_eq!(
            mcp_parts("mcp__github__create_issue"),
            Some(("github", "create_issue"))
        );
        assert_eq!(mcp_parts("mcp__github"), None, "a server with no tool");
        assert_eq!(mcp_parts("mcp__github__"), None, "an empty tool half");
        assert_eq!(mcp_parts("mcp____tool"), None, "an empty server half");
        assert_eq!(mcp_parts("read"), None);
        assert_eq!(mcp_parts(""), None);
    }

    /// The fork's vectors, byte for byte: this is the function the chat already runs, so a row
    /// here and a row there may not disagree about where a word breaks.
    #[test]
    fn an_id_humanizes_to_the_words_the_chat_shows() {
        assert_eq!(humanize_tool_name(""), "");
        assert_eq!(humanize_tool_name("cad_check"), "Cad Check");
        assert_eq!(humanize_tool_name("render-scad"), "Render Scad");
        assert_eq!(humanize_tool_name("someAction"), "Some Action");
        assert_eq!(humanize_tool_name("HTTPServer"), "HTTP Server");
        assert_eq!(humanize_tool_name("v2Api"), "V2 Api");
        assert_eq!(humanize_tool_name("read"), "Read");
        // And this is why `mcp_parts` exists: without the split, the id's own prefix is a word,
        // which is exactly what the chat shows for a name it cannot parse.
        assert_eq!(
            humanize_tool_name("mcp__github__create_issue"),
            "Mcp Github Create Issue"
        );
    }

    #[test]
    fn the_table_wins_over_the_humanize_and_the_tool_half_is_looked_up() {
        assert_eq!(known_label("web_search"), Some("Web Search"));
        assert_eq!(known_label("mcp__x__execute_code"), Some("Code"));
        assert_eq!(known_label("mcp__github__create_issue"), None);
        assert_eq!(known_label("notes"), None);
    }

    #[test]
    fn a_mounted_name_is_labelled_from_its_own_words() {
        assert_eq!(
            tool_label("mcp__github__create_issue").as_deref(),
            Some("Create Issue"),
            "the label names the tool; `github` is the server, and travels beside it"
        );
        assert_eq!(
            tool_label("mcp__brave__brave_web_search").as_deref(),
            Some("Web Search")
        );
    }

    /// A label that repeats the id says nothing, and a head that draws one has to know the
    /// difference between "no words for this" and "these are its words".
    #[test]
    fn an_id_that_is_already_the_words_has_no_label() {
        assert_eq!(tool_label("Read"), None);
        assert_eq!(tool_label(""), None);
        assert_eq!(tool_label("notes").as_deref(), Some("Notes"));
    }
}
