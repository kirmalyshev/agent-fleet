---
name: finalize-pr
description: "Human-only PR finalizer for this repo: run /review at the exact head, fix every Critical and Important finding, re-run until clean, then squash-merge only at the reviewed head. Agents must never invoke this skill."
disable-model-invocation: true
allowed-tools: Bash, Agent, Read, Edit, Write
argument-hint: "<PR number>"
---

# Finalize PR

Human-invoked only. `disable-model-invocation: true` is part of the contract: an agent must never
run this skill.

1. Pin the PR head exactly:

```bash
N=<pr>
git fetch -q origin "+refs/heads/main:refs/remotes/origin/main" "+pull/$N/head:refs/review/$N"
HEAD_SHA=$(git rev-parse refs/review/$N)
gh pr view "$N" --json mergeable,headRefOid
```

`headRefOid` must equal `HEAD_SHA`. Stop on a conflict.

2. Run `/review <pr>`. Fix every confirmed Critical and Important finding inside the PR's scope.
Run `cargo fmt --check` and the tests of what you changed, by name; `cargo clippy --all-targets -- -D warnings` and `cargo test` run on GitHub, and must be green at the head. Put the numbers in the PR body or a comment.
3. Push, then run `/review <pr>` again at the new head. Repeat until no Critical or Important
finding remains.
4. Make sure the PR's last comment ends in exactly `VERDICT: READY <full head sha>` for the current
head. If the review report is not already the last comment, post that verdict comment.
5. Re-fetch before merging so `HEAD_SHA` is the clean reviewed head, not the head pinned before the fixes:

```bash
git fetch -q origin "+pull/$N/head:refs/review/$N"
HEAD_SHA=$(git rev-parse refs/review/$N)
gh pr view "$N" --json headRefOid
```

`headRefOid` must still equal `HEAD_SHA`, and the last verdict must name it.
6. Merge only at the reviewed head:

```bash
gh pr merge "$N" --squash --match-head-commit "$HEAD_SHA"
```

7. If the head moved or the verdict is stale, return to step 1. Never merge an unreviewed head.
