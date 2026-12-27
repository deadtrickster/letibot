//! Token use by model, folder, session or day: the `round` rows of `metrics.db` summed, with the
//! cache's share and the cost where a price is known. The one reader behind `letibot usage`, the
//! head API's `GET /v1/usage` and the TUI's `/usage`, so no two of them count a token differently.

use serde::{Deserialize, Serialize};

/// What the rows are grouped by. The words are the CLI's `--by`, the API's `by` and the wire's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum By {
    Model,
    Folder,
    Session,
    Day,
}

impl By {
    pub fn parse(word: &str) -> Result<By, String> {
        match word.trim() {
            "model" => Ok(By::Model),
            "folder" => Ok(By::Folder),
            "session" => Ok(By::Session),
            "day" => Ok(By::Day),
            other => Err(format!(
                "`{other}` is not a grouping - try model, folder, session or day"
            )),
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            By::Model => "model",
            By::Folder => "folder",
            By::Session => "session",
            By::Day => "day",
        }
    }
}

/// A round whose group the file cannot name: a session the index has no row for, a round with no
/// model. One spelling, so a reader can tell it from a folder that happens to be called that.
pub const NONE: &str = "(none)";

/// `2d`, `12h`, `30m`, `90s`, `all` → milliseconds back from now (`all` is everything). The span's
/// one parser, here and not behind the `store` feature, so a head that names a span before it asks
/// needs no SQLite.
pub fn parse_since(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if s == "all" {
        return Ok(u64::MAX);
    }
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = num
        .parse()
        .map_err(|_| format!("`{s}` is not a span — try 2d, 12h, 30m or all"))?;
    let per = match unit {
        "d" => 86_400_000,
        "h" | "" => 3_600_000,
        "m" => 60_000,
        "s" => 1_000,
        _ => return Err(format!("`{s}`: the unit is d, h, m or s")),
    };
    Ok(n.saturating_mul(per))
}

/// The `ts_ms` floor for a span back from `now`.
pub fn floor(now_ms: u64, back_ms: u64) -> i64 {
    now_ms.saturating_sub(back_ms) as i64
}

/// One group's tokens. `input` is the prompt as the provider counted it, cached tokens included;
/// `cached` is the part of it the prefix cache served, so `input - cached` is what was prefilled
/// again.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Row {
    /// A model, a folder, a session id or a day.
    pub key: String,
    /// A session row's title as the index holds it; nothing on any other grouping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub rounds: u64,
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    /// Micro-USD over the rounds that carried a price.
    pub cost_micros_usd: u64,
    /// How many of `rounds` carried a price. A local door's rounds carry none: unpriced is not
    /// free, so it is counted and not read as zero cost.
    pub priced_rounds: u64,
}

impl Row {
    /// The prompt tokens prefilled again rather than served from the cache.
    pub fn reprefill(&self) -> u64 {
        self.input.saturating_sub(self.cached)
    }

    /// The cached share of the input, `None` when nothing was sent.
    pub fn cache_hit(&self) -> Option<f64> {
        (self.input > 0).then(|| self.cached as f64 / self.input as f64)
    }

    /// What the priced rounds cost, `None` when no round carried a price.
    pub fn cost_usd(&self) -> Option<f64> {
        (self.priced_rounds > 0).then(|| self.cost_micros_usd as f64 / 1e6)
    }

    /// Sum another row in. The report's total is its rows added, never a second query that could
    /// read a different file.
    pub fn add(&mut self, other: &Row) {
        self.rounds += other.rounds;
        self.input += other.input;
        self.cached += other.cached;
        self.output += other.output;
        self.cost_micros_usd += other.cost_micros_usd;
        self.priced_rounds += other.priced_rounds;
    }
}

/// One reading of the file: the rows of one grouping over one span, and their sum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub by: By,
    /// The `ts_ms` floor the rows were read from.
    pub since_ms: i64,
    /// The oldest round read, so a reader can say how far back the file goes: raw rows are kept
    /// `[metrics] keep_days` and then only as `daily` sums. `None` when no row was in the span.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_ms: Option<u64>,
    /// By input descending; a day's rows oldest first.
    pub rows: Vec<Row>,
    /// Every row added, under the key `total`.
    pub total: Row,
}

/// The reader: `metrics.db` opened read-only, the sessions index attached beside it.
#[cfg(feature = "store")]
pub mod read {
    use std::path::Path;

    use rusqlite::{Connection, params};

    use super::{By, NONE, Report, Row};

