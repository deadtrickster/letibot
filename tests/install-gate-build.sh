#!/usr/bin/env bash
# shellcheck disable=SC2015 # note and fail both answer 0, so `COND && note || fail` arms are exclusive
# **install-gate-build.sh against a real main tree, worktree and build directory**: the build it is
# told about goes in, a by-hand build in a worktree goes in, and the two ways the step can install
# nothing are refused by name.
#
#   tests/install-gate-build.sh      # from the repo root; exits non-zero on a failure
set -u
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT

fails=0
note() { echo "ok   $1"; }
fail() {
  echo "FAIL $1"
  [ -n "${2:-}" ] && printf '%s\n' "$2" | sed 's/^/     /'
  fails=$((fails + 1))
}

# The fixture's own git and home: nothing here reads the operator's config or signs a commit.
export HOME="$T/home"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_NOSYSTEM=1
mkdir -p "$HOME"
git() { command git -c user.name=tester -c user.email=t@example.com -c commit.gpgsign=false "$@"; }

# A compiled name, as the build leaves it: executable, and answering `--version` with the
# directory it was built in, so a case can say WHICH build was installed.
built_bin() { # built_bin DIR NAME
  printf '#!/bin/sh\necho "%s: built in %s"\n' "$2" "$1" >"$1/$2"
  chmod 755 "$1/$2"
}
built_all() { # built_all DIR
  mkdir -p "$1"
  for b in harnessd letibot-tui letibot-multi letibot-mcp letibot-acp; do built_bin "$1" "$b"; done
}
answers() { # answers FILE -- the build directory the installed binary names
  [ -x "$1" ] && "$1" --version 2>/dev/null | grep -qF "$2"
}

# ---------------------------------------------------------------------------------------
# The trees: a main checkout, a linked worktree cut from it (what the gate builds in), and the
# build directory `CARGO_TARGET_DIR` names.
# ---------------------------------------------------------------------------------------
main=$T/main
mkdir -p "$main/scripts"
cp "$ROOT/scripts/install-gate-build.sh" "$main/scripts/"
# The two launchers are repository scripts beside the binaries the step copies.
printf '#!/bin/sh\necho "letibot from the checkout"\n' >"$main/scripts/letibot"
printf '#!/bin/sh\necho "leticode from the checkout"\n' >"$main/scripts/leticode"
chmod 755 "$main/scripts/letibot" "$main/scripts/leticode"
# The three lists the script reads. `letibot` and `leticode` are launchers, not build products.
cat >"$main/install.sh" <<'INSTALL'
BINARIES="harnessd letibot-tui letibot-multi letibot letibot-mcp letibot-acp"
LAUNCHERS="letibot leticode"
ROLE_LINKS="letibot-askpass"
INSTALL
git -C "$main" init -q -b main
git -C "$main" add -A
git -C "$main" commit -qm "the fixture"
gate=$T/gate
git -C "$main" worktree add -q "$gate" -b gate
# What the gate worktree BUILT carries, distinct from the main checkout's copy: the step copies the
# launcher from the tree the build ran in.
printf '#!/bin/sh\necho "letibot from the built tree"\n' >"$gate/scripts/letibot"
printf '#!/bin/sh\necho "leticode from the built tree"\n' >"$gate/scripts/leticode"

build=$T/build/target-gnj
built_all "$build/release"
# The lean helper the gate's `cargo build --bins` makes: installed as itself, not as the multicall.
built_bin "$build/release" letibot-askpass
# The old box layout: letibot and leticode in the install directory are symlinks into a working
# checkout. The install replaces each with a regular copy from the built tree.
dest=$main/target/release
mkdir -p "$dest"
ln -sfn "$main/scripts/letibot" "$dest/letibot"
ln -sfn "$main/scripts/leticode" "$dest/leticode"

# ---------------------------------------------------------------------------------------
# The build the step is told about is the one that lands.
# ---------------------------------------------------------------------------------------
st=0
out="$(cd "$gate" && CARGO_TARGET_DIR="$build" sh scripts/install-gate-build.sh 2>&1)" || st=$?
if [ "$st" = 0 ] && answers "$dest/harnessd" "$build/release"; then
  note "the build CARGO_TARGET_DIR names is what lands in the main tree"
else
  fail "the build CARGO_TARGET_DIR names is what lands in the main tree" "$out"
fi
if [ -x "$dest/letibot-askpass" ]; then
  note "the role names install.sh lists are made beside it"
else
  fail "the role names install.sh lists are made beside it" "$(ls -l "$dest" 2>&1)"
fi
if cmp -s "$dest/letibot-askpass" "$build/release/letibot-askpass"; then
  note "a role with its own lean build is installed as that build"
else
  fail "a role with its own lean build is installed as that build" "$(ls -li "$dest" 2>&1)"
fi
if [ "$st" = 0 ] && printf '%s' "$out" | grep -q 'letibot is a repository script'; then
  note "a launcher in BINARIES is said to be a script, not a missing build product"
