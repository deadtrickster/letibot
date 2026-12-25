//! Write the Web Bot Auth key directory for a signing key: the JWK Set body and the response's
//! own signature headers, as files a static server serves verbatim. Prints the keyid only.
//! `cargo run -q -p letibot-webfetch --example bot_auth_directory -- KEY.pem https://bot.example.com OUT_DIR [DAYS]`
use std::time::{SystemTime, UNIX_EPOCH};

use letibot_webfetch::BotAuth;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: bot_auth_directory KEY.pem https://<agent-host> OUT_DIR [DAYS=365]");
        std::process::exit(2);
    }
    let days: u64 = args
        .get(3)
        .map_or(365, |d| d.parse().expect("DAYS is a number"));
    let key = BotAuth::load(&args[0], &args[1]).unwrap_or_else(|why| {
        eprintln!("{why}");
        std::process::exit(1);
    });
    let authority = key.agent().trim_start_matches("https://").to_string();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let h = key.sign_directory_at(&authority, now, now + days * 86_400);
    let out = std::path::Path::new(&args[2]);
    std::fs::create_dir_all(out).expect("OUT_DIR");
    // No trailing newlines: the body is hashed by verifiers and the header files become values.
    for (name, text) in [
        ("http-message-signatures-directory", key.directory()),
        ("content-digest", h.content_digest),
        ("signature-input", h.signature_input),
        ("signature", h.signature),
    ] {
        std::fs::write(out.join(name), text).expect("write");
    }
    println!("keyid {}", key.keyid());
    println!("authority {authority}");
    println!("expires in {days} days");
}
