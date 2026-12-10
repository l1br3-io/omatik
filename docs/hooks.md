# Hooks

A hook is your own script that omatik runs at a fixed moment of a run.
Hooks live in `omatik.toml` in a `[[hooks]]` table, which the
[configuration page](config.md) holds; this page says what a hook is
given, what its exit code means, and what the run does with what it
says. A hook can stop an action the rules allowed. It can never allow
what a rule denied: hooks are never asked about a call the policy
already denied.

**A hook named in `omatik.toml` runs with no question asked — the ones
at `run_started` before anything else of the run — so read that file
before a run starts in a repository that is not yours.**

## The four moments

| Moment | When it runs | Can block |
|---|---|---|
| `run_started` | After `run.started` | No |
| `before_tool` | After the permission check allowed a call | Yes |
| `after_tool` | After `tool.result` | No |
| `run_finished` | Before `run.completed`, once the run has started — a run that completed, failed or hit its turn limit asks them; a cancelled run asks none | No |

Several hooks may share a moment; they run one after another, in the
order of the file. At `before_tool`, the first block ends the matter:
the call is denied and the hooks after it are not run. At the three
moments that cannot block, every hook of the moment runs — and there,
exit 2 is an error, not a block. A run that fails asks its hooks at
`run_finished` before its last two events, so a hook that cleans up
after a run runs after a failed one too; the core page says the same
in the order of a run.

When the run is cancelled, a hook that is running is ended, and no hook
after it at that moment runs; none of the `run_finished` hooks starts.

## What a hook is given

- The hook runs as `/bin/sh -c <command>`, in the run's working
  directory.
- Its standard input is one JSON object: `event` (the moment, spelled
  as the table spells it), `run` (the run's id), `cwd` (the run's
  working directory), and at the two tool moments `tool` and
  `arguments` (the call as the model asked it).

```json
{"event":"before_tool","run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","cwd":"/home/me/app","tool":"read_file","arguments":{"path":"notes.txt"}}
```

- It gets the same filtered environment a `shell` call gets: the
  variables of the run, minus every variable named in `[secrets] env`,
  minus both names a key may come under — `OMATIK_API_KEY` and
  `OPENAI_API_KEY` are both taken out, whichever one holds the key. A
  hook sees no secret in its environment.
- The arguments of the call it is asked about reach it as the model
  wrote them, not masked: a secret the model put into an argument is
  there. The core page says so in "The order of a run", in the
  paragraph after the steps that speaks of masking, where `Ask`,
  `Hooks` and `Policy` are handed the arguments; whatever leaves the
  machine through them is masked there.
- Its standard output goes nowhere. Its standard error is kept — the
  first and last ten thousand characters of it, with a note of what was
  left out in the middle — and nothing is shown while the hook runs.

A hook's output is kept as text and never parsed. What the run shows of
it is one `hook.ran` event per hook that ran: its command, its moment,
whether it blocked, its error if any, and how long it took.

## What a hook says

| Exit code | Meaning |
|---|---|
| 0 | Go on. Standard output is ignored |
| 2 | Block. Standard error is the reason, and the model gets it as the tool's result. Exit 2 can only block at `before_tool` |
| Any other code, a script that could not start, or one that hit the time limit | An error. It is reported in `hook.ran`, and the action goes on |

A block then shows as `tool.denied` with `by: "hook"`, and the model
gets the hook's own text as the tool's result — unless the run has been
cancelled meanwhile, in which case the block is in `hook.ran` and goes
no further: the run ends stopped, and the call is neither denied nor
run.

**A hook that fails lets the action through.** That is a decision, not
a given: in a pipeline, a broken guard would let everything by. It
follows the convention Claude Code documents for its own hooks.

## The time limit

A hook runs inside its own time limit: 30 seconds unless `timeout_s`
says another, at most 3,600 seconds. A hook that hits the limit is an
error, never a block, and is killed with everything it started: the
hook leads a process group of its own, and the whole group is killed —
including when the hook's own shell has ended but something it started
still holds its output open. The `hook.ran` event then says what was
killed. One case goes the other way: if the hook's own shell has
already ended with 2 when the limit lands, and only something it
started kept the hook open, the hook's own exit code decides, and it is
a block. One thing is beyond the kill: a child that leaves the process
group on purpose — it calls `setsid`, or `setpgid` to join another
group — is not reached by it. Each hook has its own limit, so nothing
bounds the sum over many hooks.

A run that is cancelled ends a hook that is running, the same way: an
error, never a block, and the group is killed with everything the hook
started — unless the hook's own shell had already ended with 2, in
which case its own exit code decides, and it is a block. This holds for
the first Ctrl-C. A second Ctrl-C ends omatik at once, and a hook still
running is not ended: nothing stops the processes it started, and its
time limit ends with omatik.

## Never allowed

A hook is asked only after the permission check allowed a call. A hook
can stop something the policy allowed, and it can never allow what the
policy denied: no exit code of any hook runs a call the rules said no
to.
