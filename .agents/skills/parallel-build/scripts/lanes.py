#!/usr/bin/env python3
"""Shows what every module lane does next, and ticks what git shows done.

    python3 .agents/skills/parallel-build/scripts/lanes.py [<module-id> ...]
    python3 .agents/skills/parallel-build/scripts/lanes.py --tick

Run it in the main checkout, the one that holds SPEC.md and tasks/. It reads
the status table of SPEC.md, the chunks, the lane reports in tasks/lanes/ and
git, and prints one row per module with what to do next. It changes nothing,
except with --tick: then every task a commit names is ticked in its chunk and
in tasks/todo.md.

FAIL lines come first, and the exit code is 1 when there is one.
"""

import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path.cwd().resolve()
TASKS = ROOT / "tasks"
REPORTS = TASKS / "lanes"
WORKTREES = ROOT.parent / "omatik-worktrees"
DATE = re.compile(r"\d{4}-\d{2}-\d{2}")
TASK_HEADING = re.compile(r"## Task ([a-z]+)-(\d+): (.+)")
TASK_ID = re.compile(r"(?<![\w-])([a-z]+)-(\d+)(?![\w-])")
MERGED_ROW = re.compile(r"- \[[xX]\] .*merged into")
STATES = ("building", "green", "waiting", "stopped")
GROUPS = (("start", "start"), ("resume", "resume"), ("sync", "take main in, then merge"),
          ("merge", "merge now"), ("done", "merged"), ("hold", "hold"))

FAILS = []
NOTES = []


def fail(message):
    FAILS.append(message)


def note(message):
    NOTES.append(message)


def between(text, start, end):
    """The text after `start` up to `end`, or "" when `start` is missing."""
    if start not in text:
        return ""
    rest = text.split(start, 1)[1]
    return rest.split(end, 1)[0] if end in rest else rest


def git(*args):
    """The output of one read-only git command."""
    return subprocess.run(["git", *args], cwd=ROOT, capture_output=True,
                          text=True).stdout


def holds(branch, base):
    """Does `branch` hold every commit of `base`?"""
    return subprocess.run(["git", "merge-base", "--is-ancestor", base, branch],
                          cwd=ROOT).returncode == 0


def read_spec():
    """The status table of SPEC.md: (module, approved on) per row, in build order."""
    rows, at_table = [], False
    for line in (ROOT / "SPEC.md").read_text(encoding="utf-8").splitlines():
        if line.startswith("| Module | Spec | Chunk | Status |"):
            at_table = True
        elif at_table:
            if not line.startswith("|"):
                break
            cells = [cell.strip() for cell in line.strip("|").split("|")]
            if cells[0].startswith("`"):
                rows.append((cells[0].strip("`"), cells[4]))
    return rows


def read_chunk(module, modules):
    """One chunk: its tasks, and whether its checkpoint says the module merged."""
    path = TASKS / f"{module}.md"
    if not path.is_file():
        fail(f"tasks/{module}.md: the chunk is missing")
        return None
    lines = path.read_text(encoding="utf-8").splitlines()
    chunk = {"path": path, "lines": lines, "tasks": [], "merged": False}
    task, where = None, None
    for number, line in enumerate(lines):
        if line.startswith("## "):
            task = None
            where = "checkpoint" if line.startswith("## Checkpoint") else None
            heading = TASK_HEADING.match(line)
            if heading:
                task = {"prefix": heading.group(1), "number": int(heading.group(2)),
                        "title": heading.group(3), "text": [line], "open": [],
                        "ticked": 0}
                chunk["tasks"].append(task)
            continue
        if where == "checkpoint":
            if MERGED_ROW.match(line):
                chunk["merged"] = True
        elif task is not None:
            task["text"].append(line)
            if line.startswith("**Acceptance:**"):
                where = "acceptance"
            elif line.startswith("**Verify:**"):
                where = None
            elif where == "acceptance":
                if line.startswith("- [ ] "):
                    task["open"].append(number)
                elif line[:6] in ("- [x] ", "- [X] "):
                    task["ticked"] += 1
    for task in chunk["tasks"]:
        text = "\n".join(task["text"])
        task["id"] = f"{task['prefix']}-{task['number']}"
        deps = between(text, "**Dependencies:**", "**Scope:**")
        task["waits"] = [name for name in modules if name != module and re.search(
            rf"(?<![\w-]){re.escape(name)}(?![\w-])", deps)]
        task["ask"] = "**Ask first:**" in text
        task["done"] = task["ticked"] > 0 and not task["open"]
    return chunk


