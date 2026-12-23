# Pull Request Standard

The pull request is the execution record for a work contract. From package version 1.7 this reference also owns _admission_: how a change reaches a governed branch at all, what a PR declares about the work it serves, and what a PR must say before it is ready. Repository rulesets, branch protection, and required checks still decide what is mechanically permitted; nothing here authorizes routing around them.

## Admission: governed branches and four classes

Admission asks how a commit reaches a branch this repository governs. Two branch classes are governed and one is not.

| Branch class | Declared by | Meaning |
| --- | --- | --- |
| Default branch | the repository's own default | The publication branch. Governed. |
| Integration branch | the `integration_branch` option; empty means there is none | The single long-lived branch where authored work lands. Governed. |
| Topic branch | everything else | Ungoverned while it is open. Its commits are admitted when they land on a governed branch, not when they are written. |

A commit authored onto a governed branch is admitted by exactly one of four classes, and carries exactly one `Workflow-Admission` trailer declaring which. There is no fifth class and no repository-configurable middle ground.

| Admission class | Trailer | Written by |
| --- | --- | --- |
| T0 | `Workflow-Admission: T0` | you, standing behind the predicate below |
| Pull request | `Workflow-Admission: PR #N` | `merge --pr N`, into the merge or squash commit it creates; a merge commit also admits the topic commits it brought in. A rebase landing gets no trailer, so its commits are unadmitted |
| Handoff | `Workflow-Admission: handoff` | you, for a commit that touches only the handoff paths |
| Release | `Workflow-Admission: release`, or a subject beginning with `release_subject_prefix` | the repository's own release tooling |

Promotion from the integration branch to the default branch authors no commit: it is a fast-forward, or a merge whose provenance is that every commit it introduces was already admitted upstream. The obligation therefore attaches where work is written, never where it is published: an integration branch is governed rather than exempt, and there is no moment at promotion at which a missing declaration could be supplied.

### T0

T0 is a conjunctive predicate: every condition must hold, and one failure disqualifies the whole change.

1. Every hunk is an unambiguous spelling, grammar, punctuation, or prose-reflow correction.
2. Every proposition, obligation, instruction, identifier, reference, and machine interpretation is unchanged.
3. No protected surface is touched (below).
4. The change lies outside the scope of active governed work.
5. No non-T0 change is mixed in.
6. It spans at most 3 files and at most 30 added-plus-deleted lines.
7. Repository validation passes.
8. Repository instructions and live GitHub enforcement permit the push.

The file and line ceiling is a blast-radius backstop, not the test. Semantic impact is the boundary: a two-word edit that changes what a sentence obliges is not T0, and neither is a typo fix inside a code block.

**Protected surfaces.** Executable source and tests; comments; scripts; structured or machine-consumed data; CI, build, deploy, and infrastructure configuration; dependencies and lockfiles; schemas and migrations; generated, digest, or release state; security or enforcement material; code blocks and operational command examples; and normative decisions, specifications, standards, policy, acceptance criteria, legal text, or work-state records.

A direct T0 commit carries exactly one trailer:

```text
Workflow-Admission: T0
```

The trailer is a classification you apply and stand behind — no subcommand evaluates the predicate, and none can, because conditions 1, 2, and 4 are judgments about meaning.

### The handoff class

A commit whose every path lies in the handoff set is admitted directly and carries `Workflow-Admission: handoff`:

```text
docs/handoff/**
docs/STATUS.md
docs/TODO.md
```

Those are exactly the document artifacts the `agent-handoff` standard owns. The set is fixed by this standard and `policy.toml` cannot extend it: an extensible exempt set is a live bypass surface, because an agent could widen it to cover its own change. The single knob is `handoff_admission = "none"`, which removes the class entirely for a repository that has not adopted `agent-handoff` and whose `docs/TODO.md` is an ordinary document.

**A mixed commit is not a handoff commit.** Any handoff path plus any non-exempt path in the same commit is governed by the pull-request rule, however the split falls. The exemption covers closeout bookkeeping; it is never a wrapper that carries unrelated work in with it.

A handoff-only commit that carries no trailer is its own finding rather than an unadmitted commit. The paths are checkable, but a declaration its author stands behind is not derivable from them.

### Everything else

