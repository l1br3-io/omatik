# MCP servers

A few lines in `omatik.toml` give omatik extra tools from MCP servers.
A server is a separate program that omatik starts when a run starts;
its tools become callable as if they were built in, through the same
policy as every other tool.

## Naming a server

```toml
[[mcp.servers]]
name = "docs"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-docs"]

[[mcp.servers]]          # only in the full build
name = "remote"
url = "http://mcp.example.com/mcp"
```

A server has a `name` of ASCII letters, digits, `-` and `_`, starting
with a letter and holding no `__`; a second server with a name already
used is refused. A server either runs as a command (`command` with
optional `args`) or is reached at a `url` — never both, never neither.

A table that breaks one of these rules is an error, by the same door
a mistake in the hooks table takes: the run does not start. `omatik
run` and `chat` end alike, with exit code 2 and one line on standard
error that names the server and the rule — for a server with both a
command and a url, `omatik: server \`docs\`: a server has either a
\`command\` or a \`url\`, not both`.

## The two builds

The default build starts servers as child processes. The full build
(the `mcp-http` feature of `omatik`) also reaches servers over the
streamable HTTP transport; it is the full build because that
transport brings `reqwest`. The light build has no MCP at all: a
`[[mcp.servers]]` table there is ignored, with one line on standard
error. `omatik run` writes that line before the run starts; a chat
session writes its `omatik.toml`'s warnings once, before its banner,
so it writes this one too; `serve` writes no warning of a run's
`omatik.toml`, so it writes none for this table either — a server's
tools are simply not there in the light build.

## How a server runs

A server starts the moment a run starts, with no question asked. It
runs with your own rights, in the run's working directory, and gets
what the built-in tools get of the environment: the filtered
environment, never the key variable. Read `omatik.toml` before a run
starts in a repository that is not yours — starting the server it
names is not itself asked about.

Starting a server is not a policy question; each of its tool calls
is. A server's tools are named `mcp__<server>__<tool>` — `docs` above
gives `mcp__docs__search` — and a rule can name one tool or a whole
server (`tool = "mcp__docs__*"`), exactly as the rules name the
built-in tools.

A tool whose name in omatik — `mcp__<server>__<tool>` — is over 64
characters, or holds a character outside ASCII letters, digits, `-`
and `_`, is left out of the list: the model's API would refuse such a
name, and one name it refuses would fail every request of the run.
So is a tool with an empty name, which no call could reach. A problem
names the server and the tool; the tools that stay are what the model
sees.

The read-only mark a server puts on a tool is the server's own claim,
and the default trusts it for reading: `lookup`, marked read-only by
its server, runs with no rule naming it, allowed by the built-in
default. A server decides in this way what runs unasked. A rule can
deny one of its tools (`tool = "mcp__docs__lookup"`); for anything
else the mark is not trusted.

A server has 30 seconds to answer the handshake and to give up its
tool list, and each call has 120 seconds, as a `shell` call has.
While a call waits, the run's cancel flag ends it at once; the same
flag ends a server's start, so a first Ctrl-C while a server is
still starting ends that wait at once, and the servers started are
killed. Over HTTP, the cancel route does the same. The listing
itself is bounded in size: a listing over 1 MiB is refused, one
problem, and the run goes on. The library under omatik reads one
line of a server of up to 16 MiB, so that much can be held before
omatik sees it.

A server's standard error goes to omatik's standard error, as it is;
nothing of it is read or kept. "As it is" has an edge at a terminal:
the lines omatik writes itself have their control characters escaped
there, so nothing can read as omatik's own speech, and a server's
lines get no such care — a server can write a line that looks like
omatik's own, with any escape a terminal takes. Standard output is
the protocol's, so a server cannot put a line of its own on omatik's
standard output.

## When a server does not answer

A server that would not start — its command cannot run, it leaves
before the handshake, or it never answers within the 30 seconds —
does not fail the run. One `error` event that is not fatal is written
into the run's events (`fatal: false`), naming the server, and the
run goes on with the tools that did come up: the model's list holds
only those. Nothing else is told of the server that failed — no word
of it enters the conversation — and a call to the tool of a server
that did not come up comes back to the model as the error
`no server offers the tool `<name>``. The same holds in the middle of
a call: a server that leaves while a call waits ends that call with
an error in the `tool.result`.

## What a server's answer becomes

The text parts of a result are joined, with a line break between
them; an image, an audio clip or a resource becomes a short line of
text in its place, because omatik has no image input. A result may
carry structured content beside its parts: when there is no text
part, the model gets that JSON as one line of text. A result is kept
within the same bound as the output of a `shell` call: its first
10,000 characters and its last 10,000, with a line between them that
says how many were cut, and the outcome says it was cut. An error
from a server is kept the same way.

## How a server ends

When the run ends, every server's whole process group is killed at
once, with SIGKILL — the process omatik started and everything it
started. Nobody waits for a server to leave on its own. A process
that left the group on purpose is not reached by that kill.

This holds for the first Ctrl-C. A second Ctrl-C ends omatik at
once, and no server is killed by it — one that has finished its
handshake included, for the exit skips every kill. One that waits on
its input ends when omatik's end closes that input, and nothing
stops what a server started.
