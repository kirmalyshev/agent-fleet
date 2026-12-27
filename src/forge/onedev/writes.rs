//! What is written to a OneDev server: a pull request and a comment on one. No write is sent a
//! second time: where its answer is lost, the server is asked whether it arrived.

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use serde_json::{Value, json};

use super::{Server, quoted, words};

/// What `open` found or left on the server.
#[derive(Debug, PartialEq)]
pub struct Opened {
    pub url: String,
    /// The branch it goes into.
    pub target: String,
    /// It was open before this call.
    pub existed: bool,
}

/// Why a write has no answer to go by.
enum Failed {
    /// The server said no: nothing was written.
    Refused(anyhow::Error),
    /// Sent, or half sent: it may have been written.
    Lost(anyhow::Error),
}

impl Server {
    async fn post(&self, path: &str, body: &Value) -> Result<(), Failed> {
        // The free text of a write: an answer that gives it back is not repeated.
        let sent: Vec<&str> = ["title", "description", "content"]
            .iter()
            .filter_map(|key| body[*key].as_str())
            .collect();
        // Before anything is sent: a token that cannot be read is no lost answer.
        self.token().map_err(Failed::Refused)?;
        let (status, text) = self.call(path, &[], Some(body)).await.map_err(|e| {
            let unsent = e
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_connect);
            match unsent {
                true => Failed::Refused(e),
                false => Failed::Lost(e),
            }
        })?;
        if status.is_success() {
            return Ok(());
        }
        if status == StatusCode::UNAUTHORIZED {
            return Err(Failed::Refused(self.token_refused()));
        }
        let said = anyhow::anyhow!(
            "{} answered {status} to ~api/{path}{}",
            self.base,
            words(&text, &sent)
        );
        // A 408 is a wait given up on, not a no.
        match status.is_client_error() && status != StatusCode::REQUEST_TIMEOUT {
            true => Err(Failed::Refused(said)),
            false => Err(Failed::Lost(said)),
        }
    }

    async fn user(&self) -> Result<(u64, String)> {
        let me = self.json("users/me", &[]).await?;
        match (me["id"].as_u64(), me["name"].as_str()) {
            (Some(id), Some(name)) => Ok((id, name.to_string())),
            _ => bail!("{} named no user", self.base),
        }
    }

    /// The commit `branch` is at on the server; `None` when it has no such branch.
    pub(super) async fn head(&self, project: u64, branch: &str) -> Result<Option<String>> {
        let path = format!("repositories/{project}/branches/{}", escaped(branch));
        let (status, text) = self.call(&path, &[], None).await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            bail!(
                "{} answered {status} to ~api/{path}{}",
                self.base,
                words(&text, &[])
            );
        }
        let found: Value = serde_json::from_str(&text).unwrap_or_default();
        let sha = found["commitHash"].as_str();
        sha.map(|s| Some(s.to_string()))
            .with_context(|| format!("{} named no commit of {branch}", self.base))
    }

    /// The open pull request whose source is `branch` of this project.
    async fn open_of(&self, project: u64, branch: &str) -> Result<Option<Opened>> {
        // Asked by the branch: the whole list is cut at a length this one could stand past.
        let query = format!(
            "\"Target Project\" is \"{}\" and \"Source Branch\" is \"{}\" and open",
            self.project,
            quoted(branch)
        );
        let pulls = self.pulls(&query).await?;
        let found = pulls.iter().find(|p| {
            p["sourceProjectId"].as_u64() == Some(project) && p["sourceBranch"] == branch
        });
        found
            .map(|p| {
                let number = p["number"].as_u64().with_context(|| {
                    format!("{} listed a pull request with no number", self.base)
                })?;
                Ok(Opened {
                    url: self.pull_url(number),
                    target: p["targetBranch"].as_str().unwrap_or_default().to_string(),
                    existed: true,
                })
            })
            .transpose()
    }

    fn pull_url(&self, number: u64) -> String {
        format!("{}{}/~pulls/{number}", self.base, self.project)
    }

    /// The open pull request of `branch`, made if there is none. The server's `branch` must be
    /// at `head`. `base` is the default branch unless said.
    pub async fn open(
        &self,
        branch: &str,
        head: &str,
        title: &str,
        description: Option<&str>,
        base: Option<&str>,
    ) -> Result<Opened> {
        let (_, user) = self.user().await?;
        let project = self.project_id(&user).await?;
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
            None => self
                .default_branch(project)
                .await?
                .context("the repository has no default branch: name one with --base")?,
        };
        if target == branch {
            bail!("{branch} is the branch it would go into");
        }
        let body = json!({
            "targetProjectId": project,
            "sourceProjectId": project,
            "targetBranch": target,
            "sourceBranch": branch,
            "title": title,
            "description": description,
            "mergeStrategy": "CREATE_MERGE_COMMIT",
            "reviewerIds": [],
            "assigneeIds": [],
        });
        let lost = match self.post("pulls", &body).await {
            Ok(()) => None,
            Err(Failed::Refused(e)) => return Err(e),
            Err(Failed::Lost(e)) => Some(e),
        };
        // Its number is not in the answer, so it is looked up either way.
        let found = self.open_of(project, branch).await;
        match (found, lost) {
            (Ok(Some(open)), _) => Ok(Opened {
                existed: false,
                ..open
            }),
            (Ok(None), Some(e)) => Err(e.context(format!(
                "the answer was lost and no open pull request of {branch} is there yet, though the server may still be making it: `pr open` again in a few minutes gives that one back, or makes it"
            ))),
            (Ok(None), None) => bail!(
                "{} took the pull request of {branch} and lists none open: look there before running it again",
                self.base
            ),
            (Err(e), _) => Err(e.context(format!(
                "cannot tell whether the pull request of {branch} was made: look before running it again"
            ))),
        }
    }

    /// The server-wide id of the pull request with `number`.
    async fn pull_id(&self, number: u64) -> Result<u64> {
        let query = format!(
            "\"Target Project\" is \"{}\" and \"Number\" is \"{}\"",
            self.project,
            quoted(&number.to_string())
        );
        let pulls = self.pulls(&query).await?;
        let found = pulls.iter().find(|p| p["number"].as_u64() == Some(number));
        found
            .and_then(|p| p["id"].as_u64())
            .with_context(|| format!("there is no pull request {}", self.pull_url(number)))
    }

    /// How many comments of `user` on the pull request `id` say `text`.
    async fn said(&self, id: u64, user: u64, text: &str) -> Result<usize> {
        let found = self.json(&format!("pulls/{id}/comments"), &[]).await?;
        let found = found
            .as_array()
            .with_context(|| format!("{} listed no comments", self.base))?;
        let same = |c: &&Value| {
            c["userId"].as_u64() == Some(user)
                && c["content"].as_str().map(str::trim) == Some(text.trim())
        };
        Ok(found.iter().filter(same).count())
    }

    /// Comments `text` on the pull request `number` and returns its address.
    pub async fn comment(&self, number: u64, text: &str) -> Result<String> {
        let (user, _) = self.user().await?;
        let id = self.pull_id(number).await?;
        let url = self.pull_url(number);
        // Counted first: the same words may stand there from before.
        let before = self.said(id, user, text).await?;
        let body = json!({ "requestId": id, "userId": user, "content": text });
        match self.post("pull-request-comments", &body).await {
            Ok(()) => Ok(url),
            Err(Failed::Refused(e)) => Err(e),
            Err(Failed::Lost(e)) => match self.said(id, user, text).await {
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

/// A branch name as part of a path: `/` stays, what would end or change the path does not.
fn escaped(branch: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~/".contains(&b);
    branch
        .bytes()
        .map(|b| match plain(b) {
            true => (b as char).to_string(),
            false => format!("%{b:02X}"),
        })
        .collect()
}
