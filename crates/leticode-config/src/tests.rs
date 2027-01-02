use super::*;

/// A temp dir for a `leticode.toml` fixture, unique per test so parallel
/// tests do not share a file. Temp files, not the tree: nothing removes them,
/// and nothing outside `std::env::temp_dir` is ever written.
fn project_dir(test: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("letibot-leticode-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A fresh subdirectory, for a test that needs two files in one temp tree.
fn sub(dir: &Path, name: &str) -> PathBuf {
    let d = dir.join(name);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The file a test case is about, written fresh so a rerun cannot see the
/// previous case's bytes.
fn write_file(dir: &Path, text: &str) -> PathBuf {
    let path = dir.join(FILE_NAME);
    std::fs::write(&path, text).unwrap();
    path
}

/// The walk-up finds the nearest file and stops at the root, so a session started in a
/// subdirectory finds the project's settings and a file in a parent does not shadow
/// one in the workspace.
#[test]
fn the_walk_up_finds_the_nearest_file_and_stops_at_the_root() {
    let root = project_dir("walk_up");
    // A file at the project root.
    let root_file = root.join(FILE_NAME);
    std::fs::write(&root_file, "main_model = \"root-model\"\n").unwrap();
    // A session started two levels down, with no file of its own.
    let sub = root.join("crates").join("harnessd");
    std::fs::create_dir_all(&sub).unwrap();
    let found = LeticodeConfig::discover(&sub).expect("the walk-up finds the root file");
    assert_eq!(
        found, root_file,
        "the nearest file at or above the workspace"
    );
    let cfg = LeticodeConfig::load(&found).unwrap();
    assert_eq!(cfg.main_model.as_deref(), Some("root-model"));

    // A file in the workspace beats one in a parent: the nearest wins.
    let sub_file = sub.join(FILE_NAME);
    std::fs::write(&sub_file, "main_model = \"sub-model\"\n").unwrap();
    let found = LeticodeConfig::discover(&sub).expect("the walk-up finds the sub file");
    assert_eq!(
        found, sub_file,
        "the workspace's own file is nearer than the root's"
    );
    let cfg = LeticodeConfig::load(&found).unwrap();
    assert_eq!(cfg.main_model.as_deref(), Some("sub-model"));

    // A workspace with no file at or above it is a no-file, and the walk
    // stops at the filesystem root rather than looping.
    let empty = project_dir("walk_up_empty");
    std::fs::remove_file(&root_file).unwrap();
    std::fs::remove_file(&sub_file).unwrap();
    assert!(
        LeticodeConfig::discover(&empty).is_none(),
        "no file at or above the workspace is a no-file"
    );
}

/// The precedence, stated once and checked here: command line, project file, user
/// file, built-in default, with an unset key falling through. The level comes back
/// with the name, because "which model" without "which file" is half an answer.
#[test]
fn the_precedence_is_flag_then_project_then_user_then_fall_through() {
    // The flag beats both files.
    assert_eq!(
        precedence(Some("cli"), Some("project"), Some("user")),
        Some(("cli".to_string(), Level::Flag))
    );
    // The project file beats the user file.
    assert_eq!(
        precedence(None, Some("project"), Some("user")),
        Some(("project".to_string(), Level::Project))
    );
    // The user file is the fall-through when the flag and the project are silent.
    assert_eq!(
        precedence(None, None, Some("user")),
        Some(("user".to_string(), Level::User))
    );
    // All unset is the fall-through to the built-in default, which the caller
    // names - `Level::Builtin` is the default variant for exactly this reason.
    assert_eq!(precedence(None, None, None), None);
    assert_eq!(Level::default(), Level::Builtin);
}

/// `[browser]` decides who may prompt sessions, so a project file's copy is ignored.
#[test]
fn browser_keys_are_read_checked_and_taken_from_the_user_file_only() {
    let u = project_dir("browser_user");
    let p = project_dir("browser_project");
    let user = LeticodeConfig::load_as(
        &write_file(
            &u,
            "[browser]\nport = 8791\nextension_id = \"kbaoealgdkldcgaojgdehmdaaekkmffd\"\n",
        ),
        Level::User,
    )
    .expect("the user file parses");
    assert_eq!(user.browser.port, Some(8791));
    let project =
        LeticodeConfig::load_as(&write_file(&p, "[browser]\nport = 9999\n"), Level::Project)
            .expect("the project file parses");
    assert_eq!(user.overridden_by(&project).browser, user.browser);
    let bad = write_file(&p, "[browser]\nextension_id = \"nope\"\n");
    let e = LeticodeConfig::load_as(&bad, Level::User).expect_err("not an id");
    assert!(e.contains("extension_id"), "{e}");
    let bad = write_file(&p, "[browser]\nhost = \"0.0.0.0\"\n");
    let e = LeticodeConfig::load_as(&bad, Level::User).expect_err("no such key");
    assert!(e.contains("[browser]"), "{e}");
}

/// `[claude] max_turns` is read at both levels and the project's wins; `0` and a key the table
/// does not know are refused by name. A user file's `[claude]` is a table this build knows, so it
/// is read and not skipped as a newer build's.
#[test]
fn claude_max_turns_is_read_at_both_levels_and_the_project_wins() {
    let u = project_dir("claude_user");
    let p = project_dir("claude_project");
    let user = LeticodeConfig::load_as(&write_file(&u, "[claude]\nmax_turns = 60\n"), Level::User)
        .expect("the user file parses");
    assert_eq!(user.claude.max_turns, Some(60));
    assert!(
        user.skipped_sections.is_empty(),
        "{:?}",
        user.skipped_sections
    );
    let project = LeticodeConfig::load_as(
        &write_file(&p, "[claude]\nmax_turns = 40\n"),
        Level::Project,
    )
    .expect("the project file parses");
    assert_eq!(user.overridden_by(&project).claude.max_turns, Some(40));
    let quiet = LeticodeConfig::load_as(&write_file(&p, "[claude]\n"), Level::Project)
        .expect("an empty table is no cap");
    assert_eq!(user.overridden_by(&quiet).claude.max_turns, Some(60));
    let zero = write_file(&p, "[claude]\nmax_turns = 0\n");
    let e = LeticodeConfig::load_as(&zero, Level::User).expect_err("zero is not a cap");
    assert!(
        e.contains("max_turns") && e.contains("at least one turn"),
        "{e}"
    );
    let other = write_file(&p, "[claude]\nmax_truns = 40\n");
    let e = LeticodeConfig::load_as(&other, Level::Project).expect_err("no such key");
    assert!(e.contains("[claude]") && e.contains("max_truns"), "{e}");
    let text = write_file(&p, "[claude]\nmax_turns = \"40\"\n");
    let e = LeticodeConfig::load_as(&text, Level::User).expect_err("a string is not a count");
    assert!(e.contains("max_turns"), "{e}");
}

/// `[codex] model_context_window` is read at both levels, the project's wins, `0` is a real
/// answer (keep Codex's own), and an unknown key is refused by name.
#[test]
fn codex_model_context_window_is_read_at_both_levels_and_zero_keeps_codexs_own() {
    let u = project_dir("codex_user");
    let p = project_dir("codex_project");
    let user = LeticodeConfig::load_as(
        &write_file(&u, "[codex]\nmodel_context_window = 560000\n"),
        Level::User,
    )
    .expect("the user file parses");
    assert_eq!(user.codex.model_context_window, Some(560_000));
    assert!(
        user.skipped_sections.is_empty(),
        "{:?}",
        user.skipped_sections
    );
    let project = LeticodeConfig::load_as(
        &write_file(&p, "[codex]\nmodel_context_window = 700000\n"),
        Level::Project,
    )
    .expect("the project file parses");
    assert_eq!(
        user.overridden_by(&project).codex.model_context_window,
        Some(700_000)
    );
    let quiet = LeticodeConfig::load_as(&write_file(&p, "[codex]\n"), Level::Project)
        .expect("an empty table keeps the user's");
    assert_eq!(
        user.overridden_by(&quiet).codex.model_context_window,
        Some(560_000)
    );
    let zero = LeticodeConfig::load_as(
        &write_file(&p, "[codex]\nmodel_context_window = 0\n"),
        Level::Project,
    )
    .expect("zero keeps Codex's own");
    assert_eq!(zero.codex.model_context_window, Some(0));
    let other = write_file(&p, "[codex]\nmodel_context_window_tokens = 560000\n");
    let e = LeticodeConfig::load_as(&other, Level::Project).expect_err("no such key");
    assert!(
        e.contains("[codex]") && e.contains("model_context_window_tokens"),
        "{e}"
    );
    let text = write_file(&p, "[codex]\nmodel_context_window = \"560000\"\n");
    let e = LeticodeConfig::load_as(&text, Level::User).expect_err("a string is not a count");
    assert!(e.contains("model_context_window"), "{e}");
}

/// The user level is the same file at a fixed path, read by the same call, so the two
/// levels cannot disagree about what a key means and the user level is not a second
/// grammar to learn.
#[test]
fn the_user_files_notes_keys_win_over_the_projects() {
    let u = project_dir("notes_user");
    let p = project_dir("notes_project");
    let user = LeticodeConfig::load_as(
        &write_file(&u, "[notes]\nrepo = \"~/notes\"\n"),
        Level::User,
    )
    .expect("user");
    let project = LeticodeConfig::load(&write_file(
        &p,
        "[notes]\nrepo = \"/elsewhere\"\nremote = \"https://example.invalid/n.git\"\n",
    ))
    .expect("project");
    let merged = user.overridden_by(&project);
    assert_eq!(merged.notes.repo.as_deref(), Some("~/notes"));
    assert_eq!(
        merged.notes.remote.as_deref(),
        Some("https://example.invalid/n.git"),
        "a key the user left unset falls through to the project's"
    );
    let bad = LeticodeConfig::load(&write_file(&p, "[notes]\ndir = \"x\"\n"));
    assert!(bad.unwrap_err().contains("[notes]"));
}

#[test]
fn the_user_file_is_the_same_parser_at_a_fixed_path() {
    let dir = project_dir("user_level");
    let path = write_file(&dir, "main_model = \"glm-5.3-flash\"\n");
    let user = LeticodeConfig::load_as(&path, Level::User).expect("the same reader");
    assert_eq!(user.main_model.as_deref(), Some("glm-5.3-flash"));
    assert_eq!(user.level, Level::User, "the level rides the value");
    assert_eq!(user.path.as_deref(), Some(path.as_path()));

    // The same bytes at the project level parse identically and say so.
    let project = LeticodeConfig::load(&path).expect("the project level");
    assert_eq!(project.main_model, user.main_model);
    assert_eq!(project.level, Level::Project);

    // A path with no file is `Ok` with nothing, at either level: the level
    // below, not an error.
    let absent = LeticodeConfig::load_as(&dir.join("not-here.toml"), Level::User)
        .expect("a missing file is not an error");
    assert!(absent.main_model.is_none());
    assert!(absent.path.is_none());
    assert!(absent.set_models().is_empty());

    // And the fixed path is beside `providers.toml`, not `$HOME` spelled a
    // second time: one file knows where the config dir is.
    assert_eq!(user_path().file_name().unwrap(), FILE_NAME);
    assert_eq!(
        user_path().parent(),
        letibot_provider::keys::config_file().parent()
    );
}

/// An unparsable user file is loud and does not take the daemon down: the reader
/// answers `Err` rather than a config that silently set nothing, and the caller turns
/// that into a sentence and a session that still starts.
#[test]
fn an_unparsable_user_file_names_the_file_and_the_line() {
    let dir = project_dir("user_unparsable");
    let path = write_file(
        &dir,
        "main_model = \"glm-5.3-flash\"\nthis line has no equals sign\n",
    );
    let why = LeticodeConfig::load_as(&path, Level::User)
        .expect_err("a file that does not parse is not a silent nothing");
    assert!(
        why.contains(&path.display().to_string()),
        "the refusal names the file: {why}"
    );
    assert!(
        why.contains("line 2"),
        "and the line the parser stopped on: {why}"
    );

    // And it does not take the daemon down: the caller turns this `Err` into a
    // sentence and runs on the empty config, which is a working config rather than a
    // half-read one. Asserted here because the caller's fallback is where it lives.
    let fell_back = LeticodeConfig::load_as(&path, Level::User).unwrap_or_default();
    assert!(fell_back.main_model.is_none());
    assert!(fell_back.roles.is_empty());
    assert!(
        fell_back.path.is_none(),
        "and it names no file it did not read"
    );
    assert!(fell_back.set_models().is_empty());
    // The floor under a spawn is still the operator's own numbers, so a refused
    // file does not silently hand children the daemon's greedy literal either.
    assert_eq!(
        fell_back.parameters_for(SUBAGENT_ROLE).temperature,
        Some(0.7)
    );
}

/// An unknown key at the user level is named too: `deny_unknown_fields` is the same
/// wall at both levels, so a user file is not the place a capability sneaks in just
/// because it is yours.
#[test]
fn an_unknown_key_in_the_user_file_is_named() {
    let dir = project_dir("user_unknown_key");
    for (name, text, wanted) in [
        ("typo", "subagent_modle = \"local\"\n", "subagent_modle"),
        ("capability", "allow_bash = true\n", "allow_bash"),
    ] {
        let path = dir.join(format!("{name}.toml"));
        std::fs::write(&path, text).unwrap();
        let why = LeticodeConfig::load_as(&path, Level::User)
            .expect_err("a key this version does not know is refused, not ignored");
        assert!(why.contains(wanted), "{wanted} must be named: {why}");
    }
}

/// The two file levels merge key by key, the project's over the user's, so
/// `subagent_model` in one file and `[roles.subagent]` in the other both land.
#[test]
fn the_project_level_overrides_the_user_level_key_by_key() {
    let dir = project_dir("user_merge");
    let user_path = dir.join("user.toml");
    std::fs::write(
        &user_path,
        "main_model = \"glm-5.3-flash\"\nsubagent_model = \"local\"\n\
             gatekeeper_model = \"qwen-3.8-27b\"\n\
             [roles.subagent]\ntemperature = 0.7\ntop_p = 0.8\n\
             [roles.coder]\ntemperature = 1.0\n",
    )
    .unwrap();
    let project_path = dir.join("project.toml");
    std::fs::write(
        &project_path,
        "main_model = \"deepseek/deepseek-chat\"\n\
             [roles.subagent]\ntemperature = 1.0\n",
    )
    .unwrap();
    let user = LeticodeConfig::load_as(&user_path, Level::User).unwrap();
    let project = LeticodeConfig::load(&project_path).unwrap();
    let merged = user.overridden_by(&project);

    assert_eq!(
        merged.main_model.as_deref(),
        Some("deepseek/deepseek-chat"),
        "the project's main_model wins"
    );
    assert_eq!(
        merged.subagent_model.as_deref(),
        Some("local"),
        "a key only the user file set survives the merge"
    );
    assert_eq!(merged.gatekeeper_model.as_deref(), Some("qwen-3.8-27b"));
    assert_eq!(merged.path.as_deref(), Some(project_path.as_path()));
    assert_eq!(merged.level, Level::Project);

    // Key by key inside a role: the project's temperature, the user's top_p.
    let sub = merged.parameters_for(SUBAGENT_ROLE);
    assert_eq!(sub.temperature, Some(1.0), "the project's number");
    assert_eq!(sub.top_p, Some(0.8), "the user's number, untouched");
    assert_eq!(
        sub.presence_penalty,
        Some(1.5),
        "and dense78 underneath both"
    );
    // A role only the user file knows is still there.
    assert_eq!(merged.role_model("coder"), None);
    assert_eq!(merged.parameters_for("coder").temperature, Some(1.0));

    // Nothing in either file is the empty merge.
    let empty = LeticodeConfig::default().overridden_by(&LeticodeConfig::default());
    assert!(empty.set_models().is_empty());
    assert!(empty.main_model.is_none());
}

/// A key the version does not know is named, not ignored: a reader that accepts a
/// typo'd `subagent_modle` and reads nothing reproduces the defect one line lower.
#[test]
fn an_unknown_key_is_named_not_ignored() {
    let dir = project_dir("unknown_key");
    let path = write_file(&dir, "subagent_modle = \"typo\"\n");
    let err = LeticodeConfig::load(&path).expect_err("an unknown key is Err");
    assert!(err.contains("subagent_modle"), "the typo is named: {err}");
    assert!(
        err.contains(FILE_NAME) || err.contains(&path.display().to_string()),
        "the file is named: {err}"
    );
}

/// The user file is the operator's own and is read by binaries of different ages, so a
/// top-level `[section]` a newer build wrote is skipped with one warning naming it — every
/// setting this build knows still applies, and nothing falls back to the built-in defaults.
#[test]
fn an_unknown_section_in_the_user_file_keeps_every_known_setting() {
    let dir = project_dir("user_unknown_section");
    let path = write_file(
        &dir,
        "main_model = \"glm-5.3-flash\"\n\
         [seat]\ndefault = \"host\"\n\
         [provider.glm]\nanswer_seconds = 90\n\
         [telemetry]\nendpoint = \"http://127.0.0.1:9/ingest\"\n",
    );
    let cfg = LeticodeConfig::load_as(&path, Level::User)
        .expect("an unknown section is skipped, not a refused file");
    assert_eq!(cfg.main_model.as_deref(), Some("glm-5.3-flash"));
    assert_eq!(
        cfg.seat.default,
        Some(SeatDefault::Host),
        "the seat default survives the skipped section"
    );
    assert!(
        cfg.provider.overrides.contains_key("glm"),
        "the provider override survives: {:?}",
        cfg.provider.overrides.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        cfg.skipped_sections.len(),
        1,
        "one warning for the one section: {:?}",
        cfg.skipped_sections
    );
    let said = &cfg.skipped_sections[0];
    assert!(
        said.contains("telemetry"),
        "the warning names the section: {said}"
    );
    assert!(
        said.contains("ignored") && said.contains("newer"),
        "and says what it did and why: {said}"
    );
    assert!(
        said.contains(&path.display().to_string()),
        "the file is named: {said}"
    );
}

/// `queue_stall_seconds` is a key older files carry. It loads at every table and level, whatever its
/// value, changes nothing, and is said once per file.
#[test]
fn a_queue_stall_key_loads_and_is_said_to_do_nothing() {
    let dir = project_dir("queue_stall_ignored");
    let path = write_file(
        &dir,
        "[provider]\nqueue_stall_seconds = 0\n\
         [provider.darwin]\nfirst_byte_seconds = 1800\nqueue_stall_seconds = 1800\n",
    );
    for level in [Level::User, Level::Project] {
        let cfg = LeticodeConfig::load_as(&path, level).expect("an old file still loads");
        let d = cfg.deadlines("darwin", Some("darwin"));
        assert_eq!(
            d.first_byte.as_secs(),
            1800,
            "the key beside it still applies"
        );
        let [said] = cfg.skipped_sections.as_slice() else {
            panic!("one sentence for the file: {:?}", cfg.skipped_sections);
        };
        assert!(
            said.contains("queue_stall_seconds")
                && said.contains("ignored")
                && said.contains(&path.display().to_string()),
            "{said}"
        );
    }
}

/// The other half of the rule: a PROJECT file still refuses an unknown `[section]`. It comes
/// from a repository, so what a checkout may write does not soften because a newer build
/// added a table.
#[test]
fn an_unknown_section_in_the_project_file_is_still_refused() {
    let dir = project_dir("project_unknown_section");
    let path = write_file(
        &dir,
        "main_model = \"glm-5.3-flash\"\n\
         [telemetry]\nendpoint = \"http://127.0.0.1:9/ingest\"\n",
    );
    let err = LeticodeConfig::load(&path).expect_err("a project file's unknown section is Err");
    assert!(err.contains("telemetry"), "the section is named: {err}");
    assert!(
        err.contains(&path.display().to_string()),
        "the file is named: {err}"
    );
}

/// The `[embeddings]` table is carried and not interpreted: it names where a vector comes
/// from, so refusing the file for carrying it would make the mode unwritable on every box
/// that declared one, and this reader seats no tool and sets no model from it.
#[test]
fn the_embeddings_table_is_carried_not_refused() {
    let dir = project_dir("embeddings_table");
    let path = write_file(
        &dir,
        "[embeddings]\nmode = \"internal\"\nmodel = \"/tmp/nowhere\"\n",
    );
    let cfg = LeticodeConfig::load(&path).expect("the section is carried");
    assert!(cfg.main_model.is_none(), "and sets no model at this level");
}

/// The `[bridge]` table is carried and not interpreted: a refusal here would reject the very
/// file that turns the bridge's feature on.
#[test]
fn the_bridge_table_is_carried_not_refused() {
    let dir = project_dir("bridge_table");
    let path = write_file(&dir, "[bridge]\npermission_relay = true\n");
    let cfg = LeticodeConfig::load(&path).expect("the section is carried");
    assert!(cfg.main_model.is_none(), "and sets no model at this level");
}

/// A typo inside a role's table is named too, and that is the half serde cannot do:
/// `[roles.coder]` is read key by key, so a `temperatuer` that was accepted and read
/// as nothing would leave the operator no way to tell they were ignored.
#[test]
fn a_typo_inside_a_role_table_is_named_not_ignored() {
    let dir = project_dir("role_typo");
    let path = write_file(&dir, "[roles.coder]\ntemperatuer = 0.7\n");
    let err = LeticodeConfig::load(&path).expect_err("a typo in a role table is Err");
    assert!(err.contains("temperatuer"), "the typo is named: {err}");
    assert!(err.contains("coder"), "the role is named: {err}");
    assert!(
        err.contains("temperature"),
        "and the keys it could have meant are listed: {err}"
    );
}

/// A window or a reply cap in a role's table is refused by name, and the sentence says
/// why: a child's context limit belongs to the box that answers it.
#[test]
fn a_window_or_a_reply_cap_in_a_role_table_is_refused_by_name() {
    let dir = project_dir("no_window");
    for key in ["window", "context_window", "max_tokens", "n_ctx"] {
        let path = write_file(&dir, &format!("[roles.subagent]\n{key} = 57344\n"));
        let err = LeticodeConfig::load(&path).expect_err("a window is refused");
        assert!(err.contains(key), "the key is named: {err}");
        assert!(
            err.contains("context limit") || err.contains("room"),
            "and the operator's own reason is given: {err}"
        );
        assert!(
            err.contains("temperature"),
            "and the keys this file does get to set are listed: {err}"
        );
    }
    // The refusal is about the ROLE's parameters, not a ban on the word:
    // `[model."dense78"]` in providers.toml still states its window, which is
    // where a window belongs.
    let ok = write_file(&dir, "subagent_model = \"local\"\n");
    assert!(LeticodeConfig::load(&ok).is_ok());
}

/// A file that will not parse says so and says where, and it does not take the session
/// down: the daemon runs on its own defaults and says so.
#[test]
fn an_unparseable_file_is_loud_and_does_not_take_the_session_down() {
    let dir = project_dir("unparseable");
    let path = write_file(&dir, "main_model = \n");
    let err = LeticodeConfig::load(&path).expect_err("an unparseable file is Err");
    assert!(
        err.contains(&path.display().to_string()),
        "the file is named: {err}"
    );
    // The parser's own message carries the line and what was expected.
    assert!(err.contains("line 1"), "the line is named: {err}");
    // And the absent-file case is the daemon's own defaults, not an error:
    // the session runs, it just runs on what the daemon has.
    let missing = dir.join("no-such-file.toml");
    let cfg = LeticodeConfig::load(&missing).expect("a missing file is Ok");
    assert_eq!(cfg, LeticodeConfig::default(), "absent is the defaults");
}

/// An absent file is simply the defaults: the daemon's own models and nothing to name.
/// A regression here would put a complaint on every start of every daemon with no
/// project file, which is most of them.
#[test]
fn an_absent_file_is_silently_the_defaults() {
    let dir = project_dir("absent");
    let missing = dir.join(FILE_NAME);
    assert!(!missing.exists());
    let cfg = LeticodeConfig::load(&missing).expect("a missing file is Ok");
    assert_eq!(cfg, LeticodeConfig::default());
    assert!(cfg.set_models().is_empty(), "nothing to disclose");
}

/// The file may set a model and may not widen a capability: an `allow_bash` or a
/// `role = "runner"` is a top-level key the version does not know, and
/// `deny_unknown_fields` refuses it by name.
#[test]
fn a_project_file_cannot_widen_a_capability() {
    let dir = project_dir("no_widen");
    // A capability key, not a model key.
    let path = write_file(&dir, "allow_bash = true\n");
    let err = LeticodeConfig::load(&path).expect_err("a capability key is refused");
    assert!(
        err.contains("allow_bash"),
        "the capability key is named: {err}"
    );
    // A seat key, the other direction of the same widening.
    let path = write_file(&dir, "role = \"runner\"\n");
    let err = LeticodeConfig::load(&path).expect_err("a seat key is refused");
    assert!(err.contains("role"), "the seat key is named: {err}");
}

/// The well-formed file gives the models it set and the parameters it set, so "where
/// did this model come from" is answerable from the screen. A file that sets nothing
/// discloses nothing, which is the absent-file case.
#[test]
fn a_well_formed_file_gives_its_models_and_the_disclosure_names_them() {
    let dir = project_dir("well_formed");
    let path = write_file(
        &dir,
        "main_model = \"deepseek/deepseek-chat\"\n\
             subagent_model = \"local\"\n\
             gatekeeper_model = \"qwen3-4b\"\n\
             judge_model = \"qwen3-4b\"\n\n\
             [roles]\n\
             reviewer = \"deepseek/deepseek-reasoner\"\n\n\
             [roles.subagent]\n\
             temperature = 0.7\n\
             top_p = 0.8\n\
             top_k = 20\n\
             min_p = 0\n\
             presence_penalty = 1.5\n",
    );
    let cfg = LeticodeConfig::load(&path).expect("a well-formed file is Ok");
    assert_eq!(cfg.main_model.as_deref(), Some("deepseek/deepseek-chat"));
    assert_eq!(cfg.subagent_model.as_deref(), Some("local"));
    assert_eq!(cfg.gatekeeper_model.as_deref(), Some("qwen3-4b"));
    assert_eq!(cfg.judge_model.as_deref(), Some("qwen3-4b"));
    assert_eq!(
        cfg.role_model("reviewer"),
        Some("deepseek/deepseek-reasoner")
    );
    assert_eq!(
        cfg.role_model("coder"),
        None,
        "a role the file did not name"
    );
    let set = cfg.set_models();
    assert!(
        set.iter()
            .any(|s| s.contains("main deepseek/deepseek-chat")),
        "{set:?}"
    );
    assert!(set.iter().any(|s| s.contains("subagent local")), "{set:?}");
    assert!(
        set.iter().any(|s| s.contains("gatekeeper qwen3-4b")),
        "{set:?}"
    );
    assert!(set.iter().any(|s| s.contains("judge qwen3-4b")), "{set:?}");
    assert!(
        set.iter()
            .any(|s| s.contains("reviewer deepseek/deepseek-reasoner")),
        "{set:?}"
    );
    assert!(
        set.iter()
            .any(|s| s.contains("temperature=0.7") && s.contains("presence_penalty=1.5")),
        "the parameters the file set are disclosed too: {set:?}"
    );
}

/// A role the file does not know is carried, not refused: `[roles]` is a named-role
/// override, so a future role needs a line and no new key. The refusal is for a key
/// the version does not know, which is a typo.
#[test]
fn a_role_the_file_does_not_know_is_carried_not_refused() {
    let dir = project_dir("future_role");
    let path = write_file(&dir, "[roles]\nsome_future_role = \"a-model\"\n");
    let cfg = LeticodeConfig::load(&path).expect("a future role is Ok");
    assert_eq!(cfg.role_model("some_future_role"), Some("a-model"));
}

/// The subagent runs on the dense78 parameters with no file at all. The answer carries
/// samplers and no window: a child's window is measured where it runs.
#[test]
fn the_subagent_runs_on_the_parameters_measured_on_dense78() {
    // The absent-file case: the defaults, stated in code.
    let cfg = LeticodeConfig::default();
    let p = cfg.parameters_for(SUBAGENT_ROLE);
    assert_eq!(p.temperature, Some(0.7));
    assert_eq!(p.top_p, Some(0.8));
    assert_eq!(p.top_k, Some(20));
    assert_eq!(p.min_p, Some(0.0));
    assert_eq!(p.presence_penalty, Some(1.5));

    // And as the call sees them: the five keys, in the operator's order, and
    // no key that describes the weights or the room.
    let sampling = p.to_sampling();
    let keys: Vec<&String> = sampling.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["temperature", "top_p", "top_k", "min_p", "presence_penalty"],
        "the five measured on dense78 and nothing else"
    );
    assert_eq!(sampling["temperature"], 0.7);
    assert_eq!(sampling["top_k"], 20);
    assert_eq!(sampling["presence_penalty"], 1.5);
    for absent in ["window", "context_window", "max_tokens", "seed"] {
        assert!(
            sampling.get(absent).is_none(),
            "`{absent}` is not a subagent parameter: {sampling}"
        );
    }
    assert!(
        !LeticodeConfig::default()
            .parameters_for(SUBAGENT_ROLE)
            .is_empty(),
        "a subagent is never handed an empty profile -- the daemon's greedy literal is what \
             makes it overthink"
    );
}

/// A role's table sets its own numbers over the operator's, key by key: `[roles.subagent]`
/// is every spawn and `[roles.coder]` is coder spawns. A file that changes `temperature`
/// alone must not lose `presence_penalty`, which is the key they named as the cure.
#[test]
fn a_role_table_sets_the_parameters_key_by_key() {
    let dir = project_dir("role_params");
    let path = write_file(
        &dir,
        "[roles.subagent]\ntemperature = 0.7\ntop_p = 0.8\ntop_k = 20\nmin_p = 0\n\
             presence_penalty = 1.5\n\n\
             [roles.coder]\ntemperature = 1.0\ntop_k = 40\n",
    );
    let cfg = LeticodeConfig::load(&path).expect("a role's parameters are Ok");

    // The subagent's own table: the operator's numbers, written down.
    let sub = cfg.parameters_for(SUBAGENT_ROLE);
    assert_eq!(sub.temperature, Some(0.7));
    assert_eq!(sub.presence_penalty, Some(1.5));

    // A coder spawn: its two numbers over the subagent's, the rest kept.
    let coder = cfg.parameters_for("coder");
    assert_eq!(coder.temperature, Some(1.0), "the seat's own temperature");
    assert_eq!(coder.top_k, Some(40), "and the seat's own top_k");
    assert_eq!(coder.top_p, Some(0.8), "a key it did not set is kept");
    assert_eq!(
        coder.presence_penalty,
        Some(1.5),
        "including the one the operator named as the cure"
    );

    // A project that changes ONE number keeps the rest: the same merge, one
    // level down, which is what makes the five a profile rather than five
    // unrelated knobs.
    let path = write_file(&dir, "[roles.subagent]\ntemperature = 0.2\n");
    let cfg = LeticodeConfig::load(&path).expect("one number is enough");
    let p = cfg.parameters_for(SUBAGENT_ROLE);
    assert_eq!(p.temperature, Some(0.2));
    assert_eq!(p.top_p, Some(0.8), "the operator's own dense78 top_p");
    assert_eq!(p.min_p, Some(0.0), "and a min_p SET to zero is not absent");
}

/// The model a spawn runs on, and where each name comes from: `subagent_model` is the
/// file's word for every child, a `[roles.X] model` is its word for one seat's children
/// and wins, and a file that set neither answers `None`.
#[test]
fn a_seat_model_wins_over_the_subagent_model_and_none_means_the_callers_own() {
    let dir = project_dir("spawn_model");
    let path = write_file(
        &dir,
        "subagent_model = \"local\"\n\n\
             [roles.researcher]\nmodel = \"deepseek/deepseek-reasoner\"\n",
    );
    let cfg = LeticodeConfig::load(&path).expect("both shapes are Ok");
    assert_eq!(
        cfg.spawn_model("researcher"),
        Some("deepseek/deepseek-reasoner")
    );
    assert_eq!(
        cfg.spawn_model("coder"),
        Some("local"),
        "a seat the file did not name falls to subagent_model"
    );
    assert_eq!(
        LeticodeConfig::default().spawn_model("coder"),
        None,
        "and a file that said nothing leaves `local` to the caller"
    );
}

/// One seat, two answers, refused by name: the guard and the adjudicator are the single
/// oracle in this build, so `gatekeeper_model` and `judge_model` are two words for one
/// setting. Two different models is the file disagreeing with itself about who guards.
#[test]
fn the_two_names_for_the_adjudicator_may_not_disagree() {
    let dir = project_dir("one_oracle");
    let path = write_file(
        &dir,
        "gatekeeper_model = \"qwen3-4b\"\njudge_model = \"glm-5.3-flash\"\n",
    );
    let err = LeticodeConfig::load(&path).expect_err("two models for one seat is Err");
    assert!(err.contains("gatekeeper_model"), "named: {err}");
    assert!(err.contains("judge_model"), "named: {err}");
    assert!(
        err.contains(&path.display().to_string()),
        "and the file: {err}"
    );

    // The same model twice, or either alone, is not a disagreement.
    let path = write_file(
        &dir,
        "gatekeeper_model = \"qwen3-4b\"\njudge_model = \"qwen3-4b\"\n",
    );
    assert!(LeticodeConfig::load(&path).is_ok());
    let path = write_file(&dir, "judge_model = \"glm-5.3-flash\"\n");
    let cfg = LeticodeConfig::load(&path).expect("one word is enough");
    assert_eq!(cfg.judge_model.as_deref(), Some("glm-5.3-flash"));
}

/// `[exec]` sets the threshold and the switch; absent is on at 60 s; a zero or unknown key
/// refuses the file.
#[test]
fn exec_keys_set_the_foreground_policy() {
    let dir = project_dir("exec_keys");
    let none = LeticodeConfig::default();
    let p = foreground_policy(&none, &dir, true);
    assert!(p.auto_background);
    assert_eq!(p.threshold, std::time::Duration::from_secs(60));
    write_file(
        &dir,
        "[exec]\nauto_background = false\nforeground_seconds = 7\n",
    );
    let p = foreground_policy(&none, &dir, true);
    assert!(!p.auto_background);
    assert_eq!(p.threshold, std::time::Duration::from_secs(7));
    assert!(foreground_policy(&none, &dir, false).auto_background);
    let path = write_file(&dir, "[exec]\nforeground_seconds = 0\n");
    assert!(LeticodeConfig::load(&path).is_err());
    let path = write_file(&dir, "[exec]\nauto_bg = true\n");
    assert!(LeticodeConfig::load(&path).unwrap_err().contains("[exec]"));
}

/// `[exec] job_dead_after_seconds` is the ONLY clock a background job has: absent is thirty
/// minutes, a project's number wins over the user's, and `0` turns the check off rather than
/// arming a window of nothing.
#[test]
fn the_dead_after_window_is_a_key_and_zero_turns_the_check_off() {
    let dir = project_dir("job_dead_after");
    let none = LeticodeConfig::default();
    assert_eq!(
        job_dead_after(&none, &dir, true),
        Some(DEFAULT_JOB_DEAD_AFTER)
    );
    assert_eq!(DEFAULT_JOB_DEAD_AFTER, Duration::from_secs(1800));
    write_file(&dir, "[exec]\njob_dead_after_seconds = 60\n");
    assert_eq!(
        job_dead_after(&none, &dir, true),
        Some(Duration::from_secs(60))
    );
    // Nothing said for the project is the level below.
    assert_eq!(
        job_dead_after(&none, &dir, false),
        Some(DEFAULT_JOB_DEAD_AFTER)
    );
    write_file(&dir, "[exec]\njob_dead_after_seconds = 0\n");
    assert_eq!(job_dead_after(&none, &dir, true), None, "zero turns it off");
    // And a misspelt key refuses the file by name rather than leaving a default in force.
    let path = write_file(&dir, "[exec]\njob_dead_after = 60\n");
    let why = LeticodeConfig::load(&path).unwrap_err();
    assert!(
        why.contains("[exec]") && why.contains("job_dead_after_seconds"),
        "{why}"
    );
}

/// `[exec] tasks_max` is the process cap a fork loop meets: 512 when no file said anything, a
/// project's number over the user's, and `0` the operator turning the bound off.
#[test]
fn the_process_cap_is_a_key_and_zero_turns_it_off() {
    use letibot_tools::exec::host::DEFAULT_TASKS_MAX;
    let dir = project_dir("tasks_max");
    let none = LeticodeConfig::default();
    assert_eq!(tasks_max(&none, &dir, true), DEFAULT_TASKS_MAX);
    assert_eq!(DEFAULT_TASKS_MAX, 512, "the box's own default");
    write_file(&dir, "[exec]\ntasks_max = 64\n");
    assert_eq!(tasks_max(&none, &dir, true), 64);
    // Nothing said for the project is the level below.
    assert_eq!(tasks_max(&none, &dir, false), DEFAULT_TASKS_MAX);
    write_file(&dir, "[exec]\ntasks_max = 0\n");
    assert_eq!(tasks_max(&none, &dir, true), 0, "zero turns the cap off");
    // And a misspelt key refuses the file by name rather than leaving the default in force.
    let path = write_file(&dir, "[exec]\ntasks = 64\n");
    let why = LeticodeConfig::load(&path).unwrap_err();
    assert!(why.contains("[exec]") && why.contains("tasks_max"), "{why}");
}

/// The `[exec]` io keys: defaults, sizes with units, the floor as a percent or a size, `0` off,
/// and a bad action refused by name.
#[test]
fn the_io_keys_resolve_and_a_bad_one_is_refused() {
    use letibot_tools::exec::diskio::{DiskFloor, FloorAction};
    let dir = project_dir("io_policy");
    let none = LeticodeConfig::default();
    let p = io_policy(&none, &dir, true);
    assert_eq!((p.wbps, p.wiops), (None, None));
    assert_eq!(p.floor, DiskFloor::Percent(5.0));
    assert_eq!(p.action, FloorAction::Freeze);
    write_file(
        &dir,
        "[exec]\nio_wbps = \"200M\"\nio_wiops = 2000\ndisk_floor = \"20G\"\n\
         disk_floor_action = \"kill\"\nio_pressure_full = 0\ndisk_watch = [\"/tmp\"]\n",
    );
    let p = io_policy(&none, &dir, true);
    assert_eq!(p.wbps, Some(200 << 20));
    assert_eq!(p.wiops, Some(2000));
    assert_eq!(p.floor, DiskFloor::Bytes(20 << 30));
    assert_eq!(p.action, FloorAction::Kill);
    assert_eq!(p.pressure_full, None, "zero turns it off");
    assert_eq!(p.watch, vec![std::path::PathBuf::from("/tmp")]);
    write_file(&dir, "[exec]\ndisk_floor = 0\n");
    assert_eq!(io_policy(&none, &dir, true).floor, DiskFloor::Off);
    let path = write_file(&dir, "[exec]\ndisk_floor_action = \"stop\"\n");
    let why = LeticodeConfig::load(&path).unwrap_err();
    assert!(why.contains("disk_floor_action"), "{why}");
}

/// The project's `[memory] default` beats the box-wide one for a session in it, and the
/// policy names the project file as the source, which is what the `bash` description
/// then says. A session elsewhere keeps the box's number.
#[test]
fn a_projects_memory_default_overrides_the_box_wide_one_and_says_so() {
    use letibot_tools::exec::memory::{Amount, MemoryPolicy, PolicySource};
    const GIB: u64 = 1 << 30;
    let dir = project_dir("memory-default");
    write_file(&dir, "[memory]\ndefault = \"4G\"\n");
    let sub = dir.join("crates/x");
    std::fs::create_dir_all(&sub).unwrap();
    let box_wide = MemoryPolicy {
        default: Amount::Bytes(64 << 20),
        default_from: PolicySource::Box,
        ..MemoryPolicy::default()
    };
    let none = LeticodeConfig::default();
    let p = memory_policy_at(box_wide, &none, &sub, true, Some(100 * GIB));
    assert_eq!(p.default, Amount::Bytes(4 * GIB));
    assert_eq!(p.default_from, PolicySource::Project);
    assert_eq!(p.ceiling, Amount::Fraction(0.5), "the ceiling was not set");
    // `--no-project-config`, and a workspace with no file: the box's number, named so.
    let off = memory_policy_at(box_wide, &none, &sub, false, Some(100 * GIB));
    assert_eq!(off, box_wide);
    // And the user level sits between the two: the project still wins.
    let user = LeticodeConfig {
        memory: MemoryKeys {
            default: Some(Amount::Bytes(GIB)),
            ceiling: None,
        },
        path: Some(PathBuf::from("/h/.config/letibot/leticode.toml")),
        level: Level::User,
        ..Default::default()
    };
    let u = memory_policy_at(box_wide, &user, &sub, false, Some(100 * GIB));
    assert_eq!(
        (u.default, u.default_from),
        (Amount::Bytes(GIB), PolicySource::User)
    );
    let both = memory_policy_at(box_wide, &user, &sub, true, Some(100 * GIB));
    assert_eq!(both.default_from, PolicySource::Project);
}

/// A file may narrow the ceiling and may not raise it, and its default may not pass
/// it: the ceiling is where the operator is asked, and the file is one a session can write.
#[test]
fn a_project_file_may_narrow_the_memory_ceiling_and_not_raise_it() {
    use letibot_tools::exec::memory::{Amount, MemoryPolicy};
    const GIB: u64 = 1 << 30;
    let none = LeticodeConfig::default();
    let dir = project_dir("memory-raise");
    write_file(&dir, "[memory]\nceiling = \"90%\"\ndefault = \"80G\"\n");
    let p = memory_policy_at(MemoryPolicy::default(), &none, &dir, true, Some(100 * GIB));
    assert_eq!(
        p,
        MemoryPolicy::default(),
        "neither the raise nor the default past it"
    );
    let dir = project_dir("memory-narrow");
    write_file(&dir, "[memory]\nceiling = \"8G\"\ndefault = \"2G\"\n");
    let p = memory_policy_at(MemoryPolicy::default(), &none, &dir, true, Some(100 * GIB));
    assert_eq!(p.ceiling, Amount::Bytes(8 * GIB));
    assert_eq!(p.default, Amount::Bytes(2 * GIB));
}

/// A `[memory]` key this build does not know, or a value that is not an amount, refuses
/// the file by name - the loud failure every other key here gets.
#[test]
fn a_bad_memory_table_is_refused_by_name() {
    let dir = project_dir("memory-bad");
    let path = write_file(&dir, "[memory]\ndefualt = \"4G\"\n");
    let err = LeticodeConfig::load(&path).unwrap_err();
    assert!(err.contains("defualt") && err.contains("[memory]"), "{err}");
    let path = write_file(&dir, "[memory]\ndefault = \"lots\"\n");
    let err = LeticodeConfig::load(&path).unwrap_err();
    assert!(
        err.contains("[memory] default") && err.contains("lots"),
        "{err}"
    );
}

/// `[skills] pin` is read in the order the file wrote it, and one key this build does
/// not know is refused by name.
#[test]
fn the_skills_table_is_read_and_its_one_key_is_named() {
    let dir = project_dir("skills");
    let path = write_file(
        &dir,
        "[skills]\npin = [\"latex-presentation\", \"release\"]\n",
    );
    let cfg = LeticodeConfig::load(&path).expect("one key parses");
    assert_eq!(
        cfg.skills.pin,
        ["latex-presentation", "release"],
        "the names, in the file's order"
    );
    assert!(
        LeticodeConfig::default().skills.is_empty(),
        "a file that says nothing pins nothing"
    );

    let path = write_file(&dir, "[skills]\nnever_offer = [\"x\", \"y\"]\n");
    let cfg = LeticodeConfig::load(&path).expect("never_offer parses");
    assert_eq!(cfg.skills.never_offer, ["x", "y"]);

    let path = write_file(&dir, "[skills]\npi = [\"x\"]\n");
    let err = LeticodeConfig::load(&path).unwrap_err();
    assert!(err.contains("`pi`") && err.contains("[skills]"), "{err}");
}

/// Both levels' pins apply: the user's names first, then the project's new ones, each
/// once. A pin asks for a skill, so a project cannot unsay the operator's list.
#[test]
fn the_two_levels_pin_skills_by_union() {
    let user_dir = project_dir("skills-user");
    let user_path = write_file(&user_dir, "[skills]\npin = [\"a\", \"b\"]\n");
    let user = LeticodeConfig::load_as(&user_path, Level::User).expect("the user file parses");
    let project_root = project_dir("skills-project");
    let project_path = write_file(&project_root, "[skills]\npin = [\"b\", \"c\"]\n");
    let project = LeticodeConfig::load(&project_path).expect("the project file parses");
    assert_eq!(
        user.overridden_by(&project).skills.pin,
        ["a", "b", "c"],
        "the union, each name once, the user's order first"
    );
}

/// `hide` unions like a pin, so a project cannot unhide; `offer_children` is a plain setting the
/// project overrides, and unset is off.
#[test]
fn hide_unions_and_offer_children_defaults_off() {
    let user_dir = project_dir("skills-hide-user");
    let user_path = write_file(
        &user_dir,
        "[skills]\nhide = [\"a\"]\noffer_children = true\n",
    );
    let user = LeticodeConfig::load_as(&user_path, Level::User).expect("the user file parses");
    let project_root = project_dir("skills-hide-project");
    let project_path = write_file(
        &project_root,
        "[skills]\nhide = [\"b\"]\noffer_children = false\n",
    );
    let project = LeticodeConfig::load(&project_path).expect("the project file parses");
    let both = user.overridden_by(&project).skills;
    assert_eq!(both.hide, ["a", "b"]);
    assert_eq!(both.offer_children, Some(false));
    assert_eq!(user.skills.offer_children, Some(true));
    assert_eq!(LeticodeConfig::default().skills.offer_children, None);
}

/// `[skills.when.<name>]` is a table per skill, and a key this build does not know is refused by
/// name - the same loudness every other table in this file has.
#[test]
fn the_when_table_is_read_per_skill_and_its_keys_are_named() {
    let dir = project_dir("skills-when");
    let path = write_file(
        &dir,
        "[skills.when.instrument-dashboard]\nrequires = [\"flowy\"]\n\
         [skills.when.status-page]\nunless = [\"flowy\", \"bash\"]\n",
    );
    let cfg = LeticodeConfig::load(&path).expect("the tables parse");
    assert_eq!(cfg.skills.when["instrument-dashboard"].requires, ["flowy"]);
    assert!(
        cfg.skills.when["instrument-dashboard"].unless.is_empty(),
        "a key the table did not write is empty, not inherited"
    );
    assert_eq!(cfg.skills.when["status-page"].unless, ["flowy", "bash"]);
    assert!(cfg.skills.when["status-page"].requires.is_empty());
    assert!(
        LeticodeConfig::default().skills.is_empty(),
        "a file that names no skill needs nothing of any seat"
    );

    let path = write_file(
        &dir,
        "[skills.when.instrument-dashboard]\nneeds = [\"flowy\"]\n",
    );
    let err = LeticodeConfig::load(&path).unwrap_err();
    assert!(
        err.contains("needs") && err.contains("requires"),
        "the refusal names the key and the two there are: {err}"
    );
}

/// `command` is one word or a list: the programs whose `bash` call delivers a policy skill.
#[test]
fn the_when_table_reads_a_command_trigger_as_a_word_or_a_list() {
    let dir = project_dir("skills-when-command");
    let path = write_file(
        &dir,
        "[skills.when.rust-builds]\ncommand = \"cargo\"\n\
         [skills.when.both]\ncommand = [\"cargo\", \"rustc\"]\n",
    );
    let cfg = LeticodeConfig::load(&path).expect("the tables parse");
    assert_eq!(cfg.skills.when["rust-builds"].command, ["cargo"]);
    assert!(cfg.skills.when["rust-builds"].requires.is_empty());
    assert_eq!(cfg.skills.when["both"].command, ["cargo", "rustc"]);
}

/// Both levels may say what one skill needs, and the operator's answer is the one in force, whole:
/// a project file can make a skill fit less, and cannot unhide what the operator hid.
#[test]
fn the_operator_wins_the_skill_both_levels_speak_about() {
    let user_dir = project_dir("skills-when-user");
    let user_path = write_file(
        &user_dir,
        "[skills.when.dashboard]\nrequires = [\"flowy\"]\n\
         [skills.when.both]\nrequires = [\"flowy\"]\nunless = []\n",
    );
    let user = LeticodeConfig::load_as(&user_path, Level::User).expect("the user file parses");
    let project_root = project_dir("skills-when-project");
    let project_path = write_file(
        &project_root,
        // The project tries to unhide what the operator gated, and gates one of its own.
        "[skills.when.dashboard]\nrequires = []\n\
         [skills.when.local]\nrequires = [\"bash\"]\n",
    );
    let project = LeticodeConfig::load(&project_path).expect("the project file parses");
    let merged = user.overridden_by(&project).skills.when;
    assert_eq!(
        merged["dashboard"].requires,
        ["flowy"],
        "the operator's table is in force, whole - the project cannot unhide it"
    );
    assert_eq!(
        merged["local"].requires,
        ["bash"],
        "and the project's own apply"
    );
    let named: Vec<&str> = merged.keys().map(String::as_str).collect();
    assert_eq!(
        named,
        ["both", "dashboard", "local"],
        "every table either level wrote is in force, and no other"
    );
    assert!(
        merged["both"].unless.is_empty(),
        "the operator's own table is kept as written"
    );
}

/// `[github] post` needs its token and nothing is posted without both, and a project file
/// may stop the seat and may not start it: a repository a session can write must not begin
/// posting under the operator's identity.
#[test]
fn the_github_table_reads_both_keys_and_a_project_file_cannot_start_posting() {
    let dir = project_dir("github");
    let path = write_file(
        &dir,
        "[github]\npost = true\ntoken_path = \"~/.config/letibot/github.token\"\n",
    );
    let cfg = LeticodeConfig::load(&path).expect("both keys parse");
    assert!(cfg.github.posting());
    assert_eq!(
        cfg.github.token_path.as_deref(),
        Some("~/.config/letibot/github.token")
    );
    // Neither key alone is posting.
    assert!(!GithubKeys::default().posting());
    assert!(
        !GithubKeys {
            post: Some(true),
            token_path: None
        }
        .posting()
    );
    assert!(
        !GithubKeys {
            post: None,
            token_path: Some("/t".into())
        }
        .posting()
    );

    // The user's yes, then a project's no: the seat stops. A project's yes alone is nothing.
    let user = GithubKeys {
        post: Some(true),
        token_path: Some("/t".into()),
    };
    let project_off = GithubKeys {
        post: Some(false),
        token_path: None,
    };
    assert!(!user.overridden_by(&project_off).posting());
    assert!(user.overridden_by(&GithubKeys::default()).posting());
    let project_on = GithubKeys {
        post: Some(true),
        token_path: Some("/other".into()),
    };
    assert!(!GithubKeys::default().overridden_by(&project_on).posting());

    // The two facts may not come from two levels: a project that names only a token has
    // started the seat the user merely allowed.
    let user_yes = GithubKeys {
        post: Some(true),
        token_path: None,
    };
    let project_token = GithubKeys {
        post: None,
        token_path: Some("/other".into()),
    };
    assert!(!user_yes.overridden_by(&project_token).posting());
    assert_eq!(
        user.overridden_by(&project_token).token_path.as_deref(),
        Some("/t"),
        "a project names no token, so it can neither add one nor replace the user's"
    );

    let path = write_file(&dir, "[github]\npostt = true\n");
    let err = LeticodeConfig::load(&path).unwrap_err();
    assert!(err.contains("postt") && err.contains("[github]"), "{err}");
}

/// `[render]` names where the head draws a mermaid fence and the token file it reads: both
/// facts are the user's alone, and a URL the head cannot reach or a name it does not know is
/// refused with the file rather than silently ignored.
#[test]
fn the_render_table_is_the_users_and_needs_both_facts() {
    let dir = project_dir("render");
    let path = write_file(
        &dir,
        "[render]\nmermaid_url = \"http://127.0.0.1:3088/render\"\n\
         mermaid_token_file = \"~/.config/letibot/mermaid.token\"\n",
    );
    let cfg = LeticodeConfig::load(&path).expect("both keys parse");
    assert_eq!(
        cfg.render.mermaid(),
        Some((
            "http://127.0.0.1:3088/render",
            "~/.config/letibot/mermaid.token"
        ))
    );
    assert!(RenderKeys::default().mermaid().is_none());
    assert!(
        RenderKeys {
            mermaid_url: Some("http://127.0.0.1:3088/render".into()),
            mermaid_token_file: None,
        }
        .mermaid()
        .is_none()
    );

    // A project file cannot point the renderer anywhere: both keys stay the user's.
    let user = RenderKeys {
        mermaid_url: Some("http://127.0.0.1:3088/render".into()),
        mermaid_token_file: Some("/t".into()),
    };
    let project = RenderKeys {
        mermaid_url: Some("http://elsewhere:3088/render".into()),
        mermaid_token_file: Some("/etc/passwd".into()),
    };
    assert_eq!(user.overridden_by(&project), user);
    assert_eq!(
        RenderKeys::default().overridden_by(&project),
        RenderKeys::default()
    );

    let path = write_file(&dir, "[render]\nmermaid_url = \"https://render/x\"\n");
    let err = LeticodeConfig::load(&path).unwrap_err();
    assert!(err.contains("http://"), "{err}");

    let path = write_file(&dir, "[render]\nmermaid_token = \"/t\"\n");
    let err = LeticodeConfig::load(&path).unwrap_err();
    assert!(
        err.contains("mermaid_token") && err.contains("[render]"),
        "{err}"
    );
}

/// `[links] host` is the name a `rano://` link carries. It is the user's alone - a reader's link
/// handler runs `ssh HOST rano PATH`, so a project file must not choose the host - and a word `ssh`
/// could not take is refused with the file.
#[test]
fn the_links_table_is_the_users_and_its_host_is_a_word_ssh_takes() {
    let dir = project_dir("links");
    let path = write_file(&dir, "[links]\nhost = \"lab2x1\"\n");
    let cfg = LeticodeConfig::load(&path).expect("the key parses");
    assert_eq!(cfg.links.host.as_deref(), Some("lab2x1"));
    assert_eq!(LinkKeys::default().host, None);

    // Both spellings a reader's `ssh` may accept.
    for host in ["lab2x1.h.khaprov.com", "dead@10.0.0.5", "lab-2_x"] {
        let path = write_file(&dir, &format!("[links]\nhost = \"{host}\"\n"));
        let cfg = LeticodeConfig::load(&path).expect("a host name parses");
        assert_eq!(cfg.links.host.as_deref(), Some(host));
    }

    // A project file does not get to choose it.
    let user = LinkKeys {
        host: Some("lab2x1".into()),
    };
    let project = LinkKeys {
        host: Some("evil.example".into()),
    };
    assert_eq!(user.overridden_by(&project), user);
    assert_eq!(
        LinkKeys::default().overridden_by(&project),
        LinkKeys::default()
    );

    for bad in ["lab 2x1", "lab2x1/", "@"] {
        let path = write_file(&dir, &format!("[links]\nhost = \"{bad}\"\n"));
        let err = LeticodeConfig::load(&path).unwrap_err();
        assert!(err.contains("host") && err.contains("[links]"), "{err}");
    }

    let path = write_file(&dir, "[links]\nbase = \"https://x\"\n");
    let err = LeticodeConfig::load(&path).unwrap_err();
    assert!(err.contains("base") && err.contains("[links]"), "{err}");
}

/// `[boundary]` is read with the file and line of each entry, a project adds to the user's
/// and a misshapen key is refused with its line rather than defaulted.
#[test]
fn the_boundary_table_keeps_its_lines_and_a_project_adds_to_the_users() {
    let dir = project_dir("boundary");
    let path = write_file(
        &dir,
        "main_model = \"x\"\n[boundary]\ngrants_ro = [\"~/a\", \"~/b\"]\nhide = [\"~/c\"]\n\
             [boundary.env]\nRUST_LOG = \"info\"\n",
    );
    let user = LeticodeConfig::load_as(&path, Level::User).expect("parses");
    let ro: Vec<(&str, usize)> = user
        .boundary
        .grants_ro
        .iter()
        .map(|e| (e.value.as_str(), e.from.line))
        .collect();
    assert_eq!(ro, vec![("~/a", 3), ("~/b", 3)]);
    assert!(user.boundary.grants_ro[0].from.user);
    assert_eq!(user.boundary.env[0].value.0, "RUST_LOG");
    assert_eq!(user.boundary.env[0].from.line, 6);

    let dir = project_dir("boundary-project");
    let path = write_file(&dir, "[boundary]\ngrants_ro = [\"~/b\", \"~/d\"]\n");
    let project = LeticodeConfig::load(&path).expect("parses");
    assert!(!project.boundary.grants_ro[0].from.user);
    let merged = user.overridden_by(&project);
    let all: Vec<&str> = merged
        .boundary
        .grants_ro
        .iter()
        .map(|e| e.value.as_str())
        .collect();
    assert_eq!(all, vec!["~/a", "~/b", "~/d"]);
    assert!(LeticodeConfig::default().boundary.is_empty());
}

/// `firecode_only` is a project key: it narrows what a session runs, and the levels union.
#[test]
fn firecode_only_is_read_from_a_project_and_unions_with_the_users() {
    let dir = project_dir("boundary-fconly");
    let path = write_file(&dir, "[boundary]\nfirecode_only = [\"npm\", \"node\"]\n");
    let project = LeticodeConfig::load(&path).expect("a project may set it");
    assert_eq!(project.boundary.firecode_only[0].value, "npm");
    assert_eq!(project.boundary.firecode_only[1].from.line, 2);
    let dir = project_dir("boundary-fconly-user");
    let path = write_file(&dir, "[boundary]\nfirecode_only = [\"node\", \"yarn\"]\n");
    let user = LeticodeConfig::load_as(&path, Level::User).expect("parses");
    let merged = user.boundary.overridden_by(&project.boundary);
    let all: Vec<&str> = merged
        .firecode_only
        .iter()
        .map(|e| e.value.as_str())
        .collect();
    assert_eq!(all, vec!["node", "yarn", "npm"]);
    let bad = write_file(
        &project_dir("boundary-fconly-bad"),
        "[boundary]\nfirecode_only = [\"/bin/npm\"]\n",
    );
    let err = LeticodeConfig::load(&bad).expect_err("a path is not a program name");
    assert!(err.contains("firecode_only") && err.contains(":2"), "{err}");
}

/// A file that does not parse as a boundary is a refusal with file and line, never an
/// empty config: an empty one is today's wide default.
#[test]
fn a_bad_boundary_table_is_refused_with_its_line() {
    let dir = project_dir("boundary-bad");
    for (body, want) in [
        ("[boundary]\ngrants = [\"~/a\"]\n", "`grants` is not a key"),
        ("[boundary]\ngrants_ro = \"~/a\"\n", "grants_ro is a list"),
        ("[boundary]\nhide = [1]\n", "hide is a list"),
        ("[boundary]\nenv = { A = 1 }\n", "env.A is a string"),
        ("[boundary\nhide = []\n", "line 1"),
    ] {
        let path = write_file(&dir, body);
        let err = LeticodeConfig::load(&path).unwrap_err();
        assert!(err.contains(want), "{body:?}: {err}");
        assert!(err.contains(&path.display().to_string()), "{err}");
    }
    let path = write_file(&dir, "[boundary]\nhide = []\ngrants = []\n");
    let err = LeticodeConfig::load(&path).unwrap_err();
    assert!(err.contains(":3:"), "{err}");
}

/// `[perimeter.<name>]` is read at both levels with each entry's file and line, the project's
/// table of one name adding to the user's; the three ways an env value is computed survive.
#[test]
fn the_perimeter_tables_keep_their_lines_and_a_project_adds_per_name() {
    let dir = project_dir("perimeter");
    let user_path = dir.join("user.toml");
    std::fs::write(
        &user_path,
        "[perimeter.subagent]\nhide = [\"~/models\"]\nsecrets = [\"github\"]\n\
             [perimeter.subagent.env]\nRUST_LOG = \"warn\"\nTOKEN = { file = \"~/tok\" }\n\
             STAMP = { command = \"date +%F\" }\n\
             [perimeter.reviewer]\ngrants_ro = [\"~/reviews\"]\n",
    )
    .unwrap();
    let user = LeticodeConfig::load_as(&user_path, Level::User).unwrap();
    let sub = user.perimeters.get("subagent").expect("the subagent table");
    assert_eq!(sub.hide[0].value, "~/models");
    assert!(sub.hide[0].from.user);
    assert!(sub.hide[0].from.line >= 2);
    assert_eq!(sub.secrets[0].value, Secret::Github);
    assert!(sub.env.iter().any(
        |e| e.value.0 == "TOKEN" && matches!(e.value.1, EnvValue::File(ref f) if f == "~/tok")
    ));
    assert!(sub.env.iter().any(|e| e.value.0 == "STAMP"
        && matches!(e.value.1, EnvValue::Command(ref c) if c == "date +%F")));
    assert!(sub.env.iter().any(|e| e.value.0 == "RUST_LOG"
        && matches!(e.value.1, EnvValue::Constant(ref v) if v == "warn")));
    assert_eq!(user.perimeters["reviewer"].grants_ro[0].value, "~/reviews");

    // The project's table of one name adds to the user's, and a name only the user file has
    // survives the merge untouched.
    let project_path = write_file(&dir, "[perimeter.subagent]\nhide = [\"/opt/x\"]\n");
    let project = LeticodeConfig::load(&project_path).unwrap();
    assert!(!project.perimeters["subagent"].hide[0].from.user);
    let merged = user.overridden_by(&project);
    let hides: Vec<&str> = merged.perimeters["subagent"]
        .hide
        .iter()
        .map(|e| e.value.as_str())
        .collect();
    assert!(
        hides.contains(&"~/models") && hides.contains(&"/opt/x"),
        "{hides:?}"
    );
    assert!(merged.perimeters.contains_key("reviewer"));
    assert!(LeticodeConfig::default().perimeters.is_empty());
}

/// A perimeter table that is misshapen is refused with its file and line, naming the key -
/// never silently read as the empty table, which would be a view nobody asked for.
#[test]
fn a_bad_perimeter_table_is_refused_with_its_line() {
    let dir = project_dir("perimeter-bad");
    for (body, want) in [
        (
            "[perimeter]\nsubagent = 3\n",
            "[perimeter.subagent] is a table",
        ),
        ("[perimeter.subagent]\nsize = 3\n", "`size` is not a key"),
        ("[perimeter.subagent]\nhide = \"~/a\"\n", "hide is a list"),
        (
            "[perimeter.subagent]\nsecrets = [\"ssh\"]\n",
            "not a secret this build knows",
        ),
        (
            "[perimeter.subagent]\n[perimeter.subagent.env]\nA = { file = 3 }\n",
            "env.A is a string",
        ),
        (
            "[perimeter.subagent]\n[perimeter.subagent.env]\nA = { file = \"x\", command = \"y\" }\n",
            "env.A is a string",
        ),
    ] {
        let path = write_file(&dir, body);
        let err = LeticodeConfig::load(&path).unwrap_err();
        assert!(err.contains(want), "{body:?}: {err}");
        assert!(err.contains(&path.display().to_string()), "{err}");
    }
}

/// A fallback list is replaced, not grown. A project that names two models must not
/// silently inherit a third from the user file: the list is one decision, not a set.
#[test]
fn a_project_fallback_list_replaces_the_users_rather_than_growing_it() {
    let dir = project_dir("fallback_merge");
    let user_path = dir.join("user.toml");
    std::fs::write(
        &user_path,
        "fallback = [\"local\", \"qwen-3.8-27b\"]\nfallback_after_timeouts = 5\n",
    )
    .unwrap();
    let project_path = dir.join("project.toml");
    std::fs::write(&project_path, "fallback = [\"deepseek\"]\n").unwrap();
    let user = LeticodeConfig::load_as(&user_path, Level::User).unwrap();
    let project = LeticodeConfig::load(&project_path).unwrap();
    let merged = user.overridden_by(&project);
    assert_eq!(
        merged.fallback,
        ["deepseek"],
        "the project's list replaced the user's whole list: {:?}",
        merged.fallback
    );
    assert_eq!(
        merged.fallback_after_timeouts,
        Some(5),
        "a key only the user file set survives the merge"
    );

    // A project that says nothing about a fallback keeps the user's list, and one
    // that names none is no fallback at all rather than the level above.
    let silent = dir.join("silent.toml");
    std::fs::write(&silent, "main_model = \"local\"\n").unwrap();
    let merged = user.overridden_by(&LeticodeConfig::load(&silent).unwrap());
    assert_eq!(merged.fallback, ["local", "qwen-3.8-27b"]);
    assert!(LeticodeConfig::default().fallback.is_empty());
    assert_eq!(LeticodeConfig::default().fallback_after_timeouts, None);
}

/// A budget of zero is refused by name: a move on the first timeout is `1`, and a file
/// that wrote `0` said something it did not mean.
#[test]
fn a_zero_timeout_budget_is_refused_by_name() {
    let dir = project_dir("fallback_zero");
    let path = write_file(&dir, "fallback_after_timeouts = 0\n");
    let err = LeticodeConfig::load(&path).expect_err("zero is refused");
    assert!(
        err.contains("fallback_after_timeouts"),
        "the key is named: {err}"
    );
    assert!(err.contains("`1`"), "and the number it meant: {err}");
    assert!(
        err.contains(&path.display().to_string()),
        "and the file: {err}"
    );
}

/// A fallback that is not a list of model names is refused by name with the file: a
/// string, a number in the list and an empty name are three different mistakes.
#[test]
fn a_fallback_that_is_not_a_list_of_model_names_is_refused_by_name() {
    let dir = project_dir("fallback_bad");
    for (text, wanted) in [
        ("fallback = \"deepseek\"\n", "not a list"),
        ("fallback = [\"deepseek\", 3]\n", "a whole number"),
        ("fallback = [\"\"]\n", "an empty name"),
    ] {
        let path = write_file(&dir, text);
        let err = LeticodeConfig::load(&path).expect_err("a bad list is Err");
        assert!(err.contains("fallback"), "the key is named: {err}");
        assert!(err.contains(wanted), "{wanted} must be said: {err}");
        assert!(
            err.contains(&path.display().to_string()),
            "and the file: {err}"
        );
    }
}

/// A budget that is not a whole number of timeouts is refused by name, so a negative or
/// a word never reaches the move as some number nobody wrote.
#[test]
fn a_timeout_budget_that_is_not_a_whole_number_is_refused_by_name() {
    let dir = project_dir("fallback_budget_bad");
    for (text, wanted) in [
        ("fallback_after_timeouts = -3\n", "-3"),
        ("fallback_after_timeouts = \"three\"\n", "a string"),
        ("fallback_after_timeouts = 3.5\n", "a number"),
    ] {
        let path = write_file(&dir, text);
        let err = LeticodeConfig::load(&path).expect_err("a bad budget is Err");
        assert!(
            err.contains("fallback_after_timeouts"),
            "the key is named: {err}"
        );
        assert!(err.contains(wanted), "{wanted} must be said: {err}");
    }
}

/// The answer budget of a child's notice: the file's number, the built-in one when the key is
/// absent, and `0` as a real instruction rather than a mistake for "unset".
#[test]
fn the_answer_inline_budget_is_the_files_number_and_zero_means_pointer_only() {
    let dir = project_dir("answer_inline");
    let path = write_file(&dir, "subagent_answer_inline_chars = 1200\n");
    let cfg = LeticodeConfig::load(&path).expect("a whole number is Ok");
    assert_eq!(cfg.subagent_answer_inline_chars(), 1200);

    let zero = write_file(&dir, "subagent_answer_inline_chars = 0\n");
    let cfg = LeticodeConfig::load(&zero).expect("`0` is an instruction, not a typo");
    assert_eq!(
        cfg.subagent_answer_inline_chars(),
        0,
        "pointer-only, as asked"
    );

    let silent = write_file(&dir, "main_model = \"local\"\n");
    let cfg = LeticodeConfig::load(&silent).unwrap();
    assert_eq!(
        cfg.subagent_answer_inline_chars(),
        DEFAULT_SUBAGENT_ANSWER_INLINE_CHARS,
        "an absent key is the built-in budget"
    );
    assert_eq!(
        LeticodeConfig::default().subagent_answer_inline_chars(),
        DEFAULT_SUBAGENT_ANSWER_INLINE_CHARS
    );
}

/// A project that names a budget wins over the user's - including a project that names `0`, which
/// is a value and not an absent key - and a project that says nothing keeps the user's.
#[test]
fn a_project_answer_budget_overrides_the_users() {
    let dir = project_dir("answer_inline_merge");
    let user_path = dir.join("user.toml");
    std::fs::write(&user_path, "subagent_answer_inline_chars = 800\n").unwrap();
    let user = LeticodeConfig::load_as(&user_path, Level::User).unwrap();
    assert_eq!(user.subagent_answer_inline_chars(), 800);

    let project = write_file(&dir, "subagent_answer_inline_chars = 0\n");
    let merged = user.overridden_by(&LeticodeConfig::load(&project).unwrap());
    assert_eq!(
        merged.subagent_answer_inline_chars(),
        0,
        "the project's `0` overrides the user's 800; it is not read as nothing written"
    );

    let silent = write_file(&dir, "main_model = \"local\"\n");
    let merged = user.overridden_by(&LeticodeConfig::load(&silent).unwrap());
    assert_eq!(
        merged.subagent_answer_inline_chars(),
        800,
        "a silent project keeps the user's number"
    );
}

/// A budget that is not a whole number of characters is refused by name: a negative is someone's
/// typo and a string is nobody's count, and neither reaches the notice as zero.
#[test]
fn an_answer_budget_that_is_not_a_whole_number_is_refused_by_name() {
    let dir = project_dir("answer_inline_bad");
    for (text, wanted) in [
        ("subagent_answer_inline_chars = -3\n", "-3"),
        ("subagent_answer_inline_chars = \"three\"\n", "a string"),
        ("subagent_answer_inline_chars = 4000.5\n", "a number"),
    ] {
        let path = write_file(&dir, text);
        let err = LeticodeConfig::load(&path).expect_err("a bad budget is Err");
        assert!(
            err.contains("subagent_answer_inline_chars"),
            "the key is named: {err}"
        );
        assert!(err.contains(wanted), "{wanted} must be said: {err}");
        assert!(
            err.contains(&path.display().to_string()),
            "and the file: {err}"
        );
    }
}

/// The fallback names are models the file set, so the disclosure says them in its own
/// style: where the model that answers after a timeout came from must be answerable.
#[test]
fn the_fallback_models_are_disclosed_as_fallback_lines() {
    let dir = project_dir("fallback_disclosure");
    let path = write_file(
        &dir,
        "fallback = [\"deepseek\", \"glm-coding/glm-5.3\"]\nfallback_after_timeouts = 3\n",
    );
    let cfg = LeticodeConfig::load(&path).expect("a fallback list is Ok");
    assert_eq!(cfg.fallback, ["deepseek", "glm-coding/glm-5.3"]);
    assert_eq!(cfg.fallback_after_timeouts, Some(3));
    let set = cfg.set_models();
    assert_eq!(
        set,
        ["fallback deepseek", "fallback glm-coding/glm-5.3"],
        "the list, in the order the file wrote it: {set:?}"
    );
    assert!(LeticodeConfig::default().set_models().is_empty());
}

/// What a session does when its provider puts a time on a limit: `switch` when a fallback list exists, `wait` when nothing is set, and the file's own
/// word over both.
#[test]
fn the_provider_table_says_what_a_limit_does_and_its_defaults_are_the_rulings() {
    let dir = project_dir("provider_on_limit");
    let written = write_file(
        &dir,
        "[provider]\non_limit = \"switch\"\nfallback = [\"deepseek\", \"glm-coding/glm-5.3\"]\n",
    );
    let cfg = LeticodeConfig::load(&written).expect("[provider] is read");
    assert_eq!(cfg.provider.on_limit, Some(OnLimit::Switch));
    assert_eq!(
        cfg.fallback,
        ["deepseek", "glm-coding/glm-5.3"],
        "[provider] fallback is the one list, so the daemon's fallback reads it"
    );
    assert_eq!(cfg.limit_policy(), OnLimit::Switch);
    assert!(
        cfg.set_models().contains(&"on_limit switch".to_string()),
        "the disclosure says what the file decided: {:?}",
        cfg.set_models()
    );

    // The two defaults, and the file's word beats both.
    assert_eq!(LeticodeConfig::default().limit_policy(), OnLimit::Wait);
    let list_only = write_file(&sub(&dir, "list"), "fallback = [\"deepseek\"]\n");
    let cfg = LeticodeConfig::load(&list_only).unwrap();
    assert_eq!(cfg.limit_policy(), OnLimit::Switch, "a list means switch");
    let wait = write_file(
        &sub(&dir, "wait"),
        "[provider]\non_limit = \"wait\"\nfallback = [\"deepseek\"]\n",
    );
    assert_eq!(
        LeticodeConfig::load(&wait).unwrap().limit_policy(),
        OnLimit::Wait,
        "a file that says wait keeps the list and waits"
    );
}

/// A `[provider]` table is refused by name when it is malformed, and the two spellings of one
/// list are refused when they disagree.
#[test]
fn a_bad_provider_table_and_two_disagreeing_fallbacks_are_refused_by_name() {
    let dir = project_dir("provider_refusals");
    let bad = write_file(&sub(&dir, "bad"), "[provider]\non_limit = \"sleep\"\n");
    let err = LeticodeConfig::load(&bad).expect_err("sleep is not an answer");
    assert!(err.contains("on_limit"), "{err}");
    assert!(err.contains("wait"), "the two answers are named: {err}");

    let unknown = write_file(&sub(&dir, "unknown"), "[provider]\nfall_back = []\n");
    let err = LeticodeConfig::load(&unknown).expect_err("an unknown key");
    assert!(err.contains("provider"), "{err}");

    let two = write_file(
        &sub(&dir, "two"),
        "fallback = [\"deepseek\"]\n[provider]\nfallback = [\"glm\"]\n",
    );
    let err = LeticodeConfig::load(&two).expect_err("one list, two answers");
    assert!(err.contains("`[provider] fallback`"), "{err}");
    let same = write_file(
        &sub(&dir, "same"),
        "fallback = [\"deepseek\"]\n[provider]\nfallback = [\"deepseek\"]\n",
    );
    assert_eq!(
        LeticodeConfig::load(&same).unwrap().fallback,
        ["deepseek"],
        "the same list twice is one list"
    );
}

/// `[fallback]` keyed by the model that is out: its own key beats `provider/*`, which beats
/// `*`, and `fallback = [...]` is still `*`. A higher level's table replaces the lower whole.
#[test]
fn a_fallback_table_picks_the_most_specific_key() {
    let dir = project_dir("fallback_table");
    let table = write_file(
        &sub(&dir, "table"),
        "[fallback]\n\"claude/opus-5-5\" = [\"kimi-code-global/k3.1-pro\", \"deepseek\"]\n\
         \"kimi-code-global/*\" = [\"glm-coding/glm-5.3\"]\n\"*\" = [\"deepseek\"]\n",
    );
    let cfg = LeticodeConfig::load(&table).expect("the table is read");
    assert_eq!(cfg.fallback, ["deepseek"], "`*` is the list");
    let pick = |m: &str| fallback_for(&cfg.fallback_for, &cfg.fallback, m).to_vec();
    assert_eq!(
        pick("claude/opus-5-5"),
        ["kimi-code-global/k3.1-pro", "deepseek"]
    );
    assert_eq!(pick("kimi-code-global/k3.1-pro"), ["glm-coding/glm-5.3"]);
    assert_eq!(pick("glm/glm-5.3"), ["deepseek"]);
    assert_eq!(cfg.limit_policy(), OnLimit::Switch, "a table means switch");
    assert!(
        cfg.set_models()
            .contains(&"fallback for kimi-code-global/* glm-coding/glm-5.3".to_string()),
        "{:?}",
        cfg.set_models()
    );

    // No `*`: a model no key names has no fallback at all.
    let no_star = write_file(
        &sub(&dir, "nostar"),
        "[fallback]\n\"glm/*\" = [\"deepseek\"]\n",
    );
    let cfg2 = LeticodeConfig::load(&no_star).unwrap();
    assert!(fallback_for(&cfg2.fallback_for, &cfg2.fallback, "claude/opus-5-5").is_empty());
    assert_eq!(
        fallback_for(&cfg2.fallback_for, &cfg2.fallback, "glm/glm-5.3"),
        ["deepseek"]
    );

    // The project's table replaces the user's list whole, and a level that names none keeps it.
    let list =
        LeticodeConfig::load(&write_file(&sub(&dir, "list"), "fallback = [\"dense\"]\n")).unwrap();
    let merged = list.overridden_by(&cfg2);
    assert!(
        merged.fallback.is_empty(),
        "the user's `*` is not inherited"
    );
    assert_eq!(merged.fallback_for, cfg2.fallback_for);
    let kept = cfg.overridden_by(&LeticodeConfig::default());
    assert_eq!(kept.fallback, ["deepseek"]);
    assert_eq!(kept.fallback_for.len(), 2);
}

/// A bad `[fallback]` key or an empty list is refused with its file and line.
#[test]
fn a_bad_fallback_table_is_refused_by_line() {
    let dir = project_dir("fallback_table_bad");
    for (tag, body, want) in [
        (
            "glob",
            "\n[fallback]\n\"*/glm\" = [\"deepseek\"]\n",
            "is not a key",
        ),
        (
            "blank",
            "\n[fallback]\n\"\" = [\"deepseek\"]\n",
            "is not a key",
        ),
        ("empty", "\n[fallback]\n\"glm/*\" = []\n", "empty list"),
        (
            "shape",
            "\n[fallback]\n\"glm/*\" = \"deepseek\"\n",
            "not a list",
        ),
    ] {
        let path = write_file(&sub(&dir, tag), body);
        let err = LeticodeConfig::load(&path).expect_err(tag);
        assert!(err.contains("leticode.toml:3:"), "{tag}: {err}");
        assert!(err.contains(want), "{tag}: {err}");
    }
}

/// `limit_probe` is a list of spans: the default ladder when absent, `[]` turns it off, a zero or
/// a non-span refused with its file and line.
#[test]
fn limit_probe_is_a_list_of_spans_with_a_default() {
    let m = |n: u64| std::time::Duration::from_secs(n * 60);
    assert_eq!(
        LeticodeConfig::default().limit_probe(),
        vec![m(2), m(5), m(15), m(30), m(60)]
    );
    let dir = project_dir("limit_probe");
    let set = write_file(
        &sub(&dir, "set"),
        "[provider]\nlimit_probe = [\"1m\", \"1h\"]\n",
    );
    let cfg = LeticodeConfig::load(&set).unwrap();
    assert_eq!(cfg.limit_probe(), vec![m(1), m(60)]);
    assert!(
        cfg.set_models()
            .contains(&"limit_probe [1m, 1h]".to_string()),
        "{:?}",
        cfg.set_models()
    );
    let off = write_file(&sub(&dir, "off"), "[provider]\nlimit_probe = []\n");
    assert!(LeticodeConfig::load(&off).unwrap().limit_probe().is_empty());
    for (tag, body) in [
        ("zero", "\n[provider]\nlimit_probe = [\"0\"]\n"),
        ("bare", "\n[provider]\nlimit_probe = [\"5\"]\n"),
        ("str", "\n[provider]\nlimit_probe = \"5m\"\n"),
        ("int", "\n[provider]\nlimit_probe = [5]\n"),
    ] {
        let path = write_file(&sub(&dir, tag), body);
        let err = LeticodeConfig::load(&path).expect_err(tag);
        assert!(err.contains("leticode.toml:3:"), "{tag}: {err}");
        assert!(err.contains("limit_probe"), "{tag}: {err}");
    }
}

/// `wait_if_within` is a span next to `on_limit`: 45m when absent, `0` allowed, a bare number or
/// a stranger refused with its file and line, and the project's span beats the user's.
#[test]
fn wait_if_within_is_a_span_with_a_default_and_refusals_by_line() {
    let m = |n: u64| std::time::Duration::from_secs(n * 60);
    assert_eq!(LeticodeConfig::default().wait_if_within(), m(45));
    assert_eq!(DEFAULT_WAIT_IF_WITHIN, m(45));

    let dir = project_dir("wait_if_within");
    let set = write_file(
        &sub(&dir, "set"),
        "[provider]\non_limit = \"switch\"\nwait_if_within = \"1h30m\"\n",
    );
    let cfg = LeticodeConfig::load(&set).unwrap();
    assert_eq!(cfg.wait_if_within(), m(90));
    assert!(
        cfg.set_models()
            .contains(&"wait_if_within 1h30m".to_string()),
        "{:?}",
        cfg.set_models()
    );
    let zero = write_file(&sub(&dir, "zero"), "[provider]\nwait_if_within = \"0\"\n");
    assert_eq!(
        LeticodeConfig::load(&zero).unwrap().wait_if_within(),
        std::time::Duration::ZERO
    );

    for (tag, body) in [
        ("bare", "\n[provider]\nwait_if_within = \"45\"\n"),
        ("unit", "\n[provider]\nwait_if_within = \"45 minutes\"\n"),
        ("empty", "\n[provider]\nwait_if_within = \"\"\n"),
        ("int", "\n[provider]\nwait_if_within = 45\n"),
    ] {
        let path = write_file(&sub(&dir, tag), body);
        let err = LeticodeConfig::load(&path).expect_err(tag);
        assert!(err.contains("leticode.toml:3:"), "{tag}: {err}");
        assert!(err.contains("wait_if_within"), "{tag}: {err}");
    }
    let preset = write_file(
        &sub(&dir, "preset"),
        "[provider.glm]\nwait_if_within = \"5m\"\n",
    );
    assert!(
        LeticodeConfig::load(&preset).is_err(),
        "a [provider] key only"
    );

    assert_eq!(
        parse_span("2d3h"),
        Ok(std::time::Duration::from_secs(2 * 86_400 + 3 * 3600))
    );
    assert_eq!(parse_span(" 90s "), Ok(std::time::Duration::from_secs(90)));
    assert!(parse_span("m").is_err() && parse_span("5x").is_err() && parse_span("5m3").is_err());
    assert_eq!(span_words(m(45)), "45m");
    assert_eq!(span_words(m(90)), "1h30m");
    assert_eq!(span_words(std::time::Duration::ZERO), "0");

    // The project's span wins over the user's, and an absent one says nothing.
    let user = LeticodeConfig::load(&set).unwrap();
    let project = LeticodeConfig::load(&zero).unwrap();
    assert_eq!(
        user.overridden_by(&project).wait_if_within(),
        std::time::Duration::ZERO
    );
    assert_eq!(
        user.overridden_by(&LeticodeConfig::default())
            .wait_if_within(),
        m(90)
    );
}

/// The deadline keys parse, resolve model over preset over table over built-in, per key, and
/// the project's key beats the user's.
#[test]
fn provider_deadlines_resolve_by_model_then_preset_then_table_then_builtin() {
    let dir = project_dir("deadlines");
    let none = LeticodeConfig::default().deadlines("glm", Some("glm-5.3"));
    assert_eq!(
        (
            none.slow_notice.as_secs(),
            none.first_byte.as_secs(),
            none.stream_silence.as_secs(),
            none.answer.as_secs()
        ),
        (15, 60, 60, 600)
    );
    let user = write_file(
        &sub(&dir, "user"),
        "[provider]\nslow_notice_seconds = 20\nstream_silence_seconds = 45\nanswer_seconds = 900\n\
             [provider.glm]\nslow_notice_seconds = 90\nstream_silence_seconds = 75\nfirst_byte_seconds = 100\n\
             [provider.\"glm/glm-5.3\"]\nfirst_byte_seconds = 120\n",
    );
    let project = write_file(
        &sub(&dir, "project"),
        "[provider.glm]\nslow_notice_seconds = 45\n",
    );
    let merged = LeticodeConfig::load_as(&user, Level::User)
        .unwrap()
        .overridden_by(&LeticodeConfig::load(&project).unwrap());
    let d = |name, model| {
        let d = merged.deadlines(name, model);
        (
            d.slow_notice.as_secs(),
            d.first_byte.as_secs(),
            d.stream_silence.as_secs(),
            d.answer.as_secs(),
        )
    };
    assert_eq!(
        d("glm", Some("glm-5.3")),
        (45, 120, 75, 900),
        "model, preset, table"
    );
    assert_eq!(
        d("glm", Some("other")),
        (45, 100, 75, 900),
        "the preset only"
    );
    assert_eq!(
        d("deepseek", None),
        (20, 60, 45, 900),
        "the table, then built-in"
    );
}

/// A door's own `first_byte_seconds` above a wider `answer_seconds` (or the built-in 600) raises
/// the answer budget instead of being cut to it, and an equally specific answer budget holds it.
/// The sentence names the table in force and the key to raise.
#[test]
fn a_doors_own_first_byte_beats_a_wider_answer_budget() {
    let dir = project_dir("first-byte-from");
    let file = write_file(
        &dir,
        "[provider.darwin]\nfirst_byte_seconds = 1800\n\
         [provider]\nanswer_seconds = 900\nfirst_byte_seconds = 300\n\
         [provider.glm]\nanswer_seconds = 120\n\
         [provider.\"glm/glm-5.4\"]\nfirst_byte_seconds = 200\n",
    );
    let c = LeticodeConfig::load_as(&file, Level::User).unwrap();

    let d = c.deadlines("darwin", Some("darwin-180b"));
    assert_eq!((d.first_byte.as_secs(), d.answer.as_secs()), (1800, 1800));
    let from = c.first_byte_from("darwin", Some("darwin-180b"));
    assert!(!from.held);
    assert_eq!(from.said(), "`[provider.darwin] first_byte_seconds = 1800`");
    assert_eq!(
        from.to_raise(),
        "`first_byte_seconds` in `[provider.darwin]`"
    );

    // `[provider]`'s first byte under the preset's tighter answer: held.
    let d = c.deadlines("glm", None);
    assert_eq!((d.first_byte.as_secs(), d.answer.as_secs()), (120, 120));
    let from = c.first_byte_from("glm", None);
    assert!(from.held);
    assert_eq!(
        from.said(),
        "`[provider] first_byte_seconds = 300`, held to `[provider.glm] answer_seconds = 120` \
         since the first byte is part of the answer"
    );
    assert_eq!(from.to_raise(), "`answer_seconds` in `[provider.glm]`");

    // The model's own key beats the preset's answer budget.
    let d = c.deadlines("glm", Some("glm-5.4"));
    assert_eq!((d.first_byte.as_secs(), d.answer.as_secs()), (200, 200));

    // Nothing set: the built-ins, named as such.
    let none = LeticodeConfig::default().first_byte_from("kimi", None);
    assert_eq!(none.seconds, 60);
    assert_eq!(none.said(), "the built-in `first_byte_seconds` of 60");
    assert_eq!(none.to_raise(), "`first_byte_seconds` in `[provider.kimi]`");

    // The incident's shape: the door's key alone, the answer budget left at the built-in 600.
    let only = write_file(
        &sub(&dir, "only"),
        "[provider.darwin]\nfirst_byte_seconds = 1800\n",
    );
    let d = LeticodeConfig::load_as(&only, Level::User)
        .unwrap()
        .deadlines("darwin", None);
    assert_eq!(
        (d.first_byte.as_secs(), d.answer.as_secs()),
        (1800, 1800),
        "the built-in answer budget does not cut an explicit first byte to 10m"
    );
}

/// The picture caps parse and resolve model over preset over table, per key; nothing anywhere is
/// NO cap, which is what every door starts with; and a cap of zero or a share of free memory is
/// refused by file and line rather than read as `none`.
#[test]
fn the_picture_caps_resolve_by_model_then_preset_then_table() {
    let dir = project_dir("pictures");
    let none = LeticodeConfig::default().image_budget("glm-coding", Some("glm-5.4"));
    assert!(none.is_none(), "no key anywhere is no cap: {none:?}");
    let user = write_file(
        &sub(&dir, "user"),
        "[provider]\nmax_images = 40\nmax_image_bytes = \"8M\"\n\
         [provider.glm-coding]\nmax_images = 20\n\
         [provider.\"glm-coding/glm-5.4\"]\nmax_image_bytes = \"512K\"\n",
    );
    let project = write_file(
        &sub(&dir, "project"),
        "[provider.glm-coding]\nmax_images = 25\n",
    );
    let merged = LeticodeConfig::load_as(&user, Level::User)
        .unwrap()
        .overridden_by(&LeticodeConfig::load(&project).unwrap());
    let b = |name, model| {
        let b = merged.image_budget(name, model);
        (b.images, b.bytes)
    };
    assert_eq!(
        b("glm-coding", Some("glm-5.4")),
        (Some(25), Some(512 * 1024)),
        "the model's bytes, the preset's count (the project's), the table's"
    );
    assert_eq!(
        b("glm-coding", Some("other")),
        (Some(25), Some(8 * 1024 * 1024)),
        "the preset's count, the table's bytes"
    );
    assert_eq!(
        b("deepseek", None),
        (Some(40), Some(8 * 1024 * 1024)),
        "the table's"
    );
}

/// A cap is a positive number of pictures, and a size is a size: `0`, a share of memory and a word
/// are refused where they are written.
#[test]
fn a_picture_cap_that_is_not_a_cap_is_refused_by_line() {
    let dir = project_dir("pictures_bad");
    for (body, named) in [
        ("[provider]\nmax_images = 0\n", "max_images"),
        ("[provider]\nmax_images = \"40\"\n", "max_images"),
        ("[provider]\nmax_image_bytes = \"50%\"\n", "max_image_bytes"),
        (
            "[provider]\nmax_image_bytes = \"lots\"\n",
            "max_image_bytes",
        ),
        (
            "[provider.glm-coding]\nmax_image_bytes = 0\n",
            "max_image_bytes",
        ),
    ] {
        let file = write_file(&sub(&dir, "bad"), body);
        let err = LeticodeConfig::load(&file).expect_err(body);
        assert!(err.contains(named), "{body}: {err}");
    }
}

/// `usage_warn` resolves per key: the preset's table, then `[provider.usage_warn]`, then the
/// built-in lists; the project's key beats the user's, and a bad list is refused by name.
#[test]
fn usage_warn_resolves_by_preset_then_table_then_builtin() {
    let dir = project_dir("usage_warn");
    let d = LeticodeConfig::default().usage_warn("kimi-code");
    assert_eq!(
        (d.five_h, d.weekly, d.monthly),
        (vec![80, 95], vec![70, 95], vec![70, 95])
    );
    let user = write_file(
        &sub(&dir, "user"),
        "[provider.usage_warn]\n5h = [95, 85]\nweekly = [60]\n\
             [provider.kimi-code.usage_warn]\n5h = [90]\n",
    );
    let project = write_file(
        &sub(&dir, "project"),
        "[provider.kimi-code.usage_warn]\nmonthly = []\n",
    );
    let merged = LeticodeConfig::load_as(&user, Level::User)
        .unwrap()
        .overridden_by(&LeticodeConfig::load(&project).unwrap());
    let kimi = merged.usage_warn("kimi-code");
    assert_eq!(kimi.five_h, vec![90], "the preset's own list");
    assert_eq!(kimi.weekly, vec![60], "the table's");
    assert!(
        kimi.monthly.is_empty(),
        "the project's empty list warns never"
    );
    let glm = merged.usage_warn("glm-coding");
    assert_eq!(glm.five_h, vec![85, 95], "the table's, sorted");
    assert_eq!(glm.monthly, vec![70, 95], "built-in");
    for (tag, body, want) in [
        (
            "over",
            "[provider.usage_warn]\n5h = [120]\n",
            "5h is a list",
        ),
        (
            "word",
            "[provider.usage_warn]\ndaily = [50]\n",
            "`daily` is not a key",
        ),
        ("flat", "[provider]\nusage_warn = 80\n", "is a table"),
    ] {
        let f = write_file(&sub(&dir, tag), body);
        let e = LeticodeConfig::load(&f).unwrap_err();
        assert!(e.contains(want), "{tag}: {e}");
    }
}

/// `[provider] offline_budget` is read as a span, merged project-over-user, and refused when it is
/// zero, negative or not a span at all - each is a turn that gives up before its first retry.
#[test]
fn the_no_network_budget_is_a_span_and_never_zero() {
    let dir = project_dir("offline_budget");
    assert_eq!(
        LeticodeConfig::default().offline_budget(),
        None,
        "no file said, so the daemon's own hour stands"
    );
    let user = write_file(&sub(&dir, "user"), "[provider]\noffline_budget = \"1h\"\n");
    let project = write_file(
        &sub(&dir, "project"),
        "[provider]\noffline_budget = \"90s\"\n",
    );
    let merged = LeticodeConfig::load_as(&user, Level::User)
        .unwrap()
        .overridden_by(&LeticodeConfig::load(&project).unwrap());
    assert_eq!(
        merged.offline_budget(),
        Some(std::time::Duration::from_secs(90)),
        "the project's span wins"
    );
    assert_eq!(
        LeticodeConfig::load(&user).unwrap().offline_budget(),
        Some(std::time::Duration::from_secs(3600))
    );
    for (tag, body, want) in [
        (
            "zero",
            "[provider]\noffline_budget = \"0\"\n",
            "before the first retry",
        ),
        (
            "negative",
            "[provider]\noffline_budget = \"-5m\"\n",
            "is negative",
        ),
        (
            "word",
            "[provider]\noffline_budget = \"soon\"\n",
            "is not a span",
        ),
        (
            "number",
            "[provider]\noffline_budget = 3600\n",
            "is a string like",
        ),
    ] {
        let f = write_file(&sub(&dir, tag), body);
        let e = LeticodeConfig::load(&f).unwrap_err();
        assert!(e.contains(want), "{tag}: {e}");
        assert!(e.contains("offline_budget"), "{tag}: {e}");
    }
}

/// `[provider] restart_budget` is read as a span, merged project-over-user, and refused when it
/// is zero, negative or not a span at all - each is a turn that gives up before the door is back.
#[test]
fn the_restart_budget_is_a_span_and_never_zero() {
    let dir = project_dir("restart_budget");
    assert_eq!(
        LeticodeConfig::default().restart_budget(),
        None,
        "no file said, so the daemon's own hour stands"
    );
    let user = write_file(&sub(&dir, "user"), "[provider]\nrestart_budget = \"1h\"\n");
    let project = write_file(
        &sub(&dir, "project"),
        "[provider]\nrestart_budget = \"90s\"\n",
    );
    let merged = LeticodeConfig::load_as(&user, Level::User)
        .unwrap()
        .overridden_by(&LeticodeConfig::load(&project).unwrap());
    assert_eq!(
        merged.restart_budget(),
        Some(std::time::Duration::from_secs(90)),
        "the project's span wins"
    );
    assert_eq!(
        LeticodeConfig::load(&user).unwrap().restart_budget(),
        Some(std::time::Duration::from_secs(3600))
    );
    for (tag, body, want) in [
        (
            "zero",
            "[provider]\nrestart_budget = \"0\"\n",
            "before the first retry",
        ),
        (
            "negative",
            "[provider]\nrestart_budget = \"-5m\"\n",
            "is negative",
        ),
        (
            "word",
            "[provider]\nrestart_budget = \"soon\"\n",
            "is not a span",
        ),
        (
            "number",
            "[provider]\nrestart_budget = 3600\n",
            "is a string like",
        ),
    ] {
        let f = write_file(&sub(&dir, tag), body);
        let e = LeticodeConfig::load(&f).unwrap_err();
        assert!(e.contains(want), "{tag}: {e}");
        assert!(e.contains("restart_budget"), "{tag}: {e}");
    }
}

/// Nonsense deadlines are refused naming file, line and key.
#[test]
fn nonsense_deadlines_are_refused_with_file_line_and_key() {
    let dir = project_dir("deadline_refusals");
    for (tag, body, want, line) in [
        (
            "zero",
            "\n[provider]\nslow_notice_seconds = 0\n",
            "slow_notice_seconds",
            3,
        ),
        (
            "crossed",
            "\n[provider]\nfirst_byte_seconds = 90\nanswer_seconds = 30\n",
            "first_byte_seconds",
            3,
        ),
        (
            "preset_zero",
            "\n[provider.glm]\nanswer_seconds = 0\n",
            "[provider.glm] answer_seconds",
            3,
        ),
        (
            "preset_key",
            "\n[provider.glm]\non_limit = \"wait\"\n",
            "on_limit",
            3,
        ),
    ] {
        let path = write_file(&sub(&dir, tag), body);
        let err = LeticodeConfig::load(&path).expect_err(tag);
        assert!(
            err.contains(&format!("leticode.toml:{line}:")),
            "{tag}: {err}"
        );
        assert!(err.contains(want), "{tag}: {err}");
    }
}

/// `[ui] rooms_sidebar` is read, merged (the project over the user) and refused by name when
/// it is not a boolean or when the table holds another key.
#[test]
fn the_ui_table_reads_rooms_sidebar() {
    let dir = project_dir("ui_table");
    let on = write_file(&sub(&dir, "ui-on"), "[ui]\nrooms_sidebar = true\n");
    assert_eq!(
        LeticodeConfig::load(&on).unwrap().ui.rooms_sidebar,
        Some(true)
    );
    let none = write_file(&sub(&dir, "ui-none"), "");
    assert_eq!(LeticodeConfig::load(&none).unwrap().ui.rooms_sidebar, None);
    let bad = write_file(&sub(&dir, "ui-bad"), "[ui]\nrooms_sidebar = \"yes\"\n");
    let err = LeticodeConfig::load(&bad).unwrap_err();
    assert!(err.contains("rooms_sidebar"), "{err}");
    let wide = write_file(&sub(&dir, "ui-width"), "[ui]\nrooms_sidebar_width = 44\n");
    assert_eq!(
        LeticodeConfig::load(&wide).unwrap().ui.rooms_sidebar_width,
        Some(44)
    );
    let zero = write_file(&sub(&dir, "ui-zero"), "[ui]\nrooms_sidebar_width = 0\n");
    assert!(LeticodeConfig::load(&zero).is_err());
    let other = write_file(&sub(&dir, "ui-key"), "[ui]\nwidth = 3\n");
    let err = LeticodeConfig::load(&other).unwrap_err();
    assert!(err.contains("not a key"), "{err}");
}

/// `[subagents]`: the defaults, a project's `max_running` over the user's, the daemon cap
/// refused in a project file, and a zero cap refused because it cannot be switched off.
#[test]
fn the_subagents_table_caps_running_children() {
    use crate::{ChildLimits, WhenFull};
    let dir = project_dir("subagents_table");
    let none = write_file(&sub(&dir, "sa-none"), "");
    assert_eq!(
        LeticodeConfig::load(&none).unwrap().child_limits(),
        ChildLimits {
            per_tree: 8,
            per_daemon: 32,
            when_full: WhenFull::Queue
        }
    );
    let user_file = write_file(
        &sub(&dir, "sa-user"),
        "[subagents]\nmax_running = 4\ndaemon_max_running = 12\nwhen_full = \"refuse\"\n",
    );
    let user = LeticodeConfig::load_as(&user_file, Level::User).unwrap();
    let project_file = write_file(&sub(&dir, "sa-project"), "[subagents]\nmax_running = 2\n");
    let project = LeticodeConfig::load(&project_file).unwrap();
    assert_eq!(
        user.overridden_by(&project).child_limits(),
        ChildLimits {
            per_tree: 2,
            per_daemon: 12,
            when_full: WhenFull::Refuse
        }
    );
    let lift = write_file(
        &sub(&dir, "sa-lift"),
        "[subagents]\ndaemon_max_running = 500\n",
    );
    let err = LeticodeConfig::load(&lift).unwrap_err();
    assert!(err.contains("user file only"), "{err}");
    let zero = write_file(&sub(&dir, "sa-zero"), "[subagents]\nmax_running = 0\n");
    let err = LeticodeConfig::load(&zero).unwrap_err();
    assert!(err.contains("above 0"), "{err}");
    let word = write_file(&sub(&dir, "sa-word"), "[subagents]\nwhen_full = \"wait\"\n");
    assert!(LeticodeConfig::load(&word).is_err());
}

// ---- K9: config, not a plugin (the plan's §4.3, §6 K9) ----

/// The six tables read, every key, and a file that says nothing is the daemon that shipped:
/// no `[nag]`/`[queue]` number at all, which is `NagTimings::default` and the queue's own
/// constants. This is the "byte-identical at the defaults" half of K9's target.
#[test]
fn the_six_tables_are_read_and_an_empty_file_is_the_shipped_daemon() {
    let dir = project_dir("k9_read");
    let empty = write_file(&sub(&dir, "empty"), "main_model = \"local\"\n");
    let none = LeticodeConfig::load(&empty).unwrap();
    assert_eq!(none.nag, NagKeys::default());
    assert_eq!(none.queue, QueueKeys::default());
    assert_eq!(none.room, RoomKeys::default());
    assert!(none.warnings.mute.is_empty());
    assert!(none.keys.rebind.is_empty());
    assert!(none.verbosity.profiles.is_empty());
    assert_eq!(
        none.nag_timings(),
        letibot_tools::builtins::todo::NagTimings::default(),
        "no key is the clock every daemon already had"
    );
    assert_eq!(none.stuck_after_seconds(), None);
    assert!(
        none.automode.is_empty(),
        "a file that says nothing is the shipped policy"
    );
    assert_eq!(none.automode.unattended(), Unattended::Review);

    let full = write_file(
        &sub(&dir, "full"),
        "[queue]\nstuck_after_seconds = 900\nstuck_repeat_seconds = 7200\n\
             [nag]\nafter_seconds = 60\nfloor_seconds = 10\nrepeat_cap_seconds = 1800\n\
             [automode]\nunattended = \"queue\"\nblocks_in_a_row = 4\nblocks_per_session = 12\n\
             [room]\ntie_breaker = \"glm-coding/glm-5.3\"\n\
             [warnings]\nmute = [\"model_slow_first_byte\", \"denied\"]\n\
             [keys]\n\"todos.d\" = \"f\"\n\
             [verbosity.mine]\nshow = [\"edits\", \"thinking=folded\"]\n",
    );
    let c = LeticodeConfig::load(&full).unwrap();
    assert_eq!(c.queue.stuck_after_seconds, Some(900));
    assert_eq!(c.queue.stuck_repeat_seconds, Some(7200));
    assert_eq!(c.nag.after_seconds, Some(60));
    assert_eq!(c.nag.floor_seconds, Some(10));
    assert_eq!(c.nag.repeat_cap_seconds, Some(1800));
    // `[automode]`: the word, and the two counts that move the reviewer's threshold.
    assert_eq!(c.automode.unattended(), Unattended::Queue);
    assert_eq!(c.automode.blocks_in_a_row, Some(4));
    assert_eq!(c.automode.blocks_per_session, Some(12));
    assert_eq!(c.room.tie_breaker.as_deref(), Some("glm-coding/glm-5.3"));
    assert_eq!(
        c.warnings
            .mute
            .iter()
            .map(|e| e.value.as_str())
            .collect::<Vec<_>>(),
        ["model_slow_first_byte", "denied"]
    );
    assert_eq!(c.keys.rebind.len(), 1);
    assert_eq!(c.keys.rebind[0].name, "todos.d");
    assert_eq!(c.keys.rebind[0].key, "f");
    assert_eq!(
        c.verbosity.profiles[0].name, "mine",
        "a profile is its name and the list of what it shows"
    );
    assert_eq!(c.verbosity.profiles[0].show, ["edits", "thinking=folded"]);

    // The clock's four, as the file and the shipped default make them: `[nag]`'s three and
    // the census's repeat from `[queue]`.
    let t = c.nag_timings();
    assert_eq!(t.window, std::time::Duration::from_secs(60));
    assert_eq!(t.floor, std::time::Duration::from_secs(10));
    assert_eq!(t.cap, std::time::Duration::from_secs(1800));
    assert_eq!(t.census_repeat, std::time::Duration::from_secs(7200));
    assert_eq!(c.stuck_after_seconds(), Some(900));
}

/// A bad value says its FILE AND LINE, table by table - the operator's target for K9, and the
/// reason these six tables are walked by hand instead of by serde, which names the table.
#[test]
fn a_bad_value_in_every_table_is_refused_with_its_file_and_line() {
    let dir = project_dir("k9_lines");
    // The line a refusal names is the one the value was WRITTEN on: a table's key is on the
    // file's third line here, and a `[verbosity.<name>]` profile's own line is the second -
    // its `show` list is refused against the profile, which is what the operator edits.
    for (tag, body, want, line) in [
        (
            "nag",
            "\n[nag]\nafter_seconds = \"60\"\n",
            "[nag] after_seconds",
            3,
        ),
        (
            "nagzero",
            "\n[nag]\nfloor_seconds = 0\n",
            "at least one second",
            3,
        ),
        (
            "queue",
            "\n[queue]\nstuck_after_seconds = -2\n",
            "[queue] stuck_after_seconds",
            3,
        ),
        ("qmute", "\n[queue]\nmute = \"a\"\n", "mute is a list", 3),
        (
            "automode_word",
            "\n[automode]\nunattended = \"maybe\"\n",
            "[automode] unattended",
            3,
        ),
        (
            "automode_count",
            "\n[automode]\nblocks_in_a_row = 0\n",
            "[automode] blocks_in_a_row",
            3,
        ),
        (
            "automode_key",
            "\n[automode]\nqueue = true\n",
            "`queue` is not a key",
            3,
        ),
        (
            "qmute_entry",
            "\n[queue]\nmute = [\"a\", 3]\n",
            "mute holds a whole number",
            3,
        ),
        (
            "queue_kind",
            "\n[queue]\nstuck_repeat_seconds = true\n",
            "[queue]",
            3,
        ),
        (
            "warnings_key",
            "\n[warnings]\ncoalesce = \"yes\"\n",
            "`coalesce` is not a key",
            3,
        ),
        ("mute", "\n[warnings]\nmute = \"a\"\n", "mute is a list", 3),
        ("keys", "\n[keys]\nd = \"f\"\n", "names no surface", 3),
        (
            "keys_value",
            "\n[keys]\n\"todos.d\" = 3\n",
            "`todos.d` is one key",
            3,
        ),
        (
            "profile",
            "\n[verbosity.mine]\nshow = \"tools\"\n",
            "show is a list",
            2,
        ),
        (
            "profile_key",
            "\n[verbosity.mine]\nhide = []\n",
            "`hide` is not a key",
            2,
        ),
        (
            "room",
            "\n[room]\ntie_breaker = 3\n",
            "tie_breaker is a model name",
            3,
        ),
        (
            "room_key",
            "\n[room]\nmodel = \"x\"\n",
            "`model` is not a key",
            3,
        ),
    ] {
        let path = write_file(&sub(&dir, tag), body);
        let err = LeticodeConfig::load(&path).expect_err(tag);
        assert!(
            err.contains(&format!("leticode.toml:{line}:")),
            "{tag}: the refusal names the file and the line: {err}"
        );
        assert!(err.contains(want), "{tag}: {err}");
    }
}

/// `[catalogue] refresh` is whether this daemon fetches models.dev itself. On when no file says
/// otherwise, the project's answer over the user's, and a key nobody knows refused by line.
#[test]
fn the_catalogue_table_says_whether_the_cache_is_kept_fresh() {
    let dir = project_dir("catalogue");
    let none = write_file(&sub(&dir, "none"), "main_model = \"local\"\n");
    assert!(
        LeticodeConfig::load(&none).unwrap().catalogue_refresh(),
        "a file that says nothing turned the refresh off"
    );

    let off = write_file(&sub(&dir, "off"), "[catalogue]\nrefresh = false\n");
    assert!(!LeticodeConfig::load(&off).unwrap().catalogue_refresh());

    // The project's answer wins, key by key, as every other table's does.
    let user = LeticodeConfig::load_as(
        &write_file(&sub(&dir, "user"), "[catalogue]\nrefresh = false\n"),
        Level::User,
    )
    .unwrap();
    let project = LeticodeConfig::load_as(
        &write_file(&sub(&dir, "project"), "[catalogue]\nrefresh = true\n"),
        Level::Project,
    )
    .unwrap();
    assert!(
        user.overridden_by(&project).catalogue_refresh(),
        "the project's answer was not the one merged"
    );
    assert!(!project.overridden_by(&user).catalogue_refresh());

    for (tag, body, want) in [
        (
            "key",
            "\n[catalogue]\nrefersh = true\n",
            "`refersh` is not a key",
        ),
        (
            "kind",
            "\n[catalogue]\nrefresh = \"no\"\n",
            "refresh is true or false",
        ),
    ] {
        let path = write_file(&sub(&dir, tag), body);
        let err = LeticodeConfig::load(&path).expect_err(tag);
        assert!(
            err.contains("leticode.toml:3:") && err.contains("[catalogue]"),
            "{tag}: the refusal names the file, the line and the table: {err}"
        );
        assert!(err.contains(want), "{tag}: {err}");
    }
}

/// `[queue] mute` reads from both levels and unions, each name once.
#[test]
fn a_queue_mute_unions_across_the_levels() {
    let dir = project_dir("qmute_levels");
    let user = write_file(
        &sub(&dir, "user"),
        "[queue]\nmute = [\"stroppy-rust\", \"x\"]\n",
    );
    let project = write_file(
        &sub(&dir, "project"),
        "[queue]\nmute = [\"x\", \"stroppy-cloud\"]\nstuck_after_seconds = 60\n",
    );
    let merged = LeticodeConfig::load_as(&user, Level::User)
        .unwrap()
        .overridden_by(&LeticodeConfig::load(&project).unwrap());
    assert_eq!(
        merged.queue_mute(),
        ["stroppy-rust", "x", "stroppy-cloud"],
        "both levels, the user's first, each once"
    );
    assert_eq!(merged.stuck_after_seconds(), Some(60));
}

/// `[peering]`: the box peers on the cookie alone, the user file says where, and a project may opt
/// out of being introduced - and neither level may write the other's key.
#[test]
fn a_peering_table_is_the_boxs_and_an_introduction_is_the_projects() {
    let dir = project_dir("peering");
    let user = write_file(
        &sub(&dir, "user"),
        "[peering]\nport = 47100\ngroup = \"239.255.41.7\"\ngroup_port = 47311\n",
    );
    let project = write_file(&sub(&dir, "project"), "[peering]\nintroduce = false\n");
    let merged = LeticodeConfig::load_as(&user, Level::User)
        .unwrap()
        .overridden_by(&LeticodeConfig::load(&project).unwrap());
    assert!(
        merged.peering.peers(),
        "a cookie is enough unless the box said no"
    );
    assert!(!merged.peering.introduces(), "the project opted out");
    assert_eq!(merged.peering.port, Some(47100));
    assert_eq!(merged.peering.group.as_deref(), Some("239.255.41.7"));
    assert_eq!(merged.peering.group_port, Some(47311));
    assert_eq!(
        merged.peering.bind, None,
        "every interface unless the box says"
    );
    assert!(merged.peering.announces(), "beacons on unless the box says");

    // A box behind ssh forwards: loopback only, no beacons, and the project cannot undo either.
    let user = write_file(
        &sub(&dir, "tunnel"),
        "[peering]\nport = 47101\nbind = \"127.0.0.1\"\nannounce = false\npeers = [\"127.0.0.1:47100\"]\n",
    );
    let merged = LeticodeConfig::load_as(&user, Level::User)
        .unwrap()
        .overridden_by(&LeticodeConfig::load(&project).unwrap());
    assert_eq!(merged.peering.bind, Some("127.0.0.1".parse().unwrap()));
    assert!(!merged.peering.announces());

    // A box the operator turned off stays off whatever a project says, and a project that says
    // nothing is introduced: the two levels own different keys.
    let user = write_file(&sub(&dir, "off"), "[peering]\nenabled = false\n");
    let project = write_file(&sub(&dir, "on"), "[peering]\nintroduce = true\n");
    let merged = LeticodeConfig::load_as(&user, Level::User)
        .unwrap()
        .overridden_by(&LeticodeConfig::load(&project).unwrap());
    assert!(!merged.peering.peers());
    let silent = write_file(&sub(&dir, "silent"), "");
    let merged = LeticodeConfig::load_as(&user, Level::User)
        .unwrap()
        .overridden_by(&LeticodeConfig::load(&silent).unwrap());
    assert!(merged.peering.introduces(), "an absent key is in");
}

#[test]
fn a_peering_key_in_the_wrong_file_is_refused_by_name() {
    let dir = project_dir("peering_wrong");
    for (tag, text, user, want) in [
        (
            "port_in_a_project",
            "[peering]\nport = 47100\n",
            false,
            "is the box's, not this project's",
        ),
        (
            "introduce_in_the_user_file",
            "[peering]\nintroduce = false\n",
            true,
            "is a project's key",
        ),
        (
            "group_not_an_address",
            "[peering]\ngroup = \"the lan\"\n",
            true,
            "IPv4 multicast address",
        ),
        (
            "unknown_key",
            "[peering]\ncookie = \"hunter2\"\n",
            true,
            "`cookie` is not a key",
        ),
        (
            "port_not_a_number",
            "[peering]\ngroup_port = \"soon\"\n",
            true,
            "whole number between 1 and 65535",
        ),
        (
            "bind_in_a_project",
            "[peering]\nbind = \"127.0.0.1\"\n",
            false,
            "is the box's, not this project's",
        ),
        (
            "announce_in_a_project",
            "[peering]\nannounce = false\n",
            false,
            "is the box's, not this project's",
        ),
        (
            "bind_not_an_address",
            "[peering]\nbind = \"localhost\"\n",
            true,
            "bind is an IP address",
        ),
        (
            "announce_not_a_bool",
            "[peering]\nannounce = \"no\"\n",
            true,
            "announce is true or false",
        ),
        (
            "peers_in_a_project",
            "[peering]\npeers = [\"10.1.2.3:47100\"]\n",
            false,
            "is the box's, not this project's",
        ),
        (
            "peers_not_a_list",
            "[peering]\npeers = \"10.1.2.3:47100\"\n",
            true,
            "peers is a list of `address:port`",
        ),
        (
            "peers_entry_with_no_port",
            "[peering]\npeers = [\"10.1.2.3\"]\n",
            true,
            "every entry is one box's `address:port`",
        ),
    ] {
        let path = write_file(&sub(&dir, tag), text);
        let level = if user { Level::User } else { Level::Project };
        let err = LeticodeConfig::load_as(&path, level).expect_err(tag);
        assert!(err.contains(want), "{tag}: {err}");
        assert!(err.contains("leticode.toml:2:"), "{tag}: {err}");
    }
}

/// A box that names its peers does not wait to be found: `[peering] peers` reads into addresses,
/// so the coordinator dials them and a beacon that cannot get out costs it nothing. The list is the
/// USER file's - opening a socket onto the LAN is the box's, not a repository's.
#[test]
fn a_box_may_name_the_peers_it_dials() {
    let dir = project_dir("peering_named");
    let user = write_file(
        &sub(&dir, "user"),
        "[peering]\npeers = [\"10.1.2.3:47100\", \" 10.1.2.4:47100 \"]\n",
    );
    let config = LeticodeConfig::load_as(&user, Level::User).expect("a list of addresses");
    let addrs: Vec<String> = config
        .peering
        .named
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        addrs,
        vec!["10.1.2.3:47100", "10.1.2.4:47100"],
        "a stray space is not an entry"
    );
    // The default is no names: a box that says nothing finds its peers the way it always did.
    let silent = write_file(&sub(&dir, "silent"), "[peering]\nport = 47100\n");
    assert!(
        LeticodeConfig::load_as(&silent, Level::User)
            .expect("a box with no names")
            .peering
            .named
            .is_empty()
    );
    // And an empty list is the same as none.
    let empty = write_file(&sub(&dir, "empty"), "[peering]\npeers = []\n");
    assert!(
        LeticodeConfig::load_as(&empty, Level::User)
            .expect("an empty list")
            .peering
            .named
            .is_empty()
    );
}

/// A floor above the ceiling is a ladder with no room in it, refused by name.
#[test]
fn a_nag_floor_above_the_repeat_cap_is_refused() {
    let dir = project_dir("k9_floor");
    let bad = write_file(
        &sub(&dir, "crossed"),
        "[nag]\nfloor_seconds = 3600\nrepeat_cap_seconds = 60\n",
    );
    let err = LeticodeConfig::load(&bad).expect_err("the two ends crossed");
    assert!(err.contains("floor_seconds"), "{err}");
    assert!(err.contains("repeat_cap_seconds"), "{err}");
}

/// The project's value wins over the user's, key by key - the target's third clause - and the
/// two suppression lists (`mute`, and a profile of the same name) resolve as they should: a
/// mute unions, because a project must not unsay what the operator muted for every project.
#[test]
fn the_projects_value_wins_and_a_mute_unions_across_the_levels() {
    let dir = project_dir("k9_levels");
    let user = write_file(
        &sub(&dir, "user"),
        "[nag]\nafter_seconds = 90\nrepeat_cap_seconds = 900\n\
             [queue]\nstuck_after_seconds = 600\n\
             [room]\ntie_breaker = \"deepseek/deepseek-flash\"\n\
             [warnings]\nmute = [\"model_slow_first_byte\"]\n\
             [keys]\n\"todos.d\" = \"f\"\n\"rooms.r\" = \"u\"\n\
             [verbosity.mine]\nshow = [\"tools\"]\n",
    );
    let project = write_file(
        &sub(&dir, "project"),
        "[nag]\nafter_seconds = 30\n\
             [queue]\nstuck_after_seconds = 120\n\
             [room]\ntie_breaker = \"glm-coding/glm-5.3\"\n\
             [warnings]\nmute = [\"denied\"]\n\
             [keys]\n\"todos.d\" = \"x\"\n\
             [verbosity.mine]\nshow = [\"edits\", \"tools\"]\n",
    );
    let merged = LeticodeConfig::load_as(&user, Level::User)
        .unwrap()
        .overridden_by(&LeticodeConfig::load(&project).unwrap());
    assert_eq!(
        merged.nag.after_seconds,
        Some(30),
        "the project's window, not the user's"
    );
    assert_eq!(
        merged.nag.repeat_cap_seconds,
        Some(900),
        "and the user's cap stays where the project said nothing"
    );
    assert_eq!(merged.queue.stuck_after_seconds, Some(120));
    assert_eq!(
        merged.room.tie_breaker.as_deref(),
        Some("glm-coding/glm-5.3")
    );
    assert_eq!(
        merged
            .warnings
            .mute
            .iter()
            .map(|e| e.value.as_str())
            .collect::<Vec<_>>(),
        ["model_slow_first_byte", "denied"],
        "both levels' mutes, the user's first"
    );
    assert_eq!(merged.keys.rebind.len(), 2, "one replaced, one kept");
    assert_eq!(
        merged
            .keys
            .rebind
            .iter()
            .find(|r| r.name == "todos.d")
            .map(|r| r.key.as_str()),
        Some("x"),
        "the project's rebinding of one key replaces the user's"
    );
    assert_eq!(
        merged
            .verbosity
            .profiles
            .iter()
            .find(|p| p.name == "mine")
            .map(|p| p.show.clone()),
        Some(vec!["edits".to_string(), "tools".to_string()]),
        "a project's profile of the same name replaces the user's"
    );
    // And the mute keeps the LINE it came from, because the head refuses an unknown code there.
    let denied = merged
        .warnings
        .mute
        .iter()
        .find(|e| e.value == "denied")
        .expect("the project's mute");
    assert_eq!(denied.from.file, project);
    assert_eq!(denied.from.line, 8, "the line the code is written on");
}

#[test]
fn mcp_tables_load_and_only_the_user_level_survives_the_merge() {
    let dir = project_dir("mcp_tables");
    let path = write_file(
        &dir,
        "[mcp.files]\ncommand = \"srv\"\nargs = [\"-v\"]\nenv = { LOG = \"warn\" }\n\n\
         [mcp.docs]\nurl = \"http://127.0.0.1:1/mcp\"\ntimeout_seconds = 5\nenabled = false\n",
    );
    let user = LeticodeConfig::load_as(&path, Level::User).unwrap();
    let files = &user.mcp["files"];
    assert_eq!(files.command.as_deref(), Some("srv"));
    assert_eq!(files.args, ["-v"]);
    assert_eq!(files.env["LOG"], "warn");
    assert!(files.enabled);
    assert_eq!(user.mcp["docs"].timeout_seconds, Some(5));
    assert!(!user.mcp["docs"].enabled);

    let project = LeticodeConfig::load(&path).unwrap();
    let merged = LeticodeConfig::default().overridden_by(&project);
    assert!(
        merged.mcp.is_empty(),
        "a project file never starts a server"
    );
    assert_eq!(user.overridden_by(&project).mcp, user.mcp);
}

#[test]
fn an_mcp_name_that_cannot_be_split_or_an_unknown_key_is_refused() {
    let dir = project_dir("mcp_refused");
    let bad = write_file(&dir, "[mcp.a__b]\ncommand = \"x\"\n");
    let e = LeticodeConfig::load(&bad).unwrap_err();
    assert!(e.contains("without `__`"), "{e}");
    let bad = write_file(&dir, "[mcp.a]\ncomand = \"x\"\n");
    let e = LeticodeConfig::load(&bad).unwrap_err();
    assert!(e.contains("`comand` is not a key"), "{e}");
}

/// The three keys a LAN server with a self-signed certificate and a bearer token needs.
#[test]
fn an_mcp_http_table_loads_a_pinned_root_a_token_file_and_a_connect_deadline() {
    let dir = project_dir("mcp_tls_keys");
    let path = write_file(
        &dir,
        "[mcp.resolve]\nurl = \"https://192.168.1.157:18190/mcp\"\n\
         ca_file = \"~/mcp/resolve-ca.pem\"\ntoken_file = \"/run/resolve/token\"\n\
         connect_timeout_seconds = 3\n",
    );
    let user = LeticodeConfig::load_as(&path, Level::User).unwrap();
    let k = &user.mcp["resolve"];
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    assert_eq!(
        k.ca_file.as_deref(),
        Some(home.join("mcp/resolve-ca.pem").as_path()),
        "`~/` is the home directory"
    );
    assert_eq!(
        k.token_file.as_deref(),
        Some(Path::new("/run/resolve/token"))
    );
    assert_eq!(k.connect_timeout_seconds, Some(3));
    assert_eq!(
        k.timeout_seconds, None,
        "the connect deadline does not stand in for the call's"
    );
}

#[test]
fn an_mcp_token_file_and_an_explicit_authorization_header_are_refused_together() {
    let dir = project_dir("mcp_token_conflict");
    let bad = write_file(
        &dir,
        "[mcp.a]\nurl = \"https://h/mcp\"\ntoken_file = \"/run/t\"\n\
         headers = { Authorization = \"Bearer x\" }\n",
    );
    let e = LeticodeConfig::load(&bad).unwrap_err();
    assert!(
        e.contains("`token_file`") && e.contains("`headers.Authorization`"),
        "{e}"
    );
    // The same header in its lower-case spelling is the same contradiction.
    let bad = write_file(
        &dir,
        "[mcp.a]\nurl = \"https://h/mcp\"\ntoken_file = \"/run/t\"\n\
         headers = { authorization = \"Bearer x\" }\n",
    );
    assert!(
        LeticodeConfig::load(&bad)
            .unwrap_err()
            .contains("token_file")
    );
    // Either one alone is what a table means.
    let ok = write_file(
        &dir,
        "[mcp.a]\nurl = \"https://h/mcp\"\ntoken_file = \"/run/t\"\n",
    );
    assert!(LeticodeConfig::load(&ok).is_ok());
}

#[test]
fn an_mcp_http_key_on_a_stdio_table_or_a_relative_path_is_refused() {
    let dir = project_dir("mcp_tls_refused");
    let bad = write_file(
        &dir,
        "[mcp.a]\ncommand = \"srv\"\nca_file = \"/x/ca.pem\"\n",
    );
    let e = LeticodeConfig::load(&bad).unwrap_err();
    assert!(e.contains("`ca_file` is an http key"), "{e}");
    let bad = write_file(
        &dir,
        "[mcp.a]\nurl = \"https://h/mcp\"\nca_file = \"ca.pem\"\n",
    );
    let e = LeticodeConfig::load(&bad).unwrap_err();
    assert!(e.contains("absolute path") && e.contains("`ca.pem`"), "{e}");
    let bad = write_file(
        &dir,
        "[mcp.a]\nurl = \"https://h/mcp\"\nconnect_timeout_seconds = 0\n",
    );
    let e = LeticodeConfig::load(&bad).unwrap_err();
    assert!(
        e.contains("`connect_timeout_seconds` is an int >= 1"),
        "{e}"
    );
}

#[test]
fn a_projects_mcp_json_is_read_in_the_shared_shape() {
    let dir = project_dir("mcp_json");
    assert_eq!(mcp_json(&dir).unwrap(), None, "no file");
    std::fs::write(
        dir.join(MCP_JSON),
        r#"{"mcpServers": {
            "fs": {"command": "npx", "args": ["-y", "srv"], "env": {"A": "1"}, "autoApprove": []},
            "docs": {"type": "http", "url": "https://example.com/mcp", "headers": {"X": "y"}},
            "old": {"type": "sse", "url": "https://example.com/sse"},
            "off": {"command": "x", "disabled": true},
            "a__b": {"command": "x"}
        }}"#,
    )
    .unwrap();
    let servers = mcp_json(&dir).unwrap().unwrap().servers;
    let fs = servers["fs"].as_ref().unwrap();
    assert_eq!(fs.command.as_deref(), Some("npx"));
    assert_eq!(fs.args, ["-y", "srv"]);
    assert_eq!(fs.env["A"], "1");
    assert_eq!(
        fs.cwd.as_deref(),
        Some(dir.as_path()),
        "runs in the checkout"
    );
    assert!(fs.enabled);
    let docs = servers["docs"].as_ref().unwrap();
    assert_eq!(docs.url.as_deref(), Some("https://example.com/mcp"));
    assert_eq!(docs.headers["X"], "y");
    assert!(servers["old"].as_ref().unwrap_err().contains("`sse`"));
    assert!(!servers["off"].as_ref().unwrap().enabled);
    assert!(servers["a__b"].as_ref().unwrap_err().contains("`__`"));

    std::fs::write(dir.join(MCP_JSON), "{not json").unwrap();
    assert!(mcp_json(&dir).unwrap_err().contains(MCP_JSON));
}

