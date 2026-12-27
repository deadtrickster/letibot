use super::*;
use letibot_testenv::TempDir;
use letibot_tools::backend::BackendError;

/// A home with a design folder, a repository and a worktree of it.
struct Host {
    dir: TempDir,
}

impl Host {
    fn new(tag: &str) -> Host {
        let dir = TempDir::new(tag);
        for (path, body) in [
            ("home/design/rules.md", "the rules"),
            ("home/design/.env", "KEY=1"),
            ("home/other/plan.md", "elsewhere"),
            ("home/repo/src/lib.rs", "main's"),
            ("home/repo/scratch/log.txt", "untracked"),
            ("home/wt/src/lib.rs", "the branch's"),
        ] {
            let at = dir.path().join(path);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, body).unwrap();
        }
        Host { dir }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join("home").join(path)
    }

    fn reach(&self) -> Reach {
        Reach::new(
            Some(self.at("")),
            &["~/design".to_string()],
            &self.at("wt"),
            Some(self.at("repo")),
        )
    }

    fn fate(&self, text: &str) -> Vec<Fate> {
        self.reach()
            .read(text)
            .into_iter()
            .map(|n| n.fate)
            .collect()
    }
}

#[test]
fn a_file_under_a_root_is_copied_however_the_message_spells_it() {
    let h = Host::new("brief-spelled");
    let absolute = h.at("design/rules.md").display().to_string();
    for text in [
        "Rules: ~/design/rules.md (read first).".to_string(),
        "`~/design/rules.md`".into(),
        "see $HOME/design/rules.md.".into(),
        "lines ~/design/rules.md:12-30, then go".into(),
        format!("RULES={absolute}"),
    ] {
        assert_eq!(h.fate(&text), vec![Fate::Copy], "{text}");
    }
}

#[test]
fn a_repository_file_is_the_sessions_own_copy_of_it() {
    let h = Host::new("brief-tree");
    assert_eq!(
        h.fate("fix ~/repo/src/lib.rs"),
        vec![Fate::Tree(h.at("repo"))]
    );
    assert_eq!(h.fate("fix ~/wt/src/lib.rs"), vec![Fate::Tree(h.at("wt"))]);
}

#[test]
fn what_stays_on_the_host_says_why() {
    let h = Host::new("brief-stays");
    std::os::unix::fs::symlink(h.at("other/plan.md"), h.at("design/link.md")).unwrap();
    for (text, why) in [
        ("~/other/plan.md", "outside"),
        ("~/design/link.md", "outside"),
        ("~/design/.env", "credentials"),
        ("~/design/", "folder"),
        ("~/design/*.md", "pattern"),
        ("~/repo/scratch/log.txt", "copy of the repository"),
    ] {
        match h.fate(text).as_slice() {
            [Fate::Stays(said)] => assert!(said.contains(why), "{text}: {said}"),
            other => panic!("{text}: {other:?}"),
        }
    }
    let big = std::fs::File::create(h.at("design/big.bin")).unwrap();
    big.set_len(FILE_MAX + 1).unwrap();
    assert!(matches!(
        h.fate("~/design/big.bin").as_slice(),
        [Fate::Stays(_)]
    ));
}

#[test]
fn a_path_that_is_not_this_hosts_is_not_reported() {
    let h = Host::new("brief-quiet");
    for text in [
        "run /usr/bin/env and read /etc/hosts",
        "https://example.com/home/design/rules.md",
        "/retry, then ~/design/not-there.md",
        "src/lib.rs",
    ] {
        assert_eq!(h.fate(text), vec![], "{text}");
    }
}

/// A guest that records what it is given.
#[derive(Default)]
struct Guest(Mutex<Vec<String>>);

impl Guest {
    fn took(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

impl ExecBackend for Guest {
    fn run(
        &self,
        _: &letibot_tools::backend::Command,
    ) -> Result<letibot_tools::backend::Output, BackendError> {
        Err(BackendError::Unsupported("a fake runs nothing"))
    }
    fn read(&self, path: &str) -> Result<Vec<u8>, BackendError> {
        Err(BackendError::NotFound(path.to_string()))
    }
    fn write(&self, _: &str, _: &[u8]) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("a fake writes nothing"))
    }
    fn list(&self, _: &str) -> Result<Vec<letibot_tools::backend::DirEntry>, BackendError> {
        Ok(Vec::new())
    }
    fn stat(&self, _: &str) -> Option<letibot_tools::backend::DirEntry> {
        None
    }
    fn describe(&self) -> String {
        "a guest that records what it is given".into()
    }
    fn processes_arc(&self) -> Option<Arc<dyn letibot_tools::ProcessHost>> {
        None
    }
    fn bring_host_file(&self, path: &Path, bytes: &[u8]) -> Result<(), BackendError> {
        let name = path.file_name().unwrap().to_string_lossy();
        let body = String::from_utf8_lossy(bytes);
        self.0.lock().unwrap().push(format!("{name}: {body}"));
        Ok(())
    }
    fn map_host_tree(&self, tree: &Path) -> Result<(), BackendError> {
        let name = tree.file_name().unwrap().to_string_lossy();
        self.0.lock().unwrap().push(format!("tree {name}"));
        Ok(())
    }
}

#[test]
fn each_version_of_a_file_crosses_once_and_what_stays_is_said_once() {
    let h = Host::new("brief-carry");
    let guest = Arc::new(Guest::default());
    let carrier = Carrier::new(guest.clone(), h.reach());
    let text = "~/design/rules.md ~/repo/src/lib.rs ~/other/plan.md";
    let said = carrier.carry(text).expect("one path stays");
    assert!(
        said.contains("other/plan.md") && !said.contains("rules.md"),
        "{said}"
    );
    assert_eq!(guest.took(), ["rules.md: the rules", "tree repo"]);

    assert_eq!(carrier.carry(text), None);
    assert_eq!(guest.took(), Vec::<String>::new());

    std::fs::write(h.at("design/rules.md"), "the rules, second edition").unwrap();
    assert_eq!(carrier.carry(text), None);
    assert_eq!(guest.took(), ["rules.md: the rules, second edition"]);
}

/// A message typed into a running turn is taken by the steering source and not by the turn's door.
#[test]
fn a_message_into_a_running_turn_brings_its_files() {
    use letibot_sessionlog::CommandKind;
    use letibot_turn::steering::SteeringSource;
    let h = Host::new("brief-steer");
    let guest = Arc::new(Guest::default());
    let hub = letibot_sessionlog::hub::Hub::new("s-brief-steer");
    let mut steering = crate::harness::HubSteering {
        brief_files: Some(Arc::new(Carrier::new(guest.clone(), h.reach()))),
        ..crate::harness::HubSteering::new(hub.clone())
    };
    for kind in [
        CommandKind::Prompt {
            text: "now read ~/design/rules.md".into(),
            attachments: Vec::new(),
            context: None,
            from: Some("cc@letibot".into()),
            delivery: Default::default(),
        },
        CommandKind::Message {
            from: "s-parent".into(),
            text: "and ~/wt/src/lib.rs".into(),
            intent: None,
        },
    ] {
        assert!(hub.submit_daemon("test", "test-1", kind));
        steering.try_next().expect("the message is taken");
    }
    assert_eq!(guest.took(), ["rules.md: the rules", "tree wt"]);
}
