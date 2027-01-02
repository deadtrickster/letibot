//! `knative-pr-loop`: the Knative review loop as one wasm workflow (`docs/design/knative-pr-loop.md`).
//!
//! Nothing here reaches GitHub or a VM. `gh`, `firecode` and the toolchain a PR's tree needs are
//! scripts in a scratch folder, and the session engine is a script too. What is real is the module,
//! the host that drives it, the loop's own scripts in `plugins/workflows/knative-pr-loop/bin/`, and
//! the grant they run under — which is where the rules that matter live: PR code runs only in an
//! untrusted `--kernel k8s` VM, nothing is posted to GitHub, and every node leaves JSON evidence.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use letibot_testenv::TempDir;
use serde_json::Value;

/// The workflow's folder in this checkout: its module source, its grant and the scripts it drives.
fn loop_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/workflows/knative-pr-loop")
}

/// The module, built once per test binary the way `crates/builtins` builds a guest and the way
/// `deploy.sh` builds a workflow: the crate's own folder, for `wasm32-unknown-unknown`, offline.
fn loop_module() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("knative-pr-loop");
        let out = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .current_dir(loop_src())
            .args(["build", "--offline", "--locked", "--release"])
            .args(["--target", "wasm32-unknown-unknown", "--target-dir"])
            .arg(&target)
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("MAKEFLAGS")
            .env_remove("CARGO_MAKEFLAGS")
            .output()
            .expect("cargo runs");
        assert!(
            out.status.success(),
            "the workflow did not build: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        target.join("wasm32-unknown-unknown/release/knative_pr_loop.wasm")
    })
}

/// A box with a scratch home, a store, and the fakes on `PATH`: `gh`, `firecode`, and the toolchain
/// a guest stage reaches for. Nothing under a real `$HOME`, XDG directory or store is touched.
struct Loop {
    home: TempDir,
}

impl Loop {
    fn new(tag: &str) -> Loop {
        let l = Loop {
            home: TempDir::new(tag),
        };
        let h = l.home.path();
        for dir in [
            "store", "cwd", "out", "reviews", "checkout", "state", "fake", "stub",
        ] {
            std::fs::create_dir_all(h.join(dir)).unwrap();
        }
        l.write_fakes();
        l
    }

    fn at(&self, dir: &str) -> PathBuf {
        self.home.path().join(dir)
    }

    fn command(&self, program: &str) -> Command {
        let mut c = letibot_testenv::command(program);
        c.current_dir(self.at("cwd"))
            .env("HOME", self.home.path())
            .env("XDG_DATA_HOME", self.at("data"))
            .env("XDG_CONFIG_HOME", self.at("config"))
            .env("XDG_STATE_HOME", self.at("state-home"))
            .env("XDG_RUNTIME_DIR", self.at("run"))
            .env("LETIBOT_STORE", self.at("store"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        c
    }

    /// The loop's scripts, its grant and its module, where a person would leave them after
    /// building: the scripts in the folder `--bin` names, the module and manifest side by side.
    fn run(&self, extra: &[&str]) -> Output {
        let built = self.at("built");
        std::fs::create_dir_all(&built).unwrap();
        std::fs::copy(loop_module(), built.join("knative-pr-loop.wasm")).unwrap();
        std::fs::copy(
            loop_src().join("workflow.toml"),
            built.join("workflow.toml"),
        )
        .unwrap();
        let wasm = built.join("knative-pr-loop.wasm").display().to_string();
        let mut args: Vec<String> = vec![
            "workflow".into(),
            "run".into(),
            wasm,
            "--bin".into(),
            loop_src().join("bin").display().to_string(),
            "--state".into(),
            self.at("state").join("seen.tsv").display().to_string(),
            "--out".into(),
            self.at("out").display().to_string(),
            "--review-dir".into(),
            self.at("reviews").display().to_string(),
            "--checkout".into(),
            self.at("checkout").display().to_string(),
            "--repo".into(),
            "knative-extensions/eventing-rabbitmq".into(),
        ];
        for a in extra {
            args.push((*a).to_string());
        }
        let strings: Vec<&str> = args.iter().map(String::as_str).collect();
        self.workflow(&strings)
    }

    fn workflow(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_letibot-multi"))
            .env("PATH", self.path())
            .env("LETIBOT_LAUNCHER", self.at("fake").join("engine"))
            .env("LOOP_FAKE_HOME", self.home.path())
            .args(args)
            .output()
            .expect("the multicall runs")
    }

    /// The fakes first on PATH, so a step reaches them and never the box's `gh` or `firecode`.
    fn path(&self) -> std::ffi::OsString {
        std::env::join_paths(
            std::iter::once(self.at("fake")).chain(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            )),
        )
        .unwrap()
    }

    /// The stub toolchain first and the box's own PATH behind it, for a script that is itself run
    /// under the stubbed toolchain and still needs `bash`, `grep` and `python3` to do its work.
    fn stub_path(&self) -> std::ffi::OsString {
        std::env::join_paths(
            std::iter::once(self.at("stub")).chain(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            )),
        )
        .unwrap()
    }

    fn log(&self, name: &str) -> String {
        // A fake that was never asked leaves no log, and "nothing was asked" is the answer the
        // caller wants, not an error to handle.
        std::fs::read_to_string(self.at("fake").join(name)).unwrap_or_default()
    }

