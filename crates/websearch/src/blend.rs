//! One `web_search` over Brave and DeepSeek: both in parallel, or the second only on failure.
//! URLs are normalised for dedupe, overlaps rank first, and each hit says its source(s).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_tools::builtins::external::web::{
    SafeSearch, SearchError, SearchHit, SearchProvider, SearchQuery, SearchRange, SearchResults,
};

use crate::{BRAVE_ATTEMPTS, BRAVE_TIMEOUT, Brave, DeepSeek, SOURCE_BOTH, TIMEOUT};

/// A search source `web_search` can attach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Brave,
    DeepSeek,
}

impl Source {
    pub fn as_str(&self) -> &'static str {
        match self {
            Source::Brave => "brave",
            Source::DeepSeek => "deepseek",
        }
    }

    pub fn parse(s: &str) -> Result<Source, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "brave" => Ok(Source::Brave),
            "deepseek" => Ok(Source::DeepSeek),
            other => Err(format!(
                "`{other}` is not a search source; there are `brave` and `deepseek`"
            )),
        }
    }
}

/// How two or more configured sources are used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Query every available source in parallel and merge.
    Blend,
    /// Ask the next source only when the previous failed or returned nothing.
    Fallback,
}

impl Mode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::Blend => "blend",
            Mode::Fallback => "fallback",
        }
    }

    pub fn parse(s: &str) -> Result<Mode, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "blend" => Ok(Mode::Blend),
            "fallback" => Ok(Mode::Fallback),
            other => Err(format!(
                "`{other}` is not a search mode; there are `blend` and `fallback`"
            )),
        }
    }
}

/// `[web_search]` in leticode.toml, resolved: source order is tiebreak priority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchConfig {
    pub sources: Vec<Source>,
    pub mode: Mode,
}

impl Default for SearchConfig {
    fn default() -> Self {
        SearchConfig {
            sources: vec![Source::Brave, Source::DeepSeek],
            mode: Mode::Blend,
        }
    }
}

/// The sources one query may use, and those dropped from it.
struct ActiveSources {
    kept: Vec<(Source, Arc<dyn SearchProvider>)>,
    dropped: Vec<Source>,
}

/// The blend deadline. Brave's own budget is longer than the general one and a timeout is asked
/// twice, so a router holding Brave waits out both asks: cutting Brave off at the old 15s turned
/// a source that answers on its second attempt into a source that "timed out", which is a
/// failure this box caused and reported as Brave's.
fn budget_for(sources: &[(Source, Arc<dyn SearchProvider>)]) -> Duration {
    if sources.iter().any(|(s, _)| *s == Source::Brave) {
        BRAVE_TIMEOUT * BRAVE_ATTEMPTS as u32
    } else {
        TIMEOUT
    }
}

/// Brave and/or DeepSeek behind one `SearchProvider`.
pub struct Router {
    sources: Vec<(Source, Arc<dyn SearchProvider>)>,
    mode: Mode,
    timeout: Duration,
}

impl Router {
    pub fn new(sources: Vec<(Source, Arc<dyn SearchProvider>)>, mode: Mode) -> Router {
        Router {
            timeout: budget_for(&sources),
            sources,
            mode,
        }
    }

    /// The overall deadline for one search, tests mostly.
    pub fn with_timeout(mut self, timeout: Duration) -> Router {
        self.timeout = timeout;
        self
    }

