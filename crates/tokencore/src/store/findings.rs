//! Findings: one row per finding, keyed by the id its `docs/review` front-matter carries —
//! the markdown stays the narrative, this is the record. Three axes: our own status, the
//! filing upstream, and the evidence of runs. The stability phase asks "is this fixed on what
//! is deployed?"; evidence is what answers it in place of a claim.

use rusqlite::{OptionalExtension, params};

use super::{Result, Store, StoreError};

/// Both tables, in the shared file of a split store: a finding is about the product and not
/// about one folder, so no one folder's file could hold it — the rule `package` states.
pub const FINDINGS_SQL: &str = r#"
-- **One finding** (schema 84). `id` is the front-matter id of its narrative in `docs/review`:
-- that is the link, and the narrative itself stays markdown.
CREATE TABLE IF NOT EXISTS finding (
    id             TEXT PRIMARY KEY,
    -- open | fixed | wontfix
    status         TEXT NOT NULL,
    -- the filing upstream: the url and the state in the tracker's own word (`open`,
    -- `closed`, ...). Both NULL is not filed anywhere; a half pair no write makes.
    upstream_url   TEXT,
    upstream_state TEXT,
    created_ms     INTEGER NOT NULL,
    updated_ms     INTEGER NOT NULL
);

-- **One run's verdict on one sha** (schema 84). An append log: re-running a sha is a new row,
-- not a rewrite, so "reproduced on the old build, not on this one" stays two facts. `run_id`
-- is the runner's id for the run; NULL is a verdict recorded with no run behind it.
CREATE TABLE IF NOT EXISTS finding_evidence (
    finding_id TEXT NOT NULL,
    sha        TEXT NOT NULL,
    -- reproduced | not_reproduced | error
    verdict    TEXT NOT NULL,
    run_id     TEXT,
    at_ms      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS finding_evidence_by_finding
    ON finding_evidence (finding_id, at_ms);
"#;

/// Our status on the finding: the axis the stability phase reads first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingStatus {
    Open,
    Fixed,
    Wontfix,
}

impl FindingStatus {
    pub const ALL: [FindingStatus; 3] = [
        FindingStatus::Open,
        FindingStatus::Fixed,
        FindingStatus::Wontfix,
    ];

    pub fn word(self) -> &'static str {
        match self {
            FindingStatus::Open => "open",
            FindingStatus::Fixed => "fixed",
            FindingStatus::Wontfix => "wontfix",
        }
    }

    /// The row's word back into the value. `None` for a word this build does not know.
    pub fn of(word: &str) -> Option<FindingStatus> {
        Self::ALL.into_iter().find(|s| s.word() == word)
    }
}

/// What one run of the repro command established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceVerdict {
    /// The bug was there.
    Reproduced,
    /// The bug was not there — the command exited 0 against that sha.
    NotReproduced,
    /// The run established neither way.
    Error,
}

impl EvidenceVerdict {
    pub const ALL: [EvidenceVerdict; 3] = [
        EvidenceVerdict::Reproduced,
        EvidenceVerdict::NotReproduced,
        EvidenceVerdict::Error,
    ];

    pub fn word(self) -> &'static str {
        match self {
            EvidenceVerdict::Reproduced => "reproduced",
            EvidenceVerdict::NotReproduced => "not_reproduced",
            EvidenceVerdict::Error => "error",
        }
    }

    /// The row's word back into the value. `None` for a word this build does not know.
    pub fn of(word: &str) -> Option<EvidenceVerdict> {
        Self::ALL.into_iter().find(|v| v.word() == word)
    }
}

/// The finding filed where the bug actually lives: a url and the state on the tracker's own
/// word. The two travel together — a record has none of this or all of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingUpstream {
    pub url: String,
    pub state: String,
}

/// One row of the evidence log: what one run on one sha said, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingEvidence {
    pub sha: String,
    pub verdict: EvidenceVerdict,
    /// The runner's id for the run; `None` for a verdict recorded without one.
    pub run_id: Option<String>,
    pub at_ms: i64,
}

