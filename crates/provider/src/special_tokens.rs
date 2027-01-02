//! The spellings a model's chat template takes for structure, and the escape that keeps text
//! that merely SPELLS one from reaching it as one.
//!
//! llama.cpp tokenizes a rendered prompt with special-token parsing on, so a tool result quoting
//! `<｜deepseek_image｜>` becomes the image token, and DeepSeek's template raises on it: every
//! later request replays that history, so the session can never speak again. The escape is one
//! U+2060 WORD JOINER after the literal's first character - the template's own `in` test no
//! longer matches, the model still reads the word, and dropping the joiner gives the bytes back.

use std::borrow::Cow;

use serde_json::Value;

/// U+2060 WORD JOINER: zero width, no line break, and in no tokenizer's vocabulary.
pub const JOINER: char = '\u{2060}';

/// What a door's model spells its special tokens as. Declared per dialect, because a template we
/// do not know is a door we must not edit: a joiner in prose is harmless, but guessing a family
/// wrong is a second copy of the list that drifts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Special {
    /// Nothing declared: text goes out as it is.
    None,
    /// DeepSeek: the `<｜name｜>` family - image, sentence boundaries, turn markers, DSML tags.
    DeepSeek,
    /// Qwen, and darwin, which is Flash-Next with retrained attention on the same template.
    Qwen,
    /// GLM-5.3-Flash and its point releases.
    Glm,
}

/// DeepSeek's own tokens, as the family is spelled in the vocab. The image token is the one the
/// template raises on; the rest are structural to the tokenizer and break a turn the same way.
pub const DEEPSEEK_LITERALS: &[&str] = &[
    "<｜deepseek_image｜>",
    "<｜begin▁of▁sentence｜>",
    "<｜end▁of▁sentence｜>",
    "<｜User｜>",
    "<｜Assistant｜>",
    "<｜tool▁results▁｜>",
    "<｜DSML｜",
];

/// Qwen3.8's, out of `letibot_dialect_qwen::tokens` - the turn boundaries, the media markers and
/// the tool-call and thinking tags a rendered prompt is built from.
pub const QWEN_LITERALS: &[&str] = &[
    "<|im_start|>",
    "<|im_end|>",
    "<|endoftext|>",
    "<|vision_start|>",
    "<|vision_end|>",
    "<|image_pad|>",
    "<|video_pad|>",
    "<tool_call>",
    "</tool_call>",
    "<tool_response>",
    "</tool_response>",
    "<think>",
    "</think>",
];

/// GLM-5.3-Flash's, out of `letibot_dialect_glm::tokens`, `[gMASK]` and `<sop>` included.
pub const GLM_LITERALS: &[&str] = &[
    "[gMASK]",
    "<sop>",
    "<|system|>",
    "<|user|>",
    "<|assistant|>",
    "<|observation|>",
    "<think>",
    "</think>",
    "<tool_call>",
    "</tool_call>",
    "<tool_response>",
    "</tool_response>",
    "<arg_key>",
    "</arg_key>",
    "<arg_value>",
    "</arg_value>",
    "<|begin_of_image|>",
    "<|image|>",
    "<|end_of_image|>",
    "<|endoftext|>",
];

