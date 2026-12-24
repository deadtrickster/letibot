#!/bin/sh
# Installs letibot.
#
#   curl -fsSL https://raw.githubusercontent.com/deadtrickster/letibot/main/install.sh | sh
#
# **THE DEFAULT INSTALL IS CLOUD-ONLY.** The daemon serves a provider - DeepSeek, GLM, Grok or any
# OpenAI-compatible endpoint - and links no llama.cpp: no C++ runtime, no OpenMP, and no C++
# toolchain behind a source build. A LOCAL model is opt-in, two ways:
#
#   LETIBOT_LOCAL=1                          the release asset that carries llama.cpp's libraries
#   LETIBOT_LLAMA_DIR=... LETIBOT_LLAMA_LIB=...  a source build against your own llama.cpp
#
# `--plan` prints which of those this machine would get, and changes nothing.
#
# # WHAT THIS PUTS ON YOUR MACHINE, said before it does it
#
#   $PREFIX/harnessd           the daemon — the session, the gate, the model connection
#   $PREFIX/letibot-tui        the head — the terminal interface you look at
#   $PREFIX/letibot-multi      every role of the Rust binary, picked by argv[0] or the first word
#   $PREFIX/letibot-askpass    what `sudo`, `ssh` and `git` run to ask for a password: its own
#                              small build, or a hardlink to letibot-multi from an archive
#   $PREFIX/letibot-secret     the generic helper: `letibot-secret ask --for "what uses it"`
#   $PREFIX/letibot            the command you type: starts the daemon if needed, attaches a head
#   $PREFIX/leticode           the same, seated as leticode (shell and web_fetch on, automode-edits)
#   $PREFIX/letibot-mcp        the Claude Code bridge: the MCP server the `leticode` plugin runs
#   $PREFIX/letibot-acp        the ACP adapter Zed and Neovim launch
#
# A LOCAL install adds llama.cpp's four libraries beside them, and a cloud one needs none of them:
#
#   $PREFIX/libllama.so.0      the tokenizer, which the daemon links
#   $PREFIX/libggml.so.0       llama.cpp's compute layer, which libllama links
#   $PREFIX/libggml-cpu.so.0   the CPU backend, which libggml links
#   $PREFIX/libggml-base.so.0  and its base
#
# `$PREFIX` is `LETIBOT_INSTALL_DIR`, defaulting to `~/.local/bin`.
#
# # THE CLAUDE CODE PLUGIN, which is a second install and says so
#
# `letibot-mcp` is what the `leticode` plugin runs (TODO.md R117, `claude-plugin/`), and the
# plugin is installed by Claude Code rather than by this script: `/plugin install leticode
# --marketplace deadtrickster/letibot`. `--help` prints that line, and the closing block prints
# it once the bridge has landed, so the one thing a person has to do next is in front of them.
#
# **FOUR libraries on a LOCAL install, and the fourth is easy to miss**: `libllama.so.0` needs
# `libggml.so.0`, and `libggml.so.0` needs `libggml-cpu.so.0`. A package without
# that last one starts, gets as far as libggml, and dies with
# `libggml-cpu.so.0: cannot open shared object file`.
#
# **The libraries go in the same directory as the binaries, and they are not
# clutter.** `harnessd` links `libllama.so.0` for the tokenizer, and its build
# script bakes `$ORIGIN` into the runpath — so the daemon finds them beside itself
# and runs on a machine that has no llama.cpp at all. Splitting them into
# `~/.local/lib` would need a second mechanism to find them, and this is the one
# that was measured to work.
#
# **A cloud install REMOVES those four from `$PREFIX` when an older local install left them
# there.** They sit where `$ORIGIN` looks, so a stale `libllama.so.0` beside a daemon that links
# none is a directory claiming this box runs a local model about a build that cannot. Nothing
# else in `$PREFIX` is touched, and the removal is said in one line.
#
# # WHAT IT DOES NOT INSTALL
#
# **A model server.** letibot is a harness: it talks to an OpenAI-compatible
# endpoint, a llama.cpp `llama-server` by default on `127.0.0.1:8080`, or a cloud
# provider. Both are yours to provide, and this script says so at the end rather
# than leaving you to find out from a connection error.
#
# # HOW IT GETS THE BINARIES
#
#   1. the release asset for this platform — no toolchain needed
#   2. a build from a checkout, if this script is being run from one
#   3. a clone of the default branch, built from source
#
# **(1) is the cloud asset** (`letibot-<triple>.tar.gz`); `LETIBOT_LOCAL=1` asks instead for
# `letibot-<triple>-local.tar.gz`, which is the same binaries linking llama plus its four
# libraries. **(2) and (3) build cloud-only unless a llama.cpp is named**, and that source path
# needs `cargo` and a C compiler (the tree-sitter grammars are C) in every case, and a **built
# llama.cpp checkout** - `LETIBOT_LLAMA_DIR` (holding `include/llama.h`) and `LETIBOT_LLAMA_LIB`
# (holding `libllama.so.0`) - for a local one. That is a real prerequisite and it is named here,
# checked before the build starts, and reported in this script's own words rather than as a
# `llama.h not found` from inside cargo.
#
# Environment:
#   LETIBOT_INSTALL_DIR   where everything goes   (default: ~/.local/bin)
#   LETIBOT_VERSION       tag or branch           (default: the default branch)
#   LETIBOT_FROM_SOURCE   set to anything to skip the download and build instead
#   LETIBOT_LOCAL         set to anything for a LOCAL install (llama.cpp, local models)
#   LETIBOT_LLAMA_DIR     a llama.cpp checkout    (a local source build: required)
#   LETIBOT_LLAMA_LIB     its lib directory       (a local source build: required)
#   LETIBOT_SIGN_IDENTITY a codesigning identity  (macOS: keeps the Local Network permission)
#
set -eu

REPO="deadtrickster/letibot"

INSTALL_DIR="${LETIBOT_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${LETIBOT_VERSION:-}"

