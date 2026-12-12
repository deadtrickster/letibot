//! Where a project sits, and where a session does, remembered. One durable mapping project
//! root → point name. `~/Projects/letibot` at *writes allowed*; a directory nobody has said
//! anything about at *always-ask*; `/etc` at *read-only* if the operator put it there.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use letibot_tokencore::store::Store;
use letibot_tools::mode::{Mode, UNSEEN_PROJECT};

/// A row the store could not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    pub line: usize,
    pub text: String,
    pub why: String,
}

/// A session's recorded point as its row keeps it: the point, the operator's word beside it, and
/// when the row was written.
pub type RecordedPoint = (Mode, Option<String>, i64);

/// The mapping, as last read from the store.
#[derive(Debug, Clone, Default)]
pub struct ModeStore {
    /// The session store the rows live in. `None` is a store that forgets, and says so.
    db: Option<PathBuf>,
    /// The file `session_mode` lives in: `db` for one store file, the project file of a split set.
    session_db: Option<PathBuf>,
    /// The legacy `modes.tsv` still to import, taken at the first read.
    legacy: Option<PathBuf>,
    by_root: BTreeMap<PathBuf, Mode>,
    /// When each project's row was written, unix ms, beside [`ModeStore::by_root`]. A restart
    /// compares it with a session's own row: the later of the two is the operator's latest word.
    set_at: BTreeMap<PathBuf, i64>,
    /// The operator's recorded consent, per root - the moment it was given, for the one
    /// point that needs one. `allow-all` on a bare host is reachable only through the
    /// operator's answer to a question ([`Mode::ALLOW_ALL_HERE`])
    consented: BTreeMap<PathBuf, String>,
    /// Rows that did not parse, kept so the disclosure can say so. Not dropped: a
    /// project whose row is malformed is a project the operator thinks they configured.
    pub unreadable: Vec<Unreadable>,
}

/// `$XDG_CONFIG_HOME/letibot/modes.tsv`, or `$HOME/.config/letibot/modes.tsv` - where the
/// rows were kept before the store held them, read once to import them.
pub fn legacy_path() -> Option<PathBuf> {
    letibot_paths::config_dir().map(|d| d.join("modes.tsv"))
}

impl ModeStore {
    /// The rows in the store at `db`. A store that cannot be opened is an empty one that says
    /// why in [`ModeStore::unreadable`] rather than stopping the daemon.
    pub fn load(db: &Path) -> ModeStore {
        let mut s = ModeStore {
            db: Some(db.to_path_buf()),
            session_db: Some(db.to_path_buf()),
            ..Default::default()
        };
        s.refresh();
        s
    }

    /// The store at `db`, not yet read - or a forgetful store when the daemon has no
    /// session store. Nothing is opened here
    pub fn open(db: Option<&Path>) -> ModeStore {
        ModeStore::open_split(db, db)
    }

    /// [`ModeStore::open`] for a split set: the project rows in `db`, the session rows in
    /// `session_db`, which is the folder's project file.
    pub fn open_split(db: Option<&Path>, session_db: Option<&Path>) -> ModeStore {
        ModeStore {
            db: db.map(Path::to_path_buf),
            session_db: session_db.map(Path::to_path_buf),
            legacy: db.and(legacy_path()),
            ..Default::default()
        }
    }

    /// Read the rows again - what any daemon wrote since this one last looked. Called at
    /// every session open and after every write, so no copy outlives the moment it is read.
    pub fn refresh(&mut self) {
        let Some(db) = &self.db else {
            return;
        };
        if let Some(tsv) = self.legacy.take() {
            let _ = import_tsv(db, &tsv);
        }
        self.by_root.clear();
        self.set_at.clear();
        self.consented.clear();
        self.unreadable.clear();
        let rows = match Store::open(db).and_then(|st| st.project_modes()) {
            Ok(rows) => rows,
            Err(e) => {
                self.unreadable.push(Unreadable {
                    line: 0,
                    text: db.display().to_string(),
                    why: format!("the store could not be read: {e}"),
                });
                return;
            }
        };
        for (i, r) in rows.into_iter().enumerate() {
            match Mode::parse(r.mode.trim()) {
                Ok(m) => {
                    let root = PathBuf::from(&r.root);
                    if let Some(when) = r.consented_at.filter(|c| !c.is_empty()) {
                        self.consented.insert(root.clone(), when);
                    }
                    self.set_at.insert(root.clone(), r.set_at);
                    self.by_root.insert(root, m);
                }
                Err(why) => self.unreadable.push(Unreadable {
                    line: i + 1,
                    text: format!("{}\t{}", r.mode, r.root),
                    why,
                }),
            }
        }
    }

