#!/usr/bin/env bash
# shellcheck disable=SC2015 # note and fail both answer 0, so `COND && note || fail` arms are exclusive
# **install.sh against a stub cargo and a stub curl**: what lands under which name, and which
# of the four installs (`prebuilt`, `prebuilt-local`, `cloud`, `local`) a machine gets.
#
# The launcher and the multicall are separate files, and no path through the installer may put a
# compiled binary under a launcher's name. Each case runs the real install.sh in a throwaway tree.
#
#   tests/install.sh      # from the repo root; exits non-zero on a failure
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

# A compiled binary to put where the build's output goes. It has to run under ANY name, because
# the installer copies it as `harnessd`, `letibot-tui`, `letibot-multi`: this box's `true` is
# coreutils' own multicall and answers `coreutils: unknown program 'harnessd'`, so a candidate is
# copied under that name and asked for its version before it is used.
pick_elf() {
  probe="$T/probe"
  mkdir -p "$probe"
  for name in true echo python3 printf; do
    path=$(type -P "$name" 2>/dev/null) || continue
    [ -f "$path" ] || continue
    head -c 2 "$path" 2>/dev/null | grep -q '^#!' && continue
    cp "$path" "$probe/harnessd" 2>/dev/null || continue
    chmod +x "$probe/harnessd" 2>/dev/null || continue
    if "$probe/harnessd" --version >/dev/null 2>&1; then
      printf '%s\n' "$path"
      return 0
    fi
  done
  return 1
}

ELF=$(pick_elf)
# The installer's refusal, matched as text: the backticks are literal.
# shellcheck disable=SC2016
REFUSED='is not a script, and `letibot` must be one'
if [ -z "$ELF" ] || head -c 2 "$ELF" | grep -q '^#!'; then
  echo "install: no compiled binary on PATH that runs under another name"
  exit 1
fi
BUILT="harnessd letibot-tui letibot-multi letibot-mcp letibot-acp"
LIBS="libllama.so.0 libggml.so.0 libggml-cpu.so.0 libggml-base.so.0"

# A launcher stand-in: a script that answers --help.
launcher() {
  printf '#!/bin/sh\necho "%s: the launcher"\n' "$2" >"$1"
  chmod +x "$1"
}

