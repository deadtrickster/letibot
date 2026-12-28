//! Packages: one task over one or more projects. A `package` row carries what is true of the task,
//! and one `package_change` row per project carries the repository, the branch and how far it got.

use rusqlite::{OptionalExtension, params};

use super::{Result, Store, StoreError};

/// Both tables, in the shared file of a split store: a package spans folders, so no one folder's
/// file could hold it.
pub const PACKAGES_SQL: &str = r#"
-- **One package** (schema 82). `id` is its owner row's id, which is also its session's: no second
-- identity. It has no state of its own, because a package is as far as its least advanced change.
CREATE TABLE IF NOT EXISTS package (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);

-- **What a package does in one project** (schema 82): one repository, one branch.
CREATE TABLE IF NOT EXISTS package_change (
    package_id TEXT NOT NULL,
    -- the project's name when the change was recorded, registered or auto
    project    TEXT NOT NULL,
    -- the main checkout, on this box
    repo       TEXT NOT NULL,
    branch     TEXT NOT NULL,
    base_sha   TEXT NOT NULL,
    -- briefed | working | pushed | checked | reviewed | stacked | landed | deployed | closed
    state      TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    PRIMARY KEY (package_id, project)
);
CREATE INDEX IF NOT EXISTS package_change_by_project ON package_change (project);
"#;

/// How far a change is, lowest rung first: the order is what a package's own state is read by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeState {
    /// Recorded, its branch cut.
    Briefed,
    Working,
    Pushed,
    Checked,
    Reviewed,
    Stacked,
    Landed,
    Deployed,
    Closed,
}

impl ChangeState {
    pub const ALL: [ChangeState; 9] = [
        ChangeState::Briefed,
        ChangeState::Working,
        ChangeState::Pushed,
        ChangeState::Checked,
        ChangeState::Reviewed,
        ChangeState::Stacked,
        ChangeState::Landed,
        ChangeState::Deployed,
        ChangeState::Closed,
    ];

    pub fn word(self) -> &'static str {
        match self {
            ChangeState::Briefed => "briefed",
            ChangeState::Working => "working",
            ChangeState::Pushed => "pushed",
            ChangeState::Checked => "checked",
            ChangeState::Reviewed => "reviewed",
            ChangeState::Stacked => "stacked",
            ChangeState::Landed => "landed",
            ChangeState::Deployed => "deployed",
            ChangeState::Closed => "closed",
        }
    }

    /// The row's word back into the value. `None` for a word this build does not know.
    pub fn of(word: &str) -> Option<ChangeState> {
        Self::ALL.into_iter().find(|s| s.word() == word)
    }
}

/// What a package does in one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageChange {
    pub project: String,
    pub repo: String,
    pub branch: String,
    pub base_sha: String,
    pub state: ChangeState,
    pub created_ms: i64,
    pub updated_ms: i64,
}

/// One package and its changes, oldest change first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageRow {
    pub id: String,
    pub name: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub changes: Vec<PackageChange>,
}

impl PackageRow {
    /// The least advanced change's state: a package has landed when all of it has.
    pub fn state(&self) -> ChangeState {
        self.changes
            .iter()
            .map(|c| c.state)
            .min()
            .unwrap_or(ChangeState::Briefed)
    }
}

impl Store {
    pub fn put_package(&self, _p: &PackageRow) -> Result<()> {
        Err(StoreError::Refused("packages are not stored yet".into()))
    }

    pub fn set_package_change_state(
        &self,
        _id: &str,
        _project: &str,
        _state: ChangeState,
        _now_ms: i64,
    ) -> Result<()> {
        Err(StoreError::Refused("packages are not stored yet".into()))
    }

    pub fn package(&self, _id: &str) -> Result<Option<PackageRow>> {
        Ok(None)
    }

    pub fn packages(&self) -> Result<Vec<PackageRow>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(project: &str, at: i64) -> PackageChange {
        PackageChange {
            project: project.into(),
            repo: format!("/w/{project}"),
            branch: "pk/12345678/fix".into(),
            base_sha: "a".repeat(40),
            state: ChangeState::Briefed,
            created_ms: at,
            updated_ms: at,
        }
    }

    fn package(id: &str, at: i64, changes: Vec<PackageChange>) -> PackageRow {
        PackageRow {
            id: id.into(),
            name: "fix".into(),
            created_ms: at,
            updated_ms: at,
            changes,
        }
    }

