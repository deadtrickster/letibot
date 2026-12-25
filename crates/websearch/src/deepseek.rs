//! DeepSeek Search behind the same seam as Brave: POST JSON, Bearer key, one `results` array.
//! The key is the model provider's DeepSeek key, resolved by `letibot-provider`'s reader.

use std::time::{Duration, Instant};

use letibot_tools::builtins::external::web::{
    SafeSearch, SearchError, SearchHit, SearchProvider, SearchQuery, SearchRange, SearchResults,
    strict_unsupported,
};

use crate::{DEEPSEEK_COST_MICROS_USD, SOURCE_DEEPSEEK, TIMEOUT, emit_search_call, text_of};

/// DeepSeek's web-search endpoint. <https://api-docs.deepseek.com/api/search/>
pub const DEEPSEEK_ENDPOINT: &str = "https://api.deepseek.com/v1/tools/search";

/// One retry after this long when a retryable status (408/429/500/504) answers.
const RETRY_DELAY: Duration = Duration::from_millis(100);

/// DeepSeek Search, attached.
pub struct DeepSeek {
    key: String,
    /// Where the key was found, for the disclosure. Never the key itself.
    from: String,
    endpoint: String,
    agent: ureq::Agent,
    /// Whether the empty-balance notice has been given. One attached provider is one session, and
    /// an empty balance does not refill between queries, so the sentence is said once rather than
    /// on every search that fails for it.
    said_balance: std::sync::atomic::AtomicBool,
}

impl DeepSeek {
    /// Attach with the key the provider door resolves: `$DEEPSEEK_API_KEY`, `[deepseek] key`
    /// or `[provider.deepseek] key` in providers.toml, or opencode's store.
    pub fn attach() -> Result<DeepSeek, String> {
        let (key, from) = Self::resolve_key()?;
        Ok(DeepSeek::with_key(key, from, DEEPSEEK_ENDPOINT))
    }

    /// The key and where it came from, through the model provider's own reader.
    pub fn resolve_key() -> Result<(String, String), String> {
        let c = letibot_provider::keys::resolve(&letibot_provider::presets::DEEPSEEK, None, None)
            .map_err(|e| format!("no DeepSeek key: {e}"))?;
        let key = c.key.trim().to_string();
        if key.is_empty() {
            return Err(format!(
                "no DeepSeek key: `{}` resolved an empty key",
                c.from
            ));
        }
        Ok((key, c.from))
    }

