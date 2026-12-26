//! The session list, drawn from the built-in `sessions` layer through rano's tree. The layer runs
//! in process, because the list is the way out of a broken session. While its layer is compiling
//! the pane shows one line ([`letibot_plugin::sessions::LOADING`]), never a list of its own.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use letibot_plugin::pane::{Act as RowAct, Feed, Input};
use letibot_plugin::sessions as sdk;
use letibot_plugins::{Refusal, Refusals, Stack};
use letibot_sessionlog::pane as pv;
use rano::agent::pane::PaneLines;
use rano::agent::tree_list::{
    Action as TreeAction, Cell as TreeCell, Fold, Row as TreeRow, TreeList,
};
use serde_json::{Value, json};

use crate::app::model_card::SUBSEQUENCE;
use crate::app::*;
use crate::ui::render::{trim_to, visible_width};
use letibot_sessionlog::registry::SessionBrief;

/// The hook this pane answers under.
pub(crate) const HOOK: &str = "pane_sessions";

/// One row the list drew, as the keys read it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Listed {
    /// The row's id: a session's, or a group's name. It is the key of the fold state.
    pub(crate) id: String,
    /// The session this row names, as an index into [`App::sessions`].
    pub(crate) session: Option<usize>,
    /// The number `/switch N` takes to reach this row.
    pub(crate) number: Option<usize>,
    /// What Enter does on it, performed by the head.
    pub(crate) enter: Option<RowAct>,
    /// Whether it folds, and which way it stands now.
    pub(crate) open: Option<Fold>,
    /// The column this row is DRAWN at - what `←` and `→` walk by, so a key that steps out of a
    /// subtree lands where the eye already is.
    pub(crate) depth: usize,
}

impl Listed {
    /// Whether this row's own rows are drawn under it now.
    pub(crate) fn is_open(&self) -> bool {
        matches!(self.open, Some(Fold::Open))
    }

    /// Whether a fold would put rows under it - a closed row, and not a leaf or a `fixed` one.
    pub(crate) fn folds_open(&self) -> bool {
        matches!(self.open, Some(Fold::Closed))
    }
}

/// The list, as drawn: the rows the keys act on, and the lines already rendered.
#[derive(Debug, Clone, Default)]
pub(crate) struct List {
    pub(crate) rows: Vec<Listed>,
    pub(crate) content: PaneLines,
    /// The hint line the tree drew inside its own content, as text: the head's hint bar already
    /// names the same keys, so the pane's copy goes before the frame draws it.
    pub(crate) hint: Option<String>,
}

impl List {
    /// The row the cursor is on, or `None` for a list with no stops in it.
    pub(crate) fn selected(&self, sel: usize) -> Option<&Listed> {
        if self.rows.is_empty() {
            return None;
        }
        self.rows.get(sel.min(self.rows.len() - 1))
    }
}

/// The head's stack for its panes, built once and kept: discovery reads the disk, and a list
/// drawn every frame cannot afford it. One stack serves every hook - the cache, the state and the
/// acts are keyed by hook, because two panes sharing one `state` would swap answers.
pub(crate) struct Host {
    stack: Stack,
    /// The last answer, by the input that asked for it. The list is drawn once per frame and read
    /// several times within it (the bar, the click map, the keys), so this is the difference
    /// between a pane that costs microseconds and one that costs a compile.
    cache: Mutex<Cached>,
    /// What each hook's layer answered with last time, handed back to it (state
    /// belongs to the host). Keyed by hook, so the queue pane's answer and the session list's
    /// cannot overwrite each other.
    state: Mutex<std::collections::BTreeMap<String, Value>>,
    /// Which word links where, as the `link_` layers last answered: `None` is a word they were
    /// asked about and did not know, which is cached too - a frame asks once per word, not once
    /// per frame.
    links: Mutex<std::collections::BTreeMap<String, Option<String>>>,
    /// The `card_` answer per hook, row id and input hash, asked once and drawn every frame after;
    /// an edited row is asked again. A `None` is a row the layer drew nothing for. See
    /// [`CardCache`].
    cards: Mutex<CardCache>,
    /// How many asks reached the layer: a miss is one call, so this is what *asked once per row*
    /// means, and a test reads it rather than believing the cache.
    #[cfg(test)]
    asked: std::sync::atomic::AtomicUsize,
    /// The same count for `pane_` answers, which is the measure of an idle frame.
    #[cfg(test)]
    list_asked: std::sync::atomic::AtomicUsize,
    /// What a layer owes the person, said once each: a failure, a trap, or an answer this head will
    /// not draw. Fail down loudly: the list the person sees may be the
    /// built-in's or the head's own, and either way the reason their layer is not drawing it is news.
    refusals: Refusals,
    /// The same sentences, by hook, held rather than taken: a pane draws the one for ITS hook in
    /// the pane, because a reason that lives only on the notice line is a reason a reader who
    /// scrolled it away discovers by reading source. Cleared when that hook answers a drawable
    /// view again, so a repaired layer is not left accused of its last answer.
    owing: Mutex<std::collections::BTreeMap<String, String>>,
    /// [`App::head_older_sentence`] when this head is the older one, noted at every ask by the one
    /// door a caller reaches this host through ([`App::plugin_host`]). An answer such a head cannot
    /// read is its build's fault and not its layer's: [`Host::drawable`] says which the pane is owed.
    older: Mutex<Option<String>>,
    /// The folder this host was built for; a head that moves to another one gets another stack.
    workspace: PathBuf,
    /// When this host next looks for a rebuilt layer, on the head's clock. The daemon's
    /// `plugin load` cannot refresh a pane the HEAD draws, so the head watches its own scopes with
    /// `Stack::poll_changes` and a rebuild redraws with no restart. See `Host::reload_if_due`.
    next_poll: u64,
    /// The rest of the built-in table, still compiling on the thread that built this host and
    /// taken at the next ask after it lands ([`Host::collect_the_rest`]). `None` once it has, and
    /// on a host built whole.
    rest: Option<std::sync::mpsc::Receiver<Rest>>,
}

/// How often the head looks for a rebuilt layer - the daemon's own `POLL_EVERY`, for the same
/// reason: a stat per layer is free, and two seconds is the longest a person waits after saving.
const POLL_MS: u64 = 2_000;

/// The built-ins a person reaches from the first key - the two panes - compiled before the rest of
/// the table: the build hands the host over as soon as they are in, and the other eleven land at
/// the next ask after. No two built-ins answer one hook, so the order they land in is not read.
pub(crate) const FIRST: [&str; 2] = ["sessions", "queue"];

/// The archived group's share of the feed, on top of [`letibot_plugin::pane::SESSION_FEED_ROWS`]:
/// the two are ONE allowance, and what the live list does not spend, a put-away row may.
///
/// The guest is paid for by BYTES, not by rows: MEASURED at ~154 fuel a byte (250 rows, 119 658
/// bytes, 18.4M of the hook's 50M). The archived group is the half of this feed that grows without
/// end and it used to ride uncapped - this Mac's store holds 462 live sessions and **1708 archived
/// ones**, so one ask was handed 1958 rows and 808 692 bytes, burned `fuel 50000000` in 30.7 ms and
/// trapped with no answer at all. That is the empty session pane on a box with a long history: not a
/// parse, not a wait, a budget. 350 rows of a real row (~600 bytes) is ~210 KB, ~32M, with room for
/// the wall clock of a slow box.
pub(crate) const ARCHIVED_FEED_ROWS: usize = 100;

#[derive(Default)]
struct Cached {
    /// `"<hook>\n<the input's JSON>"`: the hook is in the key because two panes can send identical
    /// inputs. Nothing that moves on its own belongs in it, so an idle frame asks once.
    key: String,
    answer: Option<Value>,
    /// The layer whose answer it is, kept beside it: a sentence about an answer this head
    /// refused names the layer that gave it, and a cache hit has no `Resolved` left to ask.
    by: Option<String>,
    /// The size the last ask was made for, so a test can prove the pane is asked about the height
    /// it is drawn at rather than a number this file made up.
    #[cfg(test)]
    size: Option<(u32, u32)>,
}

/// What one call came back with. The failure a layer met is not here: [`Host::ask`] keeps it for
/// [`App::take_sessions_failure`], because the one that has to say it is a caller with a screen.
pub(crate) struct Answered {
    pub(crate) view: Option<pv::View>,
    /// The answer as the layer wrote it: a `command_` or `complete_` hook's own shape, which is
    /// not a view.
    pub(crate) answer: Option<Value>,
    /// The fuel the answering layer's module burned on this call - `None` when nothing answered,
    /// or when the answer came from the cache and nothing was measured.
    pub(crate) fuel: Option<u64>,
}

impl Host {
    /// One `command_` hook through this host's stack, so the layer approved for the pane is the
    /// one that answers the command; the hook is built from the verb (`todo` -> `command_todo`).
    /// The answer is raw - the CALLER validates an `act` - and a failure is kept for its screen.
    pub(crate) fn command(
        &self,
        verb: &str,
        input: &serde_json::Value,
    ) -> letibot_plugins::Resolved {
        let hook = format!("command_{verb}");
        let resolved = self.stack.call(&hook, input);
        if let Some(failure) = resolved.failures.first() {
            self.refuse(
                failure,
                format!(
                    "a plugin layer could not answer `/{verb}`, so it was answered from below it: \
                     {failure}"
                ),
            );
        }
        resolved
    }

    /// Queue a layer's failure with the sentence this caller wants read. The identity is the
    /// failure's own - layer, hook, reason - so a pane asked on every frame says this once. This
    /// does NOT touch what a pane draws: a layer that failed may still have a drawing (the one below
    /// it answered), and a pane row is only ever spent on a pane that has none.
    fn refuse(&self, failure: &letibot_plugins::Failure, said: String) {
        self.refusals.push(Refusal::of(failure), said);
    }

    /// Keep a sentence for `hook`, so the pane it is about draws it. The one thing this slot means is
    /// *this pane has no drawing, and here is why* - the queue says it once and this holds it while
    /// the layer keeps failing, because a notice the reader scrolled away is not the same fact as a
    /// pane that says nothing. Three writers and no others: [`Host::drawable`]'s two arms - nothing
    /// answered, and an answer this head cannot read - and [`App::sessions_list`]'s two refusals of
    /// a view it cannot turn into a list.
    pub(crate) fn owes(&self, hook: &str, said: String) {
        if let Ok(mut owing) = self.owing.lock() {
            owing.insert(hook.to_string(), said);
        }
    }

    /// The sentence this hook owes the person now, if it owes one - what a pane draws in place of
    /// the layer's answer when there is no answer this head can draw.
    pub(crate) fn why(&self, hook: &str) -> Option<String> {
        self.owing.lock().ok().and_then(|o| o.get(hook).cloned())
    }

    /// The hook answered something drawable again: the sentence it owed goes with the answer that
    /// replaced it, or a repaired layer is drawn under the accusation of its last one.
    fn paid(&self, hook: &str) {
        if let Ok(mut owing) = self.owing.lock() {
            owing.remove(hook);
        }
    }

    /// Note whether this head is older than the daemon it is attached to: the sentence
    /// [`App::head_older_sentence`] answers, or `None` for a head at its daemon's own build. Said
    /// at every ask, because a head that attaches again may land on another build.
    pub(crate) fn note_head_older(&self, said: Option<String>) {
        if let Ok(mut older) = self.older.lock() {
            *older = said;
        }
    }

    /// The sentence for a head older than its daemon, when this head is one.
    fn head_older(&self) -> Option<String> {
        self.older.lock().ok().and_then(|older| older.clone())
    }

    /// What a layer owes the person, without taking it - the queue pane's refusal sentence reads it
    /// on every draw, and taking it would eat the notice the picker owes its reader.
    pub(crate) fn peek_problem(&self) -> Option<String> {
        self.refusals.peek()
    }

