#!/usr/bin/env bash
# shellcheck disable=SC2015 # every check here is `COND && note || fail`; note and fail both answer 0, so the arms are exclusive
# **What can be proved about the Claude Code plugin without Claude Code.** The plugin (TODO.md
# R117, `claude-plugin/`) is two JSON files, two skills and one line of `install.sh`, so the suite
# walks those and nothing here starts `claude`: the manifest names the server the install puts on
# PATH, the channel binds to a server that exists, every skill the plugin carries is one Claude
# Code can load, and the line the docs print is the line `install.sh --help` prints.
#
#   tests/claude-plugin.sh      # from the repo root; exits non-zero on a failure
set -u
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
PLUGIN="$ROOT/claude-plugin"
MANIFEST="$PLUGIN/.claude-plugin/plugin.json"
MARKET="$ROOT/.claude-plugin/marketplace.json"
REPO_SLUG="deadtrickster/letibot"

fails=0
note() { echo "ok   $1"; }
fail() {
  echo "FAIL $1"
  [ -n "${2:-}" ] && printf '%s\n' "$2" | sed 's/^/     /'
  fails=$((fails + 1))
}

# The document parses as JSON at all. A manifest that does not is a plugin that does not load, and
# a suite that only greps it would still pass.
json_ok() { python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$1" 2>/dev/null; }

# field FILE EXPR [WORDS] -- one value out of the document, as text. EXPR is a literal in this
# file with the document bound to `d` (and WORDS, split, as sys.argv[3]); it is never built from a
# variable, so nothing here evaluates input.
field() {
  python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))
v = eval(sys.argv[2])
if v is None:
    print("")
elif isinstance(v, bool):
    print("true" if v else "false")
elif isinstance(v, list):
    print(",".join(str(x) for x in v))
else:
    print(v)
' "$1" "$2" "${3:-}" 2>/dev/null
}

# has TEXT PATTERN -- TEXT holds PATTERN, compared as a plain substring.
has() { case "$1" in *"$2"*) return 0 ;; *) return 1 ;; esac }

# ---------------------------------------------------------------------------------------
# The plugin manifest.
if json_ok "$MANIFEST"; then
  note "the plugin manifest parses"
else
  fail "the plugin manifest parses" "$(python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$MANIFEST" 2>&1)"
  echo "claude-plugin: the manifest does not parse, the rest cannot be judged"
  exit 1
fi
json_ok "$MARKET" && note "the marketplace file parses" ||
  fail "the marketplace file parses" "$(python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$MARKET" 2>&1)"

name="$(field "$MANIFEST" 'd.get("name")')"
[ "$name" = leticode ] && note "the plugin is named leticode" || fail "the plugin is named leticode" "name is '$name'"
case "$name" in
  *[[:space:]/:@]*) fail "the plugin name is kebab-case" "name is '$name'" ;;
  *) note "the plugin name is kebab-case" ;;
esac

# `claude plugin validate` warns without these three, and the listing then shows blanks.
for want in description version; do
  v="$(field "$MANIFEST" "d.get('$want')")"
  [ -n "$v" ] && note "the manifest states $want" || fail "the manifest states $want" "absent"
done
[ -n "$(field "$MANIFEST" 'd.get("author", {}).get("name")')" ] && note "the manifest names an author" ||
  fail "the manifest names an author" "absent"

# **The plugin's version is the workspace's, plus a stamp of this content** (R413). A version here
# PINS the copy Claude Code loads: at the version a box already holds it refuses to refresh it, so
# the number alone could not carry a pane fix without a release. The base is still the workspace's
# (the drift `check-tag.sh` exists for), and the `+<stamp>` part is checked against the files below.
ws="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' "$ROOT/Cargo.toml" | head -1)"
pv="$(field "$MANIFEST" 'd.get("version")')"
[ -n "$ws" ] && has "$pv" "$ws+" && note "the plugin version is based on the workspace's ($pv)" ||
  fail "the plugin version is based on the workspace's" "plugin is '$pv', [workspace.package] is '$ws'"

# **The command is the bridge, by bare name.** `letibot-mcp` is what `install.sh` puts in
# `~/.local/bin`, so the manifest names it rather than a path only one box has.
servers="$(field "$MANIFEST" '",".join(d.get("mcpServers", {}).keys())')"
[ "$servers" = leticode ] && note "the plugin declares one MCP server, leticode" ||
  fail "the plugin declares one MCP server, leticode" "mcpServers holds '$servers'"
