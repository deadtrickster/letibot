//! Parsers for a log's tail: the named `rsync-progress2` and `counter`, or `{"regex": ...}` with
//! named groups. The last line that matches wins.

use serde_json::{Map, Value, json};

/// How many of the last lines a `lines` binding shows.
pub const TAIL_LINES: usize = 12;

/// The fields a tail yields: `last_line`, `lines`, and whatever the parser reads.
pub fn tail_fields(text: &str, parse: &Value) -> Map<String, Value> {
    let lines: Vec<&str> = text
        .split(['\r', '\n'])
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let mut out = Map::new();
    out.insert(
        "last_line".into(),
        json!(lines.last().copied().unwrap_or_default()),
    );
    for l in lines.iter().rev() {
        if let Some(found) = parse_line(l, parse) {
            out.extend(found);
            break;
        }
    }
    let from = lines.len().saturating_sub(TAIL_LINES);
    out.insert("lines".into(), json!(lines[from..]));
    out
}

fn parse_line(line: &str, parse: &Value) -> Option<Map<String, Value>> {
    match parse {
        Value::String(name) if name == "rsync-progress2" => rsync_progress2(line),
        Value::String(name) if name == "counter" => counter(line),
        Value::Object(o) => named(line, o.get("regex")?.as_str()?),
        _ => None,
    }
}

/// A regex with named groups: each group is a field, a number when it reads as one.
pub fn named(line: &str, pattern: &str) -> Option<Map<String, Value>> {
    let re = regex::Regex::new(pattern).ok()?;
    let caps = re.captures(line)?;
    let mut out = Map::new();
    for name in re.capture_names().flatten() {
        if let Some(m) = caps.name(name) {
            let v = m.as_str().trim();
            out.insert(
                name.to_string(),
                match v.replace(',', "").parse::<f64>() {
                    Ok(x) if x.is_finite() => json!(x),
                    _ => json!(v),
                },
            );
        }
    }
    Some(out)
}

/// Is `pattern` a regex this parser can use.
pub fn regex_ok(pattern: &str) -> Result<(), String> {
    regex::Regex::new(pattern)
        .map(|_| ())
        .map_err(|e| format!("regex {pattern:?}: {e}"))
}

/// `rsync --info=progress2`: `  1,234,567  45%   52.31MB/s    0:01:23 (xfr#1, to-chk=0/1)`.
/// Separators follow the locale, newer rsync appends `B`, `-h` prints `1.23G`, and at 100% the
/// time is elapsed rather than left.
pub fn rsync_progress2(line: &str) -> Option<Map<String, Value>> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let pct_at = words
        .iter()
        .position(|w| w.ends_with('%') && w[..w.len() - 1].parse::<u32>().is_ok())?;
    if pct_at == 0 || words.len() < pct_at + 3 {
        return None;
    }
    let percent: u32 = words[pct_at].trim_end_matches('%').parse().ok()?;
    let bytes = rsync_bytes(words[pct_at - 1])?;
    let rate = words[pct_at + 1];
    if !rate.ends_with("/s") {
        return None;
    }
    let eta = words[pct_at + 2];
    let eta_s = hms(eta)?;
    let mut out = Map::new();
    out.insert("bytes".into(), json!(bytes));
    out.insert("percent".into(), json!(percent));
    out.insert("rate".into(), json!(rate));
    out.insert("eta".into(), json!(eta));
    out.insert(
        "eta_s".into(),
        json!(if percent >= 100 { 0 } else { eta_s }),
    );
    Some(out)
}

