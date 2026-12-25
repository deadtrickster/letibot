//! Brave and DeepSeek Search behind `web_search`, in their own crate so `letibot-tools` stays
//! free of sockets and TLS. No fetching, no caching; each source's own answer is read.

mod blend;
mod deepseek;

pub use blend::{Mode, Router, SearchConfig, Source, any_key_available, assemble, attach};
pub use deepseek::{DEEPSEEK_ENDPOINT, DeepSeek};

use std::time::{Duration, Instant};

use letibot_metrics::{Event, kind};
use letibot_tools::builtins::external::web::{
    SearchError, SearchHit, SearchProvider, SearchQuery, SearchRange, SearchResults,
};

/// Source labels on a merged hit.
pub const SOURCE_BRAVE: &str = "brave";
pub const SOURCE_DEEPSEEK: &str = "deepseek";
pub const SOURCE_BOTH: &str = "both";

/// DeepSeek bills $0.75 per 1,000 successful non-empty requests: 750 micro-USD per call.
pub const DEEPSEEK_COST_MICROS_USD: u64 = 750;

pub(crate) fn emit_search_call(
    source: &str,
    started: Instant,
    result: &Result<SearchResults, SearchError>,
    cost_micros: Option<u64>,
) {
    if !letibot_metrics::enabled() {
        return;
    }
    let (outcome, hits, considered) = match result {
        Ok(r) => (
            if r.hits.is_empty() { "empty" } else { "ok" },
            r.hits.len() as u64,
            r.considered as u64,
        ),
        Err(SearchError::Refused(_)) => ("refused", 0, 0),
        Err(SearchError::Transport(_)) => ("transport", 0, 0),
        Err(SearchError::NotAttached(_)) => ("not_attached", 0, 0),
    };
    Event::new(kind::SEARCH_CALL)
        .dur(started.elapsed().as_millis() as u64)
        .name(source)
        .outcome(outcome)
        .n1(hits)
        .n2(considered)
        .attr_opt("cost_micros_usd", cost_micros)
        .emit();
}

/// Brave's web-search endpoint.
pub const ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";

/// How long one search may take before it is a transport failure. A search the
/// model is waiting on is a turn nobody can interrupt, so this is short.
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// Brave's own budget, and it is longer than the general one on purpose: Brave's answer time has
/// a long tail, and a search that gives up at 15s fails on queries a shell `curl` of the same
/// endpoint answers. The failure the operator sees is worse than the wait.
pub const BRAVE_TIMEOUT: Duration = Duration::from_secs(30);

/// How many times one query is asked of Brave. A timeout is a spike in Brave's answer time, not
/// an outage, and the second ask usually lands; a status Brave chose is not retried, because it
/// said what it meant the first time.
pub const BRAVE_ATTEMPTS: usize = 2;

/// Where a key was found, for the disclosure. Never the key itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    Flag,
    Env(&'static str),
    File(std::path::PathBuf),
}

impl std::fmt::Display for KeySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeySource::Flag => write!(f, "--brave-key"),
            KeySource::Env(v) => write!(f, "${v}"),
            KeySource::File(p) => write!(f, "{}", p.display()),
        }
    }
}

/// `~/.config/letibot/providers.toml` - the file the model keys already live in.
fn providers_file() -> Option<std::path::PathBuf> {
    letibot_paths::config_dir().map(|d| d.join("providers.toml"))
}

/// `[brave] key = "…"`, read without a TOML parser: the file is two-deep by
/// construction and `letibot-provider` reads it the same way.
fn key_from_file(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line == "[brave]";
            continue;
        }
        if !in_section {
            continue;
        }
        // A commented-out key is not a key. The section ships with
        // `# key = "BSA-..."` as a placeholder, and reading that would attach a
        // garbage credential and turn a clean "no key" refusal into a 401.
        if line.starts_with('#') {
            continue;
        }
        if let Some(v) = line.strip_prefix("key") {
            let v = v.trim_start().strip_prefix('=')?.trim();
            return Some(v.trim_matches(['"', '\'']).to_string());
        }
    }
    None
}

