//! Where a key comes from: `--api-key`, the provider's environment variable,
//! `~/.config/letibot/providers.toml`, then opencode's store (`type: api` only).
//! No fallback to another provider's key. A missing key is a refusal naming all three places -
//! except on a door the operator runs (`hosting = "self"`), which takes no key at all.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::presets::{Preset, Prices};

#[derive(Debug, Clone)]
pub struct Credentials {
    /// Empty on a door the operator runs that takes no key: then no authorization header is sent.
    pub key: String,
    /// `$DEEPSEEK_API_KEY`, `--api-key`, or the file.
    pub from: String,
    /// The operator's price table, by model id.
    pub prices: BTreeMap<String, Prices>,
    /// A base URL override from the file (a proxy, a compatible server).
    pub url: Option<String>,
}

impl Credentials {
    /// Whether a request to this door carries a key at all. A door the operator runs may have
    /// none, and then no authorization header goes: an empty one is still a header a proxy reads.
    pub fn has_key(&self) -> bool {
        !self.key.trim().is_empty()
    }
}

#[derive(Debug)]
pub enum KeyError {
    Missing {
        provider: String,
        env: String,
        file: PathBuf,
    },
    Unreadable {
        file: PathBuf,
        why: String,
    },
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeyError::Missing {
                provider,
                env,
                file,
            } => write!(
                f,
                "no key for `{provider}`: set ${env}, pass --api-key, or put `key = \"…\"` \
                 under `[{provider}]` in {}",
                file.display()
            ),
            KeyError::Unreadable { file, why } => write!(f, "{}: {why}", file.display()),
        }
    }
}

impl std::error::Error for KeyError {}

/// The guard model's address: a property of the box, so it lives beside the provider keys.
///
/// ```toml
/// [gatekeeper]
/// endpoint = "192.168.1.76:8090"
/// model = "qwen3-4b"      # optional, for the disclosure
/// budget_ms = 400         # optional
/// ```
///
/// Absent is not an error; `/supervise` then refuses by naming this section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gatekeeper {
    pub endpoint: Option<String>,
    pub model: Option<String>,
    pub budget_ms: Option<u64>,
    /// What the operator trusts their guard to answer about, as intent names. Empty means
    /// the built-in floor, and a declaration is not a calibration.
    pub intents: Vec<String>,
    /// How far an effect may land and still be the guard's to answer about:
    /// `in_run`, `host_project` (the default), `host_other`, `external`.
    pub max_scope: Option<String>,
    /// Tools the guard may answer about whatever rung they land on, by name. Raising
    /// `max_scope` to reach one off-box tool reaches all of them, this names doors instead.
    pub tools: Vec<String>,
    /// Which guard answers a card when the endpoint and the shadow both could:
    /// `endpoint`, `shadow`, or `both` (the endpoint first, the shadow when it does not
    /// answer). Raw because the meaning is the daemon's to parse; absent is the default
    /// that follows what is configured.
    pub via: Option<String>,
}

/// The spellings `[gatekeeper] via` takes.
pub const GUARD_VIA: [&str; 3] = ["endpoint", "shadow", "both"];

/// `[memory]`: the cap a tool call runs under when the model names none, and the most it may
/// ask for without the operator. Raw strings, because what `64M` or `0.5` means is the tool
/// crate's to parse, and a malformed one is refused by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemorySection {
    pub default: Option<String>,
    pub ceiling: Option<String>,
    /// `memory.high` for the daemon's own process - a size, a fraction of the box, or `max`.
    pub daemon_high: Option<String>,
    /// The cap each merge-gate step runs under, in a cgroup of its own beside the daemon's:
    /// a size, a fraction of what is free when the gate starts, or `uncapped`.
    pub gate: Option<String>,
    /// `memory.high` on each owner's cgroup - a size, a fraction of the box, or `max` for no
    /// throttle. Pressure the kernel reclaims under, never a cap: the cap belongs to a job.
    pub owner_high: Option<String>,
    /// `MemoryHigh` on `letibot.slice`, so letibot as a whole is throttled before it starves
    /// another project's work: a size, a fraction of the box, or `max` for no slice bound.
    pub slice_high: Option<String>,
}

/// Read `[memory]`. Missing file, missing section, unparseable file: all the built-in policy.
pub fn memory(file: Option<&Path>) -> MemorySection {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    let Ok(parsed) = parse_file(&file) else {
        return MemorySection::default();
    };
    let Some(sec) = parsed.sections.get("memory") else {
        return MemorySection::default();
    };
    MemorySection {
        default: sec.get("default").cloned(),
        ceiling: sec.get("ceiling").cloned(),
        daemon_high: sec.get("daemon_high").cloned(),
        gate: sec.get("gate").cloned(),
        owner_high: sec.get("owner_high").cloned(),
        slice_high: sec.get("slice_high").cloned(),
    }
}

/// `[metrics]`: the event table's switch, its retention, the kinds that keep a snippet, and
/// the two caps on the file. Raw strings like `[memory]`'s, and a missing key is the
/// default rather than a reason not to start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MetricsSection {
    pub enabled: Option<String>,
    pub keep_days: Option<String>,
    pub snippets: Option<String>,
    /// The most identical events one key may write per second (`0` = no cap).
    pub rate_per_sec: Option<String>,
    /// The file's ceiling in MiB (`0` = no ceiling).
    pub max_mb: Option<String>,
}

/// Read `[metrics]`. Missing file, missing section, unparseable file: all the defaults - a
/// metrics setting is never a reason a daemon does not start.
pub fn metrics(file: Option<&Path>) -> MetricsSection {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    let Ok(parsed) = parse_file(&file) else {
        return MetricsSection::default();
    };
    let Some(sec) = parsed.sections.get("metrics") else {
        return MetricsSection::default();
    };
    MetricsSection {
        enabled: sec.get("enabled").cloned(),
        keep_days: sec.get("keep_days").cloned(),
        snippets: sec.get("snippets").cloned(),
        rate_per_sec: sec.get("rate_per_sec").cloned(),
        max_mb: sec.get("max_mb").cloned(),
    }
}

