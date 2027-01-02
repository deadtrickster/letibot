#!/bin/sh
# Installs letibot: the daemon, the head, the launchers and the Claude Code bridge, into
# LETIBOT_INSTALL_DIR (default ~/.local/bin). The default install is cloud-only and links no
# llama.cpp. `--help` lists what lands and the variables this reads; `--plan` changes nothing.
set -eu

REPO="deadtrickster/letibot"

INSTALL_DIR="${LETIBOT_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${LETIBOT_VERSION:-}"

# What the archive carries. `scripts/check-dist-names.sh` holds this list, the packaging script and
# the release workflow to each other. `letibot` and `leticode` are repository scripts, shipped in
# the same archive so launcher and binaries come from one ref; `letibot-mcp` is optional below.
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
# What a LOCAL linux install carries; a cloud one carries none. `scripts/check-dist-names.sh`,
# `scripts/make-dist.sh` and the release workflow read this line to keep the names equal. On macOS
# the same four in Mach-O spelling, CPU-only: the daemon tokenises and runs no model.
LIBRARIES_DARWIN="libllama.0.dylib libggml.0.dylib libggml-cpu.0.dylib libggml-base.0.dylib"
# The suffix a local install asks for; the default is the cloud asset. The installer is served from
# `main` and the asset comes from a tag, so `scripts/check-dist-names.sh` holds this suffix to the
# one `scripts/make-dist.sh` writes.
ASSET_SUFFIX_LOCAL="-local"
HOST_OS=$(uname -s)
if [ "$HOST_OS" = Darwin ]; then
  LIBRARIES=$LIBRARIES_DARWIN
fi

# libstdc++, libgomp and libsqlite3: linked by the archive's libraries but not shipped, and a
# minimal container has none. Without this check the install reports success and `harnessd` dies at
# exec naming no library. Named, not bundled: a shipped libstdc++ must match the host's libc.
HOST_LIBS="libstdc++.so.6 libgomp.so.1 libsqlite3.so.0"
# A cloud-only build links no llama.cpp, so of those three only SQLite remains:
# harnessd links it for the store.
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

# Is this a glibc system? The binaries name `libc.so.6` and `ld-linux-<arch>.so.2`; musl loads
# `ld-musl-<arch>.so.1`, so no glibc loader means the assets cannot run here whatever else is
# there. Oldest glibc the published binaries run on: the release builds on ubuntu-22.04.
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