mkdir -p "$T/stubs"
# `cargo build` writes every compiled name, and the multicall under no other.
cat >"$T/stubs/cargo" <<'STUB'
#!/bin/sh
manifest=""
while [ $# -gt 0 ]; do
  [ "$1" = --manifest-path ] && manifest="$2"
  shift
done
out="$(dirname "$manifest")/target/release"
mkdir -p "$out"
for b in $STUB_BUILT; do cp "$STUB_ELF" "$out/$b"; done
STUB
# `curl -o FILE URL` hands over the archive the case staged; anything else fails, as offline.
# The URL is logged, because WHICH asset is asked for is the whole of the cloud/local default.
cat >"$T/stubs/curl" <<'STUB'
#!/bin/sh
out=""
url=""
while [ $# -gt 0 ]; do
  [ "$1" = -o ] && out="$2"
  [ "$1" = -I ] || [ "$1" = -fsSLI ] && exit 22
  case "$1" in
    http://* | https://*) url="$1" ;;
  esac
  shift
done
[ -n "$STUB_URL_LOG" ] && printf '%s\n' "$url" >>"$STUB_URL_LOG"
[ -n "$out" ] && [ -f "$STUB_ARCHIVE" ] || exit 22
cp "$STUB_ARCHIVE" "$out"
STUB
chmod +x "$T/stubs/cargo" "$T/stubs/curl"

# install CASE SCRIPT -- run SCRIPT into $T/CASE/bin and print what it said. `EXTRA_ENV` is a
# list of NAME=value words handed to the empty environment, the way a person's own variables are.
install() {
  mkdir -p "$T/$1/home"
  # shellcheck disable=SC2086 # EXTRA_ENV is a list of words, split on purpose
  env -i PATH="$T/stubs:$PATH" HOME="$T/$1/home" LETIBOT_INSTALL_DIR="$T/$1/bin" \
    STUB_ELF="$ELF" STUB_BUILT="$BUILT" STUB_ARCHIVE="${STUB_ARCHIVE:-}" \
    STUB_URL_LOG="${STUB_URL_LOG:-}" ${EXTRA_ENV:-} \
    sh "$2" 2>&1
}

# plan SCRIPT [NAME=value ...] -- install.sh --plan, which prints the install this machine would
# get and changes nothing: no download, no build, no copy.
plan() {
  script="$1"
  shift
  env -i PATH="$T/stubs:$PATH" HOME="$T/plan-home" "$@" sh "$script" --plan 2>&1
}

is_script() { head -c 2 "$1" 2>/dev/null | grep -q '^#!'; }

# A checkout as `local_checkout` recognises one.
checkout() {
  mkdir -p "$1/scripts"
  printf '[workspace]\nmembers = ["crates/harnessd"]\n' >"$1/Cargo.toml"
  cp "$ROOT/install.sh" "$1/install.sh"
  launcher "$1/scripts/letibot" letibot
  launcher "$1/scripts/leticode" leticode
}

layout_ok() { # layout_ok CASE DIR -- the launcher a script, the multicall and its role one file
  d="$2"
  if is_script "$d/letibot" && is_script "$d/leticode"; then
    note "$1: letibot and leticode are the scripts"
  else
    fail "$1: letibot and leticode are the scripts" "$(ls -la "$d")"
  fi
  if [ -f "$d/letibot-multi" ] && ! is_script "$d/letibot-multi"; then
    note "$1: the multicall is letibot-multi"
  else
    fail "$1: the multicall is letibot-multi" "$(ls -la "$d")"
  fi
  if [ "$d/letibot-askpass" -ef "$d/letibot-multi" ]; then
    note "$1: letibot-askpass is letibot-multi under the role's name"
  else
    fail "$1: letibot-askpass is letibot-multi under the role's name" "$(ls -lai "$d")"
  fi
  if [ "$d/letibot-secret" -ef "$d/letibot-multi" ]; then
    note "$1: letibot-secret is letibot-multi under the role's name"
  else
    fail "$1: letibot-secret is letibot-multi under the role's name" "$(ls -lai "$d")"
  fi
}

# --- a source install --------------------------------------------------------------------------
checkout "$T/src"
out="$(install src "$T/src/install.sh")"
st=$?
[ "$st" -eq 0 ] && note "source: install.sh exits 0" || fail "source: install.sh exits 0" "$out"
layout_ok source "$T/src/bin"

# A source build that made the lean helpers installs them as themselves: `sudo -A` starts the
# helper inside a 64 MiB cgroup, which the multicall does not fit in.
checkout "$T/srclean"
built_was=$BUILT
BUILT="$BUILT letibot-askpass letibot-secret"
out="$(install srclean "$T/srclean/install.sh")"
st=$?
BUILT=$built_was
d="$T/srclean/bin"
if [ "$st" -eq 0 ] && [ -f "$d/letibot-askpass" ] && ! [ "$d/letibot-askpass" -ef "$d/letibot-multi" ] &&
  [ -f "$d/letibot-secret" ] && ! [ "$d/letibot-secret" -ef "$d/letibot-multi" ]; then
  note "source: lean letibot-askpass and letibot-secret are installed as their own files"
else
  fail "source: lean letibot-askpass and letibot-secret are installed as their own files" "exit $st: $out $(ls -lai "$d" 2>&1)"
fi

# The checkout's launcher is an ELF: refused, and the installed script is left as it was.
checkout "$T/srcelf"
mkdir -p "$T/srcelf/bin"
launcher "$T/srcelf/bin/letibot" letibot
cp "$ELF" "$T/srcelf/scripts/letibot"
out="$(install srcelf "$T/srcelf/install.sh")"
st=$?
if [ "$st" -ne 0 ] && printf '%s' "$out" | grep -qF "$REFUSED"; then
  note "source: an ELF at scripts/letibot is refused by name"
else
  fail "source: an ELF at scripts/letibot is refused by name" "exit $st: $out"
fi
is_script "$T/srcelf/bin/letibot" && note "source: the installed launcher is untouched" ||
  fail "source: the installed launcher is untouched" "$(ls -la "$T/srcelf/bin")"

# --- a prebuilt archive ------------------------------------------------------------------------
# archive DIR [NAMES] -- an archive of stub binaries, the launchers as scripts, the libraries.
archive() {
  mkdir -p "$1/stage"
  for b in ${2:-$BUILT}; do cp "$ELF" "$1/stage/$b"; done
  launcher "$1/stage/letibot" letibot
  launcher "$1/stage/leticode" leticode
  for l in $LIBS; do : >"$1/stage/$l"; done
  tar -czf "$1/a.tar.gz" -C "$1/stage" .
}
mkdir -p "$T/bare"
cp "$ROOT/install.sh" "$T/bare/install.sh"

# The prebuilt path checks the host's runtime libraries first; a box without them cannot reach
# the copy at all, which is not this suite's question.
prebuilt_reached() {
  case "$1" in
    *"missing libraries the binaries need"* | *"no glibc dynamic loader"*)
      echo "skip $2: this host lacks the prebuilt runtime"
      return 1
      ;;
  esac
  return 0
}

archive "$T/arc"
out="$(STUB_ARCHIVE="$T/arc/a.tar.gz" install pre "$T/bare/install.sh")"
st=$?
if prebuilt_reached "$out" prebuilt; then
  [ "$st" -eq 0 ] && note "prebuilt: install.sh exits 0" || fail "prebuilt: install.sh exits 0" "$out"
  layout_ok prebuilt "$T/pre/bin"
fi

# An archive whose `letibot` is the multicall: refused, nothing written under that name.
archive "$T/arcelf"
cp "$ELF" "$T/arcelf/stage/letibot"
tar -czf "$T/arcelf/a.tar.gz" -C "$T/arcelf/stage" .
out="$(STUB_ARCHIVE="$T/arcelf/a.tar.gz" install preelf "$T/bare/install.sh")"
st=$?
if prebuilt_reached "$out" "prebuilt ELF"; then
  if [ "$st" -ne 0 ] && printf '%s' "$out" | grep -qF "$REFUSED"; then
    note "prebuilt: an ELF named letibot in the archive is refused"
  else
    fail "prebuilt: an ELF named letibot in the archive is refused" "exit $st: $out"
  fi
  [ -e "$T/preelf/bin/letibot" ] && fail "prebuilt: nothing lands at letibot" "$(ls -la "$T/preelf/bin")" ||
    note "prebuilt: nothing lands at letibot"
fi

# An archive from before the rename: no multicall, its own askpass binary installed instead.
archive "$T/arcold" "harnessd letibot-tui letibot-mcp letibot-acp letibot-askpass"
out="$(STUB_ARCHIVE="$T/arcold/a.tar.gz" install old "$T/bare/install.sh")"
st=$?
if prebuilt_reached "$out" "old archive"; then
  if [ "$st" -eq 0 ] && printf '%s' "$out" | grep -q 'this release carries no letibot-multi'; then
    note "old archive: installs and names the missing multicall"
  else
    fail "old archive: installs and names the missing multicall" "exit $st: $out"
  fi
  [ -f "$T/old/bin/letibot-askpass" ] && ! is_script "$T/old/bin/letibot-askpass" &&
    note "old archive: its letibot-askpass is installed" ||
    fail "old archive: its letibot-askpass is installed" "$(ls -la "$T/old/bin")"
fi

# --- which install this machine gets ---------------------------------------------------------
# **The default is CLOUD on every path.** `--plan` is the dry run: it prints the answer and
# downloads, builds and copies nothing.
bare="$T/bare/install.sh"
plan_is() { # plan_is DESCRIPTION EXPECTED [NAME=value ...]
  desc="$1"
  want="$2"
  shift 2
  out="$(plan "$bare" "$@")"
  if printf '%s' "$out" | grep -qF "$want"; then
    note "plan: $desc"
  else
    fail "plan: $desc" "$out"
  fi
}
plan_is "no variable set is the cloud asset" 'prebuilt: the cloud asset'
plan_is "LETIBOT_LOCAL=1 is the -local asset" 'prebuilt: the LOCAL asset' LETIBOT_LOCAL=1
plan_is "LETIBOT_FROM_SOURCE with no llama.cpp is a cloud source build" \
  'source: a CLOUD-ONLY build' LETIBOT_FROM_SOURCE=1
plan_is "a named llama.cpp is a local source build" 'source: a LOCAL build' \
  LETIBOT_FROM_SOURCE=1 LETIBOT_LLAMA_DIR=/x LETIBOT_LLAMA_LIB=/x
# A checkout is a source build, cloud unless a local model is asked for.
out="$(plan "$T/src/install.sh")"
if printf '%s' "$out" | grep -qF 'source: a CLOUD-ONLY build'; then
  note "plan: a checkout with no llama.cpp is a cloud source build"
else
  fail "plan: a checkout with no llama.cpp is a cloud source build" "$out"
fi
# And the dry run says when a local request cannot be built here, rather than describing one.
out="$(plan "$T/src/install.sh" LETIBOT_LOCAL=1)"
if printf '%s' "$out" | grep -qF 'would be REFUSED'; then
  note "plan: LETIBOT_LOCAL with no llama.cpp says it would be refused"
else
  fail "plan: LETIBOT_LOCAL with no llama.cpp says it would be refused" "$out"
fi

# A local SOURCE build with no llama.cpp to build against is a refusal, not a quiet cloud build:
# the person asked for local models, and a cloud daemon would answer nothing they want.
out="$(EXTRA_ENV="LETIBOT_LOCAL=1" install srcnollama "$T/src/install.sh")"
st=$?
if [ "$st" -ne 0 ] && printf '%s' "$out" | grep -q 'there is no llama.cpp to build against'; then
  note "source: LETIBOT_LOCAL with no llama.cpp is refused by name"
else
  fail "source: LETIBOT_LOCAL with no llama.cpp is refused by name" "exit $st: $out"
fi
# Half the pair is refused too, so a typo cannot install a cloud daemon under a local request.
out="$(EXTRA_ENV="LETIBOT_LLAMA_DIR=/x" install srcfirstonly "$T/src/install.sh")"
st=$?
if [ "$st" -ne 0 ] && printf '%s' "$out" | grep -q 'LETIBOT_LLAMA_LIB is not'; then
  note "source: LETIBOT_LLAMA_DIR alone is refused by name"
else
  fail "source: LETIBOT_LLAMA_DIR alone is refused by name" "exit $st: $out"
fi

# --- the asset each default downloads --------------------------------------------------------
: >"$T/url-cloud"
STUB_ARCHIVE="$T/arc/a.tar.gz" STUB_URL_LOG="$T/url-cloud" install urlcloud "$bare" >/dev/null 2>&1
url=$(sed -n 1p "$T/url-cloud")
case "$url" in
  */letibot-*.tar.gz)
    note "prebuilt: the default download is the cloud asset ($url)"
    ;;
  *) fail "prebuilt: the default download is the cloud asset" "$url" ;;
