use leticode_config::{LeticodeConfig, Level, WebSearchMode};

fn write(test: &str, text: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "letibot-websearch-cfg-{}-{test}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("leticode.toml");
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn web_search_sources_mode_and_merge_are_read() {
    let user = LeticodeConfig::load_as(
        &write(
            "user",
            "[web_search]\nsources = [\"brave\", \"deepseek\"]\nmode = \"blend\"\n",
        ),
        Level::User,
    )
    .expect("user");
    assert_eq!(
        user.web_search.sources,
        Some(vec!["brave".to_string(), "deepseek".to_string()])
    );
    assert_eq!(user.web_search.mode, Some(WebSearchMode::Blend));

    let project = LeticodeConfig::load_as(
        &write(
            "project",
            "[web_search]\nsources = [\"deepseek\"]\nmode = \"fallback\"\n",
        ),
        Level::Project,
    )
    .expect("project");
    let merged = user.overridden_by(&project);
    assert_eq!(
        merged.web_search.sources,
        Some(vec!["deepseek".to_string()])
    );
    assert_eq!(merged.web_search.mode, Some(WebSearchMode::Fallback));

    let quiet = LeticodeConfig::load_as(&write("quiet", ""), Level::Project).expect("quiet");
    let kept = user.overridden_by(&quiet);
    assert_eq!(kept.web_search.mode, Some(WebSearchMode::Blend));
    assert_eq!(
        kept.web_search.sources,
        Some(vec!["brave".to_string(), "deepseek".to_string()])
    );
}

#[test]
fn a_bad_web_search_value_is_refused_by_name() {
    for (text, want) in [
        ("[web_search]\nsources = [\"bing\"]\n", "bing"),
        ("[web_search]\nsources = [\"brave\", \"brave\"]\n", "twice"),
        ("[web_search]\nsources = []\n", "empty"),
        ("[web_search]\nmode = \"race\"\n", "race"),
        ("[web_search]\nnetwork = true\n", "not a key"),
    ] {
        let why =
            LeticodeConfig::load_as(&write("bad", text), Level::Project).expect_err("refused");
        assert!(why.contains(want), "{why}");
    }
}
