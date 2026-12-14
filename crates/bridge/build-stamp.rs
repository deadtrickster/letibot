// The build stamp: this build's version and the commit it was made from, baked in at build
// time. Shared by every build script whose binary has to be able to say WHICH build it is -
// `crates/bridge/build.rs`, whose `exe_stamp` reads it back out of another copy's bytes, and
// `crates/harnessd/build.rs`, whose `--version` answers it so a `--migrate` can ask a host's
// installed daemon before it decides to compile anything there (`docs/remote-hosts.md` RH4).
// One definition, because two spellings of a stamp are two things that cannot be compared.

/// The commit this checkout is at, or `None` for a build from a source archive with no `.git`:
/// two such builds cannot be told apart, and comparing an unknown is not what this is for.
#[allow(dead_code)] // each includer uses a subset of this file
fn commit() -> Option<String> {
    let here = std::env::var("CARGO_MANIFEST_DIR").ok()?;
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(here)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8(out.stdout).ok()?.trim().to_string();
    let hex = sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit());
    hex.then_some(sha)
}

/// `v<version>+<commit>`, the shape `exe_stamp` embeds as its record and refuses to guess at.
/// A build with no commit says `unknown` for it, which is a fact and not a match: a stamp that
/// cannot be compared has to read as one, so that nothing treats it as proof of sameness.
#[allow(dead_code)]
fn build_stamp() -> String {
    format!(
        "v{}+{}",
        std::env::var("CARGO_PKG_VERSION").unwrap_or_default(),
        commit().unwrap_or_else(|| "unknown".to_string())
    )
}
