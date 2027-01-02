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
//!
//! The cleanup, and the host's question before a card, ask the same with nobody's word on the tree
//! ([`prove_default`], #3100), so they ask for more: every changed file is on the default branch
//! of the remote, now or in one of its commits since the tree's base; one that is deleted is gone
//! there too; no folder passes as build output; and what the tree ignores, `HEAD` ignores as well.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Component, Path};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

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
    /// Tracked files whose deletion is staged; the newest default branch has none of them either.
    /// Only with [`By::Nobody`].
    pub unstaged: Vec<String>,
    /// The commits whose content counts as merged: the default branch and merged PR heads; with
    /// [`By::Nobody`] the default branch's alone, the newest first.
    pub landed: Vec<String>,
    by: By,
}

/// On whose word a tree is judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    /// Somebody gave it up, or it is a gate's own.
    GiveUp,
    /// Nobody said anything about it (#3100).
    Nobody,
}

/// A file with nothing of its own: what it holds is on the remote already.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Merged {
    pub path: String,
    /// `HEAD` has no such file and nor has the index: it is removed, else put back.
    pub untracked: bool,
    /// The commit that holds it as it is here.
    pub held: String,
}

impl Proof {
    pub fn clean(&self) -> bool {
        self.deleted.is_empty()
            && self.built.is_empty()
            && self.merged.is_empty()
            && self.unstaged.is_empty()
    }

    /// What of the tree was not `HEAD`'s, for the log: how many files the default branch has as
    /// they were here, and how many of them only in an earlier commit.
    pub fn said(&self) -> String {
        let newest = self.landed.first();
        let all = self.merged.len() + self.deleted.len() + self.unstaged.len();
        let older = (self.merged.iter())
            .filter(|m| Some(&m.held) != newest)
            .count();
        let files = if all == 1 { "file was" } else { "files were" };
        format!(
            "{all} changed {files} already on the default branch, {older} of them only in an \
             earlier commit; last commit {}",
            self.tip
        )
    }
}

