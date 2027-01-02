//! The production door for plugin modules: one `Loader`, and one compiled module per distinct
//! module in the process, keyed by the SHA-256 of its bytes. This crate is the wasm engine behind
//! `letibot_plugins`' `Loader` seam, so that crate stays free of one.
//!
//! It is also where a host registers rano's PDF renderers ([`pdf`]), for the same reason: rano is
//! here, both the daemon and the head need it, and `letibot_transcript` cannot name it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use letibot_plugins::{Capability, HOOK_PREFIXES, Loader, Module};
use sha2::{Digest, Sha256};

pub mod pdf;

/// How many compiled modules this process keeps. A built-in is `include_bytes!`d and cannot change,
/// and a placed layer is recompiled only when its bytes move, so the count of distinct modules a
/// run holds is small; the cap is here so a rebuild loop cannot grow it without end.
const KEEP: usize = 64;

/// The one `Loader` production uses. A unit: what it saves is the process's, so a loader per host
/// is the intended use and no two of them can hold different modules.
#[derive(Default)]
pub struct RanoLoader;

impl RanoLoader {
    /// How many modules this process has compiled that were not already there - a miss, not an ask.
    /// A second host build has nothing to compile, and this is how a test says so.
    pub fn compiles() -> usize {
        COMPILES.load(Ordering::SeqCst)
    }

    /// The module these bytes are, compiled once for the whole process. `from` is what a refusal
    /// names: a layer's path, or a built-in's name, because a module from memory has no path.
    fn one(from: &From<'_>, bytes: &[u8]) -> Result<Arc<dyn Module>, String> {
        let sha = Sha256::digest(bytes).into();
        if let Some(hit) = cached(&sha) {
            return Ok(hit);
        }
        let plugin = rano::plugin::Plugin::from_bytes_hooks(
            bytes,
            from.display(),
            // A capability named in a manifest is a request; what rano grants an import is the
            // default set, because a layer with `exec:` or `http:` reaching the host's own I/O
            // would be a plugin doing its own work behind the gate's back.
            rano::plugin::Capabilities::default(),
            HOOK_PREFIXES,
        )
        .map_err(|why| from.refusal(&why))?;
        COMPILES.fetch_add(1, Ordering::SeqCst);
        #[cfg(test)]
        COMPILES_HERE.with(|n| n.set(n.get() + 1));
        let module: Arc<dyn Module> = Arc::new(RanoModule::new(plugin));
        Ok(remember(sha, module))
    }
}

/// Compile a workflow module: the plugin engine with the one export a workflow has. Not a
/// [`Loader`], because a workflow is no layer - `workflow_` is not a hook prefix, so a plugin
/// manifest that names it stays refused.
pub fn load_workflow(name: &str, bytes: &[u8]) -> Result<Box<dyn Module>, String> {
    let refused = |why: String| format!("workflow `{name}`: {why}");
    let plugin = rano::plugin::Plugin::from_bytes_hooks(
        bytes,
        PathBuf::from(format!("<workflow {name}>")),
        rano::plugin::Capabilities::default(),
        &["workflow_"],
    )
    .map_err(refused)?;
    if !plugin.has(WORKFLOW_HOOK) {
        return Err(refused(format!("it exports no `{WORKFLOW_HOOK}`")));
    }
    Ok(Box::new(RanoModule::new(plugin)))
}

/// The one export of a workflow module.
const WORKFLOW_HOOK: &str = "workflow_run";

/// How many modules this process has compiled. A `static` beside the cache because the cache is
/// one: two hosts in one process cannot hold two answers about the same bytes.
static COMPILES: AtomicUsize = AtomicUsize::new(0);