impl Special {
    /// The literals this dialect declares.
    pub fn literals(self) -> &'static [&'static str] {
        match self {
            Special::None => &[],
            Special::DeepSeek => DEEPSEEK_LITERALS,
            Special::Qwen => QWEN_LITERALS,
            Special::Glm => GLM_LITERALS,
        }
    }

    /// Whether to escape the whole `<｜name｜>` family rather than only the declared literals: a
    /// DeepSeek token nobody has named yet is still a token the vocab will take for structure.
    fn takes_family(self) -> bool {
        self == Special::DeepSeek
    }

    /// The dialect a model NAME says it is. Empty when the name says nothing: a renamed model is
    /// read off the template its server reports, which is the other half of the same rule.
    pub fn of_model(model: &str) -> Special {
        let m = model.to_ascii_lowercase();
        if m.contains("deepseek") {
            Special::DeepSeek
        } else if m.contains("glm") || m.contains("zhipu") {
            Special::Glm
        } else if m.contains("qwen") || m.contains("darwin") {
            Special::Qwen
        } else {
            Special::None
        }
    }

    /// The dialect a chat template says its model is, read off the literals the template writes.
    pub fn of_template(template: &str) -> Special {
        if template.contains("<｜deepseek_image｜>") || crate::dialect::template_is_dsml(template)
        {
            Special::DeepSeek
        } else if template.contains("[gMASK]") {
            Special::Glm
        } else if template.contains("<|im_start|>") {
            Special::Qwen
        } else {
            Special::None
        }
    }
}

/// [`Special::of_model`], and the template its server reported when the name said nothing.
pub fn of(model: &str, served: Option<&str>) -> Special {
    match Special::of_model(model) {
        Special::None => served.map_or(Special::None, Special::of_template),
        known => known,
    }
}

/// `text` with a joiner after the first character of every special token it spells. Unchanged
/// (borrowed, byte-identical) when it spells none, so an ordinary message costs nothing and its
/// bytes stay the prefix cache's.
pub fn escape(special: Special, text: &str) -> Cow<'_, str> {
    if special == Special::None || text.len() < 2 {
        return Cow::Borrowed(text);
    }
    let mut out: Option<String> = None;
    let mut done = 0usize;
    while let Some((at, end)) = next_hit(special, &text[done..]) {
        let at = done + at;
        let end = done + end;
        let buf = out.get_or_insert_with(|| String::with_capacity(text.len() + 16));
        buf.push_str(&text[done..at]);
        // One byte into the literal: `<` of `<|im_start|>`, `[` of `[gMASK]`, `<` of `<｜...｜>`.
        let split = text[at..].chars().next().map_or(1, char::len_utf8);
        buf.push_str(&text[at..at + split]);
        buf.push(JOINER);
        buf.push_str(&text[at + split..end]);
        done = end;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&text[done..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(text),
    }
}

/// The earliest declared literal (or family token) in `s`, as `(start, end)` bytes, longest at a
/// tie so `</think>` is never half-matched by a shorter entry that happens to be its prefix.
fn next_hit(special: Special, s: &str) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for lit in special.literals() {
        if let Some(at) = s.find(lit) {
            earliest((at, at + lit.len()), &mut best);
        }
    }
    if special.takes_family()
        && let Some(hit) = family_hit(s)
    {
        earliest(hit, &mut best);
    }
    best
}

/// Keep the earliest hit, the longest at a tie.
fn earliest(hit: (usize, usize), best: &mut Option<(usize, usize)>) {
    if best.is_none_or(|b| hit.0 < b.0 || (hit.0 == b.0 && hit.1 > b.1)) {
        *best = Some(hit);
    }
}

/// DeepSeek's shape: `<`, U+FF5C, a name of at most 40 characters with none of `<`, `>` or another
/// bar in it, then U+FF5C. The trailing `｜` alone is enough - `<｜DSML｜ calls>` is the same token
/// with a word after it.
fn family_hit(s: &str) -> Option<(usize, usize)> {
    const BAR: char = '\u{ff5c}';
    let mut from = 0usize;
    while let Some(found) = s[from..].find('<') {
        let at = from + found;
        let rest = &s[at..];
        if let Some(mut inner) = rest.strip_prefix('<')
            && let Some(after_bar) = inner.strip_prefix(BAR)
        {
            inner = after_bar;
            let mut taken = 0usize;
            for (k, c) in inner.char_indices() {
                if c == BAR && taken > 0 {
                    return Some((
                        at,
                        at + '<'.len_utf8() + BAR.len_utf8() + k + BAR.len_utf8(),
                    ));
                }
                if c == BAR || c == '<' || c == '>' || c.is_whitespace() || taken >= 40 {
                    break;
                }
                taken = k + c.len_utf8();
            }
        }
        from = at + '<'.len_utf8();
    }
    None
}

