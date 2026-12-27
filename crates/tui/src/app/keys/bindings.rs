//! Each surface's keys, declared once: which keys it takes, under what guard, what each does, and
//! the words the hint bar and `/help` say - both generated from here. A plain letter always carries
//! `Guard::EmptyComposer`, because the letters are the operator's to type first.

use super::*;
use crate::ui::panes::queue::Verb;

/// Which keys a binding answers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum On {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Tab,
    Char(char),
    /// The Delete key: `On::Char` cannot say it, and on a list that is what "delete this row"
    /// means. It is also the one spelling a typed line can never be, so it cannot eat the first
    /// letter of the picker's typed filter the way a letter bound there would.
    Delete,
    /// Ctrl+Z, or ⌘Z - both decode to [`Key::Undo`]. The undo of an archive, spelled as the
    /// chord everybody's hands already know, and never as a letter for the same reason as
    /// [`On::Delete`].
    Undo,
    /// Ctrl+K, which is readline's kill-to-end. The rooms view takes it on an empty composer as
    /// the channel switcher; with a line typed it is the editor's, exactly as before.
    KillToEnd,
    /// The End key: the room's tail, and nowhere else so far - a letter cannot spell it.
    End,
    /// PageUp and PageDown.
    Page,
    /// A wheel notch with no position - what the chords hand a surface.
    Wheel,
    /// Every key but Esc and ctrl-c, which are the stack's: a surface with no field on it that
    /// lets nothing reach the composer behind it.
    Any,
}

impl On {
    pub(crate) fn matches(self, k: &Key) -> bool {
        match (self, k) {
            (On::Up, Key::Up)
            | (On::Down, Key::Down)
            | (On::Left, Key::Left)
            | (On::Right, Key::Right)
            | (On::Enter, Key::Enter)
            | (On::Tab, Key::Tab)
            | (On::Delete, Key::Delete)
            | (On::Undo, Key::Undo)
            | (On::KillToEnd, Key::KillToEnd)
            | (On::End, Key::End)
            | (On::Page, Key::PageUp | Key::PageDown)
            | (On::Wheel, Key::WheelUp | Key::WheelDown) => true,
            (On::Char(c), Key::Char(d)) => c == *d,
            (On::Any, Key::Esc | Key::CtrlC) => false,
            (On::Any, _) => true,
            _ => false,
        }
    }

    /// The key as the bar and the help spell it.
    pub(crate) fn label(self) -> String {
        match self {
            On::Up => "↑".into(),
            On::Down => "↓".into(),
            On::Left => "←".into(),
            On::Right => "→".into(),
            On::Enter => "enter".into(),
            On::Tab => "tab".into(),
            On::Char(c) => c.to_string(),
            On::Delete => "del".into(),
            On::Undo => "ctrl-z".into(),
            On::KillToEnd => "ctrl-k".into(),
            On::End => "end".into(),
            On::Page => "pgup/pgdn".into(),
            On::Wheel => "the wheel".into(),
            On::Any => String::new(),
        }
    }
}

/// When a binding holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Guard {
    Always,
    /// Only while the composer is empty: with a line typed the key is the composer's.
    EmptyComposer,
}

/// What a binding does. The surface decides what each means for it (`App::surface_act`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Act {
    /// ↑↓ move the cursor through the list's stops.
    Cursor,
    /// Move the surface's window - a line for an arrow, a page for a page key, a notch.
    Scroll,
    /// A page of stops: for a list whose window is drawn around its cursor (the session list), a
    /// page key bound to a scroll moved the cursor nowhere and the reader saw nothing move.
    Page,
    /// The row's act: switch, open, read, change.
    Open,
    /// The list's `/`: narrow the rows by the line typed into the composer, and draw that line over
    /// the list. Esc takes it down (see `app::filter`).
    Filter,
    /// The todos pane's second act on the row (`x`).
    Alt,
    /// Read a subagent's output without leaving.
    Peek,
    /// The subagents pane's `M`: go into that child and put the model card in front of it.
    /// The card is aimed at the session the head is seated in, so this is the switch and then the
    /// card - not a card drawn from over here, which would list the parent's models. Capital
    /// because `m` is the rooms view's DM key and one letter means one act everywhere.
    Model,
    /// The subagents pane's `O`: open a CLOSED child's session from the store. Enter looks and
    /// never opens; this asks for the opening.
    Resume,
    /// Read the open output again.
    Reread,
    /// The next page of a job's output (→, enter) or back the way it came (←).
    PageOut,
    /// Open a conversation's subagents in the picker (→), or close them (←).
    Expand,
    Collapse,
    /// The skills pane's and the branch pane's `s`: hand it to the session - the skill's body, or
    /// the batch of notes as one message ([`App::branch_send`]).
    Hand,
    /// The queue's other view.
    View,
    /// One of the person's queue verbs on the entry under the cursor.
    Verb(Verb),
    /// The todos pane's `w`: open the job or the child the selected row waits on - the keyboard's
    /// half of a click on the row's `waits on …` link.
    WaitsOn,
    /// The monitors pane's `del`: retire the monitor under the cursor (`/monitor retire NAME`).
    Retire,
    /// The jobs pane's and a job's output's `del`: kill the running job (`/job kill ID`).
    KillJob,
    /// The queue's `o`: go into the session of the reviewer working the row.
    Reviewer,
    /// A key the VIEW names: a panel's key, `f`, `l`, or an action letter of the selected stop.
    /// A plugin pane's keys are its document's, so the table hands the alphabet over and the pane
    /// decides ([`App::plugin_key`]); a letter that is none of those falls through to the composer.
    PluginKey,
    /// Take the key and do nothing - it is not the composer's while this surface is up.
    Swallow,
    /// The todos pane's `d`: fold the done group away, or open it  -
    /// [`App::toggle_todos_fold_done`], and the switch it flips is remembered in `head.toml`.
    FoldDone,
    /// The session list's `del`: put the row under the cursor out of sight - [`App::archive_selected`],
    /// asked twice: the first press names what would go, the second does it. See `app::archive`.
    Remove,
    /// The rooms view's `z`: the roster also lists the offline members, or drops them.
    Roster,
    /// The rooms view's `del`: drop the newest failed line of the selected channel, once its
    /// reason has been read.
    DismissSend,
    /// The rooms view's `m`: open the DM of the session under the cursor.
    RoomDm,
    /// The rooms view's Enter on an empty composer: send the channel's failed line again, under
    /// a new id.
    ResendSend,
    /// The session list's `ctrl-z`: bring the last archived row back - [`App::unarchive_last`], the
    /// undo an archive has to have if a wrong one is not to cost a walk to the store.
    Undo,
    /// The rooms view's `ctrl-k`: the channel switcher - fuzzy over the channel labels and the DM
    /// peers, unread first. See [`App::rooms_switcher`].
    RoomSwitcher,
    /// The rooms view's `tab`: put the cursor on the newest message, so the arrows walk messages
    /// rather than channels from then on. See [`App::rooms_cursor_move`].
    RoomCursor,
    /// The rooms view's `R`: answer the message under the cursor, as the reply target.
    RoomReply,
    /// The rooms view's `y`: copy the message under the cursor.
    RoomCopy,
    /// The rooms view's `t`: show the thread of the message under the cursor.
    RoomThread,
    /// The rooms view's `u`: jump to the unread divider.
    RoomUnread,
    /// The rooms view's `G` and `end`: jump to the newest message.
    RoomTail,
    /// The rooms view's `n` and `N`: the next or the previous search hit.
    RoomSearchStep(bool),
    /// The pane's `?`: the card listing every key the pane takes.
    Keys,
    /// The `/branch` pane's `c`: mark the line under the cursor for a note. The note is typed, and
    /// Enter adds it to the batch ([`App::branch_mark`]).
    Mark,
    /// The `/branch` pane's `del`: the note under the cursor leaves the batch
    /// ([`App::branch_drop_note`]).
    DropNote,
    /// The `/branch` pane's `f`: read the branch again, for a commit made since the pane opened
    /// ([`App::branch_read_again`]).
    ReadAgain,
}

