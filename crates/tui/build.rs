//! Bakes the rpath to `libllama` into this crate's binaries, as `crates/acp/build.rs` does.
//! `tests/permission_card.rs` links `libllama` through a real registry, and SIP strips `DYLD_*`
//! at `/usr/bin/env` and `/bin/sh`, so dyld aborts unless that directory is a default.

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
}