esac
: >"$T/url-local"
EXTRA_ENV="LETIBOT_LOCAL=1" STUB_ARCHIVE="$T/arc/a.tar.gz" STUB_URL_LOG="$T/url-local" \
  install urllocal "$bare" >/dev/null 2>&1
url=$(sed -n 1p "$T/url-local")
case "$url" in
  *"-local.tar.gz") note "prebuilt: LETIBOT_LOCAL downloads the -local asset ($url)" ;;
  *) fail "prebuilt: LETIBOT_LOCAL downloads the -local asset" "$url" ;;
esac

# --- a cloud install carries no llama, and clears what an older local one left ----------------
# The same archive with the four libraries taken out: what the release publishes by default.
archive "$T/arccloud"
rm -f "$T/arccloud/stage"/lib*
tar -czf "$T/arccloud/a.tar.gz" -C "$T/arccloud/stage" .
out="$(STUB_ARCHIVE="$T/arccloud/a.tar.gz" install cloud "$bare")"
st=$?
if prebuilt_reached "$out" "cloud archive"; then
  if [ "$st" -eq 0 ]; then
    note "cloud archive: installs with no llama library at all"
  else
    fail "cloud archive: installs with no llama library at all" "$out"
  fi
  if ls "$T/cloud/bin"/libllama* >/dev/null 2>&1; then
    fail "cloud archive: no libllama lands" "$(ls "$T/cloud/bin")"
  else
    note "cloud archive: no libllama lands"
  fi
