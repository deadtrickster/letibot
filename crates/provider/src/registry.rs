//! The doors this box knows: the built-ins, changed or added to by `[provider.<name>]` entries in
//! providers.toml, plus one door per base-URL variable (`ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`).
//!
//! ```toml
//! [provider.myproxy]
//! protocol = "chat-completions"   # anthropic-messages | responses | genai
//! url = "http://127.0.0.1:4000/v1/chat/completions"
//! key_env = "MYPROXY_API_KEY"     # or key = "…"
//! model = "qwen-coder"
//! window = 131072                 # optional, when no catalogue carries it
//! fixed = ["temperature"]         # sampling keys the endpoint refuses
//! aliases = ["proxy"]
//! effort_field = "reasoning_effort"   # with effort_levels = ["off", "low", "high", "max"]
//! effort = "budget"               # level | budget: the level is a number, not a template word
//! effort_budget = ["low=1024", "medium=4096", "high=none"]
//! effort_pinned = "high"          # the one level word always sent, with a budget
//! max_tokens_field = "max_completion_tokens"
//! reasoning_echo = "always"       # tools | always | never
//! reasoning_required = "thinking" # true (tool-call messages) | false | tool-calls | thinking
//!                                 # (every assistant message while the round thinks)
//! tool_schema = "typed-enum"      # plain | typed-enum
//! room_schema = "oneof"           # today | oneof: the `room` tool's shape in this door's heads
//! json_object = true
//! cache_key = true
//! client_gate = true              # send our User-Agent; a 403 is explained as the client gate
//! thinking_locked = ["3.1"]       # models that refuse `thinking: disabled`, by substring
//! thinking_off = "none"           # none | object | chat_template_kwargs.<key>
//! ```
//!
//! A door is a `&'static Preset`, as the clients take it. One built from config is interned: the
//! same entry read twice is the same preset, so re-reading the file leaks nothing new.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use crate::effort::Effort;
use crate::presets::{
    ALL, Compat, DEFAULT_THINKING_OFF_KWARG, EffortBudget, EffortField, Origin, Preset, Protocol,
    ReasoningEcho, ReasoningRequired, ThinkingOff, ToolSchema,
};

/// Every key a `[provider.<name>]` entry may set. A key a NEWER build added is by definition not
/// here, and an older daemon reading it ignores it rather than refusing the file; only an
/// explicit check refuses one, so a typo is still caught where a person is looking.
const KEYS: &[&str] = &[
    "protocol",
    "url",
    "key_env",
    "key",
    "model",
    "catalogue",
    "thinking",
    "fixed",
    "aliases",
    "hosting",
    "mid_system",
    "window",
    "usage",
    "effort_field",
    "effort_levels",
    "effort",
    "effort_budget",
    "effort_pinned",
    "max_tokens_field",
    "reasoning_echo",
    "reasoning_required",
    "tool_schema",
    "room_schema",
    "json_object",
    "cache_key",
    "client_gate",
    "thinking_locked",
    "thinking_off",
    "tail_share",
    "max_concurrent",
    "cache_ttl_s",
    "cached_price_per_mille",
    "keep_warm",
    "vision",
    "max_images",
    "priority",
    "delta_turns",
];

/// Sampling keys `fixed` may name: the ones a cloud request carries.
const SAMPLING: &[&str] = &[
    "temperature",
    "top_p",
    "n",
    "presence_penalty",
    "frequency_penalty",
    "seed",
    "max_tokens",
];

/// The protocols by their config spelling.
const PROTOCOLS: &[(&str, Protocol)] = &[
    ("chat-completions", Protocol::ChatCompletions),
    ("anthropic-messages", Protocol::AnthropicMessages),
    ("responses", Protocol::Responses),
    ("genai", Protocol::GenAi),
];

/// Who is reading `providers.toml`. A fleet runs several builds at once and a daemon runs for days,
/// so a file a NEWER build wrote has to stay readable by an older one. What this build has never
/// heard of is therefore not a refusal for a running daemon; the
/// refusal stays where a person checks the file on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    /// The daemon's own read: an unknown key in a known `[provider.<name>]` is said once per
    /// process and ignored, and the rest of the file is used.
    Runtime,
    /// An explicit check - `letibot_provider::registry::check`, and `config propose` through
    /// `keys::validate_text`: an unknown key is refused by name.
    Check,
}

/// What an explicit check says about a key this build does not read, so a typo is named where it
/// is still refused.
fn unread_key() -> String {
    format!("not a key this reads; it takes {}", KEYS.join(", "))
}

/// A running daemon's answer to the same key: said, ignored, and the rest of the entry read.
const IGNORED: &str = "not a key this build reads; ignored, the rest of the entry is read";

/// Which of these sentences this process has not said yet: they are recorded, and only the new
/// ones come back. The file is read again for every model switch and every between-rounds follow,
/// so without this the same line lands in the daemon's log once per switch.
fn first_said(lines: &[String]) -> Vec<String> {
    static SAID: std::sync::OnceLock<Mutex<std::collections::BTreeSet<String>>> =
        std::sync::OnceLock::new();
    let mut said = SAID
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut fresh = Vec::new();
    for line in lines {
        if said.insert(line.clone()) {
            fresh.push(line.clone());
        }
    }
    fresh
}

/// One door, or the sentence refusing its entry, with the extra names it answers to.
#[derive(Debug, Clone)]
struct Entry {
    name: String,
    door: Result<&'static Preset, String>,
    aliases: Vec<String>,
    /// `hosting = "self"`: the operator runs this server, so a cache miss costs prefill time
    /// on their hardware rather than money, and compaction treats it like the daemon's own.
    self_hosted: bool,
    /// `mid_system = "native" | "as_user"`, when the entry said so: whether a system message
    /// after the first may go as a `system` turn. `None` is the protocol's own default.
    mid_system: Option<crate::mid_system::MidSystem>,
    /// `tail_share`, in per-mille: how much of its window a fold's verbatim tail may take on this
    /// door. `None` is this build's answer for the door's kind - a third of the own server's on a
    /// door the operator runs (`letibot_turn::SELF_HOSTED_TAIL_PER_MILLE`), because the fold's new
    /// base is prefilled cold and that prefill is their seconds.
    tail_share: Option<u64>,
    /// `max_concurrent`: how many rounds this box lets run on the door at once. `None` is today's
    /// behaviour — send whenever the round is ready. The busy count is the SERVER's (`/slots`), so
    /// a session on another host holding a seat is counted here too.
    max_concurrent: Option<usize>,
    /// `cache_ttl_s`: how long the operator says this door holds a prompt-cache entry, in seconds,
    /// over what [`crate::cache_rules`] transcribed from the door's own page. `None` leaves the
    /// record's answer (including its silence, which is an answer).
    cache_ttl_s: Option<u64>,
    /// `cached_price_per_mille`: what a cached input token costs as a thousandth of an uncached
    /// one, the operator's word over the page's. `None` leaves the record's.
    cached_price_per_mille: Option<u64>,
    /// `keep_warm = true | false`: whether this box sends the background request that holds the
    /// door's cache open. `None` leaves the door's kind and the arithmetic to decide.
    keep_warm: Option<bool>,
    /// `vision`: whether this door's model takes images. Read by placement, which has no catalogue
    /// row for a self-hosted model.
    vision: Option<bool>,
    /// `priority = "interactive" | "batch"`: the `X-Llama-Priority` every request on this door
    /// claims, over the per-request reading. `None` leaves the reading.
    priority: Option<crate::priority::Priority>,
    /// `delta_turns = true`: the session's own turns send only the messages since the previous
    /// response, on a door we host whose `/props` enables it. Off unless stated.
    delta_turns: bool,
}

