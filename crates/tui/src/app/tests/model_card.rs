//! The model card: two levels, a search field of its own, and one line per model with the window
//! and the two rates in columns.

use super::*;

/// The card as this daemon sends it: the choices with a facts line each, which providers hold a key,
/// which need none, the doors' catalogues, and the models the store says were used last. One fixture
/// for every test, so no test reads a row from a frame another test spelled differently.
struct Wire {
    now: &'static str,
    models: Vec<(&'static str, &'static str)>,
    keyed: Vec<&'static str>,
    keyless: Vec<&'static str>,
    doors: Vec<(&'static str, &'static str)>,
    recent: Vec<&'static str>,
    /// The daemon's `models.labels` row, one per choice; empty for a daemon that publishes none.
    labels: Vec<&'static str>,
    /// What the daemon says THIS session's subagents run on (`subagents.model`): `inherit` until the
    /// operator chose one, which is what every daemon before the scope said by saying nothing at all.
    subagents: &'static str,
}

impl Default for Wire {
    fn default() -> Wire {
        Wire {
            now: "deepseek/deepseek-flash",
            models: vec![
                ("local", "this daemon's own server — no key, no meter"),
                (
                    "deepseek/deepseek-flash",
                    "128k window · $0.15 in / $0.6 out per M",
                ),
                (
                    "deepseek/deepseek-v4-pro",
                    "1M window · $0.6 in / $2.2 out per M",
                ),
                ("glm/glm-5.3", "200k window · $0.4 in / $1.6 out per M"),
                (
                    "gemini/gemini-4-hydrogen",
                    "1M window · $1 in / $4 out per M",
                ),
            ],
            keyed: vec!["deepseek", "glm"],
            keyless: vec!["local"],
            doors: vec![
                ("deepseek", "deepseek"),
                ("glm", "zhipuai"),
                ("gemini", "google"),
            ],
            recent: Vec::new(),
            labels: Vec::new(),
            subagents: "inherit",
        }
    }
}

impl Wire {
    fn frame(&self) -> ServerFrame {
        let row = |key: &str, value: &str, choices: Vec<String>| {
            letibot_sessionlog::protocol::SettingRow {
                key: key.into(),
                value: value.into(),
                source: String::new(),
                editable: String::new(),
                choices,
                tools: Vec::new(),
            }
        };
        ServerFrame::Settings {
            rows: vec![
                row(
                    "model",
                    self.now,
                    self.models.iter().map(|(n, _)| (*n).to_string()).collect(),
                ),
                row(
                    letibot_sessionlog::protocol::MODEL_FACTS_KEY,
                    "the vendored snapshot",
                    self.models.iter().map(|(_, f)| (*f).to_string()).collect(),
                ),
                row(
                    letibot_sessionlog::protocol::MODEL_LABELS_KEY,
                    "",
                    self.labels.iter().map(|l| (*l).to_string()).collect(),
                ),
                row(
                    letibot_sessionlog::protocol::MODEL_DOORS_KEY,
                    "one door per preset",
                    self.doors.iter().map(|(d, c)| format!("{d} {c}")).collect(),
                ),
                row(
                    letibot_sessionlog::protocol::MODEL_KEYS_KEY,
                    &self.keyed.join(","),
                    Vec::new(),
                ),
                row(
                    letibot_sessionlog::protocol::MODEL_KEYLESS_KEY,
                    &self.keyless.join(","),
                    Vec::new(),
                ),
                row(
                    letibot_sessionlog::protocol::MODEL_RECENT_KEY,
                    &self.recent.join(","),
                    Vec::new(),
                ),
                row(
                    letibot_sessionlog::protocol::SUBAGENT_MODEL_KEY,
                    self.subagents,
                    Vec::new(),
                ),
            ],
        }
    }
}

/// The card open on a daemon that sent `wire`.
fn card(wire: &Wire) -> App {
    let mut a = app();
    a.session_id = "s1".into();
    a.apply(wire.frame());
    assert_eq!(a.command("models"), Some(Action::Settings));
    assert!(a.pick == Some(Pick::Model), "the card did not open");
    a
}

/// The card's own rows. `App::screen` mixes them with the head's header and the conversation, and
/// what these tests are about is the card.
fn rows(a: &App, w: usize) -> Vec<String> {
    a.model_card_layout(w).0
}

/// The index of the first row holding `needle`.
fn row_of(rows: &[String], needle: &str) -> Option<usize> {
    rows.iter().position(|l| l.contains(needle))
}

/// The provider rows in the order the cursor walks them: the keys, not the labels, so a provider
/// spelled by its catalogue is comparable.
fn provider_order(a: &App) -> Vec<String> {
    a.model_rows()
        .1
        .iter()
        .filter_map(|t| match t {
            Take::Provider { key, .. } => Some(key.clone()),
            _ => None,
        })
        .collect()
}

/// The cursor on the row that names `name`: the tests count rows the way a reader arrows to them.
fn cursor_on(a: &mut App, name: &str) {
    let (_, takes) = a.model_rows();
    a.mode_sel = takes
        .iter()
        .position(|t| t.name() == name)
        .unwrap_or_else(|| panic!("no row for {name}: {:?}", takes));
}

