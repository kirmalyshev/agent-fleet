//! #2797: a person's yes on a card to deleting one scratch folder of a gone agent or of an
//! ended Claude session's scratchpad, carried out
//! by the host. Every check is the host's own and is made again right before the delete. What is
//! unpushed or differs is listed first, in the answer and the host's log.

use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};

use crate::event::ActorKind;
use crate::state::{CardYes, Giveup, State};
use crate::sweep::Prober;

/// How much of the list the answer takes: it is one event. The host's log has all of it.
const LISTED: usize = 16 * 1024;

/// Where the folders a card may name lie, and how the host looks at them.
pub(super) struct Places {
    /// The fleet's scratch base.
    pub(super) base: Option<PathBuf>,
    /// Claude's scratch root, its pads under `s/<session>/scratchpad`.
    pub(super) pads: PathBuf,
    /// The Claude config dirs whose sessions may own a pad.
    pub(super) configs: Result<Vec<PathBuf>, String>,
    pub(super) probe: Prober,
}

/// The names below `root`, when `folder` is below it.
fn below<'a>(root: &Path, folder: &'a Path) -> Option<Vec<&'a str>> {
    folder
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|c| match c {
            Component::Normal(p) => p.to_str(),
            _ => None,
        })
        .collect()
}

/// The agent whose scratch `folder` is or is in, under `base`.
fn owner(base: &Path, host: &str, folder: &Path) -> Option<String> {
    let (session, name) = match below(base, folder)?.as_slice() {
        [held, session, name, ..] if *held == crate::tmpdir::repos::HELD => {
            (*session, name.rsplit_once('@')?.0)
        }
        [session, name, ..] if !session.starts_with('.') => (*session, *name),
        _ => return None,
    };
    Some(format!("agent:{host}/{session}/{name}"))
}

/// The session whose scratchpad `folder` is strictly in, under Claude's scratch root.
fn session_of_pad(root: &Path, folder: &Path) -> Option<String> {
    match below(root, folder)?.as_slice() {
        ["s", id, "scratchpad", _, ..] => Some(id.to_string()),
        _ => None,
    }
}

/// `agent` is up, due back, lost or being spawned, itself or under a name it took since: the
/// scratch of its old name is still its own.
fn in_use(s: &State, agent: &str) -> bool {
    let now = Utc::now();
    let here = |a: &str| {
        s.agents.contains_key(a) || s.agents.returning(a) || s.agents.lost_until(a, now).is_some()
    };
    s.spawns
        .values()
        .any(|sp| sp.request.agent == agent && sp.result().is_none())
        || (s.agents.keys().map(String::as_str))
            .chain(s.agents.away_ids().map(String::as_str))
            .chain(std::iter::once(agent))
            .any(|a| here(a) && s.scratch_names(a).any(|n| n == agent))
}

/// Why the pad that holds `folder` is not an ended session's, as the scratchpad sweep asks.
fn pad_kept(places: &Places, root: &Path, id: &str, folder: &Path) -> Result<(), String> {
    let pad = root.join("s").join(id).join("scratchpad");
    for dir in [root, &root.join("s"), &root.join("s").join(id), &pad] {
        if !std::fs::symlink_metadata(dir).is_ok_and(|m| crate::sweep::private_dir(&m)) {
            return Err(format!("{} is not this user's own", dir.display()));
        }
    }
    if crate::sweep::kept_by_name(folder) {
        return Err(format!("{} is kept by name", folder.display()));
    }
    let configs = places.configs.as_ref().map_err(Clone::clone)?;
    let live = crate::transcripts::live_owners(configs, &[id.to_string()])?;
    match live.contains(id) {
        true => Err(format!("the Claude session {id} of the scratchpad is live")),
        false => Ok(()),
    }
}

/// What a walk of the folder found.
#[derive(Default)]
struct Walked {
    /// Every directory with a `.git`, submodules included.
    repos: Vec<PathBuf>,
    /// The files and links in no repository.
    loose: Vec<PathBuf>,
}

