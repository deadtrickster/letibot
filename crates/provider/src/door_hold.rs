//! A hold on one model door, for every session on this box: rounds queue until it is released or
//! its deadline passes, then leave oldest first. The design is `docs/door-hold.md`.
//!
//! Files and not a daemon's memory: every folder has a daemon of its own, and one door serves them
//! all. A ticket is locked by the process that waits, so a dead daemon's place frees itself.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The deadline a hold gets when none is named.
pub const DEFAULT_SPAN: Duration = Duration::from_secs(15 * 60);

/// The longest hold taken: one nobody releases must end by itself.
pub const MAX_SPAN: Duration = Duration::from_secs(2 * 60 * 60);

/// What a session on this box's own model server is held under: it has no provider name.
pub const LOCAL: &str = "local";

const RECORD: &str = "hold.json";
const TICKET: &str = "ticket";

/// One hold, as `hold.json` keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hold {
    pub door: String,
    /// Who asked, as a seat's handle or `operator`.
    pub by: String,
    #[serde(default)]
    pub why: String,
    pub since_ms: u64,
    pub until_ms: u64,
}

impl Hold {
    /// The hold as one line, for every door that prints it.
    pub fn line(&self, waiting: usize) -> String {
        let left = self.left(now_ms()).as_secs();
        let why = match self.why.as_str() {
            "" => String::new(),
            why => format!(" ({why})"),
        };
        format!(
            "`{}` is held by {}{why} for {}m{:02}s more, {waiting} round(s) waiting",
            self.door,
            self.by,
            left / 60,
            left % 60
        )
    }

    pub fn left(&self, now_ms: u64) -> Duration {
        Duration::from_millis(self.until_ms.saturating_sub(now_ms))
    }
}

/// `<data dir>/door-holds`. `None` is a box with no home.
pub fn root() -> Option<PathBuf> {
    letibot_paths::data_dir().map(|d| d.join("door-holds"))
}

pub fn now_ms() -> u64 {
    since_epoch().as_millis() as u64
}

fn since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// The name a hold on `asked` is kept under, so an alias and its door are one hold. Refuses a name
/// this box does not know.
pub fn door_named(asked: &str, providers: Option<&Path>) -> Result<String, String> {
    let want = asked.trim();
    if want == LOCAL {
        return Ok(LOCAL.to_string());
    }
    if want == "claude" {
        return Err(
            "`claude` is the Claude Code engine, which sends its own requests: a hold cannot stop \
             them. The metered door is `anthropic`"
                .into(),
        );
    }
    if want.contains('/') {
        return Err(format!(
            "`{want}` names a model: a hold is on the provider, the word before the slash"
        ));
    }
    crate::registry::lookup(want, providers).map(|p| p.name.to_string())
}

/// The name a session's own provider is held under: [`door_named`] for a name already in use.
pub fn door_of(provider: Option<&str>, providers: Option<&Path>) -> String {
    match provider {
        None => LOCAL.to_string(),
        Some(name) => crate::registry::lookup(name, providers)
            .map(|p| p.name.to_string())
            .unwrap_or_else(|_| name.to_string()),
    }
}

fn dir_of(root: &Path, door: &str) -> PathBuf {
    // A provider's name is a TOML key, which may hold any character.
    let name: String = door
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02x}"),
        })
        .collect();
    root.join(name)
}

/// Hold `door` for `span`, replacing a hold that stands. Waiting rounds keep their places.
pub fn hold(root: &Path, door: &str, by: &str, why: &str, span: Duration) -> Result<Hold, String> {
    if span.is_zero() || span > MAX_SPAN {
        return Err(format!(
            "a hold lasts from 1 second to {} minutes",
            MAX_SPAN.as_secs() / 60
        ));
    }
    let now = now_ms();
    let held = Hold {
        door: door.to_string(),
        by: by.to_string(),
        why: why.split_whitespace().collect::<Vec<_>>().join(" "),
        since_ms: now,
        until_ms: now + span.as_millis() as u64,
    };
    let dir = dir_of(root, door);
    let failed =
        |e: std::io::Error| format!("the hold could not be written: {}: {e}", dir.display());
    std::fs::create_dir_all(&dir).map_err(failed)?;
    let body = serde_json::to_vec(&held).map_err(|e| e.to_string())?;
    // Renamed into place: a daemon reads this file at any moment.
    let part = dir.join(format!("{RECORD}.{}", unique()));
    std::fs::write(&part, body).map_err(failed)?;
    std::fs::rename(&part, dir.join(RECORD)).map_err(failed)?;
    Ok(held)
}