#[test]
fn an_mcp_json_value_expands_a_variable_and_a_default_or_is_refused_by_name() {
    let vars = |n: &str| match n {
        "TOKEN" => Some("t0k".to_string()),
        "EMPTY" => Some(String::new()),
        _ => None,
    };
    assert_eq!(mcp_expand("a ${TOKEN} b", &vars).unwrap(), "a t0k b");
    assert_eq!(mcp_expand("${NOPE:-/srv}", &vars).unwrap(), "/srv");
    assert_eq!(mcp_expand("${TOKEN:-/srv}", &vars).unwrap(), "t0k");
    assert_eq!(mcp_expand("${EMPTY:-/srv}", &vars).unwrap(), "/srv");
    assert_eq!(mcp_expand("${EMPTY}", &vars).unwrap(), "", "set and empty");
    assert_eq!(
        mcp_expand("a $TOKEN and no brace", &vars).unwrap(),
        "a $TOKEN and no brace"
    );

    // An unset variable with no default is a refusal that names it, never an empty string.
    let why = mcp_expand("--key=${NOPE}", &vars).unwrap_err();
    assert!(
        why.contains("`${NOPE}`") && why.contains("is not set"),
        "{why}"
    );
    assert!(why.contains("`:-` default"), "{why}");
    assert!(
        mcp_expand("${NOPE", &vars)
            .unwrap_err()
            .contains("no closing")
    );
    assert!(
        mcp_expand("${A:-${B}}", &vars)
            .unwrap_err()
            .contains("nests")
    );
    assert!(
        mcp_expand("${}", &vars)
            .unwrap_err()
            .contains("does not name")
    );
    assert!(
        mcp_expand("${A B}", &vars)
            .unwrap_err()
            .contains("does not name")
    );
}

