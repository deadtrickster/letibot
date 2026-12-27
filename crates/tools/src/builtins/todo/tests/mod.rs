//! The todo tool's tests, one file per theme, and the fixtures they share. Each theme file
//! reaches the fixtures, the tool and the imports below through `use super::*`.

use super::*;

use crate::backend::HostBackend;

use crate::backend::tempdir::TempDir;

use crate::events::RecordingToolSink;

use crate::runtime::{Registry, ToolRuntime};

use letibot_transcript::{ToolCall, ToolOutcome};

/// The tool behind a real runtime, because the call goes through the gate on
/// its way past - and `Access::Session` must pass it unattended, which this
/// doubles as a check of.
fn runtime() -> (ToolRuntime, Arc<TodoBoard>) {
    runtime_with(Vec::new())
}

/// The same runtime, on a board that already holds rows - the shape a RESUMED session gets from
/// its store, and the only way two rows can share a name (this tool never writes a second row
/// under a name the half already holds).
fn runtime_with(initial: Vec<TodoItem>) -> (ToolRuntime, Arc<TodoBoard>) {
    let board = Arc::new(TodoBoard::new(initial));
    let mut reg = Registry::new();
    reg.register(Box::new(TodoWriteTool::new(board.clone())))
        .unwrap();
    // The board's read, over the same `Arc`: a call to it goes through the gate on its way past too,
    // and `Access::Read` is what makes it free.
    reg.register(Box::new(super::TodoReadTool::new(board.clone())))
        .unwrap();
    let d = TempDir::new();
    let backend = HostBackend::new(d.path()).unwrap();
    // The temp dir outlives the backend only within one test; leak it there
    // rather than complicate every caller.
    std::mem::forget(d);
    (ToolRuntime::new(reg, Box::new(backend)), board)
}

fn call(args: &str) -> ToolCall {
    ToolCall {
        id: "c0".into(),
        name: "todo_write".into(),
        arguments: args.into(),
    }
}

/// The read's call: the schema takes no argument at all, which is the whole of its shape.
fn read_call() -> ToolCall {
    ToolCall {
        id: "c1".into(),
        name: "todo_read".into(),
        arguments: "{}".into(),
    }
}

// -- the turn boundary ------------------------------------------------

/// The shorthand for a plan that IS the whole board: nothing postponed and no row waiting on a
/// child or a job, so the caller's narrowing hands back exactly these rows.
fn nag_for(todos: &[TodoItem]) -> Option<String> {
    nag_with(todos, &ChildSessions::none(), &no_jobs())
}

/// [`nag_for`] with the daemon's own reading of the children a plan waits on.
fn nag_with(todos: &[TodoItem], children: &ChildSessions, jobs: &RunningJobs) -> Option<String> {
    unfinished_plan(todos, todos, children, jobs)
}

/// Nothing running outside the board - no job this session holds, which is the reading every
/// test here that is not about a job passes, and the one a daemon with no process host hands in.
fn no_jobs() -> RunningJobs {
    RunningJobs::none()
}

/// A child this daemon is running, as a test states one: an age, and what it last showed.
fn child(age_secs: u64, quiet_secs: Option<u64>, working: bool) -> RunningChild {
    RunningChild {
        age: Duration::from_secs(age_secs),
        quiet_for: quiet_secs.map(Duration::from_secs),
        working,
        unknown: None,
        older_daemon: None,
    }
}

/// A row that waits on a CHILD - the dispatch case, as these tests write one.
fn waiting_on_a_child(content: &str, id: &str) -> TodoItem {
    TodoItem {
        needs: vec![TodoNeed::Child { id: id.to_string() }],
        ..item(content, TodoStatus::Pending)
    }
}

/// A row that waits on a JOB: work that cannot start
/// until something the daemon is running has ended.
fn waiting_on_a_job(content: &str, handle: &str) -> TodoItem {
    TodoItem {
        needs: vec![TodoNeed::Job {
            handle: handle.to_string(),
        }],
        ..item(content, TodoStatus::Pending)
    }
}

fn item(content: &str, status: TodoStatus) -> TodoItem {
    TodoItem {
        content: content.into(),
        status,
        by: TodoBy::Model,
        when: None,
        needs: Vec::new(),
        links: Vec::new(),
    }
}