/// The doors as read once: built-ins first (each changed by its entry, if any), then env doors,
/// then the file's own.
#[derive(Debug, Clone)]
pub struct Registry {
    entries: Vec<Entry>,
    /// The file these entries were read from, so a sentence about an ambiguous alias can name each
    /// entry's own model without reading a DIFFERENT file.
    path: Option<std::path::PathBuf>,
    /// The keys a known `[provider.<name>]` set that this build does not read, one sentence each:
    /// the file, the door, the key. Ignored rather than refused - `check` is the door that refuses
    /// them.
    warnings: Vec<String>,
    /// Of those, the ones this read said on the daemon's log. Once per process, because the file is
    /// read again for every model switch and the same line each time says nothing new.
    said: Vec<String>,
}

impl Registry {
    /// Read the file (`None` is `~/.config/letibot/providers.toml`) and the process environment,
    /// as a running daemon does: a key this build has never heard of is said once and ignored.
    pub fn read(file: Option<&Path>) -> Registry {
        Registry::read_as(file, &|v| std::env::var(v).ok(), Reading::Runtime)
    }

    /// [`Registry::read`] with the environment as a function, so a test need not set variables.
    pub fn read_with(file: Option<&Path>, env: &dyn Fn(&str) -> Option<String>) -> Registry {
        Registry::read_as(file, env, Reading::Runtime)
    }

    /// The read both doors go through. Under [`Reading::Check`] nothing is said: a check answers
    /// with its faults, and the daemon's log is not the place a card's answer is written.
    fn read_as(
        file: Option<&Path>,
        env: &dyn Fn(&str) -> Option<String>,
        reading: Reading,
    ) -> Registry {
        // An unreadable file is the built-ins: the readers of its other sections report it.
        let (path, sections) = crate::keys::provider_sections(file).unwrap_or_default();
        let mut entries = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        let mut used = vec![false; sections.len()];
        let mut entry_for = |name: &str| -> Option<&BTreeMap<String, String>> {
            let i = sections
                .iter()
                .position(|(n, _)| n == name || Preset::parse(n).is_ok_and(|p| p.name == name))?;
            used[i] = true;
            Some(&sections[i].1)
        };
        for base in ALL {
            let kv = entry_for(base.name);
            let self_hosted = kv.is_some_and(hosting_self);
            let mid_system = kv.and_then(stated_mid_system);
            let door = match kv {
                Some(kv) => build(
                    &path,
                    base.name,
                    Some(Spec::of(base)),
                    kv,
                    Origin::Changed,
                    reading,
                    &mut warnings,
                ),
                None => Ok(*base),
            };
            entries.push(Entry {
                name: base.name.to_string(),
                door,
                aliases: Vec::new(),
                self_hosted,
                mid_system,
                tail_share: kv.and_then(stated_tail_share),
                max_concurrent: kv.and_then(stated_max_concurrent),
                cache_ttl_s: kv.and_then(stated_cache_ttl_s),
                cached_price_per_mille: kv.and_then(stated_cached_price_per_mille),
                keep_warm: kv.and_then(stated_keep_warm),
                vision: kv.and_then(stated_vision),
                priority: kv.and_then(stated_priority),
                delta_turns: kv.is_some_and(stated_delta_turns),
            });
        }
        for (name, spec) in env_doors(env) {
            let kv = entry_for(&name);
            let self_hosted = kv.is_some_and(hosting_self);
            let mid_system = kv.and_then(stated_mid_system);
            let door = match (spec, kv) {
                (Ok(spec), Some(kv)) => build(
                    &path,
                    &name,
                    Some(spec),
                    kv,
                    Origin::Changed,
                    reading,
                    &mut warnings,
                ),
                (Ok(spec), None) => Ok(intern(spec)),
                (Err(why), _) => Err(why),
            };
            entries.push(Entry {
                name,
                door,
                aliases: Vec::new(),
                self_hosted,
                mid_system,
                tail_share: kv.and_then(stated_tail_share),
                max_concurrent: kv.and_then(stated_max_concurrent),
                cache_ttl_s: kv.and_then(stated_cache_ttl_s),
                cached_price_per_mille: kv.and_then(stated_cached_price_per_mille),
                keep_warm: kv.and_then(stated_keep_warm),
                vision: kv.and_then(stated_vision),
                priority: kv.and_then(stated_priority),
                delta_turns: kv.is_some_and(stated_delta_turns),
            });
        }
        for (i, (name, kv)) in sections.iter().enumerate() {
            if used[i] {
                continue;
            }
            entries.push(Entry {
                name: name.clone(),
                door: build(
                    &path,
                    name,
                    None,
                    kv,
                    Origin::Config,
                    reading,
                    &mut warnings,
                ),
                aliases: kv
                    .get("aliases")
                    .map(|a| crate::keys::word_list(a))
                    .unwrap_or_default(),
                self_hosted: hosting_self(kv),
                mid_system: stated_mid_system(kv),
                tail_share: stated_tail_share(kv),
                max_concurrent: stated_max_concurrent(kv),
                cache_ttl_s: stated_cache_ttl_s(kv),
                cached_price_per_mille: stated_cached_price_per_mille(kv),
                keep_warm: stated_keep_warm(kv),
                vision: stated_vision(kv),
                priority: stated_priority(kv),
                delta_turns: stated_delta_turns(kv),
            });
        }
        // A running daemon says each new sentence once and moves on with the file it can read; a
        // check keeps them for its own answer and writes nothing to the log.
        let said = match reading {
            Reading::Runtime => first_said(&warnings),
            Reading::Check => Vec::new(),
        };
        for line in &said {
            eprintln!("  {line}");
        }
        Registry {
            entries,
            path: Some(path),
            warnings,
            said,
        }
    }

    /// The keys a known `[provider.<name>]` set that this build does not read, one sentence each.
    /// They are ignored, not refused: `check` is the door that refuses them.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Of those, the ones this read said on the daemon's log: empty once the process has said
    /// them, which is every read after the first of an unchanged file.
    pub fn said(&self) -> &[String] {
        &self.said
    }