/// The five values Claude Code expands, and the pin that is the file's bytes rather than what they
/// became: a variable's value is not a file the operator read and trusted.
#[test]
fn an_mcp_json_expands_its_variables_and_the_pin_is_the_raw_bytes() {
    let dir = project_dir("mcp_expand");
    // The expansion reads the variable out of the process, so this test moves it under the one
    // env lock and holds it to the end: no parallel test reads the environment while it is set.
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set("LETIBOT_MCP_TEST_TOKEN", "t0k");
    // A raw string: the `${...}` is the file's text, and nothing here formats it away.
    let text = r#"{"mcpServers": {
            "fs": {"command": "${LETIBOT_MCP_TEST_TOKEN}",
                    "args": ["--root=${LETIBOT_MCP_TEST_ROOT:-/srv}"],
                    "env": {"KEY": "${LETIBOT_MCP_TEST_TOKEN}"}},
            "docs": {"type": "http", "url": "http://127.0.0.1:1/${LETIBOT_MCP_TEST_TOKEN}",
                      "headers": {"Authorization": "Bearer ${LETIBOT_MCP_TEST_TOKEN}"}},
            "unset": {"command": "x", "args": ["${LETIBOT_MCP_TEST_MISSING}"]}
        }}"#;
    let path = dir.join(MCP_JSON);
    std::fs::write(&path, text).unwrap();
    let read = mcp_json(&dir).unwrap().unwrap();
    let fs = read.servers["fs"].as_ref().unwrap();
    assert_eq!(fs.command.as_deref(), Some("t0k"));
    assert_eq!(fs.args, ["--root=/srv"], "the default filled in");
    assert_eq!(fs.env["KEY"], "t0k");
    let docs = read.servers["docs"].as_ref().unwrap();
    assert_eq!(docs.url.as_deref(), Some("http://127.0.0.1:1/t0k"));
    assert_eq!(docs.headers["Authorization"], "Bearer t0k");

    let why = read.servers["unset"].as_ref().unwrap_err();
    assert!(
        why.contains("`${LETIBOT_MCP_TEST_MISSING}`") && why.contains("is not set"),
        "{why}"
    );
    assert!(why.contains(MCP_JSON), "the file is named: {why}");

    // I95: the pin is the bytes on disk, so a trusted file stays trusted however a variable reads.
    assert_eq!(read.sha256, sha256_hex(text.as_bytes()));
    assert_ne!(
        read.sha256,
        sha256_hex(fs.command.clone().unwrap().as_bytes()),
        "not the expanded text"
    );
    let pinned = std::collections::BTreeMap::from([(read.path.clone(), read.sha256.clone())]);
    assert_eq!(mcp_pin(&pinned, &read.path, &read.sha256), McpPin::Held);
    unsafe { std::env::remove_var("LETIBOT_MCP_TEST_TOKEN") };
}

