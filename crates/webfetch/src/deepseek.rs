//! DeepSeek's Fetch API as a fallback behind `web_fetch`, and the composer that puts it after
//! curl. The key comes through the provider's own reader; the call is one metric row, priced at
//! the API's $0.75 per 1000 successful fetches ($750 micros each), never billed on failure.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use letibot_tools::builtins::external::web::{FetchError, FetchRequest, FetchedPage, Fetcher};

use super::CurlFetcher;
use super::solver::SolverFetcher;

/// DeepSeek's Fetch API endpoint.
pub const DEEPSEEK_ENDPOINT: &str = "https://api.deepseek.com/v1/tools/fetch";

const SERVICE: &str = "deepseek fetch";
const MAX_URL_CHARS: usize = 8192;
const ATTEMPTS: usize = 3;
const RETRYABLE: [u16; 4] = [408, 429, 500, 504];
const BACKOFF_MS: [u64; 2] = [200, 800];
/// $0.75 per 1000 successful fetches, in micros of a dollar.
const COST_MICROS_USD: u64 = 750;

/// Which path `web_fetch` prefers, and whether curl failures may fall back to DeepSeek's API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebFetchPolicy {
    pub fallback: bool,
    pub prefer_deepseek: bool,
}

impl Default for WebFetchPolicy {
    fn default() -> Self {
        WebFetchPolicy {
            fallback: true,
            prefer_deepseek: false,
        }
    }
}

/// The DeepSeek key through the provider's own reader, with the environment handed in and
/// opencode's store left out so a test never reads the operator's real auth file. The key itself
/// is never worded.
pub fn resolve_deepseek_key_from(
    file: Option<&Path>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(String, String), String> {
    let creds = letibot_provider::keys::resolve_with(
        &letibot_provider::presets::DEEPSEEK,
        None,
        env,
        |_| None,
        file,
    )
    .map_err(|e| e.to_string())?;
    key_of(creds)
}

fn key_of(creds: letibot_provider::keys::Credentials) -> Result<(String, String), String> {
    if !creds.has_key() {
        return Err(format!("no key for `deepseek` ({})", creds.from));
    }
    Ok((creds.key, creds.from))
}

/// The endpoint a production attach uses, with a debug-only override so tests can point it at a
/// local stand-in; a release build always uses the real API.
fn endpoint_for_attach() -> String {
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("LETIBOT_DEEPSEEK_FETCH_URL") {
        let url = url.trim();
        if !url.is_empty() {
            return url.to_string();
        }
    }
    DEEPSEEK_ENDPOINT.to_string()
}

/// The DeepSeek Fetch API as a `Fetcher`.
pub struct DeepSeekFetcher {
    key: String,
    from: String,
    endpoint: String,
    agent: ureq::Agent,
    /// Whether this session has already told the operator the balance is empty. An empty balance
    /// does not fix itself between calls, so the first one says it and the rest are short.
    said_balance: AtomicBool,
}

impl DeepSeekFetcher {
    /// Attach from the operator's providers.toml / keys, or refuse with the reader's sentence.
    /// This is the provider's full reader (environment, file, opencode's store).
    pub fn attach_from_provider() -> Result<DeepSeekFetcher, String> {
        let creds =
            letibot_provider::keys::resolve(&letibot_provider::presets::DEEPSEEK, None, None)
                .map_err(|e| e.to_string())?;
        let (key, from) = key_of(creds)?;
        Ok(Self::with_key_and_from(key, from, &endpoint_for_attach()))
    }

    /// [`DeepSeekFetcher::attach_from_provider`] with the providers file named and opencode's
    /// store left out, for a test that must not read the box's real auth file.
    pub fn attach_from_file(file: Option<&Path>) -> Result<DeepSeekFetcher, String> {
        let (key, from) = resolve_deepseek_key_from(file, |var| std::env::var(var).ok())?;
        Ok(Self::with_key_and_from(key, from, &endpoint_for_attach()))
    }

    fn from_provider_with_env(
        file: Option<&Path>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<DeepSeekFetcher, String> {
        let (key, from) = resolve_deepseek_key_from(file, env)?;
        Ok(Self::with_key_and_from(key, from, &endpoint_for_attach()))
    }

    /// A test-only door: the endpoint is a local stand-in, and the key is the test's own string.
    pub fn for_test(key: &str, endpoint: &str) -> DeepSeekFetcher {
        Self::with_key_and_from(key, "test key", endpoint)
    }

    fn with_key_and_from(
        key: impl Into<String>,
        from: impl Into<String>,
        endpoint: &str,
    ) -> DeepSeekFetcher {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(super::TIMEOUT))
            .build()
            .into();
        DeepSeekFetcher {
            key: key.into(),
            from: from.into(),
            endpoint: endpoint.to_string(),
            agent,
            said_balance: AtomicBool::new(false),
        }
    }

    fn parse_success(&self, request: &FetchRequest, text: &str) -> Result<FetchedPage, FetchError> {
        let v: serde_json::Value = serde_json::from_str(text)
            .map_err(|e| FetchError::Transport(format!("{SERVICE} answer did not parse: {e}")))?;
        let content = v
            .get("content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if content.trim().is_empty() {
            return Err(FetchError::Transport(format!(
                "{SERVICE} answered 200 with no readable content"
            )));
        }
        Ok(FetchedPage {
            final_url: request.url.clone(),
            status: 200,
            content_type: "text/markdown".into(),
            body: content.to_string(),
            bytes: content.len(),
            truncated: false,
            notes: vec!["via deepseek fetch".into()],
        })
    }

    fn error_message(&self, status: u16, text: &str) -> String {
        let from_body = serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .map(str::to_string)
            });
        let fallback = match status {
            400 => "invalid request",
            401 => "invalid key",
            402 => "insufficient balance",
            403 => "policy refused",
            404 => "no usable content",
            408 => "request timeout",
            429 => "rate limited",
            500 => "server error",
            504 => "gateway timeout",
            _ => "error",
        };
        let message = from_body.unwrap_or_else(|| fallback.to_string());
        if status == 402 {
            // The notice is said once per session: an empty balance is not a per-page fact, and
            // a fetch loop that repeats it buries the page it is failing on.
            return if self.said_balance.swap(true, Ordering::Relaxed) {
                "DeepSeek answered 402 again; the balance notice was given earlier this session"
                    .to_string()
            } else {
                format!(
                    "DeepSeek balance is empty (402): {message}. Top up before retrying; this \
                     notice is given once per session."
                )
            };
        }
        match status {
            401 => format!("invalid key from {}: {message}", self.from),
            403 => format!("policy refused: {message}"),
            404 => {
                if message.to_lowercase().contains("no usable content") {
                    message
                } else {
                    format!("no usable content: {message}")
                }
            }
            _ => message,
        }
    }
}