    #[test]
    fn a_package_over_two_projects_reads_back_and_is_as_far_as_its_last_change() {
        let s = Store::open_in_memory().unwrap();
        let p = package("s-1", 10, vec![change("rano", 10), change("letibot", 11)]);
        s.put_package(&p).unwrap();
        assert_eq!(s.package("s-1").unwrap().as_ref(), Some(&p));
        assert_eq!(s.package("s-2").unwrap(), None);
        s.set_package_change_state("s-1", "rano", ChangeState::Landed, 20)
            .unwrap();
        let read = s.package("s-1").unwrap().unwrap();
        assert_eq!(read.changes[0].state, ChangeState::Landed);
        assert_eq!((read.created_ms, read.updated_ms), (10, 20));
        assert_eq!(read.state(), ChangeState::Briefed, "letibot has not landed");
        s.set_package_change_state("s-1", "letibot", ChangeState::Landed, 30)
            .unwrap();
        let read = s.package("s-1").unwrap().unwrap();
        assert_eq!(read.state(), ChangeState::Landed);
        assert!(
            s.set_package_change_state("s-1", "letichat", ChangeState::Landed, 40)
                .is_err(),
            "a project the package is not in"
        );
    }

    #[test]
    fn a_project_joins_a_package_and_the_list_is_last_moved_first() {
        let s = Store::open_in_memory().unwrap();
        s.put_package(&package("s-a", 10, vec![change("letibot", 10)]))
            .unwrap();
        s.put_package(&package("s-b", 20, vec![change("letibot", 20)]))
            .unwrap();
        let mut joined = package("s-a", 10, vec![change("rano", 30)]);
        joined.updated_ms = 30;
        s.put_package(&joined).unwrap();
        let read = s.packages().unwrap();
        let ids: Vec<&str> = read.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["s-a", "s-b"]);
        let projects: Vec<&str> = read[0].changes.iter().map(|c| c.project.as_str()).collect();
        assert_eq!(projects, ["letibot", "rano"]);
        assert!(s.put_package(&package("s-c", 40, Vec::new())).is_err());
    }

    #[test]
    fn a_state_word_reads_back_and_an_unknown_one_is_the_lowest_rung() {
        for state in ChangeState::ALL {
            assert_eq!(ChangeState::of(state.word()), Some(state));
        }
        let s = Store::open_in_memory().unwrap();
        s.put_package(&package("s-1", 1, vec![change("letibot", 1)]))
            .unwrap();
        s.connection()
            .execute("UPDATE package_change SET state = 'orbited'", [])
            .unwrap();
        let read = s.package("s-1").unwrap().unwrap();
        assert_eq!(read.state(), ChangeState::Briefed);
    }

    /// A v81 store gains the tables from the daemon that opens it, and before that a reader, which
    /// migrates nothing, finds no package rather than an error.
    #[test]
    fn a_v81_store_gains_the_package_tables() {
        let dir = letibot_testenv::TempDir::new("letibot-migrate-v81");
        let path = dir.path().join("store.db");
        {
            let s = Store::open(&path).unwrap();
            s.connection()
                .execute_batch(
                    "DROP TABLE package_change; DROP TABLE package;
                     UPDATE schema_version SET version = 81;",
                )
                .unwrap();
        }
        let reader = Store::open_reader(&path).unwrap();
        assert!(reader.packages().unwrap().is_empty());
        assert_eq!(reader.package("s-1").unwrap(), None);
        drop(reader);
        let s = Store::open(&path).unwrap();
        let p = package("s-1", 1, vec![change("letibot", 1)]);
        s.put_package(&p).unwrap();
        assert_eq!(s.packages().unwrap(), [p]);
    }

    /// A package spans folders, so every folder's daemon reads the one row.
    #[test]
    fn a_split_set_keeps_packages_in_the_shared_file() {
        let dir = letibot_testenv::TempDir::new("letibot-packages-split");
        let p = package("s-1", 1, vec![change("letibot", 1), change("rano", 2)]);
        Store::open_set(dir.path(), "aaaaaaaaaaaa")
            .unwrap()
            .put_package(&p)
            .unwrap();
        let other = Store::open_set(dir.path(), "bbbbbbbbbbbb").unwrap();
        assert_eq!(other.packages().unwrap(), [p]);
    }
}