    /// Every entry this word names, by its own name or by one of its aliases.
    ///
    /// More than one is a REAL answer and not a list to pick from: taking the first in file order
    /// would send a shared alias to a server nobody chose. Every reader of a word goes through
    /// this, so no one of them can be the one that guesses.
    fn answering(&self, want: &str) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|e| {
                e.name.eq_ignore_ascii_case(want)
                    || e.aliases.iter().any(|a| a.eq_ignore_ascii_case(want))
            })
            .collect()
    }

    /// The one entry this word names, when exactly one does: a refused entry is not one, since a
    /// door this box cannot build is no answer to a question about where to send a turn.
    fn the_one(&self, want: &str) -> Option<&Entry> {
        let mut usable: Vec<&Entry> = self
            .answering(want)
            .into_iter()
            .filter(|e| e.door.is_ok())
            .collect();
        match usable.len() {
            1 => usable.pop(),
            _ => None,
        }
    }

    /// The door a name or alias calls: an entry first, then a built-in's own aliases. A word TWO
    /// entries answer is refused with both, naming each entry's model - the word did not choose,
    /// and choosing for it is how a spawn reached the wrong server. An unknown name lists every
    /// door there is.
    pub fn find(&self, name: &str) -> Result<&'static Preset, String> {
        let want = name.trim().to_ascii_lowercase();
        let answering = self.answering(&want);
        if answering.len() > 1
            && let Some(why) = self.answered_by_many(&want, &answering)
        {
            return Err(why);
        }
        let hit = self
            .the_one(&want)
            .or_else(|| {
                let builtin = Preset::parse(&want).ok()?;
                self.entries.iter().find(|e| e.name == builtin.name)
            })
            .or_else(|| {
                // Two entries name it and neither could be built: the first refusal is the one a
                // person can act on, and it is the entry's own.
                answering.first().copied()
            });
        match hit {
            Some(e) => e.door.clone(),
            None => Err(format!(
                "`{want}` is not a provider this box knows; there are {}: {}",
                self.doors().len(),
                self.doors()
                    .iter()
                    .map(|p| p.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    /// The refusal for a word more than one entry answers: every candidate, with the model its own
    /// table names, so the sentence says which server each door is.
    fn answered_by_many(&self, want: &str, answering: &[&Entry]) -> Option<String> {
        let usable: Vec<&&Entry> = answering.iter().filter(|e| e.door.is_ok()).collect();
        if usable.len() < 2 {
            return None;
        }
        let rows: Vec<String> = usable
            .iter()
            .map(
                |e| match crate::keys::preset_model(&e.name, self.path.as_deref()) {
                    Some(m) => format!("{}/{m}", e.name),
                    None => e.name.clone(),
                },
            )
            .collect();
        Some(format!(
            "`{want}` is more than one door this box knows: {}. Write the one you mean",
            rows.join(", ")
        ))
    }

    /// Whether the door a name or alias calls is one the operator hosts (`hosting = "self"`).
    /// Unknown and refused names are not.
    pub fn self_hosted(&self, name: &str) -> bool {
        let want = name.trim();
        self.entries
            .iter()
            .find(|e| {
                e.name.eq_ignore_ascii_case(want)
                    || e.aliases.iter().any(|a| a.eq_ignore_ascii_case(want))
            })
            .is_some_and(|e| e.self_hosted && e.door.is_ok())
    }

    /// `mid_system` as this entry stated it, for a door the file was allowed to have an opinion
    /// about: `None` when it said nothing, which leaves the protocol's default (or, on a door the
    /// operator hosts, its own `/props` template) to decide.
    pub fn mid_system(&self, name: &str) -> Option<crate::mid_system::MidSystem> {
        let want = name.trim();
        self.entries
            .iter()
            .find(|e| {
                e.name.eq_ignore_ascii_case(want)
                    || e.aliases.iter().any(|a| a.eq_ignore_ascii_case(want))
            })
            .filter(|e| e.door.is_ok())
            .and_then(|e| e.mid_system)
    }

    /// `tail_share` as this entry stated it, in per-mille: how much of its window a fold's verbatim
    /// tail may take on `name`. `None` when the file said nothing, which leaves this build's answer
    /// for the door's kind in force.
    pub fn tail_share(&self, name: &str) -> Option<u64> {
        let want = name.trim();
        self.entries
            .iter()
            .find(|e| {
                e.name.eq_ignore_ascii_case(want)
                    || e.aliases.iter().any(|a| a.eq_ignore_ascii_case(want))
            })
            .filter(|e| e.door.is_ok())
            .and_then(|e| e.tail_share)
    }

    /// `max_concurrent` as this entry stated it: how many rounds this box lets run on `name` at
    /// once. `None` when the file said nothing, which is today's behaviour - send when the round is
    /// ready. The number is a cap on this box's sending, judged against the seats the SERVER lists,
    /// so it counts a seat a session on another host is holding.
    pub fn max_concurrent(&self, name: &str) -> Option<usize> {
        let want = name.trim();
        self.entries
            .iter()
            .find(|e| {
                e.name.eq_ignore_ascii_case(want)
                    || e.aliases.iter().any(|a| a.eq_ignore_ascii_case(want))
            })
            .filter(|e| e.door.is_ok())
            .and_then(|e| e.max_concurrent)
    }

    /// `cache_ttl_s` as this entry stated it: how long the operator says this door holds a cached
    /// prefix, in seconds. `None` when the file said nothing, which leaves the transcribed record
    /// in force - and a record that says nothing stays silent.
    pub fn cache_ttl_s(&self, name: &str) -> Option<u64> {
        self.stated(name, |e| e.cache_ttl_s)
    }

    /// `cached_price_per_mille` as this entry stated it: a cached input token's price as a
    /// thousandth of an uncached one. `None` when the file said nothing.
    pub fn cached_price_per_mille(&self, name: &str) -> Option<u64> {
        self.stated(name, |e| e.cached_price_per_mille)
    }

    /// `keep_warm` as this entry stated it: whether this box may send the background request that
    /// holds this door's cache open. `None` when the file said nothing, which leaves the door's
    /// kind and [`crate::cache_rules::CacheRule::keep_warm_is_cheaper`] to decide.
    pub fn keep_warm(&self, name: &str) -> Option<bool> {
        self.stated(name, |e| e.keep_warm)
    }

    /// What the entry for `name` states through `f`: the lookup every one of these keys uses - the
    /// entry whose name or alias matches, and only a door that built cleanly.
    fn stated<T>(&self, name: &str, f: impl Fn(&Entry) -> Option<T>) -> Option<T> {
        let want = name.trim();
        self.entries
            .iter()
            .find(|e| {
                e.name.eq_ignore_ascii_case(want)
                    || e.aliases.iter().any(|a| a.eq_ignore_ascii_case(want))
            })
            .filter(|e| e.door.is_ok())
            .and_then(f)
    }

    /// `vision` as this entry stated it. `None` when the file said nothing; the catalogue answers
    /// for a metered model.
    pub fn vision(&self, name: &str) -> Option<bool> {
        self.stated(name, |e| e.vision)
    }

    /// `priority` as this entry stated it. `None` when the file said nothing.
    pub fn priority(&self, name: &str) -> Option<crate::priority::Priority> {
        self.stated(name, |e| e.priority)
    }

    /// Whether this door takes delta turns: `delta_turns = true` on a `hosting = "self"` entry.
    pub fn delta_turns(&self, name: &str) -> bool {
        self.stated(name, |e| Some(e.delta_turns && e.self_hosted))
            .unwrap_or(false)
    }

    /// Every door that can be used, in listing order.
    pub fn doors(&self) -> Vec<&'static Preset> {
        self.entries
            .iter()
            .filter_map(|e| e.door.as_ref().ok().copied())
            .collect()
    }

    /// Every refused entry, each naming the file and the key.
    pub fn faults(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter_map(|e| e.door.clone().err())
            .collect()
    }
}

/// The door `name` calls, with `file`'s entries over the built-ins.
pub fn lookup(name: &str, file: Option<&Path>) -> Result<&'static Preset, String> {
    Registry::read(file).find(name)
}

/// Whether `name` is a door the operator hosts, by `file`'s `hosting = "self"`.
pub fn self_hosted(name: &str, file: Option<&Path>) -> bool {
    Registry::read(file).self_hosted(name)
}

/// What `file`'s `[provider.<name>] mid_system` says about `name`, when it says anything.
pub fn mid_system(name: &str, file: Option<&Path>) -> Option<crate::mid_system::MidSystem> {
    Registry::read(file).mid_system(name)
}

/// What `file`'s `[provider.<name>] tail_share` says about `name`, in per-mille, when it says
/// anything. `None` leaves this build's default for the door's kind in force.
pub fn tail_share(name: &str, file: Option<&Path>) -> Option<u64> {
    Registry::read(file).tail_share(name)
}

/// What `file`'s `[provider.<name>] max_concurrent` says about `name`: how many rounds this box
/// lets run on that door at once. `None` leaves today's behaviour in force.
pub fn max_concurrent(name: &str, file: Option<&Path>) -> Option<usize> {
    Registry::read(file).max_concurrent(name)
}

/// What `file`'s `[provider.<name>] cache_ttl_s` says about `name`: how long the operator says the
/// door holds a cached prefix. `None` leaves the transcribed record's answer in force.
pub fn cache_ttl_s(name: &str, file: Option<&Path>) -> Option<u64> {
    Registry::read(file).cache_ttl_s(name)
}

/// What `file`'s `[provider.<name>] cached_price_per_mille` says: a cached input token's price as a
/// thousandth of an uncached one.
pub fn cached_price_per_mille(name: &str, file: Option<&Path>) -> Option<u64> {
    Registry::read(file).cached_price_per_mille(name)
}

/// What `file`'s `[provider.<name>] keep_warm` says: whether this box may send the background
/// request that holds the door's cache open. `None` leaves the arithmetic to decide.
pub fn keep_warm(name: &str, file: Option<&Path>) -> Option<bool> {
    Registry::read(file).keep_warm(name)
}

/// What `file`'s `[provider.<name>] priority` says: the queue every request on the door claims.
pub fn priority(name: &str, file: Option<&Path>) -> Option<crate::priority::Priority> {
    Registry::read(file).priority(name)
}

/// What `file`'s `[provider.<name>] delta_turns` says, on a door we host.
pub fn delta_turns(name: &str, file: Option<&Path>) -> bool {
    Registry::read(file).delta_turns(name)
}

/// Which parameter shape the `room` tool carries in the heads of `name`: the `[model."<name>"]`
/// block's `room_schema` when it said one (that block is the per-model half, and a fleet entry is a
/// door by that name), then the `[provider.<name>]` entry's, then `today`. A name the file does not
/// answer is `today`, which is the shape every build has shipped. The shape is the tool's to build;
/// this only reads which one the file asked for, and it never looks at a model name to decide.
pub fn room_schema(name: &str, file: Option<&Path>) -> crate::presets::RoomSchema {
    if let Some(shape) = crate::keys::model_profile("", name, file).room_schema {
        return shape;
    }
    Registry::read(file)
        .find(name)
        .map(|p| p.compat.room_schema)
        .unwrap_or_default()
}

/// Every usable door, with `file`'s entries over the built-ins.
pub fn all(file: Option<&Path>) -> Vec<&'static Preset> {
    Registry::read(file).doors()
}