    fn read(&self, path: &Path) -> Value {
        let text =
            std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// The run's own evidence folder: `<out>/<run id>/`, named from the run the result reports.
    fn evidence_dir(&self, result: &Value) -> PathBuf {
        let run = result["run"].as_str().expect("the result names its run");
        self.at("out").join(run)
    }

    fn write_fakes(&self) {
        let fake = self.at("fake");
        let data = self.at("data-fakes");
        std::fs::create_dir_all(&data).unwrap();
        // Two open PRs and one open issue, in the shape `gh api … | @tsv` prints them.
        std::fs::write(
            data.join("pulls.tsv"),
            "1807\t26c7325fe0e0\tmdering\thttps://github.com/knative-extensions/eventing-rabbitmq/pull/1807\tmake the prefetch configurable by parallelism\n\
             1814\t8ec76e790000\taliok\thttps://github.com/knative-extensions/eventing-rabbitmq/pull/1814\tbump the go modules\n",
        )
        .unwrap();
        std::fs::write(
            data.join("issues.tsv"),
            "1806\tsomeone\thttps://github.com/knative-extensions/eventing-rabbitmq/issues/1806\tprefetch is hardcoded to 100\n",
        )
        .unwrap();
        std::fs::write(
            data.join("files.txt"),
            "cmd/dispatcher/main.go\npkg/adapter/adapter.go\npkg/rabbit/connections_handler.go\npkg/rabbit/connections_handler_test.go\n",
        )
        .unwrap();

        script(
            &fake.join("gh"),
            &format!(
                r#"#!/usr/bin/env bash
# `gh`, as this test's fake: read-only answers out of canned files, and a line per call. A write
# verb is refused, so a run that tried to post would be caught by its own log.
set -u
printf 'gh %s\n' "$*" >> "{log}"
sub="${{1:-}}"; shift || true
case "$sub" in
  api)
    url=""
    for arg in "$@"; do
      case "$arg" in --*) ;; *) url=$arg; break ;; esac
    done
    case "$url" in
      repos/*/pulls*)
        case "$url" in
          */pulls/*/files*) cat "{data}/files.txt" ;;
          *)               cat "{data}/pulls.tsv" ;;
        esac ;;
      repos/*/issues*) cat "{data}/issues.tsv" ;;
      *) exit 3 ;;
    esac ;;
  pr)
    case "$*" in
      *"--name-only"*) cat "{data}/files.txt" ;;
      *) exit 3 ;;
    esac ;;
  search)
    case "$*" in
      *prs*) cat "{data}/pulls.tsv" ;;
      *issues*) cat "{data}/issues.tsv" ;;
      *) exit 3 ;;
    esac ;;
  comment|review|merge|close|reopen|ready|label|edit|reopen)
    printf 'WRITE %s\n' "$sub" >> "{log}"
    exit 3 ;;
  *) exit 3 ;;
esac
"#,
                log = fake.join("gh.log").display(),
                data = data.display()
            ),
        );

        // `firecode`: never boots. `exec` runs the guest command for real, with the stub toolchain
        // on PATH and the untrusted marker the test asked for, which is what makes `guest.sh`'s own
        // refusal worth testing.
        script(
            &fake.join("firecode"),
            &format!(
                r#"#!/usr/bin/env bash
set -u
printf 'firecode %s\n' "$*" >> "{log}"
sub="${{1:-}}"; shift || true
case "$sub" in
  up)   echo "fake firecode: up"; exit 0 ;;
  down) echo "fake firecode: down"; exit 0 ;;
  exec)
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do shift; done
    if [ "$#" -eq 0 ]; then
      echo "fake firecode: exec with no -- command" >&2
      exit 2
    fi
    shift
    if [ -n "${{FAKE_FIRECODE_EXEC_REFUSE:-}}" ]; then
      echo "fake firecode: refusing to exec" >&2
      exit 2
    fi
    # The guest runs for real, with the stubbed toolchain first on PATH and the marker the test
    # asked for. The rest of PATH stays: `grep`, `date` and `python3` are the scripts' own tools.
    env FIRECODE_RUN_ENV="${{FAKE_RUN_ENV:-{run_env}}}" PATH="{stub}:$PATH" "$@"
    ;;
  *) exit 3 ;;
esac
"#,
                log = fake.join("firecode.log").display(),
                run_env = fake.join("firecode-run-env").display(),
                stub = self.at("stub").display()
            ),
        );
        // The default marker: an untrusted guest with the k8s kernel. A test that wants the
        // opposite sets FAKE_RUN_ENV itself.
        std::fs::write(
            fake.join("firecode-run-env"),
            "FIRECODE_UNTRUSTED=1\nFIRECODE_KERNEL=k8s\n",
        )
        .unwrap();

        // `git`, on the host side too: the `vm up` node clones the base branch and the guest fetches
        // the pull ref. Nothing here reaches the network, and `clone` leaves behind the tree the
        // guest then works in, with one workflow file so the act stage has something to run.
        script(
            &fake.join("git"),
            r#"#!/usr/bin/env bash
set -u
case "$*" in
  *rev-parse*--short*) echo cafe123 ;;
  *rev-parse*HEAD*) echo cafe1234deadbeef ;;
  *clone*)
    target="${*: -1}"
    mkdir -p "$target/.git" "$target/.github/workflows"
    printf 'name: build\non: pull_request\njobs:\n  build:\n    runs-on: ubuntu-latest\n' > "$target/.github/workflows/build.yaml"
    echo "fake git: cloned $target" ;;
  *) echo "fake git: $*" ;;