fi

# An older local install left the four beside the binaries. A cloud install removes them, and
# says so: they sit where the loader looks, so leaving them claims a local model this build has not.
mkdir -p "$T/stale/bin"
for l in $LIBS; do : >"$T/stale/bin/$l"; done
out="$(STUB_ARCHIVE="$T/arccloud/a.tar.gz" install stale "$bare")"
st=$?
if prebuilt_reached "$out" "stale libraries"; then
  left=0
  for f in "$T/stale/bin"/lib*; do
    [ -e "$f" ] && left=$((left + 1))
  done
  if [ "$st" -eq 0 ] && [ "$left" -eq 0 ] && printf '%s' "$out" | grep -q 'removed the llama libraries'; then
    note "cloud install: the llama libraries an older install left are removed, and said"
  else
    fail "cloud install: the llama libraries an older install left are removed, and said" \
      "exit $st: $(ls "$T/stale/bin"): $out"
  fi
fi

# --- a rebuilt binary keeps the app macOS granted Local Network to ---------------------------------
# **A rebuilt binary is a different app to macOS.** A linker-signed Mach-O's designated requirement
# is a `cdhash` - the bytes - so every build loses the Local Network grant and nothing re-prompts;
# one naming a certificate has the same requirement whatever the bytes. So the installer reads the
# identity off the binary it REPLACES and puts that back on the new one. `codesign` is a shell
# script here, because this suite runs where the real one cannot: the rule under test is the
# requirement the two calls make, not the signature bytes.
cat >"$T/stubs/codesign" <<'STUB'
#!/bin/sh
#   -d -r- FILE                            the requirement staged as FILE.req
#   --force --identifier I --sign S FILE   the requirement those two words make, for FILE
# FILE may be the installer's `x.new.<pid>` copy: a requirement is kept under the name the rename
# lands on, which is the file a case reads.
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
chmod +x "$T/stubs/codesign"

