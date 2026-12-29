# Projects in the store

Operator 2026-12-29: projects must not be hard-coded in config. The registry now lives in the
store (`docs/store-split.md` shared file). `projects.toml` stays as the box-local file it still is
(schedules and start defaults) and is read once as an import for rows that predate the store.

## Tables (schema 85, additive, `shared.db`)

Projects span folders and boxes, so all three tables live in the shared file.

| table | columns | key |
|---|---|---|
| `project` | `id`, `name`, `parent`, `created_ms`, `updated_ms` | `id` primary key; `name` unique |
| `project_repo` | `project`, `remote_url`, `created_ms` | `(project, remote_url)` |
| `repo_checkout` | `remote_url`, `box`, `path`, `seen_ms` | `(remote_url, box, path)` |

- `project.id` is the stable identity. A project imported from `projects.toml` keeps its row key as
  the id, so its id equals its old name and `package_change.project` links keep pointing at it.
- `project.name` is what a person edits. Renaming changes `name` and leaves `id` alone.
- `project.parent` nests projects (`NULL` = top level). Writing a parent walks the ancestor chain
  inside the write transaction and refuses a self-parent or a descendant (cycle).
- `project_repo.remote_url` is the canonical `host/path` spelling
  (`letibot_room::peer::profile::normalise_remote`), so `git@github.com:o/r.git`,
  `https://github.com/o/r` and `ssh://git@github.com:22/o/r.git` are one link.
- `repo_checkout` is a discovered checkout of a remote on a box: `(box, path)`. A repository
  linked by two projects is still one set of checkouts; the project's view joins through
  `project_repo`.

## Import from `projects.toml` (once)

Every projects route runs the same sync before answering:

1. Parse `projects.toml` as today (`folders`, `repos`, `prefer`, `default_box`, `model`, `mode`,
   `engine`, `members`; schedules ignored by this reader).
2. `INSERT OR IGNORE` a `project` row per parsed row: `id = <row key>`, `name = <row key>`,
   `parent = NULL`. A row the store already has is never overwritten, so a rename or a nest made
   through head-api survives later reads and restarts.
3. For each folder whose box is this box, read the checkout's git remote(s). A remote that matches
   a linked repo (or is newly seen) links the project to that `remote_url` and records the
   checkout `(box, path)`.
4. Discover checkouts from every stored session's worktree: resolve the repository (a package
   clone's `.git` file names its origin repository), read the remotes in `.git/config`, and if a
   remote is linked to a project, upsert `repo_checkout (remote_url, box, path, seen_ms)`.

All three inserts are idempotent (`INSERT OR IGNORE` / upsert on `seen_ms`), so the import is
"once" in the sense that matters: it never duplicates and never overrides what the store holds.

On read, store projects are merged into the projector's defs by `id`: a renamed project keeps its
toml row's folders/defaults under the new name, and a store-created project's discovered checkouts
become its folders. Placement (`of_place`, `names_folder`, session rows) therefore works for store
projects exactly as it did for toml rows.

## What stays in `projects.toml`

- `[project.<name>.schedule.<name>]` and `[scheduler]` - the scheduler reads this file on every
  tick and no store row replaces it.
- Box-local start defaults for a legacy row: `folders`/`repos`, `prefer`, `default_box`, `model`,
  `mode`, `engine`, `members`. These are read as before and imported, not deleted. New projects
  created in the store have no toml row; their checkouts come from discovery.
- `PUT /v1/projects/{name}` keeps its old contract (append a toml row) in slice 1, so existing
  callers and the `save as project` chat action do not break; the next read imports the row.

## head-api routes (owner-only)

JSON is additive: every existing `GET /v1/projects` field keeps its shape. Each project row gains:

- `id` (stable id), `parent` (id or `null`), `linked_repos` (`[remote_url, ...]`),
  `checkouts` (`[{box, path, remote_url, seen_ms}]`).

Routes:

- `GET /v1/projects[?all=1]` - list with the new keys, including projects that exist only in the
  store.
- `GET /v1/projects/{id or name}` - one project; the path segment resolves by id first, then name.
- `POST /v1/projects` - create. Body `{"name": "...", "parent"?: "...", "remote_url"?: "..."}`.
  `201` with the project row. `409 project_exists` for a taken name, `400 invalid_project` for an
  invalid name, `404 no_parent` for a parent that is not a project.
- `PATCH /v1/projects/{id or name}` - rename and/or nest. Body `{"name"?: "...", "parent"?: "..."}`
  (`"parent": null` un-nests). `200` with the project row; `400 project_cycle` for a self-parent
  or descendant, `409 project_exists` for a taken name.
- `POST /v1/projects/{id or name}/repos` - link a repo: `{"remote_url": "..."}`. `200` with the
  project row. `400 invalid_remote` when the URL normalises to nothing.
- `DELETE /v1/projects/{id or name}/repos` - unlink the same body. `200` with the project row;
  `404 no_repo_link` when the project does not link it.

All mutations refuse a non-owner token with 403, and an unknown project with `404 no_project`.

## Not in slice 1

Deleting a project, moving repos between projects, editing `projects.toml` rows from the store,
and the Projects page tree in letichat (which consumes these routes next).