command="$(field "$MANIFEST" 'd["mcpServers"]["leticode"]["command"]')"
[ "$command" = letibot-mcp ] && note "the server runs letibot-mcp" ||
  fail "the server runs letibot-mcp" "command is '$command'"
has "$command" " " && fail "the command holds no space (it is resolved from PATH)" "$command" ||
  note "the command holds no space (it is resolved from PATH)"
args="$(field "$MANIFEST" 'd["mcpServers"]["leticode"].get("args", [])')"
[ -z "$args" ] && note "the server needs no arguments" || fail "the server needs no arguments" "args are '$args'"

# The channel binds to a server of THIS plugin. The entry is a strict object — Claude Code refuses
# the whole plugin for an unknown key inside one — so the two keys it may carry are named.
chan_server="$(field "$MANIFEST" 'd.get("channels", [{}])[0].get("server", "")')"
[ "$chan_server" = leticode ] && note "the channel binds to the server leticode" ||
  fail "the channel binds to the server leticode" "channels[0].server is '$chan_server'"
has ",$servers," ",$chan_server," && note "  ...which the plugin declares" ||
  fail "  ...which the plugin declares" "mcpServers are '$servers'"
chan_keys="$(field "$MANIFEST" '",".join(sorted(d.get("channels", [{}])[0].keys()))')"
[ "$chan_keys" = "displayName,server" ] && note "the channel entry carries only server and displayName" ||
  fail "the channel entry carries only server and displayName" "keys are '$chan_keys'"

# The room waiter: the plugin's half of what used to be a per-seat Monitor command.
monitor="$(field "$MANIFEST" 'd.get("experimental", {}).get("monitors", [{}])[0].get("command", "")')"
has "$monitor" "letibot-mcp room-wait" && note "the room waiter is a monitored room-wait" ||
  fail "the room waiter is a monitored room-wait" "'$monitor'"
has "$monitor" "--attention to_me" && note "  ...on messages for this seat" ||
  fail "  ...on messages for this seat" "'$monitor'"
has "$(field "$MANIFEST" 'd.get("experimental", {}).get("monitors", [{}])[0].get("name", "")')" "room-waiter" &&
  note "  ...named room-waiter" || fail "  ...named room-waiter" "unnamed or renamed"
# **A live channel makes the waiter redundant, and the loop must not start one every two seconds.**
# 40 is the waiter's answer for that (rooms.rs CHANNEL_DELIVERS), so a loop that does not read it is
# a `letibot-mcp` process every ~2 s for the session's life - measured on a serenedb seat.
has "$monitor" "40)" && note "  ...and it says what exit 40 means" ||
  fail "  ...and it says what exit 40 means" "'$monitor'"
has "$monitor" "sleep 3600" && note "  ...sleeping long instead of restarting on it" ||
  fail "  ...sleeping long instead of restarting on it" "'$monitor'"

# The todo nag: a channel frame is delivered only from a server named in the development flag, so
# the plan check reaches the session as a monitor of the same notice. A manifest that lost it would
# go silent on every seat started without the flag, and nothing else in this suite reads that.
nag="$(field "$MANIFEST" 'd.get("experimental", {}).get("monitors", [{}, {}])[1].get("command", "")')"
has "$nag" "letibot-mcp todo-wait" && note "the todo nag is a monitored todo-wait" ||
  fail "the todo nag is a monitored todo-wait" "'$nag'"
has "$(field "$MANIFEST" 'd.get("experimental", {}).get("monitors", [{}, {}])[1].get("name", "")')" "todo-nag" &&
  note "  ...named todo-nag" || fail "  ...named todo-nag" "unnamed or renamed"

# **A top-level key Claude Code does not read is stripped with a warning, not refused**, so a typo
# would load and do nothing. The list is the manifest reference's Fields table.
allowed="\$schema name displayName version description author homepage repository license keywords metadata icon documentationUrl supportUrl privacyPolicyUrl termsOfServiceUrl defaultEnabled dependencies settings userConfig types channels skills commands agents hooks mcpServers lspServers outputStyles workflows experimental"
unknown="$(field "$MANIFEST" '",".join(sorted(k for k in d if k not in sys.argv[3].split()))' "$allowed")"
if [ -z "$unknown" ]; then
  note "every top-level key is one Claude Code reads"
else
  fail "every top-level key is one Claude Code reads" "unknown: $unknown"
fi

