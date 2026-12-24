//! ISO-8601 UTC to unix ms, the one shape `needs.by` takes. No time crate: a placement holds no
//! clock, and the caller hands `now` in.

/// `YYYY-MM-DDTHH:MM[:SS][.fff]Z` (the `Z` may be left out; it is UTC either way).
pub fn parse_utc(s: &str) -> Option<u64> {
    let s = s.trim();
    let s = s
        .strip_suffix('Z')
        .or_else(|| s.strip_suffix('z'))
        .unwrap_or(s);
    let (date, time) = s.split_once(['T', 't', ' '])?;
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let mo: u32 = d.next()?.parse().ok()?;
    let da: u32 = d.next()?.parse().ok()?;
    if d.next().is_some() || !(1..=12).contains(&mo) || !(1..=31).contains(&da) {
        return None;
    }
    let mut t = time.split(':');
    let h: u64 = t.next()?.parse().ok()?;
    let mi: u64 = t.next()?.parse().ok()?;
    let sec: f64 = match t.next() {
        Some(x) => x.parse().ok()?,
        None => 0.0,
    };
    if t.next().is_some() || h > 23 || mi > 59 || !(0.0..61.0).contains(&sec) {
        return None;
    }
    let days = days_from_civil(y, mo, da);
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400_000 + h * 3_600_000 + mi * 60_000 + (sec * 1000.0) as u64)
}

/// Howard Hinnant's days-from-civil, proleptic Gregorian.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::parse_utc;

    #[test]
    fn the_design_example_parses_to_its_unix_ms() {
        // date -u -d 2026-12-24T08:00Z +%s = 1798099200
        assert_eq!(parse_utc("2026-12-24T08:00Z"), Some(1_798_099_200_000));
        assert_eq!(parse_utc("1970-01-01T00:00:01Z"), Some(1000));
        assert_eq!(parse_utc("2026-12-24T08:00:30.5Z"), Some(1_798_099_230_500));
    }

    #[test]
    fn a_shape_that_is_not_a_time_is_none() {
        for bad in [
            "tomorrow",
            "2026-13-01T00:00Z",
            "2026-12-24",
            "2026-12-24T25:00Z",
        ] {
            assert_eq!(parse_utc(bad), None, "{bad}");
        }
    }
}
