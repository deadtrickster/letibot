//! The help screen (`/help`): this head's keys and verbs, drawn by `rano::agent::help`. The rows are
//! the head's - they are what it does - except the keys both programs share, which come from rano's
//! table, and the layout is rano's.

use crate::ui::render::{RenderConfig, row_strings};
use rano::agent::help::HelpPane;

#[cfg(test)]
pub(crate) fn help_lines(
    cfg: &RenderConfig,
    w: usize,
    keys: &crate::app::KeyOverrides,
) -> Vec<String> {
    help_lines_with(cfg, w, keys, &[])
}

/// [`help_lines`] with the session's command files, `(name, description)`, listed before `/quit`.
pub(crate) fn help_lines_with(
    cfg: &RenderConfig,
    w: usize,
    keys: &crate::app::KeyOverrides,
    commands: &[(String, String)],
) -> Vec<String> {
    // The panes' rows are generated from `Surface::bindings`, the table their keys are dispatched
    // from, so help cannot name a key a pane does not take or miss one it does. `keys` is
    // `leticode.toml`'s `[keys]`, so a rebound key is the one named.
    let panes: Vec<(String, String)> = crate::app::Surface::ALL
        .into_iter()
        .filter_map(|s| crate::app::surface_help_keys(s, keys))
        .collect();
    let rows = [
        (
            "enter",
            "send what you typed; while a turn runs it is queued as a follow-up",
        ),
        (
            "alt+enter",
            "a newline inside the prompt, without sending it",
        ),
        (
            "ctrl-c",
            "clear what you typed; twice on an empty prompt, within a second, asks whether to \
             leave (the quit card: detach, or stop the daemon too)",
        ),
        (
            "a card",
            "a question or permission card: ↑↓ marks a row, and a permission's row number does too. enter \
             answers the card while it has the keys, and typing under it is always your prompt — the bar \
             says which (answering: … or prompt). the card's own reply box, ↓ off the last row or tab from \
             any row, is where its words go: a question's reply, a deny's reason, the glob an \
             always-allow is written with, each previewed on the card. esc on the card is back to the \
             prompt; esc with the \
             prompt's keys puts any card away unanswered — it keeps waiting, a line above the prompt says \
             so — and alt-a brings it back; alt-a also opens a todo row's question waiting on you. \
             in a question's reply box `abstain` answers nothing and `<choice> -- <note>` puts your \
             note on that choice",
        ),
        (
            "alt-h",
            "another seat's board questions wait on one line (`N questions from other seats`) and \
             never take the keyboard: alt-h opens the oldest as a card, alt-h or esc puts it back. \
             with none waiting, alt-h folds the yellow line of what waits on you away while you \
             dig: the box's bottom edge counts them instead (`N waiting · alt-h`), alt-h brings the \
             line back, and a new question shows itself. `/asks` lists every one whole, answering none",
        ),
        (
            "alt-r alt-p",
            "a stale prompt (the PROMPT IS STALE strip): alt-r reseats now — `/reseat` typed is \
             the same — and alt-p shows the reseat card again. In the editor alt-p is the \
             editor's own: it shows the change again",
        ),
        (
            "↑ ↓",
            "move inside the prompt, then walk the prompts you have sent, whatever is queued",
        ),
        (
            "alt-↑",
            "take a queued prompt back into an empty prompt, to edit or drop it before it is sent",
        ),
        (
            "pgup pgdn",
            "scroll the transcript; esc returns to following the stream",
        ),
        (
            "wheel",
            "scrolls what is under the pointer: a pane, an output, the decision card's \
             question, the conversation (or its open ctrl-v result). shift+drag selects text",
        ),
        (
            "ctrl-a ctrl-e",
            "start and end of the line; ctrl-w and ctrl-u kill, ctrl-y yanks, and undo is a \
             word at a time with a kill always its own step",
        ),
        (
            "alt-g alt-b",
            "mark this turn good or bad (alt-b only on an empty prompt — word-left otherwise); \
             twice opens the note; /fb+ /fb- NOTE #tags; scrolled back, the row in view",
        ),
        (
            "paste",
            "five lines or more collapses to a marker and is sent in full",
        ),
        (
            "! COMMAND",
            "run it as YOUR shell command — no gate, and the line and its output go into the \
             conversation",
        ),
        (
            "!term COMMAND",
            "run a program that owns the screen IN THE PANE — `!term mc`, `!term nano notes.txt`, \
             `!term top`. The conversation's rectangle is given to the program and the composer \
             keeps its rows; your keys go to it verbatim, and `ctrl-\\` LEAVES it running (the \
             program never sees that key, so it cannot trap it) — `!term` comes back to the same \
             run, and `!term close` ends it, after asking",
        ),
        (
            "!send LINE",
            "send a line to a command of yours that is still running — `!send Y` answers a \
             `Continue? [Y/n]`, and a bare `!send` is an Enter, which is a real answer. This is \
             the way in when no card is up: a card appears by itself when the daemon can see \
             the command blocked on its stdin, and this verb needs no such signal",
        ),
        (
            "tab",
            "complete the /command being typed; more tabs walk the matches. While a turn runs, \
             a prose line is queued for after it - enter steers the running turn instead",
        ),
        (
            "click",
            "moves the cursor to the row under the pointer — in every pane with rows, the \
             session list, a setting card, the decision card's answers and the quit card; enter \
             still acts. On an edit or write row it opens the change in a popup, the whole file \
             with the edit inline: esc closes it, ctrl-] takes it to the editor. On a finished \
             subagent's line it goes to that child's session, so its answer can be read where it \
             is — esc comes back up. On any other notice line (`click for details`) it opens the \
             notice whole; alt-n opens the newest. On the subagents \
             or jobs count in the prompt's top edge, it opens that pane. A click on nothing is \
             nobody's",
        ),
        (
            "alt-n",
            "open the newest notice whole — every notice in the conversation is one line ending \
             `click for details`, and a click on one opens its text in the same popup; esc \
             closes it",
        ),
        (
            "alt-t",
            "open the newest call whose arguments are prose its row could not show: a child's brief, \
             a message sent to one. The clause under such a row says so, and a click on that row opens \
             the same popup; esc closes it",
        ),
        (
            "alt-d",
            "on a permission card for an edit or a write: the whole diff it would apply, or \
             folded again — folded, the card draws its first rows and counts the rest; pgup/pgdn \
             scrolls it",
        ),
        (
            "ctrl-o",
            "move the command that is running now to the background — it keeps running as a job",
        ),
        (
            "/new [title]",
            "start a session in this daemon and go there",
        ),
        (
            "/switch WHAT",
            "go to a session by number, id or part of its name",
        ),
        ("ctrl-r", "fold or unfold the model's thinking"),
        (
            "ctrl-v",
            "open the rest of the newest long tool result — ↓ pages it, esc closes. \
             It is one row, not a switch: `/t` unfolds every tool row at once",
        ),
        (
            "the editor",
            "the pane opens on the newest file this conversation changed, on the change — a click \
             on an edit or write row opens that one in the diff popup first. In the pane, the \
             hint row leads with the four chords above and then the pane's own keys, and where the \
             cursor is rides the status row: alt-p shows the change again, and ctrl-q or ^X closes \
             it, asking first about unsaved edits",
        ),
        (
            "ctrl-p",
            "hold the view: while it is held the head writes nothing, so a text selection \
             survives a streaming turn. Press again to release — it says how many rows arrived",
        ),
        (
            "/notes",
            "the disclosures this head has shown; /notes dismiss [N|all] retires one \
             or every one, /notes restore brings them back",
        ),
        (
            "ctrl-x",
            "show the raw <function=…> text of tool calls, as the model wrote it",
        ),
        (
            "ctrl-e",
            "on an empty prompt: the editor (rano), asking for a file to open; with the editor \
             open, it puts it away and brings it back, files and places kept — ctrl-] moves the \
             keyboard between it and the prompt, ctrl-q closes it. With text typed it is \
             end-of-line",
        ),
        ("ctrl-l", "repaint the screen"),
        (
            "ctrl-n",
            "retire every note this head is showing — hidden, still counted on /status, \
             `/notes` prints them and `/notes restore` brings them back. Retired is not \
             deleted: a head that can silently drop a warning is a head whose warnings \
             cannot be trusted to be complete",
        ),
        (
            "/verbosity",
            "how much reaches the transcript: bare, a card stating every rung — conversation, \
             terse, normal, loud — and what each gives you; `/verbosity NAME` sets one. \
             /status counts what has been filtered",
        ),
        (
            "/diff",
            "how an edit card is drawn: bare, a card stating both; `/diff unified` or \
             `/diff split` sets one",
        ),
        ("/interrupt", "interrupt, when a key is awkward"),
        (
            "/compact",
            "summarize this session down to one record; the old transcript is forked, not lost",
        ),
        (
            "/mode",
            "move this project to a point: read-only, always-ask, writes allowed, automode, automode-edits, allow-all (next session)",
        ),
        (
            "/supervise",
            "the guard model answers every gated call before you do, from the next call — on, off, status",
        ),
        (
            "/remote-control",
            "expose this session to LibreChat through `letibot-mcp head-api`: `/remote-control on|off|status`, bare toggles — the daemon answers it, and `remote-control on` rides the status row while it is on",
        ),
        (
            "/login chat",
            "link a LibreChat account to `letibot-mcp head-api` by the code LibreChat shows: `/login chat CODE` asks for a confirmation first, bare lists the linked accounts, `/login chat deny CODE` declines one",
        ),
        (
            "/logout chat",
            "revoke a linked LibreChat account's token: `/logout chat LABEL` — the head API stops accepting it at once",
        ),
        (
            "/gate",
            "what the gate decided, and rule on it afterwards: recent, todo, corpus, ok|grant|revoke ID",
        ),
        (
            "/flowy",
            "the seat on the fabric: /flowy status · /flowy login [SEAT] [--token-file PATH] · /flowy logout",
        ),
        (
            "/models",
            "which model answers: /models lists them with their auth; /models deepseek/deepseek-chat switches and sticks; /models local",
        ),
        (
            "/job",
            "read a background job's output: /job lists them, /job ID prints it, --offset N resumes",
        ),
        (
            "/tools",
            "the tools seated here — and any the prompt has never been told about, which the model cannot call",
        ),
        (
            "/default-model",
            "what a NEW session starts on: /default-model PROVIDER/MODEL, or `local` to clear it. Not this conversation — that is /models",
        ),
        (
            "/resync",
            "throw this head's state away and take a fresh snapshot",
        ),
        (
            "/quit",
            "detach. The turn keeps running: idle means quiet, not unwatched",
        ),
    ];
    let mut rows: Vec<(String, String)> = rows
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    // The keys both programs promise come from rano's table, in its words, so this page, the hint
    // row and rano's own help cannot come to say different things about one chord. Placed here,
    // before the conversation's own keys, because they are the ones a person meets first.
    let at = rows
        .iter()
        .position(|(k, _)| k == "ctrl-c")
        .unwrap_or(rows.len());
    rows.splice(at..at, crate::app::shared_keys::rows());
    // After the composer's own keys and the shell verbs, where the old pane rows began.
    let at = rows
        .iter()
        .position(|(k, _)| k == "tab")
        .unwrap_or(rows.len());
    rows.splice(at..at, panes);
    let at = rows
        .iter()
        .position(|(k, _)| k == "/quit")
        .unwrap_or(rows.len());
    rows.splice(
        at..at,
        commands.iter().map(|(name, about)| {
            let about = if about.is_empty() {
                crate::i18n::t("help.command_file").to_string()
            } else {
                crate::i18n::tf("help.command_file_named", &[("about", about)])
            };
            (format!("/{name}"), about)
        }),
    );
    let pane = HelpPane {
        title: crate::i18n::t("help.title").into(),
        rows,
        footer: crate::i18n::t("help.footer").into(),
    };
    row_strings(&pane.lines(w), cfg.palette())
}

/// A pane's own `?` card: every key that pane takes, one row each, drawn by the same help pane the
/// whole reference uses so the two read alike. `rows` are `(keys, what it does)`, already in the
/// pane's words.
pub(crate) fn key_card_lines(
    cfg: &RenderConfig,
    w: usize,
    pane: &str,
    rows: &[(String, String)],
) -> Vec<String> {
    let card = HelpPane {
        title: crate::i18n::tf("help.pane_title", &[("pane", pane)]),
        rows: rows.to_vec(),
        footer: crate::i18n::t("help.pane_footer").into(),
    };
    row_strings(&card.lines(w), cfg.palette())
}
