#!/usr/bin/env bash
# The launcher's model-to-endpoint lookup, run against stub binaries: `letibot "q"` execs a
# harnessd stub that prints its argv, with a throwaway HOME and a providers.toml per case.
# Nothing listens, and the launcher must still start rather than gate on a model.
#   tests/launcher.sh            # from the repo root; exits non-zero on a failure
set -u
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
LAUNCHER="$ROOT/scripts/letibot"
T="$(mktemp -d)"
# The fake daemons cannot outlive this run, and neither half of that is enough on its own: each
# stub carries its own way out (`support/lbt_stub.py`: the owner poll and a bounded life), and the
# guard behind them SIGKILLs the whole process group - the only thing that reaches a `--deaf` stub.
# Ten deaf fakes found alive on lab1x2 on 2026-12-23 came from this file: the guard sent SIGTERM,
# which that stub refuses by design, and the stubs started under `env -i` had no owner to poll.
# shellcheck source=tests/support/leak-guard.sh
. "$ROOT/tests/support/leak-guard.sh"
LBT_OWNER="" # this run owns its fakes outright; `guard_setup` keeps an owner it was handed for
# a child run of one, and this suite is not a child run of anything
guard_setup "$T"
cleanup() {
  leak_guard
  rm -rf "$T" /tmp/letibot-roomtest-$$
}
trap cleanup EXIT
trap 'cleanup; exit 143' TERM
trap 'cleanup; exit 130' INT

mkdir -p "$T/bin" "$T/home/.config/letibot" "$T/run" "$T/ws"
# The stubs import it by name: python puts a script's own directory on its path, and they all live
# in `$T/bin` beside it.
cp "$ROOT/tests/support/lbt_stub.py" "$T/bin/"
# A coordinator stub that binds `$LETIBOT_ROOM_SOCKET` and writes the lease, so every later
# case's `room_up` answers yes. `exec -a harnessd`: `--stop --all` judges liveness by argv's
# first word, and `room_up` reads the argv for `--room`.
cat > "$T/bin/harnessd-room.py" << 'STUB'
import os, socket, sys, time
p = os.environ["LETIBOT_ROOM_SOCKET"]
with open(os.environ["ROOM_ARGV"], "a") as f:
    f.write("room " + " ".join(sys.argv[1:]) + "\n")
with open(os.path.join(os.path.dirname(p), "pid"), "w") as f:
    f.write(str(os.getpid()))
try: os.unlink(p)
except FileNotFoundError: pass
s = socket.socket(socket.AF_UNIX); s.bind(p); s.listen(4)
now = int(time.time() * 1000)
with open(p[:-5] + ".lease", "w") as f:
    f.write("box/%d/1\t%d\t%d\t%d\n" % (os.getpid(), os.getpid(), now, now))
import lbt_stub
lbt_stub.wait()
STUB
cat > "$T/bin/harnessd" << 'STUB'
#!/usr/bin/env bash
if [ "${1:-}" = "--room" ]; then
  exec -a harnessd python3 "$(dirname "$0")/harnessd-room.py" --room
fi
# `--providers`: what the launcher asks when a `--model` may name a DOOR. The real binary prints
# one line per door with the name in the first field, so the stub prints the same shape.
if [ "${1:-}" = "--providers" ]; then
  printf '%-18s %-19s %-52s $%-20s %s\n' glm Anthropic https://example.invalid KEY built-in
  printf '%-18s %-19s %-52s $%-20s %s\n' deepseek OpenAi https://example.invalid KEY built-in
  exit 0
fi
printf 'harnessd'; printf ' %q' "$@"; printf '\n'
# **What the launcher gave this child**, for the open-file cases below: a child's limits are
# its parent's, so this is the only honest way to see what the launcher raised.
printf 'openfiles %s\n' "$(ulimit -Sn)"
printf 'openfiles-hard %s\n' "$(ulimit -Hn)"
STUB
cp "$T/bin/harnessd" "$T/bin/letibot-tui"
chmod +x "$T/bin/harnessd" "$T/bin/letibot-tui"
# The resolver's answer, as `bridge::daemon::resolve` gives it: the launcher asks
# `letibot-multi where DIR --json` for a folder's key and socket. This is the stub's copy of the
# rule; `where.rs` holds the launcher to the real binary.
cat > "$T/bin/where-json" << 'STUB'
#!/usr/bin/env bash
d="$(cd "$1" && pwd -P)" || exit 1
top="$(git -C "$d" rev-parse --show-toplevel 2> /dev/null)" && d="$(cd "$top" && pwd -P)"
if command -v sha256sum > /dev/null 2>&1; then sum=(sha256sum); else sum=(shasum -a 256); fi
key="$(printf '%s' "$d" | "${sum[@]}" | cut -c1-12)"
proto=null
[ -f "$(dirname "$0")/../stub-protocol" ] && proto="$(cat "$(dirname "$0")/../stub-protocol")"
printf '{"folder":"%s","live":false,"project":"%s","protocol":%s,"socket":"%s","this_build":36}\n' \
  "$d" "$key" "$proto" "${LETIBOT_SOCKET:-$XDG_RUNTIME_DIR/letibot/$key.sock}"
STUB
# The multicall: answers the launcher's own `where DIR --json`, prints the argv of anything else.
cat > "$T/bin/letibot-multi.default" << 'STUB'
#!/usr/bin/env bash
if [ "$#" -eq 3 ] && [ "$1" = where ] && [ "$3" = --json ]; then exec "$(dirname "$0")/where-json" "$2"; fi
printf 'letibot-multi'; printf ' %q' "$@"; printf '\n'
[ -z "${LETIBOT_STORE:-}" ] || printf 'store=%s\n' "$LETIBOT_STORE"
STUB
chmod +x "$T/bin/where-json" "$T/bin/letibot-multi.default"
cp "$T/bin/letibot-multi.default" "$T/bin/letibot-multi"

fails=0
# The liveness reader must be on this PATH: `ss` on Linux (`/usr/bin`), `lsof` on macOS
# (`/usr/sbin`). Without it a Mac's launcher sees no socket and every case takes the start branch.
RUN_PATH="/usr/bin:/bin"
for d in /usr/sbin /sbin; do [ -d "$d" ] && RUN_PATH="$RUN_PATH:$d"; done
# The box's room goes somewhere this harness owns. `harnessd`'s `room::socket_path` and the
# launcher's `room_paths` both honour `LETIBOT_ROOM_SOCKET`, so every case here shares one room —
# which is also what a real box has — and nothing touches the operator's data directory.
ROOM_SOCK="$T/room/room.sock"
mkdir -p "$T/room" "$T/xdgdata"
# run NAME PROVIDERS_TOML [ARGS...] -- the launcher's combined output for one case. RUN_STUB_PROPS is
# what the stub `curl` (THE BOX'S LOCAL MODEL section) answers `/props` with; RUN_ENV is extra
# NAME=VALUE pairs for the cases that set a variable, one a line. A SCALAR on purpose: it is
# prefixed to the call, and bash does not carry a prefixed ARRAY assignment into a function (it
# arrives as nothing, measured here), nor will shfmt parse one.
# LANG=C in a case's environment: with no LANG, bash asks CFLocale whenever it resets its locale
# (at startup, after a temporary `LC_ALL=C cmd` as `pid_started` does) and Homebrew's bash 5.3.20
# on this macOS segfaults there (~1 start in 100, rc 139). MEASURED 2026-12-02, model section x10:
# 11 empty outputs without it, none with it.
run() {
  local toml="$1" kv
                   shift
  printf '%s' "$toml" > "$T/home/.config/letibot/providers.toml"
  env_extra=()
  while IFS= read -r kv; do [ -n "$kv" ] && env_extra+=("$kv"); done <<<"${RUN_ENV:-}"
  # Every model file is looked for under $T/models, on every box: one row's default is lab2x1's
  # /build/models, and a case that meant that file's absence was red on that box alone.
  # `env -i` is on purpose: nothing of this harness reaches the launcher. The two leak guards are
  # the exception, because the daemon the launcher starts inherits them and must answer to THIS run.
  (cd "${RUN_WS:-$T/ws}" && env -i PATH="${RUN_PATH_EXTRA:-}$RUN_PATH" HOME="$T/home" XDG_RUNTIME_DIR="$T/run" \
    LBT_OWNER="$LBT_OWNER" LBT_TTL="$LBT_TTL" \
    LETIBOT_BIN="$T/bin" LETIBOT_ENDPOINT= STUB_ARGV="$T/argv.log" STUB_PROPS="${RUN_STUB_PROPS:-}" LANG=C \
    XDG_DATA_HOME="${RUN_XDG_DATA_HOME:-$T/xdgdata}" XDG_CONFIG_HOME="${RUN_XDG_CONFIG_HOME:-}" \
    LETIBOT_PROVIDERS="${RUN_LETIBOT_PROVIDERS:-}" \
    LETIBOT_MODELS_DIR="$T/models" \
    LETIBOT_ROOM_SOCKET="${ROOM_SOCK_OVERRIDE-$ROOM_SOCK}" ROOM_ARGV="$T/room-argv.log" \
    LETIBOT_SCOPE_RUNTIME_MAX="${LETIBOT_SCOPE_RUNTIME_MAX:-}" \
    ${env_extra[@]+"${env_extra[@]}"} \
    "$(command -v bash)" "$LAUNCHER" "$@" 2>&1 < /dev/null)
}
expect() { # expect NAME OUTPUT PATTERN -- the output must match
  if printf '%s' "$2" | grep -qE -- "$3"; then
                                               echo "ok   $1"
  else
       echo "FAIL $1: wanted /$3/ in:"
                                        printf '%s\n' "$2" | sed 's/^/     /'
                                                                               fails=$((fails + 1))
  fi
}
in_order() { # in_order NAME OUTPUT PATTERN... -- each pattern matches a line after the previous one's
  local name="$1" out="$2" at=0 n
  shift 2
  for p in "$@"; do
    n="$(printf '%s\n' "$out" | tail -n +"$((at + 1))" | grep -nE -m1 -- "$p" | cut -d: -f1)"
    if [ -z "$n" ]; then
      echo "FAIL $name: wanted /$p/ after line $at in:"
      printf '%s\n' "$out" | sed 's/^/     /'
      fails=$((fails + 1))
      return
    fi
    at=$((at + n))
  done
  echo "ok   $name"
}
refuse() { # refuse NAME OUTPUT PATTERN -- the output must not match
  if printf '%s' "$2" | grep -qE -- "$3"; then
    echo "FAIL $1: did not want /$3/ in:"
                                           printf '%s\n' "$2" | sed 's/^/     /'
                                                                                  fails=$((fails + 1))
  else echo "ok   $1"; fi
}

# ---------------------------------------------------------------------------------------
# The shell scripts under a stock Mac's bash 3.2. A parse is not enough: `declare -A` is a
# runtime error. BASH32 files are parsed with `/bin/bash -n` and grepped for bash-4 spellings;
# POSIX_SH (`#!/bin/sh`) files are grepped only. A new bash script under `scripts/` goes in BASH32.
# Out of scope: `tests/acceptance/*.sh` (Linux bash 5), `tests/fidelity/serve_oracle.sh`,
# `firecode.layer`. `+=` on an array is bash 3.1 and allowed; an empty-array expansion under
# `set -u` no grep can see, so the `--help` run below covers it.
BASH32="scripts/letibot scripts/leticode scripts/etalon-snapshot scripts/headwatch.sh scripts/migrate-notes.sh scripts/rrun scripts/wire-skew.sh tests/launcher.sh tests/rrun.sh tests/claude-plugin.sh tests/install-gate-build.sh tests/test-changes.sh scripts/tui-reflow-png.sh scripts/check-tmp-leaks.sh scripts/install-codex.sh"
POSIX_SH="scripts/check-dist-names.sh scripts/check-fmt.sh scripts/check-host-runtime.sh scripts/check-provider-models.sh scripts/check-tag.sh scripts/check-test-attrs.sh scripts/check-test-changes.sh scripts/claude-plugin-sync.sh scripts/clippy-gate.sh scripts/gate-at.sh scripts/gate-env.sh scripts/gate-steps.sh scripts/install-gate-build.sh scripts/make-dist.sh scripts/quick-tests.sh scripts/refresh-models-snapshot.sh install.sh"
# The bash-4 spellings as one ERE: `-A`/`-n`/`-g` declarations, `mapfile`, `readarray`,
# `coproc`, `wait -n`, `[[ -v ]]`, `;;&`, `;&`, `&>>`, `|&`, `${x,,}`, `${x^^}`. Literals are
# written with a character class (`map[f]ile`) because this file greps itself.
BASH4_SPELLINGS='declare +-[[:alpha:]]*[An]|local +-[[:alpha:]]*[An]|typeset +-[[:alpha:]]*[An]|declare +-[gn]|local +-[gn]|map[f]ile|readarra[y]|copro[c]|wai[t] -n|\[\[ +-v |\$\{[[:alpha:]_][[:alnum:]_]*(\[[^]]*\])?(,,|\^\^|,|\^)\}|[&]>>|[|]&|;;[&]|;[&][[:space:]]*$'

for f in $BASH32; do
  if /bin/bash -n "$ROOT/$f" 2> "$T/parse.err"; then
    echo "ok   bash-3.2: $f parses under /bin/bash"
  else
    echo "FAIL bash-3.2: $f does not parse under /bin/bash ($(/bin/bash --version | head -1)):"
    sed 's/^/     /' "$T/parse.err"
                                     fails=$((fails + 1))
  fi
done
for f in $BASH32 $POSIX_SH; do
  # A COMMENT may name a spelling (`# we used to declare -A here`); a command may not. The
  # `-v` drops the comment lines, which is also what lets the note above say the words.
  hits="$(grep -nE -- "$BASH4_SPELLINGS" "$ROOT/$f" | grep -vE '^[0-9]+:[[:space:]]*#' || true)"
  if [ -n "$hits" ]; then
    echo "FAIL bash-3.2: $f uses a bash-4 spelling the Mac's /bin/bash does not have:"
    printf '%s\n' "$hits" | sed 's/^/     /'
    fails=$((fails + 1))
  else
    echo "ok   bash-3.2: $f has no bash-4 spelling"
  fi
done
# A script under `scripts/` is in scope by existing: a bash one not in BASH32, or an sh one not
# in POSIX_SH, fails by name, so the lists cannot drift from the directory.
for f in "$ROOT"/scripts/*; do
  [ -f "$f" ] || continue
  rel="scripts/${f##*/}"
  case "$(head -n 1 "$f" 2> /dev/null)" in
    *bash*)
      case " $BASH32 " in
        *" $rel "*) ;;
        *)
           echo "FAIL bash-3.2: $rel names bash and is not in BASH32 — add it to the guard"
                                                                                               fails=$((fails + 1))
                                                                                                                    ;;
      esac
           ;;
    # `*bin/sh*` and not `*sh`: a `#!/usr/bin/env zsh` is a shell script of a third kind,
    # and this guard is about the two the launchers and the installer are written in.
    *bin/sh*)
      case " $POSIX_SH " in
        *" $rel "*) ;;
        *)
           echo "FAIL bash-3.2: $rel is a /bin/sh script and is not in POSIX_SH — add it to the guard"
                                                                                                          fails=$((fails + 1))
                                                                                                                               ;;
      esac
           ;;
  esac
done
# A script nobody can run is not a check. The lists above are each file's documented
# invocation, and a mode that drifts to 644 makes `tests/launcher.sh` fail with Permission
# denied before a case runs - which is exactly how this file's own bit went missing.
for f in $BASH32 $POSIX_SH; do
  if [ -x "$ROOT/$f" ]; then
    echo "ok   modes: $f is executable"
  else
    echo "FAIL modes: $f is not executable - a script nobody can run is not a check"
    fails=$((fails + 1))
  fi
done
# A run, not only a parse: `--help` reaches argument handling and the array expansions without
# a daemon, in the same scrubbed environment as the cases above.
help_out="$( (cd "$T/ws" && env -i PATH="$RUN_PATH" HOME="$T/home" XDG_RUNTIME_DIR="$T/run" \
  LETIBOT_BIN="$T/bin" /bin/bash "$LAUNCHER" --help) 2>&1 )"
if printf '%s' "$help_out" | grep -q "one command to start chatting"; then
  echo "ok   bash-3.2: /bin/bash scripts/letibot --help runs on the Mac's bash"
else
  echo "FAIL bash-3.2: /bin/bash scripts/letibot --help did not run:"
  printf '%s\n' "$help_out" | sed 's/^/     /'
                                                fails=$((fails + 1))
fi

LOCAL_HOME_ONLY='[model."local.flash"]
url = "http://127.0.0.1:59997"
model = "qwen-3.8-flash-next"
'
DEFAULT_ONLY='[deepseek]

[default]
provider = "deepseek"
'
out="$(run "$DEFAULT_ONLY" "one question")"
refuse "a [default] provider with no local model block is not refused" "$out" "no endpoint for this run"
expect "  ...and the daemon is started" "$out" "^harnessd "
refuse "  ...with no local endpoint invented for it" "$out" "--endpoint"
# A MODE IS THE STORE'S, NOT THE LAUNCHER'S: `--mode writes-allowed` was passed on every start and
# overrode every project's `automode` row, sending each bash call to a head that is often not
# attached (and failing closed when it is not). Nothing is passed unless the person asks.
refuse "  ...and no --mode, so the project's stored mode (automode) is the one in force" "$out" \
  "^harnessd .*[ ]--mode([ ]|$)"
out="$(run "$DEFAULT_ONLY" --mode automode "one question")"
expect "  ...and an explicit --mode still reaches the daemon" "$out" "--mode automode( |$)"

# a_one_shot_with_model_runs_that_model_or_refuses: harnessd reads a bare `--model` as the
# local binding, so a provider's model must be passed as the provider's, not dropped.
ONESHOT_MODELS='[deepseek]

[glm]

[model."local-x"]
url = "http://127.0.0.1:9/v1"

[default]
provider = "deepseek"
'
out="$(run "$ONESHOT_MODELS" --model glm/glm-5.1 "one question")"
expect "a_one_shot_with_model_runs_that_model_or_refuses: provider/model names both" "$out" "^harnessd .*--provider glm --model glm-5\.1( |$)"
out="$(run "$ONESHOT_MODELS" --model glm "one question")"
expect "  ...a provider's name is that provider" "$out" "^harnessd .*--provider glm( |$)"
refuse "  ...and not a local binding" "$out" "--model glm( |$)"
out="$(run "$ONESHOT_MODELS" --model deepseek-chat "one question")"
expect "  ...a bare model is the default provider's" "$out" "^harnessd .*--provider deepseek --model deepseek-chat( |$)"
out="$(run "$ONESHOT_MODELS" --model local-x "one question")"
expect "  ...a local model under a default provider refuses with the key" "$out" "local-x is a local model.*\[default\] provider"
refuse "  ...and nothing runs" "$out" "^harnessd "

out="$(run "$DEFAULT_ONLY" --status)"
expect "--status says there is no local home rather than refusing" "$out" "^local +none"

# The providers file is the daemon's (`letibot_paths::config_dir`): XDG_CONFIG_HOME when absolute,
# and no LETIBOT_PROVIDERS, which no Rust reader honours.
mkdir -p "$T/xdgconfig/letibot"
printf '%s' "$LOCAL_HOME_ONLY" > "$T/xdgconfig/letibot/providers.toml"
out="$(RUN_XDG_CONFIG_HOME="$T/xdgconfig" run '' "one question")"
expect "the launcher reads XDG_CONFIG_HOME's providers.toml, as the daemon does" "$out" "--endpoint 127.0.0.1:59997( |$)"
out="$(RUN_LETIBOT_PROVIDERS="$T/xdgconfig/letibot/providers.toml" run '' --status)"
expect "  ...and LETIBOT_PROVIDERS is not a second file" "$out" "in $T/home/\.config/letibot/providers\.toml"
out="$(RUN_XDG_CONFIG_HOME="relative" run '' --status)"
expect "  ...and a relative XDG_CONFIG_HOME is unset" "$out" "in $T/home/\.config/letibot/providers\.toml"

# The readers follow `keys::parse_file`: a comment after a header or a value, and a block that
# is split in two, are read as the daemon reads them.
out="$(run '[deepseek]

[default] # where turns go
provider = "deepseek" # mine
' --model deepseek-chat "one question")"
expect "a commented [default] is still the default" "$out" "^harnessd .*--provider deepseek --model deepseek-chat( |$)"
out="$(run '[model."local.flash"]
url = "http://127.0.0.1:59996"

[deepseek]

[model."local.flash"]
model = "qwen-3.8-flash-next"
' "one question")"
expect "a block split in two is one block" "$out" "--endpoint 127.0.0.1:59996( |$)"

# ---------------------------------------------------------------------------------------
# HELP AND MISTAKES, WHICH NEED NO DAEMON.
# `--help` after a verb is that verb's page, and a missing argument is named. Asserted as shape:
# non-zero exit, the mistake named, the verb's page named, no wall of text.
refusal() { # refusal NAME RC OUTPUT FIRST SECOND -- a mistake, in two lines and no wall
  local name="$1" rc="$2" out="$3" first="$4" second="$5" why=""
  if [ "$rc" -eq 0 ]; then
                           why="exited 0"
  elif ! printf '%s\n' "$out" | grep -qE -- "$first"; then
                                                           why="wanted /$first/ as the first line"
  elif ! printf '%s\n' "$out" | grep -qE -- "$second"; then
                                                            why="wanted /$second/ after it"
  elif printf '%s\n' "$out" | grep -q "one command to start chatting"; then
                                                                            why="printed the usage wall"
  fi
  if [ -z "$why" ]; then
                         echo "ok   $name"
  else
    echo "FAIL $name: $why in:"
                                 printf '%s\n' "$out" | sed 's/^/     /'
                                                                          fails=$((fails + 1))
  fi
}

# --- `--effort` takes the one scale harnessd takes, and nothing else ---------------------
for level in off low medium high max; do
  out="$(run "$DEFAULT_ONLY" --effort "$level" "one question")"
  expect "--effort $level reaches the daemon" "$out" "^harnessd .*--effort $level( |\$)"
done
out="$(run "$DEFAULT_ONLY" --effort xhigh "one question")"
expect "--effort xhigh is refused naming the five words" "$out" "off, low, medium, high, max"
refuse "  ...and no daemon is started for it" "$out" "^harnessd "

# --- a verb left without its argument: what is missing, and where that verb is explained ---
for spec in "a session with no id|--session|ID" "a handover with no session|--handover|SESSION DIR" \
  "a revert with no backup|--revert|TRANSCRIPT BACKUP" "a note with no text|--note|TRANSCRIPT TEXT" \
  "a reattach with no id|--reattach|ID"; do
  name="${spec%%|*}"
                      rest="${spec#*|}"
                                         verb="${rest%%|*}"
                                                             what="${rest#*|}"
  out="$(run "$DEFAULT_ONLY" "$verb")"
                                        rc=$?
  refusal "$name names the $what and the verb's help" "$rc" "$out" \
    "^letibot: $verb needs $what" "run \`letibot $verb --help\`"
