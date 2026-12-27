//! The server a repository's entry names, whichever it is: what a caller asks of either.

use anyhow::Result;

use super::{Ended, NotAPr, OpenPr, Opened, PrCommits, gitlab, onedev};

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

    pub async fn open_prs(&self, mine: bool) -> Result<Vec<OpenPr>> {
        either!(self, s => s.open_prs(mine).await)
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