    /// Where this project sits. The longest matching ancestor wins, so putting `~/Projects`
    /// at *writes allowed* covers everything under it and a single project inside it can still
    /// be pinned tighter.
    pub fn for_project(&self, root: &Path) -> Mode {
        let root = canonical(root);
        self.by_root
            .iter()
            .filter(|(k, _)| root.starts_with(k))
            .max_by_key(|(k, _)| k.as_os_str().len())
            .map(|(_, m)| *m)
            .unwrap_or(UNSEEN_PROJECT)
    }

    /// When the row this project sits by was written, if one is. Same longest-ancestor rule as
    /// [`ModeStore::for_project`], so the moment and the point always come from one row.
    pub fn project_set_at(&self, root: &Path) -> Option<i64> {
        let root = canonical(root);
        self.set_at
            .iter()
            .filter(|(k, _)| root.starts_with(k))
            .max_by_key(|(k, _)| k.as_os_str().len())
            .map(|(_, at)| *at)
    }

    /// Whether this project's point was set, as opposed to defaulted. A separate question from
    /// `for_project`, and the disclosure needs both
    pub fn is_set(&self, root: &Path) -> bool {
        let root = canonical(root);
        self.by_root.keys().any(|k| root.starts_with(k))
    }

    /// Put a project at a point, and write its row. The prerequisite check is not here.
    pub fn set(&mut self, root: &Path, mode: Mode) -> std::io::Result<()> {
        let root = canonical(root);
        // The consented spelling of `allow-all` keeps the recorded word too - it is the same
        // point, held under its other name (see [`stored_row`]).
        let allow_all = mode.name == Mode::ALLOW_ALL.name
            || mode.boundary == letibot_tools::mode::Boundary::OperatorConsented;
        let keep = allow_all
            .then(|| self.consented.get(&root).cloned())
            .flatten();
        self.write(&root, mode, keep)
    }

    /// The operator's recorded consent for this project, if they have given one. Read
    /// beside the row at open
    pub fn consent(&self, root: &Path) -> Option<&str> {
        let root = canonical(root);
        self.consented
            .iter()
            .filter(|(k, _)| root.starts_with(k))
            .max_by_key(|(k, _)| k.as_os_str().len())
            .map(|(_, when)| when.as_str())
    }

    /// Record the operator's answer, on the project's row.
    pub fn set_consent(&mut self, root: &Path, when: &str) -> std::io::Result<()> {
        let root = canonical(root);
        let mode = self.by_root.get(&root).copied().unwrap_or(Mode::ALLOW_ALL);
        self.write(&root, mode, Some(when.to_string()))
    }

    /// Forget it, for a point that does not need an answer. Reports whether there was one - a "forgotten" that forgot nothing is the kind of report that makes somebody think
    /// they revoked something.
    pub fn clear_consent(&mut self, root: &Path) -> std::io::Result<bool> {
        let root = canonical(root);
        let had = self.consented.contains_key(&root);
        if let Some(mode) = self.by_root.get(&root).copied() {
            self.write(&root, mode, None)?;
        }
        Ok(had)
    }

    /// Drop a project's row, putting it back to [`UNSEEN_PROJECT`]; the answer goes with it.
    /// Returns whether there was one.
    pub fn remove(&mut self, root: &Path) -> std::io::Result<bool> {
        let root = canonical(root);
        let Some(db) = &self.db else {
            self.consented.remove(&root);
            self.set_at.remove(&root);
            return Ok(self.by_root.remove(&root).is_some());
        };
        let had = Store::open(db)
            .and_then(|st| st.remove_project_mode(&root.display().to_string()))
            .map_err(std::io::Error::other)?;
        self.refresh();
        Ok(had)
    }

    /// Every project and where it sits, for a listing, sorted by root.
    pub fn list(&self) -> Vec<(&Path, Mode)> {
        self.by_root
            .iter()
            .map(|(k, m)| (k.as_path(), *m))
            .collect()
    }

    /// The point this session was put at, with the answer that opened it - `None` for a
    /// session nobody moved, which opens at its project's point.
    pub fn session(&self, session_id: &str) -> Option<(Mode, Option<String>)> {
        self.session_at(session_id).map(|(m, when, _)| (m, when))
    }

