//! `providers.toml` is the operator's to edit while sessions are open, and the model card drew the
//! rows computed at open until a restart: `/models` knew a door the picker said nothing matched.
//! The harness follows the file as the ssh shim follows `hosts.toml` - one `stat` per check.

use super::*;
use crate::file_stamp::Followed;

const GOOD: &str = "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n";
const ADDED: &str = "\n[provider.x]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\
                     key = \"none\"\nmodel = \"x-model\"\n";

/// A session on `deepseek`, open through a registry that holds it: the published rows are the
/// registry's, which is what a head reads.
fn open(
    dir: &std::path::Path,
    file: &std::path::Path,
) -> (Harness, Arc<letibot_sessionlog::registry::Registry>) {
    let mut cfg = Config::for_this_box(dir);
    cfg.session_id = "s-follow".into();
    at_always_ask(&mut cfg);
    cfg.web_search = None;
    cfg.providers_file = Some(file.to_path_buf());
    cfg.store = Some(dir.join("sessions.db"));
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    let hub = registry.new_hub(cfg.session_id.clone());
    registry
        .adopt(
            hub.clone(),
            cfg.session_id.clone(),
            crate::Sessions::wiring(&cfg),
            None,
        )
        .expect("the session is registered");
    let h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry.clone())
        .expect("the session opens");
    (h, registry)
}

/// The `model` row's choices as the registry last published them: what the picker draws.
fn models(registry: &letibot_sessionlog::registry::Registry) -> Vec<String> {
    registry
        .settings("s-follow")
        .into_iter()
        .find(|r| r.key == "model")
        .expect("a model row")
        .choices
}

fn warnings(h: &Harness, code: &str) -> Vec<String> {
    h.hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning {
                code: c, detail, ..
            } if c == code => Some(detail.clone()),
            _ => None,
        })
        .collect()
}

/// The mtime a second edit leaves, whatever the clock's resolution: the stamp is mtime AND size,
/// so a same-size edit has to move the former to be seen.
fn touch_later(file: &std::path::Path) {
    let later =
        std::fs::metadata(file).unwrap().modified().unwrap() + std::time::Duration::from_secs(2);
    std::fs::OpenOptions::new()
        .write(true)
        .open(file)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(later))
        .unwrap();
}

