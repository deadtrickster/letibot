//! A session that is closed holds nothing of the store it opened.
//!
//! The hub's immediate head door held the gate, and the gate holds that same hub and the corpus
//! sink with its store connection: a cycle that outlived the harness and kept the file open.

use super::*;

/// A scratch directory that removes itself.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One session over its own store, the way a daemon opens one: its own hub, its own registry, the
/// gate that the hub's immediate door is installed on. No vocabulary and no provider: the opening
/// is the whole of it.
fn a_session(dir: &std::path::Path, id: &str) -> Harness {
    let mut cfg = Config::for_this_box(dir);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    cfg.store = Some(dir.join("sessions.db"));
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    Harness::open_with_registry(&parts, cfg, hub, None, None, registry).expect("the session opens")
}

/// Every descriptor this process holds that points under `dir`. Scoped to this test's own scratch
/// so a test running in parallel cannot move the number. Canonical paths on both sides:
/// `scratch_root` may be the `/tmp/lbt-<pid>` alias of a longer temp dir, and `/proc/self/fd`
/// holds the real one.
#[cfg(target_os = "linux")]
fn fds_under(dir: &std::path::Path) -> Vec<String> {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut found = Vec::new();
    let Ok(fds) = std::fs::read_dir("/proc/self/fd") else {
        return found;
    };
    for fd in fds.flatten() {
        let Ok(target) = std::fs::read_link(fd.path()) else {
            continue;
        };
        if target.starts_with(&dir) {
            found.push(format!(
                "{} -> {}",
                fd.file_name().to_string_lossy(),
                target.display()
            ));
        }
    }
    found
}

/// Open a session and drop it, six times over. What the process holds afterwards must be what it
/// held before: the store connection is one per file per process and the harness owns it alone.
#[cfg(target_os = "linux")]
#[test]
fn a_closed_session_leaves_no_descriptor_of_its_own_behind() {
    let root = Scratch::new("session-close-fds");
    let mut dirs = Vec::new();
    for i in 0..6 {
        let dir = root.0.join(format!("s{i}"));
        std::fs::create_dir_all(&dir).expect("a scratch dir for one session");
        let h = a_session(&dir, &format!("s-close-{i}"));
        if i == 0 {
            // The premise: while a session is open its store IS open, so an empty answer below
            // means the session never started rather than that it let go.
            assert!(
                !fds_under(&dir).is_empty(),
                "an open session holds no descriptor under {}, so this test measures nothing",
                dir.display()
            );
        }
        drop(h);
        dirs.push(dir);
    }
    let leaked: Vec<String> = dirs.iter().flat_map(|d| fds_under(d)).collect();
    let _ = std::fs::remove_dir_all(&root.0);
    assert!(
        leaked.is_empty(),
        "{} descriptor(s) still point at sessions that are closed: {leaked:?}",
        leaked.len()
    );
}