/// The verb a shared key stands for. [`VERBS`] gives each shared key one class, and every list pane
/// and the editor pane keep it; a pane's own verbs are [`Class::Own`] and go on letters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    Move,
    Page,
    Open,
    Remove,
    Filter,
    NextView,
    Leave,
    Own,
}

/// The one verb table for list panes, keyed by the bar's spelling of the key.
pub(crate) const VERBS: &[(&str, Class)] = &[
    ("↑", Class::Move),
    ("↓", Class::Move),
    ("enter", Class::Open),
    ("del", Class::Remove),
    ("/", Class::Filter),
    ("pgup/pgdn", Class::Page),
    ("tab", Class::NextView),
    ("esc", Class::Leave),
];

/// The class [`VERBS`] gives a key, or `None` for a key that is not shared.
pub(crate) fn verb_class(word: &str) -> Option<Class> {
    VERBS.iter().find(|(w, _)| *w == word).map(|(_, c)| *c)
}

impl Act {
    /// The verb class this act is. A scroll on a page key is a page, on an arrow a move.
    pub(crate) fn class(self, on: On) -> Class {
        match self {
            Act::Scroll if on == On::Page => Class::Page,
            Act::Cursor | Act::Scroll => Class::Move,
            Act::Page => Class::Page,
            Act::Filter => Class::Filter,
            Act::Open | Act::ResendSend => Class::Open,
            Act::Remove
            | Act::Verb(Verb::Rm)
            | Act::KillJob
            | Act::Retire
            | Act::DismissSend
            | Act::DropNote => Class::Remove,
            Act::View | Act::RoomCursor => Class::NextView,
            _ => Class::Own,
        }
    }
}

/// The head's own keys, in the order the bar ranks them: the key, and what pressing it does. This is
/// the table `key_dispatch` is judged by - a row whose key no longer does what its words say is a bar
/// that names a dead key - and the conversation's half of the hint bar is read from it.
pub(crate) const OWN: &[(Key, &str)] = &[
    (Key::CtrlF, "find"),
    (Key::CtrlN, "clears notes"),
    (Key::CtrlV, "newest result"),
    (Key::AltN, "newest notice"),
    (Key::AltU, "background updates"),
    (Key::CtrlP, "hold"),
];

/// A head key as the bar and `[keys]` spell it, or `None` for one of the composer's or the editor's
/// own, which no hint here names. Every word is one [`GLOBAL_CHORDS`] lists, so a hint and a refusal
/// spell one key.
pub(crate) fn key_word(k: &Key) -> Option<&'static str> {
    Some(match k {
        Key::CtrlS => "ctrl-s",
        Key::CtrlT => "ctrl-t",
        Key::CtrlG => "ctrl-g",
        Key::CtrlQ => "ctrl-q",
        Key::CtrlN => "ctrl-n",
        Key::CtrlF => "ctrl-f",
        Key::CtrlP => "ctrl-p",
        Key::CtrlV => "ctrl-v",
        Key::CtrlR => "ctrl-r",
        Key::CtrlX => "ctrl-x",
        Key::CtrlL => "ctrl-l",
        Key::CtrlO => "ctrl-o",
        Key::CtrlE => "ctrl-e",
        Key::CtrlBracket => "ctrl-]",
        Key::CtrlCaret => "ctrl-^",
        Key::CtrlC => "ctrl-c",
        Key::Esc => "esc",
        Key::AltN => "alt-n",
        // Spelled for a hint or a refusal, and left out of [`OWN`]: the bar has one alt row already and this
        // key is named by the clause under the row it opens, as alt-h and alt-j are named by what they do.
        Key::AltT => "alt-t",
        Key::AltU => "alt-u",
        _ => return None,
    })
}

/// The words a head key carries, from [`OWN`] - `None` for a key the bar has nothing to say about,
/// which the bar then leaves off rather than spelling by hand.
pub(crate) fn own_says(k: &Key) -> Option<&'static str> {
    OWN.iter().find(|(on, _)| on == k).map(|(_, says)| *says)
}

/// What the bar and the help say about a binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Says {
    /// Nothing: a key that is there to be swallowed, or that another binding already names.
    Nothing,
    Text(&'static str),
    /// It depends on the row under the cursor; the surface says ([`App::row_says`]).
    Row,
    /// It depends on a SWITCH, and the two ways it stands are the two answers: the help writes the
    /// words for both states, and the bar asks which way it stands now and says the act that would
    /// happen, so neither reading names a key that would do nothing.
    Switch(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Binding {
    pub(crate) on: &'static [On],
    pub(crate) guard: Guard,
    pub(crate) act: Act,
    pub(crate) says: Says,
}

const fn b(on: &'static [On], guard: Guard, act: Act, says: Says) -> Binding {
    Binding {
        on,
        guard,
        act,
        says,
    }
}

use Guard::{Always, EmptyComposer as Empty};
use Says::{Nothing, Row, Text};

const UPDOWN: &[On] = &[On::Up, On::Down];
const PAGE: Binding = b(&[On::Page], Always, Act::Scroll, Text("scroll"));
const WHEEL: Binding = b(&[On::Wheel], Always, Act::Scroll, Nothing);
const LIST: Binding = b(UPDOWN, Always, Act::Cursor, Text("moves"));
// A list's `/`: the line the pane is narrowed by, drawn over it (`app::filter`). The guard is every
// other letter's, so once the filter has words a `/` among them is just a character.
const FILTER: Binding = b(&[On::Char('/')], Empty, Act::Filter, Text("filters"));
// A list's page key moves its cursor a page, so the window that follows the cursor moves with it.
const LIST_PAGE: Binding = b(&[On::Page], Always, Act::Page, Text("pages"));

// ↑↓ scroll a reading surface, as they do on every other one: they fell through to
// the composer and recalled history under /help, and the Enter that followed was swallowed.
const READING: &[Binding] = &[b(UPDOWN, Always, Act::Scroll, Text("scroll")), PAGE, WHEEL];
const PICKER: &[Binding] = &[
    LIST,
    b(
        &[On::Right],
        Empty,
        Act::Expand,
        Text("expands it, or steps in"),
    ),
    b(
        &[On::Left],
        Empty,
        Act::Collapse,
        Text("collapses it, or steps out"),
    ),
    b(&[On::Enter], Empty, Act::Open, Says::Row),
    // `del` puts the row away and `ctrl-z` brings it back, asked twice: the first press says what
    // would go, the second does it. Not letters, because the picker's typed path is a session's
    // NUMBER OR NAME, so a bound letter would be the first character of a filter.
    b(
        &[On::Delete],
        Empty,
        Act::Remove,
        Text("archives it, rows and all (twice)"),
    ),
    b(
        &[On::Undo],
        Empty,
        Act::Undo,
        Text("brings the last archived back"),
    ),
    LIST_PAGE,
    // A notch is three rows of the same walk, like every other list's.
    b(&[On::Wheel], Always, Act::Page, Nothing),
];
const CONFIG: &[Binding] = &[
    LIST,
    FILTER,
    b(
        &[On::Enter],
        Always,
        Act::Open,
        Text("changes a row marked ✎"),
    ),
    LIST_PAGE,
    WHEEL,
];
const TODOS: &[Binding] = &[
    LIST,
    b(&[On::Enter], Empty, Act::Open, Row),
    b(&[On::Char('x')], Empty, Act::Alt, Row),
    b(&[On::Char('w')], Empty, Act::WaitsOn, Row),
    // No letter pauses the plan-checks: a pause is typed (`/nag pause`), so a stray key never
    // silences them. `d` folds the done group away; its words are the switch's own, so the bar
    // never offers `fold` over a group that is already shut.
    b(
        &[On::Char('d')],
        Empty,
        Act::FoldDone,
        Says::Switch("folds the done group, or shows it again"),
    ),
    LIST_PAGE,
    WHEEL,
];

/// The words `d` carries now: what it would DO, which is the half of the switch the bar must
/// not get wrong - a bar that went on saying `folds done` over a group that is already shut names
/// a key whose press does the opposite of what it says.
fn fold_done_says(folded: bool) -> &'static str {
    if folded { "shows done" } else { "folds done" }
}

/// The words `r` carries now, on the same rule: a bar offering `lists the offline` over a roster
/// that already lists them names a key whose press does the opposite of what it says.
fn roster_says(offline_shown: bool) -> &'static str {
    if offline_shown {
        "roster: hides the offline members"
    } else {
        "roster: lists the offline members"
    }
}