/// Read `[gatekeeper]`. A missing file, a missing section and an unparseable file
/// are all `Gatekeeper::default()` - this is consulted at daemon start and must
/// never be a reason a daemon does not start.
pub fn gatekeeper(file: Option<&Path>) -> Gatekeeper {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    let Ok(parsed) = parse_file(&file) else {
        return Gatekeeper::default();
    };
    let Some(sec) = parsed.sections.get("gatekeeper") else {
        return Gatekeeper::default();
    };
    Gatekeeper {
        endpoint: sec.get("endpoint").or_else(|| sec.get("oracle")).cloned(),
        model: sec.get("model").cloned(),
        budget_ms: sec.get("budget_ms").and_then(|v| v.parse().ok()),
        // Whitespace- or comma-separated, because both spellings are what people
        // type and neither is worth a refusal.
        intents: sec
            .get("intents")
            .map(|v| {
                v.split([' ', ',', '\t'])
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        max_scope: sec.get("max_scope").or_else(|| sec.get("scope")).cloned(),
        via: sec.get("via").cloned(),
        // Same spelling rules as `intents`: whitespace or commas, both accepted.
        tools: sec
            .get("tools")
            .map(|v| {
                v.split([' ', ',', '\t'])
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// The model a door's own `[<preset>]` table names, when it names one: the operator's word for
/// what a bare `--model <preset>` sends, over the catalogue's rule and over the door's fallback.
pub fn preset_model(preset: &str, file: Option<&Path>) -> Option<String> {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    let parsed = parse_file(&file).ok()?;
    parsed
        .sections
        .get(preset)?
        .get("model")
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
}

/// `letibot_paths::config_dir()`'s providers.toml. With no home at all the path is under `/`,
/// never relative: a cwd-relative file is one the workspace chooses.
pub fn config_file() -> PathBuf {
    letibot_paths::config_dir()
        .unwrap_or_else(|| PathBuf::from("/.config/letibot"))
        .join("providers.toml")
}

/// Resolve the key and prices for a preset.
pub fn resolve(
    preset: &Preset,
    flag_key: Option<&str>,
    file: Option<&Path>,
) -> Result<Credentials, KeyError> {
    resolve_with(
        preset,
        flag_key,
        |var| std::env::var(var).ok(),
        opencode_key,
        file,
    )
}

/// [`resolve`] with the environment and opencode's store handed in rather than read: the one
/// reader both the provider and a tool-side fallback use, and a test can pin with no ambient
/// `DEEPSEEK_API_KEY` and no auth.json.
pub fn resolve_with(
    preset: &Preset,
    flag_key: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
    opencode: impl Fn(&str) -> Option<String>,
    file: Option<&Path>,
) -> Result<Credentials, KeyError> {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    let parsed = if file.is_file() {
        Some(parse_file(&file).map_err(|why| KeyError::Unreadable {
            file: file.clone(),
            why,
        })?)
    } else {
        None
    };
    let section = parsed.as_ref().and_then(|p| p.sections.get(preset.name));
    // A door defined under `[provider.<name>]` may carry its key there.
    let defined = parsed
        .as_ref()
        .and_then(|p| provider_section(&p.sections, preset.name));
    let prices = parsed
        .as_ref()
        .map(|p| p.prices.clone())
        .unwrap_or_default();
    let url = section.and_then(|s| s.get("url").cloned());
    if let Some(k) = flag_key.map(str::trim).filter(|k| !k.is_empty()) {
        return Ok(Credentials {
            key: k.into(),
            from: "--api-key".into(),
            prices,
            url,
        });
    }
    for name in std::iter::once(preset.key_env).chain(preset.alt_envs.iter().copied()) {
        if let Some(k) = env(name) {
            let k = k.trim().to_string();
            if !k.is_empty() {
                return Ok(Credentials {
                    key: k,
                    from: format!("${name}"),
                    prices,
                    url,
                });
            }
        }
    }
    if let Some(k) = section.and_then(|s| s.get("key")).filter(|k| !k.is_empty()) {
        return Ok(Credentials {
            key: k.clone(),
            from: format!("[{}] in {}", preset.name, file.display()),
            prices,
            url,
        });
    }
    if let Some(k) = defined.and_then(|s| s.get("key")).filter(|k| !k.is_empty()) {
        return Ok(Credentials {
            key: k.clone(),
            from: format!("[provider.{}] in {}", preset.name, file.display()),
            prices,
            url,
        });
    }
    // A sibling door - same key variable, same host - holds the same account's key: one plan
    // served over two protocols must not ask twice. A different host is another region's key.
    if let Some((name, k)) = crate::presets::ALL
        .iter()
        .filter(|p| p.name != preset.name && p.key_env == preset.key_env)
        .filter(|p| host_of(p.url) == host_of(preset.url))
        .find_map(|p| {
            let k = parsed.as_ref()?.sections.get(p.name)?.get("key")?;
            (!k.is_empty()).then(|| (p.name, k.clone()))
        })
    {
        return Ok(Credentials {
            key: k,
            from: format!("[{name}] in {}", file.display()),
            prices,
            url,
        });
    }
    if let Some(k) = opencode(preset.name) {
        return Ok(Credentials {
            key: k,
            from: format!("opencode's store, {}", opencode_auth_file().display()),
            prices,
            url,
        });
    }
    // A door the operator runs (`hosting = "self"`) is a server of their own, on a LAN where a
    // llama/strata build often has no account to prove: no key found above is the answer, not a
    // refusal. A metered door falls through to the refusal below, unchanged.
    if defined.is_some_and(|s| s.get("hosting").is_some_and(|h| h.trim() == "self")) {
        return Ok(Credentials {
            key: String::new(),
            from: format!("hosting = \"self\" in {}", file.display()),
            prices,
            url,
        });
    }
    Err(KeyError::Missing {
        provider: preset.name.into(),
        env: preset.key_env.into(),
        file,
    })
}

/// The `[provider.<name>]` section, with or without quotes around the name.
pub(crate) fn provider_section<'a>(
    sections: &'a BTreeMap<String, BTreeMap<String, String>>,
    name: &str,
) -> Option<&'a BTreeMap<String, String>> {
    sections.iter().find_map(|(sec, kv)| {
        let rest = sec.strip_prefix("provider.")?;
        (rest.trim_matches('"') == name).then_some(kv)
    })
}

/// One file section's `key = value` lines.
pub(crate) type Section = BTreeMap<String, String>;

/// Every `[provider.<name>]` section of the file, sorted by name, and the file read.
/// A missing file is none; an unreadable one is the parser's sentence.
pub(crate) fn provider_sections(
    file: Option<&Path>,
) -> Result<(PathBuf, Vec<(String, Section)>), String> {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    if !file.is_file() {
        return Ok((file, Vec::new()));
    }
    let parsed = parse_file(&file).map_err(|why| format!("{}: {why}", file.display()))?;
    let out = parsed
        .sections
        .into_iter()
        .filter_map(|(sec, kv)| {
            let name = sec.strip_prefix("provider.")?.trim_matches('"').to_string();
            Some((name, kv))
        })
        .collect();
    Ok((file, out))
}

/// The operator's `[prices."<model>"]` table, empty when the file has none or cannot be read.
pub fn prices(file: Option<&Path>) -> BTreeMap<String, Prices> {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    parse_file(&file).map(|p| p.prices).unwrap_or_default()
}

/// A `["a", "b"]` or a bare `a` value as the hand parser hands it over.
pub(crate) fn word_list(raw: &str) -> Vec<String> {
    let t = raw.trim();
    let inner = t
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(t);
    inner
        .split(',')
        .map(|m| m.trim().trim_matches(['"', '\'']).trim())
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .collect()
}

/// The host part of a door's URL, for telling one region's endpoint from another's.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split('/').next().unwrap_or(rest)
}

fn opencode_auth_file() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
        .unwrap_or_default()
        .join("opencode")
        .join("auth.json")
}

/// opencode's `auth.json`: `{"deepseek": {"type": "api", "key": "…"}, "xai":
/// {"type": "oauth", …}}`. Only an `api` entry is a key. opencode's provider
/// ids are ours for deepseek; `xai` is our `grok`; GLM is `zhipuai`/`zai`.
fn opencode_key(provider: &str) -> Option<String> {
    let raw = std::fs::read(opencode_auth_file()).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let ids: &[&str] = match provider {
        "deepseek" => &["deepseek"],
        "grok" => &["xai", "grok"],
        "glm" => &["zhipuai", "zai", "glm", "bigmodel"],
        // The coding plans are provider ids of their own in `auth.json`, where this file's
        // keys are read from: a lookup that only knew the family name would miss the key.
        "glm-coding" => &["zai-coding-plan", "zai", "zhipuai-coding-plan", "zhipuai"],
        "glm-coding-cn" => &["zhipuai-coding-plan", "zhipuai", "zai-coding-plan", "zai"],
        // The plan's two regions are ids of their own in `auth.json`, where a login lands under
        // the models.dev provider id rather than under the name this build calls the door.
        "kimi-code" => &["kimi-code-plan-cn"],
        "kimi-code-global" => &["kimi-code-plan-global", "kimi-code-plan-cn"],
        "kimi-coding" => &["kimi-code-plan-global", "kimi-code-plan-cn"],
        _ => &[],
    };
    for id in ids {
        if let Some(e) = v.get(*id)
            && e.get("type").and_then(|t| t.as_str()) == Some("api")
            && let Some(k) = e.get("key").and_then(|k| k.as_str())
            && !k.trim().is_empty()
        {
            return Some(k.trim().to_string());
        }
    }
    None
}

/// The operator's standing choice, from `[default]` in the file: which
/// provider and model answer when a daemon is started without `--provider`.
/// `None` is the local server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultChoice {
    pub provider: String,
    pub model: Option<String>,
}

impl DefaultChoice {
    /// The choice as the ONE string every model door takes: `provider`, or `provider/model`.
    pub fn spec(&self) -> String {
        match &self.model {
            Some(m) => format!("{}/{}", self.provider, m),
            None => self.provider.clone(),
        }
    }
}

/// The file is there and the parser could not read it: a fault rather than an absence, said
/// with the file and the parser's own message, because a daemon that comes up local while
/// the file says otherwise is a fault the operator cannot find from outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    pub file: PathBuf,
    pub why: String,
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.file.display(), self.why)
    }
}

impl std::error::Error for Unreadable {}

/// The operator's standing choice, from `[default]`: which provider and model answer when a
/// daemon starts without `--provider`. `Ok(None)` is no file, no section, no provider, or the local
/// server; `Err` is the fault - the file exists and could not be read.
///
/// `model` may name a fleet entry: `[default] model = "local.qwe"` under `provider = "local"` (or
/// under none) is how a box says *start on the model I declared*, where the entry's own block
/// carries the address. Any other word there is the local server's alias, which the daemon has.
pub fn default_choice(file: Option<&Path>) -> Result<Option<DefaultChoice>, Unreadable> {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    let parsed = if file.is_file() {
        Some(parse_file(&file).map_err(|why| Unreadable {
            file: file.clone(),
            why,
        })?)
    } else {
        None
    };
    let Some(d) = parsed.as_ref().and_then(|p| p.sections.get("default")) else {
        return Ok(None);
    };
    let provider = d.get("provider").map_or("", |p| p.trim());
    let model = d.get("model").map_or("", |m| m.trim());
    if provider.is_empty() || provider == "local" {
        // A `[model."…"]` block the operator declared, under the local provider: the entry IS the
        // answer, and its block carries the address. Any other word here is the local server's own
        // alias, which the daemon already has from its launch.
        return Ok(local_models(Some(&file))
            .into_iter()
            .find(|m| m.name == model)
            .map(|m| DefaultChoice {
                provider: m.name,
                model: None,
            }));
    }
    Ok(Some(DefaultChoice {
        provider: provider.to_string(),
        model: Some(model.to_string()).filter(|m| !m.is_empty()),
    }))
}

/// What answers when this session's model is out: `[fallback]`, in the order written. Absent or
/// empty, the turn fails, since a daemon moving a conversation on its own is a surprise.
///
/// ```toml
/// [fallback]
/// models = ["deepseek/deepseek-flash", "dense78"]
/// ```
///
/// `Ok(vec![])` is no file, no section, an empty list. `Err` is the same fault
/// [`default_choice`] names.
pub fn fallback_models(file: Option<&Path>) -> Result<Vec<String>, Unreadable> {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    let parsed = if file.is_file() {
        Some(parse_file(&file).map_err(|why| Unreadable {
            file: file.clone(),
            why,
        })?)
    } else {
        None
    };
    let Some(raw) = parsed
        .as_ref()
        .and_then(|p| p.sections.get("fallback"))
        .and_then(|s| s.get("models"))
    else {
        return Ok(Vec::new());
    };
    parse_model_list(raw).map_err(|why| Unreadable {
        file: file.clone(),
        why,
    })
}

