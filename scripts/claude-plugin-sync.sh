#!/bin/sh
# Make this box's Claude Code plugin be the repository's copy (TODO.md R413).
#
#     sh scripts/claude-plugin-sync.sh                 # update the installed plugin, then verify
#     sh scripts/claude-plugin-sync.sh --check         # verify only, run nothing
#     sh scripts/claude-plugin-sync.sh --write-version # put the content stamp in the manifest
#     sh scripts/claude-plugin-sync.sh --check-version # the guard: is the manifest's stamp current?
#
# **Why this exists.** Claude Code installs a plugin from a marketplace into
# `~/.claude/plugins/cache/<marketplace>/<plugin>/<version>/` and keys that copy by the manifest
# version alone. Measured on 2.1.335 with a directory marketplace: at the same version both
# `plugin install` and `plugin update` refuse to touch the cache ("already installed ... nothing to
# update"), and a cache at a HIGHER version is never replaced either. So a pane fix landed in the
# repo reached no box until someone ran the two commands by hand (R413: nothing since 2026-11-23).
#
# **What makes it refresh.** Only a version that differs moves the cache — measured in both
# directions, including a downgrade. So the manifest version carries a stamp of the plugin's own
# content (`0.7.2+<10 hex>`, semver build metadata, which Claude compares as text and turns into a
# fresh cache directory `0.7.2-<stamp>`). `--check-version`, which `tests/claude-plugin.sh` runs,
# is what makes forgetting to regenerate impossible rather than silent.
#
# **What the verify is.** A whole-tree content hash of `<repo>/claude-plugin` against the
# `installPath` recorded in `~/.claude/plugins/installed_plugins.json`. The two trees are byte
# copies of each other when the install worked, so an unequal hash is a stale copy, whatever the
# version said. It fails naming the path.
set -eu

prog=${0##*/}
say() { printf '%s\n' "$*"; }
warn() { printf '%s\n' "$*" >&2; }
die() {
  warn "$prog: $1"
  exit 1
}
need() { command -v "$1" >/dev/null 2>&1; }

mode=sync
repo=""
while [ $# -gt 0 ]; do
  case "$1" in
    --check) mode="check" ;;
    --stamp) mode="stamp" ;;
    --write-version) mode="write" ;;
    --check-version) mode="checkversion" ;;
    --repo)
      shift
      [ $# -gt 0 ] || die "--repo wants a directory"
      repo=$1
      ;;
    -h | --help)
      sed -n '2,12p' "$0"
      exit 0
      ;;
    *) die "unknown argument '$1' (--help lists the modes)" ;;
  esac
  shift
done

need python3 || die "python3 is needed to hash the plugin and read Claude's install records"

# The repository whose claude-plugin/ is the source of truth. `--repo` is what the gate passes:
# its worktree is not the checkout the box's marketplace is registered against.
# shellcheck disable=SC1007 # an empty CDPATH for this cd only, so it cannot print a path
if [ -z "$repo" ]; then
  repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P)
else
  # An absolute `--repo` is resolved too, not taken as given: both sides of the marketplace
  # comparison below go through `pwd -P`, and a checkout reached by a symlinked path is the same
  # repository as one reached by its real path. Comparing a resolved path to an unresolved one
  # refuses a box that is fine.
  repo=$(CDPATH= cd -- "$repo" 2>/dev/null && pwd -P) ||
    die "--repo $repo is not a directory I can read"
fi
[ -d "$repo/claude-plugin" ] || die "$repo has no claude-plugin/ directory, so there is no plugin here to install"

# The two names, read from the two manifests rather than restated.
names=$(
  python3 - "$repo" <<'PY'
import json, os, sys
root = sys.argv[1]
def get(p):
    with open(p, encoding="utf-8") as fh:
        return json.load(fh)
print(get(os.path.join(root, "claude-plugin", ".claude-plugin", "plugin.json")).get("name", ""))
print(get(os.path.join(root, ".claude-plugin", "marketplace.json")).get("name", ""))
PY
) || die "$repo's two manifests do not both parse"
plugin=$(printf '%s\n' "$names" | sed -n 1p)
market=$(printf '%s\n' "$names" | sed -n 2p)
[ -n "$plugin" ] && [ -n "$market" ] || die "the plugin or the marketplace is unnamed"