# What this box's own binaries carry: a self-signed certificate, so the requirement names the
# certificate and the identifier and no bytes at all. And what a rebuilt, linker-signed one
# carries: its own hash.
SIGNED='identifier "io.letibot.harnessd" and certificate leaf = H"b8613030e7931f148d16cd334f06e05addb395aa"'
ADHOC='cdhash H"5d5bca8569b194da8ccd1bab301807ae53f4d8e9"'

# `install` builds its directory from the case name, so two installs into ONE directory - a
# rebuild - need their own door. The source path is used because it needs no archive and says
# which binary it copied: it is only a rebuild when the binary it replaces is there.
checkout "$T/srcsign"
reinstall() { # reinstall PREFIX SCRIPT
  mkdir -p "$T/rehome"
  env -i PATH="$T/stubs:$PATH" HOME="$T/rehome" LETIBOT_INSTALL_DIR="$1" \
    STUB_ELF="$ELF" STUB_BUILT="$BUILT" STUB_CODESIGN_LOG="${STUB_CODESIGN_LOG:-}" \
    ${EXTRA_ENV:-} sh "$2" 2>&1
}
from="$T/srcsign/install.sh"
requirement() { printf '%s' "$3" >"$1/$2.req"; }
signed_lines() { grep -F -- '--sign' "$1" 2>/dev/null; }

mkdir -p "$T/keep/bin"
: >"$T/keep0.log"
out="$(STUB_CODESIGN_LOG="$T/keep0.log" reinstall "$T/keep/bin" "$from")"
if printf '%s' "$out" | grep -q 'Local Network'; then
  note "signing: a first install says the grant is the binary's own bytes to keep"
else
  fail "signing: a first install says the grant is the binary's own bytes to keep" "$out"
fi
requirement "$T/keep/bin" harnessd "$SIGNED"
: >"$T/keep.log"
STUB_CODESIGN_LOG="$T/keep.log" reinstall "$T/keep/bin" "$from" >/dev/null 2>&1
got=$(cat "$T/keep/bin/harnessd.req" 2>/dev/null)
if [ "$got" = "$SIGNED" ]; then
  note "signing: a cert-signed binary is replaced by one with the same requirement"
else
  fail "signing: a cert-signed binary is replaced by one with the same requirement" \
    "requirement is now: ${got:-<none>}"