/// Walks `folder`, following no link: the removal takes a link only. Err: what keeps it.
fn untouched(folder: &Path, raised: DateTime<Utc>) -> Result<Walked, String> {
    use std::os::unix::fs::MetadataExt;
    let unread = |p: &Path, e: std::io::Error| format!("{} cannot be read: {e}", p.display());
    let device = std::fs::symlink_metadata(folder)
        .map_err(|e| unread(folder, e))?
        .dev();
    let mut found = Walked::default();
    let mut todo = vec![(folder.to_path_buf(), false)];
    while let Some((at, in_repo)) = todo.pop() {
        let meta = std::fs::symlink_metadata(&at).map_err(|e| unread(&at, e))?;
        if meta.dev() != device {
            return Err(format!("{} is another filesystem", at.display()));
        }
        let name = at.file_name().and_then(|n| n.to_str());
        let in_git = at
            .strip_prefix(folder)
            .is_ok_and(|r| r.components().any(|c| c.as_os_str() == ".git"));
        // A `git status`, of a submodule too, rewrites an index and renames beside it: not work.
        let looked_at = in_git && (meta.is_dir() || name == Some("index"));
        if !looked_at && meta.mtime().max(meta.ctime()) > raised.timestamp() {
            return Err(format!(
                "{} was written to after the card was raised",
                at.display()
            ));
        }
        if meta.is_dir() {
            let repo = std::fs::symlink_metadata(at.join(".git")).is_ok();
            if repo {
                found.repos.push(at.clone());
            }
            for entry in std::fs::read_dir(&at).map_err(|e| unread(&at, e))? {
                let path = entry.map_err(|e| unread(&at, e))?.path();
                todo.push((path, in_repo || repo));
            }
            continue;
        }
        if !in_repo && !in_git {
            found.loose.push(at.clone());
        }
        if meta.is_file() && (name == Some(".git") || name == Some("gitdir")) {
            // A linked worktree, either way round: a tree has its own proofs.
            let text = std::fs::read_to_string(&at).map_err(|e| unread(&at, e))?;
            let named = text.trim();
            let linked = match name {
                Some(".git") => named.strip_prefix("gitdir:").map(str::trim),
                _ => (at.components().any(|c| c.as_os_str() == "worktrees")).then_some(named),
            };
            if let Some(linked) = linked {
                let to = at.parent().unwrap_or(folder).join(linked);
                if !std::fs::canonicalize(&to).is_ok_and(|t| t.starts_with(folder)) {
                    return Err(format!(
                        "{} ties the folder to a git worktree outside it",
                        at.display()
                    ));
                }
            }
        }
    }
    found.repos.sort();
    found.loose.sort();
    Ok(found)
}

/// Nothing of this user holds `folder` open or stands in it.
async fn not_in_use(folder: &Path, probe: Prober) -> Result<(), String> {
    let got = probe(folder).await?;
    if let Some(pid) = got.holders.first() {
        return Err(format!("a process has it open (pid {pid})"));
    }
    let born = std::fs::metadata(folder)
        .and_then(|m| m.created().or_else(|_| m.modified()))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let procs = crate::scan::table_wait().await;
    let procs = procs.ok_or("the processes cannot be read")?;
    match crate::sweep::unseen_after(&procs, &got.unseen, born.into()) {
        0 => Ok(()),
        n => Err(format!("{n} processes that may be in it cannot be read")),
    }
}

/// What goes with the folder that no remote has: names, never contents.
fn work_in(folder: &Path, walked: &Walked) -> Result<Vec<String>, String> {
    let rel = |p: &Path| match p.strip_prefix(folder) {
        Ok(r) if r.as_os_str().is_empty() => ".".to_string(),
        Ok(r) => r.display().to_string(),
        Err(_) => p.display().to_string(),
    };
    let mut out = Vec::new();
    for repo in &walked.repos {
        let git = |args: &[&str]| -> Result<Vec<String>, String> {
            let got = crate::git::untrusted(repo, args)
                .output()
                .map_err(|e| format!("git: {e}"))?;
            if !got.status.success() {
                return Err(format!(
                    "{}: git {} failed, so its work cannot be listed",
                    repo.display(),
                    args.join(" ")
                ));
            }
            let text = String::from_utf8_lossy(&got.stdout);
            Ok(text.lines().map(str::to_string).collect())
        };
        let status = ["status", "--porcelain", "-uall", "--ignored=matching"];
        let at = rel(repo);
        out.extend(git(&status)?.iter().map(|l| format!("{at}: differs: {l}")));
        let log = ["log", "--oneline", "--all", "--not", "--remotes"];
        out.extend(git(&log)?.iter().map(|l| format!("{at}: unpushed: {l}")));
    }
    let loose = walked.loose.iter();
    out.extend(loose.map(|p| format!("outside any repository: {}", rel(p))));
    Ok(out)
}

