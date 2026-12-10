//! R511: what a door name MEANS when this box has two doors that answer to one word, and when the
//! model half of a name is not one the door serves.
//!
//! The Mac's `providers.toml` gave `darwin-local` and `darwin-lab2x1` the same alias `darwin`, and
//! `darwin/darwin` resolved to the first in file order - a server nobody chose - while the model
//! half was passed through unchecked and came back `404 Unknown model id`. Both halves are answered
//! before anything is sent.

use letibot_provider::catalogue::Catalogue;
use letibot_provider::name;
use letibot_provider::registry;

/// A providers file of the test's own, in a directory of the test's own.
fn a_file(tag: &str, body: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("letibot-door-names-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the fixture directory");
    let file = dir.join("providers.toml");
    std::fs::write(&file, body).expect("the fixture's providers file");
    file
}

/// Two doors of one machine's fleet, both answering the alias `darwin`.
const TWO_DARWINS: &str = "[provider.darwin-local]\nprotocol = \"chat-completions\"\n\
     url = \"http://127.0.0.1:8080/v1/chat/completions\"\nkey = \"k\"\nmodel = \"Darwin-R3\"\n\
     hosting = \"self\"\naliases = [\"darwin\"]\n\n\
     [provider.darwin-lab2x1]\nprotocol = \"chat-completions\"\n\
     url = \"http://127.0.0.1:8081/v1/chat/completions\"\nkey = \"k\"\nmodel = \"darwin-180b\"\n\
     hosting = \"self\"\naliases = [\"darwin\"]\n";

/// One door, so a prefix of its name is unambiguous.
const ONE_DARWIN: &str = "[provider.darwin-lab2x1]\nprotocol = \"chat-completions\"\n\
     url = \"http://127.0.0.1:8081/v1/chat/completions\"\nkey = \"k\"\nmodel = \"darwin-180b\"\n\
     hosting = \"self\"\n";

/// An alias two doors answer is REFUSED, naming both: the word did not choose, and the first entry
/// in file order choosing for it is how a spawn reached a server the operator never named.
#[test]
fn two_doors_answering_one_alias_are_refused_with_both_named() {
    let file = a_file("alias", TWO_DARWINS);
    let why = registry::lookup("darwin", Some(&file)).expect_err("two doors answer `darwin`");
    assert!(why.contains("darwin-local"), "{why}");
    assert!(why.contains("darwin-lab2x1"), "{why}");
    assert!(
        why.contains("more than one door"),
        "the sentence says what happened: {why}"
    );
    // Each door is still reachable by its own name, which is what the sentence tells the caller.
    assert!(registry::lookup("darwin-local", Some(&file)).is_ok());
    assert!(registry::lookup("darwin-lab2x1", Some(&file)).is_ok());
    let _ = std::fs::remove_dir_all(file.parent().unwrap());
}

/// The model half is checked against the door's own configured model: `darwin/darwin` never reaches
/// the server, and the refusal names the model the entry says it serves.
#[test]
fn a_model_the_hosted_door_does_not_state_is_refused_before_it_is_sent() {
    let file = a_file("model", ONE_DARWIN);
    let door = registry::lookup("darwin-lab2x1", Some(&file)).expect("a door");
    let why = name::not_the_doors_model(door, "darwin", Some(&file))
        .expect("`darwin` is not the model this entry names");
    assert!(why.contains("darwin-lab2x1/darwin"), "{why}");
    assert!(
        why.contains("darwin-180b"),
        "the model it DOES serve: {why}"
    );
    assert!(
        name::not_the_doors_model(door, "darwin-180b", Some(&file)).is_none(),
        "the model the entry names is taken"
    );
    let _ = std::fs::remove_dir_all(file.parent().unwrap());
}

/// A cloud door states a DEFAULT and not a list, so the check does not refuse the catalogue's other
/// models there: `[deepseek] model = "deepseek-flash"` is not a claim to serve only that one.
#[test]
fn a_cloud_doors_model_key_is_a_default_and_refuses_nothing() {
    let file = a_file(
        "cloud",
        "[provider.deepseek]\nkey = \"k\"\nmodel = \"deepseek-flash\"\n",
    );
    let door = registry::lookup("deepseek", Some(&file)).expect("a door");
    assert!(
        name::not_the_doors_model(door, "deepseek-v4-flash", Some(&file)).is_none(),
        "a metered door serves what the catalogue carries"
    );
    let _ = std::fs::remove_dir_all(file.parent().unwrap());
}

/// The row for a model a door REFUSED: with no catalogue entry for a server nobody publishes, the
/// door's own entry is the list, and the sentence names it - which is what a `404 Unknown model id`
/// has to be answered with.
#[test]
fn a_refused_model_names_the_hosted_doors_own_model() {
    let file = a_file("refused", ONE_DARWIN);
    let door = registry::lookup("darwin-lab2x1", Some(&file)).expect("a door");
    let cat = Catalogue::load();
    let said = name::unknown_model(door, "darwin", Some(&file), &cat).expect("a sentence");
    assert!(said.contains("darwin-lab2x1/darwin"), "{said}");
    assert!(said.contains("darwin-180b"), "{said}");
    assert!(
        name::unknown_model(door, "darwin-180b", Some(&file), &cat).is_none(),
        "the model it serves is not a refusal"
    );
    let _ = std::fs::remove_dir_all(file.parent().unwrap());
}