Everything that is not T0, handoff, or release begins as a draft pull request. Draft is the default because it makes Ready a real boundary: structural problems are visible before anyone is asked to review, and no reviewer is summoned by an incomplete change. `merge --pr N` writes `Workflow-Admission: PR #N` into the commit it creates, so pull-request provenance becomes a fact a checker can read from `git log` alone and nobody has to remember to record it.

### What enforces this, and what does not

`gh-workflow admission --branch B [--since REF] [--offline]` classifies every commit in `floor..B` by the rules above, exits 1 listing the commits no class admits, and names for each one the trailer or route that would have satisfied it.

- **`B` is one ref name or one commit id:** a branch, a remote-tracking ref such as `origin/testing`, a full `refs/…` name, or a SHA. A revision expression is refused (`..` or `...`, `^`, `~`, `@{`, `:`, a leading `-`, or whitespace), as is a name that resolves to no commit.
- **The floor is exclusive.** `admission_floor` (or `--since`) names the last commit exempt from enforcement, so the floor commit itself is never classified. Set it to the last pre-adoption commit, as a fixed SHA; a moving ref such as the branch name never selects a commit. Until the first commit after the floor lands the range is empty and `admission` exits 1 with `GHW-ADMISSION-EMPTY-RANGE`, so a CI job wired up in the adoption change stays red until the next commit. The floor exists because adoption cannot rewrite history and a permanently red control is an ignored control.
- **Merge commits admit their topic commits.** `admission` walks `B`'s first-parent chain. A mainline merge commit carrying a valid `Workflow-Admission: PR #N` trailer admits every in-range commit it brought in through its other parents and counts as one pull-request admission; a commit two merges brought in belongs to the first. A merge without a valid pull-request trailer, a T0 merge included, admits nothing, and the commits it brought in keep their own classification.
- **The trailer must be the message's final paragraph and must follow the subject;** a message whose only paragraph is the trailer declares nothing.
- **Two assurance levels.** Offline, a well-formed `PR #N` trailer is trusted as written, including when it admits a merge's topic commits, so an offline pass shows every commit is declared, not that the declarations are authentic. Authenticated, `admission` also proves that GitHub's answer is about pull request N, that N is merged (its `merged` and `merged_at` agree), that this commit is N's merge commit, and that N merged into `B` or `integration_branch`.
- **Full history is required.** A shallow checkout is refused, so a CI job needs `fetch-depth: 0`.

The `release` class is admitted on the author's word alone: neither an explicit `Workflow-Admission: release` trailer nor a subject matching `release_subject_prefix` is checked against the paths the commit touches, the branch it lands on, or any version change. It records the release route rather than enforcing it, so keep the prefix narrow enough that ordinary work cannot match it.

#### Admission findings

Every code below exits 1. The first three are refusals that print no report; the rest are findings on a commit, or on the run.

| Code | Meaning | Clears when |
| --- | --- | --- |
| `GHW-ADMISSION-BRANCH-INVALID` | `--branch` (or `integration_branch`) is a revision expression or resolves to no commit | you pass one existing ref name or commit id |
| `GHW-ADMISSION-SHALLOW` | the checkout's history is truncated, so nothing can be attested | the full history is fetched (`git fetch --unshallow`, or `fetch-depth: 0`) |
| `GHW-ADMISSION-FLOOR-UNRELATED` | the floor is not an ancestor of `B` | the floor names a commit on `B` |
| `GHW-ADMISSION-EMPTY-RANGE` | `floor..B` holds no commit, so the run attests nothing | a commit lands after a fixed floor, or the floor is corrected |
| `GHW-ADMISSION-MISSING` | no trailer and no other class admits the commit | the commit is repaired, the floor moves past it, or the operator decides |
| `GHW-ADMISSION-TRAILER-INVALID` / `-TRAILER-CONFLICT` | the trailer is malformed, or the commit declares more than one class | the commit carries exactly one valid trailer |
| `GHW-ADMISSION-HANDOFF-UNDECLARED` / `-HANDOFF-MIXED` / `-HANDOFF-DISABLED` | a handoff-only commit without its trailer; a handoff trailer on a commit touching any other path, or none; a handoff trailer where `handoff_admission = "none"` | the commit's paths and trailer agree |
| `GHW-ADMISSION-PR-DUPLICATE` | the commit declares a `PR #N` an older commit in the range already declared; one pull request lands once | the trailer names the pull request that actually admitted the commit |
| `GHW-ADMISSION-PR-NOT-MERGED` | online, the cited pull request is not merged (or its `merged` and `merged_at` disagree), or this commit is not its merge commit | the trailer names the pull request that actually admitted the commit |
| `GHW-ADMISSION-PR-BASE` | online, the cited pull request merged into a branch that is neither `B` nor `integration_branch` | the change lands through a pull request whose base is governed |
| `GHW-ADMISSION-PR-UNVERIFIED` | online, GitHub answered about a different pull request than the trailer cites | a rerun gets an answer about the cited pull request, or you accept trailer-only evidence with `--offline` |

