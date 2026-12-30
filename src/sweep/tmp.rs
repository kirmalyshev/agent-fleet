//! #1477: what ended agents left directly under `/tmp` and `$TMPDIR`. On Linux `/tmp` is often
//! a tmpfs, so these sit in memory. An entry of this user's that is plainly an agent's goes once
//! nothing in it was written for `IDLE` and no process holds it; a git repository in it is judged as a scratchpad's is
//! (#1402), so unique work keeps it at any age.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::scratchpad::{Found, KEEP, lends, prove, remove_trees, walk};
use super::{Keep, Phrase, PrHead, Prober, Report};

const IDLE: Duration = Duration::from_secs(4 * 24 * 3600);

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

/// Whether an entry is plainly an agent's: it holds a git clone or worktree, its name carries
/// an issue or PR number or the fleet's mark, or a file of the fleet's is in it.
fn agent_work(path: &Path, found: &Found) -> bool {
    let marked = |p: &Path| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().contains(crate::scan::SPAWN_MARK))
    };
    let numbered = path.file_name().is_some_and(|n| {
        let n = n.to_string_lossy().to_ascii_lowercase();
        n.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| {
            let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
            ["pr", "rv", "issue"]
                .iter()
                .any(|p| t.strip_prefix(p).is_some_and(digits))
                || (digits(t) && (3..=5).contains(&t.len()))
        })
    });
    !found.clones.is_empty()
        || !found.trees.is_empty()
        || marked(path)
        || numbered
        || std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| marked(&e.path()))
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
        match remove(&path, is_dir, uid, others, probe, pr_head).await {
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
    if !old(found) {
        return Some(Keep::plain("written in the last 4 days"));
    }
    if !agent_work(path, found) {
        return Some(Keep::plain("nothing marks it as an agent's work"));
    }
    match probe(path).await {
        Err(e) => return Some(Keep::unproven(e)),
        Ok(p) if !p.holders.is_empty() => return Some(Keep::plain("in use")),
        Ok(_) => {}
    }
    if is_dir && let Some(why) = lends(path, clones) {
        return Some(why);
    }
    prove(path, found, first, pr_head)
        .await
        .err()
        .map(|(_, why)| why)
}

