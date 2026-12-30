use crate::{File, Format, Table, k};

#[rustfmt::skip]
pub const HOSTS: File = File {
    name: "hosts.toml",
    format: Format::Toml,
    location: "$LETIBOT_HOSTS, else $XDG_CONFIG_HOME/letibot/hosts.toml, else ~/.config/letibot/hosts.toml",
    about: "machines letibot may place sessions, children and gates on over ssh (docs/remote-hosts.md)",
    writer: "",
    reload: "read when a command needs a host, so nothing has to restart",
    tables: &[
        Table {
            path: "host.<name>",
            note: "NAME is what --host and `host:NAME` take. Unknown keys and a key stated twice fail the whole file. Values are one line.",
            needs: "",
            keys: &[
                k("hostname", "string", "NAME", "", "what ssh connects to", "\"lab\""),
                k("user", "string", "ssh's own", "", "login user", "\"dead\""),
                k("key", "path", "~/.config/letibot/keys/NAME", "", "identity file; absolute, outside ~/.ssh", "\"/etc/letibot/keys/lab\""),
                k("path", "list of dirs", "[]", "", "put in front of the remote PATH", "[\"~/.cargo/bin\"]"),
                k("root", "path", "~/letibot-remote", "", "where remote worktrees live", "\"~/letibot-remote\""),
                k("mise", "false | \"program\"", "found once and cached", "", "mise wrapper: false = off, a string names it", "false"),
                k("reserve", "int", "0", "", "cores kept back for the owner; reported only", "2"),
                k("flags", "list of words", "[]", "", "free-form host words (heavy, tmpfs)", "[\"heavy\"]"),
                k("never_touch", "list of names", "[]", "", "processes, compose projects and containers letibot never stops there", "[\"postgres\"]"),
                k("rustc_wrapper", "path", "unset", "", "cargo's RUSTC_WRAPPER there, an sccache wrapper; unset means every build compiles cold", "\"~/.cargo/bin/sccache-rustc\""),
                k("sccache_dir", "path", "unset", "", "the cache a confined session's view may write for that wrapper", "\"~/.cache/sccache\""),
                k("cargo_home", "path", "unset", "", "that machine's cargo home, shared by every session placed there so one fetch and one compile cache serve them all; unset means each session keeps its own", "\"~/.cargo\""),
                k("stable_paths", "bool", "false", "", "mount every session's checkout and build directory at the same fixed names, so two sessions there share a build cache", "true"),
                k("owner", "string", "unset", "", "the seat to ask about this box's hardware and services, as `name@box`; `room_who` draws it on the box's group and the host-room refusal names it", "\"lab2x1@lab2x1\""),
                k("owns", "string", "unset", "", "what that seat speaks for here, in the operator's words", "\"GPUs + serving units\""),
            ],
        },
        Table {
            path: "local",
            note: "The machine the daemon runs on.",
            needs: "",
            keys: &[
                k(
                    "never_touch",
                    "list of names",
                    "[]",
                    "",
                    "processes, compose projects and containers letibot never stops here",
                    "[\"postgres\"]",
                ),
                k("owner", "string", "unset", "", "the seat to ask about this box's hardware and services, as `name@box`; `room_who` draws it on the box's group and the host-room refusal names it", "\"lab2x1@lab2x1\""),
                k("owns", "string", "unset", "", "what that seat speaks for here, in the operator's words", "\"GPUs + serving units\""),
            ],
        },
    ],
};
