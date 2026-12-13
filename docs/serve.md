# The serve: omatik serve

`omatik serve` is an HTTP server other programs drive: a client starts
runs, follows their events, answers their questions, cancels them, and
reads old runs back. This page is written for the author of such a
client, who may read nothing else.

The model and its endpoint are the settings of the run's working
directory: [Models](models.md) and [Configuration](config.md) say how
they are read. The events in the stream are the events of
[Events](events.md), one server-sent event per line, unchanged.

## Starting

```
omatik serve
```

It listens on `127.0.0.1:8931` by default. `--addr <addr>` names
another address. Once it listens it prints one line on standard error,
with the address as it was bound:

```
omatik serve listening on 127.0.0.1:8931
```

With port `0` the system picks the port and the line says which. After
that line the command prints nothing about a run: a client reads the
stream, which goes over its connection and not over the command's
standard error. The one line `omatik run` writes for a table of a part
this build lacks (in the light build, `[mcp]`: `omatik: mcp servers
are a part this build does not have: the mcp table is ignored`) is not
written here: each run's `omatik.toml` is read inside the server when
the run's agent is put together, the line is dropped there, and no
event carries it. A file that does not parse is not a warning but an
error: the request that would start the run is answered 400, with the
reason in `error`, and no run starts.

A refusal to start is one line on standard error and exit code 2,
before anything listens:

- An address others can reach (`0.0.0.0`, a name on the network)
  without a token.
- A token that is empty, or made of blanks only, from the flag or from
  the variable.

### The token

`--token <text>` gives the server a token; otherwise it reads
`OMATIK_SERVE_TOKEN`. The flag beats the variable, as a flag beats an
environment value everywhere else. With a token set, every request
needs `Authorization: Bearer <text>`. Without one, the server is open
to whatever reaches the address it listens on — which on the loopback
address means the programs of one user only.

A token given on the command line is in the list of processes, where
other programs can read it while the server runs: measured on one
Mac (macOS 26.6),
`ps -o args=` shows a command's arguments, and neither `ps -E` nor
the kernel's process arguments hand out a process's environment. So
setting the variable is the safer of the two: a token from the
variable is handed to no tool and no hook of a run, and its value is
masked in everything a run writes. On Linux nothing was measured; the
reading is that the same user can read a process's environment
through `/proc/<pid>/environ`, and any user its command line through
`/proc/<pid>/cmdline`, unless the mount hides it. The token stands
between the network and the machine; on one Mac as measured it does
not reach a run from the process list, and on Linux, as read, it can.

```
OMATIK_SERVE_TOKEN=$(openssl rand -hex 32) omatik serve --addr 0.0.0.0:8931
```

One command that makes a token is `openssl rand -hex 32`. The value
below was made for this page, and it protects nothing:

```
9f9b304be93f56df7576ddb81f91b1f195fc8a29da5277ba259e20b45edf89d7
```

A short token can be guessed by trying, and one under 8 characters is
not masked in what a run writes either. What the server does is what
its user could do — a client can point a run at any directory that
user can reach — so the token should be long and random.

Without a token, a request whose `Host` header is not a loopback name
(`127.0.0.1`, `localhost` or `[::1]`, each with or without a port) is
refused with 403 and starts nothing. A client that talks to a
tokenless server sends the address it connected to in `Host` — which
is what ordinary HTTP clients already do. The check keeps a page in a
browser from driving the server under a name that points at
`127.0.0.1`. With a token, any `Host` is answered.

### Ctrl-C

The first Ctrl-C cancels every run in progress: each is cancelled,
each ends `stopped`, and the command exits with 130 once the last run
has ended — it waits up to thirty seconds for that, then stops
serving anyway. A second Ctrl-C ends the command at once. A client
that loses the server mid-stream reads what was saved from `/events`.

## The routes

