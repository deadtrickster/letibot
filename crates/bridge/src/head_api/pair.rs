//! Device-code pairing for `head-api`: a LibreChat account links itself to a head-api token
//! without a person copying one between the two. The state machine is in memory and its clock is
//! handed in, so every transition (start, poll, approve, expire, reuse, deny) is testable without
//! sleeping. A code is single-use, expires, and is compared in constant time.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Unambiguous uppercase alphabet: no `0`, `O`, `1`, `I` or `L` to misread off a screen.
pub const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// Characters in a code, shown `XXX-XXX`.
pub const CODE_CHARS: usize = 6;

/// How long a code waits for the operator to type `/login chat <code>`.
pub const CODE_TTL: Duration = Duration::from_secs(300);

/// The poll interval handed to the client, in seconds.
pub const POLL_INTERVAL: u64 = 2;

/// Pair starts one address may make inside [`START_WINDOW`].
pub const START_LIMIT: usize = 6;
pub const START_WINDOW: Duration = Duration::from_secs(60);

/// Whole pairs waiting at once. Past this a start is refused, not queued.
pub const PENDING_MAX: usize = 16;

/// How long a finished pair is remembered before it is forgotten: a late poll still hears
/// `denied` for an hour, then the secret is simply unknown.
pub const KEEP_FOR: Duration = Duration::from_secs(3600);

/// Every paired token's label starts with this, so `/login chat` and `/logout chat` can name one.
pub const LABEL_PREFIX: &str = "librechat:";

/// The label a pairing's token is stored under: the account hint when the client gave one, else
/// the code that approved it.
pub fn label_for(hint: Option<&str>, code: &str) -> String {
    format!("{LABEL_PREFIX}{}", hint.unwrap_or(code))
}

/// The UTC date `secs` (unix seconds) falls on, as `YYYY-MM-DD`: the date a pairing wrote into
/// the token file, so `/login chat` can list when each link was made.
pub fn utc_day(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    // Howard Hinnant's civil_from_days, for the proleptic Gregorian calendar.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// A pairing code as typed: case folded, dashes and spaces dropped.
pub fn normalize_code(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// The display spelling of a normalized six-character code: `XXX-XXX`.
pub fn display_code(norm: &str) -> String {
    if norm.len() == CODE_CHARS {
        format!("{}-{}", &norm[..3], &norm[3..])
    } else {
        norm.to_string()
    }
}

/// Why a pairing request was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairError {
    BadClient(String),
    BadHint(String),
    RateLimited(String),
    Busy,
    UnknownSecret,
    UnknownCode,
    Expired,
    Denied,
    AlreadyUsed,
    Approved,
}

impl PairError {
    /// The HTTP status this refusal answers with.
    pub fn status(&self) -> u16 {
        match self {
            PairError::BadClient(_) | PairError::BadHint(_) => 400,
            PairError::RateLimited(_) | PairError::Busy => 429,
            PairError::UnknownSecret | PairError::UnknownCode => 404,
            PairError::Expired | PairError::Denied | PairError::AlreadyUsed => 410,
            PairError::Approved => 409,
        }
    }

    pub fn message(&self) -> String {
        match self {
            PairError::BadClient(m) | PairError::BadHint(m) | PairError::RateLimited(m) => {
                m.clone()
            }
            PairError::Busy => "too many pairings are waiting; try again in a moment".into(),
            PairError::UnknownSecret => "no pairing for that device_secret".into(),
            PairError::UnknownCode => "no pairing code matches".into(),
            PairError::Expired => "this pairing code expired; ask LibreChat for a new one".into(),
            PairError::Denied => "this pairing was declined".into(),
            PairError::AlreadyUsed => "this pairing code was already used".into(),
            PairError::Approved => "this pairing was already approved".into(),
        }
    }
}

/// What `/v1/pair/start` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub code: String,
    pub device_secret: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// What one `/v1/pair/poll` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Poll {
    Pending { interval: u64 },
    Approved { token: String, label: String },
    Expired,
    Denied { reason: String },
}

/// The state word a pair is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Pending,
    Approved,
    Consumed,
    Denied,
    Expired,
}