    /// Open the metrics file read-only with its views, and attach the sessions index beside it as
    /// `s` when a path is given: a session's folder and title are the store's facts, joined rather
    /// than copied (`docs/metrics.md` 2.1). The attachment is read-only with the connection.
    pub fn open(metrics: &Path, sessions: Option<&Path>) -> Result<Connection, String> {
        let c = crate::stats::open(metrics)?;
        if let Some(s) = sessions {
            if !s.exists() {
                return Err(format!(
                    "no sessions index at {} - a session's folder is read from it",
                    s.display()
                ));
            }
            let quoted = s.display().to_string().replace('\'', "''");
            c.execute_batch(&format!("ATTACH DATABASE '{quoted}' AS s"))
                .map_err(|e| format!("{}: {e}", s.display()))?;
        }
        Ok(c)
    }

    /// Whether the sessions index is attached, which `by folder` needs and `by session` reads a
    /// title from.
    fn has_sessions(c: &Connection) -> bool {
        c.prepare("SELECT 1 FROM s.session LIMIT 1").is_ok()
    }

    /// The rows of one grouping since `since_ms`.
    pub fn read(c: &Connection, since_ms: i64, by: By) -> Result<Report, String> {
        let sessions = has_sessions(c);
        let (key, title, join) = match by {
            By::Model => (
                format!("COALESCE(NULLIF(e.name, ''), '{NONE}')"),
                "NULL".to_string(),
                String::new(),
            ),
            By::Folder => {
                if !sessions {
                    return Err(
                        "by folder needs the sessions index: open the file with one beside it"
                            .to_string(),
                    );
                }
                (
                    format!("COALESCE(NULLIF(s.workspace_root, ''), '{NONE}')"),
                    "NULL".to_string(),
                    "LEFT JOIN s.session s ON s.id = e.session_id".to_string(),
                )
            }
            By::Session => (
                format!("COALESCE(NULLIF(e.session_id, ''), '{NONE}')"),
                if sessions { "s.title" } else { "NULL" }.to_string(),
                if sessions {
                    "LEFT JOIN s.session s ON s.id = e.session_id"
                } else {
                    ""
                }
                .to_string(),
            ),
            By::Day => (
                "date(e.ts_ms / 1000, 'unixepoch', 'localtime')".to_string(),
                "NULL".to_string(),
                String::new(),
            ),
        };
        let order = if by == By::Day { "1 ASC" } else { "4 DESC" };
        let sql = format!(
            "SELECT {key} AS k, {title} AS t, COUNT(*), \
                    COALESCE(SUM(e.n1), 0), COALESCE(SUM(e.n2), 0), COALESCE(SUM(e.n3), 0), \
                    COALESCE(SUM(CAST(e.attrs->>'cost_micros_usd' AS INTEGER)), 0), \
                    COALESCE(SUM(e.attrs->>'cost_micros_usd' IS NOT NULL), 0) \
             FROM event e {join} \
             WHERE e.kind = 'round' AND e.ts_ms >= ?1 \
             GROUP BY 1, 2 ORDER BY {order}"
        );
        let mut st = c.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = st
            .query_map(params![since_ms], |r| {
                Ok(Row {
                    key: r.get::<_, String>(0)?,
                    title: r
                        .get::<_, Option<String>>(1)?
                        .filter(|t| !t.trim().is_empty()),
                    rounds: r.get::<_, i64>(2)?.max(0) as u64,
                    input: r.get::<_, i64>(3)?.max(0) as u64,
                    cached: r.get::<_, i64>(4)?.max(0) as u64,
                    output: r.get::<_, i64>(5)?.max(0) as u64,
                    cost_micros_usd: r.get::<_, i64>(6)?.max(0) as u64,
                    priced_rounds: r.get::<_, i64>(7)?.max(0) as u64,
                })
            })
            .map_err(|e| e.to_string())?;
        let rows: Vec<Row> = rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?;
        let oldest_ms = c
            .query_row(
                "SELECT MIN(ts_ms) FROM event WHERE kind = 'round' AND ts_ms >= ?1",
                params![since_ms],
                |r| r.get::<_, Option<i64>>(0),
            )
            .map_err(|e| e.to_string())?
            .filter(|m| *m > 0)
            .map(|m| m as u64);
        let mut total = Row {
            key: "total".to_string(),
            ..Row::default()
        };
        for r in &rows {
            total.add(r);
        }
        Ok(Report {
            by,
            since_ms,
            oldest_ms,
            rows,
            total,
        })
    }
}