    /// The sources this query may use. At `strict`, a provider with no native
    /// safe-search option is dropped, never left to answer unfiltered.
    fn sources_for(&self, query: &SearchQuery) -> Result<ActiveSources, SearchError> {
        if query.safesearch != Some(SafeSearch::Strict) {
            return Ok(ActiveSources {
                kept: self.sources.clone(),
                dropped: Vec::new(),
            });
        }
        let (kept, dropped): (Vec<_>, Vec<_>) = self
            .sources
            .iter()
            .cloned()
            .partition(|(_, p)| p.supports_safesearch());
        if kept.is_empty() {
            return Err(SearchError::Refused(format!(
                "strict safesearch dropped every configured source ({} has no safe-search option)",
                dropped
                    .iter()
                    .map(|(s, _)| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        Ok(ActiveSources {
            kept,
            dropped: dropped.iter().map(|(s, _)| *s).collect(),
        })
    }

    fn fallback(
        &self,
        sources: &[(Source, Arc<dyn SearchProvider>)],
        query: &SearchQuery,
        range: &SearchRange,
    ) -> Result<SearchResults, SearchError> {
        let mut failures: Vec<(Source, SearchError)> = Vec::new();
        let mut empties: Vec<Source> = Vec::new();
        let mut last_empty: Option<SearchResults> = None;
        for (i, (source, provider)) in sources.iter().enumerate() {
            let last = i + 1 == sources.len();
            match provider.search_in(query, range) {
                Ok(r) if !r.hits.is_empty() => {
                    let mut r = r;
                    if i > 0
                        && let Some(note) = fallback_note(&failures, &empties, *source)
                    {
                        r.notes.insert(0, note);
                    }
                    return Ok(r);
                }
                Ok(r) if last => {
                    let mut r = r;
                    if let Some(note) = fallback_note(&failures, &empties, *source) {
                        r.notes.insert(0, note);
                    }
                    return Ok(r);
                }
                Ok(r) => {
                    empties.push(*source);
                    last_empty = Some(r);
                }
                Err(e) if last => {
                    failures.push((*source, e));
                    if let Some(mut r) = last_empty.take() {
                        let note = format!(
                            "{} failed ({}); showing the earlier empty result",
                            source.as_str(),
                            err_line(&failures.last().unwrap().1)
                        );
                        r.notes.insert(0, note);
                        return Ok(r);
                    }
                    return Err(combine_errors(&failures));
                }
                Err(e) => failures.push((*source, e)),
            }
        }
        Err(SearchError::Transport("no search source".into()))
    }

    fn blend(
        &self,
        sources: &[(Source, Arc<dyn SearchProvider>)],
        query: &SearchQuery,
        range: &SearchRange,
    ) -> Result<SearchResults, SearchError> {
        let n = sources.len();
        let (tx, rx) = std::sync::mpsc::channel();
        let deadline = Instant::now() + self.timeout;
        for (i, (_, provider)) in sources.iter().enumerate() {
            let provider = provider.clone();
            let query = query.clone();
            let range = range.clone();
            let tx = tx.clone();
            std::thread::spawn(move || {
                let r = provider.search_in(&query, &range);
                let _ = tx.send((i, r));
            });
        }
        drop(tx);

        let mut got: Vec<Option<Result<SearchResults, SearchError>>> =
            (0..n).map(|_| None).collect();
        let mut received = 0;
        while received < n {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match rx.recv_timeout(deadline - now) {
                Ok((i, r)) => {
                    if got[i].is_none() {
                        got[i] = Some(r);
                        received += 1;
                    }
                }
                Err(_) => break,
            }
        }

        let mut successes: Vec<(usize, SearchResults)> = Vec::new();
        let mut failures: Vec<(Source, SearchError)> = Vec::new();
        for (i, slot) in got.into_iter().enumerate() {
            let source = sources[i].0;
            match slot {
                Some(Ok(r)) => successes.push((i, r)),
                Some(Err(e)) => failures.push((source, e)),
                None => failures.push((
                    source,
                    SearchError::Transport(format!(
                        "{} timed out after {}",
                        source.as_str(),
                        duration_words(self.timeout)
                    )),
                )),
            }
        }
        if successes.is_empty() {
            return Err(combine_errors(&failures));
        }

        let mut notes = Vec::new();
        for (_, r) in &successes {
            notes.extend(r.notes.clone());
        }
        if !failures.is_empty() {
            let bad: Vec<String> = failures
                .iter()
                .map(|(s, e)| format!("{}: {}", s.as_str(), err_line(e)))
                .collect();
            let ok: Vec<&str> = successes
                .iter()
                .map(|(i, _)| sources[*i].0.as_str())
                .collect();
            notes.insert(
                0,
                format!(
                    "{} failed ({}); showing results from {}",
                    failures
                        .iter()
                        .map(|(s, _)| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    bad.join("; "),
                    ok.join(", ")
                ),
            );
        }

        if successes.len() == 1 {
            let (_, mut r) = successes.pop().unwrap();
            r.notes = notes;
            return Ok(r);
        }

        let provider = successes
            .iter()
            .map(|(_, r)| r.provider.clone())
            .collect::<Vec<_>>()
            .join(" + ");
        let rewritten = successes
            .iter()
            .find_map(|(_, r)| r.rewritten_query.clone());
        let mut map: HashMap<String, Entry> = HashMap::new();
        let mut keys: Vec<String> = Vec::new();
        for (priority, (idx, results)) in successes.iter().enumerate() {
            let source = sources[*idx].0;
            for (rank, hit) in results.hits.iter().enumerate() {
                let key = normalise_url(&hit.url);
                if let Some(e) = map.get_mut(&key) {
                    e.found.push((priority, rank, source));
                } else {
                    let mut h = hit.clone();
                    h.source = source.as_str().into();
                    map.insert(
                        key.clone(),
                        Entry {
                            hit: h,
                            found: vec![(priority, rank, source)],
                        },
                    );
                    keys.push(key);
                }
            }
        }
        let mut overlaps = Vec::new();
        let mut singles = Vec::new();
        for key in keys {
            let Some(mut e) = map.remove(&key) else {
                continue;
            };
            let first = e.found[0].2;
            if e.found.iter().any(|(_, _, s)| *s != first) {
                e.hit.source = SOURCE_BOTH.into();
                overlaps.push(e);
            } else {
                e.hit.source = first.as_str().into();
                singles.push(e);
            }
        }
        let key_of = |e: &Entry| -> (usize, usize) {
            e.found.iter().map(|(p, r, _)| (*r, *p)).min().unwrap()
        };
        overlaps.sort_by_key(key_of);
        singles.sort_by_key(key_of);
        let merged: Vec<SearchHit> = overlaps.into_iter().chain(singles).map(|e| e.hit).collect();
        let considered = merged.len();
        let hits = merged.into_iter().take(query.max_results).collect();
        Ok(SearchResults {
            hits,
            considered,
            provider,
            rewritten_query: rewritten,
            notes,
        })
    }
}

impl SearchProvider for Router {
    fn search(&self, query: &SearchQuery) -> Result<SearchResults, SearchError> {
        self.search_in(query, &SearchRange::default())
    }

    fn search_in(
        &self,
        query: &SearchQuery,
        range: &SearchRange,
    ) -> Result<SearchResults, SearchError> {
        if self.sources.is_empty() {
            return Err(SearchError::Transport("no search source".into()));
        }
        let ActiveSources { kept, dropped } = self.sources_for(query)?;
        let result = if kept.len() == 1 {
            kept[0].1.search_in(query, range)
        } else {
            match self.mode {
                Mode::Blend => self.blend(&kept, query, range),
                Mode::Fallback => self.fallback(&kept, query, range),
            }
        };
        match result {
            Ok(mut r) => {
                if !dropped.is_empty() {
                    let names: Vec<&str> = dropped.iter().map(|s| s.as_str()).collect();
                    r.notes.insert(
                        0,
                        format!(
                            "strict safesearch dropped {}: it has no safe-search option",
                            names.join(", ")
                        ),
                    );
                }
                Ok(r)
            }
            Err(e) => Err(e),
        }
    }

    fn supports_safesearch(&self) -> bool {
        self.sources.iter().any(|(_, p)| p.supports_safesearch())
    }

    fn describe(&self) -> String {
        let names: Vec<String> = self
            .sources
            .iter()
            .map(|(s, p)| format!("{} ({})", p.describe(), s.as_str()))
            .collect();
        format!("{} [{}]", names.join(" + "), self.mode.as_str())
    }
}

struct Entry {
    hit: SearchHit,
    found: Vec<(usize, usize, Source)>,
}

/// Keep only the sources this config names, in its order; one source stays that provider.
pub fn assemble(
    config: &SearchConfig,
    available: Vec<(Source, Arc<dyn SearchProvider>)>,
) -> Result<Arc<dyn SearchProvider>, String> {
    let mut ordered: Vec<(Source, Arc<dyn SearchProvider>)> = Vec::new();
    let mut seen: Vec<Source> = Vec::new();
    for source in &config.sources {
        if seen.contains(source) {
            continue;
        }
        seen.push(*source);
        if let Some((_, p)) = available.iter().find(|(s, _)| s == source) {
            ordered.push((*source, p.clone()));
        }
    }
    match ordered.len() {
        0 => Err(format!(
            "no configured search source has a key ({})",
            seen.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        1 => Ok(ordered.pop().unwrap().1),
        _ => Ok(Arc::new(Router::new(ordered, config.mode))),
    }
}

/// Resolve the configured keys and attach the provider(s). The error names the missing keys.
pub fn attach(config: &SearchConfig) -> Result<Arc<dyn SearchProvider>, String> {
    let mut available = Vec::new();
    let mut reasons = Vec::new();
    let mut seen = Vec::new();
    for source in &config.sources {
        if seen.contains(source) {
            continue;
        }
        seen.push(*source);
        match source {
            Source::Brave => match Brave::attach(None) {
                Ok(b) => available.push((Source::Brave, Arc::new(b) as Arc<dyn SearchProvider>)),
                Err(e) => reasons.push(e),
            },
            Source::DeepSeek => match DeepSeek::attach() {
                Ok(d) => available.push((Source::DeepSeek, Arc::new(d) as Arc<dyn SearchProvider>)),
                Err(e) => reasons.push(e),
            },
        }
    }
    assemble(config, available).map_err(|why| {
        if reasons.is_empty() {
            why
        } else {
            format!("{why}: {}", reasons.join("; "))
        }
    })
}

/// Whether either search key resolves on this box, without exposing either key.
pub fn any_key_available() -> bool {
    Brave::attach(None).is_ok() || DeepSeek::attach().is_ok()
}

fn fallback_note(
    failures: &[(Source, SearchError)],
    empties: &[Source],
    current: Source,
) -> Option<String> {
    let mut parts = Vec::new();
    if !failures.is_empty() {
        parts.push(format!(
            "{} failed ({})",
            failures
                .iter()
                .map(|(s, _)| s.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            failures
                .iter()
                .map(|(_, e)| err_line(e))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    if !empties.is_empty() {
        parts.push(format!(
            "{} returned no results",
            empties
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "{}; fallback answered with {}",
        parts.join("; "),
        current.as_str()
    ))
}

fn combine_errors(failures: &[(Source, SearchError)]) -> SearchError {
    let all_refused = !failures.is_empty()
        && failures
            .iter()
            .all(|(_, e)| matches!(e, SearchError::Refused(_)));
    let msg = failures
        .iter()
        .map(|(s, e)| format!("{}: {}", s.as_str(), err_line(e)))
        .collect::<Vec<_>>()
        .join("; ");
    if all_refused {
        SearchError::Refused(msg)
    } else {
        SearchError::Transport(msg)
    }
}

fn err_line(e: &SearchError) -> String {
    let s = match e {
        SearchError::NotAttached(na) => na.why(),
        SearchError::Refused(m) | SearchError::Transport(m) => m.clone(),
    };
    s.replace(['\n', '\r'], " ")
}

fn duration_words(d: Duration) -> String {
    let ms = d.as_millis();
    if ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else {
        format!("{ms}ms")
    }
}

/// Comparison key: http/https alike, host lowercase, no trailing slash, no utm_*, no fragment.
fn normalise_url(raw: &str) -> String {
    let raw = raw.trim();
    let without_fragment = raw.split_once('#').map_or(raw, |(before, _)| before);
    let Some((scheme, rest)) = without_fragment.split_once("://") else {
        return without_fragment.to_ascii_lowercase();
    };
    let scheme = match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => "https".to_string(),
        other => other.to_string(),
    };
    let (host_path, query) = match rest.split_once('?') {
        Some((a, b)) => (a, Some(b)),
        None => (rest, None),
    };
    let (host, mut path) = match host_path.split_once('/') {
        Some((h, p)) => (h.to_ascii_lowercase(), format!("/{p}")),
        None => (host_path.to_ascii_lowercase(), String::new()),
    };
    while path.ends_with('/') {
        path.pop();
    }
    let mut kept: Vec<&str> = Vec::new();
    if let Some(q) = query {
        for pair in q.split('&') {
            let name = pair.split('=').next().unwrap_or("");
            if name.is_empty() || name.to_ascii_lowercase().starts_with("utm_") {
                continue;
            }
            kept.push(pair);
        }
    }
    let mut key = format!("{scheme}://{host}{path}");
    if !kept.is_empty() {
        key.push('?');
        key.push_str(&kept.join("&"));
    }
    key
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KeySource;

    // Neither constructor opens a socket; the endpoint is only remembered.
    fn brave() -> (Source, Arc<dyn SearchProvider>) {
        (
            Source::Brave,
            Arc::new(Brave::with_key(
                "BSA-test".into(),
                KeySource::Flag,
                "http://127.0.0.1:1/res/v1/web/search",
            )),
        )
    }

    fn deepseek() -> (Source, Arc<dyn SearchProvider>) {
        (
            Source::DeepSeek,
            Arc::new(DeepSeek::with_key(
                "sk-test".into(),
                "test key".to_string(),
                "http://127.0.0.1:1/v1/tools/search",
            )),
        )
    }

    /// A router holding Brave waits out both of its asks. Cutting it at the general deadline
    /// turned a source that answers on the second attempt into one reported as timed out.
    #[test]
    fn a_router_holding_brave_waits_out_both_asks() {
        let two_asks = BRAVE_TIMEOUT * BRAVE_ATTEMPTS as u32;
        assert_eq!(budget_for(&[brave()]), two_asks);
        assert_eq!(budget_for(&[deepseek(), brave()]), two_asks);
        assert_eq!(budget_for(&[deepseek()]), TIMEOUT);
        assert_eq!(budget_for(&[]), TIMEOUT);
    }
}