    /// One `link_` question per frame: only still-unknown words, asked of each `link_` hook in
    /// stack order and cached by word. A trap or a refused shape is said once and the words stay
    /// text.
    pub(crate) fn links(
        &self,
        words: &[String],
        repo: &letibot_plugin::link::Repo,
    ) -> std::collections::BTreeMap<String, Option<String>> {
        let mut cached = self.links.lock().map(|l| l.clone()).unwrap_or_default();
        let mut unknown: Vec<String> = Vec::new();
        for word in words {
            if !cached.contains_key(word) && !unknown.contains(word) {
                unknown.push(word.clone());
            }
        }
        for hook in self.link_hooks() {
            if unknown.is_empty() {
                break;
            }
            unknown.truncate(letibot_plugin::link::MAX_WORDS);
            let input = letibot_plugin::link::Input::new(unknown.clone(), repo.clone());
            let Ok(input) = serde_json::to_value(&input) else {
                break;
            };
            let resolved = self.stack.call(&hook, &input);
            if let Some(failure) = resolved.failures.first() {
                self.refuse(
                    failure,
                    format!(
                        "a plugin layer could not answer `{hook}`, so the words it would have \
                         linked are text: {failure}"
                    ),
                );
            }
            let Some(answer) = resolved.answer else {
                continue;
            };
            let by = resolved.by.clone().unwrap_or_default();
            let urls = match serde_json::from_value::<letibot_plugin::link::Out>(answer.clone()) {
                Ok(out) => match out.checked(&unknown) {
                    Ok(urls) => urls,
                    Err(why) => {
                        let said = format!(
                            "the plugin layer `{by}` answered `{hook}` with something a head will \
                             not draw: {why}"
                        );
                        self.refusals
                            .push(Refusal::new(&by, Some(&hook), why), said);
                        continue;
                    }
                },
                Err(why) => {
                    let said = format!(
                        "the plugin layer `{by}` answered `{hook}` with something that is not a \
                         link answer: {why}"
                    );
                    self.refusals
                        .push(Refusal::new(&by, Some(&hook), why.to_string()), said);
                    continue;
                }
            };
            for (word, url) in unknown.iter().zip(urls) {
                cached.insert(word.clone(), url);
            }
            // Only what this hook did not answer is left for the layer below it.
            unknown.retain(|w| !cached.contains_key(w));
        }
        if let Ok(mut known) = self.links.lock()
            && !cached.is_empty()
        {
            *known = cached.clone();
        }
        cached
    }

    /// The `link_<name>` hooks this stack exports, topmost layer first: a kind whose name is the
    /// layer's own, so there is no single export to ask.
    fn link_hooks(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for layer in self.stack.layers() {
            if layer.disabled || layer.manifest.contract != letibot_plugins::CONTRACT {
                continue;
            }
            for hook in &layer.manifest.hooks {
                if hook.starts_with(letibot_plugin::link::PREFIX)
                    && letibot_plugins::is_hook_kind(hook)
                    && !out.contains(hook)
                {
                    out.push(hook.clone());
                }
            }
        }
        out
    }

    /// Does any layer on disk answer `link_`? The head reads manifests and no modules, so a session
    /// with no such layer keeps the head it had instead of compiling a stack on its first frame.
    pub(crate) fn any_link_layer(session: &str, workspace: &Path) -> bool {
        Self::any_layer_answering(session, workspace, letibot_plugin::link::PREFIX)
    }

    /// Does any layer on disk answer `card_`? The same question as `any_link_layer`'s and for the
    /// same reason: the head's own readers draw what the built-in layer draws, so only a layer a
    /// person wrote is worth compiling a stack on the first frame a row is drawn.
    pub(crate) fn any_card_layer(session: &str, workspace: &Path) -> bool {
        Self::any_layer_answering(session, workspace, letibot_plugin::card::PREFIX)
    }

    /// Whether a placed layer's manifest names a hook under `prefix` - no module is loaded to ask.
    fn any_layer_answering(session: &str, workspace: &Path, prefix: &str) -> bool {
        let roots = [
            session_plugins_dir(session),
            Some(letibot_plugins::paths::project_plugin_dir(workspace)),
            letibot_plugins::paths::user_plugin_dir(),
        ];
        roots.iter().flatten().any(|root| {
            let Ok(entries) = std::fs::read_dir(root) else {
                return false;
            };
            entries.flatten().any(|e| {
                let dir = e.path();
                let Ok(manifest) = letibot_plugins::Manifest::read(&dir) else {
                    return false;
                };
                manifest.hooks.iter().any(|h| h.starts_with(prefix))
            })
        })
    }

    /// The failures owed, taken - the seam [`App::take_sessions_failure`] reads through, and the one
    /// a test uses to see that a broken layer was SEEN rather than skipped.
    #[cfg(test)]
    pub(crate) fn take_problem(&self) -> Option<String> {
        let owed = self.refusals.drain();
        (!owed.is_empty()).then(|| owed.join(" · "))
    }

    /// A host with exactly this stack - what a test stands a broken one in with. The stack's own
    /// refusals come with it, because a layer that would not load is news the person is owed and
    /// this host is the last place that can say it.
    #[cfg(test)]
    pub(crate) fn with_stack(stack: Stack, workspace: PathBuf) -> Host {
        let refusals = Refusals::new();
        if let Some(said) = would_not_load(&stack) {
            refusals.push_said(said);
        }
        Host {
            stack,
            cache: Mutex::new(Cached::default()),
            state: Mutex::new(std::collections::BTreeMap::new()),
            links: Mutex::new(std::collections::BTreeMap::new()),
            cards: Mutex::new(CardCache::default()),
            #[cfg(test)]
            asked: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            list_asked: std::sync::atomic::AtomicUsize::new(0),
            refusals,
            owing: Mutex::new(std::collections::BTreeMap::new()),
            older: Mutex::new(None),
            workspace,
            next_poll: 0,
            rest: None,
        }
    }

    /// Stage one of a host for this session's folder: every placed layer, and of the binary's own
    /// the ones a person reaches first ([`FIRST`]) - with the rest of the table answered beside it,
    /// to compile after ([`compile_the_rest`]). Crate-visible so a test can time the stages.
    /// Admission is `letibot_plugins::admit`'s, and a trust pin taken here is read by the daemon's
    /// stack at its next poll.
    pub(crate) fn open(
        session: &str,
        workspace: &Path,
        loader: Arc<dyn letibot_plugins::Loader>,
    ) -> (Host, Vec<&'static letibot_builtins::Builtin>) {
        let session_dir = session_plugins_dir(session);
        let admitted = letibot_plugins::admit(
            letibot_plugins::Scopes {
                session: session_dir.as_deref(),
                workspace,
                user: user_config_dir().as_deref(),
            },
            loader,
            Some(letibot_plugins::Trust::open_default()),
        );
        let mut broke = admitted.sentences();
        let mut stack = admitted.stack;
        // The built-in scope at the bottom of the stack, and a failure here is SAYABLE: the head
        // still falls back to its own list, but a binary whose own layer is broken is a defect and
        // the person is owed the sentence. Recorded once, at build time - it is never asked.
        let (first, rest) = the_table_in_two_stages();
        if let Some(builtin) = install(&mut stack, first) {
            broke.push(builtin);
        }
        // Admission's news has no failure record this host can key on, so each sentence is its own
        // identity: the same layers failing the same way on a rebuild is the same news.
        let refusals = Refusals::new();
        for said in broke {
            refusals.push_said(said);
        }
        let host = Host {
            stack,
            cache: Mutex::new(Cached::default()),
            state: Mutex::new(std::collections::BTreeMap::new()),
            links: Mutex::new(std::collections::BTreeMap::new()),
            cards: Mutex::new(CardCache::default()),
            #[cfg(test)]
            asked: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            list_asked: std::sync::atomic::AtomicUsize::new(0),
            refusals,
            owing: Mutex::new(std::collections::BTreeMap::new()),
            older: Mutex::new(None),
            workspace: workspace.to_path_buf(),
            next_poll: 0,
            rest: None,
        };
        (host, rest)
    }

    /// A host for this session's folder with the binary's whole table in it, built where it stands:
    /// what a head with no later frame asks for, and what a test's does. Both stages, one thread.
    pub(crate) fn build(session: &str, workspace: &Path) -> Host {
        let loader: Arc<dyn letibot_plugins::Loader> = Arc::new(RanoLoader);
        let (mut host, rest) = Host::open(session, workspace, loader.clone());
        host.finish(compile_the_rest(&rest, &loader));
        host
    }

    /// Stage two: stack the rest of the table as the build thread compiled it. What would not go is
    /// said once, in the sentence every door uses; and the one answer the cache keeps and every card
    /// kept by row are dropped, because a hook nobody answered a moment ago has a layer now.
    /// Crate-visible so a test can time the two stages.
    pub(crate) fn finish(&mut self, rest: Rest) {
        let failed: Vec<String> = rest
            .into_iter()
            .filter_map(|(name, prepared)| match prepared {
                Ok(prepared) => self
                    .stack
                    .register_prepared(prepared)
                    .err()
                    .map(|why| format!("{name}: {why}")),
                Err(why) => Some(format!("{name}: {why}")),
            })
            .collect();
        if let Some(said) = the_builtin_sentence(failed) {
            self.refusals.push_said(said);
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.key.clear();
            cache.answer = None;
            cache.by = None;
        }
        if let Ok(mut cards) = self.cards.lock() {
            *cards = CardCache::default();
        }
    }