/// `/models` opens on what answers now, then what was used, then a row per provider carrying the
/// facts a choice between providers is made on - and the query field above all of it.
#[test]
fn the_card_opens_on_the_model_answering_now_and_a_row_per_provider() {
    let wire = Wire {
        recent: vec!["glm/glm-5.3"],
        ..Wire::default()
    };
    let a = card(&wire);
    let rows = rows(&a, 110);
    let all = rows.join("\n");
    // The search field is the card's own first line, and says which level it is on.
    assert!(rows[0].contains('⌕'), "no search field: {all}");
    assert!(rows[0].contains("4 providers"), "{all}");
    let now = row_of(&rows, "deepseek/deepseek-flash").expect("the model in force");
    assert!(
        rows[now].contains('●'),
        "the current model is not marked: {all}"
    );
    let recent = row_of(&rows, "glm/glm-5.3").expect("the recent group");
    assert!(
        recent > now,
        "the recent rows do not come after the one in force: {all}"
    );
    for provider in ["local", "deepseek", "glm"] {
        assert!(
            all.contains(provider),
            "no {provider} row on the card: {all}"
        );
    }
    // A provider this box can take comes before one it cannot, the daemon's own server leads, and
    // the unkeyed ones are one row.
    assert_eq!(
        provider_order(&a),
        vec!["local", "deepseek", "zhipuai", NOT_CONNECTED],
        "{all}"
    );
    // Every provider row is under the heading, not above it.
    let heading = row_of(&rows, "providers").expect("the providers heading");
    assert!(
        row_of(&rows, "no key needed").unwrap() > heading,
        "a provider row is above its heading: {all}"
    );
    // The four facts of a provider row.
    let deepseek = &rows[row_of(&rows, "keyed").expect("the deepseek row")];
    assert!(deepseek.contains("deepseek"), "{deepseek}");
    assert!(deepseek.contains("2 models"), "{deepseek}");
    assert!(
        deepseek.contains("$0.15–$0.6 /M"),
        "no price range: {deepseek}"
    );
    let folded = &rows[row_of(&rows, "not connected").expect("the folded row")];
    assert!(folded.contains("1 provider"), "{folded}");
    assert!(
        !all.contains("gemini"),
        "an unkeyed provider has a row of its own: {all}"
    );
    // The daemon's own server has no catalogue row, so its price column says what it is.
    let local = &rows[row_of(&rows, "no key needed").expect("the local row")];
    assert!(local.contains("no meter"), "{local}");
}

/// The done-test: whatever the number of models behind them, the card without a query is one screen
/// - the providers are rows, and a provider's models are drawn only once it is opened.
#[test]
fn the_card_without_a_query_fits_one_screen_whatever_the_model_count() {
    let mut wire = Wire {
        models: vec![("local", "this daemon's own server — no key, no meter")],
        ..Wire::default()
    };
    for provider in ["deepseek", "glm"] {
        for i in 0..18 {
            let name: &'static str =
                Box::leak(format!("{provider}/{provider}-model-{i}").into_boxed_str());
            wire.models
                .push((name, "1M window · $0.15 in / $0.6 out per M"));
        }
    }
    for provider in [
        "gemini",
        "openai",
        "anthropic",
        "kimi-code",
        "grok",
        "kimi-coding",
        "glm-coding-cn",
    ] {
        let name: &'static str = Box::leak(format!("{provider}/default-1").into_boxed_str());
        wire.models.push((name, "1M window · $1 in / $4 out per M"));
    }
    let mut a = card(&wire);
    let screen = a.screen(150, 45);
    let all = screen.join("\n");
    assert!(
        !all.contains("out of view"),
        "the card needed more than a screen: {all}"
    );
    let card_rows = rows(&a, 150);
    let has_row = |rows: &[String], provider: &str| {
        rows.iter()
            .any(|l| l.split_whitespace().any(|w| w == provider))
    };
    for provider in ["deepseek", "glm"] {
        assert!(
            has_row(&card_rows, provider),
            "no {provider} row: {}",
            card_rows.join("\n")
        );
    }
    assert!(
        card_rows.iter().any(|l| l.contains("7 providers")),
        "the unkeyed providers are not one row: {}",
        card_rows.join("\n")
    );
    cursor_on(&mut a, "not connected");
    assert_eq!(a.key(Key::Enter), None);
    let folded = rows(&a, 150);
    for provider in ["gemini", "openai", "glm-coding-cn"] {
        assert!(
            has_row(&folded, provider),
            "no {provider} row under `not connected`: {}",
            folded.join("\n")
        );
    }
    a.key(Key::Esc);
    // Nothing behind a provider is drawn until it is opened: 36 models are two rows here.
    assert!(
        !all.contains("deepseek-model-7"),
        "the models are drawn without opening a provider: {all}"
    );
    assert!(
        all.contains("18 models"),
        "no count on a provider row: {all}"
    );
}

/// Enter on a provider opens its models, one line each with the window and the two rates in
/// columns; Enter on one of them switches the session - an `Action::Slash`, which is a verb the
/// composer never sees.
#[test]
fn a_provider_opens_onto_its_models_and_enter_switches_to_one() {
    let mut a = card(&Wire::default());
    cursor_on(&mut a, "deepseek");
    assert_eq!(
        a.key(Key::Enter),
        None,
        "opening a provider is not a switch"
    );
    assert_eq!(a.model_open.as_deref(), Some("deepseek"));
    let opened = rows(&a, 120);
    let all = opened.join("\n");
    assert!(
        all.contains("deepseek-flash"),
        "the provider did not open: {all}"
    );
    assert!(all.contains("window"), "no column labels: {all}");
    assert!(all.contains("in /M"), "no rate labels: {all}");
    assert!(
        all.contains("$0.15"),
        "the rates are not on the rows: {all}"
    );
    assert!(
        !all.contains("glm-5.3"),
        "another provider's models are drawn too: {all}"
    );
    assert!(
        opened[row_of(&opened, "deepseek-flash").expect("the row")].contains('●'),
        "the model in force is not marked: {all}"
    );
    // The rows are the bare model names: the provider is the heading.
    assert!(
        !all.contains("deepseek/deepseek-flash"),
        "the switch name is drawn under a heading that already names the provider: {all}"
    );
    // Enter on a model that is not the one in force switches to it.
    cursor_on(&mut a, "deepseek/deepseek-v4-pro");
    match a.key(Key::Enter) {
        Some(Action::Slash { line }) => assert_eq!(line, "models deepseek/deepseek-v4-pro"),
        other => panic!("a model row left as {other:?}"),
    }
    assert!(a.pick.is_none(), "taking a model closes the card");
    assert!(
        a.pending_prompts.is_empty(),
        "the switch reached the transcript as a message: {:?}",
        a.pending_prompts
    );
    assert!(
        a.editor.text().is_empty(),
        "the switch went through the composer: {:?}",
        a.editor.text()
    );
}

