#!/usr/bin/env bash
# Install the pinned Codex CLI and the companion binaries its app-server needs beside it,
# from the github.com/openai/codex releases: one prebuilt musl binary per asset into
# ~/.local/bin, each with its sha256 pinned below. No npm, no build.
#
# Nothing here touches ~/.codex. The operator's ChatGPT Pro login is his own step:
#   codex login --device-auth
# letibot never reads or prints ~/.codex/auth.json.
#
# usage: scripts/install-codex.sh [--force]
set -euo pipefail

# The release this build of letibot is wired against (protocol shapes were probed on it).
VERSION="0.180.0"
TAG="rust-v${VERSION}"
BASE_URL="https://github.com/openai/codex/releases/download/${TAG}"

# The release asset's digest as GitHub serves it, per asset and target triple. A pair missing
# here is refused rather than downloaded unverified.
digest_for() {
  case "$1:$2" in
    codex:x86_64-unknown-linux-musl) echo "5e71d014a798f154f0bf569f7b3b580b6506ddc3981fadbe8c7947c9bb8ea008" ;;
    codex:aarch64-unknown-linux-musl) echo "4ed8e88d543f90fb5d695303f739f3ec50a515cf1d8cf04f6c24e3d5c9b7409c" ;;
    codex-code-mode-host:x86_64-unknown-linux-musl) echo "2de8c46ca180946201e04e0ccbdadc595c859b95a4530310ae07b9e6a9636c98" ;;
    codex-code-mode-host:aarch64-unknown-linux-musl) echo "e8bf862489d767f387807ddfd3b1c2c5fd51ecfba38d9fc432a35c83b92590e8" ;;
    codex-exec-server:x86_64-unknown-linux-musl) echo "dc8de0927af39185520bdbdba8c30854dc33ba1c609da7708d6ac2b91f7deab8" ;;
    codex-exec-server:aarch64-unknown-linux-musl) echo "31fc00bae5fbf2b33fc518b435374ac5fc2be8ee96d41f251813f62fe238b857" ;;
    codex-responses-api-proxy:x86_64-unknown-linux-musl) echo "8116ffe5e72772048c4f884aebc3ad1a9e207bea2f82cc16ab1745ef4e68d0a3" ;;
    codex-responses-api-proxy:aarch64-unknown-linux-musl) echo "05f1361aa22b3c8852f3dacbb92881afda6de7b9773ac57dba3b8dfeddbe7f63" ;;
    bwrap:x86_64-unknown-linux-musl) echo "505798bc98cc19272b7b6cac10d298d16ca21f642514cb6fbfbdfd0f18b9e5a8" ;;
    bwrap:aarch64-unknown-linux-musl) echo "0073979f7e22ab2bb449634f522b5391c0be719f88d0948cdc6c14c309f0230c" ;;
    *) return 1 ;;
  esac
}

triple=$(uname -s)-$(uname -m)
case $triple in
  Linux-x86_64) triple="x86_64-unknown-linux-musl" ;;
  Linux-aarch64) triple="aarch64-unknown-linux-musl" ;;
esac

dest_dir="${HOME}/.local/bin"
dest="${dest_dir}/codex"
force="${1:-}"

# Every companion the release ships for the triple, installed beside `codex`: the app-server
# looks for the code-mode host and the exec server in its own directory, and for a bundled
# bubblewrap under `codex-resources/` next to it.
COMPANIONS="codex-code-mode-host codex-exec-server codex-responses-api-proxy"
bwrap_dest="${dest_dir}/codex-resources/bwrap"

# Already the pinned release: leave the file alone. An older or newer codex is replaced,
# because the protocol shapes this build speaks were probed on VERSION.
need_codex=1
if [ -x "$dest" ] && [ "$force" != "--force" ]; then
  have=$("$dest" --version 2>/dev/null || true)
  if [ "$have" = "codex-cli ${VERSION}" ]; then
    need_codex=0
  else
    echo "replacing ${have:-an unreadable codex} at ${dest} with ${VERSION}"
  fi
