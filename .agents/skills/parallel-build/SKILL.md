---
name: parallel-build
description: Runs /build on several modules at once, one background agent (a lane) per module in its own git worktree, starting each module when the Dependencies lines of the chunks say it is ready, and finds, creates, resumes and removes each worktree. Use when the owner asks to build modules in parallel or in lanes, to run more than one module at a time, to resume a lane, or to merge green lanes.
---

# Parallel build

You are the **coordinator**. Each module gets one **lane**: a background
subagent that runs `/build`'s autonomous procedure for that module in the
module's own git worktree. Lanes build at the same time. You read their
reports, tick the planning files and merge. Everything a lane makes stays on
its branch until the owner says merge.

Load `git-workflow-and-versioning` first: the branches, the merges and the
commits follow it.

## The run is headless

- You ask at two points only, through the question tool: before the first
  lane starts (step 3) and at a gate (step 7). No answer is a stop: nothing
  starts, nothing merges, and you report.
- A lane never asks. What would be its question is a stop in its report.
- A walk is never run. A lane lists an acceptance row that needs one in its
  report; the row stays open, and you name it in the summary.
- A worktree is changed by its lane only. You work in the main checkout.

## What a lane is

Checked on 2026-12-09 in ZCode. Another harness may start a lane
differently; the steps are the same.

- A lane is a subagent with every tool (ZCode: `general-purpose`), started
  with the `Agent` tool. Several in one message run at the same time, in the
  background, and each one's ending re-invokes you.
- A lane's shell starts again in the main checkout on every call. So a lane
  begins every shell command with `cd <worktree> &&` (a subagent was run to
  see it), and you check the main checkout after each report.
- A lane inherits the session's permission mode, and a lane waiting for a
  permission never ends, so it never reports (read in ZCode's code, not
  run). A run is headless only in Autonomous mode (it still stops before a
  dangerous shell command) or Full access. You can neither read nor set the
  mode: you ask.
- Sessions and scheduled jobs start in a mode that asks before it changes
  anything (read, not run), so they cannot be lanes.

## The pieces

| Piece | Where | What it is |
|---|---|---|
| The table | `python3 .agents/skills/parallel-build/scripts/lanes.py --tick` | One row per module with what to do next; ticks what the log shows |
| The lane brief | `references/lane.md` | What a lane does. The lane reads it itself |
| The report | `tasks/lanes/<module-id>.md` | A lane's state, the tasks it committed, its reason |
| The worktree | `../omatik-worktrees/<module-id>`, on `feature/<module-id>` | Created by you, removed after the merge |
| The test | `python3 .agents/skills/parallel-build/scripts/test_lanes.py` | Runs the table through every state on a copy of the planning files |

## Step 1: read the arguments

Arguments received: `$ARGUMENTS`

| Typed | What runs |
|---|---|
| nothing | every module whose spec is approved with a date and whose first open task is ready |
| `<module-id>` and more | only those. One named without an approved spec is held and named |
| `merge` | the owner's word: the green lanes merge now, and this run merges on its own from here |

Done when you have the module ids, or `merge`.

## Step 2: read the table

From the main checkout:

```
python3 .agents/skills/parallel-build/scripts/lanes.py --tick <module-id> ...
```

Each row ends in what to do: `start`, `resume`, `take main in, then merge`,
`merge`, `merged`, or `hold` with a reason. With `--tick` every task a commit
names is ticked in its chunk and in `tasks/todo.md`.

- A `FAIL` line names what to correct first, as a report that claims a task
  no commit holds.
- A commit that names no task comes from a branch built by plain `/build`:
  read `git log main..feature/<id>`, and tick by hand the tasks those commits
  finished.

Done when you can say, for each module of the run, which of the six it is.

## Step 3: ask once, before the first lane starts

One call of the question tool, with each question that applies:

| When | Ask | Answers |
|---|---|---|
| always, unless the owner confirmed the mode earlier in this conversation | A lane never reports when it waits for a permission. Is this session in Autonomous mode or Full access? | Autonomous mode (recommended) · Full access · Not on: stop |
| the table's `ask first` line names a task of a module about to start | These tasks change this machine: `<task ids>`. May they run? | Yes · No: hold their modules |
| a row says a report claims a lane is building | Is a run still building in `<module ids>`? | No run is live: resume them · A run is live: leave them |