done

# The session verbs, and their old flags, which are refused under the new spelling.
for spec in "session delete|ID" "session show|ID" "session unarchive|ID" \
  "session rename|ID \[TITLE\]" "session archive|ID \[REASON\]" \
  "--delete|session delete needs ID" "--rename|session rename needs ID"; do
  verb="${spec%%|*}"
  what="${spec#*|}"
  # shellcheck disable=SC2086 # the verb is two words on purpose
  out="$(run "$DEFAULT_ONLY" $verb)"
  rc=$?
  case "$verb" in
    --*) refusal "$verb with no id is refused as its new spelling" "$rc" "$out" \
      "^note: .letibot $verb. is now" "$what" ;;
    *) refusal "$verb with no id names the $what and the verb's help" "$rc" "$out" \
      "^letibot: $verb needs $what" "run \`letibot $verb --help\`" ;;
  esac
done

# --- and `attach`, which has two words to be left without --------------------------------
out="$(run "$DEFAULT_ONLY" attach)"
                                     rc=$?
refusal "attach with no source names the source" "$rc" "$out" \
  "^letibot: attach needs a source" "letibot attach github <org\\|owner/repo>"
out="$(run "$DEFAULT_ONLY" attach github)"
                                            rc=$?
refusal "attach with no scope names the scope" "$rc" "$out" \
  "^letibot: attach needs a scope" "letibot attach github <org\\|owner/repo>"
out="$(run "$DEFAULT_ONLY" attach gitlab stroppy-io)"
                                                       rc=$?
refusal "attach with another source names the one it knows" "$rc" "$out" \
  "^letibot: attach knows one source and it is \`github\`, not gitlab" \
  "letibot attach github <org\\|owner/repo>"

# --- a flag nobody has, and a directory that is not there --------------------------------
out="$(run "$DEFAULT_ONLY" --halp)"
                                     rc=$?
refusal "an unknown flag is named, not run as a prompt" "$rc" "$out" \
  "^letibot: unknown flag: --halp" "letibot --help"

# A REMOVED FLAG FAILS NAMING ITS REPLACEMENT: the four this release deleted.
# Dying here rather than falling through to the one-shot is the difference between a script
# learning where the flag went and a billed turn answering a sentence nobody asked.
for spec in "--daemons|--ls" "--flash|\[default\] model" "--writes|writes-allowed" "--bash|--no-bash"; do
  flag="${spec%%|*}"
                     want="${spec#*|}"
  out="$(run "$DEFAULT_ONLY" "$flag")"
                                        rc=$?
  refusal "$flag is refused by name, with what replaced it" "$rc" "$out" \
    "^letibot: $flag is not a flag any more" "$want"
done

# A SETTING WITH A CONFIG KEY SAYS WHICH KEY — one line on stderr, and the flag still works
# for this release. `--provider` with no value is the cheapest way to read the notice.
out="$(run "$DEFAULT_ONLY" --provider)"
expect "--provider names the key it now lives at" "$out" \
  "\[default\] provider.*providers\.toml"
expect "  ...and --help all lists it under the settings that live in a file" \
  "$(run "$DEFAULT_ONLY" --help all)" "SETTINGS THAT LIVE IN A FILE"
out="$(run "$DEFAULT_ONLY" --stop /no/such/folder)"
                                                     rc=$?
refusal "--stop with a directory that is not there says so" "$rc" "$out" \
  "^letibot: no such directory: /no/such/folder" "letibot --ls"

# --- a daemon that is not running: what is missing, and the command that starts one ------
out="$(run "$DEFAULT_ONLY" --attach)"
                                       rc=$?
refusal "--attach with no daemon says so and names the command that starts one" "$rc" "$out" \
  "^letibot: no harnessd for" "run \`letibot\` there to start one"

# --- a verb's own page, not the wall ------------------------------------------------------
for spec in "--delete|letibot session delete ID" "--session|letibot --session ID" \
  "--rename|letibot session rename ID" "--sessions|letibot session list" "--migrate|--to HOST" "--reattach|letibot --reattach SESSION" \
  "--stop|--force" "--restart|letibot --restart" "--room|--stop" "--handover|letibot --handover SESSION DIR" \
  "--note-continued|letibot --note-continued" "--list-claude|letibot --list-claude" \
  "--ls|letibot --ls" "--attach|letibot --attach" \
  "--status|letibot --status" "--where|letibot --where [FOLDER]" "attach|letibot attach github"; do
  verb="${spec%%|*}"
                      want="${spec#*|}"
  out="$(run "$DEFAULT_ONLY" "$verb" --help)"
                                               rc=$?
  if [ "$rc" -ne 0 ]; then
    echo "FAIL $verb --help exited $rc:"
                                          printf '%s\n' "$out" | sed 's/^/     /'
                                                                                   fails=$((fails + 1))
  elif ! printf '%s\n' "$out" | grep -qF -- "$want"; then
    echo "FAIL $verb --help should say '$want':"
                                                  printf '%s\n' "$out" | sed 's/^/     /'
                                                                                           fails=$((fails + 1))
  elif ! printf '%s\n' "$out" | grep -q "example"; then
    echo "FAIL $verb --help gives no example:"
                                                printf '%s\n' "$out" | sed 's/^/     /'
                                                                                         fails=$((fails + 1))
  elif printf '%s\n' "$out" | grep -q "one command to start chatting"; then
    echo "FAIL $verb --help printed the wall instead of its own page"
                                                                       fails=$((fails + 1))
  else echo "ok   $verb --help is that verb's page, with an example"; fi
done

# --- and the wall itself lists every verb it answers for ----------------------------------
# `--help` IS THE DAILY SET; `--help all` IS THE REST, so both pages are walked:
# a flag this parser reads and no page names is the same disagreement from the other side.
out="$(run "$DEFAULT_ONLY" --help all)"
for verb in --continue --session --sessions --new --rename --delete --migrate --reattach \
  --handover --note --note-continued --revert --list-claude --stop --restart --room --status \
  --ls --attach --glm --provider --host --vm --tsv \
  --web-fetch --no-web-fetch --effort --vm-copy --listen --where \
  --list --list-all --claude-sessions --no-bash --providers; do
  if printf '%s\n' "$out" | grep -q -- "$verb"; then
                                                     echo "ok   --help all names $verb"
  else
       echo "FAIL --help all does not name $verb, which the launcher accepts"
                                                                           fails=$((fails + 1))
  fi
done

# No provider, no local model block, nothing serving: started, not refused. The daemon
# keeps its own default endpoint, and is handed no vocabulary to send ids from — a daemon with
# no model chosen refuses a TURN by name, and the head's chooser is the way on.
out="$(run '' "one question")"
refuse "no provider and no local model block is not refused" "$out" "no endpoint for this run"
refuse "  ...nor refused for nothing serving" "$out" "nothing serving"
expect "  ...and the daemon is started" "$out" "^harnessd "
refuse "  ...with no endpoint invented for it" "$out" "--endpoint"
refuse "  ...and no vocabulary to send ids from" "$out" "--vocab"

out="$(run '' --status)"
refuse "--status with no provider and no home reports rather than refusing" "$out" "no endpoint for this run"
expect "  ...and says a model is asked for" "$out" "^local +none.*asks for a model on first use"

# A model asked for by name with no home is SAID, and still started — the flag meant
# something the file does not carry, which is worth a sentence and not a refusal.
out="$(run '' --dense "one question")"
expect "a flag's model with no home is named" "$out" "no endpoint for this run: --dense asked"
expect "  ...and the daemon is started anyway" "$out" "^harnessd "

# A `--model` NAMING A DOOR IS A PROVIDER RUN, AND THE ASK IS A FUNCTION. The launcher does not
# carry a list of doors: it asks the binary (`harnessd --providers`). That ask sat at a line above
# the function answering it, so `--model glm` printed "door_named: command not found" and then
# resolved `glm` as a LOCAL model -- the turns went to a local server that has no such model, or
# the run was told it had no endpoint. The stub answers `--providers`, so what is checked here is
# the launcher's own reading of the answer.
out="$(run '' --model glm "one question")"
refuse "a --model naming a door asks without a missing function" "$out" "command not found"
refuse "  ...and is not resolved as a local model" "$out" "no endpoint for this run"
expect "  ...and the door is the one-shot's provider" "$out" "^harnessd .*--provider glm( |$)"
refuse "  ...and not a local binding" "$out" "--model glm( |$)"
# `door/MODEL` asks the same question of the same function, by the left half.
out="$(run '' --model deepseek/deepseek-chat "one question")"
refuse "a door/MODEL pair asks the same question, the same way" "$out" "command not found"
refuse "  ...and is not resolved locally either" "$out" "no endpoint for this run"
expect "  ...and names the door and the model it was given" "$out" \
  "^harnessd .*--provider deepseek --model deepseek-chat( |$)"
# And a name no door answers is still a local model: the question is asked, its answer decides.
out="$(run '' --model not-a-door "one question")"
expect "a name no door answers is looked up as a model" "$out" "no endpoint for this run: --model not-a-door asked"
refuse "  ...and the ask is not a missing function" "$out" "command not found"

# THE LAUNCHER RAISES THE OPEN-FILE LIMIT, AND ITS CHILD IS WHAT SHOWS IT.
# Darwin's soft 256 is too few for the daemon, and only the parent can raise it. A child sees at
# least the request, or the launcher names both numbers. The hard limit is untouched, and a soft
# limit already above the request is left alone. The request is read from the launcher.
asked="$(sed -n 's/^OPEN_FILES_WANTED=\([0-9][0-9]*\).*/\1/p' "$LAUNCHER" | head -1)"
# limit_case NAME SOFT OUTPUT — rule 1, once, for the one-shot path and the daemon path.
limit_case() { # limit_case NAME SOFT OUTPUT
  local name="$1" soft="$2" out="$3" ok=0
  case "$soft" in
    '')  ok=0 ;;
    *[!0-9]*) ok=1 ;; # `unlimited`
    *) if [ "$soft" -ge "$asked" ]; then ok=1; fi ;;
  esac
  if [ "$ok" = 1 ]; then
    echo "ok   $name: a child of the launcher gets $soft open files (it asked for $asked)"
  elif printf '%s' "$out" | grep -qE "open files: got [0-9]+, not the $asked asked for"; then
    echo "ok   $name: this box gave less than $asked, and the launcher SAID so"
  else
    echo "FAIL $name: a child got '${soft:-nothing}' open files, the launcher asked for $asked,"
    echo "     and nothing said so:"
    printf '%s\n' "$out" | sed 's/^/     /'
    fails=$((fails + 1))
  fi
}
if [ -z "$asked" ]; then
  echo "FAIL the launcher no longer assigns OPEN_FILES_WANTED=<n>, so this case cannot ask it"
  fails=$((fails + 1))
else
  out="$(run "$DEFAULT_ONLY" "one question")"
  limit_case "the launcher raises the open-file limit for the daemon it starts" \
    "$(printf '%s\n' "$out" | sed -n 's/^openfiles //p' | head -1)" "$out"
  # The HARD limit must be exactly what this shell has, because the launcher runs as this
  # shell's child (`env -i` carries no rlimits): anything else means the raise moved it too.
  own_hard="$(ulimit -Hn 2> /dev/null || true)"
  child_hard="$(printf '%s\n' "$out" | sed -n 's/^openfiles-hard //p' | head -1)"
  if [ "$child_hard" = "$own_hard" ]; then
    echo "ok   ...and the HARD limit is left where the box set it ($own_hard)"
  else
    echo "FAIL the launcher moved the HARD open-file limit: $own_hard -> ${child_hard:-nothing}"
    fails=$((fails + 1))
  fi
  # Never lower one. A shell already above the request keeps its own number.
  higher=$((asked + 1000))
  if ( ulimit -Sn "$higher" ) > /dev/null 2>&1; then
    out="$( ulimit -Sn "$higher" && run "$DEFAULT_ONLY" "one question" )"
    soft="$(printf '%s\n' "$out" | sed -n 's/^openfiles //p' | head -1)"
    if [ "$soft" = "$higher" ]; then
      echo "ok   ...and a soft limit already above the request ($higher) is left alone"
    else
      echo "FAIL a soft limit of $higher was changed to '${soft:-nothing}' by the launcher"
      fails=$((fails + 1))
    fi
  else
    echo "skip the never-lower case: this box's hard limit will not give $higher"
    echo "     NOTHING WAS CHECKED about lowering — that is a fact about this box."
  fi
fi

# `--host NAME` is forwarded to the daemon, which resolves the name against `hosts.toml`. The
# launcher passes the pair through intact and consumes the value so it is not the prompt.
out="$(run '' --host lab2x1 "one question")"
expect "--host is passed to the daemon with its name" "$out" "^harnessd .*--host lab2x1"
refuse "  ...and the name is not taken for the prompt" "$out" "--prompt lab2x1"

LOCAL='[model."local.flash"]
url = "http://127.0.0.1:59999"
model = "qwen-3.8-flash-next"

[default]
provider = "deepseek"
'
out="$(run "$LOCAL" "one question")"
expect "a local model with a home passes its endpoint on" "$out" "--endpoint 127.0.0.1:59999"

# The health gate is gone too: a home whose server is not answering, and no provider —
# what died on *"nothing serving on …"* (or asked *"1) deepseek 2) glm 3) grok"* at a
# terminal). Nothing listens on 59999 here.
LOCAL_ONLY='[model."local.flash"]
url = "http://127.0.0.1:59999"
model = "qwen-3.8-flash-next"
'
out="$(run "$LOCAL_ONLY" "one question")"
refuse "a home with nothing serving and no provider is not refused" "$out" "nothing serving"
expect "  ...and the daemon is started on that home" "$out" "^harnessd .*--endpoint 127.0.0.1:59999"

# THE BOX'S LOCAL MODEL IS THE FILE'S, NOT A CONSTANT. lab2x1 switched its box model to darwin
# (darwin.service on 8083, `[model."local.darwin"]` alias `darwin-180b`, `[default] model` naming it)
# and `letibot` there still bound `--model qwen-3.8-flash-next`: the default was a constant, and the
# endpoint lookup ran for the CONSTANT, so `/props` was never asked on a box with no block for it.
# The order that wins, each pinned below: a flag (--model, --glm, --dense) > $LETIBOT_MODEL > what
# the server at the resolved endpoint says it serves (/props) > `[default] model` when it names a
# declared local model > the one [model."local.*"] block > the constant. A server answers through a
# stub `curl` that prints $STUB_PROPS for `/props` (and answers `/health` when it is set), so these
# cases need nothing listening, on any box.
mkdir -p "$T/curlbin"
cat >"$T/curlbin/curl" <<'STUB'
#!/usr/bin/env bash
# The launcher calls it as `curl -sf -m N URL`: the URL is the last argument.
for url; do :; done
case "$url" in
  */props) [ -n "${STUB_PROPS:-}" ] && { printf '%s\n' "$STUB_PROPS"; exit 0; }; exit 22 ;;
  */health) [ -n "${STUB_PROPS:-}" ] && exit 0; exit 22 ;;
esac
exit 22
STUB
chmod +x "$T/curlbin/curl"
CURLB="$T/curlbin:"
PROPS_DARWIN='{"model_path":"/build/models/POCKET-Darwin-180B/POCKET-Darwin-180B-UD-Q4_K_XL-00001-of-00004.gguf","model_alias":"darwin-180b"}'
PROPS_UNKNOWN='{"model_path":"/srv/mystery-7b/mystery-7b-Q4.gguf","model_alias":"mystery-7b"}'

# (b) With no local model in the file, the constant stands -- and with no file at all.
out="$(run "$DEFAULT_ONLY" "one question")"
expect "with no local model in the file, the constant stands" "$out" "--model qwen-3\.8-flash-next( |$)"
out="$(run '' "one question")"
expect "  ...and with no file at all" "$out" "--model qwen-3\.8-flash-next( |$)"

# The one [model."local.*"] block: a box that declares a single local model means it, and the
# table's row for its alias gives the dialect and vocabulary (a file naming glm-5.3-flash means
# GLM's template). The server is silent here, so nothing but the alias could have said glm.
ONE_LOCAL='[model."local.glm"]
url = "http://127.0.0.1:8080"
model = "glm-5.3-flash"
'
out="$(RUN_PATH_EXTRA="$CURLB" run "$ONE_LOCAL" "one question")"
expect "the one [model.\"local.*\"] block is the default when [default] names no local model" "$out" \
  "^harnessd --dialect glm --model glm-5\.3-flash .*--endpoint 127\.0\.0\.1:8080( |$)"

# Two blocks are a choice the file has not made: the constant stands, on the constant's own home.
TWO_LOCAL='[model."local.glm"]
url = "http://127.0.0.1:8080"
model = "glm-5.3-flash"

[model."local.flash"]
url = "http://127.0.0.1:59999"
model = "qwen-3.8-flash-next"
'
out="$(RUN_PATH_EXTRA="$CURLB" run "$TWO_LOCAL" "one question")"
expect "two local blocks and no [default]: the constant stands, on its own home" "$out" \
  "^harnessd --dialect qwen --model qwen-3\.8-flash-next .*--endpoint 127\.0\.0\.1:59999( |$)"

# (a) `[default] model` naming a declared local model is lab2x1's own shape (four blocks there), and
# wins over all of them: the daemon is bound to darwin with Qwen's dialect, on darwin's port.
DARWIN_FILE='[deepseek]
key = "sk-x"

[provider.darwin]
protocol = "chat-completions"
url = "http://127.0.0.1:8083/v1"
model = "darwin-180b"

[default]
model = "darwin-180b"
provider = "darwin"

[model."local.glm"]
url = "http://127.0.0.1:8080"
model = "glm-5.3-flash"

[model."local.darwin"]
url = "http://127.0.0.1:8083"
model = "darwin-180b"
'
out="$(RUN_PATH_EXTRA="$CURLB" run "$DARWIN_FILE" "one question")"
expect "a [default] model naming a declared local model is what the daemon is bound to" "$out" \
  "^harnessd --dialect qwen --model darwin-180b .*--endpoint 127\.0\.0\.1:8083( |$)"
refuse "  ...and not the constant" "$out" "--model qwen-3\.8-flash-next( |$)"
out="$(RUN_PATH_EXTRA="$CURLB" RUN_ENV="LETIBOT_MODEL=glm-5.3-flash" run "$DARWIN_FILE" "one question")"
expect "  ...and \$LETIBOT_MODEL still wins over it" "$out" "--model glm-5\.3-flash .*--endpoint 127\.0\.0\.1:8080( |$)"
refuse "  ...and the file's choice is not the model then" "$out" "--model darwin-180b( |$)"

# A `[default]` naming a CLOUD door's model is about the turns, not the local vocabulary: with one
# local block beside it, that block is still the default (the constant's own alias here, so the
# proof is that nothing is refused and the home is the block's).
DEFAULT_CLOUD_MODEL='[deepseek]

[default]
provider = "deepseek"
model = "deepseek-chat"

[model."local.flash"]
url = "http://127.0.0.1:59999"
model = "qwen-3.8-flash-next"
'
out="$(RUN_PATH_EXTRA="$CURLB" run "$DEFAULT_CLOUD_MODEL" "one question")"
expect "a [default] naming a cloud model leaves the one local block the default" "$out" \
  "^harnessd .*--model qwen-3\.8-flash-next .*--endpoint 127\.0\.0\.1:59999( |$)"
refuse "  ...and is no refusal" "$out" "no endpoint for this run"

# Every model file is looked for under LETIBOT_MODELS_DIR, which `run` sets to $T/models: a row's
# shard 1 is the vocabulary there, and is not found where a box keeps it by default (~/models).
mkdir -p "$T/models/qwen3.8-flash-next" "$T/home/models/qwen3.8-flash-next"
: >"$T/models/qwen3.8-flash-next/Qwen3.8-Flash-Next-UD-Q6_K_XL-00001-of-00006.gguf"
: >"$T/home/models/qwen3.8-flash-next/Qwen3.8-Flash-Next-UD-Q6_K_XL-00001-of-00006.gguf"
out="$(RUN_PATH_EXTRA="$CURLB" run "$LOCAL_HOME_ONLY" "one question")"
expect "a model's file is the vocabulary under LETIBOT_MODELS_DIR, wherever the box keeps its own" "$out" \
  "--vocab $T/models/qwen3\.8-flash-next/Qwen3\.8-Flash-Next-UD-Q6_K_XL-00001-of-00006\.gguf( |$)"
refuse "  ...and not under the home's models, where it is too" "$out" "--vocab $T/home/models"
rm -rf "$T/models" "$T/home/models"

# (c) What the server SAYS wins over the file: the block names flash-next on 59997, the server on it
# names POCKET-Darwin -- darwin's row: alias darwin-180b, dialect qwen. Its vocab is darwin's own
# shard 1, looked for under LETIBOT_MODELS_DIR like every row's: not there, so none is passed; the
# Qwen apparatus variable names another copy of the same tokenizer.
out="$(RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_DARWIN" run "$LOCAL_HOME_ONLY" "one question")"
expect "a /props model_path of POCKET-Darwin maps to its row: --model darwin-180b, dialect qwen" "$out" \
  "^harnessd --dialect qwen --model darwin-180b .*--endpoint 127\.0\.0\.1:59997( |$)"
refuse "  ...and not to the block's flash-next" "$out" "--model qwen-3\.8-flash-next( |$)"
refuse "  ...and no vocab is invented for it where its file is not" "$out" "--vocab( |$)"
mkdir -p "$T/models/POCKET-Darwin-180B"
: >"$T/models/POCKET-Darwin-180B/POCKET-Darwin-180B-UD-Q4_K_XL-00001-of-00004.gguf"
out="$(RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_DARWIN" run "$LOCAL_HOME_ONLY" "one question")"
expect "  ...and its shard 1 under LETIBOT_MODELS_DIR is the vocabulary it is bound with" "$out" \
  "--vocab $T/models/POCKET-Darwin-180B/POCKET-Darwin-180B-UD-Q4_K_XL-00001-of-00004\.gguf( |$)"
rm -rf "$T/models"
: >"$T/qwen-vocab.gguf"
out="$(RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_DARWIN" RUN_ENV="LETIBOT_VOCAB_GGUF=$T/qwen-vocab.gguf" run "$LOCAL_HOME_ONLY" "one question")"
expect "  ...and LETIBOT_VOCAB_GGUF names the Qwen tokenizer it is bound with" "$out" "--vocab $T/qwen-vocab\.gguf( |$)"

