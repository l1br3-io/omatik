#!/usr/bin/env python3
"""Checks lanes.py on a throwaway copy of the planning files.

    python3 .agents/skills/parallel-build/scripts/test_lanes.py

Run it in the main checkout. It copies SPEC.md, every SPEC-<id>.md and tasks/
into a temporary git repository, sets the copy back to nothing approved and
nothing ticked, walks the modules through what a run does (start, tick,
green, merge, wait, stop), and compares what lanes.py prints
with what is expected. tasks/check-plan.py runs there too after the first
tick, when it is there. The copy is removed afterwards, and nothing in the
checkout is touched.

The exit code is 1 when a check fails.
"""

import hashlib
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

LANES = Path(__file__).resolve().parent / "lanes.py"
CHECKOUT = Path.cwd().resolve()
IDENTITY = ["-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid"]
FAILS = []
HOME = None


def expect(condition, label, output=""):
    """One check. A failure prints what it was judged on."""
    print(("ok: " if condition else "FAIL: ") + label)
    if not condition:
        FAILS.append(label)
        print(output[-900:])


def git(where, *args):
    """One git command in the copy."""
    return subprocess.run(["git", *IDENTITY, *args], cwd=where, check=True,
                          capture_output=True, text=True)


def lanes(*args):
    """lanes.py in the copy: its exit code and all it printed."""
    done = subprocess.run([sys.executable, str(LANES), *args], cwd=HOME,
                          capture_output=True, text=True)
    return done.returncode, done.stdout + done.stderr


def line(module, output):
    """The table row of one module, with single spaces; "" when it is not shown."""
    for row in output.splitlines():
        if row.startswith(module + " "):
            return " ".join(row.split())
    return ""


def rewrite(name, old, new):
    """Replaces text once in one planning file of the copy."""
    path = HOME / name
    text = path.read_text(encoding="utf-8")
    if old not in text:
        sys.exit(f"the copy of {name} does not hold {old!r}")
    path.write_text(text.replace(old, new, 1), encoding="utf-8")


def approve(module, date="2026-12-10"):
    """What the owner does: a date in the row's Approved on cell."""
    path = HOME / "SPEC.md"
    lines = path.read_text(encoding="utf-8").splitlines()
    for index, row in enumerate(lines):
        if row.startswith(f"| `{module}` |"):
            lines[index] = f"{row.rsplit('|', 2)[0]}| {date} |"
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def merged_by_hand(module):
    """What the coordinator ticks after a merge: the chunk's merge row."""
    rewrite(f"tasks/{module}.md", f"- [ ] `feature/{module}` is merged into",
            f"- [x] `feature/{module}` is merged into")


def tick_by_hand(module, task_id):
    """A tick that no commit backs: every acceptance bullet of one task."""
    path = HOME / "tasks" / f"{module}.md"
    before, heading, after = path.read_text(encoding="utf-8").partition(f"## Task {task_id}:")
    block, marker, rest = after.partition("**Verify:**")
    path.write_text(before + heading + block.replace("- [ ] ", "- [x] ") + marker + rest,
                    encoding="utf-8")


def worktree(module):
    """The commands the skill uses to resolve a worktree: new, or from a branch."""
    path = HOME.parent / "omatik-worktrees" / module
    if git(HOME, "branch", "--list", f"feature/{module}").stdout.strip():
        git(HOME, "worktree", "add", "-q", str(path), f"feature/{module}")
    else:
        git(HOME, "worktree", "add", "-q", "-b", f"feature/{module}", str(path), "main")
    return path


def commit(where, name, subject, content=None):
    (where / name).write_text(content or name + "\n", encoding="utf-8")
    git(where, "add", name)
    git(where, "commit", "-q", "-m", subject)


def report(module, state, **fields):
    """A lane report as references/lane.md asks for it: one line per field."""
    fields = {"lane": module, "state": state, "task": "none", "done": "none",
              "head": "0f0f0f0", "gate": "pending", "flagged": "none",
              "walk": "none", "reason": "none", **fields}
    (HOME / "tasks" / "lanes").mkdir(exist_ok=True)
    (HOME / "tasks" / "lanes" / f"{module}.md").write_text(
        "".join(f"{key}: {value}\n" for key, value in fields.items()), encoding="utf-8")


