//! The proof that a worktree holds nothing to lose though git does not read it as clean
//! (#2348, #1830): a killed merge gate deletes tracked files, its `.gitignore` among them, and
//! leaves its build output showing as untracked. Every commit is on a remote, and the status
//! names only deleted tracked files and untracked directories that the `.gitignore` files of
//! `HEAD` ignore: the build output. A directory's name proves nothing. [`clear`] puts the files
//! back from the index and removes those directories, so that the removal that follows meets a
//! clean tree and runs its own checks unchanged.
//!
//! A give-up (#2441) also counts as nothing to lose a changed or new file that the default
//! branch or a merged PR head holds as it is here ([`prove_landed`]); [`clear`] puts it back to
//! `HEAD` or removes it.

use std::io::Write as _;
use std::path::{Component, Path};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

/// How long ago the last commit of a tree that is not clean must be.
pub(crate) const UNTOUCHED: Duration = Duration::from_secs(3600);

/// What a proven tree holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Proof {
    /// The last commit.
    pub tip: String,
    /// Tracked files gone from the work tree.
    pub deleted: Vec<String>,
    /// Untracked directories `HEAD` ignores, each with its final `/`.
    pub built: Vec<String>,
    /// Changed or untracked files that one of `landed` holds as they are here (#2441).
    pub merged: Vec<Merged>,
    /// The commits whose content counts as merged: the default branch and merged PR heads.
    pub landed: Vec<String>,
}

/// A file with nothing of its own: what it holds is on the remote already.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Merged {
    pub path: String,
    /// `HEAD` has no such file and nor has the index: it is removed, else put back.
    pub untracked: bool,
}

impl Proof {
    pub fn clean(&self) -> bool {
        self.deleted.is_empty() && self.built.is_empty() && self.merged.is_empty()
    }
}