/// One finding and its three axes, the evidence oldest run first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingRow {
    /// The id linking this record to the narrative in `docs/review`.
    pub id: String,
    pub status: FindingStatus,
    pub upstream: Option<FindingUpstream>,
    pub created_ms: i64,
    pub updated_ms: i64,
    /// Read only: evidence is appended by [`Store::add_finding_evidence`], never written whole.
    pub evidence: Vec<FindingEvidence>,
}

/// One finding and at most one evidence row, so the axes and their log read in one statement.
const FINDINGS_READ: &str = "SELECT f.id, f.status, f.upstream_url, f.upstream_state, \
     f.created_ms, f.updated_ms, e.sha, e.verdict, e.run_id, e.at_ms \
     FROM finding f LEFT JOIN finding_evidence e ON e.finding_id = f.id";

fn finding_line(r: &rusqlite::Row<'_>) -> rusqlite::Result<FindingRow> {
    let status: String = r.get(1)?;
    let url: Option<String> = r.get(2)?;
    let state: Option<String> = r.get(3)?;
    let sha: Option<String> = r.get(6)?;
    Ok(FindingRow {
        id: r.get(0)?,
        // A word this build cannot read is not a word that closes a finding: open.
        status: FindingStatus::of(&status).unwrap_or(FindingStatus::Open),
        upstream: url
            .zip(state)
            .map(|(url, state)| FindingUpstream { url, state }),
        created_ms: r.get(4)?,
        updated_ms: r.get(5)?,
        evidence: match (sha, r.get::<_, Option<String>>(7)?) {
            (Some(sha), Some(verdict)) => {
                // A verdict this build cannot read vouches for nothing, which is what `error`
                // already means.
                let verdict = EvidenceVerdict::of(&verdict).unwrap_or(EvidenceVerdict::Error);
                vec![FindingEvidence {
                    sha,
                    verdict,
                    run_id: r.get(8)?,
                    at_ms: r.get(9)?,
                }]
            }
            _ => Vec::new(),
        },
    })
}

impl Store {
    /// Write one finding's two claim axes — status and upstream — together. A finding already
    /// under the id is moved to what this row says; its `created_ms` and its evidence stay as
    /// stored, because a re-write of the axes is not a new finding and not a new run. The
    /// `evidence` of the passed row is not written here.
    pub fn put_finding(&self, f: &FindingRow) -> Result<()> {
        if f.id.is_empty() {
            return Err(StoreError::Refused(
                "a finding with no id has no narrative to link".into(),
            ));
        }
        let (url, state) = match &f.upstream {
            Some(u) => (Some(u.url.as_str()), Some(u.state.as_str())),
            None => (None, None),
        };
        self.write_tx_at("finding", |tx| {
            tx.execute(
                "INSERT INTO finding (id, status, upstream_url, upstream_state, created_ms, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                   status = excluded.status, upstream_url = excluded.upstream_url,
                   upstream_state = excluded.upstream_state, updated_ms = excluded.updated_ms",
                params![f.id, f.status.word(), url, state, f.created_ms, f.updated_ms],
            )?;
            Ok(())
        })
    }

    /// Append one run's verdict to a finding's evidence, and move the record if the run is
    /// newer than its last movement. Refused when no finding carries the id: evidence for a
    /// typo would be an orphan with nothing to delete it.
    pub fn add_finding_evidence(&self, id: &str, e: &FindingEvidence) -> Result<()> {
        self.write_tx_at("finding", |tx| {
            let appended = tx.execute(
                "INSERT INTO finding_evidence (finding_id, sha, verdict, run_id, at_ms)
                 SELECT ?1, ?2, ?3, ?4, ?5
                 WHERE EXISTS (SELECT 1 FROM finding WHERE id = ?1)",
                params![id, e.sha, e.verdict.word(), e.run_id, e.at_ms],
            )?;
            if appended == 0 {
                return Err(StoreError::Refused(format!(
                    "no finding `{id}` to record evidence for"
                )));
            }
            // A verdict backfilled from an older run joins the log without rewinding the
            // record's own last movement.
            tx.execute(
                "UPDATE finding SET updated_ms = ?2 WHERE id = ?1 AND updated_ms < ?2",
                params![id, e.at_ms],
            )?;
            Ok(())
        })
    }