const TODO_ROW: &[Binding] = &[
    b(UPDOWN, Always, Act::Scroll, Text("scroll")),
    PAGE,
    WHEEL,
    // A reading surface with no field on it: a draft must not grow in the composer under it.
    b(&[On::Any], Always, Act::Swallow, Nothing),
];
const QUEUE: &[Binding] = &[
    LIST,
    // The verbs first, and the two that are not about the row last. A bar at eighty columns
    // keeps its head, so the keys that act on the row under the cursor come before Enter, and
    // Enter before `g` (the row's TARGET) and `o` (another session).
    b(
        &[On::Char('a')],
        Empty,
        Act::Verb(Verb::Approve),
        Text("approve"),
    ),
    b(&[On::Char('v')], Empty, Act::Verb(Verb::Veto), Text("veto")),
    b(&[On::Delete], Empty, Act::Verb(Verb::Rm), Text("withdraw")),
    b(
        &[On::Char('r')],
        Empty,
        Act::Verb(Verb::Restart),
        Text("restart"),
    ),
    b(
        &[On::Enter],
        Always,
        Act::Open,
        // The row's own words, because Enter means two things on this pane: it opens an
        // entry whole, and it opens the history's fold (`App::row_says`).
        Row,
    ),
    // `?` is where a reader who does not know the pane starts. After the verbs and Enter, because
    // a bar at eighty columns keeps its head and the keys that MOVE the row are the ones to keep.
    b(&[On::Char('?')], Empty, Act::Keys, Text("keys")),
    b(&[On::Tab], Always, Act::View, Text("switches the queue")),
    b(
        &[On::Char('o')],
        Empty,
        Act::Reviewer,
        Text("the reviewer's session"),
    ),
    b(
        &[On::Char('g')],
        Empty,
        Act::Verb(Verb::Regate),
        Text("the target gated again"),
    ),
    LIST_PAGE,
    WHEEL,
];
const QUEUE_ENTRY: &[Binding] = &[
    b(UPDOWN, Always, Act::Scroll, Text("scroll")),
    b(
        &[On::Char('o')],
        Empty,
        Act::Reviewer,
        Text("goes into the reviewer's session"),
    ),
    PAGE,
    WHEEL,
];
const STANDING: &[Binding] = &[
    LIST,
    FILTER,
    b(
        &[On::Enter],
        Always,
        Act::Open,
        Text("opens the note in the editor"),
    ),
    LIST_PAGE,
    WHEEL,
];
/// The skills: Enter opens the row's file in the editor like the standing notes. Handing a
/// body to the session is its own key, because it starts a turn.
const SKILLS: &[Binding] = &[
    LIST,
    FILTER,
    b(
        &[On::Enter],
        Always,
        Act::Open,
        Text("opens the skill's file in the editor"),
    ),
    b(
        &[On::Char('s')],
        Empty,
        Act::Hand,
        Text("hands the skill to the session"),
    ),
    LIST_PAGE,
    WHEEL,
];
const SUBAGENTS: &[Binding] = &[
    LIST,
    b(&[On::Enter], Always, Act::Open, Row),
    b(&[On::Char('p')], Empty, Act::Peek, Text("reads its output")),
    b(
        &[On::Char('M')],
        Empty,
        Act::Model,
        Text("goes into it and offers the models to answer on"),
    ),
    b(
        &[On::Char('O')],
        Empty,
        Act::Resume,
        Text("opens a closed child's session from the store"),
    ),
    LIST_PAGE,
    WHEEL,
];
const SUB_OUT: &[Binding] = &[
    b(UPDOWN, Always, Act::Scroll, Text("scroll")),
    b(&[On::Enter], Always, Act::Reread, Text("reads it again")),
    PAGE,
    WHEEL,
];
const JOBS: &[Binding] = &[
    LIST,
    FILTER,
    b(&[On::Enter], Always, Act::Open, Row),
    b(
        &[On::Delete],
        Empty,
        Act::KillJob,
        Text("kills the running one under the cursor"),
    ),
    LIST_PAGE,
    WHEEL,
];
const MONITORS: &[Binding] = &[
    LIST,
    FILTER,
    b(
        &[On::Enter],
        Always,
        Act::Open,
        Text("shows it whole, and the call that armed it"),
    ),
    b(
        &[On::Delete],
        Empty,
        Act::Retire,
        Text("retires the one under the cursor"),
    ),
    LIST_PAGE,
    WHEEL,
];
// The branch pane: what acts on the row under the cursor first, then the batch, then `?` - a bar
// at eighty columns keeps its head.
const BRANCH: &[Binding] = &[
    LIST,
    b(
        &[On::Char('c')],
        Empty,
        Act::Mark,
        Text("marks the line under the cursor for a note"),
    ),
    b(
        &[On::Char('s')],
        Empty,
        Act::Hand,
        Text("hands the notes to the session as one message"),
    ),
    b(
        &[On::Delete],
        Empty,
        Act::DropNote,
        Text("drops the note under the cursor"),
    ),
    b(
        &[On::Char('f')],
        Empty,
        Act::ReadAgain,
        Text("reads the branch again"),
    ),
    b(&[On::Char('?')], Empty, Act::Keys, Text("keys")),
    LIST_PAGE,
    WHEEL,
];
const JOB_OUT: &[Binding] = &[
    b(UPDOWN, Always, Act::Scroll, Text("scroll")),
    b(&[On::Right], Empty, Act::PageOut, Text("next page")),
    b(&[On::Left], Empty, Act::PageOut, Text("back")),
    b(&[On::Enter], Always, Act::PageOut, Text("reads on")),
    b(&[On::Delete], Empty, Act::KillJob, Text("kills it")),
    PAGE,
    WHEEL,
];
// The channel list takes the arrows and everything typed is the message: no Enter binding
// while anything is typed, so the composer's Enter posts - and on an empty composer Enter
// resends the channel's failed line. Page keys and the wheel scroll the chat.
const ROOMS: &[Binding] = &[
    b(UPDOWN, Always, Act::Cursor, Text("switches room")),
    b(
        &[On::Char('z')],
        Empty,
        Act::Roster,
        Says::Switch("roster: lists or hides the offline members"),
    ),
    b(
        &[On::Delete],
        Empty,
        Act::DismissSend,
        Text("dismisses the failed line"),
    ),
    b(
        &[On::Char('m')],
        Empty,
        Act::RoomDm,
        Text("on a session, opens its DM"),
    ),
    b(
        &[On::Enter],
        Empty,
        Act::ResendSend,
        Text("resends the failed line; on a session, switches to it"),
    ),
    // The chat keys. Tab puts a cursor on a message and the arrows walk messages; the rest act on
    // the message under that cursor, and with no cursor they decline to the composer.
    b(
        &[On::KillToEnd],
        Empty,
        Act::RoomSwitcher,
        Text("switches room"),
    ),
    b(
        &[On::Tab],
        Empty,
        Act::RoomCursor,
        Text("selects a message"),
    ),
    b(
        &[On::Char('R')],
        Empty,
        Act::RoomReply,
        Text("replies to it"),
    ),
    b(&[On::Char('y')], Empty, Act::RoomCopy, Text("copies it")),
    b(&[On::Char('t')], Empty, Act::RoomThread, Text("its thread")),
    b(
        &[On::Char('u')],
        Empty,
        Act::RoomUnread,
        Text("the unread divider"),
    ),
    b(
        &[On::Char('G'), On::End],
        Empty,
        Act::RoomTail,
        Text("the newest"),
    ),
    // `Nothing`, unlike the rest: a step through a search's hits means nothing while no search is
    // open, and the bar does not spell a key that would do nothing on this frame.
    b(&[On::Char('n')], Empty, Act::RoomSearchStep(true), Nothing),
    b(&[On::Char('N')], Empty, Act::RoomSearchStep(false), Nothing),
    LIST_PAGE,
    WHEEL,
];
// The arrows scroll a listing of text and walk the `/pane` listing's rows, whose Enter opens
// the pane; the row decides which (`App::row_says`).
const LISTING: &[Binding] = &[
    b(UPDOWN, Always, Act::Cursor, Row),
    b(&[On::Enter], Empty, Act::Open, Row),
    b(&[On::Page], Always, Act::Page, Row),
    WHEEL,
];
// A project's conversation search: the arrows walk the hits the daemon answered with and Enter
// opens the conversation at the row that matched. Every other key is the find bar's, which owns
// the keyboard while it is open - this table is what the bar and the help read.
const SEARCH: &[Binding] = &[
    b(UPDOWN, Always, Act::Cursor, Row),
    b(&[On::Enter], Empty, Act::Open, Row),
    b(&[On::Page], Always, Act::Page, Row),
    WHEEL,
];
// A plugin's pane: the host's keys, and the plugin's own behind them. The panel keys and the
// action letters are the VIEW's, which a static table cannot name, so one last binding hands
// every other key to [`App::plugin_key`], and a letter that is none of those falls through.
const PLUGIN: &[Binding] = &[
    LIST,
    b(
        &[On::Enter],
        Always,
        Act::Open,
        Text("reads the selected row whole"),
    ),
    LIST_PAGE,
    WHEEL,
    b(&[On::Any], Empty, Act::PluginKey, Nothing),
];
// A detail is one stop read whole: it scrolls, and it says what Esc does. There is no field on
// it, so a draft must not grow in the composer under it - the same rule the todo row keeps.
const PLUGIN_DETAIL: &[Binding] = &[
    b(UPDOWN, Always, Act::Scroll, Text("scroll")),
    PAGE,
    WHEEL,
    b(&[On::Any], Always, Act::Swallow, Nothing),
];

