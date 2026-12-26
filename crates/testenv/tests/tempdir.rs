//! A test's directory goes with the test: on drop, on a panic, and with read-only entries in it.

use std::os::unix::fs::PermissionsExt;

use letibot_testenv::TempDir;

#[test]
fn a_dropped_guard_takes_its_tree_with_it() {
    let dir = TempDir::new("testenv-tempdir-drop");
    let at = dir.path().to_path_buf();
    std::fs::create_dir_all(dir.join("a/b")).unwrap();
    std::fs::write(dir.join("a/b/f"), "x").unwrap();
    drop(dir);
    assert!(!at.exists(), "{} is still there", at.display());
}

#[test]
fn read_only_entries_do_not_keep_the_tree() {
    let dir = TempDir::new("testenv-tempdir-ro");
    let at = dir.path().to_path_buf();
    let sealed = dir.join("pkg/mod");
    std::fs::create_dir_all(&sealed).unwrap();
    std::fs::write(sealed.join("go.mod"), "module x").unwrap();
    // As the Go module cache leaves its files: read-only, in read-only directories.
    for p in [sealed.join("go.mod"), sealed.clone(), dir.join("pkg")] {
        let mode = if p.is_dir() { 0o555 } else { 0o444 };
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    drop(dir);
    assert!(!at.exists(), "{} is still there", at.display());
}

#[test]
fn a_panicking_test_still_removes_its_tree() {
    let at = std::sync::Arc::new(std::sync::Mutex::new(None));
    let seen = at.clone();
    let r = std::panic::catch_unwind(move || {
        let dir = TempDir::new("testenv-tempdir-panic");
        *seen.lock().unwrap() = Some(dir.path().to_path_buf());
        panic!("the test failed");
    });
    assert!(r.is_err());
    let at = at.lock().unwrap().clone().expect("the guard was made");
    assert!(!at.exists(), "{} is still there", at.display());
}
