//! What `git status` and `git diff` do not show because git was told not to look at the file
//! (`git update-index --assume-unchanged` or `--skip-worktree`), read before a tree goes (#2960).
//!
//! Asked on a copy of the index, where the marked files stand without their mark and without
//! the size and time git remembers of them, so their content is compared. The index of the tree
//! is never written. A file marked skip-worktree that is not on disk is one a sparse checkout
//! left out: no change. One only marked assume-unchanged and gone is a deletion.
//!
//! `Err` everywhere: git failed or ran past its limit, the index does not read, the copy cannot
//! be written. Whoever asks keeps the tree then. A submodule has an index of its own and is asked
//! itself: its parent does not show what it hides.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long one git may take.
const LIMIT: Duration = Duration::from_secs(60);
/// The name of a copy's folder begins so.
const COPIES: &str = "agent-fleet-index-";
/// How long after its last change a copy's folder is of no look that still runs: each git of one
/// ends within `LIMIT`, and `update-index` changes the folder.
const LEFT_AFTER: Duration = Duration::from_secs(3600);
/// How many files one `update-index` is given: its arguments have a limit.
const BATCH: usize = 200;
/// How many files a sentence names.
const NAMED: usize = 5;

/// The index of a tree with the marks off, in a folder of its own that goes with this value.
pub(crate) struct Copy {
    at: tempfile::TempDir,
    marked: BTreeSet<Vec<u8>>,
}

impl Copy {
    /// git in `tree`, reading this copy for its index.
    pub(crate) fn git(&self, tree: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        run(tree, args, Some(&self.index()), LIMIT)
    }

    fn index(&self) -> PathBuf {
        self.at.path().join("index")
    }
}

