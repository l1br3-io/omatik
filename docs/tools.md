# The tools

Every install of omatik has the same four tools, so it can read a file,
write or edit a file, and run a command as soon as it is copied in. This
page is for the person using omatik and for the model: what each tool
takes, what it gives back, and where its limits sit.

More tools come from MCP servers, never from this list. The policy in
`omatik.toml` decides what may run; nothing here stops a call the policy
allowed.

## Paths

Every `path` argument is taken as it is when it is absolute. A relative
path is taken from the working directory the run was given. There is no
jail: a rule with `path` in `omatik.toml` is what keeps the model out of
a place.

## read_file

Reads a text file and returns its lines, each with its number, as
`12: the line`.

| Argument | What it is |
|---|---|
| `path` | The file to read. Required. |
| `offset` | The first line to read, counting from 1. Default 1. |
| `limit` | How many lines to read at most. Default 2,000, at most 2,000. |

One call returns at most 2,000 lines and 64 KiB. When there is more, the
answer ends with a line that says how many lines are left and names the
`offset` for the next call, and the result is marked truncated.

A file that is not text is refused: a NUL byte in the first 8 KiB makes
it a binary file, and text that is not UTF-8 is refused too. A missing
file and a directory are errors, and the error names the path and says
what was tried.

## write_file

Writes a text file, whole.

| Argument | What it is |
|---|---|
| `path` | The file to write. Required. |
| `content` | The whole new content. Required. |

Directories that are missing are made. What was at the path is
overwritten, whole: nothing of the old content survives. A path that is
a directory is an error.

## edit_file

Replaces one exact piece of text in a file.

| Argument | What it is |
|---|---|
| `path` | The file to edit. Required. |
| `old_string` | The exact text to replace. Required. |
| `new_string` | The text that takes its place. Required. |
| `replace_all` | Replace every occurrence instead of one. Default false. |

`old_string` must appear exactly once, unless `replace_all` is true.
Zero matches, or two, is an error, and the file is left as it was: it is
written only after the checks pass. The answer says how many places were
replaced and on which line the first one is.

## shell

Runs one command in a shell.

| Argument | What it is |
|---|---|
| `command` | The command, as one line for `/bin/sh -c`. Required. |
| `cwd` | The directory to run in. A relative one is taken from the working directory. Default: the working directory. |
| `timeout` | Seconds. Default 120, at most 3,600. A value of 0 is refused. |

The command runs as `/bin/sh -c <command>`, so nothing in it may depend
on bash. Standard input is closed, and nothing gets a terminal: a
program that waits on the terminal stops at once.

The answer is the output, then a last line `exit status: N`. Standard
output and standard error are joined in the order the command wrote
them. Output is capped at 10,000 characters from the start and 10,000
from the end; when the middle is cut, one line says how many characters
were left out.

When the time limit lapses, the whole process group is killed: the
command and everything it started. The answer is the output so far, with
an error that says it timed out.

## What a command can see

A command gets omatik's own environment, minus two kinds of variable:

- the one omatik read the provider key from (`OMATIK_API_KEY` or
  `OPENAI_API_KEY`), and
- every variable named in `[secrets] env` in `omatik.toml`.

Everything not listed is visible to the command. There is no way for a
rule to let one secret through. The filtering is done once, in
`command_environment` of `omatik-tools`, and the same filtered
environment is handed to the tools, to hooks and to MCP servers: a hook
and an MCP server see exactly what a command sees.
