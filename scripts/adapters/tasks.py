"""The verifier task set (letibot-build/adapters-tasks/tasks) as rollout inputs and dataset rows."""
import os
import tomllib


def load_split(tasks_dir):
    path = os.path.join(tasks_dir, "split.toml")
    with open(path, "rb") as f:
        s = tomllib.load(f)
    return {"heldout": list(s.get("heldout", [])), "train": list(s.get("train", []))}


def load_task(tasks_dir, task_id):
    d = os.path.join(tasks_dir, task_id)
    with open(os.path.join(d, "task.toml"), "rb") as f:
        task = tomllib.load(f)
    with open(os.path.join(d, "instruction.md")) as f:
        task["instruction"] = f.read().strip()
    task["dir"] = d
    return task


def load_tasks(tasks_dir, split=None, ids=None):
    """Tasks of one split ("train", "heldout") or all qualified ones, in a fixed order."""
    sp = load_split(tasks_dir)
    if ids is None:
        ids = sp[split] if split else sp["train"] + sp["heldout"]
    return [load_task(tasks_dir, i) for i in sorted(ids)]


def prompt_rows(tasks):
    """TRL dataset rows. The rollout loop is handed only the prompt, so the instruction names the task;
    `by_prompt` maps it back."""
    return [{"prompt": [{"role": "user", "content": t["instruction"]}], "task_id": t["id"]} for t in tasks]


def by_prompt(tasks):
    m = {}
    for t in tasks:
        if t["instruction"] in m:
            raise ValueError(f"{t['id']} and {m[t['instruction']]['id']} have the same instruction")
        m[t["instruction"]] = t
    return m
