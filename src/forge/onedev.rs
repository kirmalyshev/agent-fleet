//! A OneDev server (#2141): where `[forge]` says it is, and what is asked of it over its REST
//! API. Reads only. The token is read from its file for each call and goes to that server and no
//! other: no redirect is followed, and `http://` only to this machine.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::{StatusCode, Url};
use serde_json::Value;

/// How long one call may take, and all of a repository's look together.
pub const LIMIT: Duration = Duration::from_secs(10);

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

    /// The body of a `GET` of `~api/<path>`; empty for an answer with none.
    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<String> {
        let mut client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(LIMIT);
        // A proxy would be sent the token of a plain http:// call.
        if loopback(&self.base) {
            client = client.no_proxy();
        }
        let url = self.base.join(&format!("~api/{path}"))?;
        let answer = client
            .build()?
            .get(url)
            .query(query)
            .bearer_auth(self.token()?)
            .send()
            .await
            .with_context(|| format!("{} does not answer", self.base))?;
        let status = answer.status();
        if status == StatusCode::UNAUTHORIZED {
            bail!(
                "{} refuses the token in {}: make a new access token there and put it in the file",
                self.base,
                self.token_file.display()
            );
        }
        if !status.is_success() {
            bail!("{} answered {status} to ~api/{path}", self.base);
        }
        Ok(answer.text().await?)
    }

    async fn json(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        serde_json::from_str(&self.get(path, query).await?)
            .with_context(|| format!("{} did not answer ~api/{path} as OneDev does", self.base))
    }

    /// Signs in, finds the project and reads its default branch.
    pub async fn check(&self) -> Result<Found> {
        let me = self.json("users/me", &[]).await?;
        let user = me["name"]
            .as_str()
            .with_context(|| format!("{} named no user", self.base))?
            .to_string();
        let query = format!("\"Path\" is \"{}\"", self.project);
        let page = [("offset", "0"), ("count", "2"), ("query", query.as_str())];
        let projects = self.json("projects", &page).await?;
        let Some(id) = projects[0]["id"].as_u64() else {
            bail!(
                "{} shows {user} no project {}: check the url and what the account may see",
                self.base,
                self.project
            );
        };
        let branch = self
            .get(&format!("repositories/{id}/default-branch"), &[])
            .await?;
        let default_branch = Some(branch.trim().to_string()).filter(|b| !b.is_empty());
        Ok(Found {
            user,
            default_branch,
        })
    }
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