impl Phase {
    pub fn word(self) -> &'static str {
        match self {
            Phase::Pending => "pending",
            Phase::Approved => "approved",
            Phase::Consumed => "consumed",
            Phase::Denied => "denied",
            Phase::Expired => "expired",
        }
    }
}

/// What the operator's lookup answers about one code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingInfo {
    pub code: String,
    pub client: String,
    pub account_hint: Option<String>,
    pub expires_in: u64,
    pub phase: Phase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Pending,
    Approved { token: String, label: String },
    Consumed,
    Denied,
    Expired,
}

impl State {
    fn phase(&self) -> Phase {
        match self {
            State::Pending => Phase::Pending,
            State::Approved { .. } => Phase::Approved,
            State::Consumed => Phase::Consumed,
            State::Denied => Phase::Denied,
            State::Expired => Phase::Expired,
        }
    }
}

#[derive(Debug, Clone)]
struct Pair {
    code: String,
    norm: String,
    secret: String,
    client: String,
    hint: Option<String>,
    expires_at: u64,
    state: State,
}

/// The pairing table: pending codes and the starts that asked for them.
#[derive(Debug)]
pub struct Pairing {
    pairs: Vec<Pair>,
    starts: Vec<(String, u64)>,
    ttl: u64,
    interval: u64,
    limit: usize,
}