# The three binaries and the FOUR libraries, as `scripts/make-dist.sh` packages
# them. `scripts/check-dist-names.sh` holds this list, the workflow and the
# packaging script to each other, so a rename in one place fails in CI.
# **`letibot` is last and it is the one the closing line names**, so an archive
# without it installs cleanly and then answers `command not found` to the command
# this script told the user to type. MEASURED by the operator on the real one-liner:
# seven files landed, both binaries printed their versions, and the launcher was not
# among them — while `scripts/letibot` had been tracked for hours.
#
# It ships in the archive with everything else (see `make-dist.sh`, which decides
# that) so the script and the binaries come from ONE ref.
#
# **`leticode` is the second launcher, and it was missing the same way.** The operator,
# 2026-10-18: *"install script in repo doesnt install leticode"* — `scripts/leticode`
# (letibot seated as leticode, the default seat) was tracked and never copied, so a fresh
# install answered `leticode: command not found`. It is a script beside `letibot`, which
# it execs; every rule below for the launcher holds for it ([`is_launcher`]).
#
# **`letibot-mcp` is the Claude Code bridge** (`crates/bridge`, TODO.md R117): the MCP server the
# `leticode` plugin names by bare name, resolved from PATH — so this directory is where it has to
# be. It joins `letibot` in the OPTIONAL set below: an archive published before the bridge existed
# installs everything else and says the plugin cannot run yet, rather than dying on a file that
# release never carried.
BINARIES="harnessd letibot-tui letibot-multi letibot leticode letibot-mcp letibot-acp"
# The names in BINARIES that are repository scripts, not build products.
LAUNCHERS="letibot leticode"
# Names of `letibot-multi` made at install time, not shipped: `sudo` runs its helper by PATH and
# the multicall picks the role from `argv[0]` (`role_copies`).
ROLE_LINKS="letibot-askpass letibot-secret"
is_launcher() {
  case " $LAUNCHERS " in *" $1 "*) return 0 ;; esac
  return 1
}
LIBRARIES="libllama.so.0 libggml.so.0 libggml-cpu.so.0 libggml-base.so.0"
# **What a LOCAL linux install carries; a cloud one carries none of them.** The variable keeps
# its name because `scripts/check-dist-names.sh`, `scripts/make-dist.sh` and the release workflow
# read this line to hold the names to each other, and the `-local` asset is that same set.
#
# **The same four on macOS, in Mach-O's spelling.** MEASURED 2026-10-07 with `otool -L` on
# a CPU-only llama.cpp build: libllama needs libggml, libggml-base and libggml-cpu, all
# `@rpath/` with an `@loader_path` rpath, which is `$ORIGIN` in dyld's words. A Metal or
# BLAS build adds libggml-metal and libggml-blas; the release builds CPU-only for the
# same reason Linux's does — the daemon tokenises and runs no model.
LIBRARIES_DARWIN="libllama.0.dylib libggml.0.dylib libggml-cpu.0.dylib libggml-base.0.dylib"
# **The two published asset names, and this is the half `install.sh` asks for.** The default is the
# cloud one; `-local` carries the four libraries above. `scripts/check-dist-names.sh` holds this
# suffix to `scripts/make-dist.sh`'s, because the installer is served from `main` and the asset
# comes from a tag, so the only tie between them is that both name the same file.
ASSET_SUFFIX_LOCAL="-local"
HOST_OS=$(uname -s)
if [ "$HOST_OS" = Darwin ]; then
  LIBRARIES=$LIBRARIES_DARWIN
fi

# **THE LIBRARIES THE BINARIES NEED *FROM THE HOST*, and why this list is three.**
#
# The archive carries the four llama libraries. Everything else they link has to
# come from the machine they land on, and MEASURED against the released asset, that
# set is:
#
#   libc.so.6  libm.so.6  libgcc_s.so.1  ld-linux-*.so.*    every glibc Linux
#   libstdc++.so.6    the C++ runtime    libllama, libggml, libggml-base, libggml-cpu
#   libgomp.so.1      OpenMP             libggml-base, libggml-cpu
#   libsqlite3.so.0   SQLite             harnessd
#
# The first line is on any glibc system by definition. **The last three are not**:
# they arrive with a toolchain, or with software that happens to need them, and a
# minimal container has none of them. Without this check the install reports success
# and then `harnessd` dies at exec with `cannot open shared object file` — after
# every file has been copied, and with nothing naming the library.
#
# **NAMED, NOT BUNDLED, and that is deliberate.** A shipped libstdc++ is a
# compatibility claim nobody has measured: it has to match the host's libc, and one
# older than the host's fails worse and more mysteriously than a missing one.
# libgomp and libsqlite3 are the same argument. So this names what is missing and
# how to get it — a line a person can paste.
HOST_LIBS="libstdc++.so.6 libgomp.so.1 libsqlite3.so.0"
# **And a CLOUD-ONLY build needs one of them.** libstdc++ and libgomp are llama.cpp's —
# the C++ runtime and OpenMP that libllama and libggml link — and a build without the
# `local` feature links no llama at all. What is left is SQLite, which harnessd links for
# the store. MEASURED 2026-10-07 on the macOS cloud build (otool -L: libSystem, libiconv,
# libsqlite3 and nothing else) and checked against the sources: every tree-sitter grammar
# compiles C, and the `cpp(true)` in their build scripts is a commented-out template.
HOST_LIBS_CLOUD="libsqlite3.so.0"

say() { printf '%s\n' "$*"; }
# Everything that is not the binary path goes to stderr, so the functions below can
# be used in a command substitution without their chatter becoming the answer.
warn() { printf '%s\n' "$*" >&2; }
die() {
  printf 'letibot: %s\n' "$*" >&2
  exit 1
}
need() { command -v "$1" >/dev/null 2>&1; }

# Is this a glibc system at all?
#
# The shipped binaries name `libc.so.6` and `ld-linux-<arch>.so.2`. On musl the
# loader is `ld-musl-<arch>.so.1` instead — so no glibc loader means the prebuilt
# assets cannot run HERE whatever else is installed, which is a DIFFERENT sentence
# from "you are missing libgomp" and deserves its own.
# The oldest glibc the published binaries run on: the release builds on ubuntu-22.04, and
# its workflow refuses a binary that asks for a newer symbol than this.
GLIBC_MIN="2.35"

# This machine's glibc as `2.39`, or nothing when it cannot be told.
glibc_version() {
  v=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}')
  [ -n "$v" ] || v=$(ldd --version 2>/dev/null | head -1 | awk '{print $NF}')
  printf '%s' "$v"
}

# Is glibc $1 at least $2? Unknown counts as yes: the loader says so at exec if it is not.
glibc_at_least() {
  [ -n "$1" ] || return 0
  [ "$(printf '%s\n%s\n' "$2" "$1" | sort -t. -k1,1n -k2,2n | head -1)" = "$2" ]
}