# A model_path with no row is REFUSED -- by name, with the path and every row the table knows --
# and only where a daemon is about to be started on it. Read as qwen, that server would get
# token ids from the wrong tokenizer, and every turn would come back http 400.
out="$(RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_UNKNOWN" run "$LOCAL_HOME_ONLY" "one question")"
expect "a /props model_path with no row is refused" "$out" "has no row for"
expect "  ...naming the path it was given" "$out" "model_path = /srv/mystery-7b/mystery-7b-Q4\.gguf"
expect "  ...and darwin's row among the ones it knows" "$out" "darwin-180b +dialect qwen +model_path ~ \*pocket-darwin\*"
expect "  ...and why" "$out" "wrong tokenizer"
expect "  ...and the way past it" "$out" "LETIBOT_DIALECT, LETIBOT_MODEL and LETIBOT_VOCAB"
refuse "  ...and nothing is started on it" "$out" "^harnessd "
# The env vars are the way past it for one run: said by hand, the same server is started on -- the
# block's own alias by hand, since $LETIBOT_MODEL is also what the home is looked up for.
out="$(RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_UNKNOWN" RUN_ENV="LETIBOT_MODEL=qwen-3.8-flash-next
LETIBOT_DIALECT=qwen
LETIBOT_VOCAB=$T/qwen-vocab.gguf" run "$LOCAL_HOME_ONLY" "one question")"
expect "  ...and said by hand, the same server is started on" "$out" \
  "^harnessd --dialect qwen --model qwen-3\.8-flash-next --endpoint 127\.0\.0\.1:59997 .*--vocab $T/qwen-vocab\.gguf( |$)"
refuse "  ...and not refused" "$out" "has no row for"
# A status and a stop are not a start: the first names the server as itself (not as the
# constant's dialect), and neither is refused.
out="$(RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_UNKNOWN" run "$LOCAL_HOME_ONLY" --status)"
expect "--status names a server with no row as itself, not as the constant's dialect" "$out" \
  "^local +127\.0\.0\.1:59997 ok  \(serving /srv/mystery-7b/mystery-7b-Q4\.gguf -- no row"
expect "  ...and says a start on it would be refused" "$out" "start on it is refused"
refuse "  ...and is not refused itself" "$out" "Nothing was started"
out="$(RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_UNKNOWN" run "$LOCAL_HOME_ONLY" --stop)"
expect "--stop with such a server is not refused either" "$out" "^no daemon for"
refuse "  ...and says nothing about rows" "$out" "no row for"
# With a provider answering the turns the local server is the vocabulary only, so an unknown one
# is not a start on it: said nothing, started.
out="$(RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_UNKNOWN" run "$LOCAL" "one question")"
expect "a [default] provider answering the turns: an unknown local server is not refused" "$out" \
  "^harnessd --dialect qwen --model qwen-3\.8-flash-next .*--endpoint 127\.0\.0\.1:59999( |$)"
refuse "  ...and nothing is said about rows" "$out" "no row for"

# ---------------------------------------------------------------------------
# A daemon that is LISTENING but speaks another protocol is refused with the sentence naming the
# way out, not handed a head that dies on the bare refusal. Needs a socket really listening
# (`live` is `ss`, since a stopping daemon unlinks the file) and a head that refuses as an older one.
key12() { if command -v sha256sum > /dev/null 2>&1; then sha256sum; else shasum -a 256; fi | cut -c1-12; }
if command -v python3 > /dev/null 2>&1; then
  cat > "$T/bin/letibot-tui" << 'STUB'
#!/usr/bin/env bash
for a in "$@"; do
  if [ "$a" = "--probe" ]; then
    echo "letibot-tui: the daemon refused the attach: protocol version 36, this daemon speaks 22" >&2
    exit 1
  fi
done
echo "letibot-tui: THE HEAD RAN"
STUB
  chmod +x "$T/bin/letibot-tui"
  WS_P="$(cd "$T/ws" && pwd -P)"
  # `$T/run/letibot`, not `$T/run`: the launcher's RUNDIR is `$XDG_RUNTIME_DIR/letibot`.
  mkdir -p "$T/run/letibot"
  SOCK_P="$T/run/letibot/$(printf '%s' "$WS_P" | key12).sock"
  python3 -c 'import socket, sys, time
s = socket.socket(socket.AF_UNIX)
s.bind(sys.argv[1])
s.listen(2)
time.sleep(120)' "$SOCK_P" &
  _listener=$!
  sleep 0.3

  # Can this box show the launcher a listening socket at all? Asked with the launcher's own
  # reader first, so a harness that cannot answer skips loudly instead of reporting failures.
  listens() { # listens SOCKET-PATH
    if [ "$(uname -s)" = Darwin ]; then
      lsof -nP -U 2> /dev/null | grep -qF "$1"
    else
      ss -lxH 2> /dev/null | grep -qF "$1"
    fi
  }
  if ! listens "$SOCK_P"; then
    echo "skip the protocol-skew cases: nothing here reports a listening socket"
    echo "     (ss on Linux, lsof on macOS) so the launcher cannot be shown one either."
    echo "     NOTHING WAS CHECKED — this is a fact about the harness, not a pass."
    kill "$_listener" 2> /dev/null || true
  else
    # The number the refusal quotes is ASKED of the resolver (`letibot where --json`), because a
    # daemon that accepts a differing head says nothing about a version in its prose.
    echo 22 > "$T/stub-protocol"
    out="$(run "$DEFAULT_ONLY")"
    expect "a daemon speaking another protocol is refused, not attached to" "$out" "speaks protocol 22 and this build speaks 36"
    expect "  ...and the sentence names the way out" "$out" "letibot --stop"
    expect "  ...and says nothing is lost" "$out" "on disk"
    refuse "  ...and no head is handed to it" "$out" "THE HEAD RAN"

    out="$(run "$DEFAULT_ONLY" --attach)"
    expect "--attach refuses in the same words" "$out" "speaks protocol 22 and this build speaks 36"
    refuse "  ...and does not claim to have attached" "$out" "attached to harnessd"

    rm -f "$T/stub-protocol"
    kill "$_listener" 2> /dev/null || true
  fi
else
  echo "skip the protocol-skew cases: no python3 to listen on a unix socket"
fi

# `pid_started` must read `/proc/<pid>/stat` field 22, not the procfs directory's mtime, which
# is not per-process and equals the start time only for a young process, so only the source can
# show it. Comments are stripped before the grep, since the reader's own comment may quote it.
if grep -v '^[[:space:]]*#' "$LAUNCHER" | grep -q 'stat -c %Y "/proc/'; then
  echo "FAIL a process start time is read from a /proc DIRECTORY's mtime:"
  grep -v '^[[:space:]]*#' "$LAUNCHER" | grep -n 'stat -c %Y "/proc/' | sed 's/^/     /'
  fails=$((fails + 1))
else
  echo "ok   no reader takes a /proc directory's mtime for a process start time"
fi

# A daemon that is still going is WAITED FOR, not started over. A stopping daemon drops its
# socket while finishing its turn, and only the record survives that window. Constructed, not
# raced: the stub listens, so the start path runs its real `live` poll, and goes when let go.
if command -v python3 > /dev/null 2>&1; then
  cat > "$T/bin/harnessd" << 'STUB'
#!/usr/bin/env python3
import os, socket, sys
# Only a start names a socket; the launcher's other calls (a store query) answer and exit.
if "--socket" not in sys.argv:
    print("harnessd", *sys.argv[1:], flush=True)
    sys.exit(0)
p = sys.argv[sys.argv.index("--socket") + 1]
try: os.unlink(p)
except FileNotFoundError: pass
s = socket.socket(socket.AF_UNIX); s.bind(p); s.listen(1)
print("harnessd", *sys.argv[1:], flush=True)
import lbt_stub
lbt_stub.wait()
STUB
  chmod +x "$T/bin/harnessd"

  # The folder as the launcher names it, resolved: macOS `mktemp -d` is under the `/var` symlink
  # and the launcher keys its record by `pwd -P`.
  ws_p="$(cd "$T/ws" && pwd -P)"
  key="$(printf '%s' "$ws_p" | key12)"
  mkdir -p "$T/run/letibot"
  sock="$T/run/letibot/$key.sock"
  # A daemon of THIS folder, on its way out: its argv names our socket, which is how the
  # launcher tells it from a recycled pid that is somebody else's harnessd, and it lives
  # until this test lets it go.
  bash -c 'while [ ! -e "$1" ]; do sleep 0.05; done' _ "$T/let-go" bash --socket "$sock" &
  going=$!
  fake_pid "$going" # unbounded until `let-go` appears, so it is the guard's, not only the case's
  printf '{"pid": %s, "workspace": "%s", "socket": "%s"}' "$going" "$ws_p" "$sock" \
    > "$T/run/letibot/$key.json"

  ( run "$DEFAULT_ONLY" --session s-1 > "$T/going.out" 2>&1 ) &
  launched=$!
  # Let it reach the wait, then let the daemon go. The bound is the point of the case: it
  # must not have started a second daemon in that window. Released on the launcher's own
  # line, not after a fixed sleep: a loaded host reaches the check later than any sleep.
  for _ in $(seq 1 600); do
    grep -q "is still going" "$T/going.out" 2> /dev/null && break
    sleep 0.1
  done
  : > "$T/let-go"
  wait "$launched" 2> /dev/null || true
  out="$(cat "$T/going.out")"
  expect "a daemon that is still going is waited for" "$out" "is still going - waiting for it"
  refuse "  ...and nothing is started over it" "$out" "already served by a live daemon"
  expect "  ...and the session opens once it is gone" "$out" "THE HEAD RAN"

  # No endpoint gate: nothing serving and no provider, and the head runs. A folder of its own,
  # so the waiting case's record is not this one's.
  mkdir -p "$T/bare"
  bare_out="$(RUN_WS="$T/bare" run '')"
  refuse "a bare box is not refused for nothing serving" "$bare_out" "nothing serving"
  refuse "  ...nor asked to pick a provider in the shell" "$bare_out" "1\\) deepseek"
  refuse "  ...nor for a missing model home" "$bare_out" "no endpoint for this run"
  expect "  ...and the head runs" "$bare_out" "THE HEAD RAN"
  # The first start in a folder has no daemon log yet. Reading its size must not print a shell
  # error above the banner (US-53: `wc -c <"$LOG" 2>/dev/null` - the `2>` never covers the `<`).
  refuse "  ...and a first start prints no shell error for the log that is not there yet" \
    "$bare_out" 'No such file or directory'
  bare_key="$(printf '%s' "$(cd "$T/bare" && pwd -P)" | key12)"
  kill "$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' \
    "$T/run/letibot/$bare_key.json" 2> /dev/null | head -1)" 2> /dev/null || true

  # The stub daemon the launcher started is a real one for this case; it does not exit.
  # (Read with the same sed the launcher's own `json_num` is, because that is a function of
  # the launcher and not of this harness.)
  kill "$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' \
    "$T/run/letibot/$key.json" | head -1)" 2> /dev/null || true
  kill "$going" 2> /dev/null || true
else
  echo "skip the going-daemon case: no python3 to listen on a unix socket"
fi

# `--stop --force N` stops daemon N, not this folder's: `--force` before the number must not
# drop it. One record, for another
# folder, numbered 1 by `--ls`; nothing listens anywhere, so the stop finds no daemon THERE.
mkdir -p "$T/other" "$T/run/letibot"
OTHER_P="$(cd "$T/other" && pwd -P)"
rm -f "$T/run/letibot/"*.json
printf '{"workspace": "%s", "socket": "%s", "pid": 999999999}' "$OTHER_P" \
  "$T/run/letibot/$(printf '%s' "$OTHER_P" | key12).sock" \
  > "$T/run/letibot/$(printf '%s' "$OTHER_P" | key12).json"
out="$(run "$DEFAULT_ONLY" --stop --force 1)"
expect "--stop --force N retargets N" "$out" "no daemon for $OTHER_P"
out="$(run "$DEFAULT_ONLY" --stop 1 --force)"
expect "  ...as --stop N --force always did" "$out" "no daemon for $OTHER_P"
out="$(run "$DEFAULT_ONLY" --stop 1 2)"
expect "  ...and two targets are refused" "$out" "takes one daemon"
rm -f "$T/run/letibot/"*.json

# ---------------------------------------------------------------------------
# WHAT A START OPENS, AND WHAT A HEAD'S EXIT MAY NOT DO.
# 1. A plain start passes no `--session`: only `--continue`/`--session` name one. Pinned on argv.
# 2. A head's exit leaves its daemon listening, and `--new` on a live folder starts no second one.
# 3. `--new` with no daemon up asks the head for no second session.
if command -v python3 > /dev/null 2>&1; then
  # A daemon stub that LISTENS (so the launcher's start poll succeeds), writes every invocation's
  # argv down, and stays until this test kills it.
  cat > "$T/bin/harnessd" << 'STUB'
#!/usr/bin/env python3
import os, resource, socket, sys
# `--providers` first and unlogged: it is the ask a `--model` makes of every door, not a start,
# and a line for it in STUB_ARGV would sit beside the argv of the daemon a case is reading.
if "--providers" in sys.argv:
    for name in ("glm", "deepseek"):
        print("%-18s %-19s %-52s $%-20s %s" % (name, "Anthropic", "https://example.invalid", "KEY", "built-in"))
    sys.exit(0)
with open(os.environ["STUB_ARGV"], "a") as log:
    log.write("harnessd " + " ".join(sys.argv[1:]) + "\n")
    # What the launcher gave this process. The launcher reaches a daemon through
    # `detach` (perl's setsid + exec on a Mac, setsid under a systemd scope on Linux),
    # so this is the only place that says the limit survived that path.
    log.write("openfiles %d\n" % resource.getrlimit(resource.RLIMIT_NOFILE)[0])
# THE FOLDER'S OWN STORE, for the cases that need sessions living in ANOTHER project's file:
# `$T/here-sessions` is one `id<TAB>project` row per session this folder has, newest first, so a
# case writes the store it is about. Absent, the answers below stand; empty, the folder holds no
# conversation and `--latest-session` refuses the way the real binary does.
here = os.path.join(os.path.dirname(os.environ["STUB_ARGV"]), "here-sessions")
def here_rows():
    try:
        return [l.rstrip("\n").split("\t") for l in open(here) if l.strip()]
    except FileNotFoundError:
        return None
# A PACKAGE'S OWN TWO FACTS, for the cases about a session a seat started: `$T/package-seat` is one
# `id<TAB>seat[<TAB>why it may not come back]` row, the same shape the real daemon's `--show-session`
# prints as its last lines.
seat_file = os.path.join(os.path.dirname(os.environ["STUB_ARGV"]), "package-seat")
def seat_rows():
    try:
        return [l.rstrip("\n").split("\t") for l in open(seat_file) if l.strip()]
    except FileNotFoundError:
        return None
# Which sessions answer from a PROVIDER DOOR, for the cases about a daemon on one: one
# `id<TAB>provider` row each, printed by `--show-session` as its `provider` line.
prov_file = os.path.join(os.path.dirname(os.environ["STUB_ARGV"]), "session-provider")
def prov_rows():
    try:
        return [l.rstrip("\n").split("\t") for l in open(prov_file) if l.strip()]
    except FileNotFoundError:
        return None
# `--show-session` is the launcher's one question about a row's project file, which is a fact of
# the SHARED index: `project` is `-` when the store cannot say, and the launcher then passes none.
if "--show-session" in sys.argv:
    sid = sys.argv[sys.argv.index("--show-session") + 1]
    key = "-"
    for row in here_rows() or []:
        if row[0] == sid:
            key = row[1]
    print("id        %s" % sid)
    print("project   %s" % key)
    # The door this session answers from, `-` for one answering on the local server - the row the
    # real `--show-session` prints, and the one the launcher reads before refusing an attach over
    # a local model this session's token ids never reach.
    prov = "-"
    for row in prov_rows() or []:
        if row[0] == sid:
            prov = row[1]
    print("provider  %s" % prov)
    # The two reopen facts a START reads, printed only for a session a SEAT started - which is what
    # the real daemon does, and why a conversation of the operator's own passes no `--parent-seat`.
    for row in seat_rows() or []:
        if row[0] == sid:
            print("parent_seat %s" % row[1])
            if len(row) > 2 and row[2]:
                print("reopen    no %s" % row[2])
    sys.exit(0)
if "--latest-session" in sys.argv:
    rows = here_rows()
    if rows is None:
        print("s-latest")
        sys.exit(0)
    if not rows:
        sys.stderr.write("the 3 session(s) under this folder are all sub-sessions - task "
                         "children and the merge queue's reviewers - and a sub-session is not "
                         "a conversation to continue\n")
        sys.exit(1)
    print(rows[0][0])
    sys.exit(0)
# `--continue claude-ID`: the session continuing a Claude Code conversation, as the real
# `--find-foreign` prints it - `new` for an id the open makes, `open` for the one that holds it.
if "--find-foreign" in sys.argv:
    word = sys.argv[sys.argv.index("--find-foreign") + 1]
    if word == "claude-e903":
        print("new\tclaude-e90320f4-b550-4aa0-aa11-1c2673df88e8\tmac build\t")
        sys.exit(0)
    if word == "cc-e90320f4-b550-4aa0-aa11-1c2673df88e8":
        print("open\tclaude-e90320f4-b550-4aa0-aa11-1c2673df88e8\tmac build\t")
        sys.exit(0)
    sys.stderr.write("no Claude Code conversation `nope` under /p. The closest:\n  cc-e90320f4\n")
    sys.exit(1)
if "--forget-foreign" in sys.argv:
    word = sys.argv[sys.argv.index("--forget-foreign") + 1]
    print("forgot claude-e90320f4-b550-4aa0-aa11-1c2673df88e8 (" + word + ")")
    sys.exit(0)
if "--find-session" in sys.argv:
    name = sys.argv[sys.argv.index("--find-session") + 1]
    # An id this folder's store holds is this folder's session, whatever project file its rows
    # are in: the same answer the real `--find-session` gives for `here`.
    if name in [row[0] for row in here_rows() or []]:
        print("here\t" + name)
        sys.exit(0)
    if name == "my-work":
        print("here\ts-named-1")
        sys.exit(0)
    far = os.path.join(os.path.dirname(os.environ["STUB_ARGV"]), "far-ws")
    if name == "far-name":
        print("there\ts-far-1\tfar-name\t" + open(far).read().strip() + "\t3h")
        sys.exit(0)
    if name == "twin":
        ws = open(far).read().strip()
        print("there\ts-twin-1\ttwin-a\t" + ws + "\t3h")
        print("there\ts-twin-2\ttwin-b\t" + ws + "\t5d")
        sys.exit(0)
    # An ID is asked about its folder the way a name is. The row is exactly what
    # `--find-session` prints for one: `there` with the session's own folder.
    if name == "s-9001":
        print("there\ts-9001\tcachetier\t" + open(far).read().strip() + "\t4h")
        sys.exit(0)
    # The same for a session nobody titled: the lookup names it by its ID, because a
    # tab-separated EMPTY field cannot survive the launcher's read of these rows.
    if name == "s-9002":
        print("there\ts-9002\ts-9002\t" + open(far).read().strip() + "\t4h")
        sys.exit(0)
    # This folder's own session, by id: no question, and the daemon it starts is this folder's.
    if name == "s-9003":
        print("here\ts-9003")
        sys.exit(0)
    # A store query that fails without a word: `letibot --continue NAME` once answered this
    # with an exit code and nothing else.
    if name == "silent-name":
        sys.exit(1)
    sys.stderr.write("no session named %r\n" % name)
    sys.exit(1)
# A ONE-SHOT answers and LEAVES: the launcher runs it in the foreground and waits for it, so a stub
# that bound and stayed would hang every case that runs one. `--prompt` is how the launcher says
# one-shot, and the argv a case reads is already logged above by the time this is reached.
if "--prompt" in sys.argv:
    sys.exit(0)
p = sys.argv[sys.argv.index("--socket") + 1]
try:
    os.unlink(p)
except FileNotFoundError:
    pass
s = socket.socket(socket.AF_UNIX)
s.bind(p)
s.listen(4)
import lbt_stub
lbt_stub.wait()
STUB
  # The head the operator quits: it records what it was handed and exits at once. `--probe` is the
  # launcher's own question and answers 0 ("a daemon here, speaking this build").
  cat > "$T/bin/letibot-tui" << 'STUB'