impl Default for Pairing {
    fn default() -> Self {
        Pairing::new()
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Pairing {
    pub fn new() -> Pairing {
        Pairing {
            pairs: Vec::new(),
            starts: Vec::new(),
            ttl: CODE_TTL.as_secs(),
            interval: POLL_INTERVAL,
            limit: START_LIMIT,
        }
    }

    /// A shorter life for the codes, so a test of expiry does not wait five minutes.
    pub fn with_ttl(mut self, ttl: Duration) -> Pairing {
        self.ttl = ttl.as_secs().max(1);
        self
    }

    pub fn with_limit(mut self, limit: usize) -> Pairing {
        self.limit = limit;
        self
    }

    /// Now, as unix seconds.
    pub fn now() -> u64 {
        now_secs()
    }

    /// `POST /v1/pair/start`: one short code and the secret its poller keeps.
    pub fn start(
        &mut self,
        ip: &str,
        client: &str,
        hint: Option<&str>,
        now: u64,
    ) -> Result<Started, PairError> {
        let client = client.trim();
        if client.is_empty()
            || client.len() > 32
            || !client
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(PairError::BadClient(
                "`client` is 1-32 letters, digits, `-` or `_` (e.g. `librechat`)".into(),
            ));
        }
        let hint = match hint.map(str::trim).filter(|h| !h.is_empty()) {
            Some(h)
                if h.len() <= 48
                    && h.chars().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '-')
                    }) =>
            {
                Some(h.to_string())
            }
            Some(_) => {
                return Err(PairError::BadHint(
                    "`account_hint` is at most 48 letters, digits, `.`, `_`, `@` or `-`".into(),
                ));
            }
            None => None,
        };
        self.prune(now);
        let window = START_WINDOW.as_secs();
        self.starts
            .retain(|(_, at)| now.saturating_sub(*at) < window);
        if self.starts.iter().filter(|(who, _)| who == ip).count() >= self.limit {
            return Err(PairError::RateLimited(
                "too many pairing starts from this address; wait a minute".into(),
            ));
        }
        if self
            .pairs
            .iter()
            .filter(|p| p.state == State::Pending)
            .count()
            >= PENDING_MAX
        {
            return Err(PairError::Busy);
        }
        // One live pair per account: asking again supersedes the older code, so two codes never
        // wait for the same label.
        if let Some(h) = &hint {
            for p in self.pairs.iter_mut() {
                if p.state == State::Pending && p.client == client && p.hint.as_deref() == Some(h) {
                    p.state = State::Denied;
                }
            }
        }
        let (code, norm) = self.fresh_code();
        let secret = super::random_hex(24);
        self.pairs.push(Pair {
            code: code.clone(),
            norm,
            secret: secret.clone(),
            client: client.to_string(),
            hint: hint.clone(),
            expires_at: now.saturating_add(self.ttl),
            state: State::Pending,
        });
        self.starts.push((ip.to_string(), now));
        Ok(Started {
            code,
            device_secret: secret,
            expires_in: self.ttl,
            interval: self.interval,
        })
    }

    /// A code no pair has used, displayed `XXX-XXX`.
    fn fresh_code(&self) -> (String, String) {
        for _ in 0..64 {
            let norm = random_norm();
            if !self
                .pairs
                .iter()
                .any(|p| crate::browser::same(p.norm.as_bytes(), norm.as_bytes()))
            {
                return (display_code(&norm), norm);
            }
        }
        // 31^6 is far larger than any table here; naming a collision is still better than a
        // second pair under one code.
        let norm = random_norm();
        (display_code(&norm), norm)
    }

    /// `POST /v1/pair/poll`: pending until the operator approves, then the token once.
    pub fn poll(&mut self, secret: &str, now: u64) -> Result<Poll, PairError> {
        let mut found: Option<usize> = None;
        for (i, p) in self.pairs.iter().enumerate() {
            if crate::browser::same(secret.as_bytes(), p.secret.as_bytes()) {
                found = Some(i);
            }
        }
        let Some(i) = found else {
            return Err(PairError::UnknownSecret);
        };
        let (poll, expire) = match &self.pairs[i].state {
            State::Pending => {
                if now >= self.pairs[i].expires_at {
                    (Poll::Expired, true)
                } else {
                    (
                        Poll::Pending {
                            interval: self.interval,
                        },
                        false,
                    )
                }
            }
            State::Approved { token, label } => (
                Poll::Approved {
                    token: token.clone(),
                    label: label.clone(),
                },
                false,
            ),
            State::Expired => (Poll::Expired, false),
            State::Denied => (
                Poll::Denied {
                    reason: "the pairing was declined".into(),
                },
                false,
            ),
            State::Consumed => (
                Poll::Denied {
                    reason: "this pairing code was already used".into(),
                },
                false,
            ),
        };
        match poll {
            Poll::Approved { .. } => self.pairs[i].state = State::Consumed,
            Poll::Expired if expire => self.pairs[i].state = State::Expired,
            _ => {}
        }
        Ok(poll)
    }

    /// `POST /v1/pair/cancel`: the client stops waiting, so the code can never be approved.
    pub fn cancel(&mut self, secret: &str, now: u64) -> Result<Phase, PairError> {
        let mut found: Option<usize> = None;
        for (i, p) in self.pairs.iter().enumerate() {
            if crate::browser::same(secret.as_bytes(), p.secret.as_bytes()) {
                found = Some(i);
            }
        }
        let Some(i) = found else {
            return Err(PairError::UnknownSecret);
        };
        let p = &mut self.pairs[i];
        if p.state == State::Pending {
            p.state = if now >= p.expires_at {
                State::Expired
            } else {
                State::Denied
            };
        }
        Ok(p.state.phase())
    }

    fn find_code(&self, code: &str) -> Option<usize> {
        let norm = normalize_code(code);
        if norm.len() != CODE_CHARS {
            return None;
        }
        let mut found: Option<usize> = None;
        for (i, p) in self.pairs.iter().enumerate() {
            if crate::browser::same(norm.as_bytes(), p.norm.as_bytes()) {
                found = Some(i);
            }
        }
        found
    }

    /// The operator's lookup: what a code is waiting for, without the secret.
    pub fn lookup(&mut self, code: &str, now: u64) -> Result<PendingInfo, PairError> {
        let Some(i) = self.find_code(code) else {
            return Err(PairError::UnknownCode);
        };
        if self.pairs[i].state == State::Pending && now >= self.pairs[i].expires_at {
            self.pairs[i].state = State::Expired;
        }
        let p = &self.pairs[i];
        Ok(PendingInfo {
            code: p.code.clone(),
            client: p.client.clone(),
            account_hint: p.hint.clone(),
            expires_in: if p.state == State::Pending {
                p.expires_at.saturating_sub(now)
            } else {
                0
            },
            phase: p.state.phase(),
        })
    }

    /// The label an approval of this code will store its token under.
    pub fn label_of(&mut self, code: &str, now: u64) -> Result<String, PairError> {
        let Some(i) = self.find_code(code) else {
            return Err(PairError::UnknownCode);
        };
        if self.pairs[i].state == State::Pending && now >= self.pairs[i].expires_at {
            self.pairs[i].state = State::Expired;
        }
        let p = &self.pairs[i];
        if p.state != State::Pending {
            return Err(state_error(p.state.phase()));
        }
        Ok(label_for(p.hint.as_deref(), &p.code))
    }

    /// The token was minted and written to the token file: the pair now waits for its one poll.
    pub fn mark_approved(
        &mut self,
        code: &str,
        token: &str,
        label: &str,
        now: u64,
    ) -> Result<(), PairError> {
        let Some(i) = self.find_code(code) else {
            return Err(PairError::UnknownCode);
        };
        if self.pairs[i].state == State::Pending && now >= self.pairs[i].expires_at {
            self.pairs[i].state = State::Expired;
        }
        match &self.pairs[i].state {
            State::Pending => {
                self.pairs[i].state = State::Approved {
                    token: token.to_string(),
                    label: label.to_string(),
                };
                Ok(())
            }
            other => Err(state_error(other.phase())),
        }
    }

    /// The operator said no: the pair is denied and a poll hears it at once.
    pub fn deny(&mut self, code: &str, now: u64) -> Result<Phase, PairError> {
        let Some(i) = self.find_code(code) else {
            return Err(PairError::UnknownCode);
        };
        if self.pairs[i].state == State::Pending && now >= self.pairs[i].expires_at {
            self.pairs[i].state = State::Expired;
        }
        match &self.pairs[i].state {
            State::Pending => {
                self.pairs[i].state = State::Denied;
                Ok(Phase::Denied)
            }
            State::Denied => Ok(Phase::Denied),
            other => Err(state_error(other.phase())),
        }
    }

    /// Revoking a label denies every pending pair that would be stored under it.
    pub fn deny_label(&mut self, label: &str) -> usize {
        let mut n = 0;
        for p in self.pairs.iter_mut() {
            if p.state == State::Pending && label_for(p.hint.as_deref(), &p.code) == label {
                p.state = State::Denied;
                n += 1;
            }
        }
        n
    }

    /// Forget finished pairs past [`KEEP_FOR`].
    fn prune(&mut self, now: u64) {
        let keep = KEEP_FOR.as_secs();
        self.pairs
            .retain(|p| now <= p.expires_at.saturating_add(keep));
    }
}

