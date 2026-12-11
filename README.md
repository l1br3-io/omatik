# omatik

A light AI agent core that runs anywhere a shell exists: a laptop, a server, CI, a Raspberry Pi, or a robot's companion computer. It is plain-CLI first and machine-mode first: a prompt goes in over a shell, the model's answer or the run's events come out, and every prompt, tool call and output is recorded. Rich UIs are optional separate clients and never part of the core.

The agent works on a codebase through built-in tools (read a file, write or edit a file, run a shell command) under a permission policy read from `omatik.toml`, with any OpenAI-compatible endpoint as the model, cloud or local. It is one static binary with zero configuration, and it sends no telemetry.

## Documentation

- [The command](docs/cli.md) — `omatik run`: the command and its flags, the two output formats, the exit codes, and the settings.
- [Events](docs/events.md) — the kinds of thing a run reports, one JSON object per line, the change rule, and the exit codes.
- [The core](docs/core.md) — what a program that embeds `omatik-core` hands in, the order of a run, and what happens when an adapter is left out.
- [Models](docs/models.md) — the three settings that point omatik at an endpoint, the two sets of names they are read from, and what each error means.
- [The tools](docs/tools.md) — the four built-in tools, their arguments and limits, and what a command can see of the environment.
- [Configuration](docs/config.md) — the permission rules and the secrets list of `omatik.toml`: the patterns, the strictest rule that wins, the default, and what happens to a mistaken file.
- [Instructions](docs/instructions.md) — the `AGENTS.md` files and skills the model is told of: where to put them, the order they are read in, and the caps.
- [Sessions](docs/sessions.md) — where runs are kept, what is in a session file, how to resume one, and that nothing is deleted.
- [Hooks](docs/hooks.md) — your own scripts at the four moments of a run: what a hook is given, what its exit code means, and its time limit.
- [The chat](docs/chat.md) — `omatik chat`: the session line by line, the question and its three answers, the commands, and Ctrl-C.
- [The serve](docs/serve.md) — `omatik serve`: the routes a client drives runs over, the stream of events, the token and where it listens.
- [MCP servers](docs/mcp.md) — extra tools from MCP servers named in `omatik.toml`: how to name one, how its tools appear and are permitted, and when it runs and ends.
