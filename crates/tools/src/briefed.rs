//! The session's brief as authority for one thing: a path it names exactly.
//!
//! R399 filed it, R430 is the same loss: the automode guard refuses
//! `rm -rf /build/target-pkg-localreds` with *nothing in the trail asks for this*, although the
//! sentence that opened the session named that path. Nothing here is a new kind of authority — it
//! is the operator's own words, which the oracle is already built to require. What the oracle
//! cannot do is read them: the trail it is shown is the last [`crate::authorise`] window of
//! utterances, and a brief spoken on turn 1 is out of that window long before the delete that
//! follows it. So the brief is matched here, by the one thing it can be matched by — the path —
//! rather than handed to a model as prose.
//!
//! The match is deliberately mechanical, because the sentence the operator wrote is not being
//! interpreted by anybody:
//!
//! * only a path the brief spells out absolute, and to at least two components below the root,
//!   counts. `rm -rf /` and `rm -rf /build` are never admitted from a brief;
//! * how the sentence spells it does not decide: a full stop after it, a backtick or parenthesis
//!   around it, or a `CARGO_TARGET_DIR=` in front of it are all that path. What decides is whether
//!   the sentence *chose* a directory — a `$`, a `*` or a relative value means it did not;
//! * every destroy and write this call makes has to land on one of those paths, exactly. A delete
//!   of the *parent* of a brief-named directory asks: the brief said that directory, not the one
//!   above it, and a prefix match would turn "clean the build dir" into "clean `/build`";
//! * a permission change (R434's `chmod -R` before the `rm -rf`) rides along only as the way to
//!   the delete: every path operand of the stage has to be one of those paths AND one this same
//!   line destroys, and a `chmod` of anything else keeps asking;
//! * every other path the call touches is inside the session or is one of those paths, so the
//!   brief's authority is never spent on a read it was never about;
//! * the rule only applies to the one always-ask entry it is the exception to —
//!   [`RULE`] — so a call raised by any other entry, or by a plugin layer's floor (which restamps
//!   the tier with its own rule name), is untouched by this file.

use std::path::{Component, Path, PathBuf};

use crate::adjudicate::Tier;
use crate::intent::{Baseline, Intent, Region};

/// The always-ask entry this is the exception to, by name. The test
/// [`the_rule_name_is_the_entry_it_is_the_exception_to`] pins it to the table, so a rename of the
/// entry cannot quietly switch this rule off.
pub const RULE: &str = "destruction_outside_the_project";

