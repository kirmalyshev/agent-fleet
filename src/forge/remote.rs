//! The server a repository's entry names, whichever it is: what a caller asks of either.

use anyhow::{Context, Result};

use super::{Check, Ended, Landing, NotAPr, OpenPr, Opened, PrCommits, gitlab, onedev};

/// A repository's server.
#[derive(Debug, Clone)]
pub enum Remote {
    OneDev(onedev::Server),
    GitLab(gitlab::Server),
}

/// Asks the server itself the same, whichever it is.
macro_rules! either {
    ($self:ident, $s:ident => $ask:expr) => {
        match $self {
            Remote::OneDev($s) => $ask,
            Remote::GitLab($s) => $ask,
        }
    };
}

impl Remote {
    /// The forge's name, as a person reads it.
    pub fn forge(&self) -> &'static str {
        match self {
            Remote::OneDev(_) => "OneDev",
            Remote::GitLab(_) => "GitLab",
        }
    }

    /// The page of the project's pull requests.
    pub fn pulls_url(&self) -> String {
        either!(self, s => s.pulls_url())
    }

    pub fn pr_url(&self, number: u64) -> String {
        either!(self, s => s.pr_url(number))
    }

    /// The ref a fetch of the head of the pull request `number` asks for.
    pub fn pr_ref(&self, number: u64) -> String {
        match self {
            Remote::OneDev(_) => format!("refs/pulls/{number}/head"),
            Remote::GitLab(_) => format!("refs/merge-requests/{number}/head"),
        }
    }

    /// The ref of the server's preview of the merge of the pull request `number`.
    pub fn merge_ref(&self, number: u64) -> String {
        match self {
            Remote::OneDev(_) => format!("refs/pulls/{number}/merge"),
            Remote::GitLab(_) => format!("refs/merge-requests/{number}/merge"),
        }
    }

    pub(crate) async fn landing(&self, number: u64) -> Result<Landing> {
        either!(self, s => s.landing(number).await)
    }

    /// The commit `branch` of the project is at on the server.
    pub(crate) async fn tip(&self, project: u64, branch: &str) -> Result<String> {
        either!(self, s => s.tip(project, branch).await)
    }

    /// Where a server makes its preview only when asked, asks.
    pub(crate) async fn make_preview(&self, number: u64) -> Result<()> {
        match self {
            Remote::OneDev(_) => Ok(()),
            Remote::GitLab(s) => s.make_preview(number).await,
        }
    }

    /// What the server itself holds against the merge and would not say at a push.
    pub(crate) async fn says_no(&self, number: u64) -> Result<Option<String>> {
        match self {
            Remote::OneDev(_) => Ok(None),
            Remote::GitLab(s) => s.says_no(number).await,
        }
    }

    /// Whether a build runs on the preview commit, or on the head alone: then only a head that
    /// holds the base is built as what lands.
    pub(crate) fn builds_the_preview(&self) -> bool {
        matches!(self, Remote::OneDev(_))
    }

    pub(crate) async fn builds(&self, sha: &str) -> Result<Vec<Check>> {
        match self {
            Remote::OneDev(s) => s.builds(sha).await,
            Remote::GitLab(s) => s
                .builds(sha)
                .await?
                .context("the head has more builds than one page holds, so they are not judged"),
        }
    }

    pub(crate) fn git_url(&self) -> String {
        either!(self, s => s.git_url())
    }

    pub(crate) fn git_header(&self) -> Result<String> {
        either!(self, s => s.git_header())
    }

    pub async fn open_prs(&self, mine: bool) -> Result<Vec<OpenPr>> {
        either!(self, s => s.open_prs(mine).await)
    }

    /// The open pull request whose source is `branch` of the repository itself.
    pub async fn open_of_branch(&self, branch: &str) -> Result<Option<Opened>> {
        either!(self, s => s.open_of_branch(branch).await)
    }

    pub async fn open(
        &self,
        branch: &str,
        head: &str,
        title: &str,
        description: Option<&str>,
        base: Option<&str>,
    ) -> Result<Opened> {
        either!(self, s => s.open(branch, head, title, description, base).await)
    }

    pub async fn comment(&self, number: u64, text: &str) -> Result<String> {
        either!(self, s => s.comment(number, text).await)
    }

    pub async fn pr_open(&self, number: u64) -> Result<bool> {
        either!(self, s => s.pr_open(number).await)
    }

    pub async fn pr_commits(&self, number: u64) -> Result<PrCommits> {
        either!(self, s => s.pr_commits(number).await)
    }

    pub async fn ended_pr(&self, repo: &str, number: u64) -> Result<Option<Ended>> {
        either!(self, s => s.ended_pr(repo, number).await)
    }

    pub async fn not_a_pr(&self, number: u64) -> Option<NotAPr> {
        either!(self, s => s.not_a_pr(number).await)
    }
}
