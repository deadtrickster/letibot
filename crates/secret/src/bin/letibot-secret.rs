//! `letibot-secret ask|probe`: a program asks the person for a secret through the masked card.

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    letibot_secret::run(&args)
}