/// While a turn is in flight, Enter on a model asks the daemon WHEN, through the question door:
/// the line carries `when`, and the card is the reply. With nothing running the line is the plain
/// switch it has always been.
#[test]
fn enter_on_a_model_while_a_turn_runs_asks_when_and_otherwise_switches() {
    let mut a = card(&Wire::default());
    cursor_on(&mut a, "deepseek");
    a.key(Key::Enter);
    cursor_on(&mut a, "deepseek/deepseek-v4-pro");
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    assert!(a.turn_busy(), "the turn is in flight");
    match a.key(Key::Enter) {
        Some(Action::Slash { line }) => {
            assert_eq!(
                line, "models deepseek/deepseek-v4-pro when",
                "the picker asks when"
            )
        }
        other => panic!("a model row left as {other:?}"),
    }
    assert!(
        a.notice
            .as_deref()
            .is_some_and(|n| n.contains("the card asks when")),
        "the notice says what the Enter did: {:?}",
        a.notice
    );
    // And with nothing running, the same Enter is today's line.
    let mut a = card(&Wire::default());
    cursor_on(&mut a, "deepseek");
    a.key(Key::Enter);
    cursor_on(&mut a, "deepseek/deepseek-v4-pro");
    match a.key(Key::Enter) {
        Some(Action::Slash { line }) => assert_eq!(line, "models deepseek/deepseek-v4-pro"),
        other => panic!("a model row left as {other:?}"),
    }
}

/// A provider this box holds no key for does not open: taking it asks for the key, which is the one
/// thing that would make its models reachable.
#[test]
fn an_unkeyed_provider_asks_for_its_key_instead_of_opening() {
    let mut a = card(&Wire::default());
    cursor_on(&mut a, "not connected");
    assert_eq!(a.key(Key::Enter), None);
    assert_eq!(a.model_open.as_deref(), Some(NOT_CONNECTED));
    cursor_on(&mut a, "gemini");
    assert_eq!(a.key(Key::Enter), None);
    assert_eq!(
        a.model_open.as_deref(),
        Some(NOT_CONNECTED),
        "an unkeyed provider opened"
    );
    let ask = a.key_ask.clone().expect("no key card");
    assert_eq!(ask.provider, "gemini");
    assert_eq!(ask.choice, "gemini/gemini-4-hydrogen");
    assert!(
        a.notice.clone().unwrap_or_default().contains("no key held"),
        "{:?}",
        a.notice
    );
}

/// Whichever provider the daemon lists first, the one this box holds a key for leads at level one,
/// and a query both match ranks its hit above the unkeyed one's.
#[test]
fn a_keyed_provider_sorts_above_an_unkeyed_one_unfiltered_and_in_a_search() {
    let wire = Wire {
        now: "zeta/coder-x",
        models: vec![
            ("acme/coder-x", "1M window · $1 in / $4 out per M"),
            ("zeta/coder-x", "1M window · $1 in / $4 out per M"),
        ],
        keyed: vec!["zeta"],
        keyless: Vec::new(),
        doors: vec![("acme", "acme"), ("zeta", "zeta")],
        recent: Vec::new(),
        labels: Vec::new(),
        subagents: "inherit",
    };
    let mut a = card(&wire);
    assert_eq!(provider_order(&a), vec!["zeta", NOT_CONNECTED]);
    typed(&mut a, "coder");
    let names: Vec<String> = a
        .model_rows()
        .1
        .iter()
        .map(|t| t.name().to_string())
        .collect();
    assert_eq!(names, vec!["zeta/coder-x", "acme/coder-x"]);
}

/// Esc and left step back one level at a time - the query, then the provider, then the card - so a
/// reader who typed something never loses the card on the first press.
#[test]
fn esc_steps_back_a_level_at_a_time_and_clearing_the_query_keeps_the_level() {
    let mut a = card(&Wire::default());
    cursor_on(&mut a, "deepseek");
    a.key(Key::Enter);
    assert_eq!(a.model_open.as_deref(), Some("deepseek"));
    typed(&mut a, "flash");
    assert_eq!(a.model_query, "flash");
    assert!(!a.model_rows().0.is_empty());
    a.key(Key::Esc);
    assert_eq!(a.model_query, "", "esc did not clear the query first");
    assert_eq!(
        a.model_open.as_deref(),
        Some("deepseek"),
        "the level was lost"
    );
    // Left is the same step.
    a.key(Key::Left);
    assert_eq!(a.model_open, None, "left did not go back");
    assert!(
        a.pick == Some(Pick::Model),
        "the card closed from level one"
    );
    a.key(Key::Esc);
    assert!(a.pick.is_none(), "esc at the top did not close the card");
}

/// Typing at either level is one ranked list across every provider, each row carrying its provider;
/// a model name is full of digits, so a digit narrows and never marks a row.
#[test]
fn a_query_is_one_ranked_list_across_every_provider() {
    let mut a = card(&Wire::default());
    typed(&mut a, "pro");
    let rows = rows(&a, 120);
    let all = rows.join("\n");
    assert!(all.contains("deepseek/deepseek-v4-pro"), "{all}");
    assert!(
        row_of(&rows, "deepseek/deepseek-v4-pro").unwrap() > 0,
        "the hit replaced the search field: {all}"
    );
    assert!(
        !all.contains("providers"),
        "the levels are not replaced by the list: {all}"
    );
    // A digit is a query character: it narrows, and Enter takes the row it leaves.
    for _ in 0..3 {
        a.key(Key::Backspace);
    }
    typed(&mut a, "5.3");
    assert!(a.pick == Some(Pick::Model), "a digit answered the card");
    match a.key(Key::Enter) {
        Some(Action::Slash { line }) => assert_eq!(line, "models glm/glm-5.3"),
        other => panic!("the digit took {other:?}"),
    }
}

