# Omatik — Agent Skills

This project uses the [addyosmani/agent-skills](https://github.com/addyosmani/agent-skills) pack, installed under `.agents/` and `.opencode/`. Reusable workflows (skills), shared checklists (references), lifecycle slash commands, and specialist personas are all wired up and auto-discovered. The owner rulings cited below were made in DropTerm and carry over here.

## Project state

Omatik is a Rust project in the making. As of 2026-12-09 the tree holds research only: no `Cargo.toml`, no git. The `justfile` is DropTerm's, copied verbatim and not yet adapted: its gate recipes do not run here, and its other recipes act on DropTerm itself (`dev-uninstall` would delete the real DropTerm dev launcher and its dev data from this machine, and `uninstall` deletes the installed DropTerm from `/usr` wherever it has the permission), so run none of them. Where a rule below names a gate, it states the contract the scaffold installs and what holds until then.

## Locations

| Asset | Path |
|-------|------|
| Skills | `.agents/skills/<name>/SKILL.md` |
| Shared checklists | `.agents/references/*.md` |
| Slash commands | `.opencode/commands/*.md`, mirrored to `.zcode/commands/*.md` for ZCode |
| Personas (subagents) | `.opencode/agents/*.md` |

## Core rules

- If a task matches a skill, load it with the `skill` tool before acting.
- Follow the skill workflow strictly — do not partially apply it.
- Never skip required steps (spec, plan, test) a skill demands.
- Every change clears the project-wide Definition of Done in `.agents/references/definition-of-done.md`.
- Gates and commands are silent on success and announce on failure: a concise result on success, failures surfaced prominently instead of buried.

## Intent → skill mapping

- New feature / significant change → `spec-driven-development`, then `incremental-implementation` + `test-driven-development`
- Implementing a chunk task, with or without `/build` → `staying-inside-the-task` — owner ruling (2026-11-29): a task is done by what its text asks, and by that alone
- Planning / breakdown → `planning-and-task-breakdown`
- Bug / failure / unexpected behavior → `debugging-and-error-recovery`
- Code review → `code-review-and-quality`
- Refactoring / simplification → `code-simplification`
- API or module boundary design → `api-and-interface-design`
- Rust code / review → `rust-best-practices`
- Security-sensitive input, auth, secrets, dependencies → `security-and-hardening`
- Performance requirements or suspected regressions → `performance-optimization`
- Cutting a release / publishing a version → none yet: the project has no release process, and the agent says so instead of improvising one
- A **walk** — proof a headless run cannot give: a runtime check on a live session (a checklist row, a platform or environment session), or a script written to exercise a feature (a walk fixture and its pins) — → **ask the owner first** (owner ruling, 2026-11-29): at `/spec`, `/planning`, and `/build` alike, one structured question before any walk is written or built, be it a walk row, a walk fixture, or an owner-walk checkpoint; until the answer is yes the spec and the plan carry none. An approved walk is owner-run (owner ruling, 2026-11-14): the agent never runs or dispatches it; it hands over one concise instruction, the rows to walk, the build to install, the harness and snapshot, the evidence each clause needs, and records only the owner's reported result
- Making a change (always) → `git-workflow-and-versioning`

## Slash commands

`/spec`, `/planning`, `/build [auto]`, `/test`, `/review`, `/constraints`, `/code-simplify`, `/ship`, `/roadmap`, `/webperf`. Run `/ship` before merge for a parallel fan-out review; `/roadmap` rebuilds the status board fresh from `tasks/todo.md` + `SPEC.md` (interactive in ZCode Desktop, a table elsewhere): it never serves a cached snapshot. In opencode the planning command is `/plan`; `/plan` is a reserved built-in in ZCode, so its mirror there is named `planning.md`.

## Personas

`code-reviewer`, `security-auditor`, `test-engineer`, `web-performance-auditor` — single-role subagents invoked by `/ship` / `/webperf` (or directly). **Personas do not invoke other personas**; orchestration belongs to slash commands and the main session (see `.agents/references/orchestration-patterns.md`).

## Research material

- `research/` holds the project's own records, dated and method-stamped: `agentic-tools-feature-survey.md` (what the surveyed coding agents ship, and the notes for a light pure-Rust agent) and `adapt-analysis.md` (the binaries and workspaces under study). Read both before `/spec`.
- A research record is never edited after the fact.
- `research/adapt/` holds downloaded release binaries and source clones of the surveyed tools. Reference only, read by path from the repo root: several carry their own `.git`, `AGENTS.md`, and `CLAUDE.md`, and those are the surveyed projects' rules, not this project's.

## Docs

- A shipped feature ships its user doc: a `docs/` page or section, linked from README's Documentation index.

## Rust project notes

- **Gates run through just recipes, which the scaffold installs.** The `justfile` in the tree is DropTerm's unadapted copy and its gate recipes do not run here, so each gate's interim form is listed below until the scaffold adapts them. The recipes are silent on success and print only on failure; raw cargo prints either way.
  - `just test <path>` runs the tests of what a task touched, and nothing wider (owner ruling, 2026-12-06). A path converts to its module filter (`src/a/b.rs` → `a::b`; a `tests/*.rs` path → `--test <stem>`); a plain word goes to libtest as a substring filter. Name the file that holds the tests, a move's parent: an area file's filter can match no test and pass on nothing. Interim: `cargo test --lib <module path>`, `cargo test --test <stem>`.
  - `just fmt <path>` formats a file, or every `.rs` under a directory. Interim: `rustfmt --edition 2024 <file>`; `cargo fmt -- <file>` formats the whole package.
  - `just check` (fmt-check, clippy, test, size-check, docs-check) is the full gate; `just fmt-check` / `just clippy` / `just test` / `just size-check` / `just docs-check` run one. Interim: the fallback commands under *Gates* in `rust-best-practices`.
- **When gates run.** `just check` runs once per module, at its checkpoint, and once before a change outside any module counts as done.
- **Formatting is called on the change, and only where it applies** (owner ruling, 2026-12-07): when a change touches Rust source and the edit needs it, format what it touched before the task's tests run. The agent judges the need; a change that touched no Rust file runs no format. `just fmt` with no path is `cargo fmt --all`, the module's closing run: once per module that changed Rust, at its checkpoint right before `just check`.
- **No `.rs` file exceeds 3,000 lines** — rustc's own tidy cap (`const LINES: usize = 3000`), adopted 2026-12-06. Files over it when the gate is installed are pinned at their then-current length in `scripts/file-size-allowlist.txt`: a pinned file may not grow, and its entry is deleted once it drops back to the cap. Never raise a pin; split the file.
- **Modules are balanced in size and scope** (Microsoft Pragmatic Rust Guidelines, `M-BALANCED-MODULES`): essential items sit at the module root, and the rest group by use case (`account`, `network`, `status`), never by kind (`traits`, `errors`, `types`). When a file hits the 3,000-line cap, that rule picks the boundary names, not line arithmetic.
- **Unit tests live inline in `#[cfg(test)] mod tests`.** When a test module outgrows ~500 lines, move it to a sibling `tests.rs` (e.g. `src/app/tests.rs`) declared as `#[cfg(test)] mod tests;` — it stays a child module, keeping private access and cfg gating while keeping whole-file reads cheap for agents. Never move unit tests to a top-level `tests/` dir; that is integration-test territory and loses private access.

## Spec & task artifacts (local, kept out of git)

- `SPEC.md` is the master index: the capability map (module ids, dependency direction, build order) and per-module status. Per-module specs live at `SPEC-<module-id>.md`; per-module task chunks at `tasks/<module-id>.md`. Global aggregates: `tasks/plan.md` and `tasks/todo.md`.
- The set is local working state and is never committed (owner ruling, 2026-11-19). Each checkout grows its own set as `/spec` and `/planning` write it; nothing crosses worktrees through git. It belongs in `.gitignore` (`SPEC*.md`, `/tasks`) once the repo is under git.
- Module ids come from the capability map in `SPEC.md`, are chosen once, and are never renamed mid-initiative.
- Before implementing: read `SPEC.md` for orientation, then load the module's `SPEC-<id>.md` and `tasks/<id>.md` chunk. Never implement a module whose spec is not approved or whose chunk is not written.
- `/build` consumes the chunk files; see `.opencode/commands/build.md` (mirrored at `.zcode/commands/build.md`).
- PRs copy the success criteria they need into the PR body: the spec set is not in-tree, so reviewers cannot follow links into it.
- Worktrees: a lane edits only its own modules' spec and chunk (plus the shared `SPEC.md` status lines and `tasks/todo.md` rows).

## File creation

Default to fewer, larger, cohesive files. File boundaries should follow
what changes together, not how much there is.

Extract a new file or subdirectory only when **all** of these are true:

- **The trigger has fired** — during a single feature or task, you keep
  editing unrelated sections of the same file.
- **One concept, one name** — the new unit maps to a concept you can name
  in a word or short phrase (`stringset`, `auth` — never `util`,
  `common`, `misc`), and the name works as a meaningful prefix for
  everything inside it.
- **It stands on its own** — its contents change together and don't need
  what they're being extracted from.

Before extracting, try in-file structure first: grouping related items
together, section comments, or narrowing scope often resolves the
discomfort without a new file.

Length alone is never a reason to split. Size is a lagging indicator —
it confirms a boundary you already noticed, it never creates one. The
typical failure mode: a long file becomes `utils`, `helpers`, and
`types` — same content, names that describe nothing, and every future
edit spans three files. When in doubt, don't extract; a long file is
cheaper to live with than a wrong boundary.

The bias runs in reverse too: sibling files that always change together
are merge candidates.

This guidance assumes module/namespace-oriented languages (Rust, Go,
JavaScript/TypeScript). It does not apply to frameworks that enforce
one-class-per-file patterns.