/// Why `file` cannot be read as doors, or `None` when it can: the parser's sentence for a file that
/// will not parse, every refused entry for one that does. A reader keeping its last good answer asks
/// this first - [`Registry::read`] folds a file that will not parse into the built-ins, unsaid.
/// A key this build has never heard of is not one of its answers: the daemon reads the file and
/// ignores the key; [`check`] is the door that refuses it.
pub fn refused(file: Option<&Path>) -> Option<String> {
    refused_and_ignored(file).0
}

/// Both halves of a running daemon's read, in the ONE read that answers them: why the file cannot be
/// read at all, and the keys it sets that this build does not read and this process has not said yet
/// (`refused` is the first half alone, for a reader with nowhere to put the second). The second half
/// is what a session reports on its own warning row, and it is fresh-only so the row is one per key
/// rather than one per edit of the file.
pub fn refused_and_ignored(file: Option<&Path>) -> (Option<String>, Vec<String>) {
    if let Err(why) = crate::keys::provider_sections(file) {
        return (Some(why), Vec::new());
    }
    let read = Registry::read(file);
    let faults = read.faults();
    (
        (!faults.is_empty()).then(|| faults.join("\n")),
        read.said().to_vec(),
    )
}

/// `file` judged as an explicit check: every fault [`refused`] gives, plus a key this build does not
/// read named by the entry that sets it. This is what a person gets when they check a config on
/// purpose, and it is where a typo is still caught now that a running daemon only says it.
pub fn check(file: Option<&Path>) -> Option<String> {
    check_with(file, &|v| std::env::var(v).ok())
}

/// [`check`] with the environment as a function, so a test need not set variables.
pub fn check_with(file: Option<&Path>, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if let Err(why) = crate::keys::provider_sections(file) {
        return Some(why);
    }
    let faults = Registry::read_as(file, env, Reading::Check).faults();
    (!faults.is_empty()).then(|| faults.join("\n"))
}

/// Every key of a `[provider.<name>]` section in an already-parsed file that this build does not
/// read, in the refusal's own words and naming the entry. `keys::validate_text` asks this: a whole
/// file's bytes are judged there, and that is the door `config propose` holds a proposed
/// `providers.toml` to.
pub(crate) fn unread_in(sections: &BTreeMap<String, BTreeMap<String, String>>) -> Vec<String> {
    let mut out = Vec::new();
    for (sec, kv) in sections {
        let Some(name) = sec.strip_prefix("provider.").map(|n| n.trim_matches('"')) else {
            continue;
        };
        for k in kv.keys().filter(|k| !KEYS.contains(&k.as_str())) {
            out.push(format!("[provider.{name}] {k}: {}", unread_key()));
        }
    }
    out
}

/// A preset's facts in owned form: what an entry changes, and what interning compares.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Spec {
    name: String,
    url: String,
    key_env: String,
    protocol: Protocol,
    alt_envs: Vec<String>,
    fallback_model: String,
    thinking_field: Option<String>,
    catalogue_id: String,
    vendor_pick: bool,
    fixed_sampling: Vec<String>,
    /// The effort field and levels, owned: a config door's are leaked when interned.
    effort: Option<(Option<String>, Vec<Effort>)>,
    origin: Origin,
    window: Option<u64>,
    usage_url: Option<String>,
    compat: Compat,
    max_tokens_field: String,
    thinking_locked: Vec<String>,
    /// [`ThinkingOff`] in the file's own words: `none`, `object`, or `chat_template_kwargs.<key>`.
    thinking_off: String,
    /// The most pictures one request to this door carries, as its entry stated them with
    /// `max_images`. `None` is the file saying nothing, which is not the same as no cap: a door the
    /// operator hosts has a number of its own, applied where the request is built
    /// ([`crate::budget::picture_budget`]). Owned, so an edited cap is a DIFFERENT interned door.
    images: Option<usize>,
}

