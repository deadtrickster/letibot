//! Bakes the rpath to `libllama` into this crate's binaries, since another package's
//! `cargo:rustc-link-arg` reaches none of this crate's targets, and bakes in the build
//! stamp `exe_stamp` needs: the version and the commit, which only a build can answer.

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
