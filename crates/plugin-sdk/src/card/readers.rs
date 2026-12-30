//! The card readers every notice in the tree is drawn by: the text-prefix shapes a notice takes,
//! read into a [`Lines`]. The head and the built-in `cards` layer compile them from one source,
//! because two copies would be two drawings of one notice.

use super::Lines;
use crate::pane::Role;

/// What every card's line ends with: the row is a summary, and the popup is the text.
pub const CLICK: &str = "click for details";

/// The longest a summarised part of a line is before it is cut with `…` - so the line's other
/// facts and its hint survive at an ordinary width.
pub const PART: usize = 60;

/// `s` cut to `n` characters with the head's `…`.
pub fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
    out = out.trim_end().to_string();
    out.push('…');
    out
}

/// A text flattened to one line of single spaces.
pub fn flat(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The sentences of a flattened text: ended by `. `, `; `, `! ` or `? `, trimmed.
pub fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let b = text.as_bytes();
    for i in 0..b.len() {
        if matches!(b[i], b'.' | b';' | b'!' | b'?') && b.get(i + 1) == Some(&b' ') {
            let s = text[start..i].trim();
            if !s.is_empty() {
                out.push(s);
            }
            start = i + 2;
        }
    }
    let s = text[start.min(text.len())..]
        .trim()
        .trim_end_matches(['.', ';']);
    if !s.is_empty() {
        out.push(s);
    }
    out
}

/// A sentence's first clause - cut at the first `, and` / `, so` / `, which` / `: ` / ` - `
/// far enough in to be a clause, and a cut clause says so with `…`.
pub fn first_clause(sentence: &str) -> String {
    /// A clause shorter than this is not the reason yet (`BUT, as`, `So: `).
    const AT_LEAST: usize = 12;
    const MARKS: &[&str] = &[", and ", ", so ", ", which ", ": ", " — "];
    let cut = MARKS
        .iter()
        .flat_map(|m| sentence.match_indices(m).map(|(i, _)| i))
        .filter(|&i| i >= AT_LEAST)
        .min();
    match cut {
        Some(i) => format!("{}…", &sentence[..i]),
        None => sentence.to_string(),
    }
}

/// A line from its parts: the lead (drawn in `role`), the facts, and the hint last.
fn card(lead: &str, role: Role, parts: Vec<String>, title: String) -> Lines {
    let mut all = vec![lead.to_string()];
    all.extend(parts.into_iter().filter(|p| !p.is_empty()));
    all.push(CLICK.to_string());
    Lines {
        parts: all,
        accent: 0,
        role: Some(role),
        title,
    }
}

/// The first sentence of a text, flattened, as its first clause. Not cut: a line whose one
/// fact this is is cut to its width by the host, which keeps the hint.
pub fn gist(text: &str) -> String {
    let flat = flat(text);
    let first = sentences(&flat).into_iter().next().unwrap_or_default();
    first_clause(first)
}

/// The one line for a notice, read from its opening words - `None` for a shape no reader knows,
/// which is the host's cue to draw its generic line. The first reader that recognises a text is
/// the one that says what it is.
pub fn read(text: &str) -> Option<Lines> {
    const READERS: &[fn(&str) -> Option<Lines>] = &[
        length_cap,
        todo_check,
        from_the_parent,
        message_from_a_session,
        intent_check,
        context_check,
        merge_queue,
        reseat,
        monitor,
        progress,
        deliverable,
        answer,
        context_wall,
        overthinking,
        room_message,
    ];
    READERS.iter().find_map(|r| r(text))
}