/// A row that waits on the rows it names - the DAG's edge, as these tests write one.
fn needs(content: &str, status: TodoStatus, on: &[&str]) -> TodoItem {
    TodoItem {
        needs: on
            .iter()
            .map(|c| TodoNeed::Row {
                content: (*c).to_string(),
            })
            .collect(),
        ..item(content, status)
    }
}

// -- a parent writing a child's board ---------------------------------

/// The fake daemon half: one child id, one board - everything the tool needs to be tested
/// against, and nothing the real resolver does that the tool relies on (the parentage check and
/// the author stamp are the daemon's, and are tested where the daemon is).
struct FakeChildren {
    board: Arc<TodoBoard>,
}

impl super::ChildTodos for FakeChildren {
    fn upsert_child(
        &self,
        _target: &str,
        rows: &[(String, TodoStatus, Vec<TodoNeed>)],
    ) -> Result<Vec<TodoItem>, String> {
        // The real resolver stamps the author itself; the fake does the same, with an id
        // shaped like a real one so the rendered reply can be asserted on it.
        let by = TodoBy::parent_of("s-1789462738453908838");
        // The board's own writer, so its title-cap refusal reaches the tool as the real
        // resolver's does: `?` and nothing else.
        self.board.upsert_parent(rows, &by)?;
        Ok(self.board.snapshot())
    }

    fn upsert_child_linked(
        &self,
        _target: &str,
        rows: &[(String, TodoStatus, Vec<TodoNeed>)],
        links: &[super::RowLinks],
    ) -> Result<Vec<TodoItem>, String> {
        let by = TodoBy::parent_of("s-1789462738453908838");
        self.board.upsert_parent_linked(rows, links, &by)?;
        Ok(self.board.snapshot())
    }

    /// One child of this session, `s-1-sub-2`, and nothing else - the parentage the real
    /// resolver checks, reduced to the one answer each test needs.
    fn own_child(&self, asked: &str) -> Result<String, String> {
        // The child's name resolves to it too - the real resolver's slug arm, reduced.
        if asked == "s-1-sub-2" || asked == "fix-login" {
            Ok("s-1-sub-2".to_string())
        } else {
            Err(format!("`{asked}` is not one of this session's children"))
        }
    }
}

fn children_runtime(board: Arc<TodoBoard>) -> (ToolRuntime, Arc<TodoBoard>, Arc<FakeChildren>) {
    let own = Arc::new(TodoBoard::new(vec![]));
    let fake = Arc::new(FakeChildren { board });
    let mut reg = Registry::new();
    reg.register(Box::new(super::TodoWriteTool::with_children(
        own.clone(),
        fake.clone(),
    )))
    .unwrap();
    let d = TempDir::new();
    let backend = HostBackend::new(d.path()).unwrap();
    std::mem::forget(d);
    (ToolRuntime::new(reg, Box::new(backend)), own, fake)
}

// -- a row waiting on another session ---------------------------------

/// The fake room: two sessions that can be asked, one that is gone, and the ids it hands out.
/// Everything the tool needs from the link, and none of the room's own work - who may be asked,
/// the dedup, and the grace are the room's, and are tested where the room is.
struct FakeRoom {
    /// Every ask the tool made, in order: the target, the room as the CALL spelled it (so a test
    /// can show the default was left to the link), and the question.
    asked: std::sync::Mutex<Vec<(String, Option<String>, String)>>,
    /// The board as it stood when each ask ARRIVED: the order a call works in (its rows, then the
    /// room) is a measurement rather than a claim, since the room is the only side effect a
    /// `todo_write` has and the row it is asked about is either on the board by then or is not.
    seen: std::sync::Mutex<Vec<Vec<TodoItem>>>,
    board: Option<Arc<TodoBoard>>,
}

