//! What a spawn's brief is made of: its template filled in, the issue it is about, and which
//! task it is, by id and title. Who spawns, hands off or reviews asks here.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};

use crate::event::{Level, SpawnRequested};
use crate::state::{Spawn, State, task_project};

/// What a brief says last for a repository with no forge (`forge::Forge::None`): it overrides
/// the pull request and the issue the template speaks of.
pub fn no_forge(level: Level, branch: &str) -> String {
    let mut out = format!(
        "This repository has no forge: it has no issues and no pull requests, and `gh` does not work for it. Where this brief says to open a pull request or to tell READY, do this instead:\n\
         - Commit on `{branch}` and push it. Never push to the default branch.\n\
         - Report with `agent-fleet tell <your lead> DONE <ref> \"<what changed>; branch {branch}, sha <the 40-hex head you pushed>\"`.\n\
         - Your lead reviews that sha and merges exactly it."
    );
    if level != Level::Implementer {
        out.push_str("\nWhen you merge an agent's work: read the sha it named, then merge exactly that sha with git (`git merge <sha>`), never the branch by its name, which may have moved since you read it.");
    }
    out
}

/// What a brief says last for a repository on a server of the settings: it overrides the `gh`
/// commands the template speaks of.
pub fn server(repo: &str, server: &crate::forge::Remote) -> String {
    let forge = server.forge();
    let merge = match server {
        crate::forge::Remote::OneDev(_) => {
            "`agent-fleet merge` merges one approved pull request at a time, never a batch."
        }
        crate::forge::Remote::GitLab(_) => {
            "A merge request is what this brief calls a pull request. `agent-fleet merge` merges one approved one at a time, never a batch, and only a branch that holds its base."
        }
    };
    format!(
        "This repository is on {forge}: `gh` does not work for it. Where this brief says `gh`, do this instead:\n\
         - Open a pull request: push your branch, then `agent-fleet pr open {repo} --title \"<title>\" --body-file <file>`.\n\
         - Comment on one: `agent-fleet pr comment {repo} <number> --body-file <file>`.\n\
         - Write a pull request as `{repo}#pr<number>`, in every tell and every `agent-fleet` command: `{repo}#<number>` is an issue there.\n\
         - No command reads an issue or a pull request's text: read the commits, and ask your lead for what is missing.\n\
         - {merge}"
    )
}

/// The text after a `--- brief ---` line, or the whole file.
pub fn brief_body(src: &str) -> &str {
    src.split_once("--- brief ---")
        .map_or(src, |(_, t)| t.trim_start_matches('\n'))
}

/// Replace every `@@KEY@@` (A-Z, 0-9, _) in one pass over the template: a value holding `@@X@@`
/// is never re-expanded. A placeholder with no value refuses the render and names it.
pub fn render(template: &str, vals: &BTreeMap<String, String>) -> Result<String> {
    let mut out = String::with_capacity(template.len());
    let mut missing = BTreeSet::new();
    let mut rest = template;
    while let Some(i) = rest.find("@@") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let len = after
            .bytes()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
            .count();
        if len > 0 && after[len..].starts_with("@@") {
            let key = &after[..len];
            match vals.get(key) {
                Some(v) => out.push_str(v),
                None => {
                    missing.insert(key.to_string());
                    out.push_str(&rest[i..i + len + 4]);
                }
            }
            rest = &after[len + 2..];
        } else {
            out.push_str("@@");
            rest = after;
        }
    }
    out.push_str(rest);
    if !missing.is_empty() {
        bail!(
            "brief template: no value for {}",
            missing.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    Ok(out)
}

/// `task:<repo name>/<name>`: the task of a `--title` spawn, which has no issue.
pub fn title_task_id(repo: &str, name: &str) -> String {
    format!("task:{}/{name}", task_project(repo))
}

/// Whether the task names the repository: its project is the repository's name, or its url
/// points into it. The match `repo rm`'s sweep uses (#785).
pub fn names_repo(repo: &str, project: &str, url: Option<&str>) -> bool {
    task_project(repo) == project
        || url.is_some_and(|u| u.starts_with(&format!("https://github.com/{repo}/")))
}

/// The task an ok spawn assigns to its agent: the issue's, or a `--title` spawn's own. A handoff
/// with no issue has none; the replaced agent's task stays where it is.
pub fn spawn_task(r: &SpawnRequested) -> Option<String> {
    match (r.issue, &r.replaces) {
        (Some(i), _) => Some(crate::state::task_id(&r.repo, i)),
        (None, None) => Some(title_task_id(&r.repo, &r.name)),
        (None, Some(_)) => None,
    }
}

/// The tasks `sp`'s agent works on, the one its brief names first: its spawn's own task while
/// it still owns it open, then every other open task it owns in id order (#743: the operator
/// may have given a `--title` agent other work), else its spawn's task. A replacement has no
/// spawn task of its own (#722): it owns the ones it took over. So an issue agent whose issue
/// task is done but which owns another open task hands off with REF the issue and TASK that
/// other task.
pub fn current_tasks(state: &State, sp: &Spawn) -> Vec<String> {
    let mut owned: Vec<String> = state
        .tasks
        .iter()
        .filter(|(_, t)| !t.state().is_terminal() && t.owner() == Some(&sp.request.agent))
        .map(|(id, _)| id.clone())
        .collect();
    match spawn_task(&sp.request) {
        Some(own) if owned.contains(&own) => {
            owned.retain(|t| t != &own);
            owned.insert(0, own);
        }
        Some(own) if owned.is_empty() => owned.push(own),
        _ => {}
    }
    owned
}

/// The agent's task's title, read from the state or the issue itself.
pub(crate) async fn task_title(state: &State, sp: &Spawn) -> String {
    let issue = sp.request.issue;
    let task = current_tasks(state, sp).into_iter().next();
    let title = task
        .as_ref()
        .and_then(|t| state.tasks.get(t))
        .map(|t| t.title.clone())
        .filter(|t| Some(t) != task.as_ref())
        // A log written before titles were cleaned keeps them as they were.
        .map(|t| crate::event::clean_title(&t));
    match (title, issue) {
        (Some(t), _) => t,
        (None, Some(i)) => gh_issue(&sp.request.repo, i)
            .await
            .map(|x| x.title)
            .unwrap_or_else(|_| format!("#{i}")),
        _ => String::new(),
    }
}

/// An agent-name tail from a title: lowercase words joined by `-`, at most `max` characters.
pub fn title_slug(title: &str, max: usize) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if out.len() >= max {
            break;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// What `gh issue view` brings: the title and labels the rules match on.
#[derive(Debug, Clone)]
pub struct Issue {
    /// `owner/repo`: a profile's cap counts only this repo's agents.
    pub repo: String,
    pub title: String,
    pub labels: Vec<String>,
}

/// What a brief and the routing rules need of the issue, asked of its forge.
pub async fn gh_issue(repo: &str, n: u64) -> Result<Issue> {
    let issue = crate::forge::issue(repo, n).await?;
    Ok(Issue {
        repo: repo.to_string(),
        title: crate::event::clean_title(&issue.title),
        labels: issue.labels,
    })
}