    /// Take the rest of the table when the build thread has it - at the next ask after it lands.
    /// A thread that ended before it arrived says so once: the layers it had are simply not on the
    /// stack, and a pane that needs one says so as it does for any missing layer.
    fn collect_the_rest(&mut self) {
        let Some(rest) = self.rest.as_ref() else {
            return;
        };
        let taken = match rest.try_recv() {
            Ok(rest) => Some(rest),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.refusals.push_said(
                    "this binary's built-in layers did not all finish loading — the thread compiling \
                     them ended — so whatever the rest of them answer is answered without them"
                        .to_string(),
                );
                Some(Vec::new())
            }
        };
        if let Some(rest) = taken {
            self.rest = None;
            self.finish(rest);
        }
    }

    /// The layers on the stack, topmost first: what a test reads to see which stage has landed.
    #[cfg(test)]
    pub(crate) fn stacked(&self) -> Vec<String> {
        self.stack.layers().iter().map(|l| l.id.clone()).collect()
    }

    /// Wait for the rest of the table and stack it - a test's door, the same shape as
    /// [`App::wait_for_host_build`]. `false` when nothing is coming or none landed in time.
    #[cfg(test)]
    pub(crate) fn wait_for_the_rest(&mut self, timeout: std::time::Duration) -> bool {
        let Some(rest) = self.rest.as_ref() else {
            return false;
        };
        match rest.recv_timeout(timeout) {
            Ok(rest) => {
                self.rest = None;
                self.finish(rest);
                true
            }
            Err(_) => false,
        }
    }

    /// Pick up a layer that was rebuilt on disk, at most every `POLL_MS` - the live-iteration loop
    /// for a pane the head draws. No shadow gate: the head gates nothing it discovers, and the
    /// gate a change must pass is the daemon's `plugin load`. The cache goes with the reload.
    fn reload_if_due(&mut self, now_ms: u64) {
        if now_ms != 0 && now_ms < self.next_poll {
            return;
        }
        self.next_poll = now_ms.saturating_add(POLL_MS);
        // The book before the modules: a pin taken by another process (or one whose bytes
        // moved) decides a layer without any module having changed, and a pane drawn from a layer
        // that stopped being pinned should say so on this head's own clock rather than a daemon's.
        self.stack.refresh_trust();
        let candidates = self.stack.poll_changes();
        if candidates.is_empty() {
            return;
        }
        let mut applied = false;
        for cand in candidates {
            if self.stack.apply(cand).is_ok() {
                applied = true;
            }
        }
        if applied {
            if let Ok(mut cache) = self.cache.lock() {
                cache.key.clear();
                cache.answer = None;
                cache.by = None;
            }
            // A rebuilt layer is a NEW layer answering: whatever `state` the old one left behind
            // was its own, and handing it to a different module is handing it an answer to a
            // question it never asked. The words it links are asked again for the same reason.
            if let Ok(mut state) = self.state.lock() {
                state.clear();
            }
            if let Ok(mut links) = self.links.lock() {
                links.clear();
            }
            // And every card is drawn again: a card is kept by row id and the question asked, and
            // the row's answer was the OLD module's.
            if let Ok(mut cards) = self.cards.lock() {
                *cards = CardCache::default();
            }
        }
    }

    /// The layers a person could pin, with what the book says about each - `/plugin`'s listing and
    /// the answer `/plugin trust NAME` reports. A built-in is not in it: a list of things that need
    /// no decision hides the ones that do.
    pub(crate) fn placed(&self) -> Vec<letibot_plugins::Layer> {
        self.stack.placed().into_iter().cloned().collect()
    }

    /// Pin a layer's bytes as they are now. The pin is taken through the head's own book, so the
    /// file is written once and the daemon reads it, and this stack is re-decided immediately so
    /// the pane does not wait for a poll to agree.
    pub(crate) fn pin(&mut self, name: &str) -> Result<(letibot_plugins::Pin, String), String> {
        let layer = self.stack.layer_named(name).cloned().ok_or_else(|| {
            let names: Vec<String> = self
                .stack
                .placed()
                .iter()
                .map(|l| l.manifest.name.clone())
                .collect();
            format!(
                "no placed layer `{name}` — this session's stack has [{}]",
                names.join(", ")
            )
        })?;
        if layer.scope == letibot_plugins::Scope::BuiltIn {
            return Err(format!(
                "`{name}` is a built-in — it is part of this binary, and D17 runs the built-ins \
                 freely: there is nothing to pin"
            ));
        }
        let trust = self.stack.trust().cloned().ok_or_else(|| {
            "this head has no trust book open, so nothing could be recorded".to_string()
        })?;
        let pin = trust.pin(&layer.manifest.name, &layer.dir)?;
        self.stack.refresh_trust();
        // Who wrote them, when a tool did - the third arm, reported beside the hash so the
        // person pinning knows whether these bytes are the model's or their own.
        let wrote = trust
            .writes_for(&layer.dir)
            .into_iter()
            .map(|w| format!("{} (session {})", w.path, w.session))
            .collect::<Vec<_>>();
        Ok((pin, wrote.join("; ")))
    }

    /// Take a pin back - `/plugin untrust NAME`.
    pub(crate) fn unpin(&mut self, name: &str) -> Result<letibot_plugins::Pin, String> {
        let trust = self
            .stack
            .trust()
            .cloned()
            .ok_or_else(|| "this head has no trust book open".to_string())?;
        let pin = trust
            .unpin(name)
            .or_else(|| {
                self.stack
                    .layer_named(name)
                    .and_then(|l| trust.unpin(&l.dir.display().to_string()))
            })
            .ok_or_else(|| format!("nothing is pinned as `{name}`"))?;
        self.stack.refresh_trust();
        Ok(pin)
    }

    /// The layer a pane's hook would ask. A head with a `queue` layer that does not read the queue
    /// feed is not that pane's: it may answer, but it would draw rows from data it never asked
    /// for, so the hook and the feed are one predicate.
    pub(crate) fn reader(&self, hook: &str, feed: Feed) -> Option<&letibot_plugins::Layer> {
        self.stack.layers().iter().find(|l| {
            !l.disabled
                && l.manifest.contract == letibot_plugins::CONTRACT
                && l.manifest.hooks.iter().any(|h| h == hook)
                && l.manifest.feeds.contains(&feed)
        })
    }

    /// The acts the layer answering `hook` declared - what a view may ask the head to perform.
    pub(crate) fn declared(&self, hook: &str, feed: Feed) -> Vec<String> {
        self.reader(hook, feed)
            .map(|l| l.manifest.actions.clone())
            .unwrap_or_default()
    }

    /// Ask `hook`, one call per distinct (hook, input). The failure sentence names the pane the
    /// caller is drawing, because one host answers two: the wrong name sends the reader to the
    /// wrong place.
    pub(crate) fn ask(&self, hook: &str, pane: &str, input: &Input) -> Answered {
        let key = format!(
            "{hook}\n{}",
            serde_json::to_string(input).unwrap_or_default()
        );
        if let Ok(cache) = self.cache.lock()
            && cache.key == key
        {
            let view = self.drawable(cache.answer.as_ref(), cache.by.as_deref(), hook, pane, None);
            return Answered {
                view,
                answer: cache.answer.clone(),
                // A cache hit measured nothing: a caller that wants the fuel asks [`Host::call`],
                // which is uncached for exactly that reason.
                fuel: None,
            };
        }
        #[cfg(test)]
        self.list_asked
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let value = serde_json::to_value(input).unwrap_or(Value::Null);
        // One hook call's wall clock, for the one sentence a host can add that the layer cannot
        // know: how long the layer took to fail. A budget that ran out is a duration before it is a
        // number of instructions, and a person reading *ran out of fuel* asks *for how long*.
        let started = std::time::Instant::now();
        let resolved = self.stack.call(hook, &value);
        let took = started.elapsed();
        // Fail down, loudly: a layer that traps is skipped by the stack and
        // the one below answers; the sentence is kept for the person whose layer it was.
        let view = self.drawable(
            resolved.answer.as_ref(),
            resolved.by.as_deref(),
            hook,
            pane,
            Some((&resolved, took)),
        );
        if let Ok(mut cache) = self.cache.lock() {
            cache.key = key;
            cache.answer = resolved.answer.clone();
            cache.by = resolved.by.clone();
            #[cfg(test)]
            {
                cache.size = Some((input.size.w, input.size.h));
            }
        }
        // Said only when there IS an answer for the person to look at: a layer that failed and left
        // the pane with nothing has already said its reason in the pane, and two sentences about one
        // answer is a reader sent to two places.
        if view.is_some()
            && let Some(failure) = resolved.failures.first()
        {
            self.refuse(
                failure,
                format!(
                    "a plugin layer could not draw {pane}, so it is drawn from below it: {failure}"
                ),
            );
        }
        Answered {
            view,
            answer: resolved.answer.clone(),
            fuel: resolved.by.as_deref().and_then(|id| self.stack.fuel(id)),
        }
    }

    /// The answer a hook gave, as the pane's view - and a sentence KEPT when it is not one.
    ///
    /// A layer that answers a document this head cannot read is not a layer that answered
    /// nothing: the stack parsed it, so no failure names it and the walk below finds nobody at
    /// fault. Dropping the answer here is therefore the one refusal that has no other voice, and a
    /// pane drawn from it looks exactly like a daemon with nothing in it - which is how an empty
    /// session list has twice been read as an empty daemon.
    ///
    /// Which sentence is decided here, once, for every pane this host asks: a head older than its
    /// daemon cannot read a newer build's document, and no layer is at fault for answering one, so
    /// the pane is owed the BUILD's sentence and the layer is not named. A shape at the head's own
    /// build is the layer's.
    ///
    /// `fresh` is the resolution this head has just made and how long it took; `None` is a cache
    /// hit, which measured nothing and has no reason of its own to give.
    fn drawable(
        &self,
        answer: Option<&Value>,
        by: Option<&str>,
        hook: &str,
        pane: &str,
        fresh: Option<(&letibot_plugins::Resolved, std::time::Duration)>,
    ) -> Option<pv::View> {
        let Some(answer) = answer else {
            // Nothing to draw. A layer that failed owes the pane the reason it gave, in the pane's
            // own row: *no layer answered* printed over a layer that said exactly what was wrong is
            // the sentence that made an empty list read as an empty daemon.
            if let Some((resolved, took)) = fresh
                && let Some((layer, why)) = no_answer(pane, resolved, took)
            {
                // The identity is the FAULT, not the sentence: a spent budget's sentence carries how
                // long the call took, and a queue keyed on that would say it again every time the
                // millisecond moved.
                let fault = match &resolved.spent {
                    Some((_, spent)) => {
                        format!("ran out of fuel: {} of its {}", spent.burnt, spent.budget)
                    }
                    None => why.clone(),
                };
                let said = format!("{why}: {layer}");
                self.refusals
                    .push(Refusal::new(layer.as_str(), Some(hook), fault), said);
                self.owes(hook, why);
            }
            return None;
        };
        match serde_json::from_value::<pv::View>(answer.clone()) {
            Ok(view) => {
                self.paid(hook);
                Some(view)
            }
            Err(why) => {
                // The build's sentence, and no layer named: the doc above.
                if let Some(older) = self.head_older() {
                    self.owes(hook, older);
                    return None;
                }
                let layer = by.unwrap_or_default();
                let said = format!(
                    "the plugin layer `{layer}` answered `{hook}` with something this head will \
                     not draw, so {pane} was drawn without it: {why}"
                );
                // The pane draws the SECOND sentence, cut to one row at its own width: the reason
                // leads it, because the end of a sentence is the half a narrow pane never shows.
                let drawn = format!("the layer answered a shape this head will not draw: {why}");
                self.refusals
                    .push(Refusal::new(layer, Some(hook), why.to_string()), said);
                self.owes(hook, drawn);
                None
            }
        }
    }

    /// One hook call through this host's stack, UNCACHED, with the fuel the answering module burned.
    /// A pane whose feed changes at its own pace (the chat, asked once per generation) or a hook
    /// that answers a keystroke (`complete_`) would spend the one-slot cache above on every frame.
    pub(crate) fn call(&self, hook: &str, pane: &str, input: &Value) -> Answered {
        let started = std::time::Instant::now();
        let resolved = self.stack.call(hook, input);
        let took = started.elapsed();
        let view = self.drawable(
            resolved.answer.as_ref(),
            resolved.by.as_deref(),
            hook,
            pane,
            Some((&resolved, took)),
        );
        if view.is_some()
            && let Some(failure) = resolved.failures.first()
        {
            self.refuse(
                failure,
                format!(
                    "a plugin layer could not draw {pane}, so it is drawn from below it: {failure}"
                ),
            );
        }
        Answered {
            view,
            fuel: resolved.by.as_deref().and_then(|id| self.stack.fuel(id)),
            answer: resolved.answer,
        }
    }

    /// The `card_` answer for one row, cached by hook, row id and input hash so a redrawn row costs
    /// one call and an edited row is asked again. Bounded LRU: [`CardCache`].
    pub(crate) fn card_answer(&self, hook: &str, id: &str, input: Value) -> Option<Value> {
        let key = CardCache::key(hook, id, &input);
        if let Some(known) = self.cards.lock().ok().and_then(|mut c| c.get(&key)) {
            return known;
        }
        #[cfg(test)]
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let resolved = self.stack.call(hook, &input);
        if let Some(failure) = resolved.failures.first() {
            self.refuse(
                failure,
                format!(
                    "a plugin layer could not draw this row's card, so the head's own readers did: \
                     {failure}"
                ),
            );
        }
        if let Ok(mut cards) = self.cards.lock() {
            cards.insert(key, resolved.answer.clone());
        }
        resolved.answer
    }

    /// How many asks reached the layer - a test's measure of *once per row*.
    #[cfg(test)]
    pub(crate) fn cards_asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many `pane_` asks were NOT served from the cache: the measure of *an idle frame does not
    /// re-run the guest*.
    #[cfg(test)]
    pub(crate) fn list_asks(&self) -> usize {
        self.list_asked.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The fuel the layer `id` burned on its newest call - the number a pane's sentence about a
    /// spent budget is made of, and the one a test asserts a ceiling on.
    #[cfg(test)]
    pub(crate) fn burned(&self, id: &str) -> Option<u64> {
        self.stack.fuel(id)
    }

    /// The size the last `pane_` ask was made for: `(w, h)`.
    #[cfg(test)]
    pub(crate) fn asked_size(&self) -> Option<(u32, u32)> {
        self.cache.lock().ok().and_then(|c| c.size)
    }

    /// Say why a row was drawn the head's way rather than a layer's: queued under the hook it
    /// answered, so a frame that draws the row again does not say it again. A card layer's refusal
    /// is not a pane with no list - the head's own readers draw the row - so nothing is owed to a
    /// pane here.
    pub(crate) fn complain(&self, hook: &str, why: String) {
        self.refusals
            .push(Refusal::new("", Some(hook), why.clone()), why);
    }

    /// The state a hook's layer answered with last time - per hook, because two panes share
    /// this host and handing one pane's `state` back to the other would be handing it an answer to
    /// a question it never asked.
    pub(crate) fn state_of(&self, hook: &str) -> Option<Value> {
        self.state.lock().ok().and_then(|s| s.get(hook).cloned())
    }

    /// Remember what a hook's layer answered with, for its next call.
    pub(crate) fn remember(&self, hook: &str, state: Option<Value>) {
        if let Ok(mut slot) = self.state.lock() {
            match state {
                Some(v) => {
                    slot.insert(hook.to_string(), v);
                }
                None => {
                    slot.remove(hook);
                }
            }
        }
    }
}

