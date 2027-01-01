//! The git worktrees on this machine: discovery (`git worktree list`, herdr's worktree dir, linked
//! trees under a root), the fleet's spawn mark, and each tree's state for `worktree.state`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::real;
use crate::event::{MAX_FILES, WorktreeState};

/// git's answer: what it said, `None` for its "no such thing" (exit 1), `Err` for no answer.
async fn ask(dir: &str, args: &[&str]) -> Result<Option<String>, NoAnswer> {
    #[cfg(test)]
    if tests::failing(args) {
        return Err(NoAnswer);
    }
    let out = crate::git::command_async(Path::new(dir), args)
        .output()
        .await
        .map_err(|_| NoAnswer)?;
    match out.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned())),
        Some(1) => Ok(None),
        _ => Err(NoAnswer),
    }
}

/// A git call that failed: nothing about the tree may be concluded from it.
struct NoAnswer;

/// What git said, where "no such thing" is no answer either.
async fn answer(dir: &str, args: &[&str]) -> Result<String, NoAnswer> {
    ask(dir, args).await?.ok_or(NoAnswer)
}

async fn git(dir: &str, args: &[&str]) -> Option<String> {
    answer(dir, args).await.ok()
}

/// The main checkout of the repository `dir` is in.
pub async fn repo_of(dir: &str) -> Option<String> {
    let common = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    let common = Path::new(common.trim());
    match common.file_name()?.to_str()? {
        ".git" => Some(common.parent()?.to_str()?.to_string()),
        _ => None, // a bare repository has no main checkout to look at
    }
}

/// `git worktree list --porcelain` → (path, head, branch) of each worktree still on disk.
pub fn parse_worktrees(s: &str) -> Vec<(String, String, Option<String>)> {
    let mut out = Vec::new();
    for block in s.split("\n\n") {
        let (mut path, mut head, mut branch, mut skip) = (None, None, None, false);
        for line in block.lines() {
            match line.split_once(' ').unwrap_or((line, "")) {
                ("worktree", p) => path = Some(p.to_string()),
                ("HEAD", h) => head = Some(h.to_string()),
                ("branch", b) => {
                    branch = Some(b.trim_start_matches("refs/heads/").to_string());
                }
                ("bare", _) | ("prunable", _) => skip = true,
                _ => {}
            }
        }
        if let (Some(path), Some(head), false) = (path, head, skip) {
            out.push((path, head, branch));
        }
    }
    out
}

/// File names in `git status --porcelain` output (the new name of a rename).
pub fn parse_status(s: &str) -> Vec<String> {
    s.lines()
        .filter_map(|l| l.get(3..))
        .map(|f| {
            f.rsplit(" -> ")
                .next()
                .unwrap_or(f)
                .trim_matches('"')
                .to_string()
        })
        .collect()
}

/// The config file herdr reads: `HERDR_CONFIG_PATH`, else `herdr/config.toml` in the user's
/// config folder.
pub fn herdr_config() -> Option<PathBuf> {
    match std::env::var_os("HERDR_CONFIG_PATH") {
        Some(file) => Some(PathBuf::from(file)),
        None => Some(herdr_config_in(&crate::tmpdir::home()?)),
    }
}

fn herdr_config_in(home: &Path) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map_or_else(|| home.join(".config"), PathBuf::from)
        .join("herdr/config.toml")
}

/// herdr's worktree directory: `[worktrees] directory` in its config, else `~/.herdr/worktrees`.
pub fn herdr_worktrees() -> Option<PathBuf> {
    let home = crate::tmpdir::home()?;
    let config = std::fs::read_to_string(herdr_config_in(&home)).unwrap_or_default();
    Some(herdr_dir(&config, &home))
}

/// The linked worktrees under herdr's worktree directory: a tree straight in it (`<root>/<tree>`)
/// or one inside a repo directory (`<root>/<repo>/<tree>`), recognised by the `.git` pointer file
/// a linked worktree carries. A main checkout's `.git` directory does not count. The scan is two
/// levels deep at most, never a recursive walk.
pub fn linked_worktrees_under(root: &Path) -> Vec<String> {
    let mut found = BTreeSet::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        if path.join(".git").is_file() {
            found.insert(path);
            continue;
        }
        for nested in std::fs::read_dir(&path).into_iter().flatten().flatten() {
            if !nested.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let path = nested.path();
            if path.join(".git").is_file() {
                found.insert(path);
            }
        }
    }
    found
        .into_iter()
        .map(|p| real(&p.to_string_lossy()))
        .collect()
}

