//! The cards that ask the person for something typed: a provider key, a terminal's
//! answer, a prompt, a secret (masked) - drawn by `rano::agent::asks` from the ask this head
//! holds.

use crate::app::*;
use crate::ui::render::row_strings;
use rano::agent::asks;

impl App {
    /// The key-ask card: what is asking, and where the key goes.
    /// The dots are drawn by the COMPOSER's box (`composer_rows`), not here: the one text
    /// surface this head has is the thing being typed into.
    pub(crate) fn key_ask_lines(&self, w: usize) -> Vec<String> {
        let Some(ask) = &self.key_ask else {
            return Vec::new();
        };
        let lines = match &ask.kind {
            KeyKind::Provider => asks::KeyAsk {
                provider: ask.provider.clone(),
            }
            .lines(w),
            // rano's `KeyAsk` card is a provider key's - "needs a key this box does not hold" - and
            // a fabric token is not one. The same card, the same masked field, this head's words.
            KeyKind::Flowy { rest } => flowy_key_lines(rest, w),
        };
        row_strings(&lines, self.cfg.palette())
    }

    /// The card that asks before a pane is ended - the daemon's question about killing a
    /// program, never the program's question about itself. It names the program and quotes
    /// nothing the program wrote, so it cannot be read as the prompt card.
    pub(crate) fn term_ask_lines(&self, ask: &TermAsk, w: usize) -> Vec<String> {
        let card = asks::TermAsk {
            line: ask.line.clone(),
        };
        row_strings(&card.lines(w), self.cfg.palette())
    }

    /// The prompt card: a command of the operator's own is waiting for a line.
    /// The headline names the command and not a program, because the daemon cannot know which
    /// process of a pipeline asked; and there is no countdown, because none was measured.
    pub(crate) fn prompt_lines(&self, ask: &PromptAsk, w: usize) -> Vec<String> {
        // A card raised WITHOUT a reading says so, and does not borrow the asking one:
        // claiming "your command is asking" would be the guess the whole design refuses,
        // since a process of the run may belong to another uid and be unreadable from here.
        if ask.reading == letibot_sessionlog::PromptReading::Unreadable {
            return row_strings(&unreadable_prompt_lines(ask, w), self.cfg.palette());
        }
        let card = asks::PromptAsk {
            command: ask.command.clone(),
            question: ask.question.clone(),
            job: ask.job.clone(),
        };
        row_strings(&card.lines(w), self.cfg.palette())
    }

    /// The secret card: what will use the value, what it came from, where it is going, and its
    /// keys. The masked field and the countdown are rano's; the words are this head's, because
    /// rano titles every ask with a command "sudo wants a password" whichever program asked.
    ///
    /// Esc puts the card away and sends nothing; ctrl-c is the refusal. `alt-k` is the second
    /// answer - keep the value - and appears only when the asker allowed a window.
    pub(crate) fn secret_lines(&self, ask: &SecretAsk, w: usize) -> Vec<String> {
        use rano::agent::text::{one, trim_to, wrapped};
        use rano::style::Role;
        // A key ask (a provider key on its way to a file) is the one ask with no command, and it
        // is rano's card whole: its headline says a key is needed, which is true of it.
        let key = ask.command.is_empty();
        let mut lines = Vec::new();
        // On the askpass door `for_what` IS the program's own prompt, which the card draws a few
        // rows down; saying it twice is a row of noise on every ask a command raises.
        if !ask.for_what.is_empty() && ask.for_what.trim() != ask.prompt.trim() {
            lines.extend(wrapped(
                &format!("  for: {}", ask.for_what.replace(['\n', '\r'], " ")),
                w,
                Role::Faint,
            ));
        }
        if !ask.host.is_empty() {
            lines.extend(wrapped(
                &format!("  on: {}", ask.host.replace(['\n', '\r'], " ")),
                w,
                Role::Faint,
            ));
        }
        if ask.waiting > 1 {
            lines.push(one(
                trim_to(
                    &format!("  {} commands are waiting on this one answer", ask.waiting),
                    w,
                ),
                Role::Pending,
            ));
        }
        lines.extend(if key {
            asks::SecretAsk {
                prompt: ask.prompt.clone(),
                command: String::new(),
                remaining_ms: ask.deadline.saturating_sub(self.now_ms),
            }
            .lines(w)
        } else {
            self.asked_lines(ask, w)
        });
        for l in lines.iter_mut() {
            let plain = l.plain();
            if let Some(rest) = plain.trim_start().strip_prefix("enter sends it") {
                let said = format!("  enter sends it{rest}");
                *l = rano::agent::pane::faint(rano::agent::text::trim_to(&said, w));
            }
        }
        let keep = match ask.keep_ms {
            Some(ms) => match &ask.key {
                Some(key) => format!(" · alt-k keeps it {} min as `{key}`", (ms / 60_000).max(1)),
                None => format!(" · alt-k keeps it {} min", (ms / 60_000).max(1)),
            },
            None => String::new(),
        };
        lines.push(rano::agent::pane::faint(rano::agent::text::trim_to(
            &format!("  ctrl-c refuses · esc puts it away — alt-a brings it back{keep}"),
            w,
        )));
        row_strings(&lines, self.cfg.palette())
    }