/// The table in the order the head reaches it: [`FIRST`], then everything else.
fn the_table_in_two_stages() -> (
    Vec<&'static letibot_builtins::Builtin>,
    Vec<&'static letibot_builtins::Builtin>,
) {
    let mut first = Vec::new();
    let mut rest = Vec::new();
    for builtin in letibot_builtins::table() {
        if FIRST.contains(&builtin.name) {
            first.push(builtin);
        } else {
            rest.push(builtin);
        }
    }
    (first, rest)
}

/// Put these of the binary's own layers at the bottom of `stack`, and answer one sentence naming
/// each that would not go; `None` when they all went. The sentence names no particular question,
/// because it now reaches the session list and a slash command both.
fn install<'a>(
    stack: &mut Stack,
    builtins: impl IntoIterator<Item = &'a letibot_builtins::Builtin>,
) -> Option<String> {
    let failed: Vec<String> = builtins
        .into_iter()
        .filter_map(|b| {
            stack
                .register_builtin_bytes(b.name, b.manifest, b.wasm)
                .err()
                .map(|why| format!("{}: {why}", b.name))
        })
        .collect();
    the_builtin_sentence(failed)
}

/// The sentence for built-ins that would not go, in the shape every door says it.
fn the_builtin_sentence(failed: Vec<String>) -> Option<String> {
    (!failed.is_empty()).then(|| {
        format!(
            "this binary's built-in plugin layer could not be loaded — {} — so whatever it answers \
             is answered by the head itself",
            failed.join("; ")
        )
    })
}

