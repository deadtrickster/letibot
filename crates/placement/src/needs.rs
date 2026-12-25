//! What a start needs, parsed strictly: an unknown key is refused by name, because a need the
//! service silently ignored is a session placed somewhere nobody asked for.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::snapshot::Snapshot;

/// Cargo jobs a `builds: rust` start asks for when it does not say.
pub const DEFAULT_JOBS: u32 = 4;

/// How long a queued start may wait before its requester is told, when `by` is not given.
pub const DEFAULT_BOUND_MS: u64 = 30 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Builds {
    #[default]
    None,
    Rust,
}

/// The words `X-Llama-Priority` carries; interactive is served first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Interactive,
    #[default]
    Batch,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HostNeeds {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avoid: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Needs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
    #[serde(default)]
    pub vision: bool,
    #[serde(default)]
    pub builds: Builds,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staging: Option<String>,
    #[serde(default)]
    pub host: HostNeeds,
    #[serde(default)]
    pub priority: Priority,
    /// `by` as unix ms; parsed from ISO-8601 UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_ms: Option<u64>,
}

const KEYS: &[&str] = &[
    "window", "vision", "builds", "jobs", "staging", "host", "priority", "by",
];
const HOST_KEYS: &[&str] = &["only", "avoid", "class"];

/// Keys that name a place instead of a need: refused with the word to use.
const PLACE_KEYS: &[(&str, &str)] = &[
    (
        "model",
        "`model` names a door, and needs never do: say `window` or `vision`, or start with \
         `model` and no `needs` to pin it",
    ),
    (
        "vm",
        "`vm` names a placement: the service decides it from `[seat] default`; start with `vm` \
         and no `needs` to pin it",
    ),
];

impl Needs {
    /// Parse a `needs` object. Every key is checked by name; values by shape.
    pub fn parse(v: &Value) -> Result<Needs, String> {
        let obj = v
            .as_object()
            .ok_or_else(|| format!("`needs` must be an object, and `{v}` is not one"))?;
        for k in obj.keys() {
            if let Some((_, why)) = PLACE_KEYS.iter().find(|(p, _)| p == k) {
                return Err(format!("`needs.{k}` is refused: {why}"));
            }
            if !KEYS.contains(&k.as_str()) {
                return Err(format!(
                    "`needs.{k}` is not a need. Needs are: {}",
                    KEYS.join(", ")
                ));
            }
        }
        let mut n = Needs::default();
        if let Some(w) = obj.get("window") {
            n.window = Some(
                match w {
                    Value::Number(x) => x.as_u64().filter(|x| *x > 0),
                    Value::String(s) => parse_tokens(s),
                    _ => None,
                }
                .ok_or_else(|| {
                    format!(
                        "`needs.window` is a token count (`524288` or `512k`), and `{w}` is not"
                    )
                })?,
            );
        }
        if let Some(x) = obj.get("vision") {
            n.vision = x
                .as_bool()
                .ok_or_else(|| format!("`needs.vision` is true or false, and `{x}` is neither"))?;
        }
        if let Some(x) = obj.get("builds") {
            n.builds = match x.as_str() {
                Some("none") => Builds::None,
                Some("rust") => Builds::Rust,
                _ => {
                    return Err(format!(
                        "`needs.builds` is `none` or `rust`, and `{x}` is neither"
                    ));
                }
            };
        }
        if let Some(x) = obj.get("jobs") {
            let j = x
                .as_u64()
                .filter(|j| (1..=1024).contains(j))
                .ok_or_else(|| format!("`needs.jobs` is a core count 1..1024, and `{x}` is not"))?;
            n.jobs = Some(j as u32);
        }
        if let Some(x) = obj.get("staging") {
            n.staging = Some(word(x, "needs.staging")?);
        }
        if let Some(h) = obj.get("host") {
            if h.is_string() {
                return Err(format!(
                    "`needs.host` is an object, `{{\"only\": [{h}]}}`: a bare name is a pin, and \
                     a pin goes in `host` with no `needs`"
                ));
            }
            let ho = h
                .as_object()
                .ok_or_else(|| format!("`needs.host` must be an object, and `{h}` is not"))?;
            for k in ho.keys() {
                if !HOST_KEYS.contains(&k.as_str()) {
                    return Err(format!(
                        "`needs.host.{k}` is not a host need. Host needs are: {}",
                        HOST_KEYS.join(", ")
                    ));
                }
            }
            n.host.only = names(ho.get("only"), "needs.host.only")?;
            n.host.avoid = names(ho.get("avoid"), "needs.host.avoid")?;
            if let Some(c) = ho.get("class") {
                n.host.class = Some(word(c, "needs.host.class")?);
            }
        }
        if let Some(x) = obj.get("priority") {
            n.priority = match x.as_str() {
                Some("interactive") => Priority::Interactive,
                Some("batch") => Priority::Batch,
                _ => {
                    return Err(format!(
                        "`needs.priority` is `interactive` or `batch`, and `{x}` is neither"
                    ));
                }
            };
        }
        if let Some(x) = obj.get("by") {
            let s = x
                .as_str()
                .ok_or_else(|| format!("`needs.by` is an ISO-8601 UTC time, and `{x}` is not"))?;
            n.by_ms = Some(crate::time::parse_utc(s).ok_or_else(|| {
                format!(
                    "`needs.by` is an ISO-8601 UTC time (`2026-12-24T08:00Z`), and `{s}` is not"
                )
            })?);
        }
        if n.builds == Builds::Rust && n.staging.is_some() {
            return Err(
                "`needs.builds` and `needs.staging` on one start are refused: a staging host is \
                 never a build host. Start them as two sessions"
                    .into(),
            );
        }
        Ok(n)
    }

