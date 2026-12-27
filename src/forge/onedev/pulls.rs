//! One pull request of a OneDev project, as a `READY` and its review ask about it.

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{Server, quoted};
use crate::event::{PrPhase, PrState};
use crate::forge::{Ended, NotAPr, OpenPr, PrCommits};

/// What a merge reads of a pull request.
pub(crate) struct Landing {
    /// `OPEN`, `MERGED` or `CLOSED`.
    pub state: &'static str,
    pub head: String,
    /// The branch it goes into, and the server's number of that branch's project.
    pub base: String,
    pub project: u64,
    /// The merge strategy chosen for it, in the server's words.
    pub strategy: String,
}

impl Server {
    pub(crate) async fn landing(&self, number: u64) -> Result<Landing> {
        let pull = self.known(number).await?;
        let state = match pull["status"].as_str() {
            Some("OPEN") => "OPEN",
            Some("MERGED") => "MERGED",
            Some("DISCARDED") => "CLOSED",
            other => bail!("{}: pull request #{number} is {other:?}", self.base),
        };
        let (Some(base), Some(project)) = (
            pull["targetBranch"].as_str(),
            pull["targetProjectId"].as_u64(),
        ) else {
            bail!("{}: no target of pull request #{number}", self.base);
        };
        Ok(Landing {
            state,
            head: self.head_of(&pull, number).await?,
            base: base.to_string(),
            project,
            strategy: pull["mergeStrategy"]
                .as_str()
                .unwrap_or("not said")
                .to_string(),
        })
    }

    /// The commit `branch` of the project is at on the server.
    pub(crate) async fn tip(&self, project: u64, branch: &str) -> Result<String> {
        self.head(project, branch)
            .await?
            .with_context(|| format!("{} has no branch {branch}", self.base))
    }

    /// Where git pushes to.
    pub(crate) fn git_url(&self) -> String {
        format!("{}{}", self.base, self.project)
    }

    /// The environment that gives git the token for this server and no other: never an argument.
    pub(crate) fn git_auth(&self) -> Result<[(&'static str, String); 3]> {
        Ok([
            ("GIT_CONFIG_COUNT", "1".into()),
            (
                "GIT_CONFIG_KEY_0",
                format!("http.{}.extraHeader", self.base),
            ),
            (
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {}", self.token()?),
            ),
        ])
    }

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
            // A token without the right to read the code is shown an empty list, not a refusal.
            format!(
                "{} shows no pull request {}#{number}: there is none, or the token in {} may not read that project's code",
                self.base,
                self.project,
                self.token_file.display()
            )
        })
    }

    /// The last head the updates of the pull request `id` hold.
    async fn last_update(&self, id: u64, number: u64) -> Result<String> {
        let found = self.json(&format!("pulls/{id}/updates"), &[]).await?;
        let last = found
            .as_array()
            .with_context(|| format!("{}: no updates of pull request #{number}", self.base))?
            .iter()
            .max_by_key(|u| u["id"].as_u64());
        last.and_then(|u| u["headCommitHash"].as_str())
            .map(str::to_string)
            .with_context(|| format!("{}: pull request #{number} has no head", self.base))
    }

    pub(in crate::forge) async fn pr_open(&self, number: u64) -> Result<bool> {
        match self.known(number).await?["status"].as_str() {
            Some("OPEN") => Ok(true),
            Some(_) => Ok(false),
            None => bail!("{}: no status of pull request #{number}", self.base),
        }
    }

    /// The head of `pull` now. An open one's is read from its source branch: the updates come a
    /// moment after a push.
    async fn head_of(&self, pull: &Value, number: u64) -> Result<String> {
        let id = pull["id"]
            .as_u64()
            .with_context(|| format!("{}: a pull request with no id", self.base))?;
        if pull["status"].as_str() == Some("OPEN") {
            let (Some(project), Some(branch)) = (
                pull["sourceProjectId"].as_u64(),
                pull["sourceBranch"].as_str(),
            ) else {
                bail!("{}: no source of pull request #{number}", self.base);
            };
            // A deleted branch leaves the last update's head.
            if let Some(tip) = self.head(project, branch).await? {
                return Ok(tip);
            }
        }
        self.last_update(id, number).await
    }

    /// The head of the pull request and nothing else: OneDev lists no commits, and the heads it
    /// had before include those a force push threw away. So only the head of now is held.
    pub(in crate::forge) async fn pr_commits(&self, number: u64) -> Result<PrCommits> {
        let pull = self.known(number).await?;
        let head = self.head_of(&pull, number).await?;
        Ok(PrCommits {
            commits: vec![head.clone()],
            head,
            cut: false,
        })
    }

    /// How the pull request ended; `None` while it is open.
    pub(in crate::forge) async fn ended_pr(
        &self,
        repo: &str,
        number: u64,
    ) -> Result<Option<Ended>> {
        let pull = self.known(number).await?;
        let state = match pull["status"].as_str() {
            Some("MERGED") => PrPhase::Merged,
            Some("DISCARDED") => PrPhase::Closed,
            Some("OPEN") => return Ok(None),
            other => bail!("{}: pull request #{number} is {other:?}", self.base),
        };
        let head = self.head_of(&pull, number).await?;
        Ok(Some(Ended {
            state: PrState {
                repo: repo.to_string(),
                pr: number,
                state,
                head: Some(head.clone()),
                checks: None,
                review: None,
                mergeable: None,
                ci: None,
                title: None,
            },
            pr: OpenPr {
                number,
                title: String::new(),
                branch: String::new(),
                draft: false,
                url: String::new(),
                mergeable: String::new(),
                checks: None,
                head,
                review: String::new(),
                base: pull["targetBranch"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            },
        }))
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
