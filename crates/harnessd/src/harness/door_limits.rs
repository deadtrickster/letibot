//! What the model picker says beside each provider: its newest usage reading, or that it is
//! limited, or that it refuses. Daemon-wide and keyed by door, because a picker is choosing which
//! door to take next and this box holds one key per door. And, keyed by ACCOUNT (`Preset::account`:
//! the host and the key variable), the keys that cannot pay - which is what a fallback filters by,
//! since every door behind one key refuses alike and the door's own name says nothing about that.

use std::collections::BTreeMap;
use std::sync::Mutex;

use letibot_provider::usage_poll::{self, Window};
use letibot_provider::usage_warn::Thresholds;
use letibot_sessionlog::protocol::{MODEL_LIMITS_KEY, SettingRow};

/// What a door's own refusals said, as the daemon last heard them.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Trouble {
    /// A named reset not yet passed, Unix millis.
    pub(crate) limited_until_ms: Option<u64>,
    /// A refusal no wait lifts: the GLM code if it carried one, and when.
    pub(crate) refused: Option<(Option<u16>, u64)>,
}

static TROUBLE: Mutex<BTreeMap<String, Trouble>> = Mutex::new(BTreeMap::new());

fn trouble() -> std::sync::MutexGuard<'static, BTreeMap<String, Trouble>> {
    TROUBLE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The door of a switch name, `glm-coding` of `glm-coding/glm-5`.
pub(crate) fn door_of(model: &str) -> &str {
    model.split('/').next().unwrap_or(model)
}

pub(crate) fn note_limited(door: &str, until_ms: u64) {
    let mut g = trouble();
    let t = g.entry(door.to_string()).or_default();
    t.limited_until_ms = Some(t.limited_until_ms.map_or(until_ms, |u| u.max(until_ms)));
}

pub(crate) fn note_refused(door: &str, code: Option<u16>, at_ms: u64) {
    trouble().entry(door.to_string()).or_default().refused = Some((code, at_ms));
}

/// A round on `door` answered: whatever it refused or was limited by has lifted.
pub(crate) fn answered(door: &str) {
    trouble().remove(door);
}

/// A refusal the daemon keeps, in the shape it can read again: the status, the provider's own body
/// and when it arrived. `HttpError` owns an `io::Error` and is not `Clone`, so what is kept is the
/// half a sentence is made of, and [`Kept::again`] gives the failure back to a caller that has an
/// ending to make of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Kept {
    pub(crate) status: u16,
    pub(crate) body: String,
    pub(crate) at_ms: u64,
}

impl Kept {
    /// The refusal `e` is, or `None` for a failure no provider answered.
    pub(crate) fn of(e: &letibot_http::HttpError, at_ms: u64) -> Option<Kept> {
        let letibot_http::HttpError::Status { code, body, .. } = e else {
            return None;
        };
        Some(Kept {
            status: *code,
            body: body.clone(),
            at_ms,
        })
    }

    /// The GLM business code the refusal carried, when it carried one.
    pub(crate) fn code(&self) -> Option<u16> {
        letibot_http::zai::code(&self.body)
    }

    /// The refusal as a failure again, for the caller that has an ending to make of it.
    pub(crate) fn again(&self) -> letibot_http::HttpError {
        letibot_http::HttpError::Status {
            code: self.status,
            body: self.body.clone(),
            retry_after: None,
        }
    }
}

/// The accounts whose key cannot pay, and when each last said so - keyed by
/// [`letibot_provider::presets::Preset::account`], the host and the key variable, so every preset
/// that routes to one account is one entry. A `402` is the ACCOUNT's, not one model's: the fallback
/// skips every name behind that key until a call on the account succeeds ([`account_answered`]).
/// Daemon-wide like the doors, for the same reason - the box holds one key per account.
static OUT: Mutex<BTreeMap<String, Kept>> = Mutex::new(BTreeMap::new());

/// The DOORS known to be out of balance, and when each said so - keyed by the door's own name,
/// because a door is what a spawn or a turn is refused on. A billing refusal is the one fact
/// about a provider that no wait and no retry changes: `429 (1113)` on `glm` is the pay-as-you-go
/// key's wallet, and four `task` spawns were started onto it and died before anything said so. The
/// mark lasts the daemon's life - time does not lift a balance - and is dropped only where the whole
/// table is ([`forget_daemon_wide_limits`]) or by a call on the account succeeding.
static BALANCE: Mutex<BTreeMap<String, Kept>> = Mutex::new(BTreeMap::new());

fn out() -> std::sync::MutexGuard<'static, BTreeMap<String, Kept>> {
    OUT.lock().unwrap_or_else(|e| e.into_inner())
}