#!/usr/bin/env bash
case " $* " in *" --probe "*) exit 0 ;; esac
printf 'tui %s\n' "$*" >> "$STUB_ARGV"
echo "letibot-tui: THE HEAD RAN"
STUB
  chmod +x "$T/bin/harnessd" "$T/bin/letibot-tui"

  # A `--resolve-session` call is the launcher's store query, not a daemon start: none of the three
  # store verbs is the daemon this case is reading the flags of.
  daemon_argv() { grep '^harnessd ' "$T/argv.log" 2> /dev/null | grep -v -e '--find-session' -e '--find-foreign' -e '--show-session' -e '--latest-session' || true; }
  head_argv() { grep '^tui ' "$T/argv.log" 2> /dev/null || true; }
  # `printf '%s'`, no newline: the launcher hashes the bare workspace path, and a piped
  # `$(pwd -P)` would hash a different one.
  key_of() { printf '%s' "$(cd "$1" && pwd -P)" | key12; }
  pid_of() { # pid_of DIR -- the pid in that folder's record
    sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' \
      "$T/run/letibot/$(key_of "$1").json" 2> /dev/null | head -1
  }
  fresh() {
            : > "$T/argv.log"
                               rm -f "$T/run/letibot/"*.json
  }
  # run_tty ANSWER ARGS... -- the launcher on a pseudo-terminal that types ANSWER at its prompt.
  run_tty() {
    local ans="$1"
    shift
    printf '%s' "$DEFAULT_ONLY" > "$T/home/.config/letibot/providers.toml"
    (cd "${RUN_WS:-$T/ws}" && ANS="$ans" T_HOME="$T/home" T_RUN="$T/run" T_BIN="$T/bin" \
      T_ARGV="$T/argv.log" T_ROOM="$ROOM_SOCK" T_ROOM_ARGV="$T/room-argv.log" \
      T_BASH="$(command -v bash)" T_LAUNCHER="$LAUNCHER" PATH="$RUN_PATH" python3 - "$@" << 'PYTTY'
import os, pty, sys, time
env = {"PATH": os.environ["PATH"], "HOME": os.environ["T_HOME"], "XDG_RUNTIME_DIR": os.environ["T_RUN"],
       "LETIBOT_BIN": os.environ["T_BIN"], "LETIBOT_ENDPOINT": "", "STUB_ARGV": os.environ["T_ARGV"],
       "LETIBOT_ROOM_SOCKET": os.environ["T_ROOM"], "ROOM_ARGV": os.environ["T_ROOM_ARGV"]}
pid, fd = pty.fork()
if pid == 0:
    os.execvpe(os.environ["T_BASH"], [os.environ["T_BASH"], os.environ["T_LAUNCHER"]] + sys.argv[1:], env)
out = b""
sent = False
deadline = time.time() + 30
while time.time() < deadline:
    try:
        d = os.read(fd, 4096)
    except OSError:
        break
    if not d:
        break
    out += d
    if not sent and (b"[Y/n]" in out or b"cancels]" in out):
        os.write(fd, os.environ["ANS"].encode() + b"\n")
        sent = True
sys.stdout.write(out.decode(errors="replace").replace("\r", ""))
PYTTY
    )
  }
  stop_case() { # stop_case DIR -- this block's own daemon, and nothing else
    local p
    p="$(pid_of "$1")"
    [ -n "$p" ] && kill "$p" 2> /dev/null || true
  }

  # 1. A plain start opens a FRESH session. No `--session` on the daemon's command line is
  # what makes `harnessd` mint an id; a launcher that "helpfully" passed the newest would be the
  # operator's report, and nothing else in the start would look wrong.
  mkdir -p "$T/plain"
  fresh
  out="$(RUN_WS="$T/plain" run "$DEFAULT_ONLY")"
  refuse "a plain start does not pass the newest session to the daemon it starts" \
    "$(daemon_argv)" "--session"
  expect "  ...and the head runs" "$out" "THE HEAD RAN"
  refuse "  ...and the head is given no --resume of its own" "$(head_argv)" "--resume"
  # And the limit survives `detach` — the one-shot case above proves the launcher raised
  # its own limit; this proves the daemon it detached still has it (perl's `setsid`+`exec` on a
  # Mac, `systemd-run --scope setsid` on Linux, neither of which touches rlimits).
  limit_case "the daemon the launcher detaches gets the raised limit too" \
    "$(sed -n 's/^openfiles //p' "$T/argv.log" 2> /dev/null | head -1)" "$out"

  # 2. `--continue` is the verb that names one — and it names it on the daemon's command line,
  # where the resume (and its hash-chain check) happens at startup.
  mkdir -p "$T/cont"
  fresh
  out="$(RUN_WS="$T/cont" run "$DEFAULT_ONLY" --continue)"
  expect "--continue starts the daemon ON the session it picked" "$(daemon_argv)" \
    "--session s-latest"
  expect "  ...and the head runs" "$out" "THE HEAD RAN"

  # 3. `--new` with no daemon opens ONE session, not two. The start's first session IS the
  # fresh one, so the head must not also ask for one.
  mkdir -p "$T/new"
  fresh
  out="$(RUN_WS="$T/new" run "$DEFAULT_ONLY" --new)"
  refuse "a --new start does not name a session to resume" "$(daemon_argv)" "--session"
  refuse "  ...and the head is not asked for a second fresh session" "$(head_argv)" \
    "--new-session"
  expect "  ...and the head runs" "$out" "THE HEAD RAN"

  # 4. `--new` against a LIVE folder starts nothing and leaves the daemon alone. The argv log is
  # emptied; the record is kept, since it names the pid that must survive.
  : > "$T/argv.log"
  out="$(RUN_WS="$T/new" run "$DEFAULT_ONLY" --new)"
  expect "--new against a live daemon attaches" "$out" "attached to harnessd"
  expect "  ...and asks the head for the session it was told to make" "$(head_argv)" \
    "--new-session"
  if [ "$(daemon_argv | wc -l | tr -d ' ')" = "0" ]; then
    echo "ok   ...and starts no second daemon for that folder"
  else
    echo "FAIL ...and starts no second daemon for that folder; it started:"
    daemon_argv | sed 's/^/     /'
    fails=$((fails + 1))
  fi
  live_pid="$(pid_of "$T/new")"
  sleep 0.3
  if kill -0 "$live_pid" 2> /dev/null && listens "$T/run/letibot/$(key_of "$T/new").sock"; then
    echo "ok   ...and the daemon survives the head's exit"
  else
    echo "FAIL ...and the daemon survives the head's exit: pid $live_pid is gone or its socket went"
    fails=$((fails + 1))
  fi

  # 5. `--continue ID` is `--session ID`, and anything else after `--continue` is refused. An id
  # falling through would run a one-shot into the newest session. Pinned on argv (`--session`,
  # never `--prompt`); the id forms are the store's, `s-<digits>` with an optional `#tN`.
  for pair in "contid:s-1791394076177451000" "contid-t:s-1791394076177451000#t17"; do
    d="$T/${pair%%:*}"
                        want="${pair#*:}"
    mkdir -p "$d"
    fresh
    out="$(RUN_WS="$d" run "$DEFAULT_ONLY" --continue "$want")"
    expect "--continue $want names that session" "$(daemon_argv)" "--session $want( |\$)"
    expect "  ...and says what it read" "$out" \
      "--continue takes no argument; $want is a session id, so this is --session $want"
    refuse "  ...and runs no prompt with the id in it" "$(daemon_argv)" "--prompt"
    expect "  ...and the head runs" "$out" "THE HEAD RAN"
    refuse "  ...and the newest session was not asked for instead" "$(daemon_argv)" \
      "--session s-latest"
    stop_case "$d"
  done

  # 5a. `--continue claude-ID` opens the session the lookup names: a new `claude-` id the first
  # time, the one holding the conversation after. An unknown id is refused with the closest.
  mkdir -p "$T/contcc"
  fresh
  out="$(RUN_WS="$T/contcc" run "$DEFAULT_ONLY" --continue claude-e903)"
  expect "--continue claude-ID starts the daemon on a claude- session" "$(daemon_argv)" \
    "--session claude-e90320f4-b550-4aa0-aa11-1c2673df88e8( |\$)"
  expect "  ...and says it is new" "$out" "opening mac build \(new: its history imported, turns on Claude Code\)"
  expect "  ...and the head runs" "$out" "THE HEAD RAN"
  stop_case "$T/contcc"
  fresh
  out="$(RUN_WS="$T/contcc" run "$DEFAULT_ONLY" --continue cc-e90320f4-b550-4aa0-aa11-1c2673df88e8)"
  expect "--continue cc-ID reopens the session that holds it" "$(daemon_argv)" \
    "--session claude-e90320f4-b550-4aa0-aa11-1c2673df88e8( |\$)"
  expect "  ...and says which" "$out" "it continues cc-e90320f4"
  stop_case "$T/contcc"
  fresh
  out="$(RUN_WS="$T/contcc" run "$DEFAULT_ONLY" --continue claude-nope)"
  expect "--continue claude-ID with no such transcript lists the closest" "$out" "The closest:"
  refuse "  ...and starts nothing" "$(daemon_argv)" "--session"

  # 5a'. `--forget claude-ID` drops the import's session so the next `--continue` imports again:
  # with no terminal to ask on it needs `--yes`, and it starts no daemon either way.
  fresh
  out="$(RUN_WS="$T/contcc" run "$DEFAULT_ONLY" --forget claude-e903)"
  expect "--forget with no terminal and no --yes is refused" "$out" "pass --yes"
  refuse "  ...and asks the store nothing" "$(cat "$T/argv.log" 2> /dev/null)" "--forget-foreign"
  fresh
  out="$(RUN_WS="$T/contcc" run "$DEFAULT_ONLY" --forget claude-e903 --yes)"
  expect "--forget claude-ID --yes asks the store to forget it" "$(cat "$T/argv.log")" \
    "--forget-foreign claude-e903 --yes"
  expect "  ...and says what it forgot" "$out" "forgot claude-e90320f4"
  refuse "  ...and starts no daemon" "$(daemon_argv)" "--session"

  # 5b. A FLAG AFTER A REOPEN VERB is a flag in the wrong place. The flag loop is ABOVE the verb, so
  # nothing has read the word, and below the verb `$@` is a one-shot's prompt: `letibot --session ID
  # --mode allow-all --model x` ran a NEW one-shot on the box's default model with `--mode allow-all
  # --model x` as its first message, and the session the operator meant was never opened (#4700, on
  # arangodb1). Refused by name, with the order that works, and nothing started.
  for spec in "--session s-1791394076177451000" "--continue" "--new"; do
    d="$T/flagafter"
    mkdir -p "$d"
    fresh
    out="$(RUN_WS="$d" run "$DEFAULT_ONLY" $spec --mode allow-all)"
    rc=$?
    expect "a flag after \`$spec\` is refused, naming the flag" "$out" \
      "^letibot: --mode is a flag"
    expect "  ...and it names the order that works" "$out" \
      "put the flags first: +letibot --mode allow-all $spec"
    if [ "$rc" -ne 0 ]; then
      echo "ok   ...and exits non-zero"
    else
      echo "FAIL ...and exits non-zero: exit $rc"
      fails=$((fails + 1))
    fi
    if [ -z "$(daemon_argv)" ] && [ -z "$(head_argv)" ]; then
      echo "ok   ...and nothing is started with the flag as a prompt"
    else
      echo "FAIL ...and nothing is started with the flag as a prompt:"
      { daemon_argv; head_argv; } | sed 's/^/     /'
      fails=$((fails + 1))
    fi
  done

  # The same shape on the OTHER side of the verb is the order that works, and the point reaches the
  # daemon it starts.
  mkdir -p "$T/flagbefore"
  fresh
  out="$(RUN_WS="$T/flagbefore" run "$DEFAULT_ONLY" --mode automode --session s-1791394076177451000)"
  expect "--mode BEFORE --session reaches the daemon it starts" "$(daemon_argv)" \
    "--mode automode( |\$)"
  expect "  ...and the session is the one named" "$(daemon_argv)" \
    "--session s-1791394076177451000( |\$)"
  stop_case "$T/flagbefore"

  # A WORD after the verb is still what it was: one turn in that session. And `--` still means any
  # word at all, flag-shaped or not - the wall is for flags, not for the person's text.
  mkdir -p "$T/promptafter"
  fresh
  out="$(RUN_WS="$T/promptafter" run "$DEFAULT_ONLY" --session s-1791394076177451000 "do the thing")"
  expect "a word after --session is a one-shot's prompt" "$(daemon_argv)" \
    "--prompt do the thing( |\$)"
  expect "  ...in the session named, not a fresh one" "$(daemon_argv)" \
    "--session s-1791394076177451000( |\$)"
  fresh
  out="$(RUN_WS="$T/promptafter" run "$DEFAULT_ONLY" --session s-1791394076177451000 -- --mode x)"
  expect "a -- after --session means the words, flag-shaped or not" "$(daemon_argv)" \
    "--prompt --mode x( |\$)"
  stop_case "$T/promptafter"

  # And a flag is not a session's TITLE: `--new --mode allow-all` named a session `--mode` and left
  # `allow-all` to be run as a prompt. A WORD after `--new` is its title, as it was.
  mkdir -p "$T/newflag"
  fresh
  out="$(RUN_WS="$T/newflag" run "$DEFAULT_ONLY" --new --mode allow-all)"
  expect "--new refuses a flag as its title" "$out" "^letibot: --mode is a flag"
  refuse "  ...and no session is named after the flag" "$(daemon_argv)" "--title"
  fresh
  out="$(RUN_WS="$T/newflag" run "$DEFAULT_ONLY" --new "my work")"
  expect "  ...and a word after --new is still its title" "$(daemon_argv)" "--title my work( |\$)"
  stop_case "$T/newflag"

  # A session NAME is resolved by the daemon binary's store query, for both verbs, and the id it
  # answers is what the daemon is started on. An unresolvable one is refused and starts nothing.
  for verb in --continue --session; do
    d="$T/named${verb#--}"
    mkdir -p "$d"
    fresh
    out="$(RUN_WS="$d" run "$DEFAULT_ONLY" "$verb" my-work)"
    expect "$verb my-work opens the session that name means" "$(daemon_argv)" \
      "--session s-named-1( |\$)"
    refuse "  ...and the name itself is not passed on" "$(daemon_argv)" "--session my-work"
    stop_case "$d"
  done

  # An argument that is not a session id or a name is refused and nothing is started: a
  # one-shot's prompt is the FIRST argument and only the first.
  mkdir -p "$T/contbad"
  fresh
  out="$(RUN_WS="$T/contbad" run "$DEFAULT_ONLY" --continue please-reopen-it)"
  rc=$?
  expect "an unknown name after --continue is refused" "$out" "no session named 'please-reopen-it'"
  if [ "$rc" -ne 0 ]; then echo "ok   ...and exits non-zero"; else
    echo "FAIL ...and exits non-zero: exit $rc"
    fails=$((fails + 1))
  fi
  if [ -z "$(daemon_argv)" ]; then echo "ok   ...and starts no daemon with it as a prompt"; else
    echo "FAIL ...and starts no daemon with it as a prompt:"
    daemon_argv | sed 's/^/     /'
    fails=$((fails + 1))
  fi

  # A LOOKUP THAT FAILS SAYING NOTHING IS STILL REFUSED IN WORDS. The store query's exit code with
  # no message was `--continue NAME` doing nothing at all - the operator's report - so the launcher
  # has to carry the query's own answer, or say the query gave none.
  for verb in --continue --session; do
    d="$T/silent${verb#--}"
    mkdir -p "$d"
    fresh
    out="$(RUN_WS="$d" run "$DEFAULT_ONLY" "$verb" silent-name)"
    rc=$?
    expect "$verb NAME with a silent store query is refused in words" "$out" \
      "no session named 'silent-name', and the lookup failed: it said nothing at all"
    expect "  ...and names what to run instead" "$out" "--sessions lists what is on disk"
    if [ "$rc" -ne 0 ]; then echo "ok   ...and exits non-zero"; else
      echo "FAIL ...and exits non-zero: exit $rc"
      fails=$((fails + 1))
    fi
    if [ -z "$(daemon_argv)" ] && [ -z "$(head_argv)" ]; then
      echo "ok   ...and opens nothing"
    else
      echo "FAIL ...and opens nothing:"
      { daemon_argv; head_argv; } | sed 's/^/     /'
      fails=$((fails + 1))
    fi
  done

  # A NAME FROM ANOTHER FOLDER IS OFFERED, NEVER TAKEN (`--continue NAME` anywhere). The stub
  # answers `far-name` with one session in $T/farws, and `twin` with two there.
  mkdir -p "$T/hereg"
  for verb in --continue --session; do
    # A folder per verb: the previous one's daemon may still be exiting.
    mkdir -p "$T/farws${verb#--}"
    printf '%s\n' "$T/farws${verb#--}" > "$T/far-ws"
    fresh
    out="$(RUN_WS="$T/hereg" run_tty y "$verb" far-name)"
    expect "$verb NAME from another folder asks, with the folder" "$out" \
      "far-name lives in .*farws[a-z]*\. Open it there\? \[Y/n\]"
    expect "  ...yes starts that folder's daemon on the session" "$(daemon_argv)" \
      "--workspace [^ ]*farws[a-z]* .*--session s-far-1( |\$)"
    expect "  ...and prints the cd line, saying why" "$out" "cannot change its parent shell.*cd [^ ]*farws[a-z]*"
    expect "  ...and the head runs" "$out" "THE HEAD RAN"
    stop_case "$T/farws${verb#--}"
  done
  mkdir -p "$T/farws"
  printf '%s\n' "$T/farws" > "$T/far-ws"
  fresh
  out="$(RUN_WS="$T/hereg" run_tty n --continue far-name)"
  expect "answering n opens nothing" "$out" "nothing opened"
  if [ -z "$(daemon_argv)" ] && [ -z "$(head_argv)" ]; then echo "ok   ...and starts no daemon or head"; else
    echo "FAIL ...and starts no daemon or head:"
    { daemon_argv; head_argv; } | sed 's/^/     /'
    fails=$((fails + 1))
  fi
  fresh
  out="$(RUN_WS="$T/hereg" run "$DEFAULT_ONLY" --session far-name)"
  rc=$?
  expect "with no terminal the folder is named and nothing opened" "$out" \
    "far-name lives in .*farws.*Nothing was opened"
  expect "  ...with the command to run there" "$out" \
    "cd [^ ]*farws && (leticode|letibot) --session s-far-1"
  if [ "$rc" -ne 0 ] && [ -z "$(daemon_argv)" ]; then echo "ok   ...exit non-zero, nothing started"; else
    echo "FAIL ...exit non-zero, nothing started: exit $rc"
    fails=$((fails + 1))
  fi
  fresh
  out="$(RUN_WS="$T/hereg" run "$DEFAULT_ONLY" --continue twin)"
  expect "several folders with no terminal: refused, with the list" "$out" "names 2 sessions"
  expect "  ...numbered, with folder and age" "$out" "1\) twin-a  .*farws  3h ago"
  expect "  ...every row" "$out" "2\) twin-b  .*farws  5d ago"
  expect "  ...and nothing opened" "$out" "nothing was opened"
  if [ -z "$(daemon_argv)" ]; then echo "ok   ...and nothing started"; else
    echo "FAIL ...and nothing started"
    fails=$((fails + 1))
  fi
  fresh
  out="$(RUN_WS="$T/hereg" run_tty 2 --continue twin)"
  expect "on a terminal the list asks which" "$out" "Open which\? \[1-2"
  expect "  ...and the pick opens that session" "$(daemon_argv)" "--session s-twin-2( |\$)"
  stop_case "$T/farws"

  # AN ID IS RESOLVED BY THE SAME LOOKUP A NAME IS, and that is what keeps the daemon on the
  # SESSION's folder. The reported defect: `--continue s-<id>` from `~/Projects` started a daemon
  # for `~/Projects`, which opened the session, found its writer row held by the folder's own
  # daemon, and ended the head with "daemon shutting down". The stub answers a full id the way
  # `--find-session` does for one: `there`, with the row's own folder.
  mkdir -p "$T/hereid"
  for verb in --continue --session; do
    # A folder per verb: the previous case's daemon may still be on its way out.
    d="$T/farid${verb#--}"
    mkdir -p "$d"
    printf '%s\n' "$d" > "$T/far-ws"
    fresh
    out="$(RUN_WS="$T/hereid" run_tty y "$verb" s-9001)"
    expect "$verb s-<id> of another folder asks, naming it" "$out" \
      "cachetier lives in .*farid[a-z]*\. Open it there\? \[Y/n\]"
    expect "  ...yes starts THAT folder's daemon on the session" "$(daemon_argv)" \
      "--workspace [^ ]*farid[a-z]* .*--session s-9001( |\$)"
    refuse "  ...and never this folder's" "$(daemon_argv)" "--workspace [^ ]*hereid"
    expect "  ...and says which folder it went to" "$out" \
      "opening .* in .*farid[a-z]*"
    expect "  ...and the head runs" "$out" "THE HEAD RAN"
    stop_case "$d"
  done

  # A session nobody titled is offered by its ID: `Named::of` answers nothing for one, and an id
  # names exactly one session however it is titled. The row the lookup prints carries the id as
  # the title, since a tab-separated empty field cannot survive the read above.
  mkdir -p "$T/fariduntitled"
  printf '%s\n' "$T/fariduntitled" > "$T/far-ws"
  fresh
  out="$(RUN_WS="$T/hereid" run "$DEFAULT_ONLY" --session s-9002)"
  rc=$?
  expect "an untitled session of another folder is named by its id" "$out" \
    "s-9002 lives in .*fariduntitled.*Nothing was opened"
  expect "  ...with the command to run there" "$out" \
    "cd [^ ]*fariduntitled && (leticode|letibot) --session s-9002"
  if [ "$rc" -ne 0 ] && [ -z "$(daemon_argv)" ]; then echo "ok   ...exit non-zero, nothing started"; else
    echo "FAIL ...exit non-zero, nothing started: exit $rc"
    fails=$((fails + 1))
  fi

  # This folder's own session, by id: nothing is asked, and the daemon is this folder's.
  fresh
  out="$(RUN_WS="$T/hereid" run "$DEFAULT_ONLY" --session s-9003)"
  expect "an id of THIS folder opens without a question" "$out" "THE HEAD RAN"
  refuse "  ...and is not offered somewhere else" "$out" "Open it there\?"
  expect "  ...on this folder's daemon" "$(daemon_argv)" \
    "--workspace [^ ]*hereid .*--session s-9003( |\$)"
  stop_case "$T/hereid"

  # An id the store does not know is still an id: `--session s-<minted>` has always opened a
  # session under the caller's own id, and a store row is not what makes an id mean something.
  fresh
  out="$(RUN_WS="$T/hereid" run "$DEFAULT_ONLY" --session s-1791394076177451000)"
  expect "an id the store does not know is opened as it always was" "$(daemon_argv)" \
    "--session s-1791394076177451000( |\$)"
  refuse "  ...and nothing is asked about a folder" "$out" "Open it there\?"
  refuse "  ...and no lookup failure is reported" "$out" "the lookup failed"
  refuse "  ...and no project file is named for a row the store has never seen" "$(daemon_argv)" \
    "--project"
  stop_case "$T/hereid"

  # -----------------------------------------------------------------------------------------
  # A FOLDER'S SESSIONS ARE FOUND WHEREVER THEY LIVE. A seat's daemon records the key of the folder
  # IT served, so a folder inside a repository holds sessions whose history is in the REPOSITORY's
  # project file and not in the folder's own hash: the operator's planner-loop, whose 279-row
  # conversation sat in arangodb's file, was told "the session(s) are all sub-sessions" by
  # `--restart` and started nothing. `$T/here-sessions` is that store for the stub: one
  # `id<TAB>project` row per session the folder has, newest first.
  mkdir -p "$T/elsewhere"
  printf 's-elsewhere\t0790e23e4a60\n' > "$T/here-sessions"
  fresh
  out="$(RUN_WS="$T/elsewhere" run "$DEFAULT_ONLY" --continue)"
  expect "a folder whose conversation lives in another project file is continued" "$(daemon_argv)" \
    "--session s-elsewhere( |\$)"
  expect "  ...and the daemon is started on that project file" "$(daemon_argv)" \
    "--project 0790e23e4a60( |\$)"
  refuse "  ...and not on the folder's own key, which holds nothing" "$(daemon_argv)" \
    "--project $(key_of "$T/elsewhere")( |\$)"
  expect "  ...and the head runs" "$out" "THE HEAD RAN"
  stop_case "$T/elsewhere"

  # `--session ID` reads the same row for the same fact: the resume is of ONE session, and a daemon
  # opened on the folder's key would answer `store: not found: transcript`.
  mkdir -p "$T/elsewhere-id"
  printf 's-elsewhere-id\t0790e23e4a60\n' > "$T/here-sessions"
  fresh
  out="$(RUN_WS="$T/elsewhere-id" run "$DEFAULT_ONLY" --session s-elsewhere-id)"
  expect "--session ID of another project file starts the daemon on it" "$(daemon_argv)" \
    "--project 0790e23e4a60( |\$)"
  expect "  ...and on that session" "$(daemon_argv)" "--session s-elsewhere-id( |\$)"
  stop_case "$T/elsewhere-id"

  # A PACKAGE COMES BACK AS ITS SEAT'S. A session a seat started over MCP (`--parent-seat`, which a
  # bridge passes when it opens the worktree's daemon) records the seat on its own row, and
  # `--parent-seat` is nowhere else once that daemon is gone. A start that reopened the session
  # without it brought the package back as the operator's own top-level session: out of its seat's
  # subtree, and every fact that reads the seat - the tree table, the room, `is_a_package` - wrong.
  mkdir -p "$T/package"
  printf 's-package-1\t0790e23e4a60\n' > "$T/here-sessions"
  printf 's-package-1\tcc@stroppy-io:factory\n' > "$T/package-seat"
  fresh
  out="$(RUN_WS="$T/package" run "$DEFAULT_ONLY" --continue)"
  expect "a package a seat started is reopened on its session" "$(daemon_argv)" \
    "--session s-package-1( |\$)"
  expect "  ...with the parent seat its row records" "$(daemon_argv)" \
    "--parent-seat cc@stroppy-io:factory( |\$)"
  expect "  ...on the project file its rows are in, as any session is" "$(daemon_argv)" \
    "--project 0790e23e4a60( |\$)"
  expect "  ...and the head runs" "$out" "THE HEAD RAN"
  stop_case "$T/package"

  # A CONVERSATION OF THE OPERATOR'S OWN PASSES NO SEAT: the daemon prints `parent_seat` only for a
  # session a seat started, so a row without one - a person's, or one older than the fact - adds
  # nothing to the argv.
  mkdir -p "$T/noseat"
  printf 's-noseat\t0790e23e4a60\n' > "$T/here-sessions"
  rm -f "$T/package-seat"
  fresh
  out="$(RUN_WS="$T/noseat" run "$DEFAULT_ONLY" --continue)"
  refuse "the operator's own session passes no --parent-seat" "$(daemon_argv)" "--parent-seat"
  expect "  ...and is opened as it always was" "$(daemon_argv)" "--session s-noseat( |\$)"
  stop_case "$T/noseat"

  # AND THE RULES HOLD A PACKAGE BACK: an owner that landed its branch is not reopened, whatever the
  # start was asked for. The daemon is the one that can read the owner row, so the refusal arrives
  # with the row's facts and the launcher passes it on in the daemon's own words.
  mkdir -p "$T/landed"
  printf 's-landed\t0790e23e4a60\n' > "$T/here-sessions"
  printf 's-landed\tcc@stroppy-io\tits branch landed (0f2d9550)\n' > "$T/package-seat"
  fresh
  out="$(RUN_WS="$T/landed" run "$DEFAULT_ONLY" --continue)"
  rc=$?
  expect "a package whose branch landed is not reopened" "$out" \
    "s-landed is not reopened: its branch landed \\(0f2d9550\\)."
  expect "  ...and the refusal says nothing was started" "$out" \
    "Nothing was started and nothing was signalled"
  if [ "$rc" -ne 0 ]; then echo "ok   ...and exits non-zero"; else
    echo "FAIL ...and exits non-zero: exit $rc"
    fails=$((fails + 1))
  fi
  if [ -z "$(daemon_argv)" ] && [ -z "$(head_argv)" ]; then
    echo "ok   ...and starts no daemon and no head"
  else
    echo "FAIL ...and starts no daemon and no head:"
    { daemon_argv; head_argv; } | sed 's/^/     /'
    fails=$((fails + 1))
  fi
  rm -f "$T/package-seat"

  # `--restart` is `--continue` after a stop, so it reads the same listing: with the record naming a
  # pid no process can have, nothing is signalled and the case is the start alone.
  mkdir -p "$T/elsewhere-restart" "$T/run/letibot"
  _ew_ws="$(cd "$T/elsewhere-restart" && pwd -P)"
  _ew_key="$(printf '%s' "$_ew_ws" | key12)"
  printf 's-elsewhere-2\t0790e23e4a60\n' > "$T/here-sessions"
  printf '{"pid": 4000000000, "workspace": "%s", "socket": "%s"}' \
    "$_ew_ws" "$T/run/letibot/$_ew_key.sock" > "$T/run/letibot/$_ew_key.json"
  fresh
  out="$(RUN_WS="$T/elsewhere-restart" run "$DEFAULT_ONLY" --restart)"
  expect "--restart finds a conversation whose rows are in another project file" \
    "$(daemon_argv)" "--session s-elsewhere-2( |\$)"
  expect "  ...and opens the daemon on that project file" "$(daemon_argv)" \
    "--project 0790e23e4a60( |\$)"
  refuse "  ...without stopping a daemon the stale record named" "$out" "^stopped "
  stop_case "$T/elsewhere-restart"

  # AND A FOLDER THAT REALLY HOLDS ONLY SUB-SESSIONS STILL REFUSES: the listing may be wider than it
  # was (any project file, any origin) but it may not invent a conversation, and the sentence has to
  # say which of the three empties this one is.
  mkdir -p "$T/allsubs"
  : > "$T/here-sessions"
  fresh
  out="$(RUN_WS="$T/allsubs" run "$DEFAULT_ONLY" --continue)"
  rc=$?
  expect "a folder whose sessions are all sub-sessions says so" "$out" \
    "are all sub-sessions"
  expect "  ...and the launcher adds its own remedy" "$out" \
    "no session with anything in it under .*allsubs"
  if [ "$rc" -ne 0 ]; then echo "ok   ...and exits non-zero"; else
    echo "FAIL ...and exits non-zero: exit $rc"
    fails=$((fails + 1))
  fi
  if [ -z "$(daemon_argv)" ] && [ -z "$(head_argv)" ]; then
    echo "ok   ...and starts no daemon and no head"
  else
    echo "FAIL ...and starts no daemon and no head:"
    { daemon_argv; head_argv; } | sed 's/^/     /'
    fails=$((fails + 1))
  fi
  rm -f "$T/here-sessions"

  for d in "$T/plain" "$T/cont" "$T/new"; do stop_case "$d"; done

  # -------------------------------------------------------------------------
  # THE LOCAL PORT'S MODEL vs A DAEMON ON A REMOTE DOOR. arangodb1, 2026-12-15: a session
  # started on the `kimi-code-global` door was refused by `letibot --continue s-...`: the launcher
  # compared the daemon's bound model with what the LOCAL llama.cpp server serves, and that is a
  # server a door's token ids never reach. The same refusal's "Fix:" line said `letibot --stop`,
  # which ends every session living in that daemon - one of them the session being attached to.
  # One local block is the endpoint the launcher resolves, and the stub `curl` answers its /props.
  LOCAL_DARWIN_FILE='[model."local.darwin"]