Nothing runs it for you. This package contributes no workflow to `.github/`, so a repository that has not wired `admission` into its own CI has the rule and no coverage — that gap is stated here rather than implied away. Retrospectively, `git log --grep 'Workflow-Admission: T0'` still enumerates every direct admission for an on-demand audit. There is no routine report and no standing register of admitted commits.

## Governing work

Every PR declares exactly one canonical relationship beneath an exact `## Governing work` heading, as the entire content of that section:

| Declaration | Meaning |
| --- | --- |
| `Final: #N` | This PR claims to satisfy every remaining acceptance criterion of Issue #N. |
| `Supporting: #N` | This PR contributes to Issue #N without claiming completion. |
| `Standalone` | This PR owns its own outcome, acceptance criteria, and risk; it has no governing Issue. |

The declarations are mutually exclusive, and only these three spellings establish the relationship — a closing keyword, a title mention, or prose elsewhere in the body does not. One Issue may have any number of Supporting PRs but at most one open Final. The GitHub closing keyword is restricted to an exact `Closes #N` on a Final PR; a Supporting or Standalone PR that carries one is declaring a completion it does not own.

The relationship is mutable only while the PR is a draft and auto-merge is disabled; changing it after that requires returning the PR to draft, and Structural and Ready validation run again. A terminal PR's relationship is immutable evidence: a historical contradiction is recorded as an additive evidence-integrity finding, never repaired by rewriting the body.

## The ready contract

A PR that is ready for review has exactly four required sections:

```markdown
## Summary

What changed and why.

## Governing work

Final: #N | Supporting: #N | Standalone

## Acceptance coverage

How this change satisfies the governing acceptance criteria — the Issue's for Final and Supporting, its own for Standalone.

## Verification

Commands and checks actually executed, with their outcomes.
```

Four sections, no boilerplate: there is no empty "Risk" or "Follow-up" heading to fill in when there is nothing to say. **Acceptance coverage** ties the change to stated criteria so a reviewer can judge completeness without reconstructing intent. **Verification** records what actually ran; a command listed there but never executed is a false evidence claim.

A Standalone PR additionally declares its own risk on the line immediately after `Standalone`:

```text
Change risk: R2 Moderate
```

The value is one of exactly `R1 Low`, `R2 Moderate`, `R3 High`, or `R4 Critical` — the same four spellings [org-schema.yaml](org-schema.yaml) gives the `Change risk` field, because a Standalone PR's declaration is authoritative in the same way an Issue's field value is. A bare `R2` is refused: the Ready gate reports `GHW-PR-READY-RISK-INVALID` and names the four accepted values.

`Change risk` measures how dangerous it is to implement the change incorrectly. `R1 Low` takes normal tests and review; `R2 Moderate` adds an acceptance-criteria trace and focused regression coverage; `R3 High` adds independent review, negative testing, and explicit rollback consideration. **`R4 Critical` requires evidence, in the Summary or Acceptance coverage, of all four of:** a plan agreed before implementation, a recovery or rollback procedure, negative testing, and independent verification. `R4 Critical` requires no ceremonial Issue and no second approval — the controls are technical, not procedural. [review-checklist.md](review-checklist.md) carries the review ladder these values drive.

## Required-check evidence

The Merge gate (`check --pr N --through merge`, `merge`, `land`) and the summary's CI column judge a head commit's required checks the same way. Repository rulesets and branch protection decide which checks are required; the tool only reads that answer.