esac
exit 0
"#,
        );

        // The toolchain a PR's tree and a cluster loop reach for. Each one is one line of output
        // and an exit status; the loop's stages are judged on the record they keep, not on Go.
        for (name, body) in [
            (
                "go",
                "#!/usr/bin/env bash\ncase \"${1:-}\" in version) echo 'go version go1.26.5 linux/amd64' ;; *) echo \"fake go: $*\" ;; esac\nexit 0\n",
            ),
            (
                "act",
                "#!/usr/bin/env bash\necho \"fake act: $*\"\nexit 0\n",
            ),
            (
                "kind",
                "#!/usr/bin/env bash\ncase \"$*\" in *get*clusters*) echo eventing-rabbitmq-e2e ;; version) echo 'kind v0.32.0 linux/amd64' ;; *) echo \"fake kind: $*\" ;; esac\nexit 0\n",
            ),
            ("ko", "#!/usr/bin/env bash\necho \"fake ko: $*\"\nexit 0\n"),
            (
                "kubectl",
                "#!/usr/bin/env bash\ncase \"$*\" in\n  *get*nodes*) echo 'eventing-rabbitmq-e2e-control-plane Ready   v1.35.5' ;;\n  *wait*) echo 'condition met' ;;\n  *logs*) echo 'type: com.example.loop'; echo 'id: full-loop-1' ;;\n  *version*) echo 'Client Version: v1.35.5' ;;\n  *) echo \"fake kubectl: $*\" ;;\nesac\nexit 0\n",
            ),
            (
                "docker",
                "#!/usr/bin/env bash\necho \"fake docker: $*\"\nexit 0\n",
            ),
            (
                "curl",
                "#!/usr/bin/env bash\necho 'HTTP/1.1 202 Accepted'\nexit 0\n",
            ),
            (
                "git",
                "#!/usr/bin/env bash\ncase \"$*\" in\n  *rev-parse*--short*) echo cafe123 ;;\n  *rev-parse*HEAD*) echo cafe1234deadbeef ;;\n  *) echo \"fake git: $*\" ;;\nesac\nexit 0\n",
            ),
            (
                "uname",
                "#!/usr/bin/env bash\necho 6.18.0-fake-k8s\nexit 0\n",
            ),
        ] {
            script(&self.at("stub").join(name), body);
        }

        // The session engine: a real session would read the evidence and write the files its brief
        // names. This one does the same, from the paths the brief gives it, and answers the shape
        // the step asked for. `fake/engine-mode` picks the misbehaviour a test is about.
        script(
            &fake.join("engine"),
            r##"#!/usr/bin/env bash
set -u
prompt=""
summary=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --summary-json) summary=$2; shift 2 ;;
    --model) shift 2 ;;
    --) shift; prompt=${1:-}; break ;;
    *) shift ;;
  esac
done
printf '%s\n' "$prompt" >> "${LOOP_FAKE_HOME}/fake/engine.log"
printf '{"session":"s-fake-%s","status":0}\n' "$$" > "$summary"

field() { printf '%s\n' "$prompt" | sed -n "s/^$1: //p" | head -1; }
role() { printf '%s\n' "$prompt" | sed -n 's/^LOOP_ROLE: //p' | head -1; }

mode=
if [ -s "${LOOP_FAKE_HOME}/fake/engine-mode" ]; then
  mode=$(cat "${LOOP_FAKE_HOME}/fake/engine-mode")
fi

case "$(role)" in
  proof-plan)
    touches=true
    [ "$mode" = no-behaviour ] && touches=false
    script=$(field "proof script")
    if [ -n "$script" ]; then
      mkdir -p "$(dirname "$script")" 2>/dev/null || true
      printf '#!/usr/bin/env bash\n# written by the fake engine\ntrue\n' > "$script"
    fi
    printf '{"touches_behavior":%s,"why":"the diff changes the QoS call sites","steps":[{"name":"prefetch","why":"rabbitmqctl shows prefetch_count"}],"script":"%s"}\n' \
      "$touches" "$script"
    ;;
  draft)
    file=$(field "draft file")
    if [ "$mode" = wrong-shape ]; then
      printf '{"path":"%s"}\n' "$file"
      exit 0
    fi
    if [ "$mode" = posted ]; then
      printf '{"path":"","verdict":"works","summary":"posted it","posted":true}\n'
      exit 0
    fi
    if [ "$mode" = no-file ]; then
      printf '{"path":"%s","verdict":"works","summary":"did not write it","posted":false}\n' "$file"
      exit 0
    fi
    verdict=works
    printf '%s\n' "$prompt" | grep -q '^failed node:' && verdict=red
    if [ -n "$file" ]; then
      mkdir -p "$(dirname "$file")" 2>/dev/null || true
      {
        echo "# First look: the change, and what the loop ran"
        echo
        echo "DRAFT - not posted."
        echo
        echo "Change: the prefetch count comes from a flag instead of a constant, at both call sites."
        echo
        echo "Correctness: pkg/rabbit/connections_handler.go sets Qos on the channel before consume,"
        echo "and cmd/dispatcher/main.go binds the flag. Regarding the default, I'm thinking the old"
        echo "constant is the right fallback when the flag is unset."
        echo
        echo "Tests: the unit stage ran go build, go vet and go test -race in the untrusted VM."
        echo
        echo "Verdict: works."
      } > "$file"
    fi
    printf '{"path":"%s","verdict":"%s","summary":"the change works on both call sites","posted":false}\n' \
      "$file" "$verdict"
    ;;
  decision)
    printf '{"asked":true,"row":"%s","question":"Post the draft, hold it, or ask the author for tests?"}\n' \
      "$(field 'decision row')"
    ;;
  *)
    printf '{"asked":false,"row":"","question":"unknown brief"}\n'
    ;;
esac
"##,
        );
    }
}

fn script(at: &Path, body: &str) {
    let wrote = Command::new("sh")
        .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
        .arg(body)
        .arg(at)
        .status()
        .unwrap();
    assert!(wrote.success(), "writing {}", at.display());
    // A fake that does not parse runs as a command that exits 2, which is indistinguishable from a
    // step that failed for a reason in the thing under test. So the parse is checked here, once, at
    // the place the line was written.
    let parsed = Command::new("bash")
        .args(["-n", &at.display().to_string()])
        .output()
        .unwrap();
    assert!(
        parsed.status.success(),
        "{} is not valid bash: {}",
        at.display(),
        String::from_utf8_lossy(&parsed.stderr).trim()
    );
}