/// Stage two of the build, for the thread that handed the host over: the rest of the table compiled
/// and NOT stacked - the host stacks it at its next ask ([`Host::finish`]). `prepare_builtin` is the
/// stack's and needs nothing but the loader, so an empty stack of the same one stands in.
pub(crate) fn compile_the_rest(
    rest: &[&'static letibot_builtins::Builtin],
    loader: &Arc<dyn letibot_plugins::Loader>,
) -> Rest {
    let scratch = Stack::discover(None, None, None, loader.clone());
    rest.iter()
        .map(|b| (b.name, scratch.prepare_builtin(b.name, b.manifest, b.wasm)))
        .collect()
}

/// A view the layer answered and this head will not draw as a list: said on the notice line once,
/// and KEPT for the pane - which otherwise has nothing to draw and would print *no layer answered*
/// about a layer that answered.
fn refuse_the_list(host: &Host, what: &str, why: &str) {
    host.complain(HOOK, format!("the session list's layer {what}: {why}"));
    host.owes(
        HOOK,
        format!("the session list's layer {what}: {}", one_line(why)),
    );
}

/// The sentence a pane owes its reader when a hook answered nothing, and `None` when there is
/// nothing to say - no layer claims the hook at all, which is what the pane's own *no layer
/// answered* line means, or a layer masked it on purpose.
///
/// The engine's words are always the body of it, and they lead: a module that returned an error is
/// shown with what it said, in the pane's one row, before anything the head adds. A spent budget is
/// said BESIDE them, because the engine reports it as a trap in the same words as any other (the
/// fuel is the only witness) - never in their place, which is how a pane came to read *ran out of
/// fuel/time (5 ms of its 50000000 fuel budget)* about a layer that had said exactly where it
/// trapped. Only fuel is measured on a call - there is no clock on one - and the number printed is
/// what the call spent.
fn no_answer(
    pane: &str,
    resolved: &letibot_plugins::Resolved,
    took: std::time::Duration,
) -> Option<(String, String)> {
    let first = resolved.failures.first()?;
    let (layer, words, spent) = match &resolved.spent {
        Some((layer, spent)) => {
            // The spent layer's own words: it may not be the first failure of the resolution.
            let why = resolved
                .failures
                .iter()
                .find(|f| f.layer == *layer)
                .map_or(first.why.as_str(), |f| f.why.as_str());
            (layer.clone(), one_line(why), Some(*spent))
        }
        None => (first.layer.clone(), one_line(&first.why), None),
    };
    let after = match spent {
        Some(spent) => format!(
            ", after spending its whole fuel budget ({} of {}, in {} ms)",
            spent.burnt,
            spent.budget,
            took.as_millis()
        ),
        None => String::new(),
    };
    Some((
        layer,
        format!("{pane}'s layer could not draw it ({words}){after}, so it was not drawn"),
    ))
}

/// A reason as ONE line: a module's trap arrives as a ten-line wasm backtrace, and both a pane's row
/// and a notice are one line. The first line of a backtrace names the trap and the frame under it the
/// place, so those two travel; the rest is the same recursion counted again.
fn one_line(why: &str) -> String {
    let mut lines = why.lines().map(str::trim).filter(|l| !l.is_empty());
    let head = match (lines.next(), lines.next()) {
        (Some(first), Some(second)) => format!("{first} {second}"),
        (Some(first), None) => first.to_string(),
        (None, _) => String::new(),
    };
    let cut = trim_to(&head, 120);
    if cut == head {
        cut
    } else {
        format!("{cut}…")
    }
}

/// The layers that never reached a call, in one sentence: only the host that built the stack can
/// say it. Built-ins are left out, [`install`] said those. This is the path for a test's
/// stack.
#[cfg(test)]
fn would_not_load(stack: &Stack) -> Option<String> {
    let said: Vec<String> = stack
        .failures()
        .iter()
        .filter(|f| f.scope != letibot_plugins::Scope::BuiltIn)
        .map(|f| format!("the plugin layer {f}"))
        .collect();
    (!said.is_empty()).then(|| said.join("; "))
}

/// The session's own plugin directory, where a session-scope layer lives - under the data
/// directory the daemon resolves, so the two processes read one scope.
fn session_plugins_dir(session: &str) -> Option<PathBuf> {
    let data = letibot_plugins::paths::data_dir()?;
    Some(letibot_plugins::paths::session_plugin_dir(&data, session))
}

/// `$XDG_CONFIG_HOME/letibot`, whose `plugins/` is the user scope - from the one module that works
/// this out, because a head and a daemon that disagree about it read two different stacks.
fn user_config_dir() -> Option<PathBuf> {
    letibot_plugins::paths::config_dir()
}

/// A stack being built on its own thread: discovery and compiling the built-ins take seconds, which
/// would freeze the first frame. Frames draw the loading line until the panes' layers are in.
pub(crate) struct HostBuild {
    /// The folder the build is for. A head that has moved on since discards the answer.
    pub(crate) workspace: PathBuf,
    /// Stage one: the host, once the panes' layers are compiled.
    pub(crate) settled: std::sync::mpsc::Receiver<Host>,
    /// Stage two's answer, kept for the host once it is seated ([`App::seat_host_build`]). `None`
    /// for a build with one stage.
    pub(crate) rest: Option<std::sync::mpsc::Receiver<Rest>>,
    /// When the build was asked for: the clock in the loading line.
    pub(crate) asked_at: std::time::Instant,
}

/// The rest of the built-in table as the build thread leaves it: each layer's name and what its
/// compile came to, stacked by the host at its next ask ([`Host::finish`]).
pub(crate) type Rest = Vec<(
    &'static str,
    Result<letibot_plugins::PreparedBuiltin, String>,
)>;

impl App {
    /// The head's plugin stack for this session's folder, so the picker and slash commands ask the
    /// same one. Built off the drawing thread: `None` until it is ready. See [`HostBuild`].
    pub(crate) fn plugin_host(&self) -> std::cell::Ref<'_, Option<Host>> {
        self.collect_host_build();
        let workspace = self.workspace_path();
        let stale = self
            .sessions_host
            .borrow()
            .as_ref()
            .map(|h| h.workspace != workspace)
            .unwrap_or(true);
        if stale {
            // A host for another folder is not this folder's, and a build for one is left to land
            // and be dropped: its workspace is in the answer, so nothing stale can be seated.
            *self.sessions_host.borrow_mut() = None;
            // A test has no second frame, so it asks for the stack where it stands. A head never
            // does: the frame that waited on thirteen compiles is the freeze this is here to end.
            #[cfg(test)]
            {
                if self.host_inline.get() {
                    *self.sessions_host.borrow_mut() =
                        Some(Host::build(&self.session_id, &workspace));
                    self.note_head_older();
                    return self.sessions_host.borrow();
                }
            }
            let building = self
                .host_build
                .borrow()
                .as_ref()
                .is_some_and(|b| b.workspace == workspace);
            if !building && self.host_build.borrow().is_none() {
                self.start_host_build(&workspace);
            }
        } else if let Some(host) = self.sessions_host.borrow_mut().as_mut() {
            // The rest of the table first: a hook asked a moment ago with nobody below it may have
            // its layer now. Then a layer rebuilt on disk is a pane that redraws - the live loop,
            // and the reason this pane is a plugin at all. See [`Host::reload_if_due`].
            host.collect_the_rest();
            host.reload_if_due(self.now_ms);
        }
        self.note_head_older();
        self.sessions_host.borrow()
    }

    /// Ask for this folder's stack before any pane needs it. A head with a loop calls this when it
    /// opens ([`App::preload_layers`]) and on every tick after ([`App::clock`]), so the build starts
    /// with the head and the first `ctrl-s` finds the panes' layers compiled. It is the pane's own
    /// door - it collects a landed build and starts one when none is in flight - so one place
    /// decides what is built and when.
    pub(crate) fn warm_plugin_layers(&self) {
        if self.preload_layers.get() {
            let _ = self.plugin_host();
        }
    }

    /// The line a pane draws while the layer that answers it is still compiling: how long it has
    /// been, because a wait with no clock reads as a hang. `None` when no build is in flight.
    pub(crate) fn still_loading(&self, pane: &str) -> Option<String> {
        let build = self.host_build.borrow();
        let build = build.as_ref()?;
        Some(letibot_plugin::sessions::loading(
            pane,
            build.asked_at.elapsed().as_millis(),
        ))
    }

    /// The one line the session list owes while it has no list: how long its layer has been loading
    /// while a build is in flight, else the reason the layer gave for not answering. `None` when no
    /// layer claims the hook at all, which is what the pane's own *no layer answered* line means.
    fn the_list_owed(&self) -> Option<String> {
        self.still_loading("the session list")
            .or_else(|| self.plugin_host().as_ref().and_then(|h| h.why(HOOK)))
    }

    /// Tell the seated host, if one is, whether this head is older than its daemon. Every ask is
    /// told afresh, because a head that attaches again may land on another build - and which of
    /// the two an unreadable answer blames is the host's one decision ([`Host::drawable`]).
    fn note_head_older(&self) {
        let older = self.head_older_sentence();
        if let Some(host) = self.sessions_host.borrow_mut().as_mut() {
            host.note_head_older(older);
        }
    }

    /// Start this folder's stack on a thread of its own, in two stages: the host once the panes'
    /// layers are in, the rest of the table after it. A thread this process cannot start is not a
    /// reason to lose the layer: the frame builds it where it stands and pays what the thread
    /// would have taken.
    fn start_host_build(&self, workspace: &Path) {
        self.start_host_build_with(workspace, Arc::new(RanoLoader));
    }

    /// [`App::start_host_build`] behind a loader of the caller's - the door a test stands a slow one
    /// in, so a build stays in its second stage for as long as the test needs one to.
    pub(crate) fn start_host_build_with(
        &self,
        workspace: &Path,
        loader: Arc<dyn letibot_plugins::Loader>,
    ) {
        let session = self.session_id.clone();
        let folder = workspace.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        let (rest_tx, rest_rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("plugin-host".into())
            .spawn(move || {
                let (host, rest) = Host::open(&session, &folder, loader.clone());
                // Only a head still waiting for this folder is handed the rest: one that moved on
                // dropped the receiver, and the modules compiled are the process's anyway.
                if tx.send(host).is_ok() {
                    let _ = rest_tx.send(compile_the_rest(&rest, &loader));
                }
            });
        match spawned {
            Ok(_) => {
                *self.host_build.borrow_mut() = Some(HostBuild {
                    workspace: workspace.to_path_buf(),
                    settled: rx,
                    rest: Some(rest_rx),
                    asked_at: std::time::Instant::now(),
                });
            }
            Err(_) => {
                *self.sessions_host.borrow_mut() = Some(Host::build(&self.session_id, workspace));
            }
        }
    }

    /// Take a finished stack: kept if its folder is still this head's, dropped otherwise. A thread
    /// that died lets the build go, so the next frame asks again.
    fn collect_host_build(&self) {
        let seen = {
            let held = self.host_build.borrow();
            match held.as_ref().map(|b| b.settled.try_recv()) {
                None | Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return,
                Some(Ok(host)) => Some(host),
                Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => None,
            }
        };
        match seen {
            Some(host) => self.seat_host_build(host),
            None => {
                self.host_build.borrow_mut().take();
            }
        }
    }

    /// Seat a finished build, and let go of the build: the two are one act, because a stack whose
    /// folder the head has left is dropped here rather than seated as this one's. The rest of the
    /// table stays the thread's to compile: the host takes it at its next ask.
    fn seat_host_build(&self, mut host: Host) {
        let built = self.host_build.borrow_mut().take();
        if built
            .as_ref()
            .is_some_and(|b| b.workspace == host.workspace)
        {
            host.rest = built.and_then(|b| b.rest);
            *self.sessions_host.borrow_mut() = Some(host);
        }
    }

    /// Wait for the build in flight, and seat it. A test's door: the drawing path never waits, and
    /// a test that has to see what the layer draws cannot spin frames until a compile finishes.
    #[cfg(test)]
    pub(crate) fn wait_for_host_build(&self, timeout: std::time::Duration) -> bool {
        let arrived = self
            .host_build
            .borrow()
            .as_ref()
            .and_then(|b| b.settled.recv_timeout(timeout).ok());
        let Some(host) = arrived else {
            return false;
        };
        self.seat_host_build(host);
        true
    }

    /// The session list, from the plugin - `None` when there is no layer to ask, or when its
    /// answer is not a list this head will draw (and that is SAID, because the pane no longer has a
    /// second drawing to hide behind).
    pub(crate) fn sessions_list(&self, w: usize, h: usize) -> Option<List> {
        let slot = self.plugin_host();
        let host = slot.as_ref()?;
        host.reader(HOOK, Feed::Sessions)?;
        let declared = host.declared(HOOK, Feed::Sessions);
        let state = host.state_of(HOOK);
        let input = self.sessions_input(state, w, h);
        let answered = host.ask(HOOK, "the session list", &input);
        if let Some(answer) = answered.view.as_ref() {
            host.remember(HOOK, answer.state.clone());
        }
        let view = answered.view?;
        // The host's rules, and the acts the layer declared (C3).
        if let Err(why) = view.validate_for(&declared) {
            refuse_the_list(host, "answered a view this head will not draw", &why);
            return None;
        }
        // A view with no tree is valid as a document and still not a list this pane can draw.
        let Some((mut rows, empty)) = tree_of(&view, &self.picker_folds, self.picker_sel) else {
            refuse_the_list(
                host,
                "answered a view this head will not draw",
                "it holds no tree block",
            );
            return None;
        };
        let width = w.max(20);
        fit_facts(&mut rows, width);
        // Where the cursor stands in the list, in the title: the window is drawn around the cursor,
        // so a page key has nowhere else to say how far down the list a reader has got.
        let stops = rows.iter().filter(|r| r.id.is_some()).count();
        // The counter is the SDK's, the one the plugin layer draws too, so the two lists cannot
        // spell where the cursor stands two ways.
        let title = match stops {
            0 => crate::i18n::t("sessions.title").to_string(),
            n => sdk::counter_in(
                crate::i18n::t("sessions.title"),
                self.picker_sel.min(n - 1) + 1,
                n,
            ),
        };
        let list = TreeList {
            title,
            rows,
            selected: Some(self.picker_sel),
            empty,
            fold_column: true,
            // The full id sits at column 6, under the mark and the fold column.
            detail_column: 6,
            margin: 2,
            hint: sdk::HINT.iter().map(|h| (*h).to_string()).collect(),
            notes: vec![sdk::NOTE.to_string()],
        };
        Some(List {
            rows: listed(&view, self),
            hint: list.hint_text(),
            content: list.content(width),
        })
    }

    /// Everything a layer owes the person, taken: one sentence per distinct refusal, joined into the
    /// one line the head has for it. A caller with a screen says it at the moment it happened; the
    /// frame itself says whatever is left, so a refusal met while drawing is not a silence.
    pub(crate) fn take_sessions_failure(&mut self) -> Option<String> {
        let owed = self.sessions_host.get_mut().as_ref()?.refusals.drain();
        (!owed.is_empty()).then(|| owed.join(" · "))
    }

    /// The same, onto the notice line - the door a frame uses, because a refusal kept for a pane
    /// nobody opened is a refusal the person never read.
    pub(crate) fn say_refusals(&mut self) {
        if let Some(said) = self.take_sessions_failure() {
            self.say(&said);
        }
    }

    /// The folder a session's layers are found under - the one it is wired to, or this process's
    /// own directory when the daemon has not said yet. Public in the crate because a test stands
    /// a host in for this one, and has to build it for the folder the head will ask about.
    pub(crate) fn workspace_path(&self) -> PathBuf {
        match self.sessions.first().map(|s| s.wiring.workspace.clone()) {
            Some(w) if !w.is_empty() => PathBuf::from(w),
            _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        }
    }

    /// Take the fleet reader the binary supplies.
    pub fn set_fleet_reader(&mut self, reader: letibot_sessionlog::FleetReader) {
        self.fleet_reader = Some(reader);
    }

    /// Read the other daemons' packages in the background while the picker is open, never from a
    /// paint: a reading connects to sockets. One at a time, [`FLEET_REFRESH_MS`] apart.
    pub fn refresh_fleet(&mut self) {
        if let Some(rx) = &self.fleet_job {
            match rx.try_recv() {
                Ok(read) => {
                    self.fleet = read.rows;
                    self.fleet_mine = read.mine;
                    self.rooms_sync_sessions();
                    self.fleet_unlisted = read.unlisted;
                    self.fleet_job = None;
                    self.fleet_read = self.now_ms;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.fleet_job = None;
                    self.fleet_read = self.now_ms;
                }
            }
            return;
        }
        let Some(reader) = self.fleet_reader.clone() else {
            return;
        };
        if !(self.is_open(Surface::Picker) || self.sidebar.on || self.is_open(Surface::Rooms))
            || self.now_ms.saturating_sub(self.fleet_read) < FLEET_REFRESH_MS
                && self.fleet_read != 0
        {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("fleet".into())
            .spawn(move || {
                let _ = tx.send(reader());
            })
            .is_ok()
        {
            self.fleet_job = Some(rx);
        } else {
            self.fleet_read = self.now_ms;
        }
    }

    /// What the pane is asked with - the one feed it declared, the fold state, and the size it is
    /// DRAWN at. A layer is handed the height its own rectangle gives it, not a number this file
    /// chose: a pane that drew to a made-up height drew to somebody else's screen.
    fn sessions_input(&self, state: Option<Value>, w: usize, h: usize) -> Input {
        let mut feeds = BTreeMap::new();
        feeds.insert(Feed::Sessions.name().to_string(), self.sessions_feed());
        Input {
            v: letibot_plugin::pane::V,
            state,
            look: None,
            event: self.sessions_event.borrow().clone(),
            size: letibot_plugin::pane::Size {
                w: w as u32,
                h: h as u32,
            },
            feeds,
            folded: self.picker_folds.clone(),
            below: None,
            ..Input::default()
        }
    }

    /// The daemon's session list as the feed spells it. `project` and `system` are computed here
    /// because they are facts about the whole list. Ages are bucketed (`sdk::age_word`), never a
    /// raw `now`, so the one-slot cache hits on idle frames.
    pub(crate) fn sessions_feed(&self) -> Value {
        let place = self.placements();
        let projects = self.projects(&place);
        let now = self
            .frozen_now_ms
            .unwrap_or_else(letibot_sessionlog::registry::now_ms);
        let name_of = |key: &str| {
            projects
                .iter()
                .find(|p| p.key == key)
                .map(|p| p.name.clone())
                .unwrap_or_default()
        };
        let hit = self.filter_hits(&place, &name_of);
        let kept: Vec<(usize, &_)> = self
            .sessions
            .iter()
            .enumerate()
            .filter(|(i, _)| hit.live.get(*i).copied().unwrap_or(true))
            // A shadow's record is not a session anything opened: it has no tools, no turns and
            // nothing to continue. Its facts reach a person on the header's shadow segment and
            // through `/shadow`, which is where they were before this list showed it too.
            .filter(|(_, s)| !crate::app::session::is_shadow_brief(s))
            .collect();
        // Capped before the rows are built: the feed's cost to a guest is its size. Whatever the
        // cap leaves out is COUNTED and said, because a list that stops at 250 and says nothing
        // reads as a daemon that holds 250.
        let total = kept.len();
        let kept = letibot_plugin::pane::cap_session_rows(kept, |(_, s)| {
            (
                s.live || s.status.running || s.status.heads > 0 || s.session_id == self.session_id,
                s.moved_ms,
            )
        });
        // A fork hangs under the session it came from - and when that session is out of sight, the
        // archived group would hide the link. So the head puts a dim line for the source back in the
        // FIRST fork's project: one line per source, so two forks of one session hang under one line.
        let out_of_sight: std::collections::HashSet<&str> = self
            .archived
            .iter()
            .map(|a| a.session_id.as_str())
            .collect();
        let mut sources: Vec<(String, String, String)> = Vec::new();
        for (i, s) in &kept {
            let Some(from) = s.forked_from.as_deref() else {
                continue;
            };
            if out_of_sight.contains(from) && !sources.iter().any(|(id, _, _)| id == from) {
                sources.push((
                    from.to_string(),
                    place[*i].project.clone(),
                    self.bucket_of(&place, &place[*i].project, now)
                        .word()
                        .to_string(),
                ));
            }
        }
        // The archived group is the half of this feed that grows without end, and it rides the same
        // ask as the live list: a store with a long history has thousands of put-away sessions and
        // no more live ones. It is cut against the SAME allowance, so one ask's cost does not follow
        // the store's age - see [`ARCHIVED_FEED_ROWS`] for what an uncapped one costs.
        let asked_archived: Vec<&SessionBrief> = self
            .archived
            .iter()
            .enumerate()
            .filter(|(i, _)| hit.archived.get(*i).copied().unwrap_or(true))
            // The same rule as the live rows above, so a shadow put away is not a row either.
            .map(|(_, s)| s)
            .filter(|s| !crate::app::session::is_shadow_brief(s))
            .collect();
        let seen = asked_archived.len();
        // What the live list and the fork sources have not spent. Rows a person put away are all
        // wanted-or-not the same way - none of them is *here* - so the rule on them is recency.
        let room = letibot_plugin::pane::SESSION_FEED_ROWS + ARCHIVED_FEED_ROWS;
        let archived = letibot_plugin::pane::cap_rows(
            asked_archived,
            room.saturating_sub(kept.len() + sources.len()),
            |s| (false, s.moved_ms),
        );
        let more = total.saturating_sub(kept.len()) + seen.saturating_sub(archived.len());
        let sessions: Vec<Value> = kept
            .into_iter()
            .map(|(i, s)| {
                let shadow = self.shadow_row_facts(s);
                json!({
                    "id": s.session_id,
                    "fork_of": s.forked_from,
                    // A shadow is named by the session it watches, as the header names it.
                    "title": if shadow.is_some() { self.session_label(&s.session_id) } else { s.title.clone() },
                    "slug": s.slug,
                    "parent": s.parent_session_id,
                    "shadow": shadow,
                    // The origin's wire word - the same one the store holds.
                    "origin": s.origin.as_str(),
                    "live": s.live,
                    "running": s.status.running,
                    "heads": s.status.heads,
                    "held": s.status.held_rooms,
                    "items": s.status.items,
                    "stored": s.stored_items,
                    "role": s.role,
                    "model": s.wiring.model,
                    "workspace": s.wiring.workspace,
                    // `waits_on` is the count a guest older than `pending` reads; `pending` is
                    // the same asks typed, which the gutter's `!` and `?` are read from.
                    "waits_on": s.pending.len().max(s.waits_on_operator),
                    "pending": s.pending,
                    "nags_paused": s.nags_paused.is_some(),
                    // When it last moved, so a pane can say *is that one stuck?* - the one fact
                    // a row of a session list is read for. Off the daemon's own brief, which reads
                    // the store's row (`SessionBrief::moved_ms`).
                    "moved_ms": s.moved_ms,
                    // The same fact as one word, and a word that only moves when its bucket does:
                    // this is the field a row draws, and it is why an idle frame asks nothing.
                    "age": (s.moved_ms > 0)
                        .then(|| sdk::age_word(now.saturating_sub(s.moved_ms))),
                    // Where it sits: the project's key and the name to draw, and the `system`
                    // group when it is one of the harness's own agents.
                    "project": place[i].project,
                    "project_name": name_of(&place[i].project),
                    // Which top-level group the project is drawn in, decided here for the same
                    // reason as `project`.
                    "bucket": self.bucket_of(&place, &place[i].project, now).word(),
                    "system": place[i].system.map(|k| k.title()),
                })
            })
            .chain(
                archived.into_iter().map(|s| {
                    // The rows put out of sight ride the same feed with a bucket of their own and no
                    // project: the layer draws them flat under `archived`, and a project line for them
                    // would be a tree of one group that is not a tree.
                    json!({
                            "id": s.session_id,
                            "fork_of": s.forked_from,
                            "title": s.title,
                            "slug": s.slug,
                            "parent": null,
                            "origin": s.origin.as_str(),
                            "live": false,
                            "running": false,
                            "heads": 0,
                            "items": 0,
                            "stored": s.stored_items,
                            "model": s.wiring.model,
                            "workspace": s.wiring.workspace,
                            "waits_on": 0,
                            "nags_paused": s.nags_paused.is_some(),
                            "moved_ms": s.moved_ms,
                            "age": (s.moved_ms > 0)
                                .then(|| sdk::age_word(now.saturating_sub(s.moved_ms))),
                            "project": "",
                            "project_name": "",
                            "bucket": sdk::ARCHIVED_BUCKET,
                            "system": null,
                    })
                }),
            )
            // The lines a fork hangs under when its source is out of sight: dim, unnumbered, and in
            // the tree rather than in the archived group, so the nesting a person reads survives.
            .chain(sources.into_iter().filter_map(|(source, project, bucket)| {
                let a = self.archived.iter().find(|a| a.session_id == source)?;
                Some(json!({
                    "id": a.session_id,
                    "source": true,
                    "title": a.title,
                    "slug": a.slug,
                    "parent": null,
                    "fork_of": null,
                    "origin": a.origin.as_str(),
                    "live": false,
                    "running": false,
                    "heads": 0,
                    "items": 0,
                    "stored": a.stored_items,
                    "model": a.wiring.model,
                    "workspace": a.wiring.workspace,
                    "waits_on": 0,
                    "nags_paused": false,
                    "moved_ms": a.moved_ms,
                    "age": null,
                    "project": project,
                    "project_name": name_of(&project),
                    "bucket": bucket,
                    "system": null,
                }))
            }))
            .collect();
        let fleet: Vec<Value> = self
            .fleet
            .iter()
            .filter(|f| hit.fleet(f))
            .map(|f| {
                json!({
                    "id": f.id,
                    "name": fleet_name(f),
                    "facts": fleet_facts(f),
                    "under": fleet_under(f, &self.home),
                    "running": f.state == letibot_sessionlog::FleetState::Running,
                })
            })
            .collect();
        json!({
            "sessions": sessions,
            "fleet": fleet,
            "unlisted": (self.fleet_unlisted > 0)
                .then(|| letibot_sessionlog::fleet::unlisted_words(self.fleet_unlisted)),
            // The sessions the cap left out, for the layer's stated "N more" line.
            "more": more,
            "here": self.session_id,
            // The one home the head shortens against - the same value the layer uses, so a
            // plugin's rows and the daemon's cannot disagree about what `~` means.
            "home": self.home,
            "filtered": !self.picker_filter.is_empty(),
            // The layer draws a group's header, its legend and a row's facts, and the words are
            // this head's: a guest cannot call a catalog that is not compiled into it.
            "words": crate::i18n::prefixed("sessions."),
        })
    }

    /// Which rows the session list's filter keeps, over title, slug, project, workspace and id.
    /// The line is read by `app::query`, so a `"quoted phrase"` and a `re:` pattern narrow this
    /// list exactly as they narrow a pane's, and only the ladder's letters-in-order rung is the
    /// fallback a real containment drops.
    fn filter_hits(&self, place: &[Placement], project_name: &dyn Fn(&str) -> String) -> Hits {
        let q = Query::parse(&self.picker_filter);
        if q.is_empty() {
            return Hits::default();
        }
        let tier = |s: &SessionBrief, project: String| {
            q.best(&[
                s.title.as_str(),
                s.slug.as_str(),
                project.as_str(),
                s.wiring.workspace.as_str(),
                s.session_id.as_str(),
            ])
        };
        let live: Vec<Option<u8>> = self
            .sessions
            .iter()
            .enumerate()
            .map(|(i, s)| tier(s, project_name(&place[i].project)))
            .collect();
        let archived: Vec<Option<u8>> = self
            .archived
            .iter()
            .map(|s| tier(s, String::new()))
            .collect();
        let strict = Query::strict(live.iter().chain(&archived));
        let keep = |t: &Option<u8>| q.keeps(*t, strict);
        Hits {
            live: live.iter().map(keep).collect(),
            archived: archived.iter().map(keep).collect(),
            query: q,
        }
    }

    /// What Enter does on a row, in the head's words - `switch` and `fold` are the head's own
    /// verbs, so the bar reads them here rather than being told them.
    pub(crate) fn list_says(&self, row: &Listed) -> Option<&'static str> {
        match &row.enter {
            None => None,
            Some(RowAct::Switch { .. }) => Some("switches"),
            Some(RowAct::Event { .. }) => Some("acts on it"),
            // A queue verb is not this list's to perform. The queue pane's keys are the ones
            // that act on an entry, and a session list row carrying `approve` is a layer reaching
            // for a key this pane does not have - said, not silently done.
            Some(RowAct::Verb { .. }) => {
                Some("asks for a queue verb, which this list has no key for")
            }
            Some(RowAct::Fold { .. }) => match row.open {
                Some(Fold::Open) => Some("folds it away"),
                Some(Fold::Closed) => Some("unfolds it"),
                // A fixed row folds nothing, so it offers no key.
                Some(Fold::Fixed) | None => None,
            },
        }
    }

    /// Perform a row's act. The three verbs C3 gives a pane, and nothing else.
    pub(crate) fn perform(&mut self, id: &str, act: &RowAct) -> Option<Action> {
        match act {
            RowAct::Switch { session } => self.switch_to(session.clone()),
            RowAct::Fold { .. } => {
                // The new state is the opposite of what is DRAWN, not of what the fold map holds: a
                // node closed by DEFAULT has no entry until somebody opens one, so reading the map
                // alone turns the first click into a second "open". Drawn knows the two exceptions.
                let open = !matches!(self.drawn_open(id), Some(Fold::Open));
                self.set_row_fold(id, open);
                None
            }
            RowAct::Event { event } => {
                *self.sessions_event.borrow_mut() = Some(letibot_plugin::pane::Event {
                    item: id.to_string(),
                    action: event.clone(),
                });
                None
            }
            // Said rather than done: the queue's verbs belong to the queue's pane, whose
            // cursor names the entry its keys act on. A session list has no such cursor, so a
            // row here naming an entry is a row asking for a key that is not on this screen.
            RowAct::Verb { verb, .. } => {
                let said = format!(
                    "`{id}` asks for `{verb}`, which is the queue pane's verb — the session list \
                     has no key for it. Nothing was sent."
                );
                self.say(&said);
                None
            }
        }
    }

    /// The list's rows, for the keys - the layer's answer, as one shape.
    pub(crate) fn picker_rows(&self) -> Vec<Listed> {
        self.picker_list(self.picker_width(), self.picker_height())
            .rows
    }

    /// The list being drawn: the drawing, keys, click map and `/switch N` all read this one. The
    /// size is recorded so keys ask the guest about the drawn pane and hit its cache.
    pub(crate) fn picker_list(&self, w: usize, h: usize) -> List {
        self.picker_size.set((w, h));
        match self.sessions_list(w, h) {
            Some(list) => list,
            // Still compiling, or unanswered: one line about the LIST, never a second list of it.
            // And when the layer has a reason, the reason: *no layer answered* printed over a
            // layer whose answer this head refused is the sentence that made an empty pane read
            // as an empty daemon.
            None => match self.the_list_owed() {
                Some(line) => self.saying(&line, w),
                None => self.saying(sdk::UNANSWERED, w),
            },
        }
    }

    /// The pane as one line, in the list's own frame - title, hint and note - so the pane does not
    /// jump when the layer's answer arrives.
    fn saying(&self, line: &str, w: usize) -> List {
        let tree = TreeList {
            title: crate::i18n::t("sessions.title").to_string(),
            rows: Vec::new(),
            selected: None,
            empty: line.to_string(),
            fold_column: true,
            detail_column: 6,
            margin: 2,
            hint: sdk::HINT.iter().map(|h| (*h).to_string()).collect(),
            notes: vec![sdk::NOTE.to_string()],
        };
        List {
            rows: Vec::new(),
            hint: tree.hint_text(),
            content: tree.content(w.max(20)),
        }
    }

    /// The width the list was last DRAWN at - the pane's own column, which is the sidebar's width
    /// away from the frame's. A key and the picture it moves are one list, not two renderings.
    pub(crate) fn picker_width(&self) -> usize {
        let (w, _) = self.picker_size.get();
        if w > 0 { w } else { self.cfg.width.max(20) }
    }

    /// The height the list was last DRAWN at - the pane's own rectangle, which is the height the
    /// layer is handed. The keys ask about the same one: a key that asked about another height
    /// would send the guest a different input and re-run it on every press.
    pub(crate) fn picker_height(&self) -> usize {
        let (_, h) = self.picker_size.get();
        if h > 0 { h } else { self.screen_rows.max(1) }
    }

    /// The row under the cursor, from whichever list is drawn (`picker_rows`).
    pub(crate) fn picker_row(&self) -> Option<Listed> {
        let rows = self.picker_rows();
        if rows.is_empty() {
            return None;
        }
        rows.get(self.picker_sel.min(rows.len() - 1)).cloned()
    }

    /// How a row of the drawn list stands - `Some(Fold::Open)`/`Closed` for a row that folds,
    /// `None` for one that does not. Read by [`App::perform`] so a fold flips what the screen says
    /// rather than what the map happens to hold.
    fn drawn_open(&self, id: &str) -> Option<Fold> {
        self.picker_rows()
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.open)
    }

    /// Open or close a row that folds - one door for Enter, the arrows and a click, so a fold is
    /// one act however it was asked for. The state travels back to the layer in the pane's input,
    /// which is where a fold lives: a layer remembers nothing, and the head keeps no tree.
    pub(crate) fn set_row_fold(&mut self, id: &str, open: bool) {
        self.picker_folds.insert(id.to_string(), open);
    }
}