def unreport(module):
    """What the coordinator does after a merge: the report goes."""
    (HOME / "tasks" / "lanes" / f"{module}.md").unlink()


def merge_by_hand(module):
    """What the coordinator does at the gate, with the commands of the skill."""
    git(HOME, "merge", "--no-ff", "-q", f"feature/{module}")
    git(HOME, "worktree", "remove", str(HOME.parent / "omatik-worktrees" / module))
    git(HOME, "branch", "-d", "-q", f"feature/{module}")
    merged_by_hand(module)


def digest(root):
    """One hash over SPEC.md and every file under tasks/ of one folder."""
    hasher = hashlib.sha256()
    files = sorted(path for path in (root / "tasks").rglob("*") if path.is_file())
    for path in [root / "SPEC.md"] + files:
        hasher.update(str(path.relative_to(root)).encode())
        hasher.update(path.read_bytes())
    return hasher.hexdigest()


def pristine(home, names):
    """The copy before anything was approved or ticked, whatever the checkout holds.

    The checkout's files change as the build goes on: specs get a date, and
    tasks and merges get ticked. The walk below starts from none of that, so
    it sets that state up itself instead of trusting the checkout to be new.
    """
    path = home / "SPEC.md"
    lines = path.read_text(encoding="utf-8").splitlines()
    at_table = False
    for index, row in enumerate(lines):
        if row.startswith("| Module | Spec | Chunk | Status |"):
            at_table = True
        elif at_table:
            if not row.startswith("|"):
                at_table = False
            elif row.startswith("| `"):
                lines[index] = f"{row.rsplit('|', 2)[0]}| not yet |"
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    for name in [f"{module}.md" for module in names] + ["todo.md"]:
        chunk = home / "tasks" / name
        chunk.write_text(re.sub(r"(?m)^- \[[xX]\] ", "- [ ] ", chunk.read_text(encoding="utf-8")),
                         encoding="utf-8")


def build(names):
    """A copy of the planning files, as a git repository on main, nothing approved or ticked."""
    work = Path(tempfile.mkdtemp(prefix="omatik-lanes-test.")).resolve()
    home = work / "omatik"
    (home / "tasks").mkdir(parents=True)
    for name in ["SPEC.md"] + [path.name for path in sorted(CHECKOUT.glob("SPEC-*.md"))]:
        shutil.copy(CHECKOUT / name, home / name)
    for path in sorted((CHECKOUT / "tasks").glob("*.md")):
        shutil.copy(path, home / "tasks" / path.name)
    if (CHECKOUT / "tasks" / "check-plan.py").is_file():
        shutil.copy(CHECKOUT / "tasks" / "check-plan.py", home / "tasks" / "check-plan.py")
    pristine(home, names)
    git(home, "init", "-q", "-b", "main")
    git(home, "add", ".")
    git(home, "commit", "-q", "-m", "chore: the planning files")
    return work, home


