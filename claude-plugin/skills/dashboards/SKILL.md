---
name: dashboards
description: Give a long job, loop, copy or fleet test a live dashboard that stays current with no agent turns - one `dashboard_start` call, then nothing to feed.
when_to_use: something will run for minutes or hours and the operator wants to watch it (a seat_job rsync or build, a leticode job, a board row, a session, a monitor), or asks for "a dashboard", "a live page", "progress I can open on my phone".
---

# Live dashboards

One call. The box's room coordinator keeps the page; you never push a number, write a refresh
script or clean up.

    dashboard_start {"work": {"seat_job": "j12"}, "parse": "rsync-progress2", "title": "Model copy"}

The answer names the artifact id; the page is `artifactd url <id>`.

`work` is what the page follows and ends with:

- `{"seat_job": "j12"}` - a job of this seat (`seat_job_start`). Its log is tailed.
- `{"job": "j3", "session": "s-…"}` - a leticode session's background job.
- `{"row": "<exact content>"}` - a row on this seat's board (add `"session"` for a session's).
- `{"session": "s-…"}`, `{"monitor": "name", "session": "s-…"}`.

`parse` reads a job's log: `rsync-progress2` (run rsync with `--info=progress2`), `counter`
(`12/340`), or `{"regex": "step (?<done>\\d+) of (?<total>\\d+)"}` where each named group is a field.
Named parsers bring their own tiles; without `tiles` every kind gets sensible defaults.

What the box does with it:

- refreshes from the source's own clock, publishes on change (at most every 30 s) plus a 5 min
  heartbeat, one artifact per work item (`--id`), so nothing duplicates;
- a source silent past twice `expect_s` turns its tiles stale on the page, and you get one blocker
  for the operator per transition, not one per pass;
- when the work ends (job exits, row completed, session archived) it takes one last reading,
  marks the page final with the reason ("the job ended with exit 0") and stops;
- frozen pages are deleted after `ttl_s` (7 days).

Custom tiles bind `work.<field>` (or another named source in `sources`):

    {"type": "progress", "id": "p", "label": "Done", "max": 100, "bind": {"value": "work.percent", "rate": "work.rate"}}
    {"type": "series", "id": "t", "label": "Bytes", "bind": {"points": "work.bytes"}}
    {"type": "log", "id": "l", "bind": {"lines": "work.lines"}}

Fields a job gives: `state running exit elapsed_s produced name last_line lines` plus the
parser's (`percent bytes rate eta_s`, `done total`, or your groups). Extra sources: `file`
(`path`, `parse`), `http` (`url`, `fields` as JSON pointers), `proc` (`pid`).

A second `dashboard_start` with the same `id` replaces the spec. `letibot-dash validate f.json`
checks a spec or a component document before you send one.