/// `models = ["a/b", "c"]` as the parser hands it over: one string, brackets and all, because the
/// parser is three lines of grammar. A value that is not a list is a sentence rather than silence.
fn parse_model_list(raw: &str) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Err(format!(
            "`[fallback] models` is a LIST of names — models = [\"deepseek/deepseek-flash\", \"dense78\"] \
             — and `{raw}` is not one. Nothing was changed and no fallback is in force."
        ));
    };
    Ok(inner
        .split(',')
        .map(|m| m.trim().trim_matches(['"', '\'']).trim())
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .collect())
}

/// `[nudge]`: which models get the prose half of the turn-end intent check, keyed like a
/// `leticode.toml` `[fallback]` table so the same precedence picks the entry.
///
/// ```toml
/// [nudge]
/// "kimi-code-global/*" = "announced"
/// "kimi-code-global/k3-mini" = "off"
/// ```
///
/// `true` is `announced`, `false` is `off`. `Ok` empty is no file or no section.
pub fn nudge(file: Option<&Path>) -> Result<BTreeMap<String, bool>, Unreadable> {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    if !file.is_file() {
        return Ok(BTreeMap::new());
    }
    let parsed = parse_file(&file).map_err(|why| Unreadable {
        file: file.clone(),
        why,
    })?;
    let Some(sec) = parsed.sections.get("nudge") else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    for (raw, value) in sec {
        let key = raw.trim_matches(['"', '\'']).to_string();
        let fault = |why: String| Unreadable {
            file: file.clone(),
            why: format!("[nudge] {raw} {why}. No per-model nudge is in force."),
        };
        let name = key.strip_suffix("/*").unwrap_or(&key);
        if key != "*"
            && (name.is_empty() || name.contains('*') || name.contains(char::is_whitespace))
        {
            return Err(fault(
                "is not a key: write a model as `/models` spells it (`kimi-code-global/k3.1-pro`), \
                 a provider's every model (`kimi-code-global/*`), or `*`"
                    .into(),
            ));
        }
        let on = match value.as_str() {
            "announced" => true,
            "off" => false,
            other => {
                return Err(fault(format!(
                    "= \"{other}\" is not a nudge: `announced` checks what the turn said it \
                     would do, `off` does not"
                )));
            }
        };
        out.insert(key, on);
    }
    Ok(out)
}

/// The shadow's jobs, by the name `[shadow]` spells them. A closed set: a job this build does not
/// run is a fault in the file, not a line nothing reads.
pub const SHADOW_JOBS: [&str; 3] = ["turn_end", "during", "permission"];

/// `[shadow]` as the file wrote it: which jobs are on, and per job the model each watched model's
/// shadow runs on, keyed like `[nudge]`. `[shadow] JOB = "M"` is the `"*"` line of `[shadow.JOB]`.
///
/// ```toml
/// [shadow]
/// enabled = ["turn_end"]
/// turn_end = "deepseek/deepseek-flash"
///
/// [shadow.turn_end]
/// "kimi-code-global/*" = "local"
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShadowLines {
    /// The jobs that run. Nothing else turns one on, so a file with no `enabled` runs none.
    pub enabled: Vec<String>,
    /// Job, then watched-model key (`provider/model`, `provider/*`, `*`), then the model it runs on.
    pub models: BTreeMap<String, BTreeMap<String, String>>,
    /// `persistent` (the default) or `stateless`: one running conversation per job, or one fresh
    /// call per trigger.
    pub mode: Option<String>,
    /// Every Nth persistent question is also asked of a fresh stateless call; 0 is never.
    pub fresh_every: Option<u32>,
    /// Whether the permission job answers relayed read-only view asks. `None` is the default,
    /// which is on while the permission job is.
    pub answer_reads: Option<bool>,
    /// The stages the permission job may answer for the operator, by name. `answer_reads = true`
    /// is this list holding `reads` alone, and writing both is one setting twice.
    pub answers: Option<Vec<String>>,
    /// Whether the turn_end job also reads the turn for what it did beyond the ask. `None` is
    /// the default, which is on: an operator who turned the turn_end job on is watching turns.
    pub turn_monitor: Option<bool>,
    /// How much of the turn's digest that check is shown, in bytes. `None` is the built-in cap.
    pub turn_monitor_max_chars: Option<usize>,
    /// The most bytes of watched conversation a persistent job's mirror holds. `None` is the
    /// built-in 24 KiB.
    pub mirror_bytes: Option<usize>,
}

/// The stages `[shadow] answers` takes, in the order they are promoted. A closed set: a stage
/// this build does not run is a fault in the file, not a line nothing reads. `publish` is the one
/// that reaches off the box; `Stage::Publish` in `harnessd`'s shadow config is the same list.
pub const SHADOW_STAGES: [&str; 4] = ["reads", "workspace_writes", "exec", "publish"];

/// A TOML list of words, as the file writes it: `["a", "b"]`. `None` is not a list at all.
fn words(v: &str) -> Option<Vec<&str>> {
    let inner = v.trim().strip_prefix('[')?.strip_suffix(']')?;
    Some(
        inner
            .split(',')
            .map(|w| w.trim().trim_matches(['"', '\'']).trim())
            .filter(|w| !w.is_empty())
            .collect(),
    )
}

/// The spellings `[shadow] mode` takes.
pub const SHADOW_MODES: [&str; 2] = ["persistent", "stateless"];

/// Read `[shadow]` and `[shadow.JOB]`. `Ok` default is no file or no section, which is every job off.
pub fn shadow(file: Option<&Path>) -> Result<ShadowLines, Unreadable> {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    if !file.is_file() {
        return Ok(ShadowLines::default());
    }
    let parsed = parse_file(&file).map_err(|why| Unreadable {
        file: file.clone(),
        why,
    })?;
    let fault = |why: String| Unreadable {
        file: file.clone(),
        why: format!("{why}. No shadow job runs."),
    };
    let known = |job: &str| SHADOW_JOBS.contains(&job);
    let mut out = ShadowLines::default();
    if let Some(sec) = parsed.sections.get("shadow") {
        for (k, v) in sec {
            if k == "enabled" {
                let inner = words(v).ok_or_else(|| {
                    fault(format!(
                        "[shadow] enabled = {v} is not a list; write `enabled = [\"turn_end\"]`"
                    ))
                })?;
                for job in inner {
                    if !known(job) {
                        return Err(fault(format!(
                            "[shadow] enabled names `{job}`, and the jobs are {}",
                            SHADOW_JOBS.join(", ")
                        )));
                    }
                    if !out.enabled.iter().any(|j| j == job) {
                        out.enabled.push(job.to_string());
                    }
                }
            } else if k == "answers" {
                let list = words(v).ok_or_else(|| {
                    fault(format!(
                        "[shadow] answers = {v} is not a list; write `answers = [\"reads\"]`"
                    ))
                })?;
                for stage in &list {
                    if !SHADOW_STAGES.contains(stage) {
                        return Err(fault(format!(
                            "[shadow] answers names `{stage}`, and the stages are {}",
                            SHADOW_STAGES.join(", ")
                        )));
                    }
                }
                out.answers = Some(list.iter().map(|s| s.to_string()).collect());
            } else if k == "mode" {
                let mode = v.trim().trim_matches(['"', '\'']);
                if !SHADOW_MODES.contains(&mode) {
                    return Err(fault(format!(
                        "[shadow] mode = {v} is not one of {}",
                        SHADOW_MODES.join(", ")
                    )));
                }
                out.mode = Some(mode.to_string());
            } else if k == "fresh_every" {
                let n = v.trim().parse::<u32>().map_err(|_| {
                    fault(format!(
                        "[shadow] fresh_every = {v} is not a count; write `fresh_every = 10`"
                    ))
                })?;
                out.fresh_every = Some(n);
            } else if k == "answer_reads" {
                out.answer_reads = Some(match v.trim() {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(fault(format!(
                            "[shadow] answer_reads = {v} is not true or false"
                        )));
                    }
                });
            } else if k == "turn_monitor" {
                out.turn_monitor = Some(match v.trim() {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(fault(format!(
                            "[shadow] turn_monitor = {v} is not true or false"
                        )));
                    }
                });
            } else if k == "turn_monitor_max_chars" {
                let n = v.trim().parse::<usize>().map_err(|_| {
                    fault(format!(
                        "[shadow] turn_monitor_max_chars = {v} is not a count; write \
                         `turn_monitor_max_chars = 6000`"
                    ))
                })?;
                if n < 200 {
                    return Err(fault(format!(
                        "[shadow] turn_monitor_max_chars = {n} leaves the check nothing to read; \
                         the least is 200"
                    )));
                }
                out.turn_monitor_max_chars = Some(n);
            } else if k == "mirror_bytes" {
                let n = v.trim().parse::<usize>().map_err(|_| {
                    fault(format!(
                        "[shadow] mirror_bytes = {v} is not a count; write `mirror_bytes = 24576`"
                    ))
                })?;
                if n < 2_000 {
                    return Err(fault(format!(
                        "[shadow] mirror_bytes = {n} leaves the mirror less than one row; \
                         the least is 2000"
                    )));
                }
                out.mirror_bytes = Some(n);
            } else if known(k) {
                let model = v.trim();
                if model.is_empty() {
                    return Err(fault(format!("[shadow] {k} names no model")));
                }
                out.models
                    .entry(k.clone())
                    .or_default()
                    .insert("*".into(), model.to_string());
            } else {
                return Err(fault(format!(
                    "[shadow] `{k}` is not a key: the keys are `enabled`, `mode`, `fresh_every`, \
                     `answer_reads`, `answers`, `turn_monitor`, `turn_monitor_max_chars`, \
                     `mirror_bytes` and the jobs, {}",
                    SHADOW_JOBS.join(", ")
                )));
            }
        }
    }
    for (name, sec) in &parsed.sections {
        let Some(job) = name.strip_prefix("shadow.") else {
            continue;
        };
        let job = job.trim_matches('"');
        if !known(job) {
            return Err(fault(format!(
                "[shadow.{job}] is not a job: the jobs are {}",
                SHADOW_JOBS.join(", ")
            )));
        }
        for (raw, value) in sec {
            let key = raw.trim_matches(['"', '\'']).to_string();
            let stem = key.strip_suffix("/*").unwrap_or(&key);
            if key != "*"
                && (stem.is_empty() || stem.contains('*') || stem.contains(char::is_whitespace))
            {
                return Err(fault(format!(
                    "[shadow.{job}] {raw} is not a key: write a watched model as `/models` spells \
                     it, a provider's every model (`provider/*`), or `*`"
                )));
            }
            let model = value.trim();
            if model.is_empty() {
                return Err(fault(format!("[shadow.{job}] {raw} names no model")));
            }
            let lines = out.models.entry(job.to_string()).or_default();
            if let Some(was) = lines.get(&key)
                && was != model
            {
                return Err(fault(format!(
                    "[shadow] {job} = \"{was}\" and [shadow.{job}] \"*\" = \"{model}\" are one line \
                     written twice"
                )));
            }
            lines.insert(key, model.to_string());
        }
    }
    Ok(out)
}