def named(subjects, ids):
    """(the module's task ids the commit subjects name, in order, the subjects naming none)."""
    found, other = [], 0
    for subject in subjects:
        hits = list(dict.fromkeys(f"{p}-{n}" for p, n in TASK_ID.findall(subject)
                                  if f"{p}-{n}" in ids))
        if hits:
            found += [hit for hit in hits if hit not in found]
        else:
            other += 1
    return found, other


def read_git(module, ids):
    """What git holds for one module: its branch, its worktree, the tasks its commits name."""
    branch = f"feature/{module}"
    info = {"branch": False, "path": None, "ids": [], "unnamed": 0,
            "holds_main": False, "in_main": False, "on_main": []}
    info["branch"] = bool(git("rev-parse", "--verify", "--quiet",
                              f"refs/heads/{branch}").strip())
    log = ["log", "--no-merges", "--format=%s"]
    info["on_main"], _ = named(git(*log, "main").splitlines(), ids)
    if not info["branch"]:
        return info
    for record in git("worktree", "list", "--porcelain").split("\n\n"):
        rows = record.splitlines()
        if f"branch refs/heads/{branch}" in rows:
            info["path"] = rows[0][len("worktree "):]
    info["ids"], info["unnamed"] = named(git(*log, f"main..{branch}").splitlines(), ids)
    info["holds_main"] = holds(branch, "main")
    info["in_main"] = holds("main", branch)
    return info


def read_report(module):
    """The lane report of one module as a dict, or None when there is none."""
    path = REPORTS / f"{module}.md"
    if not path.is_file():
        return None
    report = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        field = re.match(r"([a-z]+): ?(.*)", line)
        if field and field.group(1) not in report:
            report[field.group(1)] = field.group(2).strip()
    return report


def decide(module, approved, chunk, info, report, merged):
    """What to do with one module now: its action and, for a hold, the reason."""
    if module in merged:
        return "done", ""
    if approved is None or not DATE.search(approved):
        if approved and approved.strip() not in ("", "not yet"):
            return "hold", f"Approved on says: {approved}"
        return "hold", "spec not approved"
    # The first task not done decides: a module starts when that task is
    # ready, even when a later task waits for another module.
    left = [task for task in chunk["tasks"] if not task["done"]]
    if left:
        missing = [name for name in left[0]["waits"] if name not in merged]
        if missing:
            return "hold", f"{left[0]['id']} waits for {', '.join(missing)}"
    state = (report or {}).get("state")
    if state == "green":
        return ("merge" if info["holds_main"] else "sync"), ""
    if state == "stopped":
        return "hold", f"stopped: {(report or {}).get('reason') or 'no reason given'}"
    started = (info["branch"] or info["path"] or any(task["done"] for task in chunk["tasks"])
               or report is not None)
    action = "resume" if started else "start"
    if state == "building":
        return action, "its report says a lane is building"
    return action, ""


def tick(rows, merged):
    """Ticks every task a commit names, in its chunk and in tasks/todo.md."""
    todo_path = TASKS / "todo.md"
    todo = todo_path.read_text(encoding="utf-8")
    ticked = []
    for module, _, chunk, info, _ in rows:
        if module in merged or chunk is None:
            continue
        commits = info["ids"] + info["on_main"]
        for task in chunk["tasks"]:
            if task["id"] not in commits or task["done"]:
                continue
            for number in task["open"]:
                chunk["lines"][number] = "- [x] " + chunk["lines"][number][len("- [ ] "):]
            task["open"], task["ticked"], task["done"] = [], task["ticked"] + 1, True
            todo, count = re.subn(rf"(?m)^- \[ \] {task['id']}: ", f"- [x] {task['id']}: ", todo)
            if count != 1:
                fail(f"tasks/todo.md: no single row for {task['id']}")
            ticked.append(task["id"])
    if ticked:
        for module, _, chunk, info, _ in rows:
            if chunk is not None and any(task["id"] in ticked for task in chunk["tasks"]):
                chunk["path"].write_text("\n".join(chunk["lines"]) + "\n", encoding="utf-8")
        todo_path.write_text(todo, encoding="utf-8")
    return ticked


def from_root(path):
    """A path as typed from the main checkout: ../omatik-worktrees/tools."""
    try:
        return os.path.relpath(path, ROOT)
    except ValueError:
        return str(path)


