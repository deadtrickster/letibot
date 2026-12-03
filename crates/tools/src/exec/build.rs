//! The programs whose work is a build: the one class `bash` refuses to start under the built-in cap.
//! A compile or a link regularly outgrows 64 MiB, and a job killed at its cap leaves what it was
//! writing partial or gone - a linker deletes the file it was producing - so the refusal is said
//! before anything starts. The class is this table of program names, matched on the PROGRAM WORD of
//! each simple command and never on substrings of the line: `make` is a build, `Makefile` is not.
//! A program of the class asked to print its own version or help, or a driver asked for a subcommand
//! that does not compile, is not a build: it holds nothing, and a refusal on it would be false.

use letibot_code::shell::{self, Stage, Word};

use crate::intent::unwrap_wrapper;

/// A compiler, a linker, or a build driver: 64 MiB is not a size any of these runs in.
pub const BUILD_PROGRAMS: &[&str] = &[
    "bazel", "cargo", "cc", "clang", "clang++", "cmake", "c++", "g++", "gcc", "go", "gradle",
    "gmake", "javac", "ld", "ld.lld", "lld", "make", "meson", "mvn", "ninja", "rustc", "tsc",
];

/// The shells whose `-c` takes a command TEXT rather than a program word, so the line they are
/// given is a command of its own and a wrapper cannot hide a build inside one.
const SHELLS: &[&str] = &["ash", "bash", "dash", "ksh", "mksh", "sh", "zsh"];

/// How many wrappers (or `sh -c` lines) deep the walk goes before it gives up. A chain deeper than
/// this is nobody's build, and an unbounded walk over a command text a model wrote is a cost for
/// nobody.
const MAX_DEPTH: usize = 4;

/// The build program this command runs, as its own word, or `None`. A pure function of the text,
/// read through the wrappers (`env`, `nice`, `timeout`, `nohup`, `time`, `sudo`, …) and into a
/// shell's `-c` line, so no wrapper can hide a build behind a program that is not one.
pub fn build_program(command: &str) -> Option<String> {
    walk(&shell::normalise(command), 0)
}

fn walk(normalised: &shell::Normalised, depth: usize) -> Option<String> {
    normalised
        .stages
        .iter()
        .find_map(|stage| stage_build(stage, depth))
}

/// One simple command: the program itself, then what its wrappers wrap, then a shell's inner line.
fn stage_build(stage: &Stage, depth: usize) -> Option<String> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut name = stage.program_name()?.to_string();
    let mut argv: &[Word] = &stage.argv;
    // Bounded by the argv it consumes: every turn through this loop drops at least one word.
    loop {
        match classify(&name, argv) {
            Class::Build(program) => return Some(program),
            // A program of the class, invoked cheaply: this stage is not a build whatever the
            // next word is, so the walk stops here rather than unwrapping a program that is
            // not a wrapper.
            Class::Cheap => return None,
            Class::Other => {}
        }
        // `sh -c '<a command line>'`: the inner line is a command of its own, and a wrapper that
        // names a shell is the easiest way to put a build behind a program that is not one.
        if SHELLS.contains(&name.as_str())
            && let Some(text) = inner_line(argv)
        {
            return walk(&shell::normalise(text), depth + 1);
        }
        let (inner, at) = unwrap_wrapper(&name, argv)?;
        argv = &argv[(at + 1).min(argv.len())..];
        name = inner;
    }
}

/// What one program word and the words after it are.
enum Class {
    /// A build: this program, invoked to compile or link something.
    Build(String),
    /// A program of the class, invoked cheaply: a version check, or one of a driver's subcommands
    /// that composes, formats or answers instead of compiling.
    Cheap,
    /// Not a program of the class at all.
    Other,
}

/// The words that ask a program to print its own version or its help. A build program invoked
/// this way compiles nothing and holds nothing: it is the cheapest call a model makes, and
/// refusing it under the built-in cap would be a false positive on the first day.
const ASKS: &[&str] = &["--version", "-V", "-v", "version", "--help", "-h", "help"];

/// The compiling subcommands of the two drivers in the class. Every other subcommand they run -
/// `cargo fmt`, `cargo metadata`, `go env` - is cheap, and `cargo build` is not the same call as
/// `cargo --version`. `clippy` stays because it runs the compiler over the crate; `cargo publish`
/// and `cargo add` are left out because they are rare and a wrongly refused call costs more than a
/// build that was measured afterwards.
const CARGO_BUILDS: &[&str] = &[
    "build", "check", "test", "bench", "run", "rustc", "install", "doc", "clippy",
];
const GO_BUILDS: &[&str] = &["build", "test", "vet", "run", "install", "generate"];

