# Configuration: omatik.toml

The permission rules and the secrets list live in `omatik.toml` in the
working directory, or in the file `--policy` names. Nothing is searched
for in the directories above, so a file from above never surprises a run.
This page covers what omatik reads today: the rules and the secrets. The
settings at the top of the file (the model, its address, and the rest)
come with the `omatik` binary, and later modules add their tables to this
same page.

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
  every tool whose name starts that way. A rule for a tool that is not
  there right now (an MCP server that is not started, say) is accepted.
- `decision` is `allow`, `ask` or `deny`.
- `command` narrows a rule for `shell`: the pattern is matched against
  the command text, with the spaces around it removed.
- `path` narrows a rule for a tool that takes a path: the call's path is
  judged where it really lands, joined onto the working directory with
  `.` and `..` resolved.
- A rule with neither pattern matches every call of the tool.

## Patterns

A pattern is matched against the whole text, and it is case-sensitive.

| In a pattern | Means |
|---|---|
| `*` | Any characters, except `/` |
| `**` | Any characters, including `/` |
| `?` | One character |
| Anything else | Itself. `[` has no special meaning |

`src/**` matches `src/a/b.rs`; `src/*` matches `src/a.rs` and not
`src/a/b.rs`; `cargo test*` matches `cargo test --lib`.

A `command` pattern matches only a simple command: a command whose text
holds `;`, `&`, `|`, a backtick, `$(`, `<`, `>`, or a line break never
matches one, whatever the pattern says. So `allow "git *"` does not allow
`git status; rm -rf /` — that call falls to a rule without a pattern, or
to the default.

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
omatik refuses to start (exit code 2) and names the rule by its number,
counting from 1. These are mistakes: a line that is not valid TOML; a
`decision` that is none of the three words; a key a rule or the
`[secrets]` table does not know; a rule with no `tool`; a `command`
pattern on `read_file`, `write_file` or `edit_file`; and a `path` pattern
on `shell` — each of those could never match, so each is a mistake.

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