#[cfg(feature = "store")]
impl Report {
    /// The table `letibot usage` prints: a line per group and the total. `cost_usd` is blank where
    /// no round carried a price; `unpriced` is how many rounds carried none.
    pub fn table(&self) -> crate::stats::Table {
        let mut t = crate::stats::Table {
            title: String::new(),
            headers: vec![
                self.by.word().to_string(),
                "rounds".to_string(),
                "input".to_string(),
                "cached".to_string(),
                "re-prefill".to_string(),
                "output".to_string(),
                "cache_hit_%".to_string(),
                "cost_usd".to_string(),
                "unpriced".to_string(),
            ],
            rows: Vec::new(),
        };
        let mut line = |key: &str, r: &Row| {
            t.rows.push(vec![
                key.to_string(),
                r.rounds.to_string(),
                r.input.to_string(),
                r.cached.to_string(),
                r.reprefill().to_string(),
                r.output.to_string(),
                r.cache_hit()
                    .map(|h| format!("{:.2}", h * 100.0))
                    .unwrap_or_default(),
                r.cost_usd().map(|c| format!("{c:.4}")).unwrap_or_default(),
                (r.rounds - r.priced_rounds).to_string(),
            ])
        };
        for r in &self.rows {
            let key = match (&r.title, self.by) {
                (Some(title), By::Session) if !title.trim().is_empty() => {
                    format!("{} {}", r.key, title.trim())
                }
                _ => r.key.clone(),
            };
            line(&key, r);
        }
        line("total", &self.total);
        t
    }
}

#[cfg(all(test, feature = "store"))]
mod tests {
    use super::*;
    use crate::store::{Identity, Settings, Writer};
    use crate::{Event, kind};
    use rusqlite::Connection;

    struct Files {
        metrics: std::path::PathBuf,
        sessions: std::path::PathBuf,
    }