/// The file a spawn leaves in the worktree's git admin dir — `…/.git/worktrees/<name>/agent-fleet`.
/// It is the durable proof the fleet made the tree: it survives the spawn record's 24 h
/// pruning and a manual `rm -rf` of the tree itself, `git status` never sees it, and no
/// worktree anyone else made can have one.
pub const SPAWN_MARK: &str = "agent-fleet";

/// The file beside the mark, a [`Birth`] (`born` writes it).
pub(crate) const BIRTH: &str = "agent-fleet-birth";

#[derive(Debug, Serialize, Deserialize)]
pub struct Birth {
    pub path: String,
    pub agent: String,
    /// The harness session that made it, to find its transcript.
    #[serde(default)]
    pub session: Option<String>,
    /// The task the agent was spawned for, as `owner/repo#issue`.
    #[serde(default)]
    pub task: Option<String>,
    pub at: DateTime<Utc>,
    /// The shell command that made it; `None` for the tree a spawn made.
    #[serde(default)]
    pub command: Option<String>,
}

/// The birth record in the git admin dir `gitdir` of a worktree, which may be gone itself.
pub(crate) fn birth(gitdir: &Path) -> Option<Birth> {
    serde_json::from_slice(&std::fs::read(gitdir.join(BIRTH)).ok()?).ok()
}

/// The git admin dir of the worktree at `path` (`<wt>/.git` is a `gitdir:` pointer file in a
/// linked worktree); `None` when the tree is gone or not a worktree.
pub fn worktree_gitdir(path: &str) -> Option<PathBuf> {
    let dot = std::fs::read_to_string(Path::new(path).join(".git")).ok()?;
    let gitdir = PathBuf::from(dot.trim().strip_prefix("gitdir:")?.trim());
    Some(if gitdir.is_absolute() {
        gitdir
    } else {
        Path::new(path).join(gitdir)
    })
}

/// Whether a spawn left its marker on this worktree: read the on-disk `.git` pointer when the
/// tree exists; for a deleted tree guess the admin dir from its main checkout `repo` and
/// basename — the marker outlives `rm -rf` of the tree, `git worktree remove` takes it away.
/// The guessed admin dir must prove it is that tree's — its `gitdir` file still names the
/// tree's `.git` — or a stray marker file would mark any tree with a colliding basename.
pub fn fleet_marked(path: &str, repo: Option<&str>) -> bool {
    if let Some(gd) = worktree_gitdir(path)
        && gd.join(SPAWN_MARK).is_file()
    {
        return true;
    }
    let Some(repo) = repo else { return false };
    let gd = Path::new(repo)
        .join(".git/worktrees")
        .join(Path::new(path).file_name().unwrap_or_default());
    let back = gd.join("gitdir");
    gd.join(SPAWN_MARK).is_file()
        && std::fs::read_to_string(back)
            .is_ok_and(|s| s.trim() == Path::new(path).join(".git").to_string_lossy())
}

/// The agent name a spawn's marker carries on this worktree's admin dir, if the tree is on
/// disk and marked. A fresh spawn writes it before `spawn.result` exists — the marker names
/// an in-flight spawn's agent where the record cannot name the tree yet.
pub fn marked_agent(path: &str) -> Option<String> {
    std::fs::read_to_string(worktree_gitdir(path)?.join(SPAWN_MARK))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn herdr_dir(config: &str, home: &Path) -> PathBuf {
    let dir = config
        .parse::<toml::Table>()
        .ok()
        .and_then(|t| Some(t.get("worktrees")?.get("directory")?.as_str()?.to_string()))
        .unwrap_or_else(|| "~/.herdr/worktrees".into());
    match dir.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(dir),
    }
}

