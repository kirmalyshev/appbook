---
name: review
description: "Report-only multi-reviewer review of one PR or the current branch in this repo: pin the exact head, fan out to domain reviewers, and return ONE ranked findings list plus a head-sha VERDICT. Use when asked for a review, team review or full review. It edits nothing, commits nothing and fixes nothing."
allowed-tools: Bash, Agent, Read
argument-hint: "[PR number, or empty for the current branch]"
---

# Review

Report-only. Make no edit, no commit and no fix. The output is input to the human or agent that
triages the findings.

## Procedure

1. Pin the exact head before reading anything:

```bash
N=<pr>            # empty for the current branch
git fetch -q origin "+refs/heads/main:refs/remotes/origin/main" ${N:+"+pull/$N/head:refs/review/$N"}
HEAD_REF=${N:+refs/review/$N}; HEAD_REF=${HEAD_REF:-HEAD}
HEAD_SHA=$(git rev-parse "$HEAD_REF")
git diff --stat origin/main...$HEAD_REF
git diff --name-only origin/main...$HEAD_REF
[ -n "$N" ] && gh pr view $N --json mergeable,headRefOid
```

Always force-fetch. `headRefOid` must equal `HEAD_SHA`. No diff means no review.

2. Read the repository rules that cover the diff (`AGENTS.md`, `CONTRIBUTING.md`, and the nearest
nested rules file). Classify the changed files and activate only the matching reviewers:

| Reviewer | Files | Owns |
|---|---|---|
| CLI & schema | `src/**` | one yaml input, incremental interview, detection never written back, project data outside this repo |
| Books & capture | `src/books.rs`, `src/thumbs.rs`, `examples/**` | escaped HTML, regenerated output untracked, capture behaviour and demo fixture |
| Skill & process | `skill/**`, `.claude/skills/**`, `.agents/skills/**`, `AGENTS.md`, `CONTRIBUTING.md` | skills drive the CLI, hold no logic or app content, and keep their report/finalize contracts |
| Tests | `tests/**`, `src/**` test modules | behaviour is covered at the library, binary or browser seam |
| Security & privacy | all non-test code, workflows, release files | no secrets, private product data, home paths or app-specific content |
| Release & supply chain | `Cargo*`, `dist-workspace.toml`, `.github/**` | versions, installer smoke, cargo-deny and release implications |

A file may activate several reviewers. Spawn the active reviewers in parallel. Give each one the
head sha, base, file list, relevant rules and this instruction: report only real bugs, rule
violations and missing required behaviour; verify line numbers at the head; make no edit; end with
`Files reviewed: N. Findings: N.`

3. Merge their output yourself. Drop duplicates, verify every Critical and Important finding
against the code, and sort by severity then file. Required gate evidence missing from the PR body
is a finding. The gates for this repo are: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`. This repository has no bun or TypeScript gate.

4. Return exactly one report in this shape:

```markdown
## Review report (head <full sha>)

Reviewers: <ran/skipped and why>
What holds: <bullets, file:line evidence>

## Findings
1. **[Critical]** `path/to/file:123` — short claim. Failure scenario: <what breaks, for whom, when>.
2. **[Important]** `path/to/file:45` — short claim. Failure scenario: <what breaks, for whom, when>.

## Notes
- <Minor, Nit, unverifiable or non-blocking observations>

VERDICT: READY <full sha>
```

With no findings, write `None.` under Findings. Use `VERDICT: BLOCK <full sha> <reason>` when a
Critical or Important finding is confirmed. The verdict must be the last line and must name the
full head sha. Stop after the report.