#[cfg(test)]
thread_local! {
    /// The gits this thread started here.
    static GITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// git in `tree`, untrusted, fed `input`: its stdout as it came.
fn git(tree: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    fed(crate::git::untrusted(tree, args), args, input)
}

fn fed(cmd: std::process::Command, args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    let out = answer(cmd, input)?;
    match out.status.success() {
        true => Ok(out.stdout),
        false => Err(failed(args, &out)),
    }
}

fn failed(args: &[&str], out: &std::process::Output) -> String {
    let said = String::from_utf8_lossy(&out.stderr);
    format!("git {}: {}", args.join(" "), said.trim())
}

/// What `cmd` answers to `input`, all of which it must have read.
fn answer(mut cmd: std::process::Command, input: &[u8]) -> Result<std::process::Output, String> {
    #[cfg(test)]
    GITS.with(|c| c.set(c.get() + 1));
    let mut child = cmd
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
        Some(Ok(())) => Ok(out),
        // It ended before it read all of it, and says why.
        _ if !out.status.success() => Ok(out),
        _ => Err("git did not read all it was asked".into()),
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

/// How many paths one git is given: its arguments have a limit.
const PATHS: usize = 200;

/// The tracked files and links among `paths` of `at` (`HEAD`, a commit; `""`: the index), each as
/// `<mode> <oid>`, whether or not what it names is in this repository. One git for [`PATHS`] of
/// them.
fn entries(
    tree: &Path,
    at: &str,
    paths: &[&str],
    by: By,
) -> Result<BTreeMap<String, String>, String> {
    let mut got = BTreeMap::new();
    for paths in paths.chunks(PATHS) {
        let what = match at {
            "" => &["--literal-pathspecs", "ls-files", "-s", "-z", "--"][..],
            _ => &["--literal-pathspecs", "ls-tree", "-z", at, "--"],
        };
        let out = here_only(tree, &[what, paths].concat(), b"", by)?;
        let out = String::from_utf8(out).map_err(|_| holds_work(tree))?;
        for line in out.split('\0').filter(|l| !l.is_empty()) {
            // `<mode> <oid> <stage>` and `<mode> blob <oid>`, then a tab.
            let (meta, path) = line.split_once('\t').ok_or_else(|| holds_work(tree))?;
            let mut meta = meta.split(' ');
            let mode = meta.next().unwrap_or_default();
            let oid = meta.find(|w| w.len() >= 40).unwrap_or_default();
            got.entry(path.to_string())
                .or_insert_with(|| format!("{mode} {oid}"));
        }
    }
    Ok(got)
}

/// How many commits holding a file's bytes are asked for its mode: past them, doubt keeps it.
const MODES: usize = 8;

/// [`git`]; `By::Nobody` is asked each hour, of many commits: what a partial clone left at the
/// remote is not fetched for it.
fn here_only(tree: &Path, args: &[&str], input: &[u8], by: By) -> Result<Vec<u8>, String> {
    let mut cmd = crate::git::untrusted(tree, args);
    if by == By::Nobody {
        cmd.env("GIT_NO_LAZY_FETCH", "1");
    }
    fed(cmd, args, input)
}

/// `cat-file --batch-check` over `names`, one answer each. `missing` says only that the object is
/// not here: whether a commit has the path is for [`entries`] to say.
fn batch(tree: &Path, names: &[String], by: By) -> Result<Vec<String>, String> {
    let mut input = names.join("\n");
    input.push('\n');
    let args = ["cat-file", "--batch-check"];
    let out = here_only(tree, &args, input.as_bytes(), by)?;
    let out = String::from_utf8_lossy(&out);
    Ok(out.lines().map(str::to_string).collect())
}

/// For each of `paths` the first of `landed` that holds it as it is here, byte for byte and in
/// its executable bit, with nothing third in the index: a staged version that is neither `HEAD`'s
/// nor that one is work of its own. `None`: none does. The gits do not grow with the paths (but
/// by [`PATHS`]), only with the commits the files are found in.
fn on_the_remote(
    tree: &Path,
    paths: &[&str],
    landed: &[String],
    by: By,
) -> Result<Vec<Option<String>>, String> {
    let mut got = vec![None; paths.len()];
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
        here.push((n, if exec { "100755" } else { "100644" }));
    }
    if here.is_empty() {
        return Ok(got);
    }
    // No clean filter: one that drops content would call two different files equal. The `./`
    // keeps git from reading a name that begins with a quote as a quoted one.
    let input: String = (here.iter())
        .map(|(n, _)| format!("./{}\n", paths[*n]))
        .collect();
    let args = ["hash-object", "--no-filters", "--stdin-paths"];
    let oids = String::from_utf8_lossy(&git(tree, &args, input.as_bytes())?).into_owned();
    let oids: Vec<&str> = oids.lines().collect();
    let names: Vec<String> = here
        .iter()
        .flat_map(|(n, _)| landed.iter().map(|at| format!("{at}:{}", paths[*n])))
        .collect();
    let answers = batch(tree, &names, by)?;
    if oids.len() != here.len() || answers.len() != names.len() {
        return Err(holds_work(tree));
    }
    // Each file: its entry here, and the commits with its bytes, whose mode is still to be read.
    let mut open = Vec::new();
    for (((n, mode), oid), answers) in here.iter().zip(oids).zip(answers.chunks(landed.len())) {
        let fits: Vec<usize> = (answers.iter().enumerate())
            .filter(|(_, a)| a.split(' ').next() == Some(oid))
            .map(|(at, _)| at)
            .take(MODES)
            .collect();
        if !fits.is_empty() {
            open.push((*n, format!("{mode} {oid}"), fits));
        }
    }
    if open.is_empty() {
        return Ok(got);
    }
    let of: Vec<&str> = open.iter().map(|(n, ..)| paths[*n]).collect();
    let (index, head) = (entries(tree, "", &of, by)?, entries(tree, "HEAD", &of, by)?);
    for turn in 0..MODES {
        let mut by_commit: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (k, (n, _, fits)) in open.iter().enumerate() {
            if let Some(at) = fits.get(turn).filter(|_| got[*n].is_none()) {
                by_commit.entry(*at).or_default().push(k);
            }
        }
        for (at, files) in by_commit {
            let of: Vec<&str> = files.iter().map(|k| paths[open[*k].0]).collect();
            let there = entries(tree, &landed[at], &of, by)?;
            for k in files {
                let (n, entry_here, _) = &open[k];
                if there.get(paths[*n]) == Some(entry_here) {
                    got[*n] = Some(landed[at].clone());
                }
            }
        }
    }
    for (n, entry_here, _) in &open {
        let staged = index.get(paths[*n]);
        if staged != head.get(paths[*n]) && staged != Some(entry_here) {
            got[*n] = None;
        }
    }
    Ok(got)
}

/// Those of `paths` that `at` has, as a file or as anything else, by its own list: a submodule's
/// commit, or a file a partial clone did not fetch, is there and not in this repository.
fn there(tree: &Path, at: &str, paths: &[String], by: By) -> Result<Vec<String>, String> {
    let names: Vec<&str> = paths.iter().map(String::as_str).collect();
    let has = entries(tree, at, &names, by)?;
    Ok((paths.iter())
        .filter(|p| has.contains_key(*p))
        .cloned()
        .collect())
}

/// The status of `tree` as deleted files, untracked ignored directories and files `landed` holds;
/// anything else is work, and named.
fn listing(tree: &Path, landed: &[String], by: By) -> Result<Listing, String> {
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
        } else if by == By::Nobody && code == "D  " {
            got.unstaged.push(path.to_string());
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
        } else if matches!(code, " M " | "M  " | "MM " | "?? ")
            || (by == By::Nobody && code == "A  ")
        {
            changed.push((path.to_string(), code == "?? "));
        } else {
            work.push(path.to_string());
        }
    }
    let paths: Vec<&str> = changed.iter().map(|(p, _)| p.as_str()).collect();
    let mut same = on_the_remote(tree, &paths, landed, by)?;
    let mut in_folder = vec![false; changed.len()];
    let mut taken = vec![false; changed.len()];
    for (folder, files) in folders {
        in_folder[files.clone()].fill(true);
        match !files.is_empty() && same[files.clone()].iter().all(Option::is_some) {
            true => taken[files].fill(true),
            false if by == By::Nobody => work.push(folder),
            false => got.built.push(folder),
        }
    }
    for (n, (path, untracked)) in changed.into_iter().enumerate() {
        match same[n].take() {
            Some(held) if taken[n] || !in_folder[n] => got.merged.push(Merged {
                path,
                untracked,
                held,
            }),
            _ if !in_folder[n] => work.push(path),
            _ => {}
        }
    }
    if let (By::Nobody, Some(newest)) = (by, landed.first()) {
        let gone = [&got.deleted[..], &got.unstaged[..]].concat();
        work.extend(there(tree, newest, &gone, by)?);
        // Put back after its deletion was staged, it is a file again.
        work.extend(
            (got.unstaged.iter())
                .filter(|p| tree.join(p).symlink_metadata().is_ok())
                .cloned(),
        );
    }
    if !work.is_empty() {
        return Err(match by {
            By::GiveUp => differs(tree, &work),
            By::Nobody => not_on_default(tree, &work),
        });
    }
    if by == By::Nobody {
        ignored_there_too(tree, &got)?;
    }
    if !got.built.is_empty() {
        ignored_at_head(tree, &got.built)?;
    }
    got.merged.sort();
    Ok(got)
}

