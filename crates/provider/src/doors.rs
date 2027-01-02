//! The doors this box can answer on, as ONE list, so a `task` spawn, a `/models` line and the
//! `harness` view all name the same doors with the same model a bare word sends. A door with no
//! key is not here: this box cannot pay for it, and listing it is the invitation costing a spawn.

use std::path::Path;

use crate::presets::Preset;

/// One door this box can answer on: its name, the model a bare word for it sends, and whether this
/// box hosts it (a server of ours answers the ids it was started with, which is why its model is
/// checked and a cloud door's is not).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seated {
    pub name: String,
    pub model: String,
    pub self_hosted: bool,
}

impl Seated {
    /// The spelling a person writes: `darwin-lab2x1/darwin-180b`.
    pub fn spec(&self) -> String {
        format!("{}/{}", self.name, self.model)
    }
}

/// Every door this box can actually answer on, with the model a bare word for it sends, and then
/// every `[model."…"]` entry the file declares - what `/models` would take today. A door with no
/// key is not here: this box cannot pay for it. The catalogue is read once for the lot.
pub fn seated(file: Option<&Path>) -> Vec<Seated> {
    let cat = crate::catalogue::Catalogue::load();
    let mut out: Vec<Seated> = Vec::new();
    for door in crate::registry::all(file) {
        if crate::keys::resolve(door, None, file).is_err() {
            continue;
        }
        out.push(Seated {
            name: door.name.to_string(),
            model: crate::name::default_model(door, file, &cat),
            self_hosted: crate::registry::self_hosted(door.name, file),
        });
    }
    for m in crate::keys::local_models(file) {
        out.push(Seated {
            name: m.name,
            model: m.model,
            self_hosted: true,
        });
    }
    out
}

/// [`seated`] as the one line a tool description can afford: `a/b, c/d`.
pub fn seated_line(file: Option<&Path>) -> String {
    let rows: Vec<String> = seated(file).iter().map(Seated::spec).collect();
    if rows.is_empty() {
        return "none: this box has no key for any door, so a child can only inherit this \
                session's model"
            .to_string();
    }
    rows.join(", ")
}

/// The doors whose NAME starts with `word`, for a word no door answers by its own name or an alias
/// (`darwin-lab` among the doors this box has). One is what the word meant; two is a question the
/// word did not answer, and both are named by the caller rather than picked.
pub fn starting_with(word: &str, file: Option<&Path>) -> Vec<Seated> {
    let want = word.trim().to_ascii_lowercase();
    if want.is_empty() {
        return Vec::new();
    }
    let cat = crate::catalogue::Catalogue::load();
    let mut out: Vec<Seated> = Vec::new();
    for door in crate::registry::all(file) {
        if door.name.to_ascii_lowercase().starts_with(&want) {
            out.push(Seated {
                name: door.name.to_string(),
                model: crate::name::default_model(door, file, &cat),
                self_hosted: crate::registry::self_hosted(door.name, file),
            });
        }
    }
    for m in crate::keys::local_models(file) {
        if m.name.to_ascii_lowercase().starts_with(&want) {
            out.push(Seated {
                name: m.name,
                model: m.model,
                self_hosted: true,
            });
        }
    }
    out
}

/// The sentence for a word that is a prefix of more than one door: both (or all) names, and the
/// fact that the word did not choose.
pub fn ambiguous_sentence(word: &str, candidates: &[Seated]) -> String {
    let names: Vec<String> = candidates.iter().map(Seated::spec).collect();
    format!(
        "`{word}` is more than one door this box can answer on: {}. Write the one you mean",
        names.join(", ")
    )
}

