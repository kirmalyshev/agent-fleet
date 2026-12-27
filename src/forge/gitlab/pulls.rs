//! What is read of one merge request.

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::Server;
use crate::event::{PrPhase, PrState};
use crate::forge::{Ended, NotAPr, OpenPr, PrCommits};

impl Server {
    /// The commit `branch` of the project numbered `project` is at; `None` when it has none.
    pub(super) async fn head(&self, project: u64, branch: &str) -> Result<Option<String>> {
        let path = format!("projects/{project}/repository/branches/{}", escaped(branch));
        let Some(found) = self.find(&path, &[]).await? else {
            return Ok(None);
        };
        let sha = found["commit"]["id"].as_str();
        sha.map(|s| Some(s.to_string()))
            .with_context(|| format!("{} named no commit of {branch}", self.base))
    }

    async fn mr(&self, number: u64) -> Result<Option<Value>> {
        let path = format!("projects/{}/merge_requests/{number}", self.id());
        self.find(&path, &[]).await
    }

    pub(super) async fn known(&self, number: u64) -> Result<Value> {
        self.mr(number).await?.with_context(|| {
            format!(
                "{} shows no merge request {}!{number}: there is none, or the token in {} may not read that project",
                self.base,
                self.project,
                self.token_file.display()
            )
        })
    }

    /// The state in GitHub's words. `locked` is one being merged.
    fn state(&self, mr: &Value, number: u64) -> Result<&'static str> {
        match mr["state"].as_str() {
            Some("opened" | "locked") => Ok("OPEN"),
            Some("merged") => Ok("MERGED"),
            Some("closed") => Ok("CLOSED"),
            other => bail!("{}: merge request !{number} is {other:?}", self.base),
        }
    }

    /// The head of `mr` now. An open one of this project is read from its source branch: what
    /// the merge request says follows a moment after a push.
    async fn head_of(&self, mr: &Value, number: u64) -> Result<String> {
        if self.state(mr, number)? == "OPEN"
            && mr["source_project_id"] == mr["target_project_id"]
            && let (Some(project), Some(branch)) = (
                mr["source_project_id"].as_u64(),
                mr["source_branch"].as_str(),
            )
            && let Some(tip) = self.head(project, branch).await?
        {
            return Ok(tip);
        }
        mr["sha"]
            .as_str()
            .map(str::to_string)
            .with_context(|| format!("{}: merge request !{number} has no head", self.base))
    }

    pub(in crate::forge) async fn pr_open(&self, number: u64) -> Result<bool> {
        let mr = self.known(number).await?;
        Ok(self.state(&mr, number)? == "OPEN")
    }

    /// The head and nothing else, as on OneDev: only the head of now is held.
    pub(in crate::forge) async fn pr_commits(&self, number: u64) -> Result<PrCommits> {
        let mr = self.known(number).await?;
        let head = self.head_of(&mr, number).await?;
        Ok(PrCommits {
            commits: vec![head.clone()],
            head,
            cut: false,
        })
    }

    /// How the merge request ended; `None` while it is open.
    pub(in crate::forge) async fn ended_pr(
        &self,
        repo: &str,
        number: u64,
    ) -> Result<Option<Ended>> {
        let mr = self.known(number).await?;
        let state = match self.state(&mr, number)? {
            "MERGED" => PrPhase::Merged,
            "CLOSED" => PrPhase::Closed,
            _ => return Ok(None),
        };
        let head = self.head_of(&mr, number).await?;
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
                base: mr["target_branch"].as_str().unwrap_or_default().to_string(),
            },
        }))
    }

    /// Why `number` is no merge request here; `None` when it is one, or nothing could be read.
    pub(in crate::forge) async fn not_a_pr(&self, number: u64) -> Option<NotAPr> {
        if self.mr(number).await.ok()?.is_some() {
            return None;
        }
        let project = self
            .find(&format!("projects/{}", self.id()), &[])
            .await
            .ok()?;
        Some(match project {
            None => NotAPr::Repository,
            Some(_) => NotAPr::Number,
        })
    }
}

/// A branch name as one part of a path.
fn escaped(branch: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b);
    branch
        .bytes()
        .map(|b| match plain(b) {
            true => (b as char).to_string(),
            false => format!("%{b:02X}"),
        })
        .collect()
}
