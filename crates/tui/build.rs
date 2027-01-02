//! Bakes the rpath to `libllama` into this crate's binaries, as `crates/acp/build.rs` does.
//! `tests/permission_card.rs` starts a real registry through `letibot-harnessd`, and under
//! `cargo test --workspace --features local` feature unification links `libllama` into that test
//! even though this crate asks for no default features.
//!
//! Without it dyld aborts that test: SIP strips `DYLD_*` at `/usr/bin/env` and `/bin/sh`, and
//! the library's directory is not one of dyld's defaults.
//!
//! And the build stamp: the head compares it with the build of the daemon it is attached to, and
//! it is the same stamp the harnessd installed beside it carries.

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
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
    println!("cargo:rustc-env=LETIBOT_BUILD_STAMP={}", build_stamp());
}
