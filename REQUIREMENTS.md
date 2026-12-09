# omatik: goals, requirements, features

*Name: omatik. Earlier notes call it Omatic.*

## Goal

Build a light, pure-Rust AI agent core that runs anywhere a shell exists: a laptop, a server, CI, a Raspberry Pi, or a robot's companion computer. It is plain-CLI first and machine-mode first. Rich UIs are optional separate clients and never part of the core.

**Who it is for:** people who treat an agent as infrastructure. Not for, today: people who want the richest interactive chat TUI.

**Use cases**

Each paragraph under a bullet expands that bullet from the goal and the requirements below. Not reviewed yet.

- Terminal development

  A developer sits at a normal shell in a repo and works in the plain scrolling chat mode. They type a prompt, read the streamed answer, and answer each `ask` the permission policy raises. The work goes through the three built-in tools (read a file, write or edit a file, run a shell command), under the project's `omatik.toml` and `AGENTS.md`, in a session that saves and resumes. The model is any OpenAI-compatible endpoint, cloud or local. The bar is a good line-based session with the terminal's own scrollback; a full-screen TUI is permanently out.

- Scripted work: CI review and fix bots, migrations, one-shot fixes

  Nobody is watching and nobody can answer a prompt. A pipeline step or a shell script starts `omatik run "<prompt>"` or feeds the prompt on stdin, follows the JSONL events, and branches on the documented exit code. A review bot reads a change and reports on it; a fix bot or a one-shot fix changes the code and exits; a migration does the same across many files. Context compaction is not committed, so a run has to fit one context: the calling script splits a big migration into one run per piece, and when the pieces depend on each other the first run can write a plan file for the later ones to follow. This is the case the headless slice, the first to ship, has to carry. Machine mode is the product here: a stable event format, documented exit codes, and a defined outcome for `ask` when nobody can answer (an open point below). If `ask` is treated as deny, as proposed under Open points, everything a run needs has to be allowed in `omatik.toml` before it starts. Passwords stay with the script: the agent works without the job's passwords, and the script pushes or posts the result itself. What a command may see of omatik's own secrets is an open point below.

- Home lab and server admin over SSH

  A server or a home lab machine, reached over SSH, with omatik running on the host: one static binary, zero configuration, the host's own shell. The work is everyday administration: inspecting state, reading logs, editing service configuration, restarting services. This is a case for the permission policy and the audit of every prompt, tool call and output. The model endpoint can be a cloud provider or a local server.

- Air-gapped and on-prem private code assistant

  A network with no route to the internet (air-gapped), or one where the code has to stay inside the company (on-prem). omatik points at a local OpenAI-compatible server (Ollama, llama.cpp, LM Studio, vLLM), so no code and no prompt has to leave the room, and it sends no telemetry, permanently. The binary is one file to copy in; everything it grows by is a file to drop in or a separate process to point at. It is used the same way as anywhere else: chat mode, `omatik run`, or `omatik serve`.

- Embedded Linux devices: diagnostics, config, small patches

  A Raspberry Pi-class board, with tens of MB of RAM to spare for omatik. The static binary goes on the device, and whatever it needs beyond the built-in tools it runs through the device's own shell. For now that means the two committed architectures, x86_64 and aarch64; 32-bit ARM boards are outside them. Many embedded systems have only BusyBox, so the shell tool has to work with a basic POSIX shell. The work is reading logs and system state, changing configuration files, and making small fixes to what runs there. The device is driven over SSH, or through `omatik serve` by a client such as DropTerm.

- Robotics maintenance only

  A robot's companion computer, doing the same work as on any embedded device: diagnose, configure, patch. "Only" is the bound. Real-time control and safety-critical systems are non-goals: omatik keeps the robot's computer working and stays out of what controls the robot.

**What makes it different:** integration (DropTerm, a desktop client, devices), not the number of features.

## Requirements

These cannot be traded away.