    /// [`ModeStore::session`], with the moment the row was written: an open compares it with the
    /// project's row so that a project moved LATER than the session is not overruled by it.
    pub fn session_at(&self, session_id: &str) -> Option<RecordedPoint> {
        self.session_row(session_id).0
    }

    /// [`ModeStore::session_at`], and WHY a row that is there could not be read. A row this build
    /// cannot parse is still the operator's recorded decision for this session, so an open that
    /// fell back to the command line's `--mode` without saying so would be applying a default over
    /// a decision. `None` as the reason is a session nobody ever moved.
    pub fn session_row(&self, session_id: &str) -> (Option<RecordedPoint>, Option<String>) {
        let Some(db) = &self.session_db else {
            return (None, None);
        };
        let (name, when, at) = match Store::open(db).and_then(|st| st.session_mode_at(session_id)) {
            Ok(Some(row)) => row,
            Ok(None) => return (None, None),
            Err(e) => {
                return (
                    None,
                    Some(format!(
                        "its point recorded in {} could not be read: {e}",
                        db.display()
                    )),
                );
            }
        };
        match Mode::parse(&name) {
            Ok(m) => (Some((m, when, at)), None),
            Err(why) => (
                None,
                Some(format!("its recorded point `{name}` cannot be read: {why}")),
            ),
        }
    }

    /// Record the point this session was put at.
    pub fn set_session(
        &self,
        session_id: &str,
        mode: Mode,
        consented: Option<&str>,
    ) -> std::io::Result<()> {
        let Some(db) = &self.session_db else {
            return Ok(());
        };
        let (name, consented) = stored_row(mode, consented);
        Store::open(db)
            .and_then(|st| st.set_session_mode(session_id, name, consented.as_deref()))
            .map_err(std::io::Error::other)
    }

    /// Say that a PERSON confirmed `allow-all` for this session at `when`, beside its row. The
    /// point's own `consented_at` is overwritten by the next move; this is not, which is the whole
    /// reason it exists (R418).
    pub fn confirm_session_allow_all(&self, session_id: &str, when: &str) -> std::io::Result<()> {
        let Some(db) = &self.session_db else {
            return Ok(());
        };
        Store::open(db)
            .and_then(|st| st.confirm_session_allow_all(session_id, when))
            .map_err(std::io::Error::other)?;
        Ok(())
    }

    /// The last instant a person confirmed `allow-all` on this session, if one ever did — including
    /// now, while the session stands somewhere narrower. This is the evidence a restore stands on
    /// (R418), so it is read from the row and never from what the asking seat claims.
    ///
    /// A row that cannot be read answers `None`, which is the direction that keeps the gate up: a
    /// store that predates the column, or a row that is not there, gets the head confirm.
    pub fn session_allow_all_confirmed(&self, session_id: &str) -> Option<String> {
        let db = self.session_db.as_ref()?;
        Store::open(db)
            .ok()?
            .session_allow_all_confirmed(session_id)
            .ok()
            .flatten()
    }

    /// Whose the point on this session's row is: `None` for one a person or a seat chose, else the
    /// word [`ModeStore::record_inherited`] left. Never a guess: a row that cannot be read answers
    /// `None`, which is the reading every row written before this column had.
    pub fn point_from(&self, session_id: &str) -> Option<String> {
        let db = self.session_db.as_ref()?;
        Store::open(db).ok()?.session_point_from(session_id).ok()?
    }

    /// Record the point a CHILD opened at, with whose it is - the point its parent handed it, or the
    /// same point seen through the child's own seat. The operator's rule: *a child's mode is its
    /// parent's live mode at spawn, consent included*, and this row is what answers *what did this
    /// child run at* afterwards (MEASURED 2026-12-12: none of a night's children had a row at all,
    /// so the store could not say).
    ///
    /// It is a RECORD and not a choice: the mark [`POINT_INHERITED`] is what makes a later open read
    /// it as a copy of the ceiling rather than as the child's own word, so a parent that narrows
    /// still narrows the child. `allow_all_confirmed_at` is deliberately NOT written - that column
    /// is *a person confirmed allow-all for THIS session* (R418), and the word was given for the
    /// parent's conversation.
    ///
    /// `when` is the moment that word was given, when the point is the consented `allow-all`: passed
    /// down rather than stamped now, because `stored_row` would otherwise date it to this record and
    /// a restore would quote an instant nobody answered at.
    pub fn record_inherited(
        &self,
        session_id: &str,
        mode: Mode,
        when: Option<&str>,
        from: &str,
    ) -> std::io::Result<()> {
        let Some(db) = &self.session_db else {
            return Ok(());
        };
        let (name, when) = stored_row(mode, when);
        Store::open(db)
            .and_then(|st| st.set_session_mode_from(session_id, name, when.as_deref(), Some(from)))
            .map_err(std::io::Error::other)
    }

