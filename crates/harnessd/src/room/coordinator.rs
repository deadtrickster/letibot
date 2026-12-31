//! The coordinator: a whole `harnessd` whose only job is the room - its own socket, no project, no
//! session store. Lease, then bind, then refuse if no model can arbitrate: a room nobody arbitrates
//! is a queue that freezes, and `docs/room.md` holds the argument.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use letibot_room::lease::{Acquired, CoordinatorLease};
use letibot_room::{Room, Server};

use crate::config::{Config, Seat};

/// How often the tie-breaker looks for a question it has not prompted yet. The sweep is five
/// seconds and a question is only born from an abandonment, so two seconds is prompt.
pub const TIE_BREAKER_EVERY_MS: u64 = 2_000;

/// Turn `cfg` into the coordinator's own configuration, or refuse with the reason.
/// Called from `cli::run` the moment `--room` is seen, and before anything is bound, opened or
/// loaded: a coordinator with no model must not spend a vocabulary load to find out.
pub fn configure(cfg: &mut Config) -> Result<(), String> {
    cfg.room = true;
    // No session store, and it is the whole point. `sessions.db` is the operator's and shared by
    // every daemon, and this one has no business in it; the room's own queues live in a file
    // beside the socket (`super::items_path`), not in a session store.
    cfg.store = None;
    // One session, derived from the box, so `letibot --session host` always reaches the agent
    // that arbitrates this machine.
    cfg.session_id = super::session_id();
    cfg.title = "the room".to_string();
    // Two sockets, and they are not the same one. `room-<host key>.sock` is the ROOM's, which
    // every session connects to; the daemon needs its own for a head to attach to the arbiter's
    // session. One path for both would have the room's bind take the daemon's socket away.
    let room_socket = super::socket_path().ok_or_else(|| {
        "a room coordinator needs somewhere to put its socket, and this box has neither \
         $XDG_DATA_HOME nor $HOME — set LETIBOT_ROOM_SOCKET to name one"
            .to_string()
    })?;
    // The directory the socket goes in, before anything binds there: the data dir while
    // `room-<host key>.sock` fits in `sun_path`, else the short one `letibot_room::room_dir` picks
    // (0700, the user's own - refused by name otherwise, with the path and the cap in the words).
    if let Some(dir) = room_socket.parent() {
        letibot_room::ensure_room_dir(dir)?;
    }
    // Before anything is bound or loaded: a start by hand while activation holds the socket is
    // refused, and an activated start takes the manager's listener now.
    super::activation::admit(&room_socket)?;
    let named = room_socket
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "room.sock".to_string());
    cfg.socket = room_socket.with_file_name(format!("daemon-{named}"));
    // A workspace of its own, and a directory that exists. A session whose workspace is
    // missing publishes `workspace_gone` on every wake - the coordinator's first and only sentence.
    let data = cfg
        .socket
        .parent()
        .map(|p| p.join("room-workspace"))
        .ok_or_else(|| "the room's socket has no parent directory".to_string())?;
    std::fs::create_dir_all(&data)
        .map_err(|e| format!("creating the room's workspace {}: {e}", data.display()))?;
    cfg.workspace = data;
    // The seat that opens with nobody attached - `orchestrator` has no gated tool - and the
    // seat that decides whether the arbiter can rule at all: `resolve_role` keeps ONLY the tools a
    // role names, so `room` must be named in `roles::m1_orchestrator`, not merely registered.
    cfg.seat = Seat::Orchestrator;
    // Its own point, not the project default: the coordinator has no store, so no mode row reaches
    // it, and the default's oracle is a thing a box may not have - a room that refuses to open is a
    // room no message crosses. `always-ask` is the point it always ran at, and it needs no oracle.
    cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
    // And this daemon's own session joins its own room, so the arbiter does not hold a `NoRoom`
    // tool and hear the refusal one layer too late. Set HERE rather than inherited, so a fixture
    // calling `configure` measures the coordinator and not the constructor.
    cfg.room_link = true;
    // And it is the one daemon that may NOT restart the room: the pane's restart control asks a
    // SUPERVISOR, and this process draws the pane a restart would kill.
    cfg.restart_room = false;
    // No bash, no queue, no project.
    cfg.allow_bash = false;
    cfg.serve_queues = false;
    // And it does not idle out. A folder's daemon can exit because the next `leticode` resumes
    // it from the store; a coordinator has no session store, so an idle exit would be a room that
    // silently emptied overnight and every session's `room` tool would find no socket.
    cfg.idle_exit_after = None;
    // The model: `--model`, else `providers.toml`, else `[room] tie_breaker`, else deepseek.
    // Read here, not from `cfg.leticode`: a coordinator is configured before the levels load,
    // and its workspace is the room's, so only the user's file has a say.
    if cfg.provider.is_none() && cfg.model.is_empty() {
        let model = tie_breaker(&cfg.workspace);
        crate::cli::apply_main_model(cfg, &model, None);
    }
    // And it must be reachable - a room whose arbiter cannot answer freezes items nobody will
    // ever rule on, which is worse than no room. Asked of `provider/model` and not of `cfg.model`
    // a metered session's `cfg.model` is the local vocabulary alias, not the provider's.
    if let Some(p) = cfg.provider.as_ref() {
        let model = p
            .model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .or_else(|| {
                letibot_provider::registry::lookup(&p.name, cfg.providers_file.as_deref())
                    .ok()
                    .map(|pr| pr.fallback_model.to_string())
            })
            .unwrap_or_default();
        let named = format!("{}/{model}", p.name);
        if let Some(why) = crate::cli::unreachable_provider(&named) {
            return Err(format!(
                "the room's coordinator has no model to arbitrate with: {why}\n\
                 A room nobody arbitrates is a queue whose items freeze for ever, so this daemon \
                 will not start. Give it one with `--model PROVIDER/MODEL` (the default is \
                 `{DEEPSEEK}`), or put a key for it where `providers.toml` says."
            ));
        }
    }
    Ok(())
}