/// The ranking table: exact before prefix, prefix before a word's start, a word's start before
/// anywhere, anywhere before a scattering.
#[test]
fn the_ranking_is_a_table_from_exact_to_a_scattering() {
    let names = [
        "deepseek/deepseek-v4-pro",
        "gemini/lyria-3-pro-preview",
        "glm/glm-approach",
        "glm/pro",
        "glm/prodigy",
    ];
    let mut tiers: Vec<(u8, &str)> = names
        .iter()
        .filter_map(|n| rank(n, "pro").map(|t| (t, *n)))
        .collect();
    tiers.sort();
    // `glm/pro` is the model part exactly, `prodigy` starts with it, `v4-pro` and
    // `lyria-3-pro-preview` each start a word, and `approach` merely contains it. Nothing here
    // needs the scattering.
    assert_eq!(tiers[0], (0, "glm/pro"), "{tiers:?}");
    assert_eq!(tiers[1], (1, "glm/prodigy"), "{tiers:?}");
    assert_eq!(tiers.last().map(|t| t.0), Some(3), "{tiers:?}");
    assert!(
        !tiers.iter().any(|t| t.0 == crate::app::SUBSEQUENCE),
        "{tiers:?}"
    );
    // `flash` starts a word; `dflash` is only its letters in order.
    assert_eq!(rank("deepseek/deepseek-flash", "flash"), Some(2));
    assert_eq!(rank("deepseek/deepseek-flash", "dflash"), Some(4));
    // A name that begins with what was typed beats one that only contains it.
    assert!(rank("deepseek/deepseek", "deep") < rank("glm/glm-xdeep", "deep"));
    // Nothing that is not there at all.
    assert_eq!(rank("glm/glm-5.3", "zzz"), None);
}

/// The done-tests as behaviour: `pro` puts `deepseek-v4-pro` first, and `flash` shows only the rows
/// whose name contains it - a scattering is a fallback and never a companion.
#[test]
fn pro_comes_first_and_flash_shows_only_what_contains_it() {
    let wire = Wire {
        models: vec![
            (
                "gemini/lyria-3-pro-preview",
                "1M window · $1 in / $4 out per M",
            ),
            (
                "deepseek-anthropic/deepseek-flash",
                "128k window · $0.15 in / $0.6 out per M",
            ),
            (
                "deepseek/deepseek-v4-pro",
                "1M window · $0.6 in / $2.2 out per M",
            ),
            (
                "deepseek/deepseek-flash",
                "128k window · $0.15 in / $0.6 out per M",
            ),
            ("glm/glm-5.3", "200k window · $0.4 in / $1.6 out per M"),
        ],
        doors: vec![
            ("deepseek", "deepseek"),
            ("deepseek-anthropic", "deepseek"),
            ("gemini", "google"),
            ("glm", "zhipuai"),
        ],
        now: "deepseek/deepseek-flash",
        ..Wire::default()
    };
    let mut a = card(&wire);
    typed(&mut a, "pro");
    match a.key(Key::Enter) {
        Some(Action::Slash { line }) => {
            assert_eq!(line, "models deepseek/deepseek-v4-pro", "the top hit")
        }
        other => panic!("`pro` took {other:?}"),
    }

    let mut a = card(&wire);
    typed(&mut a, "flash");
    let (_, takes) = a.model_rows();
    let shown: Vec<String> = takes.iter().map(|t| t.name().to_string()).collect();
    assert_eq!(
        shown,
        vec!["deepseek/deepseek-flash".to_string()],
        "`flash` shows more than the names that contain it"
    );
    assert!(shown[0].contains("flash"));
}

/// A model the daemon offers behind two doors is one row: both levels count models, and the door is
/// chosen inside the provider that serves them.
#[test]
fn a_model_behind_two_doors_is_one_row_and_tab_chooses_the_door() {
    let wire = Wire {
        models: vec![
            (
                "deepseek/deepseek-flash",
                "128k window · $0.15 in / $0.6 out per M",
            ),
            (
                "deepseek-anthropic/deepseek-flash",
                "128k window · $0.15 in / $0.6 out per M",
            ),
            (
                "deepseek/deepseek-v4-pro",
                "1M window · $0.6 in / $2.2 out per M",
            ),
            (
                "deepseek-anthropic/deepseek-v4-pro",
                "1M window · $0.6 in / $2.2 out per M",
            ),
        ],
        doors: vec![("deepseek", "deepseek"), ("deepseek-anthropic", "deepseek")],
        now: "deepseek/deepseek-flash",
        ..Wire::default()
    };
    let mut a = card(&wire);
    let providers = a.model_card().providers;
    assert_eq!(providers.len(), 1, "{providers:?}");
    assert_eq!(providers[0].models.len(), 2, "{:?}", providers[0].models);
    assert_eq!(providers[0].doors, vec!["deepseek", "deepseek-anthropic"]);
    let all = rows(&a, 120).join("\n");
    assert!(all.contains("2 models"), "{all}");
    // Opening it names both doors and the key that moves between them.
    cursor_on(&mut a, "deepseek");
    a.key(Key::Enter);
    let all = rows(&a, 120).join("\n");
    assert!(all.contains("2 doors"), "{all}");
    assert!(all.contains("tab"), "the key is not named: {all}");
    a.key(Key::Tab);
    let (_, takes) = a.model_rows();
    let named: Vec<&str> = takes.iter().map(|t| t.name()).collect();
    assert_eq!(
        named,
        vec![
            "deepseek-anthropic/deepseek-flash",
            "deepseek-anthropic/deepseek-v4-pro"
        ],
        "{named:?}"
    );
}

/// A daemon that sent no door row is drawn by the names it did send: one provider per prefix, so an
/// older daemon loses the folding and nothing else.
#[test]
fn without_the_doors_row_every_prefix_is_its_own_provider() {
    let wire = Wire {
        doors: Vec::new(),
        ..Wire::default()
    };
    let a = card(&wire);
    let providers = a.model_card().providers;
    let labels: Vec<&str> = providers.iter().map(|p| p.label.as_str()).collect();
    assert_eq!(
        labels,
        vec!["local", "deepseek", "glm", "gemini"],
        "{labels:?}"
    );
}

/// At most five models are named as recent, the model in force is not one of them (it has a row of
/// its own above), and a model the daemon no longer offers is not named at all.
#[test]
fn the_recent_group_holds_five_and_never_the_model_in_force() {
    let mut wire = Wire {
        recent: vec![
            "deepseek/deepseek-flash",
            "glm/glm-5.3",
            "gemini/gemini-4-hydrogen",
            "local",
            "deepseek/deepseek-v4-pro",
            "gemini/gemini-4-hydrogen",
        ],
        ..Wire::default()
    };
    let a = card(&wire);
    let first = a.model_card();
    assert_eq!(first.recent.len(), 4, "{:?}", first.recent);
    assert!(
        !first.recent.iter().any(|r| r == "deepseek/deepseek-flash"),
        "the model in force is in the recent group: {:?}",
        first.recent
    );

    // A daemon that names a model the catalogue has dropped leaves the group short rather than
    // drawing a switch it would refuse.
    wire.recent = vec!["gone/retired"];
    let b = card(&wire);
    assert!(
        b.model_card().recent.is_empty(),
        "{:?}",
        b.model_card().recent
    );
}

