//! The optional third fetch path: a challenge solver speaking the FlareSolverr API, sitting
//! behind curl and asked only when a site answered a bot check. Absent from the config nothing
//! here runs, and the fetch is the two-path one it was.
//!
//! The solver is the operator's own service (`[web_fetch] solver = "http://host:port/v1"`), and
//! it is the only path that lets a headless browser through a check the site is running against
//! automated readers. That is also why it is opt-in and why the target address is checked here
//! rather than trusted from the caller: the solver fetches from another box, so the private
//! address the primary refused would otherwise leave this one by a door with no policy on it.

use std::sync::Arc;
use std::time::Duration;

use letibot_tools::builtins::external::web::{
    FetchError, FetchRequest, FetchedPage, Fetcher, PageFormat,
};

use super::{parse_url, public_addrs, render_body};

/// What the solver adds on top of its own `maxTimeout` before this side gives up: the browser
/// start-up and the challenge round-trip are inside the solver's number, and its queue is not.
const SOLVER_SLACK: Duration = Duration::from_secs(15);

/// A challenge solver, attached. Held by [`BehindSolver`], which is what decides when it is
/// worth asking.
pub struct SolverFetcher {
    endpoint: String,
    timeout: Duration,
    agent: ureq::Agent,
    /// The public-address rule on the target URL. Off only for tests, whose stand-in lives on
    /// loopback - the one host the rule refuses. The solver's own address is never checked: it
    /// is the operator's box, and a FlareSolverr on 127.0.0.1 is the common case.
    check_hosts: bool,
}

impl SolverFetcher {
    /// Attach the solver at `endpoint`, e.g. `http://127.0.0.1:8191/v1`. A malformed address is
    /// refused here, at attach, rather than on the first page a bot check reaches.
    pub fn new(endpoint: &str, timeout: Duration) -> Result<SolverFetcher, String> {
        let endpoint = endpoint.trim().trim_end_matches('/');
        if endpoint.is_empty() {
            return Err("[web_fetch] solver is set to an empty string".into());
        }
        // The solver's own address is http(s) and nothing else. It is not fetched through the
        // pinning path, so `parse_url` is used for its scheme and credential checks only.
        let parts = parse_url(endpoint).map_err(|why| format!("[web_fetch] solver: {why}"))?;
        if parts.host.is_empty() {
            return Err("[web_fetch] solver names no host".into());
        }
        Ok(SolverFetcher {
            endpoint: endpoint.to_string(),
            timeout,
            agent: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_global(Some(timeout + SOLVER_SLACK))
                .build()
                .into(),
            check_hosts: true,
        })
    }

    /// The test door: a local stand-in, and the public-address rule off, because the stand-in is
    /// the one address the rule refuses.
    pub fn for_test(endpoint: &str) -> SolverFetcher {
        SolverFetcher {
            endpoint: endpoint.to_string(),
            timeout: Duration::from_secs(30),
            agent: ureq::Agent::config_builder()
                .http_status_as_error(false)
                .timeout_global(Some(Duration::from_secs(45)))
                .build()
                .into(),
            check_hosts: false,
        }
    }

    /// Put the solver behind `primary`. The result is a `Fetcher` that asks the solver only when
    /// `primary` reports a bot check, which is the only thing the solver is good for.
    pub fn wrap(self, primary: Arc<dyn Fetcher>) -> Arc<dyn Fetcher> {
        Arc::new(BehindSolver {
            primary,
            solver: self,
        })
    }

    /// Only public GETs go to the solver. The primary has already refused a private address on
    /// its own connection; this is the same rule for the connection the solver will make.
    fn public_get(&self, url: &str) -> Result<(), String> {
        let parts = parse_url(url)?;
        if self.check_hosts {
            public_addrs(&parts.host, parts.port)?;
        }
        Ok(())
    }

