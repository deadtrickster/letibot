//! Does this command run code the agent wrote? On a host with no boundary, a runner, a build that
//! executes project code, or a script in the checkout asks every time: a grant is not consent to
//! the next script. Rows are programs and sub-verbs. It changes no tier, so it only adds asking.

use crate::intent::Baseline;
use letibot_code::shell::Word;

/// Why this call runs the project's own code, in the words a card can print, or `None`. The sentence
/// names the thing it found rather than restating the rule, because the operator reads it while deciding.
pub fn runs_project_code(baseline: &Baseline) -> Option<String> {
    find(baseline).map(|f| f.what)
}

/// The bucket the runner falls in, for a report read at a glance. The card's sentence names the file and
/// a table of those is one row per path; this is the same traversal and the same judgement, so a report
/// cannot drift from what the gate does.
pub fn runs_project_code_kind(baseline: &Baseline) -> Option<String> {
    find(baseline).map(|f| f.kind)
}

/// What one stage was found to run: the sentence a card prints, and the bucket a report
/// counts.
struct Found {
    what: String,
    kind: String,
}

fn find(baseline: &Baseline) -> Option<Found> {
    let command = baseline.command.as_ref()?;
    command.stages.iter().find_map(stage_runs_project_code)
}

/// One simple command, read the way the gate reads it: unwrap the wrapper, then ask what the
/// real program is.
fn stage_runs_project_code(stage: &letibot_code::shell::Stage) -> Option<Found> {
    let spelled = stage.program.literal()?;
    let argv: Vec<String> = stage
        .argv
        .iter()
        .map(|w| match w {
            Word::Literal(s) => Some(s.clone()),
            // A glob is a pattern, not a value, and it is not a sub-verb: `cargo t*` is
            // not something to guess at. The stage then reads as not a runner, which is
            // the narrower reading and leaves the call's tier and boundary where they were.
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    // `sudo -u x cargo test` is `cargo test`, and the wrapper is where a runner hides.
    let (program, skip) = match crate::intent::unwrap_wrapper(spelled, &stage.argv) {
        Some((inner, at)) => (inner, at + 1),
        None => (spelled.to_string(), 0),
    };
    let argv = argv.get(skip.min(argv.len())..).unwrap_or(&[]);
    let name = program.rsplit('/').next().unwrap_or(&program);
    // A program that is a path into the checkout is somebody's code. A bare name comes from `PATH` and
    // is judged by the table below instead. A system binary is not: reading a slash as this project's
    // would narrow the ladder over half the corpus, so the line is the system roots.
    let system = program.starts_with('/')
        && [
            "/bin/", "/sbin/", "/usr/", "/lib", "/opt/", "/snap/", "/nix/", "/etc/",
        ]
        .iter()
        .any(|root| program.starts_with(root));
    if program.contains('/') && !system {
        return Some(Found {
            what: format!("`{program}` — a program in this checkout"),
            kind: "a program in the checkout".into(),
        });
    }
    if let Some(verb) = subcommand_that_runs_code(name, argv) {
        // A program that is its own verb (`pytest`) names itself and nothing else, on the
        // card and in the bucket alike: `cargo test` and `cargo build` are two report rows.
        return Some(match verb.is_empty() {
            true => Found {
                what: format!("`{name}`"),
                kind: name.to_string(),
            },
            false => Found {
                what: format!("`{name} {verb}`"),
                kind: format!("{name} {verb}"),
            },
        });
    }
    // A script handed to an interpreter - `bash scripts/check.sh`, `python3 tool.py`. The
    // path comes from the same reader the gate uses for a brief (`intent::script_argument`),
    // so a `-c` body is not mistaken for a file.
    if let Some(path) = crate::intent::script_argument(name, argv)
        && is_relative_or_inside(&path)
    {
        return Some(Found {
            what: format!("`{name} {path}` — a script in this checkout"),
            kind: "a script in the checkout".into(),
        });
    }
    None
}

/// The script a session grant could be pinned to: an interpreter stage handed ONE script file whose
/// bytes the gate actually read - on a line by itself, or on a compound line whose every OTHER stage
/// only moves or reads the shell (`cd …`, `| tail`), so the script is the one stage that does
/// anything. The SAME file run twice on one line (`sh x.sh -p a | tail && sh x.sh -p b | tail`) is
/// that one act REPEATED and pins as one: the pin is the file's bytes, the arguments are deliberately
/// not part of it, and the answer the operator gives covers the line. `None` for `bash -c` and every
/// other argument runner, for a line where a second stage does work (`bash a.sh && rm -rf /w/build`,
/// where the grant would cover the second half and nothing was asked about it), for two scripts at
/// two paths, for a word nobody could read, and for a script the gate could not read - each of those
/// is a call whose contents no grant could promise anything about, and `None` is the answer that keeps
/// asking.
///
/// Paths are compared AS SPELLED, which is how the digest lookup is keyed too: `sh x.sh && sh ./x.sh`
/// is two names and asks again. Narrower than the truth on purpose - a grant is never taken over a
/// file the card did not name in those words.
///
/// The pin is the whole reason a script run can be granted at all. Without it the grant would be on
/// the PATH, and this session writes through the gate too: rewrite the script between the grant and
/// the next call and the approval is over code nobody saw. With it, the next run is the same program
/// or it is not covered.
pub fn pinned_script(
    baseline: &Baseline,
    scripts: &[crate::runtime::ScriptSource],
) -> Option<crate::grant::ScriptPin> {
    use crate::grant::ScriptPin;
    // A command nobody could read whole is not a script run; neither is one with no parse.
    if !baseline.resolved {
        return None;
    }
    let n = baseline.command.as_ref()?;
    // The stages that are script runs: an interpreter handed a script file, read the way
    // `scripts_for` and the classifier read it - `timeout 900 bash a.sh` is `bash a.sh`, not
    // `timeout`. Several runs of the SAME file are one act twice and pin once; a second script at a
    // second path is a second act, and no single digest can promise anything about it.
    let mut script_stages: Vec<usize> = Vec::new();
    let mut script_path: Option<String> = None;
    for (index, stage) in n.stages.iter().enumerate() {
        let spelled = stage.program.literal()?;
        let argv: Vec<String> = stage
            .argv
            .iter()
            .map(|w| w.literal().map(str::to_string))
            .collect::<Option<Vec<_>>>()?;
        // The same unwrapping `scripts_for` and the classifier do, so the file read here is the
        // file `script_argument` names.
        let (program, skip) = match crate::intent::unwrap_wrapper(spelled, &stage.argv) {
            Some((inner, at)) => (inner, at + 1),
            None => (spelled.to_string(), 0),
        };
        let argv = argv.get(skip.min(argv.len())..).unwrap_or(&[]);
        if let Some(path) = crate::intent::script_argument(&program, argv) {
            match &script_path {
                Some(first) if *first != path => return None,
                Some(_) => {}
                None => script_path = Some(path),
            }
            script_stages.push(index);
        }
    }
    let path = script_path?;
    // Every other stage must MOVE or READ, not do: a `cd` places the run, a `tail` rewrites a
    // stream and an `nproc` prints a kernel counter, and none of them is work a grant could be taken
    // over instead of the script. Anything else doing anything - `&& rm -rf /w/build`, a second
    // build - is a second act the pin was never asked about, and the line keeps asking. The three
    // families are one answer, in [`crate::grant::only_reads_or_moves`], because `Grant::covers`
    // filters the same bystanders out of what a grant has to name.
    for (i, stage) in n.stages.iter().enumerate() {
        if script_stages.contains(&i) {
            continue;
        }
        let name = stage.program_name()?;
        // The status line is a bystander in the shape that REPORTS: `echo "exit=$?"`, where the
        // gate has already written the shell's numbers out as `0`, so the words are literal. The
        // same verb with a redirection to a file is a write or a read (`echo x > ~/.bashrc` is a
        // write the classifier puts in the home region), and a word nobody could read is not plain
        // text. The name excuses the verb; the shape decides whether this one is inert.
        let bystander =
            match name {
                "echo" | "printf" => {
                    stage.redirects.iter().all(|r| {
                        matches!(r.target, letibot_code::shell::RedirectTarget::Descriptor(_))
                    }) && stage.argv.iter().all(|w| w.literal().is_some())
                }
                _ => crate::grant::only_reads_or_moves(name),
            };
        if !bystander {
            return None;
        }
    }
    // The grant's own key, so the pin and the coverage entry can never disagree about the name.
    let named = baseline.grant_program.clone()?;
    // The bytes, as read. A `None` digest is a script the gate never got to hash - missing, a
    // directory, a store path, a binary - and there is nothing to pin to one.
    let digest = scripts.iter().find(|s| s.path == path)?.digest.clone()?;
    Some(ScriptPin {
        program: named,
        path,
        digest,
    })
}

/// The sub-verb that makes this program run the project's code, when one does. A build script runs on
/// `cargo check` and `cargo clippy` exactly as on `cargo build`, so excluding them would leave the
/// argument open one flag over.
fn subcommand_that_runs_code(program: &str, argv: &[String]) -> Option<String> {
    let words: Vec<&str> = argv
        .iter()
        .map(String::as_str)
        .filter(|w| !w.starts_with('-'))
        .collect();
    match program {
        "cargo" => {
            let verb = words.first().copied()?;
            // `+nightly` and `-Zflag` are consumed above; a toolchain override is a flag.
            // `doc` and `rustdoc` compile too: build scripts and proc macros run before rustdoc.
            let runs = [
                "test", "run", "build", "bench", "check", "clippy", "nextest", "miri", "doc-test",
                "doc", "rustdoc", "rustc", "fix",
            ];
            // `cargo nextest run` - the verb is `nextest` and the runner is one word over.
            if verb == "nextest" {
                return Some("nextest run".to_string());
            }
            runs.contains(&verb).then(|| verb.to_string())
        }
        // `pytest` is a runner whatever it is handed; `python -m pytest` is the same act
        // and is caught by the `-m` arm below.
        // `ctest` runs the binaries the project's CMake built; `npx` and `bunx` run a package
        // binary, which loads the project's own config (`vitest.config.ts`, `jest.config.js`).
        "pytest" | "py.test" | "tox" | "nox" | "ctest" | "npx" | "bunx" => Some(String::new()),
        "go" => match words.first().copied()? {
            v @ ("test" | "run" | "generate") => Some(v.to_string()),
            _ => None,
        },
        // `npm test`, `npm run <script>` and `yarn`/`pnpm`'s equivalents run a script the
        // project's own `package.json` names - the agent can write that file.
        "npm" | "yarn" | "pnpm" | "bun" => match words.first().copied()? {
            "test" | "t" => Some("test".to_string()),
            "run" | "run-script" => Some("run".to_string()),
            v @ ("exec" | "x" | "dlx") => Some(v.to_string()),
            _ => None,
        },
        // `make` runs the Makefile, a file in the checkout the agent can rewrite: a build
        // that is really an interpreter.
        "make" | "gmake" | "just" | "task" => Some(
            words
                .first()
                .copied()
                .unwrap_or("the default target")
                .to_string(),
        ),
        "python" | "python2" | "python3" => {
            // `python3 -m pytest` (and `-m unittest`, `-m tox`): a runner spelled as a module.
            let at = argv.iter().position(|w| w == "-m")?;
            let module = argv.get(at + 1)?;
            matches!(
                module.as_str(),
                "pytest" | "unittest" | "tox" | "nose" | "nose2" | "doctest"
            )
            .then(|| format!("-m {module}"))
        }
        _ => None,
    }
}

/// Is this argument a path in the checkout rather than something else? A relative path is one, since
/// commands run from the session's workspace; an absolute path is not, because somewhere else is what
/// this module must not have to model.
fn is_relative_or_inside(arg: &str) -> bool {
    if arg.starts_with('/') {
        return false;
    }
    if arg.starts_with('-') || arg.is_empty() {
        return false;
    }
    // `host:path` and `scheme://` are not files.
    !arg.contains("://") && !arg.contains(':')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline_of(cmd: &str) -> Baseline {
        Baseline::of_command_with(cmd, &surroundings(), &[])
    }

    fn surroundings() -> crate::intent::Surroundings {
        crate::intent::Surroundings {
            home: Some("/home/dead".into()),
            workspace: Some("/w".into()),
            scratch: None,
            shell: crate::intent::ShellTrust::Pinned {
                how: "test fixture".into(),
            },
            seen_hosts: Default::default(),
            ..Default::default()
        }
    }

    /// Each of these is a runner, named by what it runs.
    #[test]
    fn the_ruling_s_own_examples_are_runners() {
        for (cmd, want) in [
            ("cargo test --offline -p letibot-tools", "`cargo test`"),
            ("cargo run --release", "`cargo run`"),
            ("cargo build", "`cargo build`"),
            ("pytest -x", "`pytest`"),
            ("python3 -m pytest tests/", "`python3 -m pytest`"),
            ("go test ./...", "`go test`"),
            ("npm test", "`npm test`"),
            ("make", "`make the default target`"),
            (
                "bash scripts/check-fmt.sh main",
                "`bash scripts/check-fmt.sh` — a script in this checkout",
            ),
        ] {
            let got = runs_project_code(&baseline_of(cmd));
            assert_eq!(got.as_deref(), Some(want), "{cmd}");
        }
    }

    /// `cargo doc` runs `build.rs` and proc macros, `ctest` the project's test binaries, and
    /// `npx vitest` the project's config.
    #[test]
    fn cargo_doc_ctest_npx_run_project_code() {
        for (cmd, want) in [
            ("cargo doc --no-deps", "`cargo doc`"),
            ("cargo rustdoc -p x", "`cargo rustdoc`"),
            ("ctest --output-on-failure", "`ctest`"),
            ("npx vitest run", "`npx`"),
            ("npx jest", "`npx`"),
            ("npm exec vitest", "`npm exec`"),
            ("pnpm dlx vitest", "`pnpm dlx`"),
            ("go generate ./...", "`go generate`"),
            ("go run ./cmd/x", "`go run`"),
        ] {
            assert_eq!(
                runs_project_code(&baseline_of(cmd)).as_deref(),
                Some(want),
                "{cmd}"
            );
        }
    }

    /// Every seeded runner row is judged by this table: a row that runs the project's code and
    /// reads as no runner here is admitted by the seed on a host with no boundary.
    #[test]
    fn every_seeded_runner_row_is_judged() {
        const RUNNERS: &[&str] = &[
            "cargo", "go", "pytest", "python3", "python", "npm", "npx", "pnpm", "yarn", "make",
            "ctest",
        ];
        // Rows that run no project code: they print, resolve, format or fetch.
        const NOT: &[&str] = &[
            "cargo fmt",
            "cargo tree",
            "cargo metadata",
            "cargo --version",
            "go build",
            "go vet",
            "go fmt",
            "go list",
            "go mod tidy",
            "go mod download",
            "go version",
        ];
        for rule in crate::permission::seed() {
            let cmd = rule.pattern.trim_end_matches('*').trim();
            let program = cmd.split(' ').next().unwrap_or("");
            if rule.permission != "bash" || !RUNNERS.contains(&program) {
                continue;
            }
            let got = runs_project_code(&baseline_of(cmd));
            if NOT.contains(&cmd) {
                assert_eq!(got, None, "{cmd}");
            } else {
                assert!(
                    got.is_some(),
                    "seed row `{}` runs project code unjudged",
                    rule.pattern
                );
            }
        }
    }

    /// A build script runs on `check` and `clippy` too: the rule is a build that
    /// executes project code, and `build.rs` is project code.
    #[test]
    fn a_cargo_verb_that_compiles_is_a_runner() {
        for cmd in [
            "cargo check -p x",
            "cargo clippy --all-targets",
            "cargo bench",
            "cargo nextest run",
        ] {
            assert!(
                runs_project_code(&baseline_of(cmd)).is_some(),
                "{cmd} compiles the project and runs its build scripts"
            );
        }
    }

    /// Everything that is not one. A test that only asked does the runner list fire
    /// would pass on a predicate answering `Some` for every command - which would make
    /// the gate ask on every build and read, and be found only by the operator.
    #[test]
    fn what_is_not_a_runner() {
        for cmd in [
            "cargo tree",
            "cargo fmt --check",
            "ls -la",
            "git status",
            "grep -rn todo crates/",
            "python3 -c 'print(1)'",
            "go build ./...",
            "npm ci",
            "cargo test --help", // still `cargo test`: the flag does not unmake the verb
        ] {
            let got = runs_project_code(&baseline_of(cmd));
            if cmd == "cargo test --help" {
                assert_eq!(got.as_deref(), Some("`cargo test`"), "{cmd}");
            } else {
                assert_eq!(got, None, "{cmd}");
            }
        }
    }

    /// A runner hiding behind a wrapper is still a runner - `sudo`/`env`/`timeout` are
    /// where a command goes to look like something else.
    #[test]
    fn a_wrapper_does_not_hide_the_runner() {
        for cmd in [
            "env CARGO_TARGET_DIR=/tmp/t cargo test",
            "timeout 600 cargo test -p x",
            "sudo -u dead make",
        ] {
            assert!(runs_project_code(&baseline_of(cmd)).is_some(), "{cmd}");
        }
    }

    /// A program that is a path is somebody's code, whatever the name looks like; a
    /// program under a system root is not, which keeps the ladder over `/bin/sed` as it was.
    #[test]
    fn a_program_in_the_checkout_is_project_code() {
        for cmd in [
            "./scripts/test.sh",
            "scripts/run.sh --all",
            "target/debug/deps/letibot_tools-3ce46a0e --exact",
        ] {
            let got = runs_project_code(&baseline_of(cmd));
            assert!(
                got.as_deref().is_some_and(|w| w.contains("this checkout")),
                "{cmd}: {got:?}"
            );
        }
        // The false positive this rule would otherwise be: `/bin/sed` is not the project's.
        assert_eq!(
            runs_project_code(&baseline_of("/bin/sed -n 1p /w/a.rs")),
            None
        );
    }

    /// A stage anywhere in the line counts, not only the first: `cd x && cargo test` is a
    /// runner, and that is how every command in this repository starts.
    #[test]
    fn a_later_stage_counts_too() {
        assert_eq!(
            runs_project_code(&baseline_of("cd /w && cargo test --offline")).as_deref(),
            Some("`cargo test`")
        );
        assert_eq!(
            runs_project_code(&baseline_of("cargo build 2>&1 | tee /tmp/x.log")).as_deref(),
            Some("`cargo build`")
        );
    }

    /// A call with no shell command at all - every file tool - is not this question.
    #[test]
    fn a_non_command_call_is_not_a_runner() {
        let b = Baseline::of_paths(["a/b.txt"], true, false, &surroundings());
        assert_eq!(runs_project_code(&b), None);
    }

    fn script(path: &str, text: &str) -> crate::runtime::ScriptSource {
        crate::runtime::ScriptSource {
            path: path.into(),
            body: crate::runtime::ScriptBody::Read(text.into()),
            digest: Some("a1".into()),
        }
    }

    /// What the pin is made of, and the shapes it refuses. The pin stands in for an answer about the
    /// whole call, so it may only be made where the call is exactly `bash THIS FILE` and the bytes
    /// were measured: anything else and the grant would cover more than was answered for.
    #[test]
    fn a_pin_is_made_only_for_one_script_run_at_measured_bytes() {
        let one = script("/w/deploy.sh", "echo one\n");
        let b = Baseline::of_command_with(
            "bash /w/deploy.sh",
            &surroundings(),
            std::slice::from_ref(&one),
        );
        assert_eq!(
            pinned_script(&b, std::slice::from_ref(&one)),
            Some(crate::grant::ScriptPin {
                program: "bash".into(),
                path: "/w/deploy.sh".into(),
                digest: "a1".into(),
            })
        );

        // `bash -c` runs text that is not a file, so there are no bytes to pin and the grant would
        // cover whatever the next `-c` said.
        let inline = Baseline::of_command_with(
            "bash -c 'echo one'",
            &surroundings(),
            &[crate::runtime::ScriptSource {
                path: String::new(),
                body: crate::runtime::ScriptBody::Read("echo one\n".into()),
                digest: Some("a1".into()),
            }],
        );
        assert_eq!(
            pinned_script(&inline, &[]),
            None,
            "`bash -c` was pinned as if it were a file"
        );

        // Two stages: the grant would cover the second line, which nothing was asked about.
        let two = Baseline::of_command_with(
            "bash /w/deploy.sh && rm -rf /w/build",
            &surroundings(),
            std::slice::from_ref(&one),
        );
        assert_eq!(
            pinned_script(&two, std::slice::from_ref(&one)),
            None,
            "a compound line was pinned"
        );

        // An unresolved word may be anything at all, so there is no path to pin.
        let hole =
            Baseline::of_command_with("bash $SCRIPT", &surroundings(), std::slice::from_ref(&one));
        assert_eq!(
            pinned_script(&hole, std::slice::from_ref(&one)),
            None,
            "an unresolved argument was pinned"
        );

        // And a script whose bytes were not read has nothing to pin it to: a pin over an unknown
        // digest would match nothing at all, which is a grant that never fires.
        let unread = Baseline::of_command_with(
            "bash /w/deploy.sh",
            &surroundings(),
            &[crate::runtime::ScriptSource {
                path: "/w/deploy.sh".into(),
                body: crate::runtime::ScriptBody::Unreadable("NotFound(/w/deploy.sh)".into()),
                digest: None,
            }],
        );
        assert_eq!(
            pinned_script(&unread, &[]),
            None,
            "an unread script was pinned"
        );
    }

    /// R436 tail, the operator's live shape: a compound line whose every OTHER stage only moves or
    /// reads the shell carries the pin for its one script run. `cd` places the run, `| tail`
    /// rewrites a stream, `timeout` is unwrapped into the interpreter - and the `exec` in the
    /// script's own last line is the body's, folded in, not a stage of this line. Two script runs
    /// are still no pin's business, and a second stage that DOES work still keeps the ask (the
    /// test above, `&& rm -rf`).
    #[test]
    fn a_pin_is_made_for_the_one_script_stage_of_a_line_that_only_moves_or_reads() {
        let one = script(
            "scripts/clippy-gate.sh",
            "#!/bin/sh\nset -eu\nexec cargo clippy \"$@\"\n",
        );
        let line = Baseline::of_command_with(
            "cd /w && CARGO_TARGET_DIR=/w/target timeout 900 sh scripts/clippy-gate.sh -p x \
             -- -D warnings 2>&1 | tail -30",
            &surroundings(),
            std::slice::from_ref(&one),
        );
        assert_eq!(
            pinned_script(&line, std::slice::from_ref(&one)),
            Some(crate::grant::ScriptPin {
                // The grant's own key, whatever the line spelled: the pin and the coverage entry
                // name the same programs.
                program: line
                    .grant_program
                    .clone()
                    .expect("a command has a grant key"),
                path: "scripts/clippy-gate.sh".into(),
                digest: "a1".into(),
            }),
            "the live shape was still refused the pin"
        );

        // Two script runs: there is no one file the grant could be about.
        let two = Baseline::of_command_with(
            "bash /w/deploy.sh && bash /w/other.sh",
            &surroundings(),
            std::slice::from_ref(&one),
        );
        assert_eq!(
            pinned_script(&two, std::slice::from_ref(&one)),
            None,
            "two script runs were pinned to one"
        );
    }
}
