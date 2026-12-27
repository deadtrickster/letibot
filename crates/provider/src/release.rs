//! Telling a door we host that a session is over, so the server drops that conversation's KV.
//! `DELETE /v1/sessions/<X-Session-Id>` answers 200 with [`Freed`], is idempotent, and lets a turn
//! in flight finish (`deferred`). Design: `docs/kv-release.md`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::registry::Registry;

/// The session file its doors are kept in, under the session's logs directory.
pub const DOORS_FILE: &str = "held-doors.json";

const CONNECT: Duration = Duration::from_secs(2);
const ANSWER: Duration = Duration::from_secs(5);
/// The gap before the one retry.
const RETRY_AFTER: Duration = Duration::from_millis(300);
/// How long a door that did not answer is not asked again, so a batch of ended sessions does not
/// wait out the same dead server once each.
const DOWN_FOR: Duration = Duration::from_secs(60);

/// A door that was sent requests under the session's id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldDoor {
    pub door: String,
    pub url: String,
}

/// The doors holding one session's KV, on disk: a model switch leaves the old door's state behind,
/// and the process that ends the session may not be the one that ran it.
#[derive(Debug, Clone)]
pub struct HeldDoors {
    path: PathBuf,
}

/// One writer at a time in this process: a session's turn, its warm-ups and its release share a file.
static WRITING: Mutex<()> = Mutex::new(());

impl HeldDoors {
    pub fn at(path: impl Into<PathBuf>) -> HeldDoors {
        HeldDoors { path: path.into() }
    }

    pub fn load(&self) -> Vec<HeldDoor> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn note(&self, door: &str, url: &str) {
        let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let mut doors = self.load();
        if doors.iter().any(|d| d.door == door && d.url == url) {
            return;
        }
        doors.push(HeldDoor {
            door: door.to_string(),
            url: url.to_string(),
        });
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("json.tmp");
        let Ok(text) = serde_json::to_string(&doors) else {
            return;
        };
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    /// Read the record and remove it. Taken before the send: a turn that starts meanwhile writes
    /// its door again, and a second end with no turn between finds nothing to release.
    fn take(&self) -> Vec<HeldDoor> {
        let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let doors = self.load();
        let _ = std::fs::remove_file(&self.path);
        doors
    }
}

/// The server's answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Freed {
    pub seats: u64,
    pub ram_entries: u64,
    pub disk_records: u64,
    pub lineage: u64,
    pub bytes_freed: u64,
    pub cells: u64,
    /// Servers behind the door that were asked, and how many of them did not release.
    pub backends: u64,
    pub backends_failed: u64,
    /// A turn was in flight: the server drops the state when it ends.
    pub deferred: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Freed(Freed),
    /// 404 or 405: a server without the route.
    Unsupported(u16),
    Failed(String),
}

impl Outcome {
    pub fn word(&self) -> &'static str {
        match self {
            Outcome::Freed(f) if f.deferred => "deferred",
            Outcome::Freed(_) => "freed",
            Outcome::Unsupported(_) => "unsupported",
            Outcome::Failed(_) => "failed",
        }
    }
}

/// One door's release.
#[derive(Debug, Clone)]
pub struct Released {
    pub door: String,
    pub url: String,
    pub outcome: Outcome,
    pub took: Duration,
}

/// Where a door takes a session's release: beside its `chat/completions`. `None` for an id that is
/// not one path segment as it stands.
pub fn session_url(door_url: &str, session: &str) -> Option<String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if session.is_empty() || !session.chars().all(plain) || session.chars().all(|c| c == '.') {
        return None;
    }
    let base = door_url.trim_end_matches('/');
    let base = base.strip_suffix("/chat/completions").unwrap_or(base);
    let v1 = if base.ends_with("/v1") { "" } else { "/v1" };
    Some(format!("{base}{v1}/sessions/{session}"))
}

/// Sends releases, and remembers which doors are down.
#[derive(Default)]
pub struct Releaser {
    down: HashMap<String, Instant>,
}