    /// One FlareSolverr `request.get`. `maxTimeout` is the fetcher's own budget in
    /// milliseconds, so the solver is told what the caller is willing to wait.
    fn solve(&self, url: &str, format: PageFormat) -> Result<FetchedPage, String> {
        let body = serde_json::json!({
            "cmd": "request.get",
            "url": url,
            "maxTimeout": self.timeout.as_millis() as u64,
        });
        let res = self
            .agent
            .post(&self.endpoint)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .send_json(&body)
            .map_err(|e| format!("the solver could not be reached: {e}"))?;
        let status = res.status().as_u16();
        let text = res.into_body().read_to_string().unwrap_or_default();
        if status != 200 {
            let first_line = text.lines().next().unwrap_or("").trim();
            return Err(format!(
                "answered {status}{}",
                if first_line.is_empty() {
                    String::new()
                } else {
                    format!(": {first_line}")
                }
            ));
        }
        let v: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("its answer did not parse: {e}"))?;
        let state = v
            .get("status")
            .and_then(|s| s.as_str())
            .unwrap_or("(no status)");
        if state != "ok" {
            let message = v
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("no reason given");
            return Err(format!("the solver said `{state}`: {message}"));
        }
        let solution = v
            .get("solution")
            .ok_or("its answer carried no `solution`")?;
        let page_status = solution
            .get("status")
            .and_then(|s| s.as_u64())
            .unwrap_or(200) as u16;
        if !(200..300).contains(&page_status) {
            // The solver got through and the site still refused it. That is the site's answer,
            // and it is not a page: reporting it as a failure lets the next path have a turn.
            return Err(format!(
                "the solver reached the page and it answered {page_status}"
            ));
        }
        let response = solution
            .get("response")
            .and_then(|r| r.as_str())
            .ok_or("its solution carried no `response` body")?;
        let final_url = solution
            .get("url")
            .and_then(|u| u.as_str())
            .filter(|u| !u.is_empty())
            .unwrap_or(url)
            .to_string();
        let content_type = solution
            .get("headers")
            .and_then(|h| h.get("content-type"))
            .and_then(|c| c.as_str())
            .unwrap_or("text/html")
            .to_string();
        let (body, notes) = render_body(response.as_bytes(), &content_type, &final_url, format);
        if body.trim().is_empty() {
            return Err("the solver's answer had no readable text".into());
        }
        Ok(FetchedPage {
            final_url,
            status: page_status,
            content_type,
            bytes: response.len(),
            body,
            truncated: false,
            notes,
        })
    }
}

/// A primary fetcher with a challenge solver behind it, asked only on a bot check.
struct BehindSolver {
    primary: Arc<dyn Fetcher>,
    solver: SolverFetcher,
}

impl Fetcher for BehindSolver {
    fn fetch(&self, request: &FetchRequest) -> Result<FetchedPage, FetchError> {
        let first = self.primary.fetch(request);
        // A 403 or 503 carrying a challenge, or a 200 whose body is the challenge: both are the
        // site refusing the automated reader, and both are what the solver exists for.
        let why_blocked = match &first {
            Err(FetchError::BotCheck { provider, code, .. }) => {
                format!("{provider} blocked the direct read ({code})")
            }
            Ok(page) if super::deepseek::bot_wall(page) => {
                "the site served a challenge page instead of the content".to_string()
            }
            _ => return first,
        };
        if let Err(why) = self.solver.public_get(&request.url) {
            return solver_miss(first, format!("the solver was not asked: {why}"));
        }
        match self.solver.solve(&request.url, request.format) {
            Ok(mut page) => {
                page.notes.insert(
                    0,
                    format!(
                        "read by the challenge solver at {} after {why_blocked}",
                        self.solver.endpoint
                    ),
                );
                Ok(page)
            }
            Err(why) => solver_miss(
                first,
                format!(
                    "the solver at {} was asked and failed: {why}",
                    self.solver.endpoint
                ),
            ),
        }
    }

    fn describe(&self) -> String {
        format!(
            "{}; a bot check goes to the challenge solver at {} (FlareSolverr request.get)",
            self.primary.describe(),
            self.solver.endpoint
        )
    }
}

/// What to report when the solver produced no page: the primary's own answer with the solver's
/// sentence attached. A bot check keeps its error and gains the hint; a wall page stays the page
/// it was, because the reader should see what the site served alongside what was tried about it.
fn solver_miss(
    first: Result<FetchedPage, FetchError>,
    note: String,
) -> Result<FetchedPage, FetchError> {
    match first {
        Err(FetchError::BotCheck {
            code,
            url,
            provider,
            ..
        }) => Err(FetchError::BotCheck {
            code,
            url,
            provider,
            hint: Some(note),
        }),
        Ok(mut page) => {
            page.notes.push(note);
            Ok(page)
        }
        other => other,
    }
}