have_glibc() {
  for d in /lib /lib64 /usr/lib /usr/lib64; do
    [ -d "$d" ] || continue
    for f in "$d"/ld-linux*.so.* "$d"/*/ld-linux*.so.*; do
      [ -e "$f" ] && return 0
    done
  done
  return 1
}

# Can THIS machine's loader find $1? 0 yes, 1 no.
#
# Deliberately no third "could not tell" that refuses: a check which fails when it
# cannot check would refuse boxes that are perfectly fine, which is worse than the
# mystery it replaces. The run at the end is the backstop, and it now names the
# library the loader actually wanted.
host_has_lib() {
  if need ldconfig; then
    # Matched in the shell rather than piped through `grep -q`, which is the
    # shape this tree already uses for this exact question (`socket_is_listening`
    # in `scripts/letibot`). `grep -q` exits on the first match and SIGPIPEs
    # whoever is writing, and `pipefail` then reports the writer's 141 as the
    # answer — measured there as a live daemon reported dead about one run in
    # ten. install.sh does not set pipefail today; the pattern costs nothing and
    # does not depend on that staying true.
    case "$(ldconfig -p 2>/dev/null)" in
      *"$1"*) return 0 ;;
      *) return 1 ;;
    esac
  fi
  # No ldconfig. Unusual on glibc, normal on musl — and musl is answered above.
  for d in /lib /lib64 /usr/lib /usr/lib64; do
    [ -d "$d" ] || continue
    [ -f "$d/$1" ] && return 0
    for m in "$d"/*/; do
      [ -f "$m$1" ] && return 0
    done
  done
  return 1
}

# **Refuse before anything is downloaded or copied — and refuse for what THIS run installs.**
#
# This is the sentence install.sh already had one level down — "a daemon whose
# `libllama.so.0` is missing dies at exec with `cannot open shared object file`" —
# applied to the libraries that are NOT in the archive. The value is turning an
# exit-127 mystery into a line a person can paste.
#
# `$1` is what is about to be installed, because the four plans need different things:
#
#   prebuilt        the cloud asset - the default: glibc binaries linking no llama, so a glibc
#                   loader and HOST_LIBS_CLOUD. Checked before the download.
#   prebuilt-local  the `-local` asset: glibc binaries carrying llama, so a glibc loader and all
#                   of HOST_LIBS. Checked before the download.
#   local           a source build linking the operator's llama.cpp: HOST_LIBS, and no glibc
#                   check - the binaries are built HERE, against whatever libc this is.
#   cloud           a source build with no llama.cpp: HOST_LIBS_CLOUD only. It asked for
#                   libgomp on a box that would never load it, and refused a cloud-only
#                   install over a library only a local model needs.
require_host_runtime() {
  plan="$1"
  # **macOS needs nothing from this list.** Everything the binaries and the four
  # libraries link outside the archive is part of the OS — libc++, libsqlite3, libiconv,
  # libSystem, and the Accelerate/Metal/Foundation frameworks (`otool -L`, measured on
  # the same build as LIBRARIES_DARWIN) — so there is no glibc to find and no package
  # to name. What a Mac can lack is the Command Line Tools, and only the launcher feels
  # it: it writes its daemon record with python3, which on macOS arrives with them.
  if [ "$HOST_OS" = Darwin ]; then
    if ! xcode-select -p >/dev/null 2>&1; then
      warn "note: the Command Line Tools are not installed, and the \`letibot\` launcher
  uses python3, which on macOS comes with them. Install them with:
    xcode-select --install"
    fi
    return 0
  fi
  case "$plan" in
    prebuilt*) prebuilt=1 ;;
  esac
  if [ "${prebuilt:-0}" = 1 ] && ! have_glibc; then
    die "this machine has no glibc dynamic loader, and the published binaries are
  built for glibc — they cannot run here whatever is installed. (A musl system
  such as Alpine is the usual case.) Build from source instead:
      LETIBOT_FROM_SOURCE=1 sh install.sh
  which needs git, Rust and a C compiler, and a built llama.cpp checkout only for a
  LOCAL model: with LETIBOT_LOCAL set, also name LETIBOT_LLAMA_DIR and
  LETIBOT_LLAMA_LIB. Nothing has been downloaded or copied."
  fi
  if [ "${prebuilt:-0}" = 1 ] && ! glibc_at_least "$(glibc_version)" "$GLIBC_MIN"; then
    die "this machine's glibc is $(glibc_version), and the published binaries need glibc
  $GLIBC_MIN or newer, so they would fail at exec with a GLIBC version error. Build from
  source instead:
      LETIBOT_FROM_SOURCE=1 sh install.sh
  which needs git, Rust and a C compiler. Nothing has been downloaded or copied."
  fi
  case "$plan" in
    cloud | prebuilt) want=$HOST_LIBS_CLOUD ;;
    *) want=$HOST_LIBS ;;
  esac
  missing=""
  for lib in $want; do
    host_has_lib "$lib" || missing="$missing $lib"
  done
  [ -n "$missing" ] || return 0
  # The packages for exactly what is missing, so a line can be pasted as it stands.
  deb="" rpm=""
  for lib in $missing; do
    case "$lib" in
      libstdc++.so.6) deb="$deb libstdc++6" rpm="$rpm libstdc++" ;;
      libgomp.so.1) deb="$deb libgomp1" rpm="$rpm libgomp" ;;
      libsqlite3.so.0) deb="$deb libsqlite3-0" rpm="$rpm sqlite-libs" ;;
    esac
  done
  # Why they are not in the archive, said about the libraries actually missing: the
  # libstdc++ argument is about libstdc++, and a cloud-only refusal is about SQLite.
  why="They come from the system on purpose, like libc itself."
  case "$missing" in
    *libstdc*) why="They are not bundled on purpose: a libstdc++ has to match the host's libc, and
  one older than the host's fails worse and more mysteriously than a missing one." ;;
  esac
  cloud_hint=""
  # shellcheck disable=SC2143 # the same test as `grep -q`, kept as one line of the condition
  if plan_installs_llama "$plan" && [ -n "$(printf '%s' "$missing" | grep -E 'libstdc|libgomp')" ]; then
    cloud_hint="

  libstdc++ and libgomp are llama.cpp's, which only a LOCAL model needs. The default
  install of letibot is cloud-only and needs neither, so without LETIBOT_LOCAL:
      sh install.sh
  or, with no asset for this platform, a source build that links no llama:
      LETIBOT_FROM_SOURCE=1 sh install.sh"
  fi
  die "this machine is missing libraries the binaries need at run time:$missing

  The install would otherwise succeed, and then harnessd would die at exec with
  'cannot open shared object file' — naming none of them. Install them:

    Debian/Ubuntu   apt-get install$deb
    Fedora/RHEL     dnf install$rpm

  $why$cloud_hint
  Nothing has been downloaded or copied."
}

# The release asset's target triple for this machine, or non-zero when none is published.
asset_triple() {
  case "$(uname -s)/$(uname -m)" in
    Linux/x86_64) triple=x86_64-unknown-linux-gnu ;;
    Linux/aarch64 | Linux/arm64) triple=aarch64-unknown-linux-gnu ;;
    # Apple silicon. An Intel Mac has no asset and builds from source.
    Darwin/arm64) triple=aarch64-apple-darwin ;;
    *) return 1 ;;
  esac
  printf '%s' "$triple"
}