/// The placement service's lines, said in the host room: a requester's as an fyi to its seat,
/// the operator's as a blocker.
struct RoomTell {
    server: Server,
}

impl crate::placement_service::Tell for RoomTell {
    fn tell(&self, to: &str, line: &str) {
        eprintln!("harnessd: placement -> {to}: {line}");
        if to == crate::placement_service::watch::OPERATOR {
            let _ = self
                .server
                .say_system_blocker("placement", "placement", line);
        } else {
            let _ = self
                .server
                .say_system_to("placement", "placement", to, line);
        }
    }
}

/// The default model of the tie-breaker - deepseek, as the operator asked, and what a box with no
/// `[room] tie_breaker` in `~/.config/letibot/leticode.toml` gets.
pub const DEEPSEEK: &str = "deepseek/deepseek-flash";

/// The model the room's arbiter answers on: `[room] tie_breaker` from the user's `leticode.toml`,
/// a project's file over it when started in one, else [`DEEPSEEK`]. A file that will not parse is
/// said and the default stands: refusing to start over a typo would freeze the room.
fn tie_breaker(workspace: &std::path::Path) -> String {
    let loaded_user = crate::leticode_config::load_user_keeping_last_good();
    for w in &loaded_user.warnings {
        eprintln!("  {w}");
    }
    let user = loaded_user.config;
    let cfg = match crate::leticode_config::LeticodeConfig::discover(workspace) {
        // The user file is one file, not two: a workspace under `~/.config/letibot` would
        // otherwise read the box's own level again and call it the project's.
        Some(path) if Some(&path) != user.path.as_ref() => {
            let loaded = crate::leticode_config::LeticodeConfig::load_keeping_last_good(
                &path,
                crate::leticode_config::Level::Project,
            );
            for w in &loaded.warnings {
                eprintln!("  {w}");
            }
            user.overridden_by(&loaded.config)
        }
        _ => user,
    };
    cfg.room.tie_breaker.unwrap_or_else(|| DEEPSEEK.to_string())
}