impl Surface {
    /// The words the table writes for a one-letter binding - `a` reads `approve` on the queue.
    /// A bar's own words for such a key are these, so a scanner can tell the key from prose.
    pub(crate) fn letter_says(c: char) -> Vec<&'static str> {
        Surface::ALL
            .iter()
            .flat_map(|s| s.bindings())
            .filter(|b| b.on.contains(&On::Char(c)))
            .filter_map(|b| match b.says {
                Says::Text(t) => Some(t),
                _ => None,
            })
            .collect()
    }

    /// The surface's keys - the one table its dispatch, its bar and its help read.
    pub(crate) fn bindings(self) -> &'static [Binding] {
        match self {
            Surface::Help | Surface::Stats => READING,
            Surface::Picker => PICKER,
            Surface::Config => CONFIG,
            Surface::Todos => TODOS,
            Surface::TodoRow => TODO_ROW,
            Surface::Queue => QUEUE,
            Surface::QueueEntry => QUEUE_ENTRY,
            Surface::Standing => STANDING,
            Surface::Skills => SKILLS,
            Surface::Subagents => SUBAGENTS,
            Surface::SubOut => SUB_OUT,
            Surface::Jobs => JOBS,
            Surface::JobOut => JOB_OUT,
            Surface::Monitors => MONITORS,
            Surface::Branch => BRANCH,
            Surface::PluginPane => PLUGIN,
            Surface::PluginDetail => PLUGIN_DETAIL,
            Surface::Listing => LISTING,
            Surface::Search => SEARCH,
            Surface::Rooms => ROOMS,
            Surface::Keys => READING,
        }
    }

    /// What Esc does here, said last on the bar: a pane closes; an overlay goes back to the
    /// list it was opened from, because that list is the next entry on the stack.
    pub(crate) fn esc_says(self) -> &'static str {
        match self {
            Surface::TodoRow => "esc back to the list",
            Surface::QueueEntry => "esc back to the queue",
            Surface::SubOut => "esc back to the subagents",
            Surface::JobOut => "esc back to the jobs",
            Surface::PluginDetail => "esc back to the pane",
            Surface::Keys => "esc back to the pane it listed",
            _ => "esc closes",
        }
    }

    /// A pane whose arrows walk rows, and so whose shared keys [`VERBS`] holds to one meaning.
    /// Exhaustive, so a new surface has to say which it is.
    pub(crate) fn is_list(self) -> bool {
        match self {
            Surface::Picker
            | Surface::Config
            | Surface::Todos
            | Surface::Queue
            | Surface::Standing
            | Surface::Skills
            | Surface::Subagents
            | Surface::Jobs
            | Surface::Monitors
            | Surface::Branch
            | Surface::PluginPane
            | Surface::Listing
            | Surface::Search
            | Surface::Rooms => true,
            Surface::Help
            | Surface::Stats
            | Surface::TodoRow
            | Surface::QueueEntry
            | Surface::SubOut
            | Surface::JobOut
            | Surface::PluginDetail
            | Surface::Keys => false,
        }
    }

    /// The surface as the bar names it after "esc back to the".
    pub(crate) fn short_name(self) -> &'static str {
        match self {
            Surface::Help => "help",
            Surface::Stats => "status",
            Surface::Picker => "sessions",
            Surface::Config => "settings",
            Surface::Todos => "todos",
            Surface::TodoRow => "todo row",
            Surface::Queue => "queue",
            Surface::QueueEntry => "queue entry",
            Surface::Standing => "standing notes",
            Surface::Skills => "skills",
            Surface::Subagents => "subagents",
            Surface::SubOut => "subagent's output",
            Surface::Jobs => "jobs",
            Surface::JobOut => "job's output",
            Surface::Monitors => "monitors",
            Surface::Branch => "branch",
            Surface::PluginPane => "pane",
            Surface::PluginDetail => "row read whole",
            Surface::Listing => "listing",
            Surface::Search => "conversation search",
            Surface::Rooms => "rooms",
            Surface::Keys => "the keys",
        }
    }

    /// The surface's one-word name in `leticode.toml`'s `[keys]` (`"todos.d" = "f"`). A bad surface
    /// name's refusal lists every one of them.
    pub(crate) fn key_name(self) -> &'static str {
        match self {
            Surface::Help => "help",
            Surface::Stats => "stats",
            Surface::Picker => "picker",
            Surface::Config => "config",
            Surface::Todos => "todos",
            Surface::TodoRow => "todo-row",
            Surface::Queue => "queue",
            Surface::QueueEntry => "queue-entry",
            Surface::Standing => "standing",
            Surface::Skills => "skills",
            Surface::Subagents => "subagents",
            Surface::SubOut => "subout",
            Surface::Jobs => "jobs",
            Surface::JobOut => "jobout",
            Surface::Monitors => "monitors",
            Surface::Branch => "branch",
            Surface::PluginPane => "pane",
            Surface::PluginDetail => "detail",
            Surface::Listing => "listing",
            Surface::Search => "search",
            Surface::Rooms => "rooms",
            Surface::Keys => "keys",
        }
    }

    /// The surface a `[keys]` name names, or `None` for a word this head has no surface for.
    pub(crate) fn of_key_name(word: &str) -> Option<Surface> {
        Surface::ALL
            .into_iter()
            .find(|s| s.key_name().eq_ignore_ascii_case(word.trim()))
    }

    /// What a surface takes that is not a key: the typed path a list advertises.
    pub(crate) fn typed_says(self) -> Option<&'static str> {
        match self {
            Surface::Picker => Some("type a number or a name to switch · /new [title]"),
            Surface::Todos => Some("/todo rm N removes one of yours"),
            Surface::Rooms => Some("type to post · >N text replies · /dm NAME text"),
            Surface::Skills => Some("/skills NAME text hands it with a line"),
            Surface::Branch => Some("type a note for the marked line · enter adds it"),
            _ => None,
        }
    }

    /// The chord that opens it, read by `key_chords` to dispatch and by the bar and the help
    /// to say - one entry, so a chord cannot be advertised and do nothing.
    pub(crate) fn chord(self) -> Option<(&'static str, Key)> {
        match self {
            Surface::Picker => Some(("ctrl-s", Key::CtrlS)),
            Surface::Todos => Some(("ctrl-t", Key::CtrlT)),
            Surface::Subagents => Some(("ctrl-g", Key::CtrlG)),
            Surface::Jobs => Some(("ctrl-q", Key::CtrlQ)),
            _ => None,
        }
    }

    /// The surface a key is the chord of.
    pub(crate) fn of_chord(k: &Key) -> Option<Surface> {
        Surface::ALL
            .into_iter()
            .find(|s| s.chord().is_some_and(|(_, c)| &c == k))
    }

    /// The verb that opens it, for the help.
    pub(crate) fn verb(self) -> Option<&'static str> {
        match self {
            Surface::Help => Some("/help"),
            Surface::Stats => Some("/status"),
            Surface::Picker => Some("/sessions"),
            Surface::Config => Some("/config"),
            Surface::Todos => Some("/todos"),
            Surface::Queue => Some("/queue"),
            Surface::Standing => Some("/standing"),
            Surface::Skills => Some("/skills"),
            Surface::Subagents => Some("/subagents"),
            Surface::Jobs => Some("/jobs"),
            Surface::Monitors => Some("/monitors"),
            Surface::Branch => Some("/branch"),
            Surface::PluginPane => Some("/pane NAME"),
            Surface::SubOut => Some("/peek ID"),
            Surface::Rooms => Some("/rooms"),
            _ => None,
        }
    }

    /// What it is, in the help's words.
    pub(crate) fn about(self) -> &'static str {
        match self {
            Surface::Help => "this list",
            Surface::Stats => {
                "this head's counters — dropped, scrubbed, resync — and what each means"
            }
            Surface::Picker => "the session list",
            Surface::Config => {
                "every setting and where it came from; the first row toggles the diff view \
                 between split and unified"
            }
            Surface::Todos => {
                "the todos pane: the model's plan, your own rows, and the repo's TODO.md read-only"
            }
            Surface::TodoRow => "one todo row, read whole",
            Surface::Queue => {
                "the merge queue — every entry being served toward main, in a review and a \
                 merge view"
            }
            Surface::QueueEntry => "one queue entry, whole",
            Surface::Standing => {
                "the notes the harness reads into the prompt, one row each, with the form the \
                 budget gave it (`verbatim`, or `indexed` when only its headings fit). NOT \
                 /notes, which is what this head has shown"
            }
            Surface::Skills => {
                "the skills this box has — the name, where it was found and its one line. Enter \
                 opens the skill's file in the editor, `s` hands its body to the session"
            }
            Surface::Subagents => {
                "the subagent tree; enter goes into that subagent's session, and esc inside a \
                 subagent goes back up"
            }
            Surface::SubOut => "one subagent's output, read without leaving",
            Surface::Jobs => "the background jobs this session started",
            Surface::JobOut => "one job's output",
            Surface::Monitors => {
                "what this session is watching: the monitors the model armed — a timer, a job, a \
                 file, a port, a process or a command — with the time each has left, and the \
                 ones that ended and how"
            }
            Surface::Listing => "a slash command's listing",
            Surface::Search => {
                "a conversation search's hits over this project's sessions — the title, the \
                 folder, the time, whose words matched and the line around them; enter opens \
                 that conversation at the row"
            }
            Surface::Rooms => {
                "the chat rooms: the host room, one room per project and your DMs on the left, \
                 the selected room on the right; what you type posts as operator"
            }
            Surface::PluginPane => {
                "a plugin's pane: the dashboard a `pane` hook answered — its panels, what \
                 tripped, and what every label means; a panel's key opens its view, enter reads \
                 a row whole"
            }
            Surface::PluginDetail => "one row of a plugin's pane, read whole",
            Surface::Keys => "every key the pane under it takes, and what each one does",
            Surface::Branch => {
                "this session's branch against its base, file by file and line by line: `c` marks \
                 a line, the note you type and Enter add it to the batch, `s` hands the batch to \
                 the session as one message"
            }
        }
    }
}