/// One line per model, with the window and the two rates as columns that line up, and the labels
/// that say which column is which.
#[test]
fn a_models_window_and_rates_are_columns_that_line_up() {
    let mut a = card(&Wire::default());
    a.model_open = Some("deepseek".into());
    let rows = rows(&a, 120);
    let all = rows.join("\n");
    let at = |needle: &str| {
        rows.iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no row with {needle}: {all}"))
    };
    let flash = &rows[at("deepseek-flash")];
    let pro = &rows[at("deepseek-v4-pro")];
    assert!(flash.contains("128k"), "{flash}");
    assert!(pro.contains("1M"), "{pro}");
    // Both windows END in one column, and so do both input rates: that is what makes two rows
    // comparable without reading them.
    let end_of = |line: &str, needle: &str| {
        visible_width(&line[..line.find(needle).expect("the needle") + needle.len()])
    };
    assert_eq!(
        end_of(flash, "128k"),
        end_of(pro, "1M"),
        "the windows do not line up:\n{flash}\n{pro}"
    );
    assert_eq!(
        end_of(flash, "$0.15"),
        end_of(pro, "$0.6"),
        "the input rates do not line up:\n{flash}\n{pro}"
    );
    assert!(
        at("in /M") < at("deepseek-flash"),
        "the labels are not above the rows: {all}"
    );
}

/// The characters that matched are tinted, which is how a reader sees why a row is in the list.
#[test]
fn the_matched_characters_are_highlighted() {
    let mut a = card(&Wire::default());
    a.cfg.color = true;
    typed(&mut a, "pro");
    let all = rows(&a, 120).join("\n");
    assert!(
        all.contains("\u{1b}[30;43mpro"),
        "the match is not tinted: {all:?}"
    );
}

/// The plan's use the daemon read for this session's door: on that provider's row and its open
/// heading, and in the status row whether or not a turn runs.
#[test]
fn the_plans_usage_is_on_its_provider_row_and_the_status_row() {
    let mut a = card(&Wire::default());
    let ServerFrame::Settings { mut rows } = Wire::default().frame() else {
        unreachable!()
    };
    rows.push(letibot_sessionlog::protocol::SettingRow {
        key: letibot_sessionlog::protocol::MODEL_USAGE_KEY.into(),
        value: "5h 44% · resets 07:07".into(),
        source: "deepseek usage endpoint".into(),
        editable: String::new(),
        choices: vec!["deepseek".into()],
        tools: Vec::new(),
    });
    a.apply(ServerFrame::Settings { rows });
    let shown = rows_of(&a);
    let deepseek = &shown[row_of(&shown, "keyed").expect("the deepseek row")];
    assert!(deepseek.contains("5h 44% · resets 07:07"), "{deepseek}");
    let glm = shown
        .iter()
        .find(|l| l.contains("glm"))
        .expect("the glm row");
    assert!(!glm.contains("44%"), "another door's row: {glm}");
    assert!(
        a.turn_status(120).contains("5h 44% · resets 07:07"),
        "idle status row: {:?}",
        a.turn_status(120)
    );
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    assert!(
        a.turn_status(120).contains("5h 44% · resets 07:07"),
        "a running turn's row: {:?}",
        a.turn_status(120)
    );
    cursor_on(&mut a, "deepseek");
    a.model_card_enter();
    assert!(
        rows_of(&a)
            .iter()
            .any(|l| l.contains("deepseek · keyed") && l.contains("5h 44%")),
        "{:?}",
        rows_of(&a)
    );
}

/// The usage reading leads the status row, so the spinner and the clock changing width never move
/// it, and a narrow row cuts the activity before the reading.
#[test]
fn the_usage_reading_is_at_column_0_and_a_narrow_row_cuts_the_activity_first() {
    let used = "5h 83% · resets 23:15 (4m ago)";
    let mut a = card(&Wire::default());
    let ServerFrame::Settings { mut rows } = Wire::default().frame() else {
        unreachable!()
    };
    rows.push(letibot_sessionlog::protocol::SettingRow {
        key: letibot_sessionlog::protocol::MODEL_USAGE_KEY.into(),
        value: used.into(),
        source: String::new(),
        editable: String::new(),
        choices: vec!["deepseek".into()],
        tools: Vec::new(),
    });
    a.apply(ServerFrame::Settings { rows });
    assert_eq!(a.turn_status(120), used, "idle: the reading alone");
    a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
    let wide = a.turn_status(120);
    let activity = wide
        .strip_prefix(&format!("{used} · "))
        .unwrap_or_else(|| panic!("the reading leads a running turn's row: {wide:?}"));
    assert!(
        !activity.trim().is_empty(),
        "the activity follows: {wide:?}"
    );
    let narrow_w = rano::width::text::width(used) + 6;
    let narrow = a.turn_status(narrow_w);
    assert!(
        narrow.starts_with(used),
        "the reading stays whole: {narrow:?}"
    );
    assert!(
        rano::width::text::width(&narrow) <= narrow_w,
        "fits {narrow_w}: {narrow:?}"
    );
    assert!(
        !narrow.contains(activity),
        "the activity is what is cut: {narrow:?}"
    );
    assert_eq!(a.turn_status(rano::width::text::width(used)), used);
}

fn rows_of(a: &App) -> Vec<String> {
    rows(a, 140)
}

/// The usage figure takes the colour of the thresholds its window reached: faint under the first,
/// a warning past it, a failure past the second, idle or in a turn.
#[test]
fn the_usage_figure_changes_colour_at_its_thresholds() {
    use rano::render::Role;
    let role_of = |level: &str, turn: bool| {
        let mut a = card(&Wire::default());
        let ServerFrame::Settings { mut rows } = Wire::default().frame() else {
            unreachable!()
        };
        rows.push(letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::protocol::MODEL_USAGE_KEY.into(),
            value: "5h 82% · resets 07:07".into(),
            source: String::new(),
            editable: String::new(),
            choices: vec!["deepseek".into(), level.into()],
            tools: Vec::new(),
        });
        a.apply(ServerFrame::Settings { rows });
        if turn {
            a.apply(ServerFrame::Event(env(1, testing::turn_started("t1"))));
        }
        let line = a.turn_line(120);
        line.spans
            .iter()
            .find(|s| s.content.contains("82%"))
            .map(|s| s.style.top())
            .expect("the figure")
    };
    for turn in [false, true] {
        assert_eq!(role_of("0", turn), Role::Faint);
        assert_eq!(role_of("1", turn), Role::Warning);
        assert_eq!(role_of("2", turn), Role::Failure);
    }
}

