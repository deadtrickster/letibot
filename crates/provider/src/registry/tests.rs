use super::*;
use crate::presets::{ANTHROPIC, DEEPSEEK};

fn file(tag: &str, body: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("letibot-registry-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join("providers.toml");
    std::fs::write(&f, body).unwrap();
    f
}

fn no_env(_: &str) -> Option<String> {
    None
}

/// An entry with a built-in's name and only `url` moves the URL and leaves every other fact.
#[test]
fn a_deepseek_entry_with_only_a_url_changes_the_url_and_nothing_else() {
    let f = file(
        "deepseek-url",
        "[provider.deepseek]\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    let p = r.find("deepseek").unwrap();
    assert_eq!(p.url, "http://127.0.0.1:9/v1/chat/completions");
    assert_eq!(p.origin, Origin::Changed);
    let same = Preset {
        url: p.url,
        origin: Origin::Changed,
        ..DEEPSEEK
    };
    assert_eq!(*p, same);
    // The built-in's aliases still reach it, and the table's own constant is untouched.
    assert_eq!(r.find("DeepSeek").unwrap().url, p.url);
    assert_eq!(DEEPSEEK.url, "https://api.deepseek.com/chat/completions");
    assert!(r.faults().is_empty(), "{:?}", r.faults());
}

/// A wire this build does not speak is refused by name, with the file and the key, and the
/// other doors still answer.
#[test]
fn an_unknown_protocol_is_refused_naming_the_file_and_the_key() {
    let f = file(
        "bad-protocol",
        "[provider.grpcproxy]\nprotocol = \"grpc\"\nurl = \"http://127.0.0.1:9\"\nmodel = \"m\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    let why = r.find("grpcproxy").unwrap_err();
    assert!(why.contains(&f.display().to_string()), "{why}");
    assert!(why.contains("[provider.grpcproxy] protocol"), "{why}");
    assert!(why.contains("chat-completions"), "{why}");
    assert_eq!(r.faults(), vec![why]);
    assert_eq!(r.find("deepseek").unwrap(), &DEEPSEEK);
}

/// `refused` is the one question a reader that keeps its last good answer asks: a missing file and
/// a whole one are `None`, a file that will not parse is the parser's sentence, and one with a
/// refused door names it - the two halves `read` folds into "the built-ins" and "not this door".
#[test]
fn refused_names_why_a_file_cannot_be_read_or_nothing() {
    let whole = file(
        "refused-whole",
        "[provider.myproxy]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\n",
    );
    assert_eq!(refused(Some(&whole)), None);
    // A missing file is no doors of the operator's, not a fault.
    assert_eq!(refused(Some(&whole.with_extension("gone"))), None);
    let broken = file("refused-broken", "[provider.myproxy\n");
    let why = refused(Some(&broken)).expect("the parser's sentence");
    assert!(why.contains(&broken.display().to_string()), "{why}");
    let typo = file(
        "refused-typo",
        "[provider.myproxy]\nprotocol = \"grpc\"\nurl = \"http://127.0.0.1:9\"\nmodel = \"m\"\n",
    );
    let why = refused(Some(&typo)).expect("the door's own refusal");
    assert!(why.contains("[provider.myproxy] protocol"), "{why}");
}

/// A fleet runs several builds at once, so the file a NEWER build writes must stay readable
/// by an older daemon. A key this build has never heard of, in a known `[provider.<name>]`, is
/// said and ignored; the door and every key it does read are used.
#[test]
fn an_unknown_key_in_a_known_section_is_ignored_and_said_once() {
    let f = file(
        "future-key",
        "[provider.darwin-spark1]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"darwin\"\nwindow = 262144\n\
         max_concurrent = 3\nquantum_tunnel = \"yes\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    let p = r
        .find("darwin-spark1")
        .expect("the door loads with a key this build does not read");
    assert_eq!(p.url, "http://127.0.0.1:9/v1/chat/completions");
    assert_eq!(
        p.window(None, &crate::catalogue::Catalogue::default()),
        Some(262144),
        "the keys this build reads are used"
    );
    assert_eq!(
        r.max_concurrent("darwin-spark1"),
        Some(3),
        "a key this build DOES read is honoured beside the one it does not"
    );
    assert!(r.faults().is_empty(), "{:?}", r.faults());
    // One sentence, for the one key this build has never heard of.
    assert_eq!(
        r.warnings().join("\n"),
        format!(
            "{}: [provider.darwin-spark1] quantum_tunnel: {IGNORED}",
            f.display()
        ),
        "{:?}",
        r.warnings()
    );
    // Said once: a model switch and every between-rounds follow read this file again, and the
    // second read says nothing new.
    let said = r.said().to_vec();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains(&f.display().to_string()), "{}", said[0]);
    assert!(
        said[0].contains("[provider.darwin-spark1] quantum_tunnel"),
        "{}",
        said[0]
    );
    let again = Registry::read_with(Some(&f), &no_env);
    assert_eq!(again.warnings(), &said[..], "the fact is still known");
    assert!(
        again.said().is_empty(),
        "and is not said twice: {:?}",
        again.said()
    );
    // The same question asked of the file rather than of one read of it: nothing to refuse, and
    // nothing this read has not already said - the fresh-only half of `refused_and_ignored`, which
    // is what makes the session's warning row one per key rather than one per edit.
    let (faults, unsaid) = refused_and_ignored(Some(&f));
    assert_eq!(faults, None, "{faults:?}");
    assert!(
        unsaid.is_empty(),
        "the process has said them already: {unsaid:?}"
    );
}

/// The strict half of the same rule: a person checking the file on purpose is refused a key this
/// build does not read, in the words the runtime refusal used - so a typo is still caught.
#[test]
fn the_explicit_check_refuses_a_key_this_build_does_not_read() {
    let f = file(
        "check-unknown",
        "[provider.myproxy]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9\"\n\
         model = \"m\"\nquantum_tunnel = \"yes\"\n",
    );
    // The daemon reads the file; the check does not.
    assert!(lookup("myproxy", Some(&f)).is_ok());
    assert_eq!(refused(Some(&f)), None, "a runtime read is not refused");
    let why = check_with(Some(&f), &no_env).expect("the check refuses it");
    assert!(why.contains("[provider.myproxy] quantum_tunnel"), "{why}");
    assert!(why.contains("not a key this reads"), "{why}");
    // And through the door a person's check comes through: `config propose` holds a proposed
    // `providers.toml` to `keys::validate_text`.
    let text = std::fs::read_to_string(&f).unwrap();
    let why = crate::keys::validate_text(&text).expect_err("the key is refused there too");
    assert!(why.contains("[provider.myproxy] quantum_tunnel"), "{why}");
    // A file with nothing wrong passes the check.
    let clean = file(
        "check-clean",
        "[provider.clean]\nprotocol = \"responses\"\nurl = \"http://x\"\nmodel = \"m\"\n",
    );
    assert_eq!(check_with(Some(&clean), &no_env), None);
}

/// Leniency is for a key this build has never heard of and nothing else: a key it knows with a
/// value it cannot read is refused by name at runtime, exactly as before, and warned about as
/// nothing.
#[test]
fn a_value_this_build_cannot_read_for_a_known_key_is_still_refused() {
    let f = file(
        "wrong-type",
        "[provider.badflag]\nprotocol = \"chat-completions\"\nurl = \"http://x\"\nmodel = \"m\"\ncache_key = \"yes\"\n\n\
         [provider.badwindow]\nprotocol = \"chat-completions\"\nurl = \"http://x\"\nmodel = \"m\"\nwindow = \"wide\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    for (name, key) in [("badflag", "cache_key"), ("badwindow", "window")] {
        let why = r.find(name).unwrap_err();
        assert!(why.contains(&format!("[provider.{name}] {key}")), "{why}");
    }
    assert!(r.warnings().is_empty(), "{:?}", r.warnings());
    assert_eq!(
        check_with(Some(&f), &no_env).expect("the check refuses them too"),
        r.faults().join("\n"),
        "the check refuses the same doors and nothing more"
    );
}

/// What leniency does NOT reach: a section that is not a `[provider.<name>]` is not read as a door
/// at all, and a `[provider.<name>]` with no preset behind it is a NEW door that still has to name
/// its wire - both today's behaviour.
#[test]
fn an_unknown_section_is_no_door_and_a_new_door_still_names_its_wire() {
    let f = file(
        "unknown-section",
        "[fleet.spark]\nquantum_tunnel = \"yes\"\n\n[provider.unbuilt]\nurl = \"http://x\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    assert!(
        r.warnings().is_empty(),
        "a section that is no door says nothing about its keys: {:?}",
        r.warnings()
    );
    assert!(r.find("spark").is_err(), "a stray section is no door");
    let why = r.find("unbuilt").unwrap_err();
    assert!(why.contains("[provider.unbuilt] protocol"), "{why}");
}

/// A new door takes the four facts a request needs. A key this build does not read is no longer
/// one of the things that refuses it - see
/// `an_unknown_key_in_a_known_section_is_ignored_and_said_once`.
#[test]
fn a_new_door_is_built_from_its_entry_and_its_listed_keys() {
    let f = file(
        "new-door",
        "[provider.myproxy]\nprotocol = \"anthropic-messages\"\nurl = \"https://proxy.lan/v1/messages\"\n\
         model = \"k3\"\nfixed = [\"temperature\", \"top_p\"]\naliases = [\"mp\"]\nwindow = 262144\n\n\
         [provider.typo]\nprotocol = \"responses\"\nurl = \"https://x\"\nmodle = \"m\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    let p = r.find("mp").unwrap();
    assert!(
        std::ptr::eq(p, r.find("MyProxy").unwrap()),
        "a name is matched without case"
    );
    assert_eq!(p.name, "myproxy");
    assert_eq!(p.protocol, Protocol::AnthropicMessages);
    assert_eq!(p.key_env, "MYPROXY_API_KEY");
    assert_eq!(p.fixed_sampling, ["temperature", "top_p"]);
    assert_eq!(p.catalogue_id, "");
    assert_eq!(p.origin, Origin::Config);
    assert_eq!(
        p.window(None, &crate::catalogue::Catalogue::default()),
        Some(262144)
    );
    // An entry with the typo `modle` is refused for what it never said: no `model`.
    let why = r.find("typo").unwrap_err();
    assert!(why.contains("[provider.typo] model"), "{why}");
    assert!(r.warnings().iter().any(|w| w.contains("modle")), "{r:?}");
    // Read again, the same facts are the same door: interning, not a second leak.
    let again = Registry::read_with(Some(&f), &no_env)
        .find("myproxy")
        .unwrap();
    assert!(std::ptr::eq(p, again));
}

/// A base URL defines a door of its own; without one, the built-in is what it was.
#[test]
fn a_base_url_variable_defines_an_env_door_and_its_absence_defines_none() {
    let env = |v: &str| match v {
        "ANTHROPIC_BASE_URL" => Some("https://api.kimi.ai/coding/".to_string()),
        "ANTHROPIC_MODEL" => Some("k3.1-pro".to_string()),
        "OPENAI_BASE_URL" => Some("http://127.0.0.1:4000/v1".to_string()),
        "LETIBOT_OPENAI_PROTOCOL" => Some("responses".to_string()),
        _ => None,
    };
    let r = Registry::read_with(None, &env);
    let a = r.find("env-anthropic").unwrap();
    assert_eq!(a.url, "https://api.kimi.ai/coding/v1/messages");
    assert_eq!(a.fallback_model, "k3.1-pro");
    assert_eq!(a.key_env, "ANTHROPIC_API_KEY");
    assert_eq!(a.alt_envs, ["ANTHROPIC_AUTH_TOKEN"]);
    assert_eq!(a.origin, Origin::Env("ANTHROPIC_BASE_URL"));
    let o = r.find("env-openai").unwrap();
    assert_eq!(o.protocol, Protocol::Responses);
    assert_eq!(o.url, "http://127.0.0.1:4000/v1/responses");
    assert_eq!(r.find("anthropic").unwrap(), &ANTHROPIC);

    let none = Registry::read_with(None, &no_env);
    assert!(none.find("env-anthropic").is_err());
    assert_eq!(none.find("anthropic").unwrap(), &ANTHROPIC);
}

/// A door no catalogue carries is unpriced with no known window, never free or some default size.
#[test]
fn a_door_with_no_catalogue_says_unpriced_and_window_unknown() {
    let f = file(
        "facts",
        "[provider.myproxy]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9\"\nmodel = \"m\"\n",
    );
    let p = Registry::read_with(Some(&f), &no_env)
        .find("myproxy")
        .unwrap();
    let cat = crate::catalogue::Catalogue::default();
    let line = p.facts_line("m", &cat, &BTreeMap::new());
    assert!(line.contains("unpriced"), "{line}");
    assert!(line.contains("window unknown"), "{line}");
    assert!(line.contains("providers.toml"), "{line}");
}

/// The endpoint's own listing, read off a loopback stub with the door's key.
#[test]
fn a_door_lists_its_models_from_its_own_endpoint() {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = std::sync::Arc::new(Mutex::new(String::new()));
    let saw = seen.clone();
    std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(conn.try_clone().unwrap());
        let mut head = String::new();
        loop {
            let mut l = String::new();
            if reader.read_line(&mut l).unwrap_or(0) == 0 || l.trim().is_empty() {
                break;
            }
            head.push_str(&l);
        }
        *saw.lock().unwrap() = head;
        let body = r#"{"data":[{"id":"zeta"},{"id":"alpha"}]}"#;
        let _ = write!(
            conn,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
    });
    let f = file(
        "listing",
        &format!(
            "[provider.myproxy]\nprotocol = \"chat-completions\"\n\
             url = \"http://{addr}/v1/chat/completions\"\nmodel = \"m\"\n"
        ),
    );
    let p = Registry::read_with(Some(&f), &no_env)
        .find("myproxy")
        .unwrap();
    let creds = crate::keys::Credentials {
        key: "sk-stub".into(),
        from: "test".into(),
        prices: BTreeMap::new(),
        url: None,
    };
    assert_eq!(fetch_models(p, &creds).unwrap(), ["alpha", "zeta"]);
    let head = seen.lock().unwrap().clone();
    assert!(head.starts_with("GET /v1/models "), "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("authorization: bearer sk-stub"),
        "{head}"
    );
}

/// `usage` is preset data like any other: set on a new door, cleared on a built-in by an empty
/// value, and refused when it is neither a path nor a URL.
#[test]
fn a_usage_endpoint_is_declared_cleared_or_refused() {
    let f = file(
        "usage",
        "[provider.myplan]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\nusage = \"/v1/usages\"\n\n\
         [provider.kimi-code]\nusage = \"\"\n\n\
         [provider.badplan]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9\"\n\
         model = \"m\"\nusage = \"usages\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    assert_eq!(r.find("myplan").unwrap().usage_url, Some("/v1/usages"));
    assert_eq!(r.find("kimi-code").unwrap().usage_url, None);
    assert!(crate::presets::KIMI_CODE.usage_url.is_some());
    let why = r.find("badplan").unwrap_err();
    assert!(why.contains("[provider.badplan] usage"), "{why}");
}

/// `[provider.<name>]` in the reference is exactly `KEYS`, and an entry setting every listed
/// key is a door.
#[test]
fn the_provider_table_is_listed() {
    use letibot_config_ref::{files::PROVIDERS, probe};
    let t = PROVIDERS.table("provider.<name>").unwrap();
    let keys: std::collections::BTreeSet<&str> = KEYS.iter().copied().collect();
    assert_eq!(keys, probe::keys_of(t));
    let mut body = String::from("[provider.probe]\n");
    for k in t.keys {
        body.push_str(&format!("{} = {}\n", k.key, k.example));
    }
    let f = file("reference", &body);
    assert!(
        lookup("probe", Some(&f)).is_ok(),
        "{:?}",
        lookup("probe", Some(&f)).err()
    );
}

/// The cache keys say what the page did not, and a number out of range is refused by name
/// rather than moving a keep-warm quietly. An entry that says nothing leaves the transcribed record
/// in force, and `keep_warm = false` is the door's own word that it is never worth a request.
#[test]
fn the_cache_keys_override_the_record_and_a_bad_number_is_refused() {
    let f = file(
        "cache",
        "[provider.kimi-code]\ncache_ttl_s = 3600\ncached_price_per_mille = 50\nkeep_warm = false\n\n\
         [provider.mysrv]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\
         model = \"m\"\nhosting = \"self\"\ncache_ttl_s = 900\n\n\
         [provider.badttl]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\
         model = \"m\"\ncache_ttl_s = 0\n\n\
         [provider.badratio]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\
         model = \"m\"\ncached_price_per_mille = 1200\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    assert_eq!(r.cache_ttl_s("kimi-code"), Some(3600));
    assert_eq!(r.cached_price_per_mille("kimi-code"), Some(50));
    assert_eq!(r.keep_warm("kimi-code"), Some(false));
    assert_eq!(r.cache_ttl_s("mysrv"), Some(900));
    // A door the file says nothing about keeps the page's answer, silence included.
    assert_eq!(r.cache_ttl_s("deepseek"), None);
    for (name, key) in [
        ("badttl", "cache_ttl_s"),
        ("badratio", "cached_price_per_mille"),
    ] {
        let why = r.find(name).unwrap_err();
        assert!(why.contains(&format!("[provider.{name}] {key}")), "{why}");
    }
    // The merged rule is the operator's number over the page's, and it is the number the keep-warm
    // budget is read from: a twentieth buys twenty keeps per re-prefill.
    let rule = crate::cache_rules::rule("kimi-code", Some(&f)).expect("kimi-code has a record");
    assert_eq!(rule.ttl_s, Some(3600));
    assert_eq!(rule.cached_per_mille, 50);
    assert_eq!(rule.keep_warm_budget(), Some(20));
}

/// Quirks are keys: an entry over a built-in changes only what it names, and a bad value is
/// refused with the file and the key.
#[test]
fn compat_keys_change_a_door_and_bad_values_are_refused() {
    let f = file(
        "compat",
        "[provider.glm]\neffort_field = \"reasoning_effort\"\neffort_levels = [\"off\", \"low\", \"high\", \"max\"]\n\n\
         [provider.plain]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\
         model = \"m\"\njson_object = true\nmax_tokens_field = \"max_completion_tokens\"\n\n\
         [provider.badecho]\nprotocol = \"chat-completions\"\nurl = \"http://x\"\nmodel = \"m\"\nreasoning_echo = \"sometimes\"\n\n\
         [provider.badlevel]\nprotocol = \"chat-completions\"\nurl = \"http://x\"\nmodel = \"m\"\neffort_levels = [\"xxl\"]\n\n\
         [provider.badflag]\nprotocol = \"chat-completions\"\nurl = \"http://x\"\nmodel = \"m\"\ncache_key = \"yes\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    let glm = r.find("glm").unwrap();
    let e = glm.effort.unwrap();
    assert_eq!(e.field, Some("reasoning_effort"));
    assert_eq!(
        e.levels,
        [Effort::Off, Effort::Low, Effort::High, Effort::Max]
    );
    assert_eq!(
        glm.compat,
        crate::presets::GLM.compat,
        "untouched quirks stay"
    );
    let plain = r.find("plain").unwrap();
    assert!(plain.json_object());
    assert_eq!(plain.compat.max_tokens_field, "max_completion_tokens");
    assert_eq!(plain.effort, None);
    for (name, key) in [
        ("badecho", "reasoning_echo"),
        ("badlevel", "effort_levels"),
        ("badflag", "cache_key"),
    ] {
        let why = r.find(name).unwrap_err();
        assert!(why.contains(&format!("[provider.{name}] {key}")), "{why}");
    }
}

/// A door whose template prints the effort level in its own system block spends effort as a
/// per-request budget instead: the keys say so, the defaults are this build's table, no
/// template switch is installed, and a value that makes no sense is refused naming the key.
#[test]
fn effort_can_be_declared_as_a_budget_and_bad_budgets_are_refused() {
    let own = "protocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\n";
    let f = file(
        "budget",
        &format!(
            "[provider.q4]\n{own}hosting = \"self\"\neffort = \"budget\"\n\n\
             [provider.q4pinned]\n{own}effort_budget = [\"low=256\", \"medium=2048\", \"high=none\", \"off=0\"]\n\
             effort_pinned = \"high\"\n\n\
             [provider.badcarrier]\n{own}effort = \"kwarg\"\n\n\
             [provider.badword]\n{own}effort_budget = [\"low\"]\n\n\
             [provider.badtokens]\n{own}effort_budget = [\"low=lots\"]\n\n\
             [provider.badlevel]\n{own}effort_budget = [\"heroic=1024\"]\n\n\
             [provider.badpin]\n{own}effort_pinned = \"off\"\n\n\
             [provider.contradiction]\n{own}effort = \"level\"\neffort_budget = [\"low=1024\"]\n"
        ),
    );
    let r = Registry::read_with(Some(&f), &no_env);
    let q4 = r.find("q4").unwrap();
    let b = q4.compat.effort_budget.expect("a budget door");
    assert_eq!(b.tokens, [Some(0), Some(1024), Some(4096), None, None]);
    assert_eq!(b.pinned, None);
    assert_eq!(
        q4.compat.thinking_off,
        ThinkingOff::Nothing,
        "a budget door is not sent the kwarg its template prints"
    );
    assert_eq!(
        q4.effort.map(|e| e.levels),
        Some(&Effort::ALL[..]),
        "every level is a number on such a door"
    );
    // Naming a budget or a pin means a budget door, and the table is the defaults with the named
    // rungs moved: `high=none` sends no field, `max` was never named so it stays the door's head.
    let pinned = r.find("q4pinned").unwrap();
    let b = pinned.compat.effort_budget.expect("a budget door");
    assert_eq!(b.tokens, [Some(0), Some(256), Some(2048), None, None]);
    assert_eq!(b.pinned, Some(Effort::High));
    for (name, key) in [
        ("badcarrier", "effort"),
        ("badword", "effort_budget"),
        ("badtokens", "effort_budget"),
        ("badlevel", "effort_budget"),
        ("badpin", "effort_pinned"),
        ("contradiction", "effort"),
    ] {
        let why = r.find(name).unwrap_err();
        assert!(why.contains(&format!("[provider.{name}] {key}")), "{why}");
    }
}

/// Kimi's gate and its K3.1 guard are keys too: a built-in's own entry can clear them, and a bad
/// flag is refused naming the key.
#[test]
fn the_client_gate_and_the_thinking_lock_are_keys() {
    let f = file(
        "gate",
        "[provider.kimi-code]\nthinking_locked = []\nclient_gate = false\n\n\
         [provider.badgate]\nprotocol = \"chat-completions\"\nurl = \"http://x\"\nmodel = \"m\"\nclient_gate = \"maybe\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    let kimi = r.find("kimi-code").unwrap();
    assert!(!kimi.compat.client_gate);
    assert!(kimi.compat.may_switch_thinking_off("k3.1-pro"));
    assert_eq!(
        kimi.compat.reasoning_echo,
        crate::presets::KIMI_CODE.compat.reasoning_echo
    );
    let why = r.find("badgate").unwrap_err();
    assert!(why.contains("[provider.badgate] client_gate"), "{why}");
}

/// `hosting = "self"` marks a door the operator runs, by name or alias; a cloud door and an
/// unknown name are not, and a value other than `self` or `remote` is refused by name.
#[test]
fn hosting_self_marks_a_door_the_operator_runs() {
    let f = file(
        "hosting",
        "[provider.sushi]\nprotocol = \"anthropic-messages\"\nurl = \"http://127.0.0.1:12345/v1/messages\"\n\
         model = \"m\"\naliases = [\"darwin\"]\nhosting = \"self\"\n\n\
         [provider.proxy]\nprotocol = \"anthropic-messages\"\nurl = \"http://127.0.0.1:9/v1/messages\"\n\
         model = \"m\"\n\n\
         [provider.odd]\nprotocol = \"responses\"\nurl = \"https://x\"\nmodel = \"m\"\nhosting = \"home\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    assert!(r.self_hosted("sushi"));
    assert!(r.self_hosted("Darwin"));
    assert!(!r.self_hosted("proxy"), "loopback alone is not self-hosted");
    assert!(!r.self_hosted("deepseek"));
    assert!(!r.self_hosted("nobody"));
    let why = r.find("odd").unwrap_err();
    assert!(why.contains("[provider.odd] hosting"), "{why}");
    assert!(!r.self_hosted("odd"));
}

/// `mid_system` is the door's answer to whether a system message after the first may go as a
/// `system` turn. An entry that says so wins over the protocol's default; an entry that says
/// nothing leaves the default in force; and both a word this build does not know and `native` on a
/// wire with no place to put the role are refused by name.
#[test]
fn mid_system_is_stated_refused_or_left_to_the_protocol() {
    let f = file(
        "mid-system",
        "[provider.tongue]
protocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1\"\n\
         model = \"m\"\nmid_system = \"as_user\"\naliases = [\"tongue\"]\n\n\
         [provider.plain]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1\"\nmodel = \"m\"\n\n\
         [provider.letters]\nprotocol = \"anthropic-messages\"\nurl = \"http://127.0.0.1:9/v1/messages\"\n\
         model = \"m\"\n\n\
         [provider.typo]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1\"\n\
         model = \"m\"\nmid_system = \"user\"\n\n\
         [provider.impossible]\nprotocol = \"anthropic-messages\"\n\
         url = \"http://127.0.0.1:9/v1/messages\"\nmodel = \"m\"\nmid_system = \"native\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    // The file's own answer, by name and by alias.
    assert_eq!(
        r.mid_system("tongue"),
        Some(crate::mid_system::MidSystem::AsUser)
    );
    assert_eq!(
        r.mid_system("Tongue"),
        Some(crate::mid_system::MidSystem::AsUser)
    );
    // Silence is not an answer: the protocol's default decides.
    assert_eq!(r.mid_system("plain"), None);
    assert_eq!(
        crate::mid_system::MidSystem::default_for(r.find("plain").unwrap().protocol),
        crate::mid_system::MidSystem::Native,
        "a chat-completions door keeps sending a system turn mid-history"
    );
    assert_eq!(
        crate::mid_system::MidSystem::default_for(r.find("letters").unwrap().protocol),
        crate::mid_system::MidSystem::AsUser,
        "the messages API has system at the top level only"
    );
    // A word this build does not know, and an instruction the wire cannot carry.
    let why = r.find("typo").unwrap_err();
    assert!(why.contains("[provider.typo] mid_system"), "{why}");
    assert!(
        why.contains("native"),
        "the refusal does not say what is taken: {why}"
    );
    assert_eq!(
        r.mid_system("typo"),
        None,
        "a refused entry answered anyway"
    );
    let why = r.find("impossible").unwrap_err();
    assert!(
        why.contains("[provider.impossible] mid_system") && why.contains("as_user"),
        "{why}"
    );
    // And a built-in door is left alone by a file that says nothing about it.
    assert_eq!(r.mid_system("deepseek"), None);
}

/// `max_concurrent` is the seat count this box may run on a door: stated, aliased, refused
/// by name for a value that is not a seat count, and absent for a door the file says nothing about
/// — which is today's behaviour, a round going whenever it is ready.
#[test]
fn max_concurrent_is_stated_or_refused_naming_the_key() {
    let own = "protocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\n";
    let f = file(
        "seats",
        &format!(
            "[provider.lab]\n{own}hosting = \"self\"\nmax_concurrent = 3\naliases = [\"lab169\"]\n\n\
             [provider.unlimited]\n{own}\n\n\
             [provider.noseat]\n{own}max_concurrent = 0\n\n\
             [provider.negative]\n{own}max_concurrent = -1\n",
        ),
    );
    let r = Registry::read_with(Some(&f), &no_env);
    assert_eq!(r.max_concurrent("lab"), Some(3));
    assert_eq!(r.max_concurrent("Lab"), Some(3));
    assert_eq!(r.max_concurrent("lab169"), Some(3), "an alias reaches it");
    assert_eq!(r.max_concurrent("unlimited"), None);
    assert_eq!(r.max_concurrent("nothing-such"), None);
    // The free function reads the same file the same way.
    assert_eq!(max_concurrent("lab", Some(&f)), Some(3));
    for (name, value) in [("noseat", "0"), ("negative", "-1")] {
        let why = r.find(name).unwrap_err();
        assert!(
            why.contains(&format!("[provider.{name}] max_concurrent")) && why.contains(value),
            "{why}"
        );
        // And a refused door answers no seat count: a half-read entry must not cap a round.
        assert_eq!(
            r.max_concurrent(name),
            None,
            "a refused entry answered anyway"
        );
    }
    // A built-in door a file says nothing about is uncapped.
    assert_eq!(r.max_concurrent("deepseek"), None);
}

/// `max_images` is the door's own word about the pictures one request to it carries, and it belongs
/// to the door: an edited file is a DIFFERENT interned preset, not the stale one. A door that says
/// nothing carries no count here - the number a self-hosted server refuses above is applied where
/// the request is built (`budget::picture_budget`), because it is a default and not this file's word.
#[test]
fn a_doors_max_images_lands_on_the_door_and_an_edit_is_a_different_door() {
    let f = file(
        "max-images",
        "[provider.mia]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\nhosting = \"self\"\n\n\
         [provider.roomy]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\nmax_images = 200\n\n\
         [provider.paid]\nprotocol = \"chat-completions\"\nurl = \"https://api.example.com/v1/chat/completions\"\nmodel = \"m\"\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    assert_eq!(r.find("roomy").unwrap().budget.images, Some(200));
    assert_eq!(r.find("paid").unwrap().budget.images, None);
    assert_eq!(r.find("mia").unwrap().budget.images, None);
    // The door's `hosting` is still answered, which is what the request builder needs to apply its
    // default count.
    assert!(r.self_hosted("mia"));
    assert!(!r.self_hosted("paid"));
    // The count only: the byte cap stays `[provider] max_image_bytes`, resolved per session.
    assert!(r.find("roomy").unwrap().budget.bytes.is_none());
    assert!(r.faults().is_empty(), "{:?}", r.faults());
    // The same entry with another number is not the door interned from the first file.
    let edited = file(
        "max-images-edited",
        "[provider.roomy]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\nmax_images = 4\n",
    );
    assert_eq!(
        Registry::read_with(Some(&edited), &no_env)
            .find("roomy")
            .unwrap()
            .budget
            .images,
        Some(4)
    );
}

/// A `max_images` that is not a picture count is refused naming the key, and only that door goes.
/// Zero is refused with it: a cap of none is a transcript of nothing but stubs, and the key that
/// takes a door's sight away is `vision = "false"`.
#[test]
fn a_max_images_that_is_not_a_picture_count_is_refused_naming_the_key() {
    let f = file(
        "bad-max-images",
        "[provider.vague]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\nmax_images = \"lots\"\n\n\
         [provider.none]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\nmax_images = 0\n",
    );
    let r = Registry::read_with(Some(&f), &no_env);
    for (name, value) in [("vague", "lots"), ("none", "0")] {
        let why = r.find(name).unwrap_err();
        assert!(
            why.contains(&format!("[provider.{name}] max_images")) && why.contains(value),
            "{why}"
        );
    }
    assert_eq!(r.faults().len(), 2, "{:?}", r.faults());
    // The rest of the file still answers.
    assert_eq!(r.find("deepseek").unwrap(), &DEEPSEEK);
}

/// The `room` tool's parameter shape is a door's word and nothing else's: `oneof` on the entry that
/// wants the per-verb-branch head, `today` for every door that says nothing, the `[model."…"]` block
/// of one served model over the door's, and a third word refused naming the key. No model name is
/// read to decide it — that is what makes it a trial switch rather than a hardcoded exception.
#[test]
fn the_room_shape_is_a_doors_word_and_a_third_one_is_refused() {
    use crate::presets::RoomSchema;
    let own = "protocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"m\"\n";
    let f = file(
        "room-schema",
        &format!(
            "[provider.trial]\n{own}room_schema = \"oneof\"\n\n\
             [provider.spelled]\n{own}room_schema = \"today\"\n\n\
             [provider.silent]\n{own}\n\n\
             [provider.wrong]\n{own}room_schema = \"branches\"\n"
        ),
    );
    assert_eq!(
        room_schema("trial", Some(&f)),
        RoomSchema::OneOf,
        "the door said the word"
    );
    assert_eq!(
        room_schema("spelled", Some(&f)),
        RoomSchema::Today,
        "the word said out loud"
    );
    assert_eq!(
        room_schema("silent", Some(&f)),
        RoomSchema::Today,
        "a door that says nothing"
    );
    assert_eq!(
        room_schema("no-such-door", Some(&f)),
        RoomSchema::Today,
        "and no door at all"
    );
    // The per-model half: one served model's own block answers for its name, with no door entry
    // behind it — which is how a fleet entry is a door by that name.
    let g = file(
        "room-schema-model",
        "[model.\"local.fleet\"]\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nroom_schema = \"oneof\"\n",
    );
    assert_eq!(room_schema("local.fleet", Some(&g)), RoomSchema::OneOf);
    // A third word is refused naming the key and its door, and it takes that door alone.
    let r = Registry::read_with(Some(&f), &no_env);
    let why = r.find("wrong").unwrap_err();
    assert!(
        why.contains("[provider.wrong] room_schema") && why.contains("branches"),
        "{why}"
    );
    assert_eq!(
        room_schema("trial", Some(&f)),
        RoomSchema::OneOf,
        "the good doors still answer"
    );
}