fn record_metric(began: Instant, outcome: &str, status: Option<u16>, cost_micros: Option<u64>) {
    if !letibot_metrics::enabled() {
        return;
    }
    let event = letibot_metrics::Event::new(letibot_metrics::kind::WEB_FETCH_FALLBACK)
        .dur(began.elapsed().as_millis() as u64)
        .name("deepseek")
        .outcome(outcome)
        .n1(1)
        .attr_opt("status", status)
        .attr_opt("cost_micros_usd", cost_micros);
    event.emit();
}

impl Fetcher for DeepSeekFetcher {
    fn fetch(&self, request: &FetchRequest) -> Result<FetchedPage, FetchError> {
        if request.url.chars().count() > MAX_URL_CHARS {
            return Err(FetchError::Refused(format!(
                "the address is longer than DeepSeek's {MAX_URL_CHARS}-character limit"
            )));
        }
        super::parse_url(&request.url).map_err(FetchError::Refused)?;

        let began = Instant::now();
        let body = serde_json::json!({ "url": request.url }).to_string();
        let mut attempt = 0usize;
        loop {
            let res = self
                .agent
                .post(&self.endpoint)
                .header("Authorization", &format!("Bearer {}", self.key))
                .header("Content-Type", "application/json")
                .header("Accept", "application/json")
                .send(body.as_bytes());
            let resp = match res {
                Ok(r) => r,
                Err(e) => {
                    record_metric(began, "failed", None, None);
                    return Err(FetchError::Transport(format!("{SERVICE}: {e}")));
                }
            };
            let status = resp.status().as_u16();
            let text = resp.into_body().read_to_string().unwrap_or_default();
            if RETRYABLE.contains(&status) && attempt + 1 < ATTEMPTS {
                std::thread::sleep(Duration::from_millis(
                    BACKOFF_MS[attempt.min(BACKOFF_MS.len() - 1)],
                ));
                attempt += 1;
                continue;
            }
            if status == 200 {
                return match self.parse_success(request, &text) {
                    Ok(page) => {
                        record_metric(began, "ok", Some(status), Some(COST_MICROS_USD));
                        Ok(page)
                    }
                    Err(e) => {
                        record_metric(began, "failed", Some(status), None);
                        Err(e)
                    }
                };
            }
            let message = self.error_message(status, &text);
            record_metric(began, "failed", Some(status), None);
            return Err(FetchError::Api {
                service: SERVICE.into(),
                code: status,
                message,
            });
        }
    }

    fn describe(&self) -> String {
        format!(
            "DeepSeek Fetch API (reader mode to markdown), key from {}",
            self.from
        )
    }
}