    /// One row, written; then the table read back.
    fn write(&mut self, root: &Path, mode: Mode, consent: Option<String>) -> std::io::Result<()> {
        let (name, consent) = stored_row(mode, consent.as_deref());
        // What the in-memory table holds is what the row says, so `by_root` never carries the
        // confirmation's name: `clear_consent` reads a mode back out of it and a HERE there would
        // rewrite a consent the call means to forget.
        let mode = Mode::parse(name).unwrap_or(mode);
        let Some(db) = &self.db else {
            match &consent {
                Some(w) => self.consented.insert(root.to_path_buf(), w.clone()),
                None => self.consented.remove(root),
            };
            self.set_at
                .insert(root.to_path_buf(), letibot_tools::lifecycle::now_ms());
            self.by_root.insert(root.to_path_buf(), mode);
            return Ok(());
        };
        Store::open(db)
            .and_then(|st| {
                st.set_project_mode(&root.display().to_string(), name, consent.as_deref())
            })
            .map_err(std::io::Error::other)?;
        self.refresh();
        Ok(())
    }

    /// One line for the startup disclosure, with denominators.
    pub fn describe(&self, root: &Path) -> String {
        let mode = self.for_project(root);
        let where_ = match &self.db {
            Some(p) => p.display().to_string(),
            None => "nowhere — this daemon has no session store, so a change to this \
                     project's mode will not survive the daemon"
                .to_string(),
        };
        let mut s = if self.is_set(root) {
            format!("this project is at `{}` — {}", mode.name, mode.summary)
        } else {
            format!(
                "nobody has said where this project sits, so it is at `{}` — {}",
                mode.name, mode.summary
            )
        };
        s.push_str(&format!(
            " ({} project(s) recorded in {where_})",
            self.by_root.len()
        ));
        if !self.unreadable.is_empty() {
            s.push_str(&format!(
                ". {} row(s) there could not be read and were SKIPPED rather \
                 than guessed at: {}",
                self.unreadable.len(),
                self.unreadable
                    .iter()
                    .map(|u| format!("row {} ({})", u.line, u.why))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        s
    }
}

/// The row a point is written as. A consented `allow-all` lives under two spellings: the live
/// point is [`Mode::ALLOW_ALL_HERE`], and the row holds `allow-all` beside the operator's word,
/// because [`Mode::parse`] must not take the confirmation's name from a string (`Mode::NAMED`
/// deliberately omits it). A row written under the live name cannot be read back - and an
/// unparseable SESSION row is a silent drop, not an `unreadable` line: the session reopens at its
/// project's or the daemon's point while every word the operator read said allow-all (R416). The
/// consent defaults to the moment of writing when the caller carries none: the point standing at
/// all is the evidence a word was given, and the row must be able to say so on its own.
fn stored_row(mode: Mode, consented: Option<&str>) -> (&'static str, Option<String>) {
    if mode.boundary == letibot_tools::mode::Boundary::OperatorConsented {
        (
            Mode::ALLOW_ALL.name,
            Some(match consented {
                Some(when) => when.to_string(),
                None => letibot_flowy::seat::rfc3339_now(),
            }),
        )
    } else {
        (mode.name, consented.map(str::to_string))
    }
}

/// The point on a session's row is one the session CHOSE: a person's `/mode`, a seat's verb, a
/// restore. NULL in the column reads the same way, which is every row written before it.
pub const POINT_OWN: &str = "own";

/// The point on a session's row is the one its parent handed it at spawn: a RECORD, not a choice.
pub const POINT_INHERITED: &str = "inherited";

/// The same point seen through the child's own seat, which could not carry the parent's. A record
/// as well, and the mark that tells a reader the child is not standing somewhere it chose.
pub const POINT_INHERITED_CLAMPED: &str = "inherited-clamped";

/// Whether a row's mark says the point on it was INHERITED rather than chosen. The one test the
/// open makes, kept beside the words so the two cannot drift.
pub fn was_inherited(from: &str) -> bool {
    from == POINT_INHERITED || from == POINT_INHERITED_CLAMPED
}

/// A moved session's rows: its own, and its project's when `project` names one (a root's).
/// The consent is written only beside the point that needs it.
pub fn record(
    store: &std::sync::RwLock<ModeStore>,
    project: Option<&Path>,
    session_id: &str,
    mode: Mode,
    consented: bool,
) -> std::io::Result<()> {
    let consented_here = consented && mode.name == Mode::ALLOW_ALL.name;
    let when = consented_here.then(letibot_flowy::seat::rfc3339_now);
    record_at(store, project, session_id, mode, when.as_deref())
}

/// `record` with the answer's instant GIVEN rather than now. `Some(when)` means *a person confirmed
/// this `allow-all` at `when`*: it goes beside the point, and it is stamped in the column that a
/// later narrowing does not clear. A restore passes the ORIGINAL instant, because what the record
/// is quoting is the moment the word was given, not the moment a seat asked again (R418).
pub fn record_at(
    store: &std::sync::RwLock<ModeStore>,
    project: Option<&Path>,
    session_id: &str,
    mode: Mode,
    when: Option<&str>,
) -> std::io::Result<()> {
    let mut st = store.write().unwrap_or_else(|e| e.into_inner());
    st.set_session(session_id, mode, when)?;
    if let Some(when) = when {
        st.confirm_session_allow_all(session_id, when)?;
    }
    if let Some(workspace) = project {
        st.set(workspace, mode)?;
        if let Some(when) = when {
            st.set_consent(workspace, when)?;
        }
    }
    Ok(())
}

/// The rows `modes.tsv` held, into the store - once per store. A row the store already
/// has is not overwritten (the store's is newer), and the file is left exactly where it is
pub fn import_tsv(db: &Path, tsv: &Path) -> std::io::Result<usize> {
    let Ok(text) = std::fs::read_to_string(tsv) else {
        return Ok(0);
    };
    let st = Store::open(db).map_err(std::io::Error::other)?;
    let source = tsv.display().to_string();
    if st.mode_imported(&source).map_err(std::io::Error::other)? {
        return Ok(0);
    }
    let have: std::collections::BTreeSet<String> = st
        .project_modes()
        .map_err(std::io::Error::other)?
        .into_iter()
        .map(|r| r.root)
        .collect();
    let mut n = 0;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut f = line.split('\t');
        let (Some(name), Some(root)) = (f.next(), f.next()) else {
            continue;
        };
        let (name, root) = (name.trim(), root.trim());
        let consent = f.next().map(str::trim).filter(|c| !c.is_empty());
        if have.contains(root) {
            continue;
        }
        st.set_project_mode(root, name, consent)
            .map_err(std::io::Error::other)?;
        n += 1;
    }
    st.mark_mode_imported(&source)
        .map_err(std::io::Error::other)?;
    Ok(n)
}

/// Resolve a path as far as the filesystem allows, and keep it as given otherwise.
/// `canonicalize` fails for a directory that does not exist, and a project root that does
/// not exist yet is a thing an operator may reasonably configure ahead of time.
fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store of its own per call, in a directory removed when the test ends.
    struct Db(PathBuf);

    impl Drop for Db {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl Db {
        fn path(&self) -> PathBuf {
            self.0.join("sessions.db")
        }
    }

    fn db(name: &str) -> Db {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = letibot_sessionlog::testing::scratch_root()
            .join(format!("letibot-modes-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Db(d)
    }

    /// A split set keeps a session's mode in its project file: written there and read back from
    /// there, with the shared file never asked for a table it does not hold.
    #[test]
    fn a_split_set_keeps_the_session_mode_in_the_project_file() {
        let d = db("split-session");
        let shared = d.0.join("shared.db");
        let project = d.0.join("project.db");
        let s = ModeStore::open_split(Some(&shared), Some(&project));
        s.set_session("s-1", Mode::ALLOW_ALL, Some("now"))
            .expect("the session's point is recorded");
        let (mode, when) = s.session("s-1").expect("and read back");
        assert_eq!(mode.name, Mode::ALLOW_ALL.name);
        assert_eq!(when.as_deref(), Some("now"));
        let in_shared = Store::open(&shared)
            .expect("shared")
            .session_mode("s-1")
            .expect("readable");
        assert!(in_shared.is_none(), "the row went to the shared file");
    }

    /// The operator's answer round-trips, and only on the row it was given for - and
    /// moving that project anywhere else forgets it, so `/mode` away and back cannot resurrect
    /// an older `yes`.
    #[test]
    fn the_operators_answer_round_trips_and_only_where_it_was_given() {
        let d = db("consent");
        let mine = d.0.join("mine");
        let theirs = d.0.join("theirs");
        let when = "2026-10-10T13:22:13+00:00";

        let mut s = ModeStore::load(&d.path());
        s.set(&mine, Mode::ALLOW_ALL).expect("set the row");
        s.set_consent(&mine, when).expect("record the answer");
        assert_eq!(s.consent(&mine), Some(when), "the answer did not come back");
        assert_eq!(
            s.consent(&theirs),
            None,
            "an answer travelled to another project"
        );

        let back = ModeStore::load(&d.path());
        assert_eq!(
            back.consent(&mine),
            Some(when),
            "the answer did not survive"
        );
        assert_eq!(back.for_project(&mine).name, "allow-all");

        let mut s = ModeStore::load(&d.path());
        s.set(&mine, Mode::WRITES_ALLOWED).expect("move the row");
        assert_eq!(s.consent(&mine), None, "the answer outlived its row");
        assert_eq!(ModeStore::load(&d.path()).consent(&mine), None);

        // And the row and the answer arriving in the other order keep each other.
        let mut s = ModeStore::load(&d.path());
        s.set_consent(&theirs, when).unwrap();
        s.set(&theirs, Mode::ALLOW_ALL).unwrap();
        assert_eq!(ModeStore::load(&d.path()).consent(&theirs), Some(when));
    }

    /// Two daemons share the store, and neither drops the other's row across a restart or
    /// reseat. Each workspace has its own daemon.
    #[test]
    fn two_daemons_writing_the_store_keep_each_others_rows() {
        let d = db("two-daemons");
        let peerdb = d.0.join("peerdb");
        let letim = d.0.join("letim");
        let when = "2026-10-12T07:00:00Z";

        let mut a = ModeStore::load(&d.path());
        let mut b = ModeStore::load(&d.path());
        a.set(&peerdb, Mode::ALLOW_ALL).unwrap();
        a.set_consent(&peerdb, when).unwrap();
        b.set(&letim, Mode::ALLOW_ALL).unwrap();

        let back = ModeStore::load(&d.path());
        assert_eq!(
            back.for_project(&peerdb).name,
            "allow-all",
            "peerdb's row went"
        );
        assert_eq!(back.consent(&peerdb), Some(when), "peerdb's answer went");
        assert_eq!(back.for_project(&letim).name, "allow-all");

        // A daemon holding an older read sees the row once it looks again.
        let mut c = ModeStore::load(&d.path());
        a.set(&d.0.join("later"), Mode::READ_ONLY).unwrap();
        assert!(!c.is_set(&d.0.join("later")));
        c.refresh();
        assert!(c.is_set(&d.0.join("later")), "a fresh read sees it");
    }

    /// The consented `allow-all` round-trips (R416): the live point is `ALLOW_ALL_HERE`, whose
    /// name `Mode::parse` refuses, so the row must go down as `allow-all` beside the recorded
    /// word - a session row written under the confirmation's own name came back as NO ROW on the
    /// reopen, and the session stood at automode while every word the operator had read said
    /// allow-all. Both rows, and the in-memory table, carry the stored spelling.
    #[test]
    fn the_consented_allow_all_round_trips_under_its_stored_name() {
        let d = db("here-round-trip");
        let ws = d.0.join("cachetier");
        let s = ModeStore::load(&d.path());
        s.set_session("s-1", Mode::ALLOW_ALL_HERE, None).unwrap();
        let (m, when, _) = ModeStore::load(&d.path())
            .session_at("s-1")
            .expect("the row reads back, not a silent drop");
        assert_eq!(m.name, "allow-all");
        assert!(when.is_some(), "the row carries a word of its own");

        let mut s = ModeStore::load(&d.path());
        s.set(&ws, Mode::ALLOW_ALL_HERE).unwrap();
        assert_eq!(s.for_project(&ws).name, "allow-all");
        assert!(s.consent(&ws).is_some(), "the project's word survived");
        let back = ModeStore::load(&d.path());
        assert_eq!(back.for_project(&ws).name, "allow-all");
        assert!(back.consent(&ws).is_some());
        assert!(back.unreadable.is_empty(), "nothing there failed to parse");

        // And forgetting the word forgets it, from the HERE-spelled row too: `/mode <other>`
        // takes the point back and the confirmation must not resurrect on the next open.
        let mut s = ModeStore::load(&d.path());
        s.set(&ws, Mode::WRITES_ALLOWED).unwrap();
        assert_eq!(ModeStore::load(&d.path()).consent(&ws), None);
    }

    /// A session keeps the point it was put at, whatever its project's row says later.
    #[test]
    fn a_session_keeps_its_own_point() {
        let d = db("session");
        let s = ModeStore::load(&d.path());
        assert_eq!(s.session("s-1"), None, "nobody moved it");
        s.set_session("s-1", Mode::ALLOW_ALL, Some("t")).unwrap();
        let (m, when) = ModeStore::load(&d.path()).session("s-1").unwrap();
        assert_eq!(m.name, "allow-all");
        assert_eq!(when.as_deref(), Some("t"));
    }

    /// `modes.tsv` is imported once, and left where it is. A row the store already has is
    /// the newer and is kept; a row removed after the import does not come back.
    #[test]
    fn the_legacy_file_is_imported_once_and_left_alone() {
        let d = db("import");
        let tsv = d.0.join("modes.tsv");
        let a = d.0.join("a");
        let b = d.0.join("b");
        std::fs::write(
            &tsv,
            format!(
                "# a comment\nallow-all\t{}\t2026-10-12T07:54:18Z\nread-only\t{}\n",
                a.display(),
                b.display()
            ),
        )
        .unwrap();
        let mut s = ModeStore::load(&d.path());
        s.set(&b, Mode::WRITES_ALLOWED).unwrap();

        assert_eq!(
            import_tsv(&d.path(), &tsv).unwrap(),
            1,
            "only the row it lacks"
        );
        assert!(tsv.exists(), "the file is left where it is");
        let mut s = ModeStore::load(&d.path());
        assert_eq!(s.consent(&a), Some("2026-10-12T07:54:18Z"));
        assert_eq!(
            s.for_project(&b).name,
            "writes allowed",
            "the store's row is newer"
        );

        assert!(s.remove(&a).unwrap());
        assert_eq!(import_tsv(&d.path(), &tsv).unwrap(), 0, "once");
        assert!(
            !ModeStore::load(&d.path()).is_set(&a),
            "a removed row stays removed"
        );
    }

    /// A directory nobody has configured is at `automode`, and says nobody said.
    #[test]
    fn an_unseen_project_is_automode_and_says_nobody_said() {
        let s = ModeStore::default();
        let root = Path::new("/tmp/never-configured");
        assert_eq!(s.for_project(root).name, "automode");
        assert!(!s.is_set(root));
        let d = s.describe(root);
        assert!(d.contains("nobody has said"), "{d}");
    }

    #[test]
    fn a_project_round_trips_through_the_store() {
        let d = db("round-trip");
        let root = d.0.join("p");
        let mut s = ModeStore::load(&d.path());
        s.set(&root, Mode::WRITES_ALLOWED).unwrap();

        let mut back = ModeStore::load(&d.path());
        assert_eq!(back.for_project(&root).name, "writes allowed");
        assert!(back.is_set(&root));
        assert_eq!(back.list().len(), 1);
        assert!(back.remove(&root).unwrap(), "there was a row");
        assert!(!back.remove(&root).unwrap(), "and now there is not");
        assert_eq!(
            ModeStore::load(&d.path()).for_project(&root).name,
            "automode"
        );
    }

    /// The longest matching ancestor wins, and a parent does not inherit from a
    /// child. The second half is the dangerous direction: a subdirectory at
    /// writes-allowed must not widen the tree above it.
    #[test]
    fn the_longest_ancestor_wins_and_a_parent_inherits_nothing() {
        let mut s = ModeStore::default();
        s.by_root
            .insert(PathBuf::from("/home/x/Projects"), Mode::WRITES_ALLOWED);
        s.by_root
            .insert(PathBuf::from("/home/x/Projects/secret"), Mode::READ_ONLY);
        assert_eq!(
            s.for_project(Path::new("/home/x/Projects/letibot")).name,
            "writes allowed"
        );
        assert_eq!(
            s.for_project(Path::new("/home/x/Projects/secret/sub")).name,
            "read-only",
            "the tighter, longer row wins"
        );
        assert_eq!(
            s.for_project(Path::new("/home/x")).name,
            "automode",
            "a parent must not inherit a child's widening"
        );
    }

    /// A row this build cannot read is reported and skipped, never guessed at, and a
    /// write to another project leaves it in the store.
    #[test]
    fn an_unknown_row_is_reported_skipped_and_kept() {
        let d = db("unknown-row");
        let st = Store::open(&d.path()).unwrap();
        st.set_project_mode("/home/x/a", "writes allowed", None)
            .unwrap();
        st.set_project_mode("/home/x/b", "yolo", None).unwrap();
        drop(st);
        let mut s = ModeStore::load(&d.path());
        assert_eq!(s.unreadable.len(), 1, "{:?}", s.unreadable);
        assert_eq!(s.for_project(Path::new("/home/x/a")).name, "writes allowed");
        assert_eq!(s.for_project(Path::new("/home/x/b")).name, "automode");
        let desc = s.describe(Path::new("/home/x/b"));
        assert!(desc.contains("could not be read"), "{desc}");
        assert!(desc.contains("SKIPPED"), "{desc}");

        s.set(Path::new("/home/x/c"), Mode::READ_ONLY).unwrap();
        let rows = Store::open(&d.path()).unwrap().project_modes().unwrap();
        assert!(rows.iter().any(|r| r.mode == "yolo"), "{rows:?}");
    }

    /// A store with nowhere to write says so rather than silently forgetting.
    #[test]
    fn a_store_with_no_path_admits_it_forgets() {
        let mut s = ModeStore::default();
        s.set(Path::new("/tmp/x"), Mode::WRITES_ALLOWED).unwrap();
        let d = s.describe(Path::new("/tmp/x"));
        assert!(d.contains("will not survive"), "{d}");
    }

    /// R418: a person's answer is written TWICE - beside the point, where a resume reads it, and in
    /// the column a later move cannot clear - and the restore of that point writes the ORIGINAL
    /// instant, because a record saying "confirmed at the moment of the retry" records something that
    /// never happened.
    #[test]
    fn a_confirmed_answer_outlives_the_move_that_drops_its_point() {
        let d = db("record-at");
        let store = std::sync::RwLock::new(ModeStore::load(&d.path()));

        record(&store, None, "s-1", Mode::ALLOW_ALL, true).expect("the confirm is recorded");
        let given = {
            let g = store.read().unwrap();
            let (m, when) = g.session("s-1").expect("the row reads");
            assert_eq!(m.name, Mode::ALLOW_ALL.name);
            let when = when.expect("the answer is written beside the point it opened");
            assert_eq!(
                g.session_allow_all_confirmed("s-1").as_deref(),
                Some(when.as_str()),
                "the same instant is stamped where a move cannot reach it"
            );
            when
        };

        // The point is dropped. Its own answer goes with it - that is the bug's root, and the reason
        // the answer is kept a second time.
        record(&store, None, "s-1", Mode::READ_ONLY, false).expect("the narrowing is recorded");
        {
            let g = store.read().unwrap();
            assert_eq!(
                g.session("s-1").expect("the row").1,
                None,
                "the point's own answer belongs to the point"
            );
            assert_eq!(
                g.session_allow_all_confirmed("s-1").as_deref(),
                Some(given.as_str()),
                "the record that a person answered outlives the point it answered"
            );
        }

        // The restore writes that ORIGINAL instant back beside the point, which is what a resume
        // re-derives the consented point from (`harness/open.rs`).
        record_at(&store, None, "s-1", Mode::ALLOW_ALL, Some(&given))
            .expect("the point is put back on the strength of its own record");
        {
            let g = store.read().unwrap();
            let (m, when) = g.session("s-1").expect("the row reads");
            assert_eq!(m.name, Mode::ALLOW_ALL.name);
            assert_eq!(
                when.as_deref(),
                Some(given.as_str()),
                "the original instant"
            );
        }

        // A move nobody confirmed stamps nothing: a point cannot gain an answer it was never given.
        record(&store, None, "s-2", Mode::READ_ONLY, false).expect("a plain move");
        assert_eq!(
            store.read().unwrap().session_allow_all_confirmed("s-2"),
            None,
            "an answer nobody gave is not on record"
        );
    }
}

#[cfg(test)]
mod reference_tests {
    use letibot_config_ref::files::MODES;

    /// Every mode a row may name is in the reference's column type.
    #[test]
    fn every_mode_is_listed() {
        let t = MODES.table("").unwrap();
        let ty = t.keys[0].ty;
        for m in letibot_tools::mode::Mode::NAMED {
            let name = m.name.replace(' ', "-");
            assert!(ty.split(" | ").any(|w| w == name), "{name} not in `{ty}`");
        }
        assert_eq!(t.keys.len(), 3, "import_tsv reads three columns");
    }
}
