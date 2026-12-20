//! R673: `/login chat <code>` asks the operator before a LibreChat account is linked to the head
//! API, and bare `/login chat`, `/login chat deny CODE` and `/logout chat LABEL` travel to the
//! daemon that owns the file and the head API.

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
        screen.contains("Link LibreChat account K7Q-4FX to letibot?"),
        "{screen}"
    );
    assert!(screen.contains("/remote-control"), "{screen}");
    let hint = a.card_hint().unwrap_or_default();
    assert!(hint.contains("y or enter links"), "{hint}");

    // Yes sends the approve line to the daemon and takes the card down.
    assert_eq!(
        a.key(Key::Char('y')),
        Some(Action::Slash {
            line: "login chat K7Q-4FX".into()
        })
    );
    assert!(a.link_ask.is_none(), "the card came down with the answer");
    assert_eq!(a.card_up(), None);

    // Enter is the same yes.
    assert_eq!(a.command("login chat K7Q-4FX"), None);
    assert_eq!(
        a.key(Key::Enter),
        Some(Action::Slash {
            line: "login chat K7Q-4FX".into()
        })
    );

    // No declines the code so LibreChat hears denied at once.
    assert_eq!(a.command("login chat K7Q-4FX"), None);
    assert_eq!(
        a.key(Key::Char('n')),
        Some(Action::Slash {
            line: "login chat deny K7Q-4FX".into()
        })
    );
    assert!(a.link_ask.is_none());

    // Esc puts the card away and sends nothing.
    assert_eq!(a.command("login chat K7Q-4FX"), None);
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