def walk_the_run(names):
    """Nothing approved, then the modules through every state a run goes through."""
    code, out = lanes()
    expect(code == 0 and all(line(name, out).endswith("hold: spec not approved")
                             for name in names), "nothing approved: every module is on hold", out)
    expect("ask first, in tasks not yet ticked: sc-2, sc-5" in out,
           "the two install tasks are found", out)

    code, out = lanes("tools")
    expect(code == 0 and line("tools", out).endswith("hold: spec not approved")
           and line("events", out) == "", "a named module limits the table", out)
    code, out = lanes("nosuch")
    expect(code == 1 and "FAIL no such module: nosuch" in out, "an unknown name fails", out)

    approve("events")
    code, out = lanes()
    expect(line("events", out).endswith("hold: ev-1 waits for scaffold"),
           "a module waits for the module its first task names", out)
    approve("scaffold")
    code, out = lanes()
    expect(line("scaffold", out) == "scaffold 0/14 sc-1 - - start",
           "an approved module with nothing built starts", out)

    scaffold = worktree("scaffold")
    commit(scaffold, "first.txt", "chore: the repository (sc-1)")
    code, out = lanes()
    expect(code == 0 and "to tick: scaffold sc-1 (--tick does it)" in out
           and line("scaffold", out) == "scaffold 0/14 sc-1 ../omatik-worktrees/scaffold - resume",
           "a commit on the branch names a task that waits to be ticked", out)
    expect("- [ ] `git check-ignore SPEC.md" in (HOME / "tasks/scaffold.md").read_text(),
           "a plain run ticks nothing")

    code, out = lanes("--tick")
    chunk = (HOME / "tasks/scaffold.md").read_text(encoding="utf-8")
    block = chunk.split("## Task sc-1:", 1)[1].split("**Verify:**", 1)[0]
    todo = (HOME / "tasks/todo.md").read_text(encoding="utf-8")
    expect(code == 0 and "ticked in the chunks and in tasks/todo.md: sc-1" in out
           and line("scaffold", out) == "scaffold 1/14 sc-2 ../omatik-worktrees/scaffold - resume",
           "--tick ticks what the log shows", out)
    expect(block.count("- [x] ") == 3 and "- [ ] " not in block,
           "the three acceptance bullets of sc-1 are ticked", block)
    expect("- [x] sc-1: the repository" in todo and "- [ ] sc-2: the workspace" in todo,
           "the todo row of sc-1 is ticked and the next one is not", todo)
    before = digest(HOME)
    code, out = lanes("--tick")
    expect(code == 0 and "ticked in" not in out and digest(HOME) == before,
           "a second --tick changes nothing", out)
    if (HOME / "tasks" / "check-plan.py").is_file():
        done = subprocess.run([sys.executable, "tasks/check-plan.py"], cwd=HOME,
                              capture_output=True, text=True)
        expect(done.returncode == 0, "check-plan.py passes with a ticked task",
               done.stdout + done.stderr)

    commit(scaffold, "wip.txt", "wip")
    code, out = lanes()
    expect("scaffold: 1 commit on feature/scaffold name no task" in out,
           "a commit that names no task is pointed out", out)

    report("scaffold", "green", done="sc-1, zz-9", gate="passed")
    code, out = lanes()
    expect(code == 1 and "its done line names zz-9, not a task of scaffold" in out,
           "a report naming a task that is not in the chunk fails", out)
    report("scaffold", "green", done="sc-1, sc-2", gate="passed")
    code, out = lanes()
    expect(code == 1 and "it says sc-2 is done and no commit names it" in out,
           "a report calling a task done without a commit fails", out)
    report("scaffold", "paused")
    code, out = lanes()
    expect(code == 1 and "its state is 'paused'" in out, "an unknown report state fails", out)
    report("scaffold", "green", done="sc-1", gate="passed")
    code, out = lanes()
    expect(code == 0 and line("scaffold", out).endswith(" green merge")
           and "merge now: scaffold" in out,
           "a green lane on a branch that holds main merges now", out)

    merge_by_hand("scaffold")
    unreport("scaffold")
    code, out = lanes()
    expect(line("scaffold", out) == "scaffold 1/14 sc-2 - - done"
           and line("events", out).endswith(" start"),
           "a ticked merge row makes the module done and the next one ready", out)

    events = worktree("events")
    commit(events, "event.txt", "feat: write one line, read it back (ev-1)")
    lanes("--tick")
    report("events", "stopped", task="ev-2", done="ev-1",
           reason="ev-2: the field set test cannot pass")
    code, out = lanes()
    expect(code == 0 and " hold: stopped: ev-2: the field set test" in line("events", out),
           "a stopped lane is held with its reason", out)

    approve("instructions")
    approve("hooks")
    merged_by_hand("cli")
    code, out = lanes()
    expect(line("instructions", out).endswith(" start") and line("hooks", out).endswith(" start"),
           "two modules that need only cli both start", out)
    hooks = worktree("hooks")
    for number, title in ((1, "the table"), (2, "one hook"), (3, "the time limit"),
                          (4, "the adapter")):
        commit(hooks, f"hk{number}.txt", f"feat: {title} (hk-{number})")
    lanes("--tick")
    report("hooks", "waiting", task="hk-5", done="hk-1, hk-2, hk-3, hk-4",
           reason="hk-5 needs instructions merged")
    code, out = lanes()
    expect(line("hooks", out).endswith("hold: hk-5 waits for instructions"),
           "a task inside a chunk waits for its module", out)
    instructions = worktree("instructions")
    commit(instructions, "instructions.txt", "feat: the directories (in-1)")
    lanes("--tick")
    report("instructions", "green", done="in-1", gate="passed")
    merge_by_hand("instructions")
    unreport("instructions")
    code, out = lanes()
    expect(line("hooks", out).endswith(" resume"),
           "the waiting lane resumes once the other module merged", out)

    approve("core")
    merged_by_hand("events")
    merged_by_hand("core")
    for module in ("provider-openai", "tools", "policy", "store"):
        approve(module)
    code, out = lanes()
    expect(all(line(name, out).endswith(" start") for name in
               ("provider-openai", "tools", "policy", "store")),
           "the four adapters start together after core", out)

    tools = worktree("tools")
    commit(tools, "tools.txt", "feat: the crate's shape (tl-1)")
    lanes("--tick")
    commit(HOME, "main-moves.txt", "chore: another lane merged")
    report("tools", "green", done="tl-1", gate="passed")
    code, out = lanes()
    expect(line("tools", out).endswith(" green sync")
           and "take main in, then merge: tools" in out,
           "a green lane behind main takes main in first", out)
    git(tools, "merge", "--no-ff", "--no-commit", "main")
    git(tools, "commit", "-q", "--no-edit")
    code, out = lanes()
    expect(line("tools", out).endswith(" green merge"), "the lane that took main in merges now", out)
    git(HOME, "merge", "--no-ff", "-q", "feature/tools")
    code, out = lanes()
    expect("tools: feature/tools is in main and its checkpoint rows are not ticked" in out,
           "a merge without its ticked rows is pointed out", out)
    merged_by_hand("tools")

    policy = worktree("policy")
    commit(policy, "shared.txt", "feat: the pattern matcher (pl-1)", "from the lane\n")
    commit(HOME, "shared.txt", "feat: main changes the same file", "from main\n")
    before_head = git(policy, "rev-parse", "HEAD").stdout
    clash = subprocess.run(["git", *IDENTITY, "merge", "--no-ff", "--no-commit", "main"],
                           cwd=policy, capture_output=True, text=True)
    git(policy, "merge", "--abort")
    expect(clash.returncode != 0 and git(policy, "status", "--porcelain").stdout == ""
           and git(policy, "rev-parse", "HEAD").stdout == before_head,
           "a conflicted take of main leaves the branch as it was", clash.stderr[-300:])

    tick_by_hand("serve", "sv-1")
    report("store", "building", task="st-1")
    (HOME.parent / "omatik-worktrees" / "mcp").mkdir()
    code, out = lanes()
    expect("serve: sv-1 is ticked and no commit names it" in out,
           "a ticked task without a commit is pointed out", out)
    expect(line("store", out).endswith("resume: its report says a lane is building"),
           "a report that says building asks whether a run is live", out)
    expect("omatik-worktrees/mcp and is not a worktree" in out,
           "a folder where a worktree should be is pointed out", out)


def main():
    global HOME
    spec = (CHECKOUT / "SPEC.md").read_text(encoding="utf-8")
    names = re.findall(r"(?m)^\| `([a-z-]+)` \| \[SPEC-", spec)
    if len(names) != 13:
        sys.exit(f"SPEC.md names {len(names)} modules in its status table, not 13")
    untouched = digest(CHECKOUT)
    work, HOME = build(names)
    try:
        walk_the_run(names)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    expect(digest(CHECKOUT) == untouched, "the planning files of the checkout are untouched")
    print(f"{len(FAILS)} failed" if FAILS else "all checks passed")
    return 1 if FAILS else 0


if __name__ == "__main__":
    sys.exit(main())