/// A key the operator gave on the command line, held here rather than in
/// `Config` - which derives `Debug`, and a secret in a struct that can be
/// `{:?}`-printed is a secret one `eprintln!` away from a log.
static FLAG_KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Record `--brave-key`. Called once, during flag parsing.
pub fn set_flag_key(key: impl Into<String>) {
    let _ = FLAG_KEY.set(key.into());
}

/// The key, and where it came from. Flag beats environment beats file.
pub fn resolve_key(flag: Option<&str>) -> Result<(String, KeySource), String> {
    resolve_key_from(flag, |var| std::env::var(var).ok(), providers_file())
}

/// `resolve_key` with the environment and the providers file handed in rather than read, so
/// its test sets no variable: a `setenv` beside a C-side `getenv` that std's lock does not
/// cover is undefined behaviour, and it would outlive the test for every other one.
fn resolve_key_from(
    flag: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
    file: Option<std::path::PathBuf>,
) -> Result<(String, KeySource), String> {
    if let Some(k) = flag
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .or_else(|| FLAG_KEY.get().cloned())
        .filter(|k| !k.trim().is_empty())
    {
        return Ok((k.trim().to_string(), KeySource::Flag));
    }
    for var in ["BRAVE_API_KEY", "BRAVE_SEARCH_API_KEY"] {
        if let Some(k) = env(var)
            && !k.trim().is_empty()
        {
            return Ok((k.trim().to_string(), KeySource::Env(var)));
        }
    }
    if let Some(p) = &file
        && let Some(k) = key_from_file(p).filter(|k| !k.trim().is_empty())
    {
        return Ok((k.trim().to_string(), KeySource::File(p.clone())));
    }
    Err(format!(
        "no Brave key: pass --brave-key, set $BRAVE_API_KEY, or put `key = \"…\"` under \
         `[brave]` in {}. Refusing at attach rather than at the first search, where it \
         would be a 401 that names none of these",
        file.map(|p| p.display().to_string())
            .unwrap_or_else(|| "~/.config/letibot/providers.toml".into())
    ))
}

/// Brave, attached.
pub struct Brave {
    key: String,
    from: KeySource,
    endpoint: String,
    agent: ureq::Agent,
    /// The budget for one ask, which is what the timeout sentence prints.
    timeout: Duration,
}

impl Brave {
    /// Attach, resolving the key. The error is the operator's to read.
    pub fn attach(flag_key: Option<&str>) -> Result<Brave, String> {
        let (key, from) = resolve_key(flag_key)?;
        Ok(Brave::with_key(key, from, ENDPOINT))
    }

    /// The pieces given outright - for a test against a local stand-in.
    pub fn with_key(key: String, from: KeySource, endpoint: &str) -> Brave {
        Brave::with_key_and_timeout(key, from, endpoint, BRAVE_TIMEOUT)
    }

    /// [`Brave::with_key`] with the budget given too. A stand-in that never answers cannot be
    /// made to hold a test for thirty seconds, and the retry is the behaviour under test.
    pub fn with_key_and_timeout(
        key: String,
        from: KeySource,
        endpoint: &str,
        timeout: Duration,
    ) -> Brave {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .build()
            .into();
        Brave {
            key,
            from,
            endpoint: endpoint.to_string(),
            agent,
            timeout,
        }
    }
}

impl SearchProvider for Brave {
    fn search(&self, query: &SearchQuery) -> Result<SearchResults, SearchError> {
        self.search_in(query, &SearchRange::default())
    }

    fn search_in(
        &self,
        query: &SearchQuery,
        range: &SearchRange,
    ) -> Result<SearchResults, SearchError> {
        let started = Instant::now();
        let result = self.fetch(query, range);
        emit_search_call(SOURCE_BRAVE, started, &result, None);
        result
    }

