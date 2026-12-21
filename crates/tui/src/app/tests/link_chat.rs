//! R673: `/login chat <code>` asks the operator before a LibreChat account is linked to the head
//! API, and bare `/login chat`, `/login chat deny CODE` and `/logout chat LABEL` travel to the
//! daemon that owns the file and the head API.
//!
//! R681: only `y`/`Y` links, the card ignores keys in the submitting read and its first moments,
//! and Enter dismisses without linking.

use super::*;

#[test]
fn login_chat_code_raises_a_confirmation_and_links_only_on_yes() {
    let mut a = app();
    a.session_id = "s1".into();
    // The code alone sends nothing yet: the card is what stands between the typed code and a
    // linked account that can drive the sessions the operator exposed.
    assert_eq!(a.command("login chat K7Q-4FX"), None);
    let ask = a.link_ask.as_ref().expect("the confirmation is up");
    assert_eq!(ask.code, "K7Q-4FX");
    assert_eq!(a.card_up(), Some(Card::LinkAsk));
    assert!(a.focused_surface().is_none(), "the card owns the keys");

    // The card names the account and what the link can reach, and the bar names the keys.
    let screen = a.screen(110, 30).join("\n");
    assert!(
        screen.contains("Link LibreChat account K7Q-4FX to this head's API?"),
        "{screen}"
    );
    assert!(screen.contains("/remote-control"), "{screen}");
    let hint = a.card_hint().unwrap_or_default();
    assert!(hint.contains("y links"), "{hint}");
    assert!(!hint.contains("enter"), "{hint}");

    // Yes sends the approve line to the daemon and takes the card down.
    a.now_ms += crate::app::keys::LINK_ARM_MS + 1;
    assert_eq!(
        a.key(Key::Char('y')),
        Some(Action::Slash {
            line: "login chat K7Q-4FX".into()
        })
    );
    assert!(a.link_ask.is_none(), "the card came down with the answer");
    assert_eq!(a.card_up(), None);

    // Enter is not the yes: it puts the card away and links nothing.
    assert_eq!(a.command("login chat K7Q-4FX"), None);
    a.now_ms += crate::app::keys::LINK_ARM_MS + 1;
    assert_eq!(a.key(Key::Enter), None, "enter linked the account");
    assert!(a.link_ask.is_none(), "enter did not put the card away");
    assert!(
        a.notice
            .as_deref()
            .is_some_and(|n| n.contains("nothing was linked")),
        "{:?}",
        a.notice
    );

    // No declines the code so LibreChat hears denied at once.
    assert_eq!(a.command("login chat K7Q-4FX"), None);
    a.now_ms += crate::app::keys::LINK_ARM_MS + 1;
    assert_eq!(
        a.key(Key::Char('n')),
        Some(Action::Slash {
            line: "login chat deny K7Q-4FX".into()
        })
    );
    assert!(a.link_ask.is_none());

    // Esc puts the card away and sends nothing.
    assert_eq!(a.command("login chat K7Q-4FX"), None);
    a.now_ms += crate::app::keys::LINK_ARM_MS + 1;
    assert_eq!(a.key(Key::Esc), None);
    assert!(a.link_ask.is_none(), "esc takes the card down");
    assert!(
        a.notice
            .as_deref()
            .is_some_and(|n| n.contains("nothing was linked")),
        "{:?}",
        a.notice
    );
}

/// R681: the Enter that submitted `/login chat CODE` must not answer the card it raised, and
/// neither must any other key in the same input read.
#[test]
fn a_key_in_the_same_read_as_the_submitting_enter_is_ignored() {
    let mut a = app();
    a.session_id = "s1".into();
    a.set_composer("/login chat K7Q-4FX");
    let mut sent = Vec::new();
    for k in [Key::Enter, Key::Char('y'), Key::Char('n'), Key::Esc] {
        if let Some(action) = a.key(k) {
            sent.push(action);
        }
    }
    assert!(
        sent.is_empty(),
        "a key in the submitting read answered the card: {sent:?}"
    );
    assert!(
        a.link_ask.is_some(),
        "the card came down in the submitting read"
    );
    // And once the guard has passed, `y` links.
    a.now_ms += crate::app::keys::LINK_ARM_MS + 1;
    assert_eq!(
        a.key(Key::Char('y')),
        Some(Action::Slash {
            line: "login chat K7Q-4FX".into()
        })
    );
}

/// R681: a `y` in the card's first moments is ignored; past the guard it links.
#[test]
fn y_links_only_after_the_guard() {
    let mut a = app();
    a.session_id = "s1".into();
    assert_eq!(a.command("login chat K7Q-4FX"), None);
    assert_eq!(a.key(Key::Char('y')), None, "y linked before the guard");
    assert!(a.link_ask.is_some(), "the card came down before the guard");
    a.now_ms += crate::app::keys::LINK_ARM_MS - 1;
    assert_eq!(a.key(Key::Char('y')), None, "y linked inside the guard");
    assert!(a.link_ask.is_some(), "the card came down inside the guard");
    a.now_ms += 1;
    assert_eq!(
        a.key(Key::Char('y')),
        Some(Action::Slash {
            line: "login chat K7Q-4FX".into()
        })
    );
    assert!(a.link_ask.is_none());
}

#[test]
fn bare_login_chat_deny_and_logout_travel_to_the_daemon() {
    let mut a = app();
    a.session_id = "s1".into();
    for line in [
        "login chat",
        "login chat deny K7Q-4FX",
        "logout chat librechat:alex",
    ] {
        match a.command(line) {
            Some(Action::Slash { line: sent }) => assert_eq!(sent, line),
            other => panic!("`/{line}` did not reach the daemon: {other:?}"),
        }
        assert!(
            a.link_ask.is_none(),
            "`/{line}` raised a card it should not"
        );
    }
    // The session guard holds for the confirm card too: nothing is linked without a session.
    let mut b = app();
    assert_eq!(b.command("login chat K7Q-4FX"), None);
    assert!(b.link_ask.is_none());
    assert!(
        b.notice
            .as_deref()
            .is_some_and(|n| n.contains("not attached to a session yet")),
        "{:?}",
        b.notice
    );
}
