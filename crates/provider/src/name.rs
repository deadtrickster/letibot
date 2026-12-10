//! What a model name means, in one place.
//!
//! The operator types one string for a model on a dozen doors - `--model`, `/models`,
//! `subagent_model`, `leticode_start`, a `task` spawn - and the doors used to disagree: a bare
//! `deepseek` was a provider to one and a local alias to another, so a run that named the door
//! sent the request model literally `deepseek` and the API refused it. One rule here, and the
//! doors call it.

use std::path::Path;

use crate::catalogue::Catalogue;
use crate::presets::Preset;

/// A model string, as exactly one meaning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Name {
    /// A door this build knows, and the model sent on it. A bare door name resolves to the
    /// door's own default rather than to itself.
    Provider {
        preset: &'static Preset,
        model: String,
    },
    /// A `PROVIDER/MODEL` whose provider resolves to nothing here: kept as the operator spelled
    /// it, so the refusal is the one that lists the doors rather than a guess between meanings.
    Unresolved {
        provider: String,
        model: Option<String>,
    },
    /// A bare word that is the `model` of two or more fleet entries. Every one of them answers
    /// it, so the word does not say which address was meant: refused, with every candidate
    /// named, rather than a guess between two servers.
    Ambiguous { model: String, names: Vec<String> },
    /// A local alias: the daemon's own server, or a `[model."…"]` block's name. Which of the two
    /// is the daemon's to say - this crate does no network and knows no endpoint.
    Local(String),
}

impl Name {
    /// The door, when this names one.
    pub fn preset(&self) -> Option<&'static Preset> {
        match self {
            Name::Provider { preset, .. } => Some(preset),
            _ => None,
        }
    }

    /// The spelling every door stores and prints: `provider/model`, or the alias as it was typed.
    pub fn spec(&self) -> String {
        match self {
            Name::Provider { preset, model } => format!("{}/{model}", preset.name),
            Name::Unresolved { provider, model } => match model {
                Some(m) => format!("{provider}/{m}"),
                None => provider.clone(),
            },
            Name::Local(alias) => alias.clone(),
            // The word as asked: there is no one spec to send, and an arm a caller has not
            // handled yet must not pick an address out of the candidates.
            Name::Ambiguous { model, .. } => model.clone(),
        }
    }
}

/// [`resolve`]'s answer: what the word means, and the one sentence to say when that is not what
/// it looked like.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub name: Name,
    /// `deepseek -> deepseek/deepseek-flash`, or the ambiguity that kept today's meaning. Said
    /// once, by the door that resolved it.
    pub said: Option<String>,
}

/// The model a door sends when the operator names only the door: its own `[<preset>]` table's
/// `model` in providers.toml, else the catalogue's rule, else this build's frozen fallback.
pub fn default_model(preset: &Preset, file: Option<&Path>, cat: &Catalogue) -> String {
    default_model_why(preset, file, cat).0
}

/// [`default_model`] with the rung that chose it, so `letibot catalogue` can say why and not only
/// which.
pub fn default_model_why(
    preset: &Preset,
    file: Option<&Path>,
    cat: &Catalogue,
) -> (String, String) {
    match crate::keys::preset_model(preset.name, file) {
        Some(m) => (
            m.clone(),
            format!("providers.toml [{0}] model = \"{m}\"", preset.name),
        ),
        None => preset.pick(cat),
    }
}