| Method and path | Body | Answer |
|---|---|---|
| `POST /v1/runs` | `{"prompt": "…", "cwd": "…", "resume": "…", "max_turns": N}` | the stream of the run's events |
| `POST /v1/runs/{run id}/answer` | `{"answer": "allow"}` or `{"answer": "deny"}` | 204, no body |
| `POST /v1/runs/{run id}/cancel` | none | 202, no body |
| `GET /v1/runs` | none | the list of runs, newest first |
| `GET /v1/runs/{run id}/events` | none | the stored events of the run, one JSON object per line |

`prompt` is required; the other fields are optional. With no `cwd` the
run starts in the directory the server itself runs in; `cwd` must be
an existing directory. `resume` names a run to continue: the new run
starts from the whole line of runs it continues, oldest first. With no
`max_turns` the limit of the settings stands (50 by default).

The run id comes in the first event of the stream, `run.started`. A
run id in a path must have the shape of one (32 hex characters):
another shape is 400, a well-shaped id of a run that does not exist is
404.

`GET /v1/runs` answers a JSON array, newest first, one object per run:
`{"id": "…", "started_at": 1765412345, "cwd": "…", "model": "…",
"status": "completed"}`, where the status is one of `completed`,
`stopped`, `limit`, `failed` or `incomplete` — the last for a run
whose session file is not ended. `GET /v1/runs/{run id}/events`
answers the run's session file, one JSON object per line — the same
bytes the stream carried, for a client that lost the stream.

A body is at most 1 MiB and is read as JSON that refuses unknown
fields. Any number of runs can be active at once; each stands alone,
with its own question and its own cancel.

## One whole stream

A client starts a run with one request:

```
POST /v1/runs HTTP/1.1
Host: 127.0.0.1:8931
Content-Type: application/json

{"prompt":"Say hello."}
```

The answer is the stream, one server-sent event per happening, until
`run.completed`:

```
HTTP/1.1 200 OK
content-type: text/event-stream
server: omatik/0.1.0
transfer-encoding: chunked

id: 1
event: run.started
data: {"v":1,"run":"3f2a9c4d8e17b506a4c9d2e8f01b7a35","seq":1,"at":1765412345,"kind":"run.started","cwd":"/home/me/work","model":"mistral-small","resumed":null}

id: 2
event: prompt
data: {"v":1,"run":"3f2a9c4d8e17b506a4c9d2e8f01b7a35","seq":2,"at":1765412345,"kind":"prompt","role":"system","text":"You are omatik, an agent that works in a shell. You have four tools: read_file, write_file, edit_file and shell. Read a file before you change it. Do what was asked, then stop. Project instructions may follow; follow them."}

id: 3
event: prompt
data: {"v":1,"run":"3f2a9c4d8e17b506a4c9d2e8f01b7a35","seq":3,"at":1765412345,"kind":"prompt","role":"user","text":"Say hello."}

id: 4
event: message.delta
data: {"v":1,"run":"3f2a9c4d8e17b506a4c9d2e8f01b7a35","seq":4,"at":1765412346,"kind":"message.delta","text":"Hello."}

id: 5
event: message.completed
data: {"v":1,"run":"3f2a9c4d8e17b506a4c9d2e8f01b7a35","seq":5,"at":1765412346,"kind":"message.completed","text":"Hello."}

id: 6
event: usage
data: {"v":1,"run":"3f2a9c4d8e17b506a4c9d2e8f01b7a35","seq":6,"at":1765412346,"kind":"usage","input":1304,"output":150,"total":1454,"cost_micros":null}

id: 7
event: run.completed
data: {"v":1,"run":"3f2a9c4d8e17b506a4c9d2e8f01b7a35","seq":7,"at":1765412346,"kind":"run.completed","status":"completed","reason":null,"turns":1,"calls":0,"denied":0,"input":1304,"output":150,"cost_micros":null}
```