/// What the session list's filter keeps. With no query every row is kept.
#[derive(Default)]
struct Hits {
    live: Vec<bool>,
    archived: Vec<bool>,
    query: Query,
}

impl Hits {
    fn fleet(&self, f: &letibot_sessionlog::FleetRow) -> bool {
        if self.query.is_empty() {
            return true;
        }
        // A fleet row is kept only on a real containment: the letters-in-order rung is not a
        // reason to draw another box's row.
        self.query
            .best(&[fleet_name(f).as_str(), f.id.as_str()])
            .is_some_and(|t| t < SUBSEQUENCE)
    }
}

/// Milliseconds between two readings of the other daemons.
const FLEET_REFRESH_MS: u64 = 5_000;

/// A fleet row's name, facts and faint line. The feed carries these words so the plugin draws
/// the head's sentences and cannot differ.
fn fleet_name(f: &letibot_sessionlog::FleetRow) -> String {
    if f.title.is_empty() {
        sdk::short_id(&f.id)
    } else {
        f.title.clone()
    }
}

fn fleet_facts(f: &letibot_sessionlog::FleetRow) -> String {
    let mut facts = vec![f.state.word()];
    if let Some(p) = &f.placement {
        facts.push(p.clone());
    }
    if !f.model.is_empty() {
        facts.push(f.model.clone());
    }
    facts.join(" · ")
}

