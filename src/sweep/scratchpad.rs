//! #1402: the scratchpads of ended Claude sessions (`<root>/s/<id>/scratchpad`). Unlike every
//! other pass, this one takes a whole scratchpad. It goes only when no live session owns it,
//! nothing holds a file in it and every git repository in it, and every plain copy of a connected
//! one (`copies`, #1956), holds no unique work: its clones, copies and worktrees go at once, what git cannot judge (logs, builds, downloads) once nothing in the
//! scratchpad was written for `LEFTOVER_IDLE`. Unique work keeps the scratchpad at any age.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::{Keep, Phrase, PrHead, Prober, Report, copies};

const LEFTOVER_IDLE: Duration = super::DAILY;

/// A file or directory of this name at the top of a scratchpad holds it: a person keeps it.
pub(super) const KEEP: &str = "keep";

/// Whether `path` is in a scratchpad a person keeps by name, or that cannot be said not to be.
pub(crate) fn kept_by_name(path: &Path) -> bool {
    path.ancestors()
        .filter(|a| a.file_name().is_some_and(|n| n == "scratchpad"))
        .any(|a| !matches!(a.join(KEEP).try_exists(), Ok(false)))
}

/// What a walk of one scratchpad found. Symlinks are never followed: removing one takes the
/// link, not what it names.
#[derive(Default)]
pub(super) struct Found {
    /// Directories holding a `.git` directory.
    pub(super) clones: Vec<PathBuf>,
    /// Directories holding a `.git` file.
    pub(super) trees: Vec<PathBuf>,
    pub(super) newest: Option<SystemTime>,
    /// The newest change (`ctime`), seconds and nanoseconds: a write can set the mtime back,
    /// nobody this one (#2567).
    changed: (i64, i64),
    entries: usize,
    /// Where the walk started.
    pub(super) top: PathBuf,
    /// The user whose files these should be.
    uid: u32,
    /// A socket, pipe or device, or another user's file, is inside (#1477).
    pub(super) foreign: bool,
}

impl Found {
    /// Whether nothing the walk reads differs: what is there, its newest write and change.
    pub(super) fn same_as(&self, other: &Found) -> bool {
        (self.newest, self.changed) == (other.newest, other.changed)
            && (self.entries, self.foreign) == (other.entries, other.foreign)
            && self.clones == other.clones
            && self.trees == other.trees
    }

    pub(super) fn new(uid: u32) -> Self {
        Found {
            uid,
            ..Found::default()
        }
    }
}

/// `Err` is a keep: something in `dir` could not be read, or is a repository `judge` cannot see.
pub(super) fn walk(dir: &Path, out: &mut Found) -> Result<(), (PathBuf, Keep)> {
    let unproven = |p: &Path, e: std::io::Error| (p.to_path_buf(), Keep::unproven(e));
    if dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir() {
        return Err((dir.to_path_buf(), Keep::unproven("a bare repository")));
    }
    // The directory's own mtime too: a file moved in keeps its old one.
    let own = std::fs::symlink_metadata(dir).map_err(|e| unproven(dir, e))?;
    out.newest = out.newest.max(own.modified().ok());
    out.changed = out.changed.max((own.ctime(), own.ctime_nsec()));
    if out.top.as_os_str().is_empty() {
        out.top = dir.to_path_buf();
    }
    for e in std::fs::read_dir(dir).map_err(|e| unproven(dir, e))? {
        let e = e.map_err(|e| unproven(dir, e))?;
        let path = e.path();
        let meta = e.metadata().map_err(|e| unproven(&path, e))?;
        out.newest = out.newest.max(meta.modified().ok());
        out.changed = out.changed.max((meta.ctime(), meta.ctime_nsec()));
        out.entries += 1;
        let kind = meta.file_type();
        out.foreign |=
            meta.uid() != out.uid || !(kind.is_dir() || kind.is_file() || kind.is_symlink());
        if e.file_name() == ".git" {
            if meta.is_dir() {
                out.clones.push(dir.to_path_buf());
            } else if meta.is_file() && submodule_of_walked(dir, &out.top) {
                // Judged with its clone (#1516).
            } else if meta.is_file() && super::is_linked(dir) {
                out.trees.push(dir.to_path_buf());
            } else {
                return Err((
                    dir.to_path_buf(),
                    Keep::unproven("its .git is no clone's and no worktree's"),
                ));
            }
        } else if meta.is_dir() {
            walk(&path, out)?;
        }
    }
    Ok(())
}

/// Whether `dir` is the checkout of a submodule of a clone that encloses it, at or below `top`.
fn submodule_of_walked(dir: &Path, top: &Path) -> bool {
    let gitdir = crate::scan::worktree_gitdir(&dir.to_string_lossy());
    let Some(gitdir) = gitdir.and_then(|g| std::fs::canonicalize(g).ok()) else {
        return false;
    };
    dir.ancestors()
        .skip(1)
        .take_while(|a| a.starts_with(top))
        .any(|a| gitdir.starts_with(a.join(".git/modules")))
}

/// Why a clone among `others` outside `pad` keeps it: it borrows objects from inside it, or
/// what it borrows cannot be read.
pub(super) fn lends(pad: &Path, others: &[PathBuf]) -> Option<Keep> {
    others
        .iter()
        .filter(|c| !c.starts_with(pad))
        .find_map(|c| match super::borrowed(c) {
            Ok(from) => from
                .iter()
                .any(|a| a.starts_with(pad))
                .then(|| Keep::plain(super::LENDS)),
            Err(why) => Some(why),
        })
}

/// Every repository of `found` proven to hold no unique work, or the first one that is not.
pub(super) async fn prove(
    pad: &Path,
    found: &Found,
    prover: &mut super::proof::Prover,
    pr_head: PrHead,
) -> Result<(), (PathBuf, Keep)> {
    for c in &found.clones {
        super::judge_or_prove(c, Some(pad), prover, pr_head)
            .await
            .map_err(|why| (c.clone(), why))?;
    }
    for t in &found.trees {
        judge_scratch_tree(t, pr_head)
            .await
            .map_err(|why| (t.clone(), why))?;
    }
    Ok(())
}

/// Whether an operation stopped half way in the git dir `gitdir`: someone's state.
pub(super) fn in_progress(gitdir: &Path) -> bool {
    [
        "rebase-merge",
        "rebase-apply",
        "BISECT_LOG",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "sequencer",
    ]
    .iter()
    .any(|f| gitdir.join(f).exists())
}

/// `judge_clone`'s counterpart for a linked worktree: the HEAD that may go.
async fn judge_scratch_tree(tree: &Path, pr_head: PrHead) -> Result<String, Keep> {
    // Before the scratch-merge shortcut: a stopped bisect reads clean and detached.
    let gitdir = crate::scan::worktree_gitdir(&tree.to_string_lossy());
    if gitdir.is_some_and(|g| in_progress(&g)) {
        return Err(Keep::work(Phrase::Rebase.text()));
    }
    super::only_build_output_ignored(tree, Phrase::Dirty).await?;
    let head = super::ask(tree, &["rev-parse", "HEAD"])
        .await?
        .trim()
        .to_string();
    // Its own reflog goes with it: a commit only that holds would be lost.
    let log = super::ask(tree, &["reflog", "show", "--format=%H", "HEAD"]).await?;
    let mut args = vec!["rev-list", "--no-merges", "--count"];
    args.extend(log.split_whitespace());
    args.extend(["--not", "--remotes", "--all"]);
    if !log.trim().is_empty() && super::ask(tree, &args).await?.trim() != "0" {
        return Err(Keep::work(Phrase::Reflog.text()));
    }
    if super::scratch_merge(tree).await? {
        return Ok(head);
    }
    super::vet(tree, pr_head).await
}