/// A primary fetcher with an optional fallback, tried only for the failures a page fetch treats
/// as a failed fetch: transport/TLS/timeout, 403/408/429/5xx, a bot wall, or no readable text.
pub struct FallbackFetcher {
    primary: Arc<dyn Fetcher>,
    primary_name: &'static str,
    fallback: Option<Arc<dyn Fetcher>>,
    fallback_name: &'static str,
    missing_key: Option<String>,
    said_missing_key: AtomicBool,
}

impl FallbackFetcher {
    pub fn new(
        primary: Arc<dyn Fetcher>,
        primary_name: &'static str,
        fallback: Option<Arc<dyn Fetcher>>,
        fallback_name: &'static str,
    ) -> FallbackFetcher {
        FallbackFetcher {
            primary,
            primary_name,
            fallback,
            fallback_name,
            missing_key: None,
            said_missing_key: AtomicBool::new(false),
        }
    }

    /// The one-time sentence for a fallback that wanted a key and did not find one.
    pub fn with_missing_key_note(mut self, note: impl Into<String>) -> FallbackFetcher {
        self.missing_key = Some(note.into());
        self
    }
}

fn should_fallback(result: &Result<FetchedPage, FetchError>) -> bool {
    match result {
        Err(FetchError::Transport(_)) => true,
        // A bot check is the reader being refused, not the page: the other path fetches from a
        // different box, which is exactly what a check on this one cannot see.
        Err(FetchError::BotCheck { .. }) => true,
        Err(FetchError::Status { code, .. }) => {
            matches!(*code, 403 | 408 | 429) || (500..=599).contains(code)
        }
        // For `prefer = "deepseek"`: an API outage earns curl, but a permanent 404 does not.
        Err(FetchError::Api { code, .. }) => RETRYABLE.contains(code) || *code == 403,
        Ok(page) => page.body.trim().is_empty() || bot_wall(page),
        _ => false,
    }
}

/// A 200 whose body is the challenge page rather than the content. Also the solver's trigger: a
/// site that answers 200 to a bot and shows it a challenge is refused just as surely as a 403.
pub(crate) fn bot_wall(page: &FetchedPage) -> bool {
    if !page.content_type.to_lowercase().contains("html") {
        return false;
    }
    let body = page.body.to_lowercase();
    [
        "just a moment...",
        "enable javascript and cookies to continue",
        "checking your browser before accessing",
        "cf-chl-",
        "__cf_chl",
        "attention required! | cloudflare",
        "verify you are human",
        "are you a robot",
        "ddos protection by",
    ]
    .iter()
    .any(|marker| body.contains(marker))
}

fn named_failure(name: &str, why: &str) -> String {
    if why.starts_with(name) {
        why.to_string()
    } else {
        format!("{name} failed: {why}")
    }
}

fn failure_reason(name: &str, result: &Result<FetchedPage, FetchError>) -> String {
    match result {
        Err(FetchError::Transport(e)) => named_failure(name, e),
        Err(FetchError::Status { code, url }) => format!("{name}: {url} answered {code}"),
        Err(FetchError::Api {
            service,
            code,
            message,
        }) => format!("{service} answered {code}: {message}"),
        Err(FetchError::BotCheck {
            code,
            url,
            provider,
            hint,
        }) => match hint {
            Some(hint) => format!(
                "{name}: {url} blocked automated reads with a bot check ({provider}, {code}) - {hint}"
            ),
            None => format!(
                "{name}: {url} blocked automated reads with a bot check ({provider}, {code})"
            ),
        },
        Err(FetchError::Refused(why)) => format!("{name} refused: {why}"),
        Err(FetchError::Both { first, second }) => format!("{name}: {first}; {second}"),
        Err(FetchError::NotAttached(na)) => format!("{name}: {}", na.why()),
        Ok(page) if page.body.trim().is_empty() => format!("{name} returned no readable text"),
        Ok(_) => format!("{name} returned a bot wall"),
    }
}

impl Fetcher for FallbackFetcher {
    fn fetch(&self, request: &FetchRequest) -> Result<FetchedPage, FetchError> {
        let first = self.primary.fetch(request);
        if !should_fallback(&first) {
            return first;
        }
        if let Some(fallback) = &self.fallback {
            return match fallback.fetch(request) {
                Ok(mut page) => {
                    let why = failure_reason(self.primary_name, &first);
                    page.notes.insert(
                        0,
                        format!(
                            "{} answered after {} failed: {why}",
                            self.fallback_name, self.primary_name
                        ),
                    );
                    Ok(page)
                }
                Err(second) => {
                    let first_why = failure_reason(self.primary_name, &first);
                    let second_why = failure_reason(self.fallback_name, &Err(second));
                    Err(FetchError::Both {
                        first: first_why,
                        second: second_why,
                    })
                }
            };
        }
        if let Some(note) = &self.missing_key
            && !self.said_missing_key.swap(true, Ordering::Relaxed)
        {
            return match first {
                Ok(mut page) => {
                    page.notes.push(note.clone());
                    Ok(page)
                }
                Err(e) => {
                    let why = failure_reason(self.primary_name, &Err(e));
                    Err(FetchError::Transport(format!("{why}; {note}")))
                }
            };
        }
        first
    }