    /// The masked card for a command that asked for the secret: which of its programs did, that
    /// program's own prompt, the command's argv and the keys. Hand-built because rano's
    /// `SecretAsk` titles EVERY such ask "sudo wants a password".
    fn asked_lines(&self, ask: &SecretAsk, w: usize) -> Vec<rano::render::Line> {
        use rano::agent::text::{clean, clean_line, countdown, one, wrap, wrapped};
        use rano::style::Role;
        let mut out = Vec::new();
        match asker_of(&ask.command) {
            Asker::Program(program) => {
                out.extend(wrapped(
                    &format!("? {program} wants a password"),
                    w,
                    Role::Pending,
                ));
                // Not rano's sentence, which said whose prompt it was by naming sudo: this one
                // says whose it is from the command, and where the value goes.
                out.extend(wrapped(
                    "  its own prompt is below — what you type goes to it, and to nothing else",
                    w,
                    Role::Faint,
                ));
            }
            // A pipeline or a chain: the text says several programs ran and nothing says which
            // of them asked. Picking the first would be the guess that made a `git clone` read
            // as `sudo`, so the card says it cannot tell instead.
            Asker::Unclear => {
                out.extend(wrapped("? your command wants a password", w, Role::Pending));
                out.extend(wrapped(
                    "  this daemon cannot tell which of its programs asked — the prompt below is \
                     the one that did",
                    w,
                    Role::Faint,
                ));
            }
        }
        // The program's own words, faint and indented, as rano's card drew them: shown, never
        // parsed. `clean` drops the escapes and keeps the newlines, which `wrap` then folds.
        for l in wrap(clean(&ask.prompt).trim(), w.saturating_sub(2)) {
            out.push(one(format!("  {l}"), Role::Faint));
        }
        // The command keeps its own rows: `run:` names the thing being authorised.
        for l in wrap(
            &format!("run: {}", clean_line(&ask.command)),
            w.saturating_sub(2),
        ) {
            out.push(one(format!("  {l}"), Role::Faint));
        }
        // Short enough to survive a narrow terminal whole, keys first: a trim cuts from the end,
        // which is where the countdown lives.
        out.push(one(
            format!(
                "  enter sends it · esc refuses · {}",
                countdown(ask.deadline.saturating_sub(self.now_ms))
            ),
            Role::Faint,
        ));
        out
    }
}

/// Which program of a command line asked for the secret, when the command's own text says that
/// one program runs. The askpass helper is handed the program's prompt and nothing else, so the
/// command — `LETIBOT_COMMAND`, which the daemon puts on every ask — is all a head has to go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asker<'a> {
    /// The one program the command line runs, by its name: `/usr/bin/git clone …` is `git`.
    Program(&'a str),
    /// The line runs several programs (a pipeline, a chain), or names none: which of them asked
    /// is not in the text.
    Unclear,
}

/// The asker, read off the command: one program named, or [`Asker::Unclear`].
fn asker_of(command: &str) -> Asker<'_> {
    let mut found = None;
    for segment in segments(command) {
        let Some(program) = program_of(segment) else {
            continue;
        };
        // A second program in the line: nothing says which of them ran the helper.
        if found.is_some() {
            return Asker::Unclear;
        }
        found = Some(program);
    }
    match found {
        Some(program) => Asker::Program(program),
        None => Asker::Unclear,
    }
}

/// What an ask is waiting on, in one word or two, for the sentence a card leaves behind when it is
/// put away: the program its command names, or the command itself when it names several.
pub(crate) fn asker_name(command: &str) -> String {
    match asker_of(command) {
        Asker::Program(program) => program.to_string(),
        Asker::Unclear => "your command".to_string(),
    }
}

/// A command line's own commands, split where the shell would start another one — `|`, `&&`, `&`,
/// `;` and a newline — and nowhere inside quotes, which the shell does not split either.
fn segments(command: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut quote: Option<char> = None;
    let mut it = command.char_indices();
    while let Some((i, c)) = it.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            // `\;` is a character the shell passes on, not a split.
            None if c == '\\' => {
                it.next();
            }
            None if matches!(c, '|' | '&' | ';' | '\n') => {
                out.push(&command[start..i]);
                start = i + c.len_utf8();
            }
            None => {}
        }
    }
    out.push(&command[start..]);
    out
}

