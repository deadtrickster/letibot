//! Triggers: five-field cron and fixed intervals. Slots are computed, never remembered, so a
//! restart only needs the last slot it acted on.

use std::time::Duration;

/// Which clock a cron line is read against. Local is the box's own zone; tests use UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Local,
    Utc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trigger {
    Cron(Cron),
    Every(Duration),
}

impl Trigger {
    /// `cron M H DOM MON DOW` or `every 6h`. Event triggers are refused by name until slice 2.
    pub fn parse(text: &str) -> Result<Trigger, String> {
        let t = text.trim();
        if let Some(rest) = t.strip_prefix("cron ") {
            return Cron::parse(rest).map(Trigger::Cron);
        }
        if let Some(rest) = t.strip_prefix("every ") {
            let span = letibot_paths::parse_span(rest)?;
            if span < Duration::from_secs(60) {
                return Err(format!("`{t}`: an interval under a minute is refused"));
            }
            return Ok(Trigger::Every(span));
        }
        if t.starts_with("on ") {
            return Err(format!(
                "`{t}`: event triggers are not built yet, only `cron ...` and `every ...`"
            ));
        }
        Err(format!(
            "`{t}` is not a trigger: write `cron 0 2 * * *` or `every 6h`"
        ))
    }

    /// The first slot strictly after `after_ms`.
    pub fn next_after(&self, after_ms: u64, zone: Zone) -> Option<u64> {
        match self {
            Trigger::Every(d) => Some(after_ms + d.as_millis() as u64),
            Trigger::Cron(c) => c
                .next_after((after_ms / 1000) as i64, zone)
                .map(|s| s as u64 * 1000),
        }
    }

    /// The slots in `(after_ms, now_ms]`: how many, and the newest. Counting stops at a cap so a
    /// minute cron after a year away does not spin.
    pub fn due(&self, after_ms: u64, now_ms: u64, zone: Zone) -> Option<(u64, u64)> {
        if let Trigger::Every(d) = self {
            let step = d.as_millis() as u64;
            if now_ms < after_ms + step {
                return None;
            }
            let n = (now_ms - after_ms) / step;
            return Some((n, after_ms + n * step));
        }
        let mut slot = self.next_after(after_ms, zone)?;
        if slot > now_ms {
            return None;
        }
        let mut n = 1;
        while n < 100_000 {
            match self.next_after(slot, zone) {
                Some(s) if s <= now_ms => {
                    slot = s;
                    n += 1;
                }
                _ => break,
            }
        }
        Some((n, slot))
    }
}

/// One cron line as bit sets. Day-of-month and day-of-week match either one when both are
/// restricted, as every cron since Vixie does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    min: u64,
    hour: u32,
    dom: u32,
    mon: u16,
    dow: u8,
    dom_any: bool,
    dow_any: bool,
}

fn field(text: &str, lo: u32, hi: u32, what: &str) -> Result<(u64, bool), String> {
    let mut bits = 0u64;
    let any = text == "*";
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (
                r,
                s.parse::<u32>()
                    .ok()
                    .filter(|s| *s > 0)
                    .ok_or_else(|| format!("{what} `{part}`: the step is not a number"))?,
            ),
            None => (part, 1),
        };
        let (a, b) = if range == "*" {
            (lo, hi)
        } else if let Some((a, b)) = range.split_once('-') {
            let num = |s: &str| {
                s.parse::<u32>()
                    .map_err(|_| format!("{what} `{part}`: not a number"))
            };
            (num(a)?, num(b)?)
        } else {
            let a = range
                .parse::<u32>()
                .map_err(|_| format!("{what} `{part}`: not a number"))?;
            (a, if step > 1 { hi } else { a })
        };
        if a < lo || b > hi || a > b {
            return Err(format!("{what} `{part}`: outside {lo}-{hi}"));
        }
        let mut v = a;
        while v <= b {
            bits |= 1 << v;
            v += step;
        }
    }
    Ok((bits, any))
}

impl Cron {
    pub fn parse(text: &str) -> Result<Cron, String> {
        let f: Vec<&str> = text.split_whitespace().collect();
        if f.len() != 5 {
            return Err(format!(
                "`cron {text}`: five fields - minute hour day-of-month month day-of-week"
            ));
        }
        let (min, _) = field(f[0], 0, 59, "minute")?;
        let (hour, _) = field(f[1], 0, 23, "hour")?;
        let (dom, dom_any) = field(f[2], 1, 31, "day of month")?;
        let (mon, _) = field(f[3], 1, 12, "month")?;
        let (mut dow, dow_any) = field(f[4], 0, 7, "day of week")?;
        if dow & (1 << 7) != 0 {
            dow |= 1;
        }
        Ok(Cron {
            min,
            hour: hour as u32,
            dom: dom as u32,
            mon: mon as u16,
            dow: (dow & 0x7f) as u8,
            dom_any,
            dow_any,
        })
    }

    fn day_ok(&self, c: &Civil) -> bool {
        let dom = self.dom & (1 << c.day) != 0;
        let dow = self.dow & (1 << c.wday) != 0;
        match (self.dom_any, self.dow_any) {
            (true, true) => true,
            (false, true) => dom,
            (true, false) => dow,
            (false, false) => dom || dow,
        }
    }

