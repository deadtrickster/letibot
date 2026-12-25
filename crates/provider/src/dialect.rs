//! Which model a door answers with, in the one respect the chat-completions stream has to branch
//! on: the markup a model writes its tool calls in as ordinary TEXT.
//!
//! A door that parses its own calls sends them as `tool_calls` and leaves the text the model's
//! words. DeepSeek V4's dialect does both at once: the template its server renders tells the model
//! to write a `<｜DSML｜ calls>` block, and a server that parsed it tends to echo the block in
//! `content` beside the calls it made — while a server that did NOT parse it leaves the block as
//! the only copy of the call. Both are the same fact about the dialect, and neither is a fact
//! about any other model: GLM, Kimi and Qwen write no such block, and holding back their `<`s or
//! cutting their text would be this daemon editing what a person was answered.
//!
//! Two signals say it, and only these: the model's name, and the chat template a door the operator
//! hosts reports for itself at `/props`. Nothing else decides whether a reply's text is touched.

use letibot_transcript::call_markup;

/// How a model writes its tool calls inside the text of a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Markup {
    /// No call markup in the text: the words a person was answered go out as they arrive.
    #[default]
    Plain,
    /// DeepSeek V4's DSML: a `<｜DSML｜ calls>` block is held out of the stream and read back as
    /// calls when the server left them there.
    Dsml,
}

/// The DSML dialect by model name: DeepSeek V4 and its point releases — `deepseek-v4.1-flash`,
/// `DeepSeek-V4.1-Flash-1214`, `deepseek-v41`. The V3-era names a metered deepseek door answers
/// with (`deepseek-chat`, `deepseek-reasoner`, `deepseek-flash`) are not this dialect. A door that
/// hides a V4 behind another name — `ds-v4.1`, a task-alias — is read by its template instead.
pub fn names_dsml(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("deepseek") && names_version_4(&m)
}

/// `v4` at the start of a word run and not followed by a letter: `v4`, `v4.1` and `v41` count;
/// `v14`, `v4x` and the `v4` inside `rev4` do not.
fn names_version_4(m: &str) -> bool {
    m.match_indices("v4").any(|(at, _)| {
        let starts_a_word = at == 0 || !m.as_bytes()[at - 1].is_ascii_alphanumeric();
        let next = m.as_bytes().get(at + 2).copied();
        starts_a_word && !next.is_some_and(|c| c.is_ascii_alphabetic())
    })
}

/// A chat template of this dialect: the token is the template's own literal — the fixture defines it
/// once as `｜DSML｜` and builds every tag from it and a `<` — so a server that renders it has told
/// us what its model writes. The token and not the whole marker because the template is free to
/// assemble the tag from the two, as DeepSeek's does.
pub fn template_is_dsml(template: &str) -> bool {
    template.contains(call_markup::DSML_TOKEN)
}

/// What this model writes, from the two signals: the name it is asked with, and the template its
/// server reported (`None` when nothing was asked, or the door answers no `/props`).
pub fn markup(model: &str, served: Option<&str>) -> Markup {
    if names_dsml(model) || served.is_some_and(template_is_dsml) {
        Markup::Dsml
    } else {
        Markup::Plain
    }
}

/// The chat template a server reports at `/props`, read once for the daemon's life and shared by
/// everyone who asks: the mid-system rule and this one look at the same bytes. The first answer
/// stands, `None` included — a door that says nothing about its template is asked once, not asked
/// again by every session that opens on it.
pub fn served_template(props: &str, probe: impl FnOnce() -> Option<String>) -> Option<String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashMap::new()));
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(known) = seen.get(props) {
        return known.clone();
    }
    let read = probe();
    seen.insert(props.to_string(), read.clone());
    read
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names the operator's doors are asked with, and the ones that must stay untouched.
    #[test]
    fn the_v4_names_are_dsml_and_the_rest_are_not() {
        for name in [
            "deepseek-v4.1-flash",
            "DeepSeek-V4.1-Flash-1214",
            "deepseek-v4",
            "deepseek-v41",
            "fleet/DeepSeek-V4.1",
        ] {
            assert!(names_dsml(name), "{name} is V4");
        }
        for name in [
            "deepseek-chat",
            "deepseek-reasoner",
            "deepseek-flash",
            "glm-5.3-flash",
            "qwen3.8-27b",
            "kimi-k2.5",
            // A `v4` that is somebody else's version, and one buried in a word.
            "deepseek-v14",
            "deepseek-rev4x",
        ] {
            assert!(!names_dsml(name), "{name} is not the DSML dialect");
        }
    }

    /// A template of the dialect is the marker and nothing else: the server's own text around it
    /// is prose, and another family's template never writes it.
    #[test]
    fn a_server_that_renders_the_dsml_template_says_so() {
        assert!(template_is_dsml(
            "{%- set DSML = \"｜DSML｜\" -%}\n\
             {{- \"<\" ~ DSML ~ \" calls>\" -}}"
        ));
        assert!(!template_is_dsml("user\n{{ m.content }}"));
        assert!(!template_is_dsml("DSML without the fullwidth bars"));
    }

    /// The name is enough, the template is enough, and neither one alone is required of a door:
    /// a metered door is never probed, and a renamed model is read off its server.
    #[test]
    fn either_signal_makes_a_door_dsml() {
        assert_eq!(markup("deepseek-v4.1-flash", None), Markup::Dsml);
        assert_eq!(markup("ds-v4.1", Some("<｜DSML｜ calls>")), Markup::Dsml);
        assert_eq!(
            markup("glm-5.3-flash", Some("qwen's own template")),
            Markup::Plain
        );
        assert_eq!(markup("deepseek-chat", None), Markup::Plain);
    }

    /// The probe is asked once per server and its first answer stands, `None` included: a door
    /// that says nothing about its template is asked once, not asked again by every session on it.
    #[test]
    fn a_server_is_asked_once_for_its_template() {
        let asked = std::cell::Cell::new(0usize);
        let probe = || {
            asked.set(asked.get() + 1);
            Some("<｜DSML｜ calls>".to_string())
        };
        let at = format!("http://127.0.0.1:{}/props", std::process::id());
        let first = served_template(&at, probe);
        let again = served_template(&at, probe);
        assert_eq!(first.as_deref(), Some("<｜DSML｜ calls>"));
        assert_eq!(again, first, "the first answer stands");
        let silent = format!("http://127.0.0.1:{}/props-silent", std::process::id());
        assert_eq!(served_template(&silent, || None), None);
        assert_eq!(
            served_template(&silent, || panic!(
                "a door that said nothing was asked twice"
            )),
            None
        );
        assert_eq!(asked.get(), 1, "one probe for the one server that answered");
    }
}
