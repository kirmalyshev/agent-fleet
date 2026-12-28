//! What is written to a GitLab server: a merge request and a comment on one. No write is sent a
//! second time: where its answer is lost, the server is asked whether it arrived.
//!
//! GitLab runs a line of a comment or a description that starts with `/` as a command of the
//! token's account: `/merge` merges. So no such line is sent ([`inert`]).

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::Server;
use crate::forge::Opened;
use crate::forge::server::{self, Failed};

/// `text` with every line that starts with `/`, after any blanks, begun with a `\\`: GitLab
/// shows it as written and runs nothing.
pub(super) fn inert(text: &str) -> String {
    // A bare carriage return ends a line too, in Markdown.
    text.split_inclusive(['\n', '\r'])
        .map(|line| match line.trim_start().strip_prefix('/') {
            Some(rest) => {
                let blanks = &line[..line.len() - line.trim_start().len()];
                format!("{blanks}\\/{rest}")
            }
            None => line.to_string(),
        })
        .collect()
}

impl Server {
    async fn post(&self, path: &str, body: &Value) -> Result<(), Failed> {
        let sent: Vec<&str> = ["title", "description", "body"]
            .iter()
            .filter_map(|key| body[*key].as_str())
            .collect();
        // Before anything is sent: a token that cannot be read is no lost answer.
        let token = server::token(&self.token_file).map_err(Failed::Refused)?;
        let answer = self.call(path, &[], Some(body)).await;
        server::judged(
            answer.map(|(status, text, _)| (status, text)),
            |status, text| self.refusal(path, status, text, &token, &sent),
        )
    }

    /// The project's number and default branch.
    async fn project(&self) -> Result<(u64, Option<String>)> {
        let found = self.json(&format!("projects/{}", self.id()), &[]).await?;
        let id = found["id"]
            .as_u64()
            .with_context(|| format!("{} named no project", self.base))?;
        Ok((id, found["default_branch"].as_str().map(str::to_string)))
    }

    /// The open merge request whose source is `branch` of this project.
    async fn open_of(&self, project: u64, branch: &str) -> Result<Option<Opened>> {
        let path = format!("projects/{}/merge_requests", self.id());
        let query = [
            ("state", "opened"),
            ("source_branch", branch),
            ("per_page", "100"),
        ];
        let found = self.json(&path, &query).await?;
        let found = found
            .as_array()
            .with_context(|| format!("{} listed no merge requests", self.base))?;
        let ours = found.iter().find(|m| {
            m["source_project_id"].as_u64() == Some(project) && m["source_branch"] == branch
        });
        ours.map(|m| {
            let number = m["iid"]
                .as_u64()
                .with_context(|| format!("{} listed a merge request with no number", self.base))?;
            Ok(Opened {
                url: self.pr_url(number),
                number,
                target: m["target_branch"].as_str().unwrap_or_default().to_string(),
                existed: true,
            })
        })
        .transpose()
    }

    /// The open merge request whose source is `branch` of the repository itself.
    pub async fn open_of_branch(&self, branch: &str) -> Result<Option<Opened>> {
        let (project, _) = self.project().await?;
        self.open_of(project, branch).await
    }

    /// The open merge request of `branch`, made if there is none. The server's `branch` must be
    /// at `head`. `base` is the default branch unless said.
    pub async fn open(
        &self,
        branch: &str,
        head: &str,
        title: &str,
        description: Option<&str>,
        base: Option<&str>,
    ) -> Result<Opened> {
        let (project, default) = self.project().await?;
        match self.head(project, branch).await? {
            Some(there) if there == head => {}
            Some(there) => bail!(
                "{branch} is at {there} on the server and at {head} here: push it, or take in what is there, first"
            ),
            None => bail!("the server has no branch {branch}: push it first"),
        }
        if let Some(open) = self.open_of(project, branch).await? {
            return Ok(open);
        }
        let target = match base {
            Some(base) => base.to_string(),
            None => {
                default.context("the repository has no default branch: name one with --base")?
            }
        };
        if target == branch {
            bail!("{branch} is the branch it would go into");
        }
        let body = json!({
            "source_branch": branch,
            "target_branch": target,
            "title": title,
            "description": description.map(inert),
        });
        let path = format!("projects/{}/merge_requests", self.id());
        let lost = match self.post(&path, &body).await {
            Ok(()) => None,
            Err(Failed::Refused(e)) => return Err(e),
            Err(Failed::Lost(e)) => Some(e),
        };
        match (self.open_of(project, branch).await, lost) {
            (Ok(Some(open)), _) => Ok(Opened {
                existed: false,
                ..open
            }),
            (Ok(None), Some(e)) => Err(e.context(format!(
                "the answer was lost and no open merge request of {branch} is there yet, though the server may still be making it: `pr open` again in a few minutes gives that one back, or makes it"
            ))),
            (Ok(None), None) => bail!(
                "{} took the merge request of {branch} and lists none open: look there before running it again",
                self.base
            ),
            (Err(e), _) => Err(e.context(format!(
                "cannot tell whether the merge request of {branch} was made: look before running it again"
            ))),
        }
    }

    /// How many of the newest comments of `user` on the merge request say `text`.
    async fn said(&self, path: &str, user: u64, text: &str) -> Result<usize> {
        let query = [("sort", "desc"), ("per_page", "100")];
        let found = self.json(path, &query).await?;
        let found = found
            .as_array()
            .with_context(|| format!("{} listed no comments", self.base))?;
        let same = |c: &&Value| {
            c["author"]["id"].as_u64() == Some(user)
                && c["body"].as_str().map(str::trim) == Some(text.trim())
        };
        Ok(found.iter().filter(same).count())
    }

    /// Comments `text` on the merge request `number` and returns its address.
    pub async fn comment(&self, number: u64, text: &str) -> Result<String> {
        let me = self.json("user", &[]).await?;
        let user = me["id"]
            .as_u64()
            .with_context(|| format!("{} named no user", self.base))?;
        self.known(number).await?;
        let url = self.pr_url(number);
        let path = format!("projects/{}/merge_requests/{number}/notes", self.id());
        let text = inert(text);
        // Counted first: the same words may stand there from before.
        let before = self.said(&path, user, &text).await?;
        match self.post(&path, &json!({ "body": text })).await {
            Ok(()) => Ok(url),
            Err(Failed::Refused(e)) => Err(e),
            Err(Failed::Lost(e)) => match self.said(&path, user, &text).await {
                Ok(now) if now > before => Ok(url),
                Ok(_) => Err(e.context(format!(
                    "the answer was lost and the comment is not on {url} yet, though it may still arrive: look there in a few minutes before running it again"
                ))),
                Err(_) => Err(e.context(format!(
                    "cannot tell whether the comment arrived: look at {url} before running it again"
                ))),
            },
        }
    }
}
