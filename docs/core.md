# The core

`omatik-core` is the library that runs one run. It is what the `omatik`
binary is built on, and what another program can embed. This page is for
the program that embeds it: what you hand in, the order a run goes in, and
what happens when you leave a piece out.

The Rust API of the crate is unstable — everything in it can change while
the version is 0.x. What is stable from the start is the event format, one
flat JSON object per line, in [Events](events.md). When you can, write to
the event lines and not to the traits.

## What you hand in

Everything a run needs comes in through `RunInput`:

- the adapters, each as a trait object;
- the user's prompt;
- the run's id — yours, or one from `RunId::random`;
- the working directory and the model's name, as the `run.started` event
  spells them;
- the turn limit, 50 turns in the `omatik` binary;
- the secret values to mask, and the clock the events are stamped with;
- a cancel flag you can set from anywhere, and the conversation the run
  starts from, empty for a fresh run and read back from the store for one
  that continues;
- the id of the run this one continues, when it continues one.

The run hands back how it ended, the counts it summed, the conversation
it ended with — without the system text, which is asked of the instructions
again on the next run — and, when it failed, the text of the failure: what
the `error` event carries, masked as every event is masked, so a secret in
it is `***` in the field as it is in the event. When the run did not fail,
that field is nothing.

## The nine adapters

| Adapter | What it does | Filled in by, in the `omatik` binary |
|---|---|---|
| `Provider` | Gives the model's next turn, one piece at a time | the model endpoint |
| `Tools` | Gets ready when the run starts, says whether a tool is read-only, runs one | the built-in tools and MCP |
| `Policy` | Says allow, ask or deny for a tool call | the rules of `omatik.toml` |
| `Ask` | Answers a question while a person is there | the terminal, or nobody in a headless run |
| `Hooks` | Runs your scripts at the four fixed moments | your hooks file |
| `Instructions` | Gives the text that goes in front of the conversation on every turn; it is not part of the stored conversation | `AGENTS.md` and skills |
| `Context` | May replace the conversation right before the model is asked | nothing yet |
| `Store` | Saves every event, and reads a run back | the session files |
| `EventSink` | Where events go, besides the store | your terminal, or a socket |

## What happens when one is left out

Any adapter except the provider, the tools and the store can be left out.

| Left out | What happens |
|---|---|
| `Policy` | The built-in default applies: a read-only tool is allowed, every other tool asks |
| `Ask` | An ask is a deny, the same as an asker that fails |
| `Hooks` | No hook runs, and no `hook.ran` is written |
| `Instructions` | No system text is handed to the model, and no system `prompt` is written |
| `Context` | The model gets the conversation as it is stored |

## The order of a run

1. `run.started`, the hooks at `run_started`, the system text as a `prompt`
   when there is one, and the run's prompt as a `prompt`.
2. The tools get ready: the list of tools this run has, and one `error`
   with `fatal: false` per tool source that would not start. The run goes
   on with the tools that came up.
3. Before the model is asked, the system text of the `Instructions`, when
   there is one, is put in front of the stored conversation as one system
   message; that conversation goes to the `Context`, and what comes back
   is what the model gets. The system text is not part of the stored
   conversation: it is asked of the instructions again on the next run.
4. The model's turn: one `message.delta` per piece, then
   `message.completed`, then one `tool.call` per call the model made.
5. No call in the turn: `usage`, and the run is over with status
   `completed`.
6. Each call, one at a time, in the order the model gave them. `Policy`
   says allow, ask or deny. An allow runs the hooks at `before_tool`,
   handing them the run's cancel flag as the tool gets it — a block ends
   the matter with `tool.denied`, by `hook`, and the first blocking
   hook's own text is the reason, an empty or blank one counting as
   none — and then the tool,
   inside its time limit, and `tool.result`. An ask writes
   `permission.asked`, hands the question to `Ask`, and writes
   `permission.answered`; the answer runs the call or denies it, and with
   no asker, or an asker that fails, the call is denied by `ask`. A deny
   from the rules is denied by `policy`. Whatever stopped it, the model is
   given a result that says so, and the run goes on.
7. `usage` for the turn, the turn added to the conversation, and back to
   step 3.
8. At the turn limit the run ends with status `limit`; a cancel the run
   sees on its way ends it with status `stopped`, and a call whose hooks
   were cut by a cancel does not run. The status is decided before the
   hooks at `run_finished` are asked, so a flag one of them sets keeps
   the status as it is. The hooks at `run_finished`, and
   `run.completed`, last of all. A run that fails asks the same hooks at
   `run_finished` before its last two events, once it has started, and
   nothing they do there keeps the failure from being reported.

Every event goes to the store first, then to every sink, and the next step
waits until all of them have taken it. A store that cannot write stops the
run — the audit is a requirement — and a sink that fails stops it the same
way. When a run fails, its last two events, the `error` and the
`run.completed`, go to the store and then to every sink, each on its own:
one that cannot take one of them stops none of the others. The store is
handed them only when it already holds an event of the run, so a stored
run always starts with `run.started`. The last two events of a failed
run keep their numbers whether or not the store takes them, so the store
and the sinks agree on the numbers of the two. A store that refuses the
`error` and takes the `run.completed` leaves a gap in the stored
numbers, and the gap shows that a line was lost. In the rest of a run an
event the store refuses is not counted, and the `error` takes its
number. A secret on the list is replaced by `***` before any sink sees an
event, and before the model is given a tool's output. The run masks what it
writes into the conversation: a denial's reason, the model's own text, and the
JSON of its calls' arguments are replaced before they are stored in the
conversation and handed back, so nothing it adds carries a secret back to the
model, and the tool still runs with the arguments as the model wrote them.
`Ask`, `Hooks` and `Policy` are handed the arguments of a tool call as the
model wrote them, and those are not masked. The events are masked; these three
are the host's own code, and a person at a terminal must see what would run,
and whatever leaves the machine through them is masked there. What the host
hands in reaches the model as it was given, the conversation of a continued
run and the answer of a `Context` adapter included, so the host masks what it
hands in if it can hold a secret. The mask runs inside an event of an unknown
kind too, where such an event is otherwise passed through untouched: the mask
wins, because the event reaches sinks. One limit stays: a secret the model
writes, split over two `message.delta` pieces, is in no piece whole, so it is
replaced only in the completed text.

## Reading a run back

A run's events are its conversation. `from_events` turns them back: the
prompts, the completed messages, the tool calls and their results or
denials. A denial reads back as the result the model was given in the
run. A call that has neither a result nor a denial reads back with a
result that says the run ended before the call had one and that it may
have run in part, so the model looks before it tries the call again:
the history never holds a call without its answer. The pieces of text
are not needed for it; the completed text is.
A run that continues another hands in that conversation, and its
`run.started` names the run it continues.

## Where the rest is

The kinds of event and their fields are in [Events](events.md). The
replaceable pieces each have their own page as they arrive: the model
endpoint, the tools, the rules, the store, and the server.