/// The first worktree `remove_trees` would refuse for a reason known before one goes, and why:
/// asked of all of them, so that no folder goes partly for it and no removal is said to have
/// failed (#3151).
pub(super) fn refused(found: &Found) -> Option<(PathBuf, Keep)> {
    let why = |t: &PathBuf| {
        let why = super::locked(t).or_else(|| super::before_fleet(&t.to_string_lossy()));
        Some((t.clone(), why?))
    };
    found.trees.iter().find_map(why)
}

/// Remove each proven worktree of `trees` through git; the first that fails stops the rest.
pub(super) async fn remove_trees(
    trees: &[PathBuf],
    pr_head: PrHead,
    rep: &mut Report,
) -> Result<(), (PathBuf, Keep)> {
    for t in trees {
        let sizes = super::measured_sizes(t).await;
        let (size, repo) = (sizes.disk, crate::retire::repo_name(t));
        let judged = match super::locked(t) {
            None => judge_scratch_tree(t, pr_head).await,
            Some(why) => Err(why),
        };
        let gone = match judged {
            Ok(head) => match super::before_fleet(&t.to_string_lossy()) {
                None => super::remove_tree(t, &head).await,
                Some(why) => Err(why),
            },
            Err(e) => Err(e),
        };
        if let Err(e) = gone {
            return Err((t.clone(), super::not_removed(t, e)));
        }
        if rep.took(t, size) {
            rep.measured += sizes.measured();
            rep.cleared.tree_freed(repo.as_deref(), &sizes);
        }
        let at = t.display().to_string();
        eprintln!("agent-fleet host: removed {at} ({size} bytes)");
        rep.removed
            .push(format!("{at} ({})", super::size_said(&at, size)));
    }
    Ok(())
}

