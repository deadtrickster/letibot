//! `letibot prompt-head`: what the first request of a session costs before anybody says a word,
//! part by part - the head's sections, each tool schema, and the late tier's notes and rules.
//! It opens a real session with no store and no model, so the parts are the ones a session sends.

use std::path::PathBuf;

use letibot_tokencore::Vocab;

use crate::config::{Config, Seat, SeatOverlay};
use crate::harness::{Harness, Parts};

const USAGE: &str = "\
letibot prompt-head [--vocab GGUF] [--dir PATH] [--subagent] [--json]
  The size of the prompt a new session sends before its first message: system sections, tool
  schemas and the late tier (rules, AGENTS.md, skills, notes), largest first in each group.

  --vocab GGUF            count with this model's vocabulary (a build with `local`); without it the
                          counts are four bytes a token and the output says so
  --dir PATH              the project folder (default: the current one)
  --subagent              the seat a spawned subagent gets
  --json                  one object per part with its text, for another tokenizer";

/// One labelled piece of the prompt.
#[derive(Debug, Clone)]
pub struct Part {
    pub group: &'static str,
    pub name: String,
    pub text: String,
}

#[derive(Debug, Default)]
struct Args {
    vocab: Option<PathBuf>,
    dir: Option<PathBuf>,
    subagent: bool,
    json: bool,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut path = || {
            it.next()
                .map(PathBuf::from)
                .ok_or_else(|| format!("{a} needs a path"))
        };
        match a.as_str() {
            "--vocab" => out.vocab = Some(path()?),
            "--dir" => out.dir = Some(path()?),
            "--subagent" => out.subagent = true,
            "--json" => out.json = true,
            other => return Err(format!("no such argument: {other}\n{USAGE}")),
        }
    }
    Ok(out)
}

pub fn run(args: &[String]) -> std::process::ExitCode {
    use std::process::ExitCode;
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let args = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("letibot prompt-head: {e}");
            return ExitCode::from(2);
        }
    };
    match measured(&args) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("letibot prompt-head: {e}");
            ExitCode::FAILURE
        }
    }
}

fn measured(args: &Args) -> Result<String, String> {
    let dir = match &args.dir {
        Some(d) => d.clone(),
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let mut cfg = Config::for_this_box(&dir);
    cfg.vocab_gguf = args.vocab.clone();
    cfg.leticode_user = crate::leticode_config::load_user()?;
    let project = match crate::leticode_config::LeticodeConfig::discover(&dir) {
        Some(path) => crate::leticode_config::LeticodeConfig::load(&path)?,
        None => Default::default(),
    };
    cfg.leticode = cfg.leticode_user.overridden_by(&project);
    cfg.seat = Seat::Coder;
    cfg.allow_bash = true;
    cfg.unconfined = true;
    cfg.seat_overlay = Some(SeatOverlay::default());
    if args.subagent {
        cfg.parent_session_id = Some("s-prompt-head-parent".into());
    }
    let parts = Parts::load(&cfg).map_err(|e| e.to_string())?;
    let hub = letibot_sessionlog::Hub::new(&cfg.session_id);
    let h = Harness::open(&parts, cfg, hub).map_err(|e| e.to_string())?;
    let list = parts_of(&h);
    if args.json {
        return Ok(list
            .iter()
            .map(|p| {
                let row = serde_json::json!({
                    "group": p.group, "name": p.name, "text": p.text,
                });
                format!("{row}\n")
            })
            .collect());
    }
    let whole = (h.shown_prefix_tokens(), h.head_tokens());
    table(&list, &parts.vocab, whole)
}

/// Every part of `h`'s prompt before its first message, in prompt order.
pub fn parts_of(h: &Harness) -> Vec<Part> {
    let mut out: Vec<Part> = crate::config::head_sections()
        .into_iter()
        .map(|(name, text)| Part {
            group: "system",
            name: name.to_string(),
            text,
        })
        .collect();
    out.extend(h.prefix_tools().iter().map(|json| Part {
        group: "tools",
        name: tool_name(json),
        text: json.clone(),
    }));
    out.extend(h.late_parts_now().into_iter().map(|(name, text)| Part {
        group: "late",
        name,
        text,
    }));
    out
}

/// The name a rendered schema carries, whichever dialect wrapped it.
fn tool_name(json: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let name = v["function"]["name"].as_str().or(v["name"].as_str());
    name.unwrap_or("?").to_string()
}

fn count(vocab: &Vocab, text: &str) -> Result<usize, String> {
    if vocab.is_bytes() {
        return Ok(text.len() / 4);
    }
    vocab
        .tokenize_text(text)
        .map(|t| t.len())
        .map_err(|e| e.to_string())
}

/// The markdown the docs carry. `whole` is the rendered head and the head with its late tier, as
/// the session itself counts them: the template's own tokens are the difference from the parts.
fn table(list: &[Part], vocab: &Vocab, whole: (u64, u64)) -> Result<String, String> {
    let unit = if vocab.is_bytes() {
        "tokens (estimated, four bytes a token)"
    } else {
        "tokens"
    };
    let mut out = format!("| part | {unit} | bytes |\n|---|---:|---:|\n");
    for group in ["system", "tools", "late"] {
        let mut rows: Vec<(&Part, usize)> = Vec::new();
        for p in list.iter().filter(|p| p.group == group) {
            rows.push((p, count(vocab, &p.text)?));
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.1));
        let tokens: usize = rows.iter().map(|r| r.1).sum();
        let bytes: usize = rows.iter().map(|r| r.0.text.len()).sum();
        out.push_str(&format!(
            "| **{group}** ({}) | **{tokens}** | **{bytes}** |\n",
            rows.len()
        ));
        for (p, n) in rows {
            out.push_str(&format!("| {} | {n} | {} |\n", p.name, p.text.len()));
        }
    }
    out.push_str(&format!(
        "\nrendered head (system and tools): {} {unit}\nwith the late tier: {} {unit}\n",
        whole.0, whole.1
    ));
    Ok(out)
}