/// The refusal that names what keeps `tree`.
fn differs(tree: &Path, work: &[String]) -> String {
    format!(
        "{}: {} differ from HEAD and from what is merged",
        holds_work(tree),
        named(work)
    )
}

/// What the refusal of a tree nobody spoke for says after the tree's name.
const DIFFERS: &str = " holds what the default branch does not: ";

fn not_on_default(tree: &Path, work: &[String]) -> String {
    format!("{}{DIFFERS}{}", tree.display(), named(work))
}

/// The files that keep a tree from being the default branch's, out of a refusal of
/// [`prove_default`]. `None`: something else keeps it. One line, whatever a file is called.
pub(crate) fn what_differs(why: &str) -> Option<String> {
    let (_, files) = why.split_once(DIFFERS)?;
    Some(files.replace(char::is_control, "?"))
}

/// The first [`NAMED`] of `work`, and how many more.
fn named(work: &[String]) -> String {
    let named: Vec<&str> = work.iter().take(NAMED).map(String::as_str).collect();
    let more = match work.len().saturating_sub(NAMED) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!("{}{more}", named.join(", "))
}

/// `Ok` when nothing `tree` ignores now shows once its `.gitignore` files are `HEAD`'s again: a
/// folder only the default branch's rules ignore is on no remote, and no status names it here.
fn ignored_there_too(tree: &Path, got: &Listing) -> Result<(), String> {
    let changed = (got.merged.iter().map(|m| &m.path)).chain(&got.deleted);
    let mut changed = changed.chain(&got.unstaged);
    if !changed.any(|p| Path::new(p).file_name().is_some_and(|n| n == ".gitignore")) {
        return Ok(());
    }
    let list = [
        "ls-files",
        "-z",
        "-o",
        "-i",
        "--exclude-standard",
        "--directory",
    ];
    let list = String::from_utf8(git(tree, &list, b"")?).map_err(|_| holds_work(tree))?;
    let ignored: Vec<String> = (list.split('\0').filter(|p| !p.is_empty()))
        .map(str::to_string)
        .collect();
    let shows = shows_at_head(tree, &ignored)?;
    match shows.is_empty() {
        true => Ok(()),
        false => Err(not_on_default(tree, &shows)),
    }
}