/// `spec` as exactly one meaning.
///
/// `PROVIDER/MODEL` is that pair, unchanged. A bare word a `[model."…"]` block (or `local`)
/// already answers to is the LOCAL alias it is today, because a name the operator's own file
/// declares is theirs to keep; any other bare word [`Preset::parse`] knows is that door and its
/// default model. A word that is not a name but IS the `model` exactly one entry serves is that
/// entry; of two or more it is [`Name::Ambiguous`]. Anything else is a local alias, today's
/// meaning, so a name nothing here knows is judged by the door it reaches rather than refused
/// by a guess.
pub fn resolve(spec: &str, file: Option<&Path>, cat: &Catalogue) -> Resolved {
    let asked = spec.trim();
    if let Some((provider, model)) = asked.split_once('/') {
        let (provider, model) = (provider.trim(), model.trim());
        if provider.is_empty() {
            return Resolved {
                name: Name::Local(asked.to_string()),
                said: None,
            };
        }
        let Ok(preset) = crate::registry::lookup(provider, file) else {
            // Spelled as a pair, so it stays a pair: the door's own refusal lists the names this
            // build does know, and inventing a local alias here would hide the typo.
            return Resolved {
                name: Name::Unresolved {
                    provider: provider.to_string(),
                    model: (!model.is_empty()).then(|| model.to_string()),
                },
                said: None,
            };
        };
        let model = match model.is_empty() {
            // `deepseek/` names the door and no model: the same answer as the bare word, said the
            // same way so the slash does not quietly mean something else.
            true => default_model(preset, file, cat),
            false => model.to_string(),
        };
        // R511: the model half, checked against what the door says it serves. A door this box HOSTS
        // answers the ids its server was started with and nothing else, so `darwin/darwin` used to
        // reach the server and come back `404 Unknown model id` - a spawn spent, and a session told
        // `as darwin/darwin` about a model that does not exist. A cloud door states a DEFAULT and
        // not a list, so nothing is refused there.
        if let Some(why) = not_the_doors_model(preset, &model, file) {
            return Resolved {
                name: Name::Unresolved {
                    provider: preset.name.to_string(),
                    model: Some(model),
                },
                said: Some(why),
            };
        }
        let said = (asked != format!("{}/{model}", preset.name)).then(|| {
            format!(
                "`{asked}` names no model on {0}, so the door's default is sent: `{0}/{model}`",
                preset.name
            )
        });
        return Resolved {
            name: Name::Provider { preset, model },
            said,
        };
    }
    let local = is_local_alias(asked, file);
    match crate::registry::lookup(asked, file) {
        Ok(preset) if !local => {
            let model = default_model(preset, file, cat);
            Resolved {
                said: Some(format!("{asked} -> {}/{model}", preset.name)),
                name: Name::Provider { preset, model },
            }
        }
        // Both a door and a name this box's own file answers to: today's meaning is the local
        // one, and the ambiguity is said rather than resolved silently.
        Ok(preset) if local => Resolved {
            said: Some(format!(
                "`{asked}` is both a door and a local model this box declares; this build keeps \
                 the local model, as it always has. Write `{0}/MODEL` for the door, or \
                 `{0}/{1}` for that door's default",
                preset.name,
                default_model(preset, file, cat)
            )),
            name: Name::Local(asked.to_string()),
        },
        // The word is itself a name this box's file declares: it means that entry, and no other
        // entry's `model` steals it (a match must not take a name). Said for `local` too.
        _ if local => Resolved {
            name: Name::Local(asked.to_string()),
            said: None,
        },
        _ => match fleet_entries_serving(asked, file).as_slice() {
            // The operator named the entry by what its server answers to rather than by the
            // block's own name: one entry serves the word, so that entry is what it means.
            [one] => Resolved {
                name: Name::Local(one.clone()),
                said: Some(format!("{asked} -> {one} (the model `{one}` serves)")),
            },
            // Two addresses answer one name, so the word cannot say which to send.
            many @ [_, ..] => Resolved {
                name: Name::Ambiguous {
                    model: asked.to_string(),
                    names: many.to_vec(),
                },
                said: None,
            },
            [] => Resolved {
                name: Name::Local(asked.to_string()),
                said: None,
            },
        },
    }
}

/// Whether a bare word is one this box's own `providers.toml` already answers to: `local`, or a
/// `[model."…"]` block with an address - the two names `/models` takes for a model here.
pub fn is_local_alias(word: &str, file: Option<&Path>) -> bool {
    if word == "local" {
        return true;
    }
    crate::keys::local_models(file)
        .iter()
        .any(|m| m.name == word)
}

/// Every `[model."…"]` entry whose `model` equals this word, by name and in file order. An
/// operator who types what the server answers to, rather than the block's own name, is naming
/// that entry; this is the one place that reads which entries answer to the word.
pub fn fleet_entries_serving(word: &str, file: Option<&Path>) -> Vec<String> {
    crate::keys::local_models(file)
        .into_iter()
        .filter(|m| m.model == word)
        .map(|m| m.name)
        .collect()
}

