//! What a merge writes to a forge. A write that failed or gave no answer may have been taken
//! all the same, so it is read back before anything is said of it.

use anyhow::Result;

use super::Via;
use super::github::writes as github;

/// Whether `e` is a call that gave no answer in time.
pub fn timed_out(e: &anyhow::Error) -> bool {
    super::github::timed_out(e)
}

/// Squash-merges `<repo>#<pr>` if its head is still `head`. One call, not read back: what a
/// merged PR means is the merge's.
pub async fn squash_merge(via: Via<'_>, repo: &str, pr: u64, head: &str) -> Result<()> {
    github::squash_merge(via, repo, pr, head).await
}

/// Puts the comment `body` on `<repo>#<pr>`. Ok when the call said so, or when it failed and
/// the PR holds that comment.
pub async fn post_comment(via: Via<'_>, repo: &str, pr: u64, body: &str) -> Result<()> {
    match super::remote_of(repo) {
        Some(server) => server.comment(pr, body).await.map(drop),
        None => github::post_comment(via, repo, pr, body).await,
    }
}

/// Whether a comment of `<repo>#<pr>` starts with `start`. GitHub only, as batches are.
pub async fn has_comment(via: Via<'_>, repo: &str, pr: u64, start: &str) -> Result<bool> {
    github::any_comment(via, repo, pr, |b| b.starts_with(start)).await
}

/// The CI job `job`, as the JSON `never_ran` reads.
pub async fn job(via: Via<'_>, repo: &str, job: &str) -> Result<String> {
    github::job(via, repo, job).await
}

/// Runs the CI job `job` again. Ok when the call said so, or when it failed and the job shows
/// a newer attempt that ran or runs.
pub async fn rerun_job(via: Via<'_>, repo: &str, job: &str) -> Result<()> {
    github::rerun_job(via, repo, job).await
}
