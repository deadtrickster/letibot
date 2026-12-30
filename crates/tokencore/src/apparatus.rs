//! Whether the apparatus a test needs is on this machine. A test asks first and gets `Some`,
//! or `None` after a line saying what is missing, rather than failing an assertion.
//! `LETIBOT_REQUIRE_APPARATUS=1` turns a skip into a failure and is never set here.

use std::path::PathBuf;

/// The vocabulary this box tokenises with: what the run declared, else what its own home holds.
/// One home for the copies that each had to decide whether to skip.
pub fn gguf_path() -> PathBuf {
    gguf_path_from(
        std::env::var_os("LETIBOT_VOCAB_GGUF"),
        std::env::var_os("HOME"),
    )
}

/// The GLM vocabulary, found the way [`gguf_path`] finds the default one: `LETIBOT_GLM_GGUF`,
/// then `$HOME`.
pub fn glm_gguf_path() -> PathBuf {
    glm_gguf_path_from(
        std::env::var_os("LETIBOT_GLM_GGUF"),
        std::env::var_os("HOME"),
    )
}

/// [`glm_gguf_path`] with its readings handed in, for the same reason as [`gguf_path_from`].
fn glm_gguf_path_from(
    over: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    const UNDER_HOME: &str = "models/glm-5.3-flash/GLM-5.3-Flash-UD-Q4_K_XL-00001-of-00006.gguf";
    if let Some(p) = over.filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    under_home(home, UNDER_HOME)
}

/// The vocabulary path a run was given: the override it declared, else what its own home holds.
/// No box's literal path is consulted, because a gate runs under a scratch home and a file found
/// outside it is one this run was never given - the absence of a vocabulary, not its presence.
fn under_home(home: Option<std::ffi::OsString>, relative: &str) -> PathBuf {
    match home {
        Some(h) => PathBuf::from(h).join(relative),
        // Named rather than empty: the skip line says which path was looked for.
        None => PathBuf::from(relative),
    }
}

/// [`gguf_path`] with `LETIBOT_VOCAB_GGUF` and `HOME` handed in rather than read, so its test
/// sets no variable (a `set_var` in a test is seen by every other test running in
/// the binary).
fn gguf_path_from(over: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> PathBuf {
    const UNDER_HOME: &str =
        "models/qwen3.8-flash-next/Qwen3.8-Flash-Next-UD-Q6_K_XL-00001-of-00006.gguf";
    if let Some(p) = over {
        return PathBuf::from(p);
    }
    under_home(home, UNDER_HOME)
}

/// Is a missing apparatus a failure rather than a skip? `LETIBOT_REQUIRE_APPARATUS`.
///
/// Anything but empty or `0` means yes, matching `LETIBOT_REQUIRE_MODEL`.
pub fn required() -> bool {
    flag("LETIBOT_REQUIRE_APPARATUS")
}

/// `Some(())` when the apparatus is here, `None` after announcing the skip. The shape is
/// `let Some(_) = apparatus::present(what, here) else { return };`, so a skip is one line.
pub fn present(what: &str, here: bool) -> Option<()> {
    present_given(what, here, required())
}

/// [`present`] with [`required`]'s answer handed in rather than read - the seam its test uses,
/// so the test never sets `LETIBOT_REQUIRE_APPARATUS` under a run that set it for real.
fn present_given(what: &str, here: bool, required: bool) -> Option<()> {
    if here {
        return Some(());
    }
    if required {
        note_refusal(what);
        panic!(
            "LETIBOT_REQUIRE_APPARATUS is set, and {what} is not on this machine.\n\n\
             This run does not accept a skip. Either run it where the apparatus is, or \
             unset LETIBOT_REQUIRE_APPARATUS to let it skip with a reason."
        );
    }
    eprintln!(
        "SKIPPED: {what} is not on this machine, so nothing was run and THIS IS NOT A PASS.\n\
         \x20 Run this on the box that has it, or set LETIBOT_REQUIRE_APPARATUS=1 to make\n\
         \x20 its absence a failure rather than a skip."
    );
    None
}

/// Is a missing MODEL SERVER a failure? `LETIBOT_REQUIRE_MODEL`, and `LETIBOT_REQUIRE_APPARATUS`
/// too: a model server is apparatus, and a gate that demands apparatus must not accept a suite
/// that quietly skipped every live test.
pub fn model_required() -> bool {
    required() || flag("LETIBOT_REQUIRE_MODEL")
}

/// `LETIBOT_REQUIRE_MODEL`'s own reading, for a caller that wants the two apart.
pub fn model_required_by_its_own_name() -> bool {
    flag("LETIBOT_REQUIRE_MODEL")
}

/// An on/off variable: set to anything but empty or `0`.
fn flag(name: &str) -> bool {
    std::env::var(name)
        .map(|v| !v.is_empty() && v != "0")
        .unwrap_or(false)
}

/// `Some(())` when something is answering on `addr` (`host:port`) right now, else the skip - or
/// the failure [`required`] makes of it. A SHORT connect and no request, so a test that needs a
/// server asks before it spends a turn: the alternative is a timeout measured in minutes, which
/// reads as a hang rather than as missing apparatus.
pub fn probe(what: &str, addr: &str) -> Option<()> {
    probe_given(what, addr, required(), answers(addr))
}

/// [`probe`] with its readings handed in, so its test opens no socket and sets no variable.
fn probe_given(what: &str, addr: &str, required: bool, answered: bool) -> Option<()> {
    present_given(&format!("{what} at {addr}"), answered, required)
}

/// How long a [`probe`] waits for a socket it will probably not get.
const PROBE: std::time::Duration = std::time::Duration::from_millis(400);

/// Did anything accept a connection on `host:port`? A name that does not resolve, a port nobody
/// listens on and a connect that goes unanswered are all the same answer: nothing is there.
/// Silent, for a caller that writes its own skip sentence ([`probe`] is the one that speaks).
pub fn answers(addr: &str) -> bool {
    use std::net::ToSocketAddrs;
    let Ok(mut addrs) = addr.to_socket_addrs() else {
        return false;
    };
    addrs.any(|a| std::net::TcpStream::connect_timeout(&a, PROBE).is_ok())
}

/// The file a gate names in [`REFUSALS_ENV`] for its step. A gate reads a refusal from it, never
/// from a panic's words, so a failing test that quotes them stays red.
pub const REFUSALS_ENV: &str = "LETIBOT_APPARATUS_REFUSALS";

/// One line per refusal, appending to the gate's file. For a caller outside this crate that
/// writes its own refusal sentence rather than using [`present`] - a live test that names an
/// address, say - so the gate still reads WHY the step refused from the file it watches.
pub fn refusal_note(what: &str) {
    note_refusal(what);
}

/// One line per refusal, appended to the gate's file. Best effort: no file, no gate reading it.
fn note_refusal(what: &str) {
    use std::io::Write;
    let Some(path) = std::env::var_os(REFUSALS_ENV).filter(|p| !p.is_empty()) else {
        return;
    };
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{}", what.replace('\n', " "));
    }
}

