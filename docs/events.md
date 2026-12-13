# Events

Everything a run reports is one event: one flat JSON object, one event per
line, with no blank lines between them. Three readers use the same lines:
scripts and CI reading JSONL from `omatik run --format json`, clients reading
the same objects over SSE from `omatik serve`, and omatik itself, which keeps
a run's session as these lines.

The format is version 1. What may change, and how, is fixed by the change
rule [below](#what-changes-how); the exit codes of `omatik run` are part of
the same contract and are listed [below](#exit-codes).

## The shape

The common fields of every line come first, in this order:

| Field | Always there | What it is |
|---|---|---|
| `v` | yes | The format version. It is 1 |
| `run` | yes | The run's id: 32 hex characters |
| `seq` | yes | 1, 2, 3 and so on inside the run, with no gap |
| `at` | yes | When the event was made, in milliseconds since the epoch |
| `kind` | yes | Which kind of event, from the table below |
| `call` | when the event is about one tool call | The call's id. It is the id the model gave, or `call-<turn>-<number>` when the model gave none |

Each kind then adds its own fields.

| `kind` | When it comes | Its own fields |
|---|---|---|
| `run.started` | First event of every run | `cwd`, `model`, `resumed` (the id of the run this one continues, or `null`) |
| `prompt` | Text is handed to the model before a turn | `role` (`system` or `user`), `text` |
| `message.delta` | A piece of the model's text arrived | `text`, the piece |
| `message.completed` | The model's text for one turn is whole | `text`, the whole text of the turn |
| `tool.call` | The model asked for a tool call | `tool`, `arguments` (an object) |
| `permission.asked` | A call needs a person's answer | `tool`, `arguments`, `rule` (the number of the rule that asked, counting from 1, or `default`) |
| `permission.answered` | The answer came | `answer` (`allow` or `deny`) |
| `tool.result` | The tool ran | `tool`, `output`, `error` (text or `null`), `duration_ms`, `truncated` (true or false), `allowed_by` (`rule`, `default` or `ask`) |
| `tool.denied` | The call was not run | `tool`, `by` (`policy`, `ask` or `hook`), `reason` |
| `usage` | After each turn | `input`, `output`, `total` (tokens), `cost_micros` (millionths of a dollar, or `null` when no price is set) |
| `hook.ran` | One user hook finished | `hook` (its command), `event` (its moment), `blocked`, `error` (text or `null`), `duration_ms` |
| `error` | Something went wrong | `message`, `fatal` |
| `run.completed` | Last event of every run | `status`, `reason` (text or `null`), `turns`, `calls`, `denied`, `input`, `output`, `cost_micros` |

## One run, as it looks

```
{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":1,"at":1765300000123,"kind":"run.started","cwd":"/home/me/app","model":"qwen3:8b","resumed":null}
{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":2,"at":1765300000124,"kind":"prompt","role":"user","text":"Fix the failing test"}
{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":3,"at":1765300000900,"kind":"message.completed","text":""}
{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":4,"at":1765300000901,"kind":"tool.call","call":"call_1","tool":"shell","arguments":{"command":"cargo test"}}
{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":5,"at":1765300000901,"kind":"permission.asked","call":"call_1","tool":"shell","arguments":{"command":"cargo test"},"rule":"default"}
{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":6,"at":1765300003210,"kind":"permission.answered","call":"call_1","answer":"allow"}
{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":7,"at":1765300005400,"kind":"tool.result","call":"call_1","tool":"shell","output":"test result: ok. 5 passed","error":null,"duration_ms":2190,"truncated":false,"allowed_by":"ask"}
{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":8,"at":1765300005401,"kind":"usage","input":812,"output":96,"total":908,"cost_micros":null}
{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":9,"at":1765300007100,"kind":"message.completed","text":"All five tests pass now."}
{"v":1,"run":"3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b","seq":10,"at":1765300007102,"kind":"run.completed","status":"completed","reason":null,"turns":2,"calls":1,"denied":0,"input":1304,"output":150,"cost_micros":null}
```

(The second `usage` event and the `message.delta` events are left out of this
example to keep it short.)

## Rules of the format

- One event is one line. Text inside it never holds a raw newline; JSON
  escapes it.
- A reader splits a stream on `\n` only. The characters U+2028, U+2029 and
  U+0085 are written as they are, and a reader that splits on them breaks
  one event in two. In a text field every other character is written as it
  came too, except characters under U+0020, the quote and the backslash,
  which JSON escapes: a format character (U+202E among them) stands in the
  line as it came, measured on a written line. A program that prints a
  text field to a terminal takes its own care.
- Text fields hold the whole text, with secrets already replaced by `***`.
  A field is cut only where a tool caps it, and then `truncated` is true.
- `run.completed.status` is one of `completed`, `stopped`, `limit`, `failed`.
- `run.started` is always first and `run.completed` always last, even when
  the run fails at the first step.
- `seq` order is the only order. A reader never sorts by `at`, because two
  events can share a millisecond.
- When a line cannot be read, the error names the field or the problem, and
  where the value itself is the problem it repeats that value. Control
  characters and format characters (U+202E among them) in the text are
  written as their escape, and the whole is cut at 240 characters. A
  program that prints that text should still drop control characters and
  format characters, and cut its length.

## What changes how

- A new kind, and a new optional field on any kind, can be added at any
  time. `v` stays 1.
- A kind or a field is never removed, never renamed, and never changes what
  it means. That needs `v: 2`, which omatik writes only when you decide it
  does.
- A reader keeps what it does not know. It branches only on kinds it knows
  and ignores fields it has never seen.
- A field a kind does not know is written back at the end of the line, so
  such a line comes back byte for byte when the unknown field was last.
- A line whose `v` is not 1 is read as an unknown kind, whole, and never
  interpreted.

## Exit codes

| Code | Meaning | The run's last status |
|---|---|---|
| 0 | The run completed, and no tool call was denied | `completed`, with `denied` 0 |
| 1 | The run failed: the model endpoint could not be reached, or a fatal error came | `failed` |
| 2 | Usage error: bad arguments, no model set, a broken `omatik.toml`, nothing to resume | No run started |
| 3 | The run completed, but at least one tool call was denied | `completed`, with `denied` 1 or more |
| 4 | The run stopped at the turn limit | `limit` |
| 130 | Interrupted: Ctrl-C, or a cancel through `omatik serve` | `stopped` |

With exit code 2 nothing is written to standard output. The reason is one
line on standard error.
