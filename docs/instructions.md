# Instructions: AGENTS.md and skills

Everything the model is told in front of your prompt comes from files
you drop into the project. omatik itself adds only a short base text;
`AGENTS.md` files and skills come after it. No flag turns this on and
no table configures it: the files are the configuration.

## Where the files are looked for

The run's working directory sits in a range of directories: from the
root of the git repository it is in, down to the working directory
itself. The root is found by walking upward and stopping at the first
directory that holds a `.git` entry — a directory or a file, so a
worktree counts, and a `.git` entry that is a link whose target is
gone still ends the walk: the boundary is there to keep what is above
out, and so does a directory that cannot be looked into. No `git`
command is run, and nothing above the root is read: a project's
instructions belong to the project, and a repository kept in the home
directory brings nothing into the projects under it. Without git
anywhere, the working directory is the whole range. A *symbolic* link
is followed only to a file inside the range: an `AGENTS.md` that
points outside is skipped with a line saying so, and a skill that
points outside is not listed. A hard link is an ordinary file of the
range; where its other names are, the disk does not say.

The check of a link and the reading of the file are two steps on the
disk: a program that changes a link between the two can have another
file read. The model cannot use that: the reading happens once, at the
start of a run, before the model is asked anything, and the text is
fixed from then on.

## AGENTS.md

Every `AGENTS.md` in the range is read, the top one first. Each is
handed to the model behind a header line naming it:

```
# From: /home/me/project/AGENTS.md
your text here
```

At most 64 KiB of a file is taken. A longer file is cut there, and a
line under its header says so. A file that is not UTF-8 is skipped, and
a line in its place says so. A file that cannot be read is skipped the
same way.

## Skills

Skills sit at `.agents/skills/<name>/SKILL.md` in the range. They are
listed, not read: one line each, with the skill's name, its
description, and the path of its file. The name and the description
come from the front matter at the top of the file, between two `---`
lines:

```markdown
---
name: my-skill
description: What the skill does.
---

The body of the skill.
```

A skill is never loaded into the prompt on its own: the model decides
when it needs one and reads the file itself with `read_file`, and that
read goes through the permission rules like any other. The first
64 KiB of a skill's file are read, and one byte more; a front matter
that does not end within them is not used, and the skill is listed
with the name of its folder and no description. A skill with no front
matter is listed the same way; a file that cannot be read, or whose
front matter is not UTF-8, is listed the same way too.

## The order

The system text is always this, in this order:

1. the base text — what omatik is and the four tools it has;
2. the `AGENTS.md` files, the top one first, each behind its header;
3. the skills, one line each.

With no files found, the model gets the base text alone, and a run
behaves exactly as it would without this page's files.
