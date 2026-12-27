//! `letibot door` holds a provider's rounds on this box, says what is held and releases it.

#[test]
fn a_door_is_held_listed_and_released_from_a_shell() {
    let dir = letibot_testenv::TempDir::new("letibot-door");
    let run = |args: &[&str]| {
        let out = letibot_testenv::command(env!("CARGO_BIN_EXE_letibot-multi"))
            .arg("door")
            .args(args)
            .env("HOME", dir.path())
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("USER", "someone")
            .output()
            .expect("letibot-multi runs");
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.code(),
            String::from_utf8_lossy(&said).trim().to_string(),
        )
    };
    assert_eq!(run(&[]), (Some(0), "no door is held".into()));

    let (code, said) = run(&["hold", "glm", "--for", "20m", "--why", "router restart"]);
    assert_eq!(code, Some(0), "{said}");
    for word in ["`glm`", "someone", "router restart", "0 round(s) waiting"] {
        assert!(said.contains(word), "{word}: {said}");
    }
    assert!(run(&["ls"]).1.contains("`glm` is held by someone"));

    assert_eq!(run(&["release", "glm"]).0, Some(0));
    assert_eq!(run(&["ls"]).1, "no door is held");
    for refused in [
        vec!["release", "glm"],
        vec!["hold", "no-such-door"],
        vec!["hold", "glm", "--for"],
        vec!["hold", "glm", "--for", "3h"],
        vec!["frobnicate"],
    ] {
        let (code, said) = run(&refused);
        assert_eq!(code, Some(2), "{refused:?}: {said}");
    }
}
