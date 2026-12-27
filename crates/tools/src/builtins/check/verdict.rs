//! The script's output read back as a verdict. Green has to be said: a section that is missing or
//! reads as anything but its own success line is red.

/// The most lines one list may add to a settlement; the rest is one `job_output` away.
const MAX_NAMES: usize = 40;
const MAX_PANICS: usize = 6;
const MAX_LINE: usize = 240;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub green: bool,
    pub text: String,
}

/// What the script said about one crate.
#[derive(Default)]
struct Row {
    passed: Option<u64>,
    failed: Option<u64>,
    new: Option<u64>,
    names: Vec<String>,
}

#[derive(PartialEq)]
enum Reading {
    Nothing,
    Lock,
    Fmt,
    Clippy,
    New,
}

pub fn read(out: &str, asked: &[String]) -> Verdict {
    let mut rows: Vec<Row> = asked.iter().map(|_| Row::default()).collect();
    let (mut lock, mut fmt) = (None::<String>, None::<String>);
    let (mut clippy, mut clippy_ran) = (Vec::new(), false);
    let mut panics: Vec<String> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut done = false;
    let mut reading = Reading::Nothing;
    let mut lines = out.lines().map(str::trim).filter(|l| !l.is_empty());
    while let Some(line) = lines.next() {
        if let Some(head) = line.strip_prefix("### ") {
            reading = match head.split_whitespace().next() {
                Some("lock") => Reading::Lock,
                Some("fmt") => Reading::Fmt,
                Some("clippy") => {
                    clippy_ran = true;
                    Reading::Clippy
                }
                Some("done") => {
                    done = true;
                    Reading::Nothing
                }
                _ => Reading::Nothing,
            };
        } else if line.contains(" panicked at ") {
            // The message is the line after the place.
            let said = lines.next().unwrap_or_default();
            panics.push(format!("{}\n      {}", clip(line), clip(said)));
            reading = Reading::Nothing;
        } else if let Some((krate, said)) = line
            .strip_prefix("-- ")
            .and_then(|rest| rest.split_once(": "))
        {
            let row = asked
                .iter()
                .position(|a| a == krate)
                .and_then(|i| rows.get_mut(i));
            if let Some(row) = row {
                match said.strip_prefix("NEW failures: ") {
                    Some(n) => {
                        row.new = first_number(n);
                        row.names = std::mem::take(&mut names);
                    }
                    None => {
                        row.passed = number_after(said, "passed");
                        row.failed = number_after(said, "failed");
                    }
                }
            }
            names.clear();
            reading = Reading::Nothing;
        } else if line == "NEW:" || line.starts_with("NO TESTS RAN") {
            reading = Reading::New;
        } else if line == "known:" || line == "panics:" {
            reading = Reading::Nothing;
        } else {
            match reading {
                Reading::Lock => lock = Some(line.to_string()),
                Reading::Fmt => fmt = Some(line.to_string()),
                Reading::Clippy => clippy.push(line.to_string()),
                Reading::New => names.push(line.to_string()),
                Reading::Nothing => {}
            }
        }
    }

    let mut green = done;
    let mut text = String::new();
    let mut say = |ok: bool, line: String| {
        green &= ok;
        text.push_str("\n  ");
        text.push_str(&line);
    };
    for (krate, row) in asked.iter().zip(&rows) {
        match (row.passed, row.failed, row.new) {
            (Some(p), Some(f), Some(0)) => say(true, format!("{krate}: {p} passed, {f} failed")),
            (Some(p), Some(f), Some(n)) => {
                say(false, format!("{krate}: {p} passed, {f} failed, {n} NEW"))
            }
            (_, _, Some(_)) => say(false, format!("{krate}: no tests ran")),
            _ => say(false, format!("{krate}: no answer")),
        }
        for name in row.names.iter().take(MAX_NAMES) {
            say(true, format!("  {}", clip(name)));
        }
        if row.names.len() > MAX_NAMES {
            say(
                true,
                format!("  … and {} more", row.names.len() - MAX_NAMES),
            );
        }
    }
    match lock.as_deref() {
        Some("ok") => say(true, "lock: ok".into()),
        said => say(
            false,
            format!("lock: {}", clip(said.unwrap_or("no answer"))),
        ),
    }
    // The script keeps only the format check's last line, so its success lines are what green is.
    match fmt.as_deref() {
        Some(l) if formatted(l) => say(true, "fmt: ok".into()),
        said => say(false, format!("fmt: {}", clip(said.unwrap_or("no answer")))),
    }
    // `<count> <line>`. Lints are errors under `-D warnings`; a warning left is cargo's own.
    let lints = clippy.iter().any(|l| {
        !l.split_whitespace()
            .nth(1)
            .is_some_and(|w| w.starts_with("warning"))
    });
    match (clippy_ran, lints) {
        (true, false) => say(true, "clippy: clean".into()),
        (true, true) => say(false, "clippy: NOT clean".into()),
        (false, _) => say(false, "clippy: no answer".into()),
    }
    for l in clippy.iter().take(MAX_NAMES) {
        say(true, format!("  {}", clip(l)));
    }
    if !done {
        say(false, "the script did not reach its last line".into());
    }
    if !panics.is_empty() {
        say(true, "first panics:".into());
        for p in panics.iter().take(MAX_PANICS) {
            say(true, format!("  {p}"));
        }
    }
    Verdict { green, text }
}

fn formatted(line: &str) -> bool {
    line == "check-fmt: all formatted"
        || line == "check-fmt: this change touches no Rust files"
        || (line.starts_with("check-fmt: all ") && line.ends_with(" are formatted"))
}

fn first_number(s: &str) -> Option<u64> {
    s.split_whitespace().next()?.parse().ok()
}

fn number_after(s: &str, word: &str) -> Option<u64> {
    let mut words = s.split_whitespace();
    words.find(|w| *w == word)?;
    words.next()?.parse().ok()
}

fn clip(line: &str) -> String {
    if line.chars().count() <= MAX_LINE {
        return line.to_string();
    }
    let mut cut: String = line.chars().take(MAX_LINE).collect();
    cut.push('…');
    cut
}