/// A running coordinator, as `cli::run` holds it. Dropping it stops the socket and gives the
/// lease back, so an orderly stop leaves nothing for the next coordinator to take over.
pub struct Coordinator {
    server: Server,
    lease: CoordinatorLease,
    socket: PathBuf,
    stop: Arc<std::sync::atomic::AtomicBool>,
    tie_breaker: Option<std::thread::JoinHandle<()>>,
    /// The placement service on the box socket. `None` is said once: a bridge then starts
    /// sessions as it always did.
    placement: Option<crate::placement_service::Service>,
}

impl Coordinator {
    /// Take the lease, bind the socket, and start the tie-breaker's watch. `bell` is the
    /// daemon's - `registry.bell.ring_wake` - and it is what turns *there is a question* into a
    /// turn of the coordinator's own session. `warn` is the daemon's other door, `registry`'s, and
    /// it is how a box cut off its LAN reaches a session rather than only the room's chat pane.
    /// `lan` is whether this coordinator owns the box's place on the LAN: only `cli::run`'s does.
    pub fn start(
        session: &str,
        bell: Arc<dyn Fn(&str) + Send + Sync>,
        warn: Option<super::peering::Warn>,
        lan: super::peering::Lan,
    ) -> Result<Coordinator, String> {
        let socket = super::socket_path().ok_or_else(|| "no room socket path".to_string())?;
        let lease_path = super::lease_path().ok_or_else(|| "no room lease path".to_string())?;
        let lease = CoordinatorLease::new(lease_path);
        // The lease first, so a second coordinator is refused before it binds anything.
        let listener = super::activation::taken();
        let mut said = false;
        loop {
            match lease.acquire(letibot_room::server::now_ms()) {
                Ok(Acquired::Fresh) => break,
                Ok(Acquired::TookOver { from, why }) => {
                    eprintln!("harnessd: took the room's lease from {} — {why}", from);
                    break;
                }
                Err(held) if listener.is_none() => return Err(held.sentence()),
                // Activated: exiting would have the manager start this again at once. Wait,
                // and serve when the holder stops or its lease goes stale.
                Err(held) => {
                    if !said {
                        eprintln!("harnessd: {} Waiting for it.", held.sentence());
                        said = true;
                    }
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
            }
        }
        let served = match listener {
            Some(l) => Server::with_listener(
                l,
                &socket,
                Room::new(),
                letibot_room::server::DEFAULT_SWEEP_EVERY_MS,
            ),
            None => Server::serve(&socket, Room::new()),
        };
        let server = served.map_err(|e| {
            let _ = lease.release();
            format!("binding the room's socket at {}: {e}", socket.display())
        })?;
        if let Some(chat) = super::chat_path() {
            server.with_chat_store(&chat);
        }
        if let Some(items) = super::items_path() {
            server.with_item_store(&items);
        }
        server.with_arbiter(session).with_lease(lease.clone());
        // Peering, when the operator wrote a cookie for it and this coordinator is the box's own:
        // a box without one is a coordinator that goes on being exactly what it was, and a fixture
        // is not on the LAN whatever the cookie says. Both answer `None` without a word.
        super::peering::start(&server, warn, lan);
        // Who owns which box's hardware and long-running services. The one fact about a machine the
        // live roster cannot answer — the seat that owns a box's GPUs usually runs on another box —
        // and the room reads no config of its own, so the file that already describes the boxes
        // hands it in here: this box from `[local]`, every other from its `[host.X]` table.
        let hosts = letibot_tools::remote::Hosts::load();
        let here = server.seat_host();
        server.with_box_owners(hosts.owners(&here).into_iter().map(|row| {
            letibot_room::wire::BoxOwner {
                host: row.host,
                owner: row.owner,
                owns: row.owns,
            }
        }));
        // How long a gone session's ask may stand before the operator is asked to restart it. Read
        // from the box's environment, so a test can make the grace seconds while the shipped box
        // runs five minutes with no config file to keep in step with the constant.
        if let Some(ms) = super::ask_grace_ms() {
            server.with_ask_grace(ms);
        }
        eprintln!("harnessd: {}", server.identity());

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tie_breaker = spawn_tie_breaker(&server, session, &bell, &stop);
        spawn_state_note(&server, session, &stop);
        let placement = match crate::placement_service::Service::start_for_box(Box::new(RoomTell {
            server: server.clone(),
        })) {
            Ok(p) => {
                eprintln!("harnessd: placement service on {}", p.path().display());
                if let Some(peer) = server.peer() {
                    p.peered(peer);
                }
                Some(p)
            }
            Err(why) => {
                eprintln!("harnessd: no placement service here: {why}");
                None
            }
        };
        Ok(Coordinator {
            server,
            lease,
            socket,
            stop,
            tie_breaker,
            placement,
        })
    }

    pub fn server(&self) -> &Server {
        &self.server
    }

    /// The flag that ends this coordinator's own threads - the tie-breaker's, and the tag
    /// agents' upkeep beside it. Handed out rather than duplicated, so a daemon that started a
    /// thread on the coordinator's behalf stops it with the coordinator.
    pub fn stop_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.stop)
    }

    pub fn socket(&self) -> &std::path::Path {
        &self.socket
    }

    pub fn placement(&self) -> Option<&crate::placement_service::Service> {
        self.placement.as_ref()
    }
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        self.server.stop();
        let _ = self.lease.release();
        let note = super::activation::state_path(&self.socket);
        if letibot_activation::state::State::read(&note)
            .is_some_and(|s| s.pid == std::process::id())
        {
            let _ = std::fs::remove_file(&note);
        }
        if let Some(h) = self.tie_breaker.take() {
            // Not joined: the thread's next act is to look at the flag and leave, and a daemon's
            // shutdown must not wait on a two-second sleep.
            let _ = h;
        }
    }
}

