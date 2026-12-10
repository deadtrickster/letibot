//! `providers.toml`, read for its NAMES and nothing else.
//!
//! `where: host:NAME` and `model: PROVIDER/MODEL` are the same shape — a word, a slash at most —
//! so a spawn that types a provider where a machine belongs gets a refusal about hosts, and one
//! that types a machine where a provider belongs gets a refusal about providers. Each of those is
//! true and useless. The fact that ends the search is which file the word is in, and this module
//! answers the provider half of it; [`crate::remote::Hosts`] already answers the other.
//!
//! Only section headers are read. The file's values are API keys, this is the policy crate, and a
//! refusal sentence is not worth holding one of them in memory — which is also why a door's
//! `aliases` are not resolved here: an alias is a value, and a miss costs the old message rather
//! than a wrong one.

use std::path::PathBuf;

/// Where the operator's providers are written — the same path the provider crate's
/// `keys::config_file` opens, asked of `letibot_paths` rather than restated. `$LETIBOT_PROVIDERS`
/// is a test's door and nothing else's, the way `$LETIBOT_HOSTS` is
/// [`crate::remote::hosts_file`]'s: an environment variable a project could set, and the whole
/// thing this file exists to prevent is a project naming a credential.
pub fn providers_file() -> PathBuf {
    if let Some(p) = std::env::var_os("LETIBOT_PROVIDERS").filter(|p| !p.as_os_str().is_empty()) {
        return PathBuf::from(p);
    }
    letibot_paths::config_dir()
        .unwrap_or_else(|| PathBuf::from("/.config/letibot"))
        .join("providers.toml")
}

/// The provider names in one file's text: every `[provider.NAME]` door, and every bare `[NAME]` —
/// which is a preset's door entry, the reference's `<preset>` table. The file's own sections are
/// not names, and that list is read from the config reference rather than restated here, so a
/// section added there cannot make this call `brave` a provider.
pub fn names_in_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some(inner) = line
            .strip_prefix('[')
            .and_then(|l| l.strip_suffix(']'))
            .map(|l| l.trim().trim_matches('"'))
        else {
            continue;
        };
        // `[[array]]` is a table of nothing this knows, and a dotted header is a sub-table.
        let mut parts = inner.split('.').map(|p| p.trim().trim_matches('"'));
        let Some(head) = parts.next() else { continue };
        match parts.next() {
            // A bare `[glm]` is that preset's door.
            None => {
                if !is_a_place_in_the_file(head) {
                    out.push(head.to_string());
                }
            }
            // `[provider.NAME]` is a door; `[provider]` alone is the container of them.
            Some(rest) if head == "provider" && !rest.is_empty() => out.push(rest.to_string()),
            _ => {}
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The provider names the operator's file declares. A missing or unreadable file is none: a
/// refusal that could not look the word up says the old thing, not a wrong thing. Matching a word
/// against this list - trimmed, case-insensitive, the part before a `/` - is the caller's, since
/// the two callers ask about a different word: `task` about a placement, harnessd about a model.
pub fn names() -> Vec<String> {
    std::fs::read_to_string(providers_file())
        .map(|text| names_in_text(&text))
        .unwrap_or_default()
}

/// The sections of `providers.toml` that are a place in the file rather than a provider door: the
/// first segment of every table path the config reference lists for it, with the reference's own
/// placeholders (`<preset>`, `provider.<name>`) dropped — those describe a door rather than name
/// one, which is exactly why a bare `[glm]` is a provider and `[shadow.turn_end]` is not.
fn is_a_place_in_the_file(section: &str) -> bool {
    letibot_config_ref::find("providers.toml")
        .map(|f| {
            f.tables.iter().any(|t| {
                let head = t.path.split('.').next().unwrap_or("");
                !head.contains('<') && head == section
            })
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file's grammar, and the two refusals this exists to make. The key line is here to prove
    /// a reader of names reads no value: nothing in this module looks past a section header.
    const FILE: &str = "\
[default]
provider = \"glm\"
model = \"glm-5.3\"

[glm]
key = \"sk-not-a-real-key\"
model = \"glm-5.3\"

[provider.deepseek]
base_url = \"https://api.deepseek.com\"
aliases = [\"ds\"]

[shadow]
enabled = [\"turn_end\"]

[shadow.during]
model = \"local\"

[model.\"local-llama\"]
provider = \"local\"

[prices.\"glm-5.3\"]
input = 0.6

[brave]
api_key = \"BA-not-a-real-key\"
";

    #[test]
    fn a_provider_is_its_section_and_no_other_word() {
        let got = names_in_text(FILE);
        assert_eq!(got, vec!["deepseek".to_string(), "glm".to_string()]);
        for not in [
            "default", "shadow", "model", "prices", "brave", "provider", "during",
        ] {
            assert!(
                !got.iter().any(|p| p == not),
                "`{not}` is a place in the file, not a door"
            );
        }
    }

    /// The Mac's arangodb friction, forward half: `where: glm` is a door's name in the wrong
    /// argument, and the refusal has to say so. The matching itself - trimmed, case-insensitive,
    /// the word before a `/` - is the caller's and is asserted there
    /// (`builtins::task::tests::a_where_that_names_a_provider_says_where_that_word_lives`).
    #[test]
    fn a_missing_file_names_no_providers() {
        assert!(names_in_text("").is_empty());
        assert_eq!(
            std::fs::read_to_string("/nonexistent/letibot/providers.toml")
                .map(|t| names_in_text(&t))
                .unwrap_or_default(),
            Vec::<String>::new()
        );
    }
}
