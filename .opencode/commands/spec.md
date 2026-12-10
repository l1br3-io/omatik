---
description: Start spec-driven development — write a structured specification before writing code
---

Load the `spec-driven-development` skill with the `skill` tool.

Begin by understanding what the user wants to build. Ask clarifying questions about:
1. The objective and target users
2. Core features and acceptance criteria
3. Tech stack preferences and constraints
4. Known boundaries (what to always do, ask first about, and never do)

Then generate a structured spec covering all six core areas: objective, commands, project structure, code style, testing strategy, and boundaries.

If the request bundles several independently testable capabilities, first propose a capability map (module ids, dependency direction, build order) per the skill's Phase 0 and get it approved, then spec each module in dependency order.

Save the master index (capability map + status) as SPEC.md in the project root and per-module specs as SPEC-<module-id>.md, named by the module id from the approved map. All are local working artifacts, kept out of git (AGENTS.md, "Spec & task artifacts"). When a module's spec is approved, record it with the date in SPEC.md's status table — `/build auto` gates on that marker. Confirm with the user before proceeding.