/// Record the standing choice. `provider = "local"` records the local server.
pub fn set_default(
    file: Option<&Path>,
    provider: &str,
    model: Option<&str>,
) -> Result<PathBuf, String> {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    let mut kv = std::collections::BTreeMap::new();
    kv.insert("provider".to_string(), provider.to_string());
    if let Some(m) = model {
        kv.insert("model".to_string(), m.to_string());
    }
    write_section(&file, "default", kv)?;
    Ok(file)
}

/// Record a provider's key under `[name]`, keeping everything else in the
/// file. The file is created mode 0600.
pub fn store_key(file: Option<&Path>, provider: &str, key: &str) -> Result<PathBuf, String> {
    let file = file.map(Path::to_path_buf).unwrap_or_else(config_file);
    let mut kv = std::collections::BTreeMap::new();
    kv.insert("key".to_string(), key.trim().to_string());
    write_section(&file, provider, kv)?;
    Ok(file)
}

/// Replace (or add) one `[section]`'s given keys, re-emitting the rest of the
/// file as it was read. Comments inside a rewritten section are lost; the
/// other sections keep theirs, because the file is rewritten line by line.
fn write_section(
    file: &Path,
    section: &str,
    kv: std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    let existing = if file.is_file() {
        std::fs::read_to_string(file).map_err(|e| e.to_string())?
    } else {
        String::new()
    };
    let mut out = String::new();
    let mut in_target = false;
    let mut seen_target = false;
    let mut kept: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    let header = format!("[{section}]");
    for raw in existing.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            if in_target {
                emit_section(&mut out, section, &kept, &kv);
            }
            in_target = line == header;
            if in_target {
                seen_target = true;
                continue;
            }
        }
        if in_target {
            if let Some((k, v)) = line.split('#').next().unwrap_or("").split_once('=') {
                let k = k.trim().to_string();
                if !kv.contains_key(&k) {
                    kept.insert(k, v.trim().to_string());
                }
            }
            continue;
        }
        out.push_str(raw);
        out.push('\n');
    }
    if in_target || !seen_target {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        emit_section(&mut out, section, &kept, &kv);
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    // The reference block is regenerated on every write; what is outside it is kept.
    let out = letibot_config_ref::splice(&out, &letibot_config_ref::files::PROVIDERS)?;
    // The file holds the keys: the temp is created 0600, never chmodded into it afterwards.
    let tmp = file.with_extension("toml.tmp");
    letibot_paths::write_private(&tmp, out.as_bytes()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, file).map_err(|e| e.to_string())
}

fn emit_section(
    out: &mut String,
    section: &str,
    kept: &std::collections::BTreeMap<String, String>,
    kv: &std::collections::BTreeMap<String, String>,
) {
    out.push_str(&format!("[{section}]\n"));
    for (k, v) in kept {
        out.push_str(&format!("{k} = {v}\n"));
    }
    for (k, v) in kv {
        out.push_str(&format!("{k} = \"{v}\"\n"));
    }
    out.push('\n');
}

/// The file's shape: sections, `key = "string"` and `key = number` lines, and comments.
/// Parsed by hand, because a TOML crate for eight lines of grammar is the wrong trade.
///
/// ```toml
/// [deepseek]
/// key = "sk-…"
/// url = "https://api.deepseek.com/chat/completions"   # optional
///
/// [prices."deepseek-chat"]
/// input = 0.27     # USD per million tokens, uncached
/// cached = 0.07
/// output = 1.10
/// ```
#[derive(Debug, Default)]
struct ProvidersFile {
    sections: BTreeMap<String, BTreeMap<String, String>>,
    prices: BTreeMap<String, Prices>,
}

fn parse_file(path: &Path) -> Result<ProvidersFile, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    parse_text(&text)
}

/// Judge bytes rather than a path: what `config propose` holds a proposed `providers.toml` to, so
/// a file the daemon would refuse is refused there, in this parser's own words. The file's shape
/// stays private — a caller learns whether it parses and nothing else.
///
/// This is also the one place a `[provider.<name>]` key this build does not read is still refused:
/// a running daemon says it and ignores it, so a typo has to be caught where a person is
/// checking the file on purpose.
pub fn validate_text(text: &str) -> Result<(), String> {
    let parsed = parse_text(text)?;
    let unread = crate::registry::unread_in(&parsed.sections);
    if unread.is_empty() {
        return Ok(());
    }
    Err(unread.join("\n"))
}

fn parse_text(text: &str) -> Result<ProvidersFile, String> {
    let mut out = ProvidersFile::default();
    let mut current: Option<String> = None;
    for (n, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = Some(inner.trim().trim_matches('"').to_string());
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(format!(
                "line {}: expected `key = value` or `[section]`",
                n + 1
            ));
        };
        let (k, v) = (k.trim().to_string(), v.trim().trim_matches('"').to_string());
        let Some(sec) = &current else {
            return Err(format!("line {}: `{k}` before any [section]", n + 1));
        };
        out.sections.entry(sec.clone()).or_default().insert(k, v);
    }
    for (sec, kv) in &out.sections {
        if let Some(model) = sec.strip_prefix("prices.") {
            let num = |k: &str| -> Result<f64, String> {
                kv.get(k)
                    .ok_or_else(|| format!("[{sec}] lacks `{k}`"))?
                    .parse::<f64>()
                    .map_err(|_| format!("[{sec}] `{k}` is not a number"))
            };
            out.prices.insert(
                model.trim_matches('"').to_string(),
                Prices {
                    input: num("input")?,
                    cached: num("cached")?,
                    output: num("output")?,
                },
            );
        }
    }
    Ok(out)
}

/// What `[model.<family>]` and `[model."<alias>"]` carry: a two-level profile. `effort` is
/// rendered into the prefix, so it belongs to the DIALECT; sampling is a property of the weights,
/// so it belongs to the ALIAS. One file, two keys, and the file says which is which.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelProfile {
    /// The reasoning effort on the one scale (off, low, medium, high, max), canonical. `None`
    /// leaves the built-in alone.
    pub effort: Option<String>,
    /// The sampling to send, already merged. Empty means the file said nothing, which is not
    /// the same as the file saying `temperature = 0.0`: one defers to the built-in and the
    /// other is an instruction.
    pub sampling: serde_json::Map<String, serde_json::Value>,
    /// Keys in a `[model.*]` block that are neither sampling nor `effort`, carried rather
    /// than dropped so a typo is loud: a silently ignored `temperatuer = 0.7` is a number the
    /// operator wrote, the file accepted and nothing read.
    pub unknown: Vec<String>,
    /// The address, for a model this fleet hosts itself: no key, no metering, an OpenAI-compatible
    /// server on the LAN. A block without one is a sampling profile for a model reached otherwise.
    pub url: Option<String>,
    /// The alias the server answers to, when the block is named for the box rather than for the
    /// weights: one alias can be served twice on a fleet and be the gatekeeper's model too.
    pub model: Option<String>,
    /// The context window, when the server will not say: a switch reads `n_ctx` off the target's
    /// `/props`, and a proxy answers nothing, which would leave the plan against no wall. Stated,
    /// never inferred from the name, because one model can be served twice at two sizes.
    pub window: Option<u64>,
    /// The dialect, when the operator asserts it by hand. A switch derives it from the target's
    /// chat template, which cannot drift from what the server renders; this is the escape for a
    /// server too old to report one, and an unknown value is refused at the switch.
    pub dialect: Option<String>,
}

