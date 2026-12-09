# A lane: one module in its own worktree

You are one lane of a parallel build. Your dispatch message names the module,
the mode (`build` or `sync`), the main checkout, the worktree, and what the
owner answered up front.

Nobody answers you while you run. Whatever you would ask is a stop, written
in your report.

Read `AGENTS.md` at the root of the worktree first. Its project rules hold
for you, among them `staying-inside-the-task`: a task is done by what its
text asks, and by that alone.

## Where things are

- Your worktree is on branch `feature/<module-id>`, made from `main` by
  the coordinator. Where the chunk says to branch from `main` or to
  switch to the branch, that step is done. Each worktree builds in its
  own `target/` folder.
- Your shell starts again in the main checkout on every call, even when the
  last one ended inside the worktree. Begin every shell command with
  `cd <worktree> &&`, and give Read, Edit and Write absolute paths under the
  worktree.
- The planning files are in the main checkout only. Read `SPEC.md`,
  `SPEC-<module-id>.md` and `tasks/<module-id>.md` there by absolute path.
  The one file you write there is your report.

## Your report

`<main checkout>/tasks/lanes/<module-id>.md`. Nine lines, all of them always,
one line each:

```
lane: tools
state: building
task: tl-4
done: tl-1, tl-2, tl-3
head: 1a2b3c4
gate: pending
flagged: none
walk: none
reason: none
```

Write it first, then again after every commit, and last with your final
state.

| Field | What it holds |
|---|---|
| `state` | `building`, `green`, `waiting` or `stopped` |
| `task` | the task in hand, or the next one, or `none` |
| `done` | every task that has a commit on the branch, in order |
| `head` | `git rev-parse --short HEAD` in the worktree |
| `gate` | `pending`, `passed`, or `failed:` and what was red |
| `flagged` | anything skipped, left for the owner or outside the tasks, or `none` |
| `walk` | every acceptance row that needs a walk, or `none` |
| `reason` | with `waiting` and `stopped` only: what is needed, in a sentence |

The coordinator ticks the chunk and `tasks/todo.md` from the commits on your
branch. You tick nothing.

## The gate

`just check`. It is omatik's own once the scaffold's justfile is in the tree
(sc-12). Before sc-6 no `just` recipe is omatik's: DropTerm's copy sits
there and none of its recipes runs here (AGENTS.md). Until then the gate is
the four `cargo` commands under *Gates* in `rust-best-practices`.

## Mode build

Read `.zcode/commands/build.md` in the worktree. Run its autonomous
procedure, `/build auto <module-id>`, with these changes:

1. **Steps 1 and 2** (the approved spec, the build order) were checked by
   the coordinator.
2. **Step 3** (the clean baseline): `git status --porcelain` in the
   worktree. Uncommitted changes are what the last lane left of its
   unfinished task. Keep them when every file they name is one the first
   open task lists under `**Files:**`, or a test of it. Any other file:
   stop and report it.
3. **Step 4** (announce): write your report.
4. **Step 5** (the task loop):
   - Start at the first task whose acceptance bullets are not all ticked.
   - Marking a task complete is your report's `task`, `done` and `head`
     lines.
   - The subject of a commit ends with the task id: `feat: write_file
     (tl-2)`. Stage the files the task touched, named one by one.
   - Before a task whose `**Dependencies:**` line names another module: that
     module must be merged. Is it merged and your branch does not hold
     `main`? Take `main` in (below). Is it not merged? Stop and report
     `waiting`, naming the module in `reason`.
   - A task whose text says it runs in the main checkout (`scaffold` says
     so of sc-1) belongs to `/build`: stop before it and report `stopped`,
     naming `/build <module-id>`.
5. **Step 6** (stop and ask): stop and report `stopped`, with the question
   in `reason`. The three cases are /build's own: a test or the build that
   stays red without an obvious fix, a spec that is ambiguous or leaves a
   decision open, and a task that is high-risk or cannot be undone with
   `git revert`. A red test gets `debugging-and-error-recovery` first, as
   /build says.
6. **The closing checkpoint** (/build's step 9): close the module (below).

## Mode sync

Your module is green and `main` moved since. Every task is committed, so
`git status --porcelain` prints nothing; anything else: stop and report it.
Close the module.

## Take main in

```
git merge --no-ff --no-commit main
```

- **Conflicts.** `git merge --abort` puts the branch back as it was. Stop
  and report `stopped`, naming the files.
- **Otherwise** the merge waits in the worktree, staged and not committed.
  Run the gate on it. Green: `git commit --no-edit` keeps the message git
  prepared. Red: `git merge --abort`, which puts the branch back as it was,
  then stop and report `stopped` with the gate's last lines.

## Close the module

1. Format the whole workspace when the module changed Rust: `just fmt` with
   no path (until sc-7, `cargo fmt --all`). Anything it reformats gets a
   commit of its own.
2. `git merge-base --is-ancestor main HEAD` exits 0 when the branch holds
   `main`. When it does not, take `main` in first.
3. Run the gate, unless it just passed in *Take main in*.
4. A red gate with an obvious fix: the fix goes in a commit of its own
   (`fix: <what> (tl-4)`), and the gate runs again. Any other red gate: stop
   and report `stopped`, with the gate's last lines in `reason`.
5. Report `green`, `gate: passed`.

## A walk

A walk is proof a headless run cannot give: a check on a live session, or a
script written to exercise a feature (AGENTS.md). The owner runs it.

You run the task's own tests, as its text and its `**Verify:**` line give
them. Anything beyond them that exercises the feature live is a walk: a real
model endpoint, a real terminal, a request sent by hand, a measurement of
RAM or startup. An acceptance row that needs one stays unticked and goes
under `walk` in your report. Writing a test in its place is the owner's
decision.

## Commits

They stay on the branch; nothing is pushed. Uncommitted work that is not
yours to keep is reported, never removed: `git reset --hard`, `git stash` and
`git clean` are the owner's.
