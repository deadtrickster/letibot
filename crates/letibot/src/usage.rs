//! `letibot usage` - token use by model, folder, session or day, from `metrics.db`.
//! Opens the file read-only, beside the sessions index (`shared.db`, or `sessions.db` on a store
//! never split) for a session's folder and title, never writes and never starts a daemon.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use letibot_metrics::usage::{By, read};

const USAGE: &str = "\
letibot usage [--since 24h] [--by model|folder|session|day] [--db PATH] [--sessions PATH]

  one line per group, the biggest input first, and the total

  input        prompt tokens as the provider counted them, cached included
  cached       the part of input the prefix cache served
  re-prefill   input - cached: what was prefilled again
  output       generated tokens
  cache_hit_%  cached / input
  cost_usd     over the rounds that carried a price; blank where none did
  unpriced     rounds that carried no price - a local door's, or a model nobody prices

  --since      2d, 12h, 30m or all (default 24h)
  --by         model (default), folder, session or day
  --db         the metrics file (default $LETIBOT_METRICS_DB, else
               ~/.local/share/letibot/metrics.db)
  --sessions   the sessions index a folder and a title are read from (default: shared.db
               beside $LETIBOT_STORE, else beside the data dir's metrics file)

  example:
    letibot usage --since 7d --by folder";

struct Args {
    since: u64,
    by: By,
    db: PathBuf,
    sessions: Option<PathBuf>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        since: letibot_metrics::stats::parse_since("24h")?,
        by: By::Model,
        db: letibot_metrics::store::default_path(),
        sessions: None,
    };
    let mut it = args.iter();
    while let Some(w) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match w.as_str() {
            "--since" => a.since = letibot_metrics::stats::parse_since(&val("--since")?)?,
            "--by" => a.by = By::parse(&val("--by")?).map_err(|e| format!("--by {e}"))?,
            "--db" => a.db = PathBuf::from(val("--db")?),
            "--sessions" => a.sessions = Some(PathBuf::from(val("--sessions")?)),
            "-h" | "--help" => return Err(String::new()),
            _ => return Err(format!("unknown flag {w}")),
        }
    }
    Ok(a)
}

/// The sessions index beside the metrics file when none was named: `$LETIBOT_STORE` (a split
/// directory, or the one file a pre-split box still has), else the data dir the metrics file's
/// default lives in. `None` when nothing is there, which `--by folder` refuses by name.
fn sessions_beside(db: &Path) -> Option<PathBuf> {
    let dir = match std::env::var_os("LETIBOT_STORE") {
        Some(s) => {
            let p = PathBuf::from(s);
            if p.is_file() {
                p.parent()?.to_path_buf()
            } else {
                p
            }
        }
        None => db.parent()?.to_path_buf(),
    };
    let shared = letibot_tokencore::store::split::shared_path(&dir);
    shared.is_file().then_some(shared)
}

fn mistake(problem: &str, verb: &str) -> String {
    format!("{problem}\n         run `letibot {verb} --help` for what it takes and one example")
}

/// `letibot usage …`
pub fn run(args: &[String]) -> ExitCode {
    match text(args) {
        Ok(t) => {
            print!("{t}");
            ExitCode::SUCCESS
        }
        Err(e) if e.is_empty() => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("letibot: {e}");
            ExitCode::from(2)
        }
    }
}

/// The text `letibot usage` prints - apart from the printing, so a test can read it.
pub fn text(args: &[String]) -> Result<String, String> {
    let a = parse(args).map_err(|e| {
        if e.starts_with("unknown flag") || e.starts_with("--by") || e.contains("needs a value") {
            mistake(&e, "usage")
        } else {
            e
        }
    })?;
    let sessions = a.sessions.clone().or_else(|| sessions_beside(&a.db));
    let c = read::open(&a.db, sessions.as_deref())?;
    let since = letibot_metrics::stats::floor(letibot_metrics::now_ms(), a.since);
    let report = read::read(&c, since, a.by)?;
    let mut t = report.table();
    let oldest = report
        .oldest_ms
        .map(|ms| format!("; the file's rounds go back to {}", local_stamp(ms / 1000)))
        .unwrap_or_default();
    t.title = format!(
        "token use by {}, since {} ({} rounds{oldest}): cost over priced rounds, unpriced counted",
        a.by.word(),
        local_stamp(report.since_ms.max(0) as u64 / 1000),
        report.total.rounds,
    );
    Ok(format!("{}\n", t.render()))
}