fn fleet_under(f: &letibot_sessionlog::FleetRow, home: &str) -> String {
    let ws = match f.workspace.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => f.workspace.clone(),
    };
    format!("{}  {ws}", f.id)
}

/// The tree block a sessions view answers with, and its empty sentence. A row's faint identity line
/// is drawn only under the cursor's row.
fn tree_of(
    view: &pv::View,
    folds: &BTreeMap<String, bool>,
    cursor: usize,
) -> Option<(Vec<TreeRow>, String)> {
    let tree = view.panels.iter().find_map(|p| {
        p.shown().iter().find_map(|b| match b {
            pv::Block::Tree(t) => Some(t),
            _ => None,
        })
    })?;
    let walked: Vec<(usize, &pv::Row)> = pv::rows_deep(&tree.rows);
    // rano's cursor is `selected.min(stops - 1)`, and the head's is clamped the same way: a row
    // folded or removed under the cursor can leave it past the end of the list.
    let stops = walked.iter().filter(|(_, r)| !r.id().is_empty()).count();
    let at = cursor.min(stops.saturating_sub(1));
    let mut rows = Vec::new();
    let mut stop = 0;
    for (base, row) in walked {
        let id = row.id().to_string();
        let picked = !id.is_empty() && stop == at;
        if !id.is_empty() {
            stop += 1;
        }
        // The host's fold state wins over the plugin's, which is what makes a fold instant: the
        // press changes this map and the next draw, and the layer remembers nothing. Three rows it
        // does not reach: a leaf, a `fixed` group, and one the map was never asked about.
        let open = match (row.open, folds.get(&id)) {
            (Some(pv::Fold::Fixed), _) => Some(Fold::Fixed),
            (Some(_), Some(true)) => Some(Fold::Open),
            (Some(_), Some(false)) => Some(Fold::Closed),
            (Some(f), None) => Some(fold_of(f)),
            (None, _) => None,
        };
        rows.push(TreeRow {
            id: (!id.is_empty()).then(|| id.clone()),
            depth: drawn_depth(base, row),
            number: row.number,
            open,
            role: row.role.map(|r| crate::ui::severity::role(Some(r))),
            cells: row.cells.iter().map(cell_of).collect(),
            facts: row.facts.iter().map(cell_of).collect(),
            // A group's line explains itself always, and there are four of those. A session's faint
            // line is its identity, drawn for the cursor's row alone: an id and a path under every row
            // doubled the list for facts read one row at a time. A group folds and takes no number.
            detail: if picked || (row.open.is_some() && row.number.is_none()) {
                row.under.clone()
            } else {
                Vec::new()
            },
            detail_column: None,
            actions: row
                .actions
                .iter()
                .filter_map(|a| {
                    a.letter()
                        .map(|c| TreeAction::new(c.to_string(), a.label.clone()))
                })
                .chain(row.enter.as_ref().and_then(|a| enter_action(a, open)))
                .collect(),
            children: Vec::new(),
        });
    }
    Some((rows, tree.empty.clone()))
}

/// Room for a row's facts. rano draws the right-hand column only when both halves fit and otherwise
/// draws the left alone (`rano::agent::pane::split_row`) - so a long title silently cost a row its
/// age, the fact the row is read for. The name gives way instead.
fn fit_facts(rows: &mut [TreeRow], w: usize) {
    // Cutting one row can leave another's arithmetic alone, so the measurement is taken again after
    // the cuts; two rounds is the common case, and four is the bound a frame will pay.
    for _ in 0..4 {
        let left = left_widths(rows);
        let mut cut = false;
        for (i, row) in rows.iter_mut().enumerate() {
            let Some(&lw) = left.get(i) else {
                continue;
            };
            let facts = facts_width(&row.facts);
            if facts == 0 {
                continue;
            }
            let over = (lw + facts + 2).saturating_sub(w);
            if over > 0 {
                cut |= shorten(&mut row.cells, over);
            }
        }
        if !cut {
            return;
        }
    }
}

/// The width the left half is MEASURED at - wider than any pane, so a name longer than the screen is
/// measured whole instead of being reported as the screen's width.
const PROBE_W: usize = 4096;

/// What rano draws on the left of each row, measured by rano: the same rows with no facts and no
/// detail line. The indent, the cursor mark, the fold column and the number field are rano's
/// arithmetic, and a second copy of it here would be a second opinion about where a name starts.
fn left_widths(rows: &[TreeRow]) -> Vec<usize> {
    let probe = TreeList {
        title: String::new(),
        rows: rows
            .iter()
            .map(|r| TreeRow {
                facts: Vec::new(),
                detail: Vec::new(),
                ..r.clone()
            })
            .collect(),
        selected: None,
        empty: String::new(),
        fold_column: true,
        detail_column: 0,
        margin: 0,
        hint: Vec::new(),
        notes: Vec::new(),
    };
    probe
        .content(PROBE_W)
        .lines
        .iter()
        .map(|l| l.width())
        .collect()
}

/// The columns a row's facts take, their ` · ` separators included.
fn facts_width(facts: &[TreeCell]) -> usize {
    let text: usize = facts.iter().map(|c| visible_width(&c.text)).sum();
    text + 2 * facts.len().saturating_sub(1)
}

/// Cut `over` columns out of a row's widest cells, so the facts keep their room. `false` when there
/// was nothing left to cut - which is how a row with no name stops the loop.
fn shorten(cells: &mut [TreeCell], over: usize) -> bool {
    let mut left = over;
    let mut cut = false;
    while left > 0 {
        let widest = cells
            .iter()
            .enumerate()
            .map(|(i, c)| (i, visible_width(&c.text)))
            .max_by_key(|&(_, width)| width);
        let Some((i, width)) = widest.filter(|&(_, width)| width > 0) else {
            break;
        };
        let take = left.min(width);
        let cut_text = trim_to(&cells[i].text, width - take);
        cells[i].text = cut_text;
        left -= take;
        cut = true;
    }
    cut
}

/// The column a row is drawn at. A row with children is NESTED and its depth is the walk's own; a
/// row without is a flat list's, and says its depth itself. One rule for the drawing and the keys,
/// so a `→` walks where the eye already reads the indent.
fn drawn_depth(base: usize, row: &pv::Row) -> usize {
    if row.children.is_empty() {
        row.depth
    } else {
        base
    }
}

/// The Enter action a row carries, in the words the head's own list uses - so a plugin's list and
/// the head's read alike.
fn enter_action(act: &RowAct, open: Option<Fold>) -> Option<TreeAction> {
    let words = match act {
        RowAct::Switch { .. } => "switches",
        RowAct::Event { .. } => "acts on it",
        // A row asking for a queue verb draws no Enter key in this list - see `list_says`.
        RowAct::Verb { .. } => return None,
        RowAct::Fold { .. } => match open {
            Some(Fold::Open) => "folds it away",
            Some(Fold::Closed) => "unfolds it",
            Some(Fold::Fixed) | None => return None,
        },
    };
    Some(TreeAction::new("enter", words))
}

fn fold_of(f: pv::Fold) -> Fold {
    match f {
        pv::Fold::Open => Fold::Open,
        pv::Fold::Closed => Fold::Closed,
        pv::Fold::Fixed => Fold::Fixed,
    }
}

fn cell_of(c: &pv::Cell) -> TreeCell {
    match c.role {
        Some(r) => TreeCell::role(c.text.clone(), crate::ui::severity::role(Some(r))),
        None => TreeCell::new(c.text.clone()),
    }
}

/// The rows as the keys read them: the list's stops, in drawing order.
fn listed(view: &pv::View, app: &App) -> Vec<Listed> {
    let mut out = Vec::new();
    let Some(tree) = view.panels.iter().find_map(|p| {
        p.shown().iter().find_map(|b| match b {
            pv::Block::Tree(t) => Some(t),
            _ => None,
        })
    }) else {
        return out;
    };
    for (base, row) in pv::rows_deep(&tree.rows) {
        let id = row.id().to_string();
        if id.is_empty() {
            continue;
        }
        let open = match (row.open, app.picker_folds.get(&id)) {
            (Some(pv::Fold::Fixed), _) => Some(Fold::Fixed),
            (Some(_), Some(true)) => Some(Fold::Open),
            (Some(_), Some(false)) => Some(Fold::Closed),
            (Some(f), None) => Some(fold_of(f)),
            (None, _) => None,
        };
        out.push(Listed {
            depth: drawn_depth(base, row),
            session: app.sessions.iter().position(|s| s.session_id == id),
            number: row.number,
            enter: row.enter.clone(),
            open,
            id,
        });
    }
    out
}

