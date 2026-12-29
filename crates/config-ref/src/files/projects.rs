use crate::{File, Format, Table, k};

#[rustfmt::skip]
pub const PROJECTS: File = File {
    name: "projects.toml",
    format: Format::Toml,
    location: "$XDG_CONFIG_HOME/letibot/projects.toml, else ~/.config/letibot/projects.toml",
    about: "projects by name: the repositories each has on each box, what a session in it starts with, and its schedules (docs/scheduler.md)",
    writer: "head-api, when the chat saves a project (`PUT /v1/projects/{name}`): a row is appended, the rest is kept as written",
    reload: "read on each request and each scheduler tick, so nothing has to restart",
    tables: &[
        Table {
            path: "project.<name>",
            note: "NAME is one path segment. A row needs `folders` or `repos`. A folder below a listed one is the project's too, the deepest listed one deciding; a box's home holds only itself.",
            needs: "",
            keys: &[
                k("folders", "{ box = path }", "{}", "", "one folder a box: that box's first repository, where a session or a schedule starts", "{ lab2x1 = \"~/Projects/letibot/letibot\" }"),
                k("repos", "{ box = [path, ...] }", "{}", "", "every repository a box has; added to its `folders` entry, else the first listed is the box's first", "{ lab2x1 = [\"~/Projects/letibot/letibot\", \"~/Projects/rano/rano\"] }"),
                k("prefer", "list of boxes", "[]", "", "boxes best first; each needs a folder here", "[\"lab2x1\"]"),
                k("default_box", "box", "unset", "", "the box after `prefer`; the rest follow by name", "\"lab2x1\""),
                k("model", "string", "unset", "", "model of a session started in the project", "\"claude\""),
                k("mode", "string", "unset", "", "permission mode of a session started in the project", "\"automode\""),
                k("engine", "string", "unset", "", "shown with the project in `GET /v1/projects`", "\"claude\""),
                k("members", "list of names", "[]", "", "shown with the project in `GET /v1/projects`", "[\"operator\"]"),
            ],
        },
        Table {
            path: "project.<name>.schedule.<name>",
            note: "One scheduled run. An unknown key refuses the row; docs/scheduler.md has the whole of `run`.",
            needs: "",
            keys: &[
                k("when", "string", "required", "", "`cron M H D M W` in the hub's local time, or `every SPAN`", "\"cron 0 2 * * *\""),
                k("run", "{ command = [...] } | { prompt = \"...\" }", "required", "", "what runs, with `box`, and `session`, `model`, `mode` and `package` for a prompt", "{ command = [\"letibot\", \"gc\"], box = \"lab2x1\" }"),
                k("verify", "argv", "unset", "", "run after a successful action; exit 0 passes", "[\"same-code\", \"{worktree}\"]"),
                k("missed", "\"once\" | \"skip\"", "\"once\"", "", "a time that passed while the hub was down runs once, or not at all", "\"skip\""),
                k("overlap", "\"skip\"", "\"skip\"", "", "a time that comes while the last run is going is skipped", "\"skip\""),
                k("deadline", "span", "\"1h\"", "", "how long a run may take", "\"4h\""),
                k("owner", "seat", "\"operator\"", "", "who is told of a failure", "\"cc@letibot\""),
            ],
        },
        Table {
            path: "scheduler",
            note: "",
            needs: "",
            keys: &[k("hub", "box", "unset", "", "the one box whose coordinator fires schedules; unset fires wherever the file is", "\"lab2x1\"")],
        },
    ],
};
