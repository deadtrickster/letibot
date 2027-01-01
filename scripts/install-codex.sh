#!/usr/bin/env bash
# Install the pinned Codex CLI from the github.com/openai/codex releases: one prebuilt
# musl binary into ~/.local/bin, its sha256 pinned below. No npm, no build.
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

# The release asset's digest as GitHub serves it, per target triple. A triple missing
# here is refused rather than downloaded unverified.
digest_for() {
  case $1 in
    x86_64-unknown-linux-musl) echo "5e71d014a798f154f0bf569f7b3b580b6506ddc3981fadbe8c7947c9bb8ea008" ;;
    aarch64-unknown-linux-musl) echo "4ed8e88d543f90fb5d695303f739f3ec50a515cf1d8cf04f6c24e3d5c9b7409c" ;;
    *) return 1 ;;
  esac
}

triple=$(uname -s)-$(uname -m)
case $triple in
  Linux-x86_64) triple="x86_64-unknown-linux-musl" ;;
  Linux-aarch64) triple="aarch64-unknown-linux-musl" ;;
esac

want_digest=$(digest_for "$triple") || {
  echo "install-codex: no pinned ${VERSION} asset for ${triple}; add its digest to digest_for" >&2
  exit 2
}

dest_dir="${HOME}/.local/bin"
dest="${dest_dir}/codex"
force="${1:-}"

# Already the pinned release: say so and leave the file alone. An older or newer codex
# is replaced, because the protocol shapes this build speaks were probed on VERSION.
if [ -x "$dest" ] && [ "$force" != "--force" ]; then
  have=$("$dest" --version 2>/dev/null || true)
  if [ "$have" = "codex-cli ${VERSION}" ]; then
    echo "codex ${VERSION} already installed at ${dest}"
    exit 0
  fi
  echo "replacing ${have:-an unreadable codex} at ${dest} with ${VERSION}"
fi

asset="codex-${triple}.tar.gz"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "fetching ${asset} (${VERSION}, pinned sha256)"
curl -fL --retry 3 --max-time 900 -o "${tmp}/${asset}" "${BASE_URL}/${asset}"

# The pin is the digest itself, not a sidecar file: a wrong byte anywhere ends here.
printf '%s  %s\n' "$want_digest" "${tmp}/${asset}" | sha256sum -c -

tar xzf "${tmp}/${asset}" -C "$tmp"
# The tarball holds one file, named for the triple. It lands beside the tarball itself,
# so only a plain file that is not an archive counts.
extracted=""
for f in "$tmp"/*; do
  [ -f "$f" ] || continue
  case $(basename "$f") in
    codex-*.tar.gz | codex-*.zst) continue ;;
    codex-*) extracted=$f ;;
  esac
done
[ -n "$extracted" ] || {
  echo "install-codex: the asset held no codex binary" >&2
  exit 1
}

mkdir -p "$dest_dir"
install -m 0755 "$extracted" "$dest"

got=$("$dest" --version 2>/dev/null || true)
if [ "$got" != "codex-cli ${VERSION}" ]; then
  echo "install-codex: ${dest} answers ${got:-nothing}, expected codex-cli ${VERSION}" >&2
  exit 1
fi
echo "installed ${dest} (${got})"
echo "login is the operator's step: ${dest} login --device-auth"
