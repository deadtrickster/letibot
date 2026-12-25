//! Tool-call markup a chat-completions server echoes as `content` beside the structured
//! `tool_calls` it parsed from the same bytes: DeepSeek's DSML block and the `tool_call` block.
//! The calls are the record; the markup in the text is a second copy of them.
//!
//! The same markup is also what a DSML model writes when its server does NOT parse it: then the
//! block in the text is the only copy of the call, and reading it back is the difference between
//! the call running and the turn ending with the model's intention shown to it as prose.
//! [`parse_dsml`] is that reader.

use crate::ToolCall;

/// The openers of a call block. `｜` is U+FF5C, DeepSeek's fullwidth bar.
pub const OPENERS: &[&str] = &["<｜DSML｜", "<tool_call>"];

/// DeepSeek V4's DSML marker, as the tag prefix. The template defines it as the two fullwidth
/// bars around `DSML`, and every tag of the dialect is this literal with a word after it.
pub const DSML: &str = "<｜DSML｜";

/// The marker's token without the bracket that opens a tag. A chat template builds its tags from
/// this and its own `<`, so this — and not [`DSML`] — is what says a server renders the dialect.
pub const DSML_TOKEN: &str = "｜DSML｜";

/// The DSML block's own opener. A `<｜DSML｜` that is not this is not a call block: the dialect
/// writes nothing else the harness has to read back.
pub const DSML_CALLS: &str = "<｜DSML｜ calls>";

/// The DSML block's close. One per block, however many invokes it holds.
pub const DSML_CALLS_CLOSE: &str = "</｜DSML｜ calls>";

/// What the block's opener has after the marker. A `<｜DSML｜` followed by anything else opens
/// nothing this harness reads, so a stream holds these bytes while they are still arriving and
/// releases them the moment they diverge.
pub const DSML_CALLS_SUFFIX: &str = " calls>";

/// One call inside a DSML block, with its name in the tag: `<｜DSML｜ invoke name="bash">`.
const DSML_INVOKE: &str = "<｜DSML｜ invoke";
const DSML_INVOKE_CLOSE: &str = "</｜DSML｜ invoke>";
const DSML_PARAM: &str = "<｜DSML｜ parameter";
const DSML_PARAM_CLOSE: &str = "</｜DSML｜ parameter>";