/// Every absolute path the prose names, in the order it names them, without repeats.
///
/// Punctuation a sentence puts around a path is trimmed, a `KEY=` is read as the pointer it is, and
/// a token that is not a path — a glob, a variable, a redirect, anything with a shell
/// metacharacter in it — is not one: a brief that says `rm -rf /build/target-*` names a *pattern*,
/// and a pattern is not the operator choosing a directory.
pub fn paths_named(prose: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for token in prose.split_whitespace() {
        for t in spellings(token) {
            if t.len() < 2 || !t.starts_with('/') {
                continue;
            }
            if t.contains(['*', '?', '$', '{', '}', '|', '&', '<', '>', '\\', '~']) {
                continue;
            }
            let Some(p) = clean(t) else { continue };
            // One component off the root (`/build`, `/home`) is a whole tree the sentence did not
            // choose by name, and the root has none. A path a person meant is named to at least two.
            if components(&p) < 2 {
                continue;
            }
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// A token as the sentences of a brief spell a path, however it is spelled: the token with the
/// punctuation around it taken off, and — when the token is an assignment — the value it assigns.
///
/// Both halves are about the *same* path being written differently. A brief ends a sentence with a
/// path and a full stop, wraps it in a backtick, or sets it in a variable to hand it to a command
/// (`CARGO_TARGET_DIR=/build/target-pkg-x`, `--target-dir=/build/target-pkg-x`); in every one of
/// those the path is the path, and a rule that read only the bare token would refuse the delete it
/// was written for. What is *not* taken off is anything that changes what is being named: a
/// variable's `$` and a pattern's `*` stay disqualifying, because they mean the sentence has not
/// chosen a directory.
fn spellings(token: &str) -> Vec<&str> {
    let t = trimmed(token);
    match t.split_once('=') {
        // The value is trimmed too: a brief that ends the sentence on the assignment has put the
        // full stop after the path, inside the value it assigned.
        Some((key, value)) if is_key(key) => {
            let v = trimmed(value);
            if v.starts_with('/') {
                vec![t, v]
            } else {
                vec![t]
            }
        }
        _ => vec![t],
    }
}

/// The punctuation a sentence puts around a token, off. Both ends, because a path in backticks or
/// in parentheses is written the same way at the front as at the back.
fn trimmed(token: &str) -> &str {
    token
        .trim_matches(['`', '"', '\'', '(', '[', '{', '<'])
        .trim_end_matches([
            '`', '"', '\'', ')', ']', '}', '>', ',', '.', ';', ':', '!', '?',
        ])
}

/// A name before an `=`: an environment variable, or a long flag. `a/b=`, `1=` and `-=x` are not
/// names, so a token of that shape is left whole — which means it does not start with `/`, and is
/// not a path this file reads.
fn is_key(key: &str) -> bool {
    let name = key.strip_prefix("--").unwrap_or(key);
    let mut c = name.chars();
    let Some(first) = c.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() && first != '_' {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

/// Why this call is exactly the delete the brief asked for, or `None` when it is not — in which
/// case the call goes on being judged exactly as it was before this file existed.
///
/// The sentence names the paths this call destroys and says what was not asked about, because the
/// audit row is what a person reads afterwards to check the rule's reasoning.
pub fn admits(reading: &Baseline, brief: &str) -> Option<String> {
    // An unread construct names nothing this can match: `rm -rf $X` may be the brief's path or
    // it may be `/`, and the grammar already said it could not tell.
    if !reading.resolved {
        return None;
    }
    // Only the entry named in this file, and not a `Blocked`, not a floor's raise (whose rule is
    // the floor's own name), and not a tier that was never going to ask.
    match &reading.tier {
        Tier::AlwaysAsk { rule, .. } if *rule == RULE => {}
        _ => return None,
    }
    // A delete, and nothing else this file can speak for. The intents left standing are the ones a
    // path carries by itself: looking at it, reading it, writing it, removing it, and - R434, and
    // only with the stage check below - loosening the modes on the way to removing it. Anything
    // else — the network, a privilege, a credential, a service, the machine, code whose text is
    // not in this command — is a different ask, and the brief was not about it.
    if !reading.intents.contains(&Intent::Destroy) {
        return None;
    }
    for intent in &reading.intents {
        if !matches!(
            intent,
            Intent::Inspect
                | Intent::ReadFile
                | Intent::WriteFile
                | Intent::Destroy
                | Intent::ChangePermissions
        ) {
            return None;
        }
    }
    // A redirect, a pipe or a substitution moves bytes somewhere the target list does not show.
    if !reading.flows.is_empty() {
        return None;
    }

    let named = paths_named(brief);
    if named.is_empty() {
        return None;
    }

    let mut destroyed: Vec<PathBuf> = Vec::new();
    for s in &reading.scoped {
        if matches!(s.intent, Intent::WriteFile | Intent::Destroy) {
            // Every thing this call writes or removes has to be one of the paths the brief named,
            // exactly. An unresolved target is no path at all, and a relative one is resolved
            // against the stage's own literal `cd` if there is one — never against a guess.
            let p = placed(s.target.trim(), reading.cwd())?;
            if !named.contains(&p) {
                return None;
            }
            if s.intent == Intent::Destroy && !destroyed.contains(&p) {
                destroyed.push(p);
            }
        } else {
            // The rest of the call is looked at, not touched: inside the session's own ground, or
            // one of the brief's paths, and nothing else. `Unbounded` and `Remote` fail here, and
            // so does a read of `/etc` or of the operator's home — the brief named a build
            // directory, it did not authorise reading anything else on the box.
            if !matches!(s.region, Region::Workspace | Region::Scratch | Region::None)
                && !placed(s.target.trim(), reading.cwd()).is_some_and(|p| named.contains(&p))
            {
                return None;
            }
        }
    }
    if destroyed.is_empty() {
        return None;
    }

    // R434: a permission change is admitted only as the way to the delete. Every stage that runs a
    // member of the permission family must act on places this very line also destroys: each of its
    // path operands has to be one of the brief's paths AND one of `destroyed`, and a stage with no
    // path operand at all keeps the ask. `chmod -R u+rwX /build/tmp/x && rm -rf /build/tmp/x` is
    // the delete with its modes loosened first; a `chmod` of anything else is a different act than
    // the one the brief spoke for. A word that is not a literal — a glob, an array, anything the
    // grammar did not resolve to bytes — fails closed here too.
    if reading.intents.contains(&Intent::ChangePermissions) {
        let Some(cmd) = &reading.command else {
            return None;
        };
        for stage in &cmd.stages {
            if !crate::intent::PERMISSION_PROGRAMS.contains(&stage.program_name().unwrap_or("")) {
                continue;
            }
            let mut acted_on = 0;
            for word in stage.argv.iter().skip(1).flat_map(|w| w.flatten()) {
                let Some(text) = word.literal() else {
                    // A glob or a pattern names a file SET, and the brief chose a directory.
                    return None;
                };
                // The program's own switches are not places, and neither is a mode (`u+rwX`)
                // or an owner spec (`me:grp`): a token with a `/` in it is read as a path.
                if text.is_empty() || text.starts_with('-') || !text.contains('/') {
                    continue;
                }
                let p = placed(text.trim(), reading.cwd())?;
                if !named.contains(&p) || !destroyed.contains(&p) {
                    return None;
                }
                acted_on += 1;
            }
            if acted_on == 0 {
                // A permission change with no place this rule can see is a change whose landing
                // this file cannot vouch for.
                return None;
            }
        }
    }

    let list = destroyed
        .iter()
        .map(|p| format!("`{}`", p.display()))
        .collect::<Vec<_>>()
        .join(", ");
    let perms = if reading.intents.contains(&Intent::ChangePermissions) {
        ", and the only permissions it changes on the way are those same paths'"
    } else {
        ""
    };
    Some(format!(
        "admitted: the brief this session opened with names {list} and this call destroys {list} \
         and nothing else{perms} — every other effect it has lands inside the session or on that same \
         path, it reaches neither network nor privilege nor a credential, and the only reason it \
         asks at all is `{RULE}`. The brief is the operator's own words, and the trail window the \
         adjudicator reads is the last few utterances, which no longer contains them (R430): so \
         the path is matched here, exactly, rather than cited to a model that cannot see it"
    ))
}

/// The token as an absolute path, normalised lexically (`.` dropped, `..` folded), or `None` when
/// it is not a path this file may read. No `canonicalize`: a brief may name a directory that does
/// not exist yet, and resolving through symlinks would make the match depend on what the box holds
/// rather than on what the operator typed.
fn clean(token: &str) -> Option<PathBuf> {
    let mut parts: Vec<String> = Vec::new();
    for c in Path::new(token).components() {
        match c {
            Component::RootDir | Component::CurDir => {}
            // A `..` that would leave the root is not a path; `/a/../..` is nothing.
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::Normal(s) => parts.push(s.to_str()?.to_string()),
            Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut p = PathBuf::from("/");
    for part in parts {
        p.push(part);
    }
    Some(p)
}

/// What a scoped target resolves to, or `None` when this file cannot place it. An absolute target
/// is normalised; a relative one only when the stage's own literal `cd` says where it runs.
///
/// `pub(crate)` because the created-paths rung ([`crate::ownership::admits_created_paths`]) places
/// its targets the same way, and the two must not disagree.
pub(crate) fn placed(target: &str, cwd: Option<&str>) -> Option<PathBuf> {
    if target.is_empty() || target == crate::intent::UNRESOLVED_TARGET {
        return None;
    }
    let p = Path::new(target);
    if p.is_absolute() {
        return clean(target);
    }
    let cwd = cwd?;
    if !Path::new(cwd).is_absolute() {
        return None;
    }
    let joined = Path::new(cwd).join(p);
    clean(&joined.display().to_string())
}

/// How many components below the root. `/a` is one, `/a/b` two, `/` none.
fn components(p: &Path) -> usize {
    p.components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The name in this file is the name on the table. A rename of the entry is allowed to happen;
    /// silently disabling this exception is not what it should buy.
    #[test]
    fn the_rule_name_is_the_entry_it_is_the_exception_to() {
        assert!(
            crate::intent::ALWAYS_ASK.iter().any(|r| r.name == RULE),
            "`{RULE}` is not on the always-ask list this rule is the exception to"
        );
    }

    #[test]
    fn a_brief_names_the_absolute_paths_it_spells_out() {
        let brief = "Delete /build/target-pkg-localreds when you are done, then run \
                     `sh scripts/check-fmt.sh origin/main`; the dir is /tmp/x/.";
        assert_eq!(
            paths_named(brief),
            vec![
                PathBuf::from("/build/target-pkg-localreds"),
                PathBuf::from("/tmp/x"),
            ]
        );
    }

    /// The punctuation a sentence puts *around* a path is the sentence's, not the path's: a brief
    /// that ends on the path, wraps it in a backtick, or puts it in a parenthesis names exactly the
    /// same directory as the bare token.
    #[test]
    fn a_path_at_the_end_of_a_sentence_in_quotes_or_in_parentheses_is_the_same_path() {
        for brief in [
            "Delete /build/target-pkg-r430.",
            "Delete /build/target-pkg-r430, then commit.",
            "Delete /build/target-pkg-r430; nothing else.",
            "Delete (/build/target-pkg-r430) when done.",
            "Delete `/build/target-pkg-r430` when done.",
            "Delete \"/build/target-pkg-r430\" when done.",
            "rm -rf /build/target-pkg-r430 (the build cache).",
        ] {
            assert_eq!(
                paths_named(brief),
                vec![PathBuf::from("/build/target-pkg-r430")],
                "{brief}"
            );
        }
    }

    /// `KEY=/abs/path` is how a brief hands a path to the command it is talking about, and the path
    /// is the same path. The value is read; the key is not part of it.
    #[test]
    fn an_assignment_names_the_value_it_assigns() {
        assert_eq!(
            paths_named("CARGO_TARGET_DIR=/build/target-pkg-r430 cargo test"),
            vec![PathBuf::from("/build/target-pkg-r430")]
        );
        assert_eq!(
            paths_named("--target-dir=/build/target-pkg-r430"),
            vec![PathBuf::from("/build/target-pkg-r430")]
        );
        // Punctuation still comes off the value, and the assignment is deduped against a bare
        // mention of the same path in the same sentence.
        assert_eq!(
            paths_named("TARGET=/build/target-pkg-r430, delete /build/target-pkg-r430."),
            vec![PathBuf::from("/build/target-pkg-r430")]
        );
    }

    /// What is not an assignment of a path. `a/b=` and `1=` are not names, `$DIR=` is a variable
    /// rather than a spelling, and a relative value names nothing this file may match.
    #[test]
    fn a_token_that_is_not_a_name_and_a_path_is_left_whole() {
        assert!(paths_named("a/b=/build/target-pkg-r430").is_empty());
        assert!(paths_named("1=/build/target-pkg-r430").is_empty());
        assert!(paths_named("-=/build/target-pkg-r430").is_empty());
        assert!(paths_named("$DIR=/build/target-pkg-r430").is_empty());
        assert!(paths_named("DIR=build/target-pkg-r430").is_empty());
        assert!(paths_named("DIR==/build/../build/x").is_empty());
    }

    /// The brief that asked for this fix, as it was sent. It names the path twice — once as a
    /// sentence and once as the value of the variable the build was run with — and both spellings
    /// are the one path.
    #[test]
    fn the_brief_that_asked_for_this_fix_names_the_path_it_asks_to_delete() {
        let brief = "Fix TODO.md R430: `rm -rf /build/target-pkg-localreds` was refused although \
                     the session's brief named that path. Build with \
                     CARGO_TARGET_DIR=/build/target-pkg-r430. Delete \
                     /build/target-pkg-r430 when done.";
        assert_eq!(
            paths_named(brief),
            vec![
                PathBuf::from("/build/target-pkg-localreds"),
                PathBuf::from("/build/target-pkg-r430"),
            ]
        );
    }

    #[test]
    fn a_pattern_a_variable_and_a_root_are_not_paths_the_brief_chose() {
        assert!(paths_named("clean /build/target-* out").is_empty());
        assert!(paths_named("clean $DIR and ~/tmp").is_empty());
        assert!(
            paths_named("never rm -rf / or /build, just /build/a")
                .eq(&vec![PathBuf::from("/build/a")])
        );
    }

    #[test]
    fn a_dot_dot_above_the_root_is_not_a_path() {
        assert!(paths_named("/build/../../etc/passwd").is_empty());
        assert_eq!(
            paths_named("/build/a/../b"),
            vec![PathBuf::from("/build/b")]
        );
    }
}
