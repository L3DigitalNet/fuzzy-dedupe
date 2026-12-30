<!-- prettier-ignore-start -->

<!-- BEGIN project-standards:agent-handoff -->
<!-- markdownlint-disable MD025 -->
# Agent Handoff

SessionStart injects the handoff state; do not reread it. If a session starts without it, read `docs/handoff/state.md`. Use the repo-local `agent-handoff` skill at closeout and when recording durable facts. Keep project knowledge inside this repository and store credential references only, never values.
<!-- markdownlint-enable MD025 -->
<!-- END project-standards:agent-handoff -->

<!-- prettier-ignore-end -->

<!-- prettier-ignore-start -->

<!-- BEGIN project-standards:github-workflow -->
<!-- markdownlint-disable MD025 -->
# GitHub Workflow

This repository's work belongs to the `L3DigitalNet` organization. Route every GitHub work-state action through this table; every row is a `gh-workflow` subcommand unless it says raw `gh`. Load the `github-workflow` skill for triage, a schema audit, T0 or relationship judgment, or rare recovery.

| Action | Command |
| --- | --- |
| Create a typed issue | `new --type T --title S [--field Name=Value]` |
| Set fields or Issue Type | `set --issue N [--type T] [--field Name=Value]` |
| Close or reopen an issue | `close --issue N --as done\|dropped` / `reopen --issue N --workflow V` |
| Check or read an issue or PR | `check`/`receipt --issue N` or `--pr N`; `check --pr N --through PHASE` |
| Summary / schema audit | `summary` / `audit` |
| Open a draft PR | raw `gh pr create --draft --body-file PATH` |
| Ready, then merge | `ready --pr N` / `merge --pr N [--method M] [--auto]`; both: `land --pr N` |
| Close an open Final unmerged | `close --pr N --as OUTCOME --reason S` |
| Classify admission | `admission --branch B [--offline]` |

All accept `--output human|json`; the binary is at `.agents/skills/github-workflow/bin/gh-workflow` and its `.claude/` twin; its refusals name valid values. These rules bind even if the skill was never loaded:

- An operator instruction is sufficient authority for the action it names. You author acceptance criteria and admit work to `Ready`; open state never implies it.
- Every commit on a governed branch carries one `Workflow-Admission` trailer: `T0` (trivial prose repair, no protected surface), `PR #N` (written by `merge`), `handoff` (touches only `docs/handoff/**`, `docs/STATUS.md`, `docs/TODO.md`), or `release`. A commit mixing handoff and other paths is not handoff: like all other work it starts as a draft PR declaring `Final: #N`, `Supporting: #N`, or `Standalone` under `## Governing work`.
- Keep terminal state paired: `Done` closes as completed, `Dropped` as not planned; reopen returns a nonterminal `Workflow` value.
- Never create shadow state labels, mutate organization schema, or bypass live enforcement.
- A related finding you can address this session needs no issue: fix it here when this repository owns it, file it against the owning upstream repository, ask the operator only if it needs its own session.

<!-- markdownlint-enable MD025 -->
<!-- END project-standards:github-workflow -->

<!-- prettier-ignore-end -->

<!-- prettier-ignore-start -->

<!-- BEGIN project-standards:markdown-tooling -->
<!-- markdownlint-disable MD025 -->
# Markdown and structured-text tooling

After changing Markdown, JSON, YAML, or any other file it covers, run `node .standards/packages/markdown-tooling/check.mjs` before claiming completion; `--fix` applies Prettier. Never run Prettier or markdownlint directly, and do not add overlapping tools.
<!-- markdownlint-enable MD025 -->
<!-- END project-standards:markdown-tooling -->

<!-- prettier-ignore-end -->

<!-- markdownlint-disable MD025 -->

# Project subagents

This repository defines four project-level subagents in `.claude/agents/`. Each copies a global roster role (model pin, rules, command-guard hook and body) and adds tools that role lacks. When you orchestrate work here, for example with orchestrator-dispatch, send the legs below to the project role instead of its global source:

| Project role | Derived from | Added tools | Use for |
| --- | --- | --- | --- |
| `rust-engineer` | `engineer` | `LSP` (rust-analyzer) | Rust legs that need diagnosis, design or invariant reasoning |
| `rust-implementer` | `implementer` | `LSP` | Settled, mechanical Rust edits: renames, signature updates, pattern migrations |
| `ui-engineer` | `engineer` | `LSP`, read-only Figma tools, the `figma-design-to-code` skill | egui and UI legs that need detail from a Figma frame |
| `rust-verifier` | `verifier` | `LSP`, read-only Figma tools, the `figma-design-to-code` skill | Refuting Rust and UI claims, including design-review comparisons |

Every other leg keeps its global role: plans and specs (`architect`), gates (`gate-runner`), handoff (`closeout`), prose (`docs`), research (`researcher`, `scout`), and security (`security`).

- When a global source role changes in agent-configs, update its project copy in the same change.
- rust-analyzer runs on the workstation, not through rexec. Builds, tests and Clippy still go through rexec, which stays the authoritative check.
- Figma screenshot URLs are short-lived. Treat them as secrets, and never commit them.
- `.agents/command-guard-allow.txt` holds the standing read-only Bash grants for `verifier` and `rust-verifier`.

<!-- markdownlint-enable MD025 -->
