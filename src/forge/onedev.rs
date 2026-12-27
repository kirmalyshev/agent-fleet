//! A OneDev server (#2141): where `[forge]` says it is, and what is asked of it over its REST
//! API: reads here, the writes in `writes`. The token is read from its file for each call and
//! goes to that server and no other: no redirect is followed, and `http://` only to this machine.

pub(crate) mod pulls;
mod writes;
#[cfg(test)]
use writes::Opened;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::{StreamExt, TryStreamExt};
use reqwest::{StatusCode, Url};
use serde_json::Value;

use super::{Check, OPEN_PRS_LIMIT, OpenPr};

/// The most one page of a list may ask for.
const PAGE: usize = 100;

/// How long a whole list may take.
const LIST_LIMIT: Duration = Duration::from_secs(60);

/// How long one call may take, and all of a repository's look together.
pub const LIMIT: Duration = Duration::from_secs(10);

/// How long a write may take: one given up on may still be done by the server afterwards.
const WRITE_LIMIT: Duration = Duration::from_secs(60);

/// A project of one server, as an entry of `[forge]` names it.
#[derive(Debug, Clone)]
pub struct Server {
    /// Scheme, host and port.
    base: Url,
    /// The project's path, `team/app`.
    project: String,
    token_file: PathBuf,
}

/// What a signed-in read found.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub user: String,
    /// `None` while the repository has no commit.
    pub default_branch: Option<String>,
}

impl Server {
    /// `url` is the server and the project's path; `token_file` an absolute path, or one under
    /// `home` written `~/…`.
    pub fn new(url: &str, token_file: &str, home: Option<&Path>) -> Result<Self> {
        let mut base = Url::parse(url).context("url is no address")?;
        // Before anything that could quote the address back.
        if !base.username().is_empty() || base.password().is_some() {
            bail!("url holds a user or a password: name the token's file in token_file instead");
        }
        match base.scheme() {
            "https" => {}
            "http" if loopback(&base) => {}
            "http" => {
                bail!("url is http:// to another machine, which would send the token in clear")
            }
            other => bail!("url starts with {other}://, not https://"),
        }
        if base.query().is_some() || base.fragment().is_some() {
            bail!("url has a query or a fragment");
        }
        let project = base.path().trim_matches('/').trim_end_matches(".git");
        let named = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        if !project.split('/').all(named) {
            bail!("url names no project: write https://<server>/<project path>");
        }
        let project = project.to_string();
        base.set_path("/");
        let token_file = match (token_file.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(token_file),
        };
        if !token_file.is_absolute() {
            bail!("token_file is not an absolute path (or ~/…)");
        }
        Ok(Self {
            base,
            project,
            token_file,
        })
    }

    /// The page of the project's pull requests.
    pub fn pulls_url(&self) -> String {
        format!("{}{}/~pulls", self.base, self.project)
    }

    /// The page of the pull request `number`.
    pub fn pr_url(&self, number: u64) -> String {
        format!("{}{}/~pulls/{number}", self.base, self.project)
    }

    pub fn token_file(&self) -> &Path {
        &self.token_file
    }

    /// The token, read now. Errors name the file and never what is in it.
    fn token(&self) -> Result<String> {
        let at = self.token_file.display();
        let text = std::fs::read_to_string(&self.token_file)
            .with_context(|| format!("cannot read the token's file {at}"))?;
        let token = text.trim();
        if token.is_empty() || !token.chars().all(|c| c.is_ascii_graphic()) {
            bail!("{at} holds no token: put one access token in it and nothing else");
        }
        Ok(token.to_string())
    }

