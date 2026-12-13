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
  `*` anywhere but at the end of a name is refused when the file is
  read, and so is an empty name. A rule for a tool that is not there
  right now (an MCP server that is not started, say) is accepted.
- `decision` is `allow`, `ask` or `deny`.
- `command` narrows a rule for `shell`: the pattern is matched against
  the command text, with the spaces around it removed. In a `command`
  pattern, `*` matches any character, `/` included — a command text is
  not a list of folders — so `rm *` names `rm -rf build`, `rm /x` and
  `rm -rf /`. In a `path` pattern, `*` stops at a `/`; where a slash
  can appear there, write `**`.
- `path` narrows a rule for a tool that takes a path. The pattern is
  matched against the call's path joined onto the run's working
  directory, with `.` and `..` resolved, as text. The `omatik` command
  starts each run in an absolute directory; a program that embeds this
  crate hands the working directory itself, and a rule sees what it
  hands. With an absolute directory the text a rule sees is an
  absolute path, so a rule for the project's own files starts with
  `**/` (`**/src/**`, `**/.env*`) or names the directory; a rule that
  starts with a plain name, like `src/**` or `.env*`, matches nothing
  while the directory is absolute. The path is judged twice, and the
  stricter decision applies: once on the path as it is given, with `.`
  and `..` resolved on paper, and once on the real path behind links,
  read by following the path as the call gives it, links included — so
  a link followed by `..` is judged by where it leads, not by where it
  stands. The match ignores case, so on a disk that ignores case (a
  Mac by default) a change of case does not sidestep a `deny`.
- A rule with neither pattern matches every call of the tool.

## Patterns

A pattern is matched against the whole text. A `command` pattern is
case-sensitive, and a `path` pattern ignores case: the file system on
macOS does not tell case apart, so `.ssh/**` names `.SSH/id_rsa`, which
is the same file. On Linux, where the disk does tell case apart, the
`path` match ignores it all the same: an allow written for `build` also
allows `BUILD`. A `command` pattern is matched as written.

| In a pattern | Means |
|---|---|
| `*` | In a `command` pattern: any character, `/` included — a command text is not a list of folders. In a `path` pattern: any characters, except `/` |
| `**` | Any characters, including `/` |
| `?` | One character, `/` included |
| Anything else | Itself. `[` has no special meaning |

`src/**` matches `src/a/b.rs`; `src/*` matches `src/a.rs` and not
`src/a/b.rs`; `cargo test*` matches `cargo test --lib`; `rm *` matches
`rm /x` and `rm -rf /`.

A rule with a `path` pattern judges two texts, and the stricter of the
two decisions applies. The first text is the path as the call gives it,
with `.` and `..` resolved on paper. The second text is the real path
behind links, read by following the path as the call gives it: the disk
follows a link before any `..` is walked, so a link followed by `..` is
judged by where it leads, not by where the text stands. In plain words:
a call is allowed only when both texts are allowed, and it is denied
when either text meets a `deny`. So an allow that goes through a link
is written for both spellings, the link's own name and the place behind
it. The same holds for a working directory that is reached through a
link: give it as its real path, or allow both spellings. On macOS
`/tmp` and `/var` are links themselves (`/tmp` points at
`/private/tmp`, `/var` at `/private/var`), so a project given as under
`/tmp` has `/private/tmp` as its real path. When the file is not there
yet — a call about to write it — the deepest folder of the path that is
there is judged the same way, with the rest of the path joined on: a
folder made behind a link is judged where the link leads, not where the
text stands. A link whose target is not there yet is judged by where it
points, so a write that would create the file there is denied there. A
link whose target is not valid UTF-8 cannot be followed. It is judged by
its own name in its folder, and where it leads is not looked at. A path
text longer than 4,096 bytes cannot be opened at all — Linux stops at
4,096 bytes and macOS at 1,024 — so it is judged once, on the text as
given. The judgment and the open are two steps: omatik judges a path,
and the tool opens the file after, so a link changed in between is not
seen.

Names with accented letters have more than one spelling: `é` can be
written as one character, or as `e` with the mark after it. On macOS
(measured here): a folder made with one spelling is found by the
other, and `canonicalize` gives back the spelling stored on the disk —
so the real path is judged the way the name is stored. The rule,
though, compares after `to_lowercase` only, and lowercasing keeps the
two spellings apart, so a `deny` on such a name holds for the one
spelling it is written in. A folder that is there is judged by the
spelling stored on the disk, and a folder that is not there yet takes
the spelling of the call. Such a `deny` is not to be relied on: deny a
folder above the name, or write the rule in every spelling of it. The
disk still finds the file under the other spelling. A ligature (`ﬁ`,
the single character for `fi`) and a sharp s
(`ß`) are not equated with their other spellings by the comparison
either: lowercasing leaves them as they are, so `ﬁle/**` and `file/**`,
`straße/**` and `strasse/**` never match the same call's text.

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
`omatik.toml` at all: the defaults decide, and it still asks before the
first write — once a model is named, with `--model` or `OMATIK_MODEL`
or `OPENAI_MODEL`; without one anywhere, the run stops before it
starts.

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
empty pattern matches almost nothing, a `tool` name with a `*` in the
middle can never be meant, and an empty `tool` names nothing: each of
the three is a mistake too, and is refused with the rule's number. A
line that is not valid TOML, and a key the `[secrets]` table does not
know, are named by their line and column, not by a rule's number.

A message for a file that does not read shows no line of the file, and
repeats no value the file wrote. It names the mistake by the number of
the rule or the hook, or by a server's name, and names a key or a tool
where the mistake is one of those; where a name is what is wrong, the
name stands. A decision that is none of the three words, and a hook
event that is none of the four, are named by the words that are
accepted.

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

## Hooks

A `[[hooks]]` table runs your own script at a fixed moment of a run.
There are four moments: `run_started`, `before_tool`, `after_tool` and
`run_finished`. Several hooks may share a moment; they run in the order
of the file. A hook on the [hooks page](hooks.md) says what a hook is
given and what its exit code means; what the page holds for the file is
this table:

```toml
[[hooks]]
event = "before_tool"
command = "./scripts/guard.sh"   # exit 2 blocks the call
timeout_s = 30                   # optional. 30 seconds when it is absent
```

- `event` is the moment that runs the hook: `run_started`,
  `before_tool`, `after_tool` or `run_finished`. The hooks at
  `run_started` run before anything else of the run, so read
  `omatik.toml` before a run starts in a repository that is not yours.
- `command` is what `/bin/sh -c` runs, in the run's working directory.
- `timeout_s` is the hook's own time limit in seconds, from 1 to 3,600.
  A hook without one gets 30.

The mistakes, each refused when the file is read, with the hook's
number counting from 1: an `event` that is none of the four words, or
no `event` at all; a `command` that is missing, not text, or blank; a
key the table does not know; and a `timeout_s` that is not a whole
number of seconds from 1 to 3,600. A `hooks` key that is not a list of
tables is named by its own key. With no `[[hooks]]` table at all, no
hook runs.
