# The chat: omatik chat

The chat holds a session with the model, line by line: you type a
prompt, the answer streams as plain lines, and each question the
policy raises is asked of you. It is the command a person talks with.
Line-based, with the terminal's own scrollback: no full screen, and no
line editing beyond what the terminal itself does.

The settings it reads are on [Models](models.md), the rules on
[Configuration](config.md), and the events a run writes on
[Events](events.md).

## Starting

```
omatik chat
```

A usage error — no model set, settings that do not resolve, settings
that cannot make an agent — is one line on standard error and exit
code 2, before anything is written: no banner, no prompt. The warnings
of `omatik.toml` are written once, on standard error, before the
banner, the way `run` writes them.

The flags are the ones `run` takes, except `--format`:

| Flag | What it does |
|---|---|
| `--resume <run id>` | Begin the chain at that run's conversation |
| `--continue` | Begin the chain at the latest run started in this directory |
| `--max-turns <N>` | How many turns a run may take. 50 by default |
| `--policy <path>` | The policy file. `omatik.toml` in the working directory by default |
| `--model <name>`, `--base-url <url>` | The two model settings |
| `--cwd <dir>` | The session's working directory. The current directory by default |

A run that `--resume` or `--continue` names and cannot read back is
one line — `this run cannot be resumed: …` — and the session begins
from nothing all the same.

## The session

```
$ omatik chat
omatik chat. Type /help for the commands.
> why does cargo test fail?
cargo test fails because …
>
```

The prompt line is `> `. You type one line; the terminal does the
editing. The answer streams as plain text, a line written when it is
whole. Tool calls show as they do in text mode — in `> shell: cargo
test`, that first `>` marks a tool call, and is not the prompt — so do
errors, and a finished run's events give the last line its token
counts, and the cost when both prices are set in `omatik.toml`.

What a run's end writes, on top of its events:

- A run that ran to its end needs no line of the session's own: the
  answer was the end.
- A run stopped by Ctrl-C is followed by one line: `the run was
  stopped.`
- A run at its turn limit is followed by one line: `the run reached
  its turn limit.`
- A run that fails — the endpoint cannot be reached, for one — writes
  one line, `error: …`, with the reason.

After any of these the session stays at its prompt line, and the next
prompt starts a run resumed from the one that ended, failed and
stopped included: the model remembers the exchange. Each prompt is a
run of its own, saved on its own, and the hooks of `omatik.toml` run
at every prompt, `run.started` and `run_finished` included.

To a terminal, a control character in anything the session writes —
the model's text, a command printed after `shell:`, its own lines —
is written as JSON writes it, `\u001b` for ESC, except a line break
and a tab, so nothing in the text can move the cursor or read a line
reversed. The session writes to one stream, and that stream's being a
terminal decides; what is written on standard error (the warnings)
takes standard error's own care. To anything else, a file or a pipe,
the bytes go out as they came.

## Answering a question

When a rule asks, the question is the line in use:

```
? shell: cargo test
  y: allow once   n: deny   a: allow this same call for the rest of the session
```

The question line shows the call whole, as text mode shows it: for a
shell call, the command, and the directory and the time limit when
the call sets them — two calls that print the same line are the same
call. The arguments are masked like the events are, so a secret in an
argument does not reach it.

| Answer | What it does |
|---|---|
| `y` | Allows this call, once |
| `n` | Denies it, and the answer goes on |
| `a` | Allows this exact call — the same tool with the same arguments — whenever it comes back in this session |
| Ctrl-D, or a closed input | Denies it |

Anything else asks again. `a` lasts for this session only, and `/new`
forgets it along with the exchange: nothing is ever written to
`omatik.toml`. A call `a` remembers is allowed with the origin `ask`,
so its `tool.result` says `allowed_by: "ask"`.

## The commands

| Command | What it does |
|---|---|
| `/help` | Lists the commands |
| `/new` | Starts a new session: the model forgets the earlier exchange, `a` forgets what it remembered, and `/usage` starts at zero |
| `/usage` | The tokens and the cost of this session so far; with no price set, the tokens alone |
| `/quit` | Leaves |

A line that starts with `/` and is not one of the four commands is one
line — `that is not a command. /help lists the commands.` — and
nothing starts.

## Ctrl-C

A first Ctrl-C stops what is going on; a second one ends the process
at once, with exit code 130.

- While an answer streams, or while a question waits for its answer,
  the run ends `stopped`, nothing of a tool that was not allowed runs,
  and the session is back at its prompt line. What you type next is
  the next prompt.
- At the prompt line, with no run going, the session ends with exit
  code 130.

`/quit` and a closed input leave with exit code 0.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | `/quit`, or the input ended |
| 2 | A usage error before the session began |
| 130 | Ctrl-C at the prompt line, or a second Ctrl-C while the session is ending a run |
