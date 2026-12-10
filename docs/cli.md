# The command: omatik run

The command runs one prompt with the model, headless: the prompt goes
in, the model's answer or the run's events come out, and the exit code
says what happened. It is the command scripts and CI pipelines call.

With no `omatik.toml` the run goes by the defaults, once a model is
named: with `--model`, or `OMATIK_MODEL` or `OPENAI_MODEL` in the
environment. Without a model anywhere, the run stops with exit code 2.
The settings it reads are on [Models](models.md), the rules and the
prices on [Configuration](config.md), and the events it writes on
[Events](events.md).

## The command

```
omatik run "Why does cargo test fail?"
omatik run - < prompt.txt          # the prompt on standard input
omatik run < prompt.txt            # the same, with no argument
omatik run "…" > answer.txt 2> log.txt
```

The prompt is the argument. `-` reads the prompt from standard input,
and with no argument the prompt is standard input. A prompt that is
empty is a usage error: nothing ran.

## Flags

| Flag | What it does |
|---|---|
| `--format text` or `json` | `text` is the default |
| `--resume <run id>` | Begin from the conversation of that run |
| `--continue` | Begin from the latest run started in this directory |
| `--max-turns <N>` | How many turns a run may take. 50 by default |
| `--policy <path>` | The policy file. `omatik.toml` in the run's working directory by default |
| `--model <name>`, `--base-url <url>` | The two model settings |
| `--cwd <dir>` | The run's working directory. The current directory by default |

The run's working directory is made absolute before anything sees it: a
relative `--cwd` is joined onto the current directory. A `--cwd` that
names no directory stops the run before anything runs, with exit code 2
and one line on standard error that names the directory.

With `--resume`, the older run's conversation is read back from the
store and the run starts from it; the first event of the new run names
the older one in `resumed`, and a new prompt is still needed.
`--continue` does the same with the latest run started in the run's
working directory. With both flags, the run `--resume` names is the one
that continues. A run that cannot be found is a usage error. A run
that was resumed itself brings the runs it continues along, oldest
first; a run of that line which the store no longer has ends it
there, and so does a line edited into a loop.

## Text mode

Text mode is for a person. Standard output gets one thing: the model's
text, as it arrives. Standard error gets one line per happening:

```
> read_file {"path":"crates/omatik-tools/src/shell.rs"}
> shell: cargo test
? shell: cargo test needs an answer, and nobody is here to give one
error: nothing answers at 127.0.0.1:1
tokens: in 1304, out 150
```

`> <tool> <arguments>` for a call, with the arguments as JSON; for a
shell call, the command after `shell:`. A question that nobody is there
to answer is the `?` line. An error is one line. The last line gives
the token counts of the run, and the cost when both prices are set in
`omatik.toml` — dollars, to the six decimals a millionth of a dollar
names.

To a terminal, a control character other than a line break and a tab,
and a control of direction, are written as `\u` and four hex digits,
`\u001b` for ESC and `\u000d` for a carriage return — the text a model
writes, and a command printed after `shell:`. The controls of
direction are escaped because a line that holds one of them, U+202E,
reads reversed from where it stands in most terminals: a text can say
one thing and show another. The arguments of a tool call are JSON
already, and the whole line is escaped. To anything else, a file or a
pipe, the bytes go out as they came, so `omatik run > answer.txt` is
the exact answer — and `cat answer.txt` shows a terminal what the file
holds, the control characters themselves, as they are.

## JSON mode

Standard output gets the run's events, one JSON object per line, and
nothing else — the same bytes as the session file the store wrote for
that run. Standard error gets output when the exit code is 2, and for
one line that says a table of `omatik.toml` was ignored. The event
lines are on [Events](events.md).

## Exit codes

The exit codes are the events format's own, on
[Events](events.md#exit-codes):

| Code | Meaning | The run's last status |
|---|---|---|
| 0 | The run completed, and no tool call was denied | `completed`, with `denied` 0 |
| 1 | The run failed: the model endpoint could not be reached, or a fatal error came | `failed` |
| 2 | Usage error: bad arguments, no model set, a broken `omatik.toml`, nothing to resume | No run started |
| 3 | The run completed, but at least one tool call was denied | `completed`, with `denied` 1 or more |
| 4 | The run stopped at the turn limit | `limit` |
| 130 | Interrupted: Ctrl-C, or a cancel through `omatik serve` | `stopped` |

With exit code 2 nothing is written to standard output. The reason is
on standard error, in one line — except for an `omatik.toml` that does
not parse, where the parser's own message is a few lines.

## Settings

For each setting, the first one that has a value wins: the flag, then
the environment, then `omatik.toml`, then the default. The order holds
per setting, so `--model` on the command line does not stop
`omatik.toml` from supplying `base_url`. An empty value is no value,
and the next place is read.

- The two model settings and the key are the models page's own:
  [Models](models.md).
- `max_turns` comes from `--max-turns`, then `max_turns` in
  `omatik.toml`, and is 50 by default.
- Where runs are kept is `OMATIK_HOME`, else `.omatik` under `HOME`.
  Without either, there is no place to keep a run, and the run stops.
- The policy file is `--policy`, else `omatik.toml` in the run's
  working directory; with no file, the defaults stand.
- The run's working directory is `--cwd`, else the current directory,
  made absolute.

Interrupting a run: a first Ctrl-C ends it at its next step, with
`stopped` last and exit code 130; a second one ends the process at
once.

A panic is different, because the build ends the process at once when
one happens (`panic = "abort"`, kept by the size rule of the spec).
The process ends with signal 6 — a shell shows exit 134, not a code of
the table above. The session file holds no `run.completed` line then,
so the run lists as incomplete. And the cleanup the shell tool does
when a call is dropped, which tells the command's process group to
stop, does not run: a command the tool had started can keep running.
A second Ctrl-C ends the process at once the same way, so what this
paragraph says holds there too.