impl super::AskLink for FakeRoom {
    fn ask(&self, of: &str, room: Option<&str>, question: &str) -> Result<AskMade, String> {
        if let Some(board) = &self.board {
            self.seen.lock().unwrap().push(board.snapshot());
        }
        self.asked.lock().unwrap().push((
            of.to_string(),
            room.map(str::to_string),
            question.to_string(),
        ));
        // The id is the room's, so the fake mints a stable one per target: a test can then settle
        // it by number, which is all the edge carries.
        let (id, note) = match of {
            "lab2x1/s-seren" => (4211, None),
            "lab2x1/s-arango" => (
                4212,
                Some("`arango` is not connected now — the question waits for it".to_string()),
            ),
            "lab2x1/cc-etcd752" => (4213, None),
            "this session" => return Err("you cannot wait on your own answer".to_string()),
            other => return Err(format!("`{other}` is not a top-level session on this host")),
        };
        Ok(AskMade {
            id,
            // The room resolves the room, the way `say` does: the call's own name when it gave
            // one, and the asker's project room otherwise.
            room: room.unwrap_or("proj").to_string(),
            note,
        })
    }

    /// The labels a model's words carry, and the ids an ask takes: two facts per seat, because the
    /// room refuses a label with the id it means.
    fn roster(&self) -> Vec<(String, String)> {
        [
            ("serenedb", "lab2x1/s-seren"),
            ("arango", "lab2x1/s-arango"),
            ("cc@etcd-752", "lab2x1/cc-etcd752"),
            ("gatekeeper@letibot", "lab2x1/s-gk-letibot"),
        ]
        .map(|(label, id)| (label.to_string(), id.to_string()))
        .to_vec()
    }
}

// -- a row waiting on another board -----------------------------------

/// The fake store: two boards with rows, and one name nothing answers to. Everything the tool asks
/// of another board, and none of the store's own work - which file a row is in is the store's, and
/// is tested where the store is.
struct FakeBoards;

impl super::Boards for FakeBoards {
    fn board_of(&self, seat: &str) -> Result<Board, String> {
        match seat {
            "cc@etcd-a36" => Ok(Board::Rows(vec![
                item(
                    "collect the package — its turn end is the wait",
                    TodoStatus::InProgress,
                ),
                item("read the design", TodoStatus::Completed),
            ])),
            "db-fuzz" => Ok(Board::Rows(vec![item(
                "ship the pane",
                TodoStatus::InProgress,
            )])),
            "cc@elsewhere" => Err(
                "`cc@elsewhere` is a board of another project, and this one is `etcd-a36`".into(),
            ),
            other => Ok(Board::Unknown(format!(
                "no seat and no session is called `{other}`: its seats are `cc@etcd-a36`"
            ))),
        }
    }
}

/// One RUNNING job, as a session's table holds it - the handle a `job` wait resolves against and the
/// state that keeps it quiet.
fn running_job(id: &str) -> crate::exec::JobView {
    use crate::exec::{JobId, JobState, JobView, MemoryCap, ScopeId, ScopeKind};
    let scope = || ScopeId {
        kind: ScopeKind::Session,
        name: "s".into(),
        path: std::path::PathBuf::from("/sys/fs/cgroup/x"),
    };
    JobView {
        id: JobId(id.into()),
        command: "scripts/soak.sh".into(),
        slug: None,
        scope: scope(),
        owner: scope(),
        cwd: "/".into(),
        pid: 1,
        background: Some(letibot_transcript::Backgrounding::Asked),
        state: JobState::Running,
        elapsed: Duration::from_secs(1),
        ran_for: None,
        produced: 0,
        since_last_output: None,
        memory_cap: MemoryCap::NotAsked,
        memory: None,
        output_file: None,
        env_report: None,
        holding: None,
        io: None,
        io_marks: Default::default(),
    }
}

/// The tool with a room behind it, on `board`, and the fake that stands in for it.
fn ask_tool(board: Arc<TodoBoard>) -> (TodoWriteTool, Arc<FakeRoom>) {
    let fake = Arc::new(FakeRoom {
        asked: std::sync::Mutex::new(Vec::new()),
        seen: std::sync::Mutex::new(Vec::new()),
        board: Some(board.clone()),
    });
    (
        super::TodoWriteTool::new(board).with_asks(fake.clone()),
        fake,
    )
}

mod ask;
mod board;
mod cap;
mod children;
mod external;
mod free_heads;
mod inner_wait;
mod job_ends;
mod links;
mod nag;
mod near_dup;
mod need_kinds;
mod needs;
mod one_write;
mod operator;
mod partial;
mod quotes;
mod r93;
mod read;
mod room;
mod seat_tasks;
mod seat_waits;
mod terse;
mod wait_on;