// The misses of this thread: tests run in parallel and fill the one cache, so a test counts its own.
#[cfg(test)]
thread_local! {
    static COMPILES_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn compiles_here() -> usize {
    COMPILES_HERE.with(|n| n.get())
}

impl Loader for RanoLoader {
    /// The bytes are read here and compiled from memory, so the hash that keys the cache is
    /// exactly the bytes that were compiled: a file rewritten between the two would otherwise
    /// answer as a module it is not.
    fn load(&self, wasm: &Path, _caps: &[Capability]) -> Result<Box<dyn Module>, String> {
        let bytes = std::fs::read(wasm).map_err(|e| format!("{}: {e}", wasm.display()))?;
        let module = RanoLoader::one(&From::Path(wasm), &bytes)?;
        Ok(Box::new(Shared(module)))
    }

    fn load_bytes(
        &self,
        name: &str,
        bytes: &[u8],
        _caps: &[Capability],
    ) -> Result<Box<dyn Module>, String> {
        let module = RanoLoader::one(&From::BuiltIn(name), bytes)?;
        Ok(Box::new(Shared(module)))
    }

    /// The same module, shared rather than boxed: a stack keeps an `Arc`, and one `Arc` several
    /// stacks share is what makes the second session's stack free.
    fn load_builtin(
        &self,
        name: &str,
        bytes: &[u8],
        _caps: &[Capability],
    ) -> Result<Arc<dyn Module>, String> {
        RanoLoader::one(&From::BuiltIn(name), bytes)
    }
}

/// What a module came from - read for the sentence a refusal carries, never for the compile.
enum From<'a> {
    Path(&'a Path),
    BuiltIn(&'a str),
}

impl From<'_> {
    /// The path rano keeps on the module: a built-in has none, so it gets one placeholder,
    /// spelled here for the daemon and the head.
    fn display(&self) -> PathBuf {
        match self {
            From::Path(path) => (*path).to_path_buf(),
            From::BuiltIn(name) => PathBuf::from(format!("<built-in {name}>")),
        }
    }

    fn refusal(&self, why: &str) -> String {
        match self {
            From::Path(path) => format!("{}: {why}", path.display()),
            From::BuiltIn(name) => format!("built-in `{name}`: {why}"),
        }
    }
}

/// The process's module cache, by content hash: one `Engine`'s modules, shared by every host.
type Cache = Mutex<BTreeMap<[u8; 32], Arc<dyn Module>>>;

/// The compiled modules this process holds, by the SHA-256 of their bytes. A rebuild leaves its old
/// module here until the cap needs the room - and dropping the entry frees nothing while a stack
/// still holds the `Arc`, which is why eviction is safe in either order.
static COMPILED: OnceLock<Cache> = OnceLock::new();

fn cache() -> &'static Cache {
    COMPILED.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn cached(sha: &[u8; 32]) -> Option<Arc<dyn Module>> {
    cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(sha)
        .cloned()
}

/// Keep a compiled module unless another thread compiled these bytes first, so two hosts opening at
/// once wait for one compile without serialising other modules behind it. A `BTreeMap` because hash
/// keys have no order worth keeping: the cap counts distinct modules and eviction picks by hash.
fn remember(sha: [u8; 32], module: Arc<dyn Module>) -> Arc<dyn Module> {
    let mut held = cache().lock().unwrap_or_else(|e| e.into_inner());
    let mine = held.entry(sha).or_insert_with(|| module.clone()).clone();
    while held.len() > KEEP {
        let Some(any) = held.keys().next().copied() else {
            break;
        };
        held.remove(&any);
    }
    mine
}

/// A `Module` behind an `Arc`, handed back as the `Box` a `Loader::load` answers with.
struct Shared(Arc<dyn Module>);

impl Module for Shared {
    fn hooks(&self) -> Vec<String> {
        self.0.hooks()
    }

    fn call(&self, hook: &str, input: &str) -> Result<Option<String>, String> {
        self.0.call(hook, input)
    }

    fn fuel(&self) -> u64 {
        self.0.fuel()
    }

    fn budget(&self) -> Option<u64> {
        self.0.budget()
    }
}

/// A module, as the stack sees it. The `Plugin` this wraps is `Send + Sync`, which is what lets one
/// `Arc` be shared by a session's stack, the gate's shadow and every pane render.
struct RanoModule {
    plugin: rano::plugin::Plugin,
    /// Held across a call and the read of its fuel: rano keeps one `last_fuel` per plugin, and
    /// another thread's call on the shared module would overwrite it in between.
    calling: Mutex<()>,
}

thread_local! {
    /// The fuel of this thread's last call, by module address, so `fuel` answers for the caller.
    static FUEL: std::cell::RefCell<BTreeMap<usize, u64>> = const {
        std::cell::RefCell::new(BTreeMap::new())
    };
}

impl Module for RanoModule {
    fn hooks(&self) -> Vec<String> {
        self.plugin.hooks().to_vec()
    }

    fn call(&self, hook: &str, input: &str) -> Result<Option<String>, String> {
        // `Ok(None)` is rano's *unchanged* - the layer passed. Anything else is an `Err` the stack
        // records against the layer and answers from below.
        let _one = self.calling.lock().unwrap_or_else(|e| e.into_inner());
        let answer = self.plugin.call(hook, input);
        let burnt = self.burnt();
        FUEL.with(|f| f.borrow_mut().insert(self as *const Self as usize, burnt));
        answer
    }

    fn fuel(&self) -> u64 {
        FUEL.with(|f| {
            f.borrow()
                .get(&(self as *const Self as usize))
                .copied()
                .unwrap_or(0)
        })
    }

    /// rano's own budget, per call. A hook that burns all of it is the one failure this host can
    /// name as *too much to chew* rather than as *it trapped*: the engine's error text is the same
    /// for both.
    fn budget(&self) -> Option<u64> {
        Some(rano::plugin::HOOK_FUEL)
    }
}

impl RanoModule {
    /// The one wrapper every loaded plugin goes through. rano stands a hook down for good after
    /// three wall-clock-slow calls, and on a loaded box that silences a healthy layer with no
    /// error and poisons the cache-shared module for every later session and test in the process.
    /// Fuel (`HOOK_FUEL`) bounds a runaway guest, and a trap or out-of-fuel is a per-call failure
    /// the stack records; no wall-clock stand-down exists here.
    fn new(mut plugin: rano::plugin::Plugin) -> RanoModule {
        plugin.set_slow_call(std::time::Duration::MAX);
        RanoModule {
            plugin,
            calling: Mutex::new(()),
        }
    }

    /// What the call just made burned, as rano reports it: fuel CONSUMED, and this call's own.
    ///
    /// `Plugin::last_fuel` is *HOOK_FUEL minus what the store had left, so an out-of-fuel hook reads
    /// as the whole budget* (rano `src/plugin.rs`) - wasmtime's `get_fuel` being what the store has
    /// left - and `call_bytes` stores zero before anything else: *A call that never ran a guest must
    /// not report the previous call's fuel as its own.* So a call refused before its guest ran reads
    /// zero however much the one before it burned, and the stack's *spent* verdict (the fuel at the
    /// budget) is always this call's own doing - a layer that runs out in five milliseconds really
    /// did, which is what the operator's queue pane did on 2026-11-30.
    fn burnt(&self) -> u64 {
        self.plugin.last_fuel()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `compiles` is a MISS count, so a test cannot assume a cold process cache: it asserts what
    /// the second build adds, which is the claim, whichever test filled the cache first. It counts
    /// this thread's misses only, since another test may be compiling meanwhile.
    #[test]
    fn a_second_host_build_compiles_no_builtin() {
        let mut stack_a = letibot_plugins::Stack::discover(None, None, None, Arc::new(RanoLoader));
        let failed = letibot_builtins::install(&mut stack_a);
        assert!(failed.is_empty(), "every built-in loads: {failed:?}");
        let layers = stack_a.layers().len();
        assert!(layers > 1, "the binary carries its layers: {layers}");

        // A second host, its own stack and its own loader: the same process, and so the same
        // compiled modules.
        let before = compiles_here();
        let mut stack_b = letibot_plugins::Stack::discover(None, None, None, Arc::new(RanoLoader));
        let failed = letibot_builtins::install(&mut stack_b);
        assert!(failed.is_empty(), "every built-in loads: {failed:?}");
        assert_eq!(
            compiles_here() - before,
            0,
            "the second host build found every module compiled"
        );
        assert_eq!(layers, stack_b.layers().len(), "the same stack, twice");
    }

    /// The bytes are the key, so a layer rewritten to bytes this process already compiled is that
    /// module - the second name is one more stack, not one more compile.
    #[test]
    fn the_bytes_are_the_key_and_not_the_name() {
        let wasm = builtin("todo");
        let one = RanoLoader.load_builtin("a", wasm, &[]).expect("compiles");
        let compiled = compiles_here();
        let same = RanoLoader.load_builtin("b", wasm, &[]).expect("a hit");
        assert_eq!(
            compiles_here(),
            compiled,
            "the second name compiled nothing"
        );
        assert!(
            Arc::ptr_eq(&one, &same),
            "the second name holds the same module"
        );
    }

    /// One module is shared by every host in the process, so the fuel a caller reads is its own
    /// call's, whatever another thread called on the same module in between.
    #[test]
    fn the_fuel_read_is_the_callers_own_call() {
        let module = RanoLoader
            .load_builtin("todo", builtin("todo"), &[])
            .expect("compiles");
        let _ = module.call("command_todo", "{}");
        let mine = module.fuel();
        assert!(mine > 0, "the guest ran");
        let other = Arc::clone(&module);
        std::thread::spawn(move || {
            let _ = other.call("pane_not_exported", "{}");
            assert_eq!(other.fuel(), 0, "a hook it does not export burns nothing");
        })
        .join()
        .expect("the other caller");
        assert_eq!(
            module.fuel(),
            mine,
            "another thread's call is not this caller's fuel"
        );
    }

    /// A hook a slow call stood down in one module must keep answering in every later one: rano
    /// keys its stand-down by the module's path in a process-wide table, and the cache hands every
    /// host the same module. The threshold is set to zero before wrapping - rano's own seam for
    /// making every call slow without a sleep - and the wrapper must refuse the stand-down anyway.
    #[test]
    fn a_slow_call_in_one_session_does_not_stand_a_hook_down_for_the_next() {
        let wasm = builtin("compact");
        let hook = "compact_summary";
        let mut plugin = rano::plugin::Plugin::from_bytes_hooks(
            wasm,
            From::BuiltIn("compact").display(),
            rano::plugin::Capabilities::default(),
            HOOK_PREFIXES,
        )
        .expect("the built-in compiles");
        plugin.set_slow_call(std::time::Duration::ZERO);
        let first = RanoModule::new(plugin);
        for _ in 0..rano::plugin::SLOW_CALLS_BEFORE_DISABLE {
            let answered = first.call(hook, "{}").expect("the hook runs");
            assert!(
                answered.is_some(),
                "a call that only looks slow on a loaded box must still answer"
            );
        }
        // A later session or test loading the same bytes, through the loader's process cache.
        let later = RanoLoader.load_bytes("compact", wasm, &[]).expect("loads");
        let answered = later.call(hook, "{}").expect("the hook runs");
        assert!(
            answered.is_some(),
            "a stand-down in one module must not silence the next"
        );
    }

    /// A module that is not wasm is refused by name, with the source in the sentence.
    #[test]
    fn a_refusal_names_what_the_bytes_came_from() {
        let before = compiles_here();
        let Err(why) = RanoLoader.load_bytes("nonsense", b"not a module", &[]) else {
            panic!("a file that is not a module must be refused");
        };
        assert!(why.starts_with("built-in `nonsense`:"), "{why}");
        assert_eq!(compiles_here(), before, "a failure is not kept");
    }

    /// A plugin is not a workflow: the module has to export the one function a run calls.
    #[test]
    fn a_plugin_is_refused_as_a_workflow() {
        let Err(why) = load_workflow("todo", builtin("todo")) else {
            panic!("a plugin layer must not load as a workflow");
        };
        assert!(why.contains("workflow_run"), "{why}");
    }

    fn builtin(name: &str) -> &'static [u8] {
        let found = letibot_builtins::table()
            .iter()
            .find(|b| b.name == name)
            .expect("the built-in the test asks for");
        found.wasm
    }
}