The `data` of every event is the event line of
[Events](events.md), unchanged: one format serves a script, a session
file, and a client on the network. The run id, the timestamps and the
model name of the example are made up; the events and their fields are
the real ones.

While a run is quiet for fifteen seconds, the stream carries a comment
line, `: …`, so a proxy does not close it. A client splits the stream
on `\n` only: the characters U+2028, U+2029 and U+0085 appear inside
event lines as they are ([Events](events.md)).

A client that disconnects does not stop its run; it reads the rest
back from `/events`. A client that reads slowly holds its run to its
pace — the server waits for it before it takes more events, so nothing
of a live stream is lost — until it reads, or goes, or the run is
cancelled. A cancel ends the run whatever its client does.

## Questions, answers and cancel

`serve` is the run's ask adapter. When the policy raises a question,
the stream carries `permission.asked` and the run waits until
`/answer` comes for that run: `{"answer":"allow"}` lets the tool run,
`{"answer":"deny"}` denies it. The answer is 204 with no body. An
answer when no question waits is 409. If the client that started the
run is gone and nobody answers, the call is denied.

A tool the rules do not name is decided by the built-in default, as
in `omatik run`: one marked read-only is allowed, with no question.
For the tool of an [MCP server](mcp.md) that mark is the server's own
claim, so a server decides in this way what runs unasked; a rule can
deny one of its tools.

`/cancel` is 202. The stream ends with `run.completed` and status
`stopped`. While a question waits, canceling does the same to it: the
question is denied and the run ends `stopped`. A run that was
cancelled asks no more: a question that comes after the cancel is
refused and the run goes on to its end, so it never waits for an
answer nobody will give.

`/answer` and `/cancel` go on a connection of their own while the
run's stream is open. The stream holds its connection until the run
ends, and HTTP/1.1 gives no second request on that connection its
turn: a client that sends its answer over the stream's connection
waits for the whole run before the server even reads it.

A 401, a 403, a 413 or a 415 is answered before the request's body is
read, and the connection is closed after the answer (the head names
`connection: close`): send the next request on a connection of its
own. An answer to a request that is refused for its path (404) or its
method (405), and the answer to a GET that carries a body, leave the
connection broken too, though the head does not say it: after such an
answer, open a new connection all the same.

A run started over HTTP is a run whole, as `omatik run` starts one:
the hooks in the `omatik.toml` of its working directory run,
`run_started` included, and the [MCP servers](mcp.md) it names start
with the run, no question asked for the start. A hook's input names
the run by the id of `run.started` — the same id the run is saved
under.

## Every status, and what to do

Every refusal carries a JSON body, `{"error": "…"}`, that says the
reason.

| Status | When | What to do |
|---|---|---|
| 200 | the stream of a run, or a reading route's answer | read it |
| 202 | the cancel was taken | the run ends `stopped`; keep reading its stream |
| 204 | the answer was taken | the run goes on |
| 400 | a wrong body in any way: text that is not JSON, a field of the wrong kind, a missing `prompt`, an unknown field; a blank prompt; a run id or a `resume` that is not the shape of a run id; a `resume` the store does not have; a `cwd` that is not a directory; no model set anywhere; a broken `omatik.toml` | read `error` and fix the request |
| 401 | a token is required and the request carries none, or the wrong one | send `Authorization: Bearer <token>`; the answer carries `WWW-Authenticate: Bearer`, and the connection closes after it |
| 403 | the `Host` header is not a loopback name and the server has no token | talk to the loopback address, or use a token; the connection closes after this answer |
| 404 | a well-shaped run id of a run that does not exist — nothing in progress, no stored events, no such run | check the id |
| 409 | an answer when no question waits | do not answer twice |
| 413 | the body is over 1 MiB | send a smaller body, on a new connection |
| 415 | the `Content-Type` is not JSON | send `content-type: application/json`, on a new connection |
| 500 | the store could not be read | the server's side; retry |

The `Server:` header of every answer names the omatik version and
nothing else about the machine.