/// Remove the scratchpad of each ended session under `root` (Claude's per-uid scratch root).
/// `configs` are the Claude config dirs whose sessions may own one; `others` is any clone
/// elsewhere under `root`; one that holds a tree a person `kept` stays (#3301).
pub(crate) async fn sweep_scratchpads(
    root: &Path,
    configs: &[PathBuf],
    repos: &[PathBuf],
    kept: &crate::worktree::Kept,
    probe: Prober,
    pr_head: PrHead,
    rep: &mut Report,
) {
    // Like the targets: only a root this user made and no one else may write in is walked.
    let mine = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| super::private_dir(&m));
    if !mine(root) || !mine(&root.join("s")) {
        return;
    }
    let Ok(root) = std::fs::canonicalize(root) else {
        return;
    };
    let mut pads: Vec<(String, PathBuf)> = std::fs::read_dir(root.join("s"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| mine(&e.path()) && mine(&e.path().join("scratchpad")))
        .map(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            (id, e.path().join("scratchpad"))
        })
        .collect();
    pads.sort();
    if pads.is_empty() {
        return;
    }
    let ids: Vec<String> = pads.iter().map(|p| p.0.clone()).collect();
    let owned = |configs: &[PathBuf], ids: &[String]| {
        let (configs, ids) = (configs.to_vec(), ids.to_vec());
        async move {
            tokio::task::spawn_blocking(move || crate::transcripts::live_owners(&configs, &ids))
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
        }
    };
    let live = owned(configs, &ids).await;
    let mut clones = Vec::new();
    super::scratch_clones(&root, 0, &mut clones);
    let mut first = super::proof::Prover::new(repos, pr_head);
    for (id, pad) in pads {
        let mut found = Found::default();
        let walked = walk(&pad, &mut found);
        if walked.is_ok() && found.entries == 0 {
            continue;
        }
        let bytes = super::measured_size(&pad).await;
        let keep = |rep: &mut Report, at: &Path, why: Keep| {
            rep.keep(at.display().to_string(), bytes, why);
        };
        if kept_by_name(&pad) {
            keep(rep, &pad, Keep::quiet(Phrase::KeptByName.text()));
            continue;
        }
        if let Some(why) = super::folder_before_fleet(&pad) {
            keep(rep, &pad, why);
            continue;
        }
        match &live {
            Err(e) => {
                keep(rep, &pad, Keep::unproven(e));
                continue;
            }
            Ok(l) if l.contains(&id) => {
                keep(rep, &pad, Keep::quiet(Phrase::SessionLive.text()));
                continue;
            }
            Ok(_) => {}
        }
        if let Err((at, why)) = walked {
            keep(rep, &at, why);
            continue;
        }
        match probe(&pad).await {
            Err(e) => {
                keep(rep, &pad, Keep::unproven(e));
                continue;
            }
            Ok(p) if !p.holders.is_empty() => {
                keep(rep, &pad, Keep::plain("in use"));
                continue;
            }
            Ok(_) => {}
        }
        if let Some(why) = lends(&pad, &clones) {
            keep(rep, &pad, why);
            continue;
        }
        if let Err((at, why)) = prove(&pad, &found, &mut first, pr_head).await {
            keep(rep, &at, why);
            continue;
        }
        if let Some((at, why)) = refused(&found) {
            keep(rep, &at, why);
            continue;
        }
        let by_answer = |t: &PathBuf| {
            let real = crate::scan::real(&t.to_string_lossy());
            let why = crate::worktree::kept_by_answer(kept, &real).err()?;
            Some((t.clone(), why))
        };
        if let Some((at, why)) = found.trees.iter().find_map(by_answer) {
            keep(rep, &at, why);
            continue;
        }
        if let Err((at, why)) = copies::prove(&pad, repos).await {
            keep(rep, &at, why);
            continue;
        }
        // The PR lookups take time: the session and the proof are read again before removing.
        let mut again = Found::default();
        let still = match owned(configs, std::slice::from_ref(&id)).await {
            Ok(l) if l.is_empty() => !kept_by_name(&pad) && walk(&pad, &mut again).is_ok(),
            _ => false,
        };
        let mut second = super::proof::Prover::new(repos, pr_head);
        let copies = match copies::prove(&pad, repos).await {
            Ok(c) if still && prove(&pad, &again, &mut second, pr_head).await.is_ok() => c,
            _ => {
                keep(rep, &pad, Keep::plain("changed since the proof"));
                continue;
            }
        };
        // Those proofs take up to a minute: a last look right before the first delete (#2567).
        let mut last = Found::default();
        let as_proved = matches!(owned(configs, std::slice::from_ref(&id)).await, Ok(l) if l.is_empty())
            && !kept_by_name(&pad)
            && walk(&pad, &mut last).is_ok()
            && last.same_as(&again);
        if !as_proved {
            keep(rep, &pad, Keep::plain("changed since the proof"));
            continue;
        }
        // Worktrees first, through git, so no repository elsewhere keeps a dead registration.
        if let Err((at, why)) = remove_trees(&again.trees, pr_head, rep).await {
            keep(rep, &at, why);
            continue;
        }
        let old = again
            .newest
            .is_some_and(|t| t.elapsed().unwrap_or_default() >= LEFTOVER_IDLE);
        if old {
            super::reap_target(&pad, probe, None, rep, crate::cleared::TEMPORARY).await;
            continue;
        }
        for c in again.clones.iter().chain(&copies) {
            if c.exists() && *c != pad {
                super::reap_target(c, probe, None, rep, crate::cleared::TEMPORARY).await;
            }
        }
        let left = super::measured_size(&pad).await;
        if left > 0 {
            let why = Keep::quiet(Phrase::FreshLeftovers.text());
            rep.keep(pad.display().to_string(), left, why);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::scan::Probe;

    /// A scratch root, its pad `s/<ID>/scratchpad`, and a config dir with no session yet.
    struct Rig {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        pad: PathBuf,
        config: PathBuf,
    }

    const ID: &str = "000011112222";

    const NONE_KEPT: crate::worktree::Kept = Ok(std::collections::BTreeSet::new());

    fn rig() -> Rig {
        // `private_dir` refuses group-writable dirs (#740).
        // SAFETY: umask only sets this process's file-creation mask.
        unsafe { libc::umask(0o022) };
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let (root, config) = (base.join("claude-1"), base.join("config"));
        let pad = root.join("s").join(ID).join("scratchpad");
        std::fs::create_dir_all(&pad).unwrap();
        std::fs::create_dir_all(config.join("sessions")).unwrap();
        std::fs::create_dir_all(config.join("projects/p")).unwrap();
        Rig {
            _tmp: tmp,
            root,
            pad,
            config,
        }
    }

    fn sh(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            // No detached maintenance: its files vanish under `age` (#1513).
            .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    /// A clean clone at `dir` whose one commit is on a remote ref.
    fn clone_at(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        sh(dir, &["init", "-q", "-b", "main"]);
        sh(dir, &["config", "maintenance.auto", "false"]);
        sh(dir, &["commit", "-q", "--allow-empty", "-m", "c"]);
        sh(dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    }

    fn age(p: &Path) {
        if p.is_dir() {
            for e in std::fs::read_dir(p).unwrap() {
                age(&e.unwrap().path());
            }
        }
        let t = SystemTime::now() - LEFTOVER_IDLE * 2;
        std::fs::File::open(p).unwrap().set_modified(t).unwrap();
    }

    /// A live session (this process) whose transcript holds `line`.
    fn session(r: &Rig, line: &str) {
        let v = format!(r#"{{"pid":{},"sessionId":"sid"}}"#, std::process::id());
        std::fs::write(r.config.join("sessions/1.json"), v).unwrap();
        std::fs::write(r.config.join("projects/p/sid.jsonl"), line).unwrap();
    }

    fn idle() -> Prober {
        |_| Box::pin(async { Ok(Probe::default()) })
    }

    fn held() -> Prober {
        |_| {
            Box::pin(async {
                Ok(Probe {
                    holders: vec![1],
                    unseen: vec![],
                })
            })
        }
    }

    fn no_pr<'a>(
        _: &'a Path,
        _: &'a str,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }

    async fn run(r: &Rig, probe: Prober) -> Report {
        let mut rep = Report::default();
        let configs = std::slice::from_ref(&r.config);
        let repos = [r.root.parent().unwrap().join("connected")];
        sweep_scratchpads(&r.root, configs, &repos, &NONE_KEPT, probe, no_pr, &mut rep).await;
        rep
    }

    /// #2567: what is written, or kept by name, while the second proof runs keeps the
    /// scratchpad. The PR lookup is the second proof's own on its second call.
    #[tokio::test]
    async fn a_write_during_the_second_proof_keeps_the_scratchpad() {
        type Answer<'a> = std::pin::Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>>;
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        fn writes<'a>(clone: &'a Path, _: &'a str) -> Answer<'a> {
            static CALLS: AtomicUsize = AtomicUsize::new(0);
            if CALLS.fetch_add(1, SeqCst) == 1 {
                std::fs::write(clone.parent().unwrap().join("late.txt"), "x").unwrap();
            }
            Box::pin(async { Ok(true) })
        }
        fn keeps<'a>(clone: &'a Path, _: &'a str) -> Answer<'a> {
            static CALLS: AtomicUsize = AtomicUsize::new(0);
            if CALLS.fetch_add(1, SeqCst) == 1 {
                std::fs::write(clone.parent().unwrap().join(KEEP), "").unwrap();
            }
            Box::pin(async { Ok(true) })
        }
        for hook in [
            writes as crate::sweep::PrHead,
            keeps as crate::sweep::PrHead,
        ] {
            let r = rig();
            let pad = r.pad.clone();
            let clone = pad.join("c");
            clone_at(&clone);
            sh(&clone, &["commit", "-q", "--allow-empty", "-m", "local"]);
            age(&pad);
            let mut rep = Report::default();
            let configs = std::slice::from_ref(&r.config);
            sweep_scratchpads(&r.root, configs, &[], &NONE_KEPT, idle(), hook, &mut rep).await;
            assert!(clone.exists(), "{rep:?}");
            assert_eq!(rep.kept[0].2, "changed since the proof", "{rep:?}");
        }
    }

    /// #2567: a file overwritten in place while the second proof runs, its old time set back as
    /// `cp -p` does, keeps the scratchpad.
    #[tokio::test]
    async fn a_write_that_restores_its_time_keeps_the_scratchpad() {
        type Answer<'a> = std::pin::Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>>;
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        fn overwrites<'a>(clone: &'a Path, _: &'a str) -> Answer<'a> {
            static CALLS: AtomicUsize = AtomicUsize::new(0);
            if CALLS.fetch_add(1, SeqCst) == 1 {
                let file = clone.parent().unwrap().join("notes.txt");
                let was = std::fs::metadata(&file).unwrap().modified().unwrap();
                std::fs::write(&file, "new").unwrap();
                let file = std::fs::File::options().write(true).open(&file);
                file.unwrap().set_modified(was).unwrap();
            }
            Box::pin(async { Ok(true) })
        }
        let r = rig();
        let clone = r.pad.join("c");
        clone_at(&clone);
        sh(&clone, &["commit", "-q", "--allow-empty", "-m", "local"]);
        std::fs::write(r.pad.join("notes.txt"), "old").unwrap();
        age(&r.pad);
        let mut rep = Report::default();
        let configs = std::slice::from_ref(&r.config);
        sweep_scratchpads(
            &r.root,
            configs,
            &[],
            &NONE_KEPT,
            idle(),
            overwrites,
            &mut rep,
        )
        .await;
        assert!(r.pad.join("notes.txt").exists(), "{rep:?}");
        assert_eq!(rep.kept[0].2, "changed since the proof", "{rep:?}");
    }

    /// A connected checkout of two pushed commits, and then one that is not. The second commit
    /// changes `src/lib.rs`. Returns it and the first commit.
    fn connected(r: &Rig) -> (PathBuf, String) {
        let repo = r.root.parent().unwrap().join("connected");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let put = |f: &str, s: &str| std::fs::write(repo.join(f), s).unwrap();
        sh(&repo, &["init", "-q", "-b", "main"]);
        sh(&repo, &["config", "maintenance.auto", "false"]);
        put("README.md", "readme");
        put("src/lib.rs", "one");
        put("run.sh", "#!/bin/sh\n");
        let exec = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(repo.join("run.sh"), exec).unwrap();
        std::os::unix::fs::symlink("README.md", repo.join("link")).unwrap();
        let commit = |m: &str| {
            sh(&repo, &["add", "-A"]);
            sh(&repo, &["commit", "-qm", m]);
        };
        commit("first");
        let head = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        let first = String::from_utf8(head.stdout).unwrap().trim().to_string();
        put("src/lib.rs", "two");
        commit("second");
        sh(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        put("src/lib.rs", "local");
        commit("not pushed");
        sh(&repo, &["reset", "-q", "--hard", "HEAD~1"]);
        (repo, first)
    }

    /// The files of `commit`, without `.git`, at `to`.
    fn export(repo: &Path, commit: &str, to: &Path) {
        let from = repo.to_str().unwrap();
        let at = to.to_str().unwrap();
        sh(repo.parent().unwrap(), &["clone", "-q", from, at]);
        sh(to, &["checkout", "-q", commit]);
        std::fs::remove_dir_all(to.join(".git")).unwrap();
    }

    #[tokio::test]
    async fn a_copy_of_a_pushed_commit_goes_at_once() {
        let r = rig();
        let (repo, first) = connected(&r);
        export(&repo, "origin/main", &r.pad.join("whole"));
        // An older commit, with a file gone and build output added.
        let part = r.pad.join("review/part");
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        export(&repo, &first, &part);
        std::fs::remove_file(part.join("run.sh")).unwrap();
        for dir in ["node_modules", "src/target"] {
            std::fs::create_dir_all(part.join(dir)).unwrap();
            std::fs::write(part.join(dir).join("built"), "x").unwrap();
        }
        std::fs::write(r.pad.join("notes.md"), format!("reviewed {first}")).unwrap();
        let rep = run(&r, idle()).await;
        assert!(!r.pad.join("whole").exists(), "{rep:?}");
        assert!(!part.exists(), "{rep:?}");
        assert!(r.pad.join("notes.md").exists(), "a fresh leftover stays");
    }

    #[tokio::test]
    async fn a_copy_with_anything_of_its_own_keeps_the_scratchpad_and_names_it() {
        type Change = (fn(&Path), &'static str);
        let changes: [Change; 5] = [
            (
                |c| std::fs::write(c.join("probe.py"), "x").unwrap(),
                "probe.py",
            ),
            (
                |c| std::fs::write(c.join("src/lib.rs"), "edited").unwrap(),
                "src/lib.rs",
            ),
            // The content of the commit that was never pushed.
            (
                |c| std::fs::write(c.join("src/lib.rs"), "local").unwrap(),
                "src/lib.rs",
            ),
            (
                |c| {
                    let none = std::os::unix::fs::PermissionsExt::from_mode(0o644);
                    std::fs::set_permissions(c.join("run.sh"), none).unwrap();
                },
                "run.sh",
            ),
            (
                |c| {
                    std::fs::remove_file(c.join("link")).unwrap();
                    std::os::unix::fs::symlink("run.sh", c.join("link")).unwrap();
                },
                "link",
            ),
        ];
        for (change, named) in changes {
            let r = rig();
            let (repo, _) = connected(&r);
            let copy = r.pad.join("copy");
            export(&repo, "origin/main", &copy);
            change(&copy);
            let rep = run(&r, idle()).await;
            assert!(copy.exists(), "{named}: {rep:?}");
            assert_eq!(
                rep.kept[0].2,
                format!("a copy of a connected repository, added or changed: {named}"),
                "{rep:?}"
            );
        }
    }

    fn rev(repo: &Path, name: &str) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", name])
            .output()
            .unwrap();
        assert!(out.status.success(), "{name}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[tokio::test]
    async fn only_the_note_proves_a_copy_of_an_old_commit_unlike_the_tip() {
        for noted in [false, true] {
            let r = rig();
            let (repo, first) = connected(&r);
            // Every file changes, and `first` falls out of the newest commits.
            for n in ["3", "4", "5"] {
                for f in ["README.md", "src/lib.rs", "run.sh"] {
                    std::fs::write(repo.join(f), format!("{n} {f}")).unwrap();
                }
                std::fs::remove_file(repo.join("link")).unwrap();
                std::os::unix::fs::symlink(format!("to-{n}"), repo.join("link")).unwrap();
                sh(&repo, &["add", "-A"]);
                sh(&repo, &["commit", "-qm", n]);
            }
            sh(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
            export(&repo, &first, &r.pad.join("copy"));
            if noted {
                let note = format!("reviewed {}", &first[..10]);
                std::fs::write(r.pad.join("notes.md"), note).unwrap();
            }
            let rep = run(&r, idle()).await;
            assert_eq!(!r.pad.join("copy").exists(), noted, "{noted}: {rep:?}");
        }
    }

    #[tokio::test]
    async fn a_named_commit_that_is_not_pushed_proves_nothing() {
        let r = rig();
        let (repo, _) = connected(&r);
        let local = rev(&repo, "HEAD@{1}");
        export(&repo, "origin/main", &r.pad.join("copy"));
        std::fs::write(r.pad.join("copy/src/lib.rs"), "local").unwrap();
        std::fs::write(r.pad.join("notes.md"), local).unwrap();
        let rep = run(&r, idle()).await;
        assert!(r.pad.join("copy").exists(), "{rep:?}");
        assert_eq!(
            rep.kept[0].2, "a copy of a connected repository, added or changed: src/lib.rs",
            "{rep:?}"
        );
    }

    #[tokio::test]
    async fn the_git_runs_of_a_proof_do_not_grow_with_the_directories() {
        let r = rig();
        let (repo, _) = connected(&r);
        for n in 0..60 {
            let dir = r.pad.join(format!("out{n}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("README.md"), "readme").unwrap();
            std::fs::write(dir.join("log"), format!("abc{n:04} 1234567{n}")).unwrap();
        }
        export(&repo, "origin/main", &r.pad.join("copy"));
        super::super::copies::GITS.with(|c| c.set(0));
        let copies = super::super::copies::prove(&r.pad, &[repo]).await.unwrap();
        assert_eq!(copies, [r.pad.join("copy")]);
        // The commits, the tip, the tip's tree, the files and the link's blob.
        let gits = super::super::copies::GITS.with(std::cell::Cell::get);
        assert!(gits <= 8, "{gits} git runs");
    }

    #[tokio::test]
    async fn a_directory_that_is_no_copy_is_a_leftover_as_before() {
        let r = rig();
        connected(&r);
        // One file in common is not a copy.
        std::fs::create_dir_all(r.pad.join("out")).unwrap();
        std::fs::write(r.pad.join("out/README.md"), "readme").unwrap();
        std::fs::write(r.pad.join("out/log"), "x").unwrap();
        let rep = run(&r, idle()).await;
        assert!(r.pad.join("out/log").exists(), "{rep:?}");
        assert_eq!(rep.kept[0].2, Phrase::FreshLeftovers.text(), "{rep:?}");
    }

    #[tokio::test]
    async fn an_ended_sessions_clean_clones_go_at_once() {
        let r = rig();
        clone_at(&r.pad.join("a"));
        clone_at(&r.pad.join("b"));
        for line in crate::since::tests::sparing() {
            let _line = crate::since::tests::pretend(line);
            run(&r, idle()).await;
            assert!(r.pad.join("a").exists() && r.pad.join("b").exists());
        }
        let _line = crate::since::tests::fleet_was_first();
        let rep = run(&r, idle()).await;
        assert!(!r.pad.join("a").exists() && !r.pad.join("b").exists());
        assert!(rep.kept.is_empty(), "{rep:?}");
    }

    #[tokio::test]
    async fn a_live_session_or_a_held_file_keeps_the_scratchpad() {
        let r = rig();
        clone_at(&r.pad.join("a"));
        age(&r.pad);
        let rep = run(&r, held()).await;
        assert!(r.pad.join("a").exists(), "{rep:?}");
        assert_eq!(rep.kept[0].2, "in use");
        session(
            &r,
            &format!(r#"{{"scratchpadDirectory":"/tmp/claude-1/s/{ID}/scratchpad"}}"#),
        );
        let rep = run(&r, idle()).await;
        assert!(r.pad.join("a").exists(), "{rep:?}");
        assert_eq!(rep.kept[0].2, Phrase::SessionLive.text());
    }

    /// A live session that only mentions another's id (an `ls` of the root) does not own it.
    #[tokio::test]
    async fn only_the_recorded_scratchpad_is_a_sessions_own() {
        let r = rig();
        clone_at(&r.pad.join("a"));
        session(
            &r,
            &format!(r#"{{"scratchpadDirectory":"/tmp/claude-1/s/9/scratchpad","out":"{ID}"}}"#),
        );
        run(&r, idle()).await;
        assert!(!r.pad.join("a").exists());
        // With no record at all, a mention keeps it.
        clone_at(&r.pad.join("a"));
        session(&r, ID);
        run(&r, idle()).await;
        assert!(r.pad.join("a").exists());
    }

    #[tokio::test]
    async fn unique_work_keeps_the_scratchpad_at_any_age() {
        for dirty in [true, false] {
            let r = rig();
            let (clean, work) = (r.pad.join("clean"), r.pad.join("work"));
            clone_at(&clean);
            clone_at(&work);
            if dirty {
                std::fs::write(work.join("f"), "x").unwrap();
            } else {
                sh(&work, &["commit", "-q", "--allow-empty", "-m", "local"]);
            }
            age(&r.pad);
            let rep = run(&r, idle()).await;
            assert!(clean.exists() && work.exists(), "{rep:?}");
            let why = if dirty {
                Phrase::Dirty
            } else {
                Phrase::Unpushed
            };
            assert_eq!(rep.kept[0].2.reason(), why.text(), "{rep:?}");
            assert!(
                rep.kept[0].2.class() == super::super::Class::Work,
                "{rep:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_detached_scratch_merge_goes() {
        let r = rig();
        let c = r.pad.join("a");
        clone_at(&c);
        sh(&c, &["checkout", "-q", "-b", "pr"]);
        sh(&c, &["commit", "-q", "--allow-empty", "-m", "pr"]);
        sh(&c, &["update-ref", "refs/remotes/origin/pr", "HEAD"]);
        // Both sides move, so the merge below makes a commit that is on no remote.
        sh(&c, &["checkout", "-q", "main"]);
        sh(&c, &["commit", "-q", "--allow-empty", "-m", "m"]);
        sh(&c, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        sh(&c, &["checkout", "-q", "--detach", "origin/pr"]);
        sh(&c, &["branch", "-q", "-D", "pr"]);
        sh(&c, &["merge", "-q", "--no-edit", "main"]);
        let rep = run(&r, idle()).await;
        assert!(!c.exists(), "{rep:?}");
    }

    #[tokio::test]
    async fn a_worktree_of_a_clone_elsewhere_is_removed_through_git() {
        let r = rig();
        let main = r.root.parent().unwrap().join("main");
        clone_at(&main);
        let tree = r.pad.join("wt");
        sh(
            &main,
            &["worktree", "add", "-q", "--detach", tree.to_str().unwrap()],
        );
        sh(&tree, &["worktree", "lock", "--reason", "mine", "."]);
        let rep = run(&r, idle()).await;
        assert!(tree.exists(), "{rep:?}");
        assert_eq!(&*rep.kept[0].2, "locked: mine", "{rep:?}");
        sh(&tree, &["worktree", "unlock", "."]);
        let rep = run(&r, idle()).await;
        assert!(!tree.exists(), "{rep:?}");
        assert!(!main.join(".git/worktrees/wt").exists(), "{rep:?}");
    }

    /// #2965, #2968: each keeps it alone.
    #[tokio::test]
    async fn a_locked_worktree_from_before_the_fleet_stays_by_either_reason() {
        let r = rig();
        let main = r.root.parent().unwrap().join("main");
        clone_at(&main);
        let tree = r.pad.join("wt");
        let path = tree.to_str().unwrap();
        sh(&main, &["worktree", "add", "-q", "--detach", path]);
        sh(&tree, &["worktree", "lock", "--reason", "mine", "."]);
        let remove = async || {
            let mut rep = Report::default();
            let trees = [tree.clone()];
            remove_trees(&trees, no_pr, &mut rep).await.map_err(|e| e.1)
        };
        {
            let _line = crate::since::tests::fleet_comes_later();
            assert_eq!(&*remove().await.unwrap_err(), "locked: mine");
            sh(&tree, &["worktree", "unlock", "."]);
            let why = remove().await.unwrap_err();
            assert!(why.contains(Phrase::BeforeFleet.text()), "{why:?}");
        }
        assert!(tree.exists());
        let _line = crate::since::tests::fleet_was_first();
        remove().await.unwrap();
        assert!(!tree.exists());
    }

    /// #3151: asked before the first worktree goes, so neither goes and nothing "failed".
    #[tokio::test]
    async fn one_worktree_from_before_the_fleet_keeps_the_others_of_its_scratchpad() {
        for old in ["one", "two"] {
            let r = rig();
            let main = r.root.parent().unwrap().join("main");
            clone_at(&main);
            let trees = ["one", "two"].map(|n| r.pad.join(n));
            for t in &trees {
                let path = t.to_str().unwrap();
                sh(&main, &["worktree", "add", "-q", "--detach", path]);
            }
            crate::sweep::made_long_ago(&r.pad.join(old));
            let _line = crate::since::tests::fleet_of_ten_days();
            let rep = run(&r, idle()).await;
            assert!(trees.iter().all(|t| t.exists()), "{rep:?}");
            assert!(rep.removed.is_empty(), "{rep:?}");
            assert_eq!(rep.kept[0].0, r.pad.join(old).display().to_string());
            assert_eq!(&*rep.kept[0].2, Phrase::BeforeFleet.text(), "{rep:?}");
            assert_eq!(rep.kept[0].2.class(), crate::sweep::Class::Quiet);
        }
    }

    #[tokio::test]
    async fn files_git_cannot_judge_wait_a_day() {
        let r = rig();
        clone_at(&r.pad.join("a"));
        std::fs::write(r.pad.join("build.log"), "x").unwrap();
        let rep = run(&r, idle()).await;
        assert!(!r.pad.join("a").exists(), "{rep:?}");
        assert!(r.pad.join("build.log").exists(), "{rep:?}");
        assert_eq!(rep.kept[0].2, Phrase::FreshLeftovers.text());
        age(&r.pad);
        let rep = run(&r, idle()).await;
        assert!(!r.pad.exists(), "{rep:?}");
    }

    fn assert_kept(r: &Rig, rep: &Report, why: &str) {
        assert!(r.pad.join("a").exists(), "{rep:?}");
        assert!(rep.kept[0].2.contains(why), "{why}: {rep:?}");
    }

    #[tokio::test]
    async fn a_file_moved_in_with_an_old_mtime_is_fresh() {
        let r = rig();
        let outside = r.root.parent().unwrap().join("report");
        std::fs::write(&outside, "x").unwrap();
        age(&outside);
        age(&r.pad);
        std::fs::rename(&outside, r.pad.join("report")).unwrap();
        let rep = run(&r, idle()).await;
        assert!(r.pad.join("report").exists(), "{rep:?}");
        assert_eq!(rep.kept[0].2, Phrase::FreshLeftovers.text());
    }

    #[tokio::test]
    async fn a_scratchpad_holding_a_keep_stays() {
        let r = rig();
        clone_at(&r.pad.join("a"));
        std::fs::write(r.pad.join(KEEP), "").unwrap();
        age(&r.pad);
        let rep = run(&r, idle()).await;
        assert_kept(&r, &rep, Phrase::KeptByName.text());
        assert!(kept_by_name(&r.pad.join("a")));
    }

    #[tokio::test]
    async fn an_unreadable_session_or_a_missing_transcript_keeps_everything() {
        let r = rig();
        clone_at(&r.pad.join("a"));
        std::fs::write(r.config.join("sessions/2.json"), "{").unwrap();
        let rep = run(&r, idle()).await;
        assert_kept(&r, &rep, "2.json");
        std::fs::remove_file(r.config.join("sessions/2.json")).unwrap();
        session(&r, "");
        std::fs::remove_file(r.config.join("projects/p/sid.jsonl")).unwrap();
        let rep = run(&r, idle()).await;
        assert_kept(&r, &rep, "has no transcript");
    }

    #[test]
    fn a_config_that_does_not_load_proves_no_config_dirs() {
        let r = rig();
        let home = r.root.parent().unwrap();
        let repo = home.join("repo");
        std::fs::create_dir_all(repo.join(".agent-fleet")).unwrap();
        let dirs = |c| crate::transcripts::config_dirs(c, None, home, |_| None);
        assert_eq!(dirs(Ok(vec![repo.clone()])), Ok(vec![home.join(".claude")]));
        let file = repo.join(".agent-fleet/fleet.toml");
        // Host settings only: no profile to ask about.
        std::fs::write(&file, "[repos]\n").unwrap();
        assert_eq!(dirs(Ok(vec![repo.clone()])), Ok(vec![home.join(".claude")]));
        std::fs::write(&file, "[profiles.p]\nkind = \"claude\"\n").unwrap();
        assert!(dirs(Ok(vec![repo.clone()])).is_err(), "no brief: no load");
        std::fs::write(&file, "not toml [").unwrap();
        assert!(dirs(Ok(vec![repo])).is_err());
        assert!(dirs(Err("unreadable".into())).is_err());
    }

    #[tokio::test]
    async fn a_commit_only_a_reflog_holds_keeps_a_clone_and_a_worktree() {
        let lose = |dir: &Path| {
            sh(dir, &["commit", "-q", "--allow-empty", "-m", "lost"]);
            sh(dir, &["reset", "-q", "--hard", "HEAD~1"]);
        };
        let r = rig();
        clone_at(&r.pad.join("a"));
        lose(&r.pad.join("a"));
        let rep = run(&r, idle()).await;
        assert_kept(&r, &rep, Phrase::Reflog.text());

        let r = rig();
        let main = r.root.parent().unwrap().join("main");
        clone_at(&main);
        let tree = r.pad.join("a");
        sh(
            &main,
            &["worktree", "add", "-q", "--detach", tree.to_str().unwrap()],
        );
        lose(&tree);
        let rep = run(&r, idle()).await;
        assert_kept(&r, &rep, Phrase::Reflog.text());
    }

    #[tokio::test]
    async fn a_worktree_outside_a_bare_repository_or_a_borrower_keeps_it() {
        let r = rig();
        let a = r.pad.join("a");
        clone_at(&a);
        let outside = r.root.parent().unwrap().join("outside");
        sh(
            &a,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                outside.to_str().unwrap(),
            ],
        );
        let rep = run(&r, idle()).await;
        assert_kept(&r, &rep, "has linked worktrees");

        let r = rig();
        clone_at(&r.pad.join("a"));
        sh(&r.pad, &["init", "-q", "--bare", "b.git"]);
        let rep = run(&r, idle()).await;
        assert_kept(&r, &rep, "a bare repository");

        let r = rig();
        let a = r.pad.join("a");
        clone_at(&a);
        // Four down from the root, where the clone walk looks, and in no scratchpad.
        let borrower = r.root.join("w/x/y");
        std::fs::create_dir_all(&borrower).unwrap();
        sh(
            &borrower,
            &["clone", "-q", "--shared", a.to_str().unwrap(), "b"],
        );
        let rep = run(&r, idle()).await;
        assert_kept(&r, &rep, "borrows its objects");
    }

    #[tokio::test]
    async fn a_worktree_stopped_in_a_bisect_stays() {
        let r = rig();
        let main = r.root.parent().unwrap().join("main");
        clone_at(&main);
        let tree = r.pad.join("a");
        sh(
            &main,
            &["worktree", "add", "-q", "--detach", tree.to_str().unwrap()],
        );
        sh(&tree, &["bisect", "start"]);
        let rep = run(&r, idle()).await;
        assert_kept(&r, &rep, Phrase::Rebase.text());
    }

    /// A clone at `r.pad/super` with the submodule `s`, both pushed.
    fn with_submodule(r: &Rig) -> PathBuf {
        let remotes = r.root.parent().unwrap();
        let (lib, app) = (remotes.join("lib"), remotes.join("app"));
        clone_at(&lib);
        clone_at(&app);
        let allow = "protocol.file.allow=always";
        let url = |p: &Path| p.to_str().unwrap().to_string();
        sh(
            &app,
            &["-c", allow, "submodule", "add", "-q", &url(&lib), "s"],
        );
        sh(&app, &["commit", "-qm", "sub"]);
        let (from, clone) = (url(&app), r.pad.join("super"));
        let into = ["clone", "-q", "--recurse-submodules", &from, "super"];
        sh(&r.pad, &[&["-c", allow][..], &into].concat());
        clone
    }

    /// `borrower`, a clone whose submodule borrows from the submodule of the clone `lender`,
    /// and whose own objects borrow nothing.
    pub(in crate::sweep) fn borrowing_submodule(remotes: &Path, lender: &Path, borrower: &Path) {
        let (lib, app) = (remotes.join("lib"), remotes.join("app"));
        clone_at(&lib);
        clone_at(&app);
        let allow = "protocol.file.allow=always";
        let add = ["submodule", "add", "-q", lib.to_str().unwrap(), "s"];
        sh(&app, &[&["-c", allow][..], &add].concat());
        sh(&app, &["commit", "-qm", "sub"]);
        for (at, reference) in [
            (lender, None),
            (borrower, Some(lender.join(".git/modules/s"))),
        ] {
            let clone = ["clone", "-q", app.to_str().unwrap(), at.to_str().unwrap()];
            sh(remotes, &clone);
            let mut update = vec!["-c", allow, "submodule", "update", "-q", "--init"];
            let reference = reference.map(|r| r.to_str().unwrap().to_string());
            if let Some(r) = &reference {
                update.extend(["--reference", r]);
            }
            sh(at, &update);
        }
        assert!(!borrower.join(".git/objects/info/alternates").exists());
    }

    #[tokio::test]
    async fn a_clone_another_clones_submodule_borrows_from_stays() {
        // Both sweeps, the borrower inside the lender's root and outside its pad.
        let r = rig();
        let lender = r.pad.join("a");
        let b = r.root.join("s/111122223333/scratchpad/b");
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        borrowing_submodule(r.root.parent().unwrap(), &lender, &b);
        age(&r.pad);
        let mut rep = Report::default();
        super::super::sweep_scratch_clones(&r.root, &[], idle(), no_pr, &mut rep).await;
        assert!(lender.exists(), "{rep:?}");
        let why = |rep: &Report| {
            let lender = lender.display().to_string();
            rep.kept
                .iter()
                .any(|k| lender.starts_with(&k.0) && k.2 == "another clone borrows its objects")
        };
        assert!(why(&rep), "{rep:?}");

        let r = rig();
        let lender = r.pad.join("a");
        let other = r.root.join("s/111122223333/scratchpad");
        std::fs::create_dir_all(&other).unwrap();
        borrowing_submodule(r.root.parent().unwrap(), &lender, &other.join("b"));
        age(&r.pad);
        let rep = run(&r, idle()).await;
        assert!(lender.exists(), "{rep:?}");
        assert!(
            rep.kept
                .iter()
                .any(|k| k.2 == "another clone borrows its objects"),
            "{rep:?}"
        );
    }

    #[tokio::test]
    async fn a_clone_stays_while_what_another_borrows_cannot_be_read() {
        let r = rig();
        let a = r.pad.join("a");
        let b = r.root.join("s/111122223333/scratchpad/b");
        clone_at(&a);
        clone_at(&b);
        std::fs::create_dir_all(b.join(".git/modules")).unwrap();
        std::fs::write(b.join(".git/modules/stray"), "x").unwrap();
        age(&r.pad);
        let mut rep = Report::default();
        super::super::sweep_scratch_clones(&r.root, &[], idle(), no_pr, &mut rep).await;
        assert!(a.exists(), "{rep:?}");
        assert!(rep.kept[0].2.starts_with("unproven"), "{rep:?}");
    }

    #[tokio::test]
    async fn a_pushed_clone_with_a_pushed_submodule_goes() {
        let r = rig();
        let clone = with_submodule(&r);
        let rep = run(&r, idle()).await;
        assert!(!clone.exists(), "{rep:?}");
    }

    #[tokio::test]
    async fn a_pushed_clone_with_a_pushed_nested_submodule_goes() {
        let r = rig();
        let remotes = r.root.parent().unwrap();
        let [leaf, lib, app] = ["leaf", "lib", "app"].map(|n| remotes.join(n));
        for dir in [&leaf, &lib, &app] {
            clone_at(dir);
        }
        let allow = "protocol.file.allow=always";
        for (dir, sub, name) in [(&lib, &leaf, "n"), (&app, &lib, "s")] {
            let add = ["submodule", "add", "-q", sub.to_str().unwrap(), name];
            sh(dir, &[&["-c", allow][..], &add].concat());
            sh(dir, &["commit", "-qm", "sub"]);
        }
        let (from, clone) = (app.to_str().unwrap(), r.pad.join("super"));
        let into = ["clone", "-q", "--recurse-submodules", from, "super"];
        sh(&r.pad, &[&["-c", allow][..], &into].concat());
        assert!(clone.join("s/n/.git").is_file());
        age(&r.pad);
        let mut rep = Report::default();
        super::super::sweep_scratch_clones(&r.root, &[], idle(), no_pr, &mut rep).await;
        assert!(!clone.exists(), "{rep:?}");
    }

    #[tokio::test]
    async fn a_submodules_work_keeps_its_clone_and_is_named() {
        for dirty in [true, false] {
            let r = rig();
            let clone = with_submodule(&r);
            let inner = clone.join("s");
            if dirty {
                std::fs::write(inner.join("f"), "x").unwrap();
            } else {
                sh(&inner, &["commit", "-q", "--allow-empty", "-m", "local"]);
            }
            age(&r.pad);
            let rep = run(&r, idle()).await;
            assert!(clone.exists(), "{rep:?}");
            assert_eq!(rep.kept[0].0, clone.display().to_string(), "{rep:?}");
            let why = if dirty {
                Phrase::Uncommitted
            } else {
                Phrase::Unpushed
            };
            assert_eq!(rep.kept[0].2, format!("submodule s: {}", why.text()));
            assert!(
                rep.kept[0].2.class() == super::super::Class::Work,
                "{rep:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_submodule_checkout_without_its_clone_stays_unproven() {
        let r = rig();
        let gitdir = r.root.parent().unwrap().join("app/.git/modules/s");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::create_dir_all(r.pad.join("s")).unwrap();
        let pointer = format!("gitdir: {}\n", gitdir.display());
        std::fs::write(r.pad.join("s/.git"), pointer).unwrap();
        age(&r.pad);
        let rep = run(&r, idle()).await;
        assert!(r.pad.join("s").exists(), "{rep:?}");
        assert!(rep.kept[0].2.starts_with("unproven"), "{rep:?}");
    }

    /// The super's `git worktree list` does not show a submodule's worktrees: both sweeps
    /// keep the clone for one outside it, also when the submodule is deinited.
    #[tokio::test]
    async fn a_submodules_worktree_outside_keeps_the_clone() {
        for deinit in [false, true] {
            let r = rig();
            let clone = with_submodule(&r);
            let outside = r.root.parent().unwrap().join("outside");
            let add = ["worktree", "add", "-q", "--detach"];
            sh(
                &clone.join("s"),
                &[&add[..], &[outside.to_str().unwrap()]].concat(),
            );
            if deinit {
                sh(&clone, &["submodule", "deinit", "-q", "-f", "s"]);
            }
            age(&r.pad);
            let why = if deinit {
                "submodule s: not checked out"
            } else {
                "submodule s: has linked worktrees"
            };
            let rep = run(&r, idle()).await;
            assert!(clone.exists(), "{rep:?}");
            assert_eq!(rep.kept[0].2, why, "{rep:?}");
            let mut rep = Report::default();
            super::super::sweep_scratch_clones(&r.root, &[], idle(), no_pr, &mut rep).await;
            assert!(clone.exists(), "{rep:?}");
            assert_eq!(rep.kept[0].2, why, "{rep:?}");
        }
    }

    /// A submodule that keeps its git dir in its checkout, not under the super's `modules/`.
    #[tokio::test]
    async fn an_embedded_submodules_worktree_outside_keeps_the_clone() {
        let r = rig();
        let clone = with_submodule(&r);
        let inner = clone.join("s");
        std::fs::remove_file(inner.join(".git")).unwrap();
        std::fs::rename(clone.join(".git/modules/s"), inner.join(".git")).unwrap();
        // From the clone: in `s`, git would first follow the stale path.
        let unset = [
            "config",
            "--file",
            "s/.git/config",
            "--unset",
            "core.worktree",
        ];
        sh(&clone, &unset);
        let outside = r.root.parent().unwrap().join("outside");
        let add = ["worktree", "add", "-q", "--detach"];
        sh(&inner, &[&add[..], &[outside.to_str().unwrap()]].concat());
        age(&r.pad);
        let rep = run(&r, idle()).await;
        assert!(clone.exists(), "{rep:?}");
        let mut rep = Report::default();
        super::super::sweep_scratch_clones(&r.root, &[], idle(), no_pr, &mut rep).await;
        assert!(clone.exists(), "{rep:?}");
        let why = "submodule s: keeps its git dir in its checkout";
        assert_eq!(rep.kept[0].2, why, "{rep:?}");
    }

    /// A nested submodule deinited inside an embedded one: its only copy is under that one's
    /// own `.git/modules`, and both sweeps keep the clone for it.
    #[tokio::test]
    async fn a_deinited_submodule_of_an_embedded_one_keeps_the_clone() {
        let r = rig();
        let clone = with_submodule(&r);
        let inner = clone.join("s");
        std::fs::remove_file(inner.join(".git")).unwrap();
        std::fs::rename(clone.join(".git/modules/s"), inner.join(".git")).unwrap();
        let unset = [
            "config",
            "--file",
            "s/.git/config",
            "--unset",
            "core.worktree",
        ];
        sh(&clone, &unset);
        let leaf = r.root.parent().unwrap().join("leaf");
        clone_at(&leaf);
        let allow = "protocol.file.allow=always";
        let add = ["submodule", "add", "-q", leaf.to_str().unwrap(), "n"];
        sh(&inner, &[&["-c", allow][..], &add].concat());
        // `s` and the clone record it, and both commits are on a remote ref.
        for dir in [&inner, &clone] {
            sh(dir, &["commit", "-qam", "n"]);
            sh(dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        }
        sh(
            &inner.join("n"),
            &["commit", "-q", "--allow-empty", "-m", "only here"],
        );
        sh(&inner, &["submodule", "deinit", "-q", "-f", "n"]);
        age(&r.pad);
        let mut rep = Report::default();
        super::super::sweep_scratch_clones(&r.root, &[], idle(), no_pr, &mut rep).await;
        assert!(clone.exists(), "{rep:?}");
        let rep = run(&r, idle()).await;
        assert!(clone.exists(), "{rep:?}");
        // A forced worktree removal asks the same of its tree.
        assert!(crate::retire::repos_pushed(&clone, false).is_err());
    }

    /// Only the standard layout goes: each other one keeps the clone and says why.
    #[tokio::test]
    async fn every_other_submodule_layout_keeps_the_clone() {
        use super::super::Class;
        type Change = fn(&Rig, &Path);
        let layouts: [(Change, &str, Class); 8] = [
            (
                |_, c| sh(c, &["submodule", "deinit", "-q", "-f", "s"]),
                "submodule s: not checked out",
                Class::Plain,
            ),
            (
                |_, c| {
                    sh(c, &["rm", "-q", "s"]);
                    sh(c, &["commit", "-qam", "rm"]);
                    sh(c, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
                },
                "module s is not checked out",
                Class::Plain,
            ),
            (
                |_, c| {
                    std::fs::remove_file(c.join("s/.git")).unwrap();
                    std::fs::rename(c.join(".git/modules/s"), c.join("s/.git")).unwrap();
                    let at = "s/.git/config";
                    sh(c, &["config", "--file", at, "--unset", "core.worktree"]);
                },
                "submodule s: keeps its git dir in its checkout",
                Class::Plain,
            ),
            (
                |r, c| {
                    let away = r.root.parent().unwrap().join("away");
                    std::fs::rename(c.join(".git/modules/s"), &away).unwrap();
                    let at = away.join("config");
                    let at = at.to_str().unwrap();
                    sh(c, &["config", "--file", at, "--unset", "core.worktree"]);
                    let pointer = format!("gitdir: {}\n", away.display());
                    std::fs::write(c.join("s/.git"), pointer).unwrap();
                },
                "submodule s: its git dir is not under the clone's modules",
                Class::Plain,
            ),
            (
                |_, c| {
                    std::fs::write(c.join("s/f"), "x").unwrap();
                    sh(&c.join("s"), &["stash", "push", "-q", "-u"]);
                },
                "submodule s: has a stash",
                Class::Work,
            ),
            (
                |_, c| {
                    let inner = c.join("s");
                    sh(&inner, &["commit", "-q", "--allow-empty", "-m", "l"]);
                    sh(&inner, &["reset", "-q", "--hard", "HEAD~1"]);
                },
                "submodule s: only a reflog holds",
                Class::Work,
            ),
            (
                |_, c| std::fs::write(c.join(".git/modules/s/BISECT_LOG"), "").unwrap(),
                "submodule s: a rebase or bisect in progress",
                Class::Work,
            ),
            (
                |_, c| {
                    std::fs::write(c.join(".git/modules/s/info/exclude"), ".env\n").unwrap();
                    std::fs::write(c.join("s/.env"), "x").unwrap();
                },
                "submodule s: has ignored files. Seen now: no connected checkout on this host has its remote",
                Class::Work,
            ),
        ];
        for (change, why, class) in layouts {
            let r = rig();
            let clone = with_submodule(&r);
            change(&r, &clone);
            age(&r.pad);
            let mut rep = Report::default();
            super::super::sweep_scratch_clones(&r.root, &[], idle(), no_pr, &mut rep).await;
            assert!(clone.exists(), "{why}: {rep:?}");
            assert_eq!(rep.kept[0].2, why, "{rep:?}");
            assert_eq!(rep.kept[0].2.class(), class, "{why}");
        }
    }

    /// #3301: a worktree in an ended session's scratchpad that a person keeps holds it.
    #[tokio::test]
    async fn a_scratchpad_with_a_tree_a_person_kept_stays() {
        let r = rig();
        let repo = r.root.parent().unwrap().join("connected");
        clone_at(&repo);
        let tree = r.pad.join("tree");
        let at = tree.to_str().unwrap();
        sh(&repo, &["worktree", "add", "-q", "--detach", at]);
        age(&r.pad);
        age(&repo.join(".git/worktrees"));
        let sweep = async |kept: crate::worktree::Kept| {
            let mut rep = Report::default();
            let (configs, repos) = (std::slice::from_ref(&r.config), [repo.clone()]);
            sweep_scratchpads(&r.root, configs, &repos, &kept, idle(), no_pr, &mut rep).await;
            rep
        };
        let real = crate::scan::real(at);
        let rep = sweep(Ok([real].into())).await;
        assert!(tree.exists(), "{rep:?}");
        assert_eq!(rep.kept[0].2, Phrase::KeptByAnswer.text(), "{rep:?}");
        let rep = sweep(Err(anyhow::anyhow!("torn"))).await;
        assert!(tree.exists() && rep.kept[0].2.contains("torn"), "{rep:?}");
        let rep = sweep(NONE_KEPT).await;
        assert!(!tree.exists(), "{rep:?}");
    }
}
