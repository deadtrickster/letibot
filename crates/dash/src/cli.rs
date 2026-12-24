//! `letibot-dash`: the supervisor's loop and its authoring verbs from a shell. The room coordinator
//! runs the same loop on a thread; this is for a box without one and for looking at the state.

use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde_json::Value;

use crate::{Env, build, list, load_state, now_ms, pass};

const USAGE: &str = "\
letibot-dash run [--every-s 5]                supervise every dashboard on this box
letibot-dash start --work JSON [--seat S] [--title T] [--id ID] [--parse rsync-progress2|counter|JSON]
                   [--expect-s N] [--tiles JSON] [--project P] [--ttl-s N]
                                              store a dashboard for a work item
letibot-dash attach SPEC.json                 store a hand-written spec
letibot-dash validate FILE.json               check a component document or a dashboard spec
letibot-dash once [ID...] | list              one pass now; or every dashboard and its state
  Env: LETIBOT_DASH_DIR, LETIBOT_STORE, LETIBOT_ARTIFACTD, LETIBOT_COMPONENTS_JS.";

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

fn json_arg(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.to_string()))
}

fn fail(why: impl std::fmt::Display) -> ExitCode {
    eprintln!("letibot-dash: {why}");
    ExitCode::from(1)
}

pub fn run(args: &[String]) -> ExitCode {
    let Some((verb, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if verb == "validate" {
        return validate(rest);
    }
    let env = match Env::from_env() {
        Ok(e) => e,
        Err(why) => return fail(why),
    };
    match verb.as_str() {
        "run" => {
            let every = flag(rest, "--every-s")
                .and_then(|s| s.parse().ok())
                .unwrap_or(5);
            crate::run(&env, Duration::from_secs(every), &AtomicBool::new(false));
            ExitCode::SUCCESS
        }
        "start" => {
            let Some(work) = flag(rest, "--work").map(json_arg) else {
                return fail("--work is required, e.g. '{\"seat_job\": \"j12\"}'");
            };
            let parse = flag(rest, "--parse").map(json_arg);
            let tiles = flag(rest, "--tiles").map(json_arg);
            let ask = build::Ask {
                work: &work,
                seat: flag(rest, "--seat"),
                title: flag(rest, "--title"),
                id: flag(rest, "--id"),
                parse: parse.as_ref(),
                expect_s: flag(rest, "--expect-s").and_then(|s| s.parse().ok()),
                tiles: tiles.as_ref(),
                sources: None,
                project: flag(rest, "--project"),
                ttl_s: flag(rest, "--ttl-s").and_then(|s| s.parse().ok()),
                lede: flag(rest, "--lede"),
            };
            match build::start(&env.dir, &ask) {
                Ok(v) => {
                    println!("{}", v["said"].as_str().unwrap_or_default());
                    ExitCode::SUCCESS
                }
                Err(why) => fail(why),
            }
        }
        "attach" => {
            let Some(path) = rest.first() else {
                return fail("attach takes a spec file");
            };
            let spec = match std::fs::read_to_string(path)
                .map_err(|e| e.to_string())
                .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()))
            {
                Ok(s) => s,
                Err(why) => return fail(format!("{path}: {why}")),
            };
            match crate::store(&env.dir, &spec) {
                Ok(at) => {
                    println!("stored {}", at.display());
                    ExitCode::SUCCESS
                }
                Err(why) => fail(why),
            }
        }
        "once" => {
            let ids = if rest.is_empty() {
                list(&env.dir)
            } else {
                rest.to_vec()
            };
            for id in ids {
                match pass(&env, &id, now_ms()) {
                    Ok(o) => println!("{id} {o:?}"),
                    Err(why) => println!("{id} failed: {why}"),
                }
            }
            ExitCode::SUCCESS
        }
        "list" => {
            for id in list(&env.dir) {
                let s = load_state(&env.dir, &id);
                println!(
                    "{id} {} {} {}",
                    s.status,
                    if s.refreshed_at > 0 {
                        crate::iso(s.refreshed_at)
                    } else {
                        "-".into()
                    },
                    s.reason
                );
            }
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// A file with `ui` is a component document; one with `sources` is a dashboard spec.
fn validate(rest: &[String]) -> ExitCode {
    let Some(path) = rest.first() else {
        return fail("validate takes a file");
    };
    let v: Value = match std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
    {
        Ok(v) => v,
        Err(why) => return fail(format!("{path}: {why}")),
    };
    let issues = if v.get("sources").is_some() {
        letibot_wire::ui::validate_spec(&v)
    } else {
        letibot_wire::ui::validate(&v)
    };
    for i in &issues {
        println!("{path}: {i}");
    }
    if issues.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
