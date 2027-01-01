//! #1477: what ended agents left directly under `/tmp` and `$TMPDIR`. On Linux `/tmp` is often
//! a tmpfs, so these sit in memory. A person's files lie there too, and no name tells them apart
//! (#3132): only a folder of git clones and worktrees goes, once nothing in it was written for
//! `IDLE` and no process holds it. Each is judged as a scratchpad's is (#1402), so unique work
//! keeps it at any age; so does anything that lies beside them.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::scratchpad::{Found, KEEP, lends, prove, refused, remove_trees, walk};
use super::{Keep, Phrase, PrHead, Prober, Report, gone, rest};

const IDLE: Duration = Duration::from_secs(4 * 24 * 3600);

const BESIDE: &str = "holds files beside its clones and worktrees";
const CHANGED: &str = "changed since the proof";
const UNWRITTEN: &str = "its removal could not be written down";
const HALF: &str = "a removal stopped half way here, and the rest is not finished";

/// What the pass is given besides the entries.
pub struct Around<'a, 'k> {
    /// The user whose leftovers go.
    pub uid: u32,
    /// An entry that is, or holds, one of these is not a leftover and is passed over.
    pub protected: &'a [PathBuf],
    /// Clones elsewhere that may borrow a leftover's objects.
    pub others: &'a [PathBuf],
    /// Where what goes is written down.
    pub data_dir: &'a Path,
    /// A folder that holds a tree a person keeps stays.
    pub(crate) kept: super::Answers<'k>,
}

/// The temp dirs the pass looks in, canonical.
pub fn tmp_roots() -> Vec<PathBuf> {
    if cfg!(test) {
        // A test's host sweep never reads, much less removes from, the real `/tmp`.
        return Vec::new();
    }
    roots_unless_moved(std::env::var_os("AGENT_FLEET_SCRATCH_ROOT"))
}

/// None for a host whose scratch root is moved (`transcripts::scratch_root`): a throwaway host
/// sweeps no real `/tmp` either.
fn roots_unless_moved(scratch: Option<std::ffi::OsString>) -> Vec<PathBuf> {
    if scratch.is_some_and(|r| !r.is_empty()) {
        return Vec::new();
    }
    let mut out: Vec<PathBuf> =
        roots_in(crate::platform::FACTS.tmpdir_is_apps, &std::env::temp_dir())
            .iter()
            .filter_map(|p| std::fs::canonicalize(p).ok())
            .collect();
    out.sort();
    out.dedup();
    out
}

/// `/tmp`, and `$TMPDIR` unless it is the system's per-user dir: on macOS `/var/folders/.../T`
/// is where other apps keep files they leave untouched for days and still need.
fn roots_in(is_apps: bool, tmpdir: &Path) -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from("/tmp")];
    let system = ["/var/folders", "/private/var/folders"];
    if !is_apps && !system.iter().any(|d| tmpdir.starts_with(d)) {
        out.push(tmpdir.to_path_buf());
    }
    out
}

/// The first thing under `top` that lies in none of the clones and worktrees of `found`, which are
/// all a proof reads, named from `top`. A symlink counts; an empty folder does not, as nothing is
/// lost with it. `top` may be the folder that was walked, moved aside.
fn beside(top: &Path, found: &Found) -> std::io::Result<Option<PathBuf>> {
    fn first(top: &Path, dir: &Path, read: &[&Path]) -> std::io::Result<Option<PathBuf>> {
        if read.contains(&dir) {
            return Ok(None);
        }
        let entries: Result<Vec<_>, _> = std::fs::read_dir(top.join(dir))?.collect();
        let mut entries = entries?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let at = dir.join(e.file_name());
            if !e.file_type()?.is_dir() {
                return Ok(Some(at));
            }
            if let Some(at) = first(top, &at, read)? {
                return Ok(Some(at));
            }
        }
        Ok(None)
    }
    let repos = found.clones.iter().chain(&found.trees);
    let read: Vec<&Path> = repos
        .filter_map(|r| r.strip_prefix(&found.top).ok())
        .collect();
    first(top, Path::new(""), &read)
}

/// Whether a filesystem holding one of `roots` is in memory and over half full: disk pressure,
/// though it is far from the disk floor.
pub fn memory_full(
    roots: &[PathBuf],
    fs: impl Fn(&Path) -> Option<(u64, u64, u64)>,
    in_memory: fn(&Path) -> bool,
) -> bool {
    roots
        .iter()
        .any(|r| in_memory(r) && fs(r).is_some_and(|(_, free, total)| free < total / 2))
}