/// The bug: the rows were computed at open and never again, so a door the operator added under a
/// running session was missing from the picker until a restart. A check is one `stat`.
#[test]
fn a_providers_file_that_moved_is_followed_at_the_next_check() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("follow-providers-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    std::fs::write(&file, GOOD).unwrap();
    let (h, registry) = open(&dir, &file);
    let before = models(&registry);
    assert!(
        !before.iter().any(|m| m.starts_with("x/")),
        "the premise: {before:?}"
    );

    // Nothing moved: the file is not read again and nothing is published.
    assert_eq!(h.follow_providers(), Followed::Unchanged);
    assert_eq!(models(&registry), before);

    // A door is added, with the mtime a second edit leaves.
    std::fs::write(&file, format!("{GOOD}{ADDED}")).unwrap();
    touch_later(&file);
    assert_eq!(h.follow_providers(), Followed::Written);
    let after = models(&registry);
    assert!(after.contains(&"x/x-model".to_string()), "{after:?}");
    let doors = registry
        .settings("s-follow")
        .into_iter()
        .find(|r| r.key == letibot_sessionlog::protocol::MODEL_DOORS_KEY)
        .expect("the doors row");
    assert!(
        doors.choices.iter().any(|c| c == "x own:x"),
        "{:?}",
        doors.choices
    );
    assert_eq!(h.follow_providers(), Followed::Unchanged);

    // And an edit that keeps the size, `x-model` renamed: only the mtime moved.
    let sized = std::fs::metadata(&file).unwrap().len();
    std::fs::write(
        &file,
        format!("{GOOD}{ADDED}").replace("x-model", "y-model"),
    )
    .unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().len(), sized);
    touch_later(&file);
    assert_eq!(h.follow_providers(), Followed::Written);
    let after = models(&registry);
    assert!(
        !after.contains(&"x/x-model".to_string()) && after.contains(&"x/y-model".to_string()),
        "{after:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file that will not parse is the operator's to fix: the rows stay as the last whole file gave
/// them, and the reason belongs to that edit alone - the file is not read again until it moves.
#[test]
fn a_providers_file_that_will_not_parse_keeps_the_last_rows_and_says_why_once() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("follow-providers-broken-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    std::fs::write(&file, GOOD).unwrap();
    let (h, registry) = open(&dir, &file);
    let good = models(&registry);

    std::fs::write(&file, "[deepseek\n").unwrap();
    touch_later(&file);
    let refused = h.follow_providers();
    assert!(
        matches!(&refused, Followed::Refused(why) if why.contains("providers.toml")),
        "{refused:?}"
    );
    assert_eq!(models(&registry), good, "the rows are kept");
    let said = warnings(&h, "providers_file_refused");
    assert_eq!(said.len(), 1, "said once: {said:?}");
    assert!(said[0].contains("providers.toml"), "{}", said[0]);
    // Not again: the broken file is left alone until it moves.
    assert_eq!(h.follow_providers(), Followed::Unchanged);
    assert_eq!(warnings(&h, "providers_file_refused").len(), 1);

    // A door the file refuses is the same answer, and another edit is said once more.
    std::fs::write(
        &file,
        format!("{GOOD}\n[provider.x]\nprotokol = \"chat-completions\"\n"),
    )
    .unwrap();
    touch_later(&file);
    let refused = h.follow_providers();
    assert!(
        matches!(&refused, Followed::Refused(why) if why.contains("[provider.x]")),
        "{refused:?}"
    );
    assert_eq!(models(&registry), good);
    assert_eq!(warnings(&h, "providers_file_refused").len(), 2);

    // Fixed: the rows follow, and nothing more is said.
    std::fs::write(&file, format!("{GOOD}{ADDED}")).unwrap();
    touch_later(&file);
    assert_eq!(h.follow_providers(), Followed::Written);
    assert!(models(&registry).contains(&"x/x-model".to_string()));
    assert_eq!(warnings(&h, "providers_file_refused").len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// R716, the same seam: a key this build has never heard of is NOT a refusal. The file is read and
/// the door the operator added is on the picker either way; the key is said on its own warning row,
/// once, rather than as the file being refused.
#[test]
fn a_key_this_build_does_not_read_is_said_and_the_file_is_still_followed() {
    let dir = letibot_sessionlog::testing::scratch_root().join(format!(
        "follow-providers-unknown-key-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    std::fs::write(&file, GOOD).unwrap();
    let (h, registry) = open(&dir, &file);
    let before = models(&registry);
    assert!(
        !before.iter().any(|m| m.starts_with("x/")),
        "the premise: {before:?}"
    );

    std::fs::write(&file, format!("{GOOD}{ADDED}quantum_tunnel = \"yes\"\n")).unwrap();
    touch_later(&file);
    assert_eq!(h.follow_providers(), Followed::Written, "the file is read");
    assert!(
        models(&registry).contains(&"x/x-model".to_string()),
        "the door loads with a key this build does not read: {:?}",
        models(&registry)
    );
    assert!(warnings(&h, "providers_file_refused").is_empty());
    let said = warnings(&h, "provider_keys_ignored");
    assert_eq!(said.len(), 1, "said once: {said:?}");
    assert!(said[0].contains("quantum_tunnel"), "{}", said[0]);
    // And once is once: the unmoved file is not read again, so nothing is said again.
    assert_eq!(h.follow_providers(), Followed::Unchanged);
    assert_eq!(warnings(&h, "provider_keys_ignored").len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The fact the door-follow cannot read off the door itself: a name the file stopped naming still
/// answers `lookup` when it is a built-in's name, so a deleted `[provider.<name>]` would otherwise
/// be read as "the door is the vendor's now". `from_file` is what says the FILE is what names it,
/// and it is what keeps that conversation on the endpoint it resolved.
#[test]
fn the_read_says_whether_the_file_is_what_names_the_door() {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("follow-door-named-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    let pc = crate::config::ProviderConfig {
        name: "deepseek".into(),
        model: Some("deepseek-chat".into()),
        api_key: Some("k".into()),
        thinking: false,
    };

    // A file that says nothing about this door: the built-in answers, and says it is the built-in.
    std::fs::write(&file, ADDED).unwrap();
    let crate::harness::DoorReading::Here(bare) =
        crate::harness::read_door(&pc, Some(&file)).expect("a built-in's name always answers")
    else {
        panic!("the built-in answers for its own name");
    };
    assert!(
        !bare.from_file,
        "the file named another door, so nothing here names this one: {bare:?}"
    );

    // The same door with an entry of its own: the file names it now, and the entry's url is the
    // address a rebuild would post to. This is the bare `[<name>] url` line, which overrides the
    // address and leaves the preset's origin at `BuiltIn` - so the origin alone is not the tell.
    std::fs::write(&file, GOOD).unwrap();
    let crate::harness::DoorReading::Here(over) =
        crate::harness::read_door(&pc, Some(&file)).expect("the entry answers")
    else {
        panic!("the entry answers for its own name");
    };
    assert!(over.from_file, "{over:?}");
    assert_eq!(over.authority, "127.0.0.1:9");
    assert_ne!(
        over.authority, bare.authority,
        "the entry's url is the address now, against the built-in's {bare:?}"
    );

    // The other line that puts an address on a door: the entry that defines it. Same address, and
    // the same answer about where the address comes from.
    std::fs::write(
        &file,
        "[provider.deepseek]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nkey = \"k\"\nmodel = \"deepseek-chat\"\n",
    )
    .unwrap();
    let crate::harness::DoorReading::Here(defined) =
        crate::harness::read_door(&pc, Some(&file)).expect("the entry answers")
    else {
        panic!("the entry answers for its own name");
    };
    assert!(defined.from_file, "{defined:?}");
    assert_eq!(
        defined.authority, over.authority,
        "the same address, said by another line"
    );

    // A name NOTHING answers is `Gone`, not a built-in reached by accident.
    let nobody = crate::config::ProviderConfig {
        name: "no-such-door".into(),
        ..pc
    };
    assert_eq!(
        crate::harness::read_door(&nobody, Some(&file)),
        Ok(crate::harness::DoorReading::Gone)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