url = "http://127.0.0.1:8083"
model = "darwin-180b"
'
  # A daemon that LISTENS and carries a real start's argv: `socket_pids` finds it, and the
  # launcher reads the bound model and the provider off the running process rather than off a
  # record. `--bash` is on its line so the attach path does not pause on the "started without
  # --bash" warning and its five seconds.
  cat > "$T/bin/fake-daemon.py" <<'STUB'
#!/usr/bin/env python3
import os, socket, sys
a = sys.argv[1:]
p = a[a.index("--socket") + 1]
try:
    os.unlink(p)
except FileNotFoundError:
    pass
s = socket.socket(socket.AF_UNIX)
s.bind(p)
s.listen(4)
import lbt_stub
lbt_stub.wait()
STUB
  chmod +x "$T/bin/fake-daemon.py"
  # The head, with `--list-sessions` answered from a file the case writes - `id<TAB>title<TAB>
  # live<TAB>...` a line, the shape `--ls` reads - so the live-session half of the advice is
  # measured and not guessed. `--probe` still answers "this build's protocol".
  cat > "$T/bin/letibot-tui" <<'STUB'
#!/usr/bin/env bash
case " $* " in *" --probe "*) exit 0 ;; esac
case " $* " in
  *" --list-sessions "*)
    if [ -n "${TUI_SESSIONS:-}" ] && [ -f "${TUI_SESSIONS}" ]; then cat "${TUI_SESSIONS}"; fi
    exit 0
    ;;
esac
printf 'tui %s\n' "$*" >> "$STUB_ARGV"
echo "letibot-tui: THE HEAD RAN"
STUB
  chmod +x "$T/bin/letibot-tui"
  # live_daemon DIR [ARGV...] -- a folder whose daemon is UP on its own socket, and its record;
  # DC_PID is that daemon, for kill_daemon.
  DC_PID=""
  live_daemon() {
    local d="$1" sock
    shift
    mkdir -p "$d" "$T/run/letibot"
    sock="$T/run/letibot/$(key_of "$d").sock"
    python3 "$T/bin/fake-daemon.py" --socket "$sock" "$@" > /dev/null 2>&1 &
    DC_PID=$!
    fake_pid "$DC_PID"
    printf '{"pid": %s, "workspace": "%s", "socket": "%s"}' \
      "$DC_PID" "$(cd "$d" && pwd -P)" "$sock" >"$T/run/letibot/$(key_of "$d").json"
    # The launcher's `live` is `ss`, so the case waits for the LISTEN rather than for a sleep.
    for _ in $(seq 1 200); do
      listens "$sock" && break
      sleep 0.05
    done
  }
  kill_daemon() {
    if [ -n "$DC_PID" ]; then
      kill "$DC_PID" 2> /dev/null || true
    fi
    DC_PID=""
  }
  # The two answers a running daemon gives about itself: one conversation loaded in it, and none.
  printf 's-live\tthe working one\ttrue\ttrue\t1\t42\tk3.1-pro\n' > "$T/tui-live"
  printf 's-rest\ton disk only\tfalse\tfalse\t0\t42\tdarwin-180b\n' > "$T/tui-none"

  # 1. A daemon answering from a DOOR (`--provider` on its argv) has no business with the port.
  fresh
  rm -f "$T/session-provider"
  live_daemon "$T/doorws" --dialect qwen --model k3.1-pro --provider kimi-code-global --bash
  out="$(RUN_WS="$T/doorws" RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_DARWIN" \
    run "$LOCAL_DARWIN_FILE" --continue s-1797262686873321547)"
  rc=$?
  refuse "a daemon on a provider door is not refused for what the local port serves" "$out" \
    "is serving"
  refuse "  ...and nothing is said about token ids" "$out" "invalid tokens"
  expect "  ...and the head attaches, resuming that session" "$(head_argv)" \
    "--resume s-1797262686873321547"
  if [ "$rc" = 0 ]; then
    echo "ok   ...and exits 0"
  else
    echo "FAIL ...and exits 0: exit $rc"
    printf '%s\n' "$out" | sed 's/^/     /'
    fails=$((fails + 1))
  fi
  kill_daemon

  # 2. The same fact spelled as a `door/MODEL` and no `--provider`: harnessd splits that name into
  # a provider too, so the launcher must read both spellings off the argv.
  fresh
  live_daemon "$T/doorws2" --dialect qwen --model kimi-code-global/k3.1-pro --bash
  out="$(RUN_WS="$T/doorws2" RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_DARWIN" \
    run "$LOCAL_DARWIN_FILE" --continue s-1797262686873321547)"
  refuse "a daemon bound to a door/MODEL pair is not refused for the port either" "$out" \
    "is serving"
  expect "  ...and the head attaches" "$out" "THE HEAD RAN"
  kill_daemon

  # 3. A LOCAL daemon really is bound to one model while the port serves another: that is the
  # mismatch the check exists for, so it is still refused - but with a daemon holding a live
  # session, no stop is offered, and the way forward is the attach that starts nothing.
  fresh
  live_daemon "$T/localws" --dialect qwen --model qwen-3.8-flash-next --bash
  out="$(RUN_WS="$T/localws" RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_DARWIN" \
    RUN_ENV="TUI_SESSIONS=$T/tui-live" \
    run "$LOCAL_DARWIN_FILE" --continue s-1797262686873321547)"
  rc=$?
  expect "a local daemon bound to another model than the port serves is refused" "$out" \
    "is bound to 'qwen-3\.8-flash-next' but 127\.0\.0\.1:8083 is serving 'darwin-180b'"
  if [ "$rc" -ne 0 ]; then
    echo "ok   ...and exits non-zero"
  else
    echo "FAIL ...and exits non-zero: exit $rc"
    fails=$((fails + 1))
  fi
  expect "  ...and it counts what is live in the daemon" "$out" "1 live session"
  refuse "  ...and it does NOT tell anyone to stop a daemon with a live session" "$out" "\-\-stop"
  expect "  ...and it names the attach instead" "$out" "\-\-attach"
  refuse "  ...and no head is handed to the mismatched daemon" "$(head_argv)" "--resume"
  kill_daemon

  # 4. With nothing live in it, the restart is the honest fix and is still said.
  fresh
  live_daemon "$T/localws2" --dialect qwen --model qwen-3.8-flash-next --bash
  out="$(RUN_WS="$T/localws2" RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_DARWIN" \
    RUN_ENV="TUI_SESSIONS=$T/tui-none" \
    run "$LOCAL_DARWIN_FILE" --continue s-1797262686873321547)"
  expect "with nothing live in the daemon the restart is offered" "$out" \
    "Fix:  letibot --stop && letibot"
  expect "  ...and it says the sessions are on disk" "$out" "nothing is lost"
  kill_daemon

  # 5. The SESSION is on a door even though the daemon was started locally (it was switched
  # there): its token ids go to the door, so the port's model is not its fact either.
  fresh
  printf 's-1797262686873321547\tkimi-code-global/k3.1-pro\n' > "$T/session-provider"
  live_daemon "$T/switchedws" --dialect qwen --model qwen-3.8-flash-next --bash
  out="$(RUN_WS="$T/switchedws" RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_DARWIN" \
    run "$LOCAL_DARWIN_FILE" --continue s-1797262686873321547)"
  refuse "a session the store says answers from a door is not refused for the port" "$out" \
    "is serving"
  expect "  ...and the head attaches to it" "$out" "THE HEAD RAN"
  kill_daemon
  rm -f "$T/session-provider"

  # 6. The attach the refusal names is the one that starts nothing and asks no model question.
  fresh
  live_daemon "$T/localws3" --dialect qwen --model qwen-3.8-flash-next --bash
  out="$(RUN_WS="$T/localws3" RUN_PATH_EXTRA="$CURLB" RUN_STUB_PROPS="$PROPS_DARWIN" \
    RUN_ENV="TUI_SESSIONS=$T/tui-live" \
    run "$LOCAL_DARWIN_FILE" --attach)"
  rc=$?
  expect "--attach reaches a daemon the model check would refuse" "$out" "attached to harnessd"
  if [ "$rc" = 0 ]; then
    echo "ok   ...and exits 0"
  else
    echo "FAIL ...and exits 0: exit $rc"
    printf '%s\n' "$out" | sed 's/^/     /'
    fails=$((fails + 1))
  fi
  kill_daemon
else
  echo "skip the start/--new cases: no python3 to listen on a unix socket"
fi

# restart_keeps_model_and_provider: a restart opens the daemon it stopped, so the model and the
# provider it was STARTED with come off the record. The record's pid is one no process can have,
# so nothing is stopped and the case is the start alone. This is above the stop cases because they
# replace the printing harnessd stub with a python daemon that never prints its argv.
mkdir -p "$T/restart-model" "$T/home/logs" "$T/run/letibot"
_rm_ws="$(cd "$T/restart-model" && pwd -P)"
_rm_key="$(printf '%s' "$_rm_ws" | key12)"
printf '{"pid": 4000000000, "workspace": "%s", "socket": "%s", "model": "glm-5.1", "provider": "glm"}' \
  "$_rm_ws" "$T/run/letibot/$_rm_key.sock" > "$T/run/letibot/$_rm_key.json"
out="$(RUN_WS="$T/restart-model" run "$ONESHOT_MODELS" --restart)"
# The daemon the start ran records its own argv (`STUB_ARGV`), which is where a started daemon's
# flags are read: the launcher starts it behind `detach`, so its stdout is in its log.
_rm_started="$(grep '^harnessd ' "$T/argv.log" 2> /dev/null | tail -1 || true)"
expect "a restart keeps the provider the daemon was started with" "$_rm_started" \
  "^harnessd .*--provider glm( |$)"
expect "  ...and the model" "$_rm_started" "^harnessd .*--model glm-5\.1( |$)"
refuse "  ...and it did not stop the daemon a stale pid named" "$out" "^stopped "
# The same record with the model a DOOR and no provider: the restart re-runs the flags the daemon
# was started with, so this is the `--model` ask once more, one process later, on the path the
# operator's `/restart` takes. A missing function here sends the new daemon to a local model that
# does not exist instead of to the door the record names.
printf '{"pid": 4000000000, "workspace": "%s", "socket": "%s", "model": "glm"}' \
  "$_rm_ws" "$T/run/letibot/$_rm_key.sock" > "$T/run/letibot/$_rm_key.json"
: > "$T/argv.log"
out="$(RUN_WS="$T/restart-model" run "$ONESHOT_MODELS" --restart)"
_rm_door="$(grep '^harnessd ' "$T/argv.log" 2> /dev/null | tail -1 || true)"
refuse "a restart of a daemon started on a door asks without a missing function" "$out" "command not found"
refuse "  ...and does not resolve the door as a local model" "$out" "no endpoint for this run"
expect "  ...and restarts the daemon on that name" "$_rm_door" "^harnessd .*--model glm( |$)"
kill "$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' \
  "$T/run/letibot/$_rm_key.json" 2> /dev/null | head -1)" 2> /dev/null || true
rm -f "$T/run/letibot/"*.json "$T/argv.log"

# ---------------------------------------------------------------------------
# A DAEMON THAT IS SHUTTING DOWN IS NOT A DAEMON IGNORING SIGTERM. Its orderly stop takes
# seconds and prints a `  stopping: ...` line per step; `--stop` waits thirty seconds relaying them.
if command -v python3 > /dev/null 2>&1; then
  mkdir -p "$T/home/logs" "$T/run/letibot" "$T/slow" "$T/stuck"
  # A daemon on its way out: it logs what it waits for where the launcher reads, takes seven
  # seconds, past the old five-second bound, and listens, since the start case needs one up.
  cat > "$T/bin/harnessd" << 'STUB'
#!/usr/bin/env python3
import hashlib, os, signal, socket, sys, time
if "--latest-session" in sys.argv:
    print("s-restart-1")
    sys.exit(0)
ws = sys.argv[sys.argv.index("--workspace") + 1]
sock = sys.argv[sys.argv.index("--socket") + 1]
key = hashlib.sha256(ws.encode()).hexdigest()[:12]
log = os.path.join(os.environ["HOME"], "logs", "harnessd-" + key + ".log")
slow = "--stuck" not in sys.argv and "--late" not in sys.argv
# A daemon that TAKES SIGTERM and does nothing with it: what a signal mask inherited across `exec`
# looks like from outside, and the case `letibot --restart` must refuse rather than spend a turn on.
deaf = "--deaf" in sys.argv
# A daemon that takes SIGTERM LATE: its own mask blocks the signal at first, so the launcher's five
# seconds run out - and what it does with the signal when it finally arrives is the whole question.
late = "--late" in sys.argv
s = socket.socket(socket.AF_UNIX)
try:
    os.unlink(sock)
except FileNotFoundError:
    pass
s.bind(sock)
s.listen(4)
def bye(_sig, _frm):
    if deaf:
        return
    if late:
        # Whether the restart marker was still beside the socket when the signal arrived: read
        # BEFORE it is removed, because removing it is the proof the launcher looks for.
        with open(sock + ".late.said", "w") as f:
            f.write("marker" if os.path.exists(sock + ".restart") else "gone")
    # A daemon of this build reads the restart marker, which is what keeps its jobs.
    try:
        os.unlink(sock + ".restart")
    except FileNotFoundError:
        pass
    with open(log, "a") as f:
        f.write("  stopping: the merge queues (a gate in flight is killed, its row put back in line)\n")
        f.write("  stopping: waiting up to 5s for subagent threads to leave\n")
    if late:
        # A daemon that took the signal LATE takes it like any other and goes: what the launcher
        # says afterwards is the only question this case is about.
        with open(log, "a") as f:
            f.write("  stopping: done\n")
        sys.exit(0)
    if slow:
        time.sleep(7)
        with open(log, "a") as f:
            f.write("  stopping: done\n")
        sys.exit(0)
    # A daemon that never goes: it is stuck INSIDE a step, which is what `--force` is for.
    time.sleep(600)
signal.signal(signal.SIGTERM, bye)
if late:
    # Blocked for eight seconds: past the launcher's five, so its refusal has already been said
    # when this signal is finally taken.
    signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM})
    time.sleep(8)
    signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGTERM})
import lbt_stub
lbt_stub.wait()
STUB
  chmod +x "$T/bin/harnessd"
  # The tui stub: `--stop` calls it for the interrupt and the start path for its probe — both
  # answer 0 and say nothing — and any other invocation is the head, which says it ran.
  cat > "$T/bin/letibot-tui" << 'STUB'
#!/usr/bin/env bash
for a in "$@"; do
  case "$a" in --probe|--interrupt-all) exit 0 ;; esac
done
echo "letibot-tui: THE HEAD RAN"
STUB
  chmod +x "$T/bin/letibot-tui"
  slow_daemon() { # slow_daemon DIR [EXTRA-ARG] -- a recorded daemon for that folder
    local dir="$1" extra="${2:-}" ws_p sock key
    ws_p="$(cd "$dir" && pwd -P)"
    key="$(printf '%s' "$ws_p" | key12)"
    sock="$T/run/letibot/$key.sock"
    env -i PATH="$RUN_PATH" HOME="$T/home" LBT_OWNER="$LBT_OWNER" LBT_TTL="$LBT_TTL" \
      "$T/bin/harnessd" --workspace "$ws_p" --socket "$sock" ${extra:+"$extra"} > /dev/null 2>&1 &
    fake_pid "$!"
    printf '{"pid": %s, "workspace": "%s", "socket": "%s"}' "$!" "$ws_p" "$sock" \
      > "$T/run/letibot/$key.json"
    echo "$!"
  }
  slow_daemon "$T/slow" > /dev/null
  out="$(RUN_WS="$T/slow" run "$DEFAULT_ONLY" --stop)"
  expect "a daemon that takes seven seconds to stop is waited for, not called stuck" \
    "$out" "^stopped "
  expect "  ...and the launcher relays what IT says it is waiting for" "$out" \
    "stopping: waiting up to 5s for subagent threads to leave"
  refuse "  ...and it is never called 'ignoring SIGTERM'" "$out" "ignoring SIGTERM"

  # AND THE TIMEOUT STILL COMES, with the advice only after it. A daemon wedged INSIDE a step
  # is exactly the case `--force` exists for; thirty seconds of patience is the difference
  # between a slow stop and a stuck one, so this case spends them.
  slow_daemon "$T/stuck" --stuck > /dev/null
  stuck_pid="$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' \
    "$T/run/letibot/$(printf '%s' "$(cd "$T/stuck" && pwd -P)" | key12).json" | head -1)"
  out="$(RUN_WS="$T/stuck" run "$DEFAULT_ONLY" --stop)"
  expect "a daemon wedged in a step is given its whole thirty seconds" "$out" \
    "still running 30s after SIGTERM"
  expect "  ...its own last words are said" "$out" \
    "it last said: stopping: waiting up to 5s for subagent threads"
  expect "  ...and only THEN is --force offered" "$out" "sends SIGKILL"
  kill -9 "$stuck_pid" 2> /dev/null || true
  rm -f "$T/run/letibot/"*.json

  # A daemon on its way out for twelve seconds. `sleep 12; :`, not `sleep 12`: bash execs a
  # single-command string, and the argv naming the socket would go with it.
  mkdir -p "$T/after"
  ws_p="$(cd "$T/after" && pwd -P)"
  key="$(printf '%s' "$ws_p" | key12)"
  sock="$T/run/letibot/$key.sock"
  bash -c 'sleep 12; :' _ bash --socket "$sock" &
  going=$!
  printf '{"pid": %s, "workspace": "%s", "socket": "%s"}' "$going" "$ws_p" "$sock" \
    > "$T/run/letibot/$key.json"
  out="$(RUN_WS="$T/after" run "$DEFAULT_ONLY")"
  expect "a daemon taking twelve seconds to go is waited for" "$out" \
    "is still going - waiting for it"
  refuse "  ...and the start never refuses on the old ten-second bound" "$out" "not taking heads"
  expect "  ...and it starts once that daemon is gone" "$out" "THE HEAD RAN"
  kill "$going" 2> /dev/null || true
  kill "$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' \
    "$T/run/letibot/$key.json" 2> /dev/null | head -1)" 2> /dev/null || true
  rm -f "$T/run/letibot/"*.json

  # A restart is ALL OR NOTHING: the signal goes first, the daemon taking the restart marker is the
  # proof it heard it, and nothing is interrupted until then. A restart therefore never calls
  # `--interrupt-all` - the daemon's own stop ends its turns - and the stub refuses it by name so a
  # regression that reintroduces the interrupt is a failed case and not a silent extra.
  cat > "$T/bin/letibot-tui" << 'STUB'
