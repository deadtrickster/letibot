//! What `SUDO_ASKPASS`, `SSH_ASKPASS` and `GIT_ASKPASS` run: the prompt on argv, the value on stdout.

fn main() -> std::process::ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    letibot_secret::askpass(&args)
}
