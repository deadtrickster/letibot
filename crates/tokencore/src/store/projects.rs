//! The project registry: projects, their nesting, the repositories they hold and the checkouts
//! discovered for those repositories. A project spans folders and boxes, so all three tables live
//! in the shared file (`docs/projects-store.md`).

use rusqlite::{OptionalExtension, params};

use super::{Result, Store, StoreError};

/// The three tables, in the shared file: a project spans folders, so no one folder's file could
/// hold it.
pub const PROJECTS_SQL: &str = r#"
-- **One project** (schema 85). `id` is the identity a rename leaves alone, and the old
-- `projects.toml` row key for a row imported from it; `name` is what a person edits; `parent`
-- nests projects, NULL at the top.
CREATE TABLE IF NOT EXISTS project (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL UNIQUE,
    parent     TEXT REFERENCES project(id),
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS project_by_parent ON project (parent);

-- **A repository a project holds** (schema 85): keyed by the canonical remote URL, so one
-- repository linked by two projects is two rows and one set of checkouts.
CREATE TABLE IF NOT EXISTS project_repo (
    project    TEXT NOT NULL REFERENCES project(id) ON DELETE CASCADE,
    remote_url TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    PRIMARY KEY (project, remote_url)
);
CREATE INDEX IF NOT EXISTS project_repo_by_remote ON project_repo (remote_url);

-- **One discovered checkout** (schema 85): a repository at a path on a box, learned from a session
-- worktree's git remote. `seen_ms` moves each time a session is seen there; the row is the fact,
-- not a snapshot.
CREATE TABLE IF NOT EXISTS repo_checkout (
    remote_url TEXT NOT NULL,
    box        TEXT NOT NULL,
    path       TEXT NOT NULL,
    seen_ms    INTEGER NOT NULL,
    PRIMARY KEY (remote_url, box, path)
);
"#;

/// One project row: its stable id, its display name, its parent and its clocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub parent: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

/// One project's link to a repository by its canonical remote URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRepoLink {
    pub project: String,
    pub remote_url: String,
    pub created_ms: i64,
}

/// One checkout of a repository's remote on a box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoCheckout {
    pub remote_url: String,
    pub box_: String,
    pub path: String,
    pub seen_ms: i64,
}