# ---------------------------------------------------------------------------------------
# The marketplace: its one entry must resolve to this plugin, from a path inside this repository,
# because the plugin is installed from the repository and not from a copy of it.
market="$(field "$MARKET" 'd.get("name")')"
[ -n "$market" ] && note "the marketplace is named ($market)" || fail "the marketplace is named" "absent"
[ -n "$(field "$MARKET" 'd.get("owner", {}).get("name")')" ] && note "the marketplace names an owner" ||
  fail "the marketplace names an owner" "absent"
entries="$(field "$MARKET" '",".join(p.get("name", "") for p in d.get("plugins", []))')"
[ "$entries" = "$name" ] && note "the marketplace's one entry is the plugin" ||
  fail "the marketplace's one entry is the plugin" "entries are '$entries', plugin is '$name'"
source="$(field "$MARKET" 'd["plugins"][0].get("source", "")')"
case "$source" in
  ./*) note "the entry's source is a relative path ($source)" ;;
  *) fail "the entry's source is a relative path" "source is '$source'" ;;
esac
if has "$source" ".."; then
  fail "the source does not escape the marketplace" "$source"
else
  note "the source holds no '..'"
fi
[ -f "$ROOT/${source#./}/.claude-plugin/plugin.json" ] && note "  ...holding the plugin's manifest" ||
  fail "  ...holding the plugin's manifest" "no .claude-plugin/plugin.json under $ROOT/${source#./}"

# ---------------------------------------------------------------------------------------
# The skills the plugin carries: a directory of `<name>/SKILL.md`, with frontmatter Claude Code
# reads — the opening `---` has to be the first line, and the description is what it loads by.
skills=""
for dir in "$PLUGIN"/skills/*/; do
  [ -d "$dir" ] || continue
  skill="$(basename "$dir")"
  skills="$skills $skill"
  file="$dir/SKILL.md"
  if [ ! -f "$file" ]; then
    fail "the $skill skill has a SKILL.md" "nothing at $file"
    continue
  fi
  [ "$(head -1 "$file")" = "---" ] && note "the $skill skill opens with frontmatter" ||
    fail "the $skill skill opens with frontmatter" "its first line is '$(head -1 "$file")'"
  desc="$(sed -n 's/^description: *//p' "$file" | head -1)"
  [ -n "$desc" ] && note "  ...and a description Claude can load it by" ||
    fail "  ...and a description Claude can load it by" "no description: line in $file"
done
for want in leticode room-waiter; do
  has " $(printf '%s' "$skills") " " $want " && note "the plugin carries the $want skill" ||
    fail "the plugin carries the $want skill" "skills are:$skills"
done
# The plugin uses the default `skills/` scan, so there is no second path to drift. A `skills` key
# here would be a path Claude Code checks at load time (`Path not found`), and this suite would have
# to walk it too - so adding one is a deliberate act that has to reach this file.
declared="$(field "$MANIFEST" '",".join(d.get("skills", []))')"
[ -z "$declared" ] && note "the skills are the default skills/ scan, with no path to drift" ||
  fail "the skills are the default skills/ scan" "the manifest declares skills: $declared"

# ---------------------------------------------------------------------------------------
# The install. `letibot-mcp` on PATH is what makes the command above resolvable, and the one line a
# person types is read from `install.sh --help` rather than restated here.
bins="$(sed -n 's/^BINARIES="\(.*\)"$/\1/p' "$ROOT/install.sh" | head -1)"
has " $bins " " letibot-mcp " && note "install.sh puts letibot-mcp on PATH" ||
  fail "install.sh puts letibot-mcp on PATH" "BINARIES is '$bins'"
arch="$(sed -n 's/^ARCHIVE_BINARIES="\(.*\)"$/\1/p' "$ROOT/scripts/make-dist.sh" | head -1)"
has " $arch " " letibot-mcp " && note "the release archive carries it" ||
  fail "the release archive carries it" "ARCHIVE_BINARIES is '$arch'"

help="$(sh "$ROOT/install.sh" --help 2>&1)"
st=$?
[ "$st" -eq 0 ] && note "install.sh --help exits 0" || fail "install.sh --help exits 0" "exit $st"
line="/plugin install $name --marketplace $REPO_SLUG"
has "$help" "$line" && note "  ...and prints the one install line" ||
  fail "  ...and prints the one install line" "$help"
flag="claude --dangerously-load-development-channels plugin:$name@$market"
has "$help" "$flag" && note "  ...and the development flag the channel still needs" ||
  fail "  ...and the development flag the channel still needs" "$help"
