//! One pull request of a OneDev project, as a `READY` and its review ask about it.

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{Server, quoted};
use crate::forge::{NotAPr, PrCommits};

impl Server {
    /// The pull request the project numbers `number`, `None` when it has none. The list, not
    /// `pulls/<id>`: that id is the server's own, across its projects.
    async fn pull(&self, number: u64) -> Result<Option<Value>> {
        let query = format!(
            "\"Target Project\" is \"{}\" and \"Number\" is \"{number}\"",
            quoted(&self.project)
        );
        let page = [("offset", "0"), ("count", "1"), ("query", query.as_str())];
        let found = self.json("pulls", &page).await?;
        let found = found
            .as_array()
            .with_context(|| format!("{} listed no pull requests", self.base))?;
        Ok(found.first().cloned())
    }

    async fn known(&self, number: u64) -> Result<Value> {
        self.pull(number).await?.with_context(|| {
            format!(
                "{} has no pull request {}#{number}",
                self.base, self.project
            )
        })
    }

    pub(in crate::forge) async fn pr_open(&self, number: u64) -> Result<bool> {
        match self.known(number).await?["status"].as_str() {
            Some("OPEN") => Ok(true),
            Some(_) => Ok(false),
            None => bail!("{}: no status of pull request #{number}", self.base),
        }
    }

    /// The head the pull request has now, and every head it has had: OneDev lists no commits,
    /// only the updates of the branch, so a commit that was never its head is not in this.
    /// The updates come a moment after a push, so an open one's head is read from its branch.
    pub(in crate::forge) async fn pr_commits(&self, number: u64) -> Result<PrCommits> {
        let pull = self.known(number).await?;
        let id = pull["id"]
            .as_u64()
            .with_context(|| format!("{}: a pull request with no id", self.base))?;
        let path = format!("pulls/{id}/updates");
        let found = self.json(&path, &[]).await?;
        let found = found
            .as_array()
            .with_context(|| format!("{}: no updates of pull request #{number}", self.base))?;
        let mut updates = Vec::new();
        for update in found {
            let (Some(at), Some(head)) = (update["id"].as_u64(), update["headCommitHash"].as_str())
            else {
                bail!(
                    "{}: an unreadable update of pull request #{number}",
                    self.base
                );
            };
            updates.push((at, head.to_string()));
        }
        updates.sort();
        let mut commits: Vec<String> = updates.into_iter().map(|(_, head)| head).collect();
        if pull["status"].as_str() == Some("OPEN") {
            let (Some(project), Some(branch)) = (
                pull["sourceProjectId"].as_u64(),
                pull["sourceBranch"].as_str(),
            ) else {
                bail!("{}: no source of pull request #{number}", self.base);
            };
            // A deleted branch leaves the last update's head.
            if let Some(tip) = self.head(project, branch).await?
                && commits.last() != Some(&tip)
            {
                commits.push(tip);
            }
        }
        let head = commits
            .last()
            .cloned()
            .with_context(|| format!("{}: pull request #{number} has no head", self.base))?;
        Ok(PrCommits {
            head,
            commits,
            cut: false,
        })
    }

    /// Why `number` is no pull request here; `None` when it is one, or nothing could be read.
    pub(in crate::forge) async fn not_a_pr(&self, number: u64) -> Option<NotAPr> {
        if self.pull(number).await.ok()?.is_some() {
            return None;
        }
        let query = format!("\"Path\" is \"{}\"", quoted(&self.project));
        let page = [("offset", "0"), ("count", "1"), ("query", query.as_str())];
        let projects = self.json("projects", &page).await.ok()?;
        Some(match projects.as_array()?.is_empty() {
            true => NotAPr::Repository,
            false => NotAPr::Number,
        })
    }
}