- **Requirements.** Required names come from rulesets and from classic protection's `contexts` and `checks` together. A check pinned to an app (classic `app_id`, ruleset `integration_id`) is satisfied only by that app's runs; an unpinned check accepts any app's run, or a commit status alone.
- **One effective result per check.** Runs replace each other only within one provable producer (one GitHub Actions workflow, otherwise one check suite), and the newest start time wins there. A queued run with no start time is pending. Results from different producers that disagree, or that tie on start time and disagree, cannot be ordered and block with `GHW-PR-MERGE-CHECK-AMBIGUOUS`.
- **Commit statuses count.** A failing commit status with a required check's name blocks even beside a passing run.
- **Some evidence never satisfies a check.** A `workflow_dispatch` run never counts, so dispatch-only evidence reads `GHW-PR-MERGE-CHECK-MISSING`. A run the tool cannot classify (no app or an empty `app` object, no identifiable workflow run, a job URL naming workflow run 0, or contradictory identity) never counts as a success, and if it reports anything else it blocks with `GHW-PR-MERGE-CHECK-AMBIGUOUS`.
- **An unreadable read is an error, not absent evidence.** A 404, a `null` or malformed body, a failed later page, a missing or changing `total_count`, or an entry without an id on a check-run, commit-status, or workflow-run read exits 3. A ruleset or protection response that is `null` or malformed, or a rule with no `type`, is unknown enforcement (`GHW-PR-MERGE-ENFORCEMENT-UNKNOWN`), which blocks merge.
- **The CI column matches Merge.** It reads `passing`, `failing`, or `pending`, and `—` when the commit reports no CI. It can differ from the Merge gate only through checks nothing requires. It never reads `passing` while a base branch's enforcement is unknown: evidence that would otherwise pass reads `pending`, failing evidence still reads `failing`, and no evidence still reads `—`.

## Lifecycle coherence

The governing Issue's `Workflow` field is the sole lifecycle authority for governed work. A PR is evidence; merging is an event, not a lifecycle write.

| Condition | Requirement |
| --- | --- |
| Open Final or Supporting PR | Issue `Workflow` is `In progress`, `In review`, or `Blocked` |
| Final PR marked ready | Issue `Workflow` is `In review` or `Blocked`; `ready --pr N` performs the `In progress` → `In review` synchronization itself |
| Final PR merging | Refused while the Issue is `Blocked` |
| Supporting PR merging | Permitted while the Issue is `Blocked` only with explicit acceptance-coverage rationale that neither resolves nor conceals the blocker |
| Final PR merged | `merge --pr N` converges the Issue to `Workflow = Done` and closes it as completed, in the same call |
| Whole admission in one call | `land --pr N` advances an Issue still `Ready` to `In progress`, then runs the `ready` and `merge` operations and reports the merge commit with the diff that proves the head landed. Fail-closed: any refusal aborts the rest and the receipt names every boundary that completed |
| Supporting or Standalone PR merged | Lifecycle-neutral; never authorizes `Done` |
| Final PR closed unmerged | No lifecycle outcome is inferred; `close --pr N --as OUTCOME --reason S` records an explicit disposition and converges the Issue |

Closing an open Final without a merge is the one PR closure this package owns end to end: it writes an immutable disposition record on the PR before closing it, so the abandonment carries its reason permanently. A record is a comment whose first line is exactly `Final-Disposition: VALUE` (VALUE is the `--as` token) and whose second line is exactly `Reason: S`. A marker on any later line, inside a code fence, indented, or without its `Reason:` line is ordinary discussion, and `check`, `receipt`, and `close --pr` read the same comment the same way. Convergence requires both the Issue's `Workflow` and its native state: closed for `dropped`, open for every other outcome. `close --pr` refuses before writing anything when the declared governing item is a pull request or does not resolve, or when a nonterminal outcome meets an Issue that is neither open nor closed.

## Follow-up work

Durable work discovered during implementation is disposed of before the session ends, never silently lost: fixed in place when this repository owns it and the session can take it, filed against the owning repository when an upstream dependency in the organization owns it, or put to the operator when it warrants its own session. Do not leave significant future work only as a review comment, a prose TODO, or a session note.

## Existing pull requests

A PR opened before this version's conventions is repaired when it is next touched — when a summary, check, ready, or merge run reports it. Nothing scans for incompatible PRs proactively, and no terminal PR's evidence is rewritten to match the current shape.
