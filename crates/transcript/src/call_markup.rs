//! Tool-call markup a chat-completions server echoes as `content` beside the structured
//! `tool_calls` it parsed from the same bytes: DeepSeek's DSML block and the `<tool_call>` block.
//! The calls are the record; the markup in the text is a second copy of them.

/// The openers of a call block. `｜` is U+FF5C, DeepSeek's fullwidth bar.
pub const OPENERS: &[&str] = &["<｜DSML｜", "<tool_call>"];

/// Where call markup starts in `text`: the first whole opener, or a tail that is a proper prefix
/// of one, so a stream can hold back an opener split across chunks.
pub fn start(text: &str) -> Option<usize> {
    let whole = OPENERS.iter().filter_map(|o| text.find(o)).min();
    let partial = OPENERS
        .iter()
        .flat_map(|o| {
            o.char_indices()
                .skip(1)
                .map(|(k, _)| &o[..k])
                .filter(|p| text.ends_with(p))
                .map(|p| text.len() - p.len())
        })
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
}