#!/usr/bin/env bash
for a in "$@"; do
  case "$a" in
    --probe) exit 0 ;;
    --interrupt-all)
      echo "letibot-tui: the interrupt ran on a restart" >&2
      exit 9
      ;;
  esac
done
echo "letibot-tui: THE HEAD RAN"
STUB
  chmod +x "$T/bin/letibot-tui"
  mkdir -p "$T/restart"
  restart_pid="$(slow_daemon "$T/restart")"
  out="$(RUN_WS="$T/restart" run "$DEFAULT_ONLY" --restart)"
  in_order "--restart says its steps in order" "$out" \
    "^restart: waiting for the daemon to exit \(pid $restart_pid\)" \
    "^restart: the daemon exited \(pid $restart_pid, [0-9]+\.[0-9]s\)$" \
    "^restart: starting harnessd \(built [0-9]{2}:[0-9]{2}\) · up \(" \
    "^restart: attaching$" \
    "THE HEAD RAN"
  expect "  ...and the slow exit names what the daemon waits on" "$out" \
    "^restart: waiting for the daemon to exit \(pid $restart_pid\) - waiting up to 5s for subagent threads"
  refuse "  ...and a restart never interrupts a turn: the daemon's own stop ends it" "$out" \
    "the interrupt ran on a restart"
  refuse "  ...and none of the plain stop's and start's lines" "$out" \
    "^stopped |no harnessd for|all turns stopped|predates --restart"
  kill "$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' \
    "$T/run/letibot/$(printf '%s' "$(cd "$T/restart" && pwd -P)" | key12).json" 2> /dev/null | head -1)" 2> /dev/null || true
  rm -f "$T/run/letibot/"*.json

  # AND A STOP THAT CANNOT COMPLETE INTERRUPTS NOTHING. A daemon that takes SIGTERM and does
  # nothing with it (what a mask inherited across `exec` looks like from outside) is exactly the
  # case that spent a turn for a daemon that was never replaced: five seconds, a refusal, and the
  # turn still running on a daemon that is still up.
  #
  # Its restart MARKER stays. A signal cannot be recalled, so a daemon that takes it a moment later
  # must still stop as a restart - keeping its host jobs for the next one - and removing the marker
  # here turned that late take into a plain stop that ended them.
  mkdir -p "$T/deaf"
  deaf_pid="$(slow_daemon "$T/deaf" --deaf)"
  out="$(RUN_WS="$T/deaf" run "$DEFAULT_ONLY" --restart)"
  expect "a restart whose daemon does not take SIGTERM is refused by name" "$out" \
    "^letibot: the daemon \(pid $deaf_pid\) has not taken SIGTERM in 5s, so it is still running"
  expect "  ...and says nothing was interrupted" "$out" "Nothing was interrupted: its turn is still running"
  expect "  ...and does not call the signal lost: it is pending" "$out" "The signal has been sent and"
  expect "  ...and says what the kept marker is for" "$out" "marker beside its socket is"
  refuse "  ...and the turn was not interrupted" "$out" "the interrupt ran on a restart"
  refuse "  ...and no daemon was started over the one still up" "$out" "THE HEAD RAN"
  expect "  ...the daemon is still there" "$([ -z "$(ps -o stat= -p "$deaf_pid" 2> /dev/null)" ] && echo gone || echo up)" "^up$"
  expect "  ...and the marker is KEPT, so a late take is still a restart" \
    "$([ -e "$T/run/letibot/$(printf '%s' "$(cd "$T/deaf" && pwd -P)" | key12).sock.restart" ] && echo there || echo no)" "^there$"
  kill "$deaf_pid" 2> /dev/null || true
  rm -f "$T/run/letibot/"*.json

  # A DAEMON THAT TAKES THE SIGNAL LATE IS STILL A RESTART. The five-second wait is a refusal to
  # start over a daemon that is still up, not a licence to remove its marker: the signal goes out
  # once, and the daemon that takes it six seconds later must read it as a restart - keeping the
  # host jobs - and not as a plain stop that ends them.
  mkdir -p "$T/late"
  late_pid="$(slow_daemon "$T/late" --late)"
  out="$(RUN_WS="$T/late" run "$DEFAULT_ONLY" --restart)"
  expect "a restart whose daemon takes the signal late is refused the same way" "$out" \
    "^letibot: the daemon \(pid $late_pid\) has not taken SIGTERM in 5s"
  _late_key="$(printf '%s' "$(cd "$T/late" && pwd -P)" | key12)"
  expect "  ...and the marker is there for the late take" \
    "$([ -e "$T/run/letibot/$_late_key.sock.restart" ] && echo there || echo no)" "^there$"
  # It takes the signal at eight seconds; the marker is what it read, and its own handler removes
  # it - which is the only thing that makes the stop a restart's rather than a plain stop's.
  _late_tenths=0
  while [ -e "$T/run/letibot/$_late_key.sock.restart" ] && [ "$_late_tenths" -lt 30 ]; do
    sleep 0.5
    _late_tenths=$((_late_tenths + 1))
  done
  expect "  ...and the daemon read the marker when the signal arrived" \
    "$(cat "$T/run/letibot/$_late_key.sock.late.said" 2> /dev/null)" "^marker$"
  expect "  ...so it stopped as a restart and consumed the marker" \
    "$([ -e "$T/run/letibot/$_late_key.sock.restart" ] && echo there || echo no)" "^no$"
  refuse "  ...and no replacement was started over it" "$out" "THE HEAD RAN"
  kill "$late_pid" 2> /dev/null || true
  rm -f "$T/run/letibot/"*.json

  # A RECORD THAT NAMES ANOTHER PROCESS is a restart with nowhere to send its signal: every check
  # that can be made is made before anything happens, and the refusal names the check.
  mkdir -p "$T/moved"
  moved_pid="$(slow_daemon "$T/moved")"
  bash -c 'sleep 60; :' _ & other_pid=$!
  _moved_ws="$(cd "$T/moved" && pwd -P)"
  _moved_key="$(printf '%s' "$_moved_ws" | key12)"
  printf '{"pid": %s, "workspace": "%s", "socket": "%s"}' "$other_pid" "$_moved_ws" \
    "$T/run/letibot/$_moved_key.sock" > "$T/run/letibot/$_moved_key.json"
  out="$(RUN_WS="$T/moved" run "$DEFAULT_ONLY" --restart)"
  expect "a record naming another pid refuses the restart before anything" "$out" \
    "^letibot: the record beside .* names pid $other_pid, a live process that is not the daemon \\($moved_pid\\)"
  expect "  ...and says nothing was interrupted" "$out" "Nothing was signalled and no turn was interrupted"
  refuse "  ...and nothing was interrupted" "$out" "the interrupt ran on a restart"
  refuse "  ...and no second daemon was started" "$out" "THE HEAD RAN"
  expect "  ...neither process was signalled" "$([ -z "$(ps -o stat= -p "$other_pid" 2> /dev/null)" ] && echo gone || echo up)" "^up$"
  kill "$other_pid" "$moved_pid" 2> /dev/null || true
  rm -f "$T/run/letibot/"*.json

  # NOTHING LISTENING, a record naming a live pid: a daemon is not there, so there is nothing to
  # restart and no signal to send. Refused before anything, naming what it found.
  mkdir -p "$T/absent"
  bash -c 'sleep 60; :' _ & absent_pid=$!
  _absent_ws="$(cd "$T/absent" && pwd -P)"
  _absent_key="$(printf '%s' "$_absent_ws" | key12)"
  printf '{"pid": %s, "workspace": "%s", "socket": "%s"}' "$absent_pid" "$_absent_ws" \
    "$T/run/letibot/$_absent_key.sock" > "$T/run/letibot/$_absent_key.json"
  out="$(RUN_WS="$T/absent" run "$DEFAULT_ONLY" --restart)"
  expect "a restart of a folder with nothing listening is refused" "$out" \
    "^letibot: nothing is listening on .* so there is no daemon to restart"
  expect "  ...and says nothing was signalled" "$out" "Nothing was signalled and no turn was interrupted"
  refuse "  ...and no daemon was started" "$out" "THE HEAD RAN"
  kill "$absent_pid" 2> /dev/null || true
  rm -f "$T/run/letibot/"*.json

  # A RECORD NAMES THE DAEMON, NOT THE PROCESS THAT ACQUIRED THE FOLDER CLAIM. The flock is an
  # open file description inherited across fork: a live parent holds it while the daemon rewrites
  # the lock file with its own pid, so /proc/locks names the parent. `--new` must record the
  # daemon's pid, and `--restart` must proceed on the old record that named the parent.
  mkdir -p "$T/bin-lock" "$T/lockfold"
  cp "$ROOT/tests/support/lbt_stub.py" "$T/bin-lock/" # its daemon stub imports the wait loop
  cp "$T/bin/letibot-multi.default" "$T/bin-lock/letibot-multi"
  cp "$T/bin/where-json" "$T/bin-lock/where-json"
  cat > "$T/bin-lock/letibot-tui" << 'STUB'
#!/usr/bin/env bash
case " $* " in *" --probe "*) exit 0 ;; esac
printf 'tui %s\n' "$*" >> "$STUB_ARGV"
echo "letibot-tui: THE HEAD RAN"
STUB
  cat > "$T/bin-lock/harnessd" << 'STUB'
#!/usr/bin/env python3
import fcntl, os, socket, sys
if "--latest-session" in sys.argv:
    print("s-latest")
    sys.exit(0)
if "--show-session" in sys.argv:
    print("id        s-latest")
    print("project   -")
    print("provider  -")
    sys.exit(0)
if "--socket" not in sys.argv:
    sys.exit(0)
sock = sys.argv[sys.argv.index("--socket") + 1]
lock = sock[:-5] + ".lock" if sock.endswith(".sock") else sock + ".lock"
side = os.path.dirname(os.environ["STUB_ARGV"])
# The launcher-side parent: opens and flocks the claim, then becomes a plain waiter whose argv
# names neither harnessd nor the socket - /proc/locks lists it, pid_is_daemon rejects it.
f = open(lock, "w")
fcntl.flock(f, fcntl.LOCK_EX)
f.write(str(os.getpid()))
f.flush()
open(os.path.join(side, "lockholder.pid"), "w").write(str(os.getpid()))
child = os.fork()
if child:
    os.execv("/bin/sh", ["sh", "-c", "while kill -0 %d 2>/dev/null; do sleep 0.1; done" % child])
# The daemon: writes its own pid into the lock file (FolderClaim::write_pid), logs argv, listens.
g = open(lock, "r+")
g.truncate(0)
g.write(str(os.getpid()))
g.flush()
open(os.path.join(side, "daemon.pid"), "w").write(str(os.getpid()))
with open(os.environ["STUB_ARGV"], "a") as log:
    log.write("harnessd " + " ".join(sys.argv[1:]) + "\n")
try:
    os.unlink(sock)
except FileNotFoundError:
    pass
s = socket.socket(socket.AF_UNIX)
s.bind(sock)
s.listen(4)
import lbt_stub
lbt_stub.wait()
STUB
  chmod +x "$T/bin-lock/letibot-tui" "$T/bin-lock/harnessd"
  : > "$T/argv.log"
  out="$(RUN_WS="$T/lockfold" RUN_ENV="LETIBOT_BIN=$T/bin-lock" run "$DEFAULT_ONLY" --new "the lockfold")"
  expect "a --new start records the daemon's own pid" "$(pid_of "$T/lockfold")" "^$(cat "$T/daemon.pid")$"
  if [ "$(cat "$T/lockholder.pid")" != "$(cat "$T/daemon.pid")" ]; then
    echo "ok   ...not the live process that acquired the folder lock"
  else
    echo "FAIL ...the lock holder was the daemon itself, so the case tests nothing"
    fails=$((fails + 1))
  fi
  # The record an older launcher left names that live parent; the restart must act on the daemon
  # listening on the socket, not refuse the record.
  _lf_key="$(key_of "$T/lockfold")"
  _lf_ws="$(cd "$T/lockfold" && pwd -P)"
  printf '{"workspace": "%s", "socket": "%s", "pid": %s}' "$_lf_ws" \
    "$T/run/letibot/$_lf_key.sock" "$(cat "$T/lockholder.pid")" > "$T/run/letibot/$_lf_key.json"
  : > "$T/argv.log"
  out="$(RUN_WS="$T/lockfold" RUN_ENV="LETIBOT_BIN=$T/bin-lock" run "$DEFAULT_ONLY" --restart)"
  refuse "a record naming the daemon's parent launcher does not refuse a restart" "$out" \
    "a live process that is not the daemon"
  expect "  ...and the restart replaces the daemon and attaches" "$out" "THE HEAD RAN"
  kill "$(cat "$T/daemon.pid" 2> /dev/null)" 2> /dev/null || true
  kill "$(cat "$T/lockholder.pid" 2> /dev/null)" 2> /dev/null || true
  rm -f "$T/run/letibot/"*.json "$T/run/letibot/"*.lock
else
  echo "skip the stop and start-wait cases: no python3"
fi

# ---------------------------------------------------------------------------
# install_and_launcher_name_the_same_binary: `~/.local/bin/letibot` links into a checkout with
# its own target/release, and the binaries beside the command typed are the ones run.
mkdir -p "$T/co/scripts" "$T/co/target/release" "$T/inst"
cp "$LAUNCHER" "$T/co/scripts/letibot"
for d in co/target/release inst; do
  printf '#!/bin/sh\n[ $# -eq 0 ] && exit 0\necho "harnessd from %s"\n' "$d" > "$T/$d/harnessd"
  chmod +x "$T/$d/harnessd"
  cp "$T/bin/letibot-multi.default" "$T/$d/letibot-multi"
  cp "$T/bin/where-json" "$T/$d/where-json"
done
ln -sf "$T/co/scripts/letibot" "$T/inst/letibot"
out="$(cd "$T/ws" && env -i PATH="$RUN_PATH" HOME="$T/home" XDG_RUNTIME_DIR="$T/run" \
  LETIBOT_ROOM_SOCKET="$ROOM_SOCK" "$(command -v bash)" "$T/inst/letibot" "q" 2>&1 < /dev/null)"
expect "install_and_launcher_name_the_same_binary: a linked launcher runs the installed build" \
  "$out" "^harnessd from inst$"
out="$(cd "$T/ws" && env -i PATH="$RUN_PATH" HOME="$T/home" XDG_RUNTIME_DIR="$T/run" \
  LETIBOT_ROOM_SOCKET="$ROOM_SOCK" "$(command -v bash)" "$T/co/scripts/letibot" "q" 2>&1 < /dev/null)"
expect "  ...and the checkout's own script runs its target/release" "$out" "^harnessd from co/target/release$"

# A SESSION THAT LIVES ON A HOST (`docs/remote-hosts.md` RH4): the verb passes through, and an
# attach goes to the forwarded socket the rundir record names, not to this folder's daemon.

# Which socket this folder's daemon listens on, for programs that drive letibot. The launcher
# hands the folder to the binary's resolver (`crates/letibot/tests/where.rs` holds the equality).
out="$(run "$DEFAULT_ONLY" --where --ensure --json)"
expect "--where is the resolver verb's, with this folder and both modifiers" "$out" \
  "^letibot-multi where .*/ws --ensure --json$"
refuse "  ...and the launcher starts nothing of its own for it" "$out" "^harnessd "
out="$(run "$DEFAULT_ONLY" --where)"
expect "--where with no modifier asks the same question" "$out" "^letibot-multi where .*/ws$"
for modifier in --ensure --json; do
  out="$(run "$DEFAULT_ONLY" "$modifier")"
                                                  rc=$?
  refusal "$modifier alone is refused by name, as --force is" "$rc" "$out" \
    "^letibot: $modifier only means something with --where" "--where"
done

out="$(run "$DEFAULT_ONLY" --migrate s-4242 --to lab2x1)"
expect "--migrate is handed to the migration verb with this box's store" "$out" \
  "^letibot-multi migrate s-4242 --to lab2x1 --store "
expect "  ...which is the data DIRECTORY, not a file of it" "$out" \
  "^letibot-multi migrate s-4242 --to lab2x1 --store $T/xdgdata/letibot'?$"
refuse "  ...and never this folder's project file, which is not where the session's rows are" "$out" \
  "--store .*/projects/"
refuse "  ...and never the legacy sessions.db beside the set" "$out" \
  "--store .*/letibot/sessions.db"
refuse "  ...and the launcher never starts a daemon for it" "$out" "^harnessd "

out="$(run "$DEFAULT_ONLY" --reattach s-4242)"
expect "--reattach is the same verb's other spelling" "$out" \
  "^letibot-multi migrate --reattach s-4242 --store "
expect "  ...with the same store, because the same rule reads it" "$out" \
  "^letibot-multi migrate --reattach s-4242 --store $T/xdgdata/letibot'?$"

# `attach github S` is a verb too, and the reason is the same: a word the launcher does not
# know is sent to the model as a prompt, which is a billed turn for a typo.
out="$(run "$DEFAULT_ONLY" attach github stroppy-io)"
expect "attach github is handed to the reviewer seat" "$out" \
  "^letibot-multi attach github stroppy-io$"
refuse "  ...and the launcher starts nothing for it" "$out" "^harnessd "

out="$(run "$DEFAULT_ONLY" attach gitlab stroppy-io)"
expect "  ...and a source that is not github is refused by name" "$out" \
  "attach knows one source and it is .github"

# The record a move writes. Its socket does not exist here, so the launcher re-establishes the
# forward first and then hands the head the forwarded socket.
mkdir -p "$T/run/letibot"
# A head stub that says what it was handed — the last case above leaves one that only says
# it ran, and what this case is about is the ARGUMENTS.
cat > "$T/bin/letibot-tui" << 'STUB'
#!/usr/bin/env bash
printf 'head'; printf ' %q' "$@"; printf '\n'
STUB
chmod +x "$T/bin/letibot-tui"
printf '{"workspace": "/elsewhere/checkout/4242", "socket": "%s", "host": "lab2x1", "session": "s-4242"}' \
  "$T/run/letibot/migrated-s-4242.sock" > "$T/run/letibot/migrated-s-4242.json"
out="$(run "$DEFAULT_ONLY" --session s-4242)"
expect "a moved session's forward is re-established before the head runs" "$out" \
  "re-establishing the forward"
expect "  ...and the head is handed the FORWARDED socket" "$out" \
  "--socket $T/run/letibot/migrated-s-4242.sock"
expect "  ...and resumes that session, not this folder's" "$out" "--resume s-4242"
refuse "  ...and no daemon is started for this folder" "$out" "^harnessd "
rm -f "$T/run/letibot/migrated-s-4242.json"

# ---------------------------------------------------------------------------
# THE LAUNCHER STARTS THE BOX'S ROOM, before a session opens, since `room` is seated at open.
# A run starts one and a second finds it; `--daemons`/`--ls` see it; a failed start prints the
# coordinator's words and the run goes on; `--room --stop` and `--stop --all` stop it.
# One per box is the lease's guarantee, measured in `crates/room/src/lease.rs`.
if command -v python3 > /dev/null 2>&1; then
  room_argv() { grep '^room ' "$T/room-argv.log" 2> /dev/null || true; }
  # The room-capable daemon stub, restored — the sections above replace `$T/bin/harnessd`
  # (one of them with a daemon that LISTENS and never exits, which would hang a one-shot here).
  room_stub() {
    cat > "$T/bin/harnessd" << 'STUB'
#!/usr/bin/env bash
if [ "${1:-}" = "--room" ]; then
  exec -a harnessd python3 "$(dirname "$0")/harnessd-room.py" --room
fi
printf 'harnessd'; printf ' %q' "$@"; printf '\n'
STUB
    chmod +x "$T/bin/harnessd"
  }
  # A room of this case's own. The suite's shared one has been up since its first case, and
  # "the launcher starts one" cannot be seen against a socket that is already serving — the old
  # binder holds it even after its file is removed, which is exactly the property `live` documents.
  room_kill() {
    local p i=0
    p="$(cat "$T/room/pid" 2> /dev/null || true)"
    if [ -n "$p" ]; then
      kill "$p" 2> /dev/null || true
      while [ "$i" -lt 40 ] && kill -0 "$p" 2> /dev/null; do
                                                            sleep 0.05
                                                                        i=$((i + 1))
      done
    fi
    rm -f "$T/room/room.sock" "$T/room/room.lease" "$T/room/pid" "$T/room/room.json"
  }
  room_stub
  room_kill
  : > "$T/room-argv.log"
  mkdir -p "$T/roomws"
  out="$(RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --room)"
  expect "--room starts the box's coordinator" "$out" "^letibot: the room is up"
  expect "  ...and says which socket it serves" "$out" "socket +$ROOM_SOCK"
  expect "  ...and names the lease the coordinator holds" "$out" "lease  *$T/room/room.lease"
  expect "  ...and is handed --room and nothing else" "$(room_argv)" "^room --room$"
  # The record, in the launcher's own shape - `role: room` is what tells it from a folder's - and
  # beside the socket it points at, not in `$RUNDIR`: a room's pointer goes where the room lives.
  if grep -q '"role": "room"' "$T/room/room.json" 2> /dev/null; then
    echo "ok   ...and writes the record \`--daemons\` reads, marked role room"
  else
    echo "FAIL ...and writes the record \`--daemons\` reads:"
    sed 's/^/     /' "$T/room/room.json" 2> /dev/null || echo "     (no record at all)"
    fails=$((fails + 1))
  fi
  # And it outlives the run that asked. The launcher has exited by the time this reads the
  # pid — that is the whole of "a coordinator that dies with its asker is worse than none".
  room_pid="$(sed -n 's/.*"pid": *\([0-9][0-9]*\).*/\1/p' "$T/room/room.json" 2> /dev/null | head -1)"
  if [ -n "$room_pid" ] && kill -0 "$room_pid" 2> /dev/null; then
    echo "ok   ...and the coordinator is still alive after the launcher exited (pid $room_pid)"
  else
    echo "FAIL ...and the coordinator is still alive after the launcher exited (pid '${room_pid:-none}')"
    fails=$((fails + 1))
  fi

  # A second run starts NOTHING — one per box, and the check is the coordinator's own argv log.
  : > "$T/room-argv.log"
  out="$(RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --room)"
  refuse "a second run does not start a second coordinator" "$out" "no room on this box"
  if [ -z "$(room_argv)" ]; then echo "ok   ...and nothing was started over it"; else
    echo "FAIL ...and nothing was started over it:"
                                                     room_argv | sed 's/^/     /'
    fails=$((fails + 1))
  fi
  out="$(RUN_WS="$T/roomws" run "$DEFAULT_ONLY" "one question")"
  refuse "  ...nor does a plain run" "$out" "no room on this box"
  if [ -z "$(room_argv)" ]; then echo "ok   ...and a plain run starts nothing either"; else
    echo "FAIL ...and a plain run starts nothing either:"
                                                           room_argv | sed 's/^/     /'
    fails=$((fails + 1))
  fi

  # The launcher's own tools see it: a daemon the operator's tools cannot see is a daemon they cannot stop. `--ls` is where that shows: one
  # numbered row for the box's room, as for any folder's daemon.
  out="$(RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --ls)"
  expect "--ls numbers it as the box's room" "$out" "the box's room +up"

  # A START THAT FAILS IS SAID, NOT SWALLOWED: the loser of the lease exits with the holder's
  # name, the launcher prints it and the run goes on.
  room_kill
  cat > "$T/bin/harnessd" << 'STUB'