def show(name, chunk, info, report, action, why):
    """One row of the table."""
    tasks = chunk["tasks"]
    left = [task["id"] for task in tasks if not task["done"]]
    if info["path"]:
        place = from_root(Path(info["path"]).resolve())
    else:
        place = f"feature/{name}, no worktree" if info["branch"] else "-"
    said = "-"
    if report:
        state = report.get("state", "no state line")
        said = state
        if state not in STATES:
            fail(f"tasks/lanes/{name}.md: its state is {state!r}, not one of {', '.join(STATES)}")
        if state == "building" and report.get("task"):
            said += f" ({report['task']})"
        elif state == "stopped" and report.get("reason"):
            said += f": {report['reason'][:40]}"
    return [name, f"{len(tasks) - len(left)}/{len(tasks)}", left[0] if left else "-",
            place, said, (f"{action}: {why}" if why else action)[:70]]


def check(name, chunk, info, report, merged):
    """What does not add up for one module."""
    if name in merged:
        return
    commits = info["ids"] + info["on_main"]
    for task in chunk["tasks"]:
        if task["done"] and task["id"] not in commits:
            note(f"{name}: {task['id']} is ticked and no commit names it")
    if info["unnamed"]:
        plural = "s" if info["unnamed"] > 1 else ""
        note(f"{name}: {info['unnamed']} commit{plural} on feature/{name} name no task: "
             f"read git log main..feature/{name}")
    if info["in_main"]:
        note(f"{name}: feature/{name} is in main and its checkpoint rows are not ticked")
    if not info["path"] and (WORKTREES / name).exists():
        note(f"{name}: a folder sits at {from_root(WORKTREES / name)} and is not a worktree")
    if report:
        for task_id in [part.strip() for part in report.get("done", "").split(",") if part.strip()]:
            if task_id not in {task["id"] for task in chunk["tasks"]}:
                fail(f"tasks/lanes/{name}.md: its done line names {task_id}, not a task of {name}")
            elif task_id not in commits:
                fail(f"tasks/lanes/{name}.md: it says {task_id} is done and no commit names it")


def main(argv):
    if not (ROOT / "SPEC.md").is_file() or not TASKS.is_dir():
        sys.exit("run me in the main checkout, where SPEC.md and tasks/ are")
    names = [name for name, _ in read_spec()]
    if not names:
        sys.exit("SPEC.md: its status table was not found")
    for argument in argv:
        if argument != "--tick" and argument not in names:
            fail(f"no such module: {argument}")
    shown = [argument for argument in argv if argument in names]

    chunks = {name: read_chunk(name, names) for name in names}
    merged = {name for name in names if chunks[name] and chunks[name]["merged"]}
    rows = []
    for name, approved in read_spec():
        if chunks[name] is not None:
            ids = {task["id"] for task in chunks[name]["tasks"]}
            rows.append([name, approved, chunks[name], read_git(name, ids), read_report(name)])
    ticked = tick(rows, merged) if "--tick" in argv else []
    for name, approved, chunk, info, report in rows:
        if name not in merged:
            check(name, chunk, info, report, merged)
            behind = [task["id"] for task in chunk["tasks"]
                      if not task["done"] and task["id"] in info["ids"] + info["on_main"]]
            if behind and "--tick" not in argv:
                note(f"to tick: {name} {', '.join(behind)} (--tick does it)")

    table, actions, asks = [], {}, []
    for name, approved, chunk, info, report in rows:
        if shown and name not in shown:
            continue
        action, why = decide(name, approved, chunk, info, report, merged)
        actions[name] = action
        table.append(show(name, chunk, info, report, action, why))
        for task in chunk["tasks"]:
            if task["ask"] and not task["done"]:
                asks.append(task["id"])

    for message in FAILS:
        print(f"FAIL {message}")
    head = ["module", "tasks", "next", "branch or worktree", "report", "what to do"]
    widths = [max(len(row[column]) for row in [head] + table) for column in range(6)]
    for row in [head] + table:
        print("  ".join(cell.ljust(widths[column]) for column, cell in enumerate(row)).rstrip())
    total = sum(len(row[2]["tasks"]) for row in rows)
    done = sum(task["done"] for row in rows for task in row[2]["tasks"])
    approved = sum(1 for row in rows if DATE.search(row[1]))
    print(f"{total} tasks in {len(rows)} modules: {done} ticked, {len(merged)} merged, "
          f"{approved} specs approved with a date")
    print("ask first, in tasks not yet ticked: " + (", ".join(asks) or "none"))
    summary = [f"{words}: {' '.join(name for name, action in actions.items() if action == key)}"
               for key, words in GROUPS
               if any(action == key for action in actions.values())]
    print("; ".join(summary) or "nothing to do")
    for message in NOTES:
        print(message)
    if ticked:
        print(f"ticked in the chunks and in tasks/todo.md: {', '.join(ticked)}")
    return 1 if FAILS else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
