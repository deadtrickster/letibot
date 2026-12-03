//! The door's published price window, as this session is shown and told it: the `models.price`
//! row a head draws in the model segment and in the picker, and one hub warning each time the
//! window turns.
//!
//! The hours are the provider's own data ([`letibot_provider::pricing`]), never a rule of this
//! tree: a door whose pricing has no time-of-day windows is `flat`, and a record that cannot be
//! read says so rather than passing for cheap. A plan's own windows - how much is spent, when the
//! plan resets - are [`super::usage`]'s and are never mixed into this: one is a price of a door,
//! the other a limit of a plan.

use super::*;
use crate::harness::usage::local_offset_s;
use letibot_sessionlog::protocol::SettingRow;

impl Harness {
    /// The door this session posts to, as a preset names it - `deepseek`, or `local` for the
    /// daemon's own server and a `[model."…"]` block with a url.
    pub(super) fn price_door(&self) -> String {
        match &self.cfg.provider {
            Some(pc) => pc.name.clone(),
            None => "local".to_string(),
        }
    }

    /// What this door costs at `now_ms`. `None` for a door the record prices not at all, which is
    /// every door whose price does not move with the hour.
    fn price_now(&self, now_ms: u64) -> Option<letibot_provider::pricing::Price> {
        let door = self.price_door();
        match letibot_provider::pricing::door(&door)? {
            letibot_provider::pricing::Door::Priced(p) => Some(p.at(now_ms)),
            // A record this tree will not trust names no price, and is not `flat`: the head is
            // told which of the two it is by the row, and told the reason here.
            letibot_provider::pricing::Door::Refused(_) => None,
        }
    }

    /// When this session's price window next turns, Unix millis: the deadline a court arms so the
    /// flip is said at the instant and not at the next turn. `None` for a door whose price is
    /// `flat` - nothing about it can turn.
    pub(crate) fn price_turns_at(&self) -> Option<u64> {
        match self.price_now(self.limit_now_ms())? {
            letibot_provider::pricing::Price::Flat => None,
            letibot_provider::pricing::Price::Peak { until_ms }
            | letibot_provider::pricing::Price::OffPeak { until_ms, .. } => Some(until_ms),
        }
    }

    /// Say the window if it has turned, once per turn, and keep the published row in step. Called
    /// on the idle pass and at a round boundary - the two places a session can be told anything
    /// without landing a row between a call and its result.
    ///
    /// **What is remembered is the STATE, never the words.** The words are a rendering of it: the
    /// clock names a weekday while the end is more than a day away and only the hour once it is
    /// nearer, so a window longer than a day - deepseek's weekend off-peak runs 63 hours - renders
    /// two ways while it stands. Keyed on the words, that threshold was read as a turn and the
    /// session was told `off-peak started` a second time, fifteen hours after it started.
    ///
    /// The first look of a daemon's life records the state and says nothing: a session that opened
    /// in the middle of a window was not told it "started".
    pub(crate) fn flush_price(&self) {
        let now = self.limit_now_ms();
        let door = self.price_door();
        let price = self.price_now(now);
        let turned = {
            let mut said = self.price_said.lock().unwrap_or_else(|e| e.into_inner());
            match said.insert(door.clone(), price) {
                // Never looked before: this look is the seed, and a seed says nothing.
                None => false,
                Some(was) => was != price,
            }
        };
        // Nothing turned: no frame and no sentence. The row itself is built at read time
        // (`install_limits_source`), so a head that asks always gets the state of the moment, and
        // its words move with the clock without anyone being told the window started again.
        let (true, Some(price)) = (turned, price) else {
            return;
        };
        // The row, pushed rather than stored: a head draws the model segment and its picker from
        // it, and a head that is not asking gets nothing from a store.
        self.session_registry.push_settings(&self.cfg.session_id);
        let Some(said) = letibot_provider::pricing::notice(price, now, local_offset_s(now)) else {
            return;
        };
        self.hub.warn("price_window", format!("{door}: {said}"));
    }
}

/// The row a head reads: one `<door> <level> <words>` choice per door this daemon can name, the
/// same shape as `models.limits` and parsed the same way. A door with no published windows is
/// `flat`; a door whose record cannot be read says that rather than passing for cheap.
pub(crate) fn price_row(
    doors: &[String],
    now_ms: u64,
    offset_s: &dyn Fn(u64) -> i64,
) -> Option<SettingRow> {
    use letibot_provider::pricing;
    let choices: Vec<String> = doors
        .iter()
        .map(|door| {
            let (level, words) = match pricing::door(door) {
                Some(pricing::Door::Priced(p)) => {
                    let price = p.at(now_ms);
                    (
                        pricing::level(price),
                        pricing::words(price, now_ms, offset_s(now_ms)),
                    )
                }
                Some(pricing::Door::Refused(why)) => (2, format!("pricing unreadable ({why})")),
                None => (3, "flat".to_string()),
            };
            format!("{door} {level} {words}")
        })
        .collect();
    (!choices.is_empty()).then(|| SettingRow {
        key: letibot_sessionlog::protocol::MODEL_PRICE_KEY.into(),
        value: "one line per door: its price window now, or flat".into(),
        source:
            "the provider's published pricing, dated (crates/provider/data/pricing-windows.json)"
                .into(),
        editable: String::new(),
        choices,
        tools: Vec::new(),
    })
}

/// Every door worth a line: the presets this box knows, its own server, and the door this session
/// is actually on - a `[provider.…]` block the preset table never heard of still gets said `flat`
/// rather than left out, because a door a head cannot find reads as one nobody asked about.
pub(crate) fn doors_to_price(mine: &str, file: Option<&std::path::Path>) -> Vec<String> {
    let mut doors: Vec<String> = letibot_provider::registry::all(file)
        .into_iter()
        .map(|p| p.name.to_string())
        .collect();
    doors.push("local".to_string());
    doors.push(mine.to_string());
    doors.sort();
    doors.dedup();
    doors
}