# **What this run will install**, decided the way `main` decides it, before anything is fetched.
# A checkout, LETIBOT_FROM_SOURCE or a platform with no asset builds from source; anything else
# downloads. Either half is `local` when a local model is asked for (see `local_requested`):
#
#   prebuilt        the cloud asset, the default
#   prebuilt-local  the `-local` asset, which carries llama.cpp's four libraries
#   cloud           a source build linking no llama
#   local           a source build against the llama.cpp the two variables name
install_plan() {
  if local_checkout >/dev/null || [ -n "${LETIBOT_FROM_SOURCE:-}" ] || ! asset_triple >/dev/null; then
    if local_requested; then printf 'local'; else printf 'cloud'; fi
  else
    if local_requested; then printf 'prebuilt-local'; else printf 'prebuilt'; fi
  fi
}

# 0 when this run asked for a local model: LETIBOT_LOCAL set, or a llama.cpp named by both
# variables. One of the pair alone is not a local request; `build_from_source` refuses that
# rather than quietly building cloud.
local_requested() {
  [ -n "${LETIBOT_LOCAL:-}" ] && return 0
  [ -n "${LETIBOT_LLAMA_DIR:-}" ] && [ -n "${LETIBOT_LLAMA_LIB:-}" ]
}

# Does a plan put llama.cpp's four libraries beside the binaries?
plan_installs_llama() {
  case "$1" in local | prebuilt-local) return 0 ;; esac
  return 1
}

# A checkout to build from, or nothing: the directory holding this script, if it
# holds letibot's own Cargo.toml. The `name = "letibot"`-shaped test is what keeps
# a stray `Cargo.toml` in the current directory from being mistaken for the
# project — when this is piped into `sh`, `$0` is `sh` and the directory is the
# caller's.
local_checkout() {
  # shellcheck disable=SC1007 # an empty CDPATH for this cd only, so it cannot print a path
  dir=$(CDPATH= cd -- "$(dirname -- "$0")" 2>/dev/null && pwd) || return 1
  if [ -f "$dir/Cargo.toml" ] && grep -q '^\[workspace\]' "$dir/Cargo.toml" 2>/dev/null &&
    grep -q '"crates/harnessd"' "$dir/Cargo.toml" 2>/dev/null; then
    printf '%s' "$dir"
  else
    return 1
  fi
}

# **The published asset this plan downloads.** The cloud one is the name the default install asks
# for; `-local` is the one that carries the four libraries, and only LETIBOT_LOCAL asks for it.
asset_name() { # asset_name TRIPLE PLAN
  if plan_installs_llama "$2"; then
    printf '%s' "letibot-$1$ASSET_SUFFIX_LOCAL.tar.gz"
  else
    printf '%s' "letibot-$1.tar.gz"
  fi
}

# The prebuilt release asset for this platform, extracted, or nothing.
#
# Returning non-zero is a normal outcome, not an error: a platform with no
# published asset falls through to the source build, and so does a `-local`
# asset a release does not carry - which the source path then refuses for the
# llama.cpp it was not given, rather than installing a cloud build unasked.
try_prebuilt() {
  tmp="$1"
  triple=$(asset_triple) || return 1
  name=$(asset_name "$triple" "$PLAN")
  if [ -n "$VERSION" ]; then
    url="https://github.com/$REPO/releases/download/$VERSION/$name"
  else
    url="https://github.com/$REPO/releases/latest/download/$name"
  fi
  need curl || return 1
  need tar || return 1
  # `-q` FIRST, and it is not cosmetic: curl reads ~/.curlrc, so a single
  # `insecure` line there turns certificate verification off for every curl the
  # user runs — measured (in rano, whose installer this is ported from): exit 0
  # with the curlrc, exit 60 without it. Downloading binaries that are then
  # executed is not a place to inherit somebody's debugging shortcuts.
  # `--proto`/`--proto-redir` keep both hops on HTTPS.
  curl -q -fsSL --proto '=https' --proto-redir '=https' -o "$tmp/$name" "$url" 2>/dev/null || return 1
  mkdir -p "$tmp/unpacked" || return 1
  tar -xzf "$tmp/$name" -C "$tmp/unpacked" 2>/dev/null || return 1
  [ -x "$tmp/unpacked/harnessd" ] || return 1
  launchers_from_the_tag "$tmp/unpacked"
  printf '%s' "$tmp/unpacked"
}

# **A launcher the archive does not carry is fetched from the repository at the
# release's own tag.** The operator, 2026-10-18, after `leticode` joined BINARIES:
# *"leticode appeared but didnt make its way into ~/.local/bin"* — `releases/latest`
# was v0.3.0, packaged before leticode was, so the install said it was absent and
# left it out. The scripts are repository files (`make-dist.sh` stages them from
# `scripts/`), and `scripts/leticode` is in the tree at v0.3.0, so the copy at the
# TAG is the one that archive would have held: the script and the binaries still
# come from one ref. `releases/latest` is resolved to its tag first for the same
# reason — `main`'s copy could expect a flag that release's binaries do not have.
#
# Best effort: a name the tag does not have either stays absent, and the install
# loop says so exactly as before.
launchers_from_the_tag() {
  dir="$1"
  tag="$VERSION"
  for want in $LAUNCHERS; do
    [ -f "$dir/$want" ] && continue
    if [ -z "$tag" ]; then
      tag=$(curl -q -fsSLI --proto '=https' --proto-redir '=https' -o /dev/null \
        -w '%{url_effective}' "https://github.com/$REPO/releases/latest" 2>/dev/null |
        sed -n 's|.*/releases/tag/||p')
      [ -n "$tag" ] || return 0
    fi
    if curl -q -fsSL --proto '=https' --proto-redir '=https' -o "$dir/$want.part" \
      "https://raw.githubusercontent.com/$REPO/$tag/scripts/$want" 2>/dev/null &&
      head -c 2 "$dir/$want.part" | grep -q '^#!'; then
      mv "$dir/$want.part" "$dir/$want"
      warn "  + $want  (not in the $tag archive; scripts/$want at $tag)"
    else
      rm -f "$dir/$want.part"
    fi
  done
}

is_script() {
  head -c 2 "$1" 2>/dev/null | grep -q '^#!'
}

