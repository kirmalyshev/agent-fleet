//! #2797: a person's yes on a card to deleting one scratch folder of a gone agent, carried out
//! by the host. Every check is the host's own and is made again right before the delete. What is
//! unpushed or differs is listed first, in the answer and the host's log.

use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};

use crate::event::ActorKind;
use crate::state::{CardYes, Giveup, State};

/// How many lines of one repository's work are listed.
const LISTED: usize = 50;

/// The agent whose scratch `folder` is or is in, under `base`.
fn owner(base: &Path, host: &str, folder: &Path) -> Option<String> {
    let rest = folder.strip_prefix(base).ok()?;
    let parts: Vec<&str> = rest
        .components()
        .map(|c| match c {
            Component::Normal(p) => p.to_str(),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let (session, name) = match parts.as_slice() {
        [held, session, name, ..] if *held == crate::tmpdir::repos::HELD => {
            (*session, name.rsplit_once('@')?.0)
        }
        [session, name, ..] if !session.starts_with('.') => (*session, *name),
        _ => return None,
    };
    Some(format!("agent:{host}/{session}/{name}"))
}

/// Walks `folder`, following no link. Err: what keeps it.
fn untouched(folder: &Path, raised: DateTime<Utc>) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let unread = |p: &Path, e: std::io::Error| format!("{} cannot be read: {e}", p.display());
    let device = std::fs::symlink_metadata(folder)
        .map_err(|e| unread(folder, e))?
        .dev();
    let mut todo = vec![folder.to_path_buf()];
    while let Some(at) = todo.pop() {
        let meta = std::fs::symlink_metadata(&at).map_err(|e| unread(&at, e))?;
        if meta.dev() != device {
            return Err(format!("{} is another filesystem", at.display()));
        }
        // A look by `git status` rewrites the index and renames in `.git`: not work.
        let name = at.file_name().and_then(|n| n.to_str());
        let in_git = at.parent().and_then(Path::file_name) == Some(".git".as_ref());
        if !(meta.is_dir() && name == Some(".git") || in_git && name == Some("index")) {
            let changed = meta.mtime().max(meta.ctime());
            if changed > raised.timestamp() {
                return Err(format!(
                    "{} was written to after the card was raised",
                    at.display()
                ));
            }
        }
        if meta.is_symlink() {
            let to = std::fs::canonicalize(&at).map_err(|e| unread(&at, e))?;
            if !to.starts_with(folder) {
                return Err(format!("{} is a link out of the folder", at.display()));
            }
        } else if meta.is_dir() {
            for entry in std::fs::read_dir(&at).map_err(|e| unread(&at, e))? {
                todo.push(entry.map_err(|e| unread(&at, e))?.path());
            }
        } else if name == Some(".git") || name == Some("gitdir") {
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
    Ok(())
}

/// Nothing of this user holds `folder` open or stands in it.
async fn not_in_use(folder: &str) -> Result<(), String> {
    let probe = crate::scan::open_in(Path::new(folder)).await?;
    if let Some(pid) = probe.holders.first() {
        return Err(format!("a process has it open (pid {pid})"));
    }
    let born = std::fs::metadata(folder)
        .and_then(|m| m.created().or_else(|_| m.modified()))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let procs = crate::scan::table_wait().await;
    let procs = procs.ok_or("the processes cannot be read")?;
    match crate::sweep::unseen_after(&procs, &probe.unseen, born.into()) {
        0 => Ok(()),
        n => Err(format!("{n} processes that may be in it cannot be read")),
    }
}

/// What every repository in `folder` holds that no remote has: names, never contents.
fn work_in(folder: &Path) -> Result<String, String> {
    let repos = crate::tmpdir::repos::find(folder);
    if let Some(p) = repos.unread.first() {
        return Err(format!("{} cannot be listed", p.display()));
    }
    let mut out = String::new();
    for repo in repos.found {
        let git = |args: &[&str]| -> Result<Vec<String>, String> {
            let got = crate::git::untrusted(&repo, args)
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
        let kinds = [
            ("differs", git(&["status", "--porcelain", "-uall"])?),
            (
                "unpushed",
                git(&["log", "--oneline", "--all", "--not", "--remotes"])?,
            ),
        ];
        for (kind, lines) in kinds {
            for line in lines.iter().take(LISTED) {
                out += &format!("\n{}: {kind}: {line}", repo.display());
            }
            if lines.len() > LISTED {
                let more = lines.len() - LISTED;
                out += &format!("\n{}: {kind}: and {more} more", repo.display());
            }
        }
    }
    Ok(out)
}

/// Every check, as of now.
async fn may(
    s: &State,
    host: &str,
    base: &Path,
    g: &Giveup,
    card: &str,
) -> Result<CardYes, String> {
    let path = g.request.path.as_str();
    if g.by_kind != ActorKind::Agent || Some(g.by.as_str()) != s.coordinator() {
        return Err("only the root coordinator carries out a card".into());
    }
    let real = std::fs::canonicalize(path).map_err(|e| format!("{path}: {e}"))?;
    if real != Path::new(path) || !real.is_dir() {
        return Err(format!("{path} is not the folder's own full path"));
    }
    let base: PathBuf =
        std::fs::canonicalize(base).map_err(|e| format!("the scratch base: {e}"))?;
    let agent = owner(&base, host, &real).ok_or(format!(
        "{path} is not in the scratch of an agent of this host"
    ))?;
    let asked = |a: &str| {
        s.spawns
            .values()
            .any(|sp| sp.request.agent == a && sp.result().is_none())
    };
    if s.agents.contains_key(&agent) || s.agents.returning(&agent) || asked(&agent) {
        return Err(format!("{agent} is not gone"));
    }
    let yes = s.card_to_give_up(card, host, path)?;
    untouched(&real, yes.raised)?;
    not_in_use(path).await?;
    Ok(yes)
}

/// Removes the folder of the request's card. Whether it went, and what to print.
pub(super) async fn give_up(
    s: &State,
    host: &str,
    base: Option<&Path>,
    g: &Giveup,
    card: &str,
) -> (bool, String) {
    let path = g.request.path.clone();
    let done = async {
        let base = base.ok_or("this machine has no scratch base")?;
        may(s, host, base, g, card).await?;
        let folder = PathBuf::from(&path);
        let work = tokio::task::spawn_blocking(move || work_in(&folder))
            .await
            .map_err(|e| e.to_string())??;
        let yes = may(s, host, base, g, card).await?;
        let listed = match work.is_empty() {
            true => "nothing unpushed or different in it".to_string(),
            false => format!("goes with it:{work}"),
        };
        eprintln!(
            "agent-fleet: give-up by card {card}: {path}; asked {:?}, answered {:?}; {listed}",
            yes.question, yes.answer
        );
        crate::tmpdir::remove(Path::new(&path)).map_err(|e| format!("{path}: {e}"))?;
        Ok::<_, String>(listed)
    };
    match done.await {
        Ok(listed) => (true, format!("removed {path} by card {card}; {listed}")),
        Err(why) => (false, format!("{why}; nothing removed")),
    }
}

#[cfg(test)]
mod tests;