    /// The first matching minute strictly after `t` (epoch seconds), searched by month, day and
    /// hour jumps. `None` for a line that matches nothing within eight years (`30 2 31 2 *`).
    pub fn next_after(&self, t: i64, zone: Zone) -> Option<i64> {
        let mut t = t - t.rem_euclid(60) + 60;
        for _ in 0..200_000 {
            let c = civil(t, zone)?;
            if self.mon & (1 << c.mon) == 0 {
                t = from_civil(zone, c.year, c.mon + 1, 1, 0, 0)?;
            } else if !self.day_ok(&c) {
                t = from_civil(zone, c.year, c.mon, c.day + 1, 0, 0)?;
            } else if self.hour & (1 << c.hour) == 0 {
                t = from_civil(zone, c.year, c.mon, c.day, c.hour + 1, 0)?;
            } else if self.min & (1 << c.min) == 0 {
                t += 60;
            } else {
                return Some(t);
            }
        }
        None
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Civil {
    pub year: i32,
    pub mon: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    pub wday: u32,
}

pub fn civil(t: i64, zone: Zone) -> Option<Civil> {
    // SAFETY: `tm` is zeroed and owned here; the `_r` forms write only into it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let secs = t as libc::time_t;
    let ok = unsafe {
        match zone {
            Zone::Local => !libc::localtime_r(&secs, &mut tm).is_null(),
            Zone::Utc => !libc::gmtime_r(&secs, &mut tm).is_null(),
        }
    };
    ok.then(|| Civil {
        year: tm.tm_year + 1900,
        mon: (tm.tm_mon + 1) as u32,
        day: tm.tm_mday as u32,
        hour: tm.tm_hour as u32,
        min: tm.tm_min as u32,
        wday: tm.tm_wday as u32,
    })
}

/// Fields may overflow (day 32, month 13): `mktime`/`timegm` normalise them.
fn from_civil(zone: Zone, year: i32, mon: u32, day: u32, hour: u32, min: u32) -> Option<i64> {
    // SAFETY: `tm` is zeroed and owned here; both calls only read and normalise it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year - 1900;
    tm.tm_mon = mon as i32 - 1;
    tm.tm_mday = day as i32;
    tm.tm_hour = hour as i32;
    tm.tm_min = min as i32;
    tm.tm_isdst = -1;
    let t = unsafe {
        match zone {
            Zone::Local => libc::mktime(&mut tm),
            Zone::Utc => libc::timegm(&mut tm),
        }
    };
    (t != -1).then_some(t as i64)
}

/// `YYYY-MM-DD HH:MM` in the box's zone, for rows a person reads.
pub fn stamp(ms: u64) -> String {
    match civil((ms / 1000) as i64, Zone::Local) {
        Some(c) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            c.year, c.mon, c.day, c.hour, c.min
        ),
        None => format!("{ms}ms"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;
    // A Friday at midnight UTC, so a weekday rule can be checked.
    const XMAS: i64 = 1_798_156_800;

    #[test]
    fn a_daily_line_fires_at_its_hour() {
        let c = Cron::parse("30 4 * * *").unwrap();
        assert_eq!(c.next_after(XMAS, Zone::Utc), Some(XMAS + 4 * 3600 + 1800));
        assert_eq!(
            c.next_after(XMAS + 4 * 3600 + 1800, Zone::Utc),
            Some(XMAS + DAY + 4 * 3600 + 1800)
        );
    }

    #[test]
    fn steps_lists_and_weekdays() {
        let c = Cron::parse("*/15 * * * *").unwrap();
        assert_eq!(c.next_after(XMAS + 60, Zone::Utc), Some(XMAS + 900));
        // Monday 02:00; the 25th is a Friday, so the next Monday is the 28th.
        let c = Cron::parse("0 2 * * 1").unwrap();
        assert_eq!(c.next_after(XMAS, Zone::Utc), Some(XMAS + 3 * DAY + 7200));
        let c = Cron::parse("0 2 * * 7").unwrap();
        assert_eq!(c.next_after(XMAS, Zone::Utc), Some(XMAS + 2 * DAY + 7200));
        let c = Cron::parse("0 0 1 1 *").unwrap();
        let ny = c.next_after(XMAS, Zone::Utc).unwrap();
        assert_eq!(ny, XMAS + 7 * DAY);
    }

    #[test]
    fn bad_lines_are_refused() {
        for bad in [
            "* * * *",
            "60 * * * *",
            "* 24 * * *",
            "a * * * *",
            "*/0 * * * *",
        ] {
            assert!(Cron::parse(bad).is_err(), "{bad}");
        }
        assert!(Trigger::parse("on landed main").is_err());
        assert!(Trigger::parse("every 10s").is_err());
        assert_eq!(
            Trigger::parse("every 6h").unwrap(),
            Trigger::Every(Duration::from_secs(6 * 3600))
        );
    }

    #[test]
    fn due_counts_the_slots_and_names_the_newest() {
        let t = Trigger::parse("cron 0 2 * * *").unwrap();
        let after = XMAS as u64 * 1000;
        let now = (XMAS + 3 * DAY + 3600) as u64 * 1000;
        assert_eq!(
            t.due(after, now, Zone::Utc),
            Some((3, (XMAS + 2 * DAY + 7200) as u64 * 1000))
        );
        assert_eq!(t.due(after, after + 1000, Zone::Utc), None);
        let e = Trigger::parse("every 1h").unwrap();
        assert_eq!(
            e.due(0, 3 * 3_600_000 + 5, Zone::Utc),
            Some((3, 3 * 3_600_000))
        );
    }
}