#!/usr/bin/env bash
if [ "${1:-}" = "--room" ]; then
  echo "harnessd: another room coordinator is alive here: box/4242/1 (pid 4242) holds /x/room.lease and beat 3s ago. Two coordinators are two rooms with one name, so this one will not start." >&2
  exit 1
fi
printf 'harnessd'; printf ' %q' "$@"; printf '\n'
STUB
  chmod +x "$T/bin/harnessd"
  : > "$T/room-argv.log"
  out="$(RUN_WS="$T/roomws" run "$DEFAULT_ONLY" "one question")"
  expect "a coordinator that will not start is SAID" "$out" "the box's room did not start"
  expect "  ...in the coordinator's own words, naming the holder" "$out" \
    "another room coordinator is alive here: box/4242/1"
  expect "  ...and the run goes on regardless" "$out" "^harnessd .*--prompt one"
  refuse "  ...and the tool's refusal is not replaced by silence" "$out" "the room is up"

  # And `--room --stop` stops it — the record goes with the process it names.
  room_stub
  RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --room > /dev/null 2>&1
  room_pid="$(sed -n 's/.*"pid": *\([0-9][0-9]*\).*/\1/p' "$T/room/room.json" 2> /dev/null | head -1)"
  out="$(RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --room --stop)"
  expect "--room --stop stops the box's room" "$out" "^stopped the room"
  if [ ! -f "$T/room/room.json" ]; then echo "ok   ...and its record goes with it"; else
    echo "FAIL ...and its record goes with it"
                                                fails=$((fails + 1))
  fi
  if [ -n "$room_pid" ] && kill -0 "$room_pid" 2> /dev/null; then
    echo "FAIL ...and the process is gone (pid $room_pid is still there)"
                                                                           fails=$((fails + 1))
  else
    echo "ok   ...and the process is gone"
  fi

  # `--stop --all` sees it too - a stop must not leave a daemon running.
  RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --room > /dev/null 2>&1
  out="$(RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --stop --all)"
  expect "--stop --all stops the box's room" "$out" "stopped .*room-workspace"
  if [ ! -f "$T/room/room.json" ]; then echo "ok   ...and its record goes with it"; else
    echo "FAIL ...and its record goes with it"
                                                fails=$((fails + 1))
  fi

  # `--stop N` stops it by the number `--ls` printed. The room's record is `room-<host key>.json`,
  # not workspace-keyed, so `retarget` must read the record the number names.
  RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --room > /dev/null 2>&1
  n="$(RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --ls | grep -F "the box's room" | awk '{ print $1; exit }')"
  if [ -n "$n" ]; then echo "ok   ...and --ls gives it a number ($n)"; else
    echo "FAIL ...and --ls gives it a number: no room row in:"
    RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --ls | sed 's/^/     /'
                                                                    fails=$((fails + 1))
  fi
  # A `letibot-tui` that refuses, because the real one does: a coordinator's socket speaks the
  # room's protocol, so the session protocol's interrupt comes back a refusal. That is what makes
  # the check below a measurement rather than a sentence the suite cannot falsify.
  cat > "$T/bin/letibot-tui" << 'STUB'
#!/usr/bin/env bash
echo "letibot-tui: this socket does not speak the session protocol" >&2
exit 1
STUB
  chmod +x "$T/bin/letibot-tui"
  out="$(RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --stop "$n")"
  expect "--stop N stops the box's room by its number" "$out" "^stopped the box's room"
  refuse "  ...without sending it the session protocol's interrupt" "$out" "interrupt did not go through"
  if [ ! -f "$T/room/room.json" ]; then echo "ok   ...and its record goes with it"; else
    echo "FAIL ...and its record goes with it"
                                                fails=$((fails + 1))
  fi
  cp "$T/bin/harnessd" "$T/bin/letibot-tui"

  # A SCRATCH ROOM LEAVES THE BOX'S RUNTIME DIR ALONE. A scratch HOME moves the room's DATA dir -
  # socket, lease, chat - and does NOT move `$XDG_RUNTIME_DIR`, which belongs to the uid. The room's
  # name is the HOST, so a scratch room and the box's own room derive the SAME socket name in their
  # own data dirs, and one pointer name is all a shared runtime dir holds: on 2026-12-30 a
  # screenshot run with HOME under /tmp/qe wrote `room-lab2x1-h-khaprov-com-3ae2b753.json` into
  # /run/user/1000/letibot pointing at a /tmp socket, and the live box's `--ls` and `--stop N` read
  # that. The pointer therefore lives BESIDE THE SOCKET, with everything else the room owns.
  # `$T/run` is the box's runtime dir here, `$T/scratch-data` the scratch one, and neither room has
  # a `LETIBOT_ROOM_SOCKET`: the socket is the launcher's own derivation from its data dir.
  room_stub
  room_kill
  # Where each room's socket IS, from the launcher's own words (`--room --stop` with nothing
  # serving names the socket it looked at) rather than from a second derivation in this suite.
  box_sock="$(ROOM_SOCK_OVERRIDE='' RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --room --stop |
    sed -n 's/^no room on this box (\(.*\))$/\1/p')"
  scratch_sock="$(ROOM_SOCK_OVERRIDE='' RUN_XDG_DATA_HOME="$T/scratch-data" RUN_WS="$T/roomws" \
    run "$DEFAULT_ONLY" --room --stop | sed -n 's/^no room on this box (\(.*\))$/\1/p')"
  if [ -n "$box_sock" ] && [ -n "$scratch_sock" ] &&
    [ "$box_sock" != "$scratch_sock" ] &&
    [ "$(basename "$box_sock")" = "$(basename "$scratch_sock")" ]; then
    echo "ok   the box's room and a scratch room share ONE pointer name ($(basename "$scratch_sock"))"
  else
    echo "FAIL the box's room and a scratch room share ONE pointer name: box=$box_sock scratch=$scratch_sock"
    fails=$((fails + 1))
  fi
  # The same coordinator stub, binding the socket it is TOLD (`ROOM_SOCK_BIND`) instead of
  # `$LETIBOT_ROOM_SOCKET`: neither room here has one, so the derived path is the only one there is.
  cat > "$T/bin/harnessd-room-bind.py" << 'PY'
import os, socket, sys, time
p = os.environ["ROOM_SOCK_BIND"]
with open(os.environ["ROOM_ARGV"], "a") as f:
    f.write("room " + " ".join(sys.argv[1:]) + "\n")
os.makedirs(os.path.dirname(p), exist_ok=True)
try: os.unlink(p)
except FileNotFoundError: pass
s = socket.socket(socket.AF_UNIX); s.bind(p); s.listen(4)
now = int(time.time() * 1000)
with open(p[:-5] + ".lease", "w") as f:
    f.write("box/%d/1\t%d\t%d\t%d\n" % (os.getpid(), os.getpid(), now, now))
import lbt_stub
lbt_stub.wait()
PY
  cat > "$T/bin/harnessd" << 'STUB'
#!/usr/bin/env bash
if [ "${1:-}" = "--room" ]; then
  exec -a harnessd python3 "$(dirname "$0")/harnessd-room-bind.py" --room
fi
printf 'harnessd'; printf ' %q' "$@"; printf '\n'
STUB
  chmod +x "$T/bin/harnessd"
  # The box's own room first, so what the scratch run must not touch is a live pointer with a pid.
  RUN_ENV="ROOM_SOCK_BIND=$box_sock" ROOM_SOCK_OVERRIDE='' RUN_WS="$T/roomws" \
    run "$DEFAULT_ONLY" --room > /dev/null 2>&1
  box_rec="${box_sock%.sock}.json"
  box_pid="$(sed -n 's/.*"pid": *\([0-9][0-9]*\).*/\1/p' "$box_rec" 2> /dev/null | head -1)"
  if [ -n "$box_pid" ] && grep -q '"role": "room"' "$box_rec" 2> /dev/null; then
    echo "ok   the box's room keeps its pointer beside its socket (pid $box_pid)"
  else
    echo "FAIL the box's room keeps its pointer beside its socket: $box_rec"
    find "$T/run/letibot" -maxdepth 1 -name '*.json' 2> /dev/null | sed 's/^/     in the runtime dir: /'
    fails=$((fails + 1))
  fi
  out="$(RUN_ENV="ROOM_SOCK_BIND=$scratch_sock" ROOM_SOCK_OVERRIDE='' \
    RUN_XDG_DATA_HOME="$T/scratch-data" RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --room)"
  expect "a scratch room starts its own coordinator" "$out" "^letibot: the room is up"
  expect "  ...at the socket its own data dir derives" "$out" "socket +$scratch_sock"
  # THE POISON, named by what it points at: a pointer the live box reads that names a scratch
  # socket. One pointer name for two rooms is what lets a scratch start write it.
  if grep -l -- "$scratch_sock" "$T/run/letibot"/*.json > /dev/null 2>&1; then
    echo "FAIL ...and NOTHING in the box's runtime dir points at the scratch socket:"
    grep -l -- "$scratch_sock" "$T/run/letibot"/*.json 2> /dev/null | sed 's/^/     poison: /' || true
    fails=$((fails + 1))
  else
    echo "ok   ...and NOTHING in the box's runtime dir points at the scratch socket"
  fi
  if [ -n "$box_pid" ] &&
    [ "$(sed -n 's/.*"pid": *\([0-9][0-9]*\).*/\1/p' "$box_rec" 2> /dev/null | head -1)" = "$box_pid" ]; then
    echo "ok   ...and the box's own pointer still names the box's room (pid $box_pid)"
  else
    echo "FAIL ...and the box's own pointer still names the box's room:"
    sed 's/^/     /' "$box_rec" 2> /dev/null || echo "     (the box's pointer is gone)"
    fails=$((fails + 1))
  fi
  # The pointer lives beside the data dir - the spec - whether or not the socket fits there: on a
  # Mac `$T` is `/var/folders/...`, the scratch socket moves to the short dir and only the basename
  # is still the host key's. Same path as `${scratch_sock%.sock}.json` whenever the socket fits.
  scratch_rec="$T/scratch-data/letibot/$(basename "$scratch_sock" .sock).json"
  if grep -q '"role": "room"' "$scratch_rec" 2> /dev/null; then
    echo "ok   ...and keeps its own pointer beside its own socket"
  else
    echo "FAIL ...and keeps its own pointer beside its own socket:"
    printf '     no pointer at %s\n' "$scratch_rec"
    fails=$((fails + 1))
  fi
  # The scratch room is still a room its own run can see and stop: the pointer moved, it did not
  # go missing.
  out="$(ROOM_SOCK_OVERRIDE='' RUN_XDG_DATA_HOME="$T/scratch-data" RUN_WS="$T/roomws" \
    run "$DEFAULT_ONLY" --ls)"
  expect "  ...so --ls of the scratch run numbers its room" "$out" "the box's room +up"
  out="$(ROOM_SOCK_OVERRIDE='' RUN_XDG_DATA_HOME="$T/scratch-data" RUN_WS="$T/roomws" \
    run "$DEFAULT_ONLY" --room --stop)"
  expect "  ...and --room --stop stops it" "$out" "^stopped the room"
  if [ ! -f "$scratch_rec" ]; then
    echo "ok   ...and its pointer goes with it"
  else
    echo "FAIL ...and its pointer goes with it"
    fails=$((fails + 1))
  fi
  if [ -f "$box_rec" ]; then
    echo "ok   ...and the box's own pointer is still there"
  else
    echo "FAIL ...and the box's own pointer is still there"
    fails=$((fails + 1))
  fi
  # The box's room back down: this suite's later cases have no use for a derived-socket room.
  ROOM_SOCK_OVERRIDE='' RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --room --stop > /dev/null 2>&1
  rm -f "$box_sock" "${box_sock%.sock}.lease" "$box_rec"
  room_stub

  # The host key against the table `letibot_room::lease` pins: a disagreeing key would look for
  # a socket no coordinator binds and start one every run.
  mkdir -p "$T/unamebin"
  cat > "$T/unamebin/uname" << 'STUB'
#!/usr/bin/env bash
if [ "${1:-}" = "-n" ]; then printf '%s\n' "MacBook-Pro"; exit 0; fi
exec /usr/bin/uname "$@"
STUB
  chmod +x "$T/unamebin/uname"
  # On macOS the launcher asks scutil for LocalHostName before uname, so stub it too.
  cat > "$T/unamebin/scutil" << 'STUB'
#!/usr/bin/env bash
if [ "${1:-}" = "--get" ] && [ "${2:-}" = "LocalHostName" ]; then printf '%s\n' "MacBook-Pro"; exit 0; fi
exit 1
STUB
  chmod +x "$T/unamebin/scutil"
  out="$(ROOM_SOCK_OVERRIDE='' RUN_PATH_EXTRA="$T/unamebin:" RUN_WS="$T/roomws" \
    run "$DEFAULT_ONLY" --room --stop 2>&1)"
  # `--room --stop` with no `LETIBOT_ROOM_SOCKET` is the derivation and nothing else: it names the
  # socket the launcher would look at on a box whose `uname -n` is MacBook-Pro.
  expect "the launcher derives the room's socket from the host, as the Rust does" "$out" \
    "no room on this box \(.*/room-macbook-pro-45a1c8db.sock\)"

  # A DATA DIR TOO DEEP FOR A SOCKET PATH. `sun_path` caps a filesystem socket path at 104 bytes on
  # macOS and 108 on Linux, so a data dir under a long HOME — a macOS `$TMPDIR`, a deep scratch
  # tree — makes `<data dir>/room-<host key>.sock` a path the kernel refuses: the bind dies with
  # `AF_UNIX path too long` and the room never starts. The socket goes in a short directory of its
  # own under /tmp (mode 0700), keyed by a hash of the data dir so two scratch HOMEs never share
  # one, and the pointer beside the data dir names it. THE DATA DIR HERE CROSSES 104 BYTES ON
  # LINUX TOO, so the gate catches the fault on either platform; the case above (a short data dir)
  # is unchanged.
  deep_data="$T/deep"
  for i in 1 2 3 4 5 6 7 8 9 10 11; do
    deep_data="$deep_data/room-socket-long-path-$i"
  done
  deep_dir="$deep_data/letibot"
  deep_long="$deep_dir/room-macbook-pro-45a1c8db.sock"
  # The short root this case moves the room into has to be SHORT ITSELF on macOS, where `$T` is a
  # `/var/folders/...` path: a directory under `$T` would be a second copy of the fault. Per run so
  # two suites on one box never share one; mode 0700 made by the launcher.
  deep_short="/tmp/letibot-roomtest-$$"
  deep_long_len="$(printf '%s' "$deep_long" | LC_ALL=C wc -c | tr -d ' ')"
  if [ "$deep_long_len" -ge 108 ]; then
    echo "ok   the deep case's data dir makes a socket path past sun_path ($deep_long_len bytes)"
  else
    echo "FAIL the deep case's data dir makes a socket path past sun_path: $deep_long_len bytes"
    fails=$((fails + 1))
  fi
  if command -v sha256sum > /dev/null 2>&1; then
    deep_hash="$(printf '%s' "$deep_dir" | sha256sum | cut -c1-12)"
  else
    deep_hash="$(printf '%s' "$deep_dir" | shasum -a 256 | cut -c1-12)"
  fi
  deep_sock="$(ROOM_SOCK_OVERRIDE='' RUN_PATH_EXTRA="$T/unamebin:" RUN_XDG_DATA_HOME="$deep_data" \
    RUN_WS="$T/roomws" RUN_ENV="LETIBOT_ROOM_SHORT_DIR=$deep_short" \
    run "$DEFAULT_ONLY" --room --stop 2>&1 | sed -n 's/^no room on this box (\(.*\))$/\1/p')"
  if [ -n "$deep_sock" ] && [ "$deep_sock" != "$deep_long" ] &&
    [ "$(printf '%s' "$deep_sock" | LC_ALL=C wc -c | tr -d ' ')" -lt 104 ] &&
    [ "$deep_sock" = "$deep_short/$deep_hash/room-macbook-pro-45a1c8db.sock" ]; then
    echo "ok   a data dir too deep for sun_path derives a short socket of its own"
  else
    echo "FAIL a data dir too deep for sun_path derives a short socket of its own: $deep_sock"
    fails=$((fails + 1))
  fi
  # The stub binds the socket the launcher derived, as the coordinator would (no
  # `LETIBOT_ROOM_SOCKET`: the derived path is the only one there is).
  cat > "$T/bin/harnessd" << 'STUB'
#!/usr/bin/env bash
if [ "${1:-}" = "--room" ]; then
  exec -a harnessd python3 "$(dirname "$0")/harnessd-room-bind.py" --room
fi
printf 'harnessd'; printf ' %q' "$@"; printf '\n'
STUB
  chmod +x "$T/bin/harnessd"
  out="$(RUN_ENV="ROOM_SOCK_BIND=$deep_sock