impl App {
    /// The binding a key reaches on surface `s`, guard and all - the dispatch's question. A note
    /// being typed on the branch pane takes every letter: the pane's letters wait for an empty
    /// composer as though the line were there already, or the first letter of "should be None"
    /// would be `s`.
    pub(crate) fn binding_for(&self, s: Surface, k: &Key) -> Option<Binding> {
        let empty = self.editor.text().is_empty()
            && !(s == Surface::Branch && self.branch.marked.is_some());
        s.bindings().iter().copied().find(|b| {
            (b.guard == Guard::Always || empty)
                && b.on
                    .iter()
                    .any(|o| self.key_overrides.moved(s, *o).matches(k))
        })
    }

    /// The keys of one binding as the bar and the help say them, with `[keys]`'s moves applied: a
    /// rebound key the bar still spelled the old way would advertise a press that does nothing,
    /// which is the one thing the rebinding rule exists to prevent.
    pub(crate) fn keys_label(&self, s: Surface, on: &[On]) -> String {
        let moved: Vec<On> = on.iter().map(|o| self.key_overrides.moved(s, *o)).collect();
        keys_label(&moved)
    }

    /// The words for a row-dependent binding, from the row under the cursor.
    fn row_says(&self, s: Surface, b: &Binding) -> Option<String> {
        match (s, b.act) {
            (Surface::Listing, Act::Cursor | Act::Page) if self.listed_panes().is_empty() => {
                Some("scroll".to_string())
            }
            (Surface::Listing, Act::Page) => Some("pages".to_string()),
            (Surface::Listing, Act::Cursor) => Some("moves".to_string()),
            (Surface::Listing, Act::Open) => {
                (!self.listed_panes().is_empty()).then(|| "opens the pane".to_string())
            }
            // What Enter does on the session under the cursor is the ROW's own words, read by
            // [`App::list_says`] - a picker's footer is a function of the row, and spelling it
            // here twice is how the two drifted. A row with no act drops the binding from the bar.
            (Surface::Picker, Act::Open) => self
                .picker_list(self.picker_width(), self.picker_height())
                .selected(self.picker_sel)
                .and_then(|row| self.list_says(row))
                .map(str::to_string),
            // Said only on a row that waits on something - `w` is not on the bar over a
            // row it would do nothing on.
            (Surface::Todos, Act::WaitsOn) => self.selected_wait().map(|w| match w {
                WaitOn::Job(_) => "opens the job it waits on".to_string(),
                WaitOn::Child(_) => "reads the child it waits on".to_string(),
            }),
            (Surface::Todos, act) => {
                let stops = self.todos_stops();
                let at = self.todos_sel.min(stops.len().saturating_sub(1));
                let waits_on_you =
                    |c: &String| self.operator_asks().iter().any(|a| &a.content == c);
                Some(
                    match (stops.get(at), act) {
                        (Some(TodoStop::Add), _) => "opens the card",
                        // A row waiting on you opens its question (`todos_read`), and the bar
                        // says so - it said "reads it whole".
                        (Some(TodoStop::Mine(c) | TodoStop::Theirs(c)), Act::Open)
                            if waits_on_you(c) =>
                        {
                            "answers its question"
                        }
                        (_, Act::Open) => "reads it whole",
                        (Some(TodoStop::Mine(_)), _) => "toggles it done",
                        (Some(TodoStop::Repo(_)), _) => "unfolds the item",
                        _ => return None,
                    }
                    .to_string(),
                )
            }
            (Surface::Subagents, _) => Some(
                match self.subagent_stops().get(self.subagents_sel) {
                    Some(SubStop::Finished) => "unfolds finished",
                    _ => "goes into it",
                }
                .to_string(),
            ),
            (Surface::Jobs, _) => Some(
                match self.job_stops().get(self.jobs_sel) {
                    Some(JobStop::Finished) => "unfolds finished",
                    _ => "reads the job's output",
                }
                .to_string(),
            ),
            // Enter on the queue opens a row or the history's fold, and the bar says which of
            // the two this row is - the same question the key answers (`App::queue_fold`).
            (Surface::Queue, Act::Open) => Some(
                match self.queue_row_folds() {
                    Some(true) => "closes the finished rows",
                    Some(false) => "shows the finished rows",
                    None => "opens it whole",
                }
                .to_string(),
            ),
            _ => None,
        }
    }