/// The usage row carries its read time, so the head draws the age as it grows between publishes:
/// a reading published fresh reads its age ten minutes on, and a fresh one reads none.
#[test]
fn the_usage_age_is_drawn_from_its_read_time() {
    let now: u64 = 1_794_000_000_000;
    let shown = |value: &str, at_ms: u64| {
        let mut a = card(&Wire::default());
        let ServerFrame::Settings { mut rows } = Wire::default().frame() else {
            unreachable!()
        };
        rows.push(letibot_sessionlog::protocol::SettingRow {
            key: letibot_sessionlog::protocol::MODEL_USAGE_KEY.into(),
            value: value.into(),
            source: String::new(),
            editable: String::new(),
            choices: vec![
                "deepseek".into(),
                "0".into(),
                at_ms.to_string(),
                "120000".into(),
            ],
            tools: Vec::new(),
        });
        a.apply(ServerFrame::Settings { rows });
        a.clock(now);
        a.turn_status(120)
    };
    assert_eq!(
        shown("5h 83% · resets 23:15", now - 10 * 60_000 - 5_000),
        "5h 83% · resets 23:15 (10m ago)"
    );
    // The age baked in at the publish is replaced, not repeated.
    assert_eq!(
        shown("5h 83% · resets 23:15 (4m ago)", now - 3 * 3_600_000),
        "5h 83% · resets 23:15 (3h ago)"
    );
    assert_eq!(shown("5h 83% · resets 23:15", now), "5h 83% · resets 23:15");
}

/// The card open on the default wire plus the daemon's `models.price` row with `lines`.
fn card_with_prices(lines: &[&str]) -> App {
    let mut a = card(&Wire::default());
    let ServerFrame::Settings { mut rows } = Wire::default().frame() else {
        unreachable!()
    };
    rows.push(letibot_sessionlog::protocol::SettingRow {
        key: letibot_sessionlog::protocol::MODEL_PRICE_KEY.into(),
        value: String::new(),
        source: String::new(),
        editable: String::new(),
        choices: lines.iter().map(|l| (*l).to_string()).collect(),
        tools: Vec::new(),
    });
    a.apply(ServerFrame::Settings { rows });
    a
}

/// A door whose price moves with the hour says it on the models a reader is choosing between, in
/// the warning register while the expensive hours run; a door whose price does not move says `flat`
/// once, beside its own name, rather than beside every model it has.
#[test]
fn the_picker_says_the_price_of_the_hour_per_model_and_flat_once_per_door() {
    use letibot_ui::painter::Sgr;
    use rano::render::Role;
    let mut a = card_with_prices(&[
        "deepseek 1 PEAK until 18:30",
        "glm 3 flat",
        "gemini 3 flat",
        "local 3 flat",
    ]);
    // Level two: deepseek's own models, each carrying the window it would be taken in.
    a.model_open = Some("deepseek".into());
    let models = rows(&a, 120);
    let all = models.join("\n");
    for model in ["deepseek-flash", "deepseek-v4-pro"] {
        let row = models
            .iter()
            .find(|l| l.contains(model))
            .unwrap_or_else(|| panic!("no {model} row: {all}"));
        assert!(row.contains("PEAK until 18:30"), "{row}");
    }
    // Level one: `flat` is the door's own line, and it is not repeated on a model's row.
    a.model_open = None;
    let providers = rows(&a, 140);
    let all = providers.join("\n");
    let glm = providers
        .iter()
        .find(|l| l.contains("glm") && l.contains("keyed"))
        .unwrap_or_else(|| panic!("no glm row: {all}"));
    assert!(glm.ends_with("flat"), "{glm}");
    // The daemon's own server has no model list to hang a door on, and is still a door whose price
    // does not move: the row named by its label says so once.
    let local = providers
        .iter()
        .find(|l| l.contains("local") && l.contains("key"))
        .unwrap_or_else(|| panic!("no local row: {all}"));
    assert!(local.ends_with("flat"), "{local}");
    let deepseek = providers
        .iter()
        .find(|l| l.contains("deepseek") && l.contains("keyed"))
        .unwrap_or_else(|| panic!("no deepseek row: {all}"));
    assert!(deepseek.contains("PEAK until 18:30"), "{deepseek}");
    assert!(!deepseek.contains("flat"), "{deepseek}");
    // And the register is the warning's, read off the drawn row.
    a.cfg.color = true;
    let painted = rows(&a, 140).join("\n");
    assert!(
        painted.contains(a.cfg.palette().sgr(Role::Warning)),
        "the expensive window is drawn as a warning"
    );
}

/// The picker's reading of a name is not the header's and does not change with it: every row the
/// card lists is the daemon's switch name, `door/model` unless the door IS `local`, so a bare name
/// here really is the daemon's own server - which is why `App::door_of` stays the picker's reader
/// and the header has one of its own ([`App::header_door`]).
#[test]
fn the_picker_reads_a_qualified_name_by_its_door_and_a_bare_one_as_local() {
    assert_eq!(App::door_of("deepseek/deepseek-flash"), "deepseek");
    assert_eq!(App::door_of("glm/glm-5.3"), "glm");
    assert_eq!(App::door_of("local"), "local");
    // And the row the card draws is that spelling's: the daemon's own row always carries
    // `local 3 flat` beside a peak door, and `local`'s presence takes nothing from deepseek's.
    let mut a = card_with_prices(&["deepseek 1 PEAK until 18:30", "glm 3 flat", "local 3 flat"]);
    a.model_open = Some("deepseek".into());
    let models = rows(&a, 120);
    let all = models.join("\n");
    for model in ["deepseek-flash", "deepseek-v4-pro"] {
        let row = models
            .iter()
            .find(|l| l.contains(model))
            .unwrap_or_else(|| panic!("no {model} row: {all}"));
        assert!(row.contains("PEAK until 18:30"), "{row}");
        assert!(!row.contains("flat"), "{row}");
    }
}

