//! A GitLab server (#2141): where `[forge]` says it is, and what is asked of it over its REST
//! API: the list here, one merge request in `pulls`, the writes in `writes`.

mod pulls;
mod writes;

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::{StreamExt, TryStreamExt};
use reqwest::{StatusCode, Url};
use serde_json::Value;

use super::server::{self, words};
use super::{Check, OPEN_PRS_LIMIT, OpenPr};

/// The most one page of a list may ask for.
const PAGE: usize = 100;

/// How long a whole list may take.
const LIST_LIMIT: Duration = Duration::from_secs(60);

/// How long one call may take.
const LIMIT: Duration = Duration::from_secs(10);

/// How long a write may take: one given up on may still be done by the server afterwards.
const WRITE_LIMIT: Duration = Duration::from_secs(60);

/// A project of one server, as an entry of `[forge]` names it.
#[derive(Debug, Clone)]
pub struct Server {
    /// Scheme, host and port.
    base: Url,
    /// The project's path, `group/app`.
    project: String,
    token_file: PathBuf,
}

/// What a signed-in read found.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub user: String,
    /// `None` while the repository has no commit.
    pub default_branch: Option<String>,
    /// Whether the token's account may push to the default branch.
    pub can_push: Option<bool>,
    /// What this project is set to that a merge by the fleet will not do.
    pub cannot: Vec<&'static str>,
}

impl Server {
    pub fn new(url: &str, token_file: &str, home: Option<&Path>) -> Result<Self> {
        let (base, project, token_file) = server::address(url, token_file, home)?;
        Ok(Self {
            base,
            project,
            token_file,
        })
    }

    pub fn token_file(&self) -> &Path {
        &self.token_file
    }

    /// The page of the project's merge requests.
    pub fn pulls_url(&self) -> String {
        format!("{}{}/-/merge_requests", self.base, self.project)
    }

    /// The page of the merge request `number`.
    pub fn pr_url(&self, number: u64) -> String {
        format!("{}{}/-/merge_requests/{number}", self.base, self.project)
    }

    /// The project as the API's path names it.
    fn id(&self) -> String {
        self.project.replace('/', "%2F")
    }

    /// One call of `api/v4/<path>`, a `POST` when it has a body: the status, what was answered
    /// and the token sent.
    async fn call(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<(StatusCode, String, String)> {
        let url = self.base.join(&format!("api/v4/{path}"))?;
        let token = server::token(&self.token_file)?;
        let limit = match body {
            Some(_) => WRITE_LIMIT,
            None => LIMIT,
        };
        let client = server::client(&self.base, limit).build()?;
        let request = match body {
            Some(body) => client.post(url).json(body),
            None => client.get(url),
        };
        let answer = request
            .query(query)
            .bearer_auth(&token)
            .send()
            .await
            .with_context(|| format!("{} does not answer", self.base))?;
        let status = answer.status();
        let text = answer
            .text()
            .await
            .with_context(|| format!("{} stopped answering", self.base))?;
        Ok((status, text, token))
    }

    /// Why `status` is no success. `sent` is the free text of a write; a server that says it, or
    /// the token, back must not get it into a log.
    fn refusal(
        &self,
        path: &str,
        status: StatusCode,
        text: &str,
        token: &str,
        sent: &[&str],
    ) -> anyhow::Error {
        if status == StatusCode::UNAUTHORIZED {
            return anyhow::Error::new(server::TokenRefused(format!(
                "{} refuses the token in {}: make a new access token there and put it in the file",
                self.base,
                self.token_file.display()
            )));
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            return anyhow::anyhow!(
                "{} answered {status}: it limits how often it is asked. Try again later",
                self.base
            );
        }
        // Only these two are how a right that is missing is answered.
        let needs = match status {
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
                let needs = match sent.is_empty() {
                    true => "the scope read_api and at least the role Reporter",
                    false => "the scope api and at least the role Developer",
                };
                format!(": the token needs {needs} on {}", self.project)
            }
            _ => String::new(),
        };
        let mut hidden = vec![token];
        hidden.extend_from_slice(sent);
        anyhow::anyhow!(
            "{} answered {status} to api/v4/{path}{}{needs}",
            self.base,
            words(text, &hidden)
        )
    }

    fn read(&self, path: &str, text: &str) -> Result<Value> {
        serde_json::from_str(text)
            .with_context(|| format!("{} did not answer api/v4/{path} as GitLab does", self.base))
    }