/// The sentence for a word that fleet entries serve as their `model` rather than by name: the
/// one name to write, or every candidate when more than one answers it. The empty list says the
/// word is simply not one this box declares, which is what the sentence says as well.
pub fn serving_sentence(word: &str, names: &[String]) -> String {
    match names {
        [] => format!("`{word}` is no model or name this box declares"),
        [one] => format!("`{word}` is the model `{one}` serves; write `/models {one}`"),
        many => format!(
            "`{word}` is the model {} serve, so the word does not say which to use; write \
             `/models` with the one you mean",
            many.join(", ")
        ),
    }
}

/// The sentence for a model that is not one the door says it serves: `None` when the door states no
/// model (every cloud door - its `model` key is a default, not the list it serves), and `None` when
/// this one IS the model it states.
///
/// R511: `darwin/darwin` used to reach the server and come back `404 Unknown model id`. A door this
/// box HOSTS answers the ids its server was started with and nothing else, so the wrong half of a
/// name is answerable here, before a spawn is spent on it.
pub fn not_the_doors_model(preset: &Preset, model: &str, file: Option<&Path>) -> Option<String> {
    let stated = crate::doors::stated_models(preset, file);
    if stated.is_empty() || stated.iter().any(|m| m == model.trim()) {
        return None;
    }
    Some(format!(
        "`{}/{}` is not a model {} serves: its providers.toml entry names {}. Write {}",
        preset.name,
        model.trim(),
        preset.name,
        stated.join(", "),
        stated
            .iter()
            .map(|m| format!("`{}/{m}`", preset.name))
            .collect::<Vec<_>>()
            .join(" or ")
    ))
}

/// The sentence for a model a door refused: what the door DOES carry, and the name a bare word for
/// it would have sent. Two lists, because the two kinds of door keep their answer in two places - a
/// cloud door is described by the catalogue, and a door this box hosts by its own `model` key, which
/// is what a `404 Unknown model id` from a llama-server has to be answered with: the catalogue
/// carries nothing for a server nobody publishes. `None` when neither list exists.
pub fn unknown_model(
    preset: &Preset,
    model: &str,
    file: Option<&Path>,
    cat: &Catalogue,
) -> Option<String> {
    let carries = cat.model_names(preset.catalogue_id);
    if carries.is_empty() {
        let stated = crate::doors::stated_models(preset, file);
        if stated.is_empty() || stated.iter().any(|m| m == model) {
            return None;
        }
        return Some(format!(
            "`{}/{model}` is not the model {} serves: its providers.toml entry names {}. Write \
             {}",
            preset.name,
            preset.name,
            stated.join(", "),
            stated
                .iter()
                .map(|m| format!("`{}/{m}`", preset.name))
                .collect::<Vec<_>>()
                .join(" or ")
        ));
    }
    if carries.iter().any(|m| m == model) {
        return None;
    }
    Some(format!(
        "`{}/{model}` is not a model the catalogue carries for {}: it carries {}. A bare `{}` \
         sends {}",
        preset.name,
        preset.name,
        carries.join(", "),
        preset.name,
        default_model(preset, file, cat)
    ))
}

/// The nearest name this box would take for a model a door cannot answer.
///
/// A model the catalogue has no row for has no window either, and a session planned against no
/// window is a session nothing compacts: the refusal for one is right, and `task
/// model="deepseek/deepseek-chat"` was refused with nothing to try next (mac1 #4491). This is the
/// one thing a reader needs beside that refusal - the closest `PROVIDER/MODEL` the door carries and
/// `/models` would accept - picked by how near the word is, never by a range of guesses: a name too
/// far away to be the word's own spelling is `None`, because a wrong suggestion costs a round trip
/// and teaches the wrong name.
pub fn nearest_model(spec: &str, file: Option<&Path>, cat: &Catalogue) -> Option<String> {
    let (door, model) = spec.trim().split_once('/')?;
    let preset = crate::registry::lookup(door, file).ok()?;
    let carried = cat.models(preset.catalogue_id);
    // A model the door carries needs no suggestion, and a door the catalogue says nothing about is
    // not evidence about any model.
    if carried.is_empty() || carried.iter().any(|(m, _)| m == model) {
        return None;
    }
    let want = model.to_ascii_lowercase();
    let mut best: Option<(usize, &String)> = None;
    for (name, _) in &carried {
        let d = distance(&want, &name.to_ascii_lowercase());
        let better = match best {
            // Shorter, then alphabetical: one word spelled two ways must not depend on the
            // catalogue's own order.
            Some((was, held)) => {
                d < was || (d == was && (name.len(), name.as_str()) < (held.len(), held.as_str()))
            }
            None => true,
        };
        if better {
            best = Some((d, name));
        }
    }
    let (d, name) = best?;
    // Near enough is the word's own spelling: a third of the longer of the two, plus one, so a
    // typo suggests and a different model does not.
    let longest = want.chars().count().max(name.chars().count());
    if d > longest / 3 + 1 {
        return None;
    }
    Some(format!("{}/{name}", preset.name))
}