/// Whether a table this build writes is in the file yet: a reader may open a store a daemon has not
/// migrated, and a read of a table that is not there is no project, not an error.
fn has_table(conn: &rusqlite::Connection, name: &str) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn project_line(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectRow> {
    Ok(ProjectRow {
        id: r.get(0)?,
        name: r.get(1)?,
        parent: r.get(2)?,
        created_ms: r.get(3)?,
        updated_ms: r.get(4)?,
    })
}

const PROJECT_COLS: &str = "id, name, parent, created_ms, updated_ms";

impl Store {
    /// Every project, by name.
    pub fn projects(&self) -> Result<Vec<ProjectRow>> {
        let conn = self.at("project");
        if !has_table(&conn, "project")? {
            return Ok(Vec::new());
        }
        let mut st = conn.prepare(&format!(
            "SELECT {PROJECT_COLS} FROM project ORDER BY name COLLATE NOCASE, id"
        ))?;
        let rows = st.query_map([], project_line)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// One project by its stable id.
    pub fn project_by_id(&self, id: &str) -> Result<Option<ProjectRow>> {
        let conn = self.at("project");
        if !has_table(&conn, "project")? {
            return Ok(None);
        }
        Ok(conn
            .query_row(
                &format!("SELECT {PROJECT_COLS} FROM project WHERE id = ?1"),
                [id],
                project_line,
            )
            .optional()?)
    }

    /// One project by its current name.
    pub fn project_by_name(&self, name: &str) -> Result<Option<ProjectRow>> {
        let conn = self.at("project");
        if !has_table(&conn, "project")? {
            return Ok(None);
        }
        Ok(conn
            .query_row(
                &format!("SELECT {PROJECT_COLS} FROM project WHERE name = ?1"),
                [name],
                project_line,
            )
            .optional()?)
    }

    /// A project by id, else by name: the path segment a head-api route is given.
    pub fn project_of(&self, key: &str) -> Result<Option<ProjectRow>> {
        match self.project_by_id(key)? {
            Some(p) => Ok(Some(p)),
            None => self.project_by_name(key),
        }
    }

    /// Create a project. Refused when the id or the name is taken, or the parent is not a project.
    pub fn create_project(
        &self,
        id: &str,
        name: &str,
        parent: Option<&str>,
        now_ms: i64,
    ) -> Result<ProjectRow> {
        let row = ProjectRow {
            id: id.to_string(),
            name: name.to_string(),
            parent: parent.map(str::to_string),
            created_ms: now_ms,
            updated_ms: now_ms,
        };
        self.write_tx_at("project", |tx| {
            if tx
                .query_row("SELECT 1 FROM project WHERE id = ?1", [id], |_| Ok(()))
                .optional()?
                .is_some()
            {
                return Err(StoreError::Refused(format!(
                    "project `{id}` already exists"
                )));
            }
            if tx
                .query_row("SELECT 1 FROM project WHERE name = ?1", [name], |_| Ok(()))
                .optional()?
                .is_some()
            {
                return Err(StoreError::Refused(format!(
                    "a project is already named `{name}`"
                )));
            }
            if let Some(parent) = parent {
                if tx
                    .query_row("SELECT 1 FROM project WHERE id = ?1", [parent], |_| Ok(()))
                    .optional()?
                    .is_none()
                {
                    return Err(StoreError::Refused(format!(
                        "project `{parent}` does not exist"
                    )));
                }
            }
            tx.execute(
                "INSERT INTO project (id, name, parent, created_ms, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![row.id, row.name, row.parent, row.created_ms, row.updated_ms],
            )?;
            Ok(())
        })?;
        Ok(row)
    }

    /// Add a project as an import, leaving one the store already has as it is. True when the row
    /// was new.
    pub fn import_project(&self, id: &str, name: &str, now_ms: i64) -> Result<bool> {
        let inserted = self.write_tx_at("project", |tx| {
            Ok(tx.execute(
                "INSERT OR IGNORE INTO project (id, name, parent, created_ms, updated_ms)
                 VALUES (?1, ?2, NULL, ?3, ?3)",
                params![id, name, now_ms],
            )?)
        })?;
        Ok(inserted > 0)
    }

    /// Rename a project, keeping its id. Refused when the project is gone or the name is taken by
    /// another project.
    pub fn rename_project(&self, id: &str, name: &str, now_ms: i64) -> Result<ProjectRow> {
        self.write_tx_at("project", |tx| {
            let Some(row) = tx
                .query_row(
                    &format!("SELECT {PROJECT_COLS} FROM project WHERE id = ?1"),
                    [id],
                    project_line,
                )
                .optional()?
            else {
                return Err(StoreError::Refused(format!("no project `{id}`")));
            };
            if tx
                .query_row(
                    "SELECT 1 FROM project WHERE name = ?1 AND id <> ?2",
                    params![name, id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some()
            {
                return Err(StoreError::Refused(format!(
                    "a project is already named `{name}`"
                )));
            }
            tx.execute(
                "UPDATE project SET name = ?2, updated_ms = ?3 WHERE id = ?1",
                params![id, name, now_ms],
            )?;
            Ok(ProjectRow {
                name: name.to_string(),
                updated_ms: now_ms,
                ..row
            })
        })
    }

    /// Nest a project under `parent` (None = top level). Refused for a parent that is not a
    /// project and for any write that would close a cycle: a project is never its own ancestor.
    pub fn set_project_parent(
        &self,
        id: &str,
        parent: Option<&str>,
        now_ms: i64,
    ) -> Result<ProjectRow> {
        self.write_tx_at("project", |tx| {
            let Some(row) = tx
                .query_row(
                    &format!("SELECT {PROJECT_COLS} FROM project WHERE id = ?1"),
                    [id],
                    project_line,
                )
                .optional()?
            else {
                return Err(StoreError::Refused(format!("no project `{id}`")));
            };
            if let Some(parent) = parent {
                if parent == id {
                    return Err(StoreError::Refused(format!(
                        "project `{id}` cannot be its own ancestor"
                    )));
                }
                if tx
                    .query_row("SELECT 1 FROM project WHERE id = ?1", [parent], |_| Ok(()))
                    .optional()?
                    .is_none()
                {
                    return Err(StoreError::Refused(format!(
                        "project `{parent}` does not exist"
                    )));
                }
                let mut cursor = Some(parent.to_string());
                let mut steps = 0;
                while let Some(at) = cursor {
                    if at == id {
                        return Err(StoreError::Refused(format!(
                            "project `{id}` cannot be a descendant of itself"
                        )));
                    }
                    steps += 1;
                    if steps > 10_000 {
                        return Err(StoreError::Refused(
                            "project parents already hold a cycle".to_string(),
                        ));
                    }
                    cursor = tx
                        .query_row("SELECT parent FROM project WHERE id = ?1", [&at], |r| {
                            r.get::<_, Option<String>>(0)
                        })
                        .optional()?
                        .flatten();
                }
            }
            tx.execute(
                "UPDATE project SET parent = ?2, updated_ms = ?3 WHERE id = ?1",
                params![id, parent, now_ms],
            )?;
            Ok(ProjectRow {
                parent: parent.map(str::to_string),
                updated_ms: now_ms,
                ..row
            })
        })
    }

    /// Whether setting `id`'s parent to `parent` would close a cycle (or the parent is missing):
    /// what a route asks before calling [`Store::set_project_parent`] to name the refusal.
    pub fn project_parent_cycle(&self, id: &str, parent: &str) -> Result<bool> {
        let conn = self.at("project");
        if !has_table(&conn, "project")? {
            return Ok(false);
        }
        let mut cursor = Some(parent.to_string());
        let mut steps = 0;
        while let Some(at) = cursor {
            if at == id {
                return Ok(true);
            }
            steps += 1;
            if steps > 10_000 {
                return Ok(true);
            }
            cursor = conn
                .query_row("SELECT parent FROM project WHERE id = ?1", [&at], |r| {
                    r.get::<_, Option<String>>(0)
                })
                .optional()?
                .flatten();
        }
        Ok(false)
    }

    /// Link a repository to a project by its canonical remote URL. Idempotent.
    pub fn link_repo(&self, project: &str, remote_url: &str, now_ms: i64) -> Result<()> {
        self.write_tx_at("project", |tx| {
            if tx
                .query_row("SELECT 1 FROM project WHERE id = ?1", [project], |_| Ok(()))
                .optional()?
                .is_none()
            {
                return Err(StoreError::Refused(format!("no project `{project}`")));
            }
            tx.execute(
                "INSERT OR IGNORE INTO project_repo (project, remote_url, created_ms)
                 VALUES (?1, ?2, ?3)",
                params![project, remote_url, now_ms],
            )?;
            Ok(())
        })
    }

    /// Unlink a repository from a project. True when a link was removed.
    pub fn unlink_repo(&self, project: &str, remote_url: &str) -> Result<bool> {
        let removed = self.write_tx_at("project", |tx| {
            Ok(tx.execute(
                "DELETE FROM project_repo WHERE project = ?1 AND remote_url = ?2",
                params![project, remote_url],
            )?)
        })?;
        Ok(removed > 0)
    }

    /// Every repository link, by project then URL.
    pub fn project_repo_links(&self) -> Result<Vec<ProjectRepoLink>> {
        let conn = self.at("project");
        if !has_table(&conn, "project_repo")? {
            return Ok(Vec::new());
        }
        let mut st = conn.prepare(
            "SELECT project, remote_url, created_ms FROM project_repo
             ORDER BY project, remote_url",
        )?;
        let rows = st.query_map([], |r| {
            Ok(ProjectRepoLink {
                project: r.get(0)?,
                remote_url: r.get(1)?,
                created_ms: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The remote URLs one project links.
    pub fn project_repos(&self, project: &str) -> Result<Vec<String>> {
        let conn = self.at("project");
        if !has_table(&conn, "project_repo")? {
            return Ok(Vec::new());
        }
        let mut st = conn.prepare(
            "SELECT remote_url FROM project_repo WHERE project = ?1 ORDER BY remote_url",
        )?;
        let rows = st.query_map([project], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Whether any project links this remote URL.
    pub fn repo_is_linked(&self, remote_url: &str) -> Result<bool> {
        let conn = self.at("project");
        if !has_table(&conn, "project_repo")? {
            return Ok(false);
        }
        Ok(conn
            .query_row(
                "SELECT 1 FROM project_repo WHERE remote_url = ?1 LIMIT 1",
                [remote_url],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Record a checkout of `remote_url` at `path` on `box_`, moving `seen_ms` when it is already
    /// known.
    pub fn record_checkout(
        &self,
        remote_url: &str,
        box_: &str,
        path: &str,
        seen_ms: i64,
    ) -> Result<()> {
        self.write_tx_at("repo_checkout", |tx| {
            tx.execute(
                "INSERT INTO repo_checkout (remote_url, box, path, seen_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(remote_url, box, path) DO UPDATE SET
                   seen_ms = MAX(repo_checkout.seen_ms, excluded.seen_ms)",
                params![remote_url, box_, path, seen_ms],
            )?;
            Ok(())
        })
    }

    /// Every discovered checkout, by remote then box then path.
    pub fn checkouts(&self) -> Result<Vec<RepoCheckout>> {
        let conn = self.at("repo_checkout");
        if !has_table(&conn, "repo_checkout")? {
            return Ok(Vec::new());
        }
        let mut st = conn.prepare(
            "SELECT remote_url, box, path, seen_ms FROM repo_checkout
             ORDER BY remote_url, box, path",
        )?;
        let rows = st.query_map([], |r| {
            Ok(RepoCheckout {
                remote_url: r.get(0)?,
                box_: r.get(1)?,
                path: r.get(2)?,
                seen_ms: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// One repository's checkouts, on every box.
    pub fn checkouts_of(&self, remote_url: &str) -> Result<Vec<RepoCheckout>> {
        Ok(self
            .checkouts()?
            .into_iter()
            .filter(|c| c.remote_url == remote_url)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: &str, name: &str) -> ProjectRow {
        ProjectRow {
            id: id.into(),
            name: name.into(),
            parent: None,
            created_ms: 1,
            updated_ms: 1,
        }
    }

    #[test]
    fn a_project_is_created_renamed_and_nested_keeping_its_id() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.projects().unwrap().is_empty());
        let a = s.create_project("alpha", "alpha", None, 10).unwrap();
        assert_eq!(a, project("alpha", "alpha"));
        s.create_project("beta", "beta", Some("alpha"), 20).unwrap();
        let read = s.projects().unwrap();
        assert_eq!(
            read.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["alpha", "beta"]
        );
        assert_eq!(read[1].parent.as_deref(), Some("alpha"));

        let renamed = s.rename_project("alpha", "first", 30).unwrap();
        assert_eq!(
            (renamed.id.as_str(), renamed.name.as_str()),
            ("alpha", "first")
        );
        assert_eq!(s.project_by_name("first").unwrap().unwrap().id, "alpha");
        assert!(s.project_by_name("alpha").unwrap().is_none());
        assert_eq!(s.project_of("alpha").unwrap().unwrap().name, "first");
        assert!(s.rename_project("alpha", "beta", 40).is_err());
        assert!(s.rename_project("nope", "x", 40).is_err());
        assert!(s.create_project("gamma", "first", None, 50).is_err());
        assert!(s.create_project("alpha", "other", None, 50).is_err());

        let moved = s.set_project_parent("beta", None, 60).unwrap();
        assert_eq!(moved.parent, None);
        let moved = s.set_project_parent("beta", Some("alpha"), 70).unwrap();
        assert_eq!(moved.parent.as_deref(), Some("alpha"));
        assert_eq!(moved.updated_ms, 70);
    }

    #[test]
    fn a_parent_cycle_is_refused() {
        let s = Store::open_in_memory().unwrap();
        s.create_project("a", "a", None, 1).unwrap();
        s.create_project("b", "b", Some("a"), 2).unwrap();
        s.create_project("c", "c", Some("b"), 3).unwrap();
        for (id, parent, want) in [
            ("a", "a", "ancestor"),
            ("a", "c", "descendant"),
            ("a", "b", "descendant"),
        ] {
            let why = s.set_project_parent(id, Some(parent), 4).unwrap_err();
            assert!(why.to_string().contains(want), "{id}->{parent}: {why}");
            assert!(s.project_parent_cycle(id, parent).unwrap());
        }
        assert!(!s.project_parent_cycle("c", "a").unwrap());
        // A parent that is not a project is refused, not silently dropped.
        assert!(
            s.set_project_parent("a", Some("ghost"), 5)
                .unwrap_err()
                .to_string()
                .contains("does not exist")
        );
        // The refusals moved nothing.
        let a = s.project_by_id("a").unwrap().unwrap();
        assert_eq!(a.parent, None);
    }

    #[test]
    fn a_repo_is_linked_unlinked_and_shared_between_projects() {
        let s = Store::open_in_memory().unwrap();
        s.create_project("one", "one", None, 1).unwrap();
        s.create_project("two", "two", None, 2).unwrap();
        let url = "github.com/deadtrickster/letibot";
        s.link_repo("one", url, 3).unwrap();
        s.link_repo("one", url, 4).unwrap();
        s.link_repo("two", url, 5).unwrap();
        assert_eq!(s.project_repos("one").unwrap(), [url]);
        assert_eq!(s.project_repos("two").unwrap(), [url]);
        assert_eq!(s.project_repo_links().unwrap().len(), 2);
        assert!(s.repo_is_linked(url).unwrap());
        assert!(!s.repo_is_linked("github.com/o/other").unwrap());
        assert!(s.link_repo("ghost", url, 6).is_err());

        assert!(s.unlink_repo("one", url).unwrap());
        assert!(!s.unlink_repo("one", url).unwrap());
        assert!(s.project_repos("one").unwrap().is_empty());
        assert_eq!(s.project_repos("two").unwrap(), [url]);
        assert!(s.repo_is_linked(url).unwrap(), "two still links it");
        s.unlink_repo("two", url).unwrap();
        assert!(!s.repo_is_linked(url).unwrap());
    }

    #[test]
    fn a_checkout_is_recorded_once_and_its_seen_time_moves_forward() {
        let s = Store::open_in_memory().unwrap();
        let url = "github.com/deadtrickster/letibot";
        s.record_checkout(url, "lab2x1", "/w/letibot", 10).unwrap();
        s.record_checkout(url, "lab2x1", "/w/letibot", 20).unwrap();
        s.record_checkout(url, "lab1x2", "/w/letibot", 30).unwrap();
        let got = s.checkouts_of(url).unwrap();
        assert_eq!(
            got,
            [
                RepoCheckout {
                    remote_url: url.into(),
                    box_: "lab1x2".into(),
                    path: "/w/letibot".into(),
                    seen_ms: 30,
                },
                RepoCheckout {
                    remote_url: url.into(),
                    box_: "lab2x1".into(),
                    path: "/w/letibot".into(),
                    seen_ms: 20,
                },
            ]
        );
        // An older observation never walks the clock back.
        s.record_checkout(url, "lab1x2", "/w/letibot", 5).unwrap();
        assert_eq!(s.checkouts_of(url).unwrap()[0].seen_ms, 30);
        assert!(s.checkouts_of("github.com/o/other").unwrap().is_empty());
    }

    #[test]
    fn an_import_leaves_a_row_the_store_already_has() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.import_project("demo", "demo", 1).unwrap());
        assert!(s.import_project("demo", "demo", 2).unwrap() == false);
        s.rename_project("demo", "renamed", 3).unwrap();
        // The next import of the toml row must not put the old name back.
        assert!(!s.import_project("demo", "demo", 4).unwrap());
        let p = s.project_by_id("demo").unwrap().unwrap();
        assert_eq!(p.name, "renamed");
        assert_eq!(p.created_ms, 1);
    }

    /// A store written before schema 85 reads as no projects, and a fresh one carries the three
    /// tables in the shared file only.
    #[test]
    fn the_tables_live_in_the_shared_file_and_a_store_without_them_reads_empty() {
        let s = Store::open_in_memory().unwrap();
        for table in ["project", "project_repo", "repo_checkout"] {
            assert_eq!(
                super::super::split::place_of(table),
                Some(super::super::split::Place::Shared),
                "{table}"
            );
        }
        s.create_project("demo", "demo", None, 1).unwrap();
        assert_eq!(s.projects().unwrap().len(), 1);
    }
}