fi
# A launcher is a script, and a script is not an app macOS keys a grant to.
if signed_lines "$T/keep.log" | grep -qE '/(letibot|leticode)\.new\.'; then
  fail "signing: the launchers are left alone" "$(cat "$T/keep.log")"
else
  note "signing: the launchers are left alone"
fi
if signed_lines "$T/keep.log" | grep -qF -- 'b8613030e7931f148d16cd334f06e05addb395aa' &&
  signed_lines "$T/keep.log" | grep -qF -- 'io.letibot.harnessd'; then
  note "signing: it signs with the identity and the identifier the old requirement names"
else
  fail "signing: it signs with the identity and the identifier the old requirement names" \
    "$(cat "$T/keep.log")"
fi

# The binary it replaces is ad hoc signed: its requirement IS its bytes, so signing buys nothing
# and the installer must not pretend otherwise.
mkdir -p "$T/adhoc/bin"
reinstall "$T/adhoc/bin" "$from" >/dev/null 2>&1
requirement "$T/adhoc/bin" harnessd "$ADHOC"
: >"$T/adhoc.log"
out="$(STUB_CODESIGN_LOG="$T/adhoc.log" reinstall "$T/adhoc/bin" "$from")"
got=$(cat "$T/adhoc/bin/harnessd.req" 2>/dev/null)
if [ "$got" = "$ADHOC" ]; then
  note "signing: an ad-hoc signed binary is left ad hoc, and not signed with something else"
else
  fail "signing: an ad-hoc signed binary is left ad hoc, and not signed with something else" \
    "requirement is now: ${got:-<none>}"
fi
if printf '%s' "$out" | grep -qi 'ad hoc' && ! signed_lines "$T/adhoc.log" | grep -q .; then
  note "signing: and it says why, naming the certificate that would keep the grant"
else
  fail "signing: and it says why, naming the certificate that would keep the grant" \
    "codesign was called: $(cat "$T/adhoc.log"): $out"
fi

# LETIBOT_SIGN_IDENTITY is how a box with no signed binary yet gets a stable one. The identifier
# is the FINAL name: the copy codesign sees is `harnessd.new.<pid>`, and an identifier taken from
# that would be a new app on every install.
mkdir -p "$T/named/bin"
EXTRA_ENV="LETIBOT_SIGN_IDENTITY=my-signing-identity" reinstall "$T/named/bin" "$from" \
  >/dev/null 2>&1
got=$(cat "$T/named/bin/harnessd.req" 2>/dev/null)
want='identifier "io.letibot.harnessd" and certificate leaf = H"my-signing-identity"'
if [ "$got" = "$want" ]; then
  note "signing: a named identity signs a fresh install under the binary's own name"
else
  fail "signing: a named identity signs a fresh install under the binary's own name" \
    "requirement is now: ${got:-<none>}"
fi

# The two install steps carry the same function, and a fix in one that misses the other is this
# row's own damage: the launcher execs whichever binary it finds first.
same_body() { sed -n '/^sign_keeping_identity() {$/,/^}$/p' "$1"; }
if [ -n "$(same_body "$ROOT/install.sh")" ] &&
  [ "$(same_body "$ROOT/install.sh")" = "$(same_body "$ROOT/scripts/install-gate-build.sh")" ]; then
  note "signing: install.sh and the gate's install step carry the same function"
else
  fail "signing: install.sh and the gate's install step carry the same function" \
    "$(same_body "$ROOT/install.sh" | wc -l) line(s) in install.sh, $(same_body "$ROOT/scripts/install-gate-build.sh" | wc -l) in the gate's step"
fi

# --- the gate's check on a build's output -------------------------------------------------------
# built CASE -- run check-dist-names.sh --built on $T/CASE and print its exit code and output.
built() {
  out="$(sh "$ROOT/scripts/check-dist-names.sh" --built "$T/$1" 2>&1)"
  printf '%s\n%s' "$?" "$out"
}
mkdir -p "$T/rel"
cp "$ELF" "$T/rel/letibot-multi"
out="$(built rel)"
[ "${out%%$'\n'*}" = 0 ] && note "check: a build with no letibot passes" || fail "check: a build with no letibot passes" "$out"
cp "$ELF" "$T/rel/letibot"
touch -t 202001010000 "$T/rel/letibot"
out="$(built rel)"
if [ "${out%%$'\n'*}" != 0 ] && printf '%s' "$out" | grep -q 'stale build product'; then
  note "check: an ELF letibot older than letibot-multi fails as stale"
