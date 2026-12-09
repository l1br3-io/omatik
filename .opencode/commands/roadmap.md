---
description: Rebuild the status board fresh from the repo's own task state
---

Read `tasks/todo.md` and `SPEC.md` in full, and `tasks/plan.md`'s "Open questions" for outstanding rulings. These are the only sources — classify fresh every run and never serve a cached or session-stale board.

Classify each task into exactly one status:

- **done** — its box is checked in `todo.md`; carry the merge sha from its note
- **ready now** — unchecked, and nothing gates starting it (no walk, no ruling)
- **walk** — gated on an owner-run walk (AGENTS.md, the walk rule in the `Intent → skill mapping`)
- **owner** — waiting on an owner ruling or decision
- **gated** — waiting on another task finishing first
- **parked** — unchecked but carrying a dated owner parking note in its todo row; render dimmed and last in its module, and exclude it from the open counts and the closing actionable line

Render one board, module by module in the build order of `SPEC.md`'s capability map, checkpoints styled as milestone rows:

- In ZCode Desktop (visualize skill and a session visualization directory available): load the visualize skill, build the interactive fragment — four stat cards (modules done, ready at the desk, walks open, owner rulings open), filter pills per status with live counts, one section per module — and emit its content reference.
- In any other host: the same content as one markdown table per module, with a Status column.

Close with one line: what is actionable now, and what the rest wait on.
