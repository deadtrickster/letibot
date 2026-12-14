//! Bakes the same rpath `letibot-tokencore` bakes, for this crate's own binaries.
//! `cargo:rustc-link-arg` reaches the emitting package's targets and nothing downstream, so
//! tokencore's rpath does not help a `harnessd` that links `libllama`
//!
//! And the build stamp, on the same rule `crates/bridge/build.rs` bakes: `harnessd --version`
//! answers it, which is how `letibot --migrate` asks a host's installed daemon whether it is
//! this build before it decides to compile the tree there (`docs/remote-hosts.md` RH4).

include!("../llama/build-support.rs");
include!("../bridge/build-stamp.rs");

fn main() {
    println!("cargo:rerun-if-env-changed=LETIBOT_LLAMA_LIB");
    println!("cargo:rerun-if-env-changed=LETIBOT_LLAMA_DIR");
    println!("cargo:rerun-if-env-changed=HOME");
    println!("cargo:rerun-if-env-changed=CARGO_HOME");
    println!("cargo:rerun-if-env-changed=RUSTUP_HOME");
    let lib = llama_lib_dir();
    println!("cargo:rustc-link-search=native={}", lib.display());
    // `$ORIGIN` first, because it is what makes a packaged build possible: it is the binary's
    // own directory, so a tarball holding `harnessd` beside the llama.cpp libraries starts on
    // a machine with no llama.cpp.
    let origin = if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        "@loader_path"
    } else {
        "$ORIGIN"
    };
    println!("cargo:rustc-link-arg=-Wl,-rpath,{origin}");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
    println!("cargo:rustc-env=LETIBOT_BUILD_STAMP={}", build_stamp());
}
