# tmux 3.6 -> 3.8a on the fleet

Built and verified on lab2x1 on 2026-12-28. Nothing on PATH changed, no server touched.

## What is where

- Every reachable box (lab2x1, lubuntu1-3, lab1x1-3, arangodb1) runs the Ubuntu package
  `tmux 3.6a-2ubuntu0.2` at `/usr/bin/tmux`. Not mise, not source. `xmg` is flagged `out`.
- **3.8b does not exist.** No tag, `releases/download/3.8b/...` is 404, the release list stops at
  3.8a (2026-12-09). There is a `release_3.8b` branch with a prepared patch set (SIXEL size limits,
  `kill-window -a`, a few crash fixes) waiting to be tagged. The survey's "3.8b" is not shippable.
  Everything the survey credits to 3.7/3.8 is in 3.8a. When 3.8b gets tagged, same recipe, new sha.
- Built 3.8a from the official tarball into `~/.local/opt/tmux-3.8a/bin/tmux` on lab2x1.
  sha256 `fabf29af2d69e2760f3d07aed912f281907290a25ec4459e31e4b8cff154d0c9`, verified against the
  digest in the GitHub release asset API (the release ships no standalone `.sha256` file).
- Linked against the system libs: `libevent_core-2.1.so.7`, `libtinfo.so.6` (ncurses 6.6),
  `libutempter.so.0`. `ldd` shows only those plus libc/libm/libresolv. utempter needs
  `--enable-utempter` since 3.7 (opt-in now, the Ubuntu package had it on, so we match it).

## What changes for us

- **OSC 9;4 progress (3.7).** tmux parses `OSC 9;4;<state>;<percent>` from panes and stores it per
  pane, exposed as `#{pane_pb_progress}` and `#{pane_pb_state}`
  (hidden|normal|error|indeterminate|paused). It forwards to the outer terminal through the `Spb`
  capability (`tty-features.c`: `Spb=\E]9;4;%p1%d;%p2%d\E\\`). **Available but stays OFF** - the
  operator's rule: on the Mac Ghostty animates it for a whole turn and it eats CPU. Do not add
  `progress` to `RANO_TERM_FEATURES`, inside tmux or out.
- **Synchronized output, DECSET 2026 (3.7).** An app in a pane can bracket its updates and tmux
  batches them, and tmux re-brackets its own redraws when the client terminal answers the
  `DECRQM ?2026` probe (`tty.c`, `TTY_HAVESYNC`). Ghostty 1.4 answers. Effect for the TUI: no
  tearing between frames through tmux, no passthrough needed.
- **OSC 133 hooks (3.8).** Marks in a pane fire real tmux events: `pane-command-started`,
  `pane-command-finished`, `pane-shell-prompt` (`input.c`, hook table in `options-table.c`).
  `wait-for -E` waits on hook events, `wait-for -v` shows their keys, `set-hook -B` arms a monitor.
  With shell integration that emits 133 in seat panes, seat state (working/done) can ride tmux
  hooks instead of passthrough.
- **Theme reports (3.8).** New server option `theme` = `detect` (default) | `terminal` | `light` |
  `dark`. Two consequences: the built-in light/dark palettes replace 3.6's fixed colours unless you
  `set -g theme terminal`, and tmux reports the outer terminal's own theme to panes instead of
  guessing it from the background colour - so an OSC 11 query inside a pane gets the real theme.
- **`get-clipboard` (3.7).** Server option, `off|buffer|request|both`, default `buffer`. With
  `request`/`both` a pane's OSC 52 *read* is asked of the most recently used outer terminal and
  answered. That is the native text-clipboard read we wanted over ssh - today `attachments.rs`
  falls back to `wl-paste`/`osascript` on the Linux box. The kitty 5522 *image* route is still not
  tmux-native, survey item 1 stands.
- **Still missing in 3.8a** (all master/3.9): OSC 7501 program status (keep the `program-pty`
  proxy), kitty keyboard protocol (branch `kitty-keys-autodetect`, unmerged), kitty graphics.
  `allow-passthrough` is still off by default, values `off|on|all`.

## Defaults and renames since 3.6a

- `mouse` defaults to **on** (3.8). byobu sets its own, but bare `tmux` behaves differently.
- `theme` defaults to `detect` (3.8) - colours move compared to 3.6. `set -g theme terminal` is the
  old look.
- Layout strings are a JSON subset (they carry floating panes). The old format is still accepted as
  input. Anything parsing `#{window_layout}` sees JSON. Control-mode clients keep receiving the old
  format unless they set the `new-layouts` flag.
- `display-panes -b` removed (display-panes is a mode now).
- The `active-pane` client flag removed.
- Copy-mode `refresh-from-pane` replaced by `refresh-on` / `refresh-off` / `refresh-toggle`.
- Pane scrollbars auto-hide while scrolling or hovered (`pane-scrollbars-timeout`) instead of
  resizing the pane.
- The second status line shows a pane list (3.7). Messages are a full format overlaying the status
  (`message-format`, 3.7) - `message-style` needs `fill` to cover the width.
- `switch-mode` adds default bindings Tab (windows) and S-Tab (sessions) in the prefix table.
- Bare OSC 9 from a pane is dropped - tmux parses only `9;4`. No desktop notification through tmux
  without passthrough, same as 3.6.
- `terminal-features` accepts `@name` to switch a feature off, and gained `utf8` and `appesc`.

## rano / RANO_TERM_FEATURES on tmux 3.8a