fn balance() -> std::sync::MutexGuard<'static, BTreeMap<String, Kept>> {
    BALANCE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A daemon starts knowing none of this, and a test that runs many daemons' worth of scenarios
/// through one process starts each of them here: else the last one's spent account refuses the
/// next one's fallback. A test calls this only while it holds [`marks_are_mine`], because a clear
/// empties every other test's marks with its own.
pub fn forget_daemon_wide_limits() {
    #[cfg(test)]
    assert!(
        MARKS_MINE.with(|held| held.get()),
        "the daemon-wide door tables were cleared without `marks_are_mine()`: another test's marks \
         went with it, and a test that marks a door and then spawns is left asking a paid one"
    );
    trouble().clear();
    out().clear();
    balance().clear();
}

/// The ONE lock for these tables, and for the box's config a test repoints to feed them. The
/// tables are one per process, so a mutex per test file is not one lock: it lets one test clear
/// the marks another made a moment ago, and a spawn that was to be refused on them is admitted.
#[cfg(test)]
static MARKS_AT_A_TIME: Mutex<()> = Mutex::new(());

// Whether this thread holds `MARKS_AT_A_TIME`, which is what lets a clear tell an owner from a
// stranger. Thread-local because the guard and the clear are always on the test's own thread.
#[cfg(test)]
thread_local! {
    static MARKS_MINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Take [`MARKS_AT_A_TIME`] and start the scenario with the tables empty. Hold the answer for the
/// whole test: a mark lasts a daemon's life, and this process runs many daemons' worth of them.
#[cfg(test)]
pub(crate) fn marks_are_mine() -> MarksGuard {
    let guard = MARKS_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    MARKS_MINE.with(|held| held.set(true));
    forget_daemon_wide_limits();
    MarksGuard(guard)
}

/// The hold on [`MARKS_AT_A_TIME`]. Holding it is what marks this thread as the owner, and it goes
/// when the test does, panic or not.
#[cfg(test)]
pub(crate) struct MarksGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

#[cfg(test)]
impl Drop for MarksGuard {
    fn drop(&mut self) {
        MARKS_MINE.with(|held| held.set(false));
    }
}

/// The account behind a door refused a call for want of money.
pub(crate) fn note_account_out(account: &str, at: Kept) {
    out().insert(account.to_string(), at);
}

/// `door` refused a call because the account behind it cannot pay.
pub(crate) fn note_out_of_balance(door: &str, at: Kept) {
    balance().insert(door.to_string(), at);
}

/// A call on `account` succeeded: it can pay again, and every door behind it is back in. The doors
/// are the ones [`letibot_provider::presets::ALL`] routes to that account; a door a `providers.toml`
/// added is not in that list and keeps its mark until the daemon restarts, which is the safe way
/// round for a mark that only ever means *do not spend a call here*.
pub(crate) fn account_answered(account: &str) {
    out().remove(account);
    let doors: Vec<&'static str> = letibot_provider::presets::ALL
        .iter()
        .filter(|p| p.account() == account)
        .map(|p| p.name)
        .collect();
    let mut g = balance();
    for door in doors {
        g.remove(door);
    }
}

/// Is any account out? The cheap question an answered round asks before it resolves its own
/// account, which reads the providers file: nothing is looked up while nothing is out.
pub(crate) fn any_account_out() -> bool {
    !out().is_empty()
}

/// Is any door marked out of balance? The same cheap question, asked before a spawn resolves a door.
pub(crate) fn any_door_out_of_balance() -> bool {
    !balance().is_empty()
}

/// When the account behind `account` last said it cannot pay. `None` when that account can pay -
/// never refused, or answered since.
pub(crate) fn account_out(account: &str) -> Option<Kept> {
    out().get(account).cloned()
}

/// When `door` last said the account behind it cannot pay, and what it said. `None` for a door that
/// has never been refused for money, or one an account's success has let back in.
pub(crate) fn out_of_balance(door: &str) -> Option<Kept> {
    balance().get(door).cloned()
}

/// The refusal that says `door` cannot pay, when the daemon has been told it cannot: the door's own
/// mark first, then the ACCOUNT's, which is the wider fact - a `providers.toml` door is not in
/// `presets::ALL`, and a door nobody marked may still be behind a key another door spent. `account`
/// is asked only when the door itself is clear, because resolving it reads the providers file.
pub(crate) fn cannot_pay(door: &str, account: &dyn Fn() -> Option<String>) -> Option<Kept> {
    if let Some(said) = out_of_balance(door) {
        return Some(said);
    }
    if !any_account_out() {
        return None;
    }
    account_out(&account()?)
}

/// [`cannot_pay`], as the sentence a refusal or a spawn's answer says.
pub(crate) fn why_not(
    door: &str,
    account: &dyn Fn() -> Option<String>,
    now_ms: u64,
) -> Option<String> {
    if let Some(said) = out_of_balance(door) {
        return Some(out_of_balance_words(door, &said, now_ms));
    }
    let said = cannot_pay(door, account)?;
    Some(account_out_words(door, &said, now_ms))
}

/// Why a fallback name on `door` is skipped for its account's sake, in the picker's own words for
/// the refusal: `the account behind deepseek said balance exhausted - top up (402), 30m ago, and
/// every model on that key fails the same way until a call on it succeeds`.
pub(crate) fn account_out_words(door: &str, said: &Kept, now_ms: u64) -> String {
    format!(
        "the account behind {door} said {}{}, and every model on that key fails the same way \
         until a call on it succeeds",
        refusal_words(said.code()),
        usage_poll::age(said.at_ms, now_ms, usage_poll::EVERY)
    )
}

/// Why a spawn or a turn is not sent to `door`: `the door glm said balance exhausted / no resource
/// package - top up (1113) 5m ago, and no turn goes to it again while this daemon lives`.
pub(crate) fn out_of_balance_words(door: &str, said: &Kept, now_ms: u64) -> String {
    format!(
        "the door `{door}` said {}{}, and this daemon sends it no turn or spawn again while it \
         runs",
        refusal_words(said.code()),
        usage_poll::age(said.at_ms, now_ms, usage_poll::EVERY)
    )
}

pub(crate) fn snapshot() -> BTreeMap<String, Trouble> {
    trouble().clone()
}

/// The words for a refusal no wait lifts, by the GLM code that named it; a refusal without one
/// was about money. A code the vendor table can translate says the vendor's own message in
/// English (`1113` is 余额不足或无可用资源包,请充值, which a person cannot act on in the row it
/// arrives in); the rest keeps this file's short name for it, because those are about a plan rather
/// than a wallet and the sentence already says what to do.
fn refusal_words(code: Option<u16>) -> String {
    // The vendor's own message, in English, where the table carries the code: a row that says
    // `余额不足或无可用资源包,请充值` is one the operator cannot act on.
    let what = code
        .and_then(letibot_http::zai::meaning)
        .unwrap_or("no balance - top up");
    match code {
        Some(c) => format!("{what} ({c}) - will refuse"),
        None => format!("{what} - will refuse"),
    }
}

/// One door's line and how many thresholds it has reached (2 for limited or refused): the refusal
/// first, then a limit still in force, then its windows. `None` when nothing is known.
pub(crate) fn door_words(
    reading: Option<(&[Window], u64)>,
    t: Option<&Trouble>,
    th: &Thresholds,
    now_ms: u64,
    offset_s: &dyn Fn(u64) -> i64,
) -> Option<(usize, String)> {
    if let Some((code, at)) = t.and_then(|t| t.refused) {
        return Some((
            2,
            refusal_words(code) + &usage_poll::age(at, now_ms, usage_poll::EVERY),
        ));
    }
    let spent = reading.and_then(|(w, _)| {
        w.iter()
            .filter(|w| w.used >= 1.0)
            .filter_map(|w| w.reset_ms)
            .filter(|at| *at > now_ms)
            .max()
    });
    let named = t.and_then(|t| t.limited_until_ms).filter(|at| *at > now_ms);
    if let Some(until) = named.into_iter().chain(spent).max() {
        return Some((
            2,
            format!(
                "limited until {}",
                usage_poll::clock(until, now_ms, offset_s(until))
            ),
        ));
    }
    let (windows, at) = reading?;
    let (top, level) = letibot_provider::usage_warn::shown(windows, th)?;
    let mut parts = vec![usage_poll::label(
        top,
        now_ms,
        offset_s(top.reset_ms.unwrap_or(now_ms)),
    )];
    for w in windows.iter().filter(|w| !std::ptr::eq(*w, top)) {
        parts.push(format!("{} {}%", w.name, (w.used * 100.0).round() as i64));
    }
    Some((
        level,
        parts.join(" · ") + &usage_poll::age(at, now_ms, usage_poll::EVERY),
    ))
}

/// The `models.limits` row: one `<door> <level> <words>` choice per door the daemon knows anything
/// of. `None` when it knows nothing, so no door is drawn with a guessed figure.
pub(crate) fn limits_row(
    readings: &[(String, Vec<Window>, u64)],
    trouble: &BTreeMap<String, Trouble>,
    th: &dyn Fn(&str) -> Thresholds,
    now_ms: u64,
    offset_s: &dyn Fn(u64) -> i64,
) -> Option<SettingRow> {
    let mut doors: Vec<&str> = readings.iter().map(|(d, _, _)| d.as_str()).collect();
    doors.extend(trouble.keys().map(String::as_str));
    doors.sort_unstable();
    doors.dedup();
    let choices: Vec<String> = doors
        .into_iter()
        .filter_map(|door| {
            let reading = readings
                .iter()
                .find(|(d, _, _)| d == door)
                .map(|(_, w, at)| (w.as_slice(), *at));
            let (level, words) =
                door_words(reading, trouble.get(door), &th(door), now_ms, offset_s)?;
            Some(format!("{door} {level} {words}"))
        })
        .collect();
    (!choices.is_empty()).then(|| SettingRow {
        key: MODEL_LIMITS_KEY.into(),
        value: "one line per door: its usage, limit or refusal".into(),
        source: "the usage poll and this daemon's refusals".into(),
        editable: String::new(),
        choices,
        tools: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;
    const H: u64 = 3_600_000;

    fn utc(_: u64) -> i64 {
        0
    }

    fn w(name: &str, used: f64, reset_ms: Option<u64>) -> Window {
        Window {
            name: name.into(),
            used,
            reset_ms,
        }
    }

    fn words(reading: Option<(&[Window], u64)>, t: Option<&Trouble>) -> (usize, String) {
        door_words(reading, t, &Thresholds::default(), NOW, &utc).unwrap()
    }

    #[test]
    fn a_reading_is_every_window_with_the_shown_ones_reset() {
        let ws = [
            w("5h", 0.81, Some(NOW + H)),
            w("week", 0.4, Some(NOW + 50 * H)),
        ];
        let (level, s) = words(Some((&ws, NOW)), None);
        assert_eq!(s, "5h 81% · resets 09:00 · week 40%");
        assert_eq!(level, 1, "81% is past the 5h window's 80");
    }

    #[test]
    fn a_stale_reading_says_its_age() {
        let ws = [w("5h", 0.2, None)];
        assert_eq!(
            words(Some((&ws, NOW - 30 * 60_000)), None).1,
            "5h 20% (30m ago)"
        );
    }

    #[test]
    fn a_limit_in_force_beats_the_windows_and_a_spent_window_is_one() {
        let ws = [w("5h", 0.3, Some(NOW + H))];
        let t = Trouble {
            limited_until_ms: Some(NOW + 2 * H),
            refused: None,
        };
        assert_eq!(
            words(Some((&ws, NOW)), Some(&t)),
            (2, "limited until 10:00".into())
        );
        let spent = [w("5h", 1.0, Some(NOW + H))];
        assert_eq!(words(Some((&spent, NOW)), None).1, "limited until 09:00");
        let past = Trouble {
            limited_until_ms: Some(NOW - 1),
            refused: None,
        };
        assert_eq!(
            words(Some((&ws, NOW)), Some(&past)).1,
            "5h 30% · resets 09:00"
        );
    }

    #[test]
    fn a_billing_refusal_says_what_the_vendor_said_in_english() {
        let t = Trouble {
            limited_until_ms: None,
            refused: Some((Some(1113), NOW)),
        };
        assert_eq!(
            words(None, Some(&t)),
            (
                2,
                "balance exhausted / no resource package - top up (1113) - will refuse".into()
            )
        );
        let money = Trouble {
            limited_until_ms: None,
            refused: Some((None, NOW)),
        };
        assert_eq!(
            words(None, Some(&money)).1,
            "no balance - top up - will refuse"
        );
    }

    #[test]
    fn a_door_with_nothing_known_is_no_row() {
        let th = |_: &str| Thresholds::default();
        assert!(limits_row(&[], &BTreeMap::new(), &th, NOW, &utc).is_none());
        let readings = vec![("kimi-code".to_string(), vec![w("5h", 0.1, None)], NOW)];
        let mut t = BTreeMap::new();
        t.insert(
            "glm".to_string(),
            Trouble {
                limited_until_ms: None,
                refused: Some((Some(1113), NOW)),
            },
        );
        let r = limits_row(&readings, &t, &th, NOW, &utc).unwrap();
        assert_eq!(r.key, MODEL_LIMITS_KEY);
        assert_eq!(
            r.choices,
            [
                "glm 2 balance exhausted / no resource package - top up (1113) - will refuse",
                "kimi-code 0 5h 10%"
            ]
        );
    }
}
