//! The folder check a chat's "other folder" runs on a host: the script, run here by `bash`.

use letibot_tools::remote::{FolderFacts, folder_facts_of, folder_script};

fn run(folder: &str, home: &std::path::Path) -> FolderFacts {
    let out = std::process::Command::new("bash")
        .arg("-c")
        .arg(folder_script(folder))
        .env("HOME", home)
        .output()
        .expect("bash runs");
    assert!(out.status.success(), "{out:?}");
    folder_facts_of(&String::from_utf8_lossy(&out.stdout))
}

#[test]
fn a_folder_is_resolved_on_the_box_with_its_home() {
    let dir = letibot_testenv::temp_dir().join(format!("folder-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let home = dir.canonicalize().unwrap();
    let repo = home.join("Projects/demo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(git.success());
    let plain = home.join("plain dir");
    std::fs::create_dir_all(&plain).unwrap();

    let f = run("~/Projects/demo", &home);
    assert_eq!(f.path.as_deref(), Some(repo.to_str().unwrap()));
    assert!(f.dir && f.git, "{f:?}");

    let f = run(plain.to_str().unwrap(), &home);
    assert!(f.dir && !f.git, "{f:?}");

    let f = run("~", &home);
    assert_eq!(f.path.as_deref(), Some(home.to_str().unwrap()));

    let f = run("~/nope'; touch x; '", &home);
    assert!(!f.dir && !f.git, "{f:?}");
    assert!(
        !home.join("x").exists(),
        "the path is data, never a command"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