1. **Light.** One static binary for x86_64 and aarch64 (musl), tens of MB of RAM, instant startup, a small dependency tree. Every crate must justify itself against this ceiling. No telemetry, permanently. Apache-2.0.
2. **Headless first.** The smallest end-to-end slice ships before any user-facing experience.
3. **Machine mode is a product.** Structured event output is a first-class interface with a documented, stable format. It is not a debug flag.
4. **Progressive.** It works with zero configuration. Each further capability is added by dropping in a file, pointing at an external process, or running a larger build. The core does not grow to accommodate it.
5. **Open models.** OpenAI-compatible providers come first, cloud or local, so no code or data has to leave the room.
6. **Out-of-process extensions only.** This is the whole plugin system: MCP servers for tools, skills in markdown, hooks as subprocesses. No in-process plugins, ever.
7. **Safety rails from day one.** A TOML permission policy (allow, ask, deny) and an event-sourced audit of every prompt, tool call and output.
8. **Embeddable and composable.** `omatik-core` is a library other programs can build on, and it works as an orchestrator: it runs by the rules it is given, such as the permission policy, and it keeps two things in its own hands, the order of a run and the permission check. Everything that can be an adapter is one, so a program building on the core opts in to only what it needs. Provider, storage, tools and event output are adapters from the start, and any adapter can be combined with any other. The core defines the event types; an adapter decides only where events go. The adapters are for programs that embed the library; users of the `omatik` binary extend it out of process only. The HTTP/SSE protocol is a committed milestone and the contract between the core and its clients. The server is kept separate from the core and split as far as is practical.
9. **Spec first.** No module is implemented before its spec is approved.
10. **No full-screen interface.** Full-screen and alternate-screen TUIs are permanently out of the core. Plain-ANSI polish is allowed later.

**Non-goals:** real-time control and safety-critical systems.

## Features

Working list, assembled from the brief and our discussion. Not approved line by line yet.

### Core: works right after install

- `omatik run "<prompt>"`: a one-shot run from the command line or from stdin, for scripts and CI
- Streaming plain-text output
- JSONL event stream: every message, tool call, tool result and usage figure as one JSON line, with documented exit codes
- Plain scrolling chat mode: line-based, with normal terminal scrollback
- Any OpenAI-compatible model endpoint, cloud or local (Ollama, llama.cpp, LM Studio, vLLM), with streaming and tool calls
- Built-in tools: read a file, write or edit a file, run a shell command
- Sessions that save and resume
- An event-sourced audit of every prompt, tool call and output
- Token and cost reporting

### Added by dropping in files (the binary does not change)

- `AGENTS.md`: project instructions, loaded automatically
- `omatik.toml`: allow, ask and deny permission rules
- Skills: markdown files that teach the agent a procedure
- Hooks: the user's own scripts, run on events, able to block an action

### Added by pointing at an external process

- MCP servers: extra tools provided by separate programs

### For other programs

- `omatik-core`: an embeddable Rust library
- `omatik serve`: an HTTP/SSE server that streams events to separate clients such as DropTerm, a desktop app, or a remote machine or device

### Later, not committed

Undo and checkpoints, context compaction, subagents, image input.

None of these is built now. When one is added, it arrives as an adapter or as a tool, and the core does not change for it. The codebase is prepared for that from the start:

- A message is a list of parts, and each part has a kind. Today the only kind is text. A part of an unknown kind is passed through untouched, in memory, in storage and in events. Image input can then arrive as a new kind of part.
- Every saved item and every event says which run it belongs to, and the saved and event formats have a version. Unknown fields and unknown kinds are kept, never dropped.
- A run keeps no global state. Everything it needs comes in through its adapters, and the core does not assume a tool call finishes quickly. A subagent can then be a tool that starts a second run.
- The core asks its adapters at two fixed moments: before a tool runs, handing over the tool's name and arguments, and before the model is asked, where the conversation may be replaced by a shorter one. By default nothing is replaced. Undo and checkpoints, and context compaction, attach to these moments.

A later feature that cannot be built this way is a change to the core and needs the owner's decision.

## Open points

These are gaps in the requirements, not decisions yet.

- The lightness budget has no numbers yet: binary size, RAM, dependency count.
- What `ask` does in a headless run, when nobody can answer. Proposed: treat it as deny.
- One binary, or a light one plus a full one. The brief says one.
- Audit storage: SQLite from day one as briefed, or a plain-text event log first with SQLite added later.
- What a command the agent runs may see of omatik's own secrets, such as the provider key or a CI token, and whether omatik masks secret values in the audit, the event stream and its output. Proposed: a command sees none of them unless the policy allows it, and known secret values are masked everywhere omatik writes or prints.