/// Of `known`, the trees of one repo that are gone. When the repo answered (`found`): the ones
/// it no longer lists. When it did not: only the ones with surely no `.git` left (removed or
/// emptied), so a repo that never answers cannot keep a dead tree. A stat error is no proof: a
/// transient git or mount failure is not `rm -rf`.
pub fn gone_trees<'a>(
    known: impl IntoIterator<Item = &'a str>,
    found: Option<&[&str]>,
) -> Vec<String> {
    known
        .into_iter()
        .filter(|k| match found {
            Some(f) => !f.contains(k),
            None => matches!(Path::new(k).join(".git").try_exists(), Ok(false)),
        })
        .map(str::to_string)
        .collect()
}

/// What a branch changed and its base does not hold: of the files it changed since they parted
/// (`diff --name-only base...HEAD`), those that still differ (`diff --name-only base HEAD`).
/// None for a branch merged, or squashed, into the base.
pub(crate) fn own_changes<'a>(changed: &'a str, differs: &'a str) -> impl Iterator<Item = &'a str> {
    let differs: BTreeSet<&str> = differs.lines().collect();
    changed.lines().filter(move |f| differs.contains(f))
}

/// The ref the work in `tree` is measured against: origin's default branch, else `origin/main`,
/// else, in a repository with neither, the branch its main checkout `repo` is on. `None`: the main
/// checkout is on no branch, so nothing can be told to be in it.
async fn base_of(repo: &str, tree: &str) -> Result<Option<String>, NoAnswer> {
    let default = ask(tree, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]).await?;
    let main = "refs/remotes/origin/main".to_string();
    for base in default
        .map(|b| b.trim().to_string())
        .into_iter()
        .chain([main])
    {
        if ask(tree, &["rev-parse", "-q", "--verify", &base])
            .await?
            .is_some()
        {
            return Ok(Some(base));
        }
    }
    let Some(own) = ask(repo, &["symbolic-ref", "-q", "HEAD"]).await? else {
        return Ok(None);
    };
    // A main checkout with no commit yet holds nothing a tree could be in.
    let own = own.trim();
    let born = ask(tree, &["rev-parse", "-q", "--verify", own]).await?;
    Ok(born.map(|_| own.to_string()))
}

/// One listed tree's state; `None` for a tree with no commit yet, of which there is none to tell.
async fn state_of(
    host: &str,
    repo: &str,
    herdr: Option<&Path>,
    (path, head, branch): (String, String, Option<String>),
) -> Result<Option<WorktreeState>, NoAnswer> {
    // Asked first: `git log` calls a tree with no commit a failure.
    if ask(&path, &["rev-parse", "-q", "--verify", "HEAD"])
        .await?
        .is_none()
    {
        return Ok(None);
    }
    let last = answer(&path, &["log", "-1", "--format=%cI"]).await?;
    let last_commit = DateTime::parse_from_rfc3339(last.trim()).map_err(|_| NoAnswer)?;
    let dirty = parse_status(&answer(&path, &["status", "--porcelain"]).await?);
    let ahead = ["rev-list", "--count", "HEAD", "--not", "--remotes"];
    let unpushed = answer(&path, &ahead).await?;
    let unpushed = unpushed.trim().parse().map_err(|_| NoAnswer)?;
    let base = base_of(repo, &path).await?;
    // A failure here only counts a submodule pointer as work.
    let gitmodules = ["config", "--file", ".gitmodules", "--get-regexp", "path"];
    let submodules: Vec<String> = git(&path, &gitmodules)
        .await
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1).map(str::to_string))
        .collect();
    // Of what the branch changed, only what still differs from the base is its own work: a merged
    // or squashed branch differs in nothing it changed. A submodule pointer moves on most
    // branches; it is shared plumbing, not overlapping work.
    let mut own = BTreeSet::new();
    // Nothing is in a base that cannot be told, or that shares no commit with it.
    let mut shares = false;
    if let Some(base) = &base {
        shares = ask(&path, &["merge-base", base, "HEAD"]).await?.is_some();
        let (changed, differs) = if shares {
            let since = format!("{base}...HEAD");
            let changed = answer(&path, &["diff", "--name-only", &since]).await?;
            let differs = answer(&path, &["diff", "--name-only", base, "HEAD"]).await?;
            (changed, differs)
        } else {
            // With no common commit (an orphan branch, a shallow clone) its own work is what it
            // has and the base has not so; a file only the base has is no work of its.
            let has = ["diff", "--name-only", "--diff-filter=d", base, "HEAD"];
            let has = answer(&path, &has).await?;
            (has.clone(), has)
        };
        own = own_changes(&changed, &differs)
            .filter(|f| !submodules.iter().any(|s| s == f))
            .map(str::to_string)
            .collect();
    }
    let in_main = shares && own.is_empty();
    let files: BTreeSet<String> = own
        .into_iter()
        .chain(dirty.iter().filter(|&f| !submodules.contains(f)).cloned())
        .collect();
    Ok(Some(WorktreeState {
        host: host.to_string(),
        herdr: path != repo && herdr.is_some_and(|d| Path::new(&path).starts_with(d)),
        path,
        repo: repo.to_string(),
        branch,
        head,
        unpushed,
        dirty: dirty.len() as u32,
        dirty_submodules: dirty.iter().filter(|&f| submodules.contains(f)).count() as u32,
        files: files.into_iter().take(MAX_FILES).collect(),
        last_commit: last_commit.with_timezone(&Utc),
        in_main,
    }))
}