/// Levenshtein over characters, two rows: what "near" means here, and nothing more.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.chars().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A catalogue carrying one door, scored so the RULE picks `probe-flash`: the widest window
    /// wins before price does, which is why the cheap model is the wide one.
    fn catalogue(tag: &str) -> Catalogue {
        let dir = std::env::temp_dir().join(format!("letibot-name-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("models.json");
        std::fs::write(
            &path,
            r#"{"probe":{"models":{
                "probe-flash":{"limit":{"context":400000},"cost":{"input":0.1,"output":0.2}},
                "probe-pro":{"limit":{"context":200000},"cost":{"input":2.0,"output":4.0}}}},
              "fam":{"models":{
                "fam-one":{"limit":{"context":128000},"cost":{"input":1.0,"output":1.0}}}}}"#,
        )
        .unwrap();
        Catalogue::read(&path).unwrap()
    }

    fn providers(tag: &str, body: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("letibot-prov-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("providers.toml");
        std::fs::write(&path, body).unwrap();
        path
    }

    /// The door `probe`, over the catalogue above: a `[provider.probe]` entry, so `catalogue`
    /// names the fixture's provider id.
    fn door(tag: &str, extra: &str) -> std::path::PathBuf {
        providers(
            tag,
            &format!(
                "[provider.probe]\nprotocol = \"chat-completions\"\n\
                 url = \"https://probe.invalid/v1\"\nmodel = \"probe-pro\"\n\
                 catalogue = \"probe\"\nkey = \"sk-t\"\n{extra}"
            ),
        )
    }

    /// The suggestion beside "nobody can name a window for it": what the door carries, nearest to
    /// the word, and nothing at all when the word is a different model rather than a misspelling.
    #[test]
    fn the_nearest_model_is_the_one_a_mistyped_word_meant() {
        let cat = catalogue("nearest");
        let file = door("nearest", "");
        assert_eq!(
            nearest_model("probe/probe-flsh", Some(&file), &cat).as_deref(),
            Some("probe/probe-flash"),
            "one letter short, and the door's cheap model is the word it meant"
        );
        assert_eq!(
            nearest_model("probe/probe-pro", Some(&file), &cat),
            None,
            "a model the door carries needs no suggestion"
        );
        assert_eq!(
            nearest_model("nothing-here/probe-flash", Some(&file), &cat),
            None,
            "no door, no suggestion - a guess across doors teaches the wrong name"
        );
        assert_eq!(
            nearest_model("probe/entirely-another-model", Some(&file), &cat),
            None,
            "a different model is not a misspelling"
        );
        assert_eq!(
            nearest_model("probe-flash", Some(&file), &cat),
            None,
            "a bare word names no model to correct"
        );
    }

    #[test]
    fn a_bare_door_name_is_that_door_and_its_default_model() {
        let cat = catalogue("bare");
        let file = door("bare", "");
        let preset = crate::registry::lookup("probe", Some(&file)).expect("the fixture's door");
        let r = resolve("probe", Some(&file), &cat);
        assert_eq!(
            r.name,
            Name::Provider {
                preset,
                model: "probe-flash".into()
            },
            "the catalogue's rule, not the ask itself"
        );
        assert_eq!(r.said.as_deref(), Some("probe -> probe/probe-flash"));
        assert_eq!(r.name.spec(), "probe/probe-flash");
    }

    #[test]
    fn a_providers_toml_model_line_beats_the_catalogues_rule() {
        let cat = catalogue("line");
        let file = door("line", "\n[probe]\nmodel = \"probe-pro\"\n");
        let r = resolve("probe", Some(&file), &cat);
        assert_eq!(r.name.spec(), "probe/probe-pro", "{r:?}");
        assert_eq!(r.said.as_deref(), Some("probe -> probe/probe-pro"));
        let preset = crate::registry::lookup("probe", Some(&file)).unwrap();
        assert_eq!(
            default_model(preset, Some(&file), &cat),
            "probe-pro",
            "the door's own table is what a bare word sends"
        );
        // Without the line the catalogue's rule answers, and the door's frozen `model` is the
        // last resort - so the two answers are told apart by the line alone.
        let plain = door("line-plain", "");
        let preset = crate::registry::lookup("probe", Some(&plain)).unwrap();
        assert_eq!(default_model(preset, Some(&plain), &cat), "probe-flash");
    }

    #[test]
    fn a_pair_is_unchanged_and_a_slash_with_no_model_takes_the_default() {
        let cat = catalogue("pair");
        let file = door("pair", "");
        let preset = crate::registry::lookup("probe", Some(&file)).unwrap();
        let pair = resolve("probe/probe-pro", Some(&file), &cat);
        assert_eq!(
            pair.name,
            Name::Provider {
                preset,
                model: "probe-pro".into()
            }
        );
        assert_eq!(pair.said, None, "a pair is what it says it is");
        let half = resolve("probe/", Some(&file), &cat);
        assert_eq!(half.name.spec(), "probe/probe-flash");
        assert!(
            half.said
                .as_deref()
                .unwrap_or("")
                .contains("names no model")
        );
    }

    #[test]
    fn a_local_alias_is_unchanged_and_wins_over_a_door_of_the_same_name() {
        let cat = catalogue("local");
        let file = door(
            "local",
            "\n[model.\"probe\"]\nurl = \"http://127.0.0.1:9\"\nmodel = \"local-probe\"\n",
        );
        let r = resolve("probe", Some(&file), &cat);
        assert_eq!(r.name, Name::Local("probe".into()));
        let said = r.said.expect("the ambiguity is said");
        assert!(said.contains("both a door and a local model"), "{said}");
        // And `local` itself stays the daemon's own server, never a door.
        assert_eq!(
            resolve("local", Some(&file), &cat).name,
            Name::Local("local".into())
        );
    }

    #[test]
    fn a_word_that_is_neither_a_door_nor_a_declared_model_keeps_its_old_meaning() {
        let cat = catalogue("other");
        let file = providers("other", "");
        let r = resolve("qwen-3.8-27b", Some(&file), &cat);
        assert_eq!(r.name, Name::Local("qwen-3.8-27b".into()));
        assert_eq!(r.said, None);
        // An unknown provider stays a PAIR, so the door's own refusal lists the names it knows.
        assert!(matches!(
            resolve("nobody/x", Some(&file), &cat).name,
            Name::Unresolved { .. }
        ));
        assert_eq!(
            resolve("nobody/x", Some(&file), &cat).name.spec(),
            "nobody/x",
            "a pair the resolver cannot place is still spelled as it was asked"
        );
    }

    #[test]
    fn a_model_the_door_does_not_carry_names_the_doors_models_and_its_default() {
        let cat = catalogue("unknown");
        let file = door("unknown", "");
        let preset = crate::registry::lookup("probe", Some(&file)).unwrap();
        let said = unknown_model(preset, "probe-huge", Some(&file), &cat).expect("a sentence");
        assert!(
            said.contains("probe-flash") && said.contains("probe-pro"),
            "{said}"
        );
        assert!(said.contains("A bare `probe` sends probe-flash"), "{said}");
        // A model the catalogue does carry is not a refusal, and neither is a door the catalogue
        // has never heard of: an empty list is not evidence.
        assert_eq!(
            unknown_model(preset, "probe-flash", Some(&file), &cat),
            None
        );
        assert_eq!(
            unknown_model(&crate::presets::OPENAI, "anything", Some(&file), &cat),
            None
        );
    }

    /// The operator named an entry by what its server answers to, not by the block's own name.
    /// One entry serves the word, so that entry is what the word means - said, so the start line
    /// tells them which one was picked.
    #[test]
    fn a_word_that_is_one_entrys_model_is_that_entry() {
        let cat = catalogue("served");
        let file = providers(
            "served",
            "[model.\"local.qwe-flash\"]\nurl = \"http://127.0.0.1:9\"\n\
             model = \"qwen-3.8-flash-next\"\n",
        );
        assert_eq!(
            fleet_entries_serving("qwen-3.8-flash-next", Some(&file)),
            vec!["local.qwe-flash".to_string()]
        );
        let r = resolve("qwen-3.8-flash-next", Some(&file), &cat);
        assert_eq!(r.name, Name::Local("local.qwe-flash".into()), "{r:?}");
        assert_eq!(r.name.spec(), "local.qwe-flash");
        let said = r.said.expect("the step from the word to the entry is said");
        assert_eq!(
            said,
            "qwen-3.8-flash-next -> local.qwe-flash (the model `local.qwe-flash` serves)"
        );
        // The block's own name still resolves by name, with nothing said about it.
        let by_name = resolve("local.qwe-flash", Some(&file), &cat);
        assert_eq!(by_name.name, Name::Local("local.qwe-flash".into()));
        assert_eq!(by_name.said, None, "a name is what it says it is");
        // A word nothing serves keeps today's meaning: the local alias the door judges.
        let other = resolve("qwen-3.9-99b", Some(&file), &cat);
        assert_eq!(other.name, Name::Local("qwen-3.9-99b".into()));
        assert_eq!(other.said, None);
    }

    /// A match must not take a name: a word that is itself a declared entry's name is that entry,
    /// whether or not another entry's `model` is the same word (the review's failures A and B).
    #[test]
    fn a_name_no_other_entrys_model_steals() {
        let cat = catalogue("stolen");
        // A: `qwen-3.8-27b` is dense78's model AND an entry of its own: it is its own entry.
        let file = providers(
            "stolen",
            "[model.\"dense78\"]\nurl = \"http://127.0.0.1:9\"\nmodel = \"qwen-3.8-27b\"\n\
             [model.\"qwen-3.8-27b\"]\nurl = \"http://127.0.0.1:10\"\n\
             model = \"qwen-3.8-27b-fp8\"\n",
        );
        let r = resolve("qwen-3.8-27b", Some(&file), &cat);
        assert_eq!(r.name, Name::Local("qwen-3.8-27b".into()), "{r:?}");
        assert_eq!(r.said, None, "a name is what it says it is");
        // B: an entry whose `model` defaults to its own name, beside an entry serving that name -
        // by name it is one entry, never the ambiguity.
        let file = providers(
            "stolen-b",
            "[model.\"local.qwen\"]\nurl = \"http://127.0.0.1:9\"\nmodel = \"qwen-3.8\"\n\
             [model.\"qwen-3.8\"]\nurl = \"http://127.0.0.1:10\"\n",
        );
        let r = resolve("qwen-3.8", Some(&file), &cat);
        assert_eq!(r.name, Name::Local("qwen-3.8".into()), "{r:?}");
    }

    /// Two addresses, one model name. Which server the word means is the operator's to say, so
    /// the word is refused with both named rather than this rule settling it.
    #[test]
    fn a_model_two_entries_serve_is_refused_naming_both() {
        let cat = catalogue("served-two");
        let file = providers(
            "served-two",
            "[model.\"a.serve\"]\nurl = \"http://127.0.0.1:9\"\nmodel = \"one-model\"\n\n\
             [model.\"b.serve\"]\nurl = \"http://127.0.0.1:8\"\nmodel = \"one-model\"\n",
        );
        let r = resolve("one-model", Some(&file), &cat);
        match &r.name {
            Name::Ambiguous { model, names } => {
                assert_eq!(model, "one-model");
                assert_eq!(
                    names,
                    &["a.serve".to_string(), "b.serve".to_string()],
                    "{r:?}"
                );
            }
            other => panic!("two entries serve this model, so it is refused: {other:?}"),
        }
        let said = serving_sentence("one-model", &["a.serve".into(), "b.serve".into()]);
        assert!(said.contains("a.serve, b.serve"), "{said}");
        assert!(said.contains("/models"), "{said}");
        // One entry's sentence names it and tells the operator what to write.
        let one = serving_sentence("one-model", &["a.serve".into()]);
        assert_eq!(
            one,
            "`one-model` is the model `a.serve` serves; write `/models a.serve`"
        );
    }
}