# Can this machine's loader find $1? 0 yes, 1 no. No third "could not tell": a check that
# fails when it cannot check refuses boxes that are fine, which is worse than the mystery it
# replaces. The run at the end is the backstop, and it names the library the loader wanted.
host_has_lib() {
  if need ldconfig; then
    # Matched in the shell rather than piped through `grep -q`, which exits on the first match and
    # SIGPIPEs the writer, so `pipefail` would report the writer's 141 as the answer. Same shape as
    # `socket_is_listening` in `scripts/letibot`.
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

# Refuse before anything is downloaded or copied, and for what THIS run installs: the cloud plans
# need a glibc loader plus HOST_LIBS_CLOUD, the local ones HOST_LIBS, and a source build skips the
# glibc check because its binaries are built here, against whatever libc this is.
require_host_runtime() {
  plan="$1"
  # macOS needs nothing from this list: everything linked outside the archive is part of the OS, so
  # there is no glibc to find and no package to name. What a Mac can lack is the Command Line Tools,
  # and only the launcher feels it: it writes its daemon record with python3, which comes with them.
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

# What this run will install, decided the way `main` decides it, before anything is fetched: a
# checkout, LETIBOT_FROM_SOURCE or a platform with no asset builds from source, anything else
# downloads, and either half is `local` when a local model is asked for (`local_requested`).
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

# A checkout to build from, or nothing: the directory holding this script, if it holds letibot's
# own workspace Cargo.toml. The workspace test is what keeps a stray `Cargo.toml` from passing for
# the project: piped into `sh`, `$0` is `sh` and the directory is the caller's.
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

# The published asset this plan downloads. The cloud name is what the default install asks for;
# `-local` carries the four libraries.
asset_name() { # asset_name TRIPLE PLAN
  if plan_installs_llama "$2"; then
    printf '%s' "letibot-$1$ASSET_SUFFIX_LOCAL.tar.gz"
  else
    printf '%s' "letibot-$1.tar.gz"
  fi
}

# The prebuilt release asset for this platform, extracted, or nothing. Non-zero is a normal
# outcome: a platform with no published asset falls through to the source build, and so does a
# `-local` asset a release does not carry, which the source path then refuses for its llama.cpp.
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
  # `-q` first, and not cosmetic: curl reads ~/.curlrc, so one `insecure` line there turns
  # certificate verification off for every curl this user runs, and downloading a binary to exec is
  # not the place to inherit a debugging shortcut. `--proto` keeps both hops on HTTPS.
  curl -q -fsSL --proto '=https' --proto-redir '=https' -o "$tmp/$name" "$url" 2>/dev/null || return 1
  mkdir -p "$tmp/unpacked" || return 1
  tar -xzf "$tmp/$name" -C "$tmp/unpacked" 2>/dev/null || return 1
  [ -x "$tmp/unpacked/harnessd" ] || return 1
  launchers_from_the_tag "$tmp/unpacked"
  printf '%s' "$tmp/unpacked"
}

# A launcher the archive does not carry is fetched from the repository at the release's own tag: the
# script and the binaries then come from one ref. `releases/latest` is resolved to its tag first,
# because `main`'s copy could expect a flag that release's binaries do not have. Best effort.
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

# A rebuilt binary is a different app to macOS: a linker-signed cdhash is the requirement, so
# the Local Network permission is never re-granted. Re-sign with the identity of the binary this
# replaces. This body is `scripts/install-gate-build.sh`'s byte for byte (tests/install.sh).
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
  # No llama.cpp named is a CLOUD-ONLY build, not a refusal: llama.cpp is only the tokenizer a
  # local model needs; provider turns keep their ledger in the byte vocabulary and link no llama
  # (harnessd's `local` feature, off by default). Rust plus a provider key installs and runs.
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

# The Claude Code plugin's lines in ONE place: `--help` prints them before anything installs and
# `main`'s closing block after the bridge lands, so a person is never told two different
# ways to install it. Tests read the install line from `--help` rather than restating it.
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
      # Name `curl` first: it is the absence that explains this. The asset path returns quietly
      # without it, so the old "no git found" message sent a person to install a tool they also
      # cannot fetch, and `wget` is not a substitute (the first thing a minimal image tries).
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
  # `letibot` may be absent because the RELEASE is old, not the archive broken: the launcher
  # joined after v0.1.1 and `releases/latest` is whatever it is, so install the rest and say so.
  # `letibot-mcp` and `letibot-acp` are optional too; every other name harnessd needs is required.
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
  # An install that carries no llama removes the four libraries an older local install left beside
  # the binaries: that is where the loader's `$ORIGIN` looks, and a stale `libllama.so.0` claims a
  # local model for a build that cannot run one. Only these four names, only in $INSTALL_DIR.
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
  # A Mac's llama.cpp is usually a Metal build, so its libllama also names libggml-metal and
  # libggml-blas. On macOS every further `@rpath/` library the installed ones name is copied from
  # the same place, and a name that is nowhere is refused here rather than at the first exec.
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

  # Print the version rather than assume the install worked: a binary that cannot run is a failure
  # this script would otherwise report as success, and it is the first proof the libraries landed.
  # The loader's words are quoted: it names exactly what is missing, usually a HOST library.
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
  # What is installed is a harness and a head, not a working chat: both need a model. The next
  # step is `letibot` itself, not a flag: the head asks which model on the first message and
  # saves the answer. A local llama-server is the other door (LETIBOT_LOCAL=1 at install).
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
    # The closing line must name something that IS there: an archive predating the launcher
    # installs everything else, so telling the user to run `letibot` would be a lie.
    say "This release predates the \`letibot\` launcher, so it was not installed."
    say "Run the head directly for now, or install a release that has it:"
    say "  $INSTALL_DIR/letibot-tui"
  fi
  say ""
  # From a checkout, this install moves the plugin too: Claude Code keys its copy by the manifest
  # version and refuses to refresh a copy at the version it already holds, so a pane fix reached no
  # box until someone ran the two `claude plugin` commands by hand. An archive has none.
  if [ "$have_bridge" = 1 ]; then
    tree=$(local_checkout) || tree=""
    if [ -n "$tree" ] && [ -d "$tree/claude-plugin" ] &&
      [ -f "$tree/scripts/claude-plugin-sync.sh" ]; then
      sh "$tree/scripts/claude-plugin-sync.sh" ||
        die "the leticode plugin on this box is not this checkout's copy - see the lines above."
    fi
  fi
  # The Claude Code plugin is not this script's to install: Claude Code installs its own, so the
  # next step is its command plus the flag the channel still needs. `tests/claude-plugin.sh` reads
  # both lines from `--help` rather than restating them.
  if [ "$have_bridge" = 1 ]; then
    plugin_lines
  else
    say "This release predates \`letibot-mcp\`, the Claude Code bridge, so it was not"
    say "installed and the \`leticode\` plugin cannot run yet. A newer release has it:"
    say "  ${LETIBOT_VERSION:-https://github.com/$REPO/releases/latest}"
  fi
}

main "$@"
