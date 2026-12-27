//! `letibot workflow` - run a workflow compiled to wasm.

use std::process::ExitCode;

pub fn run(_: &[String]) -> ExitCode {
    eprintln!("letibot workflow: not built yet");
    ExitCode::from(2)
}