/// Remove `path`, proven by `judge`. The PR lookups take time: it is walked and proven again.
async fn remove(
    path: &Path,
    is_dir: bool,
    uid: u32,
    checkouts: &[PathBuf],
    probe: Prober,
    pr_head: PrHead,
) -> Result<(), Keep> {
    let failed = |e: std::io::Error| Keep::plain(format!("remove failed: {e}"));
    if !is_dir {
        // The same guards a folder has: a name lsof can show, and both proofs read again.
        if !crate::cache::plain_path(path) {
            return Err(Keep::unproven("not plain ASCII"));
        }
        if !probe(path).await.map_err(Keep::plain)?.holders.is_empty() {
            return Err(Keep::plain("in use"));
        }
        let meta = std::fs::symlink_metadata(path).map_err(failed)?;
        let mut again = Found::new(uid);
        again.newest = meta.modified().ok();
        if !meta.is_file() || meta.uid() != uid || !old(&again) {
            return Err(Keep::plain("changed since the proof"));
        }
        return std::fs::remove_file(path).map_err(failed);
    }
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
    {
        return Err(Keep::plain("changed since the proof"));
    }
    // Worktrees first, through git, so no repository elsewhere keeps a dead registration.
    remove_trees(&again.trees, pr_head, &mut Report::default())
        .await
        .map_err(|(_, why)| why)?;
    if !path.exists() {
        return Ok(());
    }
    match crate::cache::remove_unused_with(path, probe).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(Keep::plain("in use")),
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

    #[tokio::test]
    async fn old_clean_clones_files_and_folders_go_unique_work_stays() {
        let (_tmp, root, uid) = root();
        clone_at(&root.join("clean"));
        clone_at(&root.join("dirty"));
        std::fs::write(root.join("dirty/f"), "x").unwrap();
        clone_at(&root.join("unpushed"));
        sh(
            &root.join("unpushed"),
            &["commit", "-q", "--allow-empty", "-m", "local"],
        );
        std::fs::create_dir(root.join("logs-1477")).unwrap();
        std::fs::write(root.join("logs-1477/a"), "x").unwrap();
        std::fs::write(root.join("pr12.diff"), "x").unwrap();
        std::fs::create_dir_all(root.join("out/.agent-fleet")).unwrap();
        std::fs::write(root.join("unknown"), "x").unwrap();
        age(&root);
        std::fs::write(root.join("new"), "x").unwrap();

        let rep = run(&root, uid, &[], idle()).await;
        for gone in ["clean", "logs-1477", "pr12.diff", "out"] {
            assert!(!root.join(gone).exists(), "{gone}: {rep:?}");
        }
        for stays in ["dirty", "unpushed", "unknown", "new"] {
            assert!(root.join(stays).exists(), "{stays}: {rep:?}");
        }
        let why = |name: &str| {
            let path = root.join(name).display().to_string();
            rep.kept.iter().find(|k| k.0 == path).unwrap().2.clone()
        };
        assert_eq!(why("dirty"), Phrase::Dirty.text());
        assert_eq!(why("unpushed"), Phrase::Unpushed.text());
        assert_eq!(why("new"), "written in the last 4 days");
        assert_eq!(why("unknown"), "nothing marks it as an agent's work");
    }

    /// A file is proven again right before it goes: written or opened meanwhile, it stays.
    #[tokio::test]
    async fn a_file_is_read_and_probed_again_before_it_goes() {
        fn written(
            p: &Path,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<Probe, String>> + Send + '_>> {
            Box::pin(async move {
                let file = std::fs::File::open(p).unwrap();
                file.set_modified(SystemTime::now()).unwrap();
                Ok(Probe::default())
            })
        }
        fn opened(
            p: &Path,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<Probe, String>> + Send + '_>> {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static ASKED: AtomicUsize = AtomicUsize::new(0);
            let holders = match ASKED.fetch_add(1, Ordering::SeqCst) {
                0 => vec![],
                _ => vec![1],
            };
            let _ = p;
            Box::pin(async {
                Ok(Probe {
                    holders,
                    unseen: vec![],
                })
            })
        }
        let (_tmp, root, uid) = root();
        std::fs::write(root.join("pr1"), "x").unwrap();
        for (probe, why) in [
            (written as Prober, "changed since the proof"),
            (opened as Prober, "in use"),
        ] {
            age(&root);
            let rep = run(&root, uid, &[], probe).await;
            assert!(root.join("pr1").exists(), "{rep:?}");
            assert_eq!(rep.kept[0].2, why, "{rep:?}");
        }
    }

    #[tokio::test]
    async fn a_file_lsof_cannot_name_stays() {
        let (_tmp, root, uid) = root();
        let file = root.join("pr1-\u{e9}");
        std::fs::write(&file, "x").unwrap();
        age(&root);
        let rep = run(&root, uid, &[], idle()).await;
        assert!(file.exists(), "{rep:?}");
        assert_eq!(rep.kept[0].2, "unproven: not plain ASCII");
    }

    #[tokio::test]
    async fn what_a_process_holds_or_a_person_keeps_stays() {
        let (_tmp, root, uid) = root();
        std::fs::create_dir(root.join("a-1477")).unwrap();
        age(&root);
        let rep = run(&root, uid, &[], held()).await;
        assert!(root.join("a-1477").exists(), "{rep:?}");
        assert_eq!(rep.kept[0].2, "in use");
        std::fs::write(root.join("a-1477").join(KEEP), "").unwrap();
        age(&root);
        run(&root, uid, &[], idle()).await;
        assert!(root.join("a-1477").exists());
    }

    #[tokio::test]
    async fn a_socket_another_users_files_and_protected_paths_are_never_touched() {
        let (_tmp, root, uid) = root();
        std::fs::create_dir(root.join("s")).unwrap();
        let _a = std::os::unix::net::UnixListener::bind(root.join("sock")).unwrap();
        let _b = std::os::unix::net::UnixListener::bind(root.join("s/sock")).unwrap();
        std::fs::create_dir_all(root.join("fleet/data")).unwrap();
        std::fs::write(root.join("pr1"), "x").unwrap();
        age(&root);
        let protected = [root.join("fleet/data")];
        let rep = run(&root, uid + 1, &protected, idle()).await;
        assert!(rep.removed.is_empty() && rep.kept.is_empty(), "{rep:?}");
        let rep = run(&root, uid, &protected, idle()).await;
        for stays in ["sock", "s/sock", "fleet/data"] {
            assert!(root.join(stays).exists(), "{stays}: {rep:?}");
        }
        assert!(!root.join("pr1").exists(), "{rep:?}");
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
        std::fs::write(root.join("pr12.diff"), "x").unwrap();
        age(&root);
        for line in crate::since::tests::sparing() {
            let _line = crate::since::tests::pretend(line);
            run(&root, uid, &[], idle()).await;
            assert!(root.join("clean").exists() && root.join("pr12.diff").exists());
        }
        // Their times of change are old, and they were made now.
        let _line = crate::since::tests::fleet_was_first();
        let rep = run(&root, uid, &[], idle()).await;
        assert!(
            !root.join("clean").exists() && !root.join("pr12.diff").exists(),
            "{rep:?}"
        );
    }
}