# Every write into the install directory goes through here. A launcher name takes only a
# script: an ELF under `letibot` replaces the command a person types with one that answers
# "no such role".
put_file() { # put_file SRC NAME
  if is_launcher "$2" && ! is_script "$1"; then
    die "$1 is not a script, and \`$2\` must be one.
  A compiled binary under the launcher's name replaces the command you type. The
  multicall is \`letibot-multi\`; the launcher is scripts/$2."
  fi
  cp "$1" "$INSTALL_DIR/$2.new.$$" || die "cannot write $INSTALL_DIR/$2"
  chmod 755 "$INSTALL_DIR/$2.new.$$"
  # A launcher is a script and a role is the multicall under another name: neither is an app the
  # operating system keys a permission to, so neither is signed.
  sign_this=1
  is_launcher "$2" && sign_this=0
  case " $ROLE_LINKS " in *" $2 "*) sign_this=0 ;; esac
  if [ "$sign_this" = 1 ]; then
    sign_keeping_identity "$INSTALL_DIR/$2.new.$$" "$INSTALL_DIR/$2" "$2"
  fi
  mv -f "$INSTALL_DIR/$2.new.$$" "$INSTALL_DIR/$2" || die "cannot write $INSTALL_DIR/$2"
}

# **A rebuilt binary is a different app to the operating system, and on macOS that is the Local
# Network permission.** A linker-signed Mach-O's designated requirement is a cdhash - the bytes -
# so every build is an app whose permission was never given, and nothing re-prompts for it. One
# that names a certificate has the SAME requirement whatever the bytes are. So the identity is
# read off the binary this install replaces and put back on the new one: no variable to set, and a
# box signed by hand keeps what it was given. `$1` is the copy about to be renamed into place, `$2`
# the binary it replaces, `$3` the name it lands on.
#
# **This body is `scripts/install-gate-build.sh`'s, byte for byte** - `tests/install.sh` compares
# them, because a gate that installs an unsigned daemon does the same damage as an installer that
# does, and the launcher execs whichever of the two binaries it finds first.
sign_keeping_identity() {
  command -v codesign >/dev/null 2>&1 || return 0
  new=$1
  old=$2
  name=$3
  was=""
  if [ -f "$old" ]; then
    was=$(codesign -d -r- "$old" 2>&1 | sed -n 's/^#\{0,1\} *designated => //p')
  fi
  ident=$(printf '%s\n' "$was" | sed -n 's/^identifier "\([^"]*\)".*/\1/p')
  sign=$(printf '%s\n' "$was" | sed -n 's/.*certificate leaf = H"\([^"]*\)".*/\1/p')
  if [ -z "$sign" ]; then sign=${LETIBOT_SIGN_IDENTITY:-}; fi
  if [ -z "$sign" ]; then
    case "$was" in
      *cdhash*)
        printf '%s\n' \
          "Local Network: the $name this replaces is signed ad hoc, and an ad hoc signature is" \
          "  that build's own cdhash: the operating system sees every rebuild as a new app, and" \
          "  its permission has to be given again. A certificate is what survives a rebuild:" \
          "  LETIBOT_SIGN_IDENTITY=<a codesigning identity>." >&2
        ;;
      *)
        printf '%s\n' \
          "Local Network: $name is not signed, so macOS keys its permission to this build's own" \
          "  bytes: every rebuild is a new app there and the permission is asked for again." \
          "  LETIBOT_SIGN_IDENTITY=<a codesigning identity> is what keeps it." >&2
        ;;
    esac
    return 0
  fi
  [ -n "$ident" ] || ident=io.letibot.$name
  if ! codesign --force --identifier "$ident" --sign "$sign" "$new"; then
    printf '%s\n' \
      "Local Network: signing $name with $sign failed, so the operating system will treat this" \
      "  build as a new app and its permission has to be given again." >&2
    return 0
  fi
  now=$(codesign -d -r- "$new" 2>&1 | sed -n 's/^#\{0,1\} *designated => //p')
  if [ -n "$was" ] && [ "$now" != "$was" ]; then
    printf '%s\n' \
      "Local Network: $name is signed as '$now' and the build it replaces was '$was' - two" \
      "  different apps, so its permission is asked for again." >&2
  fi
}

# `letibot-askpass` and the other ROLE_LINKS are their own lean build when `$1` carries one, since
# `sudo -A` starts the helper inside a 64 MiB cgroup. Otherwise `letibot-multi` under the role's
# name, a hardlink where the filesystem allows one.
role_copies() {
  multi="$INSTALL_DIR/letibot-multi"
  for role in $ROLE_LINKS; do
    is_launcher "$role" && die "$role is both a launcher and a role of letibot-multi"
    if [ -n "${1:-}" ] && [ -f "$1/$role" ] && ! is_script "$1/$role"; then
      put_file "$1/$role" "$role"
      continue
    fi
    [ -f "$multi" ] || continue
    rm -f "$INSTALL_DIR/$role"
    ln "$multi" "$INSTALL_DIR/$role" 2>/dev/null || put_file "$multi" "$role"
  done
}

# Build a checkout and print the directory holding what was built, or fail naming
# what is missing.
build_from_source() {
  src="$1"
  need cargo || die "no cargo found: install Rust from https://rustup.rs and re-run"
  # The C shim and the tree-sitter grammars are C.
  if ! need cc && ! need gcc && ! need clang; then
    die "no C compiler found (cc, gcc or clang): the tokenizer shim and the tree-sitter grammars are compiled at build time"
  fi
  llama_dir="${LETIBOT_LLAMA_DIR:-}"
  llama_lib="${LETIBOT_LLAMA_LIB:-}"
  # The first of LIBRARIES is libllama in this platform's spelling.
  libllama=${LIBRARIES%% *}
  # **A local install needs BOTH variables.** One alone is a half-spelled request, and building
  # cloud from it would install a daemon that cannot reach the llama.cpp the person just named.
  if [ -n "$llama_dir" ] && [ -z "$llama_lib" ]; then
    die "LETIBOT_LLAMA_DIR is set and LETIBOT_LLAMA_LIB is not, and a local build needs both:
  the first holds include/llama.h, the second the built libllama.so.0. Nothing has been
  built or copied."
  fi
  if [ -z "$llama_dir" ] && [ -n "$llama_lib" ]; then
    die "LETIBOT_LLAMA_LIB is set and LETIBOT_LLAMA_DIR is not, and a local build needs both:
  the first holds the built libllama.so.0, the second include/llama.h. Nothing has been
  built or copied."
  fi
  if [ -n "${LETIBOT_LOCAL:-}" ] && [ -z "$llama_dir" ]; then
    die "LETIBOT_LOCAL asks for a local build, and there is no llama.cpp to build against.
  A local SOURCE build needs a built llama.cpp checkout:
      LETIBOT_LLAMA_DIR=/path/to/llama.cpp LETIBOT_LLAMA_LIB=/path/to/llama.cpp/build/bin
  Or drop LETIBOT_LOCAL and let the install download the prebuilt binaries instead.
  Nothing has been built or copied."
  fi
  # **No llama.cpp named: a CLOUD-ONLY build, not a refusal.** llama.cpp is only the
  # tokenizer a LOCAL model needs; a daemon whose turns go to a provider keeps its
  # ledger in the byte vocabulary and links no llama at all (harnessd's `local` feature,
  # off in the default build). So a box with Rust and a provider key installs and runs.
  if [ -z "$llama_dir" ]; then
    warn "No llama.cpp named (LETIBOT_LLAMA_DIR/LETIBOT_LLAMA_LIB), so this is a CLOUD-ONLY
  build: turns go to a provider (--provider deepseek|glm|grok, or [default] in
  ~/.config/letibot/providers.toml) and no model runs on this machine. For local models,
  re-run with both variables pointing at a built llama.cpp."
    # `--bin` names every artifact, so a `target/` left by some earlier build cannot stand in.
    # `--no-default-features` is spelled out on the crate that has `local`: the default is
    # already cloud, and a release script that depends on a default is the drift this fixes.
    warn "Building letibot (cloud-only) from $src — this takes a few minutes..."
    cargo build --release --manifest-path "$src/Cargo.toml" --no-default-features \
      -p letibot-harnessd --bin harnessd >&2
    cargo build --release --manifest-path "$src/Cargo.toml" --no-default-features \
      -p letibot-tui --bin letibot-tui -p letibot --bin letibot-multi -p letibot-bridge --bin letibot-mcp \
      -p letibot-acp --bin letibot-acp -p letibot-secret --bin letibot-askpass --bin letibot-secret >&2
    out="$src/target/release"
    for want in $BINARIES; do
      is_launcher "$want" && continue
      [ -x "$out/$want" ] || die "the build produced no $out/$want"
    done
    # Nothing to carry: no binary of this build links a llama library.
    printf '%s' "$out"
    return 0
  fi
  [ -f "$llama_dir/include/llama.h" ] ||
    die "no include/llama.h under LETIBOT_LLAMA_DIR=$llama_dir"
  [ -f "$llama_lib/$libllama" ] ||
    die "no $libllama under LETIBOT_LLAMA_LIB=$llama_lib"

  warn "Building letibot from $src — this takes a few minutes..."
  # `letibot-harnessd/local` and `letibot/local` rather than a bare `local`, so the flag is
  # accepted whatever else `-p` selects.
  cargo build --release --manifest-path "$src/Cargo.toml" \
    --features letibot-harnessd/local,letibot/local \
    --bin harnessd --bin letibot-tui --bin letibot-multi --bin letibot-mcp --bin letibot-acp \
    --bin letibot-askpass --bin letibot-secret >&2
  out="$src/target/release"
  for want in $BINARIES; do
    is_launcher "$want" && continue
    [ -x "$out/$want" ] || die "the build produced no $out/$want"
  done
  printf '%s' "$out"
}

# **The Claude Code plugin's lines, in ONE place.** `--help` prints them before anything is
# installed and `main`'s closing block prints them once the bridge has landed (TODO.md R117,
# `claude-plugin/`), so a person is never told two different ways to install it. Tests read the
# install line from `--help`'s output rather than restating it.
plugin_lines() {
  say "Then, in Claude Code, install the leticode plugin -- one line:"
  say "  /plugin install leticode --marketplace deadtrickster/letibot"
  say ""
  say "Custom channels are not on Claude Code's allowlist yet, so a session that should"
  say "receive the bridge's channel events still starts like this, interactively:"
  say "  claude --dangerously-load-development-channels plugin:leticode@leticode"
  say "Without the flag the MCP tools and the room waiter work and the channel does not."
  say "A server registered by hand with \`claude mcp add\` is \`server:leticode\` instead."
}

usage() {
  cat <<'USAGE'
letibot: the daemon, the head and the Claude Code bridge, into LETIBOT_INSTALL_DIR
         (default ~/.local/bin)

  sh install.sh           install
  sh install.sh --plan    say what this machine would install, and change nothing
  sh install.sh --help    this

What it installs: harnessd letibot-tui letibot-multi letibot leticode letibot-mcp letibot-acp,
letibot-askpass (what `sudo` calls: its own small build, or letibot-multi under that name). It installs no model: the head asks
for one on the first message.

**The default install is CLOUD-ONLY**: the daemon links no llama.cpp and serves a provider. A
LOCAL model is opt-in with LETIBOT_LOCAL=1, which installs the release asset carrying llama.cpp's
four libraries, or with LETIBOT_LLAMA_DIR/LETIBOT_LLAMA_LIB for a source build. A cloud install
removes those four from LETIBOT_INSTALL_DIR if an older local install left them there.

Environment:
  LETIBOT_INSTALL_DIR   where everything goes   (default: ~/.local/bin)
  LETIBOT_VERSION       tag or branch           (default: the default branch)
  LETIBOT_FROM_SOURCE   set to anything to skip the download and build instead
  LETIBOT_LOCAL         set to anything for a LOCAL install (llama.cpp, local models)
  LETIBOT_LLAMA_DIR     a llama.cpp checkout    (a local source build: required)
  LETIBOT_LLAMA_LIB     its lib directory       (a local source build: required)
USAGE
  say ""
  plugin_lines
}

# **What `--plan` prints: one of the four `install_plan` answers, in a sentence.** A dry run means
# dry: nothing is downloaded, built or copied, so a person can see what this machine would get.
plan_lines() {
  plan=$(install_plan)
  case "$plan" in
    prebuilt) say "prebuilt: the cloud asset, $(asset_name "$(asset_triple)" "$plan"), no llama.cpp" ;;
    prebuilt-local) say "prebuilt: the LOCAL asset, $(asset_name "$(asset_triple)" "$plan"), llama.cpp included" ;;
    cloud) say "source: a CLOUD-ONLY build, no llama.cpp needed" ;;
    local)
      # A local SOURCE build with no llama.cpp is a plan that refuses, and the dry run says so
      # rather than describing a build this run cannot make.
      if [ -z "${LETIBOT_LLAMA_DIR:-}" ] || [ -z "${LETIBOT_LLAMA_LIB:-}" ]; then
        say "source: a LOCAL build is requested, and it would be REFUSED: no llama.cpp named"
        say "  (set both LETIBOT_LLAMA_DIR and LETIBOT_LLAMA_LIB, or drop LETIBOT_LOCAL)"
      else
        say "source: a LOCAL build against LETIBOT_LLAMA_DIR/LETIBOT_LLAMA_LIB"
      fi
      ;;
  esac
}

main() {
  # **Before the banner, before the download, before a single file is copied** - and before
  # the host check, so a box whose libraries are missing can still read what this does.
  case "${1:-}" in
    --help | -h)
      usage
      exit 0
      ;;
    --plan)
      plan_lines
      exit 0
      ;;
    '') ;;
    *)
      warn "letibot: unknown argument: $1"
      usage >&2
      exit 2
      ;;
  esac
  # The plan is decided ONCE: `require_host_runtime` checks for the libraries this run installs,
  # `try_prebuilt` asks for the asset that matches it, and the banner says which it is.
  PLAN=$(install_plan)
  # **Before the banner, before the download, before a single file is copied.**
  # A box that cannot run the binaries should learn that in the first second,
  # not after 16 MB and six files it will have to remove.
  require_host_runtime "$PLAN"

  say "letibot installs into: $INSTALL_DIR"
  say "  $BINARIES"
  if plan_installs_llama "$PLAN"; then
    say "  $LIBRARIES  (the tokenizer and llama.cpp's compute layer)"
  else
    say "  (no llama.cpp libraries: a cloud-only build)"
  fi
  say ""

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT INT TERM

  # Where the built (or downloaded) files are.
  from=""
  # Where the four libraries are, when the source came from a build rather than
  # from an asset — a build leaves them in the llama.cpp tree, not beside the
  # binaries.
  libs_from=""
  # A launcher is a repository script, so a source install takes it from the checkout's
  # `scripts/`; `put_file` refuses anything else under a launcher's name.
  launcher_from=""

  if src=$(local_checkout); then
    from=$(build_from_source "$src")
    libs_from="${LETIBOT_LLAMA_LIB:-}"
    launcher_from="$src/scripts"
  else
    if [ -z "${LETIBOT_FROM_SOURCE:-}" ]; then
      from=$(try_prebuilt "$tmp") || from=""
    fi
    if [ -z "$from" ]; then
      # **Name `curl` FIRST, because it is the absence that actually explains
      # this.** MEASURED on a minimal box (no curl, no wget, no git, no tar),
      # where the message used to be "no git found: needed to fetch the source".
      # That is true and misleading: the asset path returns quietly when curl
      # is missing, so by the time control reaches here the user is being told
      # to install git — the tool they cannot fetch either — while the one tool
      # whose absence turned a one-step install into a source build is unnamed.
      #
      # `wget` is not a substitute and this says so, because it is the first
      # thing a person on a minimal image tries.
      need curl || die "no curl found, and there is no prebuilt install without it.
  curl downloads the release asset; wget is not a substitute.
    Debian/Ubuntu   apt-get install -y curl
    Alpine          apk add curl
    Fedora/RHEL     dnf install curl
  Or build from source, which needs git, Rust, a C compiler AND a built
  llama.cpp checkout — more, not less. See the README's Install section."
      need git || die "no git found: needed to fetch the source (or run this from a checkout)"
      warn "Fetching $REPO..."
      if [ -n "$VERSION" ]; then
        git clone --depth 1 --branch "$VERSION" "https://github.com/$REPO.git" "$tmp/letibot" >&2
      else
        git clone --depth 1 "https://github.com/$REPO.git" "$tmp/letibot" >&2
      fi
      from=$(build_from_source "$tmp/letibot")
      libs_from="${LETIBOT_LLAMA_LIB:-}"
      launcher_from="$tmp/letibot/scripts"
    fi
  fi

  mkdir -p "$INSTALL_DIR" || die "cannot create $INSTALL_DIR"
  # **`letibot` may be absent, and that is a RELEASE being old rather than an
  # archive being broken.** The launcher joined the archive after `v0.1.1` was
  # published, and `releases/latest` is whatever it is — so a user installing today
  # from that release gets everything except this file. Installing the rest and
  # saying so is the honest answer; refusing the whole install would leave them
  # with nothing and no way to get it.
  #
  # Every OTHER name is required, because those are the files `harnessd` needs.
  #
  # **`letibot-mcp` and `letibot-acp` are the exceptions besides the launchers**, for the same
  # reason and one more: a published archive predates them, and each is a SECOND install a box
  # could well skip - the bridge for Claude Code, the adapter for an editor that speaks ACP.
  have_launcher=1
  have_bridge=0
  for want in $BINARIES; do
    src_file="$from/$want"
    if is_launcher "$want"; then
      # The checkout's copy wins in a source install; the archive is the only source otherwise.
      if [ -n "$launcher_from" ] && [ -f "$launcher_from/$want" ]; then
        src_file="$launcher_from/$want"
      fi
      if [ ! -f "$src_file" ]; then
        if [ "$want" = letibot ]; then
          have_launcher=0
        else
          say "  (this release carries no $want; letibot is the same program, seated otherwise)"
        fi
        continue
      fi
    else
      if [ "$want" = letibot-mcp ] && [ ! -f "$src_file" ]; then
        say "  (this release carries no $want, so the Claude Code plugin cannot run yet)"
        continue
      fi
      # The same for the ACP adapter: a client launches it by PATH, so an archive that
      # predates it installs everything else and says what is missing.
      if [ "$want" = letibot-acp ] && [ ! -f "$src_file" ]; then
        say "  (this release carries no $want, so Zed and Neovim cannot start it yet)"
        continue
      fi
      # An archive from before the rename carries no multicall: its own `letibot-askpass` is
      # installed instead, and the verbs the launcher hands on are missing until an upgrade.
      if [ "$want" = letibot-multi ] && [ ! -f "$src_file" ]; then
        say "  (this release carries no $want, so the launcher's verbs - stats, rooms, migrate - cannot run)"
        if [ -f "$from/letibot-askpass" ] && ! is_script "$from/letibot-askpass"; then
          put_file "$from/letibot-askpass" letibot-askpass
        fi
        continue
      fi
      [ -f "$src_file" ] || die "$src_file is missing"
    fi
    put_file "$src_file" "$want"
    # Not `[ ... ] && have_bridge=1`: under `set -e` a false test ends the AND-list and the
    # script with it.
    if [ "$want" = letibot-mcp ]; then
      have_bridge=1
    fi
  done
  role_copies "$from"
  # **What an install that carries no llama does with the four files an older one left.** They sit
  # beside the binaries, which is where the loader's `$ORIGIN` looks, so a stale `libllama.so.0`
  # beside a daemon that links none is a directory claiming this box runs a local model about a
  # build that cannot. Only these four names are removed, and only from $INSTALL_DIR.
  stale=""
  if plan_installs_llama "$PLAN"; then
    for so in $LIBRARIES; do
      src_so="$from/$so"
      [ -f "$src_so" ] || src_so="${libs_from:-$from}/$so"
      [ -f "$src_so" ] || die "cannot find $so to install: harnessd links it and will not start without it"
      cp -L "$src_so" "$INSTALL_DIR/$so" || die "cannot write $INSTALL_DIR/$so"
      chmod 644 "$INSTALL_DIR/$so"
    done
  else
    for so in $LIBRARIES; do
      [ -e "$INSTALL_DIR/$so" ] || continue
      rm -f "$INSTALL_DIR/$so" || die "cannot remove $INSTALL_DIR/$so"
      stale="$stale $so"
    done
  fi
  if [ -n "$stale" ]; then
    say "  - removed the llama libraries an older local install left here:$stale"
    say "    (this build links none; LETIBOT_LOCAL=1 puts them back)"
  fi
  # **A Mac's own llama.cpp is usually a Metal build**, and its libllama then also names
  # libggml-metal and libggml-blas. The release asset is CPU-only and has none, but a
  # source install links whatever LETIBOT_LLAMA_LIB holds — so on macOS every further
  # `@rpath/` library the installed ones name is copied too, from the same place, and a
  # name that is nowhere is refused here rather than at the daemon's first exec.
  # A cloud install has none of the four, so there is nothing to walk.
  if [ "$HOST_OS" = Darwin ] && plan_installs_llama "$PLAN"; then
    for so in $LIBRARIES; do
      for dep in $(otool -L "$INSTALL_DIR/$so" | sed -n 's|^[[:space:]]*@rpath/\([^ ]*\) .*|\1|p'); do
        [ -f "$INSTALL_DIR/$dep" ] && continue
        src_so="$from/$dep"
        [ -f "$src_so" ] || src_so="${libs_from:-$from}/$dep"
        [ -f "$src_so" ] || die "cannot find $dep, which $so links: harnessd will not start without it"
        cp -L "$src_so" "$INSTALL_DIR/$dep" || die "cannot write $INSTALL_DIR/$dep"
        chmod 644 "$INSTALL_DIR/$dep"
        say "  + $dep  (linked by this llama.cpp build)"
      done
    done
  fi

  # **Say the version rather than assuming.** A binary that cannot run is a
  # failure this script would otherwise report as success — and this is also the
  # first real proof that the libraries landed, because a daemon whose
  # `libllama.so.0` is missing dies at exec with `cannot open shared object file`
  # before it can print anything.
  # `2>&1` and a message that reads the loader's own words: the old one blamed
  # "its libraries are $LIBRARIES, beside it", which are present — the failure it
  # was printing is almost always a HOST library the pre-flight above could not
  # see. The loader names it exactly, so this quotes the loader.
  got=$("$INSTALL_DIR/harnessd" --version 2>&1) || die "installed $INSTALL_DIR/harnessd, but it does not run.
  $got

  If that names a library, it is the loader's own word for what is missing. The four
  llama libraries are beside the binary on a local install; libstdc++, libgomp and
  libsqlite3 come from the host and are listed at the top of this script."
  tui=$("$INSTALL_DIR/letibot-tui" --version 2>&1) || die "installed letibot-tui, but it does not run.
  $tui"
  # The multicall links llama through harnessd, so `--version` proves `$ORIGIN` resolved.
  if [ -f "$INSTALL_DIR/letibot-multi" ]; then
    mc=$("$INSTALL_DIR/letibot-multi" --version 2>&1) || die "installed letibot-multi, but it does not run.
  $mc"
  fi
  # Skipped when the launcher is absent, because an older release does not carry it.
  if [ "$have_launcher" = 1 ]; then
    # `--help`: the launcher is a script with no `--version`, and `--help` needs no daemon.
    lch=$("$INSTALL_DIR/letibot" --help 2>&1) || die "installed $INSTALL_DIR/letibot, but it does not run.
  $lch"
    case "$lch" in
      *letibot*) ;;
      *) die "installed $INSTALL_DIR/letibot, and it ran, but said something unexpected:
  $lch" ;;
    esac
  fi
  say ""
  say "$got"
  say "$tui"
  say "  ->  $INSTALL_DIR"

  case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *)
      say ""
      say "That directory is not on your PATH. Add it with:"
      say "  export PATH=\"$INSTALL_DIR:\$PATH\""
      ;;
  esac

  say ""
  # **What is installed is a harness and a head, NOT a working chat.** Both need a
  # model behind them, and saying so here is the difference between a user who
  # knows what the next step is and one who types `letibot` and reads a connection
  # error. The operator measured the same gap from the other side on
  # `debian:stable-slim`: the install lands, and the first thing that stops you is
  # a model rather than a package.
  #
  # **But the next step is `letibot`, not a flag.** This used to send a bare box to
  # llama-server or `--provider`, and the launcher refused without one; the operator,
  # 2026-10-18: *"idk why i even have to do --provider. horrible ux - we already have
  # models chooser and keys asker"*. The head asks now, on the first message, and saves
  # the answer — so the advice is to run it, with the local server as the other door.
  if plan_installs_llama "$PLAN"; then
    say "What you have now: a daemon, a head, and the libraries they link — not a"
    say "MODEL. On the first message letibot asks for one: a cloud model, whose key it"
    say "asks for once and saves, or a local llama-server you give a home in"
    # shellcheck disable=SC2088 # a path printed for a person to read, not expanded
    say "~/.config/letibot/providers.toml ([model.\"local.NAME\"] with its url)."
    say ""
  else
    # The cloud-only build: the next step is a key, and the head asks for it.
    say "What you have now: a daemon and a head for CLOUD models. On the first"
    say "message letibot asks which model, and for its key once (saved, mode 600,"
    say "in ~/.config/letibot/providers.toml as this box's default)."
    say "This build links no llama.cpp, so a local llama-server needs LETIBOT_LOCAL=1:"
    say "  LETIBOT_LOCAL=1 sh install.sh"
    say ""
  fi
  if [ "$have_launcher" = 1 ]; then
    say "Then run:  letibot"
  else
    # The closing line must name something that IS there. An archive built
    # before the launcher joined it installs everything else, and telling the
    # user to run a command this release does not carry is the exact defect
    # this branch exists to stop repeating.
    say "This release predates the \`letibot\` launcher, so it was not installed."
    say "Run the head directly for now, or install a release that has it:"
    say "  $INSTALL_DIR/letibot-tui"
  fi
  say ""
  # **From a checkout, this install moves the plugin too.** Claude Code keys its copy of a plugin
  # by the manifest version and refuses to refresh a copy at the version it already holds, so a
  # pane fix reached no box until someone ran the two `claude plugin` commands by hand (TODO.md
  # R413). An install is where that step belongs. A downloaded archive carries no `claude-plugin/`,
  # so there the printed line below is all there is to go on.
  if [ "$have_bridge" = 1 ]; then
    tree=$(local_checkout) || tree=""
    if [ -n "$tree" ] && [ -d "$tree/claude-plugin" ] &&
      [ -f "$tree/scripts/claude-plugin-sync.sh" ]; then
      sh "$tree/scripts/claude-plugin-sync.sh" ||
        die "the leticode plugin on this box is not this checkout's copy - see the lines above."
    fi
  fi
  # **The Claude Code plugin, which this script cannot install.** Claude Code installs its
  # own plugins, so the honest next step is its own command plus the flag the channel still
  # needs. Both lines are printed by `--help` too, and `tests/claude-plugin.sh` reads them
  # from there rather than restating them.
  if [ "$have_bridge" = 1 ]; then
    plugin_lines
  else
    say "This release predates \`letibot-mcp\`, the Claude Code bridge, so it was not"
    say "installed and the \`leticode\` plugin cannot run yet. A newer release has it:"
    say "  ${LETIBOT_VERSION:-https://github.com/$REPO/releases/latest}"
  fi
}

main "$@"
