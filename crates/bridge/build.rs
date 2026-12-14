//! Bakes the rpath to `libllama` into this crate's binaries, as `crates/turn/build.rs` does.
//! Tests start a real daemon through `harnessd`, so the test binary links `libllama`, and another
//! package's `cargo:rustc-link-arg` reaches none of this crate's targets.
//!
//! And the build stamp: `exe_stamp` refuses a bridge only when the binary installed over it was
//! built from something else, so it needs to know what THIS one is - the version and the commit,
//! both of which only a build can answer.

include!("../llama/build-support.rs");

fn main() {
    println!("cargo:rerun-if-env-changed=LETIBOT_LLAMA_LIB");
    println!("cargo:rerun-if-env-changed=LETIBOT_LLAMA_DIR");
    println!("cargo:rerun-if-env-changed=HOME");
    println!("cargo:rerun-if-env-changed=CARGO_HOME");
    println!("cargo:rerun-if-env-changed=RUSTUP_HOME");
    let lib = llama_lib_dir();
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
    println!("cargo:rustc-env=LETIBOT_BUILD_STAMP={}", build_stamp());
}

/// The commit this checkout is at, or `unknown` for a build from a source archive with no `.git`:
/// two such builds cannot be told apart, and comparing an unknown is not what this is for.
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

fn build_stamp() -> String {
    format!(
        "v{}+{}",
        std::env::var("CARGO_PKG_VERSION").unwrap_or_default(),
        commit().unwrap_or_else(|| "unknown".to_string())
    )
}