/// The subcommands this program builds on, when it is a driver that has subcommands at all.
fn driver(program: &str) -> Option<&'static [&'static str]> {
    match program {
        "cargo" => Some(CARGO_BUILDS),
        "go" => Some(GO_BUILDS),
        _ => None,
    }
}

/// The one place the class is decided: the program word, then whether what it is asked to do is
/// work that needs memory. Read for a program behind any number of wrappers, and for one behind a
/// shell's `-c`, because the walk asks the same question of every program word it reaches.
fn classify(program: &str, argv: &[Word]) -> Class {
    if !is_build(program) {
        return Class::Other;
    }
    if argv
        .first()
        .and_then(Word::text)
        .is_some_and(asks_for_version_or_help)
    {
        return Class::Cheap;
    }
    let Some(subcommands) = driver(program) else {
        return Class::Build(program.to_string());
    };
    match subcommand(argv) {
        Some(one) if subcommands.contains(&one) => Class::Build(program.to_string()),
        _ => Class::Cheap,
    }
}

/// `--version`, `-V`, `-v`, `version`, `--help`, `-h`, `help`, and the clusters a person writes
/// over the same letters (`-Vv`): every one of them is a program printing about itself.
fn asks_for_version_or_help(arg: &str) -> bool {
    ASKS.contains(&arg)
        || (arg.len() > 1
            && arg.starts_with('-')
            && arg[1..].chars().all(|c| matches!(c, 'V' | 'v' | 'h')))
}

/// The word that names a subcommand: a flag or a `+toolchain` is not it. A flag's VALUE is not
/// skipped either, so an unknown flag before the subcommand (`cargo --color always build`) reads as
/// no subcommand at all and the refusal does not fire - a build measured afterwards rather than a
/// call refused wrongly, which is the direction this rule errs in.
fn subcommand(argv: &[Word]) -> Option<&str> {
    argv.iter()
        .filter_map(Word::text)
        .find(|word| !word.starts_with('-') && !word.starts_with('+'))
}

/// The word this program is named by. Never a substring: `make` is a build and `makefile` is a
/// program this table has never heard of.
fn is_build(program: &str) -> bool {
    BUILD_PROGRAMS.contains(&program)
}