# One python program for every hash and every read of Claude's own records, so the stamp rule
# cannot be spelled two ways.
pylib=$(
  cat <<'PY'
import hashlib, json, os, re, sys

MANIFEST = os.path.join(".claude-plugin", "plugin.json")


def stamp(root):
    # Every regular file under the plugin, by relative path and content hash, plus the manifest
    # with its own version key dropped: the monitors, the channel and the server entry are
    # behaviour, so a change to them has to move the stamp too, or it never reaches a box.
    h = hashlib.sha256()
    paths = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if d not in (".git", "node_modules"))
        for name in filenames:
            p = os.path.join(dirpath, name)
            if not os.path.isfile(p):
                continue
            rel = os.path.relpath(p, root)
            if rel == MANIFEST:
                continue
            paths.append(rel)
    for rel in sorted(paths):
        with open(os.path.join(root, rel), "rb") as fh:
            h.update(rel.encode() + b"\0" + hashlib.sha256(fh.read()).hexdigest().encode() + b"\0")
    try:
        with open(os.path.join(root, MANIFEST), encoding="utf-8") as fh:
            doc = json.load(fh)
    except (OSError, ValueError):
        h.update(b"unreadable\0")
        return h.hexdigest()[:10]
    doc.pop("version", None)
    h.update(b"manifest\0" + json.dumps(doc, sort_keys=True).encode("utf-8") + b"\0")
    return h.hexdigest()[:10]


def manifest_version(root):
    with open(os.path.join(root, MANIFEST), encoding="utf-8") as fh:
        return json.load(fh).get("version", "")


def set_version(root, want):
    # Surgical: replace the one "version" line so a version bump stays a one-line diff in a
    # manifest whose key order and formatting are what they are.
    path = os.path.join(root, MANIFEST)
    with open(path, encoding="utf-8") as fh:
        text = fh.read()
    new, n = re.subn(r'("version"\s*:\s*")[^"]*(")', r"\g<1>" + want + r"\g<2>", text, count=1)
    if n != 1:
        raise SystemExit("no version line found in " + path)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(new)
    return want


def read_json(path):
    with open(path, encoding="utf-8") as fh:
        return json.load(fh)


def install_path(plugins_json, plugin_id):
    # The entry is a LIST (one per scope); the user scope is what a session loads.
    try:
        rows = read_json(plugins_json).get("plugins", {}).get(plugin_id, [])
    except (OSError, ValueError):
        return "", ""
    for row in rows:
        if row.get("scope") == "user":
            return row.get("installPath", ""), row.get("version", "")
    if rows:
        return rows[0].get("installPath", ""), rows[0].get("version", "")
    return "", ""


def market_source(marketplaces_json, name):
    try:
        row = read_json(marketplaces_json).get(name)
    except (OSError, ValueError):
        return ""
    if not row:
        return ""
    src = row.get("source", {})
    return src.get("path") or row.get("installLocation") or ""


mode, args = sys.argv[1], sys.argv[2:]
if mode == "stamp":
    print(stamp(args[0]))
elif mode == "version":
    print(manifest_version(args[0]))
elif mode == "setversion":
    print(set_version(args[0], args[1]))
elif mode == "installpath":
    print("\t".join(install_path(args[0], args[1])))
elif mode == "marketsource":
    print(market_source(args[0], args[1]))
else:
    raise SystemExit("unknown mode " + mode)
PY
)

py() { python3 -c "$pylib" "$@"; }

plugins_json=$HOME/.claude/plugins/installed_plugins.json
marketplaces_json=$HOME/.claude/plugins/known_marketplaces.json

# ---------------------------------------------------------------------------------------------
# The version and its stamp. `--check-version` is the guard `tests/claude-plugin.sh` runs: the
# stamp is derived from the files, so a landing that changed the plugin and not the version fails.
base=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' "$repo/Cargo.toml" | head -1)
want_stamp=$(py stamp "$repo/claude-plugin")
case "$mode" in
  stamp)
    say "$want_stamp"
    exit 0
    ;;
esac
want_version="$base+$want_stamp"
now_version=$(py version "$repo/claude-plugin")

if [ "$mode" = write ]; then
  py setversion "$repo/claude-plugin" "$want_version" >/dev/null
  say "$prog: the manifest version is now $want_version (the workspace's $base plus the content stamp)"
  exit 0
fi

if [ "$mode" = checkversion ]; then
  if [ "$now_version" = "$want_version" ]; then
    say "$prog: the manifest carries this content's stamp ($want_version)"
    exit 0
  fi
  warn "$prog: the manifest says '$now_version' and this content's version is '$want_version'."
  warn "  A plugin version PINS the installed copy: at the version a box already holds, Claude"
  warn "  Code refuses to refresh it, so a change here would reach no box. Fix it with:"
  warn "    sh scripts/claude-plugin-sync.sh --write-version"
  exit 1
fi