/// What [`listing`] finds.
#[derive(Default, PartialEq)]
struct Listing {
    deleted: Vec<String>,
    built: Vec<String>,
    merged: Vec<Merged>,
    unstaged: Vec<String>,
}

/// `Ok` when every one of `dirs` is ignored by the `.gitignore` files `HEAD` holds.
fn ignored_at_head(tree: &Path, dirs: &[String]) -> Result<(), String> {
    match shows_at_head(tree, dirs)?.first() {
        None => Ok(()),
        Some(dir) => Err(differs(tree, std::slice::from_ref(dir))),
    }
}

/// Those of `paths` (a folder with its final `/`) that the `.gitignore` files `HEAD` holds do not
/// ignore, whatever the work tree has of them: they are laid out in an empty directory and asked
/// there, all of `paths` in one git.
fn shows_at_head(tree: &Path, paths: &[String]) -> Result<Vec<String>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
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
    for path in paths {
        if !inside(path) {
            return Err(holds_work(tree));
        }
        let at = rules.path().join(path);
        // A rule such as `build/` holds for a folder alone.
        let dir = match path.ends_with('/') {
            true => Some(at.as_path()),
            false => at.parent(),
        };
        std::fs::create_dir_all(dir.unwrap_or(rules.path())).map_err(io)?;
        if !path.ends_with('/') && at.symlink_metadata().is_err() {
            std::fs::write(&at, "").map_err(io)?;
        }
    }
    let args = [&git_dir, &work_tree, "check-ignore", "--no-index"];
    let args = [&args[..], &["-z", "--stdin"]].concat();
    let mut input = paths.join("\0");
    input.push('\0');
    let out = answer(crate::git::untrusted(rules.path(), &args), input.as_bytes())?;
    // 1: it ignores none of them.
    if !matches!(out.status.code(), Some(0 | 1)) {
        return Err(failed(&args, &out));
    }
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    let ignored: BTreeSet<&str> = out.split('\0').collect();
    Ok(paths
        .iter()
        .filter(|p| !ignored.contains(p.as_str()))
        .cloned()
        .collect())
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
fn here(tree: &Path, shas: Vec<String>, by: By) -> Result<Vec<String>, String> {
    if shas.is_empty() {
        return Ok(shas);
    }
    let names: Vec<String> = shas.iter().map(|s| format!("{s}^{{commit}}")).collect();
    let answers = batch(tree, &names, by)?;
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
    prove_by(tree, now, landed, saved, By::GiveUp)
}

/// How many commits of the default branch are looked through for a file: one that only an older
/// one holds keeps its tree.
const BACK: usize = 200;

/// The default branch of `origin` and, newest first, its own commits (first parents) that the
/// tree's `HEAD` does not have, [`BACK`] together. Read anew each time: after a forced rewrite the
/// commits that are no longer in the branch are not in it.
fn default_since_base(tree: &Path) -> Result<Vec<String>, String> {
    let newest = default_branch(tree)
        .ok_or_else(|| format!("{}: no default branch of a remote", tree.display()))?;
    let most = format!("--max-count={BACK}");
    // A replace ref must not make up the branch.
    let args = ["--no-replace-objects", "rev-list", "--first-parent", &most];
    let list = text(tree, &[&args[..], &[&newest, "--not", "HEAD"]].concat())?;
    let older = (list.lines()).filter(|sha| *sha != newest);
    Ok([newest.as_str()]
        .into_iter()
        .chain(older)
        .map(str::to_string)
        .collect())
}

/// [`prove`] for a tree nobody spoke for (#3100): all it holds is on the default branch of the
/// remote, as last fetched, so neither a card nor a yes is needed. `saved` as in [`prove_saved`].
pub(crate) fn prove_default(
    tree: &Path,
    now: SystemTime,
    saved: &dyn Fn(&str) -> Option<bool>,
) -> Result<Proof, String> {
    let landed = default_since_base(tree)?;
    prove_by(tree, now, &landed, saved, By::Nobody)
}

