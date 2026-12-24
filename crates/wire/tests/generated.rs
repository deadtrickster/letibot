//! The checked-in TypeScript and schema are what the generator writes now.
//! `UPDATE_FIXTURES=1` rewrites them.

use std::path::{Path, PathBuf};

use letibot_wire::generate::{schema_text, typescript};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("generated")
}

fn check(name: &str, want: &str) {
    let path = dir().join(name);
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        std::fs::create_dir_all(dir()).expect("generated dir");
        std::fs::write(&path, want).expect("write");
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        have == want,
        "{} is stale: run UPDATE_FIXTURES=1 cargo test -p letibot-wire",
        path.display()
    );
}

#[test]
fn the_typescript_is_current() {
    check("letibot-wire.ts", &typescript());
}

#[test]
fn the_schema_is_current() {
    check("letibot-wire.schema.json", &schema_text());
}
