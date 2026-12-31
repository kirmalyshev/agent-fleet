//! #1477: what ended agents left directly under `/tmp` and `$TMPDIR`. On Linux `/tmp` is often
//! a tmpfs, so these sit in memory. A person's files lie there too, and no name tells them apart
//! (#3132): only a folder of git clones and worktrees goes, once nothing in it was written for
//! `IDLE` and no process holds it. Each is judged as a scratchpad's is (#1402), so unique work
//! keeps it at any age; so does anything that lies beside them.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::scratchpad::{Found, KEEP, lends, prove, remove_trees, walk};
use super::{Keep, Phrase, PrHead, Prober, Report};

const IDLE: Duration = Duration::from_secs(4 * 24 * 3600);

const BESIDE: &str = "holds files beside its clones and worktrees";
const CHANGED: &str = "changed since the proof";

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

/// Remove the old leftovers of `uid` directly under `roots`. An entry that is, or holds, one of
/// `protected` is not a leftover and is passed over; `others` are clones elsewhere that may
/// borrow a leftover's objects.
pub async fn sweep_tmp(
    roots: &[PathBuf],
    uid: u32,
    protected: &[PathBuf],
    others: &[PathBuf],
    probe: Prober,
    pr_head: PrHead,
    rep: &mut Report,
) {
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
    let walked: Vec<_> = entries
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
        match remove(&path, uid, others, probe, pr_head).await {
            Ok(()) => {
                if rep.took(&path, bytes) {
                    rep.measured += size.measured();
                    rep.cleared.add(None, crate::cleared::TEMPORARY, bytes);
                }
                let at = path.display().to_string();
                rep.removed
                    .push(format!("{at} ({})", super::size_said(&at, bytes)));
            }
            Err(why) => rep.keep(path.display().to_string(), size.held, why),
        }
    }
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
    match beside(path, found) {
        Err(e) => Some(Keep::unproven(e)),
        Ok(Some(at)) => Some(Keep::plain(BESIDE).seen_now(&at.display().to_string())),
        Ok(None) => None,
    }
}

/// Remove `path`, proven by `judge`. The PR lookups take time: it is walked and proven again.
async fn remove(
    path: &Path,
    uid: u32,
    checkouts: &[PathBuf],
    probe: Prober,
    pr_head: PrHead,
) -> Result<(), Keep> {
    let mut again = Found::new(uid);
    if walk(path, &mut again).is_err()
        || again.foreign
        || !old(&again)
        || prove(
            path,
            &again,
            &mut super::proof::Prover::new(checkouts, pr_head),
            pr_head,
        )
        .await
        .is_err()
        || !matches!(beside(path, &again), Ok(None))
    {
        return Err(Keep::plain(CHANGED));
    }
    // Worktrees first, through git, so no repository elsewhere keeps a dead registration.
    remove_trees(&again.trees, pr_head, &mut Report::default())
        .await
        .map_err(|(_, why)| why)?;
    if !path.exists() {
        return Ok(());
    }
    // Asked before the folder is moved aside and again after: nothing new can reach it then.
    let still = |p: &Path| match beside(p, &again) {
        Ok(None) => Ok(()),
        _ => Err(CHANGED.to_string()),
    };
    match crate::cache::remove_unused_while(path, probe, still).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(Keep::plain("in use")),
        Err(e) if e == CHANGED => Err(Keep::plain(CHANGED)),
        Err(e) => Err(Keep::unproven(e)),
    }
}

#[cfg(test)]
mod tests {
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
    fn clone_at(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        sh(dir, &["init", "-q", "-b", "main"]);
        sh(dir, &["commit", "-q", "--allow-empty", "-m", "c"]);
        sh(dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    }

    fn age(p: &Path) {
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
        let mut rep = Report::default();
        let roots = [root.to_path_buf()];
        sweep_tmp(&roots, uid, protected, &[], probe, no_pr, &mut rep).await;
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
    fn tree_at(repo: &Path, tree: &Path) {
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
}