    /// One call of `~api/<path>`, a `POST` when it has a body: the status and what was answered.
    async fn call(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<(StatusCode, String)> {
        let mut client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(match body {
                Some(_) => WRITE_LIMIT,
                None => LIMIT,
            });
        // A proxy would be sent the token of a plain http:// call.
        if loopback(&self.base) {
            client = client.no_proxy();
        }
        let url = self.base.join(&format!("~api/{path}"))?;
        let client = client.build()?;
        let request = match body {
            Some(body) => client.post(url).json(body),
            None => client.get(url),
        };
        let answer = request
            .query(query)
            .bearer_auth(self.token()?)
            .send()
            .await
            .with_context(|| format!("{} does not answer", self.base))?;
        let status = answer.status();
        let text = answer
            .text()
            .await
            .with_context(|| format!("{} stopped answering", self.base))?;
        Ok((status, text))
    }

    fn token_refused(&self) -> anyhow::Error {
        anyhow::anyhow!(
            "{} refuses the token in {}: make a new access token there and put it in the file",
            self.base,
            self.token_file.display()
        )
    }

    /// The body of a `GET` of `~api/<path>`; empty for an answer with none.
    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<String> {
        let (status, text) = self.call(path, query, None).await?;
        if status == StatusCode::UNAUTHORIZED {
            return Err(self.token_refused());
        }
        if !status.is_success() {
            bail!(
                "{} answered {status} to ~api/{path}{}",
                self.base,
                words(&text, &[])
            );
        }
        Ok(text)
    }

    async fn json(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        serde_json::from_str(&self.get(path, query).await?)
            .with_context(|| format!("{} did not answer ~api/{path} as OneDev does", self.base))
    }

    /// The open PRs, at most [`OPEN_PRS_LIMIT`], only the token's account's when `mine`, each
    /// with what its merge preview and that commit's builds say.
    pub async fn open_prs(&self, mine: bool) -> Result<Vec<OpenPr>> {
        tokio::time::timeout(LIST_LIMIT, self.listed(mine))
            .await
            .with_context(|| {
                format!(
                    "{} did not list the pull requests within {} s",
                    self.base,
                    LIST_LIMIT.as_secs()
                )
            })?
    }

    async fn listed(&self, mine: bool) -> Result<Vec<OpenPr>> {
        let mut query = format!("\"Target Project\" is \"{}\" and open", self.project);
        if mine {
            let me = self.json("users/me", &[]).await?;
            let name = me["name"]
                .as_str()
                .with_context(|| format!("{} named no user", self.base))?;
            query += &format!(" and submitted by \"{}\"", quoted(name));
        }
        let pulls = self.pulls(&query).await?;
        let read = pulls.iter().map(|p| self.open_pr(p));
        futures_util::stream::iter(read)
            .buffered(8)
            .try_collect()
            .await
    }

    /// The pull requests a query finds, at most [`OPEN_PRS_LIMIT`].
    async fn pulls(&self, query: &str) -> Result<Vec<Value>> {
        let mut pulls = Vec::new();
        while pulls.len() < OPEN_PRS_LIMIT {
            let (offset, count) = (pulls.len().to_string(), PAGE.to_string());
            let page = [
                ("offset", offset.as_str()),
                ("count", count.as_str()),
                ("query", query),
            ];
            let found = self.json("pulls", &page).await?;
            let found = found
                .as_array()
                .with_context(|| format!("{} listed no pull requests", self.base))?;
            pulls.extend(found.iter().cloned());
            if found.len() < PAGE {
                break;
            }
        }
        pulls.truncate(OPEN_PRS_LIMIT);
        Ok(pulls)
    }

    /// One entry of the list, with its preview and builds.
    async fn open_pr(&self, pull: &Value) -> Result<OpenPr> {
        let (Some(id), Some(number)) = (pull["id"].as_u64(), pull["number"].as_u64()) else {
            bail!("{} listed a pull request with no number", self.base);
        };
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        // `null` for the first seconds of a pull request.
        let preview = self.get(&format!("pulls/{id}/merge-preview"), &[]).await?;
        let preview: Value = match preview.trim() {
            "" => Value::Null,
            p => serde_json::from_str(p)
                .with_context(|| format!("{}: an unreadable merge preview", self.base))?,
        };
        let merged = preview["mergeCommitHash"].as_str();
        let mergeable = match (merged, preview["failure"]["cause"].as_str()) {
            (_, Some("MERGE_CONFLICT")) => "CONFLICTING",
            (Some(_), None) => "MERGEABLE",
            _ => "UNKNOWN",
        };
        let checks = match merged {
            Some(sha) => Some(self.builds(sha).await?),
            None => None,
        };
        Ok(OpenPr {
            number,
            title: text(&pull["title"]),
            branch: text(&pull["sourceBranch"]),
            draft: pull["workInProgress"].as_bool() == Some(true),
            url: self.pr_url(number),
            mergeable: mergeable.into(),
            checks,
            head: text(&preview["headCommitHash"]),
            review: String::new(),
            base: text(&pull["targetBranch"]),
        })
    }

    /// The builds of the commit `sha` as checks: the newest of each job and, where the job ran
    /// with several parameter sets, of each set.
    pub(crate) async fn builds(&self, sha: &str) -> Result<Vec<Check>> {
        let query = format!("\"Commit\" is \"{}:{sha}\"", self.project);
        let count = PAGE.to_string();
        let page = [
            ("offset", "0"),
            ("count", count.as_str()),
            ("query", query.as_str()),
        ];
        let found = self.json("builds", &page).await?;
        let found = found
            .as_array()
            .with_context(|| format!("{} listed no builds", self.base))?;
        // A list this long may leave a job out, and a job left out would read as passed.
        if found.len() >= PAGE {
            bail!("{}: more builds of {sha} than one page holds", self.base);
        }
        let mut jobs: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
        for build in found {
            let job = build["jobName"].as_str().unwrap_or_default();
            jobs.entry(job).or_default().push(build);
        }
        let mut checks = Vec::new();
        for (job, builds) in jobs {
            // A build alone needs no question: there is nothing it could hide.
            let several = builds.len() > 1;
            let mut newest: BTreeMap<Vec<(String, String)>, &Value> = BTreeMap::new();
            for build in builds {
                let params = match several {
                    true => self.params(build).await?,
                    false => Vec::new(),
                };
                let kept = newest.entry(params).or_insert(build);
                if build["number"].as_u64() > kept["number"].as_u64() {
                    *kept = build;
                }
            }
            checks.extend(newest.into_values().map(|b| check(job, b)));
        }
        Ok(checks)
    }

    /// What `build` ran with, in one order: two builds that answer the same ran alike. The values
    /// stay as the server's JSON, so no two kinds of value read the same. A secret's value is
    /// answered as `*****` whichever it was, so a build that had one is like no other.
    async fn params(&self, build: &Value) -> Result<Vec<(String, String)>> {
        let id = build["id"]
            .as_u64()
            .with_context(|| format!("{} listed a build with no id", self.base))?;
        let found = self.json(&format!("builds/{id}/params"), &[]).await?;
        let found = found
            .as_array()
            .with_context(|| format!("{}: no parameters of build {id}", self.base))?;
        let mut params: Vec<_> = found
            .iter()
            .map(|p| (p["name"].to_string(), p["value"].to_string()))
            .collect();
        // By the mask too: the type's word is read from the source, not seen on a server.
        let secret = |p: &Value| p["type"] == "Secret" || p["value"] == "*****";
        if found.iter().any(secret) {
            // No parameter has an empty name, so this is like no real one.
            params.push((String::new(), id.to_string()));
        }
        params.sort();
        Ok(params)
    }

    async fn project_id(&self, user: &str) -> Result<u64> {
        let query = format!("\"Path\" is \"{}\"", self.project);
        let page = [("offset", "0"), ("count", "2"), ("query", query.as_str())];
        let projects = self.json("projects", &page).await?;
        projects[0]["id"].as_u64().with_context(|| {
            format!(
                "{} shows {user} no project {}: check the url and what the account may see",
                self.base, self.project
            )
        })
    }

    async fn default_branch(&self, project: u64) -> Result<Option<String>> {
        let path = format!("repositories/{project}/default-branch");
        let branch = self.get(&path, &[]).await?;
        Ok(Some(branch.trim().to_string()).filter(|b| !b.is_empty()))
    }

    /// Signs in, finds the project and reads its default branch.
    pub async fn check(&self) -> Result<Found> {
        let me = self.json("users/me", &[]).await?;
        let user = me["name"]
            .as_str()
            .with_context(|| format!("{} named no user", self.base))?
            .to_string();
        let id = self.project_id(&user).await?;
        let default_branch = self.default_branch(id).await?;
        Ok(Found {
            user,
            default_branch,
        })
    }
}

/// A build as a check. A status not known here is one still running, never passed.
fn check(job: &str, build: &Value) -> Check {
    let conclusion = match build["status"].as_str() {
        Some("SUCCESSFUL") => Some("SUCCESS"),
        Some("FAILED") => Some("FAILURE"),
        Some("CANCELLED") => Some("CANCELLED"),
        Some("TIMED_OUT") => Some("TIMED_OUT"),
        _ => None,
    };
    let at = |key: &str| build[key].as_str().map(str::to_string);
    Check {
        status: Some(match conclusion {
            Some(_) => "COMPLETED".into(),
            None => "IN_PROGRESS".into(),
        }),
        conclusion: conclusion.map(str::to_string),
        name: Some(job.to_string()),
        started: at("runningDate"),
        completed: at("finishDate"),
        ..Check::default()
    }
}

/// What a server said, to end a sentence with, as another program's words are written
/// (`cmdline::foreign`): nothing of what was `sent` comes back.
fn words(text: &str, sent: &[&str]) -> String {
    let said = crate::cmdline::foreign(text.trim(), sent);
    match said.is_empty() {
        true => said,
        false => format!(": {said}"),
    }
}

/// `s` inside a quoted value of a OneDev query.
fn quoted(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn loopback(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost"
        || host
            .parse()
            .is_ok_and(|a: std::net::IpAddr| a.is_loopback())
}

#[cfg(test)]
mod tests;
