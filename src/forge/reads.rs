//! What a merge asks a forge before it writes anything.

use std::time::Duration;

use anyhow::Result;
use serde::Deserialize;

use super::github::reads as github;

/// How long one call of the forge may run where the caller has no limit of its own.
pub const LIMIT: Duration = super::github::LIMIT;

/// How the forge of a repository is asked: the program (`super::program`) and how long one call
/// may run. One that gives no answer is an Err.
#[derive(Debug, Clone, Copy)]
pub struct Via<'a> {
    pub program: &'a str,
    pub limit: Duration,
}

/// The forge said what was asked for is not there.
#[derive(Debug)]
pub struct NotFound;

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HTTP 404")
    }
}

impl std::error::Error for NotFound {}

/// `s` as a part of a URL's path or query, `/` kept.
pub fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A PR as the merge reads it.
#[derive(Debug, Clone)]
pub struct MergeView {
    /// `OPEN`, `MERGED` or `CLOSED`.
    pub state: String,
    pub head: String,
    pub base: String,
    /// `MERGEABLE`, `CONFLICTING` or `UNKNOWN`.
    pub mergeable: String,
    /// The merge commit, once merged.
    pub commit: Option<String>,
    pub title: Option<crate::event::ForgeTitle>,
}

/// The branch a PR's head is on.
#[derive(Debug, Clone)]
pub struct HeadBranch {
    pub name: Option<String>,
    /// Whether it lies in another repository; `None` when the forge does not say.
    pub elsewhere: Option<bool>,
}

/// One run of a check.
#[derive(Debug, Clone, Deserialize)]
pub struct CheckRun {
    pub id: u64,
    pub status: String,
    pub conclusion: Option<String>,
}

/// The state, head, base, mergeability and merge commit of `<repo>#<pr>`; an answer with no
/// head or base is an Err.
pub async fn merge_view(via: Via<'_>, repo: &str, pr: u64) -> Result<MergeView> {
    github::merge_view(via, repo, pr).await
}

/// The branch `<repo>#<pr>` merges into.
pub async fn base_branch(via: Via<'_>, repo: &str, pr: u64) -> Result<String> {
    github::base_branch(via, repo, pr).await
}

/// The commit the head of `<repo>#<pr>` is, as answered: empty when the forge names none.
pub async fn head_sha(via: Via<'_>, repo: &str, pr: u64) -> Result<String> {
    match super::server_head(repo, pr).await? {
        Some(head) => Ok(head),
        None => github::head_sha(via, repo, pr).await,
    }
}

/// The branch the head of `<repo>#<pr>` is on.
pub async fn head_branch(via: Via<'_>, repo: &str, pr: u64) -> Result<HeadBranch> {
    github::head_branch(via, repo, pr).await
}

/// The file at `path` of `repo` on the branch `at` (the default branch when empty); `None` only
/// when the forge says it is not there.
pub async fn file(via: Via<'_>, repo: &str, path: &str, at: &str) -> Result<Option<String>> {
    github::file(via, repo, path, at).await
}

/// What stands at `path` on the branch `at`: its kind (`submodule`, `file`), its sha and, for a
/// submodule, its URL.
pub async fn entry_at(
    via: Via<'_>,
    repo: &str,
    path: &str,
    at: &str,
) -> Result<(String, String, String)> {
    github::entry_at(via, repo, path, at).await
}

/// The files of `<repo>#<pr>` whose patch moves a submodule pin, each with that patch.
pub async fn submodule_patches(via: Via<'_>, repo: &str, pr: u64) -> Result<Vec<(String, String)>> {
    github::submodule_patches(via, repo, pr).await
}

/// The paths `<repo>#<pr>` changes, a renamed file's old path included.
pub async fn changed_paths(via: Via<'_>, repo: &str, pr: u64) -> Result<Vec<String>> {
    github::changed_paths(via, repo, pr).await
}

/// How `to` stands to `from` (`ahead`, `identical`, `behind`, `diverged`), as answered.
pub async fn compare(via: Via<'_>, repo: &str, from: &str, to: &str) -> Result<String> {
    github::compare(via, repo, from, to).await
}

/// The description of `<repo>#<pr>`.
pub async fn pr_body(via: Via<'_>, repo: &str, pr: u64) -> Result<String> {
    github::pr_body(via, repo, pr).await
}

/// [`pr_body`] read from the forge's whole answer, as a batch asks it.
pub async fn pr_body_in_json(via: Via<'_>, repo: &str, pr: u64) -> Result<String> {
    github::pr_body_in_json(via, repo, pr).await
}

/// Whether `<repo>#<pr>` is a draft.
pub async fn is_draft(via: Via<'_>, repo: &str, pr: u64) -> Result<bool> {
    github::is_draft(via, repo, pr).await
}

/// The labels on `<repo>#<pr>`.
pub async fn pr_labels(via: Via<'_>, repo: &str, pr: u64) -> Result<Vec<String>> {
    github::pr_labels(via, repo, pr).await
}

/// The required checks of `<repo>#<pr>`, as a JSON array of `{name, bucket, link}`; `bucket` is
/// `pass`, `skipping`, `pending`, `fail` or `cancel`. An Err that says `checks reported` is a
/// repository with none.
pub async fn required_checks(via: Via<'_>, repo: &str, pr: u64) -> Result<String> {
    github::required_checks(via, repo, pr).await
}

/// The runs of the check `name` at `sha`.
pub async fn check_runs(via: Via<'_>, repo: &str, sha: &str, name: &str) -> Result<Vec<CheckRun>> {
    github::check_runs(via, repo, sha, name).await
}

/// Whether `<repo>#<pr>` is in the merge queue, and the head it holds; `None` when the forge
/// does not say.
pub async fn in_merge_queue(via: Via<'_>, repo: &str, pr: u64) -> Result<Option<(bool, String)>> {
    github::in_merge_queue(via, repo, pr).await
}