/// The one `Loader` this binary uses, from `letibot-plugins-rano` - the daemon's and the bridge's
/// too: a compiled module is kept per process, so a workspace switch or a second session's stack
/// compiles nothing that has been compiled before. The type is a unit; there is nothing to build.
pub(crate) use letibot_plugins_rano::RanoLoader;

#[cfg(test)]
mod tests {
    // The engine's seam, for the one test that stands a refusing loader in: `RanoLoader` is the
    // only other `Loader` this crate names.
    use letibot_plugins::{Capability, Loader, Module};

    use super::*;

    /// An empty `XDG_CONFIG_HOME=` must resolve as the daemon does, to `~/.config/letibot`, not to a
    /// path relative to the cwd. Both scopes come from `letibot_plugins::paths`.
    #[test]
    fn an_empty_xdg_config_home_is_the_users_plugin_dir() {
        let _held = letibot_testenv::EnvGuard::lock();
        let home = std::env::temp_dir().join(format!(
            "letibot-head-xdg-{}-{}",
            std::process::id(),
            letibot_metrics::now_ms()
        ));
        std::fs::create_dir_all(&home).expect("a temp home");
        let before: Vec<(&str, Option<std::ffi::OsString>)> =
            ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "HOME"]
                .into_iter()
                .map(|k| (k, std::env::var_os(k)))
                .collect();
        // SAFETY: under the binary's one env lock, held above.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", "");
            std::env::set_var("XDG_DATA_HOME", "");
            std::env::set_var("HOME", &home);
        }
        let config = user_config_dir();
        let session = session_plugins_dir("s-1");
        for (key, value) in before {
            // SAFETY: as above, and restored before the assertions.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
        assert_eq!(config, Some(home.join(".config").join("letibot")));
        assert_eq!(
            session,
            Some(
                home.join(".local/share/letibot")
                    .join("sessions")
                    .join("s-1")
                    .join("plugins")
            )
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The built-in layer answers through rano's engine in this process: the same module the
    /// daemon carries, loaded by the same engine, asked by the head that draws it.
    #[test]
    fn the_builtin_sessions_layer_loads_and_answers_in_the_head() {
        let tmp =
            std::env::temp_dir().join(format!("letibot-head-sessions-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).expect("a temp dir");
        let host = Host::build("s-none", &tmp);
        assert!(
            host.stack.failures().is_empty(),
            "nothing failed to load: {:?}",
            host.stack.failures()
        );
        let layer = host
            .reader(HOOK, Feed::Sessions)
            .expect("the built-in sessions layer is found");
        assert_eq!(layer.id, "b-sessions");
        let input = Input {
            v: letibot_plugin::pane::V,
            feeds: [(
                "sessions".to_string(),
                json!({"sessions": [{"id": "s-1", "title": "one"}], "here": "s-1", "home": "/home/x"}),
            )]
            .into_iter()
            .collect(),
            ..Input::default()
        };
        let answered = host.ask(HOOK, "the session list", &input);
        assert_eq!(
            host.take_problem(),
            None,
            "the built-in answered, and nothing failed"
        );
        let view = answered.view.expect("the built-in answered");
        assert_eq!(view.title, "sessions in this daemon");
        assert_eq!(
            host.take_problem(),
            None,
            "every built-in installed, so there is nothing to say"
        );
    }

    /// The same list in Russian: the head hands its layer the words, and the rows the layer draws
    /// back say them - the group headers, the legends and a row's facts - with none of the
    /// migrated English left.
    #[test]
    fn the_builtin_sessions_layer_draws_the_heads_russian() {
        let tmp = std::env::temp_dir().join(format!("letibot-ru-sessions-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).expect("a temp dir");
        let host = Host::build("s-none", &tmp);
        crate::i18n::set_active(crate::i18n::Lang::Ru);
        let words = crate::i18n::prefixed("sessions.");
        let input = Input {
            v: letibot_plugin::pane::V,
            feeds: [(
                "sessions".to_string(),
                json!({
                    "sessions": [
                        {"id": "s-1", "title": "one", "live": false, "stored": 12,
                         "held": 2, "bucket": "own", "project": "/p/one",
                         "project_name": "one", "system": "shadows", "nags_paused": true},
                        {"id": "s-2", "title": "two", "live": true, "bucket": "older",
                         "project": "/p/two", "project_name": "two", "parent": null},
                        {"id": "s-3", "title": "gone", "bucket": "archived",
                         "project": "", "project_name": ""}
                    ],
                    "here": "s-1",
                    "home": "/home/x",
                    "words": words,
                }),
            )]
            .into_iter()
            .collect(),
            ..Input::default()
        };
        let answered = host.ask(HOOK, "the session list", &input);
        assert_eq!(host.take_problem(), None, "the built-in answered");
        let view = answered.view.expect("the built-in answered");
        let drawn = serde_json::to_string(&view).expect("the view is json");

        for said in [
            crate::i18n::t("sessions.legend.project"),
            crate::i18n::t("sessions.legend.system"),
            crate::i18n::t("sessions.legend.archived"),
            crate::i18n::t("sessions.fact.on_disk"),
            crate::i18n::t("sessions.fact.nags_paused"),
        ] {
            assert!(
                drawn.contains(said),
                "`{said}` is not in the list:\n{drawn}"
            );
        }
        assert!(
            drawn.contains(&crate::i18n::count("sessions.fact.rows", 12)),
            "a row's count is not in Russian:\n{drawn}"
        );
        // The legend map is a different set from these: its KEYS are the words the layer draws
        // (a gutter mark, `on disk`), so translating one without the other would break the lookup
        // that draws it. It stays English and is listed as not migrated.
        for gone in [
            "a workspace root, and every session that runs in it",
            "nags paused",
            "12 rows",
            "the sessions the harness runs for itself",
            "put out of sight",
        ] {
            assert!(!drawn.contains(gone), "`{gone}` is still there:\n{drawn}");
        }
        // The pane's own title is the head's, drawn from the catalog rather than from the layer.
        assert!(
            crate::i18n::t("sessions.title").contains("сеансы"),
            "the pane's title is not Russian"
        );
        crate::i18n::set_active(crate::i18n::Lang::En);
    }

    /// The built-in `todo` layer is installed and answers the head's command, which is the one a
    /// person actually types. `install` is under test as much as the module: the table is
    /// generated at build time, so a layer in the tree and not in the binary fails HERE, named.
    #[test]
    fn the_builtin_todo_layer_is_installed_and_answers_the_heads_command() {
        let tmp = std::env::temp_dir().join(format!("letibot-head-todo-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).expect("a temp dir");
        let host = Host::build("s-none", &tmp);
        assert!(
            host.stack.failures().is_empty(),
            "nothing failed to load: {:?}",
            host.stack.failures()
        );
        let layer = host
            .stack
            .layers()
            .iter()
            .find(|l| l.id == "b-todo")
            .expect("the built-in `todo` layer is in the stack");
        assert!(
            layer.manifest.hooks.iter().any(|h| h == "command_todo"),
            "and it declares the hook the head asks: {:?}",
            layer.manifest.hooks
        );
        assert_eq!(
            layer.manifest.actions,
            vec!["add_todo".to_string()],
            "the one act the head performs, declared where a reviewer reads it"
        );
        assert!(
            layer.manifest.capabilities.is_empty(),
            "it writes nothing itself — the head is what writes"
        );

        let resolved = host.command(
            "todo",
            &json!({"line": "title:\"x\" body:\"y\"", "feeds": {}}),
        );
        assert_eq!(
            resolved.by.as_deref(),
            Some("b-todo"),
            "the answer is this binary's own layer: {:?}",
            resolved.failures
        );
        assert_eq!(
            resolved
                .answer
                .as_ref()
                .and_then(|a| a.pointer("/act/args/content"))
                .and_then(Value::as_str),
            Some("x — y"),
            "and it parsed the line"
        );
        assert_eq!(
            resolved
                .answer
                .as_ref()
                .and_then(|a| a.pointer("/act/name"))
                .and_then(Value::as_str),
            Some("add_todo")
        );
        assert_eq!(host.take_problem(), None, "and nothing was owed a sentence");
    }

    /// A built-in that will not load is SAID, not silently skipped: the pane says no layer answered
    /// and the sentence names the layer, because a binary whose own layer is broken is a defect. A
    /// build cannot ship an empty table - the build script stops with one sentence.
    #[test]
    fn a_builtin_that_cannot_load_is_a_sentence_and_not_a_silence() {
        struct Refuses;
        impl Loader for Refuses {
            fn load(&self, wasm: &Path, _caps: &[Capability]) -> Result<Box<dyn Module>, String> {
                Err(format!("no engine here: {}", wasm.display()))
            }
        }
        let mut stack = Stack::discover(None, None, None, Arc::new(Refuses));
        let said =
            install(&mut stack, letibot_builtins::table().iter()).expect("a refusal is a sentence");
        assert!(said.contains("built-in plugin layer"), "{said}");
        assert!(said.contains("sessions"), "the layer is named: {said}");
        assert!(
            said.contains("answered by the head itself"),
            "and the fallback is named: {said}"
        );
        // And a stack whose built-ins DID install says nothing at all.
        let mut good = Stack::discover(None, None, None, Arc::new(RanoLoader));
        assert_eq!(install(&mut good, letibot_builtins::table().iter()), None);
    }

    /// A store that has held thousands of sessions hands the head's list a capped feed, and the
    /// built-in layers answer it inside the hook's fuel budget (they trapped past ~1000 rows).
    #[test]
    fn the_builtin_layers_draw_a_full_session_feed_inside_their_fuel() {
        use letibot_plugin::pane::SESSION_FEED_ROWS;
        let rows: Vec<Value> = (0..SESSION_FEED_ROWS)
            .map(|i| {
                json!({"id": format!("s-{i:04}-aaaaaaaa"), "title": format!("session number {i}"),
                       "slug": "x", "parent": null, "origin": "user", "live": i % 3 == 0,
                       "running": i % 7 == 0, "heads": i % 2, "items": 10, "stored": 10,
                       "model": "glm", "workspace": format!("/p/repo/worktrees/w{}", i % 40),
                       "waits_on": 0, "nags_paused": false, "moved_ms": 1_000 + i,
                       "project": "/p/repo", "project_name": "repo", "bucket": "recent",
                       "system": null, "repo": "/p/repo"})
            })
            .collect();
        let input = json!({"v": 1, "feeds": {"sessions": {"sessions": rows,
            "here": "s-0001-aaaaaaaa", "home": "/h", "now": 9_000_000}}});
        for (name, hook, needle) in [("irc", "pane_nicks", "nicks"), ("sessions", HOOK, "")] {
            let wasm = letibot_builtins::table()
                .iter()
                .find(|b| b.name == name)
                .expect("the layer is built in")
                .wasm;
            let module = RanoLoader
                .load_bytes(name, wasm, &[])
                .expect("the module loads");
            let answered = module
                .call(hook, &input.to_string())
                .unwrap_or_else(|why| panic!("{name} trapped: {why}"));
            assert!(
                answered.is_some_and(|a| a.contains(needle)),
                "{name} draws the pane"
            );
            assert!(
                module.fuel() < 45_000_000,
                "{name} burned {} of 50M",
                module.fuel()
            );
        }
    }
}
