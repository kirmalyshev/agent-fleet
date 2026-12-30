//! The temporary checkouts a repository's own gate script makes beside the checkout
//! (`mktemp -d …/merge-gate.XXXXXX`) and leaves when it is killed (#2348): one that nothing has
//! used for an hour, and that holds nothing to lose, is removed.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::sweep::Prober;
use crate::sweep::deletions::{self, UNTOUCHED};

/// Set on the merging host, no temporary gate tree is removed.
const OFF: &str = "AGENT_FLEET_KEEP_GATE_TREES";

/// Whether `path` is a temporary gate tree of `checkout`: beside it, `merge-gate.` and the six
/// characters of `mktemp`. Never a warm tree, whose names have six letters too.
fn is_temporary(checkout: &Path, path: &Path) -> bool {
    path.parent() == checkout.parent()
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !super::GATE_TREES.contains(n))
            .and_then(|n| n.strip_prefix("merge-gate."))
            .is_some_and(|x| x.len() == 6 && x.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Every temporary gate tree registered in `checkout`, not locked: removed or kept, each with
/// a line in the host's log. Nothing here fails a merge.
pub(super) async fn reap_all(checkout: &Path, probe: Prober, now: SystemTime) {
    if std::env::var_os(OFF).is_some() {
        return;
    }
    let checkout = PathBuf::from(crate::scan::real(&checkout.to_string_lossy()));
    let list = match crate::sweep::git(&checkout, &["worktree", "list", "--porcelain"]).await {
        Ok(list) => list,
        Err(e) => return eprintln!("agent-fleet merge: gate trees not looked at: {e}"),
    };
    for block in list.split("\n\n") {
        let locked = block
            .lines()
            .any(|l| l == "locked" || l.starts_with("locked "));
        let Some(path) = block.lines().find_map(|l| l.strip_prefix("worktree ")) else {
            continue;
        };
        let path = PathBuf::from(crate::scan::real(path));
        if locked || !path.exists() || !is_temporary(&checkout, &path) {
            continue;
        }
        match reap(&checkout, &path, probe, now).await {
            Ok(line) => eprintln!("agent-fleet merge: {line}"),
            Err(why) => eprintln!("agent-fleet merge: kept {}: {why}", path.display()),
        }
    }
}

/// Removes the gate tree at `path` of `checkout`: the line that says what went, or why it stays.
async fn reap(
    checkout: &Path,
    path: &Path,
    probe: Prober,
    now: SystemTime,
) -> Result<String, String> {
    if !is_temporary(checkout, path) {
        return Err("no temporary gate tree".into());
    }
    if let Some(why) = crate::sweep::before_fleet(&path.to_string_lossy()) {
        return Err(why.to_string());
    }
    let since = now - UNTOUCHED;
    let written = crate::sweep::newest_under(path, since).map_err(|e| e.to_string())?;
    let touched = crate::sweep::newest_touch(path).ok_or("no mtime")?;
    if written.max(touched) > since {
        return Err("used within the hour".into());
    }
    deletions::settled(path, now)?;
    let proof = deletions::prove(path, now)?;
    if !probe(path).await?.holders.is_empty() {
        return Err("in use".into());
    }
    deletions::clear(path, &proof).map_err(|stopped| stopped.why)?;
    crate::sweep::remove_tree(path, &proof.tip)
        .await
        .map_err(|why| why.to_string())?;
    Ok(format!(
        "removed {}, a gate tree nothing used for an hour; last commit {}",
        path.display(),
        proof.tip
    ))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::sweep::deletions::tests::{ago, git_at, kill_gate, put, tree_at};
    use crate::sweep::holders_only_probe as probe;

    const NAME: &str = "merge-gate.Ab3dE9";

    fn later() -> SystemTime {
        SystemTime::now() + Duration::from_secs(7200)
    }

    #[tokio::test]
    async fn an_idle_killed_gates_tree_goes_and_its_last_commit_is_named() {
        for killed in [true, false] {
            let (_d, co, tree) = tree_at(NAME, ago(9000));
            if killed {
                kill_gate(&tree);
            }
            for line in crate::since::tests::sparing() {
                let _line = crate::since::tests::pretend(line);
                let why = reap(&co, &tree, probe, later()).await.unwrap_err();
                assert!(why.contains("before the fleet") && tree.exists(), "{why}");
            }
            let line = reap(&co, &tree, probe, later()).await.unwrap();
            assert!(!tree.exists());
            assert!(line.contains(&tree.display().to_string()), "{line}");
            assert!(line.contains("last commit "), "{line}");
        }
    }

    #[tokio::test]
    async fn a_gate_tree_used_within_the_hour_is_kept() {
        let (_d, co, tree) = tree_at(NAME, ago(9000));
        kill_gate(&tree);
        let why = reap(&co, &tree, probe, SystemTime::now())
            .await
            .unwrap_err();
        assert!(why.contains("used within the hour"), "{why}");
        assert!(tree.join("node_modules/m/i.js").exists());
        // One file written deep inside counts as use.
        let at = later();
        std::fs::File::options()
            .write(true)
            .open(tree.join("target/debug/bin"))
            .unwrap()
            .set_modified(at - Duration::from_secs(60))
            .unwrap();
        assert!(reap(&co, &tree, probe, at).await.is_err());
        assert!(tree.exists());
    }

    #[tokio::test]
    async fn a_gate_tree_with_work_or_a_live_process_is_kept() {
        let (_d, co, tree) = tree_at(NAME, ago(9000));
        kill_gate(&tree);
        put(&tree, "notes.md");
        assert!(reap(&co, &tree, probe, later()).await.is_err());
        std::fs::remove_file(tree.join("notes.md")).unwrap();

        let mut inside = tokio::process::Command::new("sleep")
            .arg("30")
            .current_dir(tree.join("node_modules"))
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let why = reap(&co, &tree, probe, later()).await.unwrap_err();
        assert!(why.contains("in use"), "{why}");
        assert!(tree.join("node_modules/m/i.js").exists());
        inside.kill().await.unwrap();

        // A commit of the half hour before.
        git_at(
            &tree,
            ago(0) + 5400,
            &["commit", "-q", "--allow-empty", "-m", "merge"],
        );
        git_at(
            &tree,
            ago(0),
            &["update-ref", "refs/remotes/origin/x", "HEAD"],
        );
        let why = reap(&co, &tree, probe, later()).await.unwrap_err();
        assert!(why.contains("last hour"), "{why}");
        assert!(tree.exists());
    }

    /// The warm trees have names of the same shape; only `mktemp`'s are taken.
    #[tokio::test]
    async fn only_the_temporary_gate_trees_of_this_checkout_are_taken() {
        let (d, co, tree) = tree_at(NAME, ago(9000));
        let root = d.path().canonicalize().unwrap();
        let others = [
            "merge-gate.result",
            "merge-gate.replay",
            "merge-gate.locked",
            "merge-gate.abc",
            "merge-gate.abcdefg",
            "merge-gate.ab.def",
            "else/merge-gate.Zz9Zz9",
            "mine",
        ];
        let others: Vec<PathBuf> = others.iter().map(|n| root.join(n)).collect();
        for path in &others {
            let name = path.display().to_string();
            git_at(&co, ago(0), &["worktree", "add", "-q", "--detach", &name]);
        }
        let locked = root.join("merge-gate.locked").display().to_string();
        git_at(&co, ago(0), &["worktree", "lock", &locked]);
        reap_all(&co, probe, later()).await;
        assert!(!tree.exists());
        for path in &others {
            assert!(path.exists(), "{}", path.display());
        }
    }
}