has "$help" "server:$name" && note "  ...and the bare-registration spelling beside it" ||
  fail "  ...and the bare-registration spelling beside it" "$help"

for said in "$ROOT/README.md" "$PLUGIN/README.md"; do
  if grep -qF -- "$line" "$said"; then
    note "${said#"$ROOT"/} says the same line"
  else
    fail "${said#"$ROOT"/} says the same line" "no '$line' in it"
  fi
done

# ---------------------------------------------------------------------------------------
# **What the panes read, and who reads it.** The plugin's panes (the packages, the seat's todos,
# the followed transcript) used to refresh themselves by calling the bridge's `leticode_list`,
# `leticode_status`, `todos` and `leticode_transcript` tools every five seconds, over the seat's own
# MCP connection. The engine reports a plugin MCP call back to the session, so a seat that had
# called nothing received a stream of background task completions it never asked for - one per
# minute for an hour, for a session that had closed hours earlier, because the followed id lived
# only in the plugin's own atom and nothing there ever dropped it (TODO R400). The reads now happen
# INSIDE the bridge, which publishes a board file the pane reads. Without Claude Code this proves
# the shape: no bridge tool call for a pane refresh, a named board to read, the follow written
# where the bridge can delete it, one clock, and an `unfollowed` verdict for a session that ended.
PANE="$PLUGIN/hooks/register.tsx"
[ -f "$PANE" ] && note "the plugin's pane module is there" || fail "the pane module is there" "no $PANE"
pane="$(cat "$PANE" 2>/dev/null)"
for tool in leticode_list leticode_status leticode_transcript todos; do
  if has "$pane" "call(\$, '$tool'"; then
    fail "the panes do not call the bridge's $tool tool" "register.tsx still calls it, on the seat's connection"
  else
    note "the panes do not call the bridge's $tool tool"
  fi
done
has "$pane" "panes" && has "$pane" ".board.json" &&
  note "the panes read a board file the bridge publishes" ||
  fail "the panes read a board file the bridge publishes" "no panes/.board.json read in register.tsx"
has "$pane" ".follow" && note "  ...and write their follow request where the bridge can delete it" ||
  fail "  ...and write their follow request where the bridge can delete it" "no follow file in register.tsx"
has "$pane" "pollArmed" && note "the poll is armed once per plugin host, not once per session.start" ||
  fail "the poll is armed once per plugin host, not once per session.start" "no pollArmed guard in register.tsx"
has "$pane" "unfollowed" && note "a transcript whose session ended is said, and dropped" ||
  fail "a transcript whose session ended is said, and dropped" "no unfollowed handling in register.tsx"

# ---------------------------------------------------------------------------------------
# **R413: the version is the cache key, so it has to carry the content.** Claude Code installs a
# plugin into `cache/<marketplace>/<plugin>/<version>/` and, measured on 2.1.335, refuses to touch
# a copy at the version it already holds — `install` says "already installed", `update` says
# "nothing to update", and only a DIFFERENT version (even a lower one) makes it copy. So the version
# carries a stamp of the plugin's own bytes, and `--check-version` is what makes a landing that
# changed a pane and not the version fail instead of reaching nobody.
SYNC="$ROOT/scripts/claude-plugin-sync.sh"
[ -f "$SYNC" ] && note "scripts/claude-plugin-sync.sh is there" ||
  fail "scripts/claude-plugin-sync.sh is there" "no $SYNC"

said="$(sh "$SYNC" --repo "$ROOT" --check-version 2>&1)"
st=$?
[ "$st" -eq 0 ] && note "the manifest carries this content's stamp ($(field "$MANIFEST" 'd.get("version")'))" ||
  fail "the manifest carries this content's stamp" "exit $st: $said"

# **And it can fail.** A copy of the plugin with the stamp dropped from the version is the exact
# tree a landing produces when nobody regenerates it, and the guard has to name it.
T="$(mktemp -d "${TMPDIR:-/tmp}/claude-plugin-r413.XXXXXX")"
trap 'rm -rf "$T"' EXIT
cp "$ROOT/Cargo.toml" "$T/Cargo.toml"
cp -R "$ROOT/.claude-plugin" "$T/.claude-plugin"
cp -R "$PLUGIN" "$T/claude-plugin"
sed -i.bak 's/"version": "[^"]*"/"version": "0.0.1"/' "$T/claude-plugin/.claude-plugin/plugin.json"
rm -f "$T/claude-plugin/.claude-plugin/plugin.json.bak"
said="$(sh "$SYNC" --repo "$T" --check-version 2>&1)"
st=$?
if [ "$st" -ne 0 ] && has "$said" "--write-version"; then
  note "a manifest left behind the content is refused, and says how to fix it"