impl Releaser {
    /// Release `session` on the doors it was recorded on, once per server. A door that failed goes
    /// back into the record for the session's next end; one the operator turned off, or that is no
    /// longer self-hosted in `file`, is dropped from it unasked.
    pub fn ended(&mut self, held: &HeldDoors, session: &str, file: Option<&Path>) -> Vec<Released> {
        let doors = held.take();
        if doors.is_empty() {
            return Vec::new();
        }
        self.send(&Registry::read(file), &doors, held, session, file)
    }

    /// Release `session` on every door that takes a release, recorded or not: a person's request.
    pub fn by_hand(
        &mut self,
        held: &HeldDoors,
        session: &str,
        file: Option<&Path>,
    ) -> Vec<Released> {
        let registry = Registry::read(file);
        let mut doors = held.take();
        for p in registry.releasing_doors() {
            if !doors.iter().any(|d| d.url == p.url) {
                doors.push(HeldDoor {
                    door: p.name.to_string(),
                    url: p.url.to_string(),
                });
            }
        }
        self.send(&registry, &doors, held, session, file)
    }

    fn send(
        &mut self,
        registry: &Registry,
        doors: &[HeldDoor],
        held: &HeldDoors,
        session: &str,
        file: Option<&Path>,
    ) -> Vec<Released> {
        let mut out: Vec<Released> = Vec::new();
        for d in doors.iter().filter(|d| registry.release_on_end(&d.door)) {
            let Some(url) = session_url(&d.url, session) else {
                continue;
            };
            if out.iter().any(|r| r.url == url) {
                continue;
            }
            let began = Instant::now();
            let outcome = match self.down.get(&d.url) {
                Some(since) if since.elapsed() < DOWN_FOR => {
                    Outcome::Failed("it did not answer a moment ago".into())
                }
                _ => {
                    let outcome = ask(&url, bearer(registry, &d.door, file).as_deref());
                    match outcome {
                        Outcome::Failed(_) => self.down.insert(d.url.clone(), Instant::now()),
                        _ => self.down.remove(&d.url),
                    };
                    outcome
                }
            };
            if matches!(outcome, Outcome::Failed(_)) {
                held.note(&d.door, &d.url);
            }
            out.push(Released {
                door: d.door.clone(),
                url,
                outcome,
                took: began.elapsed(),
            });
        }
        out
    }
}

fn bearer(registry: &Registry, door: &str, file: Option<&Path>) -> Option<String> {
    let creds = crate::keys::resolve(registry.find(door).ok()?, None, file).ok()?;
    creds.has_key().then(|| format!("Bearer {}", creds.key))
}

/// Send the DELETE, and once more when the door did not answer or failed.
fn ask(url: &str, auth: Option<&str>) -> Outcome {
    let agent = crate::agent::build(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            // A redirect could take the key to a host the operator never named.
            .max_redirects(0)
            .timeout_connect(Some(CONNECT))
            .timeout_global(Some(ANSWER))
            .build(),
    );
    let once = || -> Result<(u16, String), String> {
        let mut req = agent.delete(url);
        if let Some(a) = auth {
            req = req.header("Authorization", a);
        }
        let resp = req.call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let body = resp.into_body().read_to_string();
        Ok((status, body.map_err(|e| e.to_string())?))
    };
    let mut why = String::new();
    for attempt in 0..2 {
        if attempt > 0 {
            std::thread::sleep(RETRY_AFTER);
        }
        match once() {
            Ok((200..=299, body)) => {
                return match serde_json::from_str::<Freed>(&body) {
                    Ok(freed) => Outcome::Freed(freed),
                    Err(e) => Outcome::Failed(format!("its answer is not the contract's: {e}")),
                };
            }
            Ok((status @ (404 | 405), _)) => return Outcome::Unsupported(status),
            Ok((status, _)) => {
                why = format!("HTTP {status}");
                if status < 500 {
                    break;
                }
            }
            Err(e) => why = e,
        }
    }
    Outcome::Failed(why)
}

#[cfg(test)]
mod tests;
