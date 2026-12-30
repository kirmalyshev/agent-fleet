//! #2399: which worktrees hold this host's scan time (`host.health.scanned_at`) still. Only the
//! host's scan knows them: it keeps them in a file, and `doctor` on this machine names each.

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::cmdline::sh_quote;
use crate::doctor::{Finding, SCAN_HELD};

/// In the host's data dir; absent while nothing holds the scan time.
pub const FILE: &str = "scan-held.json";

/// A tree whose git did not answer and that has no record; `tree` is `None` when the repository
/// could not list its trees at all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Held {
    pub repo: String,
    #[serde(default)]
    pub tree: Option<String>,
    pub since: DateTime<Utc>,
}

fn load(dir: &Path) -> Vec<Held> {
    std::fs::read(dir.join(FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// What one scan found holding, as (repository, tree). One already held keeps its `since`, unless
/// a scan has passed since then (`scanned_at`). The file is written only when that changes, and
/// goes when nothing holds.
pub fn write(
    dir: &Path,
    found: Vec<(String, Option<String>)>,
    scanned_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> std::io::Result<()> {
    let was = load(dir);
    let held: Vec<Held> = found
        .into_iter()
        .map(|(repo, tree)| {
            let since = was
                .iter()
                .find(|h| h.repo == repo && h.tree == tree)
                .map(|h| h.since)
                .filter(|since| scanned_at.is_none_or(|at| at <= *since))
                .unwrap_or(now);
            Held { repo, tree, since }
        })
        .collect();
    let file = dir.join(FILE);
    if held.is_empty() {
        return std::fs::remove_file(file).or_else(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Ok(()),
            _ => Err(e),
        });
    }
    if held == was {
        return Ok(());
    }
    std::fs::write(file, serde_json::to_vec(&held)?)
}

/// One finding for each that has held for `SCAN_HELD`. `scanned_at` is the host's, as the fold
/// has it: a scan that passed after `since` (an older binary writes no file) ends the line, and
/// so does a folder that is gone.
pub fn findings(
    dir: &Path,
    host: &str,
    scanned_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Vec<Finding> {
    load(dir)
        .into_iter()
        .filter(|h| now - h.since >= SCAN_HELD && scanned_at.is_none_or(|at| at <= h.since))
        .filter(|h| Path::new(h.tree.as_ref().unwrap_or(&h.repo)).is_dir())
        .map(|h| {
            let since = h.since.format("%Y-%m-%d %H:%M UTC");
            let repo = &h.repo;
            let (quoted, since) = (sh_quote(repo), since.to_string());
            let (at, what) = match &h.tree {
                Some(tree) => {
                    let path = sh_quote(tree);
                    // lint-allow(proof): words for a person, this runs nothing
                    let remove = format!("git -C {quoted} worktree remove {path}");
                    (
                        tree,
                        format!(
                            "git does not answer in this worktree of {repo}, which has no \
                             record, since {since}: it holds the host's scan time still. Look \
                             whether it holds work you still need. Then repair it so that \
                             `git -C {path} status` works, or end it with this, \
                             which also works once its folder is deleted: `{remove}`"
                        ),
                    )
                }
                None => (
                    repo,
                    format!(
                        "this repository has not listed its worktrees since {since}: it holds \
                         the host's scan time still. Repair it so that `git -C {quoted} worktree \
                         list` works"
                    ),
                ),
            };
            Finding {
                kind: "scan",
                subject: format!("{host}:{at}"),
                detail: what,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;

    /// #2997: the line it gives a person ends the record of a tree whose git does not answer,
    /// after its folder is deleted, and leaves that of a tree another git is adding.
    #[test]
    fn the_line_it_gives_works_once_the_folder_is_deleted() {
        for broken in ["index", "HEAD"] {
            let dir = tempfile::tempdir().unwrap();
            let at = dir.path().canonicalize().unwrap();
            let (repo, tree) = (at.join("re po"), at.join("w x"));
            std::fs::create_dir(&repo).unwrap();
            let git = |args: &[&str]| crate::git::command(&repo, args).output().unwrap();
            let name = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
            let commit = ["commit", "-q", "--allow-empty", "-m", "x"];
            assert!(git(&["init", "-q"]).status.success());
            assert!(
                git(&["config", "maintenance.auto", "false"])
                    .status
                    .success()
            );
            assert!(git(&[&name[..], &commit].concat()).status.success());
            let path = tree.to_str().unwrap();
            assert!(
                git(&["worktree", "add", "-q", "--detach", path])
                    .status
                    .success()
            );
            let record = crate::scan::worktree_gitdir(path).unwrap();
            std::fs::write(record.join(broken), "junk").unwrap();
            let status = crate::git::command(&tree, &["status"]).output().unwrap();
            assert!(!status.status.success(), "{broken}: it answers");

            let start = DateTime::<Utc>::UNIX_EPOCH + Duration::days(100);
            let found = vec![(repo.display().to_string(), Some(path.to_string()))];
            write(&at, found, None, start).unwrap();
            let said = findings(&at, "h", None, start + SCAN_HELD).remove(0).detail;
            std::fs::remove_dir_all(&tree).unwrap();
            let begun = crate::treelock::unfinished_add(&repo);
            let line = said.rsplit('`').nth(1).unwrap();
            let ran = std::process::Command::new("sh").args(["-c", line]).output();
            assert!(ran.unwrap().status.success(), "{broken}: {line}");
            let list = git(&["worktree", "list"]).stdout;
            assert!(!String::from_utf8_lossy(&list).contains(path), "{broken}");
            assert!(begun.exists(), "{broken}: {line}");
        }
    }

    #[test]
    fn a_held_tree_is_named_after_the_limit_until_it_answers_or_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path();
        let tree = at.join("w x").display().to_string();
        std::fs::create_dir(&tree).unwrap();
        let repo = at.display().to_string();
        let found = || vec![(repo.clone(), Some(tree.clone()))];
        let start = DateTime::<Utc>::UNIX_EPOCH + Duration::days(100);
        let late = start + SCAN_HELD;
        let said = |scanned_at, now| findings(at, "h", scanned_at, now);

        write(at, found(), None, start).unwrap();
        assert!(said(None, late - Duration::seconds(1)).is_empty());
        let f = said(Some(start - Duration::minutes(5)), late);
        assert_eq!(f[0].subject, format!("h:{tree}"));
        let said_of = &f[0].detail;
        let remove = format!("worktree remove {}`", sh_quote(&tree));
        assert!(remove.contains('\''), "{remove}");
        let at_of = |part: &str| said_of.find(part).unwrap_or_else(|| panic!("{said_of}"));
        assert!(at_of("work you still need") < at_of("repair it"));
        assert!(at_of("repair it") < at_of(&remove));
        assert!(!said_of.contains("  "), "{said_of}");
        // A scan passed since: an older binary's, which leaves the file.
        assert!(said(Some(start + Duration::minutes(1)), late).is_empty());

        // Found again: the same `since`, and the file is not written again.
        let file = at.join(FILE);
        let before = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(at, found(), None, late).unwrap();
        assert_eq!(
            std::fs::metadata(&file).unwrap().modified().unwrap(),
            before
        );
        assert_eq!(said(None, late).len(), 1);
        // Held anew after a scan passed: from now on.
        write(at, found(), Some(start + Duration::minutes(1)), late).unwrap();
        assert!(said(None, late).is_empty());

        // The folder gone, before any scan says so.
        std::fs::remove_dir(&tree).unwrap();
        assert!(said(None, late + SCAN_HELD).is_empty());

        // It answers again.
        write(at, Vec::new(), None, late).unwrap();
        assert!(!file.exists());
        write(at, Vec::new(), None, late).unwrap();

        std::fs::write(&file, "not json").unwrap();
        assert!(said(None, late).is_empty());
    }

    #[test]
    fn a_repository_that_lists_nothing_is_named_itself() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().display().to_string();
        let start = DateTime::<Utc>::UNIX_EPOCH + Duration::days(100);
        write(dir.path(), vec![(repo.clone(), None)], None, start).unwrap();
        let f = findings(dir.path(), "h", None, start + SCAN_HELD);
        assert_eq!(f[0].subject, format!("h:{repo}"));
        assert!(f[0].detail.contains("worktree list"), "{}", f[0].detail);
        assert!(!f[0].detail.contains("  "), "{}", f[0].detail);
    }
}