impl Spec {
    fn of(p: &Preset) -> Spec {
        Spec {
            name: p.name.into(),
            url: p.url.into(),
            key_env: p.key_env.into(),
            protocol: p.protocol,
            alt_envs: p.alt_envs.iter().map(|s| s.to_string()).collect(),
            fallback_model: p.fallback_model.into(),
            thinking_field: p.thinking_field.map(str::to_string),
            catalogue_id: p.catalogue_id.into(),
            vendor_pick: p.vendor_pick,
            fixed_sampling: p.fixed_sampling.iter().map(|s| s.to_string()).collect(),
            effort: p
                .effort
                .map(|e| (e.field.map(str::to_string), e.levels.to_vec())),
            origin: p.origin,
            window: p.window,
            usage_url: p.usage_url.map(str::to_string),
            compat: p.compat,
            max_tokens_field: p.compat.max_tokens_field.into(),
            thinking_locked: p
                .compat
                .thinking_locked
                .iter()
                .map(|s| s.to_string())
                .collect(),
            thinking_off: thinking_off_word(p.compat.thinking_off),
            images: p.budget.images,
        }
    }
}

/// [`ThinkingOff`] in the spelling a `[provider.NAME]` entry says it with, so what a preset carries
/// and what a file says are one string and a re-read is the same door.
fn thinking_off_word(t: ThinkingOff) -> String {
    match t {
        ThinkingOff::Object => "object".to_string(),
        ThinkingOff::TemplateKwarg(key) => format!("chat_template_kwargs.{key}"),
        ThinkingOff::Nothing => "none".to_string(),
    }
}

/// The same word, checked: a value this build does not know refuses the entry rather than quietly
/// leaving the door thinking.
fn checked_thinking_off(v: &str) -> Result<String, String> {
    let v = v.trim();
    match v {
        "none" | "object" => Ok(v.to_string()),
        _ => match v.strip_prefix("chat_template_kwargs.") {
            Some(key) if !key.is_empty() => Ok(v.to_string()),
            _ => Err(format!(
                "`{v}` is not none, object or chat_template_kwargs.<key>"
            )),
        },
    }
}

fn hosting_self(kv: &BTreeMap<String, String>) -> bool {
    kv.get("hosting").is_some_and(|v| v.trim() == "self")
}

/// `tail_share` on this entry, in per-mille, when it said so in a number [`build`] accepted. A
/// value it refused never reaches here: a refused entry carries no answer at all.
fn stated_tail_share(kv: &BTreeMap<String, String>) -> Option<u64> {
    kv.get("tail_share")
        .and_then(|v| v.trim().parse::<u64>().ok())
}

/// `max_concurrent` on this entry, when it said so in a number [`build`] accepted: a seat count of
/// zero is refused there, so what reaches here is at least one.
fn stated_max_concurrent(kv: &BTreeMap<String, String>) -> Option<usize> {
    kv.get("max_concurrent")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
}

fn stated_delta_turns(kv: &BTreeMap<String, String>) -> bool {
    kv.get("delta_turns").map(|v| v.trim()) == Some("true")
}

fn stated_priority(kv: &BTreeMap<String, String>) -> Option<crate::priority::Priority> {
    kv.get("priority")
        .and_then(|v| crate::priority::Priority::parse(v))
}

