//! `/usage`: token use over this box's model rounds, as `letibot usage` prints it, asked of the
//! daemon (`ClientFrame::Usage`, protocol 99) and drawn as one block per group - the group, then
//! its tokens and what they cost - so the same rows read at 80 columns and at 200.

use super::*;
use crate::ui::render::{row, trim_to};
use letibot_metrics::usage::{By, Report, Row};
use rano::style::Role;

/// The daemon's answer to the `/usage` ask that is on the screen.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UsageAnswer {
    pub since: String,
    pub by: By,
    pub report: Option<Report>,
    pub why: Option<String>,
    pub at_ms: u64,
}

/// `108,694,549,892`: a count a person reads in threes. The shell verb prints the bare number; a
/// screen has the columns to spare and the reader does not.
pub(crate) fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl App {
    /// `/usage [SPAN] [model|folder|session|day]`: the pane over that ask, the verb's own defaults
    /// (`24h`, by model). A daemon below `USAGE_SINCE` is refused by name, before a frame it cannot
    /// parse would end the connection; the ask is recorded so the answer is matched to it alone.
    pub(crate) fn usage_command(&mut self, rest: &str) -> Option<Action> {
        let mut since = "24h".to_string();
        let mut by = By::Model;
        for word in rest.split_whitespace() {
            if let Ok(b) = By::parse(word) {
                by = b;
            } else if letibot_metrics::usage::parse_since(word).is_ok() {
                since = word.to_string();
            } else {
                self.say(&format!(
                    "/usage: `{word}` is neither a span (24h, 2d, all) nor a grouping (model, \
                     folder, session, day)"
                ));
                return None;
            }
        }
        // Bare, over the pane already in front, it is the toggle every other verb is; with a span
        // or a grouping it is a new ask, and the pane reads what that one answers.
        if rest.trim().is_empty() && self.top_surface() == Some(Surface::Usage) {
            self.close_surface(Surface::Usage);
            return None;
        }
        self.usage_asked = (since, by);
        self.usage_answer = None;
        if let Some(d) = self.daemon_protocol
            && d < letibot_sessionlog::protocol::USAGE_SINCE
        {
            self.say(&format!(
                "this daemon speaks protocol {d} and /usage needs {}: restart it and ask again",
                letibot_sessionlog::protocol::USAGE_SINCE
            ));
            return None;
        }
        self.open_surface(Surface::Usage)
    }

    /// The pane's rows: the heading, one block per group and the total - or the daemon's sentence
    /// where it could not read the file, or the word that it is asking. The screen wraps them, so
    /// the rows fit every width; a group's NAME is cut with an ellipsis, since a path has no spaces.
    pub(crate) fn usage_lines(&self, w: usize) -> Vec<String> {
        let p = self.cfg.palette();
        let mut rows: Vec<String> = Vec::new();
        let (since, by) = &self.usage_asked;
        let heading = format!("token use by {}, last {}", by.word(), since);
        let Some(answer) = &self.usage_answer else {
            rows.push(row(&rano::agent::text::one(heading, Role::Strong), p));
            rows.push(row(
                &rano::agent::text::one(
                    "asking the daemon - the answer is a frame away",
                    Role::Faint,
                ),
                p,
            ));
            return rows;
        };
        let Some(report) = &answer.report else {
            rows.push(row(&rano::agent::text::one(heading, Role::Strong), p));
            rows.push(row(
                &rano::agent::text::one(
                    answer
                        .why
                        .clone()
                        .unwrap_or_else(|| "the daemon said nothing".into()),
                    Role::Faint,
                ),
                p,
            ));
            return rows;
        };
        let oldest = report
            .oldest_ms
            .map(|ms| format!("; the file's rounds go back to {}", stamp(ms)))
            .unwrap_or_default();
        rows.push(row(
            &rano::agent::text::one(
                format!("{heading}: {} rounds{oldest}", grouped(report.total.rounds)),
                Role::Strong,
            ),
            p,
        ));
        rows.push(row(
            &rano::agent::text::one(
                "cost is over the rounds that carried a price; unpriced rounds are a local door's, \
                 or a model nobody prices",
                Role::Faint,
            ),
            p,
        ));
        for r in &report.rows {
            let key = usage_key(r, by, &self.home);
            self.usage_block(&mut rows, &trim_to(&key, w), r, w);
        }
        self.usage_block(&mut rows, "total", &report.total, w);
        rows
    }

    /// One group: its name, then its numbers over as many lines as they take.
    fn usage_block(&self, rows: &mut Vec<String>, key: &str, r: &Row, w: usize) {
        let p = self.cfg.palette();
        let hit = r
            .cache_hit()
            .map(|h| format!(" ({:.2}%)", h * 100.0))
            .unwrap_or_default();
        let cost = match r.cost_usd() {
            Some(c) => format!(
                "cost ${c:.4} over {} priced rounds",
                grouped(r.priced_rounds)
            ),
            None => "no price on any round".to_string(),
        };
        let unpriced = r.rounds - r.priced_rounds;
        rows.push(row(
            &rano::agent::text::one(key.to_string(), Role::Strong),
            p,
        ));
        let numbers = usage_wrap(
            &[
                format!("rounds {}", grouped(r.rounds)),
                format!("input {}", grouped(r.input)),
                format!("cached {}{hit}", grouped(r.cached)),
                format!("re-prefill {}", grouped(r.reprefill())),
                format!("output {}", grouped(r.output)),
            ],
            w,
        );
        for line in numbers {
            rows.push(row(&rano::agent::text::one(line, Role::Plain), p));
        }
        let mut paid = vec![cost];
        if unpriced > 0 {
            paid.push(format!("{} unpriced", grouped(unpriced)));
        }
        for line in usage_wrap(&paid, w) {
            rows.push(row(&rano::agent::text::one(line, Role::Faint), p));
        }
    }
}

/// A block's items over as many lines as the pane gives them: the separator goes BETWEEN two
/// items on one line and a break happens before it, so no line ends on a dangling `·`; every row
/// carries the block's two-space indent, which the screen's own wrap would drop on the tail.
fn usage_wrap(items: &[String], w: usize) -> Vec<String> {
    const INDENT: &str = "  ";
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut width = INDENT.len();
    for item in items {
        let need = if line.is_empty() {
            item.chars().count()
        } else {
            3 + item.chars().count()
        };
        if !line.is_empty() && width + need > w {
            out.push(format!("{INDENT}{line}"));
            line.clear();
            width = INDENT.len();
        }
        if !line.is_empty() {
            line.push_str(" · ");
        }
        line.push_str(item);
        width += need;
    }
    if !line.is_empty() {
        out.push(format!("{INDENT}{line}"));
    }
    out
}

/// A row's name as the pane spells it: a session's with its title, a folder's with `~` for home.
fn usage_key(r: &Row, by: &By, home: &str) -> String {
    match (by, &r.title) {
        (By::Session, Some(t)) if !t.trim().is_empty() => format!("{} {}", r.key, t.trim()),
        (By::Folder, _) if !home.is_empty() => match r.key.strip_prefix(home) {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
            _ => r.key.clone(),
        },
        _ => r.key.clone(),
    }
}

/// A unix millisecond as `YYYY-MM-DD HH:MM` in this box's zone, the way the shell verb's title
/// does it (`crates/letibot/src/usage.rs`).
fn stamp(ms: u64) -> String {
    let secs = (ms / 1000) as libc::time_t;
    // SAFETY: `localtime_r` writes into `tm` and reads `secs`; both are owned here.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return ms.to_string();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}