    /// The words for a SWITCH binding, from the head - see [`Says::Switch`]. `None` for an act
    /// this table has no words for, and the bar then says nothing rather than guessing.
    pub(crate) fn switch_says(&self, b: &Binding) -> Option<String> {
        match b.act {
            Act::FoldDone => Some(fold_done_says(self.todos_fold_done).to_string()),
            Act::Roster => Some(roster_says(self.rooms.roster_all).to_string()),
            _ => None,
        }
    }

    /// The bar's words for surface `s`, generated from its table: each binding that says
    /// something, two bindings that say the same thing joined (`enter or tab opens the card`),
    /// the typed path the surface advertises, and what Esc does.
    pub(crate) fn surface_hint(&self, s: Surface) -> String {
        let mut parts: Vec<(String, String)> = Vec::new();
        for b in s.bindings() {
            let says = match b.says {
                Says::Nothing => continue,
                Says::Text(t) => t.to_string(),
                Says::Row => match self.row_says(s, b) {
                    Some(t) => t,
                    None => continue,
                },
                // A switch says what its next press would do, which is the head's answer and
                // not the row's.
                Says::Switch(_) => match self.switch_says(b) {
                    Some(t) => t,
                    None => continue,
                },
            };
            // The queue's verbs are the ROW's: the bar names the keys that would move the row
            // under the cursor, so it never offers an action the daemon would refuse, and the keys
            // that would are not pushed off a narrow bar by ones that would not.
            if s == Surface::Queue && !self.queue_key_moves(b.act) {
                continue;
            }
            let label = self.keys_label(s, b.on);
            // Navigation keys that do the same thing read as one run (`↑↓ pgup/pgdn scroll`);
            // two keys for one act read as a choice (`enter or tab opens the card`).
            let moving = b.on.iter().all(|o| {
                matches!(
                    o,
                    On::Up | On::Down | On::Left | On::Right | On::Page | On::Wheel
                )
            });
            match parts.last_mut() {
                Some((l, last)) if *last == says && moving => *l = format!("{l} {label}"),
                Some((l, last)) if *last == says => *l = format!("{l} or {label}"),
                _ => parts.push((label, says)),
            }
        }
        let mut out: Vec<String> = parts.into_iter().map(|(l, s)| format!("{l} {s}")).collect();
        out.extend(s.typed_says().map(str::to_string));
        // Esc goes back to whatever is under this surface, and a job's output or a child's
        // read can be opened from the todos pane's `waits on` link as well as from its own list  -
        // so when the surface below is the todos pane, the bar says so instead of the fixed words.
        out.push(self.esc_hint(s));
        out.join(" · ")
    }