/// The card open on the default wire plus the daemon's `models.limits` row with `lines`.
fn card_with_limits(lines: &[&str]) -> App {
    let mut a = card(&Wire::default());
    let ServerFrame::Settings { mut rows } = Wire::default().frame() else {
        unreachable!()
    };
    rows.push(letibot_sessionlog::protocol::SettingRow {
        key: letibot_sessionlog::protocol::MODEL_LIMITS_KEY.into(),
        value: String::new(),
        source: String::new(),
        editable: String::new(),
        choices: lines.iter().map(|l| (*l).to_string()).collect(),
        tools: Vec::new(),
    });
    a.apply(ServerFrame::Settings { rows });
    a
}

fn provider_line(a: &App, door: &str) -> String {
    rows_of(a)
        .into_iter()
        .find(|l| l.contains(door) && l.contains("keyed"))
        .unwrap_or_else(|| panic!("no {door} row: {:?}", rows_of(a)))
}

fn provider_role(a: &App, door: &str) -> rano::render::Role {
    a.model_card()
        .providers
        .into_iter()
        .find(|p| p.doors.iter().any(|d| d == door))
        .map(|p| p.usage_role)
        .expect("the provider")
}

/// Every door's reading is on its own row, coloured by its thresholds, and a limited one says until
/// when, as a failure.
#[test]
fn the_picker_draws_each_doors_reading_and_a_limited_one() {
    use rano::render::Role;
    let a = card_with_limits(&[
        "deepseek 1 5h 81% · resets 00:07 · week 40%",
        "glm 2 limited until 21:00",
    ]);
    let deepseek = provider_line(&a, "deepseek");
    assert!(
        deepseek.contains("5h 81% · resets 00:07 · week 40%"),
        "{deepseek}"
    );
    assert_eq!(provider_role(&a, "deepseek"), Role::Warning);
    let glm = provider_line(&a, "glm");
    assert!(glm.contains("limited until 21:00"), "{glm}");
    assert!(!glm.contains("81%"), "another door's figure: {glm}");
    assert_eq!(provider_role(&a, "glm"), Role::Failure);
}

#[test]
fn a_billing_refusal_shows_no_balance() {
    let a = card_with_limits(&["glm 2 no balance (1113) - will refuse"]);
    let glm = provider_line(&a, "glm");
    assert!(glm.contains("no balance (1113) - will refuse"), "{glm}");
    assert_eq!(provider_role(&a, "glm"), rano::render::Role::Failure);
}

/// A door the daemon knows nothing of draws nothing: no figure, no limit, no guess.
#[test]
fn a_provider_with_no_reading_shows_nothing() {
    let a = card_with_limits(&["glm 0 5h 10%"]);
    let deepseek = provider_line(&a, "deepseek");
    for word in ["%", "limited", "balance", "resets"] {
        assert!(!deepseek.contains(word), "{word} in {deepseek}");
    }
    let bare = card(&Wire::default());
    let line = provider_line(&bare, "glm");
    assert!(!line.contains('%'), "{line}");
}

#[test]
fn a_stale_reading_shows_its_age() {
    let a = card_with_limits(&["deepseek 0 5h 20% · resets 07:07 (30m ago)"]);
    let deepseek = provider_line(&a, "deepseek");
    assert!(
        deepseek.contains("5h 20% · resets 07:07 (30m ago)"),
        "{deepseek}"
    );
}

/// Opening the card asks the daemon to poll only when it echoed the feature: an older daemon has
/// no such frame.
#[test]
fn the_picker_asks_for_a_poll_only_from_a_daemon_that_echoed_it() {
    let a = card(&Wire::default());
    assert!(!a.queued.contains(&Action::PollUsage), "{:?}", a.queued);
    let mut a = app();
    a.session_id = "s1".into();
    a.apply(Wire::default().frame());
    a.apply(ServerFrame::Features {
        accepted: vec![letibot_sessionlog::FEATURE_USAGE_POLL.into()],
    });
    assert_eq!(a.command("models"), Some(Action::Settings));
    assert!(a.queued.contains(&Action::PollUsage), "{:?}", a.queued);
}

/// The card says which scope it applies to, at every opening: `this conversation` - or `this child`
/// when the head is standing in a subagent's own session - and, on Tab, `all subagents of <session>`.
/// Nobody has to guess where a choice landed, and the standing verb is named beside it.
#[test]
fn the_model_card_says_which_scope_a_choice_applies_to() {
    let wire = Wire {
        subagents: "inherit",
        ..Wire::default()
    };
    let mut a = card(&wire);
    let first = rows(&a, 110);
    let all = first.join("\n");
    assert!(
        a.model_scope_line()
            .contains("applies to: this conversation"),
        "{all}"
    );
    assert!(
        all.contains("applies to: this conversation"),
        "the scope is drawn on the card and not only in a field: {all}"
    );
    assert!(
        all.contains("/default-model"),
        "and it names the verb that owns the standing choice: {all}"
    );
    // Tab at the top level walks the scope; under a provider it still walks the doors.
    a.key(Key::Tab);
    assert_eq!(a.model_scope, ModelScope::Subagents);
    assert!(
        a.model_scope_line()
            .contains("applies to: all subagents of"),
        "{}",
        a.model_scope_line()
    );
    let redrawn = rows(&a, 110);
    let all = redrawn.join("\n");
    assert!(
        all.contains("this session's subagents: the running ones are told"),
        "the consequence line is the children's, not the conversation's: {all}"
    );
    assert!(
        !all.contains("this conversation only, from the next turn"),
        "and the conversation's line is gone: {all}"
    );
    a.key(Key::Tab);
    assert_eq!(
        a.model_scope,
        ModelScope::Conversation,
        "Tab is a walk, not a toggle on"
    );

    // A head standing in a SUBAGENT's session: the conversation scope is that child, and it says so.
    let mut a = card(&wire);
    let mut sub = brief("s-sub", "the child", true);
    sub.parent_session_id = Some("s1".into());
    a.apply(ServerFrame::Sessions {
        sessions: vec![sub],
        current: "s-sub".into(),
        created: None,
        archived: Vec::new(),
    });
    a.session_id = "s-sub".into();
    assert!(a.in_a_subagent(), "the fixture's session has a parent");
    assert!(
        a.model_scope_line().contains("this child"),
        "{}",
        a.model_scope_line()
    );
    a.key(Key::Tab);
    assert!(
        a.model_scope_line().contains("all subagents of the child"),
        "{}",
        a.model_scope_line()
    );
}