    /// One finding by id, or `None`.
    pub fn finding(&self, id: &str) -> Result<Option<FindingRow>> {
        Ok(self
            .read_findings("WHERE f.id = ?1 ORDER BY e.at_ms, e.rowid", [id])?
            .pop())
    }

    /// Every finding, id order — a listing's order, stable across pages of it — each with its
    /// evidence oldest run first.
    pub fn findings(&self) -> Result<Vec<FindingRow>> {
        self.read_findings("ORDER BY f.id, e.at_ms, e.rowid", [])
    }

    /// `tail` keeps one finding's lines together, which is what folds its evidence rows in.
    fn read_findings(&self, tail: &str, args: impl rusqlite::Params) -> Result<Vec<FindingRow>> {
        let conn = self.at("finding");
        // A reader does not migrate: a store no newer daemon has opened yet has no findings.
        let there = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'finding'",
                [],
                |_| Ok(()),
            )
            .optional()?;
        if there.is_none() {
            return Ok(Vec::new());
        }
        let mut st = conn.prepare(&format!("{FINDINGS_READ} {tail}"))?;
        let mut out: Vec<FindingRow> = Vec::new();
        for line in st.query_map(args, finding_line)? {
            let line = line?;
            match out.last_mut() {
                Some(f) if f.id == line.id => f.evidence.extend(line.evidence),
                _ => out.push(line),
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(id: &str, at: i64) -> FindingRow {
        FindingRow {
            id: id.into(),
            status: FindingStatus::Open,
            upstream: None,
            created_ms: at,
            updated_ms: at,
            evidence: Vec::new(),
        }
    }

    fn evidence(sha_char: char, at: i64) -> FindingEvidence {
        FindingEvidence {
            sha: sha_char.to_string().repeat(40),
            verdict: EvidenceVerdict::Reproduced,
            run_id: Some(format!("run-{at}")),
            at_ms: at,
        }
    }

    #[test]
    fn a_finding_reads_back_with_its_three_axes() {
        let s = Store::open_in_memory().unwrap();
        let mut f = finding("R716", 10);
        f.status = FindingStatus::Fixed;
        f.upstream = Some(FindingUpstream {
            url: "https://up.example/42".into(),
            state: "closed".into(),
        });
        s.put_finding(&f).unwrap();
        s.add_finding_evidence("R716", &evidence('a', 20)).unwrap();
        let second = FindingEvidence {
            sha: 'b'.to_string().repeat(40),
            verdict: EvidenceVerdict::NotReproduced,
            run_id: None,
            at_ms: 30,
        };
        s.add_finding_evidence("R716", &second).unwrap();
        let read = s.finding("R716").unwrap().unwrap();
        assert_eq!(read.status, FindingStatus::Fixed);
        assert_eq!(
            read.upstream,
            Some(FindingUpstream {
                url: "https://up.example/42".into(),
                state: "closed".into(),
            })
        );
        assert_eq!(read.evidence, vec![evidence('a', 20), second]);
        assert_eq!(read.updated_ms, 30, "the newer run moved the record");
        assert_eq!(s.finding("R999").unwrap(), None);
    }

    #[test]
    fn a_bare_finding_reads_as_bare() {
        let s = Store::open_in_memory().unwrap();
        s.put_finding(&finding("R1", 10)).unwrap();
        assert_eq!(s.finding("R1").unwrap(), Some(finding("R1", 10)));
    }

    #[test]
    fn a_second_put_moves_the_axes_and_keeps_the_first_date_and_the_log() {
        let s = Store::open_in_memory().unwrap();
        s.put_finding(&finding("R1", 10)).unwrap();
        s.add_finding_evidence("R1", &evidence('a', 15)).unwrap();
        let mut rewritten = finding("R1", 999);
        rewritten.status = FindingStatus::Wontfix;
        s.put_finding(&rewritten).unwrap();
        let read = s.finding("R1").unwrap().unwrap();
        assert_eq!(read.status, FindingStatus::Wontfix);
        assert_eq!(
            read.created_ms, 10,
            "a rewrite of the axes is not a new finding"
        );
        assert_eq!(read.evidence, vec![evidence('a', 15)]);
        assert!(s.put_finding(&finding("", 1)).is_err(), "no id, no link");
    }

    #[test]
    fn evidence_needs_a_finding_and_an_older_run_does_not_move_the_record() {
        let s = Store::open_in_memory().unwrap();
        assert!(
            s.add_finding_evidence("R404", &evidence('a', 20)).is_err(),
            "a verdict for an id nobody filed"
        );
        s.put_finding(&finding("R1", 10)).unwrap();
        s.add_finding_evidence("R1", &evidence('a', 50)).unwrap();
        s.add_finding_evidence("R1", &evidence('z', 5)).unwrap();
        let read = s.finding("R1").unwrap().unwrap();
        assert_eq!(read.updated_ms, 50, "the backfilled run does not rewind it");
        assert_eq!(read.evidence, vec![evidence('z', 5), evidence('a', 50)]);
    }

    #[test]
    fn the_list_is_id_order_with_each_log_under_its_finding() {
        let s = Store::open_in_memory().unwrap();
        for id in ["R9", "R10", "R2"] {
            s.put_finding(&finding(id, 10)).unwrap();
        }
        s.add_finding_evidence("R10", &evidence('a', 20)).unwrap();
        s.add_finding_evidence("R10", &evidence('b', 30)).unwrap();
        let read = s.findings().unwrap();
        let ids: Vec<&str> = read.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["R10", "R2", "R9"]);
        assert_eq!(read[0].evidence.len(), 2);
        assert_eq!(read[1].evidence.len(), 0);
    }

    #[test]
    fn a_word_this_build_cannot_read_closes_nothing_and_vouches_for_nothing() {
        for status in FindingStatus::ALL {
            assert_eq!(FindingStatus::of(status.word()), Some(status));
        }
        for verdict in EvidenceVerdict::ALL {
            assert_eq!(EvidenceVerdict::of(verdict.word()), Some(verdict));
        }
        let s = Store::open_in_memory().unwrap();
        s.put_finding(&finding("R1", 10)).unwrap();
        s.add_finding_evidence("R1", &evidence('a', 20)).unwrap();
        s.connection()
            .execute_batch(
                "UPDATE finding SET status = 'orbited';
                 UPDATE finding_evidence SET verdict = 'maybe';",
            )
            .unwrap();
        let read = s.finding("R1").unwrap().unwrap();
        assert_eq!(read.status, FindingStatus::Open);
        assert_eq!(read.evidence[0].verdict, EvidenceVerdict::Error);
    }

    /// A v83 store gains the tables from the daemon that opens it, and before that a reader,
    /// which migrates nothing, finds no findings rather than an error.
    #[test]
    fn a_v83_store_gains_the_finding_tables() {
        let dir = letibot_testenv::TempDir::new("letibot-migrate-v83-findings");
        let path = dir.path().join("store.db");
        {
            let s = Store::open(&path).unwrap();
            s.connection()
                .execute_batch(
                    "DROP TABLE finding_evidence; DROP TABLE finding;
                     UPDATE schema_version SET version = 83;",
                )
                .unwrap();
        }
        let reader = Store::open_reader(&path).unwrap();
        assert!(reader.findings().unwrap().is_empty());
        assert_eq!(reader.finding("R1").unwrap(), None);
        drop(reader);
        let s = Store::open(&path).unwrap();
        s.put_finding(&finding("R1", 1)).unwrap();
        s.add_finding_evidence("R1", &evidence('a', 2)).unwrap();
        assert_eq!(s.findings().unwrap().len(), 1);
    }

    /// A finding is box-wide, so every folder's daemon reads the one row.
    #[test]
    fn a_split_set_keeps_findings_in_the_shared_file() {
        let dir = letibot_testenv::TempDir::new("letibot-findings-split");
        let mut f = finding("R1", 1);
        f.status = FindingStatus::Fixed;
        Store::open_set(dir.path(), "aaaaaaaaaaaa")
            .unwrap()
            .put_finding(&f)
            .unwrap();
        let other = Store::open_set(dir.path(), "bbbbbbbbbbbb").unwrap();
        assert_eq!(other.findings().unwrap(), [f]);
    }
}