    /// What Esc does on surface `s`, as the bar says it. A job's output or a child's read can be
    /// opened from the todos pane's `waits on` link, or by `/peek ID` over whatever is drawn, so
    /// those two name the surface actually below them instead of the fixed words.
    pub(crate) fn esc_hint(&self, s: Surface) -> String {
        let below = self.surfaces.iter().rev().nth(1).map(|o| o.surface);
        match (s, below) {
            (Surface::JobOut | Surface::SubOut, None) => "esc back to the conversation".to_string(),
            (Surface::JobOut | Surface::SubOut, Some(b)) => {
                format!("esc back to the {}", b.short_name())
            }
            _ => s.esc_says().to_string(),
        }
    }

    /// The help's row for surface `s`, with THIS head's `[keys]` in force - what the head's own
    /// tests ask. The help screen is a free function of `cfg` and the overrides
    /// ([`surface_help_keys`]), because `ui::panes::help` draws from those and has no `App`.
    #[cfg(test)]
    pub(crate) fn surface_help(&self, s: Surface) -> Option<(String, String)> {
        surface_help_keys(s, &self.key_overrides)
    }

    /// The `?` card: every key of the pane it was opened over, one row each. The pane is the
    /// surface under the card, and its table is what the rows are read from.
    pub(crate) fn open_key_card(&mut self, pane: Surface) -> Option<Action> {
        debug_assert_eq!(self.focused_surface(), Some(pane));
        self.push_surface(Surface::Keys);
        // Nothing is asked of the daemon: the rows are the head's own table.
        None
    }

    /// The lines of that card - the pane's own table, so the card cannot name a key the pane does
    /// not take, and each row's sentence is the verb's rather than the bar's one word.
    pub(crate) fn key_card_lines(&self, w: usize) -> Vec<String> {
        // The pane that pushed the card, which is the surface under it. A card with nothing under
        // it is drawn from the queue's table: the pane that has one.
        let s = self
            .surfaces
            .iter()
            .rev()
            .nth(1)
            .map(|o| o.surface)
            .unwrap_or(Surface::Queue);
        let rows: Vec<(String, String)> = surface_key_rows(s, &self.key_overrides)
            .into_iter()
            .map(|r| match r.act {
                Act::Verb(v) => (r.label, v.about().to_string()),
                Act::Keys => (
                    r.label,
                    "lists every key this pane takes, which is the card you are reading"
                        .to_string(),
                ),
                _ => (r.label, r.says),
            })
            .collect();
        crate::ui::panes::help::key_card_lines(&self.cfg, w, s.short_name(), &rows)
    }
}

/// One row of a pane's `?` card: the keys as the bar labels them, what it does, and the act, so a
/// surface's own words can replace the table's when it has better ones.
pub(crate) struct KeyRow {
    pub(crate) label: String,
    pub(crate) says: String,
    pub(crate) act: Act,
}

/// Every key surface `s` takes, one [`KeyRow`] each, from the table its dispatch reads. Both
/// directions of a switch are said: the card is read without a list in front of it.
pub(crate) fn surface_key_rows(s: Surface, keys: &KeyOverrides) -> Vec<KeyRow> {
    let label = |on: &[On]| {
        let moved: Vec<On> = on.iter().map(|o| keys.moved(s, *o)).collect();
        keys_label(&moved)
    };
    s.bindings()
        .iter()
        .filter_map(|b| {
            let says = match b.says {
                Says::Nothing => return None,
                Says::Text(t) => t.to_string(),
                Says::Row => "acts on the row under the cursor".to_string(),
                Says::Switch(both) => both.to_string(),
            };
            Some(KeyRow {
                label: label(b.on),
                says,
                act: b.act,
            })
        })
        .collect()
}

/// [`App::surface_help`] as a function of the table and the moves - for the help screen, which is
/// drawn from `cfg` and the overrides and has no `App` to ask.
pub(crate) fn surface_help_keys(s: Surface, keys: &KeyOverrides) -> Option<(String, String)> {
    let opened = match (s.chord(), s.verb()) {
        (Some((c, _)), Some(v)) => format!("{c}  {v}"),
        (None, Some(v)) => v.to_string(),
        (Some((c, _)), None) => c.to_string(),
        (None, None) => return None,
    };
    let label = |on: &[On]| {
        let moved: Vec<On> = on.iter().map(|o| keys.moved(s, *o)).collect();
        keys_label(&moved)
    };
    let listed: Vec<String> = s
        .bindings()
        .iter()
        .filter_map(|b| match b.says {
            Says::Text(t) => Some(format!("{} {t}", label(b.on))),
            Says::Row => Some(format!("{} acts on the row", label(b.on))),
            // Both directions on the help screen: it is read without a list in front of
            // it, so a reader is owed what the key does in either state of the switch.
            Says::Switch(help) => Some(format!("{} {help}", label(b.on))),
            Says::Nothing => None,
        })
        .collect();
    let guarded = s
        .bindings()
        .iter()
        .any(|b| b.on.iter().any(|o| matches!(o, On::Char(_))));
    let mut text = s.about().to_string();
    if !listed.is_empty() {
        text.push_str(": ");
        text.push_str(&listed.join(", "));
    }
    if guarded {
        text.push_str(" (letters act only on an empty prompt)");
    }
    Some((opened, text))
}

/// The keys of a binding as one label: `↑↓`, `enter`, `pgup/pgdn`.
fn keys_label(on: &[On]) -> String {
    let labels: Vec<String> = on.iter().map(|o| o.label()).collect();
    if on
        .iter()
        .all(|o| matches!(o, On::Up | On::Down | On::Left | On::Right))
    {
        labels.concat()
    } else {
        labels.join(" or ")
    }
}

/// The surface keys `leticode.toml`'s `[keys]` moves: `(surface, from, to)`, resolved against the
/// tables in this file. Empty is the shipped head.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct KeyOverrides {
    moves: Vec<(Surface, On, On)>,
}