LETIBOT_ROOM_SHORT_DIR=$deep_short" ROOM_SOCK_OVERRIDE='' RUN_PATH_EXTRA="$T/unamebin:" \
    RUN_XDG_DATA_HOME="$deep_data" RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --room)"
  expect "a data dir too deep for sun_path still starts the room" "$out" "^letibot: the room is up"
  expect "  ...at the short socket its data dir derives" "$out" "socket +$deep_sock"
  deep_short_dir="$deep_short/$deep_hash"
  if [ "$(ls -ld "$deep_short_dir" 2> /dev/null | cut -c1-10)" = "drwx------" ]; then
    echo "ok   ...and the short directory it lives in is mode 0700"
  else
    echo "FAIL ...and the short directory it lives in is mode 0700:"
    ls -ld "$deep_short_dir" 2>&1 | sed 's/^/     /'
    fails=$((fails + 1))
  fi
  # The pointer stays beside the data dir (a regular file, which no kernel length caps) and names
  # the socket the room actually bound: `--ls`, `--stop N` and `--stop --all` read it.
  deep_rec="$deep_dir/room-macbook-pro-45a1c8db.json"
  if grep -q '"role": "room"' "$deep_rec" 2> /dev/null &&
    grep -qF "\"socket\": \"$deep_sock\"" "$deep_rec"; then
    echo "ok   ...and its pointer beside the data dir names the short socket"
  else
    echo "FAIL ...and its pointer beside the data dir names the short socket:"
    sed 's/^/     /' "$deep_rec" 2> /dev/null || echo "     no pointer at $deep_rec"
    fails=$((fails + 1))
  fi
  # Two data dirs that both fall back to the short root never share a socket: the hash in the name
  # is the data dir's.
  deep2_sock="$(ROOM_SOCK_OVERRIDE='' RUN_PATH_EXTRA="$T/unamebin:" RUN_XDG_DATA_HOME="$deep_data-2" \
    RUN_WS="$T/roomws" RUN_ENV="LETIBOT_ROOM_SHORT_DIR=$deep_short" \
    run "$DEFAULT_ONLY" --room --stop 2>&1 | sed -n 's/^no room on this box (\(.*\))$/\1/p')"
  if [ -n "$deep2_sock" ] && [ "$deep2_sock" != "$deep_sock" ]; then
    echo "ok   ...and another deep data dir gets a short socket of its own"
  else
    echo "FAIL ...and another deep data dir gets a short socket of its own: $deep2_sock"
    fails=$((fails + 1))
  fi
  # The deep room is a room its own run can see and stop, and the box's runtime dir never names it.
  if grep -l -- "$deep_sock" "$T/run/letibot"/*.json > /dev/null 2>&1; then
    echo "FAIL ...and NOTHING in the box's runtime dir points at the deep socket:"
    grep -l -- "$deep_sock" "$T/run/letibot"/*.json 2> /dev/null | sed 's/^/     poison: /' || true
    fails=$((fails + 1))
  else
    echo "ok   ...and NOTHING in the box's runtime dir points at the deep socket"
  fi
  out="$(RUN_ENV="LETIBOT_ROOM_SHORT_DIR=$deep_short" ROOM_SOCK_OVERRIDE='' RUN_PATH_EXTRA="$T/unamebin:" \
    RUN_XDG_DATA_HOME="$deep_data" RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --ls)"
  expect "  ...and --ls of the deep run sees its room" "$out" "the box's room +up"
  out="$(RUN_ENV="LETIBOT_ROOM_SHORT_DIR=$deep_short" ROOM_SOCK_OVERRIDE='' RUN_PATH_EXTRA="$T/unamebin:" \
    RUN_XDG_DATA_HOME="$deep_data" RUN_WS="$T/roomws" run "$DEFAULT_ONLY" --room --stop)"
  expect "  ...and --room --stop stops the deep room" "$out" "^stopped the room"
  if [ ! -f "$deep_rec" ]; then
    echo "ok   ...and its pointer goes with it"
  else
    echo "FAIL ...and its pointer goes with it"
    fails=$((fails + 1))
  fi
  rm -rf "$deep_short" "$deep_data-2"
  room_stub
else
  echo "skip the room cases: no python3 to bind a unix socket"
fi

# A VERB OF THE BINARY IS A VERB, NOT A PROMPT: `stats`, `fb`, `boundary` and `migrate` belong
# to `letibot-multi`; without an arm they would become a billed one-shot.
out="$(run "$DEFAULT_ONLY" stats --since 1d)"
expect "stats is handed to the metrics verb" "$out" "^letibot-multi stats --since 1d$"
refuse "  ...and no daemon is started for it" "$out" "^harnessd "
refuse "  ...and nothing is sent as a prompt" "$out" "--prompt"

out="$(run "$DEFAULT_ONLY" fb --session s-1 + good)"
expect "fb marks the turn through the verb" "$out" "^letibot-multi fb --session s-1 \+ good$"

out="$(run "$DEFAULT_ONLY" boundary --mode read-only)"
expect "boundary is the boundary verb's" "$out" "^letibot-multi boundary --mode read-only$"

# launcher_routes_hold_release_where_to_multicall: `letibot hold s-123` is what the idle-close
# notice tells the operator to type. Every verb the help names reaches the multicall, never harnessd.
for spec in "holds --json" "gc --log" "where" "hold s-123" "release s-123" "notes path" "doctor --json" "store forget-import s-123" "catalogue" "catalogue refresh" "schedule ls" "workflow ls"; do
  v="${spec%% *}"
  # shellcheck disable=SC2086 # each spec is a word list on purpose
  out="$(run "$DEFAULT_ONLY" $spec)"
  expect "$spec is the multicall's $v verb" "$out" "^letibot-multi $v( |$)"
  refuse "  ...and $v is not sent as a prompt" "$out" "--prompt"
done

# letibot-multi_answers_the_verb_list_the_launcher_reads: the multicall owns the list of words
# that are verbs, and the launcher refuses one it has no arm for instead of billing it as a turn.
out="$(run "$DEFAULT_ONLY" --verbs)"
expect "--verbs is handed to the multicall" "$out" "^letibot-multi --verbs$"
refuse "  ...and is not a prompt" "$out" "--prompt"
cat > "$T/bin/letibot-multi.verbs" << 'STUB'
#!/usr/bin/env bash
if [ "${1:-}" = --verbs ]; then printf 'hold\nfrobnicate\n'; exit 0; fi
exec "$(dirname "$0")/letibot-multi.default" "$@"
STUB
chmod +x "$T/bin/letibot-multi.verbs"
cp "$T/bin/letibot-multi.verbs" "$T/bin/letibot-multi"
out="$(run "$DEFAULT_ONLY" frobnicate)"
rc=$?
refusal "a verb the launcher has no arm for is refused, not billed as a prompt" "$rc" "$out" \
  "^letibot: .frobnicate. is a verb of " "no arm for it"
refuse "  ...and nothing was run" "$out" "--prompt"
cp "$T/bin/letibot-multi.default" "$T/bin/letibot-multi"

# The store follows XDG_DATA_HOME, as gc, hold and the bridge do: one store for the daemon and
# the verbs that act on its owners.
out="$(RUN_XDG_DATA_HOME="$T/xdgdata" run "$DEFAULT_ONLY" "q")"
expect "a one-shot's --store is under XDG_DATA_HOME" "$out" "--store $T/xdgdata/letibot( |$)"
out="$(RUN_XDG_DATA_HOME="$T/xdgdata" run "$DEFAULT_ONLY" hold s-123)"
expect "  ...and hold is handed that store" "$out" "^store=$T/xdgdata/letibot$"
out="$(RUN_XDG_DATA_HOME="relative" run "$DEFAULT_ONLY" "q")"
expect "  ...and a relative XDG_DATA_HOME is unset, as lifecycle::data_dir has it" "$out" \
  "--store $T/home/.local/share/letibot( |$)"

out="$(run "$DEFAULT_ONLY" --config-reference --markdown providers.toml)"
expect "--config-reference is the multicall's" "$out" "^letibot-multi --config-reference --markdown providers.toml$"
refuse "  ...and no daemon is started for it" "$out" "^harnessd "
out="$(run "$DEFAULT_ONLY" --config-header leticode.toml --as leticode.toml)"
expect "--config-header is the multicall's" "$out" "^letibot-multi --config-header leticode.toml --as leticode.toml$"

out="$(run "$DEFAULT_ONLY" migrate --help)"
expect "migrate reaches its own help, with this box's store" "$out" \
  "^letibot-multi migrate --help --store "
expect "  ...the data DIRECTORY, as the verb's own store resolution reads one" "$out" \
  "^letibot-multi migrate --help --store $T/xdgdata/letibot'?$"

# `--tsv` IS THE LISTING'S OTHER FORM, NOT A FLAG TO DROP. The arm took no arguments, so
# `--sessions --tsv` answered the grouped view and said nothing about the flag.
out="$(run "$DEFAULT_ONLY" session list --tsv)"
expect "session list --tsv hands --tsv on to the listing" "$out" \
  "^letibot-multi session list --tsv --store \S+$"
refuse "  ...and starts no daemon for it" "$out" "^harnessd "

# `--all` IS THE CENSUS: every session there is, not only the conversations a person can
# reopen. It is the listing's flag, so it is handed on like `--tsv`.
out="$(run "$DEFAULT_ONLY" session list --all)"
expect "session list --all hands --all on to the census" "$out" \
  "^letibot-multi session list --all --store \S+$"
refuse "  ...and starts no daemon for it" "$out" "^harnessd "
out="$(run "$DEFAULT_ONLY" --sessions --all)"
expect "--sessions --all runs the same line" "$out" "^letibot-multi session list --all --store \S+$"

# EACH SESSION VERB, AND EACH OLD FLAG RUNS THE SAME LINE: the alias adds one
# note on stderr and nothing else.
for spec in "session list|--sessions" "session list|--list" "session list --archived|--sessions --archived" \
  "session rename s-1 t|--rename s-1 t" "session archive s-1 why|--archive s-1 why" \
  "session unarchive s-1|--unarchive s-1" "session delete s-1|--delete s-1" "session show s-1|"; do
  new="${spec%%|*}"
  old="${spec#*|}"
  # shellcheck disable=SC2086 # each side is a word list on purpose
  new_out="$(run "$DEFAULT_ONLY" $new)"
  expect "$new reaches the session verb" "$new_out" "^letibot-multi $new --store \S+$"
  [ -n "$old" ] || continue
  # shellcheck disable=SC2086
  old_out="$(run "$DEFAULT_ONLY" $old)"
  if [ "$(printf '%s\n' "$old_out" | grep -v '^note: ')" = "$new_out" ]; then
    echo "ok   $old runs the same line as $new"
  else
    echo "FAIL $old runs something else than $new:"
    printf '%s\n' "$old_out" "--- $new:" "$new_out" | sed 's/^/     /'
    fails=$((fails + 1))
  fi
  expect "  ...and says its new spelling" "$old_out" "^note: .letibot ${old%% *}. is now .letibot session "
done
out="$(run "$DEFAULT_ONLY" session bogus)"
expect "session with an unknown verb is refused by name" "$out" "^letibot: session has no verb bogus"

# A WORKFLOW'S SESSION STEP asks the launcher for a one-shot and names where its summary goes, so
# the step can tell which session answered. The flag is the one-shot's; it must reach harnessd and
# must not be read as part of the brief.
out="$(run "$DEFAULT_ONLY" --summary-json "$T/summary.json" "one question")"
expect "--summary-json reaches the one-shot" "$out" "--summary-json $T/summary.json"
refuse "  ...and is not read as the brief" "$out" "--prompt --summary-json"
out="$(run "$DEFAULT_ONLY" --summary-json)"
expect "  ...and a --summary-json with no path is named" "$out" "^letibot: --summary-json PATH"

# `--help` FITS ON A SCREEN, AND EVERY FLAG IT NAMES PARSES, on both pages.
# Runs last: several flags start and stop a daemon, and a leftover record would reach the cases above.
lines=$(run "$DEFAULT_ONLY" --help | wc -l | tr -d ' ')
if [ "$lines" -le 25 ]; then
  echo "ok   --help fits in 25 lines ($lines)"
else
  echo "FAIL --help is $lines lines, and the item allows 25"
  fails=$((fails + 1))
fi
flags="$( (run "$DEFAULT_ONLY" --help; run "$DEFAULT_ONLY" --help all) | grep -oE -- '--[a-z][a-z-]*' | sort -u)"
if [ -z "$flags" ]; then
  echo "FAIL every flag --help names parsed: --help printed no flag at all"
  fails=$((fails + 1))
fi
bad=0
for f in $flags; do
  case "$f" in
    --mem | --vcpu | --add-dir | --resume) continue ;;
  esac
  out="$(run "$DEFAULT_ONLY" "$f")"
  case "$out" in
    *"unknown flag: $f"*)
      echo "FAIL every flag --help names parsed: the help offers $f and the parser refuses it:"
      printf '%s\n' "$out" | sed 's/^/     /'
      bad=$((bad + 1))
      ;;
  esac
done
if [ "$bad" -eq 0 ]; then
  echo "ok   every flag --help names is one the parser reads ($(printf '%s\n' "$flags" | wc -l | tr -d ' ') of them)"
else
  fails=$((fails + bad))
fi

# A SCOPE THAT CANNOT BE MADE IS THE MANAGER'S OWN SENTENCE, NOT A FALSE ABSENCE. A manager at
# its unit limit says `Argument list too long`, a pegged one says nothing, so the launcher says
# the first and bounds the second. Stubs shadow `systemd-run`, and the run is the one-shot.
if [ "$(uname -s)" = Linux ]; then
  mkdir -p "$T/noscope"
  cat > "$T/noscope/systemd-run" << 'STUB'
#!/usr/bin/env bash
# The manager's own last line, which is the reason systemd puts where a person looks.
echo "Failed to start transient scope unit: Argument list too long" >&2
exit 1
STUB
  chmod +x "$T/noscope/systemd-run"
  out="$(RUN_PATH_EXTRA="$T/noscope:" run "$DEFAULT_ONLY" "one question")"
  expect "a refused scope is the manager's own words" "$out" \
    "the user manager refused a scope: Failed to start transient scope unit: Argument list too long"
  refuse "  ...and not an absence of the manager that refused" "$out" "no systemd user manager here"
  expect "  ...and the run goes on without a scope" "$out" "^harnessd .*--prompt one"

  cat > "$T/noscope/systemd-run" << 'STUB'
#!/usr/bin/env bash
# A pegged manager: it takes the ask and never answers it.
exec sleep 60
STUB
  chmod +x "$T/noscope/systemd-run"
  started="$(date +%s)"
  out="$(RUN_PATH_EXTRA="$T/noscope:" run "$DEFAULT_ONLY" "one question")"
  spent=$(($(date +%s) - started))
  expect "a manager that never answers is given up on" "$out" \
    "the systemd user manager is not answering"
  if [ "$spent" -le 30 ]; then
    echo "ok   ...within seconds of the probe's bound (${spent}s)"
  else
    echo "FAIL ...within seconds of the probe's bound: the launcher waited ${spent}s"
                                                                        fails=$((fails + 1))
  fi
  expect "  ...and the run goes on there too" "$out" "^harnessd .*--prompt one"
fi

# THE SCOPE CARRIES THE SLICE, AND THE BOUND WHEN ONE IS ASKED FOR (`docs/lifecycle.md` d.7).
# The stub records the words it was given; reading the unit back needs a user manager, and is
# skipped with that said.
if [ "$(uname -s)" = Linux ]; then
  mkdir -p "$T/scope"
  cat > "$T/scope/systemd-run" << STUB
#!/usr/bin/env bash
# Every ask, one line: the probe, the bound's probe, and the real scope. It records and answers
# yes without running anything, so the scope's own words can be read and no daemon starts here.
printf '%s\\n' "\$*" >> "$T/scope/said"
exit 0
STUB
  chmod +x "$T/scope/systemd-run"
  : > "$T/scope/said"
  out="$(RUN_PATH_EXTRA="$T/scope:" LETIBOT_SCOPE_RUNTIME_MAX=25h run "$DEFAULT_ONLY" "one question")"
  scope_line="$(grep -c -- '--slice' "$T/scope/said" 2>/dev/null || true)"
  if [ "${scope_line:-0}" -gt 0 ]; then
    echo "ok   the daemon's scope names letibot.slice"
  else
    echo "FAIL the daemon's scope names letibot.slice; the stub was given:"
    sed 's/^/     /' "$T/scope/said"
    fails=$((fails + 1))
  fi
  if grep -q -- 'RuntimeMaxSec=25h' "$T/scope/said" 2>/dev/null; then
    echo "ok   ...and the bound its caller asked for"
  else
    echo "FAIL a package daemon's scope carries the runtime bound:"
    sed 's/^/     /' "$T/scope/said"
    fails=$((fails + 1))
  fi
  # And the bound is ASKED FOR, not assumed: a manager that refuses it leaves a daemon that still
  # starts, with a sentence saying the hard TTL is the reaper's.
  cat > "$T/scope/systemd-run" << STUB
#!/usr/bin/env bash
case "\$*" in
  *RuntimeMaxSec*) echo "Failed to start transient scope unit: Unknown assignment RuntimeMaxSec" >&2; exit 1 ;;
esac
exit 0
STUB
  chmod +x "$T/scope/systemd-run"
  out="$(RUN_PATH_EXTRA="$T/scope:" LETIBOT_SCOPE_RUNTIME_MAX=25h run "$DEFAULT_ONLY" "one question")"
  expect "a manager that refuses the bound is said, not fatal" "$out" \
    "would not put a runtime bound on a scope"
fi

# ---------------------------------------------------------------------------
# A RESTART REOPENS THE SESSIONS THE STOPPING DAEMON SERVED, IN THEIR OWN FOLDER. A parent
# folder and a worktree under it are two daemons; `/restart` must not let a newer worktree row
# stand in for the parent's session, and a retargeted (or symlinked) session's folder is where
# the replacement daemon runs - never the cwd the head happened to be launched from.
if command -v python3 > /dev/null 2>&1; then
  mkdir -p "$T/r583/bin" "$T/r583/run"
  cat > "$T/bin/harnessd" << 'STUB'
#!/usr/bin/env python3
import os, signal, socket, sys
argv = sys.argv[1:]
def arg(name):
    return argv[argv.index(name) + 1] if name in argv else None
def rows():
    f = os.path.join(os.path.dirname(os.environ["STUB_ARGV"]), "r583", "r583-sessions")
    out = []
    try:
        for line in open(f):
            p = line.rstrip("\n").split("\t")
            if len(p) >= 2:
                out.append((p[0], p[1], p[2] if len(p) > 2 else "0"))
    except FileNotFoundError:
        pass
    return out
if "--show-session" in argv:
    sid = arg("--show-session")
    print("id        " + sid)
    for i, w, p in rows():
        if i == sid:
            print("workspace " + w)
            print("project   " + p)
    print("provider  -")
    sys.exit(0)
if "--find-session" in argv:
    name = arg("--find-session")
    scope = arg("--scope") or os.getcwd()
    found = None
    for i, w, p in rows():
        if i == name:
            found = w
    if found is not None:
        if os.path.realpath(found) == os.path.realpath(scope):
            print("here\t" + name)
        else:
            print("there\t" + name + "\ttitle\t" + found + "\t0m")
        sys.exit(0)
    sys.exit(1)
if "--latest-session" in argv:
    f = os.path.join(os.path.dirname(os.environ["STUB_ARGV"]), "r583", "r583-latest")
    if os.path.isfile(f):
        sys.stdout.write(open(f).read())
        sys.exit(0)
    sys.exit(1)
if "--providers" in argv:
    print("deepseek  OpenAI  https://example.invalid  $KEY  built-in")
    sys.exit(0)
with open(os.environ["STUB_ARGV"], "a") as log:
    log.write("harnessd " + " ".join(argv) + "\n")
if "--prompt" in argv:
    sys.exit(0)
sock = arg("--socket")
def bye(_sig, _frm):
    for p in (sock + ".restart", sock):
        try:
            os.unlink(p)
        except FileNotFoundError:
            pass
    sys.exit(0)
signal.signal(signal.SIGTERM, bye)
try:
    os.unlink(sock)
except FileNotFoundError:
    pass
s = socket.socket(socket.AF_UNIX)
s.bind(sock)
s.listen(4)
import lbt_stub
lbt_stub.wait()
STUB
  cat > "$T/bin/letibot-tui" << 'STUB'
#!/usr/bin/env bash
case " $* " in *" --probe "*) exit 0 ;; esac
case " $* " in
  *" --list-sessions "*)
    if [ -n "${R583_LIVE:-}" ] && [ -f "${R583_LIVE:-}" ]; then cat "$R583_LIVE"; fi
    exit 0
    ;;
esac
if [ -n "${STUB_ARGV:-}" ]; then printf 'tui %s\n' "$*" >> "$STUB_ARGV"; fi
echo "letibot-tui: THE HEAD RAN"
STUB
  chmod +x "$T/bin/harnessd" "$T/bin/letibot-tui"
  r583_key() { printf '%s' "$(cd "$1" && pwd -P)" | key12; }
  r583_pid() {
    sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' \
      "$T/run/letibot/$(r583_key "$1").json" 2> /dev/null | head -1
  }
  r583_kill() {
    local p
    p="$(r583_pid "$1")"
    [ -n "$p" ] && kill "$p" 2> /dev/null || true
    rm -f "$T/run/letibot/$(r583_key "$1").json"
  }
  r583_daemon_argv() { grep '^harnessd ' "$T/argv.log" 2> /dev/null | tail -1 || true; }
  R583="$T/r583"
  mkdir -p "$R583/a" "$R583/a2" "$R583/b" "$R583/symreal"
  r583_a="$(cd "$R583/a" && pwd -P)"
  r583_a2="$(cd "$R583/a2" && pwd -P)"
  r583_b="$(cd "$R583/b" && pwd -P)"
  r583_symreal="$(cd "$R583/symreal" && pwd -P)"
  ln -sfn "$r583_symreal" "$R583/symlink"
  r583_symlink="$R583/symlink"

  # 1. Parent session and a newer worktree session under it: restarting the parent opens the
  # parent's own session, never the worktree row a path-prefix `--continue` would pick.
  mkdir -p "$r583_a/worktrees/wt"
  r583_wt="$(cd "$r583_a/worktrees/wt" && pwd -P)"
  printf 's-parent\t%s\t0790\ns-worktree\t%s\t8ac\n' "$r583_a" "$r583_wt" > "$R583/r583-sessions"
  printf 's-worktree\n' > "$R583/r583-latest"
  rm -f "$T/run/letibot"/*.json
  p_key="$(r583_key "$r583_a")"
  printf '{"pid": 4000000000, "workspace": "%s", "socket": "%s"}' \
    "$r583_a" "$T/run/letibot/$p_key.sock" > "$T/run/letibot/$p_key.json"
  : > "$T/argv.log"
  out="$(RUN_WS="$r583_a" RUN_ENV="LETIBOT_NO_HEAD=1
LETIBOT_RESTART_SESSION=s-parent
LETIBOT_RESTART_WORKSPACE=$r583_a" run "$DEFAULT_ONLY" --restart)"
  expect "a restart reopens the parent's own session, not a worktree row under it" \
    "$(r583_daemon_argv)" "--workspace $r583_a .*--session s-parent( |\$)"
  refuse "  ...and never the worktree session" "$(r583_daemon_argv)" "--session s-worktree"
  r583_kill "$r583_a"

  # 2. A retargeted open: launched in A, the session lives in B and the head answered Y. The
  # daemon serves B; `/restart` from A's cwd still restarts B on that exact session.
  printf 's-b\t%s\t0790\ns-a-newer\t%s\t0790\n' "$r583_b" "$r583_a" > "$R583/r583-sessions"
  printf 's-a-newer\n' > "$R583/r583-latest"
  rm -f "$T/run/letibot"/*.json
  : > "$T/argv.log"
  out="$(RUN_WS="$r583_a" run_tty y --session s-b)"
  expect "a Y retarget opens the session's own folder" "$(r583_daemon_argv)" \
    "--workspace $r583_b .*--session s-b( |\$)"
  printf 's-b\tthe b session\ttrue\tfalse\t1\t10\t-\n' > "$R583/r583-live"
  : > "$T/argv.log"
  out="$(RUN_WS="$r583_a" RUN_ENV="LETIBOT_NO_HEAD=1
LETIBOT_RESTART_SESSION=s-b
LETIBOT_RESTART_WORKSPACE=$r583_b
R583_LIVE=$R583/r583-live" run "$DEFAULT_ONLY" --restart)"
  expect "a restart from A reopens B's daemon and its exact session" \
    "$(r583_daemon_argv)" "--workspace $r583_b .*--session s-b( |\$)"
  refuse "  ...and never the newer session in A" "$(r583_daemon_argv)" "--session s-a-newer"
  r583_kill "$r583_b"

  # 3. The same with the session recorded under a symlink spelling - the migrated-Mac case. The
  # daemon and the restart are on the canonical folder, and the exact session id is resumed.
  printf 's-sym\t%s\t0790\ns-a-newer\t%s\t0790\n' "$r583_symlink" "$r583_a2" > "$R583/r583-sessions"
  printf 's-a-newer\n' > "$R583/r583-latest"
  rm -f "$T/run/letibot"/*.json
  : > "$T/argv.log"
  out="$(RUN_WS="$r583_a2" run_tty y --session s-sym)"
  expect "a symlinked session's open starts the daemon on the canonical folder" \
    "$(r583_daemon_argv)" "--workspace $r583_symreal .*--session s-sym( |\$)"
  printf 's-sym\tthe symlinked session\ttrue\tfalse\t1\t10\t-\n' > "$R583/r583-live"
  : > "$T/argv.log"
  out="$(RUN_WS="$r583_a2" RUN_ENV="LETIBOT_NO_HEAD=1
LETIBOT_RESTART_SESSION=s-sym
LETIBOT_RESTART_WORKSPACE=$r583_symreal
R583_LIVE=$R583/r583-live" run "$DEFAULT_ONLY" --restart)"
  expect "a restart of a symlinked session serves the canonical folder and the exact id" \
    "$(r583_daemon_argv)" "--workspace $r583_symreal .*--session s-sym( |\$)"
  refuse "  ...and never the other folder's newer session" "$(r583_daemon_argv)" "--session s-a-newer"
  r583_kill "$r583_symreal"
  rm -f "$T/run/letibot"/*.json "$R583/r583-sessions" "$R583/r583-latest" "$R583/r583-live"
fi

if [ "$fails" -ne 0 ]; then
  echo "launcher: $fails failed"
  exit 1
fi
echo "launcher: all cases pass"