else
  fail "check: an ELF letibot older than letibot-multi fails as stale" "$out"
fi
touch "$T/rel/letibot"
touch -t 202001010000 "$T/rel/letibot-multi"
out="$(built rel)"
if [ "${out%%$'\n'*}" != 0 ] && printf '%s' "$out" | grep -q 'compiled binary under the launcher'; then
  note "check: a freshly built ELF named letibot fails the check"
else
  fail "check: a freshly built ELF named letibot fails the check" "$out"
fi

# An interpolated matrix triple cannot be compared with install.sh, so it is refused.
mkdir -p "$T/dist/scripts" "$T/dist/.github/workflows"
cp "$ROOT/install.sh" "$T/dist/"
cp "$ROOT/scripts/check-dist-names.sh" "$ROOT/scripts/make-dist.sh" "$T/dist/scripts/"
cp "$ROOT"/.github/workflows/*.yml "$T/dist/.github/workflows/"
st=0
out="$(sh "$T/dist/scripts/check-dist-names.sh" 2>&1)" || st=$?
[ "$st" = 0 ] && note "check: the repo's own workflows pass" || fail "check: the repo's own workflows pass" "$out"
# The value is literal YAML text.
# shellcheck disable=SC2016
printf 'jobs:\n  b:\n    with:\n      triple: ${{ inputs.triple }}\n' >"$T/dist/.github/workflows/extra.yml"
st=0
out="$(sh "$T/dist/scripts/check-dist-names.sh" 2>&1)" || st=$?
if [ "$st" != 0 ] && printf '%s' "$out" | grep -q 'cannot read'; then
  note "check: an interpolated matrix triple is refused, not dropped"
else
  fail "check: an interpolated matrix triple is refused, not dropped" "$out"
fi

# ---------------------------------------------------------------------------------------
# **From a checkout, an install moves the Claude Code plugin too (TODO.md R413).** Claude Code keys
# its copy of a plugin by the manifest version and refuses to refresh the version it already holds,
# so a pane fix landed in the repo reached no box until someone ran the `claude plugin` commands by
# hand. The sync is a stub here: what is worth proving is that an install from a checkout runs it,
# and that a box it leaves stale is an install that ENDS — not one that says a line and calls it
# done, which is how R413 stayed silent for eleven days.
checkout "$T/plugin"
mkdir -p "$T/plugin/claude-plugin"
cat >"$T/plugin/scripts/claude-plugin-sync.sh" <<'SYNC'
#!/bin/sh
# Records what it was asked for and answers with the code the case wrote, so both outcomes are
# reachable with no Claude Code on the box.
here=$(dirname "$0")
printf '%s\n' "$*" >"$here/../sync.log"
rc=0
if [ -f "$here/../sync.rc" ]; then
  rc=$(cat "$here/../sync.rc")
fi
exit "$rc"
SYNC
chmod 755 "$T/plugin/scripts/claude-plugin-sync.sh"
out="$(install plug "$T/plugin/install.sh")"
st=$?
if [ "$st" -eq 0 ] && [ -f "$T/plugin/sync.log" ]; then
  note "from a checkout, the install runs the plugin sync"
else
  fail "from a checkout, the install runs the plugin sync" "exit $st: $out"
fi
echo 1 >"$T/plugin/sync.rc"
out="$(install plugbad "$T/plugin/install.sh")"
st=$?
if [ "$st" != 0 ] && printf '%s' "$out" | grep -q 'plugin on this box is not this'; then
  note "and a box the sync left stale is an install that ends, naming it"
else
  fail "and a box the sync left stale is an install that ends, naming it" "exit $st: $out"
fi

# ---------------------------------------------------------------------------------------
[ "$fails" -eq 0 ] || {
  echo "$fails check(s) failed"
  exit 1
}
echo "install: the launchers are scripts and the multicall is letibot-multi on every path"
