//! What connecting a repository on a server of one's own needs beyond its settings (#2141): the
//! name of the token's file, the address offered from `origin`, the command that writes the
//! token, and what is said of the token's rights.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use reqwest::Url;

/// The token's file of the project at `url`, under the config folder. The server and every part
/// of the project's path, joined by `+`, which neither holds: no two projects share a name.
/// Lower case, as the servers compare names and as a Mac's disk does.
pub fn token_file(cfg_dir: &Path, url: &str) -> Result<PathBuf> {
    // The same checks `doctor` runs on the address; a placeholder stands for the file.
    let (base, project, _) = super::server::address(url, "/token", None)?;
    let mut name = base.host_str().unwrap_or_default().to_string();
    if let Some(port) = base.port() {
        name = format!("{name}@{port}");
    }
    for part in project.split('/') {
        name = format!("{name}+{part}");
    }
    let name = name.to_ascii_lowercase();
    if name.len() > 255 {
        bail!("the project's path is too long for a file name: name token_file by hand");
    }
    Ok(cfg_dir.join("tokens").join(name))
}

/// The web address `origin` points at, to be confirmed by a person. A port of an SSH address is
/// SSH's and is dropped; a user or password in an address is never kept.
pub fn offered_url(origin: &str) -> Option<String> {
    let trim = |path: &str| {
        let path = path.trim_matches('/').trim_end_matches(".git").to_string();
        (!path.is_empty()).then_some(path)
    };
    if let Ok(url) = Url::parse(origin)
        && let Some(host) = url.host_str()
    {
        let (scheme, port) = match url.scheme() {
            web @ ("http" | "https") => (web, url.port()),
            "ssh" => ("https", None),
            _ => return None,
        };
        let port = port.map(|p| format!(":{p}")).unwrap_or_default();
        return Some(format!("{scheme}://{host}{port}/{}", trim(url.path())?));
    }
    // `[user@]host:path`, as git reads it when there is no `://`.
    let (at, path) = origin.split_once(':')?;
    let host = at.rsplit('@').next()?;
    if origin.contains("://") || host.is_empty() || host.contains('/') {
        return None;
    }
    Some(format!("https://{host}/{}", trim(path)?))
}

/// What a person runs to put their token in `file`. `bash` is named: `read -s` is not in `sh`.
/// The token is in no argument, and a file that is there is not written over.
pub fn token_command(file: &Path) -> String {
    command(file, "set -C; ")
}

/// [`token_command`] for a file that holds a token the server refuses: it is written over.
pub fn new_token_command(file: &Path) -> String {
    command(file, "")
}

fn command(file: &Path, keep: &str) -> String {
    format!(
        "bash -c 'umask 077; {keep}read -rsp \"token: \" T && echo && printf %s \"$T\" > \"$1\"' bash {}",
        crate::cmdline::sh_quote(&file.display().to_string())
    )
}

/// What the token of a server of `kind` may do and what that costs.
pub fn rights(kind: &str) -> &'static str {
    match kind {
        "gitlab" => {
            "On GitLab, make the token with the scope `api`, as a Maintainer of the project. It can then also change the project's settings. A Developer's token works only if your main branch lets every Developer push"
        }
        _ => {
            "The token's account needs to read and write the project's code, and to pass the protection rule of the base branch"
        }
    }
}

#[cfg(test)]
#[path = "connect/tests.rs"]
mod tests;