else
  fail "a launcher in BINARIES is said to be a script, not a missing build product" "$out"
fi
if [ ! -L "$dest/letibot" ] && [ -f "$dest/letibot" ] && cmp -s "$dest/letibot" "$gate/scripts/letibot"; then
  note "letibot is a regular file copied from the built tree, replacing a symlink into a checkout"
else
  fail "letibot is a regular file copied from the built tree, replacing a symlink into a checkout" \
    "$(ls -l "$dest/letibot" 2>&1); content: $(cat "$dest/letibot" 2>&1)"
fi
if [ ! -L "$dest/leticode" ] && [ -f "$dest/leticode" ] && cmp -s "$dest/leticode" "$gate/scripts/leticode"; then
  note "leticode is a regular file copied from the built tree, replacing a symlink into a checkout"
else
  fail "leticode is a regular file copied from the built tree, replacing a symlink into a checkout" \
    "$(ls -l "$dest/leticode" 2>&1); content: $(cat "$dest/leticode" 2>&1)"
fi

# ---------------------------------------------------------------------------------------
# By hand in a worktree, with no CARGO_TARGET_DIR: the worktree's own target is the build, which
# is the legitimate run the two refusals below must not catch.
# ---------------------------------------------------------------------------------------
hand=$T/gate-hand
git -C "$main" worktree add -q "$hand" -b hand
built_all "$hand/target/release"
# The installed one is older on the clock, so "newest" has to pick the hand build.
touch -t 202101010000 "$dest/harnessd"
st=0
out="$(cd "$hand" && env -u CARGO_TARGET_DIR sh scripts/install-gate-build.sh 2>&1)" || st=$?
if [ "$st" = 0 ] && answers "$dest/harnessd" "$hand/target/release"; then
  note "by hand in a worktree, the worktree's own target follows its HEAD's build"
else
  fail "by hand in a worktree, the worktree's own target follows its HEAD's build" "$out"
fi
if [ "$dest/letibot-askpass" -ef "$dest/letibot-multi" ] || cmp -s "$dest/letibot-askpass" "$dest/letibot-multi"; then
  note "a role with no lean build is the multicall under its name"
else
  fail "a role with no lean build is the multicall under its name" "$(ls -li "$dest" 2>&1)"
fi

# ---------------------------------------------------------------------------------------
# Source and destination are one directory: the copy is a binary onto itself and the last line
# still says installed. Refused, naming the variable that says where the build went.
# ---------------------------------------------------------------------------------------
st=0
out="$(cd "$main" && env -u CARGO_TARGET_DIR sh scripts/install-gate-build.sh 2>&1)" || st=$?
if [ "$st" != 0 ] && printf '%s' "$out" | grep -q 'one directory' &&
  printf '%s' "$out" | grep -q 'CARGO_TARGET_DIR'; then
  note "refused when the build and the install directory are one"
else
  fail "refused when the build and the install directory are one" "$out"
fi
# And the same refusal when CARGO_TARGET_DIR is set but names that one directory, which is what a
# gate step that lost its own target dir would say.
st=0
out="$(cd "$main" && CARGO_TARGET_DIR="$main/target" sh scripts/install-gate-build.sh 2>&1)" || st=$?
if [ "$st" != 0 ] && printf '%s' "$out" | grep -q 'one directory'; then
  note "refused when CARGO_TARGET_DIR names the install directory"
else
  fail "refused when CARGO_TARGET_DIR names the install directory" "$out"
fi

# ---------------------------------------------------------------------------------------
# A build older than the one already installed: refused, and nothing is moved over the newer one.
# ---------------------------------------------------------------------------------------
older=$T/build/older
built_all "$older/release"
touch -t 202001010000 "$older/release/harnessd"
st=0
out="$(cd "$gate" && CARGO_TARGET_DIR="$older" sh scripts/install-gate-build.sh 2>&1)" || st=$?
if [ "$st" != 0 ] && printf '%s' "$out" | grep -q 'older'; then
  note "refused when the build is older than the newest harnessd it can see"
else
  fail "refused when the build is older than the newest harnessd it can see" "$out"
fi
if answers "$dest/harnessd" "$hand/target/release"; then
  note "and the newer installed daemon is still the one that runs"
else
  fail "and the newer installed daemon is still the one that runs" "$("$dest/harnessd" --version 2>&1)"
fi