/// Escape every text-bearing field of a chat-completions body: a message's `content` as a string
/// or as text parts, its `reasoning_content`, the `arguments` string a call carries, and the tool
/// schemas the template prints into the prompt. Never a field that is an id, and never the shape.
pub fn escape_body(special: Special, body: &mut Value) {
    if special == Special::None {
        return;
    }
    if let Some(tools) = body.get_mut("tools") {
        escape_strings(special, tools);
    }
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for m in messages {
        let Some(obj) = m.as_object_mut() else {
            continue;
        };
        if let Some(Value::String(s)) = obj.get_mut("content") {
            escape_in_place(special, s);
        }
        if let Some(Value::Array(parts)) = obj.get_mut("content") {
            for p in parts {
                if p.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(Value::String(t)) = p.get_mut("text")
                {
                    escape_in_place(special, t);
                }
            }
        }
        if let Some(Value::String(s)) = obj.get_mut("reasoning_content") {
            escape_in_place(special, s);
        }
        if let Some(Value::Array(calls)) = obj.get_mut("tool_calls") {
            for c in calls {
                if let Some(Value::String(s)) =
                    c.get_mut("function").and_then(|f| f.get_mut("arguments"))
                {
                    escape_in_place(special, s);
                }
            }
        }
    }
}

/// Every string under `v`, which is schema the template prints as prose: a description is text a
/// model reads, and a token spelled in one is the same hazard as one in a tool result.
fn escape_strings(special: Special, v: &mut Value) {
    match v {
        Value::String(s) => escape_in_place(special, s),
        Value::Array(a) => a.iter_mut().for_each(|x| escape_strings(special, x)),
        Value::Object(o) => o.values_mut().for_each(|x| escape_strings(special, x)),
        _ => {}
    }
}