fi

# A replacement of codex reinstalls every companion with it; otherwise only the missing ones
# are fetched, so a box that already has codex gains its companions without another download.
need_companions=""
for name in $COMPANIONS; do
  if [ "$need_codex" = 1 ] || [ "$force" = "--force" ] || [ ! -x "${dest_dir}/${name}" ]; then
    need_companions="${need_companions} ${name}"
  fi
done
need_bwrap=0
if [ "$need_codex" = 1 ] || [ "$force" = "--force" ] || [ ! -x "$bwrap_dest" ]; then
  need_bwrap=1
fi
if [ "$need_codex" = 0 ] && [ -z "$need_companions" ] && [ "$need_bwrap" = 0 ]; then
  echo "codex ${VERSION} and its companions already installed in ${dest_dir}"
  exit 0
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# One release asset, verified against its pinned digest before anything is extracted.
fetch_asset() {
  local name=$1 digest=$2 dir=$3
  local asset="${name}-${triple}.tar.gz"
  local member="${name}-${triple}"
  mkdir -p "$dir"
  echo "fetching ${asset} (${VERSION}, pinned sha256)"
  curl -fL --retry 3 --max-time 900 -o "${dir}/${asset}" "${BASE_URL}/${asset}"
  # The pin is the digest itself, not a sidecar file: a wrong byte anywhere ends here.
  printf '%s  %s\n' "$digest" "${dir}/${asset}" | sha256sum -c -
  tar xzf "${dir}/${asset}" -C "$dir"
  [ -f "${dir}/${member}" ] || {
    echo "install-codex: ${asset} held no ${member}" >&2
    exit 1
  }
}

if [ "$need_codex" = 1 ]; then
  digest=$(digest_for codex "$triple") || {
    echo "install-codex: no pinned ${VERSION} asset for codex on ${triple}; add its digest to digest_for" >&2
    exit 2
  }
  fetch_asset codex "$digest" "${tmp}/codex"
  mkdir -p "$dest_dir"
  install -m 0755 "${tmp}/codex/codex-${triple}" "$dest"
  got=$("$dest" --version 2>/dev/null || true)
  if [ "$got" != "codex-cli ${VERSION}" ]; then
    echo "install-codex: ${dest} answers ${got:-nothing}, expected codex-cli ${VERSION}" >&2
    exit 1
  fi
  echo "installed ${dest} (${got})"
fi

for name in $need_companions; do
  digest=$(digest_for "$name" "$triple") || {
    echo "install-codex: no pinned ${VERSION} asset for ${name} on ${triple}; add its digest to digest_for" >&2
    exit 2
  }
  fetch_asset "$name" "$digest" "${tmp}/${name}"
  mkdir -p "$dest_dir"
  install -m 0755 "${tmp}/${name}/${name}-${triple}" "${dest_dir}/${name}"
  echo "installed ${dest_dir}/${name}"
done

if [ "$need_bwrap" = 1 ]; then
  digest=$(digest_for bwrap "$triple") || {
    echo "install-codex: no pinned ${VERSION} asset for bwrap on ${triple}; add its digest to digest_for" >&2
    exit 2
  }
  fetch_asset bwrap "$digest" "${tmp}/bwrap"
  mkdir -p "${dest_dir}/codex-resources"
  install -m 0755 "${tmp}/bwrap/bwrap-${triple}" "$bwrap_dest"
  echo "installed ${bwrap_dest}"
fi

got=$("$dest" --version 2>/dev/null || true)
if [ "$got" != "codex-cli ${VERSION}" ]; then
  echo "install-codex: ${dest} answers ${got:-nothing}, expected codex-cli ${VERSION}" >&2
  exit 1
fi
echo "codex ${VERSION} is installed in ${dest_dir} with its companions"
echo "login is the operator's step: ${dest} login --device-auth"