/// Taking a row in the subagents scope sends the flag, and in the conversation scope does not: the
/// line is what the daemon reads the scope from, so a card that drew one scope and sent another
/// would be the guessing this scope exists to remove.
#[test]
fn taking_a_model_for_the_subagents_sends_the_scope_flag() {
    let wire = Wire::default();
    let mut a = card(&wire);
    let Some(Action::Slash { line }) = a.take_pick("glm/glm-5.3".into()) else {
        panic!("taking a model row is a slash line");
    };
    assert_eq!(
        line, "models glm/glm-5.3",
        "the conversation's scope is the plain line it always was"
    );

    // The subagents' scope, and the SAME row: one flag, and the secret says whose model it is.
    let mut a = card(&wire);
    a.model_scope = ModelScope::Subagents;
    let said = a.take_pick("glm/glm-5.3".into());
    let Some(Action::Slash { line }) = said else {
        panic!("taking a model row is a slash line");
    };
    assert_eq!(line, "models glm/glm-5.3 --subagents");
    // And what the operator was told names the scope too.
    let notice = a.notice.clone().unwrap_or_default();
    assert!(
        notice.contains("switching all subagents of"),
        "the `say` names what moved: {notice}"
    );
}

/// What the cursor and the `← now` mark sit on follow the SCOPE: a session that chose a model for
/// its subagents opens that scope ON it, and `inherit` is a value the card can mark at all.
#[test]
fn the_subagents_scope_marks_what_that_scope_is_on() {
    let wire = Wire {
        subagents: "glm/glm-5.3",
        ..Wire::default()
    };
    let mut a = card(&wire);
    a.model_scope = ModelScope::Subagents;
    let (drawn, _, takes) = a.model_card_rows();
    assert_eq!(drawn.now.as_deref(), Some("glm/glm-5.3"));
    assert_eq!(a.model_scope_current(), "glm/glm-5.3");
    assert_eq!(
        takes.get(a.mode_sel).map(|t| t.name().to_string()),
        Some("glm/glm-5.3".to_string()),
        "the cursor seeded on this scope's model, not the conversation's"
    );
    assert_eq!(
        a.model_rows().1[a.mode_sel].name(),
        "glm/glm-5.3",
        "and the mark is on the row the cursor is"
    );
    // A session that chose nothing: `inherit` is the value, and the card draws it as one.
    let mut still = card(&Wire::default());
    still.model_scope = ModelScope::Subagents;
    assert_eq!(still.model_scope_current(), "inherit");
}

/// Claude Code is one provider row, keyless, that opens onto its models; each row is drawn by the
/// daemon's label with its facts beside it; `claude`, `opus` and `sonnet` find them; and Enter on one
/// switches by the NAME, with no key asked for.
#[test]
fn claude_code_rows_are_listed_labelled_searchable_and_takeable() {
    const FACTS: &str =
        "Claude Code (`claude -p`): runs its own tools, on the operator's Claude plan";
    let wire = Wire {
        models: vec![
            ("local", "this daemon's own server — no key, no meter"),
            ("claude", FACTS),
            ("claude/opus5.6", FACTS),
            ("claude/opus5.5", FACTS),
            ("claude/sonnet5.6", FACTS),
        ],
        keyed: Vec::new(),
        keyless: vec!["local", "claude"],
        doors: Vec::new(),
        labels: vec![
            "",
            "Claude Code",
            "Claude Code · opus5.6",
            "Claude Code · opus5.5",
            "Claude Code · sonnet5.6",
        ],
        ..Wire::default()
    };
    let mut a = card(&wire);
    // Level one: one `claude` row, ready and keyless, holding every Claude Code model.
    assert_eq!(
        provider_order(&a),
        vec!["local", "claude"],
        "keyless rows first"
    );
    let level_one = rows(&a, 140).join("\n");
    assert!(level_one.contains("no key needed"), "{level_one}");
    cursor_on(&mut a, "claude");
    assert!(
        a.key(Key::Enter).is_none(),
        "a ready provider opens, it does not switch"
    );
    assert_eq!(a.model_open.as_deref(), Some("claude"));
    let open = rows(&a, 140).join("\n");
    assert!(
        open.contains("claude · this box's own · 4 models"),
        "{open}"
    );
    for label in [
        "Claude Code · opus5.6",
        "Claude Code · opus5.5",
        "Claude Code · sonnet5.6",
    ] {
        assert!(open.contains(label), "{label} is not drawn: {open}");
    }
    assert!(
        open.contains(&FACTS.replace('`', "")),
        "the facts are the description: {open}"
    );

    // The search finds them by the engine and by a family, and draws the label.
    for (query, want) in [("claude", 4), ("opus", 2), ("sonnet", 1)] {
        typed(&mut a, query);
        let (_, takes) = a.model_rows();
        assert_eq!(takes.len(), want, "{query}: {:?}", takes);
        assert!(
            takes
                .iter()
                .all(|t| matches!(t, Take::Model { name, .. } if name.starts_with("claude"))),
            "{query}: {:?}",
            takes
        );
        let drawn = rows(&a, 140).join("\n");
        assert!(drawn.contains("Claude Code · "), "{query}: {drawn}");
        a.key(Key::Esc);
    }
    // Enter on one switches by the name, and no key is asked for: Claude Code is keyless.
    cursor_on(&mut a, "claude/opus5.5");
    match a.key(Key::Enter) {
        Some(Action::Slash { line }) => assert_eq!(line, "models claude/opus5.5"),
        other => panic!("a Claude Code row left as {other:?}"),
    }
    assert!(
        a.key_ask.is_none(),
        "no key is held for Claude Code, and none is asked for"
    );
}
