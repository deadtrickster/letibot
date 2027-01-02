//! Bakes the rpath to `libllama` into this crate's binaries, as `crates/turn/build.rs` does: the
//! test binary links `libllama` through `harnessd`, and another package's link-arg reaches none of
//! this crate's targets. Also bakes the build stamp `exe_stamp` compares the installed binary to.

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