# ---------------------------------------------------------------------------------------------
# The installed copy. The check needs no Claude Code: it reads the record Claude wrote and hashes
# what that record points at, so it runs in a test, on a box mid-deploy, and after the update.
stale() {
  warn "$prog: the plugin Claude Code will load is NOT this repository's copy."
  warn "  loaded from  $1"
  warn "  its stamp    $2   (this repository's is $want_stamp)"
  # The version beside the stamp tells the two cases apart: the same version with different bytes
  # is R413 itself (a same-version cache is never refreshed); a DIFFERENT version with different
  # bytes means claude copied some other tree, and the marketplace is where to look.
  warn "  its version  $recorded_version   (this repository's manifest says $want_version)"
  warn "  manifest at  $repo/claude-plugin"
  warn "  A same-version cache is never refreshed, so the version has to move for the copy to"
  warn "  move: 'sh scripts/claude-plugin-sync.sh --write-version', land it, and run this again."
  exit 1
}

recorded_install=""
recorded_version=""
if [ -f "$plugins_json" ]; then
  IFS=$(printf '\t') read -r recorded_install recorded_version <<EOF
$(py installpath "$plugins_json" "$plugin@$market")
EOF
fi

if [ "$mode" = check ]; then
  if [ -z "$recorded_install" ]; then
    say "$prog: the $plugin plugin is not installed for this user, so nothing here is stale"
    exit 0
  fi
  [ -d "$recorded_install" ] || stale "$recorded_install" "(no such directory)"
  got=$(py stamp "$recorded_install")
  [ "$got" = "$want_stamp" ] || stale "$recorded_install" "$got"
  say "$prog: $recorded_install (version $recorded_version) is this repository's copy"
  exit 0
fi

# ---------------------------------------------------------------------------------------------
# The sync. No Claude Code on this box is not a failure: the plugin is nothing to it.
if ! need claude; then
  say "$prog: no claude on PATH here, so there is no plugin to update"
  exit 0
fi

registered=""
# Not `[ -f ... ] && registered=$(...)`: under `set -e` a false test ends the AND-list, and a box
# where Claude Code has never added a marketplace is exactly the box that must reach the add below.
if [ -f "$marketplaces_json" ]; then
  registered=$(py marketsource "$marketplaces_json" "$market")
fi

# shellcheck disable=SC1007 # an empty CDPATH for this cd only, so it cannot print a path
if [ -z "$registered" ]; then
  # Never installed here. Adding it is the same two commands the README tells a person, so the
  # first deploy of the plugin is not a manual step either.
  say "$prog: the $market marketplace is not registered here; registering $repo"
  claude plugin marketplace add "$repo" || die "claude plugin marketplace add $repo failed"
  claude plugin install "$plugin@$market" -y ||
    die "claude plugin install $plugin@$market failed"
elif [ "$(CDPATH= cd -- "$registered" 2>/dev/null && pwd -P)" != "$repo" ]; then
  # Two checkouts, one marketplace: the update would copy the OTHER tree, which is how a box can
  # look updated and still load an old pane. Named, not guessed around.
  warn "$prog: the $market marketplace points at $registered, not at $repo."
  warn "  Updating it would install that checkout's plugin, not this one's. Point it here:"
  warn "    claude plugin marketplace remove $market && claude plugin marketplace add $repo"
  exit 1
else
  say "$prog: updating the $market marketplace from $registered"
  # Best effort. A `directory` marketplace has nothing to fetch, and a complaint about that is not
  # a reason to stop the sync: what decides it is the hash of the installed copy below.
  claude plugin marketplace update "$market" ||
    warn "$prog: claude plugin marketplace update $market did not succeed - continuing, the installed copy is verified below"
  # The refresh, which only does anything because the manifest version carries the stamp.
  #
  # A box where the plugin is not installed yet answers `not installed`, and may answer it with a
  # non-zero exit: that is the install case, not a failure. Anything else non-zero is.
  if out=$(claude plugin update "$plugin@$market" -y 2>&1); then
    rc=0
  else
    rc=$?
  fi
  case "$out" in
    *"not installed"* | *"No installed"*)
      say "$out"
      claude plugin install "$plugin@$market" -y ||
        die "claude plugin install $plugin@$market failed"
      ;;
    *)
      [ "$rc" -eq 0 ] || die "claude plugin update $plugin@$market failed ($rc): $out"
      say "$out"
      ;;
  esac
fi

# And the proof, not the tool's word for it.
if [ ! -f "$plugins_json" ]; then
  die "$prog: claude ran but wrote no $plugins_json, so the installed copy cannot be found"
fi
IFS=$(printf '\t') read -r recorded_install recorded_version <<EOF
$(py installpath "$plugins_json" "$plugin@$market")
EOF
[ -n "$recorded_install" ] || die "claude ran and the $plugin plugin is still not in $plugins_json"
[ -d "$recorded_install" ] || stale "$recorded_install" "(no such directory)"
got=$(py stamp "$recorded_install")
[ "$got" = "$want_stamp" ] || stale "$recorded_install" "$got"
say "$prog: $recorded_install now holds this repository's copy (version $recorded_version)"
say "$prog: a running Claude Code session picks it up at its next start or /reload-plugins"
