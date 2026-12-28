//! What every server the fleet asks over REST shares (#2141): where its address may point, and
//! how its token is read and sent. The token goes to that server and no other: no redirect is
//! followed, and `http://` only to this machine.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::{StatusCode, Url};

/// An entry's `url` and `token_file`: the server (scheme, host and port), the project's path,
/// and the file, an absolute path or one under `home` written `~/…`.
pub fn address(url: &str, token_file: &str, home: Option<&Path>) -> Result<(Url, String, PathBuf)> {
    let mut base = Url::parse(url).context("url is no address")?;
    // Before anything that could quote the address back.
    if !base.username().is_empty() || base.password().is_some() {
        bail!("url holds a user or a password: name the token's file in token_file instead");
    }
    match base.scheme() {
        "https" => {}
        "http" if loopback(&base) => {}
        "http" => bail!("url is http:// to another machine, which would send the token in clear"),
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
    Ok((base, project, token_file))
}

/// The token in `file`, read now. Errors name the file and never what is in it.
pub fn token(file: &Path) -> Result<String> {
    let at = file.display();
    let text = std::fs::read_to_string(file)
        .with_context(|| format!("cannot read the token's file {at}"))?;
    let token = text.trim();
    if token.is_empty() || !token.chars().all(|c| c.is_ascii_graphic()) {
        bail!("{at} holds no token: put one access token in it and nothing else");
    }
    Ok(token.to_string())
}

/// A client for calls to `base` that may take `limit` each.
pub fn client(base: &Url, limit: Duration) -> reqwest::ClientBuilder {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(limit);
    // A proxy would be sent the token of a plain http:// call.
    match loopback(base) {
        true => client.no_proxy(),
        false => client,
    }
}

/// Why a write has no answer to go by.
pub enum Failed {
    /// The server said no: nothing was written.
    Refused(anyhow::Error),
    /// Sent, or half sent: it may have been written.
    Lost(anyhow::Error),
}

/// What the `answer` to a write says of it; `said` words a status that is no success.
pub fn judged(
    answer: Result<(StatusCode, String)>,
    said: impl FnOnce(StatusCode, &str) -> anyhow::Error,
) -> Result<(), Failed> {
    let (status, text) = answer.map_err(|e| {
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
    // A 408 is a wait given up on, not a no.
    match status.is_client_error() && status != StatusCode::REQUEST_TIMEOUT {
        true => Err(Failed::Refused(said(status, &text))),
        false => Err(Failed::Lost(said(status, &text))),
    }
}

/// What a server said, to end a sentence with, as another program's words are written
/// (`cmdline::foreign`): nothing of what was `sent` comes back.
pub fn words(text: &str, sent: &[&str]) -> String {
    let said = crate::cmdline::foreign(text.trim(), sent);
    match said.is_empty() {
        true => said,
        false => format!(": {said}"),
    }
}

pub fn loopback(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost"
        || host
            .parse()
            .is_ok_and(|a: std::net::IpAddr| a.is_loopback())
}

/// The server does not take the token: told apart from every other failure, as a person then
/// makes a new one.
#[derive(Debug)]
pub struct TokenRefused(pub String);

impl std::fmt::Display for TokenRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TokenRefused {}