/// The list as the answer says it.
fn said(work: &[String]) -> String {
    if work.is_empty() {
        return "nothing unpushed, changed or outside a repository".to_string();
    }
    let mut out = "goes with it:".to_string();
    for (i, line) in work.iter().enumerate() {
        if out.len() + line.len() > LISTED {
            out += &format!("\nand {} more, in the host's log", work.len() - i);
            break;
        }
        out += "\n";
        out += line;
    }
    out
}

/// A path as this machine resolves it.
fn resolved(path: &str) -> String {
    std::fs::canonicalize(path)
        .map_or_else(|_| path.to_string(), |p| p.to_string_lossy().into_owned())
}

/// Every check, as of now: the folder's own path, the card, and what the walk found.
async fn may(
    s: &State,
    host: &str,
    places: &Places,
    g: &Giveup,
    card: &str,
) -> Result<(PathBuf, CardYes, Walked), String> {
    let path = g.request.path.as_str();
    if g.by_kind != ActorKind::Agent || Some(g.by.as_str()) != s.coordinator() {
        return Err("only the root coordinator carries out a card".into());
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{path}: {e}"))?;
    if !meta.is_dir() {
        return Err(format!("{path} is not a folder itself"));
    }
    let real = std::fs::canonicalize(path).map_err(|e| format!("{path}: {e}"))?;
    let root = |p: &Path| std::fs::canonicalize(p).ok();
    let base = places.base.as_deref().and_then(root);
    let pads = root(&places.pads);
    let agent = base.as_deref().and_then(|b| owner(b, host, &real));
    if let Some(agent) = agent {
        if in_use(s, &agent) {
            return Err(format!("{agent} is not gone"));
        }
    } else if let Some((pads, id)) =
        (pads.as_deref()).and_then(|p| Some((p, session_of_pad(p, &real)?)))
    {
        pad_kept(places, pads, &id, &real)?;
    } else {
        return Err(format!(
            "{path} is not in the scratch of an agent of this host nor in a Claude scratchpad"
        ));
    }
    let folder = real.to_str().ok_or(format!("{path} is not text"))?;
    let yes = s.card_to_give_up(card, host, folder, &resolved)?;
    let (at, raised) = (real.clone(), yes.raised);
    let walked = tokio::task::spawn_blocking(move || untouched(&at, raised))
        .await
        .map_err(|e| e.to_string())??;
    not_in_use(&real, places.probe).await?;
    Ok((real, yes, walked))
}

/// The fleet state as it is now, or why it cannot be read.
pub(super) type View<'a> = dyn Fn() -> Result<State, String> + Sync + 'a;

/// Removes the folder of the request's card. Whether it went, and what to print. The state is
/// read anew for the second round of checks: listing a large clone takes long enough for its
/// owner to come back.
pub(super) async fn give_up(
    view: &View<'_>,
    host: &str,
    places: &Places,
    g: &Giveup,
    card: &str,
) -> (bool, String) {
    let path = g.request.path.as_str();
    let listed = async {
        let (folder, _, walked) = may(&view()?, host, places, g, card).await?;
        let work = tokio::task::spawn_blocking(move || work_in(&folder, &walked))
            .await
            .map_err(|e| e.to_string())??;
        let (folder, yes, _) = may(&view()?, host, places, g, card).await?;
        Ok::<_, String>((folder, yes, work))
    };
    let (folder, yes, work) = match listed.await {
        Ok(got) => got,
        Err(why) => return (false, format!("{why}; nothing removed")),
    };
    eprintln!(
        "agent-fleet: give-up by card {card}: {path}; asked {:?}, answered {:?}",
        yes.question, yes.answer
    );
    for line in &work {
        eprintln!("agent-fleet: give-up by card {card}: goes: {line}");
    }
    let gone = tokio::task::spawn_blocking(move || crate::tmpdir::remove(&folder)).await;
    let listed = said(&work);
    match gone.map_err(std::io::Error::other).and_then(|r| r) {
        Ok(()) => (true, format!("removed {path} by card {card}; {listed}")),
        Err(e) => (
            false,
            format!("{path}: the removal stopped, part of it may be gone: {e}; {listed}"),
        ),
    }
}

#[cfg(test)]
mod tests;