/// Where call markup starts in `text`: the first whole opener, or a tail that is a proper prefix
/// of one, so a stream can hold back an opener split across chunks.
pub fn start(text: &str) -> Option<usize> {
    let whole = OPENERS.iter().filter_map(|o| text.find(o)).min();
    let partial = OPENERS
        .iter()
        .filter_map(|o| partial_at_tail(text, o))
        .min();
    match (whole, partial) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// `text` up to its call markup, trailing whitespace dropped. Unchanged when it has none.
pub fn strip(text: &str) -> &str {
    match start(text) {
        Some(at) => text[..at].trim_end(),
        None => text,
    }
}

/// The proper prefixes of `open` — every leading run but `open` itself, shortest first after the
/// first character. A stream tail that is one of these may still become the opener.
fn prefixes(open: &str) -> impl Iterator<Item = &str> {
    open.char_indices().skip(1).map(|(k, _)| &open[..k])
}

/// Where `text` ends with a proper prefix of `open`, as a byte offset into it: the point a stream
/// holds from, because the next chunk may complete the opener. `None` when nothing of the tail
/// could still become one.
pub fn partial_at_tail(text: &str, open: &str) -> Option<usize> {
    prefixes(open)
        .filter(|p| text.ends_with(p))
        .map(|p| text.len() - p.len())
        .min()
}

/// Whether `tail` is a proper prefix of `open`: nothing of it rules the opener out, and it has
/// not arrived whole yet. The question a stream holds back on.
pub fn could_be_an_opener(tail: &str, open: &str) -> bool {
    !tail.is_empty() && tail.chars().count() < open.chars().count() && open.starts_with(tail)
}

/// The DSML block in `text` after `from`: where it starts, where it ends (just past its close),
/// and the block's own bytes. `None` while there is no whole block: an opener that has not closed
/// is not a block yet, and the caller holds its text instead of guessing.
pub fn block(text: &str, from: usize) -> Option<(usize, usize, &str)> {
    let at = text[from..].find(DSML_CALLS)? + from;
    let close = text[at + DSML_CALLS.len()..].find(DSML_CALLS_CLOSE)?;
    let end = at + DSML_CALLS.len() + close + DSML_CALLS_CLOSE.len();
    Some((at, end, &text[at..end]))
}

/// One DSML call block read back: the calls it names, in the order it writes them. `None` when it
/// is not a block this reader can trust — no opener and close, no invoke in it, a tag it cannot
/// finish, or a parameter marked JSON whose bytes are not JSON. A block that cannot be read is
/// left as text: a call this reader invented would run something the model did not ask for.
///
/// Values are the block's own bytes. The template writes them as they are — a string as is with
/// `string="true"`, anything else as JSON with `string="false"` — so there is nothing to unescape,
/// and inventing an unescape would corrupt a command that spells a backslash.
pub fn parse_dsml(block: &str) -> Option<Vec<ToolCall>> {
    let body = block
        .strip_prefix(DSML_CALLS)?
        .strip_suffix(DSML_CALLS_CLOSE)?;
    let mut calls = Vec::new();
    let mut rest = body;
    loop {
        let between = rest.trim_start();
        let Some(tag) = between.strip_prefix(DSML_INVOKE) else {
            // The template separates invokes with a newline and writes nothing else between them.
            if between.is_empty() {
                break;
            }
            return None;
        };
        let gt = tag.find('>')?;
        let name = attr(&tag[..gt], "name")?;
        let close = tag.find(DSML_INVOKE_CLOSE)?;
        let args = dsml_params(&tag[gt + 1..close])?;
        rest = &tag[close + DSML_INVOKE_CLOSE.len()..];
        calls.push(ToolCall {
            id: String::new(),
            name,
            arguments: args,
        });
    }
    (!calls.is_empty()).then_some(calls)
}

/// The parameters of one DSML invoke as the JSON object the harness replays a call as.
fn dsml_params(body: &str) -> Option<String> {
    let mut out = serde_json::Map::new();
    let mut rest = body;
    loop {
        let between = rest.trim_start();
        let Some(tag) = between.strip_prefix(DSML_PARAM) else {
            if between.is_empty() {
                break;
            }
            return None;
        };
        let gt = tag.find('>')?;
        let name = attr(&tag[..gt], "name")?;
        // Absent is a string: `string="true|false"` is the template's instruction to the model,
        // and a call that left it out said a string better than it said a number.
        let as_json = attr(&tag[..gt], "string").is_some_and(|v| v == "false");
        let close = tag.find(DSML_PARAM_CLOSE)?;
        let raw = &tag[gt + 1..close];
        let value = match (
            as_json,
            serde_json::from_str::<serde_json::Value>(raw.trim()),
        ) {
            (true, Ok(v)) => v,
            (true, Err(_)) => return None,
            (false, _) => serde_json::Value::String(raw.to_string()),
        };
        out.insert(name, value);
        rest = &tag[close + DSML_PARAM_CLOSE.len()..];
    }
    Some(serde_json::Value::Object(out).to_string())
}

/// One attribute of a DSML tag's attribute run, `name="bash"`: the value between the quotes, raw.
fn attr(run: &str, want: &str) -> Option<String> {
    let mut rest = run;
    while let Some(at) = rest.find(want) {
        let after = &rest[at + want.len()..];
        // A boundary and an `=` are what make this the attribute and not the tail of another one's
        // name: `xname="…"` is not `name`.
        let boundary = at == 0 || rest[..at].ends_with(char::is_whitespace);
        rest = after;
        if boundary
            && let Some(rest2) = after.strip_prefix('=')
            && let Some(value) = rest2.strip_prefix('"')
            && let Some(end) = value.find('"')
        {
            return Some(value[..end].to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_dsml_block_is_cut() {
        let t = "Checking.\n\n<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"bash\">\n</｜DSML｜ invoke>\n</｜DSML｜ calls>";
        assert_eq!(strip(t), "Checking.");
        assert_eq!(strip("<｜DSML｜ calls>"), "");
    }

    #[test]
    fn a_split_opener_at_the_tail_is_held() {
        for tail in ["<", "<｜", "<｜DS", "<｜DSML"] {
            let t = format!("ok {tail}");
            assert_eq!(start(&t), Some(3), "{tail:?}");
            assert_eq!(strip(&t), "ok");
        }
        assert_eq!(start("<tool_"), Some(0));
    }

    #[test]
    fn plain_text_is_untouched() {
        assert_eq!(start("a < b and c > d"), None);
        assert_eq!(strip("done.\n"), "done.\n");
        assert_eq!(
            strip("｜DSML｜ without a bracket"),
            "｜DSML｜ without a bracket"
        );
    }

    #[test]
    fn xml_tool_call_is_cut() {
        assert_eq!(
            strip("hi\n<tool_call>\n{\"name\":\"x\"}\n</tool_call>"),
            "hi"
        );
    }

    /// What the template says a call looks like, byte for byte, is what the reader reads back.
    #[test]
    fn a_dsml_block_reads_back_as_its_calls() {
        let block = "<｜DSML｜ calls>\n\
             <｜DSML｜ invoke name=\"web_fetch\">\n\
             <｜DSML｜ parameter name=\"url\" string=\"true\">https://example.com</｜DSML｜ parameter>\n\
             <｜DSML｜ parameter name=\"format\" string=\"true\">markdown</｜DSML｜ parameter>\n\
             </｜DSML｜ invoke>\n\
             <｜DSML｜ invoke name=\"bash\">\n\
             <｜DSML｜ parameter name=\"command\" string=\"true\">ls -la | head</｜DSML｜ parameter>\n\
             <｜DSML｜ parameter name=\"memory\" string=\"false\">512</｜DSML｜ parameter>\n\
             </｜DSML｜ invoke>\n\
             </｜DSML｜ calls>";
        let calls = parse_dsml(block).expect("the block reads back");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "web_fetch");
        assert_eq!(
            calls[0].arguments,
            r#"{"url":"https://example.com","format":"markdown"}"#
        );
        assert_eq!(calls[1].name, "bash");
        assert_eq!(
            calls[1].arguments,
            r#"{"command":"ls -la | head","memory":512}"#
        );
    }

    /// The block's bytes are the value: a command with a quote, a newline and a backslash is what
    /// the model wrote, with nothing taken out of it.
    #[test]
    fn a_parameter_value_is_the_blocks_own_bytes() {
        let block = "<｜DSML｜ calls><｜DSML｜ invoke name=\"bash\">\
             <｜DSML｜ parameter name=\"command\" string=\"true\">echo \"a\\b\"\ntrue</｜DSML｜ parameter>\
             </｜DSML｜ invoke></｜DSML｜ calls>";
        let calls = parse_dsml(block).expect("the block reads back");
        assert_eq!(
            calls[0].arguments,
            "{\"command\":\"echo \\\"a\\\\b\\\"\\ntrue\"}"
        );
        let back: serde_json::Value = serde_json::from_str(&calls[0].arguments).unwrap();
        assert_eq!(back["command"], "echo \"a\\b\"\ntrue");
    }

    /// A call with no parameters is a call with none, and its arguments are an empty object: the
    /// shape every tool takes for `{}`.
    #[test]
    fn an_invoke_without_parameters_takes_an_empty_object() {
        let block =
            "<｜DSML｜ calls><｜DSML｜ invoke name=\"todo\"></｜DSML｜ invoke></｜DSML｜ calls>";
        let calls = parse_dsml(block).expect("the block reads back");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "todo");
        assert_eq!(calls[0].arguments, "{}");
    }

    /// What a reader cannot trust it does not invent: no block, no invokes, an unterminated tag,
    /// and a parameter marked JSON that is not JSON all answer None so the block stays as text.
    #[test]
    fn a_dsml_block_that_cannot_be_read_says_so() {
        let cases = [
            "not a block at all",
            "<｜DSML｜ calls></｜DSML｜ calls>",
            "<｜DSML｜ invoke name=\"bash\"></｜DSML｜ invoke>",
            "<｜DSML｜ calls><｜DSML｜ invoke></｜DSML｜ invoke></｜DSML｜ calls>",
            "<｜DSML｜ calls><｜DSML｜ invoke name=\"bash\">\
             <｜DSML｜ parameter name=\"n\" string=\"false\">512M</｜DSML｜ parameter>\
             </｜DSML｜ invoke></｜DSML｜ calls>",
            "<｜DSML｜ calls>words</｜DSML｜ calls>",
        ];
        for case in cases {
            assert!(parse_dsml(case).is_none(), "read a call out of {case:?}");
        }
    }

    /// The block's own span, so a stream can hold exactly it: an opener with no close is not a
    /// block, and a closed one ends just past its close tag.
    #[test]
    fn a_closed_block_is_a_span_and_an_open_one_is_not() {
        let text = "ok <｜DSML｜ calls>a</｜DSML｜ calls> tail";
        let (at, end, body) = block(text, 0).expect("the block");
        assert_eq!(body, "<｜DSML｜ calls>a</｜DSML｜ calls>");
        assert_eq!(&text[..at], "ok ");
        assert_eq!(&text[end..], " tail");
        assert_eq!(block("ok <｜DSML｜ calls>a", 0), None);
        // The search starts where the caller says, so the text before it is never re-read.
        assert_eq!(
            block("<｜DSML｜ calls>a</｜DSML｜ calls>", DSML_CALLS.len()),
            None
        );
    }

    /// The prefix question a hold-back asks: `｜D` may still become the marker, `｜Dx` may not,
    /// and the whole marker is not "could be" — it is.
    #[test]
    fn a_prefix_of_the_marker_is_resolved_as_soon_as_it_diverges() {
        assert!(could_be_an_opener("<", DSML));
        assert!(could_be_an_opener("<｜DSM", DSML));
        assert!(!could_be_an_opener("", DSML));
        assert!(!could_be_an_opener("<｜DSML｜", DSML));
        assert!(!could_be_an_opener("<｜DSML｜x", DSML));
        assert!(!could_be_an_opener("<x", DSML));
    }

    /// Where the hold starts when the marker is only partly there, and nothing at all when the
    /// tail rules it out — the difference between holding three bytes and holding an answer.
    #[test]
    fn a_partial_marker_is_held_from_where_it_starts() {
        assert_eq!(partial_at_tail("ok <", DSML), Some(3));
        assert_eq!(partial_at_tail("ok <｜DS", DSML), Some(3));
        assert_eq!(partial_at_tail("ok <｜DSML", DSML), Some(3));
        assert_eq!(partial_at_tail("ok <x", DSML), None);
        assert_eq!(partial_at_tail("", DSML), None);
    }

    /// The block's opener is the marker with its word after it, so a stream that holds the suffix
    /// while it arrives and a reader that looks for the opener agree on the same bytes.
    #[test]
    fn the_opener_is_the_marker_and_its_word() {
        assert_eq!(format!("{DSML}{DSML_CALLS_SUFFIX}"), DSML_CALLS);
    }
}