/// The loop's stages need `python3` to assemble their evidence, the same way the repository's own
/// shell suites do. Without it the loop could not record anything, so the absence is said out loud
/// rather than read as a pass.
fn apparatus() -> bool {
    letibot_tokencore::apparatus::present(
        "python3, which the loop's scripts assemble their evidence with",
        Path::new("/usr/bin/env").exists() && which("python3"),
    )
    .is_some()
}

fn which(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .any(|p| p.is_file())
    })
}

/// The DAG, from the definition and with nothing run: the node list and the edges between them.
#[test]
fn the_plan_prints_the_dag_from_the_definition() {
    if !apparatus() {
        return;
    }
    let l = Loop::new("knative-plan");
    let out = l.run(&["--plan"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let done: Value = serde_json::from_slice(&out.stdout).expect("a JSON result");
    let nodes = done["plan"]["nodes"].as_array().expect("the DAG's nodes");
    let keys: Vec<&str> = nodes
        .iter()
        .map(|n| n["key"].as_str().unwrap_or(""))
        .collect();
    for want in [
        "intake",
        "vm up <repo>#<n>",
        "checkout <repo>#<n>",
        "unit <repo>#<n>",
        "act <repo>#<n>",
        "files <repo>#<n>",
        "proof plan <repo>#<n>",
        "e2e <repo>#<n>",
        "proof <repo>#<n>",
        "vm down <repo>#<n>",
        "draft <repo>#<n>",
        "check draft <repo>#<n>",
        "decision <repo>#<n>",
        "mark <repo>#<n>",
    ] {
        assert!(keys.contains(&want), "{want} is not in {keys:?}");
    }
    let after = |key: &str| -> Vec<String> {
        nodes
            .iter()
            .find(|n| n["key"] == key)
            .map(|n| {
                n["after"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|v| v.as_str().unwrap_or("").to_string())
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    };
    assert!(after("intake").is_empty(), "intake starts the run");
    assert_eq!(after("vm up <repo>#<n>"), ["intake"]);
    assert_eq!(after("checkout <repo>#<n>"), ["vm up <repo>#<n>"]);
    assert_eq!(after("unit <repo>#<n>"), ["checkout <repo>#<n>"]);
    assert_eq!(after("act <repo>#<n>"), ["unit <repo>#<n>"]);
    assert_eq!(after("files <repo>#<n>"), ["checkout <repo>#<n>"]);
    assert_eq!(
        after("proof plan <repo>#<n>"),
        ["act <repo>#<n>", "files <repo>#<n>"],
        "the plan reads what changed and what CI said"
    );
    assert_eq!(after("e2e <repo>#<n>"), ["proof plan <repo>#<n>"]);
    assert_eq!(after("proof <repo>#<n>"), ["e2e <repo>#<n>"]);
    assert_eq!(
        after("vm down <repo>#<n>"),
        ["proof <repo>#<n>"],
        "the VM is stopped after the last node that could use it"
    );
    assert_eq!(after("draft <repo>#<n>"), ["vm down <repo>#<n>"]);
    assert_eq!(after("check draft <repo>#<n>"), ["draft <repo>#<n>"]);
    assert_eq!(after("decision <repo>#<n>"), ["check draft <repo>#<n>"]);

    // The same edges, as pairs, are what the run page draws: one pair for every `after` entry,
    // and every endpoint a node of this DAG.
    let edges = done["plan"]["edges"].as_array().expect("the DAG's edges");
    let want: usize = nodes
        .iter()
        .map(|n| n["after"].as_array().map(Vec::len).unwrap_or(0))
        .sum();
    assert_eq!(edges.len(), want, "{edges:?}");
    for e in edges {
        assert!(keys.contains(&e[0].as_str().unwrap_or("")), "{e:?} leaves");
        assert!(keys.contains(&e[1].as_str().unwrap_or("")), "{e:?} enters");
    }
    assert!(
        edges
            .iter()
            .any(|e| e[0] == "act <repo>#<n>" && e[1] == "proof plan <repo>#<n>"),
        "{edges:?}"
    );
    // Nothing ran: no step, no gh call, no VM call.
    assert_eq!(done["plan"]["steps"].as_array().map(Vec::len), Some(0));
    assert!(l.log("gh.log").is_empty(), "a plan asks GitHub nothing");
    assert!(l.log("firecode.log").is_empty(), "a plan boots nothing");
}

/// The whole loop for a new PR: the chain in order, one JSON evidence file per node, the draft in
/// the operator's folder, and the decision put to the operator. No model, no GitHub, no VM.
#[test]
fn a_new_pr_walks_the_chain_against_a_fake_gh_and_a_fake_vm() {
    if !apparatus() {
        return;
    }
    let l = Loop::new("knative-chain");
    let out = l.run(&["--limit", "1"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let done: Value = serde_json::from_slice(&out.stdout).expect("a JSON result");

    assert_eq!(done["workflow"], Value::String("knative-pr-loop".into()));
    // Two open PRs and one open issue, none of them seen before.
    assert_eq!(done["intake"]["new"], Value::from(3));
    assert_eq!(done["intake"]["items"], Value::from(3));
    assert_eq!(done["posted_to_github"], Value::Bool(false));

    let items = done["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "--limit 1 takes one item");
    let item = &items[0];
    assert_eq!(item["tag"], Value::String("eventing-rabbitmq#1807".into()));
    assert_eq!(item["kind"], Value::String("pr".into()));
    assert_eq!(item["head"], Value::String("26c7325fe0e0".into()));
    assert_eq!(item["verdict"], Value::String("works".into()));

    // The chain, in the order the DAG says, each with its own evidence.
    let nodes = item["nodes"].as_array().unwrap();
    let keys: Vec<&str> = nodes
        .iter()
        .map(|n| n["node"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        keys,
        [
            "vm up eventing-rabbitmq#1807",
            "checkout eventing-rabbitmq#1807",
            "unit eventing-rabbitmq#1807",
            "act eventing-rabbitmq#1807",
            "files eventing-rabbitmq#1807",
            "proof plan eventing-rabbitmq#1807",
            "e2e eventing-rabbitmq#1807",
            "proof eventing-rabbitmq#1807",
            "vm down eventing-rabbitmq#1807",
            "draft eventing-rabbitmq#1807",
            "check draft eventing-rabbitmq#1807",
            "decision eventing-rabbitmq#1807",
            "mark eventing-rabbitmq#1807",
        ],
        "{keys:?}"
    );
    for n in nodes {
        let status = n["status"].as_str().unwrap_or("");
        assert!(
            matches!(status, "pass" | "skipped"),
            "every node passed or said why it did not: {n}"
        );
    }

    // The e2e node proved a delivery, and the PR-specific proof ran because the plan said the diff
    // changes behaviour.
    let node = |key: &str| -> Value {
        nodes
            .iter()
            .find(|n| n["node"] == key)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(
        node("e2e eventing-rabbitmq#1807")["facts"]["delivered"],
        Value::Bool(true)
    );
    assert!(
        node("proof eventing-rabbitmq#1807")["facts"]["proof_script"]
            .as_str()
            .is_some_and(|p| p.ends_with("proof.sh")),
        "the proof node runs the script the plan wrote: {}",
        node("proof eventing-rabbitmq#1807")
    );

    // One JSON evidence file per command node, in the run's own folder, in the shape the shared
    // run page reads: status, commands, exit codes, log paths, timings.
    let dir = l.evidence_dir(&done);
    let ev = l.read(&dir.join("unit-eventing-rabbitmq-1807.json"));
    assert_eq!(ev["schema"], Value::from(1));
    assert_eq!(
        ev["node"],
        Value::String("unit eventing-rabbitmq#1807".into())
    );
    assert_eq!(ev["status"], Value::String("pass".into()));
    let commands = ev["commands"].as_array().unwrap();
    assert!(!commands.is_empty(), "{ev}");
    assert_eq!(commands[0]["argv"], Value::String("go build ./...".into()));
    assert_eq!(commands[0]["exit"], Value::from(0));
    assert!(commands[0]["elapsed_ms"].is_number(), "{ev}");
    assert!(ev["started_ms"].is_number(), "{ev}");
    assert!(ev["elapsed_ms"].is_number(), "{ev}");
    let logs = ev["log_paths"].as_array().unwrap();
    assert!(!logs.is_empty(), "a node says where its log is: {ev}");
    assert!(Path::new(logs[0].as_str().unwrap()).is_file(), "{ev}");
    // The draft check carries the file it checked, by hash, so the page can show it changed, and the
    // `latest` pointer it moved.
    let checked = l.read(&dir.join("check-draft-eventing-rabbitmq-1807.json"));
    assert_eq!(checked["status"], Value::String("pass".into()));
    assert!(checked["sha256"].as_str().unwrap().len() >= 16, "{checked}");
    assert!(
        checked["latest"]
            .as_str()
            .unwrap()
            .ends_with("knative-eventing-rabbitmq-1807.latest.md"),
        "{checked}"
    );

    // The draft is where the operator's drafts live, and it never lands on top of another run's: the
    // file carries this run's id, and `.latest.md` points at the newest one that passed its check.
    let draft = l.at("reviews").join(format!(
        "knative-eventing-rabbitmq-1807.{}.md",
        done["run"].as_str().unwrap()
    ));
    assert!(draft.is_file(), "the draft is written: {}", draft.display());
    let latest = l
        .at("reviews")
        .join("knative-eventing-rabbitmq-1807.latest.md");
    assert_eq!(
        std::fs::read_link(&latest).unwrap(),
        draft,
        "the pointer names this run's draft: {}",
        latest.display()
    );
    assert!(
        l.log("gh.log")
            .contains("repos/knative-extensions/eventing-rabbitmq/pulls"),
        "the reads are recorded: {}",
        l.log("gh.log")
    );
    assert!(
        !l.log("gh.log").contains("WRITE"),
        "nothing was posted: {}",
        l.log("gh.log")
    );

    // The decision reached the operator as a board row.
    assert_eq!(
        item["decision"]["asked"],
        Value::Bool(true),
        "{}",
        item["decision"]
    );
    assert!(
        item["decision"]["row"]
            .as_str()
            .unwrap()
            .contains("eventing-rabbitmq#1807"),
        "{}",
        item["decision"]
    );

    // The state now says this head was reviewed, so the next run is quiet about it.
    let state = std::fs::read_to_string(l.at("state").join("seen.tsv")).unwrap();
    assert!(
        state.contains("knative-extensions/eventing-rabbitmq#1807\t26c7325fe0e0\tdone"),
        "{state}"
    );
}

/// The rule the whole loop stands on: a node that touches a PR's tree runs in an untrusted VM with
/// the cluster kernel, sized for it, over that PR's own worktree. Nothing of it runs on this host.
#[test]
fn every_pr_tree_node_runs_in_an_untrusted_kernel_k8s_vm() {
    if !apparatus() {
        return;
    }
    let l = Loop::new("knative-untrusted");
    let out = l.run(&["--limit", "1"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let log = l.log("firecode.log");
    assert!(!log.is_empty(), "the VM ran the PR's tree: {log}");
    let mut tree_calls = 0;
    for line in log.lines() {
        // `up`, `exec` and `down` are the only calls. The sizing belongs to `up`; `exec` is the one
        // that runs code, so it carries the isolation flags too.
        if line.starts_with("firecode up ") {
            for flag in [
                "--untrusted",
                "--net",
                "--kernel k8s",
                "--mem 16384",
                "--vcpu 8",
            ] {
                assert!(line.contains(flag), "{flag} is missing from up: {line}");
            }
        } else if line.starts_with("firecode exec ") {
            for flag in ["--untrusted", "--net"] {
                assert!(line.contains(flag), "{flag} is missing from exec: {line}");
            }
            if line.contains("guest.sh") {
                tree_calls += 1;
            }
        } else {
            assert!(
                line.starts_with("firecode down "),
                "firecode is asked for nothing else: {line}"
            );
        }
        assert!(line.contains("--project "), "the PR's own worktree: {line}");
    }
    assert!(
        tree_calls >= 4,
        "checkout, unit, act, e2e and proof all ran in the guest: {log}"
    );

    // The evidence of each of those nodes records the kernel it ran on, which is what the
    // kube-proxy workaround was replaced by.
    let done: Value = serde_json::from_slice(&out.stdout).unwrap();
    for n in item_nodes(&done, "eventing-rabbitmq#1807") {
        let key = n["node"].as_str().unwrap_or("");
        // The stage is the key without the item's tag. Six nodes execute the PR's tree in the guest;
        // `proof plan` is a session on the host that decides what the guest would run, and `vm down`
        // never execs the guest, so neither of them has a kernel to report.
        let stage = key.strip_suffix(" eventing-rabbitmq#1807").unwrap_or(key);
        let in_guest = matches!(
            stage,
            "vm up" | "checkout" | "unit" | "act" | "e2e" | "proof"
        );
        if !in_guest {
            continue;
        }
        assert_eq!(n["kernel_requested"], Value::String("k8s".into()), "{n}");
        assert_eq!(n["untrusted"], Value::Bool(true), "{n}");
        assert!(
            n["kernel_release"].as_str().is_some_and(|k| !k.is_empty()),
            "the kernel the guest reported: {n}"
        );
    }
}

/// A VM that is not untrusted is not a place this loop runs PR code. It refuses, says why, and
/// does not run the rest of the tree's nodes — no build, no act, no cluster.
#[test]
fn a_vm_that_is_not_untrusted_refuses_the_pr_tree_nodes() {
    if !apparatus() {
        return;
    }
    let l = Loop::new("knative-not-untrusted");
    // The fake VM boots as a trusted guest: no FIRECODE_UNTRUSTED=1 in its run env.
    std::fs::write(
        l.at("fake").join("firecode-run-env"),
        "FIRECODE_UNTRUSTED=0\nFIRECODE_KERNEL=k8s\n",
    )
    .unwrap();
    let out = l.run(&["--limit", "1"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let done: Value = serde_json::from_slice(&out.stdout).unwrap();
    let item = &done["items"][0];
    let nodes = item_nodes(&done, "eventing-rabbitmq#1807");

    let up = nodes
        .iter()
        .find(|n| n["node"] == "vm up eventing-rabbitmq#1807")
        .expect("the vm up node");
    assert_eq!(up["status"], Value::String("refused".into()), "{up}");
    assert_eq!(up["untrusted"], Value::Bool(false), "{up}");
    assert!(
        up["why"].as_str().unwrap_or("").contains("untrusted"),
        "the refusal says why: {up}"
    );
    for key in [
        "checkout eventing-rabbitmq#1807",
        "unit eventing-rabbitmq#1807",
        "act eventing-rabbitmq#1807",
        "e2e eventing-rabbitmq#1807",
        "proof eventing-rabbitmq#1807",
    ] {
        assert!(
            !nodes.iter().any(|n| n["node"] == key),
            "{key} must not run once the VM is refused"
        );
    }
    let log = l.log("firecode.log");
    assert!(
        !log.contains("guest.sh unit")
            && !log.contains("guest.sh e2e")
            && !log.contains("guest.sh act"),
        "the PR's tree was never built or run: {log}"
    );
    // The VM is still stopped, and the review still happens: it is written from the diff and from
    // what CI says, and it says what did not run.
    assert!(
        log.contains("firecode down"),
        "the VM is stopped even after a refusal: {log}"
    );
    let skipped = item["skipped"].as_array().unwrap();
    assert!(
        skipped
            .iter()
            .any(|s| s.as_str().is_some_and(|s| s == "unit")),
        "the item says what was skipped: {item}"
    );
    assert!(
        item["draft"].is_string(),
        "the draft is still written: {item}"
    );
    // And the head is not marked reviewed, so the next run tries it again rather than losing it.
    let state = std::fs::read_to_string(l.at("state").join("seen.tsv")).unwrap();
    assert!(
        !state.contains("eventing-rabbitmq#1807\t26c7325fe0e0\tdone"),
        "a refused review is not a done one: {state}"
    );
}

/// A head already reviewed is not looked at again, and an issue is a draft and a decision with no
/// VM, no build and no cluster.
#[test]
fn an_unchanged_head_costs_nothing_and_an_issue_costs_no_vm() {
    if !apparatus() {
        return;
    }
    let l = Loop::new("knative-twice");
    let first = l.run(&[]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let done: Value = serde_json::from_slice(&first.stdout).unwrap();
    // All three items ran: each PR through its own VM, the issue with no VM at all.
    assert_eq!(done["items"].as_array().unwrap().len(), 3, "{done}");
    let issue = done["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == Value::String("issue".into()))
        .expect("the issue item");
    assert_eq!(issue["tag"], Value::String("eventing-rabbitmq#1806".into()));
    let issue_nodes = issue["nodes"].as_array().unwrap();
    let keys: Vec<&str> = issue_nodes
        .iter()
        .map(|n| n["node"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        keys,
        [
            "draft eventing-rabbitmq#1806",
            "check draft eventing-rabbitmq#1806",
            "decision eventing-rabbitmq#1806",
            "mark eventing-rabbitmq#1806",
        ],
        "an issue is a first look, not a build: {keys:?}"
    );

    // The second run reads GitHub again and finds nothing new: no VM call, no session.
    let firecode_calls = l.log("firecode.log").lines().count();
    let engine_calls = l.log("engine.log").lines().count();
    let again = l.run(&[]);
    assert!(
        again.status.success(),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    let again: Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(again["intake"]["new"], Value::from(0), "{again}");
    assert_eq!(again["intake"]["updated"], Value::from(0), "{again}");
    assert!(again["items"].as_array().unwrap().is_empty(), "{again}");
    assert_eq!(
        l.log("firecode.log").lines().count(),
        firecode_calls,
        "the second run booted nothing"
    );
    assert_eq!(
        l.log("engine.log").lines().count(),
        engine_calls,
        "the second run asked no session"
    );

    // A new head on the same PR is a new look: the state holds the old sha, so it is `updated`.
    std::fs::write(
        l.at("data-fakes").join("pulls.tsv"),
        "1807\t9999aaaa0000\tmdering\thttps://github.com/knative-extensions/eventing-rabbitmq/pull/1807\tmake the prefetch configurable by parallelism\n",
    )
    .unwrap();
    let third = l.run(&[]);
    assert!(
        third.status.success(),
        "{}",
        String::from_utf8_lossy(&third.stderr)
    );
    let third: Value = serde_json::from_slice(&third.stdout).unwrap();
    assert_eq!(third["intake"]["updated"], Value::from(1), "{third}");
    assert_eq!(third["items"][0]["seen"], Value::String("updated".into()));
    assert_eq!(
        third["items"][0]["head"],
        Value::String("9999aaaa0000".into())
    );
}

/// A red build is what a review needs to say, not a reason for the run to stop: the chain goes on
/// to the draft, and the draft is told what failed.
#[test]
fn a_failing_build_is_review_input_and_not_a_failed_run() {
    if !apparatus() {
        return;
    }
    let l = Loop::new("knative-red");
    // The stub `go` fails `go test` only, the way a real red package does.
    script(
        &l.at("stub").join("go"),
        "#!/usr/bin/env bash\ncase \"$*\" in\n  version) echo 'go version go1.26.5 linux/amd64' ;;\n  test*) echo 'FAIL\tpkg/rabbit' >&2; exit 1 ;;\n  *) echo \"fake go: $*\" ;;\nesac\n",
    );
    let out = l.run(&["--limit", "1"]);
    assert!(
        out.status.success(),
        "a red build is a result, not a failed run: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let done: Value = serde_json::from_slice(&out.stdout).unwrap();
    let nodes = item_nodes(&done, "eventing-rabbitmq#1807");
    let unit = nodes
        .iter()
        .find(|n| n["node"] == "unit eventing-rabbitmq#1807")
        .expect("the unit node");
    assert_eq!(unit["status"], Value::String("fail".into()), "{unit}");
    assert_eq!(unit["exit"], Value::from(1), "{unit}");
    // The chain did not stop: the VM came down, the draft was written and the decision was asked.
    assert!(
        nodes
            .iter()
            .any(|n| n["node"] == "vm down eventing-rabbitmq#1807"),
        "the VM is stopped whatever the build said"
    );
    assert_eq!(done["items"][0]["verdict"], Value::String("red".into()));
    // The draft's brief carried the failure, so the review can name it.
    let brief = l.log("engine.log");
    assert!(
        brief.contains("unit eventing-rabbitmq#1807") && brief.contains("fail"),
        "the draft was told what went red: {brief}"
    );
}

/// A draft the session did not write, or one that says it was posted, is said out loud. The loop
/// never trusts a claim about a file it can check, and never accepts a post to GitHub.
#[test]
fn a_draft_that_was_not_written_or_was_posted_is_named_not_trusted() {
    if !apparatus() {
        return;
    }
    for (engine, want, key) in [
        ("no-file", "missing", "check draft eventing-rabbitmq#1807"),
        ("posted", "refused", "draft eventing-rabbitmq#1807"),
    ] {
        let l = Loop::new(&format!("knative-draft-{engine}"));
        std::fs::write(l.at("fake").join("engine-mode"), format!("{engine}\n")).unwrap();
        let out = l.run(&["--limit", "1"]);
        let done: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("{engine}: {}", String::from_utf8_lossy(&out.stderr)));
        let item = &done["items"][0];
        let nodes = item_nodes(&done, "eventing-rabbitmq#1807");
        let found = nodes
            .iter()
            .find(|n| n["node"] == key)
            .unwrap_or_else(|| panic!("{engine}: no {key}: {nodes:?}"));
        assert_eq!(
            found["status"],
            Value::String(want.into()),
            "{engine}: {found}"
        );
        assert!(
            found["why"].as_str().unwrap_or("").len() > 8,
            "{engine}: the node says what it found: {found}"
        );
        assert!(
            item["draft"].is_null() || item["draft"].as_str().is_none(),
            "{engine}: an unverified draft is not a draft: {item}"
        );
        // The decision is still put, with the problem named in it, because the operator is the one
        // who decides what to do about it.
        assert_eq!(
            item["decision"]["asked"],
            Value::Bool(true),
            "{engine}: {item}"
        );
        assert!(
            !l.log("gh.log").contains("WRITE"),
            "{engine}: nothing was posted"
        );
    }
}

/// A session that answers the wrong shape is a named step error: the answer is not re-asked, and
/// the run says which node it was.
#[test]
fn a_wrong_shaped_answer_is_named_and_not_asked_again() {
    if !apparatus() {
        return;
    }
    let l = Loop::new("knative-wrong-shape");
    std::fs::write(l.at("fake").join("engine-mode"), "wrong-shape\n").unwrap();
    let out = l.run(&["--limit", "1"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let done: Value = serde_json::from_slice(&out.stdout).unwrap();
    let item = &done["items"][0];
    let nodes = item_nodes(&done, "eventing-rabbitmq#1807");
    let draft = nodes
        .iter()
        .find(|n| n["node"] == "draft eventing-rabbitmq#1807")
        .unwrap_or_else(|| panic!("{nodes:?}"));
    assert_eq!(draft["status"], Value::String("failed".into()), "{draft}");
    assert!(
        draft["why"]
            .as_str()
            .unwrap_or("")
            .contains("answered the wrong shape"),
        "the host's own refusal is quoted: {draft}"
    );
    assert_eq!(item["verdict"], Value::String("no-draft".into()), "{item}");
    // Asked once: a session is never tried again on its own.
    let asked = l.log("engine.log").matches("LOOP_ROLE: draft").count();
    assert_eq!(asked, 1, "the draft session ran once: {asked}");
}

/// An argument that cannot make a run is refused before a step is asked for: no GitHub read, no
/// VM, no session, and the reason names the flag.
#[test]
fn a_bad_argument_costs_no_step() {
    if !apparatus() {
        return;
    }
    let l = Loop::new("knative-args");
    for bad in [
        vec!["--max", "0"],
        vec!["--limit", "0"],
        vec!["--nope"],
        vec!["--kernel", "stock"],
    ] {
        let out = l.run(&bad);
        assert_eq!(
            out.status.code(),
            Some(1),
            "`{}` is refused: {}",
            bad.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        let why = String::from_utf8_lossy(&out.stderr);
        assert!(
            why.contains(bad[0]) || why.contains("is not a word"),
            "the refusal names the argument: {why}"
        );
    }
    // A missing --repo is refused too: the loop cannot guess what to watch.
    let no_repo = l
        .command(env!("CARGO_BIN_EXE_letibot-multi"))
        .env("PATH", l.path())
        .args([
            // `--manifest` is the host's own flag and goes before the module, the way
            // `letibot workflow run --help` spells it; after it, the parser hands it to the guest.
            "workflow",
            "run",
            "--manifest",
            loop_src().join("workflow.toml").to_str().unwrap(),
            loop_module().to_str().unwrap(),
            "--bin",
            loop_src().join("bin").to_str().unwrap(),
            "--state",
            l.at("state").join("seen.tsv").to_str().unwrap(),
            "--out",
            l.at("out").to_str().unwrap(),
            "--review-dir",
            l.at("reviews").to_str().unwrap(),
            "--checkout",
            l.at("checkout").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(no_repo.status.code(), Some(1));

    assert!(l.log("gh.log").is_empty(), "no argument ran a read");
    assert!(l.log("firecode.log").is_empty(), "no argument booted a VM");
}

/// The grant is the boundary the loop runs inside: `gh` and `bash` only, and a step that names
/// another program is refused rather than run.
#[test]
fn the_grant_names_gh_and_bash_and_nothing_else() {
    let manifest = std::fs::read_to_string(loop_src().join("workflow.toml")).unwrap();
    let parsed: toml::Value = manifest.parse().expect("the manifest parses");
    let exec = parsed["grant"]["exec"].as_array().expect("exec");
    let got: Vec<&str> = exec.iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(got, ["bash", "gh"], "{got:?}");
    assert_eq!(parsed["name"].as_str(), Some("knative-pr-loop"));
    assert!(
        parsed["grant"]["session"]
            .as_array()
            .is_some_and(|m| m.iter().any(|v| v.as_str() == Some("glm-coding"))),
        "the reviewer answers on the door the operator runs it on: {manifest}"
    );
    // The schedule entry names `--model mia`, and `--model` has to be a door the grant names, so a
    // grant without it is a run whose every session node is refused.
    assert!(
        parsed["grant"]["session"]
            .as_array()
            .is_some_and(|m| m.iter().any(|v| v.as_str() == Some("mia"))),
        "a 2-hourly cron answers through weekday peak on a local door: {manifest}"
    );
    assert_eq!(parsed["grant"]["progress"].as_str(), Some("progress.json"));
}

/// The loop's own scripts, judged on the one rule they exist to hold: a stage that finds the guest
/// was not started with `--untrusted` refuses, before it runs a line of PR code.
#[test]
fn the_guest_stage_refuses_a_guest_that_is_not_untrusted() {
    if !apparatus() {
        return;
    }
    let l = Loop::new("knative-guest-guard");
    let project = l.at("checkout").join("eventing-rabbitmq-1807");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        l.at("fake").join("trusted-env"),
        "FIRECODE_UNTRUSTED=0\nFIRECODE_KERNEL=k8s\n",
    )
    .unwrap();
    let out = l
        .command("bash")
        .args([
            loop_src().join("bin").join("guest.sh").to_str().unwrap(),
            "unit",
            "--dir",
            project.to_str().unwrap(),
        ])
        .env("FIRECODE_RUN_ENV", l.at("fake").join("trusted-env"))
        // The stubbed toolchain first, and the box's own tools behind it: `bash` has to start the
        // script, and `guest.sh` reads its marker with `grep`, so a PATH of only the stub could not
        // run the thing under test at all.
        .env("PATH", l.stub_path())
        .output()
        .unwrap();
    assert!(!out.status.success(), "a trusted guest is refused");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("untrusted"), "{text}");
    assert!(
        !text.contains("go build"),
        "nothing of the tree ran: {text}"
    );
}

/// The node list of one item, as the run reported it.
fn item_nodes(done: &Value, tag: &str) -> Vec<Value> {
    done["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .find(|i| i["tag"] == Value::String(tag.into()))
                .and_then(|i| i["nodes"].as_array().cloned())
                .unwrap_or_default()
        })
        .unwrap_or_default()
}