/// The model ids a door DECLARES for itself in its `[provider.<name>]` table: a door this box hosts
/// answers the ids it was started with and nothing else, while a cloud door's `model` key is a
/// default and not a list. Read off the door's own `fallback_model`, not off the file again.
pub fn stated_models(preset: &Preset, file: Option<&Path>) -> Vec<String> {
    if !crate::registry::self_hosted(preset.name, file) {
        return Vec::new();
    }
    if preset.fallback_model.trim().is_empty() {
        return Vec::new();
    }
    vec![preset.fallback_model.to_string()]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only what a test writes in its own file: every name here is the fixture's.
    fn a_file(tag: &str, body: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("letibot-doors-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the fixture directory");
        let file = dir.join("providers.toml");
        std::fs::write(&file, body).expect("the fixture's providers file");
        file
    }

    /// The list is what `/models` would take: doors with a key, each with the model a bare word for
    /// it sends, and the file's own local models after them. A door with no key is not one, and the
    /// keyless door here is the fixture's own so the test reads nothing of the box's environment.
    #[test]
    fn a_door_with_no_key_is_not_a_door_this_box_can_answer_on() {
        let file = a_file(
            "seated",
            "[provider.darwin-lab2x1]\nprotocol = \"chat-completions\"\n\
             url = \"http://127.0.0.1:9/v1/chat/completions\"\nkey = \"k\"\n\
             model = \"darwin-180b\"\nhosting = \"self\"\n\n\
             [provider.zzz-mine]\nprotocol = \"chat-completions\"\n\
             url = \"http://127.0.0.1:11/v1/chat/completions\"\nkey_env = \"ZZZ_MINE_API_KEY\"\n\
             model = \"zzz-1\"\n",
        );
        let seated = seated(Some(&file));
        assert_eq!(
            seated
                .iter()
                .filter(|d| d.name.starts_with("darwin") || d.name.starts_with("zzz"))
                .cloned()
                .collect::<Vec<_>>(),
            vec![Seated {
                name: "darwin-lab2x1".into(),
                model: "darwin-180b".into(),
                self_hosted: true,
            }],
            "the door with a key is the one a spawn can use, and `zzz-mine` has none: {seated:?}"
        );
        assert!(
            seated_line(Some(&file)).contains("darwin-lab2x1/darwin-180b"),
            "{}",
            seated_line(Some(&file))
        );
        assert!(
            !seated_line(Some(&file)).contains("zzz"),
            "a keyless door is not promised to the model: {}",
            seated_line(Some(&file))
        );
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    /// A word that is a prefix of two doors names both: the ambiguity is the operator's to settle,
    /// and picking the first is what sent a spawn to the wrong server.
    #[test]
    fn a_prefix_of_two_doors_names_both() {
        let file = a_file(
            "prefix",
            "[provider.darwin-local]\nprotocol = \"chat-completions\"\n\
             url = \"http://127.0.0.1:9/v1/chat/completions\"\nkey = \"k\"\nmodel = \"Darwin-R3\"\n\
             hosting = \"self\"\n\n\
             [provider.darwin-lab2x1]\nprotocol = \"chat-completions\"\n\
             url = \"http://127.0.0.1:10/v1/chat/completions\"\nkey = \"k\"\nmodel = \"darwin-180b\"\n\
             hosting = \"self\"\n",
        );
        let both = starting_with("darwin", Some(&file));
        let mut specs: Vec<String> = both.iter().map(Seated::spec).collect();
        specs.sort();
        assert_eq!(
            specs,
            ["darwin-lab2x1/darwin-180b", "darwin-local/Darwin-R3"],
            "both doors a `darwin` could mean, and the order is the file's own"
        );
        let said = ambiguous_sentence("darwin", &both);
        assert!(said.contains("darwin-local/Darwin-R3"), "{said}");
        assert!(said.contains("darwin-lab2x1/darwin-180b"), "{said}");
        assert!(said.contains("Write the one you mean"), "{said}");
        // A longer word that only one door starts with IS that door.
        assert_eq!(
            starting_with("darwin-lab", Some(&file))
                .iter()
                .map(Seated::spec)
                .collect::<Vec<_>>(),
            ["darwin-lab2x1/darwin-180b"]
        );
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    /// A model is a list only for a door this box hosts; a cloud door's `model` key is a default,
    /// and checking it would refuse the catalogue's other models.
    #[test]
    fn a_model_is_checked_only_where_this_box_hosts_the_door() {
        let file = a_file(
            "stated",
            "[provider.darwin-lab2x1]\nprotocol = \"chat-completions\"\n\
             url = \"http://127.0.0.1:9/v1/chat/completions\"\nkey = \"k\"\nmodel = \"darwin-180b\"\n\
             hosting = \"self\"\n\n\
             [provider.deepseek]\nkey = \"k\"\nmodel = \"deepseek-flash\"\n",
        );
        let hosted = crate::registry::lookup("darwin-lab2x1", Some(&file)).expect("a door");
        assert_eq!(stated_models(hosted, Some(&file)), ["darwin-180b"]);
        let cloud = crate::registry::lookup("deepseek", Some(&file)).expect("a door");
        assert!(
            stated_models(cloud, Some(&file)).is_empty(),
            "a cloud door's `model` key is its default, not the list it serves"
        );
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }
}
