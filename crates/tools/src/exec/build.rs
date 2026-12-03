//! The programs whose work is a build: the one class `bash` refuses to start under the built-in cap.
//! A compile or a link regularly outgrows 64 MiB, and a job killed at its cap leaves what it was
//! writing partial or gone - a linker deletes the file it was producing - so the refusal is said
//! before anything starts. The class is this table of program names, matched on the PROGRAM WORD of
//! each simple command and never on substrings of the line: `make` is a build, `Makefile` is not.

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
        if is_build(name.as_str()) {
            return Some(name);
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

    /// A shell run for its own sake is not a build.
    #[test]
    fn a_shell_without_a_build_inside_it_is_not_one() {
        assert_eq!(found("sh -c 'echo hi'"), None);
        assert_eq!(found("bash script.sh"), None);
    }
}