/// `Tool call X was cut off and not run. …`, once a call - the length cap's salvage. Both wordings
/// are read because stored transcripts still carry the older one.
fn length_cap(text: &str) -> Option<Lines> {
    const AFTER: &[&str] = &[" was cut off and not run", " was not executed"];
    let mut by: Vec<(String, usize)> = Vec::new();
    let mut n = 0;
    for l in text.lines().filter(|l| !l.trim().is_empty()) {
        let rest = l.strip_prefix("Tool call ")?;
        let tool = AFTER.iter().find_map(|a| rest.split_once(a))?.0;
        n += 1;
        match by.iter_mut().find(|(t, _)| t == tool) {
            Some((_, c)) => *c += 1,
            None => by.push((tool.to_string(), 1)),
        }
    }
    if n == 0 {
        return None;
    }
    by.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let tools = by
        .iter()
        .map(|(t, c)| format!("{t} ×{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    let said = format!(
        "{n} call{} not executed ({tools})",
        if n == 1 { "" } else { "s" }
    );
    Some(card(
        "length cap",
        Role::Warning,
        vec![said.clone()],
        format!("length cap · {said}"),
    ))
}

/// `[todo check] …` - the plan check, as one line whatever it carries: the first row of the plan,
/// whose row it is, and how many more are open. The whole check is the popup.
fn todo_check(text: &str) -> Option<Lines> {
    let rest = text.strip_prefix("[todo check] ")?;
    let (head, body) = rest.split_once('\n').unwrap_or((rest, ""));
    let items: Vec<&str> = body
        .lines()
        .filter_map(|l| l.strip_prefix("  - "))
        .collect();
    let mut parts = Vec::new();
    if head.contains("NOTHING can start") {
        parts.push("nothing can start".to_string());
        parts.push(format!(
            "{} wait{}",
            items.len(),
            if items.len() == 1 { "s" } else { "" }
        ));
        if let Some(first) = items.first() {
            parts.push(short(&first_clause(&flat(first)), PART));
        }
    } else {
        let bullet = items.first()?;
        // Whose row it is is the bullet's own tail, ` - yours` / ` - the operator's` / ` -
        // Parent <id>` / ` - the merge queue's`; the advice under it is prose, and prose is
        // reworded.
        let (item, owner, in_progress) = owner_of(bullet);
        parts.push(short(&first_clause(&flat(item)), PART));
        let whose = owner.unwrap_or_else(|| {
            // A row written before the tail was there is read from the advice under it.
            if body.contains("the operator asked for this one")
                || body.contains("operator asked for it")
            {
                "operator's"
            } else if body.contains("your parent asked for this one")
                || body.contains("Your parent asked for it")
            {
                "parent's"
            } else if body.contains("this row is the merge queue's")
                || body.contains("— the merge queue's")
            {
                "queue's"
            } else {
                "yours"
            }
        });
        parts.push(whose.to_string());
        if in_progress {
            parts.push("in progress".to_string());
        }
        // A notice that carries the count in its head says it; one that does not is counted by
        // the rows it names, which is what the card is drawn from.
        match head.rsplit_once('(').and_then(|(_, m)| {
            m.strip_suffix("more open):")
                .or(m.strip_suffix("more open)"))
        }) {
            Some(more) => parts.push(format!("{}more open", more)),
            None if items.len() > 1 => parts.push(format!("{} rows", items.len())),
            None => {}
        }
    }
    let title = format!("todo · {}", parts.first().cloned().unwrap_or_default());
    Some(card("todo", Role::Info, parts, title))
}

/// `T2 · the launcher - yours` → the item, whose row it is, and whether it is in progress. The
/// tail is the daemon's own word for the author, so it is read and not guessed at.
fn owner_of(bullet: &str) -> (&str, Option<&'static str>, bool) {
    let b = bullet.trim();
    let (b, in_progress) = match b.strip_suffix(" (in progress)") {
        Some(head) => (head, true),
        None => (b, false),
    };
    let Some((item, tail)) = b.rsplit_once(" — ") else {
        return (b, None, in_progress);
    };
    let whose = match tail.trim() {
        "yours" => Some("yours"),
        "the operator's" => Some("operator's"),
        "the merge queue's" => Some("queue's"),
        t if t.starts_with("Parent ") => Some("parent's"),
        _ => return (b, None, in_progress),
    };
    (item.trim_end(), whose, in_progress)
}

/// `[parent] ...` - what the parent session said to this child. The relation
/// is the tag and the id is gone, so the card names the edge and not a session to act on.
fn from_the_parent(text: &str) -> Option<Lines> {
    let said = text.strip_prefix("[parent] ")?;
    Some(card(
        "parent",
        Role::Info,
        vec![gist(said)],
        "a message from your parent session".into(),
    ))
}

/// `message from your parent session `ID`: ...` and `message from session `ID`: ...` - a parent
/// wrote to its child, or any other session did. Two openings and one card, because both are chat:
/// the words are the same and only the relation differs, so the lead says it (`parent` / `agent`).
fn message_from_a_session(text: &str) -> Option<Lines> {
    let (lead_word, rest) = text
        .strip_prefix("message from your parent session `")
        .map(|r| ("parent", r))
        .or_else(|| {
            text.strip_prefix("message from session `")
                .map(|r| ("agent", r))
        })?;
    let (id, said) = rest.split_once("`: ")?;
    let lead = format!("{lead_word} {id}");
    let g = gist(said);
    Some(card(
        &lead,
        Role::Info,
        vec![g],
        format!("message from {lead_word} {id}"),
    ))
}

/// The number before `word` in `s`: `declared 6 item(s)` → `6` for `item`.
fn number_before(s: &str, word: &str) -> Option<String> {
    let at = s.find(word)?;
    let n = s[..at].trim_end().rsplit(' ').next()?;
    n.chars().all(|c| c.is_ascii_digit()).then(|| n.to_string())
}

/// `[intent check] this turn declared N item(s); M tool call(s) succeeded …`.
fn intent_check(text: &str) -> Option<Lines> {
    let rest = text.strip_prefix("[intent check] ")?;
    let head = rest.lines().next()?;
    let declared = number_before(head, " item(s)")?;
    let ran = number_before(head, " tool call(s) succeeded").unwrap_or_else(|| "?".into());
    let mut parts = vec![format!("{declared} declared, {ran} ran")];
    if let Some(board) = rest.lines().find_map(|l| l.strip_prefix("board: ")) {
        let (done, of) = board.split_once(" of ")?;
        let of = of.split(' ').next()?;
        parts.push(format!("board {done}/{of}"));
    }
    let title = format!("intent check · {}", parts[0]);
    Some(card("intent check", Role::Info, parts, title))
}

/// `[context check] you said "…". Your context is 54% full - 547,198 of 999,999 tokens. …`.
fn context_check(text: &str) -> Option<Lines> {
    let rest = text.strip_prefix("[context check] ")?;
    let mut parts = Vec::new();
    if let Some((_, after)) = rest.split_once("Your context is ")
        && let Some((pct, _)) = after.split_once(" full")
    {
        parts.push(format!("{pct} full"));
        if rest.contains("That is not the wall") {
            parts.push("not the wall".into());
        }
    } else {
        parts.push(gist(rest));
    }
    if let Some((_, q)) = rest.split_once('"')
        && let Some((quote, _)) = q.split_once('"')
    {
        parts.push(format!("\"{}\"", short(&flat(quote), 40)));
    }
    let title = format!("context check · {}", parts[0]);
    Some(card("context check", Role::Info, parts, title))
}

/// `The merge queue cannot …` / `is holding …` - the queue's older notices no card reads.
fn merge_queue(text: &str) -> Option<Lines> {
    let rest = text.strip_prefix("The merge queue ")?;
    let first = flat(rest.split("\n\n").next()?);
    let first = sentences(&first).into_iter().next()?.to_string();
    // The entry id is the popup's: `(entry `s-…`)` says nothing on a line.
    let mut said = first.clone();
    while let Some(at) = said.find(" (entry ") {
        match said[at..].find(')') {
            Some(end) => said.replace_range(at..at + end + 1, ""),
            None => break,
        }
    }
    let said = short(&first_clause(&said), PART + 20);
    Some(card(
        "‼ queue",
        Role::Failure,
        vec![said.clone()],
        format!("merge queue · {}", short(&said, PART)),
    ))
}

/// `[reseat] The person re-seated this conversation with `/reseat`: …`.
fn reseat(text: &str) -> Option<Lines> {
    let rest = text.strip_prefix("[reseat] ")?;
    let flat = flat(rest);
    let mut parts = vec![if flat.contains("carried across as it was") {
        "verbatim".to_string()
    } else if flat.contains("summar") {
        "summarised".to_string()
    } else {
        String::new()
    }];
    let list = |lead: &str| -> Option<String> {
        let (_, after) = flat.split_once(lead)?;
        Some(after.split(". ").next()?.trim_end_matches('.').to_string())
    };
    if let Some(l) = list("You can now call: ") {
        parts.push(format!("new: {l}"));
    }
    if let Some(l) = list("read them again before calling: ") {
        parts.push(format!("changed: {l}"));
    }
    Some(card(
        "reseated",
        Role::Info,
        parts,
        "reseated · what the model was told".into(),
    ))
}

/// What a monitor's bullet says after the watch's own description: `FIRED after 0.3s - …`.
pub fn monitor_said(bullet: &str) -> Option<(String, String)> {
    let b = bullet.strip_prefix('`')?;
    let (name, rest) = b.split_once('`')?;
    let said = match rest.find(", declared by turn ") {
        Some(at) => rest[at..].split_once(": ").map_or(rest, |(_, s)| s),
        None => rest,
    };
    Some((name.to_string(), said.trim().to_string()))
}

/// One watch's news, as a card draws it: the composed firing sentence read down to its own words -
/// `[monitor] `ci` fired: the run exited 0.` -> `the run exited 0`. The facts carry the sentence
/// too, which is what makes the facts-drawn row and the text-drawn one the same line.
pub fn firing_said(said: &str) -> String {
    let said = said.strip_prefix("[monitor] ").unwrap_or(said);
    let said = match said.split_once("` ") {
        Some((_, rest)) => rest,
        None => said,
    };
    let said = said.strip_prefix("fired: ").unwrap_or(said);
    said.trim_end_matches('.').to_string()
}

/// `[monitor] N watch(es) fired:` and its bullets, when the fold did not take it - or
/// one `[monitor] \`name\` fired: why.` / `… expired without firing.` line per watch.
fn monitor(text: &str) -> Option<Lines> {
    let rest = text.strip_prefix("[monitor] ")?;
    let mut bullets: Vec<(String, String)> = rest
        .lines()
        .filter_map(|l| l.strip_prefix("  - "))
        .filter_map(monitor_said)
        .collect();
    if bullets.is_empty() {
        bullets = text
            .lines()
            .filter(|l| l.starts_with("[monitor] `"))
            .filter_map(|l| {
                let rest = l.strip_prefix("[monitor] `")?;
                let (name, _) = rest.split_once('`')?;
                Some((name.to_string(), firing_said(l)))
            })
            .collect();
    }
    monitor_card(&bullets)
}

/// The card a monitor's news draws, from the watches and what each said - one call whatever shape
/// the text came in, so a firing the head reads as one line and a firing the daemon hands over as
/// typed facts are the same card.
pub fn monitor_card(bullets: &[(String, String)]) -> Option<Lines> {
    let (name, said) = bullets.first()?;
    let mut parts = vec![format!("{name} {}", short(&first_clause(said), PART))];
    if bullets.len() > 1 {
        parts.push(format!("{} more", bullets.len() - 1));
    }
    // A watch firing or expiring is news and nothing is asked of the reader: `info`, which is the
    // severity for exactly that, rather than a dim that says the line is structure.
    Some(card(
        "monitor",
        Role::Info,
        parts,
        format!("monitor · {name}"),
    ))
}

/// `Your last 4 rounds returned nothing new. …` - the progress nudge. The sentence before
/// once opened `The harness is watching what your tool calls return` and is still in every
/// stored transcript. And the repeat breaker's steer, ``You ran `read path=a` 3 times in a row. …``.
fn progress(text: &str) -> Option<Lines> {
    const RAN: &str = "You ran `";
    let said = match text.strip_prefix("Your last ") {
        Some(rest) => {
            let rounds = rest.split(' ').next()?;
            format!("last {rounds} rounds: nothing new")
        }
        None if text.starts_with(RAN) => {
            let (label, after) = text[RAN.len()..].split_once("` ")?;
            let times = after.split(' ').next()?;
            format!("`{label}` \u{d7}{times} in a row: nothing else new")
        }
        None => {
            let rest = text.strip_prefix("The harness is watching what your tool calls return")?;
            let (_, after) = rest.split_once("the last ")?;
            let rounds = after.split(' ').next()?;
            let calls = number_before(after, " calls and")?;
            let (_, nothing) = after.split_once(" calls and ")?;
            let fresh = nothing.split(' ').next()?;
            format!("last {rounds} rounds: {calls} calls, {fresh} returned anything new")
        }
    };
    Some(card(
        "progress",
        Role::Info,
        vec![said.clone()],
        format!("progress · {said}"),
    ))
}

/// `[the deliverable] Your worktree `…` has uncommitted changes, so the branch `B` does not hold
/// them: FILES. …`.
fn deliverable(text: &str) -> Option<Lines> {
    let rest = text.strip_prefix("[the deliverable] ")?;
    let mut parts = Vec::new();
    if let Some((_, b)) = rest.split_once("the branch `")
        && let Some((branch, _)) = b.split_once('`')
    {
        parts.push(branch.to_string());
    }
    match rest.split_once("does not hold them: ") {
        Some((_, files)) => {
            let files = files.split(". ").next().unwrap_or(files);
            parts.push(format!("uncommitted: {}", short(files, 40)));
        }
        None => parts.push(gist(rest)),
    }
    Some(card(
        "deliverable",
        Role::Info,
        parts,
        "the deliverable".into(),
    ))
}

/// `[answer] on "ROW": you asked "…" - the operator chose "X"…`.
fn answer(text: &str) -> Option<Lines> {
    let rest = text.strip_prefix("[answer] on \"")?;
    let (row, after) = rest.split_once("\": ")?;
    let mut parts = Vec::new();
    if let Some((_, c)) = after.rsplit_once("the operator chose \"") {
        let chose = c.split('"').next().unwrap_or(c);
        parts.push(format!("chose \"{}\"", short(chose, 30)));
    }
    parts.push(format!("on \"{}\"", short(&flat(row), 40)));
    Some(card(
        "answer",
        Role::Info,
        parts,
        "the operator's answer".into(),
    ))
}

/// `Your previous turn was stopped at the context wall and the conversation was then compacted…`.
fn context_wall(text: &str) -> Option<Lines> {
    text.starts_with("Your previous turn was stopped at the context wall")
        .then(|| {
            card(
                "context wall",
                Role::Warning,
                vec!["compacted, continuing from the summary".into()],
                "context wall".into(),
            )
        })
}

/// `You keep overthinking. … (reasoning_only) …`.
fn overthinking(text: &str) -> Option<Lines> {
    let rest = text.strip_prefix("You keep overthinking.")?;
    let why = rest
        .split_once('(')
        .and_then(|(_, w)| w.split_once(')'))
        .map(|(w, _)| w.replace('_', "-"))
        .unwrap_or_else(|| "reasoning only".into());
    Some(card(
        "nudge",
        Role::Info,
        vec![format!("{why} turn, told to answer first")],
        "nudge · overthinking".into(),
    ))
}

/// The header of a room message: `#41 [project] from dead (say) to all`, or the room's own
/// `#41 [project] digest`. `None` for anything else. Shared with the head, which splits a row of
/// several deliveries on this shape.
fn room_head(text: &str) -> Option<(&str, &str, &str)> {
    let head = text.lines().next()?;
    let rest = head.strip_prefix('#')?;
    let (seq, after) = rest.split_once(' ')?;
    if seq.is_empty() || !seq.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (room, after) = after.strip_prefix('[')?.split_once(']')?;
    let room_ok = !room.is_empty()
        && room
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_'));
    room_ok.then(|| (seq, room, after.trim_start()))
}

/// Whether `text` opens with a room message's header - the cue a head splits a row on.
pub fn is_room_line(text: &str) -> bool {
    room_head(text).is_some()
}

/// Whether the header addressed the seat reading it: the room writes `to dm` for a direct message,
/// `to you` when it names the reader in `to`, and `to @you` when the reader is named by an `@` in
/// the text. `to all`, `to @a,@b` and `, passing by` are the room talking past this seat, and a
/// digest addresses nobody. A head uses this to keep a message aimed at itself out of the run of
/// harness noise: the one notice a reader came for is not a background update.
pub fn room_addresses_you(text: &str) -> bool {
    let Some((_, _, after)) = room_head(text) else {
        return false;
    };
    // The addressee is its own clause: `from x (say) to you, re #12, blocker`.
    after.split_once(" to ").is_some_and(|(_, rest)| {
        matches!(
            rest.split(',').next().unwrap_or(rest).trim(),
            "dm" | "you" | "@you"
        )
    })
}

/// The message a room line's RECORD pointer names: `#221 [dm] from cc@etcd-a36 (external)`, whose
/// text ends `… [record #221, 1645 bytes: room read #221]`. `None` for a line the room carried
/// whole, so a popup goes to the room only for a text that is a pointer and nothing else.
pub fn record_of(text: &str) -> Option<(u64, &str)> {
    let (seq, room, _) = room_head(text)?;
    let facts = text.split_once("[record #")?.1.split_once(']')?.0;
    // Both halves of the pointer name the header's seq: one that does not is a message quoting
    // somebody else's record, and that text is not this row's to fetch.
    if !facts.starts_with(&format!("{seq},")) || !facts.contains(&format!("room read #{seq}")) {
        return None;
    }
    Some((seq.parse().ok()?, room))
}

/// `#41 [project] from dead (say) to all` with the text quoted under it - a room message, drawn as
/// chat rather than as one more notice: a person talking is the one shape a reader should know
/// without reading a label.
fn room_message(text: &str) -> Option<Lines> {
    let (seq, room, after) = room_head(text)?;
    // The room's own fold of older lines carries no sender: `#41 [project] digest`.
    let who = sender_of(after);
    // The body as it arrived, flattened. NOT cut at its first clause: a body the room carried whole
    // IS the message, and a body it could not carry is the pointer naming how to read the rest
    // (`room read #N`). A clause cut would hide both.
    let g = flat(&quoted_text(text));
    let lead = match who.is_empty() {
        true => format!("chat {room} digest"),
        false => format!("chat {who}"),
    };
    let mut parts = Vec::new();
    if !who.is_empty() {
        parts.push(format!("#{seq} in {room}"));
    }
    if !g.is_empty() {
        parts.push(g);
    }
    Some(card(
        &lead,
        Role::Info,
        parts,
        format!("chat · {room} #{seq}"),
    ))
}

/// The sender a room line's header names: `dead` in `from dead (say) to all`, and empty for the
/// room's own digest, which carries none.
fn sender_of(after: &str) -> &str {
    after
        .strip_prefix("from ")
        .map(|m| m.split_once(' ').map_or(m, |(w, _)| w))
        .unwrap_or_default()
}

/// A room line for a head that draws the body ITSELF when the card's one line cannot hold it: the
/// phrase naming who said it and where (`chat dead · #41 in project`, or `chat project digest`), and
/// the body as the lines it was written in. `None` for anything that is not a room line.
///
/// A room files a post it cannot carry whole, so a body that reached this row is one a reader can
/// read here; the card's one line is what a narrow terminal cuts.
pub fn room_chat(text: &str) -> Option<(String, Vec<&str>)> {
    let (seq, room, after) = room_head(text)?;
    let who = sender_of(after);
    let head = match who.is_empty() {
        true => format!("chat {room} digest"),
        false => format!("chat {who} · #{seq} in {room}"),
    };
    let body = text
        .lines()
        .skip(1)
        .map(|l| l.strip_prefix("> ").unwrap_or(l))
        .collect();
    Some((head, body))
}

/// One room message as separate facts, for a reader that keeps them apart rather than drawing a
/// card. `from` is `None` for the room's own digest, which names no sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomMessage<'a> {
    pub seq: u64,
    pub room: &'a str,
    pub from: Option<&'a str>,
    /// The body as written: its lines, without the room's `> `.
    pub text: String,
}