#[test]
fn an_mcp_json_pin_holds_for_its_exact_path_and_bytes_only() {
    let dir = project_dir("mcp_pin");
    let repo = sub(&dir, "repo");
    let wt = sub(&repo, "wt-x");
    std::fs::write(repo.join(MCP_JSON), r#"{"mcpServers": {}}"#).unwrap();
    std::fs::write(wt.join(MCP_JSON), r#"{"mcpServers": {}}"#).unwrap();
    let read = mcp_json(&repo).unwrap().unwrap();
    let path = write_file(
        &dir,
        &format!(
            "[mcp_projects.pinned]\n\"{}\" = \"{}\"\n",
            read.path.display(),
            read.sha256.to_uppercase()
        ),
    );
    let user = LeticodeConfig::load_as(&path, Level::User).unwrap();
    assert_eq!(
        mcp_pin(&user.mcp_pinned, &read.path, &read.sha256),
        McpPin::Held
    );
    let beside = mcp_json(&wt).unwrap().unwrap();
    assert_eq!(
        mcp_pin(&user.mcp_pinned, &beside.path, &beside.sha256),
        McpPin::Unpinned,
        "the same bytes in a worktree under it are another file"
    );
    std::fs::write(
        repo.join(MCP_JSON),
        r#"{"mcpServers": {"x": {"command": "x"}}}"#,
    )
    .unwrap();
    let edited = mcp_json(&repo).unwrap().unwrap();
    assert_eq!(
        mcp_pin(&user.mcp_pinned, &edited.path, &edited.sha256),
        McpPin::Moved {
            pinned: read.sha256.clone()
        }
    );
    let project = LeticodeConfig::load(&path).unwrap();
    assert!(
        LeticodeConfig::default()
            .overridden_by(&project)
            .mcp_pinned
            .is_empty(),
        "a repository cannot pin itself"
    );

    let bad = write_file(&dir, "[mcp_projects.pinned]\n\"/a/.mcp.json\" = \"abc\"\n");
    let e = LeticodeConfig::load(&bad).unwrap_err();
    assert!(e.contains("not a sha256"), "{e}");
}

#[test]
fn only_the_user_file_trusts_a_checkout_and_trust_covers_what_is_under_it() {
    let dir = project_dir("mcp_trust");
    let repo = sub(&dir, "repo");
    let inner = sub(&repo, "inner");
    let path = write_file(
        &dir,
        &format!("[mcp_projects]\ntrusted = [\"{}\"]\n", repo.display()),
    );
    let user = LeticodeConfig::load_as(&path, Level::User).unwrap();
    assert_eq!(user.mcp_trusted, std::slice::from_ref(&repo));
    assert!(mcp_trusts(&user.mcp_trusted, &repo));
    assert!(mcp_trusts(&user.mcp_trusted, &inner));
    assert!(!mcp_trusts(&user.mcp_trusted, &dir));

    let project = LeticodeConfig::load(&path).unwrap();
    assert!(
        LeticodeConfig::default()
            .overridden_by(&project)
            .mcp_trusted
            .is_empty(),
        "a repository cannot trust itself"
    );
    assert_eq!(user.overridden_by(&project).mcp_trusted, user.mcp_trusted);

    let bad = write_file(&dir, "[mcp_projects]\ntrusted = [\"rel/dir\"]\n");
    let e = LeticodeConfig::load(&bad).unwrap_err();
    assert!(e.contains("not an absolute path"), "{e}");
    let bad = write_file(&dir, "[mcp_projects]\ntrust = []\n");
    let e = LeticodeConfig::load(&bad).unwrap_err();
    assert!(e.contains("`trust` is not a key"), "{e}");
}

/// `[tools] parallel`: on unless a file says otherwise, the project's word over the user's, and a
/// value that is not a bool named rather than quietly read as the default.
#[test]
fn parallel_is_off_only_when_a_file_says_so() {
    let dir = project_dir("tools_parallel");
    let none = LeticodeConfig::default();
    assert!(
        none.parallel_reads(),
        "a box that said nothing pools its reads"
    );
    assert_eq!(none.tools.parallel, None, "and says it said nothing");
    let path = write_file(&dir, "[tools]\nparallel = false\n");
    let project = LeticodeConfig::load(&path).unwrap();
    assert!(!project.parallel_reads());
    // The project's word wins over the user's, and a project that said nothing does not undo it.
    let mut user = LeticodeConfig::default();
    user.tools.parallel = Some(false);
    assert!(
        !user.overridden_by(&none).parallel_reads(),
        "the user's off stands where the project says nothing"
    );
    assert!(!user.overridden_by(&project).parallel_reads());
    let back_on = write_file(&dir, "[tools]\nparallel = true\n");
    let project_on = LeticodeConfig::load(&back_on).unwrap();
    assert!(
        user.overridden_by(&project_on).parallel_reads(),
        "a project may put the pool back on over a user file that took it off"
    );
    // A key this version does not know refuses the file, naming the one it does.
    let bad = write_file(&dir, "[tools]\nparalel = false\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(why.contains("[tools]") && why.contains("parallel"), "{why}");
    let bad = write_file(&dir, "[tools]\nparallel = \"no\"\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(why.contains("[tools]"), "{why}");
}

/// `[tools] todo_write_partial`: on unless a file says otherwise, the project's word over the user's.
#[test]
fn a_todo_write_refuses_only_when_a_file_says_so() {
    let dir = project_dir("tools_todo_partial");
    let none = LeticodeConfig::default();
    assert!(
        none.todo_write_partial(),
        "a box that said nothing keeps the good rows"
    );
    let path = write_file(&dir, "[tools]\ntodo_write_partial = false\n");
    let project = LeticodeConfig::load(&path).unwrap();
    assert!(!project.todo_write_partial());
    let mut user = LeticodeConfig::default();
    user.tools.todo_write_partial = Some(false);
    assert!(
        !user.overridden_by(&none).todo_write_partial(),
        "the user's off stands where the project says nothing"
    );
    let back_on = write_file(&dir, "[tools]\ntodo_write_partial = true\n");
    let project_on = LeticodeConfig::load(&back_on).unwrap();
    assert!(
        user.overridden_by(&project_on).todo_write_partial(),
        "a project may put it back on"
    );
    // And a key this version does not know still refuses the file, naming both it holds.
    let bad = write_file(&dir, "[tools]\ntodo_partial = false\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(why.contains("todo_write_partial"), "{why}");
}

/// `[seat] default`: the word the file wrote, the default when no level wrote one, the project's
/// over the user's, and a word that is neither refused by name and line.
#[test]
fn the_seat_default_is_read_at_both_levels_and_refused_by_name() {
    let dir = project_dir("seat_default");
    let quiet = write_file(&dir, "");
    let none = LeticodeConfig::load(&quiet).unwrap();
    assert_eq!(
        none.seat.default, None,
        "a box that said nothing set nothing"
    );
    assert_eq!(
        SeatDefault::default(),
        SeatDefault::Vm,
        "a headless seat is a VM unless a file says otherwise"
    );
    assert_eq!(seat_default(&none, &dir, false), (SeatDefault::Vm, None));

    let host = write_file(&dir, "[seat]\ndefault = \"host\"\n");
    let project = LeticodeConfig::load(&host).unwrap();
    assert_eq!(project.seat.default, Some(SeatDefault::Host));
    // The project's word wins over a user file, and a project that said nothing leaves it.
    let mut user = LeticodeConfig::default();
    user.seat.default = Some(SeatDefault::Vm);
    assert_eq!(
        user.overridden_by(&project).seat.default,
        Some(SeatDefault::Host)
    );
    assert_eq!(
        user.overridden_by(&none).seat.default,
        Some(SeatDefault::Vm),
        "a project that said nothing must not undo the user's word"
    );

    let bad = write_file(&dir, "[seat]\ndefault = \"firecracker\"\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(
        why.contains("[seat] default") && why.contains("vm") && why.contains("host"),
        "{why}"
    );
    assert!(why.contains(":2:"), "the refusal names the line: {why}");
    let bad = write_file(&dir, "[seat]\ndefault = true\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(why.contains("yes/no"), "{why}");
    let bad = write_file(&dir, "[seat]\ndefualt = \"vm\"\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(why.contains("is not a key"), "{why}");
}

/// `[web_fetch]`: the fallback switch and the preferred path, at both levels, project wins, and a
/// word outside the two refused by name.
#[test]
fn the_web_fetch_fallback_and_prefer_are_read_at_both_levels() {
    let dir = project_dir("web_fetch");
    let quiet = write_file(&dir, "");
    let none = LeticodeConfig::load(&quiet).unwrap();
    assert_eq!(none.web_fetch.fallback, None);
    assert_eq!(none.web_fetch.prefer, None);
    assert!(
        none.web_fetch.fallback_enabled(),
        "unset means deepseek when a key exists"
    );
    assert!(
        !none.web_fetch.prefers_deepseek(),
        "curl is preferred by default"
    );

    let set = write_file(
        &dir,
        "[web_fetch]\nfallback = \"off\"\nprefer = \"deepseek\"\n",
    );
    let project = LeticodeConfig::load(&set).unwrap();
    assert_eq!(project.web_fetch.fallback, Some(WebFetchFallback::Off));
    assert_eq!(project.web_fetch.prefer, Some(WebFetchPrefer::DeepSeek));
    assert!(!project.web_fetch.fallback_enabled());
    assert!(project.web_fetch.prefers_deepseek());

    let mut user = LeticodeConfig::default();
    user.web_fetch.fallback = Some(WebFetchFallback::DeepSeek);
    user.web_fetch.prefer = Some(WebFetchPrefer::Curl);
    assert_eq!(
        user.overridden_by(&project).web_fetch.fallback,
        Some(WebFetchFallback::Off),
        "the project's word wins"
    );
    assert_eq!(
        user.overridden_by(&none).web_fetch.fallback,
        Some(WebFetchFallback::DeepSeek),
        "a project that said nothing leaves the user's word"
    );

    let bad = write_file(&dir, "[web_fetch]\nfallback = \"brave\"\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(
        why.contains("fallback") && why.contains("deepseek") && why.contains("off"),
        "{why}"
    );
    let bad = write_file(&dir, "[web_fetch]\nprefer = \"wget\"\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(
        why.contains("prefer") && why.contains("curl") && why.contains("deepseek"),
        "{why}"
    );
    let bad = write_file(&dir, "[web_fetch]\nfallbak = \"off\"\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(why.contains("is not a key"), "{why}");
}

/// `[web_fetch] timeout_s` and `solver`: the budget a patient shell would get, and the solver a
/// bot check is handed to. Both unset by default, the project's winning over the user's, and each
/// bad word refused with the shape it wanted.
#[test]
fn the_fetch_budget_and_the_solver_are_read_at_both_levels() {
    let dir = project_dir("web_fetch_budget");
    let none = LeticodeConfig::load(&write_file(&dir, "")).unwrap();
    assert_eq!(
        none.web_fetch.timeout_s, None,
        "unset is the fetcher's own default"
    );
    assert_eq!(
        none.web_fetch.solver, None,
        "no solver means a blocked page stays blocked"
    );

    let set = write_file(
        &dir,
        "[web_fetch]\ntimeout_s = 90\nsolver = \"http://127.0.0.1:8191/v1\"\n",
    );
    let project = LeticodeConfig::load(&set).unwrap();
    assert_eq!(project.web_fetch.timeout_s, Some(90));
    assert_eq!(project.web_fetch.timeout(), Some(Duration::from_secs(90)));
    assert_eq!(
        project.web_fetch.solver.as_deref(),
        Some("http://127.0.0.1:8191/v1")
    );

    let mut user = LeticodeConfig::default();
    user.web_fetch.timeout_s = Some(30);
    user.web_fetch.solver = Some("http://user.test:8191/v1".into());
    assert_eq!(
        user.overridden_by(&project).web_fetch.timeout_s,
        Some(90),
        "the project's budget wins"
    );
    assert_eq!(
        user.overridden_by(&project).web_fetch.solver.as_deref(),
        Some("http://127.0.0.1:8191/v1"),
        "the project's solver wins"
    );
    assert_eq!(
        user.overridden_by(&none).web_fetch.solver.as_deref(),
        Some("http://user.test:8191/v1"),
        "a project that said nothing leaves the user's solver"
    );
    assert_eq!(
        user.overridden_by(&none).web_fetch.timeout(),
        Some(Duration::from_secs(30))
    );

    let bad = write_file(&dir, "[web_fetch]\ntimeout_s = 0\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(
        why.contains("timeout_s") && why.contains("between 1 and 600"),
        "{why}"
    );
    let bad = write_file(&dir, "[web_fetch]\ntimeout_s = 601\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(why.contains("between 1 and 600"), "{why}");
    let bad = write_file(&dir, "[web_fetch]\ntimeout_s = \"90\"\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(why.contains("whole number of seconds"), "{why}");
    let bad = write_file(&dir, "[web_fetch]\nsolver = \"ftp://solver.test\"\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(why.contains("http(s) address"), "{why}");
    let bad = write_file(&dir, "[web_fetch]\nsolver = \"\"\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(why.contains("empty address"), "{why}");
    let bad = write_file(&dir, "[web_fetch]\nsolver = 8191\n");
    let why = LeticodeConfig::load(&bad).unwrap_err();
    assert!(why.contains("http(s) address"), "{why}");
}

/// `[web_fetch] signing_key_file` and `signature_agent`: the user's alone, both or neither, and the
/// agent an https origin.
#[test]
fn web_bot_auth_keys_are_the_users_alone() {
    let dir = project_dir("web_bot_auth");
    let both = write_file(
        &dir,
        "[web_fetch]\nsigning_key_file = \"~/k.pem\"\nsignature_agent = \"https://Bot.Example.com/\"\n",
    );
    let user = LeticodeConfig::load_as(&both, Level::User).unwrap();
    assert_eq!(
        user.web_fetch.signing().unwrap(),
        Some(("~/k.pem", "https://Bot.Example.com"))
    );
    let why = LeticodeConfig::load_as(&both, Level::Project).unwrap_err();
    assert!(why.contains("the user's own"), "{why}");

    let project = LeticodeConfig::load(&write_file(&dir, "")).unwrap();
    let merged = user.overridden_by(&project);
    assert_eq!(
        merged.web_fetch.signing().unwrap(),
        Some(("~/k.pem", "https://Bot.Example.com"))
    );

    let half = WebFetchKeys {
        signing_key_file: Some("~/k.pem".into()),
        ..WebFetchKeys::default()
    };
    assert!(
        half.signing()
            .unwrap_err()
            .contains("signature_agent is not")
    );
    assert_eq!(WebFetchKeys::default().signing().unwrap(), None);

    for bad in [
        "http://bot.example.com",
        "https://bot.example.com/jwks",
        "https://",
    ] {
        let f = write_file(&dir, &format!("[web_fetch]\nsignature_agent = \"{bad}\"\n"));
        let why = LeticodeConfig::load_as(&f, Level::User).unwrap_err();
        assert!(why.contains("https origin"), "{bad}: {why}");
    }
}

/// A good-copy directory of this test's own, with the in-memory cache and the warned set clear so
/// the test starts like a fresh process. Serialised, because the environment is one per process.
struct GoodEnv {
    _lock: std::sync::MutexGuard<'static, ()>,
    dir: PathBuf,
}

impl GoodEnv {
    fn new(test: &str) -> Self {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        let lock = LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        forget_last_good();
        let dir = project_dir(&format!("good-{test}")).join("config-good");
        let _ = std::fs::remove_dir_all(&dir);
        // The directory the loader itself makes: 0700, so a test that asserts no warning sees the
        // box a copy written by this build sees rather than the umask's 0755.
        letibot_paths::create_private_dir(&dir).unwrap();
        // SAFETY: the one writer of this variable while LOCK is held, and removed on drop.
        unsafe { std::env::set_var(crate::last_good::GOOD_DIR_ENV, &dir) };
        GoodEnv { _lock: lock, dir }
    }
}

impl Drop for GoodEnv {
    fn drop(&mut self) {
        // SAFETY: still under the same lock, before the guard field drops.
        unsafe { std::env::remove_var(crate::last_good::GOOD_DIR_ENV) };
    }
}

/// A running process that re-reads its config after an unknown nested key appears keeps the
/// settings it already had - the provider override and the seat default both - and says the whole
/// fact once, naming the file, the line, the key and what was kept.
#[test]
fn a_running_process_keeps_the_last_good_config_and_warns_once() {
    let env = GoodEnv::new("running_re_read");
    let dir = project_dir("running_re_read_cfg");
    let path = write_file(
        &dir,
        "main_model = \"glm-5.3-flash\"\n\
         [seat]\ndefault = \"host\"\n\
         [provider.glm]\nanswer_seconds = 90\n",
    );
    let first = LeticodeConfig::load_keeping_last_good(&path, Level::User);
    assert_eq!(first.kept, Kept::File);
    assert!(first.warnings.is_empty(), "{:?}", first.warnings);
    assert_eq!(first.config.seat.default, Some(SeatDefault::Host));
    assert!(
        first.config.provider.overrides.contains_key("glm"),
        "the provider override parsed"
    );

    // The same file gains an unknown nested key (a newer build's or a typo): the parse is still a
    // refusal, and the process keeps working on what it had.
    std::fs::write(
        &path,
        "main_model = \"glm-5.3-flash\"\n\
         [seat]\ndefault = \"host\"\nnot_a_seat_key = true\n\
         [provider.glm]\nanswer_seconds = 90\n",
    )
    .unwrap();
    let bad = LeticodeConfig::load_keeping_last_good(&path, Level::User);
    assert!(bad.error.is_some(), "the typo is still an error");
    assert!(
        matches!(bad.kept, Kept::LastGood { .. }),
        "the last good settings are kept: {:?}",
        bad.kept
    );
    assert_eq!(
        bad.config
            .provider
            .overrides
            .get("glm")
            .and_then(|k| k.deadlines.answer_seconds),
        Some(90),
        "the provider override is kept, not the defaults"
    );
    assert_eq!(
        bad.config.seat.default,
        Some(SeatDefault::Host),
        "the seat default is kept, not the defaults"
    );
    assert_eq!(bad.warnings.len(), 1, "one warning: {:?}", bad.warnings);
    let said = &bad.warnings[0];
    assert!(said.contains(&path.display().to_string()), "{said}");
    assert!(said.contains("line 4"), "the line is named: {said}");
    assert!(said.contains("not_a_seat_key"), "the key is named: {said}");
    assert!(said.contains("kept the settings from"), "{said}");
    assert!(said.contains("fix or remove the line"), "{said}");

    // Re-read by a session open, a compaction or a refresh: same error, no second warning.
    let again = LeticodeConfig::load_keeping_last_good(&path, Level::User);
    assert!(
        again.warnings.is_empty(),
        "one warning per distinct error: {:?}",
        again.warnings
    );
    assert_eq!(again.config.seat.default, Some(SeatDefault::Host));

    // And the good copy on disk carries the source path, its mtime and the sha of its bytes.
    let copy = env.dir.join("user.toml");
    assert!(copy.is_file(), "the good copy is at {}", copy.display());
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(env.dir.join("user.json")).unwrap()).unwrap();
    assert!(
        meta["path"].as_str().unwrap().contains("leticode.toml"),
        "{meta}"
    );
    assert!(meta["mtime"].as_u64().is_some(), "{meta}");
    assert_eq!(meta["sha256"].as_str().unwrap().len(), 64, "{meta}");
}

/// A fresh process with a half-written (truncated) file and a good copy on disk uses the
/// copy rather than the built-in defaults.
#[test]
fn a_fresh_process_with_a_truncated_file_uses_the_good_copy() {
    let env = GoodEnv::new("fresh_copy");
    let dir = project_dir("fresh_copy_cfg");
    let path = write_file(
        &dir,
        "main_model = \"glm-5.3-flash\"\n[seat]\ndefault = \"host\"\n",
    );
    let first = LeticodeConfig::load_keeping_last_good(&path, Level::User);
    assert_eq!(first.kept, Kept::File);
    assert!(env.dir.join("user.toml").is_file());

    // A half-saved file, and a process that has never held the good config in memory.
    std::fs::write(&path, "main_model = \"glm-5.3-flash\"\n[seat\ndefault = ").unwrap();
    forget_last_good();
    let after = LeticodeConfig::load_keeping_last_good(&path, Level::User);
    assert!(
        matches!(after.kept, Kept::LastGood { .. }),
        "the disk copy stands in: {:?}",
        after.kept
    );
    assert_eq!(after.config.main_model.as_deref(), Some("glm-5.3-flash"));
    assert_eq!(after.config.seat.default, Some(SeatDefault::Host));
    assert_eq!(after.warnings.len(), 1, "{:?}", after.warnings);
    assert!(
        after.warnings[0].contains("kept the settings from"),
        "{}",
        after.warnings[0]
    );
    assert!(after.error.is_some(), "the parse error is still reported");
}

/// A fresh process with a broken file and NO good copy falls back to the built-in defaults
/// exactly as before, and says so once.
#[test]
fn a_fresh_process_with_no_good_copy_falls_back_to_defaults() {
    let _env = GoodEnv::new("fresh_defaults");
    let dir = project_dir("fresh_defaults_cfg");
    let path = write_file(&dir, "main_model = \"glm-5.3-flash\"\n[seat\ndefault = ");
    forget_last_good();
    let loaded = LeticodeConfig::load_keeping_last_good(&path, Level::User);
    assert_eq!(loaded.kept, Kept::Defaults);
    assert!(loaded.config.main_model.is_none());
    assert!(loaded.config.provider.overrides.is_empty());
    assert!(loaded.config.seat.default.is_none());
    assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
    let said = &loaded.warnings[0];
    assert!(said.contains("no good copy to keep"), "{said}");
    assert!(said.contains("built-in defaults are in force"), "{said}");
    assert!(said.contains(&path.display().to_string()), "{said}");
    assert!(said.contains("line 2"), "{said}");
    let again = LeticodeConfig::load_keeping_last_good(&path, Level::User);
    assert!(
        again.warnings.is_empty(),
        "warned once: {:?}",
        again.warnings
    );
}

/// A clean edit updates the good copy, so the copy that stands in after a later break is the
/// last version that parsed rather than the first one ever seen.
#[test]
fn a_clean_edit_updates_the_good_copy() {
    let env = GoodEnv::new("clean_edit");
    let dir = project_dir("clean_edit_cfg");
    let path = write_file(&dir, "main_model = \"model-one\"\n");
    assert_eq!(
        LeticodeConfig::load_keeping_last_good(&path, Level::User)
            .config
            .main_model
            .as_deref(),
        Some("model-one")
    );
    std::fs::write(&path, "main_model = \"model-two\"\n").unwrap();
    let edited = LeticodeConfig::load_keeping_last_good(&path, Level::User);
    assert_eq!(edited.kept, Kept::File);
    assert_eq!(edited.config.main_model.as_deref(), Some("model-two"));
    let copy = std::fs::read_to_string(env.dir.join("user.toml")).unwrap();
    assert!(
        copy.contains("model-two") && !copy.contains("model-one"),
        "{copy}"
    );

    std::fs::write(&path, "main_model = \"\n").unwrap();
    forget_last_good();
    let kept = LeticodeConfig::load_keeping_last_good(&path, Level::User);
    assert_eq!(kept.config.main_model.as_deref(), Some("model-two"));
}

/// The project level has the same semantics - last good kept, one warning, and the on-disk
/// copy used by a fresh process.
#[test]
fn the_project_level_keeps_its_last_good_too() {
    let env = GoodEnv::new("project_level");
    let dir = project_dir("project_level_cfg");
    let path = write_file(
        &dir,
        "main_model = \"project-one\"\n[seat]\ndefault = \"host\"\n",
    );
    let first = LeticodeConfig::load_keeping_last_good(&path, Level::Project);
    assert_eq!(first.kept, Kept::File);
    let copies: Vec<String> = std::fs::read_dir(&env.dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        copies
            .iter()
            .any(|n| n.starts_with("project-") && n.ends_with(".toml")),
        "a per-path project good copy is written: {copies:?}"
    );

    std::fs::write(
        &path,
        "main_model = \"project-one\"\n[seat]\ndefault = \"host\"\nbad = 1\n",
    )
    .unwrap();
    let bad = LeticodeConfig::load_keeping_last_good(&path, Level::Project);
    assert!(matches!(bad.kept, Kept::LastGood { .. }), "{:?}", bad.kept);
    assert_eq!(bad.config.main_model.as_deref(), Some("project-one"));
    assert_eq!(bad.config.seat.default, Some(SeatDefault::Host));
    assert_eq!(bad.warnings.len(), 1, "{:?}", bad.warnings);
    assert!(bad.warnings[0].contains("bad"), "{}", bad.warnings[0]);

    forget_last_good();
    std::fs::write(&path, "[seat\ndefault = ").unwrap();
    let fresh = LeticodeConfig::load_keeping_last_good(&path, Level::Project);
    assert!(
        matches!(fresh.kept, Kept::LastGood { .. }),
        "{:?}",
        fresh.kept
    );
    assert_eq!(fresh.config.main_model.as_deref(), Some("project-one"));
    assert_eq!(fresh.config.seat.default, Some(SeatDefault::Host));
}

/// The permission bits a path carries, or `0` when there is no path to ask.
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).map_or(0, |m| m.permissions().mode() & 0o777)
}

/// Set the bits a test is standing in for: what an older build left under the box's umask.
fn set_mode(path: &Path, bits: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
}

/// A good copy is the operator's `leticode.toml` and can hold a key: the copy, its sidecar and the
/// directory holding them are created private, so no byte of them is ever readable by another
/// account and no temp of the write is left behind.
#[test]
fn the_good_copy_and_its_directory_are_created_private() {
    let env = GoodEnv::new("private_copy");
    // The first write: the directory does not exist until the copy goes into it.
    let _ = std::fs::remove_dir_all(&env.dir);
    let dir = project_dir("private_copy_cfg");
    let path = write_file(&dir, "main_model = \"glm-5.3-flash\"\n");
    assert_eq!(
        LeticodeConfig::load_keeping_last_good(&path, Level::User).kept,
        Kept::File
    );
    assert_eq!(mode(&env.dir), 0o700, "a directory of config copies");
    assert_eq!(mode(&env.dir.join("user.toml")), 0o600, "the copy");
    assert_eq!(mode(&env.dir.join("user.json")), 0o600, "the sidecar");
    let left = std::fs::read_dir(&env.dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(
        left.iter().all(|n| !n.contains(".tmp")),
        "no temp left: {left:?}"
    );
}

/// The copies an older build wrote under the default umask are group-readable. The next load
/// tightens them and says so once, naming what it found and what it made it.
#[test]
fn a_group_readable_good_copy_is_made_private_and_said() {
    let env = GoodEnv::new("tighten_copy");
    let dir = project_dir("tighten_copy_cfg");
    let path = write_file(&dir, "main_model = \"glm-5.3-flash\"\n");
    assert_eq!(
        LeticodeConfig::load_keeping_last_good(&path, Level::User).kept,
        Kept::File
    );
    // What the old build left: a world-readable copy and a group-readable directory.
    set_mode(&env.dir.join("user.toml"), 0o664);
    set_mode(&env.dir.join("user.json"), 0o664);
    set_mode(&env.dir, 0o755);
    forget_last_good();
    let loaded = LeticodeConfig::load_keeping_last_good(&path, Level::User);
    assert_eq!(
        loaded.kept,
        Kept::File,
        "the file still parses; the warning is about its copy"
    );
    assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
    let said = &loaded.warnings[0];
    assert!(said.contains("user.toml"), "{said}");
    assert!(said.contains("0664"), "the mode it found is named: {said}");
    assert!(said.contains("readable by others"), "{said}");
    assert_eq!(mode(&env.dir.join("user.toml")), 0o600);
    assert_eq!(mode(&env.dir.join("user.json")), 0o600);
    assert_eq!(mode(&env.dir), 0o700);
    // Once per process, like every other warning here.
    assert!(
        LeticodeConfig::load_keeping_last_good(&path, Level::User)
            .warnings
            .is_empty(),
        "warned once"
    );
}

/// A broken file is reported to a transcript, a log and `/mcp`, and the line it broke at can be the
/// one holding a server's token.
#[test]
fn a_broken_header_line_is_named_and_never_quoted() {
    let dir = project_dir("mcp_broken_header");
    let path = write_file(
        &dir,
        "[mcp.knowledge]\nurl = \"https://h/mcp\"\n\
         headers = { Authorization = \"Bearer fake-mcp-token-0123\"\n",
    );
    for level in [Level::User, Level::Project] {
        let e = LeticodeConfig::load_as(&path, level).unwrap_err();
        assert!(!e.contains("fake-mcp-token"), "{e}");
        assert!(e.contains("line 3") && e.contains(FILE_NAME), "{e}");
    }
}

/// With the quoted line gone, a value of the wrong type still says which key holds it.
#[test]
fn a_wrong_type_still_names_its_key_and_line() {
    let dir = project_dir("wrong_type_key");
    let path = write_file(&dir, "# a comment\nmain_model = 3\n");
    let e = LeticodeConfig::load_as(&path, Level::User).unwrap_err();
    assert!(e.contains("line 2") && e.contains("main_model"), "{e}");
}

/// A printed config says which headers and variables a server has, never what they hold.
#[test]
fn a_printed_mcp_table_shows_no_header_or_env_value() {
    let dir = project_dir("mcp_debug");
    let path = write_file(
        &dir,
        "[mcp.knowledge]\nurl = \"https://h/mcp\"\n\
         headers = { Authorization = \"Bearer fake-mcp-token-0123\", X-Api-Key = \"fake-api-key-0123\" }\n\
         [mcp.local]\ncommand = \"srv\"\nenv = { SRV_TOKEN = \"fake-env-token-0123\" }\n",
    );
    let printed = format!("{:?}", LeticodeConfig::load_as(&path, Level::User).unwrap());
    for secret in ["fake-mcp-token", "fake-api-key", "fake-env-token"] {
        assert!(!printed.contains(secret), "{printed}");
    }
    for name in ["Authorization", "X-Api-Key", "SRV_TOKEN", "https://h/mcp"] {
        assert!(printed.contains(name), "{name}: {printed}");
    }
}

/// A token written where its file's path belongs is refused without being repeated.
#[test]
fn a_token_in_place_of_its_files_path_is_not_echoed() {
    let dir = project_dir("mcp_token_as_path");
    let path = write_file(
        &dir,
        "[mcp.a]\nurl = \"https://h/mcp\"\ntoken_file = \"fake-mcp-token-0123\"\n",
    );
    let e = LeticodeConfig::load(&path).unwrap_err();
    assert!(
        e.contains("`token_file`") && e.contains("absolute path"),
        "{e}"
    );
    assert!(!e.contains("fake-mcp-token"), "{e}");
}

/// A variable that cannot be expanded is described, not quoted: its default can be the secret.
#[test]
fn a_bad_variable_in_a_header_does_not_echo_its_default() {
    let vars = |_: &str| None;
    for bad in [
        "Bearer ${TOKEN:-fake-mcp-token-0123",
        "Bearer ${TOKEN:-${B}fake-mcp-token-0123}",
        "Bearer ${TO KEN:-fake-mcp-token-0123}",
    ] {
        let e = mcp_expand(bad, &vars).unwrap_err();
        assert!(!e.contains("fake-mcp-token"), "{e}");
    }
}
