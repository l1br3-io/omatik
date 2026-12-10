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

One call returns at most 2,000 lines, and the numbered lines of one
answer stay inside 64 KiB. When there is more, the answer ends with a
line that says how many lines are left and names the `offset` for the
next call, and the result is marked truncated. The lines that say what
was cut are extra, so an answer can be somewhat longer than 64 KiB. One
line longer than 64 KiB is cut: the answer says which line was cut and
that the rest of that line is not shown, and the result is marked
truncated. An `offset` past the last line is answered with how many
lines the file has and the word that there is no such line; it is not
an error.

A file that is not text is refused: a NUL byte in the first 8 KiB makes
it a binary file, and text that is not UTF-8 is refused too. A missing
file and a directory are errors, and the error names the path and says
what was tried. A path that is not a regular file once its links are
followed (a fifo with no writer, `/dev/null`) is refused without being
opened, and what was opened is judged too, so a path swapped for a fifo
in between cannot hold the call; a link to a regular file still reads.

## write_file

Writes a text file, whole.

| Argument | What it is |
|---|---|
| `path` | The file to write. Required. |
| `content` | The whole new content. Required. |

Directories that are missing are made. What was at the path is
overwritten, whole: nothing of the old content survives. A path that is
a directory is an error. A path that is not a regular file once its
links are followed (a fifo, `/dev/null`) is refused without being
opened; what was opened is judged too, so a path swapped for a fifo in
between cannot hold the call.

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
replaced and on which line the first one is. A path that is a directory,
or is not a regular file once its links are followed (a fifo,
`/dev/null`), is refused without being opened; what was opened is judged
too, so a path swapped for a fifo in between cannot hold the call.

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

The answer is the output, then a last line `exit status: N`. A line
`exit status: N` with N over zero is not the error flag: the failure is
part of the output. The result's error is set when the run was
cancelled or the time limit lapsed, whether the kill landed or not.
Standard output and standard error are joined in the order
the command wrote them. Output is capped at 10,000 characters from the
start and 10,000 from the end; when the middle is cut, one line says how
many characters were left out.

When the time limit lapses, the process group is killed: the command and
everything it started that stayed in the group. A process that left the
group (with `setsid`) survives. The answer is the output so far, with an
error that says it timed out; when the kill lands, the last line is
`exit status: killed by signal N`. If the kill cannot take effect, the
call still answers after a short wait, and says the command was told to
stop and may still be running; its last line is `exit status: unknown`.

A cancelled run is answered at once: the process group is killed the
same way, and the answer is the output so far, with an error that says
the run was cancelled; when the kill lands, the last line is
`exit status: killed by signal N` here too. When the kill cannot take
effect, the call says the command was told to stop and may still be
running, and its last line is `exit status: unknown`.

## What a command can see

A command gets omatik's own environment, minus two kinds of variable:

- the one omatik read the provider key from (`OMATIK_API_KEY` or
  `OPENAI_API_KEY`), and
- every variable named in `[secrets] env` in `omatik.toml`.

Everything not listed is visible to the command. There is no way for a
rule to let one secret through. The filtering is done by
`command_environment`, which is public in `omatik-tools`: the host hands
the tools their environment with `with_environment` on the built-in
tools.