/// Remove the old leftovers directly under `roots`.
pub async fn sweep_tmp(
    roots: &[PathBuf],
    around: &Around<'_, '_>,
    probe: Prober,
    pr_head: PrHead,
    rep: &mut Report,
) {
    let Around {
        uid,
        protected,
        others,
        ..
    } = *around;
    let protected: Vec<PathBuf> = protected
        .iter()
        .flat_map(|p| [Some(p.clone()), std::fs::canonicalize(p).ok()])
        .flatten()
        .collect();
    let mut entries = Vec::new();
    for root in roots {
        let listed = std::fs::read_dir(root).into_iter().flatten().flatten();
        for path in listed.map(|e| e.path()) {
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            // Another user's, a socket, a pipe, a device or a link: never touched.
            if meta.uid() != uid || !(meta.is_dir() || meta.is_file()) {
                continue;
            }
            if protected.iter().any(|p| p.starts_with(&path)) {
                continue;
            }
            entries.push((path, meta));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    // #3152: what is left of an earlier removal is finished, not judged anew.
    let rests = rest::open(around.data_dir);
    let mut others_of = Vec::new();
    for (path, meta) in entries {
        match rests.iter().find(|r| r.aside == path && r.is_there()) {
            Some(rest) => finish(rest, around.data_dir, probe, rep).await,
            None => others_of.push((path, meta)),
        }
    }
    let walked: Vec<_> = others_of
        .into_iter()
        .map(|(path, meta)| {
            let mut found = Found::new(uid);
            let walked = if meta.is_dir() {
                walk(&path, &mut found)
            } else {
                found.newest = meta.modified().ok();
                Ok(())
            };
            (path, meta.is_dir(), found, walked)
        })
        .collect();
    let mut clones = others.to_vec();
    clones.extend(walked.iter().flat_map(|w| w.2.clones.clone()));
    let mut first = super::proof::Prover::new(others, pr_head);
    for (path, is_dir, found, walk_result) in walked {
        // A socket or another user's file inside: not the fleet's to judge, nor to report.
        if found.foreign {
            continue;
        }
        let why = match walk_result {
            Err((_, why)) => Some(why),
            Ok(()) => judge(&path, is_dir, &found, &clones, &mut first, probe, pr_head).await,
        };
        let size = super::measured_sizes(&path).await;
        let bytes = size.disk;
        if let Some(why) = why {
            rep.keep(path.display().to_string(), size.held, why);
            continue;
        }
        match remove(&path, bytes, around, probe, pr_head).await {
            Ok(()) => took(rep, &path, &size),
            Err(stopped) => {
                let Stopped { why, went, left } = *stopped;
                // Counted here only: a folder that went whole held its worktrees.
                rep.absorb(went);
                let held = super::measured_sizes(&left).await.held;
                rep.keep(left.display().to_string(), held, why);
            }
        }
    }
}

/// Counts and says what went.
fn took(rep: &mut Report, path: &Path, size: &crate::tmpdir::Sizes) {
    let bytes = size.disk;
    if rep.took(path, bytes) {
        rep.measured += size.measured();
        rep.cleared.add(None, crate::cleared::TEMPORARY, bytes);
    }
    let at = path.display().to_string();
    eprintln!("agent-fleet host: removed {at} ({bytes} bytes)");
    rep.removed
        .push(format!("{at} ({})", super::size_said(&at, bytes)));
}

/// Deletes `rest`, or says why it stays.
async fn finish(rest: &rest::Rest, data_dir: &Path, probe: Prober, rep: &mut Report) {
    let size = super::measured_sizes(&rest.aside).await;
    let why = match rest.delete(data_dir, probe).await {
        Ok(true) => {
            gone::Going::of(data_dir, rest).end(gone::End::Gone);
            return took(rep, &rest.aside, &size);
        }
        Ok(false) => Keep::plain("in use"),
        Err(e) => Keep::plain(HALF).seen_now(&e),
    };
    let held = super::measured_sizes(&rest.aside).await.held;
    rep.keep(rest.aside.display().to_string(), held, why);
}

fn old(found: &Found) -> bool {
    found
        .newest
        .is_some_and(|t| SystemTime::now().duration_since(t).unwrap_or_default() >= IDLE)
}

/// Why `path` stays, or `None` when it may go.
async fn judge(
    path: &Path,
    is_dir: bool,
    found: &Found,
    clones: &[PathBuf],
    first: &mut super::proof::Prover,
    probe: Prober,
    pr_head: PrHead,
) -> Option<Keep> {
    if is_dir && !matches!(path.join(KEEP).try_exists(), Ok(false)) {
        return Some(Keep::quiet(Phrase::KeptByName.text()));
    }
    if let Some(why) = super::folder_before_fleet(path) {
        return Some(why);
    }
    let has_repo = !found.clones.is_empty() || !found.trees.is_empty();
    if !old(found) {
        let fresh = Keep::plain("written in the last 4 days");
        return Some(if has_repo { fresh } else { fresh.loose() });
    }
    if !has_repo {
        return Some(Keep::plain("nothing marks it as an agent's work").loose());
    }
    match probe(path).await {
        Err(e) => return Some(Keep::unproven(e)),
        Ok(p) if !p.holders.is_empty() => return Some(Keep::plain("in use")),
        Ok(_) => {}
    }
    if is_dir && let Some(why) = lends(path, clones) {
        return Some(why);
    }
    // Unique work is said before what lies beside it: it is what a person must hear of.
    if let Err((_, why)) = prove(path, found, first, pr_head).await {
        return Some(why);
    }
    if let Some((_, why)) = refused(found) {
        return Some(why);
    }
    match beside(path, found) {
        Err(e) => Some(Keep::unproven(e)),
        Ok(Some(at)) => Some(Keep::plain(BESIDE).seen_here(&at.display().to_string())),
        Ok(None) => None,
    }
}

/// A removal that did not take all of `path`.
struct Stopped {
    why: Keep,
    /// The worktrees that went before it stopped.
    went: Report,
    /// Where the rest is.
    left: PathBuf,
}

/// Remove `path` of `bytes`, proven by `judge`. The PR lookups take time: it is walked and proven
/// again. It is written down (`gone`) before anything of it goes.
async fn remove(
    path: &Path,
    bytes: u64,
    around: &Around<'_, '_>,
    probe: Prober,
    pr_head: PrHead,
) -> Result<(), Box<Stopped>> {
    let whole = |why| {
        Box::new(Stopped {
            why,
            went: Report::default(),
            left: path.to_path_buf(),
        })
    };
    let mut again = Found::new(around.uid);
    if walk(path, &mut again).is_err()
        || again.foreign
        || !old(&again)
        || prove(
            path,
            &again,
            &mut super::proof::Prover::new(around.others, pr_head),
            pr_head,
        )
        .await
        .is_err()
        || refused(&again).is_some()
        || !matches!(beside(path, &again), Ok(None))
    {
        return Err(whole(Keep::plain(CHANGED)));
    }
    let repos = gone::repos(&again).await.map_err(whole)?;
    // Those questions take time too: what is written down is what goes.
    let mut last = Found::new(around.uid);
    if walk(path, &mut last).is_err() || !last.same_as(&again) {
        return Err(whole(Keep::plain(CHANGED)));
    }
    if let Some((_, why)) = super::kept_by_person(&again.trees, around.kept).await {
        return Err(whole(why));
    }
    let mut going = gone::begin(around.data_dir, path, &again, bytes, &repos)
        .map_err(|e| whole(Keep::plain(UNWRITTEN).seen_now(&e.to_string())))?;
    // Worktrees first, through git, so no repository elsewhere keeps a dead registration.
    let mut went = Report::default();
    let why = match remove_trees(&again.trees, pr_head, &mut went).await {
        Err((_, why)) => Some(why),
        Ok(()) if !path.exists() => None,
        Ok(()) => {
            // Asked before the folder is moved aside and again after: nothing new can reach it
            // then.
            let still = |p: &Path| match beside(p, &again) {
                Ok(None) => Ok(()),
                _ => Err(CHANGED.to_string()),
            };
            match crate::cache::remove_unused_while(path, probe, still, &mut going).await {
                Ok(Some(_)) => None,
                Ok(None) => Some(Keep::plain("in use")),
                Err(e) if e == CHANGED => Some(Keep::plain(CHANGED)),
                Err(e) => Some(Keep::unproven(e)),
            }
        }
    };
    let Some(why) = why else {
        going.end(gone::End::Gone);
        return Ok(());
    };
    let aside = crate::cache::aside(path).filter(|a| a.exists() && !path.exists());
    let left = aside.unwrap_or_else(|| path.to_path_buf());
    let said = why.to_string();
    let trees: Vec<String> = again
        .trees
        .iter()
        .filter(|t| !left.join(t.strip_prefix(path).unwrap_or(t)).exists())
        .map(|t| t.display().to_string())
        .collect();
    going.end(if trees.is_empty() && left == path {
        gone::End::Stayed { why: said }
    } else {
        gone::End::Partly {
            went: &trees,
            left: &left,
            why: said,
        }
    });
    Err(Box::new(Stopped { why, went, left }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::scan::Probe;

    #[test]
    fn a_host_with_a_moved_scratch_root_sweeps_no_real_tmp() {
        // Names the roots only: nothing in them is read.
        let tmp = std::fs::canonicalize("/tmp").unwrap();
        assert!(roots_unless_moved(Some("/elsewhere".into())).is_empty());
        assert!(roots_unless_moved(None).contains(&tmp));
        assert!(roots_unless_moved(Some("".into())).contains(&tmp));
    }

    fn sh(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            // No detached maintenance: its files vanish under `age`.
            .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    /// A clean clone at `dir` whose one commit is on a remote ref.
    pub(crate) fn clone_at(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        sh(dir, &["init", "-q", "-b", "main"]);
        sh(dir, &["commit", "-q", "--allow-empty", "-m", "c"]);
        sh(dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    }

    pub(crate) fn age(p: &Path) {
        let meta = std::fs::symlink_metadata(p).unwrap();
        if meta.is_dir() {
            for e in std::fs::read_dir(p).unwrap() {
                age(&e.unwrap().path());
            }
        }
        if meta.is_dir() || meta.is_file() {
            let t = SystemTime::now() - IDLE * 2;
            std::fs::File::open(p).unwrap().set_modified(t).unwrap();
        } else if meta.is_symlink() {
            // Its own time, not that of what it names.
            let mut touch = std::process::Command::new("touch");
            let at = touch.args(["-h", "-t", "202001010000"]).arg(p).status();
            assert!(at.unwrap().success());
        }
    }

    fn root() -> (tempfile::TempDir, PathBuf, u32) {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let uid = std::fs::metadata(&root).unwrap().uid();
        (tmp, root, uid)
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

    async fn run(root: &Path, uid: u32, protected: &[PathBuf], probe: Prober) -> Report {
        let data = tempfile::tempdir().unwrap();
        run_in(data.path(), root, uid, protected, probe, no_pr).await
    }

    async fn run_in(
        data_dir: &Path,
        root: &Path,
        uid: u32,
        protected: &[PathBuf],
        probe: Prober,
        pr_head: PrHead,
    ) -> Report {
        let mut rep = Report::default();
        let around = Around {
            uid,
            protected,
            others: &[],
            data_dir,
            kept: crate::sweep::tests::NONE_KEPT,
        };
        sweep_tmp(&[root.to_path_buf()], &around, probe, pr_head, &mut rep).await;
        rep
    }

    #[tokio::test]
    async fn a_clone_another_clones_submodule_borrows_from_stays() {
        let (_tmp, root, uid) = root();
        let remotes = tempfile::tempdir().unwrap();
        let (lender, borrower) = (root.join("a"), root.join("b"));
        crate::sweep::scratchpad::tests::borrowing_submodule(remotes.path(), &lender, &borrower);
        age(&root);
        let rep = run(&root, uid, &[], idle()).await;
        assert!(lender.exists(), "{rep:?}");
        assert!(
            rep.kept
                .iter()
                .any(|k| k.2 == "another clone borrows its objects"),
            "{rep:?}"
        );
    }

    /// A linked worktree at `tree` of the clone `repo`, clean and with nothing of its own.
    pub(crate) fn tree_at(repo: &Path, tree: &Path) {
        let tree = tree.to_str().unwrap();
        sh(repo, &["worktree", "add", "-q", "--detach", tree, "HEAD"]);
    }

    fn why(rep: &Report, path: &Path) -> String {
        let path = path.display().to_string();
        let kept = rep.kept.iter().find(|k| k.0 == path);
        kept.map(|k| k.2.to_string()).unwrap_or_default()
    }

    /// #3132: a name proves nothing, the fleet's own neither, on an entry or inside one.
    #[tokio::test]
    async fn no_name_makes_an_entry_an_agents() {
        let (_tmp, root, uid) = root();
        let files = [
            "report-2024.pdf",
            "pr12.diff",
            "issue12-notes.md",
            "agent-fleet-notes.md",
            "taxes-2024/return.pdf",
            // The user id, as other programs name their folders.
            "app-501/state",
            "holiday/agent-fleet-notes.md",
            "holiday/.agent-fleet/x",
            "unknown",
        ];
        for f in files {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), "x").unwrap();
        }
        age(&root);
        let rep = run(&root, uid, &[], idle()).await;
        let gone: Vec<_> = files.iter().filter(|f| !root.join(f).exists()).collect();
        assert!(gone.is_empty(), "went: {gone:?}");
        assert!(rep.removed.is_empty(), "{rep:?}");
        for entry in ["report-2024.pdf", "taxes-2024", "holiday"] {
            let said = why(&rep, &root.join(entry));
            assert_eq!(said, "nothing marks it as an agent's work", "{entry}");
        }
    }

    /// #3132: the proof reads clones and worktrees, so only they may go: whatever lies beside
    /// them keeps the folder whole.
    #[tokio::test]
    async fn a_folder_with_anything_beside_its_clones_stays_whole() {
        let (_tmp, root, uid) = root();
        let repo = tempfile::tempdir().unwrap();
        clone_at(repo.path());
        clone_at(&root.join("beside/clone"));
        std::fs::write(root.join("beside/report.docx"), "x").unwrap();
        clone_at(&root.join("deep/clone"));
        std::fs::create_dir_all(root.join("deep/a/b")).unwrap();
        std::fs::write(root.join("deep/a/b/letter.txt"), "x").unwrap();
        clone_at(&root.join("link/clone"));
        std::os::unix::fs::symlink("/elsewhere", root.join("link/to")).unwrap();
        std::fs::create_dir(root.join("tree")).unwrap();
        tree_at(repo.path(), &root.join("tree/wt"));
        std::fs::write(root.join("tree/notes.md"), "x").unwrap();
        age(&root);
        let rep = run(&root, uid, &[], idle()).await;
        let gone: Vec<_> = ["beside", "deep", "link", "tree"]
            .into_iter()
            .filter(|e| !root.join(e).exists())
            .collect();
        assert!(gone.is_empty(), "went: {gone:?}");
        for (entry, inside, seen) in [
            ("beside", "clone/.git", "report.docx"),
            ("deep", "clone/.git", "a/b/letter.txt"),
            ("link", "clone/.git", "to"),
            ("tree", "wt/.git", "notes.md"),
        ] {
            let at = root.join(entry);
            assert!(at.join(inside).exists(), "{entry}: {rep:?}");
            assert!(at.join(seen).symlink_metadata().is_ok(), "{entry}: {rep:?}");
            assert_eq!(why(&rep, &at), format!("{BESIDE}. Seen now: {seen}"));
        }
        assert!(rep.removed.is_empty(), "{rep:?}");
        let code = crate::sweep::kept_code(&rep.kept[0].2);
        assert_eq!(code, "holds_files_beside_its_clones_and_worktrees");
    }

    #[tokio::test]
    async fn proven_clones_and_worktrees_go_unique_work_stays() {
        let (_tmp, root, uid) = root();
        let repo = tempfile::tempdir().unwrap();
        clone_at(repo.path());
        clone_at(&root.join("clean"));
        tree_at(repo.path(), &root.join("wt"));
        // Folders that hold nothing do not keep one.
        clone_at(&root.join("both/clone"));
        tree_at(repo.path(), &root.join("both/wt"));
        std::fs::create_dir_all(root.join("both/empty/deeper")).unwrap();
        clone_at(&root.join("dirty"));
        std::fs::write(root.join("dirty/f"), "x").unwrap();
        // Unique work is what a person must hear of, before a file beside it.
        clone_at(&root.join("unpushed/clone"));
        std::fs::write(root.join("unpushed/f"), "x").unwrap();
        let args = ["commit", "-q", "--allow-empty", "-m", "local"];
        sh(&root.join("unpushed/clone"), &args);
        age(&root);
        clone_at(&root.join("new"));

        let rep = run(&root, uid, &[], idle()).await;
        for gone in ["clean", "wt", "both"] {
            assert!(!root.join(gone).exists(), "{gone}: {rep:?}");
        }
        for stays in ["dirty", "unpushed", "new"] {
            assert!(root.join(stays).exists(), "{stays}: {rep:?}");
        }
        let why = |name: &str| why(&rep, &root.join(name));
        assert_eq!(why("dirty"), "dirty. Seen now: 1 untracked file: f");
        assert_eq!(why("unpushed"), Phrase::Unpushed.text());
        assert_eq!(why("new"), "written in the last 4 days");
    }

    /// A clone in another: what lies beside the inner one lies in the outer, whose own proof
    /// reads it.
    #[tokio::test]
    async fn a_file_beside_a_clone_nested_in_another_keeps_both() {
        let (_tmp, root, uid) = root();
        for (name, ignored) in [("plain", false), ("ignored", true)] {
            let outer = root.join(name);
            clone_at(&outer);
            if ignored {
                std::fs::write(outer.join(".git/info/exclude"), "sub/\n").unwrap();
            }
            clone_at(&outer.join("sub/inner"));
            std::fs::write(outer.join("sub/report.docx"), "x").unwrap();
        }
        age(&root);
        let rep = run(&root, uid, &[], idle()).await;
        for name in ["plain", "ignored"] {
            let outer = root.join(name);
            assert!(outer.join("sub/report.docx").exists(), "{rep:?}");
            assert!(outer.join("sub/inner/.git").exists(), "{rep:?}");
        }
    }

    /// A folder is proven again right before it goes: written, opened or given a file
    /// meanwhile, it stays.
    #[tokio::test]
    async fn a_folder_is_read_and_probed_again_before_it_goes() {
        type Asked<'a> = std::pin::Pin<Box<dyn Future<Output = Result<Probe, String>> + Send + 'a>>;
        fn written(p: &Path) -> Asked<'_> {
            Box::pin(async move {
                let dir = std::fs::File::open(p).unwrap();
                dir.set_modified(SystemTime::now()).unwrap();
                Ok(Probe::default())
            })
        }
        /// A file that looks old comes when the pass asks for the `N`th time who holds the folder:
        /// at 2 it has its name still, at 3 it is moved aside.
        fn given_a_file<const N: usize>(p: &Path) -> Asked<'_> {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static ASKED: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
            Box::pin(async move {
                if ASKED[N].fetch_add(1, Ordering::SeqCst) + 1 == N {
                    std::fs::write(p.join("late.txt"), "x").unwrap();
                    age(p);
                }
                Ok(Probe::default())
            })
        }
        fn opened(_: &Path) -> Asked<'_> {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static ASKED: AtomicUsize = AtomicUsize::new(0);
            let holders = match ASKED.fetch_add(1, Ordering::SeqCst) {
                0 => vec![],
                _ => vec![1],
            };
            Box::pin(async {
                Ok(Probe {
                    holders,
                    unseen: vec![],
                })
            })
        }
        let (_tmp, root, uid) = root();
        clone_at(&root.join("a/clone"));
        for (probe, said, comes) in [
            (written as Prober, "changed since the proof", false),
            (opened as Prober, "in use", false),
            (given_a_file::<2> as Prober, "changed since the proof", true),
            (given_a_file::<3> as Prober, "changed since the proof", true),
        ] {
            age(&root);
            let rep = run(&root, uid, &[], probe).await;
            assert!(root.join("a/clone/.git").exists(), "{rep:?}");
            assert_eq!(why(&rep, &root.join("a")), said, "{rep:?}");
            let late = root.join("a/late.txt");
            let came = late.exists();
            assert_eq!(came, comes, "{rep:?}");
            if came {
                std::fs::remove_file(late).unwrap();
            }
        }
    }

    type Yes<'a> = std::pin::Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>>;

    /// A root and a data dir, `tmp` and `data` of one folder, so that a probe finds the data dir.
    fn root_and_data() -> (tempfile::TempDir, PathBuf, PathBuf, u32) {
        let (tmp, base, uid) = root();
        let (at, data) = (base.join("tmp"), base.join("data"));
        std::fs::create_dir(&at).unwrap();
        std::fs::create_dir(&data).unwrap();
        (tmp, at, data, uid)
    }

    /// A folder `x` under `at` of two worktrees, each with a commit of its own on no remote.
    fn two_trees(repos: &Path, at: &Path) -> PathBuf {
        let (repo, x) = (repos.join("repo"), at.join("x"));
        clone_at(&repo);
        std::fs::create_dir(&x).unwrap();
        for name in ["one", "two"] {
            let tree = x.join(name);
            tree_at(&repo, &tree);
            std::fs::write(tree.join("f"), vec![7; 300_000]).unwrap();
            sh(&tree, &["add", "f"]);
            sh(&tree, &["commit", "-q", "-m", name]);
        }
        age(at);
        x
    }

    /// #3133: what went of an entry that did not go whole is said, once, wherever it is said.
    #[tokio::test]
    async fn an_entry_that_goes_only_partly_says_what_went() {
        /// The commits are in a pull request until one of the two trees is gone.
        fn while_both<'a>(tree: &'a Path, _: &'a str) -> Yes<'a> {
            let x = tree.parent().unwrap();
            let both = x.join("one").exists() && x.join("two").exists();
            Box::pin(async move { Ok(both) })
        }
        let (_tmp, at, data, uid) = root_and_data();
        let repos = tempfile::tempdir().unwrap();
        let x = two_trees(repos.path(), &at);
        let before = crate::sweep::measured_sizes(&x).await;
        let rep = run_in(&data, &at, uid, &[], idle(), while_both).await;
        let (went, left): (Vec<_>, Vec<_>) = ["one", "two"]
            .map(|n| x.join(n).display().to_string())
            .into_iter()
            .partition(|t| !Path::new(t).exists());
        assert_eq!((went.len(), left.len()), (1, 1), "{rep:?}");
        assert_eq!(rep.removed.len(), 1, "{rep:?}");
        assert!(rep.removed[0].starts_with(&format!("{} (", went[0])));
        let after = crate::sweep::measured_sizes(&x).await;
        let freed = rep.freed + rep.memory;
        assert!(freed >= 300_000, "{rep:?}");
        assert!(freed + after.disk <= before.disk, "counted once: {rep:?}");
        assert_eq!(rep.kept.len(), 1, "{rep:?}");
        assert_eq!(rep.kept[0].0, x.display().to_string());
        assert_eq!(rep.kept[0].1, after.held, "measured again");
        let lines = gone::tests::lines(&data);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["state"], "going");
        assert_eq!(lines[1]["state"], "partly");
        assert_eq!(lines[0]["id"], lines[1]["id"]);
        assert_eq!(lines[1]["went"], serde_json::json!(went));
        assert_eq!(lines[1]["left"], x.display().to_string());
    }

    #[tokio::test]
    async fn an_entry_that_goes_whole_is_counted_once() {
        fn in_a_pr<'a>(_: &'a Path, _: &'a str) -> Yes<'a> {
            Box::pin(async { Ok(true) })
        }
        let (_tmp, at, data, uid) = root_and_data();
        let repos = tempfile::tempdir().unwrap();
        let x = two_trees(repos.path(), &at);
        let before = crate::sweep::measured_sizes(&x).await.disk;
        let rep = run_in(&data, &at, uid, &[], idle(), in_a_pr).await;
        assert!(!x.exists(), "{rep:?}");
        assert_eq!(rep.freed + rep.memory, before, "{rep:?}");
        assert_eq!(rep.removed.len(), 1, "{rep:?}");
        assert_eq!(gone::tests::lines(&data)[2]["state"], "gone");
    }

    /// #3151: a worktree from before the fleet keeps its folder, and nothing "failed".
    #[tokio::test]
    async fn a_worktree_from_before_the_fleet_keeps_the_others_of_its_folder() {
        fn in_a_pr<'a>(_: &'a Path, _: &'a str) -> Yes<'a> {
            Box::pin(async { Ok(true) })
        }
        for old in ["one", "two"] {
            let (_tmp, at, data, uid) = root_and_data();
            let repos = tempfile::tempdir().unwrap();
            let x = two_trees(repos.path(), &at);
            crate::sweep::made_long_ago(&x.join(old));
            let _line = crate::since::tests::fleet_of_ten_days();
            let rep = run_in(&data, &at, uid, &[], idle(), in_a_pr).await;
            let both = x.join("one").exists() && x.join("two").exists();
            assert!(both && rep.removed.is_empty(), "{rep:?}");
            assert_eq!(why(&rep, &x), Phrase::BeforeFleet.text());
            assert_eq!(rep.kept[0].2.class(), crate::sweep::Class::Quiet);
            assert!(gone::tests::lines(&data).is_empty());
        }
    }

    /// #3151: the same for one from before its project was connected, read first or second.
    #[tokio::test]
    async fn a_worktree_from_before_its_project_keeps_the_others_of_its_folder() {
        let mut read = std::collections::BTreeSet::new();
        for old in ["one", "two"] {
            let (_tmp, at, data, uid) = root_and_data();
            let repos = tempfile::tempdir().unwrap();
            let (later, other) = (repos.path().join("later"), repos.path().join("other"));
            clone_at(&later);
            clone_at(&other);
            let x = at.join("x");
            for name in ["one", "two"] {
                let repo = if name == old { &later } else { &other };
                tree_at(repo, &x.join(name));
            }
            age(&at);
            let mut found = Found::new(uid);
            walk(&x, &mut found).unwrap();
            read.insert(found.trees.iter().position(|t| t.ends_with(old)));
            {
                let _list = crate::connected_since::tests::connected(&later, 1);
                let rep = run_in(&data, &at, uid, &[], idle(), no_pr).await;
                let both = x.join("one").exists() && x.join("two").exists();
                assert!(both && rep.removed.is_empty(), "{rep:?}");
                assert_eq!(why(&rep, &x), Phrase::BeforeProject.text());
                assert_eq!(rep.kept[0].2.class(), crate::sweep::Class::Quiet);
                assert!(gone::tests::lines(&data).is_empty());
            }
            // Connected before they were made, both go.
            let _list = crate::connected_since::tests::connected(&later, -1);
            let rep = run_in(&data, &at, uid, &[], idle(), no_pr).await;
            assert!(!x.exists(), "{rep:?}");
        }
        assert_eq!(read.len(), 2, "the old one was read first and second");
    }

    /// A refusal known beforehand takes nothing of the entry.
    #[tokio::test]
    async fn one_locked_worktree_keeps_the_others_of_its_folder() {
        fn in_a_pr<'a>(_: &'a Path, _: &'a str) -> Yes<'a> {
            Box::pin(async { Ok(true) })
        }
        let repos = tempfile::tempdir().unwrap();
        for (n, locked) in ["one", "two"].into_iter().enumerate() {
            let (_tmp, at, data, uid) = root_and_data();
            let repos = repos.path().join(n.to_string());
            let x = two_trees(&repos, &at);
            let tree = x.join(locked);
            let tree = tree.to_str().unwrap();
            sh(&repos.join("repo"), &["worktree", "lock", tree]);
            age(&at);
            let rep = run_in(&data, &at, uid, &[], idle(), in_a_pr).await;
            let both = x.join("one").exists() && x.join("two").exists();
            assert!(both && rep.removed.is_empty(), "{rep:?}");
            assert!(gone::tests::lines(&data).is_empty());
        }
    }

    #[tokio::test]
    async fn a_process_that_comes_after_the_worktrees_went_leaves_a_partly() {
        fn once_empty(p: &Path) -> Probed<'_> {
            let holders = if p.join("one").exists() {
                vec![]
            } else {
                vec![1]
            };
            Box::pin(async {
                Ok(Probe {
                    holders,
                    unseen: vec![],
                })
            })
        }
        fn in_a_pr<'a>(_: &'a Path, _: &'a str) -> Yes<'a> {
            Box::pin(async { Ok(true) })
        }
        let (_tmp, at, data, uid) = root_and_data();
        let repos = tempfile::tempdir().unwrap();
        let x = two_trees(repos.path(), &at);
        let rep = run_in(&data, &at, uid, &[], once_empty, in_a_pr).await;
        assert_eq!(why(&rep, &x), "in use", "{rep:?}");
        assert_eq!(rep.removed.len(), 2, "{rep:?}");
        let lines = gone::tests::lines(&data);
        assert_eq!(lines[1]["state"], "partly");
        assert_eq!(lines[1]["went"].as_array().unwrap().len(), 2);
        // A commit of a pull request only: a fetch of the branches does not bring it.
        assert_eq!(lines[0]["repos"][0]["found"], "no branch of the remote");
        assert_eq!(lines[0]["repos"][0]["kind"], "worktree");
    }

    type Probed<'a> = std::pin::Pin<Box<dyn Future<Output = Result<Probe, String>> + Send + 'a>>;

    #[tokio::test]
    async fn a_folder_whose_removal_fails_half_way_is_named_where_it_lies() {
        use std::os::unix::fs::PermissionsExt as _;
        /// Once the folder is moved aside, nothing can be taken out of its parent.
        fn locks_the_root(p: &Path) -> Probed<'_> {
            if p.file_name().unwrap().to_str().unwrap().starts_with('.') {
                let locked = std::fs::Permissions::from_mode(0o555);
                std::fs::set_permissions(p.parent().unwrap(), locked).unwrap();
            }
            Box::pin(async { Ok(Probe::default()) })
        }
        let (_tmp, at, data, uid) = root_and_data();
        if uid == 0 {
            return;
        }
        clone_at(&at.join("x"));
        age(&at);
        let rep = run_in(&data, &at, uid, &[], locks_the_root, no_pr).await;
        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
        let aside = at.join(".x.agent-fleet-removing").display().to_string();
        assert_eq!(rep.kept[0].0, aside, "{rep:?}");
        let lines = gone::tests::lines(&data);
        assert_eq!(lines[0]["aside"], aside);
        assert_eq!(lines[1]["state"], "deleting");
        assert_eq!(lines[2]["state"], "partly");
        assert_eq!(lines[2]["left"], aside);
        // #3152: the next pass finishes it.
        let rep = run_in(&data, &at, uid, &[], idle(), no_pr).await;
        assert!(!Path::new(&aside).exists(), "{rep:?}");
        assert_eq!(rep.removed.len(), 1, "{rep:?}");
        assert_eq!(gone::tests::lines(&data)[3]["state"], "gone");
        assert_eq!(std::fs::read_dir(data.join("removing")).unwrap().count(), 0);
    }

    /// The removal of `at/x` as `remove` does it, cut off by a stop in the delete: its clone is
    /// broken and what is left lies aside. `between` acts after the list and before the proof,
    /// and `proven` says whether the proof was reached.
    fn cut(at: &Path, data: &Path, uid: u32, between: fn(&Path), proven: bool) -> PathBuf {
        use crate::cache::Record as _;
        let x = at.join("x");
        clone_at(&x.join("clone"));
        std::fs::write(x.join("clone/f"), "one").unwrap();
        age(&x);
        let mut found = Found::new(uid);
        walk(&x, &mut found).unwrap();
        let mut going = gone::begin(data, &x, &found, 1, &[]).unwrap();
        let aside = crate::cache::aside(&x).unwrap();
        std::fs::rename(&x, &aside).unwrap();
        going.moved(&aside);
        between(&aside);
        if proven {
            going.proven(&aside);
        }
        std::fs::remove_file(aside.join("clone/.git/HEAD")).unwrap();
        aside
    }

    /// Past the step of the clock that stamps files.
    fn a_moment() {
        std::thread::sleep(Duration::from_millis(50));
    }

    #[tokio::test]
    async fn a_rest_with_a_broken_clone_goes() {
        let (_tmp, at, data, uid) = root_and_data();
        let aside = cut(&at, &data, uid, |_| {}, true);
        let rep = run_in(&data, &at, uid, &[], idle(), no_pr).await;
        assert!(!aside.exists(), "{rep:?}");
        assert_eq!(rep.removed.len(), 1, "{rep:?}");
        assert_eq!(gone::tests::lines(&data)[2]["state"], "gone");
    }

    #[tokio::test]
    async fn a_rest_with_anything_new_in_it_stays_whole() {
        type Change = fn(&Path, &Path);
        let changes: [(&str, Change); 6] = [
            ("added", |rest, _| {
                std::fs::write(rest.join("new"), "x").unwrap()
            }),
            ("edited", |rest, _| {
                std::fs::write(rest.join("clone/f"), "two").unwrap()
            }),
            ("made anew", |rest, _| {
                std::fs::remove_file(rest.join("clone/f")).unwrap();
                std::fs::write(rest.join("clone/f"), "one").unwrap();
            }),
            ("a file moved in", |rest, out| {
                std::fs::rename(out.join("file"), rest.join("clone/g")).unwrap();
            }),
            ("an old folder moved in", |rest, out| {
                std::fs::rename(out.join("folder"), rest.join("folder")).unwrap();
            }),
            ("kept by a person", |rest, _| {
                std::fs::write(rest.join(KEEP), "").unwrap()
            }),
        ];
        for (case, change) in changes {
            let (tmp, at, data, uid) = root_and_data();
            let out = tmp.path().join("out");
            std::fs::create_dir_all(out.join("folder")).unwrap();
            std::fs::write(out.join("file"), "x").unwrap();
            age(&out);
            let aside = cut(&at, &data, uid, |_| {}, true);
            a_moment();
            change(&aside, &out);
            let rep = run_in(&data, &at, uid, &[], idle(), no_pr).await;
            assert!(aside.join("clone/.git").exists(), "{case}: {rep:?}");
            assert!(why(&rep, &aside).starts_with(HALF), "{case}: {rep:?}");
        }
    }

    #[tokio::test]
    async fn what_is_not_proven_a_rest_is_not_taken() {
        type Spoil = fn(&Path, &Path);
        let file: [(&str, Spoil); 4] = [
            ("another folder under the name", |rest, data| {
                std::fs::rename(rest, data.join("kept")).unwrap();
                std::fs::create_dir(rest).unwrap();
            }),
            ("a torn line", |_, data| {
                use std::io::Write as _;
                let file = data.join(gone::FILE);
                let mut f = std::fs::File::options().append(true).open(file).unwrap();
                f.write_all(b"{\"id\":").unwrap();
            }),
            ("a file others may write", |_, data| {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::Permissions::from_mode(0o620);
                std::fs::set_permissions(data.join(gone::FILE), mode).unwrap();
            }),
            ("a list cut short", |_, data| {
                let list = std::fs::read_dir(data.join("removing")).unwrap().next();
                let list = list.unwrap().unwrap().path();
                let text = std::fs::read(&list).unwrap();
                std::fs::write(list, &text[..text.len() - 1]).unwrap();
            }),
        ];
        for (case, spoil) in file {
            let (_tmp, at, data, uid) = root_and_data();
            let aside = cut(&at, &data, uid, |_| {}, true);
            spoil(&aside, &data);
            let rep = run_in(&data, &at, uid, &[], idle(), no_pr).await;
            assert!(aside.exists(), "{case}: {rep:?}");
            assert!(rep.removed.is_empty(), "{case}: {rep:?}");
        }
        // No `deleting`: never proven, or something came between the list and the proof.
        let new: fn(&Path) = |rest| std::fs::write(rest.join("new"), "x").unwrap();
        for (between, proven) in [((|_: &Path| {}) as fn(&Path), false), (new, true)] {
            let (_tmp, at, data, uid) = root_and_data();
            let aside = cut(&at, &data, uid, between, proven);
            assert!(rest::open(&data).is_empty(), "{proven}");
            let rep = run_in(&data, &at, uid, &[], idle(), no_pr).await;
            assert!(aside.exists(), "{rep:?}");
        }
        let (_tmp, at, data, uid) = root_and_data();
        let aside = cut(&at, &data, uid, |_| {}, true);
        let rep = run_in(&data, &at, uid, &[], held(), no_pr).await;
        assert_eq!(why(&rep, &aside), "in use", "{rep:?}");
        assert!(aside.join("clone/f").exists());
    }

    #[tokio::test]
    async fn a_folder_that_could_not_be_moved_back_is_no_rest() {
        use std::os::unix::fs::PermissionsExt as _;
        /// Held once it is aside, and its parent takes nothing back.
        fn held_aside(p: &Path) -> Probed<'_> {
            let aside = p.file_name().unwrap().to_str().unwrap().starts_with('.');
            if aside {
                let locked = std::fs::Permissions::from_mode(0o555);
                std::fs::set_permissions(p.parent().unwrap(), locked).unwrap();
            }
            let holders = if aside { vec![1] } else { vec![] };
            Box::pin(async {
                Ok(Probe {
                    holders,
                    unseen: vec![],
                })
            })
        }
        let (_tmp, at, data, uid) = root_and_data();
        if uid == 0 {
            return;
        }
        clone_at(&at.join("x"));
        age(&at);
        let rep = run_in(&data, &at, uid, &[], held_aside, no_pr).await;
        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(at.join(".x.agent-fleet-removing/.git").exists(), "{rep:?}");
        assert!(rest::open(&data).is_empty());
        assert_eq!(std::fs::read_dir(data.join("removing")).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn what_goes_is_written_down_before_it_goes() {
        /// The last question before the delete.
        fn asks_for_the_line(p: &Path) -> Probed<'_> {
            if p.file_name().unwrap().to_str().unwrap().starts_with('.') {
                let data = p.parent().unwrap().with_file_name("data");
                assert_eq!(gone::tests::lines(&data)[0]["state"], "going");
            }
            Box::pin(async { Ok(Probe::default()) })
        }
        use std::os::unix::fs::PermissionsExt as _;
        let (_tmp, at, data, uid) = root_and_data();
        let x = at.join("x");
        clone_at(&x.join("pushed"));
        let address = "https://me:s3cret@github.com/o/r.git";
        sh(&x.join("pushed"), &["remote", "add", "origin", address]);
        // A trial merge: detached, and only the merge itself is on no remote.
        let trial = x.join("trial");
        clone_at(&trial);
        sh(&trial, &["checkout", "-q", "-b", "side"]);
        sh(&trial, &["commit", "-q", "--allow-empty", "-m", "s"]);
        sh(&trial, &["update-ref", "refs/remotes/origin/side", "HEAD"]);
        sh(&trial, &["checkout", "-q", "--detach", "main"]);
        sh(&trial, &["merge", "-q", "--no-ff", "-m", "m", "side"]);
        age(&at);
        let rep = run_in(&data, &at, uid, &[], asks_for_the_line, no_pr).await;
        assert!(!x.exists(), "{rep:?}");
        assert_eq!(rep.removed.len(), 1, "{rep:?}");
        let lines = gone::tests::lines(&data);
        assert_eq!(lines[1]["state"], "deleting");
        assert_eq!(lines[2]["state"], "gone");
        let of = |at: &str| {
            let repos = lines[0]["repos"].as_array().unwrap();
            repos.iter().find(|r| r["at"] == at).unwrap().clone()
        };
        assert_eq!(of("pushed")["repo"], "github.com/o/r");
        assert_eq!(of("pushed")["found"], "branch origin/main");
        assert_eq!(of("pushed")["commit"].as_str().unwrap().len(), 40);
        assert_eq!(of("trial")["repo"], "no remote on a forge");
        let merged = of("trial")["found"].as_str().unwrap().to_string();
        assert!(merged.starts_with("local merge of "), "{merged}");
        let file = data.join(gone::FILE);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("s3cret") && !text.contains("me:"), "{text}");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[tokio::test]
    async fn what_cannot_be_written_down_stays() {
        let (_tmp, at, data, uid) = root_and_data();
        std::fs::create_dir(data.join(gone::FILE)).unwrap();
        clone_at(&at.join("x"));
        age(&at);
        let rep = run_in(&data, &at, uid, &[], idle(), no_pr).await;
        assert!(at.join("x/.git").exists(), "{rep:?}");
        assert!(why(&rep, &at.join("x")).starts_with(UNWRITTEN), "{rep:?}");
    }

    /// The first 100 repositories of an entry are named, and how many more there are.
    #[tokio::test]
    async fn an_entry_of_many_repositories_names_a_hundred() {
        let (_tmp, at, data, uid) = root_and_data();
        let first = at.join("x/0");
        clone_at(&first);
        for n in 1..=100 {
            let to = at.join(format!("x/{n}"));
            let copied = std::process::Command::new("cp");
            let done = { copied }.arg("-R").arg(&first).arg(to).status();
            assert!(done.unwrap().success());
        }
        let mut found = Found::new(uid);
        walk(&at.join("x"), &mut found).unwrap();
        let repos = gone::repos(&found).await.unwrap();
        assert_eq!(repos.len(), 100);
        gone::begin(&data, &at.join("x"), &found, 1, &repos).unwrap();
        assert_eq!(gone::tests::lines(&data)[0]["more_repos"], 1);
    }

    /// #3133: the hub's log keeps a card and an answer, so neither names a person's file.
    #[tokio::test]
    async fn a_file_beside_a_clone_is_named_on_this_machine_only() {
        let (_tmp, root, uid) = root();
        clone_at(&root.join("a/clone"));
        std::fs::write(root.join("a/secret-plan.docx"), "x").unwrap();
        age(&root);
        let rep = run(&root, uid, &[], idle()).await;
        assert!(rep.text("due").contains("secret-plan.docx"), "{rep:?}");
        let card = crate::sweep::floor_card(&["/: 1 GB free".into()], &rep.kept).unwrap();
        for sent in [rep.text_sent("due"), rep.notice("due"), card] {
            assert!(!sent.contains("secret-plan"), "{sent}");
            assert!(sent.contains(BESIDE), "{sent}");
        }
    }

    #[tokio::test]
    async fn what_a_process_holds_or_a_person_keeps_stays() {
        let (_tmp, root, uid) = root();
        let at = root.join("a");
        clone_at(&at.join("clone"));
        age(&root);
        let rep = run(&root, uid, &[], held()).await;
        assert!(at.exists(), "{rep:?}");
        assert_eq!(why(&rep, &at), "in use");
        std::fs::write(at.join(KEEP), "").unwrap();
        age(&root);
        let rep = run(&root, uid, &[], idle()).await;
        assert!(at.exists());
        assert_eq!(why(&rep, &at), Phrase::KeptByName.text());
    }

    #[tokio::test]
    async fn a_socket_another_users_files_and_protected_paths_are_never_touched() {
        let (_tmp, root, uid) = root();
        std::fs::create_dir(root.join("s")).unwrap();
        let _a = std::os::unix::net::UnixListener::bind(root.join("sock")).unwrap();
        let _b = std::os::unix::net::UnixListener::bind(root.join("s/sock")).unwrap();
        std::fs::create_dir_all(root.join("fleet/data")).unwrap();
        clone_at(&root.join("clone"));
        age(&root);
        let protected = [root.join("fleet/data")];
        let rep = run(&root, uid + 1, &protected, idle()).await;
        assert!(rep.removed.is_empty() && rep.kept.is_empty(), "{rep:?}");
        let rep = run(&root, uid, &protected, idle()).await;
        for stays in ["sock", "s/sock", "fleet/data"] {
            assert!(root.join(stays).exists(), "{stays}: {rep:?}");
        }
        assert!(!root.join("clone").exists(), "{rep:?}");
    }

    /// Other apps' files in macOS's `$TMPDIR` are never looked at.
    #[test]
    fn the_system_temp_dir_is_not_a_root() {
        let system = Path::new("/var/folders/ab/cd/T");
        assert_eq!(roots_in(true, system), [PathBuf::from("/tmp")]);
        assert_eq!(roots_in(true, Path::new("/x")), [PathBuf::from("/tmp")]);
        assert_eq!(roots_in(false, system), [PathBuf::from("/tmp")]);
        let mine = [PathBuf::from("/tmp"), PathBuf::from("/x")];
        assert_eq!(roots_in(false, Path::new("/x")), mine);
    }

    #[test]
    fn only_a_memory_filesystem_over_half_full_is_pressure() {
        let roots = [PathBuf::from("/t")];
        let full = |_: &Path| Some((1, 4, 10));
        let roomy = |_: &Path| Some((1, 6, 10));
        assert!(memory_full(&roots, full, |_| true));
        assert!(!memory_full(&roots, roomy, |_| true));
        assert!(!memory_full(&roots, full, |_| false));
    }

    #[tokio::test]
    async fn what_was_in_tmp_before_the_fleet_stays() {
        let (_tmp, root, uid) = root();
        clone_at(&root.join("clean"));
        age(&root);
        for line in crate::since::tests::sparing() {
            let _line = crate::since::tests::pretend(line);
            run(&root, uid, &[], idle()).await;
            assert!(root.join("clean").exists());
        }
        let _line = crate::since::tests::fleet_of_ten_days();
        let rep = run(&root, uid, &[], idle()).await;
        assert!(!root.join("clean").exists(), "{rep:?}");
    }

    /// #3301: what cannot be looked through may hold a worktree: it stays and is named.
    #[tokio::test]
    async fn a_folder_that_cannot_be_looked_through_stays_and_is_named() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, root, uid) = root();
        clone_at(&root.join("shut/clone"));
        let shut = root.join("shut/inside");
        std::fs::create_dir(&shut).unwrap();
        age(&root);
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
        let read = std::fs::read_dir(&shut).is_ok();
        let rep = run(&root, uid, &[], idle()).await;
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!read, "run as root this shows nothing");
        assert!(root.join("shut/clone").exists(), "{rep:?}");
        let said = why(&rep, &root.join("shut"));
        assert!(said.contains("denied"), "{said}");
    }
}