/// Keep `room-<host key>.state` true for `letibot rooms status`: pid, binary and the sessions
/// connected now, the coordinator's own session left out. Removed on an orderly stop.
fn spawn_state_note(server: &Server, me: &str, stop: &Arc<std::sync::atomic::AtomicBool>) {
    let path = super::activation::state_path(server.path());
    let (server, me, stop) = (server.clone(), me.to_string(), Arc::clone(stop));
    let _ = std::thread::Builder::new()
        .name("room-state".into())
        .spawn(move || {
            let note = letibot_activation::state::State::this_process();
            let mut last = None;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                let mut names = server.connected();
                names.retain(|n| *n != me);
                if last != Some(names.len()) {
                    let _ = super::activation::write_state(&path, &note, names.len());
                    last = Some(names.len());
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            if letibot_activation::state::State::read(&path).is_some_and(|s| s.pid == note.pid) {
                let _ = std::fs::remove_file(&path);
            }
        });
}

fn spawn_tie_breaker(
    server: &Server,
    session: &str,
    bell: &Arc<dyn Fn(&str) + Send + Sync>,
    stop: &Arc<std::sync::atomic::AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    let server = server.clone();
    let session = session.to_string();
    let bell = Arc::clone(bell);
    let stop = Arc::clone(stop);
    std::thread::Builder::new()
        .name("room-tie-breaker".into())
        .spawn(move || {
            let mut asked: BTreeSet<u64> = BTreeSet::new();
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(TIE_BREAKER_EVERY_MS));
                if stop.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                let open = server.open_questions();
                // A question that is answered (or gone) is forgotten, so the set cannot grow for
                // ever and a question re-asked under a new id is prompted again.
                let live: BTreeSet<u64> = open.iter().map(|q| q.id).collect();
                asked.retain(|id| live.contains(id));
                for q in open {
                    if !asked.insert(q.id) {
                        continue;
                    }
                    super::wake::push(&session, tie_breaker_prompt(&q));
                    bell(&session);
                }
            }
        })
        .ok()
}