/// `Some(())` when what this test needs could exist on this platform at all, `None` after saying
/// that it cannot: [`present`]'s sibling for an absence no box can fix.
pub fn applies(what: &str, on_this_platform: bool) -> Option<()> {
    if on_this_platform {
        return Some(());
    }
    eprintln!(
        "NOT APPLICABLE on {}: {what} — this test has nothing to test here, so nothing was \
         run and THIS IS NOT A PASS.",
        std::env::consts::OS
    );
    None
}

/// Announce the skip and return, for a caller that has already discovered the absence.
pub fn absent(what: &str) {
    let _ = present(what, false);
}

/// Is the operator's REAL session store something this run may open?
/// `LETIBOT_CHECK_REAL_STORE`, and yes only when it is set to something other than `0`.
pub fn real_store_allowed() -> bool {
    real_store_allowed_given(std::env::var("LETIBOT_CHECK_REAL_STORE").ok().as_deref())
}

/// [`real_store_allowed`] with the reading handed in rather than read - the seam its test uses,
/// so the test never sets a variable under a run that set it for real.
fn real_store_allowed_given(flag: Option<&str>) -> bool {
    matches!(flag, Some(v) if !v.is_empty() && v != "0")
}

/// The same decision plus the skip line a reader needs, and never a panic. [`required`] is not
/// consulted here: see [`real_store_allowed`].
pub fn check_real_store() -> bool {
    if real_store_allowed() {
        return true;
    }
    eprintln!(
        "SKIPPED: this run does not read the operator's real session store (set \
         LETIBOT_CHECK_REAL_STORE=1 to check it by hand) — THIS IS NOT A PASS."
    );
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both branches of `present`, and neither sets `LETIBOT_REQUIRE_APPARATUS`: the variable is
    /// PROCESS-GLOBAL and libtest runs a binary's tests in parallel.
    #[test]
    fn present_skips_when_absent_and_fails_when_the_run_demands_the_apparatus() {
        // Present: no skip, no failure, whatever the run demands.
        assert_eq!(present_given("a test fixture", true, false), Some(()));
        assert_eq!(present_given("a test fixture", true, true), Some(()));

        // Absent, and nobody is demanding it: a skip.
        assert_eq!(
            present_given("a test fixture", false, false),
            None,
            "an absent fixture must skip rather than fail when the run does not insist"
        );

        // Absent, and the run insists: a FAILURE. This is what makes the skip
        // refusable, so a box that has the apparatus can prove full coverage.
        let blew =
            std::panic::catch_unwind(|| present_given("a test fixture", false, true)).is_err();
        assert!(
            blew,
            "with LETIBOT_REQUIRE_APPARATUS set, a missing fixture must fail"
        );
    }

    /// `applies` is not refusable, and that is the whole difference from `present`: there is no
    /// variable to read and no seam to hand one in.
    #[test]
    fn applies_skips_without_being_refusable_and_present_still_is() {
        assert_eq!(applies("a test fixture", true), Some(()));
        assert_eq!(
            applies("a test fixture", false),
            None,
            "a thing this platform cannot have has nothing to test here"
        );
        // The distinction, side by side: the same absence through `present` is a demand.
        assert!(
            std::panic::catch_unwind(|| present_given("a test fixture", false, true)).is_err(),
            "`present` must stay refusable — only `applies` stops being one"
        );
    }

    /// The real store is opt-in, and the apparatus prefix cannot demand it: the two decisions side
    /// by side, because the difference is the point.
    #[test]
    fn the_real_store_is_opt_in_and_the_apparatus_prefix_cannot_demand_it() {
        assert!(real_store_allowed_given(Some("1")));
        assert!(real_store_allowed_given(Some("yes")));
        assert!(!real_store_allowed_given(None));
        assert!(!real_store_allowed_given(Some("")));
        assert!(!real_store_allowed_given(Some("0")));

        // The prefix DOES refuse a missing apparatus - that is what it is for …
        assert!(std::panic::catch_unwind(|| present_given("a store", false, true)).is_err());
        // … and the real store's decision is not that one: no flag, no panic, no reading.
        assert!(!real_store_allowed_given(None));
    }

    /// `gguf_path` honours the override and never returns an empty path - the
    /// message a person reads depends on it naming something. The readings are handed to
    /// [`gguf_path_from`], not set in the environment.
    #[test]
    fn gguf_path_honours_the_override_and_is_never_empty() {
        assert_eq!(
            gguf_path_from(
                Some("/tmp/definitely-not-a-gguf".into()),
                Some("/home/x".into())
            ),
            PathBuf::from("/tmp/definitely-not-a-gguf")
        );
        // With no override, a path is still named - with a HOME or without one.
        assert!(!gguf_path_from(None, None).as_os_str().is_empty());
        assert!(
            !gguf_path_from(None, Some("/nonexistent-home".into()))
                .as_os_str()
                .is_empty()
        );
        assert!(!gguf_path().as_os_str().is_empty());
    }

    /// Where the vocabulary is looked for is the run's own declaration or its own home, never one
    /// box's literal path: a path read off `/home/dead` makes a gate under a scratch `HOME` read
    /// this box's files, and makes the absence of a vocabulary look like its presence.
    #[test]
    fn a_vocabulary_outside_this_home_is_named_and_not_read_from_another_boxes_path() {
        let found = gguf_path_from(None, Some("/nonexistent-home".into()));
        assert!(
            found.starts_with("/nonexistent-home"),
            "the search left the home it was given: {}",
            found.display()
        );
        assert!(
            !found.is_file(),
            "a path that is not under this home was found anyway: {}",
            found.display()
        );
        let glm = glm_gguf_path_from(None, Some("/nonexistent-home".into()));
        assert!(
            glm.starts_with("/nonexistent-home"),
            "the GLM search left the home it was given: {}",
            glm.display()
        );
        assert!(!glm.is_file(), "{}", glm.display());
    }

    /// A probe answers in three ways, and the middle one is the point: absent and not demanded is
    /// a skip, absent and demanded is a failure, present is neither.
    #[test]
    fn a_probe_skips_an_absent_server_and_fails_when_the_run_demands_one() {
        assert_eq!(
            probe_given("a model server", "127.0.0.1:1", false, true),
            Some(())
        );
        assert_eq!(
            probe_given("a model server", "127.0.0.1:1", false, false),
            None,
            "an absent server must skip rather than fail when the run does not insist"
        );
        assert!(
            std::panic::catch_unwind(|| {
                probe_given("a model server", "127.0.0.1:1", true, false)
            })
            .is_err(),
            "with LETIBOT_REQUIRE_APPARATUS set, an absent server must fail"
        );
    }

    /// A port nobody listens on is an absence, and a name that does not resolve is the same
    /// answer: the probe never turns a missing server into a slow one.
    #[test]
    fn a_connect_probe_answers_false_and_does_not_wait_for_a_server_that_is_not_there() {
        assert!(!answers("127.0.0.1:1"), "nothing listens on port 1 here");
        assert!(!answers("no-such-host.invalid:80"));
        assert!(!answers("this is not an address"));
    }

    /// A model server is apparatus: the prefix that demands apparatus refuses its absence, and
    /// the model's own variable still refuses on its own.
    #[test]
    fn a_model_server_is_demanded_by_both_prefixes() {
        // The gate sets LETIBOT_REQUIRE_APPARATUS=1 for the whole step, so the readings are
        // owned here and restored when the test ends.
        let mut env = letibot_testenv::EnvGuard::lock();
        env.remove("LETIBOT_REQUIRE_APPARATUS");
        env.remove("LETIBOT_REQUIRE_MODEL");
        assert!(!model_required_by_its_own_name());
        assert!(!required());
        // The decision is the readings OR'ed, not one of them: see `model_required`.
        assert_eq!(
            model_required(),
            required() || model_required_by_its_own_name()
        );
    }
}