    fn describe(&self) -> String {
        format!("Brave Search, key from {}", self.from)
    }

    /// Brave's own `safesearch` parameter takes all three levels.
    fn supports_safesearch(&self) -> bool {
        true
    }
}

impl Brave {
    fn fetch(
        &self,
        query: &SearchQuery,
        range: &SearchRange,
    ) -> Result<SearchResults, SearchError> {
        // `site:` is Brave's own operator, and passing it through the query is what
        // the API documents. The tool has already clamped `max_results`.
        let q = match &query.site {
            Some(site) if !site.trim().is_empty() => {
                format!("{} site:{}", query.query, site.trim())
            }
            _ => query.query.clone(),
        };
        let count = query.max_results.clamp(1, 20).to_string();
        let since = range
            .since
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let until = range
            .until
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let freshness = match (since, until) {
            (Some(s), Some(u)) => Some(format!("{s}to{u}")),
            _ => None,
        };
        let mut notes = Vec::new();
        if freshness.is_none() && (since.is_some() || until.is_some()) {
            notes.push(
                "Brave Search cannot apply an open-ended since/until bound; its freshness \
                 filter was not set"
                    .to_string(),
            );
        }
        // The request is built per attempt rather than once: `.call()` consumes it, and the
        // retry has to ask again with the same query, not with a used builder.
        let send = || {
            let mut req = self
                .agent
                .get(&self.endpoint)
                .query("q", &q)
                .query("count", &count);
            if let Some(freshness) = &freshness {
                req = req.query("freshness", freshness);
            }
            if let Some(level) = query.safesearch {
                req = req.query("safesearch", level.as_str());
            }
            req.header("Accept", "application/json")
                .header("X-Subscription-Token", &self.key)
                .call()
        };
        let mut attempts = 0usize;
        let resp = loop {
            attempts += 1;
            match send() {
                // A timeout is the one failure worth asking again about: it says Brave did not
                // answer in time, which says nothing about whether the second ask is in time.
                Err(ureq::Error::Timeout(_)) if attempts < BRAVE_ATTEMPTS => continue,
                other => break other,
            }
        };

        let mut resp = match resp {
            Ok(r) => r,
            // A status Brave chose is a refusal and carries its own sentence; a
            // connection that never happened is transport. Kept apart because the
            // first is a fact about the request and the second is not.
            Err(ureq::Error::StatusCode(code)) => {
                return Err(SearchError::Refused(match code {
                    401 | 403 => format!(
                        "Brave refused the key from {} ({code}). Check it at \
                         https://api-dashboard.search.brave.com/",
                        self.from
                    ),
                    429 => "Brave rate-limited this key (429). The free tier is one \
                            query per second; wait and ask again"
                        .to_string(),
                    other => format!("Brave answered {other}"),
                }));
            }
            Err(ureq::Error::Timeout(_)) => {
                // The retry is in the sentence: "timed out" alone reads as one slow call, and
                // the reader cannot tell whether anything was tried about it.
                return Err(SearchError::Transport(format!(
                    "Brave timed out after {}s ({attempts} attempt{}), no answer",
                    self.timeout.as_secs(),
                    if attempts == 1 { "" } else { "s" }
                )));
            }
            Err(e) => return Err(SearchError::Transport(e.to_string())),
        };

        let body: serde_json::Value = resp
            .body_mut()
            .read_json()
            .map_err(|e| SearchError::Transport(format!("Brave's answer did not parse: {e}")))?;

        // Only `web.results`. Brave also returns `query.altered`, discussions,
        // FAQ and infobox blocks; folding those in would report as a search hit a
        // thing that was never a search hit.
        let results = body
            .get("web")
            .and_then(|w| w.get("results"))
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default();
        let considered = results.len();
        let hits: Vec<SearchHit> = results
            .iter()
            .filter_map(|r| {
                let url = r.get("url").and_then(|v| v.as_str())?.to_string();
                // A hit with no URL is not reportable - `SearchHit::url` is not
                // optional, and `web.rs` says why.
                if url.is_empty() {
                    return None;
                }
                Some(SearchHit {
                    title: text_of(r.get("title")),
                    url,
                    snippet: text_of(r.get("description")),
                    source: SOURCE_BRAVE.into(),
                })
            })
            .take(query.max_results)
            .collect();

        // Brave says when it searched for something else. The tool renders it; the
        // point is that a silently rewritten query is a rewritten query.
        let rewritten = body
            .get("query")
            .and_then(|q| q.get("altered"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty() && s != &q);

        Ok(SearchResults {
            hits,
            considered,
            provider: "Brave Search".into(),
            rewritten_query: rewritten,
            notes,
        })
    }
}

/// Brave's snippets carry `<strong>` around the matched terms. They are prompt
/// bytes in a tool result, not markup anybody renders, so they come out.
pub(crate) fn text_of(v: Option<&serde_json::Value>) -> String {
    let raw = v.and_then(|v| v.as_str()).unwrap_or("");
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for c in raw.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_refused_by_naming_all_three_places() {
        // No variable set and a providers file that is not there - handed in, not arranged in
        // the process environment (see `resolve_key_from`).
        let nowhere = std::env::temp_dir()
            .join("letibot-no-brave")
            .join("letibot")
            .join("providers.toml");
        let e =
            resolve_key_from(None, |_| None, Some(nowhere.clone())).expect_err("no key anywhere");
        assert!(e.contains("--brave-key"), "{e}");
        assert!(e.contains("BRAVE_API_KEY"), "{e}");
        assert!(e.contains("providers.toml"), "{e}");
        // The flag wins, and says so.
        let (k, from) = resolve_key_from(
            Some("from-the-flag"),
            |_| Some("from-env".into()),
            Some(nowhere),
        )
        .unwrap();
        assert_eq!(k, "from-the-flag");
        assert_eq!(from, KeySource::Flag);
    }

    #[test]
    fn the_file_is_read_only_under_its_own_section() {
        let dir = std::env::temp_dir().join(format!("letibot-brave-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("letibot")).unwrap();
        let f = dir.join("letibot").join("providers.toml");
        std::fs::write(
            &f,
            "[deepseek]\nkey = \"not-this-one\"\n\n[brave]\nkey = \"BSA-xyz\"\n",
        )
        .unwrap();
        assert_eq!(key_from_file(&f).as_deref(), Some("BSA-xyz"));
        // No `[brave]` section at all is a miss, not the first key in the file.
        std::fs::write(&f, "[deepseek]\nkey = \"nope\"\n").unwrap();
        assert_eq!(key_from_file(&f), None);
        // The section as it ships: a header and a commented placeholder. Reading
        // that would attach a garbage credential, so the answer is still None and
        // the operator still gets the refusal that names all three places.
        std::fs::write(&f, "[brave]\n# key = \"BSA-...\"\n").unwrap();
        assert_eq!(key_from_file(&f), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn brave_markup_never_reaches_the_model() {
        let v = serde_json::json!("the <strong>rust</strong> book");
        assert_eq!(text_of(Some(&v)), "the rust book");
        assert_eq!(text_of(None), "");
    }
}

#[cfg(test)]
mod reference_tests {
    use letibot_config_ref::files::PROVIDERS;

    use super::*;

    /// `[brave]` lists `key` only, and that key is read.
    #[test]
    fn the_brave_table_is_read() {
        let t = PROVIDERS.table("brave").unwrap();
        assert_eq!(t.keys.len(), 1);
        let d = std::env::temp_dir().join(format!("letibot-braveref-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("providers.toml");
        std::fs::write(&f, format!("[brave]\nkey = {}\n", t.keys[0].example)).unwrap();
        assert_eq!(key_from_file(&f).as_deref(), Some("probe"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
