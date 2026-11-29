//! Bakes the rpath to `libllama` into this crate's binaries, as `crates/acp/build.rs` does.
//! `tests/permission_card.rs` starts a real registry through `letibot-harnessd`, and under
//! `cargo test --workspace --features local` feature unification links `libllama` into that test
//! even though this crate asks for no default features.
//!
//! MEASURED 2026-11-29, on the gate's red: of 534 test executables built under the gate's own
//! environment, 213 linked `libllama` and exactly ONE carried no rpath at all - this crate's
//! `permission_card`, the one llama-linking package with no build script to emit what the other
//! seven emit. dyld aborted it (`Library not loaded: @rpath/libllama.0.dylib`). Nothing else
//! reaches it: `DYLD_FALLBACK_LIBRARY_PATH` does not survive the gate's shell hops, because SIP
//! strips `DYLD_*` at `/usr/bin/env` and `/bin/sh` (the step saw it unset), and the library's
//! directory is not one of dyld's defaults.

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