`rano/src/term/features.rs`: inside tmux everything is off except `clipboard` (tmux proxies OSC 52
writes itself). The seven switches are `notify progress keys links clipboard images background`,
set with `RANO_TERM_FEATURES=a,b,-c`.

For tmux 3.8a the native set is:

```sh
RANO_TERM_FEATURES=links,background
```

- `links` - tmux parses OSC 8 from panes (since 3.3) and re-emits to the outer terminal.
- `background` - tmux answers OSC 11 itself, and on 3.8 the answer is the outer terminal's real
  theme. No passthrough needed for the light/dark choice.
- `progress` - available since 3.7 (see above), deliberately **off**: CPU on the Mac.
- `notify` - off. Bare OSC 9 is dropped by tmux. Focus reporting is tmux's own option
  (`focus-events`), not a pane feature to force.
- `keys` - off. 3.8a does not accept kitty keyboard from panes, and tmux re-encodes the introducer
  (Alt+]) when extended keys are on.
- `images` - off. No kitty graphics until 3.9. `allow-passthrough` is the only path and rano
  already reports it (`tmux_passthrough_off`).

2026 is not one of the seven switches - tmux handles it pane-side and client-side by itself.

## Switch-over (operator, no sudo)

Nothing moved: `/usr/bin/tmux` (3.6a) is still first on PATH, the running byobu server stays 3.6
until it exits. A 3.8 client cannot attach to a 3.6 server (protocol mismatch), so do not put 3.8
on PATH while a 3.6 server you want to keep is running. New servers pick 3.8a up from PATH, old
ones never change under themselves.

When ready - this kills every pane in the server, seats included:

1. `/usr/bin/tmux ls` - see what is running.
2. Exit every byobu session (`exit`, last one closes the server), or `/usr/bin/tmux kill-server`
   with the 3.6 binary.
3. Add to `~/.bashrc`, above the byobu prompt line:
   `export PATH="$HOME/.local/opt/tmux-3.8a/bin:$PATH"`
4. New login. The byobu prompt (`~/.config/byobu/prompt`) starts `tmux` from PATH, so byobu comes
   up on 3.8a.
5. `tmux -V` inside must say 3.8a. If the colours moved: `tmux set -g theme terminal`.

Rollback: drop the PATH line and relaunch. 3.6a never left `/usr/bin`.

Old and new servers can coexist on different sockets. Same socket, never.

Other boxes: same recipe, or copy `~/.local/opt/tmux-3.8a` - the binary needs only
`libevent_core-2.1.so.7`, `libtinfo.so.6`, `libutempter.so.0`, all present on resolute amd64.
Not installed anywhere but lab2x1, per the brief.

## Tests

- Smoke: server on a scratch socket (`-L smoke38a`), `new-session`, `new-window`, `send-keys`,
  `capture-pane`, `kill-server` - all clean, `tmux -V` 3.8a, no running server touched.
- Upstream regress suite (the release tarball ships no tests, the 3.8a tag has them): **196 tests,
  192 pass, 4 fail** in the full run (nice -n 10, 18 min).
  - `cursor-test1` - passes standalone, failed twice under the suite. Timing flake.
  - `input-raw-edit`, `input-raw-unicode` - deterministic, one shared cause: the padding cell in
    the internal `capture-pane -R` dump. Tests expect `data=(1,1,!)`, the code's
    `grid_padding_cell` is `{{'!'}, 0, 0}` and the dump prints `(width,size)` = `(0,0,)`. Identical
    in master, so the assertion cannot pass against the release code - an upstream suite/code
    mismatch, internal dump format only.
  - `prompt-words-history` - deterministic: prompt inline completion returns `show-r` where the
    test wants `history-command`. New-in-3.8 prompt surface, internal edge.
  - None of the four touch OSC 9;4, 2026, 133 or theme paths.
- Build warnings: six `-Wunused-result` in upstream code (client.c, environ.c, spawn.c, tty.c,
  utf8.c, window-copy.c). Cosmetic.

## Build recipe (repeatable, no root)

```sh
P=$HOME/tmux-deps; mkdir -p $P; cd $P
apt-get download libevent-dev libutempter-dev        # headers and .pc only, download needs no sudo
dpkg -x libevent-dev_*.deb prefix
dpkg -x libutempter-dev_*.deb prefix
cd prefix/usr/lib/x86_64-linux-gnu
rm -f libevent*.a libutempter.a                      # force dynamic: the deb's .so symlinks dangle
ln -sf /usr/lib/x86_64-linux-gnu/libevent-2.1.so.7   libevent.so
ln -sf /usr/lib/x86_64-linux-gnu/libevent_core-2.1.so.7 libevent_core.so
ln -sf /usr/lib/x86_64-linux-gnu/libevent_extra-2.1.so.7 libevent_extra.so
ln -sf /usr/lib/x86_64-linux-gnu/libutempter.so.0    libutempter.so
tar xf tmux-3.8a.tar.gz && cd tmux-3.8a
PKG_CONFIG_PATH=$P/prefix/usr/lib/x86_64-linux-gnu/pkgconfig \
./configure --prefix=$HOME/.local/opt/tmux-3.8a --enable-utempter \
  LDFLAGS="-L$P/prefix/usr/lib/x86_64-linux-gnu" \
  CPPFLAGS="-I$P/prefix/usr/include"
make -j8 && make install
```

Without the `.so` symlinks the static `.a` from the deb gets linked instead and libevent stops
being the system one. `ncurses-dev` is already installed (6.6), nothing to stage for it.