No answer is a stop: nothing starts. Show the table and what the run would do.

Done when you have the answers, or have stopped.

## Step 4: give each module its worktree

For every module the table says `start` or `resume`:

```
git branch --list feature/<id>
git worktree add -b feature/<id> ../omatik-worktrees/<id> main   # neither a branch nor a worktree
git worktree add ../omatik-worktrees/<id> feature/<id>            # the branch, no worktree
```

A worktree already on the branch stays as it is, uncommitted changes
included: the lane keeps the unfinished task it finds there.

Done when the table shows a worktree for each of them.

## Step 5: start the lanes

One `Agent` call per lane, all in one message, so they run at the same time.
The prompt is one line, with the absolute paths and what the owner answered:

```
Read <main checkout>/.agents/skills/parallel-build/references/lane.md and follow it
for module `tools`, mode build. The main checkout is <its absolute path>.
The worktree is <its absolute path>. The owner said yes to: sc-2, sc-5.
```

Then end your turn with one line per lane. A lane's ending starts you again
at step 6.

Done when every lane is started and your last message lists them.

## Step 6: each time a lane has ended

1. `git status --porcelain` in the main checkout prints nothing. Anything it
   lists was not written by you: name the files, start no lane, and report.
   The owner decides what happens to them.
2. Run the table with `--tick`.
3. Write the module's `Status` cell in `SPEC.md`: `building in
   ../omatik-worktrees/<id>: N of M tasks committed`, or `green, waiting for
   the owner's word`.
4. Act on the report:

| The report says | The lane | You |
|---|---|---|
| `green` | committed every task, and the gate passed on a branch that holds `main` | step 7 |
| `waiting` | stopped at a task whose `Dependencies:` names a module not merged | nothing now. When that module merges the table says `resume`: start the lane again, mode `build` |
| `stopped` | met something it would have had to ask | hold it. Its reason goes in the summary. The owner starts it again by naming the module |
| `building` | ended without a final state: it ran out of context or failed | start it once more, mode `build`. The second time, hold it and report |

Done when every report is handled. Then back to step 2 for the modules newly
`start`, `resume` or `merge`.

## Step 7: the gate, for each green lane

Ask through the question tool, once for the lanes green now, unless the
owner already released this run (the release lasts this conversation). Name
with it what their reports flag. A file a lane left uncommitted is the
owner's to place, and until it is placed the worktree cannot be removed:

> `tools` is green: 7 of 7 tasks committed, gate passed. It flagged an
> untracked `Cargo.lock`. Merge?

- **Merge and continue on your own.** These merge now, and every later green
  lane of this run merges without asking.
- **Merge these, then ask again.** The lanes green now merge. The next gate
  asks.
- **Stop here.** Nothing merges and nothing more is asked in this run.
  Running lanes finish and wait green. No lane starts.

No answer counts as "Stop here". The green lanes wait for `/parallel-build
merge`.

Then, for each green module in the table's order, one at a time:

1. The row says `take main in, then merge`: start the lane again, mode
   `sync`. Its green report carries on. Its stopped report holds it.
2. In the main checkout, `git status --porcelain` prints nothing and
   `git branch --show-current` prints `main`. Then:

   ```
   git merge --no-ff feature/<id>
   git worktree remove ../omatik-worktrees/<id>
   git branch -d feature/<id>
   ```

3. Tick what the merge made true: the module's checkpoint rows in its chunk
   and in `tasks/todo.md`, with the merge commit's short id in the merge row
   (`git rev-parse --short HEAD`). Set its `Status` cell in `SPEC.md` to
   `done <date>`. Remove its report.
4. A check that does not hold, or a command that fails, ends the merging for
   that module: report what it printed and leave the rest as it is. A
   refused `git worktree remove` means the worktree holds changes a lane
   left; they are the owner's call.

A checkpoint row that needs a walk, or the answer to open question 13, stays
open and goes in the summary.

Done when the table shows every green lane as `merged`, or held with its
reason.

## Step 8: the summary

When no lane is running and nothing can start, give one line per module:
merged, with its merge commit; green and waiting; waiting for a module;
stopped or held, with the reason. Then the walk rows, the questions for the
owner, and how to go on: `/parallel-build merge`, `/parallel-build <id>`.
