//! `letibot door` - hold one model provider's rounds on this box, for a router restart
//! (`docs/door-hold.md`).

use std::process::ExitCode;

use letibot_provider::door_hold as hold;

const USAGE: &str = "\
letibot door ls                                     the held doors, and how many rounds wait
letibot door hold PROVIDER [--for SPAN] [--why TEXT]
                                                    every session's next round there waits
letibot door release PROVIDER                       let them go, oldest first
  PROVIDER is a name from providers.toml, or `local`. SPAN is `20m` or `1h30m`: 15m when absent, 2h
  at most, and the rounds go by themselves when it ends. A second hold replaces the first.";

pub fn run(args: &[String]) -> ExitCode {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let said = match words.as_slice() {
        ["--help" | "-h" | "help"] => Ok(USAGE.to_string()),
        [] | ["ls"] => ls(),
        ["hold", door, rest @ ..] => held(door, rest),
        ["release", door] => release(door),
        _ => Err(format!("letibot door: not understood\n{USAGE}")),
    };
    match said {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("{why}");
            ExitCode::from(2)
        }
    }
}

fn root() -> Result<std::path::PathBuf, String> {
    hold::root().ok_or_else(|| "no data directory: set HOME".into())
}

fn ls() -> Result<String, String> {
    let held = hold::list(&root()?);
    if held.is_empty() {
        return Ok("no door is held".into());
    }
    let lines: Vec<String> = held.iter().map(|(h, waiting)| h.line(*waiting)).collect();
    Ok(lines.join("\n"))
}

fn held(door: &str, rest: &[&str]) -> Result<String, String> {
    let (mut span, mut why) = (None, "");
    for pair in rest.chunks(2) {
        match pair {
            ["--for", v] => span = Some(*v),
            ["--why", v] => why = v,
            _ => return Err(format!("letibot door hold: not understood\n{USAGE}")),
        }
    }
    let door = hold::door_named(door, None)?;
    let by = std::env::var("USER").unwrap_or_else(|_| "a shell".into());
    let root = root()?;
    let held = hold::hold(&root, &door, &by, why, hold::span_of(span)?)?;
    Ok(held.line(hold::waiting(&root, &door)))
}

fn release(door: &str) -> Result<String, String> {
    let (root, door) = (root()?, hold::door_named(door, None)?);
    let waiting = hold::waiting(&root, &door);
    hold::release(&root, &door)?;
    Ok(format!(
        "`{door}` is released: {waiting} waiting round(s) go now, oldest first"
    ))
}