    /// Check host names against the snapshot, refusing by the file that declares hosts.
    pub fn validate(&self, snap: &Snapshot) -> Result<(), String> {
        for (key, list) in [("only", &self.host.only), ("avoid", &self.host.avoid)] {
            for name in list {
                if snap.host(name).is_none() {
                    return Err(format!(
                        "`needs.host.{key}` names `{name}`, and {} has no such host. It knows: {}. \
                         Nothing was queued",
                        snap.files.hosts,
                        snap.host_names().join(", ")
                    ));
                }
            }
        }
        Ok(())
    }

    /// Whether any need asks about a machine; with none, a start stays on this box.
    pub fn asks_for_a_host(&self, local: &str) -> bool {
        self.builds == Builds::Rust
            || self.staging.is_some()
            || !self.host.only.is_empty()
            || self.host.class.is_some()
            || self
                .host
                .avoid
                .iter()
                .any(|a| a.eq_ignore_ascii_case(local))
    }

    /// The one word a start's outcomes are learned under: the most specific need it carries.
    pub fn need_class(&self) -> &'static str {
        if self.builds == Builds::Rust {
            "build"
        } else if self.staging.is_some() {
            "staging"
        } else if self.vision {
            "vision"
        } else if self.window.is_some() {
            "window"
        } else {
            "plain"
        }
    }

    pub fn jobs(&self) -> u32 {
        self.jobs.unwrap_or(DEFAULT_JOBS)
    }

    /// The host class a start asks for: `host.class`, else `deploy` for a staging start.
    pub fn class(&self) -> Option<&str> {
        self.host
            .class
            .as_deref()
            .or(self.staging.as_ref().map(|_| "deploy"))
    }

    /// The words a requester and qwen4 read: the needs, no names of sessions.
    pub fn words(&self) -> String {
        let mut w = Vec::new();
        if let Some(x) = self.window {
            w.push(format!("window {}k", x / 1024));
        }
        if self.vision {
            w.push("vision".into());
        }
        if self.builds == Builds::Rust {
            w.push(format!("builds rust ({} jobs)", self.jobs()));
        }
        if let Some(s) = &self.staging {
            w.push(format!("staging {s}"));
        }
        if !self.host.only.is_empty() {
            w.push(format!("only {}", self.host.only.join(",")));
        }
        if !self.host.avoid.is_empty() {
            w.push(format!("avoid {}", self.host.avoid.join(",")));
        }
        if let Some(c) = &self.host.class {
            w.push(format!("class {c}"));
        }
        if self.priority == Priority::Interactive {
            w.push("interactive".into());
        }
        if w.is_empty() {
            "no needs".into()
        } else {
            w.join(", ")
        }
    }
}

fn parse_tokens(s: &str) -> Option<u64> {
    let t = s.trim().to_ascii_lowercase();
    let (num, mul) = match t.strip_suffix('k') {
        Some(n) => (n, 1024),
        None => match t.strip_suffix('m') {
            Some(n) => (n, 1024 * 1024),
            None => (t.as_str(), 1),
        },
    };
    num.trim()
        .parse::<u64>()
        .ok()
        .map(|n| n * mul)
        .filter(|n| *n > 0)
}

fn word(v: &Value, key: &str) -> Result<String, String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        })
        .map(str::to_string)
        .ok_or_else(|| format!("`{key}` is one word, and `{v}` is not"))
}

fn names(v: Option<&Value>, key: &str) -> Result<Vec<String>, String> {
    let Some(v) = v else {
        return Ok(Vec::new());
    };
    let arr = v
        .as_array()
        .ok_or_else(|| format!("`{key}` is a list of host names, and `{v}` is not"))?;
    arr.iter().map(|x| word(x, key)).collect()
}