fn prove_by(
    tree: &Path,
    now: SystemTime,
    landed: &[String],
    saved: &dyn Fn(&str) -> Option<bool>,
    by: By,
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
    let landed = here(tree, landed.to_vec(), by)?;
    let Listing {
        deleted,
        built,
        merged,
        unstaged,
    } = listing(tree, &landed, by)?;
    let proof = Proof {
        tip,
        deleted,
        built,
        merged,
        unstaged,
        landed,
        by,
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

/// What a [`clear`] nobody asked for put back in a tree, in the tree's own git dir, so it goes
/// with the tree: while it is there, the removal that came after did not take the tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PutBack {
    /// The last commit of the tree: each file is again as this has it.
    pub tip: String,
    /// Each changed or new file, and the commit of the default branch that holds it as it was.
    pub files: BTreeMap<String, String>,
    /// The files that were deleted: the default branch has none of them.
    #[serde(default)]
    pub deleted: Vec<String>,
}

const PUT_BACK: &str = "agent-fleet-put-back.json";

impl PutBack {
    fn of(proof: &Proof) -> Self {
        let files = proof.merged.iter();
        Self {
            tip: proof.tip.clone(),
            files: files.map(|m| (m.path.clone(), m.held.clone())).collect(),
            deleted: [&proof.deleted[..], &proof.unstaged[..]].concat(),
        }
    }

    /// Written whole or not at all.
    fn write(&self, gitdir: &Path) -> Result<(), String> {
        let io = |e: std::io::Error| format!("the record of what is put back: {e}");
        let mut new = tempfile::NamedTempFile::new_in(gitdir).map_err(io)?;
        let text = serde_json::to_vec_pretty(self).map_err(|e| io(e.into()))?;
        new.write_all(&text).map_err(io)?;
        new.as_file().sync_all().map_err(io)?;
        new.persist(gitdir.join(PUT_BACK))
            .map_err(|e| io(e.error))?;
        Ok(())
    }

    /// What was put back in the tree at `path`, if anything was. An unreadable record says so.
    pub(crate) fn said(path: &str) -> Option<String> {
        let file = crate::scan::worktree_gitdir(path)?.join(PUT_BACK);
        let text = match std::fs::read_to_string(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            read => read.map_err(|e| e.to_string()),
        };
        let record = text.and_then(|t| serde_json::from_str::<Self>(&t).map_err(|e| e.to_string()));
        let record = match record {
            Ok(record) => record,
            Err(e) => return Some(format!("{} cannot be read: {e}", file.display())),
        };
        let files = (record.files.iter()).map(|(f, at)| format!("{f} (in {})", short(at)));
        let gone = (record.deleted.iter()).map(|f| format!("{f} (was deleted)"));
        let all: Vec<String> = files.chain(gone).collect();
        Some(format!(
            "its cleanup put it back to its last commit {} and could not remove it then: {}; {} \
             names all",
            short(&record.tip),
            named(&all).replace(char::is_control, "?"),
            file.display()
        ))
    }
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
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
    let now = listing(tree, &proof.landed, proof.by)?;
    if text(tree, &["rev-parse", "HEAD"])? != proof.tip
        || now.deleted != proof.deleted
        || now.built != proof.built
        || now.merged != proof.merged
        || now.unstaged != proof.unstaged
        // Rewritten or moved on since: the next pass proves it on the branch as it is then.
        || (proof.by == By::Nobody && default_branch(tree).as_ref() != proof.landed.first())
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
    if on_the_remote(tree, &merged, &proof.landed, proof.by)?.contains(&None) {
        return Err(changed());
    }
    if proof.by == By::Nobody {
        PutBack::of(proof).write(&gitdir)?;
    }
    let tracked: Vec<&str> = proof
        .merged
        .iter()
        .filter(|m| !m.untracked)
        .map(|m| m.path.as_str())
        .chain(proof.unstaged.iter().map(String::as_str))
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
    let left = listing(tree, &[], By::GiveUp)?;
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
    if listing(tree, &[], By::GiveUp)? != Listing::default() {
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

    /// [`merged_tree`], where nobody spoke for the tree: its commits are `main`'s own.
    fn landed(tree: &Path) -> Result<Proof, String> {
        prove_default(tree, SystemTime::now(), &|_| Some(false))
    }

    /// Commits all of `co` and makes it the default branch of its remote.
    pub(crate) fn publish(co: &Path) {
        git_at(co, ago(7200), &["add", "-A"]);
        git_at(
            co,
            ago(7200),
            &["commit", "-q", "--allow-empty", "-m", "more"],
        );
        let to = ["update-ref", "refs/remotes/origin/main", "HEAD"];
        git_at(co, ago(7200), &to);
    }

    fn write(at: &Path, file: &str, text: &str) {
        std::fs::create_dir_all(at.join(file).parent().unwrap()).unwrap();
        std::fs::write(at.join(file), text).unwrap();
    }

    /// #3100: what a tree nobody spoke for may hold, each beside two files the branch has.
    #[test]
    fn a_tree_that_holds_only_what_the_default_branch_has_is_put_back() {
        type Make = fn(&Path, &Path);
        let cases: [(&str, Make); 5] = [
            ("as it is", |_, _| ()),
            ("a staged change and a staged new file", |_, t| {
                git_at(t, ago(0), &["add", "-A"]);
            }),
            ("a deleted file the branch lacks too", |co, t| {
                std::fs::remove_file(co.join("app/b")).unwrap();
                publish(co);
                std::fs::remove_file(t.join("app/b")).unwrap();
            }),
            ("the same, staged", |co, t| {
                std::fs::remove_file(co.join("app/b")).unwrap();
                publish(co);
                git_at(t, ago(0), &["rm", "-q", "app/b"]);
            }),
            ("the branch moved on since", |co, _| {
                write(co, "src/a", "later\n");
                publish(co);
            }),
        ];
        for (what, make) in cases {
            let (d, tree, _) = merged_tree();
            make(&d.path().canonicalize().unwrap().join("co"), &tree);
            let before = status(&tree);
            let proof = landed(&tree).unwrap_or_else(|why| panic!("{what}: {why}"));
            assert_eq!(status(&tree), before, "{what}: a proof writes nothing");
            clear(&tree, &proof).unwrap();
            assert_eq!(status(&tree), "", "{what}");
            assert_eq!(std::fs::read_to_string(tree.join("src/a")).unwrap(), "x\n");
            assert!(tree.join("app/b").exists() && !tree.join("new/deep/f").exists());
            let older = usize::from(what == "the branch moved on since");
            let said = format!("{older} of them only in an earlier commit");
            assert!(proof.said().contains(&said), "{what}: {}", proof.said());
        }
    }

    #[test]
    fn a_tree_nobody_spoke_for_stays_for_one_thing_the_default_branch_lacks() {
        type Make = fn(&Path, &Path);
        let cases: [(&str, Make); 12] = [
            ("app/b", |_, t| write(t, "app/b", "mine\n")),
            ("notes.md", |_, t| write(t, "notes.md", "mine\n")),
            ("new/", |_, t| write(t, "new/mine", "mine\n")),
            // Staged, and then another version on disk.
            ("new/deep/f", |_, t| {
                write(t, "new/deep/f", "staged\n");
                git_at(t, ago(0), &["add", "-A"]);
                write(t, "new/deep/f", "x\n");
            }),
            ("src/a", |_, t| {
                let exec = std::os::unix::fs::PermissionsExt::from_mode(0o755);
                std::fs::set_permissions(t.join("src/a"), exec).unwrap();
            }),
            // The branch still has it: deleting it is a change of its own.
            ("app/b", |_, t| {
                std::fs::remove_file(t.join("app/b")).unwrap()
            }),
            ("app/b", |_, t| git_at(t, ago(0), &["rm", "-q", "app/b"])),
            ("app/", |_, t| {
                git_at(t, ago(0), &["rm", "-q", "--cached", "app/b"]);
            }),
            // A link is not read, also where the branch has the very same one.
            ("link", |co, t| {
                for at in [co, t] {
                    std::os::unix::fs::symlink("src/a", at.join("link")).unwrap();
                }
                publish(co);
            }),
            // Only a branch that was merged has it: no commit of the default branch itself.
            ("src/a", |co, t| {
                git_at(co, ago(7200), &["checkout", "-q", "-b", "side"]);
                write(co, "src/a", "side\n");
                git_at(co, ago(7200), &["commit", "-q", "-am", "side"]);
                write(co, "src/a", "merged\n");
                git_at(co, ago(7200), &["commit", "-q", "-am", "back"]);
                git_at(co, ago(7200), &["checkout", "-q", "main"]);
                git_at(
                    co,
                    ago(7200),
                    &["merge", "-q", "--no-ff", "-m", "m", "side"],
                );
                publish(co);
                write(t, "src/a", "side\n");
            }),
            // Build output is the cleanup's only under rules that `HEAD` has.
            ("target/", |_, t| {
                std::fs::remove_file(t.join(".gitignore")).unwrap();
                write(t, "target/debug/bin", "x\n");
            }),
            // The branch's rules ignore `notes/`, `HEAD`'s do not: no status names it here, and
            // putting `.gitignore` back would bring it up.
            ("notes/", |co, t| {
                let rules = "node_modules/\ntarget/\n.expo/\ngen/\n.env\nnotes/\n";
                for at in [co, t] {
                    write(at, ".gitignore", rules);
                }
                publish(co);
                write(t, "notes/mine.md", "mine\n");
            }),
        ];
        for (n, (name, make)) in cases.into_iter().enumerate() {
            let (d, tree, _) = merged_tree();
            assert!(landed(&tree).is_ok(), "{n}: before");
            make(&d.path().canonicalize().unwrap().join("co"), &tree);
            let why = landed(&tree).unwrap_err();
            let named = what_differs(&why).unwrap_or_else(|| panic!("{n}: {why}"));
            assert!(named.starts_with(name), "{n}, {name}: {why}");
        }
    }

    /// New rules that ignore only what `HEAD`'s do keep nothing.
    #[test]
    fn what_both_rules_ignore_keeps_no_tree_nobody_spoke_for() {
        let (d, tree, _) = merged_tree();
        let co = d.path().canonicalize().unwrap().join("co");
        for at in [&co, &tree] {
            write(at, ".gitignore", "node_modules/\ntarget/\n.env\nnotes/\n");
        }
        publish(&co);
        write(&tree, "target/debug/bin", "x\n");
        write(&tree, ".env", "K=1\n");
        let proof = landed(&tree).unwrap();
        clear(&tree, &proof).unwrap();
        assert_eq!(status(&tree), "");
    }

    #[test]
    fn a_submodule_that_differs_keeps_a_tree_nobody_spoke_for() {
        let (_d, co, tree) = tree_at("t", ago(7200));
        let sub = co.join("sub");
        std::fs::create_dir(&sub).unwrap();
        git_at(&sub, ago(7200), &["init", "-q"]);
        git_at(
            &sub,
            ago(7200),
            &["commit", "-q", "--allow-empty", "-m", "s"],
        );
        publish(&co);
        let at = tree.to_str().unwrap();
        git_at(
            &co,
            ago(7200),
            &["clone", "-q", "sub", &format!("{at}/sub")],
        );
        let why = landed(&tree).unwrap_err();
        assert!(why.contains("sub"), "{why}");
    }

    /// A submodule whose folder was deleted, which the branch still has: its commit is in no
    /// repository of this one.
    #[test]
    fn a_deleted_submodule_the_branch_has_keeps_a_tree_nobody_spoke_for() {
        let (_d, co, tree) = tree_at("t", ago(7200));
        let sub = co.join("sub");
        std::fs::create_dir(&sub).unwrap();
        git_at(&sub, ago(7200), &["init", "-q"]);
        let empty = ["commit", "-q", "--allow-empty", "-m", "s"];
        git_at(&sub, ago(7200), &empty);
        publish(&co);
        git_at(&tree, ago(7200), &["checkout", "-q", "origin/main"]);
        assert!(landed(&tree).unwrap().clean(), "before");
        std::fs::remove_dir(tree.join("sub")).unwrap();
        let why = landed(&tree).unwrap_err();
        assert_eq!(what_differs(&why).as_deref(), Some("sub"), "{why}");
    }

    /// A deleted file whose newer version on the branch a partial clone did not fetch.
    #[test]
    fn a_deleted_file_the_branch_has_in_a_version_that_is_not_here_keeps_the_tree() {
        let (d, co, tree) = tree_at("t", ago(7200));
        write(&co, "app/b", "newer\n");
        publish(&co);
        let root = d.path().canonicalize().unwrap();
        git_at(&root, ago(0), &["clone", "-q", "--bare", "co", "far.git"]);
        let far = root.join("far.git");
        let filter = ["config", "uploadpack.allowFilter", "true"];
        git_at(&far, ago(0), &filter);
        let from = format!("file://{}", far.display());
        let partial = [
            "clone",
            "-q",
            "--no-local",
            "--no-checkout",
            "--filter=blob:none",
            from.as_str(),
            "part",
        ];
        git_at(&root, ago(0), &partial);
        let (part, old) = (root.join("part"), root.join("old"));
        let base = text(&tree, &["rev-parse", "HEAD"]).unwrap();
        let add = ["worktree", "add", "-q", "--detach", "../old", base.as_str()];
        git_at(&part, ago(7200), &add);
        assert!(landed(&old).unwrap().clean(), "before");
        std::fs::remove_file(old.join("app/b")).unwrap();
        let newer = ["cat-file", "-e", "origin/main:app/b"];
        assert!(
            here_only(&old, &newer, b"", By::Nobody).is_err(),
            "not here"
        );
        let why = landed(&old).unwrap_err();
        assert_eq!(what_differs(&why).as_deref(), Some("app/b"), "{why}");
    }

    /// The commits are read from the branch as it is now: a rewritten one takes them back, and a
    /// removal proven before that stops.
    #[test]
    fn a_rewritten_default_branch_proves_nothing_of_what_it_had() {
        let (d, tree, _) = merged_tree();
        let co = d.path().canonicalize().unwrap().join("co");
        let proof = landed(&tree).unwrap();
        let back = ["update-ref", "refs/remotes/origin/main", "HEAD~1"];
        git_at(&co, ago(7200), &back);
        assert!(landed(&tree).is_err());
        let stopped = clear(&tree, &proof).unwrap_err();
        assert!(stopped.did.is_none(), "{stopped:?}");
        assert!(tree.join("new/deep/f").exists());
        assert_eq!(PutBack::said(tree.to_str().unwrap()), None);
    }

    /// Past [`BACK`] commits a file counts as unknown.
    #[test]
    fn only_so_many_commits_of_the_default_branch_are_looked_through() {
        let (d, tree, _) = merged_tree();
        let co = d.path().canonicalize().unwrap().join("co");
        write(&co, "src/a", "later\n");
        publish(&co);
        // Dated after the others: git stops its walk early over commits that are older.
        let at = ago(3600);
        let more = |n: usize| {
            let mut stream = String::new();
            for _ in 0..n {
                stream += "commit refs/remotes/origin/main\n";
                stream += &format!("committer t <t@example.com> {at} +0000\ndata 1\nm\n");
                if stream.matches("from ").count() == 0 {
                    stream += "from refs/remotes/origin/main^0\n";
                }
                stream += "\n";
            }
            git(&co, &["fast-import", "--quiet"], stream.as_bytes()).unwrap();
        };
        // The commit with the file is the second: `BACK - 2` more put it on the last place.
        more(BACK - 2);
        assert!(landed(&tree).is_ok(), "{:?}", landed(&tree));
        more(1);
        assert!(landed(&tree).is_err());
    }

    #[test]
    fn what_is_put_back_is_on_record_before_anything_is_written_or_nothing_is() {
        let (_d, tree, _) = merged_tree();
        let path = tree.to_str().unwrap();
        let proof = landed(&tree).unwrap();
        let record = crate::scan::worktree_gitdir(path).unwrap().join(PUT_BACK);
        // No file can take the place of a folder.
        std::fs::create_dir_all(record.join("x")).unwrap();
        let stopped = clear(&tree, &proof).unwrap_err();
        assert!(stopped.did.is_none(), "{stopped:?}");
        assert!(tree.join("new/deep/f").exists());
        std::fs::remove_dir_all(&record).unwrap();
        clear(&tree, &proof).unwrap();
        let said = PutBack::said(path).unwrap();
        let held = short(&proof.landed[0]);
        for part in [
            &format!("src/a (in {held})"),
            "new/deep/f",
            short(&proof.tip),
        ] {
            assert!(said.contains(part), "{said}");
        }
        // A give-up is somebody's word, and answers it: no record.
        let (_d, tree, landed) = merged_tree();
        let proof = prove_landed(&tree, SystemTime::now(), &landed).unwrap();
        clear(&tree, &proof).unwrap();
        assert_eq!(PutBack::said(tree.to_str().unwrap()), None);
    }

    /// The files of `tree` are `n` changed ones that `main` has.
    pub(crate) fn many(co: &Path, tree: &Path, n: usize) {
        for at in [co, tree] {
            for k in 0..n {
                write(at, &format!("many/{k}"), &format!("{k}\n"));
            }
        }
        publish(co);
    }

    #[test]
    fn the_gits_of_a_proof_do_not_grow_with_the_files() {
        let gits = |n: usize| {
            let (_d, co, tree) = tree_at("t", ago(7200));
            many(&co, &tree, n);
            let before = GITS.with(|c| c.get());
            assert_eq!(landed(&tree).unwrap().merged.len(), n);
            GITS.with(|c| c.get()) - before
        };
        assert_eq!(gits(2), gits(PATHS - 1));
    }
}