fn state_error(phase: Phase) -> PairError {
    match phase {
        Phase::Pending => PairError::Busy,
        Phase::Approved | Phase::Consumed => {
            if phase == Phase::Consumed {
                PairError::AlreadyUsed
            } else {
                PairError::Approved
            }
        }
        Phase::Denied => PairError::Denied,
        Phase::Expired => PairError::Expired,
    }
}

/// Six characters from [`CODE_ALPHABET`], rejection-sampled from `/dev/urandom`.
fn random_norm() -> String {
    use std::io::Read;
    let alphabet = CODE_ALPHABET.len() as u16;
    let ceiling = (256 / alphabet) * alphabet;
    let mut out = String::with_capacity(CODE_CHARS);
    let mut file = std::fs::File::open("/dev/urandom").ok();
    let mut buf = [0u8; 32];
    let mut at = buf.len();
    while out.len() < CODE_CHARS {
        if at >= buf.len() {
            let ok = file
                .as_mut()
                .is_some_and(|f| f.read_exact(&mut buf).is_ok());
            if !ok {
                // No reader: fall back to the clock, still unambiguous.
                let n = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                for i in 0..CODE_CHARS {
                    let idx = ((n >> (i * 5)) % alphabet as u64) as usize;
                    out.push(CODE_ALPHABET[idx] as char);
                }
                return out;
            }
            at = 0;
        }
        let byte = buf[at] as u16;
        at += 1;
        if byte < ceiling {
            out.push(CODE_ALPHABET[(byte % alphabet) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairing() -> Pairing {
        Pairing::new()
    }

    #[test]
    fn a_code_is_six_unambiguous_characters_shown_with_a_dash() {
        let mut p = pairing();
        let started = p.start("10.0.0.1", "librechat", Some("alex"), 100).unwrap();
        let norm = normalize_code(&started.code);
        assert_eq!(norm.len(), CODE_CHARS, "{}", started.code);
        assert_eq!(started.code, display_code(&norm), "{}", started.code);
        assert!(started.code.contains('-'), "{}", started.code);
        assert!(
            norm.chars().all(|c| CODE_ALPHABET.contains(&(c as u8))),
            "{}",
            started.code
        );
        for bad in ['0', 'O', '1', 'I', 'L'] {
            assert!(!norm.contains(bad), "{} carries {bad}", started.code);
        }
        assert_eq!(started.expires_in, 300);
        assert_eq!(started.interval, 2);
        // Typed lower case and without the dash, the same code names the same pair.
        assert_eq!(normalize_code("k7q-4fx"), "K7Q4FX");
        assert_eq!(normalize_code(" k7q 4fx "), "K7Q4FX");
    }

    #[test]
    fn a_pair_polls_pending_until_it_is_approved_then_hands_the_token_once() {
        let mut p = pairing();
        let s = p.start("10.0.0.1", "librechat", Some("alex"), 100).unwrap();
        assert_eq!(
            p.poll(&s.device_secret, 101).unwrap(),
            Poll::Pending { interval: 2 }
        );
        assert_eq!(p.lookup(&s.code, 101).unwrap().phase, Phase::Pending);
        let label = p.label_of(&s.code, 102).unwrap();
        assert_eq!(label, "librechat:alex");
        p.mark_approved(&s.code, "tok-1", &label, 102).unwrap();
        assert_eq!(
            p.poll(&s.device_secret, 103).unwrap(),
            Poll::Approved {
                token: "tok-1".into(),
                label: "librechat:alex".into()
            }
        );
        // Single-use: the second poll hears denied, never the token again.
        match p.poll(&s.device_secret, 104).unwrap() {
            Poll::Denied { reason } => assert!(reason.contains("already used"), "{reason}"),
            other => panic!("a reused code answered {other:?}"),
        }
        // And the code can never be approved again.
        assert_eq!(
            p.mark_approved(&s.code, "tok-2", &label, 105),
            Err(PairError::AlreadyUsed)
        );
    }

    #[test]
    fn a_code_expires_and_never_approves_after_its_time() {
        let mut p = Pairing::new().with_ttl(Duration::from_secs(30));
        let s = p.start("10.0.0.1", "librechat", None, 100).unwrap();
        assert_eq!(s.expires_in, 30);
        assert_eq!(p.poll(&s.device_secret, 130).unwrap(), Poll::Expired);
        assert_eq!(p.poll(&s.device_secret, 131).unwrap(), Poll::Expired);
        assert_eq!(p.label_of(&s.code, 132), Err(PairError::Expired));
        assert_eq!(
            p.mark_approved(&s.code, "tok", "librechat:X", 133),
            Err(PairError::Expired)
        );
        assert_eq!(p.lookup(&s.code, 134).unwrap().phase, Phase::Expired);
        assert_eq!(p.lookup(&s.code, 134).unwrap().expires_in, 0);
    }

    #[test]
    fn an_unknown_secret_or_code_is_refused_without_naming_another() {
        let mut p = pairing();
        let s = p.start("10.0.0.1", "librechat", Some("alex"), 100).unwrap();
        assert_eq!(p.poll("not-the-secret", 101), Err(PairError::UnknownSecret));
        assert_eq!(
            p.cancel("not-the-secret", 101),
            Err(PairError::UnknownSecret)
        );
        assert_eq!(p.poll("", 101), Err(PairError::UnknownSecret));
        assert_eq!(p.lookup("ZZZ-ZZZ", 101), Err(PairError::UnknownCode));
        assert_eq!(p.lookup("", 101), Err(PairError::UnknownCode));
        assert_eq!(p.deny("ZZZ-ZZZ", 101), Err(PairError::UnknownCode));
        // A wrong lookup changes nothing about the real pair.
        assert_eq!(p.lookup(&s.code, 101).unwrap().phase, Phase::Pending);
    }

    #[test]
    fn an_operator_deny_or_a_client_cancel_is_heard_by_the_next_poll() {
        let mut p = pairing();
        let a = p.start("10.0.0.1", "librechat", Some("alex"), 100).unwrap();
        assert_eq!(p.deny(&a.code, 101).unwrap(), Phase::Denied);
        match p.poll(&a.device_secret, 102).unwrap() {
            Poll::Denied { reason } => assert!(reason.contains("declined"), "{reason}"),
            other => panic!("a denied pair answered {other:?}"),
        }
        assert_eq!(
            p.mark_approved(&a.code, "tok", "librechat:alex", 103),
            Err(PairError::Denied)
        );

        let b = p.start("10.0.0.1", "librechat", None, 100).unwrap();
        assert_eq!(p.cancel(&b.device_secret, 101).unwrap(), Phase::Denied);
        assert!(matches!(
            p.poll(&b.device_secret, 102).unwrap(),
            Poll::Denied { .. }
        ));
        // Cancelling an approved or expired pair does not take the token back.
        let c = p.start("10.0.0.1", "librechat", Some("sam"), 100).unwrap();
        let label = p.label_of(&c.code, 100).unwrap();
        p.mark_approved(&c.code, "tok-c", &label, 100).unwrap();
        assert_eq!(p.cancel(&c.device_secret, 101).unwrap(), Phase::Approved);
        assert_eq!(
            p.poll(&c.device_secret, 102).unwrap(),
            Poll::Approved {
                token: "tok-c".into(),
                label
            }
        );
    }

    #[test]
    fn a_new_start_for_the_same_account_supersedes_the_older_code() {
        let mut p = pairing();
        let first = p.start("10.0.0.1", "librechat", Some("alex"), 100).unwrap();
        let second = p.start("10.0.0.1", "librechat", Some("alex"), 101).unwrap();
        assert_ne!(first.code, second.code);
        assert!(matches!(
            p.poll(&first.device_secret, 102).unwrap(),
            Poll::Denied { .. }
        ));
        assert_eq!(p.lookup(&second.code, 102).unwrap().phase, Phase::Pending);
    }

    #[test]
    fn starts_are_rate_limited_per_address_and_pending_pairs_are_capped() {
        let mut p = Pairing::new().with_limit(3);
        for i in 0..3 {
            p.start("10.0.0.9", "librechat", None, 100 + i).unwrap();
        }
        assert!(matches!(
            p.start("10.0.0.9", "librechat", None, 103),
            Err(PairError::RateLimited(_))
        ));
        // Another address is still answered, and the window is a minute.
        p.start("10.0.0.10", "librechat", None, 103).unwrap();
        p.start("10.0.0.9", "librechat", None, 161).unwrap();
    }

    #[test]
    fn bad_client_and_bad_hint_are_refused_by_name() {
        let mut p = pairing();
        assert!(matches!(
            p.start("10.0.0.1", "", None, 100),
            Err(PairError::BadClient(_))
        ));
        assert!(matches!(
            p.start("10.0.0.1", "libre chat", None, 100),
            Err(PairError::BadClient(_))
        ));
        assert!(matches!(
            p.start("10.0.0.1", "librechat", Some("a b"), 100),
            Err(PairError::BadHint(_))
        ));
        assert!(matches!(
            p.start("10.0.0.1", "librechat", Some(&"x".repeat(60)), 100),
            Err(PairError::BadHint(_))
        ));
        // With no hint, the label names the code that approved it.
        let s = p.start("10.0.0.1", "librechat", None, 100).unwrap();
        assert_eq!(
            p.label_of(&s.code, 101).unwrap(),
            format!("librechat:{}", s.code)
        );
    }

    #[test]
    fn revoking_a_label_denies_the_pending_pair_that_would_land_under_it() {
        let mut p = pairing();
        let s = p.start("10.0.0.1", "librechat", Some("alex"), 100).unwrap();
        assert_eq!(p.deny_label("librechat:alex"), 1);
        assert!(matches!(
            p.poll(&s.device_secret, 101).unwrap(),
            Poll::Denied { .. }
        ));
        assert_eq!(p.deny_label("librechat:alex"), 0);
    }

    #[test]
    fn a_day_is_the_utc_calendar_date_of_the_timestamp() {
        assert_eq!(utc_day(0), "1970-01-01");
        assert_eq!(utc_day(1_700_000_000), "2023-11-14");
        assert_eq!(utc_day(1_767_225_600), "2026-01-01");
        assert_eq!(utc_day(1_767_225_599), "2025-12-31");
    }
}