/// The question, in the arbiter's own shape - a sentence with the decision in it, and the typed
/// facts beside it. Never a dashboard: a model handed a table answers with a paragraph about it.
pub fn tie_breaker_prompt(q: &letibot_room::Question) -> String {
    format!(
        "[room] question #{id} is yours to rule on.\n\n{text}\n\nfacts: {facts}\n\n\
         Answer with the `room` tool: verb `rule`, `question` {id}, and one of `decision: \
         \"retry\"` (offer it again, the count kept), `decision: \"hand\"` with `to` (a top-level \
         session the room has met) or `decision: \"drop\"` with `why`. Nothing moves until you \
         answer, and every claimant behind it waits.",
        id = q.id,
        text = q.text,
        facts = serde_json::to_string_pretty(&q.facts).unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_room::client::Client;
    use letibot_room::{Request, Response, Speaker};

    #[test]
    fn the_default_model_is_deepseek_and_it_is_spelled_provider_slash_model() {
        assert_eq!(DEEPSEEK, "deepseek/deepseek-flash");
        assert!(
            DEEPSEEK.split_once('/').is_some(),
            "a bare alias would mean a local model, and the default is a provider"
        );
    }

    #[test]
    fn a_coordinator_with_no_store_and_no_project_is_configured_by_name() {
        // `LETIBOT_ROOM_SOCKET` is process-wide: set under the binary's one environment lock, so
        // no other test's boundary reads this test's socket as one of the box's room files.
        let mut env = letibot_testenv::EnvGuard::lock();
        let mut cfg = Config::for_this_box(std::path::PathBuf::from("/tmp"));
        // A socket somewhere this test owns, so nothing touches the box's data directory.
        let dir = std::env::temp_dir().join(format!("letibot-room-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("room.sock");
        env.set(super::super::SOCKET_ENV, &socket);

        let outcome = configure(&mut cfg);
        env.remove(super::super::SOCKET_ENV);
        // The model check is the box's own - this test asserts the SHAPE, not whether a key exists.
        if let Err(why) = outcome {
            assert!(
                why.contains("no model to arbitrate with"),
                "a refusal must be the model's, said by name: {why}"
            );
            return;
        }
        assert!(cfg.room);
        assert_eq!(cfg.store, None, "the room keeps no session store");
        assert_eq!(cfg.session_id, super::super::session_id());
        assert_ne!(
            cfg.socket, socket,
            "the daemon's own socket is not the room's: the room's bind would take it away"
        );
        assert_eq!(
            cfg.socket
                .file_name()
                .map(|n| n.to_string_lossy().to_string()),
            Some("daemon-room.sock".to_string()),
            "beside it, named so a reader can tell which is which"
        );
        assert!(!cfg.allow_bash);
        assert!(!cfg.serve_queues);
        assert_eq!(cfg.seat, Seat::Orchestrator);
        // Its own point and never the project default, whose oracle a box may lack: with no store,
        // no mode row reaches the coordinator, and on a box with no oracle the room would not open.
        assert_eq!(cfg.mode.name, letibot_tools::mode::Mode::ALWAYS_ASK.name);
        // And the arbiter's own session can reach the room it arbitrates. Without this the seat
        // names `room` and the tool behind it is a `NoRoom`: the tie-breaker is woken, told to call
        // a tool it cannot use, and a raised item stays frozen.
        assert!(
            cfg.room_link,
            "a coordinator's own session must join the room: the arbiter rules through it"
        );
        assert!(cfg.workspace.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_tie_breaker_is_asked_a_question_with_the_decision_in_it() {
        let q = letibot_room::Question {
            id: 7,
            asked_ms: 1,
            about: letibot_room::About::ItemRaised {
                item: 3,
                tag: "ram".to_string(),
            },
            text: "Item #3 under `ram` has abandoned 3 claimants: … Decide: Retry, Hand{to} or \
                   Drop{why}."
                .to_string(),
            project: String::new(),
            facts: letibot_room::Facts {
                item: 3,
                tag: "ram".to_string(),
                body: "8 GB".to_string(),
                posted_by: "s-a".to_string(),
                posted_ms: 1,
                claimed_by: None,
                claim_ms: None,
                beat_ms: None,
                abandonments: Vec::new(),
                waiting: Vec::new(),
            },
            answer: None,
        };
        let prompt = tie_breaker_prompt(&q);
        for wanted in [
            "question #7",
            "abandoned 3 claimants",
            "facts:",
            "\"item\": 3",
            "`decision: \"retry\"`",
            "Nothing moves until you answer",
        ] {
            assert!(
                prompt.contains(wanted),
                "the prompt must say {wanted}: {prompt}"
            );
        }
    }

    /// The coordinator's whole runtime, on a socket of its own: the lease, the server, the
    /// arbiter, and a real client ruling through it. No daemon, no store, no model.
    #[test]
    fn a_coordinator_serves_a_question_to_its_arbiter_and_takes_the_ruling() {
        let mut env = letibot_testenv::EnvGuard::lock();
        let dir = std::env::temp_dir().join(format!("letibot-room-coord-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("room.sock");
        env.set(super::super::SOCKET_ENV, &socket);
        let arbiter = super::super::session_id();
        let rung = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let bell = {
            let rung = Arc::clone(&rung);
            Arc::new(move |_: &str| {
                rung.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }) as Arc<dyn Fn(&str) + Send + Sync>
        };
        let coord = Coordinator::start(&arbiter, bell, None, crate::room::peering::Lan::Fixture)
            .expect("a coordinator");
        assert!(socket.exists(), "the socket is bound");
        let placement = coord
            .placement()
            .expect("the placement service starts with the room");
        assert_eq!(placement.path(), socket.with_file_name("box.sock"));

        // Two sessions: one posts and abandons three times, which raises the item.
        let wake = Arc::new(|_: &letibot_room::Event| {});
        let a = Client::connect(&socket, Speaker::top_level("s-a"), wake.clone()).unwrap();
        let b = Client::connect(&socket, Speaker::top_level("s-b"), wake).unwrap();
        let _ = b;
        let posted = a
            .request(&Request::Post {
                id: "p1".into(),
                tag: "ram".into(),
                body: "8 GB".into(),
            })
            .unwrap();
        assert!(matches!(posted, Response::Posted { .. }));
        for k in 1..=3 {
            let _ = a.request(&Request::Claim {
                id: format!("c{k}"),
                tag: "ram".into(),
            });
            let _ = a.request(&Request::Abandon {
                id: format!("a{k}"),
                item: 1,
                why: "the suite blew up".into(),
            });
        }
        let questions = coord.server().open_questions();
        assert_eq!(questions.len(), 1, "three abandonments raise one question");

        // The tie-breaker's own door: the prompt it is given, and the ruling it makes.
        let prompt = tie_breaker_prompt(&questions[0]);
        assert!(prompt.contains("question #1"), "{prompt}");
        let ruling = a
            .request(&Request::Rule {
                project: None,
                id: "r1".into(),
                question: questions[0].id,
                decision: letibot_room::Decision::Drop {
                    why: "three claimants died on it".into(),
                },
            })
            .unwrap();
        assert!(matches!(ruling, Response::Ruled { .. }), "{ruling:?}");
        assert!(coord.server().open_questions().is_empty());
        drop(coord);
        // An orderly stop gives the lease back, so the next coordinator is a FRESH start and
        // not a takeover of a dead one.
        let lease = CoordinatorLease::new(super::super::lease_path().unwrap());
        assert_eq!(lease.read(), None);
        env.remove(super::super::SOCKET_ENV);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