/// A unix second as `YYYY-MM-DD HH:MM` in this box's zone, the way the day rows are cut.
fn local_stamp(unix_secs: u64) -> String {
    let secs = unix_secs as libc::time_t;
    // SAFETY: `localtime_r` writes into `tm` and reads `secs`; both are owned here.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return unix_secs.to_string();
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

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_metrics::{Event, kind};
    use letibot_tokencore::store::Store;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// A metrics file with one priced and one unpriced round, beside a real store whose index
    /// names one session's folder and title: the shape a box has. Its own directory per call: the
    /// tests run in parallel and two in one millisecond are two files, not one.
    fn box_files() -> (PathBuf, PathBuf) {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!(
            "letibot-cli-usage-{}-{}-{}",
            std::process::id(),
            letibot_metrics::now_ms(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&d).unwrap();
        let metrics = d.join("metrics.db");
        let mut w = letibot_metrics::store::Writer::new(
            letibot_metrics::store::open(&metrics).unwrap(),
            letibot_metrics::store::Identity {
                daemon: "box/1/0".into(),
                build: "b".into(),
            },
            letibot_metrics::store::Settings::default(),
        );
        w.write_batch(&[
            Event::new(kind::ROUND)
                .session("s-9")
                .turn("t#1", Some(0))
                .name("glm/glm-5")
                .n1(1000)
                .n2(900)
                .n3(50)
                .attr("cost_micros_usd", 1500),
            Event::new(kind::ROUND)
                .session("s-8")
                .turn("t#2", Some(0))
                .name("qwen-3.8-27b")
                .n1(400)
                .n2(100)
                .n3(20),
        ])
        .unwrap();
        drop(w);
        let shared = d.join("shared.db");
        let store = Store::open(&shared).unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO session (id, title, model_id, dialect_sha, workspace_root, owner, \
                 approvers_json, created_at) VALUES ('s-9', 'fix the build', 'glm/glm-5', 'x', \
                 '/w/letibot', 'operator', '[]', 1)",
                [],
            )
            .unwrap();
        (metrics, shared)
    }

    #[test]
    fn usage_by_model_prints_the_columns_the_help_names_and_the_total() {
        let (db, _) = box_files();
        let dbs = db.to_str().unwrap();
        let out = text(&s(&["--db", dbs])).unwrap();
        for needle in [
            "token use by model, since",
            "model  ",
            "rounds",
            "input",
            "cached",
            "re-prefill",
            "output",
            "cache_hit_%",
            "cost_usd",
            "unpriced",
            "glm/glm-5",
            "1000",
            "900",
            "100",
            "50",
            "90.00",
            "0.0015",
            "qwen-3.8-27b",
            "300",
        ] {
            assert!(out.contains(needle), "`{needle}` missing:\n{out}");
        }
        let glm = out
            .lines()
            .find(|l| l.contains("glm/glm-5"))
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>();
        assert_eq!(
            glm,
            [
                "glm/glm-5",
                "1",
                "1000",
                "900",
                "100",
                "50",
                "90.00",
                "0.0015",
                "0"
            ],
            "model, rounds, input, cached, re-prefill, output, hit %, cost, unpriced"
        );
        let local = out
            .lines()
            .find(|l| l.contains("qwen-3.8-27b"))
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>();
        assert_eq!(
            local,
            ["qwen-3.8-27b", "1", "400", "100", "300", "20", "25.00", "1"],
            "no cost cell where nothing was priced, and the round counted unpriced"
        );
        let total = out
            .lines()
            .find(|l| l.starts_with("total"))
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>();
        assert_eq!(
            total,
            [
                "total", "2", "1400", "1000", "400", "70", "71.43", "0.0015", "1"
            ],
            "the total row sums both models, cost over priced rounds, unpriced counted"
        );
    }

    #[test]
    fn usage_by_folder_and_session_read_the_store_beside_the_file() {
        let mut env = letibot_testenv::EnvGuard::lock();
        let (db, shared) = box_files();
        let dbs = db.to_str().unwrap();
        let folders = text(&s(&["--db", dbs, "--by", "folder"])).unwrap();
        assert!(folders.contains("/w/letibot"), "{folders}");
        assert!(folders.contains("token use by folder"), "{folders}");
        assert!(folders.contains("(none)"), "s-8 has no row: {folders}");
        let sessions_out = text(&s(&["--db", dbs, "--by", "session", "--since", "all"])).unwrap();
        assert!(sessions_out.contains("s-9 fix the build"), "{sessions_out}");
        // The index the launcher hands over is found without --sessions.
        env.set("LETIBOT_STORE", shared.parent().unwrap());
        let by_env = text(&s(&["--db", dbs, "--by", "folder"])).unwrap();
        assert!(by_env.contains("/w/letibot"), "{by_env}");
    }

    #[test]
    fn usage_refuses_a_bad_grouping_and_a_missing_index_in_two_lines() {
        let (db, _) = box_files();
        let dbs = db.to_str().unwrap();
        let why = text(&s(&["--db", dbs, "--by", "agent"])).unwrap_err();
        let lines: Vec<&str> = why.lines().collect();
        assert_eq!(lines.len(), 2, "{why}");
        assert!(
            lines[0].contains("agent") && lines[0].contains("--by"),
            "{why}"
        );
        assert!(lines[1].contains("letibot usage --help"), "{why}");
        let why = text(&s(&[
            "--db",
            dbs,
            "--by",
            "folder",
            "--sessions",
            "/nonexistent/x.db",
        ]))
        .unwrap_err();
        assert!(why.contains("no sessions index"), "{why}");
        assert!(
            text(&s(&["--db", dbs, "--nope"]))
                .unwrap_err()
                .contains("--nope")
        );
        assert!(parse(&s(&["--db", dbs, "--since", "soon"])).is_err());
        assert!(parse(&s(&[])).unwrap().sessions.is_none());
        // 2026-12-11 14:40 UTC: any zone's reading of it is still mid-December.
        assert!(
            local_stamp(1_797_000_000).starts_with("2026-12-1"),
            "{}",
            local_stamp(1_797_000_000)
        );
    }
}