    /// The pieces given outright - for a test against a local stand-in.
    pub fn with_key(key: String, from: String, endpoint: &str) -> DeepSeek {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            // Non-2xx bodies carry the OpenAI-style `error.message` this crate reports.
            .http_status_as_error(false)
            .timeout_global(Some(TIMEOUT))
            .build()
            .into();
        DeepSeek {
            key,
            from,
            endpoint: endpoint.to_string(),
            agent,
            said_balance: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The refusal sentence for a status DeepSeek chose. Every one is said each time it happens
    /// except the empty balance, which is said once per session: a balance is a fact about the
    /// account and not about the query, and repeating it turns the query's own failure into noise.
    fn status_error(&self, code: u16, detail: Option<&str>) -> SearchError {
        if code == 402
            && self
                .said_balance
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return SearchError::Refused(
                "DeepSeek answered 402 again; the balance notice was given earlier this session"
                    .to_string(),
            );
        }
        status_error(code, &self.from, detail)
    }

    fn query_text(&self, query: &SearchQuery, range: &SearchRange) -> String {
        // The caller's text is sent verbatim; only the tool's own narrowing arguments add
        // operators. `site:` and `after:`/`before:` are DeepSeek's documented operators.
        let mut q = query.query.clone();
        if let Some(site) = query
            .site
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            q.push_str(" site:");
            q.push_str(site);
        }
        if let Some(since) = range
            .since
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            q.push_str(" after:");
            q.push_str(since);
        }
        if let Some(until) = range
            .until
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            q.push_str(" before:");
            q.push_str(until);
        }
        q
    }

    fn perform(
        &self,
        query: &SearchQuery,
        range: &SearchRange,
    ) -> Result<(SearchResults, Option<u64>), SearchError> {
        let q = self.query_text(query, range);
        let count = query.max_results.clamp(1, 50);
        let body = serde_json::json!({ "query": q, "count": count });
        let started = Instant::now();
        let deadline = started + TIMEOUT;

        let mut attempt = 0;
        loop {
            let resp = self
                .agent
                .post(&self.endpoint)
                .header("Authorization", &format!("Bearer {}", self.key))
                .header("Content-Type", "application/json")
                .header("Accept", "application/json")
                .send_json(&body);
            let mut resp = match resp {
                Ok(r) => r,
                Err(e) => return Err(transport_error(e)),
            };
            let status = resp.status().as_u16();
            if status != 200 {
                let detail = resp
                    .body_mut()
                    .read_json::<serde_json::Value>()
                    .ok()
                    .and_then(|v| {
                        v.pointer("/error/message")
                            .and_then(|m| m.as_str())
                            .map(|s| s.replace(['\n', '\r'], " "))
                    })
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let err = self.status_error(status, detail.as_deref());
                if attempt == 0 && retryable_status(status) {
                    let now = Instant::now();
                    if now < deadline {
                        let wait = deadline.saturating_duration_since(now).min(RETRY_DELAY);
                        std::thread::sleep(wait);
                        attempt += 1;
                        continue;
                    }
                }
                return Err(err);
            }

            let body: serde_json::Value = resp.body_mut().read_json().map_err(|e| {
                SearchError::Transport(format!("DeepSeek's answer did not parse: {e}"))
            })?;
            let results = body
                .get("results")
                .and_then(|r| r.as_array())
                .cloned()
                .unwrap_or_default();
            let considered = results.len();
            let hits: Vec<SearchHit> = results
                .iter()
                .filter_map(|r| {
                    let url = r.get("url").and_then(|v| v.as_str())?.trim().to_string();
                    if url.is_empty() {
                        return None;
                    }
                    let snippet = text_of(r.get("snippet"));
                    let snippet = if snippet.is_empty() {
                        text_of(r.get("summary"))
                    } else {
                        snippet
                    };
                    Some(SearchHit {
                        title: text_of(r.get("title")),
                        url,
                        snippet,
                        source: SOURCE_DEEPSEEK.into(),
                    })
                })
                .take(query.max_results)
                .collect();
            // Billed only on HTTP 200 with a non-empty results array: $0.75 / 1000 calls.
            let cost = (considered > 0).then_some(DEEPSEEK_COST_MICROS_USD);
            return Ok((
                SearchResults {
                    hits,
                    considered,
                    provider: "DeepSeek Search".into(),
                    rewritten_query: None,
                    notes: Vec::new(),
                },
                cost,
            ));
        }
    }
}

impl SearchProvider for DeepSeek {
    fn search(&self, query: &SearchQuery) -> Result<SearchResults, SearchError> {
        self.search_in(query, &SearchRange::default())
    }

    fn search_in(
        &self,
        query: &SearchQuery,
        range: &SearchRange,
    ) -> Result<SearchResults, SearchError> {
        // DeepSeek Search has no safe-search field, so a strict query is refused here
        // rather than answered unfiltered.
        if query.safesearch == Some(SafeSearch::Strict) {
            return Err(strict_unsupported("DeepSeek Search"));
        }
        let started = Instant::now();
        let outcome = self.perform(query, range);
        let (result, cost) = match outcome {
            Ok((r, cost)) => (Ok(r), cost),
            Err(e) => (Err(e), None),
        };
        emit_search_call(SOURCE_DEEPSEEK, started, &result, cost);
        result
    }

    fn describe(&self) -> String {
        format!("DeepSeek Search, key from {}", self.from)
    }
}

fn retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 504)
}

fn status_error(code: u16, from: &str, detail: Option<&str>) -> SearchError {
    let tail = detail.map(|d| format!(": {d}")).unwrap_or_default();
    let msg = match code {
        401 | 403 => format!(
            "DeepSeek refused the key from {from} ({code}). Check $DEEPSEEK_API_KEY or \
             `key = \"…\"` under `[deepseek]` in providers.toml{tail}"
        ),
        402 => format!(
            "DeepSeek account has insufficient balance ({code}); top up before retrying{tail}"
        ),
        400 => format!("DeepSeek refused this request ({code}){tail}"),
        429 => format!("DeepSeek rate-limited this key ({code}); wait and ask again{tail}"),
        408 => format!("DeepSeek timed out reading the request ({code}){tail}"),
        500 => format!("DeepSeek had an internal error ({code}){tail}"),
        504 => format!("DeepSeek's downstream timed out ({code}){tail}"),
        other => format!("DeepSeek answered {other}{tail}"),
    };
    SearchError::Refused(msg)
}

fn transport_error(e: ureq::Error) -> SearchError {
    match e {
        ureq::Error::Timeout(_) => {
            SearchError::Transport(format!("DeepSeek did not answer in {}s", TIMEOUT.as_secs()))
        }
        other => SearchError::Transport(format!("DeepSeek request failed: {other}")),
    }
}