/// End the hold on `door` and answer it. A door that is not held is refused.
pub fn release(root: &Path, door: &str) -> Result<Hold, String> {
    let standing = standing(root, door);
    let record = dir_of(root, door).join(RECORD);
    match std::fs::remove_file(&record) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("the hold stands: {}: {e}", record.display())),
    }
    standing.ok_or_else(|| format!("`{door}` is not held"))
}

/// The hold on `door`, while it stands. A record that cannot be read is no hold: a broken file must
/// not stop every session on the box.
pub fn standing(root: &Path, door: &str) -> Option<Hold> {
    read(&dir_of(root, door)).filter(|h| h.until_ms > now_ms())
}

/// How many live rounds wait on `door`.
pub fn waiting(root: &Path, door: &str) -> usize {
    live_tickets(&dir_of(root, door)).len()
}

/// `text` as a hold's span; absent is [`DEFAULT_SPAN`].
pub fn span_of(text: Option<&str>) -> Result<Duration, String> {
    text.map_or(Ok(DEFAULT_SPAN), letibot_paths::parse_span)
}

fn read(dir: &Path) -> Option<Hold> {
    serde_json::from_slice(&std::fs::read(dir.join(RECORD)).ok()?).ok()
}

/// Every standing hold with how many rounds wait on it, by door.
pub fn list(root: &Path) -> Vec<(Hold, usize)> {
    let mut out: Vec<(Hold, usize)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let hold = read(&e.path()).filter(|h| h.until_ms > now_ms())?;
            Some((hold, live_tickets(&e.path()).len()))
        })
        .collect();
    out.sort_by(|a, b| a.0.door.cmp(&b.0.door));
    out
}

/// A waiting round's place in the line. Dropping it, or the process ending, gives the place up.
#[derive(Debug)]
pub struct Place {
    dir: PathBuf,
    name: String,
    _locked: File,
}

impl Place {
    pub fn take(root: &Path, door: &str) -> std::io::Result<Place> {
        let dir = dir_of(root, door);
        std::fs::create_dir_all(&dir)?;
        let name = format!("{}.{TICKET}", unique());
        // Locked before it has a ticket's name: an unlocked ticket reads as a dead process's.
        let part = dir.join(format!("{name}.part"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)?;
        file.lock()?;
        std::fs::rename(&part, dir.join(&name))?;
        Ok(Place {
            dir,
            name,
            _locked: file,
        })
    }

    /// How many live rounds started to wait before this one.
    pub fn ahead(&self) -> usize {
        live_tickets(&self.dir)
            .iter()
            .filter(|t| **t < self.name)
            .count()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.dir.join(&self.name));
    }
}

