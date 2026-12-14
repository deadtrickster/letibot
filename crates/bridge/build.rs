//! Bakes the rpath to `libllama` into this crate's binaries, as `crates/turn/build.rs` does.
//! Tests start a real daemon through `harnessd`, so the test binary links `libllama`, and another
//! package's `cargo:rustc-link-arg` reaches none of this crate's targets.
//!
//! And the build stamp: `exe_stamp` refuses a bridge only when the binary installed over it was
//! built from something else, so it needs to know what THIS one is - the version and the commit,
//! both of which only a build can answer. The rule is shared with `crates/harnessd/build.rs`,
//! which puts the same stamp on its `--version` line.

include!("../llama/build-support.rs");
include!("build-stamp.rs");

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
