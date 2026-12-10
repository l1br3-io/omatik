# Configuration: omatik.toml

Everything omatik reads lives in `omatik.toml` in the working directory,
or in the file `--policy` names. Nothing is searched for in the
directories above, so a file from above never surprises a run. This page
covers the settings at the top of the file, the rules, and the secrets.
Later modules add their tables to this same page.

## The settings at the top

```toml
model = "qwen3:8b"
base_url = "http://localhost:11434/v1"
max_turns = 50
input_price = "0.15"      # per million tokens. Optional
output_price = "0.60"
```

- `model` is the model to ask for. There is no default: without one
  anywhere, the run stops. The three settings of the model are read in
  an order of their own — the flag, then the environment, then this
  file — which the [models page](models.md) holds.
- `base_url` is where the endpoint answers. The default is a local
  Ollama.
- `max_turns` is how many turns one run may take. 50 by default.
- `input_price` and `output_price` are the prices of the tokens, per
  million, as strings: `"0.15"` is 0.15 dollars. There is no built-in
  price list: prices change, models are many, and a wrong number is
  worse than none. With both set, text mode shows the cost of the run;
  with one missing, it shows no cost.
- The key never comes from this file: an `api_key` key is refused by
  name, and the key is set with `OMATIK_API_KEY` or `OPENAI_API_KEY`.

A key at the top that this page does not list is an error that names it,
so a typo never passes in silence. A table for a part this build does
not have (`mcp`, say) is ignored, with one line on standard error.

A whole file, as it looks today:

```toml
model = "qwen3:8b"
base_url = "http://localhost:11434/v1"
max_turns = 50
input_price = "0.15"
output_price = "0.60"

[secrets]
env = ["GITHUB_TOKEN"]

[[rules]]
tool = "shell"
command = "cargo test*"
decision = "allow"
```

## Rules

Every `[[rules]]` table is one rule: the tool it names, a pattern that
narrows it, and what a call that matches gets.

```toml
[[rules]]
tool = "shell"
command = "cargo *"
decision = "allow"
```

- `tool` is the tool's exact name, or a name ending in `*`, which names
  every tool whose name starts that way. `*` alone names every tool. A
  `*` in the middle of a name is an ordinary character: `a*b` names the
  tool `a*b`. A rule for a tool that is not there right now (an MCP
  server that is not started, say) is accepted.
- `decision` is `allow`, `ask` or `deny`.
- `command` narrows a rule for `shell`: the pattern is matched against
  the command text, with the spaces around it removed. In a `command`
  pattern, `*` stops at a `/`: `rm *` names `rm -rf build`, and does
  not name `rm -rf /` or `rm -rf ./build`. Where a slash can appear,
  write `**`.
- `path` narrows a rule for a tool that takes a path. The pattern is
  matched against the call's path joined onto the run's working
  directory, with `.` and `..` resolved, as text. The `omatik` command
  starts each run in an absolute directory; a program that embeds this
  crate hands the working directory itself, and a rule sees what it
  hands. With an absolute directory the text a rule sees is an
  absolute path, so a rule for the project's own files starts with
  `**/` (`**/src/**`, `**/.env*`) or names the directory; a rule that
  starts with a plain name, like `src/**` or `.env*`, matches nothing
  while the directory is absolute. A symbolic link is not followed —
  the link's own path is judged — and the match is case-sensitive, so
  on a disk that ignores case (a Mac by default) a `deny` is
  sidestepped by a change of case.
- A rule with neither pattern matches every call of the tool.

## Patterns

A pattern is matched against the whole text, and it is case-sensitive.

| In a pattern | Means |
|---|---|
| `*` | Any characters, except `/` |
| `**` | Any characters, including `/` |
| `?` | One character, `/` included |
| Anything else | Itself. `[` has no special meaning |

`src/**` matches `src/a/b.rs`; `src/*` matches `src/a.rs` and not
`src/a/b.rs`; `cargo test*` matches `cargo test --lib`.

A `command` pattern matches only a simple command: a command whose text
holds `;`, `&`, `|`, a backtick, `$(`, `<`, `>`, or a line break never
matches one, whatever the pattern says. So `allow "git *"` does not allow
`git status; rm -rf /` — that call falls to a rule without a pattern, or
to the default.

A `command` rule judges the text the model wrote, not the command a
shell would run from it: a flag reordered, quoted, escaped, or spelled
long is different text, and the pattern sees the difference. Against
rules that deny `rm -rf *` and allow `rm *`, `rm -rf build` is denied,
and every one of these is allowed: `rm -fr build`, `rm '-rf' build`,
`rm \-rf build`, `rm -r -f build`, `rm --recursive --force build`. A
deny that means to stop the tool however it is spelled, not one
spelling of it, is written without a pattern.

## The strictest rule wins

Of the rules that match one call, the strictest decision wins: `deny`
beats `ask`, and `ask` beats `allow`. Where a rule stands in the file
does not matter, so adding a `deny` always works.

```toml
[[rules]]
tool = "shell"
decision = "allow"

[[rules]]
tool = "shell"
command = "git push*"
decision = "ask"
```

`git status` matches both rules and is allowed. `git push origin main`
matches both and asks, because `ask` beats `allow`.

## When no rule matches

A call no rule names falls to the default: reading is allowed, and every
other tool asks before it runs. That is also the whole policy with no
`omatik.toml` at all — it works with zero configuration, and it still
asks before the first write.

```toml
# An empty omatik.toml: read_file runs, write_file, edit_file and shell ask.
```

## A mistaken file stops the run

A mistake in `omatik.toml` never becomes a rule that is quietly skipped.
omatik refuses to start (exit code 2) and names the mistake: a mistake
in a rule names the rule by its number, counting from 1. These are
mistakes: a line that is not valid TOML; a `decision` that is none of
the three words; a rule with no `decision`; a key a rule or the
`[secrets]` table does not know; a rule with no `tool`; a `command`
pattern on `read_file`, `write_file` or `edit_file`; and a `path` pattern
on `shell` — each of those could never match, so each is a mistake. An
empty pattern is accepted, and it matches almost nothing: an empty
`command` pattern matches a call whose command is empty once the spaces
around it are removed, an empty `tool` names only a tool whose name is
empty, and an empty `path` pattern matches only a path that resolves to
nothing, which an absolute working directory never produces. A
line that is not valid TOML, and a key the `[secrets]` table does not
know, are named by their line and column, not by a rule's number.

## The secrets list

`[secrets] env` names the environment variables a command must not see.
A command the model runs is started without them, and their values are
replaced by `***` everywhere omatik writes.

**Anything not on this list is visible to the model's commands**: a
variable that is not named in `[secrets] env` can be read by any command
the model runs. Name a variable here before you send the model to work
that touches it. A variable on the list that is not set is ignored.

```toml
[secrets]
env = ["GITHUB_TOKEN", "NPM_TOKEN"]
```
