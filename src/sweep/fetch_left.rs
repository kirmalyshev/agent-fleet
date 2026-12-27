//! #2650: the files a cut-off fetch leaves in `objects/pack` (`tmp_pack_*`, `tmp_idx_*`,
//! `tmp_rev_*`) in the connected repositories. By name and file only, never `git prune` or
//! `git gc`: those also take unreachable commits, which may be somebody's only copy.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::{Keep, Prober, Report, size_said};

const PREFIXES: [&str; 3] = ["tmp_pack_", "tmp_idx_", "tmp_rev_"];
/// Nothing was written into the file for this long: a slow fetch still writes.
const IDLE: Duration = Duration::from_secs(24 * 3600);

/// One such file that is old enough to go.
struct Left {
    path: PathBuf,
    bytes: u64,
    /// Of `bytes`, the disk blocks its removal frees.
    measured: u64,
}

/// The old files directly in `dir`: plain files only, so no link leads elsewhere.
fn old_files(dir: &Path, now: SystemTime) -> Vec<Left> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            PREFIXES.iter().any(|p| name.starts_with(p))
        })
        .filter_map(|e| {
            let path = e.path();
            let m = std::fs::symlink_metadata(&path).ok()?;
            // A time that cannot be read, or one ahead of the clock, is not old.
            let idle = now.duration_since(m.modified().ok()?).ok()?;
            (m.is_file() && idle >= IDLE).then(|| Left {
                bytes: m.len(),
                measured: blocks(&m),
                path,
            })
        })
        .collect()
}

#[cfg(unix)]
fn blocks(m: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::blocks(m) * 512
}

/// Removes, from each repository of `repos`, what a cut-off fetch left and no process has open.
pub(crate) async fn sweep(repos: &[String], probe: Prober, now: SystemTime, rep: &mut Report) {
    let mut seen = BTreeSet::new();
    for repo in repos {
        let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        let common = match crate::git::answer(Path::new(repo), &args).await {
            Ok(c) => PathBuf::from(c),
            Err(e) => {
                eprintln!("agent-fleet host: unfinished fetches of {repo} not looked for: {e}");
                continue;
            }
        };
        let dir = common.join("objects").join("pack");
        if !seen.insert(dir.clone()) {
            continue;
        }
        let (mut n, mut freed, mut measured) = (0, 0, 0);
        for left in old_files(&dir, now) {
            let path = left.path.display().to_string();
            match probe(&left.path).await {
                Err(e) => rep.keep(path, left.bytes, Keep::unproven(e)),
                Ok(p) if !p.holders.is_empty() => {
                    rep.keep(path, left.bytes, Keep::plain("in use"));
                }
                Ok(_) => match std::fs::remove_file(&left.path) {
                    Ok(()) => {
                        n += 1;
                        freed += left.bytes;
                        measured += left.measured;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        let why = Keep::problem(format!("remove failed: {e}"));
                        rep.keep(path, left.bytes, why);
                    }
                },
            }
        }
        if n == 0 {
            continue;
        }
        let at = dir.display().to_string();
        eprintln!("agent-fleet host: removed {n} unfinished fetch files ({freed} bytes) in {at}");
        if rep.took(&dir, freed) {
            rep.measured += measured;
            let name = crate::retire::repo_name(Path::new(repo));
            rep.cleared
                .add(name.as_deref(), crate::cleared::TEMPORARY, freed);
        }
        rep.removed.push(format!(
            "{n} unfinished fetch files in {at} ({})",
            size_said(&at, freed)
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> (tempfile::TempDir, PathBuf, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(dir.path())
            .status()
            .unwrap();
        assert!(init.success());
        let pack = dir.path().join(".git/objects/pack");
        std::fs::create_dir_all(&pack).unwrap();
        let repos = vec![dir.path().to_string_lossy().into_owned()];
        (dir, pack, repos)
    }

    fn file(path: &Path, age: Duration) {
        std::fs::write(path, "left").unwrap();
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(SystemTime::now() - age).unwrap();
    }

    #[tokio::test]
    async fn only_old_unfinished_files_directly_in_the_pack_folder_go() {
        let (dir, pack, repos) = repo();
        let old = IDLE + Duration::from_secs(60);
        for name in ["tmp_pack_a", "tmp_idx_b", "tmp_rev_c"] {
            file(&pack.join(name), old);
        }
        let stays = ["pack-1.pack", "pack-1.idx", "tmp_other", "x_tmp_pack_y"];
        for name in stays {
            file(&pack.join(name), old);
        }
        file(&pack.join("tmp_pack_young"), IDLE / 2);
        std::fs::create_dir(pack.join("tmp_pack_dir")).unwrap();
        file(&pack.join("tmp_pack_dir/tmp_pack_deep"), old);
        let elsewhere = dir.path().join("kept");
        file(&elsewhere, old);
        std::os::unix::fs::symlink(&elsewhere, pack.join("tmp_pack_link")).unwrap();

        let mut rep = Report::default();
        let probe = crate::sweep::holders_only_probe;
        // The same repository twice is looked at once.
        let repos = [repos.clone(), repos].concat();
        sweep(&repos, probe, SystemTime::now(), &mut rep).await;

        for name in ["tmp_pack_a", "tmp_idx_b", "tmp_rev_c"] {
            assert!(!pack.join(name).exists(), "{name}");
        }
        for name in stays.iter().chain(&["tmp_pack_young", "tmp_pack_link"]) {
            assert!(pack.join(name).exists(), "{name}");
        }
        assert!(pack.join("tmp_pack_dir/tmp_pack_deep").exists());
        assert!(elsewhere.exists());
        assert_eq!(rep.freed, 12);
        assert_eq!(rep.removed.len(), 1);
        assert!(rep.removed[0].starts_with("3 unfinished fetch files in "));
        assert!(rep.kept.is_empty(), "{:?}", rep.kept);
    }

    #[tokio::test]
    async fn a_file_a_process_has_open_or_an_unread_probe_keeps_it() {
        let (_dir, pack, repos) = repo();
        let held = pack.join("tmp_pack_held");
        file(&held, 2 * IDLE);
        let mut holder = std::process::Command::new("sleep")
            .arg("30")
            .stdin(std::fs::File::open(&held).unwrap())
            .spawn()
            .unwrap();
        let mut rep = Report::default();
        let probe = crate::sweep::holders_only_probe;
        sweep(&repos, probe, SystemTime::now(), &mut rep).await;
        holder.kill().unwrap();
        holder.wait().unwrap();
        assert!(held.exists());
        assert_eq!(rep.kept[0].2.reason(), "in use");

        fn unread(
            _: &Path,
        ) -> std::pin::Pin<Box<dyn Future<Output = Result<crate::scan::Probe, String>> + Send + '_>>
        {
            Box::pin(async { Err("no table".into()) })
        }
        let mut rep = Report::default();
        sweep(&repos, unread, SystemTime::now(), &mut rep).await;
        assert!(held.exists());
        assert_eq!(rep.freed, 0);
        assert_eq!(rep.kept.len(), 1);
    }
}