/// Sorts by when it was made; the pid and the count tell apart two made at one instant.
fn unique() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    format!(
        "{:020}-{:010}-{:08}",
        since_epoch().as_nanos(),
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// The tickets a live process holds, oldest first. One whose lock is free is removed.
fn live_tickets(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(&format!(".{TICKET}")))
        .filter(|n| {
            let path = dir.join(n);
            let Ok(file) = File::open(&path) else {
                return false;
            };
            // Shared, so two readers of one dead ticket do not each see the other as its owner.
            match file.try_lock_shared() {
                Err(TryLockError::WouldBlock) => true,
                Err(TryLockError::Error(_)) => false,
                Ok(()) => {
                    let _ = std::fs::remove_file(&path);
                    false
                }
            }
        })
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            let dir = std::env::temp_dir().join(format!("door-hold-{tag}-{}", unique()));
            std::fs::create_dir_all(&dir).expect("a scratch directory");
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const SPAN: Duration = Duration::from_secs(60);

    #[test]
    fn a_hold_stands_on_its_own_door_until_it_is_released() {
        let s = Scratch::new("stands");
        hold(&s.0, "darwin", "cc@dead", "router\nrestart", SPAN).expect("held");
        let held = standing(&s.0, "darwin").expect("it stands");
        assert_eq!(
            (held.by.as_str(), held.why.as_str()),
            ("cc@dead", "router restart")
        );
        assert!(standing(&s.0, "glm").is_none(), "another door is free");
        assert_eq!(release(&s.0, "darwin").expect("released"), held);
        assert!(standing(&s.0, "darwin").is_none());
        let again = release(&s.0, "darwin").expect_err("nothing to release");
        assert!(again.contains("not held"), "{again}");
    }

    #[test]
    fn a_hold_ends_at_its_deadline_and_a_second_one_moves_it() {
        let s = Scratch::new("deadline");
        hold(&s.0, "d", "a", "", Duration::from_millis(80)).expect("held");
        let longer = hold(&s.0, "d", "b", "", SPAN).expect("replaced");
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(
            standing(&s.0, "d"),
            Some(longer),
            "the second deadline rules"
        );
        hold(&s.0, "d", "a", "", Duration::from_millis(50)).expect("replaced");
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(standing(&s.0, "d"), None);
        assert!(list(&s.0).is_empty());
        assert!(release(&s.0, "d").is_err(), "it had already ended");
    }

    #[test]
    fn a_span_outside_the_bounds_is_refused() {
        let s = Scratch::new("span");
        for span in [Duration::ZERO, MAX_SPAN + Duration::from_secs(1)] {
            assert!(hold(&s.0, "d", "a", "", span).is_err(), "{span:?}");
        }
        assert!(standing(&s.0, "d").is_none());
    }

    #[test]
    fn places_are_taken_in_order_and_a_dropped_one_moves_the_line() {
        let s = Scratch::new("order");
        hold(&s.0, "d", "a", "", SPAN).expect("held");
        let first = Place::take(&s.0, "d").expect("a place");
        let second = Place::take(&s.0, "d").expect("a place");
        let third = Place::take(&s.0, "d").expect("a place");
        assert_eq!((first.ahead(), second.ahead(), third.ahead()), (0, 1, 2));
        assert_eq!(list(&s.0)[0].1, 3, "the list says how many wait");
        drop(second);
        assert_eq!(third.ahead(), 1);
        drop(first);
        assert_eq!(third.ahead(), 0);
    }

    /// What a killed daemon leaves: the file, with nobody's lock on it.
    #[test]
    fn a_dead_processs_ticket_does_not_hold_the_line() {
        let s = Scratch::new("dead");
        let mine = Place::take(&s.0, "d").expect("a place");
        let dead = dir_of(&s.0, "d").join(format!("{:020}-1-1.{TICKET}", 1));
        std::fs::write(&dead, "").expect("the leftover");
        assert_eq!(mine.ahead(), 0);
        assert!(!dead.exists(), "it is cleared by the first reader");
    }

    #[test]
    fn a_record_that_does_not_parse_is_no_hold() {
        let s = Scratch::new("broken");
        hold(&s.0, "d", "a", "", SPAN).expect("held");
        std::fs::write(dir_of(&s.0, "d").join(RECORD), "{").expect("broken");
        assert!(standing(&s.0, "d").is_none());
    }

    #[test]
    fn a_door_is_named_by_its_provider_and_an_unknown_one_is_refused() {
        let s = Scratch::new("names");
        let file = s.0.join("providers.toml");
        std::fs::write(
            &file,
            "[provider.darwin]\nprotocol = \"chat-completions\"\n\
             url = \"http://127.0.0.1:1/v1/chat/completions\"\nkey = \"k\"\nmodel = \"m\"\n",
        )
        .expect("providers.toml");
        assert_eq!(door_named("darwin", Some(&file)).as_deref(), Ok("darwin"));
        assert_eq!(door_named(LOCAL, Some(&file)).as_deref(), Ok(LOCAL));
        for refused in ["no-such-door", "darwin/m", "claude"] {
            assert!(door_named(refused, Some(&file)).is_err(), "{refused}");
        }
        assert_eq!(door_of(None, Some(&file)), LOCAL);
        assert_eq!(door_of(Some("darwin"), Some(&file)), "darwin");
        assert!(dir_of(&s.0, "../x").starts_with(&s.0));
        assert_eq!(dir_of(&s.0, "../x").parent(), Some(s.0.as_path()));
    }
}
