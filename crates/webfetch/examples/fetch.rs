//! Fetch one address through the crate's fetcher, printing exactly what the model would see, so every
//! policy is checkable from a shell.
//! `cargo run -q -p letibot-webfetch --example fetch -- https://github.com/romkatv/gitstatus`
//! Signed: set `LETIBOT_SIGNING_KEY_FILE` and `LETIBOT_SIGNATURE_AGENT`.
use letibot_tools::builtins::external::web::{FetchRequest, Fetcher, PageFormat};

fn main() {
    let mut args = std::env::args().skip(1);
    let url = args.next().expect("one url");
    let format = match args.next().as_deref() {
        Some("text") => PageFormat::Text,
        Some("html") => PageFormat::Html,
        _ => PageFormat::Markdown,
    };
    let mut f = letibot_webfetch::CurlFetcher::attach().expect("curl");
    // Web Bot Auth, as `[web_fetch] signing_key_file` and `signature_agent` would set it.
    if let (Ok(key), Ok(agent)) = (
        std::env::var("LETIBOT_SIGNING_KEY_FILE"),
        std::env::var("LETIBOT_SIGNATURE_AGENT"),
    ) {
        f = f.with_signer(letibot_webfetch::BotAuth::load(&key, &agent).expect("signing key"));
    }
    println!("describe: {}", f.describe());
    println!("asked:    {url}");
    match f.fetch(&FetchRequest { url, format }) {
        Ok(p) => {
            println!(
                "answered: {} — {} {}, {} bytes{}",
                p.final_url,
                p.status,
                p.content_type,
                p.bytes,
                if p.truncated { " TRUNCATED" } else { "" }
            );
            for n in &p.notes {
                println!("note: {n}");
            }
            println!("---");
            println!("{}", p.body);
        }
        Err(e) => println!("error: {e:?}"),
    }
}