/// What a scan saw of one repository's trees. Every tree git lists is in one of the two, so only
/// a tree in neither is gone.
#[derive(Debug, Default)]
pub struct Scanned {
    pub states: Vec<WorktreeState>,
    /// Path and branch of each listed tree whose git did not answer: its last record stays.
    pub silent: Vec<(String, Option<String>)>,
    /// Path and branch of each listed tree with no commit yet: git answered, and there is no
    /// state to tell.
    pub unborn: Vec<(String, Option<String>)>,
}

impl Scanned {
    /// The listed trees with no state: path and branch.
    pub fn stateless(&self) -> impl Iterator<Item = &(String, Option<String>)> {
        self.silent.iter().chain(&self.unborn)
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        let silent = self.stateless().map(|(p, _)| p.as_str());
        self.states.iter().map(|w| w.path.as_str()).chain(silent)
    }
}

/// Every worktree of `repo`, as `host` sees it now; `herdr` is herdr's worktree directory.
/// `None` when the repo did not answer — the caller must not count its trees as gone on a
/// transient git failure.
pub async fn worktrees(host: &str, repo: &str, herdr: Option<&Path>) -> Option<Scanned> {
    let list = git(repo, &["worktree", "list", "--porcelain"]).await?;
    let mut out = Scanned::default();
    for tree in parse_worktrees(&list) {
        let (path, branch) = (tree.0.clone(), tree.2.clone());
        match state_of(host, repo, herdr, tree).await {
            Ok(Some(state)) => out.states.push(state),
            Ok(None) => out.unborn.push((path, branch)),
            Err(NoAnswer) => out.silent.push((path, branch)),
        }
    }
    Some(out)
}

/// When `tree`'s git admin dir says it was made: its birth time, else the mtime of
/// `commondir` — a file git writes once at creation and never touches again; the dir's own
/// mtime shifts as files land beside it and proves nothing. `None` when neither reads.
pub fn made_at(tree: &str) -> Option<SystemTime> {
    let gd = worktree_gitdir(tree)?;
    #[cfg(test)]
    if let Ok(m) = std::fs::metadata(gd.join(MADE_LONG_AGO)) {
        return m.modified().ok();
    }
    std::fs::metadata(&gd).ok()?.created().ok().or_else(|| {
        std::fs::metadata(gd.join("commondir"))
            .ok()?
            .modified()
            .ok()
    })
}

/// When git wrote `tree`'s `commondir`, to the file system's precision: another worktree made at
/// the same path has another. The reflog tells whole seconds, and a birth may be moved.
pub(crate) fn written_at(tree: &str) -> Option<SystemTime> {
    let file = worktree_gitdir(tree)?.join("commondir");
    std::fs::metadata(file).ok()?.modified().ok()
}

/// The earliest time anything says `tree` was made: its birth, the `commondir` git writes once
/// and the first entry of its HEAD reflog. A tree put back from a backup is born anew, and the
/// other two tell.
pub(crate) fn first_made(tree: &str) -> Option<SystemTime> {
    let gd = worktree_gitdir(tree)?;
    let wrote = std::fs::metadata(gd.join("commondir")).and_then(|m| m.modified());
    let log = std::fs::read(gd.join("logs/HEAD")).ok().and_then(|log| {
        let log = String::from_utf8_lossy(&log);
        // `<old> <new> <name> <<email>> <seconds> <zone>\t<message>`
        let head = log.lines().next()?.split('\t').next()?;
        let seconds = head.split_whitespace().rev().nth(1)?.parse().ok()?;
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
    });
    [made_at(tree), wrote.ok(), log].into_iter().flatten().min()
}