/// Every key a `[model.*]` block may set beside `effort`, and how to read it. llama.cpp's names
/// sit beside the OpenAI ones because a local server takes them and this is where its sampling is
/// configured; a metered provider is filtered on the way out, so the profile records what was asked.
const SAMPLING_KEYS: &[(&str, Num)] = &[
    ("temperature", Num::Float),
    ("top_p", Num::Float),
    ("top_k", Num::Int),
    ("min_p", Num::Float),
    ("presence_penalty", Num::Float),
    ("frequency_penalty", Num::Float),
    ("repeat_penalty", Num::Float),
    ("seed", Num::Int),
    ("max_tokens", Num::Int),
    ("thinking_budget_tokens", Num::Int),
];

#[derive(Copy, Clone)]
enum Num {
    Float,
    Int,
}

/// Read the profile for one served model: `family` is the dialect's own word for itself, `alias`
/// the served model. The family block is read first and the alias overrides it key by key, which
/// is not the same as replacing it. An unparsable value is carried in `unknown`, not refused.
pub fn model_profile(family: &str, alias: &str, file: Option<&Path>) -> ModelProfile {
    let path = file.map(|p| p.to_path_buf()).unwrap_or_else(config_file);
    let Ok(parsed) = parse_file(&path) else {
        return ModelProfile::default();
    };
    let mut out = ModelProfile::default();
    // Family first, alias second: the second pass overwrites key by key.
    for key in [family, alias] {
        if key.is_empty() {
            continue;
        }
        let Some(kv) = model_section(&parsed, key) else {
            continue;
        };
        for (k, v) in kv {
            match k.as_str() {
                "effort" => {
                    match crate::effort::Effort::parse(v) {
                        Ok(e) => out.effort = Some(e.word().to_string()),
                        Err(why) => out.unknown.push(format!("effort = {v} ({why})")),
                    }
                    continue;
                }
                // `endpoint` is the daemon's word for the same thing and `[gatekeeper]`
                // already spells it that way, so both are taken rather than making the
                // operator remember which section wanted which noun.
                "url" | "endpoint" => {
                    out.url = Some(v.clone());
                    continue;
                }
                "model" => {
                    out.model = Some(v.clone());
                    continue;
                }
                "window" | "context_window" => {
                    match v.trim().parse::<u64>() {
                        Ok(n) if n > 0 => out.window = Some(n),
                        _ => out
                            .unknown
                            .push(format!("window = {v} (not a positive token count)")),
                    }
                    continue;
                }
                // Read, not filed under `unknown`: dropping the value would leave only the bare
                // word, and the switch could never honour an assertion it cannot read. An unknown
                // name is refused where it is used, which is where the allowed names live.
                "dialect" => {
                    out.dialect = Some(v.clone());
                    continue;
                }
                // The shape this entry asks the `room` tool to carry, in the door's own two words, so
                // a fleet entry (`[model."local.darwin"]`) and a `[provider.NAME]` entry say it one
                // way. Consumed rather than stored: `model_room_schema` reads the answer, and a word
                // that is neither is filed under `unknown` here, where a typo is loud.
                "room_schema" => {
                    match v.trim().trim_matches('"') {
                        "today" | "oneof" => {}
                        other => out
                            .unknown
                            .push(format!("room_schema = {other} (not today or oneof)")),
                    }
                    continue;
                }
                _ => {}
            }
            match SAMPLING_KEYS.iter().find(|(name, _)| name == k) {
                Some((name, kind)) => match number(v, *kind) {
                    Some(n) => {
                        out.sampling.insert((*name).to_string(), n);
                    }
                    None => out.unknown.push(format!("{k} = {v} (not a number)")),
                },
                None => out.unknown.push(k.clone()),
            }
        }
    }
    out
}

/// The `[model.X]` section, whatever the brackets did to the quotes: [`parse_file`] trims one
/// layer off the whole bracket content, so `[model."qwen-3.8-27b"]` arrives as
/// `model."qwen-3.8-27b`, the same asymmetry `prices."…"` already lives with.
fn model_section<'a>(parsed: &'a ProvidersFile, key: &str) -> Option<&'a BTreeMap<String, String>> {
    parsed.sections.iter().find_map(|(sec, kv)| {
        let rest = sec.strip_prefix("model.")?;
        (rest.trim_matches('"') == key).then_some(kv)
    })
}

/// The `room` tool's parameter shape a `[model."NAME"]` block states, or `None` when it said nothing
/// or said a word that is neither. Read on its own rather than as a `ModelProfile` field on purpose:
/// that struct sits inside `ModelChoice::Local`, where eight more bytes tip clippy's
/// `large_enum_variant` against `Metered`, and one word a door states is not worth boxing a variant
/// for. A word that is neither is already loud in `ModelProfile::unknown`.
pub fn model_room_schema(alias: &str, file: Option<&Path>) -> Option<crate::presets::RoomSchema> {
    let path = file.map(|p| p.to_path_buf()).unwrap_or_else(config_file);
    let parsed = parse_file(&path).ok()?;
    match model_section(&parsed, alias)?
        .get("room_schema")?
        .trim()
        .trim_matches('"')
    {
        "today" => Some(crate::presets::RoomSchema::Today),
        "oneof" => Some(crate::presets::RoomSchema::OneOf),
        _ => None,
    }
}

fn number(v: &str, kind: Num) -> Option<serde_json::Value> {
    let v = v.trim();
    match kind {
        Num::Int => v.parse::<i64>().ok().map(Into::into),
        Num::Float => v
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Into::into),
    }
}

/// One model this fleet hosts, as `/models` offers it. Declared, never discovered: nothing scans
/// the LAN, because a probe that finds a server says nothing about whether its weights are the
/// ones the name claims.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalModel {
    /// The name `/models NAME` takes: the block's own, after the quotes.
    pub name: String,
    /// Where it answers.
    pub url: String,
    /// The alias to send as `model`: the block name unless it said otherwise.
    pub model: String,
    /// Its sampling and effort, already merged with the family block.
    pub profile: ModelProfile,
}