fn stated_vision(kv: &BTreeMap<String, String>) -> Option<bool> {
    match kv.get("vision").map(|v| v.trim()) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

/// `mid_system` on this entry, when it said so in a word this build knows. A value it does not
/// know has already refused the entry ([`build`]), so this is what a usable door carries: `None`
/// means the file left the answer to the protocol.
fn stated_mid_system(kv: &BTreeMap<String, String>) -> Option<crate::mid_system::MidSystem> {
    kv.get("mid_system")
        .and_then(|v| crate::mid_system::MidSystem::parse(v))
}

/// `cache_ttl_s` on this entry, in seconds, when [`build`] accepted the number.
fn stated_cache_ttl_s(kv: &BTreeMap<String, String>) -> Option<u64> {
    kv.get("cache_ttl_s")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
}

/// `cached_price_per_mille` on this entry, when [`build`] accepted the number.
fn stated_cached_price_per_mille(kv: &BTreeMap<String, String>) -> Option<u64> {
    kv.get("cached_price_per_mille")
        .and_then(|v| v.trim().parse::<u64>().ok())
}

/// `keep_warm` on this entry, when it said `true` or `false`.
fn stated_keep_warm(kv: &BTreeMap<String, String>) -> Option<bool> {
    match kv.get("keep_warm").map(|v| v.trim()) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

/// One `[provider.<name>]` entry over `base` (a built-in or env door), or a door of its own.
///
/// A key this build does not read is refused by name under `Reading::Check` and pushed to
/// `warnings` under `Reading::Runtime`: the file a newer build writes must stay readable by
/// an older daemon. A key this build DOES read with a value it cannot read is refused either way -
/// half-honouring an instruction the door cannot carry is worse than saying so.
fn build(
    file: &Path,
    name: &str,
    base: Option<Spec>,
    kv: &BTreeMap<String, String>,
    origin: Origin,
    reading: Reading,
    warnings: &mut Vec<String>,
) -> Result<&'static Preset, String> {
    let at = |key: &str, why: String| format!("{}: [provider.{name}] {key}: {why}", file.display());
    let unread: Vec<&String> = kv.keys().filter(|k| !KEYS.contains(&k.as_str())).collect();
    match (reading, unread.first()) {
        (Reading::Check, Some(k)) => return Err(at(k, unread_key())),
        (Reading::Runtime, _) => {
            warnings.extend(unread.iter().map(|k| at(k, IGNORED.to_string())));
        }
        _ => {}
    }
    let own = base.is_none();
    let mut s = base.unwrap_or_else(|| Spec {
        name: name.to_string(),
        url: String::new(),
        key_env: format!(
            "{}_API_KEY",
            name.to_ascii_uppercase().replace(['-', '.'], "_")
        ),
        protocol: Protocol::ChatCompletions,
        alt_envs: Vec::new(),
        fallback_model: String::new(),
        thinking_field: None,
        catalogue_id: String::new(),
        vendor_pick: false,
        fixed_sampling: Vec::new(),
        effort: None,
        origin,
        window: None,
        usage_url: None,
        compat: Compat::PLAIN,
        max_tokens_field: Compat::PLAIN.max_tokens_field.into(),
        thinking_locked: Vec::new(),
        thinking_off: thinking_off_word(Compat::PLAIN.thinking_off),
        images: None,
    });
    // An env door stays marked by its variable, whatever the file adds.
    if !matches!(s.origin, Origin::Env(_)) {
        s.origin = origin;
    }
    match kv.get("protocol") {
        Some(v) => match PROTOCOLS.iter().find(|(w, _)| w == v) {
            Some((_, p)) => s.protocol = *p,
            None => {
                return Err(at(
                    "protocol",
                    format!(
                        "`{v}` is not one of {}",
                        PROTOCOLS
                            .iter()
                            .map(|(w, _)| *w)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ));
            }
        },
        None if own => return Err(at("protocol", "missing; a new door names its wire".into())),
        None => {}
    }
    match kv.get("url") {
        Some(u) if u.starts_with("http://") || u.starts_with("https://") => s.url = u.clone(),
        Some(u) => return Err(at("url", format!("`{u}` is not an http(s) URL"))),
        None if own => return Err(at("url", "missing".into())),
        None => {}
    }
    match kv.get("model") {
        Some(m) if !m.trim().is_empty() => s.fallback_model = m.trim().to_string(),
        Some(_) => return Err(at("model", "empty".into())),
        None if own => return Err(at("model", "missing; the default model to send".into())),
        None => {}
    }
    if let Some(e) = kv.get("key_env") {
        s.key_env = e.trim().to_string();
        s.alt_envs.clear();
    }
    if let Some(c) = kv.get("catalogue") {
        s.catalogue_id = c.trim().to_string();
    }
    if let Some(t) = kv.get("thinking") {
        s.thinking_field = Some(t.trim().to_string()).filter(|t| !t.is_empty());
    }
    if let Some(f) = kv.get("fixed") {
        let keys = crate::keys::word_list(f);
        if let Some(bad) = keys.iter().find(|k| !SAMPLING.contains(&k.as_str())) {
            return Err(at(
                "fixed",
                format!(
                    "`{bad}` is not a sampling key; they are {}",
                    SAMPLING.join(", ")
                ),
            ));
        }
        s.fixed_sampling = keys;
    }
    if let Some(w) = kv.get("window") {
        match w.trim().parse::<u64>() {
            Ok(n) if n > 0 => s.window = Some(n),
            _ => return Err(at("window", format!("`{w}` is not a positive token count"))),
        }
    }
    match kv.get("hosting").map(|h| h.trim()) {
        None | Some("self") | Some("remote") => {}
        Some(h) => return Err(at("hosting", format!("`{h}` is not `self` or `remote`"))),
    }
    // `max_concurrent` is a seat count, and zero is refused by name: it reads as "no seats", which
    // would park every round on the door for ever, when "say nothing" is the key's absence.
    if let Some(n) = kv.get("max_concurrent") {
        match n.trim().parse::<usize>() {
            Ok(n) if n > 0 => {}
            _ => {
                return Err(at(
                    "max_concurrent",
                    format!("`{n}` is not a positive number of seats"),
                ));
            }
        }
    }
    if let Some(v) = kv.get("vision")
        && !matches!(v.trim(), "true" | "false")
    {
        return Err(at("vision", format!("`{v}` is not `true` or `false`")));
    }
    // `max_images` is the door's own word about the pictures one request to it carries. Zero is
    // refused by name: a cap of none is a transcript of nothing but stubs, and the key that takes a
    // door's sight away is `vision = "false"`.
    if let Some(v) = kv.get("max_images") {
        match v.trim().parse::<usize>() {
            Ok(n) if n > 0 => s.images = Some(n),
            _ => {
                return Err(at(
                    "max_images",
                    format!("`{v}` is not a positive picture count"),
                ));
            }
        }
    }
    if let Some(v) = kv.get("delta_turns").map(|v| v.trim())
        && v != "true"
        && v != "false"
    {
        return Err(at("delta_turns", format!("`{v}` is not `true` or `false`")));
    }
    if let Some(v) = kv.get("priority")
        && crate::priority::Priority::parse(v).is_none()
    {
        return Err(at(
            "priority",
            format!("`{v}` is not `interactive` or `batch`"),
        ));
    }
    // `tail_share` is per-mille of the window, and a share the watch cannot honour is refused by
    // name: above 250 is a tail that spends a quarter of the window on one fold, and zero is a
    // number that reads as a choice while doing what "no tail" already does.
    if let Some(s) = kv.get("tail_share") {
        match s.trim().parse::<u64>() {
            Ok(n) if (1..=250).contains(&n) => {}
            _ => {
                return Err(at(
                    "tail_share",
                    format!("`{s}` is not a share of the window in per-mille (1 to 250)"),
                ));
            }
        }
    }
    // These override a transcribed page, so a value out of range is refused by name rather
    // than quietly moving a keep-warm. A week is longer than any span a door publishes; past that
    // the key is a mistake, and a mistake here spends real requests on a schedule nobody meant.
    if let Some(n) = kv.get("cache_ttl_s") {
        match n.trim().parse::<u64>() {
            Ok(n) if (1..=604_800).contains(&n) => {}
            _ => {
                return Err(at(
                    "cache_ttl_s",
                    format!("`{n}` is not a span of seconds between 1 and a week"),
                ));
            }
        }
    }
    // A cached token at the uncached price is not a cache; a thousandth above 1000 is a mistake.
    if let Some(n) = kv.get("cached_price_per_mille") {
        match n.trim().parse::<u64>() {
            Ok(n) if n <= 1000 => {}
            _ => {
                return Err(at(
                    "cached_price_per_mille",
                    format!("`{n}` is not a thousandth of the uncached price (0 to 1000)"),
                ));
            }
        }
    }
    match kv.get("keep_warm").map(|w| w.trim()) {
        None | Some("true") | Some("false") => {}
        Some(w) => return Err(at("keep_warm", format!("`{w}` is not `true` or `false`"))),
    }
    // `mid_system` says whether a system message after the first may go as a `system` turn. Both
    // halves are refused by name: a word this build does not know, and `native` on a wire that has
    // nowhere to put the role - a file that says `native` over a messages door is an instruction
    // this build would have to ignore, which is worse than refusing it here.
    match kv.get("mid_system").map(|m| m.trim()) {
        None => {}
        Some(w) => match crate::mid_system::MidSystem::parse(w) {
            None => {
                return Err(at(
                    "mid_system",
                    format!("`{w}` is not `native` or `as_user`"),
                ));
            }
            Some(crate::mid_system::MidSystem::Native)
                if !crate::mid_system::MidSystem::protocol_takes_it(s.protocol) =>
            {
                return Err(at(
                    "mid_system",
                    format!(
                        "`native` is not something a `{}` door can send: it has no system role \
                         after the first message, so this door is `as_user`",
                        PROTOCOLS
                            .iter()
                            .find(|(_, p)| *p == s.protocol)
                            .map(|(w, _)| *w)
                            .unwrap_or("?")
                    ),
                ));
            }
            Some(_) => {}
        },
    }
    match kv.get("usage").map(|u| u.trim()) {
        Some("") => s.usage_url = None,
        Some(u) if u.starts_with('/') || u.starts_with("http://") || u.starts_with("https://") => {
            s.usage_url = Some(u.to_string())
        }
        Some(u) => {
            return Err(at(
                "usage",
                format!("`{u}` is not a path or an http(s) URL"),
            ));
        }
        None => {}
    }
    quirks(&mut s, kv, &at)?;
    Ok(intern(s))
}

/// The effort and compat keys of one entry, over what `s` already holds.
fn quirks(
    s: &mut Spec,
    kv: &BTreeMap<String, String>,
    at: &dyn Fn(&str, String) -> String,
) -> Result<(), String> {
    let flag = |key: &str| -> Result<Option<bool>, String> {
        match kv.get(key).map(|v| v.trim()) {
            None => Ok(None),
            Some("true") => Ok(Some(true)),
            Some("false") => Ok(Some(false)),
            Some(v) => Err(at(key, format!("`{v}` is not true or false"))),
        }
    };
    let field = kv
        .get("effort_field")
        .map(|f| f.trim().to_string())
        .map(|f| (!f.is_empty()).then_some(f));
    let levels = match kv.get("effort_levels") {
        Some(l) => Some(
            crate::keys::word_list(l)
                .iter()
                .map(|w| Effort::parse(w).map_err(|why| at("effort_levels", why)))
                .collect::<Result<Vec<_>, _>>()?,
        ),
        None => None,
    };
    if field.is_some() || levels.is_some() {
        let (old_field, old_levels) = s.effort.take().unwrap_or((None, Effort::ALL.to_vec()));
        let mut levels = levels.unwrap_or(old_levels);
        levels.sort();
        levels.dedup();
        s.effort = Some((field.unwrap_or(old_field), levels));
    }
    // On a door whose template prints the level in its own system block, the level is spent
    // as a per-request token budget instead of a word the template reads, so `/effort` never
    // re-prefills. Naming a budget or a pinned level means a budget door whether or not `effort`
    // said so; `effort = "level"` saying otherwise is a contradiction, refused not half-honoured.
    let mut budget = s.compat.effort_budget;
    let mut level_word = false;
    match kv.get("effort").map(|v| v.trim().trim_matches('"')) {
        None => {}
        Some("level") => {
            budget = None;
            level_word = true;
        }
        Some("budget") => budget = Some(EffortBudget::DEFAULT),
        Some(v) => return Err(at("effort", format!("`{v}` is not `level` or `budget`"))),
    }
    if let Some(words) = kv.get("effort_budget") {
        let mut b = budget.unwrap_or(EffortBudget::DEFAULT);
        for w in crate::keys::word_list(words) {
            let (level, tokens) = w
                .split_once('=')
                .ok_or_else(|| at("effort_budget", format!("`{w}` is not `level=tokens`")))?;
            let level = Effort::parse(level).map_err(|why| at("effort_budget", why))?;
            let n = match tokens.trim().trim_matches('"') {
                "none" => None,
                v => Some(v.parse::<u32>().map_err(|_| {
                    at(
                        "effort_budget",
                        format!("`{v}` is not a token count or `none`"),
                    )
                })?),
            };
            b.tokens[level as usize] = n;
        }
        budget = Some(b);
    }
    if let Some(p) = kv
        .get("effort_pinned")
        .map(|v| v.trim().trim_matches('"'))
        .filter(|v| !v.is_empty())
    {
        let level = Effort::parse(p).map_err(|why| at("effort_pinned", why))?;
        if level == Effort::Off {
            return Err(at(
                "effort_pinned",
                "`off` pins the door to not thinking; on a budget door the budget is that switch"
                    .into(),
            ));
        }
        budget.get_or_insert(EffortBudget::DEFAULT).pinned = Some(level);
    }
    if level_word && budget.is_some() {
        return Err(at(
            "effort",
            "`level` and a budget cannot both be said: drop `effort = \"level\"` or the budget keys"
                .into(),
        ));
    }
    s.compat.effort_budget = budget;
    // Every level is a number on such a door, so it takes the whole scale - and `Preset::effort` is
    // what clamps a level to a door's scale, so leaving it `None` would answer `/effort` with "this
    // door has no effort switch" and no budget would ever go out.
    if budget.is_some() && s.effort.is_none() {
        s.effort = Some((None, Effort::ALL.to_vec()));
    }
    if let Some(f) = kv.get("max_tokens_field") {
        match f.trim() {
            "" => return Err(at("max_tokens_field", "empty".into())),
            f => s.max_tokens_field = f.to_string(),
        }
    }
    if let Some(e) = kv.get("reasoning_echo") {
        s.compat.reasoning_echo = match e.trim() {
            "tools" => ReasoningEcho::Tools,
            "always" => ReasoningEcho::Always,
            "never" => ReasoningEcho::Never,
            v => {
                return Err(at(
                    "reasoning_echo",
                    format!("`{v}` is not tools, always or never"),
                ));
            }
        };
    }
    if let Some(t) = kv.get("tool_schema") {
        s.compat.tool_schema = match t.trim() {
            "plain" => ToolSchema::Plain,
            "typed-enum" => ToolSchema::TypedEnum,
            v => {
                return Err(at(
                    "tool_schema",
                    format!("`{v}` is not plain or typed-enum"),
                ));
            }
        };
    }
    // The `room` tool's parameter shape in this door's prompt head. `today` is what every build has
    // shipped and what a door that says nothing gets; `oneof` is the trial the 12-29 A/B supports
    // on the darwin heads. The shape itself is the tool's to build, and no code names a model.
    if let Some(r) = kv.get("room_schema") {
        s.compat.room_schema = match r.trim().trim_matches('"') {
            "today" => crate::presets::RoomSchema::Today,
            "oneof" => crate::presets::RoomSchema::OneOf,
            v => {
                return Err(at("room_schema", format!("`{v}` is not today or oneof")));
            }
        };
    }
    // `true`/`false` are what every entry written before the scope was a word says: a tool-call
    // message carries the field, or none does. `thinking` is a door whose contract is the whole
    // history while it thinks, and `tool-calls` spells out the boolean's meaning.
    if let Some(w) = kv.get("reasoning_required") {
        s.compat.reasoning_required = match w.trim().trim_matches('"') {
            "true" | "tool-calls" => ReasoningRequired::ToolCalls,
            "false" | "none" => ReasoningRequired::No,
            "thinking" => ReasoningRequired::Thinking,
            v => {
                return Err(at(
                    "reasoning_required",
                    format!("`{v}` is not true, false, tool-calls or thinking"),
                ));
            }
        };
    }
    if let Some(b) = flag("json_object")? {
        s.compat.json_object = b;
    }
    if let Some(b) = flag("cache_key")? {
        s.compat.cache_key = Some(b);
    }
    if let Some(b) = flag("client_gate")? {
        s.compat.client_gate = b;
    }
    if let Some(l) = kv.get("thinking_locked") {
        s.thinking_locked = crate::keys::word_list(l);
    }
    match kv.get("thinking_off") {
        Some(t) => {
            s.thinking_off = checked_thinking_off(t).map_err(|why| at("thinking_off", why))?
        }
        // An entry that names the field thinking is switched ON by is an entry saying that the same
        // field takes `disabled` - that is what it got before this key existed, and one that says
        // only `thinking` keeps working.
        None if kv.contains_key("thinking") && s.thinking_off == "none" => {
            s.thinking_off = "object".to_string();
        }
        // A door the operator hosts, with no vendor field, is a server rendering the model's own
        // template: the switch it reads is the template's kwarg, and `enable_thinking` is the one a
        // Qwen-family template acts on. A door that says `thinking_off = "none"`, or is metered,
        // keeps saying nothing - and so does a budget door, whose word for not thinking is a budget
        // of 0: installing the kwarg there is what made the switch cost a re-prefill.
        None if hosting_self(kv)
            && s.thinking_field.is_none()
            && s.compat.effort_budget.is_none()
            && s.thinking_off == "none" =>
        {
            s.thinking_off = format!("chat_template_kwargs.{DEFAULT_THINKING_OFF_KWARG}");
        }
        None => {}
    }
    Ok(())
}

/// The base-URL doors, Claude Code style. Without a base URL these variables keep meaning the
/// built-ins' keys, and no door is defined.
fn env_doors(env: &dyn Fn(&str) -> Option<String>) -> Vec<(String, Result<Spec, String>)> {
    let set = |v: &str| {
        env(v)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let mut out = Vec::new();
    if let Some(base) = set("ANTHROPIC_BASE_URL") {
        out.push((
            "env-anthropic".to_string(),
            Ok(Spec {
                name: "env-anthropic".into(),
                url: endpoint(&base, "/v1/messages", "/messages"),
                key_env: "ANTHROPIC_API_KEY".into(),
                protocol: Protocol::AnthropicMessages,
                alt_envs: vec!["ANTHROPIC_AUTH_TOKEN".into()],
                fallback_model: set("ANTHROPIC_MODEL")
                    .unwrap_or_else(|| crate::presets::ANTHROPIC.fallback_model.into()),
                thinking_field: None,
                catalogue_id: String::new(),
                vendor_pick: false,
                fixed_sampling: Vec::new(),
                effort: None,
                origin: Origin::Env("ANTHROPIC_BASE_URL"),
                window: None,
                usage_url: None,
                compat: Compat::PLAIN,
                max_tokens_field: Compat::PLAIN.max_tokens_field.into(),
                thinking_locked: Vec::new(),
                thinking_off: thinking_off_word(Compat::PLAIN.thinking_off),
                // A base-URL door says nothing about its pictures; `hosting` is a file's key, so
                // there is no self-hosted default to apply here.
                images: None,
            }),
        ));
    }
    if let Some(base) = set("OPENAI_BASE_URL") {
        let protocol = match set("LETIBOT_OPENAI_PROTOCOL").as_deref() {
            None | Some("chat-completions") => Ok(Protocol::ChatCompletions),
            Some("responses") => Ok(Protocol::Responses),
            Some(other) => Err(format!(
                "$LETIBOT_OPENAI_PROTOCOL: `{other}` is not chat-completions or responses"
            )),
        };
        let spec = protocol.map(|protocol| Spec {
            name: "env-openai".into(),
            url: match protocol {
                Protocol::Responses => endpoint(&base, "/responses", "/responses"),
                _ => endpoint(&base, "/chat/completions", "/chat/completions"),
            },
            key_env: "OPENAI_API_KEY".into(),
            protocol,
            alt_envs: Vec::new(),
            fallback_model: set("OPENAI_MODEL")
                .unwrap_or_else(|| crate::presets::OPENAI.fallback_model.into()),
            thinking_field: None,
            catalogue_id: String::new(),
            vendor_pick: false,
            fixed_sampling: Vec::new(),
            effort: None,
            origin: Origin::Env("OPENAI_BASE_URL"),
            window: None,
            usage_url: None,
            compat: Compat::PLAIN,
            max_tokens_field: Compat::PLAIN.max_tokens_field.into(),
            thinking_locked: Vec::new(),
            thinking_off: thinking_off_word(Compat::PLAIN.thinking_off),
            // A base-URL door says nothing about its pictures; `hosting` is a file's key, so
            // there is no self-hosted default to apply here.
            images: None,
        });
        out.push(("env-openai".to_string(), spec));
    }
    out
}

/// A base URL as the endpoint the client posts to: the clients post the URL they are given.
fn endpoint(base: &str, append: &str, already: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with(already) {
        base.to_string()
    } else {
        format!("{base}{append}")
    }
}

/// The one `&'static Preset` for these facts: a built-in's own when nothing changed it, else
/// the one made the first time these facts were seen.
fn intern(spec: Spec) -> &'static Preset {
    if let Some(b) = ALL.iter().find(|p| Spec::of(p) == spec) {
        return b;
    }
    static MADE: Mutex<Vec<(Spec, &'static Preset)>> = Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, p)) = made.iter().find(|(s, _)| *s == spec) {
        return p;
    }
    let leak = |s: &str| -> &'static str { Box::leak(s.to_string().into_boxed_str()) };
    let list = |v: &[String]| -> &'static [&'static str] {
        Box::leak(
            v.iter()
                .map(|s| leak(s))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        )
    };
    let p: &'static Preset = Box::leak(Box::new(Preset {
        name: leak(&spec.name),
        url: leak(&spec.url),
        key_env: leak(&spec.key_env),
        protocol: spec.protocol,
        alt_envs: list(&spec.alt_envs),
        fallback_model: leak(&spec.fallback_model),
        thinking_field: spec.thinking_field.as_deref().map(leak),
        catalogue_id: leak(&spec.catalogue_id),
        vendor_pick: spec.vendor_pick,
        fixed_sampling: list(&spec.fixed_sampling),
        effort: spec.effort.as_ref().map(|(field, levels)| EffortField {
            field: field.as_deref().map(leak),
            levels: Box::leak(levels.clone().into_boxed_slice()),
        }),
        origin: spec.origin,
        window: spec.window,
        usage_url: spec.usage_url.as_deref().map(leak),
        // The picture cap this entry stated with `max_images`. Bytes stay leticode.toml's
        // `[provider] max_image_bytes`, and a self-hosted door's default count is applied where the
        // request is built: both are the operator's reading, not this door table's.
        budget: crate::budget::Budget {
            images: spec.images,
            bytes: None,
        },
        compat: Compat {
            max_tokens_field: leak(&spec.max_tokens_field),
            thinking_locked: list(&spec.thinking_locked),
            thinking_off: match spec.thinking_off.as_str() {
                "object" => ThinkingOff::Object,
                "none" => ThinkingOff::Nothing,
                word => ThinkingOff::TemplateKwarg(leak(
                    word.strip_prefix("chat_template_kwargs.").unwrap_or(word),
                )),
            },
            ..spec.compat
        },
    }));
    made.push((spec, p));
    p
}