#[cfg(test)]
const MADE_LONG_AGO: &str = "made-long-ago";

/// For a fixture that writes its history in the past: a directory's birth cannot be set.
#[cfg(test)]
pub(crate) fn made_long_ago(tree: &std::path::Path) {
    let days = Duration::from_secs(30 * 24 * 3600);
    made_then(tree, SystemTime::now() - days);
}

/// The same for a tree made at `at`: the time of the mark's file.
#[cfg(test)]
pub(crate) fn made_then(tree: &std::path::Path, at: SystemTime) {
    let gd = worktree_gitdir(&tree.to_string_lossy()).unwrap();
    let mark = std::fs::File::create(gd.join(MADE_LONG_AGO)).unwrap();
    mark.set_modified(at).unwrap();
}

#[cfg(test)]
mod tests {
    type Call = fn(&[&str]) -> bool;

    thread_local!(static FAILING: std::cell::Cell<Option<Call>> = const { std::cell::Cell::new(None) });

    /// Whether this test has git fail for a call.
    pub(super) fn failing(args: &[&str]) -> bool {
        FAILING.get().is_some_and(|f| f(args))
    }

    use super::*;

    /// #455 follow-up: four emptied trees of a repo that never answered stayed in the state and
    /// were asked about as orphans.
    #[test]
    fn a_tree_is_gone_when_unlisted_or_when_its_silent_repo_left_no_git() {
        let dir = tempfile::tempdir().unwrap();
        let tree = |name: &str, git: bool| {
            let p = dir.path().join(name);
            std::fs::create_dir(&p).unwrap();
            if git {
                std::fs::write(p.join(".git"), "gitdir: x").unwrap();
            }
            p.to_string_lossy().into_owned()
        };
        let (live, emptied, unlisted) = (
            tree("live", true),
            tree("emptied", false),
            tree("unlisted", true),
        );
        let removed = dir.path().join("nowhere").to_string_lossy().into_owned();
        let known = [live.as_str(), &emptied, &unlisted, &removed];
        assert_eq!(
            gone_trees(known, None),
            [emptied.clone(), removed.clone()],
            "a repo that did not answer"
        );
        // A repo that answers is trusted: a listed tree with no `.git` (a submodule's or a
        // separate git dir's main tree) is live.
        assert_eq!(
            gone_trees(known, Some(&[live.as_str(), &emptied])),
            [unlisted.clone(), removed.clone()],
            "a repo that answered"
        );
        // A stat error proves nothing (root reads anything: then there is nothing to check).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = dir.path().join("locked");
            std::fs::create_dir_all(locked.join("tree")).unwrap();
            let tree = locked.join("tree").to_string_lossy().into_owned();
            let mode =
                |m| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(m)).unwrap();
            mode(0o000);
            let (probe, got) = (
                Path::new(&tree).join(".git").try_exists(),
                gone_trees([tree.as_str()], None),
            );
            mode(0o755);
            if probe.is_err() {
                assert!(got.is_empty(), "{got:?}");
            }
        }
    }

    #[test]
    fn worktree_list_skips_bare_and_prunable() {
        let s = "worktree /r/main\nHEAD aaa\nbranch refs/heads/main\n\n\
                 worktree /w/x\nHEAD bbb\ndetached\n\n\
                 worktree /w/gone\nHEAD ccc\nbranch refs/heads/y\nprunable gitdir file points to non-existent location\n";
        assert_eq!(
            parse_worktrees(s),
            vec![
                ("/r/main".into(), "aaa".into(), Some("main".into())),
                ("/w/x".into(), "bbb".into(), None),
            ]
        );
    }

    #[test]
    fn status_names_take_the_new_side_of_a_rename() {
        assert_eq!(
            parse_status(" M src/a.ts\n?? new file.md\nR  old.ts -> new.ts\n"),
            vec!["src/a.ts", "new file.md", "new.ts"]
        );
    }

    #[test]
    fn linked_worktrees_under_finds_flat_and_nested_worktrees_but_no_main_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in ["repo/wt", "flat", "repo/main", "repo/plain"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("repo/wt/.git"), "gitdir: x").unwrap();
        std::fs::write(root.join("flat/.git"), "gitdir: x").unwrap();
        std::fs::create_dir(root.join("repo/main/.git")).unwrap();
        let found = linked_worktrees_under(root);
        let want: Vec<String> = ["flat", "repo/wt"]
            .into_iter()
            .map(|p| real(&root.join(p).to_string_lossy()))
            .collect();
        assert_eq!(found, want);
    }

    #[cfg(unix)]
    #[test]
    fn linked_worktrees_under_never_follows_a_symlinked_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside/wt");
        std::fs::create_dir_all(root.join("repo")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join(".git"), "gitdir: x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("repo/link")).unwrap();
        assert!(
            linked_worktrees_under(&root).is_empty(),
            "a symlink can point outside the worktrees root"
        );
    }

    #[tokio::test]
    async fn a_squash_merged_branch_holds_no_work_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let sh = |cmd: &str| {
            let ok = std::process::Command::new("sh")
                .args(["-c", cmd])
                .current_dir(dir.path())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status()
                .unwrap()
                .success();
            assert!(ok, "{cmd}");
        };
        sh(
            "git init -q --bare o.git && git init -q -b main r && cd r && git config maintenance.auto false && git remote add origin ../o.git \
            && git commit -q --allow-empty -m base && git push -q origin main \
            && git worktree add -q ../sq -b sq && cd ../sq && echo v > c.txt && git add c.txt && git commit -q -m feature \
            && cd ../r && git worktree add -q ../wip -b wip && cd ../wip && echo w > d.txt && git add d.txt && git commit -q -m wip \
            && cd ../r && echo v > c.txt && git add c.txt && git commit -q -m 'feature (#1)' && git push -q origin main",
        );
        let r = dir.path().join("r");
        let wts = worktrees("h", r.to_str().unwrap(), None)
            .await
            .unwrap()
            .states;
        let by = |b: &str| wts.iter().find(|w| w.branch.as_deref() == Some(b)).unwrap();
        assert!(
            by("sq").in_main && by("sq").files.is_empty(),
            "{:?}",
            by("sq")
        );
        assert!(
            !by("wip").in_main && by("wip").files == vec!["d.txt".to_string()],
            "{:?}",
            by("wip")
        );
    }

    fn git_in(dir: &Path, cmd: &str) {
        let ok = std::process::Command::new("sh")
            .args(["-c", cmd])
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap()
            .success();
        assert!(ok, "{cmd}");
    }

    /// #2288: no answer from git is never "clean", "pushed" or "in main", and never "gone".
    #[tokio::test]
    async fn a_tree_whose_git_does_not_answer_is_listed_and_has_no_state() {
        let dir = tempfile::tempdir().unwrap();
        git_in(
            dir.path(),
            "git init -q --bare o.git && git init -q -b main r && cd r && git config maintenance.auto false && git remote add origin ../o.git \
            && git commit -q --allow-empty -m base && git push -q origin main \
            && git worktree add -q ../w -b wip && cd ../w && echo w > d.txt && git add d.txt && git commit -q -m wip",
        );
        let r = dir.path().canonicalize().unwrap().join("r");
        let r = r.to_str().unwrap();
        let calls: [(&str, Call); 10] = [
            ("HEAD", |a| a[0] == "rev-parse" && a.last() == Some(&"HEAD")),
            ("merge-base", |a| a[0] == "merge-base"),
            ("log", |a| a[0] == "log"),
            ("status", |a| a[0] == "status"),
            ("rev-list", |a| a[0] == "rev-list"),
            ("diff since", |a| a[0] == "diff" && a.len() == 3),
            ("diff base", |a| a[0] == "diff" && a.len() == 4),
            ("origin/HEAD", |a| a[0] == "symbolic-ref" && a[2] != "HEAD"),
            ("verify", |a| a[0] == "rev-parse" && a.contains(&"--verify")),
            // Asked only where origin has no branch to measure against.
            ("main's branch", |a| {
                a[0] == "rev-parse" && a.contains(&"--verify") || a[0] == "symbolic-ref"
            }),
        ];
        for (name, call) in calls {
            FAILING.set(Some(call));
            let seen = worktrees("h", r, None).await.unwrap();
            FAILING.set(None);
            assert!(seen.states.is_empty(), "{name}: {seen:?}");
            assert_eq!(seen.paths().count(), 2, "{name}: {seen:?}");
            assert_eq!(seen.silent[1].1.as_deref(), Some("wip"), "{name}");
        }
        let seen = worktrees("h", r, None).await.unwrap();
        assert!(seen.silent.is_empty(), "{seen:?}");
        // A tree git no longer names is in neither.
        git_in(Path::new(r), "git worktree remove ../w");
        let seen = worktrees("h", r, None).await.unwrap();
        assert_eq!(seen.paths().collect::<Vec<_>>(), [r]);
    }

    /// git answers for these; exit 128 from `diff base...HEAD` or `log` is not silence.
    #[tokio::test]
    async fn no_common_commit_and_no_commit_at_all_are_answers() {
        let dir = tempfile::tempdir().unwrap();
        git_in(
            dir.path(),
            "git init -q -b main r && cd r && git config maintenance.auto false && echo a > a.txt && git add a.txt && git commit -q -m base \
            && git branch other && git worktree add -q ../pages other && cd ../pages \
            && git checkout -q --orphan gh && git rm -rqf . && echo p > p.txt && git add p.txt \
            && git commit -q -m page && cd .. \
            && cd r && git worktree add -q ../same -b same && cd ../same && git checkout -q --orphan copy \
            && git commit -q -m copy && cd .. \
            && git clone -q --depth 1 file://$PWD/r s && cd s && git fetch -q --depth 1 origin gh:gh \
            && git worktree add -q ../sp gh && cd .. && git init -q -b main empty",
        );
        let at = dir.path().canonicalize().unwrap();
        for (repo, tree) in [("r", "pages"), ("s", "sp")] {
            let repo = at.join(repo);
            let seen = worktrees("h", repo.to_str().unwrap(), None).await.unwrap();
            assert!(seen.stateless().next().is_none(), "{seen:?}");
            let tree = at.join(tree).display().to_string();
            let w = seen.states.iter().find(|w| w.path == tree).unwrap();
            assert!(!w.in_main, "{w:?}");
            assert_eq!(w.files, ["p.txt"], "{w:?}");
        }
        // Nothing of its own and still not in main: no commit of it is there.
        let seen = worktrees("h", at.join("r").to_str().unwrap(), None).await;
        let states = seen.unwrap().states;
        let copy = states.iter().find(|w| w.branch.as_deref() == Some("copy"));
        let copy = copy.unwrap();
        assert!(!copy.in_main && copy.files.is_empty(), "{copy:?}");
        let empty = at.join("empty").display().to_string();
        let seen = worktrees("h", &empty, None).await.unwrap();
        assert!(seen.states.is_empty() && seen.silent.is_empty(), "{seen:?}");
        assert_eq!(seen.paths().collect::<Vec<_>>(), [empty.as_str()]);
    }

    #[tokio::test]
    async fn without_a_remote_a_commit_on_a_branch_only_is_not_in_main() {
        let dir = tempfile::tempdir().unwrap();
        git_in(
            dir.path(),
            "git init -q -b trunk r && cd r && git config maintenance.auto false && git commit -q --allow-empty -m base \
            && git worktree add -q ../w -b wip && git worktree add -q ../done -b done \
            && cd ../w && echo w > d.txt && git add d.txt && git commit -q -m wip",
        );
        let r = dir.path().canonicalize().unwrap().join("r");
        let by = |seen: &Scanned, b: &str| {
            let w = seen.states.iter().find(|w| w.branch.as_deref() == Some(b));
            let w = w.unwrap_or_else(|| panic!("{b}: {seen:?}"));
            (w.in_main, w.files.clone())
        };
        let seen = worktrees("h", r.to_str().unwrap(), None).await.unwrap();
        assert_eq!(by(&seen, "wip"), (false, vec!["d.txt".to_string()]));
        assert_eq!(by(&seen, "done"), (true, Vec::new()));
        // A main checkout on no branch: nothing is told to be in it.
        git_in(&r, "git checkout -q --detach");
        let seen = worktrees("h", r.to_str().unwrap(), None).await.unwrap();
        assert!(!by(&seen, "done").0, "{seen:?}");
    }

    #[tokio::test]
    async fn a_worktree_with_unpushed_and_dirty_work() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("r");
        let sh = |cmd: &str| {
            let ok = std::process::Command::new("sh")
                .args(["-c", cmd])
                .current_dir(dir.path())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .status()
                .unwrap()
                .success();
            assert!(ok, "{cmd}");
        };
        sh(
            "git init -q -b main r && cd r && git config maintenance.auto false && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m one \
            && echo x > a.txt && git add a.txt && git -c user.name=t -c user.email=t@t commit -q -m two \
            && git worktree add -q ../w -b feat && echo y > ../w/b.txt \
            && printf '[submodule \"lib\"]\\n\\tpath = lib\\n\\turl = x\\n' > ../w/.gitmodules && touch ../w/lib",
        );
        // git resolves the repo path; on macOS the temp dir is reached through a symlink.
        let repo = repo.canonicalize().unwrap();
        let r = repo.to_str().unwrap();
        assert_eq!(repo_of(&format!("{}/../w", r)).await.as_deref(), Some(r));
        let mut wts = worktrees("h", r, repo.parent()).await.unwrap().states;
        wts.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(wts.len(), 2, "{wts:#?}");
        let w = wts
            .iter()
            .find(|w| w.branch.as_deref() == Some("feat"))
            .unwrap();
        assert_eq!(
            (w.unpushed, w.dirty, w.dirty_submodules),
            (2, 3, 1),
            "no remote has either commit; three files are dirty, one a submodule"
        );
        assert!(w.herdr, "a linked worktree under the herdr directory");
        let main = wts.iter().find(|w| w.path == r).unwrap();
        assert!(!main.herdr, "a main checkout is never herdr's");
        let none = worktrees("h", r, None).await.unwrap().states;
        assert!(none.iter().all(|w| !w.herdr), "no herdr directory known");
        assert!(w.files.contains(&"b.txt".to_string()), "{:?}", w.files);
        assert!(
            !w.files.contains(&"lib".to_string()),
            "a submodule path is not work: {:?}",
            w.files
        );
        assert!(w.files.contains(&".gitmodules".to_string()));
    }

    #[test]
    fn herdrs_worktree_directory_comes_from_its_config() {
        let home = Path::new("/u");
        assert_eq!(herdr_dir("", home), Path::new("/u/.herdr/worktrees"));
        assert_eq!(
            herdr_dir("[ui]\nx = 1", home),
            Path::new("/u/.herdr/worktrees")
        );
        assert_eq!(
            herdr_dir("[worktrees]\ndirectory = \"~/wt\"", home),
            Path::new("/u/wt")
        );
        assert_eq!(
            herdr_dir("[worktrees]\ndirectory = \"/srv/wt\"", home),
            Path::new("/srv/wt")
        );
    }

    #[test]
    fn fleet_marked_reads_the_pointer_then_the_gone_trees_admin_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let gd = repo.join(".git/worktrees/wt");
        std::fs::create_dir_all(&gd).unwrap();
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}", gd.display())).unwrap();
        let (w, r) = (
            wt.to_str().unwrap().to_string(),
            repo.to_str().unwrap().to_string(),
        );
        assert!(!fleet_marked(&w, Some(&r)), "no marker yet");
        std::fs::write(gd.join(SPAWN_MARK), "agent-x").unwrap();
        assert!(fleet_marked(&w, Some(&r)), "the pointer finds the marker");
        std::fs::remove_dir_all(&wt).unwrap();
        assert!(
            !fleet_marked(&w, Some(&r)),
            "a marker alone proves nothing: the admin dir must name the tree back"
        );
        std::fs::write(
            gd.join("gitdir"),
            format!("{}\n", wt.join(".git").display()),
        )
        .unwrap();
        assert!(
            fleet_marked(&w, Some(&r)),
            "rm -rf of the tree leaves the marker in the admin dir"
        );
        assert!(
            !fleet_marked(&w, None),
            "without the repo there is nothing to guess from"
        );
    }
}
