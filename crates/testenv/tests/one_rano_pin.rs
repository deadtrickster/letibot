//! rano is pinned once, in the workspace manifest. A crate that names its own git rev drifts from
//! the others on the next bump, and two rano revs in one build are two incompatible `Line` types.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The `rano` dependency lines of a manifest, comments dropped.
fn rano_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| l.starts_with("rano ") || l.starts_with("rano=") || l.starts_with("rano."))
        .map(str::to_string)
        .collect()
}

#[test]
fn the_workspace_pins_rano_once() {
    let text = std::fs::read_to_string(root().join("Cargo.toml")).expect("workspace manifest");
    let lines = rano_lines(&text);
    assert_eq!(
        lines.len(),
        1,
        "one rano line in [workspace.dependencies]: {lines:?}"
    );
    assert!(
        lines[0].contains("rev = \""),
        "the pin names a rev: {}",
        lines[0]
    );
}

#[test]
fn no_crate_names_its_own_rano_rev() {
    let mut users = 0;
    for entry in std::fs::read_dir(root().join("crates"))
        .expect("crates dir")
        .flatten()
    {
        let manifest = entry.path().join("Cargo.toml");
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        for line in rano_lines(&text) {
            users += 1;
            assert_eq!(
                line.replace(' ', ""),
                "rano.workspace=true",
                "{} pins rano itself",
                manifest.display()
            );
        }
    }
    assert!(users > 0, "no crate depends on rano: the scan read nothing");
}

#[test]
fn rano_lines_skip_comments_and_other_crates() {
    let text = "# rano = { git = \"x\" }\nrano-core = 1\nrano.workspace = true # one pin\n";
    assert_eq!(rano_lines(text), ["rano.workspace = true"]);
}