/// The program a segment runs: its first word, with any `NAME=value` before it dropped, a leading
/// `!` (a shell negation, not a program) and the path cut to the name. `None` when the segment
/// names nothing that can be a program — a shell keyword, a `{`, a blank.
fn program_of(segment: &str) -> Option<&str> {
    let mut word = segment
        .split_whitespace()
        .find(|w| !is_assignment(w))?
        .trim_start_matches('!');
    word = word.trim_matches(|c| c == '\'' || c == '"');
    let name = word.rsplit('/').next().unwrap_or(word);
    // A word with no letter or digit in it is punctuation the shell reads, not a program.
    if name.is_empty() || !name.chars().any(char::is_alphanumeric) {
        return None;
    }
    Some(name)
}

/// `NAME=value`, the assignment a shell strips before it runs the program.
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// The prompt card's other half: a run of the operator's own that this daemon could not read,
/// drawn as rano lines so it crosses the same edge every other card does. Hand-built because
/// rano's `PromptAsk` has no field to say "not a reading", and it must never claim one.
fn unreadable_prompt_lines(ask: &PromptAsk, w: usize) -> Vec<rano::render::Line> {
    use rano::agent::text::{one, wrapped};
    use rano::style::Role;
    let mut out = wrapped(
        "? your command is running, and this daemon could not read it",
        w,
        Role::Pending,
    );
    for l in wrapped(
        &format!("  run: {}", ask.command.replace(['\n', '\r'], " ")),
        w,
        Role::Faint,
    ) {
        out.push(l);
    }
    // The honest half. One sentence for the fact that there is no reading, and one for
    // what the person can do about it - which is the same thing they would have done with a
    // card that had read the process.
    for l in wrapped(
        "  I cannot tell whether it is waiting for a line — part of it belongs to another user, \
         so I may not look at what it is doing. A line you type here goes into its input either \
         way.",
        w,
        Role::Faint,
    ) {
        out.push(l);
    }
    out.push(one(
        format!(
            "  enter sends it · esc puts the card away · `!send LINE` also works · {}",
            ask.job
        ),
        Role::Faint,
    ));
    out
}

/// The masked card's words for the fabric's token. The same card a provider's key is typed into -
/// the composer draws the dots and one line of this sits above it - because a token is exactly the
/// kind of thing the masked field exists for, and rano's `KeyAsk` card is a provider's: it says
/// "needs a key this box does not hold", which is not what a seat has not got.
///
/// `rest` is what the operator typed between `login` and the flag, echoed so they can see the seat
/// and address the token will be sent with.
fn flowy_key_lines(rest: &str, w: usize) -> Vec<rano::render::Line> {
    use rano::agent::text::{one, wrapped};
    use rano::style::Role;
    let mut out = wrapped(
        "? the flowy seat needs a token this box does not have",
        w,
        Role::Pending,
    );
    for l in wrapped(
        "  paste the token below — shown as dots, sent once to the daemon, and it never enters the \
         conversation or the transcript. enter attaches the seat; esc cancels",
        w,
        Role::Faint,
    ) {
        out.push(l);
    }
    out.push(one(format!("  /flowy login {rest}--token …"), Role::Faint));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The command is all a head has to name the asker, so the reading of it is pinned here: a
    /// plain invocation, a path, an assignment in front, and a quoted argument are one program;
    /// a pipeline, a chain, a `;` and a blank name none.
    #[test]
    fn one_program_is_read_off_the_command_and_several_are_not() {
        let one = |c: &str| match asker_of(c) {
            Asker::Program(p) => p.to_string(),
            other => panic!("{c:?} names no program: {other:?}"),
        };
        assert_eq!(one("git clone https://github.com/o/r repo"), "git");
        assert_eq!(one("  sudo apt install x  "), "sudo");
        assert_eq!(one("/usr/bin/git fetch"), "git");
        assert_eq!(one("GIT_TERMINAL_PROMPT=0 git fetch --all"), "git");
        // A separator inside quotes is the shell's argument, not another command.
        assert_eq!(one("git clone 'a|b' repo"), "git");
        // A leading `!` is the shell's negation.
        assert_eq!(one("!git fetch"), "git");
        for unclear in [
            "cd /tmp && git clone https://github.com/o/r repo",
            "git fetch | tee log",
            "git fetch; git status",
            "git fetch\ngit status",
            "{ git fetch; }",
            "",
            "   ",
        ] {
            assert_eq!(asker_of(unclear), Asker::Unclear, "{unclear:?}");
        }
    }
}