    fn describe(&self) -> String {
        match (&self.fallback, &self.missing_key) {
            (Some(f), _) => format!(
                "{}; fallback to {} ({})",
                self.primary.describe(),
                self.fallback_name,
                f.describe()
            ),
            (None, Some(note)) => format!("{}; {note}", self.primary.describe()),
            _ => self.primary.describe(),
        }
    }
}

/// Put a DeepSeek fetcher on the side `policy` asks for. `fallback = "off"` with curl preferred
/// is the plain curl fetcher, so nothing changes for a box that declined the fallback.
pub fn compose(
    curl: Arc<dyn Fetcher>,
    deepseek: Option<Arc<dyn Fetcher>>,
    missing_key_note: Option<String>,
    policy: WebFetchPolicy,
) -> Arc<dyn Fetcher> {
    if policy.prefer_deepseek {
        if let Some(ds) = deepseek {
            return Arc::new(FallbackFetcher::new(
                ds,
                "deepseek fetch",
                Some(curl),
                "curl",
            ));
        }
        let mut f = FallbackFetcher::new(curl, "curl", None, "deepseek fetch");
        if let Some(note) = missing_key_note {
            f = f.with_missing_key_note(note);
        }
        return Arc::new(f);
    }
    if policy.fallback {
        return match deepseek {
            Some(ds) => Arc::new(FallbackFetcher::new(
                curl,
                "curl",
                Some(ds),
                "deepseek fetch",
            )),
            None => {
                let mut f = FallbackFetcher::new(curl, "curl", None, "deepseek fetch");
                if let Some(note) = missing_key_note {
                    f = f.with_missing_key_note(note);
                }
                Arc::new(f)
            }
        };
    }
    curl
}

fn compose_attached(
    curl: CurlFetcher,
    policy: WebFetchPolicy,
    resolved: Result<DeepSeekFetcher, String>,
    solver: Option<SolverFetcher>,
) -> Arc<dyn Fetcher> {
    // The solver goes between curl and the fallback: a bot check earns the operator's own
    // headless browser before it earns a paid API call, and with no solver this is the same
    // `Arc` it was.
    let curl: Arc<dyn Fetcher> = match solver {
        Some(solver) => solver.wrap(Arc::new(curl)),
        None => Arc::new(curl),
    };
    if !policy.prefer_deepseek && !policy.fallback {
        return curl;
    }
    let (deepseek, missing_key) = match resolved {
        Ok(ds) => (Some(Arc::new(ds) as Arc<dyn Fetcher>), None),
        Err(why) => {
            let note = if policy.prefer_deepseek {
                format!("deepseek fetch is off: {why}")
            } else {
                format!("deepseek fetch fallback is off: {why}")
            };
            (None, Some(note))
        }
    };
    compose(curl, deepseek, missing_key, policy)
}

/// [`attach`] with the providers file and environment handed in and opencode's store left out,
/// so a test never reads the box's real auth files or key variables.
pub fn attach_with(
    curl: CurlFetcher,
    policy: WebFetchPolicy,
    providers_file: Option<&Path>,
    env: impl Fn(&str) -> Option<String>,
) -> Arc<dyn Fetcher> {
    let resolved = if policy.prefer_deepseek || policy.fallback {
        DeepSeekFetcher::from_provider_with_env(providers_file, env)
    } else {
        Err("fallback is off".into())
    };
    compose_attached(curl, policy, resolved, None)
}

/// Attach the curl fetcher with the DeepSeek fallback `policy` asks for. A missing key leaves
/// curl alone and says so once; the fallback call rides inside the same `web_fetch` gate.
pub fn attach(curl: CurlFetcher, policy: WebFetchPolicy) -> Arc<dyn Fetcher> {
    attach_with_solver(curl, policy, None)
}

/// [`attach`] with the challenge solver behind curl, tried only when a site answers a bot check.
/// `solver = None` is [`attach`] in every respect.
pub fn attach_with_solver(
    curl: CurlFetcher,
    policy: WebFetchPolicy,
    solver: Option<SolverFetcher>,
) -> Arc<dyn Fetcher> {
    let resolved = if policy.prefer_deepseek || policy.fallback {
        DeepSeekFetcher::attach_from_provider()
    } else {
        Err("fallback is off".into())
    };
    compose_attached(curl, policy, resolved, solver)
}