/// [`RoomMessage`] out of a room line, or `None` for anything that is not one.
pub fn room_message_parts(text: &str) -> Option<RoomMessage<'_>> {
    let (seq, room, after) = room_head(text)?;
    let who = sender_of(after);
    let body: Vec<&str> = text
        .lines()
        .skip(1)
        .map(|l| l.strip_prefix("> ").or(l.strip_prefix('>')).unwrap_or(l))
        .collect();
    Some(RoomMessage {
        seq: seq.parse().ok()?,
        room,
        from: (!who.is_empty()).then_some(who),
        text: body.join("\n"),
    })
}

/// The text a room message carries: every line after the header, without the room's `> `.
fn quoted_text(text: &str) -> String {
    text.lines()
        .skip(1)
        .map(|l| l.strip_prefix("> ").unwrap_or(l))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The generic line a notice no reader accounts for draws: the tag (or `notice`), and the first
/// clause of what follows. It is `info`: a shape nobody has taught a reader is not a warning, and
/// drawing it yellow is how an untaught tag came to look like something to act on.
pub fn generic(text: &str) -> Lines {
    let (lead, body) = match tagged(text) {
        Some((tag, rest)) => (tag.to_string(), rest),
        None => ("notice".to_string(), text),
    };
    let said = gist(body);
    card(
        &lead,
        Role::Info,
        vec![said.clone()],
        format!("{lead} · {}", short(&said, PART)),
    )
}

/// `[tag] rest` → `(tag, rest)`.
fn tagged(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('[')?;
    let (tag, rest) = rest.split_once("] ")?;
    tag.chars()
        .all(|c| c.is_ascii_lowercase() || c == ' ')
        .then_some((tag, rest))
}

/// The fixtures the readers are held to, and the ones the head's built-in `cards` test draws: every
/// shape a session row's notice takes, with the line it must come out as. Shared so a reader added
/// here without the layer's card is a failing test rather than a shape nobody noticed.
pub const FIXTURES: &[(&str, &str)] = &[
    (
        "message from your parent session `s-g`: Two new constraints from the operator, fold them \
         into the plan.\n\n1. REPLICATION",
        "parent s-g · Two new constraints from the operator, fold them into the plan · click for \
         details",
    ),
    (
        "[intent check] this turn declared 6 item(s); 0 tool call(s) succeeded and 0 ran without \
         producing a result.\n  - #1 \"x\" was declared\nboard: 0 of 6 complete — 0 in progress",
        "intent check · 6 declared, 0 ran · board 0/6 · click for details",
    ),
    (
        "[context check] you said \"my context is nearly out\". Your context is 54% full — 547,198 \
         of 999,999 tokens. That is not the wall, … Continue.",
        "context check · 54% full · not the wall · \"my context is nearly out\" · click for details",
    ),
    (
        "The harness is watching what your tool calls return, not how many you make, and the last \
         4 rounds ran 8 calls and 0 of 8 returned a result this turn had not already seen (8 ok).",
        "progress · last 4 rounds: 8 calls, 0 returned anything new · click for details",
    ),
    (
        "You ran `read path=NOTES.md` 3 times in a row and nothing else produced anything new. It \
         will answer the same again. One more round of it ends the turn.",
        "progress · `read path=NOTES.md` ×3 in a row: nothing else new · click for details",
    ),
    (
        "[the deliverable] Your worktree `/w` has uncommitted changes, so the branch `agent/x` does \
         not hold them: ?? a.jsonl. The branch is the deliverable.",
        "deliverable · agent/x · uncommitted: ?? a.jsonl · click for details",
    ),
    (
        "[monitor] 1 watch(es) fired:\n  - `ci` (command `gh run watch` exiting), declared by turn \
         s#t8#226: FIRED after 0.3s — the command exited 2\nOnly a FIRED watch is an answer about \
         the world.",
        "monitor · ci FIRED after 0.3s… · click for details",
    ),
    (
        "[answer] on \"GAP (latency)\": you asked \"Postpone?\" — the operator chose \"Postpone it\"",
        "answer · chose \"Postpone it\" · on \"GAP (latency)\" · click for details",
    ),
    (
        "[reseat] The person re-seated this conversation with `/reseat`: the conversation was \
         carried across as it was, nothing summarised. You can now call: web_fetch. The notice no \
         longer applies.",
        "reseated · verbatim · new: web_fetch · click for details",
    ),
    (
        "You keep overthinking. Cut it short. Your last turn spent its whole output on reasoning \
         (reasoning_only) and nothing was recorded.",
        "nudge · reasoning-only turn, told to answer first · click for details",
    ),
    (
        "[something new] the daemon learned to say this, and more. Second sentence.",
        "something new · the daemon learned to say this… · click for details",
    ),
    (
        "#41 [project] from dead (say) to all\n> the gate is green, landing it now",
        "chat dead · #41 in project · the gate is green, landing it now · click for details",
    ),
    (
        "#42 [project] digest\n12 earlier lines, summarised: the gate is green.",
        "chat project digest · 12 earlier lines, summarised: the gate is green. · click for \
         details",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn line(l: &Lines) -> String {
        l.parts.join(" · ")
    }

    /// The readers' own fixtures: every shape a notice takes, its one line. These are the strings
    /// the built-in layer is held to as well - a card drawn two ways is the defect this module
    /// exists to prevent.
    #[test]
    fn the_readers_say_the_facts_and_the_generic_says_the_first_clause() {
        for (text, want) in FIXTURES {
            let read = read(text).unwrap_or_else(|| generic(text));
            assert_eq!(&line(&read), want, "{text}");
        }
        assert_eq!(
            generic("[monitor] a shape no reader knows")
                .parts
                .join(" · "),
            "monitor · a shape no reader knows · click for details"
        );
    }

    /// A record's pointer is read only when both halves of it name the header's seq: a message
    /// quoting a record must not send a popup to the room for a text it already carries.
    #[test]
    fn a_record_pointer_names_the_header_seq_or_nothing() {
        let row = "#221 [dm] from cc@etcd-a36 (external) to dm\n> Tranche, in order of value: … \
                   [record #221, 1645 bytes: room read #221]";
        assert_eq!(record_of(row), Some((221, "dm")));
        let whole = "#41 [project] from dead (say) to all\n> the gate is green, landing it now";
        assert_eq!(record_of(whole), None);
        let quoted = "#7 [project] from dead (say) to all\n> see [record #221, 1645 bytes: room \
                      read #221] for the rest";
        assert_eq!(record_of(quoted), None);
    }

    /// The pieces a head folds a room message from: who said it and where, then the body's own
    /// lines - and nothing at all for a shape that is not a room line.
    #[test]
    fn a_room_line_gives_a_head_its_head_and_its_own_lines() {
        let row = "#1109 [dm] from cc@letibot-835 (external) to dm\n> one\n> \n> two";
        let (head, body) = room_chat(row).expect("a room line");
        assert_eq!(head, "chat cc@letibot-835 · #1109 in dm");
        assert_eq!(body, vec!["one", "", "two"]);
        let digest = "#42 [project] digest\n12 earlier lines, summarised: the gate is green.";
        assert_eq!(
            room_chat(digest).map(|(h, _)| h).as_deref(),
            Some("chat project digest")
        );
        assert_eq!(room_chat("a sentence no reader knows"), None);
        // The one-line card is the same row, read whole: a short message still draws it.
        let card = read(row).expect("the readers know a room line");
        assert_eq!(
            line(&card),
            "chat cc@letibot-835 · #1109 in dm · one two · click for details"
        );
    }

    /// A watch's news drawn from the bullets and from the one line per watch is one card: the
    /// daemon's fold and a stored transcript are two spellings of the same firing.
    #[test]
    fn a_monitor_line_per_watch_is_one_card() {
        let text =
            "[monitor] `ci` fired: the run exited 0.\n[monitor] `log` expired without firing.";
        let l = read(text).expect("the new shape is a card");
        assert_eq!(l.title, "monitor · ci");
        assert_eq!(
            line(&l),
            "monitor · ci the run exited 0 · 1 more · click for details"
        );
    }
}