    /// A metrics file with two priced glm rounds on `s-1`, one unpriced local round on `s-2`, a
    /// `turn.end` row that must not be counted again, and one round older than any span asked for.
    /// Its own directory per call: the tests run in parallel and two in one millisecond are two.
    fn files() -> Files {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!(
            "letibot-usage-{}-{}-{}",
            std::process::id(),
            crate::now_ms(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&d).unwrap();
        let metrics = d.join("metrics.db");
        let mut w = Writer::new(
            crate::store::open(&metrics).unwrap(),
            Identity {
                daemon: "box/1/0".into(),
                build: "b1".into(),
            },
            Settings::default(),
        );
        let now = crate::now_ms();
        let round = |at: u64, session: &str, model: &str, n: [u64; 3], cost: Option<u64>| {
            let e = Event::new(kind::ROUND)
                .at(at)
                .session(session)
                .turn("t1", Some(0))
                .name(model)
                .n1(n[0])
                .n2(n[1])
                .n3(n[2]);
            match cost {
                Some(c) => e.attr("cost_micros_usd", c),
                None => e,
            }
        };
        w.write_batch(&[
            round(
                now - 3_600_000,
                "s-1",
                "glm/glm-5",
                [1000, 800, 50],
                Some(1500),
            ),
            round(
                now - 3_500_000,
                "s-1",
                "glm/glm-5",
                [2000, 1000, 10],
                Some(2500),
            ),
            round(now - 3_000_000, "s-2", "qwen-3.8-27b", [500, 100, 20], None),
            round(
                now - 10 * 86_400_000,
                "s-1",
                "glm/glm-5",
                [99_000, 0, 0],
                Some(9),
            ),
            // The turn's own sum of the two rounds above: a reader that took both would double it.
            Event::new(kind::TURN_END)
                .at(now - 3_400_000)
                .session("s-1")
                .turn("t1", None)
                .name("glm/glm-5")
                .n1(3000)
                .n2(1800)
                .n3(60)
                .attr("cost_micros_usd", 4000),
        ])
        .unwrap();
        let sessions = d.join("shared.db");
        let s = Connection::open(&sessions).unwrap();
        s.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, workspace_root TEXT NOT NULL)",
        )
        .unwrap();
        s.execute(
            "INSERT INTO session VALUES ('s-1', 'fix the build', '/w/letibot')",
            [],
        )
        .unwrap();
        s.execute("INSERT INTO session VALUES ('s-2', '', '/w/other/wt')", [])
            .unwrap();
        drop(s);
        Files { metrics, sessions }
    }

    fn since_a_day() -> i64 {
        crate::now_ms() as i64 - 86_400_000
    }

    #[test]
    fn by_model_sums_rounds_once_with_the_cache_hit_and_the_priced_cost() {
        let f = files();
        let c = read::open(&f.metrics, None).unwrap();
        let r = read::read(&c, since_a_day(), By::Model).unwrap();
        assert_eq!(r.rows.len(), 2, "the oldest round is outside the span");
        let glm = &r.rows[0];
        assert_eq!(glm.key, "glm/glm-5");
        assert_eq!(
            (glm.rounds, glm.input, glm.cached, glm.output),
            (2, 3000, 1800, 60),
            "the turn.end row is not counted beside its rounds"
        );
        assert_eq!(glm.reprefill(), 1200);
        assert_eq!(glm.cache_hit(), Some(0.6));
        assert_eq!(glm.cost_usd(), Some(0.004));
        assert_eq!(glm.priced_rounds, 2);
        let local = &r.rows[1];
        assert_eq!(local.key, "qwen-3.8-27b");
        assert_eq!(local.cost_usd(), None, "a local door carries no price");
        assert_eq!(local.priced_rounds, 0);
        assert_eq!(local.reprefill(), 400);
        assert_eq!(r.total.rounds, 3);
        assert_eq!(r.total.input, 3500);
        assert_eq!(r.total.cost_usd(), Some(0.004));
        assert!(r.oldest_ms.unwrap() > crate::now_ms() - 86_400_000);
    }

    #[test]
    fn a_span_of_all_reads_the_old_round_too_and_the_day_rows_are_oldest_first() {
        let f = files();
        let c = read::open(&f.metrics, None).unwrap();
        let all = read::read(&c, 0, By::Model).unwrap();
        assert_eq!(all.rows[0].rounds, 3);
        assert!(all.oldest_ms.unwrap() < crate::now_ms() - 9 * 86_400_000);
        let days = read::read(&c, 0, By::Day).unwrap();
        assert_eq!(days.rows.len(), 2);
        assert!(
            days.rows[0].key < days.rows[1].key,
            "{} then {}",
            days.rows[0].key,
            days.rows[1].key
        );
        assert_eq!(days.rows[1].key.len(), 10, "a date, not a timestamp");
    }

    #[test]
    fn by_folder_and_by_session_read_the_sessions_index_and_write_nothing() {
        let f = files();
        let c = read::open(&f.metrics, Some(&f.sessions)).unwrap();
        let folders = read::read(&c, since_a_day(), By::Folder).unwrap();
        let keys: Vec<&str> = folders.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["/w/letibot", "/w/other/wt"]);
        assert_eq!(folders.rows[0].rounds, 2, "the bigger input first");

        let sessions = read::read(&c, since_a_day(), By::Session).unwrap();
        assert_eq!(sessions.rows[0].key, "s-1");
        assert_eq!(sessions.rows[0].title.as_deref(), Some("fix the build"));
        assert_eq!(sessions.rows[1].title, None, "an empty title is no title");

        // A round whose session the index never heard of is said so, and not filed under another.
        let mut w = Writer::new(
            crate::store::open(&f.metrics).unwrap(),
            Identity {
                daemon: "box/1/0".into(),
                build: "b1".into(),
            },
            Settings::default(),
        );
        w.write_batch(&[Event::new(kind::ROUND)
            .session("s-gone")
            .name("glm/glm-5")
            .n1(10)
            .n2(0)
            .n3(1)])
            .unwrap();
        drop(w);
        let c = read::open(&f.metrics, Some(&f.sessions)).unwrap();
        let folders = read::read(&c, since_a_day(), By::Folder).unwrap();
        assert!(
            folders.rows.iter().any(|r| r.key == NONE),
            "{:?}",
            folders.rows
        );
        assert!(
            c.execute("DELETE FROM s.session", []).is_err(),
            "the index is attached read-only"
        );
        let t = read::read(&c, since_a_day(), By::Model).unwrap().table();
        let text = t.render();
        assert!(text.contains("glm/glm-5"), "{text}");
        assert!(text.contains("0.0040"), "{text}");
        assert!(text.contains("total"), "{text}");
    }

    #[test]
    fn by_folder_without_an_index_is_refused_and_the_words_parse() {
        let f = files();
        let c = read::open(&f.metrics, None).unwrap();
        let why = read::read(&c, since_a_day(), By::Folder).unwrap_err();
        assert!(why.contains("sessions index"), "{why}");
        let sessions = read::read(&c, since_a_day(), By::Session).unwrap();
        assert_eq!(sessions.rows[0].title, None, "no index, no title");
        assert!(read::open(&f.metrics, Some(&f.sessions.with_file_name("nope.db"))).is_err());
        assert_eq!(By::parse(" day ").unwrap(), By::Day);
        assert_eq!(By::parse("session").unwrap().word(), "session");
        let why = By::parse("agent").unwrap_err();
        assert!(why.contains("agent") && why.contains("model"), "{why}");
        assert_eq!(
            serde_json::to_string(&By::Folder).unwrap(),
            "\"folder\"",
            "the wire and the API spell it lowercased"
        );
    }
}