impl KeyOverrides {
    /// Resolve each `[keys]` line `SURFACE.KEY = KEY`. Refused with its line number: an unknown
    /// surface, a word that is no key, a globally claimed chord, a key the surface does not bind,
    /// or a target another binding of that surface already takes.
    pub(crate) fn resolve(keys: &leticode_config::KeyKeys) -> (KeyOverrides, Vec<String>) {
        let mut moves = Vec::new();
        let mut problems = Vec::new();
        for r in &keys.rebind {
            let (surface, key) = r
                .name
                .rsplit_once('.')
                .expect("the reader refuses a dotless name");
            let Some(surface) = Surface::of_key_name(surface) else {
                problems.push(format!(
                    "{}: [keys] `{}` names no surface - the surfaces are {}",
                    r.from,
                    surface_tail(&r.name),
                    names(
                        &Surface::ALL
                            .iter()
                            .map(|s| s.key_name().to_string())
                            .collect::<Vec<_>>()
                    )
                ));
                continue;
            };
            let from = match binding_word(key, r, &mut problems) {
                Some(on) => on,
                None => continue,
            };
            if !surface.bindings().iter().any(|b| b.on.contains(&from)) {
                problems.push(format!(
                    "{}: [keys] `{}` is not a key of the {} - it takes {}",
                    r.from,
                    key,
                    surface.key_name(),
                    surface_keys(surface)
                ));
                continue;
            }
            let to = match target_word(&r.key, r, &mut problems) {
                Some(on) => on,
                None => continue,
            };
            // A move onto a shared key keeps the verb table: `enter` cannot come to mean withdraw.
            let moved = surface.bindings().iter().find(|b| b.on.contains(&from));
            if surface.is_list()
                && let Some(want) = verb_class(&to.label())
                && moved.is_some_and(|b| b.act.class(to) != want)
            {
                problems.push(format!(
                    "{}: [keys] `{}` is a shared key on every list pane and means {want:?} there",
                    r.from, r.key
                ));
                continue;
            }
            if let Some(clash) = surface
                .bindings()
                .iter()
                .find(|b| b.on.contains(&to) && !b.on.contains(&from))
            {
                problems.push(format!(
                    "{}: [keys] `{}` is already taken on the {} - {}",
                    r.from,
                    r.key,
                    surface.key_name(),
                    clash_words(clash)
                ));
                continue;
            }
            moves.push((surface, from, to));
        }
        (KeyOverrides { moves }, problems)
    }

    /// The key `on` reaches on surface `s`: itself, or what the file moved it to.
    pub(crate) fn moved(&self, s: Surface, on: On) -> On {
        self.moves
            .iter()
            .find(|(surface, from, _)| *surface == s && *from == on)
            .map(|(_, _, to)| *to)
            .unwrap_or(on)
    }
}

/// The words of the keys the head claims whatever is open: `key_dispatch`'s Esc and ctrl-c, the
/// two `Show` chords, and every arm of `key_chords`. A rebinding may not target one - a surface
/// never sees it, so the key would be advertised and do nothing.
pub(crate) const GLOBAL_CHORDS: &[&str] = &[
    "esc", "ctrl-c", "ctrl-^", "ctrl-]", "ctrl-e", "ctrl-f", "ctrl-g", "ctrl-l", "ctrl-n",
    "ctrl-o", "ctrl-p", "ctrl-q", "ctrl-r", "ctrl-s", "ctrl-t", "ctrl-v", "ctrl-x",
];

/// The head chord a key is, and what it opens, for the editor pane's refusal: an unexplained
/// refusal reads as a dead key. Read from the dispatch tables, so a hint cannot name a key nothing
/// acts on.
pub(crate) fn head_chord(k: &Key) -> Option<(&'static str, &'static str)> {
    if let Some(s) = Surface::of_chord(k) {
        return s.chord().map(|(word, _)| (word, s.short_name()));
    }
    let show = k.show()?;
    show.chord().map(|(word, _)| (word, show.name()))
}

/// A key as `[keys]` spells it, when it is one the vocabulary knows and a surface may take: one
/// character as the terminal sends it, or one of these names. The reverse of [`On::label`] where
/// that label is a word, and the pair is one table so a name and its key cannot drift.
const NAMED_KEYS: &[(&str, On)] = &[
    ("up", On::Up),
    ("down", On::Down),
    ("left", On::Left),
    ("right", On::Right),
    ("enter", On::Enter),
    ("tab", On::Tab),
    ("del", On::Delete),
    ("delete", On::Delete),
    ("end", On::End),
    ("pgup", On::Page),
    ("pgdn", On::Page),
    ("page", On::Page),
    ("ctrl-z", On::Undo),
    ("ctrl-k", On::KillToEnd),
];

/// What one written word is: a key a surface may take, one the head owns globally, or a word this
/// build does not know.
pub(crate) enum Word {
    On(On),
    Global,
    Unknown,
}

pub(crate) fn word_of(word: &str) -> Word {
    let w = word.trim();
    if let Some((_, on)) = NAMED_KEYS.iter().find(|(n, _)| w.eq_ignore_ascii_case(n)) {
        return Word::On(*on);
    }
    if GLOBAL_CHORDS.iter().any(|g| w.eq_ignore_ascii_case(g)) {
        return Word::Global;
    }
    let mut chars = w.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Word::On(On::Char(c)),
        _ => Word::Unknown,
    }
}

/// The `SURFACE.KEY` name's key half, as a binding key - or the refusal that says which mistake
/// it is.
fn binding_word(key: &str, r: &leticode_config::Rebind, problems: &mut Vec<String>) -> Option<On> {
    match word_of(key) {
        Word::On(on) => Some(on),
        Word::Global => {
            problems.push(format!(
                "{}: [keys] `{}` is one of the head's global chords - a binding is rebound within \
                 its surface, and the chords are the head's whatever is open",
                r.from, key
            ));
            None
        }
        Word::Unknown => {
            problems.push(format!(
                "{}: [keys] `{}` is not a key this head spells - it takes a letter, or {}",
                r.from,
                key,
                names(
                    &NAMED_KEYS
                        .iter()
                        .map(|(n, _)| n.to_string())
                        .collect::<Vec<_>>()
                )
            ));
            None
        }
    }
}

/// What a binding does, in one clause - the half of a refusal that says which binding already owns
/// the key the file moved something onto.
fn clash_words(b: &Binding) -> String {
    match b.says {
        Says::Text(t) | Says::Switch(t) => t.to_string(),
        Says::Row => "the row's act".to_string(),
        Says::Nothing => "a key this surface already takes".to_string(),
    }
}

/// The new key, or the refusal - said on its own because a rebind TOWARDS a chord is
/// the mistake that would take a surface key and make it a key nothing reaches.
fn target_word(key: &str, r: &leticode_config::Rebind, problems: &mut Vec<String>) -> Option<On> {
    match word_of(key) {
        Word::On(on) => Some(on),
        Word::Global => {
            problems.push(format!(
                "{}: [keys] `{}` is one of the head's global chords and is not rebindable - a \
                 binding is rebound within its surface, never the head's own escape",
                r.from, key
            ));
            None
        }
        Word::Unknown => {
            problems.push(format!(
                "{}: [keys] `{}` is not a key this head spells - it takes a letter, or {}",
                r.from,
                key,
                names(
                    &NAMED_KEYS
                        .iter()
                        .map(|(n, _)| n.to_string())
                        .collect::<Vec<_>>()
                )
            ));
            None
        }
    }
}

/// The key half of a `SURFACE.KEY` name, for a refusal that named a surface this head has not got.
fn surface_tail(name: &str) -> &str {
    name.split_once('.').map(|(s, _)| s).unwrap_or(name)
}

/// Every key a surface's table takes, as one list - what a refusal owes a reader who asked for a
/// key the surface does not bind.
fn surface_keys(surface: Surface) -> String {
    let mut words: Vec<String> = Vec::new();
    for b in surface.bindings() {
        for o in b.on {
            let w = match o {
                On::Char(c) => c.to_string(),
                other => other.label(),
            };
            if !words.contains(&w) {
                words.push(w);
            }
        }
    }
    words.join(" ")
}