else
  fail "a manifest left behind the content is refused" "exit $st: $said"
fi

# ---------------------------------------------------------------------------------------
# **The verify, against a fake `~/.claude`.** `--check` reads the record Claude Code writes and
# hashes what that record points at, so the whole stale-cache case is provable without Claude Code
# and without touching this box's plugin. The two cases are the two R413 said were silent: a copy
# whose bytes differ at the version already installed, and a copy that matches.
# install_record PATH -- a one-plugin installed_plugins.json pointing at PATH. The cache's PARENT
# is made here; the version directory itself is the caller's to fill, or to leave absent for the
# case where the plugin was never copied into it.
install_record() {
  mkdir -p "$T/home/.claude/plugins" "$(dirname "$1")"
  printf '{"version":2,"plugins":{"leticode@leticode":[{"scope":"user","installPath":"%s","version":"0.7.2"}]}}\n' \
    "$1" >"$T/home/.claude/plugins/installed_plugins.json"
}
CACHE="$T/home/.claude/plugins/cache/leticode/leticode/0.7.2"

install_record "$CACHE"
cp -R "$PLUGIN" "$CACHE"
said="$(HOME="$T/home" sh "$SYNC" --repo "$ROOT" --check 2>&1)"
st=$?
[ "$st" -eq 0 ] && note "a cache that matches the repository passes" ||
  fail "a cache that matches the repository passes" "exit $st: $said"

# The stale one: R400's pane fix, absent from the copy the box loads.
printf '\n// the copy on disk is the OLD one, before the pane fix\n' >>"$CACHE/hooks/register.tsx"
said="$(HOME="$T/home" sh "$SYNC" --repo "$ROOT" --check 2>&1)"
st=$?
if [ "$st" -ne 0 ] && has "$said" "$CACHE"; then
  note "a stale cache is refused, naming the path it loaded from"
else
  fail "a stale cache is refused, naming the path" "exit $st: $said"
fi
# The same, for a cache at a HIGHER version than the manifest — how lab2x1 sat on 0.7.3 for
# eleven days. The version in the record does not make the copy right.
printf '{"version":2,"plugins":{"leticode@leticode":[{"scope":"user","installPath":"%s","version":"9.9.9"}]}}\n' \
  "$CACHE" >"$T/home/.claude/plugins/installed_plugins.json"
said="$(HOME="$T/home" sh "$SYNC" --repo "$ROOT" --check 2>&1)"
st=$?
[ "$st" -ne 0 ] && note "  ...including one recorded at a higher version" ||
  fail "  ...including one recorded at a higher version" "exit $st: $said"

# A box where the plugin was never installed is not a stale box.
rm -rf "$T/home/.claude/plugins/installed_plugins.json"
said="$(HOME="$T/home" sh "$SYNC" --repo "$ROOT" --check 2>&1)"
st=$?
if [ "$st" -eq 0 ] && has "$said" "not installed"; then
  note "a box with no installed plugin is said, not failed"
else
  fail "a box with no installed plugin is said, not failed" "exit $st: $said"
fi

# The engine parses the hooks module the way `claude plugin validate` does; a module that does
# not parse loads no hook at all, and only a box running the plugin would say so. Its own test kit
# runs the pane renderer's tests under `claude plugin test`.
if command -v claude >/dev/null 2>&1; then
  said="$(claude plugin validate "$PLUGIN" 2>&1)"
  st=$?
  [ "$st" -eq 0 ] && note "the plugin validates, its hooks module included" ||
    fail "the plugin validates, its hooks module included" "exit $st: $said"
  said="$(claude plugin test "$PLUGIN" 2>&1)"
  st=$?
  [ "$st" -eq 0 ] && note "the plugin's pane tests pass" ||
    fail "the plugin's pane tests pass" "exit $st: $said"
else
  note "no claude on PATH: the plugin's validation and pane tests were not run"
fi

# ---------------------------------------------------------------------------------------
[ "$fails" -eq 0 ] || {
  echo "$fails check(s) failed"
  exit 1
}
echo "claude-plugin: the manifests, the skills and the install line all agree"
