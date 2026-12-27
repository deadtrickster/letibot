use std::net::TcpListener;
use std::path::PathBuf;
use std::time::Instant;

use letibot_provider::testing::delta_door::{self, DeltaDoor};
use letibot_sessionlog::registry::SessionWiring;
use letibot_sessionlog::stop::StopCause;
use letibot_tokencore::store::{SessionRecord, SubagentRun};

use super::*;

/// A daemon's registry, store and release worker, with one self-hosted door, `lab`.
struct Daemon {
    dir: PathBuf,
    cfg: Config,
    registry: Arc<Registry>,
    releases: Releases,
    url: String,
}

impl Daemon {
    fn on(tag: &str, url: &str) -> Daemon {
        let dir =
            std::env::temp_dir().join(format!("letibot-kv-release-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let providers = dir.join("providers.toml");
        std::fs::write(
            &providers,
            format!(
                "[provider.lab]\nprotocol = \"chat-completions\"\nmodel = \"m\"\nurl = \"{url}\"\n\
                 hosting = \"self\"\n"
            ),
        )
        .unwrap();
        let mut cfg = Config::for_this_box(&dir);
        cfg.store = Some(dir.join("sessions.db"));
        cfg.logs_root = Some(dir.join("logs"));
        cfg.providers_file = Some(providers);
        let registry = Registry::new();
        registry.set_source(crate::sessions::StoreSessions::open(&cfg).expect("the store"));
        let releases = install(&registry, &cfg);
        Daemon {
            dir,
            cfg,
            registry,
            releases,
            url: url.to_string(),
        }
    }

    fn store(&self) -> Store {
        self.cfg.store_at().unwrap().open().unwrap()
    }

    /// A stored session that was served on the door.
    fn session(&self, id: &str, origin: Option<&str>, parent: Option<&str>) {
        let store = self.store();
        store
            .put_session(&SessionRecord {
                id: id.into(),
                title: None,
                model_id: "m".into(),
                dialect_sha: "d".into(),
                workspace_root: self.dir.display().to_string(),
                owner: "tester".into(),
                role: None,
                approvers: vec![],
                parent_session_id: parent.map(str::to_string),
            })
            .unwrap();
        if let Some(o) = origin {
            store.set_session_origin(id, o).unwrap();
        }
        Records::of(&self.cfg).held(id).note("lab", &self.url);
    }

    /// The ids `door` was asked to release, once everything queued is sent.
    fn released(&self, door: &DeltaDoor) -> Vec<String> {
        assert!(self.releases.drain(Duration::from_secs(60)));
        door.deleted()
            .iter()
            .map(|d| d.path.rsplit('/').next().unwrap().to_string())
            .collect()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_closed_package_and_an_archived_session_are_released_and_an_operators_close_is_not() {
    let door = delta_door::start();
    let d = Daemon::on("ends", &door.url);
    d.session("s-package", Some("package"), None);
    d.session("s-mine", Some("operator"), None);
    d.session("s-unsaid", None, None);
    for id in ["s-package", "s-mine", "s-unsaid"] {
        d.registry.session_ended(id, SessionEnd::Closed);
    }
    assert_eq!(d.released(&door), ["s-package"]);

    d.registry
        .archive("s-mine", "done", StopCause::Person)
        .expect("archived");
    assert_eq!(d.released(&door), ["s-package", "s-mine"]);

    // Said twice for one end: the package is archived later, with no turn between.
    d.registry
        .archive("s-package", "done", StopCause::Person)
        .expect("archived");
    assert_eq!(d.released(&door), ["s-package", "s-mine"]);
}

#[test]
fn a_session_closed_by_the_reaper_or_with_its_daemon_keeps_its_kv() {
    let door = delta_door::start();
    let d = Daemon::on("idle", &door.url);
    d.session("s-package", Some("package"), None);
    d.registry
        .create("s-package", "", SessionWiring::default())
        .unwrap();
    d.registry
        .close_session("s-package", StopCause::DaemonClose);
    d.registry.close();
    assert!(d.released(&door).is_empty());
}

#[test]
fn a_collected_child_is_released_unless_it_was_taken_up_again() {
    let door = delta_door::start();
    let d = Daemon::on("child", &door.url);
    d.session("s-1", Some("package"), None);
    d.session("s-1-sub-1", None, Some("s-1"));
    let run = |state: &str| SubagentRun {
        child_id: "s-1-sub-1".into(),
        parent_id: "s-1".into(),
        state: state.into(),
        prompt: "do it".into(),
        spec_json: "{}".into(),
        instance: "i-1".into(),
        resumes: 0,
        outcome: None,
        later_answer: None,
        delivered: true,
        stopped_by: None,
        started_ms: 1,
        updated_ms: 1,
    };
    d.store().put_subagent_run(&run("running")).unwrap();
    d.registry.session_ended("s-1-sub-1", SessionEnd::Collected);
    assert!(d.released(&door).is_empty(), "it is running a later turn");

    d.store().put_subagent_run(&run("done")).unwrap();
    d.registry.session_ended("s-1-sub-1", SessionEnd::Collected);
    assert_eq!(d.released(&door), ["s-1-sub-1"], "and never its parent");
}

#[test]
fn a_door_that_never_answers_holds_up_neither_the_end_nor_the_stop() {
    // Bound and never accepted: the connection opens and nothing is ever said on it.
    let mute = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/chat/completions", mute.local_addr().unwrap());
    let d = Daemon::on("mute", &url);
    d.session("s-package", Some("package"), None);
    let began = Instant::now();
    d.registry.session_ended("s-package", SessionEnd::Landed);
    assert!(!d.releases.drain(Duration::from_millis(200)));
    // Under the first request's own deadline, so neither call waited for the door.
    assert!(began.elapsed() < Duration::from_secs(4), "{began:?}");
}

#[test]
fn the_answer_is_a_metrics_row_with_the_bytes_freed() {
    use letibot_provider::release::Freed;
    let sent = [Released {
        door: "lab".into(),
        url: "http://h/v1/sessions/s-1".into(),
        outcome: Outcome::Freed(Freed {
            seats: 1,
            disk_records: 3,
            bytes_freed: 4096,
            deferred: true,
            cells: 2048,
            backends: 3,
            backends_failed: 1,
            ..Default::default()
        }),
        took: Duration::from_millis(7),
    }];
    let ((), rows) = letibot_metrics::capture(|| record("s-1", "archived", &sent));
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.kind, letibot_metrics::kind::KV_RELEASE);
    assert_eq!(r.outcome.as_deref(), Some("deferred"));
    assert_eq!(r.n, [Some(4096), Some(1), Some(3)]);
    for (key, n) in [("cells", 2048u64), ("backends", 3), ("backends_failed", 1)] {
        assert_eq!(r.get(key), Some(&n.into()), "{key}");
    }
    let line = said(&sent[0]);
    assert!(line.contains("1 of its 3 server(s)"), "{line}");
}