/// The models a door's endpoint lists, from its own `GET …/models`: `None` while the first
/// fetch is in flight. Fetched once per daemon in the background, so a listing never waits.
pub fn listed_models(
    preset: &'static Preset,
    creds: &crate::keys::Credentials,
) -> Option<Vec<String>> {
    enum State {
        Pending,
        Done(Vec<String>),
    }
    static CACHE: Mutex<BTreeMap<String, State>> = Mutex::new(BTreeMap::new());
    let url = creds.url.clone().unwrap_or_else(|| preset.url.to_string());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    match cache.get(&url) {
        Some(State::Done(m)) => return Some(m.clone()),
        Some(State::Pending) => return None,
        None => {}
    }
    cache.insert(url.clone(), State::Pending);
    let creds = creds.clone();
    std::thread::spawn(move || {
        // A door that cannot list is an empty list, asked once: the card then shows its default.
        let models = fetch_models(preset, &creds).unwrap_or_default();
        CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(url, State::Done(models));
    });
    None
}

/// One blocking `GET …/models` on the door's own listing, sorted.
pub fn fetch_models(
    preset: &Preset,
    creds: &crate::keys::Credentials,
) -> Result<Vec<String>, String> {
    let url = creds.url.clone().unwrap_or_else(|| preset.url.to_string());
    let base = match preset.protocol {
        Protocol::ChatCompletions => url.trim_end_matches("/chat/completions"),
        Protocol::Responses => url.trim_end_matches("/responses"),
        Protocol::AnthropicMessages => url.trim_end_matches("/messages"),
        Protocol::GenAi => url.trim_end_matches('/'),
    };
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(10)))
            .build(),
    );
    let mut req = agent.get(format!("{base}/models"));
    if preset.protocol == Protocol::AnthropicMessages {
        req = req.header("anthropic-version", "2023-06-01");
    }
    // A door the operator runs may have no key: an empty one is still a header the door reads.
    if creds.has_key() {
        req = match preset.protocol {
            Protocol::AnthropicMessages => req.header("x-api-key", &creds.key),
            Protocol::GenAi => req.header("x-goog-api-key", &creds.key),
            _ => req.header("Authorization", &format!("Bearer {}", creds.key)),
        };
    }
    let body: serde_json::Value = req
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())?;
    let mut out: Vec<String> = match preset.protocol {
        Protocol::GenAi => body["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["name"].as_str())
            .map(|n| n.trim_start_matches("models/").to_string())
            .collect(),
        _ => body["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str())
            .map(str::to_string)
            .collect(),
    };
    out.sort();
    out.dedup();
    Ok(out)
}

#[cfg(test)]
mod tests;