# ---------------------------------------------------------------------------------------
# A rebuilt binary keeps the app macOS granted Local Network to: the identity is read off the
# binary this step replaces, so a box signed by hand keeps what it was given. `codesign` is a
# shell script here - the rule under test is which requirement the copy ends up with.
# ---------------------------------------------------------------------------------------
mkdir -p "$T/sign"
cat >"$T/sign/codesign" <<'STUB'
#!/bin/sh
#   -d -r- FILE                            the requirement staged as FILE.req
#   --force --identifier I --sign S FILE   the requirement those two words make, for FILE
# FILE may be the installer's `x.new.<pid>` copy: a requirement is kept under the name the
# rename lands on, which is the file a case reads.
log=${STUB_CODESIGN_LOG:-}
[ -n "$log" ] && printf '%s\n' "$*" >>"$log"
force=0
ident=""
sign=""
file=""
while [ $# -gt 0 ]; do
  case "$1" in
    --force) force=1 ;;
    --identifier)
      shift
      ident=$1
      ;;
    --sign | -s)
      shift
      sign=$1
      ;;
    -d | -r | -r- | --*) ;;
    *) file=$1 ;;
  esac
  shift
done
base=$(printf '%s' "$file" | sed 's/\.new\.[0-9][0-9]*$//')
if [ "$force" = 0 ]; then
  printf 'Executable=%s\n' "$file"
  [ -f "$base.req" ] && printf '# designated => %s\n' "$(cat "$base.req")"
  exit 0
fi
[ -n "$ident" ] && [ -n "$sign" ] || {
  echo "codesign: no identity" >&2
  exit 1
}
printf 'identifier "%s" and certificate leaf = H"%s"' "$ident" "$sign" >"$base.req"
STUB
chmod +x "$T/sign/codesign"
SIGNED='identifier "io.letibot.harnessd" and certificate leaf = H"b8613030e7931f148d16cd334f06e05addb395aa"'
printf '%s' "$SIGNED" >"$dest/harnessd.req"
# A later case installed a newer build by hand, so this one has to BE the newest to be installed
# at all - which is the step's own guard, not this case's subject.
touch "$build/release/harnessd"
st=0
out="$(cd "$gate" && PATH="$T/sign:$PATH" STUB_CODESIGN_LOG="$T/sign.log" \
  CARGO_TARGET_DIR="$build" sh scripts/install-gate-build.sh 2>&1)" || st=$?
got=$(cat "$dest/harnessd.req" 2>/dev/null)
if [ "$st" = 0 ] && [ "$got" = "$SIGNED" ]; then
  note "a rebuilt harnessd keeps the requirement the one it replaced carried"
else
  fail "a rebuilt harnessd keeps the requirement the one it replaced carried" \
    "exit $st: requirement is now ${got:-<none>}: $out"
fi
if grep -qF -- '--identifier io.letibot.harnessd' "$T/sign.log" 2>/dev/null &&
  grep -qF -- 'b8613030e7931f148d16cd334f06e05addb395aa' "$T/sign.log"; then
  note "and it signs with the identity and the identifier that requirement names"
else
  fail "and it signs with the identity and the identifier that requirement names" \
    "$(cat "$T/sign.log" 2>&1)"
fi

# ---------------------------------------------------------------------------------------
# **The plugin rides the gate, and a stale one does not red it (TODO.md R413).** The step runs the
# repository's own sync against the MAIN tree — the checkout the box's Claude Code marketplace is
# registered against — so a landing that touched `claude-plugin/` reaches the box at the next gate
# with nothing to remember. A box whose marketplace points elsewhere, or whose Claude Code cannot be
# reached, is that box's condition and not the branch under review: the line is loud, the gate lands.
mkdir -p "$main/claude-plugin"
cat >"$main/scripts/claude-plugin-sync.sh" <<'SYNC'
#!/bin/sh
printf '%s\n' "$*" >"$STUB_SYNC_LOG"
exit "${STUB_SYNC_RC:-0}"
SYNC
chmod 755 "$main/scripts/claude-plugin-sync.sh"
touch "$build/release/harnessd"
st=0
out="$(cd "$gate" && STUB_SYNC_LOG="$T/sync.ok" CARGO_TARGET_DIR="$build" \
  sh scripts/install-gate-build.sh 2>&1)" || st=$?
if [ "$st" = 0 ] && grep -qF -- "--repo $main" "$T/sync.ok" 2>/dev/null; then
  note "the gate syncs the plugin from the MAIN tree, not from its own worktree"
else
  fail "the gate syncs the plugin from the MAIN tree, not from its own worktree" \
    "exit $st: the sync saw $(cat "$T/sync.ok" 2>&1): $out"
fi
st=0
out="$(cd "$gate" && STUB_SYNC_LOG="$T/sync.stale" STUB_SYNC_RC=1 CARGO_TARGET_DIR="$build" \
  sh scripts/install-gate-build.sh 2>&1)" || st=$?
if [ "$st" = 0 ] && printf '%s' "$out" | grep -qF "is NOT $main's copy"; then
  note "a stale plugin is named and the gate still lands — it is the box's condition, not the branch's"
else
  fail "a stale plugin is named and the gate still lands" "exit $st: $out"
fi

# ---------------------------------------------------------------------------------------
[ "$fails" -eq 0 ] || {
  echo "$fails check(s) failed"
  exit 1
}
echo "install-gate-build: the build it is told about lands, and the two ways of installing nothing are refused"
