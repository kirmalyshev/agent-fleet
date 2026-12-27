//! A GitLab server (#2141): where `[forge]` says it is, and what is read of it over its REST API.
//! Nothing here writes to it.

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

    /// The page of the merge request `number`.
    pub fn pr_url(&self, number: u64) -> String {
        format!("{}{}/-/merge_requests/{number}", self.base, self.project)
    }

    /// The project as the API's path names it.
    fn id(&self) -> String {
        self.project.replace('/', "%2F")
    }

    /// The answer to a `GET` of `api/v4/<path>`.
    async fn json(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let url = self.base.join(&format!("api/v4/{path}"))?;
        let token = server::token(&self.token_file)?;
        let answer = server::client(&self.base, LIMIT)
            .build()?
            .get(url)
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
        if status == StatusCode::UNAUTHORIZED {
            bail!(
                "{} refuses the token in {}: make a new access token there and put it in the file",
                self.base,
                self.token_file.display()
            );
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            bail!(
                "{} answered {status}: it limits how often it is asked. Try again later",
                self.base
            );
        }
        if !status.is_success() {
            // A server that says the token back must not get it into a log.
            bail!(
                "{} answered {status} to api/v4/{path}{}: the token needs the scope read_api and at least the role Reporter on {}",
                self.base,
                words(&text, &[&token]),
                self.project
            );
        }
        serde_json::from_str(&text)
            .with_context(|| format!("{} did not answer api/v4/{path} as GitLab does", self.base))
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
        Ok(Found {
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
            true => Some(self.builds(&head).await?),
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
    /// pipeline stays red.
    async fn builds(&self, sha: &str) -> Result<Vec<Check>> {
        let path = format!("projects/{}/repository/commits/{sha}/statuses", self.id());
        let count = PAGE.to_string();
        let found = self.json(&path, &[("per_page", count.as_str())]).await?;
        let found = found
            .as_array()
            .with_context(|| format!("{} listed no builds", self.base))?;
        // A list this long may leave a job out, and a job left out would read as passed.
        if found.len() >= PAGE {
            bail!("{}: more builds of {sha} than one page holds", self.base);
        }
        Ok(found.iter().filter_map(check).collect())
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
