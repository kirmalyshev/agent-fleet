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
| Protocol & state | `src/event.rs`, `src/state.rs` + `src/state/**`, `docs/PROTOCOL.md`, `schema/**` | event shape, reducer purity, protocol table and generated schema agree |
| Hub, host & lifecycle | `src/hub.rs`, `src/host.rs` + `src/host/**`, `src/client.rs`, `src/spawn.rs` + `src/spawn/**`, `src/merge.rs` + `src/merge/**` | sequencing, tokens, spawn and merge safety, approved-head handling |
| Machine scanning | `src/scan.rs` + `src/scan/**`, `src/watch.rs`, `src/worktree.rs`, `src/doctor.rs` | ownership checks, no raw kills, stale worktree and process classification |
| CLI, docs & UX | `src/main.rs`, `README.md`, `docs/**`, `.agents/**`, `.claude/**`, `AGENTS.md`, `CONTRIBUTING.md` | help, docs, skills and command behaviour agree |
| Tests | `tests/**`, `src/**` test modules | pure reducer tests use folded events; integration tests use temp dirs only |
| Security & privacy | all non-test code, workflows, schema | public-repo hygiene, no hostnames, users, home paths, tokens or private project names |

A file may activate several reviewers. Spawn the active reviewers in parallel. Give each one the
head sha, base, file list, relevant rules and this instruction: report only real bugs, rule
violations and missing required behaviour; verify line numbers at the head; make no edit; end with
`Files reviewed: N. Findings: N.`

3. Merge their output yourself. Drop duplicates, verify every Critical and Important finding
against the code, and sort by severity then file. Required gate evidence missing from the PR body
is a finding. So is a line of what the change owes (`scripts/merge-gate.sh --owes`) whose answer
or reason is not true. The gates for this repo are: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`. The command table in docs/GUIDE.md (`## Commands`) is regenerated from `agent-fleet --help` when help changes.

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