fn rsync_bytes(word: &str) -> Option<u64> {
    let w = word.trim_end_matches('B');
    let (num, unit) = match w.chars().last()? {
        c @ ('k' | 'K' | 'M' | 'G' | 'T') => (&w[..w.len() - 1], Some(c)),
        _ => (w, None),
    };
    match unit {
        None => {
            let digits: String = num.chars().filter(char::is_ascii_digit).collect();
            if digits.is_empty()
                || num
                    .chars()
                    .any(|c| !(c.is_ascii_digit() || c == ',' || c == '.'))
            {
                return None;
            }
            digits.parse().ok()
        }
        Some(u) => {
            let x: f64 = num.replace(',', ".").parse().ok()?;
            let pow = match u {
                'k' | 'K' => 1,
                'M' => 2,
                'G' => 3,
                _ => 4,
            };
            Some((x * 1024f64.powi(pow)).round() as u64)
        }
    }
}

fn hms(s: &str) -> Option<u64> {
    let p: Vec<u64> = s
        .split(':')
        .map(|x| x.parse().ok())
        .collect::<Option<_>>()?;
    match p.as_slice() {
        [h, m, s] => Some(h * 3600 + m * 60 + s),
        [m, s] => Some(m * 60 + s),
        _ => None,
    }
}

/// `12/340`: done of total, and the percent.
pub fn counter(line: &str) -> Option<Map<String, Value>> {
    let slash = line.find('/')?;
    let left = line[..slash].trim_end();
    let right = line[slash + 1..].trim_start();
    let d_start = left
        .rfind(|c: char| !c.is_ascii_digit())
        .map_or(0, |i| i + 1);
    let done: u64 = left[d_start..].parse().ok()?;
    let t_end = right
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(right.len());
    let total: u64 = right[..t_end].parse().ok()?;
    if total == 0 {
        return None;
    }
    let mut out = Map::new();
    out.insert("done".into(), json!(done));
    out.insert("total".into(), json!(total));
    out.insert(
        "percent".into(),
        json!((done as f64 / total as f64 * 1000.0).round() / 10.0),
    );
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rsync_progress2_reads_every_spelling() {
        let m =
            rsync_progress2("  1,234,567  45%   52.31MB/s    0:01:23 (xfr#1, to-chk=0/1)").unwrap();
        assert_eq!(m["bytes"], 1_234_567);
        assert_eq!(m["percent"], 45);
        assert_eq!(m["rate"], "52.31MB/s");
        assert_eq!(m["eta_s"], 83);
        let m = rsync_progress2("1.234.567B 45% 52,31MB/s 0:01:23").unwrap();
        assert_eq!(m["bytes"], 1_234_567);
        let m = rsync_progress2("  1.23G  45%  52.31MB/s  0:01:23").unwrap();
        assert_eq!(m["bytes"], 1_320_702_444);
        let m =
            rsync_progress2("6,700,000,000 100%  60.00MB/s  0:06:29 (xfr#1, to-chk=0/1)").unwrap();
        assert_eq!(m["eta_s"], 0, "at 100% the time is elapsed");
        assert!(rsync_progress2("sending incremental file list").is_none());
    }

    #[test]
    fn the_last_matching_line_wins_and_carriage_returns_split_lines() {
        let text =
            "sending\r  100  1%  1.00MB/s  0:01:00\r  5,000  50%  2.00MB/s  0:00:30\rnoise\n";
        let f = tail_fields(text, &json!("rsync-progress2"));
        assert_eq!(f["percent"], 50);
        assert_eq!(f["last_line"], "noise");
        assert_eq!(f["lines"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn counter_and_regex() {
        let m = counter("tests 12/340 passed").unwrap();
        assert_eq!(
            (m["done"].clone(), m["total"].clone()),
            (json!(12), json!(340))
        );
        let parse = json!({"regex": r"step (?<done>\d+) of (?<total>\d+)"});
        let f = tail_fields("step 2 of 9\nstep 3 of 9: build\nlinking", &parse);
        assert_eq!(f["done"], 3.0);
        assert_eq!(f["total"], 9.0);
        let m = named(
            "load=1.5 host=lab1x1",
            r"load=(?<load>\S+) host=(?<host>\S+)",
        )
        .unwrap();
        assert_eq!(m["host"], "lab1x1");
        assert_eq!(m["load"], 1.5);
        assert!(named("nothing", "a (?<x>.) b").is_none());
    }
}