fn run(
    tree: &Path,
    args: Vec<OsString>,
    index: Option<&Path>,
    limit: Duration,
) -> Result<Vec<u8>, String> {
    // `core.ignoreStat` marks what is written; a split index would write into the tree's git dir.
    // `untrusted` turns a file watcher off: what it remembers is no look at the file.
    const PLAIN: [&str; 4] = ["-c", "core.ignoreStat=false", "-c", "core.splitIndex=false"];
    let named = args.iter().find(|a| !a.to_string_lossy().starts_with('-'));
    let what = format!("git {}", named.cloned().unwrap_or_default().display());
    let mut cmd = crate::git::untrusted(tree, &PLAIN);
    cmd.args(args);
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    let out = crate::kill::limited_sync(cmd, limit).map_err(|e| format!("{what}: {e:#}"))?;
    match out.status.success() {
        true => Ok(out.stdout),
        false => Err(format!(
            "{what}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

fn words(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// The copy of `tree`'s index with the marks off; `None` when it marks nothing that could hide
/// a change, and git's own answers are whole.
pub(crate) fn copy(tree: &Path) -> Result<Option<Copy>, String> {
    copy_in(tree, &std::env::temp_dir(), LIMIT)
}

fn copy_in(tree: &Path, base: &Path, limit: Duration) -> Result<Option<Copy>, String> {
    let list = run(tree, words(&["ls-files", "-v", "-s", "-z"]), None, limit)?;
    let mut marked = BTreeSet::new();
    let mut entries = Vec::new();
    for entry in list.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        // `<tag> <mode> <oid> <stage>`, a tab, the path. The tag is small when assume-unchanged,
        // S or s when skip-worktree.
        let tab = entry.iter().position(|b| *b == b'\t');
        let (meta, path) = entry.split_at(tab.ok_or("an unreadable index entry")?);
        let (meta, path) = (String::from_utf8_lossy(meta), &path[1..]);
        let [tag, mode, oid, stage] = meta.split(' ').collect::<Vec<_>>()[..] else {
            return Err("an unreadable index entry".into());
        };
        let skipped = tag.eq_ignore_ascii_case("s");
        // One in a merge shows whatever its mark.
        if stage != "0" || !(skipped || tag.starts_with(|c: char| c.is_ascii_lowercase())) {
            continue;
        }
        if skipped {
            let file = tree.join(OsString::from_vec(path.to_vec()));
            match std::fs::symlink_metadata(&file) {
                Ok(_) => {}
                Err(e) if gone(&e) => continue,
                Err(e) => return Err(format!("{}: {e}", file.display())),
            }
        }
        let mut arg = format!("{mode},{oid},").into_bytes();
        arg.extend_from_slice(path);
        entries.push(OsString::from_vec(arg));
        marked.insert(path.to_vec());
    }
    if entries.is_empty() {
        return Ok(None);
    }
    let at = words(&["rev-parse", "--path-format=absolute", "--git-path", "index"]);
    let mut at = run(tree, at, None, limit)?;
    if at.last() == Some(&b'\n') {
        at.pop();
    }
    let failed = |e: std::io::Error| format!("a copy of its index: {e}");
    let copy = Copy {
        at: tempfile::Builder::new()
            .prefix(COPIES)
            .tempdir_in(base)
            .map_err(failed)?,
        marked,
    };
    let own = PathBuf::from(OsString::from_vec(at));
    std::fs::copy(&own, copy.index()).map_err(failed)?;
    // git looks again at a file as new as its index: the copy is as old as the index it is of.
    let time = std::fs::metadata(&own).and_then(|m| m.modified());
    std::fs::File::options()
        .write(true)
        .open(copy.index())
        .and_then(|f| f.set_modified(time?))
        .map_err(failed)?;
    for some in entries.chunks(BATCH) {
        let mut args = words(&["update-index"]);
        for entry in some {
            args.extend(["--cacheinfo".into(), entry.clone()]);
        }
        run(tree, args, Some(&copy.index()), limit)?;
    }
    Ok(Some(copy))
}

/// Removes the copies' folders of `uid` directly in `base` that a process which ended in the middle
/// of a look left there (#2966), by their name alone. How many went; a failure is logged.
pub(crate) fn remove_left(base: &Path, uid: u32) -> usize {
    use std::os::unix::fs::MetadataExt;
    let mut went = 0;
    for entry in std::fs::read_dir(base).into_iter().flatten().flatten() {
        // The folder's own time: the index in it is as old as the one it is a copy of.
        let left = entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(COPIES.as_bytes())
            && std::fs::symlink_metadata(entry.path()).is_ok_and(|m| {
                let age = m.modified().ok().and_then(|t| t.elapsed().ok());
                m.is_dir() && m.uid() == uid && age.is_some_and(|a| a > LEFT_AFTER)
            });
        if !left {
            continue;
        }
        match crate::tmpdir::remove(&entry.path()) {
            Ok(()) => went += 1,
            Err(e) => eprintln!("agent-fleet host: {}: {e}", entry.path().display()),
        }
    }
    went
}

fn gone(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    matches!(e.kind(), NotFound | NotADirectory)
}

/// The files of `tree` that are not as `index` has them, among those in `of`.
fn differing(tree: &Path, index: &Path, of: &BTreeSet<Vec<u8>>) -> Result<Vec<String>, String> {
    let status = [
        "status",
        "--porcelain",
        "-z",
        "--no-renames",
        "--ignore-submodules=none",
        "--untracked-files=no",
    ];
    let out = run(tree, words(&status), Some(index), LIMIT)?;
    Ok(out
        .split(|b| *b == 0)
        .filter(|e| e.len() > 3 && e[1] != b' ' && of.contains(&e[3..]))
        .map(|e| String::from_utf8_lossy(&e[3..]).into_owned())
        .collect())
}

/// The files of `tree` that differ from its index though git was told not to look at them.
pub(crate) fn changed(tree: &Path) -> Result<Vec<String>, String> {
    match copy(tree)? {
        Some(copy) => differing(tree, &copy.index(), &copy.marked),
        None => Ok(Vec::new()),
    }
}

/// Those of `tree`'s hidden changes that `index`, a scratch one a patch was applied to, does not
/// hold as they are on disk.
pub(crate) fn missing_in(tree: &Path, index: &Path) -> Result<Vec<String>, String> {
    let Some(copy) = copy(tree)? else {
        return Ok(Vec::new());
    };
    let hidden = differing(tree, &copy.index(), &copy.marked)?;
    let missing = differing(tree, index, &copy.marked)?;
    Ok(missing.into_iter().filter(|p| hidden.contains(p)).collect())
}

fn named(files: &[String]) -> String {
    let more = match files.len().saturating_sub(NAMED) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!("{}{more}", files[..files.len().min(NAMED)].join(", "))
}

/// What is said of the files `changed` found: some of them by name.
pub(crate) fn sentence(files: &[String]) -> String {
    let is = if files.len() == 1 { "is" } else { "are" };
    format!(
        "{}, which git is told not to look at, {is} changed",
        named(files)
    )
}

/// `sentence` for files saved as `patch` before a delete.
pub(crate) fn saved(files: &[String], patch: &Path) -> String {
    format!(
        "changes git status does not show saved first: {} in {} (on this host)",
        named(files),
        patch.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let ok = crate::git::command(dir, &["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{args:?}");
    }

    /// A repository with the files `a`, `b` and `d/c`.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("repo");
        std::fs::create_dir_all(tree.join("d")).unwrap();
        git(&tree, &["init", "-q", "-b", "main"]);
        for f in ["a", "b", "d/c"] {
            std::fs::write(tree.join(f), "x\n").unwrap();
        }
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-qm", "c"]);
        (dir, tree)
    }

    const FLAGS: [&str; 2] = ["--assume-unchanged", "--skip-worktree"];

    #[test]
    fn hidden_changes_are_found_and_the_trees_own_index_is_not_written() {
        for flag in FLAGS {
            let (_d, tree) = repo();
            assert_eq!(changed(&tree), Ok(vec![]));
            git(&tree, &["update-index", flag, "a", "b"]);
            assert_eq!(changed(&tree), Ok(vec![]), "{flag}: marked, not changed");
            std::fs::write(tree.join("a"), "y\n").unwrap();
            let own = tree.join(".git/index");
            let (was, at) = (std::fs::read(&own).unwrap(), std::fs::metadata(&own));
            assert_eq!(changed(&tree), Ok(vec!["a".to_string()]), "{flag}");
            assert_eq!(std::fs::read(&own).unwrap(), was, "{flag}");
            let time = |m: std::io::Result<std::fs::Metadata>| m.unwrap().modified().unwrap();
            assert_eq!(time(std::fs::metadata(&own)), time(at), "{flag}");
        }
    }

    #[test]
    fn hidden_deletion_counts_only_where_no_sparse_checkout_could_have_made_it() {
        for (flags, want) in [
            (&FLAGS[..1], vec!["a".to_string()]),
            (&FLAGS[1..], vec![]),
            (&FLAGS[..], vec![]),
        ] {
            let (_d, tree) = repo();
            for flag in flags {
                git(&tree, &["update-index", flag, "a"]);
            }
            std::fs::remove_file(tree.join("a")).unwrap();
            assert_eq!(changed(&tree), Ok(want), "{flags:?}");
        }
    }

    /// Same size, the time put back, and git told to trust neither the change time nor a look.
    #[test]
    fn hidden_edit_with_the_old_size_and_time_is_found() {
        let (_d, tree) = repo();
        git(&tree, &["config", "core.trustctime", "false"]);
        git(&tree, &["config", "core.ignoreStat", "true"]);
        // `core.ignoreStat` marks what is added.
        std::fs::write(tree.join("a"), "z\n").unwrap();
        git(&tree, &["add", "a"]);
        git(&tree, &["commit", "-qm", "z"]);
        let time = std::fs::metadata(tree.join("a"))
            .unwrap()
            .modified()
            .unwrap();
        std::fs::write(tree.join("a"), "y\n").unwrap();
        let file = std::fs::File::options().write(true).open(tree.join("a"));
        file.unwrap().set_modified(time).unwrap();
        assert_eq!(changed(&tree), Ok(vec!["a".to_string()]));
    }

    /// A file watcher that says nothing changed hides nothing.
    #[test]
    fn hidden_change_shows_past_a_file_watcher() {
        let (d, tree) = repo();
        let watcher = d.path().join("watcher");
        crate::write_script(&watcher, "#!/bin/sh\nprintf 'token\\0'\n");
        git(
            &tree,
            &["config", "core.fsmonitor", watcher.to_str().unwrap()],
        );
        git(&tree, &["update-index", "--fsmonitor"]);
        git(&tree, &["status", "--porcelain"]);
        git(&tree, &["update-index", "--assume-unchanged", "a"]);
        std::fs::write(tree.join("a"), "y\n").unwrap();
        assert_eq!(changed(&tree), Ok(vec!["a".to_string()]));
    }

    #[test]
    fn hidden_look_survives_a_split_index_and_leaves_its_parts_alone() {
        let (_d, tree) = repo();
        git(&tree, &["config", "core.splitIndex", "true"]);
        git(&tree, &["update-index", "--split-index"]);
        git(&tree, &["update-index", "--assume-unchanged", "d/c"]);
        std::fs::write(tree.join("d/c"), "y\n").unwrap();
        let parts = || {
            let mut all: Vec<_> = std::fs::read_dir(tree.join(".git"))
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            all.sort();
            all
        };
        let was = parts();
        assert_eq!(changed(&tree), Ok(vec!["d/c".to_string()]));
        assert_eq!(parts(), was);
    }

    /// What cannot be read or copied is an error, never "nothing hidden", and no copy stays.
    #[test]
    fn hidden_changes_unread_are_an_error_and_no_copy_is_left() {
        let (d, tree) = repo();
        git(&tree, &["update-index", "--assume-unchanged", "a"]);
        let base = d.path().join("base");
        // As on a full disk: the copy has no place.
        assert!(copy_in(&tree, &base, LIMIT).is_err());
        std::fs::create_dir(&base).unwrap();
        let left = || std::fs::read_dir(&base).unwrap().count();
        let copy = copy_in(&tree, &base, LIMIT).unwrap().unwrap();
        assert_eq!(left(), 1);
        // A git that fails, on the copy.
        assert!(copy.git(&tree, &["status", "--no-such-flag"]).is_err());
        drop(copy);
        assert_eq!(left(), 0);
        assert!(copy_in(&tree, &base, Duration::ZERO).is_err(), "too slow");
        assert_eq!(left(), 0);
        std::fs::write(tree.join(".git/index"), "junk").unwrap();
        assert!(changed(&tree).is_err());
        assert_eq!(left(), 0);
    }

    #[test]
    fn only_an_old_copy_of_this_user_is_removed() {
        // SAFETY: getuid only reads the process's real user id.
        let me = unsafe { libc::getuid() };
        let base = tempfile::tempdir().unwrap();
        let at = |name: &str| base.path().join(name);
        let age = |path: &Path, secs: u64| {
            let then = std::time::SystemTime::now() - Duration::from_secs(secs);
            std::fs::File::open(path)
                .unwrap()
                .set_modified(then)
                .unwrap();
        };
        let folder = |name: &str, secs: u64| {
            std::fs::create_dir(at(name)).unwrap();
            std::fs::write(at(name).join("index"), "x").unwrap();
            age(&at(name).join("index"), 90 * 86400);
            age(&at(name), secs);
        };
        folder("agent-fleet-index-old", 3700);
        folder("agent-fleet-index-new", 3500);
        folder("agent-fleet-other", 90 * 86400);
        folder("my-agent-fleet-index-1", 90 * 86400);
        std::fs::write(at("agent-fleet-index-file"), "x").unwrap();
        age(&at("agent-fleet-index-file"), 90 * 86400);
        folder("target", 90 * 86400);
        std::os::unix::fs::symlink(at("target"), at("agent-fleet-index-link")).unwrap();
        let names = || -> BTreeSet<String> {
            let list = std::fs::read_dir(base.path()).unwrap();
            list.map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        };
        let before = names();
        assert_eq!(remove_left(base.path(), me + 1), 0, "another user's");
        assert_eq!(names(), before);
        assert_eq!(remove_left(base.path(), me), 1);
        let mut left = before;
        left.remove("agent-fleet-index-old");
        assert_eq!(names(), left);
        assert!(at("target/index").exists());
    }

    /// The name is the one `copy_in` gives.
    #[test]
    fn a_copy_left_behind_is_found_by_its_name() {
        let (_dir, tree) = repo();
        git(&tree, &["update-index", "--assume-unchanged", "a"]);
        let base = tempfile::tempdir().unwrap();
        let copy = copy_in(&tree, base.path(), LIMIT).unwrap().unwrap();
        let left = copy.at.keep();
        // SAFETY: getuid only reads the process's real user id.
        let me = unsafe { libc::getuid() };
        assert_eq!(remove_left(base.path(), me), 0, "a look may still run");
        let then = std::time::SystemTime::now() - Duration::from_secs(3700);
        std::fs::File::open(&left)
            .unwrap()
            .set_modified(then)
            .unwrap();
        assert_eq!(remove_left(base.path(), me), 1);
        assert!(!left.exists());
    }
}