/// Every `[model.*]` block that carries an address, in file order. A block with no address
/// is a sampling profile and is absent here: it is not something a person can switch to, and
/// offering it would be a choice that does nothing.
pub fn local_models(file: Option<&Path>) -> Vec<LocalModel> {
    let path = file.map(|p| p.to_path_buf()).unwrap_or_else(config_file);
    let Ok(parsed) = parse_file(&path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (sec, kv) in &parsed.sections {
        let Some(rest) = sec.strip_prefix("model.") else {
            continue;
        };
        let name = rest.trim_matches('"').to_string();
        let Some(url) = kv.get("url").or_else(|| kv.get("endpoint")) else {
            continue;
        };
        // No family block here, and `effort` is not a fleet entry's to carry: this reads a file,
        // not a daemon, so it cannot know the dialect, and `effort` is rendered into the PREFIX,
        // which a switch does not rebuild. The family block is read at daemon start, where it acts.
        let profile = model_profile("", &name, Some(&path));
        let model = profile.model.clone().unwrap_or_else(|| name.clone());
        out.push(LocalModel {
            name,
            url: url.clone(),
            model,
            profile,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The precedence the file promises: the family block is the floor, the alias block
    /// overrides it key by key, and the alias does not replace it.
    #[test]
    fn the_alias_block_overrides_the_family_block_key_by_key() {
        let f = tmp_providers(
            "the_alias_block_overrides",
            "[model.qwen]\neffort = \"low\"\ntemperature = 1.0\ntop_k = 20\n\n\
             [model.\"qwen-3.8-27b\"]\ntemperature = 0.7\npresence_penalty = 1.5\n",
        );
        let p = model_profile("qwen", "qwen-3.8-27b", Some(&f));
        assert_eq!(p.effort.as_deref(), Some("low"), "from the family block");
        assert_eq!(
            p.sampling.get("temperature").unwrap().as_f64(),
            Some(0.7),
            "the alias wins on a key both set"
        );
        assert_eq!(
            p.sampling.get("top_k").unwrap().as_i64(),
            Some(20),
            "a key only the family set survives -- the alias overrides, it does not replace"
        );
        assert_eq!(
            p.sampling.get("presence_penalty").unwrap().as_f64(),
            Some(1.5),
            "a key only the alias set is there"
        );
        assert!(p.unknown.is_empty(), "{:?}", p.unknown);
    }

    /// An empty profile and a profile saying `temperature = 0.0` are different facts: one
    /// defers to the built-in and the other is an instruction, and a caller that cannot tell
    /// them apart cannot implement flag beats file beats built-in.
    #[test]
    fn no_block_is_empty_rather_than_a_zero() {
        let f = tmp_providers("no_block_is_empty", "[deepseek]\nkey = \"sk-x\"\n");
        let p = model_profile("qwen", "qwen-3.8-27b", Some(&f));
        assert!(p.sampling.is_empty());
        assert_eq!(p.effort, None);

        let g = tmp_providers(
            "an_explicit_zero",
            "[model.\"qwen-3.8-27b\"]\ntemperature = 0.0\n",
        );
        let q = model_profile("qwen", "qwen-3.8-27b", Some(&g));
        assert_eq!(q.sampling.get("temperature").unwrap().as_f64(), Some(0.0));
        assert!(!q.sampling.is_empty(), "a zero is something the file said");
    }

    /// A typo is loud. The defect this reader closes is a number the file accepted and
    /// nothing read, and it must not reproduce that one line down for a misspelling.
    #[test]
    fn a_key_that_is_not_sampling_is_carried_rather_than_dropped() {
        let f = tmp_providers(
            "a_typo_is_loud",
            "[model.\"qwen-3.8-27b\"]\ntemperatuer = 0.7\ntop_p = \"warm\"\n",
        );
        let p = model_profile("qwen", "qwen-3.8-27b", Some(&f));
        assert!(p.sampling.is_empty(), "neither line is sampling");
        assert!(
            p.unknown.iter().any(|u| u.contains("temperatuer")),
            "the misspelling is named: {:?}",
            p.unknown
        );
        assert!(
            p.unknown
                .iter()
                .any(|u| u.contains("top_p") && u.contains("not a number")),
            "a known key with an unreadable value says which it was: {:?}",
            p.unknown
        );
    }

    /// A block's `room_schema` is the same two words the door key takes, and a third word lands in
    /// `unknown` rather than being taken as some shape: a typo that silently chose a head is the one
    /// failure this reader must not repeat.
    #[test]
    fn a_model_blocks_room_schema_is_read_and_a_third_word_is_loud() {
        let f = tmp_providers(
            "a_model_blocks_room_schema",
            "[model.\"local.darwin\"]\nroom_schema = \"oneof\"\n\n\
             [model.\"qwen-3.8-27b\"]\nroom_schema = \"branced\"\n",
        );
        let p = model_profile("", "local.darwin", Some(&f));
        assert_eq!(
            model_room_schema("local.darwin", Some(&f)),
            Some(crate::presets::RoomSchema::OneOf)
        );
        assert!(p.unknown.is_empty(), "{:?}", p.unknown);
        let q = model_profile("", "qwen-3.8-27b", Some(&f));
        assert_eq!(
            model_room_schema("qwen-3.8-27b", Some(&f)),
            None,
            "a word this build does not read decides nothing"
        );
        assert!(
            q.unknown.iter().any(|u| u.starts_with("room_schema = ")),
            "and says which word it was: {:?}",
            q.unknown
        );
        assert_eq!(
            q.unknown
                .iter()
                .filter(|u| u.contains("room_schema"))
                .count(),
            1,
            "filed once, not twice: {:?}",
            q.unknown
        );
        // A block that says nothing leaves the door's own `room_schema` to answer, which is what
        // `None` is for.
        assert_eq!(model_room_schema("no-block", Some(&f)), None);
    }

    /// A fleet model is a block with an address, and a block without one is a sampling
    /// profile rather than somewhere a person can switch to.
    #[test]
    fn only_a_block_with_an_address_is_offered_as_a_fleet_model() {
        let f = tmp_providers(
            "local_models",
            "[model.qwen]\neffort = \"low\"\n\n\
             [model.\"dense78\"]\nurl = \"http://192.168.1.78:8082\"\n\
             model = \"qwen-3.8-27b\"\ntemperature = 0.7\n\n\
             [model.\"qwen-3.8-flash-next\"]\npresence_penalty = 0.5\n",
        );
        let fleet = local_models(Some(&f));
        assert_eq!(fleet.len(), 1, "{fleet:?}");
        let m = &fleet[0];
        assert_eq!(m.name, "dense78");
        assert_eq!(m.url, "http://192.168.1.78:8082");
        assert_eq!(
            m.model, "qwen-3.8-27b",
            "the served alias, not the block's label"
        );
        assert_eq!(
            m.profile.sampling.get("temperature").unwrap().as_f64(),
            Some(0.7)
        );
    }

    /// `dialect = ` is read with its value, not filed as a bare unknown key: an operator's
    /// assertion pushed into `unknown` as a key name alone is dropped on the floor, and the
    /// switch keeps refusing while the file looks accepted.
    #[test]
    fn a_fleet_block_may_assert_its_dialect_and_the_value_survives() {
        let f = tmp_providers(
            "dialect_key",
            "[model.\"local.glm\"]\nurl = \"http://127.0.0.1:8080\"\ndialect = \"glm\"\n",
        );
        let fleet = local_models(Some(&f));
        assert_eq!(fleet.len(), 1, "{fleet:?}");
        assert_eq!(
            fleet[0].profile.dialect.as_deref(),
            Some("glm"),
            "the asserted value, readable by the switch"
        );
        assert!(
            !fleet[0].profile.unknown.iter().any(|u| u == "dialect"),
            "a read key is not an unknown one: {:?}",
            fleet[0].profile.unknown
        );
    }

    /// The block name is the alias when the block did not say otherwise, so a profile for one
    /// served model need not repeat its own name.
    #[test]
    fn a_fleet_block_named_for_the_weights_needs_no_model_line() {
        let f = tmp_providers(
            "fleet_named_for_weights",
            "[model.\"glm-5.3-flash\"]\nurl = \"http://192.168.1.76:8080\"\n",
        );
        let fleet = local_models(Some(&f));
        assert_eq!(fleet.len(), 1);
        assert_eq!(fleet[0].model, "glm-5.3-flash");
    }

    /// `[metrics]` is read as raw strings beside the provider sections, and a file without it
    /// is the defaults rather than a refusal. The two caps are read the same way.
    #[test]
    fn the_metrics_section_is_read_raw_and_absent_is_default() {
        let f = tmp_providers(
            "metrics_section",
            "[glm]\nkey = \"k\"\n\n[metrics]\nenabled = false\nkeep_days = 30\n\
             rate_per_sec = 5\nmax_mb = 512\n",
        );
        let m = metrics(Some(&f));
        assert_eq!(m.enabled.as_deref(), Some("false"));
        assert_eq!(m.keep_days.as_deref(), Some("30"));
        assert_eq!(m.snippets, None);
        assert_eq!(m.rate_per_sec.as_deref(), Some("5"));
        assert_eq!(m.max_mb.as_deref(), Some("512"));
        let none = tmp_providers("metrics_absent", "[glm]\nkey = \"k\"\n");
        assert_eq!(metrics(Some(&none)), MetricsSection::default());
    }

    fn tmp_providers(tag: &str, body: &str) -> std::path::PathBuf {
        // One file per tag: two tests on one tag race on the same path under a parallel run.
        static TAKEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            !taken.iter().any(|t| t == tag),
            "tmp_providers tag `{tag}` is taken"
        );
        taken.push(tag.to_string());
        drop(taken);
        let d = std::env::temp_dir().join(format!("letibot-prof-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("providers.toml");
        std::fs::write(&f, body).unwrap();
        f
    }

    #[test]
    fn the_file_gives_a_key_a_url_and_prices_and_the_env_wins_over_it() {
        let d = std::env::temp_dir().join(format!("letibot-keys-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("providers.toml");
        std::fs::write(
            &f,
            "# keys\n[deepseek]\nkey = \"sk-file\"\nurl = \"http://127.0.0.1:1/v1/chat/completions\"\n\n\
             [prices.\"deepseek-chat\"]\ninput = 0.27\ncached = 0.07\noutput = 1.10\n",
        )
        .unwrap();
        let c = resolve(&crate::presets::DEEPSEEK, None, Some(&f)).unwrap();
        assert_eq!(c.key, "sk-file");
        assert!(c.from.contains("[deepseek]"));
        assert_eq!(
            c.url.as_deref(),
            Some("http://127.0.0.1:1/v1/chat/completions")
        );
        assert_eq!(c.prices["deepseek-chat"].output, 1.10);
        let c = resolve(&crate::presets::DEEPSEEK, Some("flag"), Some(&f)).unwrap();
        assert_eq!(c.from, "--api-key");
        let e = resolve(&crate::presets::GROK, None, Some(&f))
            .unwrap_err()
            .to_string();
        assert!(e.contains("$XAI_API_KEY") && e.contains("[grok]"), "{e}");
    }

    /// One plan over two protocols asks for its key once: a key filed under the global chat door
    /// serves the global Messages door, and never the China host's, which is another region's key.
    #[test]
    fn a_sibling_door_on_the_same_host_shares_the_key() {
        if std::env::var_os("KIMI_API_KEY").is_some()
            || std::env::var_os("KIMI_CODE_API_KEY").is_some()
        {
            return;
        }
        let f = tmp_providers("sibling_door", "[kimi-code-global]\nkey = \"sk-kimi\"\n");
        let c = resolve(&crate::presets::KIMI_CODING, None, Some(&f)).unwrap();
        assert_eq!(c.key, "sk-kimi");
        assert!(c.from.contains("[kimi-code-global]"), "{}", c.from);
        assert!(
            resolve(&crate::presets::KIMI_CODE, None, Some(&f)).is_err(),
            "the China host is another region's key"
        );
    }

    /// A file the parser could not read is a fault, not an absence: a daemon that comes up
    /// local while the file says otherwise is one the operator cannot diagnose from outside,
    /// so the fault carries the path and the parser's own message.
    #[test]
    fn a_malformed_file_is_a_fault_with_the_path_and_the_parser_message() {
        let f = tmp_providers(
            "malformed_default",
            "[default]\nmodel = \"deepseek-flash\"\nprovider = \"deepseek\"\nthis line has no equals sign\n",
        );
        let e = default_choice(Some(&f)).unwrap_err();
        assert_eq!(e.file, f, "the file is named");
        assert!(
            e.why.contains("line 4") && e.why.contains("expected `key = value`"),
            "the parser's own message: {}",
            e.why
        );
        // And the fault is a fault: the same file, read for a key, names it too.
        let k = resolve(&crate::presets::DEEPSEEK, None, Some(&f)).unwrap_err();
        assert!(matches!(k, KeyError::Unreadable { .. }), "{k:?}");
    }

    /// The three silent situations stay silent: a complaint here would land on every start of
    /// every daemon on the box, and most boxes have no file at all.
    #[test]
    fn no_file_and_no_default_section_are_a_silent_no_standing_choice() {
        let missing = std::env::temp_dir().join(format!(
            "letibot-prof-{}-no-such-file/providers.toml",
            std::process::id()
        ));
        assert!(!missing.exists());
        assert_eq!(default_choice(Some(&missing)), Ok(None), "no file");

        let f = tmp_providers("no_default_section", "[deepseek]\nkey = \"sk-x\"\n");
        assert_eq!(
            default_choice(Some(&f)),
            Ok(None),
            "a file with no [default] section"
        );

        let g = tmp_providers(
            "default_without_provider",
            "[default]\nmodel = \"deepseek-flash\"\n",
        );
        assert_eq!(
            default_choice(Some(&g)),
            Ok(None),
            "a [default] that names no provider"
        );
    }

    /// `provider = "local"` is a real choice, not a fault: the reader must not complain
    /// about a sentence the operator meant.
    #[test]
    fn provider_local_is_a_silent_no_standing_choice() {
        let f = tmp_providers("local_is_a_choice", "[default]\nprovider = \"local\"\n");
        assert_eq!(default_choice(Some(&f)), Ok(None));
    }

    /// `[default] model` names a fleet entry under the local provider - `provider = "local"` or no
    /// provider at all - so a box with no account can make the model it declared the default. A word
    /// that is no entry's name is the local server's own alias, and stays no standing choice.
    #[test]
    fn a_default_model_may_name_a_fleet_entry_and_nothing_else_is_read() {
        let f = tmp_providers(
            "default_model_fleet",
            "[model.\"local.qwe\"]\nurl = \"http://127.0.0.1:8082\"\nmodel = \"qwe-alias\"\n\n\
             [default]\nmodel = \"local.qwe\"\n",
        );
        assert_eq!(
            default_choice(Some(&f)),
            Ok(Some(DefaultChoice {
                provider: "local.qwe".into(),
                model: None,
            })),
            "no provider line, and the entry's name is the whole choice"
        );
        std::fs::write(
            &f,
            "[model.\"dense78\"]\nurl = \"http://192.168.1.78:8082\"\n\n\
             [default]\nprovider = \"local\"\nmodel = \"dense78\"\n",
        )
        .expect("the fixture providers file");
        assert_eq!(
            default_choice(Some(&f)),
            Ok(Some(DefaultChoice {
                provider: "dense78".into(),
                model: None,
            })),
            "the local provider and a declared entry"
        );
        std::fs::write(
            &f,
            "[model.\"dense78\"]\nurl = \"http://192.168.1.78:8082\"\nmodel = \"qwen-3.8-27b\"\n\n\
             [default]\nprovider = \"local\"\nmodel = \"qwen-3.8-27b\"\n",
        )
        .expect("the fixture providers file");
        assert_eq!(
            default_choice(Some(&f)),
            Ok(None),
            "an alias the local server answers, not an entry's name: the daemon's own server"
        );
    }

    /// A well-formed file still gives the choice: the reader's job is saying a fault, not
    /// behaving differently.
    #[test]
    fn a_well_formed_default_is_the_choice() {
        let f = tmp_providers(
            "well_formed_default",
            "[default]\nmodel = \"deepseek-flash\"\nprovider = \"deepseek\"\n",
        );
        assert_eq!(
            default_choice(Some(&f)),
            Ok(Some(DefaultChoice {
                provider: "deepseek".into(),
                model: Some("deepseek-flash".into()),
            }))
        );
    }

    /// The fallback list, in the order the operator wrote it: order IS the policy, so the
    /// reader must not sort, dedupe or otherwise have an opinion.
    #[test]
    fn the_fallback_list_is_read_in_the_order_it_was_written() {
        let f = tmp_providers(
            "fallback_order",
            "[deepseek]\nkey = \"sk-x\"\n\n\
             [fallback]\nmodels = [\"deepseek/deepseek-flash\", \"dense78\", \"local\"]\n",
        );
        assert_eq!(
            fallback_models(Some(&f)),
            Ok(vec![
                "deepseek/deepseek-flash".to_string(),
                "dense78".to_string(),
                "local".to_string(),
            ])
        );
        // One name is still a list, and the brackets are the grammar.
        let g = tmp_providers("fallback_one", "[fallback]\nmodels = [\"glm/glm-4.6\"]\n");
        assert_eq!(fallback_models(Some(&g)), Ok(vec!["glm/glm-4.6".into()]));
    }

    /// No file, no section, no list: no fallback and no complaint, because that is the state
    /// of every box that has not asked for one.
    #[test]
    fn an_absent_fallback_is_empty_and_silent() {
        let missing = std::env::temp_dir().join(format!(
            "letibot-prof-{}-no-such-fallback/providers.toml",
            std::process::id()
        ));
        assert!(!missing.exists());
        assert_eq!(fallback_models(Some(&missing)), Ok(Vec::new()), "no file");

        let f = tmp_providers("no_fallback_section", "[deepseek]\nkey = \"sk-x\"\n");
        assert_eq!(fallback_models(Some(&f)), Ok(Vec::new()), "no section");

        let g = tmp_providers("empty_fallback", "[fallback]\nmodels = []\n");
        assert_eq!(fallback_models(Some(&g)), Ok(Vec::new()), "an empty list");
    }

    /// A fallback nobody can reach, said: a value that is not a list would otherwise read as
    /// *you asked for no fallback*, the silent knob `[model]`'s unknown keys are loud about.
    #[test]
    fn a_fallback_that_is_not_a_list_is_a_fault_rather_than_an_empty_list() {
        let f = tmp_providers(
            "fallback_not_a_list",
            "[fallback]\nmodels = \"deepseek/deepseek-flash\"\n",
        );
        let e = fallback_models(Some(&f)).unwrap_err();
        assert_eq!(e.file, f, "the file is named");
        assert!(
            e.why.contains("is a LIST") && e.why.contains("deepseek/deepseek-flash"),
            "the fault quotes what was written and what a list looks like: {}",
            e.why
        );
    }
    #[test]
    fn the_nudge_table_reads_quoted_model_keys() {
        let f = tmp_providers(
            "nudge_table",
            "[nudge]\n\"kimi-code-global/*\" = \"announced\"\n\
             \"kimi-code-global/k3-mini\" = \"off\"\n\"*\" = \"off\"\n",
        );
        let t = nudge(Some(&f)).expect("a valid table");
        assert_eq!(t.get("kimi-code-global/*"), Some(&true));
        assert_eq!(t.get("kimi-code-global/k3-mini"), Some(&false));
        assert_eq!(t.get("*"), Some(&false));

        let none = tmp_providers("nudge_absent", "[deepseek]\nkey = \"sk-x\"\n");
        assert!(nudge(Some(&none)).expect("no section").is_empty());
    }

    #[test]
    fn the_shadow_is_off_without_a_section_and_reads_its_lines() {
        let none = tmp_providers("shadow_absent", "[deepseek]\nkey = \"sk-x\"\n");
        assert_eq!(shadow(Some(&none)).unwrap(), ShadowLines::default());
        let f = tmp_providers(
            "shadow_lines",
            "[shadow]\nenabled = [\"turn_end\", \"during\"]\nturn_end = \"deepseek/deepseek-flash\"\n\
             [shadow.turn_end]\n\"kimi-code-global/*\" = \"local\"\n",
        );
        let t = shadow(Some(&f)).unwrap();
        assert_eq!(t.enabled, ["turn_end", "during"]);
        let lines = &t.models["turn_end"];
        assert_eq!(lines["*"], "deepseek/deepseek-flash");
        assert_eq!(lines["kimi-code-global/*"], "local");
        assert_eq!(t.mode, None);
        let f = tmp_providers(
            "shadow_mode",
            "[shadow]\nenabled = [\"turn_end\"]\nmode = \"stateless\"\nfresh_every = 4\n",
        );
        let t = shadow(Some(&f)).unwrap();
        assert_eq!(t.mode.as_deref(), Some("stateless"));
        assert_eq!(t.fresh_every, Some(4));
        assert_eq!(t.answer_reads, None);
        let f = tmp_providers(
            "shadow_reads",
            "[shadow]\nenabled = [\"permission\"]\nanswer_reads = false\n",
        );
        assert_eq!(shadow(Some(&f)).unwrap().answer_reads, Some(false));
    }

    /// The turn monitor is a switch and a cap, and both read from `[shadow]` alone.
    #[test]
    fn the_turn_monitor_reads_its_switch_and_its_cap() {
        let absent = tmp_providers("monitor_absent", "[shadow]\nenabled = [\"turn_end\"]\n");
        let t = shadow(Some(&absent)).unwrap();
        assert_eq!(t.turn_monitor, None, "absent is the built-in default");
        assert_eq!(t.turn_monitor_max_chars, None);
        let f = tmp_providers(
            "monitor_lines",
            "[shadow]\nenabled = [\"turn_end\"]\nturn_monitor = false\n\
             turn_monitor_max_chars = 2500\n",
        );
        let t = shadow(Some(&f)).unwrap();
        assert_eq!(t.turn_monitor, Some(false));
        assert_eq!(t.turn_monitor_max_chars, Some(2500));
    }

    #[test]
    fn a_shadow_line_that_means_nothing_is_a_fault() {
        for (name, text, says) in [
            (
                "fault_shadow_job",
                "[shadow]\nenabled = [\"offers\"]\n",
                "names `offers`",
            ),
            (
                "fault_shadow_key",
                "[shadow]\nturn_ends = \"x\"\n",
                "not a key",
            ),
            (
                "fault_shadow_mode",
                "[shadow]\nmode = \"forever\"\n",
                "is not one of",
            ),
            (
                "fault_shadow_every",
                "[shadow]\nfresh_every = \"often\"\n",
                "not a count",
            ),
            (
                "fault_shadow_reads_bad",
                "[shadow]\nanswer_reads = \"yes\"\n",
                "not true or false",
            ),
            (
                "fault_monitor_bad",
                "[shadow]\nturn_monitor = \"on\"\n",
                "not true or false",
            ),
            (
                "fault_monitor_cap",
                "[shadow]\nturn_monitor_max_chars = \"lots\"\n",
                "not a count",
            ),
            (
                "fault_monitor_small",
                "[shadow]\nturn_monitor_max_chars = 20\n",
                "the least is 200",
            ),
            (
                "fault_shadow_list",
                "[shadow]\nenabled = \"turn_end\"\n",
                "not a list",
            ),
            (
                "fault_shadow_table",
                "[shadow.offers]\n\"*\" = \"x\"\n",
                "not a job",
            ),
            (
                "fault_shadow_glob",
                "[shadow.during]\n\"kimi*\" = \"x\"\n",
                "not a key",
            ),
            (
                "fault_shadow_twice",
                "[shadow]\nduring = \"a\"\n[shadow.during]\n\"*\" = \"b\"\n",
                "written twice",
            ),
        ] {
            let f = tmp_providers(name, text);
            let e = shadow(Some(&f)).unwrap_err();
            assert!(e.why.contains(says), "{name}: {}", e.why);
        }
    }

    #[test]
    fn a_nudge_value_or_key_that_means_nothing_is_a_fault() {
        let f = tmp_providers(
            "nudge_bad_value",
            "[nudge]\n\"kimi-code-global/*\" = \"yes\"\n",
        );
        let e = nudge(Some(&f)).unwrap_err();
        assert!(
            e.why.contains("announced") && e.why.contains("yes"),
            "{}",
            e.why
        );
        let g = tmp_providers("nudge_bad_key", "[nudge]\n\"kimi*\" = \"announced\"\n");
        assert!(nudge(Some(&g)).unwrap_err().why.contains("not a key"));
    }
}

#[cfg(test)]
mod reference_tests {
    use std::collections::BTreeSet;

    use letibot_config_ref::{files::PROVIDERS, probe};

    use super::*;

    fn fixture(name: &str, text: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("letibot-provref-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("providers.toml");
        std::fs::write(&f, text).unwrap();
        f
    }

    /// The whole table at `path` as one section, from its examples.
    fn section(path: &str, header: &str) -> String {
        let mut s = format!("[{header}]\n");
        for k in PROVIDERS.table(path).unwrap().keys {
            s.push_str(&format!("{} = {}\n", k.key, k.example));
        }
        s
    }

    /// Every `.get("key")` the readers here make is a listed key or table. `type` is opencode's
    /// auth.json, not this file.
    #[test]
    fn every_key_read_by_name_is_listed() {
        let src = include_str!("keys.rs");
        let src = &src[..src.find("#[cfg(test)]").unwrap()];
        let mut listed: BTreeSet<&str> = PROVIDERS.keys().map(|(_, k)| k.key).collect();
        listed.extend(PROVIDERS.tables.iter().map(|t| t.path));
        listed.insert("type");
        let mut unlisted = Vec::new();
        for (i, _) in src.match_indices(".get(\"") {
            let rest = &src[i + 6..];
            let key = &rest[..rest.find('"').unwrap()];
            if !listed.contains(key) {
                unlisted.push(key.to_string());
            }
        }
        assert!(
            unlisted.is_empty(),
            "read but not in the reference: {unlisted:?}"
        );
    }

    /// A write regenerates the block and keeps every other line.
    #[test]
    fn a_write_regenerates_the_reference_block() {
        let mine = "# my comment\n[glm]\nurl = \"https://example.invalid\" # odd\n";
        let f = fixture("write", mine);
        store_key(Some(&f), "deepseek", "sk-x").unwrap();
        let first = std::fs::read_to_string(&f).unwrap();
        assert!(first.starts_with(letibot_config_ref::BEGIN), "{first}");
        assert!(
            letibot_config_ref::strip(&first).starts_with(mine),
            "{first}"
        );
        set_default(Some(&f), "deepseek", None).unwrap();
        let second = std::fs::read_to_string(&f).unwrap();
        assert_eq!(
            second.matches(letibot_config_ref::BEGIN).count(),
            1,
            "{second}"
        );
        assert_eq!(resolve_file_key(&f), Some("sk-x".to_string()));
    }

    /// The key file is private and the temp it is written through is not left behind: the file is
    /// created with its mode rather than chmodded into it a moment later.
    #[test]
    fn a_written_key_file_is_private_and_leaves_no_temp() {
        use std::os::unix::fs::PermissionsExt;
        let f = fixture("write-mode", "");
        store_key(Some(&f), "glm", "sk-fake-key").unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&f), 0o600, "the file holds the keys");
        assert!(
            std::fs::read_dir(f.parent().unwrap())
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().contains("tmp")),
            "no temp of the write left behind"
        );
    }

    fn resolve_file_key(f: &Path) -> Option<String> {
        parse_file(f)
            .ok()?
            .sections
            .get("deepseek")?
            .get("key")
            .cloned()
    }

    #[test]
    fn the_model_table_is_the_profile_reader() {
        let sampling: BTreeSet<&str> = SAMPLING_KEYS.iter().map(|(k, _)| *k).collect();
        let listed = probe::keys_of(PROVIDERS.table("model.<name>").unwrap());
        assert!(
            sampling.is_subset(&listed),
            "{:?}",
            sampling.difference(&listed)
        );
        let f = fixture("model", &section("model.<name>", "model.\"probe\""));
        let p = model_profile("", "probe", Some(&f));
        assert!(p.unknown.is_empty(), "listed but not read: {:?}", p.unknown);
        assert_eq!(p.sampling.len(), sampling.len());
        assert!(p.effort.is_some() && p.url.is_some() && p.model.is_some());
        assert!(p.window.is_some() && p.dialect.is_some());
    }

    #[test]
    fn every_listed_shadow_key_is_read() {
        let text = [
            section("shadow", "shadow"),
            section("shadow.<job>", "shadow.during").replace("<model>", "\"kimi/*\""),
        ]
        .concat();
        let f = fixture("shadow", &text);
        let t = shadow(Some(&f)).expect("the reference's own examples read");
        assert_eq!(t.enabled, ["turn_end"]);
        for job in SHADOW_JOBS {
            assert!(t.models[job].contains_key("*"), "{job}");
        }
        assert!(t.models["during"].contains_key("kimi/*"));
    }

    #[test]
    fn every_listed_section_key_is_read() {
        let text = [
            section("memory", "memory"),
            section("metrics", "metrics"),
            section("gatekeeper", "gatekeeper"),
            section("default", "default"),
            section("fallback", "fallback"),
            section("prices.<model>", "prices.\"probe\""),
        ]
        .concat();
        let f = fixture("sections", &text);
        let m = memory(Some(&f));
        assert!(m.default.is_some() && m.ceiling.is_some() && m.daemon_high.is_some());
        assert!(m.gate.is_some() && m.owner_high.is_some() && m.slice_high.is_some());
        let x = metrics(Some(&f));
        assert!(x.enabled.is_some() && x.keep_days.is_some() && x.snippets.is_some());
        assert!(x.rate_per_sec.is_some() && x.max_mb.is_some());
        let g = gatekeeper(Some(&f));
        assert!(g.endpoint.is_some() && g.model.is_some() && g.budget_ms.is_some());
        assert!(!g.intents.is_empty() && g.max_scope.is_some() && !g.tools.is_empty());
        assert!(default_choice(Some(&f)).unwrap().is_some());
        assert!(!fallback_models(Some(&f)).unwrap().is_empty());
        assert!(prices(Some(&f)).contains_key("probe"));
    }
}