    /// The answer to a `GET`, `None` where there is no such thing.
    async fn find(&self, path: &str, query: &[(&str, &str)]) -> Result<Option<Value>> {
        let (status, text, token) = self.call(path, query, None).await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(self.refusal(path, status, &text, &token, &[]));
        }
        self.read(path, &text).map(Some)
    }

    /// The answer to a `GET` of `api/v4/<path>`.
    async fn json(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let (status, text, token) = self.call(path, query, None).await?;
        if !status.is_success() {
            return Err(self.refusal(path, status, &text, &token, &[]));
        }
        self.read(path, &text)
    }

    /// Signs in and reads the project.
    pub async fn check(&self) -> Result<Found> {
        let me = self.json("user", &[]).await?;
        let user = me["username"]
            .as_str()
            .with_context(|| format!("{} named no user", self.base))?
            .to_string();
        let project = self.json(&format!("projects/{}", self.id()), &[]).await?;
        let mut cannot = Vec::new();
        if project["squash_option"] == "always" {
            cannot.push("it requires squash");
        }
        if project["merge_method"] == "ff" {
            cannot.push("it merges by fast-forward only");
        }
        if project["merge_trains_enabled"] == true {
            cannot.push("it merges through merge trains");
        }
        let can_push = match project["default_branch"].as_str() {
            Some(branch) => {
                let branch = pulls::escaped(branch);
                let path = format!("projects/{}/repository/branches/{branch}", self.id());
                self.find(&path, &[])
                    .await?
                    .and_then(|b| b["can_push"].as_bool())
            }
            None => None,
        };
        Ok(Found {
            can_push,
            user,
            default_branch: project["default_branch"].as_str().map(str::to_string),
            cannot,
        })
    }

    /// The open merge requests, at most [`OPEN_PRS_LIMIT`], only the token's account's when
    /// `mine`, each with what the builds of its head say.
    pub async fn open_prs(&self, mine: bool) -> Result<Vec<OpenPr>> {
        tokio::time::timeout(LIST_LIMIT, self.listed(mine))
            .await
            .with_context(|| {
                format!(
                    "{} did not list the merge requests within {} s",
                    self.base,
                    LIST_LIMIT.as_secs()
                )
            })?
    }

    async fn listed(&self, mine: bool) -> Result<Vec<OpenPr>> {
        let path = format!("projects/{}/merge_requests", self.id());
        let mut found: Vec<Value> = Vec::new();
        let count = PAGE.to_string();
        for page in 1.. {
            let page = page.to_string();
            let mut query = vec![
                ("state", "opened"),
                ("per_page", count.as_str()),
                ("page", page.as_str()),
            ];
            if mine {
                query.push(("scope", "created_by_me"));
            }
            let answer = self.json(&path, &query).await?;
            let answer = answer
                .as_array()
                .with_context(|| format!("{} listed no merge requests", self.base))?;
            found.extend(answer.iter().cloned());
            if answer.len() < PAGE || found.len() >= OPEN_PRS_LIMIT {
                break;
            }
        }
        found.truncate(OPEN_PRS_LIMIT);
        let read = found.iter().map(|m| self.open_pr(m));
        futures_util::stream::iter(read)
            .buffered(8)
            .try_collect()
            .await
    }

    /// One entry of the list, with the builds of its head.
    async fn open_pr(&self, mr: &Value) -> Result<OpenPr> {
        let Some(number) = mr["iid"].as_u64() else {
            bail!("{} listed a merge request with no number", self.base);
        };
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let head = text(&mr["sha"]);
        let mergeable = if mr["has_conflicts"] == true {
            "CONFLICTING"
        } else if mr["merge_status"] == "can_be_merged" {
            "MERGEABLE"
        } else {
            "UNKNOWN"
        };
        // A fork's builds run in the fork, which the token may not see: not known, not none.
        let here = mr["source_project_id"] == mr["target_project_id"];
        let checks = match here && !head.is_empty() {
            true => self.builds(&head).await?,
            false => None,
        };
        Ok(OpenPr {
            number,
            title: text(&mr["title"]),
            branch: text(&mr["source_branch"]),
            draft: mr["draft"] == true,
            url: self.pr_url(number),
            mergeable: mergeable.into(),
            checks,
            head,
            review: String::new(),
            base: text(&mr["target_branch"]),
        })
    }

    /// The builds of the commit `sha` as checks, triggers and outside reports too: GitLab lists
    /// the last try of each job, of every pipeline of the commit, so a red job of an older
    /// pipeline stays red. `None`, said, where there are more than one page holds: a job left
    /// out would read as passed, and a large project's one merge request must not take the list.
    pub(crate) async fn builds(&self, sha: &str) -> Result<Option<Vec<Check>>> {
        let path = format!("projects/{}/repository/commits/{sha}/statuses", self.id());
        let count = PAGE.to_string();
        let found = self.json(&path, &[("per_page", count.as_str())]).await?;
        let found = found
            .as_array()
            .with_context(|| format!("{} listed no builds", self.base))?;
        if found.len() >= PAGE {
            eprintln!(
                "agent-fleet: {}: {sha} has {PAGE} builds or more, so its checks are not known",
                self.project
            );
            return Ok(None);
        }
        Ok(Some(found.iter().filter_map(check).collect()))
    }
}

/// A job as a check. A failed one is a failure even where the pipeline may pass without it. A
/// job nobody started that the pipeline does not wait for is no check; a status not known here
/// is one still running, never passed.
fn check(job: &Value) -> Option<Check> {
    let conclusion = match job["status"].as_str() {
        Some("success") => Some("SUCCESS"),
        Some("failed") => Some("FAILURE"),
        Some("canceled") => Some("CANCELLED"),
        Some("skipped") => Some("SKIPPED"),
        Some("manual") if job["allow_failure"] == true => return None,
        _ => None,
    };
    let at = |key: &str| job[key].as_str().map(str::to_string);
    Some(Check {
        status: Some(match conclusion {
            Some(_) => "COMPLETED".into(),
            None => "IN_PROGRESS".into(),
        }),
        conclusion: conclusion.map(str::to_string),
        name: at("name"),
        started: at("started_at"),
        completed: at("finished_at"),
        ..Check::default()
    })
}

#[cfg(test)]
mod tests;