/// The command text a shell is given by `-c`, or `None` when this program was not asked to run one.
/// `None` too when the line cannot be read (a `$VAR` in it): a word nobody resolved is not evidence
/// of a build, and the tree refuses only what it can name.
fn inner_line(argv: &[Word]) -> Option<&str> {
    let mut words = argv.iter();
    while let Some(word) = words.next() {
        let text = word.text()?;
        // `-c`, and the combined forms a person writes: `-lc`, `-ec`, `-x -c`.
        if text.starts_with('-') && !text.starts_with("--") && text.contains('c') {
            return words.next().and_then(Word::text);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(command: &str) -> Option<String> {
        build_program(command)
    }

    /// The four spellings a model actually writes: the program alone, behind a wrapper, behind a
    /// shell, and in a pipeline whose second half is the build.
    #[test]
    fn a_build_is_found_as_a_program_word() {
        assert_eq!(found("cargo build --release").as_deref(), Some("cargo"));
        assert_eq!(found("cd crates && make -j8").as_deref(), Some("make"));
        assert_eq!(
            found("env CC=clang nice -n 5 cargo test").as_deref(),
            Some("cargo")
        );
        assert_eq!(
            found("timeout 900 gcc -O2 -o x x.c").as_deref(),
            Some("gcc")
        );
        assert_eq!(
            found("sh -c 'cmake --build build'").as_deref(),
            Some("cmake")
        );
        assert_eq!(found("bash -lc \"cargo build\"").as_deref(), Some("cargo"));
        assert_eq!(found("ls | xargs -n1 rustc").as_deref(), Some("rustc"));
        assert_eq!(
            found("/usr/bin/ld -o a.out a.o").as_deref(),
            Some("ld"),
            "a path to the program is the same program"
        );
    }

    /// The class is the program word, not the word anywhere in the line: a `grep` over a Makefile,
    /// a `cat` of one, and a program whose NAME merely starts with a build's are all left alone.
    #[test]
    fn the_class_is_the_program_word_and_not_a_substring_of_the_line() {
        assert_eq!(found("grep -n 'cargo' Makefile"), None);
        assert_eq!(found("echo make"), None);
        assert_eq!(found("makefile-gen --out x"), None);
        assert_eq!(found("git commit -m 'fix the cargo build'"), None);
        assert_eq!(found("ninja-build-helper --list"), None);
    }

    /// A wrapper is not a hiding place, and neither is a shell: the same build behind three
    /// wrappers is still refused by the class.
    #[test]
    fn no_wrapper_hides_a_build() {
        assert_eq!(
            found("sudo env FOO=1 nohup nice -n 10 sh -c 'make -j'").as_deref(),
            Some("make")
        );
        // And a wrapper whose inner line cannot be read claims nothing.
        assert_eq!(found("sh -c \"$COMMAND\""), None);
    }

    /// A version or help call is not a build, for every program in the class: the program prints
    /// about itself and holds nothing, and a refusal on it would be a false positive.
    #[test]
    fn a_version_or_help_call_is_not_a_build() {
        for program in BUILD_PROGRAMS {
            for ask in ASKS {
                assert_eq!(
                    found(&format!("{program} {ask}")),
                    None,
                    "`{program} {ask}` was read as a build"
                );
            }
        }
        // The cluster a person writes over the same letters, and a version flag after another one.
        assert_eq!(found("rustc -Vv"), None);
        assert_eq!(found("cargo --version --verbose"), None);
        assert_eq!(found("cc -h"), None);
        // And the same programs on work that needs memory are still builds: the exclusion is
        // about the invocation, not about the program.
        assert_eq!(found("rustc src/lib.rs").as_deref(), Some("rustc"));
        assert_eq!(found("cargo build").as_deref(), Some("cargo"));
        assert_eq!(found("make").as_deref(), Some("make"));
    }

    /// The two drivers count only their compiling subcommands: `cargo fmt`, `cargo metadata` and
    /// `go env` compose or answer, while `cargo clippy` and `go vet` run the compiler.
    #[test]
    fn the_two_drivers_count_only_their_compiling_subcommands() {
        for one in CARGO_BUILDS {
            assert_eq!(
                found(&format!("cargo {one}")).as_deref(),
                Some("cargo"),
                "`cargo {one}` is a build and was not seen"
            );
        }
        for one in ["fmt", "metadata", "version", "help", "tree", "add"] {
            assert_eq!(
                found(&format!("cargo {one}")),
                None,
                "`cargo {one}` was read as a build"
            );
        }
        for one in GO_BUILDS {
            assert_eq!(
                found(&format!("go {one} ./...")).as_deref(),
                Some("go"),
                "`go {one}` is a build and was not seen"
            );
        }
        for one in ["version", "env", "fmt", "doc", "mod", "get"] {
            assert_eq!(
                found(&format!("go {one}")),
                None,
                "`go {one}` was read as a build"
            );
        }
        // No subcommand at all is the driver printing its help; and a flag before the subcommand
        // does not hide a build.
        assert_eq!(found("cargo"), None);
        assert_eq!(
            found("cargo --offline build --release").as_deref(),
            Some("cargo")
        );
        assert_eq!(found("cargo +nightly test -p x").as_deref(), Some("cargo"));
    }

    /// The exclusion is read where the build is read - behind a wrapper and inside a shell's `-c`
    /// line - so a cheap call cannot be turned into a refusal by wrapping it.
    #[test]
    fn a_cheap_call_behind_a_wrapper_or_a_shell_is_still_cheap() {
        assert_eq!(found("nice -n 5 cargo --version"), None);
        assert_eq!(
            found("env CARGO_NET_OFFLINE=true cargo metadata --format-version 1"),
            None
        );
        assert_eq!(found("sh -c 'go version'"), None);
        assert_eq!(found("bash -lc \"cargo --version\""), None);
        // The same two roads to a real build still find it: the exclusion is not a lens.
        assert_eq!(
            found("nice -n 5 cargo build --release").as_deref(),
            Some("cargo")
        );
        assert_eq!(found("sh -c 'go test ./...'").as_deref(), Some("go"));
    }

    /// A shell run for its own sake is not a build.
    #[test]
    fn a_shell_without_a_build_inside_it_is_not_one() {
        assert_eq!(found("sh -c 'echo hi'"), None);
        assert_eq!(found("bash script.sh"), None);
    }
}