#[cfg(test)]
thread_local! {
    /// The gits this thread started here.
    static GITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// git in `tree`, untrusted, fed `input`: its stdout as it came.
fn git(tree: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    #[cfg(test)]
    GITS.with(|c| c.set(c.get() + 1));
    let mut child = crate::git::untrusted(tree, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git: {e}"))?;
    // Written beside the reading: an answer longer than a pipe holds would stall both.
    let (stdin, mut fed) = (child.stdin.take(), None);
    let out = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.map(|mut i| i.write_all(input)));
        let out = child.wait_with_output();
        fed = writer.join().ok().flatten();
        out
    })
    .map_err(|e| format!("git: {e}"))?;
    match fed {
        Some(Ok(())) if out.status.success() => Ok(out.stdout),
        _ => Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

fn text(tree: &Path, args: &[&str]) -> Result<String, String> {
    let out = git(tree, args, b"")?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

fn holds_work(tree: &Path) -> String {
    format!("{} holds uncommitted or unpushed work", tree.display())
}

/// How many of the files that differ a refusal names.
const NAMED: usize = 3;

/// The tracked file or link `path` of `at` (`HEAD`, a commit; `""`: the index), as `<mode> <oid>`.
fn entry(tree: &Path, at: &str, path: &str) -> Result<Option<String>, String> {
    let out = match at {
        "" => text(tree, &["--literal-pathspecs", "ls-files", "-s", "--", path])?,
        _ => text(tree, &["--literal-pathspecs", "ls-tree", at, "--", path])?,
    };
    // `<mode> <oid> <stage>` and `<mode> blob <oid>`, then a tab.
    let Some((meta, _)) = out.split_once('\t') else {
        return Ok(None);
    };
    let mut meta = meta.split(' ');
    let mode = meta.next().unwrap_or_default();
    let oid = meta.find(|w| w.len() >= 40).unwrap_or_default();
    Ok(Some(format!("{mode} {oid}")))
}

/// How many commits holding a file's bytes are asked for its mode: past them, doubt keeps it.
const MODES: usize = 8;

/// `cat-file --batch-check` over `names`, one answer each.
fn batch(tree: &Path, names: &[String]) -> Result<Vec<String>, String> {
    let mut input = names.join("\n");
    input.push('\n');
    let out = git(tree, &["cat-file", "--batch-check"], input.as_bytes())?;
    let out = String::from_utf8_lossy(&out);
    Ok(out.lines().map(str::to_string).collect())
}

/// Which of `paths` are, byte for byte and in their executable bit, what one of `landed` holds
/// there, with nothing third in the index: a staged version that is neither `HEAD`'s nor that one
/// is work of its own. One git reads all of `landed` for all of `paths`.
fn on_the_remote(tree: &Path, paths: &[&str], landed: &[String]) -> Result<Vec<bool>, String> {
    let mut got = vec![false; paths.len()];
    if landed.is_empty() {
        return Ok(got);
    }
    // What is here, of each plain file: a link or a folder is left for a person.
    let mut here = Vec::new();
    for (n, path) in paths.iter().enumerate() {
        let Ok(meta) = std::fs::symlink_metadata(tree.join(path)) else {
            continue;
        };
        if !meta.is_file() || path.contains('\n') {
            continue;
        }
        #[cfg(unix)]
        let exec = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o100 != 0;
        #[cfg(not(unix))]
        let exec = false;
        // No clean filter: one that drops content would call two different files equal.
        let oid = text(tree, &["hash-object", "--no-filters", "--", path])?;
        here.push((n, if exec { "100755" } else { "100644" }, oid));
    }
    if here.is_empty() {
        return Ok(got);
    }
    let names: Vec<String> = here
        .iter()
        .flat_map(|(n, _, _)| landed.iter().map(|at| format!("{at}:{}", paths[*n])))
        .collect();
    let answers = batch(tree, &names)?;
    if answers.len() != names.len() {
        return Err(holds_work(tree));
    }
    for ((n, mode, oid), answers) in here.into_iter().zip(answers.chunks(landed.len())) {
        let entry_here = format!("{mode} {oid}");
        let fits = landed
            .iter()
            .zip(answers)
            .filter(|(_, a)| a.split(' ').next() == Some(oid.as_str()));
        for (at, _) in fits.take(MODES) {
            if entry(tree, at, paths[n])?.as_deref() == Some(entry_here.as_str()) {
                let index = entry(tree, "", paths[n])?;
                got[n] = index == entry(tree, "HEAD", paths[n])?
                    || index.as_deref() == Some(entry_here.as_str());
                break;
            }
        }
    }
    Ok(got)
}

/// The status of `tree` as deleted files, untracked ignored directories and files `landed` holds;
/// anything else is work, and named.
fn listing(tree: &Path, landed: &[String]) -> Result<Listing, String> {
    // What status does not show is work, whoever else holds it (#2960).
    let hidden = crate::hidden::changed(tree).map_err(|e| format!("{}: {e}", tree.display()))?;
    if !hidden.is_empty() {
        let hidden = crate::hidden::sentence(&hidden);
        return Err(format!("{}: {hidden}", holds_work(tree)));
    }
    // Named flags: a `status.showUntrackedFiles=no` must not hide work.
    let status = git(
        tree,
        &[
            "status",
            "--porcelain",
            "-z",
            "--no-renames",
            "--ignore-submodules=none",
            "--untracked-files=normal",
        ],
        b"",
    )?;
    // A name that is no UTF-8 could not be restored or removed by what is kept of it.
    let status = String::from_utf8(status).map_err(|_| holds_work(tree))?;
    let (mut got, mut work) = (Listing::default(), Vec::new());
    // Changed files and whether each is untracked; new folders with their files.
    let mut changed: Vec<(String, bool)> = Vec::new();
    let mut folders: Vec<(String, std::ops::Range<usize>)> = Vec::new();
    for line in status.split('\0').filter(|e| !e.is_empty()) {
        let (code, path) = line.split_at_checked(3).ok_or_else(|| holds_work(tree))?;
        if code == " D " {
            got.deleted.push(path.to_string());
        } else if code == "?? " && path.ends_with('/') {
            // New files of a folder `HEAD` does not ignore, each on its own.
            let inside = if landed.is_empty() {
                Vec::new()
            } else {
                let args = ["--literal-pathspecs", "ls-files", "-z", "-o"];
                let args = [&args[..], &["--exclude-standard", "--", path]].concat();
                git(tree, &args, b"")?
            };
            let inside = String::from_utf8(inside).map_err(|_| holds_work(tree))?;
            let from = changed.len();
            let files = inside.split('\0').filter(|f| !f.is_empty());
            changed.extend(files.map(|f| (f.to_string(), true)));
            folders.push((path.to_string(), from..changed.len()));
        } else if matches!(code, " M " | "M  " | "MM " | "?? ") {
            changed.push((path.to_string(), code == "?? "));
        } else {
            work.push(path.to_string());
        }
    }
    let paths: Vec<&str> = changed.iter().map(|(p, _)| p.as_str()).collect();
    let same = on_the_remote(tree, &paths, landed)?;
    let mut in_folder = vec![false; changed.len()];
    let mut taken = vec![false; changed.len()];
    for (folder, files) in folders {
        in_folder[files.clone()].fill(true);
        match !files.is_empty() && same[files.clone()].iter().all(|s| *s) {
            true => taken[files].fill(true),
            false => got.built.push(folder),
        }
    }
    for (n, (path, untracked)) in changed.into_iter().enumerate() {
        if taken[n] || (!in_folder[n] && same[n]) {
            got.merged.push(Merged { path, untracked });
        } else if !in_folder[n] {
            work.push(path);
        }
    }
    if !work.is_empty() {
        return Err(differs(tree, &work));
    }
    if !got.built.is_empty() {
        ignored_at_head(tree, &got.built)?;
    }
    got.merged.sort();
    Ok(got)
}

/// The refusal that names what keeps `tree`.
fn differs(tree: &Path, work: &[String]) -> String {
    let named: Vec<&str> = work.iter().take(NAMED).map(String::as_str).collect();
    let more = match work.len().saturating_sub(NAMED) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!(
        "{}: {}{more} differ from HEAD and from what is merged",
        holds_work(tree),
        named.join(", ")
    )
}

/// What [`listing`] finds.
#[derive(Default, PartialEq)]
struct Listing {
    deleted: Vec<String>,
    built: Vec<String>,
    merged: Vec<Merged>,
}

/// `Ok` when every one of `dirs` is ignored by the `.gitignore` files `HEAD` holds, whatever
/// the work tree has of them: they are laid out in an empty directory and asked there.
fn ignored_at_head(tree: &Path, dirs: &[String]) -> Result<(), String> {
    let io = |e: std::io::Error| format!("the ignore rules of HEAD: {e}");
    let gitdir =
        crate::scan::worktree_gitdir(&tree.to_string_lossy()).ok_or_else(|| holds_work(tree))?;
    let rules = tempfile::tempdir().map_err(io)?;
    let inside = |p: &str| {
        Path::new(p)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    };
    let files = git(tree, &["ls-tree", "-r", "-z", "HEAD"], b"")?;
    for entry in String::from_utf8_lossy(&files).split('\0') {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut meta = meta.split(' ');
        let (mode, oid) = (meta.next(), meta.nth(1));
        // A link is no rules file: git does not follow one.
        if Path::new(path)
            .file_name()
            .is_none_or(|n| n != ".gitignore")
            || !mode.is_some_and(|m| m.starts_with("100"))
            || !inside(path)
        {
            continue;
        }
        let blob = git(tree, &["cat-file", "blob", oid.unwrap_or_default()], b"")?;
        let file = rules.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap_or(rules.path())).map_err(io)?;
        std::fs::write(file, blob).map_err(io)?;
    }
    let git_dir = format!("--git-dir={}", gitdir.display());
    let work_tree = format!("--work-tree={}", rules.path().display());
    for dir in dirs {
        if !inside(dir) {
            return Err(holds_work(tree));
        }
        std::fs::create_dir_all(rules.path().join(dir)).map_err(io)?;
        let args = [
            &git_dir,
            &work_tree,
            "check-ignore",
            "--no-index",
            "-q",
            "--",
            dir,
        ];
        git(rules.path(), &args, b"").map_err(|_| differs(tree, std::slice::from_ref(dir)))?;
    }
    Ok(())
}

/// `Ok` when the last commit of `tree` is at least [`UNTOUCHED`] old.
pub(crate) fn settled(tree: &Path, now: SystemTime) -> Result<(), String> {
    let at = text(tree, &["log", "-1", "--format=%ct", "HEAD"])?;
    let at = at
        .parse()
        .map_err(|_| format!("{}: no commit time", tree.display()))?;
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(at);
    match now.duration_since(at) {
        Ok(age) if age >= UNTOUCHED => Ok(()),
        _ => Err(format!(
            "{}: its last commit is from the last hour",
            tree.display()
        )),
    }
}

/// What `tree` holds, when nothing is lost with it: `Err` says what keeps it. Writes nothing.
pub(crate) fn prove(tree: &Path, now: SystemTime) -> Result<Proof, String> {
    prove_landed(tree, now, &[])
}

/// Those of `shas` that are commits of this repository.
fn here(tree: &Path, shas: Vec<String>) -> Result<Vec<String>, String> {
    if shas.is_empty() {
        return Ok(shas);
    }
    let names: Vec<String> = shas.iter().map(|s| format!("{s}^{{commit}}")).collect();
    let answers = batch(tree, &names)?;
    Ok(shas
        .into_iter()
        .zip(answers)
        .filter(|(_, a)| a.split(' ').nth(1) == Some("commit"))
        .map(|(s, _)| s)
        .collect())
}

/// The default branch of `origin`, as last fetched.
pub(crate) fn default_branch(tree: &Path) -> Option<String> {
    ["origin/HEAD", "origin/main", "origin/master"]
        .iter()
        .find_map(|r| {
            let at = format!("refs/remotes/{r}^{{commit}}");
            text(tree, &["rev-parse", "-q", "--verify", &at]).ok()
        })
}

/// [`prove`] where a changed file that one of the commits `landed` holds as it is here is
/// nothing to lose either (#2441). One that is not in this repository holds nothing.
pub(crate) fn prove_landed(
    tree: &Path,
    now: SystemTime,
    landed: &[String],
) -> Result<Proof, String> {
    prove_saved(tree, now, landed, &|_| Some(false))
}

/// [`prove_landed`] where a HEAD on no remote of the tree may be `saved` in another repository
/// (#2882); `None`: that one did not answer.
pub(crate) fn prove_saved(
    tree: &Path,
    now: SystemTime,
    landed: &[String],
    saved: &dyn Fn(&str) -> Option<bool>,
) -> Result<Proof, String> {
    if crate::sweep::kept_by_name(tree) {
        return Err(format!("{}: a `keep` holds it", tree.display()));
    }
    let unread = |_| format!("{}: git cannot say what it holds", tree.display());
    let tip = text(tree, &["rev-parse", "HEAD"]).map_err(unread)?;
    // A rebase or bisect stopped in it is someone's state.
    let stopped = crate::scan::worktree_gitdir(&tree.to_string_lossy()).is_some_and(|g| {
        ["rebase-merge", "rebase-apply", "BISECT_LOG"]
            .iter()
            .any(|f| g.join(f).exists())
    });
    let ahead =
        text(tree, &["rev-list", "--count", "HEAD", "--not", "--remotes"]).map_err(unread)?;
    if stopped {
        return Err(format!(
            "{}: a rebase or bisect in progress",
            holds_work(tree)
        ));
    }
    if ahead != "0" {
        let silent = match saved(&tip) {
            Some(true) => None,
            Some(false) => Some(String::new()),
            None => Some(format!("; {}", crate::retire::reviewed::SILENT)),
        };
        if let Some(silent) = silent {
            let s = if ahead == "1" { "" } else { "s" };
            let work = holds_work(tree);
            return Err(format!("{work}: {ahead} commit{s} on no remote{silent}"));
        }
    }
    let landed = here(tree, landed.to_vec())?;
    let Listing {
        deleted,
        built,
        merged,
    } = listing(tree, &landed)?;
    let proof = Proof {
        tip,
        deleted,
        built,
        merged,
        landed,
    };
    if !proof.clean() {
        settled(tree, now)?;
        // The stash is the repository's, and outlives the tree; one made on this very commit
        // may be this tree's work in hand.
        let stashed = text(tree, &["stash", "list", "--format=%P"]).map_err(unread)?;
        if stashed
            .lines()
            .any(|l| l.split(' ').next() == Some(proof.tip.as_str()))
        {
            return Err(holds_work(tree));
        }
    }
    Ok(proof)
}

/// A [`clear`] that did not finish.
#[derive(Debug)]
pub(crate) struct Stopped {
    pub why: String,
    /// What was already written, for the answer; `None`: nothing.
    pub did: Option<String>,
}

/// Puts the deleted files back and removes the build directories: `tree` is then clean. Reads
/// the tree again first, and writes nothing unless it still holds what was proven. Each write is
/// logged, with the tree and its last commit, before it is made; `Ok` and [`Stopped`] say what
/// was written.
pub(crate) fn clear(tree: &Path, proof: &Proof) -> Result<Option<String>, Stopped> {
    if proof.clean() {
        return Ok(None);
    }
    let at = format!("{} (last commit {})", tree.display(), proof.tip);
    let mut did = Vec::new();
    let done = write(tree, proof, &mut |what| {
        eprintln!("agent-fleet: {at}: {what}");
        did.push(what);
    });
    let did = (!did.is_empty()).then(|| format!("in {at}: {}", did.join(", ")));
    match done {
        Ok(()) => Ok(did),
        Err(why) if did.is_none() => Err(Stopped {
            why: format!("{why}; nothing removed"),
            did,
        }),
        Err(why) => Err(Stopped { why, did }),
    }
}

fn write(tree: &Path, proof: &Proof, say: &mut dyn FnMut(String)) -> Result<(), String> {
    let changed = || format!("{} changed since the proof", tree.display());
    // It may ask GitHub for a while, so it comes before the look: present files are written over.
    // A repository inside, a build directory's too, with work of its own.
    crate::retire::repos_pushed_in_pass(tree).map_err(|why| why.to_string())?;
    let now = listing(tree, &proof.landed)?;
    if text(tree, &["rev-parse", "HEAD"])? != proof.tip
        || now.deleted != proof.deleted
        || now.built != proof.built
        || now.merged != proof.merged
    {
        return Err(changed());
    }
    let gitdir = crate::scan::worktree_gitdir(&tree.to_string_lossy()).ok_or_else(changed)?;
    // Git would refuse its removal, after the writes below. The fleet's own lock is lifted.
    if gitdir.join("locked").exists() && !crate::treelock::ours(tree) {
        return Err(format!(
            "{} is locked (`git worktree lock`)",
            tree.display()
        ));
    }
    let merged: Vec<&str> = proof.merged.iter().map(|m| m.path.as_str()).collect();
    if on_the_remote(tree, &merged, &proof.landed)?.contains(&false) {
        return Err(changed());
    }
    let tracked: Vec<&str> = proof
        .merged
        .iter()
        .filter(|m| !m.untracked)
        .map(|m| m.path.as_str())
        .collect();
    if !tracked.is_empty() {
        let args = [
            "--literal-pathspecs",
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        say(format!("restoring {} files already merged", tracked.len()));
        git(tree, &args, tracked.join("\0").as_bytes())?;
    }
    for new in proof.merged.iter().filter(|m| m.untracked) {
        let path = tree.join(&new.path);
        say(format!("removing {}, already merged", new.path));
        // lint-allow(proof): a file whose content a commit on the remote holds
        std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    if !proof.deleted.is_empty() {
        // Only the paths that are gone, each as it is spelled: nothing present is written over.
        let paths = proof.deleted.join("\0");
        let args = [
            "--literal-pathspecs",
            "restore",
            "--worktree",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        say(format!("restoring {} deleted files", proof.deleted.len()));
        git(tree, &args, paths.as_bytes())?;
    }
    // Under the restored rules the ignored ones are gone from the list; the removal takes them.
    let left = listing(tree, &[])?;
    if !left.deleted.is_empty() || left.built.iter().any(|d| !proof.built.contains(d)) {
        return Err(changed());
    }
    for dir in left.built {
        let path = tree.join(dir.trim_end_matches('/'));
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            return Err(changed());
        }
        say(format!("removing {dir}"));
        // lint-allow(proof): an untracked build directory of a tree proven to hold nothing else
        std::fs::remove_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    if listing(tree, &[])? != Listing::default() {
        return Err(changed());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::*;

    /// git in `dir`, its commits dated `at` seconds since the epoch.
    pub(crate) fn git_at(dir: &Path, at: u64, args: &[&str]) {
        let date = format!("{at} +0000");
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    pub(crate) fn ago(secs: u64) -> u64 {
        let t = SystemTime::now() - Duration::from_secs(secs);
        t.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs()
    }

    pub(crate) fn put(tree: &Path, file: &str) {
        let f = tree.join(file);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, "x\n").unwrap();
    }

    /// A checkout `co` and a detached tree of it at `name`, both under the returned root. Its
    /// HEAD, committed at `at`, tracks a `.gitignore`, `src/a` and `app/b`, and is on a remote.
    pub(crate) fn tree_at(name: &str, at: u64) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let co = root.join("co");
        std::fs::create_dir(&co).unwrap();
        git_at(&co, at, &["init", "-q", "-b", "main"]);
        git_at(&co, at, &["config", "maintenance.auto", "false"]);
        std::fs::write(
            co.join(".gitignore"),
            "node_modules/\ntarget/\n.expo/\ngen/\n.env\n",
        )
        .unwrap();
        put(&co, "src/a");
        put(&co, "app/b");
        git_at(&co, at, &["add", "-A"]);
        git_at(&co, at, &["commit", "-q", "-m", "one"]);
        git_at(&co, at, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let tree = root.join(name);
        let path = tree.display().to_string();
        git_at(&co, at, &["worktree", "add", "-q", "--detach", &path]);
        (d, co, tree)
    }

    /// What a killed gate leaves: tracked files gone, build output no longer ignored.
    pub(crate) fn kill_gate(tree: &Path) {
        for f in [".gitignore", "src/a", "app/b"] {
            std::fs::remove_file(tree.join(f)).unwrap();
        }
        for f in [
            "node_modules/m/i.js",
            "target/debug/bin",
            "app/.expo/s",
            "gen/out",
        ] {
            put(tree, f);
        }
    }

    fn status(tree: &Path) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(tree)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn deleted_files_and_build_output_at_a_pushed_head_are_nothing_to_lose() {
        let (_d, _co, tree) = tree_at("t", ago(7200));
        kill_gate(&tree);
        let proof = prove(&tree, SystemTime::now()).unwrap();
        assert_eq!(proof.deleted.len(), 3, "{proof:?}");
        let mut built = proof.built.clone();
        built.sort();
        // `gen/` is build output by the `.gitignore` HEAD holds, not by its name.
        assert_eq!(built, ["app/.expo/", "gen/", "node_modules/", "target/"]);
        assert!(
            tree.join("node_modules/m/i.js").exists(),
            "a proof writes nothing"
        );
        assert!(!tree.join("src/a").exists(), "a proof writes nothing");
        clear(&tree, &proof).unwrap();
        assert_eq!(status(&tree), "");
        assert!(tree.join("src/a").exists());
    }

    /// A name is no proof: a new module or folder called like build output is work unless the
    /// rules of HEAD ignore it, in a tree with nothing else to say too.
    #[test]
    fn an_untracked_directory_that_head_does_not_ignore_is_work_whatever_its_name() {
        for file in ["src/build/mod.rs", "app/build/o", "src/.venv/notes.md"] {
            let (_d, _co, tree) = tree_at("t", ago(7200));
            put(&tree, file);
            let got = prove(&tree, SystemTime::now());
            assert!(got.is_err(), "{file}: {got:?}");
        }
    }

    #[test]
    fn a_tree_somebody_locked_is_not_cleared() {
        let (_d, co, tree) = tree_at("t", ago(7200));
        kill_gate(&tree);
        let proof = prove(&tree, SystemTime::now()).unwrap();
        let path = tree.display().to_string();
        git_at(&co, ago(0), &["worktree", "lock", &path]);
        assert!(clear(&tree, &proof).is_err());
        assert!(tree.join("node_modules/m/i.js").exists());
        assert!(!tree.join("src/a").exists());
    }

    #[test]
    fn a_clean_pushed_tree_needs_no_wait() {
        let (_d, _co, tree) = tree_at("t", ago(1));
        let proof = prove(&tree, SystemTime::now()).unwrap();
        assert!(proof.clean(), "{proof:?}");
        clear(&tree, &proof).unwrap();
    }

    #[test]
    fn unique_work_beside_the_deletions_keeps_the_tree() {
        type Change = fn(&Path, u64);
        let cases: [(&str, Change); 11] = [
            ("a modified file", |t, _| {
                std::fs::write(t.join(".gitignore"), "other\n").unwrap()
            }),
            ("an untracked file", |t, _| put(t, "notes.md")),
            ("an untracked directory", |t, _| put(t, "review/notes.md")),
            ("an ignored file that shows without its rule", |t, _| {
                std::fs::remove_file(t.join(".gitignore")).unwrap();
                put(t, ".env");
            }),
            ("a file under a build name", |t, _| put(t, "src/build")),
            ("a link under a build name", |t, _| {
                std::os::unix::fs::symlink("/", t.join("app/target-link")).unwrap();
                std::os::unix::fs::symlink("/", t.join("src/build")).unwrap();
            }),
            ("an added file", |t, at| {
                put(t, "new");
                git_at(t, at, &["add", "new"]);
            }),
            ("a staged deletion", |t, at| {
                git_at(t, at, &["rm", "-q", "--cached", "src/a"]);
            }),
            ("an unpushed commit", |t, at| {
                git_at(t, at, &["commit", "-q", "--allow-empty", "-m", "mine"]);
            }),
            ("a stash made on its HEAD", |t, at| {
                put(t, "src/a");
                std::fs::write(t.join("src/a"), "stashed\n").unwrap();
                git_at(t, at, &["stash", "push", "-q"]);
                // The stash took the deletion with it.
                std::fs::remove_file(t.join("app/b")).unwrap();
            }),
            ("a stopped bisect", |t, at| {
                git_at(t, at, &["bisect", "start"]);
            }),
        ];
        for (what, change) in cases {
            let at = ago(7200);
            let (_d, _co, tree) = tree_at("t", at);
            std::fs::remove_file(tree.join("app/b")).unwrap();
            assert!(prove(&tree, SystemTime::now()).is_ok(), "{what}: before");
            change(&tree, at);
            let got = prove(&tree, SystemTime::now());
            assert!(got.is_err(), "{what}: {got:?}");
        }
    }

    #[test]
    fn a_commit_of_the_last_hour_keeps_a_tree_that_is_not_clean() {
        let (_d, _co, tree) = tree_at("t", ago(1800));
        kill_gate(&tree);
        let why = prove(&tree, SystemTime::now()).unwrap_err();
        assert!(why.contains("last hour"), "{why}");
        assert!(prove(&tree, SystemTime::now() + UNTOUCHED).is_ok());
    }

    #[test]
    fn a_change_after_the_proof_stops_the_clearing_before_anything_is_removed() {
        let (_d, _co, tree) = tree_at("t", ago(7200));
        kill_gate(&tree);
        let proof = prove(&tree, SystemTime::now()).unwrap();
        put(&tree, "notes.md");
        assert!(clear(&tree, &proof).is_err());
        assert!(tree.join("node_modules/m/i.js").exists());
        assert!(tree.join("notes.md").exists());
    }

    #[test]
    fn an_unpushed_repository_inside_build_output_stops_the_clearing() {
        let at = ago(7200);
        let (_d, _co, tree) = tree_at("t", at);
        kill_gate(&tree);
        let inner = tree.join("node_modules/mine");
        std::fs::create_dir_all(&inner).unwrap();
        git_at(&inner, at, &["init", "-q"]);
        git_at(
            &inner,
            at,
            &["commit", "-q", "--allow-empty", "-m", "only here"],
        );
        let proof = prove(&tree, SystemTime::now()).unwrap();
        assert!(clear(&tree, &proof).is_err());
        assert!(inner.join(".git").exists());
        assert!(tree.join("target/debug/bin").exists());
    }

    /// A tree with a change `origin/main` already holds: the file, and a new one in a new folder.
    fn merged_tree() -> (tempfile::TempDir, PathBuf, Vec<String>) {
        let (d, co, tree) = tree_at("t", ago(7200));
        std::fs::write(co.join("src/a"), "merged\n").unwrap();
        put(&co, "new/deep/f");
        git_at(&co, ago(7200), &["add", "-A"]);
        git_at(&co, ago(7200), &["commit", "-q", "-m", "two"]);
        let at = ["update-ref", "refs/remotes/origin/main", "HEAD"];
        git_at(&co, ago(7200), &at);
        std::fs::write(tree.join("src/a"), "merged\n").unwrap();
        put(&tree, "new/deep/f");
        let landed = vec![default_branch(&tree).unwrap()];
        (d, tree, landed)
    }

    #[test]
    fn a_change_the_default_branch_holds_is_nothing_to_lose() {
        let (_d, tree, landed) = merged_tree();
        assert!(prove(&tree, SystemTime::now()).is_err(), "only when asked");
        let proof = prove_landed(&tree, SystemTime::now(), &landed).unwrap();
        assert_eq!(proof.merged.len(), 2, "{proof:?}");
        assert!(tree.join("new/deep/f").exists(), "a proof writes nothing");
        clear(&tree, &proof).unwrap();
        assert_eq!(status(&tree), "");
    }

    #[test]
    fn a_change_that_is_on_no_remote_keeps_the_tree_and_is_named() {
        type Make = fn(&Path);
        let cases: [(&str, Make); 4] = [
            ("app/b", |t| {
                std::fs::write(t.join("app/b"), "mine\n").unwrap()
            }),
            ("new/", |t| put(t, "new/other")),
            // Staged, then written back to the merged content: the index holds a third version.
            ("src/a", |t| {
                std::fs::write(t.join("src/a"), "staged\n").unwrap();
                git_at(t, ago(0), &["add", "src/a"]);
                std::fs::write(t.join("src/a"), "merged\n").unwrap();
            }),
            #[cfg(unix)]
            ("src/a", |t| {
                let exec = std::os::unix::fs::PermissionsExt::from_mode(0o755);
                std::fs::set_permissions(t.join("src/a"), exec).unwrap();
            }),
        ];
        for (name, make) in cases {
            let (_d, tree, landed) = merged_tree();
            make(&tree);
            let why = prove_landed(&tree, SystemTime::now(), &landed).unwrap_err();
            assert!(why.contains(&format!(": {name} differ")), "{name}: {why}");
        }
    }

    #[test]
    fn a_change_made_after_the_proof_stops_the_clearing() {
        let (_d, tree, landed) = merged_tree();
        let proof = prove_landed(&tree, SystemTime::now(), &landed).unwrap();
        std::fs::write(tree.join("src/a"), "mine\n").unwrap();
        assert!(clear(&tree, &proof).is_err());
        assert_eq!(
            std::fs::read_to_string(tree.join("src/a")).unwrap(),
            "mine\n"
        );
        assert!(tree.join("new/deep/f").exists());
    }

    #[test]
    fn the_gits_of_a_proof_do_not_grow_with_the_merged_heads() {
        let (_d, co, tree) = tree_at("t", ago(7200));
        let mut heads = Vec::new();
        for n in 0..40 {
            std::fs::write(co.join("src/a"), format!("{n}\n")).unwrap();
            git_at(&co, ago(7200), &["commit", "-q", "-am", "n"]);
            heads.push(text(&co, &["rev-parse", "HEAD"]).unwrap());
        }
        std::fs::write(tree.join("src/a"), "0\n").unwrap();
        let gits = |heads: &[String]| {
            let before = GITS.with(|c| c.get());
            let proof = prove_landed(&tree, SystemTime::now(), heads).unwrap();
            assert_eq!(proof.merged.len(), 1, "{proof:?}");
            GITS.with(|c| c.get()) - before
        };
        assert_eq!(gits(&heads[..2]), gits(&heads));
    }

    /// A clean filter that drops content calls two different files equal: the bytes are asked.
    #[test]
    fn a_change_a_clean_filter_would_hide_is_work() {
        let (_d, co, tree) = tree_at("t", ago(7200));
        let drop = ["config", "filter.drop.clean", "sed /mine/d"];
        git_at(&co, ago(7200), &drop);
        std::fs::write(co.join(".git/info/attributes"), "src/a filter=drop\n").unwrap();
        std::fs::write(tree.join("src/a"), "x\nmine\n").unwrap();
        let landed = vec![default_branch(&tree).unwrap()];
        assert!(prove_landed(&tree, SystemTime::now(), &landed).is_err());
    }
}
