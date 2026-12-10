# Sessions

Every event of a run is saved as it happens, so the audit is complete: every
prompt, tool call, output and usage figure is in the run's session, and a
session can be read back to continue the run where it stopped.

## Where runs are

One file per run, under omatik's directory:

```
$OMATIK_HOME/sessions/<run id>.jsonl     # $OMATIK_HOME when it is set
~/.omatik/sessions/<run id>.jsonl        # else $HOME
```

The run id is the 32 hex characters every event line carries. omatik never
reads those variables itself to find the directory; the `omatik` binary
does, and hands the store its directory. An empty `OMATIK_HOME` counts as
not set, and the store falls through to `$HOME`.

## What is in a session file

The run's events, one per line, in the [event format](events.md) — and a
session file is the same bytes that `omatik run --format json` prints. The
same lines are the machine stream, the audit, and the session: `cat` a
session file and you are reading exactly what the run reported. A line is
flushed when it is written, and the file is synced to disk when the run
ends, so even a killed run has every event it got to. The `sessions/`
folder itself is synced once per run, right after the run's file is made,
so a new run's name is on disk from its first event on.

The directory is created with mode `0700` and each file with `0600`. A
directory that is already there keeps its mode.
Sessions hold your prompts, code the agent read, and tool output; they have
the secrets already replaced by `***`, and nobody else is meant to read
them.

If a run was killed mid-write, the file can end with half a line. A reader
drops that half line and reads the events before it; a line it cannot read
names its line number, and nothing else in the file is treated leniently.
A reader refuses a line longer than 16 MiB. omatik writes nothing behind
a half line: the next append to such a file is refused with an error that
names the line, and nothing repairs the file — the half line stays the
file's last line, and the run can still be read up to it. A listing is
kinder about the last line: the run is listed as `incomplete` when its
last line is text but not a readable event, and also when its bytes are
not UTF-8. omatik still appends to such a file, but reading the run
back stops at that line with an error that names it, so what is written
after it sits on disk and is never read back.

A file with lines behind a half line can come from an older omatik only,
which went on writing after a write stopped part way (a full disk, say).
A reader cannot read the run back from that line on, and a listing still
shows the run.

A session file that holds no complete line — an empty one, or one whose
only bytes are a half line — is not a run: a listing skips it, and the
latest-run lookup passes over it. An entry in `sessions/` that is not a
regular file (a directory, a link, a fifo) is never opened: a listing
skips it, and reading or appending refuses it rather than following it.

## Reading runs back

- `list`: every run — its id, when it started, its working directory, its
  model, and how it ended. A run with no final event is listed as
  `incomplete`.
- The latest run that started in a directory, for `omatik run --continue`,
  which picks up the conversation the earlier run ended with. A run that
  was resumed itself brings the runs it continues along, oldest first;
  a run of that line which the store no longer has ends it there, and
  so does a line edited into a loop.
- One run's events, in order, whatever kinds they are. An event kind from a
  newer omatik comes back as that unknown kind, whole, so a session written
  today still reads completely tomorrow.

There is no index file and no database: a listing reads the first and the
last line of each session, and nothing more. SQLite can come back later as
a second store behind the same interface if runs ever pile up enough to
make listing slow.

## Nothing is deleted

omatik never deletes, rotates, or changes a saved session. The files grow
one line per event and that is all; whoever owns the directory decides what
happens to old runs.

A session is a record, not proof: whoever can write the file can change
what a run did, a permission answer included, and nothing in the file shows
the change. The permissions are there to keep others from reading it, not
to vouch for it.