fn escape_in_place(special: Special, s: &mut String) {
    if let Cow::Owned(escaped) = escape(special, s) {
        *s = escaped;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The escape a literal should come out as, written where the joiner can be read.
    fn escaped(lit: &str) -> String {
        let mut c = lit.chars();
        let first = c.next().expect("a literal has a first character");
        let rest: String = c.collect();
        format!("{first}{JOINER}{rest}")
    }

    /// A DeepSeek image token is the one that kills a session, and the same rule must catch the
    /// rest of the family and the other dialects' boundaries.
    #[test]
    fn every_dialects_own_token_is_escaped_and_a_normal_word_is_not() {
        for (special, token) in [
            (Special::DeepSeek, "<｜deepseek_image｜>"),
            (Special::DeepSeek, "<｜begin▁of▁sentence｜>"),
            (Special::DeepSeek, "<｜tool▁results▁｜>"),
            (Special::Qwen, "<|im_start|>"),
            (Special::Qwen, "<think>"),
            (Special::Qwen, "</think>"),
            (Special::Glm, "[gMASK]"),
            (Special::Glm, "<|observation|>"),
            (Special::Glm, "<|begin_of_image|>"),
        ] {
            let text = format!("a {token} b");
            let out = escape(special, &text);
            assert_eq!(out, format!("a {} b", escaped(token)), "{special:?}");
            let back: String = out.chars().filter(|c| *c != JOINER).collect();
            assert_eq!(back, text, "the escape is reversible");
        }
        // A word that is nobody's token is borrowed back untouched: byte-identical, no alloc.
        for text in [
            "plain text",
            "<b>html</b>",
            "a < b and b > c",
            "<|not a token|>",
        ] {
            let out = escape(Special::DeepSeek, text);
            assert!(matches!(out, Cow::Borrowed(_)), "{text:?} was touched");
            assert_eq!(out, text);
        }
        assert_eq!(
            escape(Special::None, "<｜deepseek_image｜>"),
            "<｜deepseek_image｜>"
        );
    }

    /// A token nobody declared is still one the DeepSeek vocab will take for structure: the whole
    /// `<｜name｜>` family is escaped, not only the names in the table.
    #[test]
    fn the_whole_deepseek_family_is_escaped_including_one_nobody_declared() {
        let out = escape(Special::DeepSeek, "x <｜some_future_token｜> y");
        assert_eq!(out, format!("x {} y", escaped("<｜some_future_token｜>")));
        // The tag form the template assembles from the marker and a word after it.
        assert_eq!(
            escape(Special::DeepSeek, "<｜DSML｜ calls>"),
            format!("{} calls>", escaped("<｜DSML｜"))
        );
    }

    /// Only text is escaped. A field that is an id, or the template's own structure, is not.
    #[test]
    fn the_body_keeps_its_ids_and_its_structure() {
        let mut body = json!({"messages": [
            {"role": "tool", "tool_call_id": "c<｜deepseek_image｜>", "content": "read <｜deepseek_image｜>"},
            {"role": "user", "content": [{"type": "text", "text": "<｜deepseek_image｜>"},
                                         {"type": "image_url", "image_url": {"url": "data:x"}}]},
            {"role": "assistant", "content": "ok", "reasoning_content": "a <｜deepseek_image｜> b",
             "tool_calls": [{"id": "c1", "function": {"name": "read", "arguments": "{\"p\":\"<｜begin▁of▁sentence｜>\"}"}}]},
        ],
        "tools": [{"type": "function", "function": {"name": "read", "description": "Reads <｜begin▁of▁sentence｜> files."}}]});
        escape_body(Special::DeepSeek, &mut body);
        assert_eq!(body["messages"][0]["tool_call_id"], "c<｜deepseek_image｜>");
        assert_eq!(
            body["messages"][0]["content"],
            format!("read {}", escaped("<｜deepseek_image｜>"))
        );
        assert_eq!(
            body["messages"][1]["content"][0]["text"],
            escaped("<｜deepseek_image｜>")
        );
        assert_eq!(
            body["messages"][1]["content"][1]["image_url"]["url"],
            "data:x"
        );
        assert_eq!(
            body["messages"][2]["reasoning_content"],
            format!("a {} b", escaped("<｜deepseek_image｜>"))
        );
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["function"]["arguments"],
            format!("{{\"p\":\"{}\"}}", escaped("<｜begin▁of▁sentence｜>"))
        );
        assert_eq!(
            body["tools"][0]["function"]["description"],
            format!("Reads {} files.", escaped("<｜begin▁of▁sentence｜>"))
        );
        assert_eq!(body["tools"][0]["function"]["name"], "read");
    }

    /// The two signals, name and template, the same pair the call-markup rule reads.
    #[test]
    fn the_name_or_the_template_names_the_dialect() {
        assert_eq!(of("deepseek-v4.1-flash", None), Special::DeepSeek);
        assert_eq!(of("deepseek-chat", None), Special::DeepSeek);
        assert_eq!(of("glm-5.3-flash", None), Special::Glm);
        assert_eq!(of("qwen-3.8-27b", None), Special::Qwen);
        assert_eq!(of("darwin", None), Special::Qwen);
        assert_eq!(of("kimi-k3.1-pro", None), Special::None);
        assert_eq!(
            of(
                "ds-v4.1",
                Some("{%- set IMG = \"<｜deepseek_image｜>\" -%}")
            ),
            Special::DeepSeek
        );
        assert_eq!(
            of("some-rename", Some("{{ '<|im_start|>' + m.content }}")),
            Special::Qwen
        );
        assert_eq!(
            of("some-rename", Some("{%- set x = '[gMASK]' -%}")),
            Special::Glm
        );
        assert_eq!(
            of("some-rename", Some("user\n{{ m.content }}")),
            Special::None
        );
    }
}
