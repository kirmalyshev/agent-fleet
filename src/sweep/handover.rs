//! A folder of its own scratch that a living agent hands over (#2473): removed when every proof
//! holds, else left with the reason. The proofs are the sweep's.

use super::{Prober, scratchpad};
use chrono::{DateTime, Utc};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The host's socket for hand-overs, in the data folder. A connection sends the folder's path
/// and closes its side; the answer is `ok <bytes>` or `no <why it stays>`.
pub(crate) const SOCKET: &str = "handover.sock";

/// Removes `folder`, which lies in `scratch`; the bytes it held. `Err` says why it stays.
///
/// The proofs run inside `remove_unused_with`'s probe: on the folder, then again on the folder
/// moved aside under a name nobody knows, which is what is removed. So a folder swapped or
/// written into between the two is judged as it is then, and moved back.
pub(crate) async fn hand_over(scratch: &Path, folder: &Path, probe: Prober) -> Result<u64, String> {
    let (scratch, folder) = resolve(scratch, folder)?;
    let meta = std::fs::symlink_metadata(&folder).map_err(|e| e.to_string())?;
    let same = (meta.dev(), meta.ino());
    // A daemon older than the folder cannot have entered it (`unseen_after`, #438).
    let born = meta
        .created()
        .map_or(DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::from);
    let held = std::cell::RefCell::new(Vec::new());
    let proofs = async |at: &Path| {
        unswapped(&scratch, at, same)?;
        no_repository(at)?;
        nothing_else_in(at, same.0)?;
        build_output(at)?;
        let mut seen = probe(at).await?;
        let unread = super::unseen_after(&crate::scan::Procs::read(), &seen.unseen, born);
        if unread > 0 {
            return Err(format!(
                "not proved unused: {unread} process(es) started since it was made cannot be read"
            ));
        }
        held.borrow_mut().extend(&seen.holders);
        seen.unseen.clear();
        Ok(seen)
    };
    match crate::cache::remove_unused_with(&folder, proofs).await? {
        Some(freed) => Ok(freed.bytes),
        None => {
            let pids: Vec<String> = held.borrow().iter().map(u32::to_string).collect();
            Err(format!(
                "in use: process {} works in it or has a file of it open",
                pids.join(", ")
            ))
        }
    }
}

/// Both paths resolved: `folder` is no link, and lies inside `scratch`, below it.
fn resolve(scratch: &Path, folder: &Path) -> Result<(PathBuf, PathBuf), String> {
    let real = |p: &Path| {
        std::fs::canonicalize(p).map_err(|e| format!("cannot resolve {}: {e}", p.display()))
    };
    let link = std::fs::symlink_metadata(folder).is_ok_and(|m| m.file_type().is_symlink());
    if link {
        return Err("it is a symlink: name the folder itself".into());
    }
    let (scratch, folder) = (real(scratch)?, real(folder)?);
    if folder == scratch {
        return Err("it is your whole scratch folder, not a folder inside it".into());
    }
    if !folder.starts_with(&scratch) {
        return Err(format!(
            "it is not inside your scratch folder, {}",
            scratch.display()
        ));
    }
    Ok((scratch, folder))
}

/// `at` is still the folder first named, reached through no link, inside `scratch`.
fn unswapped(scratch: &Path, at: &Path, same: (u64, u64)) -> Result<(), String> {
    let real = std::fs::canonicalize(at).map_err(|e| e.to_string())?;
    let now = std::fs::symlink_metadata(at).map_err(|e| e.to_string())?;
    if real != at || !real.starts_with(scratch) || (now.dev(), now.ino()) != same {
        return Err("the folder was swapped while it was being proved".into());
    }
    Ok(())
}

/// A cargo target or Xcode derived data, every top part of it known by what is in it: one that
/// is not keeps the folder.
fn build_output(dir: &Path) -> Result<(), String> {
    let mut targets = Vec::new();
    super::cargo_targets(dir, super::SCRATCH_MIN_DEPTH, &mut targets);
    let part: fn(&Path) -> bool = if targets == [dir] {
        cargo_part
    } else if derived_data(dir) {
        derived_part
    } else {
        return Err(
            "not proved to be build output: neither a cargo target nor Xcode derived data".into(),
        );
    };
    for (path, _) in entries(dir).map_err(|e| format!("cannot read it: {e}"))? {
        // An empty folder holds nothing to lose.
        if !part(&path) && !empty(&path) {
            return Err(format!(
                "not proved to be build output: {} is not known by what is in it",
                within(dir, &path)
            ));
        }
    }
    Ok(())
}

/// What is in `dir`, and whether each is a folder itself; no link is followed.
fn entries(dir: &Path) -> std::io::Result<Vec<(PathBuf, std::fs::FileType)>> {
    std::fs::read_dir(dir)?
        .map(|e| e.and_then(|e| Ok((e.path(), e.file_type()?))))
        .collect()
}

fn real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

fn real_file(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
}

/// Whether the file `p` holds `text`; only its start is read.
fn holds(p: &Path, text: &str) -> bool {
    use std::io::Read;
    let mut start = Vec::new();
    real_file(p)
        && std::fs::File::open(p).is_ok_and(|f| f.take(65536).read_to_end(&mut start).is_ok())
        && String::from_utf8_lossy(&start).contains(text)
}

/// Whether `dir` has something and `is` says yes of all of it.
fn all(dir: &Path, is: impl Fn(&Path, std::fs::FileType) -> bool) -> bool {
    real_dir(dir)
        && entries(dir).is_ok_and(|e| !e.is_empty() && e.into_iter().all(|(p, t)| is(&p, t)))
}

/// Finder's own file, by its first bytes.
fn finder(p: &Path) -> bool {
    holds(p, "\0\0\0\u{1}Bud1")
}

/// A profile's folder, of either shape cargo writes: with `.fingerprint`, or, since it keeps a
/// lock for each of its two folders, with `build`.
fn profile(p: &Path) -> bool {
    let lock = |name| real_file(&p.join(name));
    lock(".cargo-lock") && real_dir(&p.join(".fingerprint"))
        || lock(".cargo-build-lock") && real_dir(&p.join("build"))
}

fn empty(dir: &Path) -> bool {
    entries(dir).is_ok_and(|e| e.is_empty())
}

/// A top part of a cargo target: its two tag files, what it reported for later, a profile, the
/// folder of one platform's profiles, or the built documentation.
fn cargo_part(p: &Path) -> bool {
    holds(p, super::CARGO_TAG)
        || holds(p, "\"rustc_fingerprint\"")
        || holds(p, "\"next_id\"")
        || profile(p)
        || all(p, |c, t| {
            (t.is_dir() && (profile(c) || empty(c))) || holds(c, super::CARGO_TAG)
        })
        || (real_file(&p.join("crates.js")) && real_dir(&p.join("static.files")))
        || finder(p)
}

/// Xcode's record of the project it built, its own module cache or its own intermediates: the
/// intermediates, and one of the two others.
fn derived_data(dir: &Path) -> bool {
    let project = project_record(&dir.join("info.plist"));
    xcode_build(&dir.join("Build")) && (project || module_cache(&dir.join("ModuleCache.noindex")))
}

fn project_record(p: &Path) -> bool {
    holds(p, "<key>WorkspacePath</key>")
}

/// `Build`: the build system's database under the intermediates, and the products beside them.
fn xcode_build(p: &Path) -> bool {
    real_dir(&p.join("Intermediates.noindex/XCBuildData"))
        && all(p, |c, t| {
            let name = c.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            (t.is_dir() && matches!(name, "Intermediates.noindex" | "Products")) || finder(c)
        })
}

/// Clang's and Swift's module cache: its stamp files or compiled modules.
fn module_cache(p: &Path) -> bool {
    let module = |f: &Path| {
        real_file(f)
            && f.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n == "modules.timestamp"
                    || n == "Session.modulevalidation"
                    || n.ends_with(".pcm")
                    || n.ends_with(".swiftmodule")
            })
    };
    all(p, |c, _| {
        module(c)
            || all(c, |f, _| {
                module(f) || f.extension().is_some_and(|e| e == "timestamp")
            })
    })
}

/// A top part of derived data.
fn derived_part(p: &Path) -> bool {
    project_record(p)
        || xcode_build(p)
        || module_cache(p)
        // Logs: a folder for each kind of run, each with its list.
        || all(p, |c, t| {
            (t.is_dir() && real_file(&c.join("LogStoreManifest.plist"))) || finder(c)
        })
        // The index Xcode searches the code by.
        || real_dir(&p.join("DataStore"))
        // The SDKs' cached facts.
        || all(p, |c, t| {
            (t.is_file() && c.extension().is_some_and(|e| e == "sdkstatcache")) || finder(c)
        })
        // Swift packages; their checkouts are repositories, which keep the folder anyway.
        || real_file(&p.join("workspace-state.json"))
        || finder(p)
}

fn no_repository(dir: &Path) -> Result<(), String> {
    // SAFETY: getuid only reads the process's real user id.
    let mut found = scratchpad::Found::new(unsafe { libc::getuid() });
    scratchpad::walk(dir, &mut found)
        .map_err(|(at, why)| format!("{}: {}", within(dir, &at), why.reason()))?;
    if let Some(at) = found.clones.first().or(found.trees.first()) {
        return Err(format!("a git repository is in it: {}", within(dir, at)));
    }
    if found.foreign {
        return Err("a socket, pipe, device or another user's file is in it".into());
    }
    Ok(())
}

/// Everything in `dir`, at any depth and in build folders too: no file of a secret's name and
/// nothing of another filesystem (`dev`) mounted. No link is followed, here or by the removal:
/// the link goes, what it names stays.
fn nothing_else_in(dir: &Path, dev: u64) -> Result<(), String> {
    let mut left = vec![dir.to_path_buf()];
    while let Some(at) = left.pop() {
        let unread = |e: std::io::Error| format!("cannot read {}: {e}", within(dir, &at));
        for e in std::fs::read_dir(&at).map_err(unread)? {
            let e = e.map_err(unread)?;
            let meta = e.metadata().map_err(unread)?;
            let path = e.path();
            if meta.is_dir() {
                if meta.dev() != dev {
                    return Err(format!("another filesystem is at {}", within(dir, &path)));
                }
                left.push(path);
            } else if super::proof::is_secret_name(&e.file_name().to_string_lossy()) {
                return Err(format!("a secret file is in it: {}", within(dir, &path)));
            }
        }
    }
    Ok(())
}

/// `at` as named from `dir`: an answer is read where the folder is known.
fn within(dir: &Path, at: &Path) -> String {
    let rel = at.strip_prefix(dir).unwrap_or(at);
    match rel.as_os_str().is_empty() {
        true => ".".into(),
        false => rel.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Probe;

    fn put(at: &Path, text: &str) {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    }

    fn cargo(at: &Path) {
        put(
            &at.join("CACHEDIR.TAG"),
            &format!("{}\n", super::super::CARGO_TAG),
        );
        put(&at.join(".rustc_info.json"), "{\"rustc_fingerprint\":1}");
        put(&at.join("debug/build/x/out/gen.rs"), "");
        put(&at.join("debug/.cargo-lock"), "");
        std::fs::create_dir_all(at.join("debug/.fingerprint")).unwrap();
        std::fs::create_dir_all(at.join("tmp")).unwrap();
    }

    fn xcode(at: &Path) {
        put(&at.join("Build/Intermediates.noindex/XCBuildData/db"), "o");
        put(&at.join("Build/Products/Debug/app"), "o");
        put(&at.join("ModuleCache.noindex/Session.modulevalidation"), "");
        put(&at.join("Logs/Build/LogStoreManifest.plist"), "<plist/>");
        put(
            &at.join("info.plist"),
            "<dict><key>WorkspacePath</key></dict>",
        );
    }

    fn idle() -> Prober {
        |_| Box::pin(async { Ok(Probe::default()) })
    }

    /// The refusal, and the folder is still there with what it held.
    async fn stays(scratch: &Path, folder: &Path, probe: Prober) -> String {
        let why = hand_over(scratch, folder, probe).await.unwrap_err();
        assert!(folder.exists(), "{why}");
        why
    }

    #[tokio::test]
    async fn a_cargo_target_and_derived_data_go_whatever_they_are_called() {
        let t = tempfile::tempdir().unwrap();
        cargo(&t.path().join("claude/s/1/scratchpad/one"));
        xcode(&t.path().join("two"));
        for name in ["claude/s/1/scratchpad/one", "two"] {
            let at = t.path().join(name);
            let bytes = hand_over(t.path(), &at, idle()).await.unwrap();
            assert!(bytes > 0 && !at.exists(), "{name}");
        }
    }

    #[tokio::test]
    async fn only_a_folder_inside_the_scratch_resolved_and_not_the_scratch() {
        let t = tempfile::tempdir().unwrap();
        let (mine, other) = (t.path().join("mine"), t.path().join("other"));
        cargo(&mine);
        cargo(&other);
        let why = stays(&mine, &mine, idle()).await;
        assert!(why.contains("whole scratch"), "{why}");
        let why = stays(&mine, &other, idle()).await;
        assert!(why.contains("not inside"), "{why}");
        let why = stays(&mine, &mine.join("../other"), idle()).await;
        assert!(why.contains("not inside"), "{why}");
        std::os::unix::fs::symlink(&other, mine.join("out")).unwrap();
        let why = stays(&mine, &mine.join("out"), idle()).await;
        assert!(why.contains("symlink"), "{why}");
        let why = stays(&mine, &mine.join("out/debug"), idle()).await;
        assert!(why.contains("not inside"), "{why}");
        assert!(other.join(".rustc_info.json").exists());
    }

    #[tokio::test]
    async fn a_name_alone_is_no_proof_of_build_output() {
        let t = tempfile::tempdir().unwrap();
        for name in ["target", "DerivedData"] {
            let at = t.path().join(name);
            put(&at.join("Build/notes.md"), "mine");
            let why = stays(t.path(), &at, idle()).await;
            assert!(why.contains("not proved to be build output"), "{why}");
        }
    }

    #[tokio::test]
    async fn one_top_part_not_known_by_what_is_in_it_keeps_it() {
        let t = tempfile::tempdir().unwrap();
        for (name, make) in [("c", cargo as fn(&Path)), ("x", xcode)] {
            for part in ["notes.md", "debug2/notes.md", "ModuleCache2/a.pcm.txt"] {
                let at = t.path().join(name);
                make(&at);
                put(&at.join(part), "mine");
                let why = stays(t.path(), &at, idle()).await;
                let top = part.split('/').next().unwrap();
                assert!(why.contains(&format!("{top} is not known")), "{why}");
                std::fs::remove_dir_all(&at).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn a_link_in_it_goes_and_what_it_names_stays_whole() {
        let t = tempfile::tempdir().unwrap();
        let at = t.path().join("t");
        cargo(&at);
        put(&t.path().join("outside/file"), "mine");
        put(&t.path().join("outside/.env"), "KEY=1");
        for (to, link) in [
            ("../../outside/file", "debug/file"),
            ("../../outside", "debug/folder"),
            ("nowhere", "debug/dangling"),
        ] {
            std::os::unix::fs::symlink(to, at.join(link)).unwrap();
        }
        // Followed, any of these would keep the folder or be counted in its bytes.
        put(&t.path().join("outside/.git/HEAD"), "x");
        put(&t.path().join("outside/big"), &"x".repeat(1 << 22));
        let bytes = hand_over(t.path(), &at, idle()).await.unwrap();
        assert!(bytes < 1 << 22, "{bytes}");
        assert!(!at.exists());
        for (name, text) in [("outside/file", "mine"), ("outside/.env", "KEY=1")] {
            assert_eq!(std::fs::read_to_string(t.path().join(name)).unwrap(), text);
        }
    }

    #[test]
    fn a_folder_of_another_filesystem_keeps_it() {
        let t = tempfile::tempdir().unwrap();
        cargo(t.path());
        let dev = std::fs::metadata(t.path()).unwrap().dev();
        nothing_else_in(t.path(), dev).unwrap();
        // No mount without root: another device number stands for one.
        let why = nothing_else_in(t.path(), dev + 1).unwrap_err();
        assert!(why.contains("another filesystem"), "{why}");
    }

    #[tokio::test]
    async fn what_cannot_be_read_keeps_it() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let at = t.path().join("t");
        cargo(&at);
        let shut = at.join("debug/build");
        let mode = |m| std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(m));
        mode(0o000).unwrap();
        // Root reads it anyway, and then there is nothing to show.
        if std::fs::read_dir(&shut).is_err() {
            let why = stays(t.path(), &at, idle()).await;
            assert!(why.contains("debug/build"), "{why}");
        }
        mode(0o755).unwrap();
    }

    #[tokio::test]
    async fn a_repository_at_any_depth_keeps_it() {
        let t = tempfile::tempdir().unwrap();
        for (name, repo) in [("clone", ".git/HEAD"), ("odd", ".git")] {
            let at = t.path().join(name);
            xcode(&at);
            put(&at.join("SourcePackages/checkouts/dep").join(repo), "x");
            let why = stays(t.path(), &at, idle()).await;
            assert!(why.contains("SourcePackages/checkouts/dep"), "{why}");
        }
        let at = t.path().join("bare");
        xcode(&at);
        for d in ["objects", "refs"] {
            std::fs::create_dir_all(at.join("a/b").join(d)).unwrap();
        }
        put(&at.join("a/b/HEAD"), "ref: x");
        let why = stays(t.path(), &at, idle()).await;
        assert!(why.contains("bare repository"), "{why}");
    }

    #[tokio::test]
    async fn a_secret_file_keeps_it_in_a_build_folder_too() {
        let t = tempfile::tempdir().unwrap();
        let at = t.path().join("t");
        cargo(&at);
        put(&at.join("debug/target/.env"), "KEY=1");
        let why = stays(t.path(), &at, idle()).await;
        assert!(why.contains("debug/target/.env"), "{why}");
    }

    #[tokio::test]
    async fn it_stays_unless_the_probe_proves_nobody_is_in_it() {
        let t = tempfile::tempdir().unwrap();
        let at = t.path().join("t");
        cargo(&at);
        let held: Prober = |_| {
            Box::pin(async {
                Ok(Probe {
                    holders: vec![7],
                    unseen: vec![],
                })
            })
        };
        let why = stays(t.path(), &at, held).await;
        assert!(why.contains("process 7"), "{why}");
        // A pid the table does not have has no start time: it may be in it.
        let unseen: Prober = |_| {
            Box::pin(async {
                Ok(Probe {
                    holders: vec![],
                    unseen: vec![u32::MAX],
                })
            })
        };
        let why = stays(t.path(), &at, unseen).await;
        assert!(why.contains("cannot be read"), "{why}");
        let blind: Prober = |_| Box::pin(async { Err("no process table".to_string()) });
        let why = stays(t.path(), &at, blind).await;
        assert!(why.contains("no process table"), "{why}");
    }

    #[tokio::test]
    async fn the_real_probe_finds_a_process_working_in_it() {
        let t = tempfile::tempdir().unwrap();
        let at = t.path().join("t");
        cargo(&at);
        // Ends by itself when its input closes.
        let mut child = std::process::Command::new("cat")
            .current_dir(at.join("debug"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let why = stays(t.path(), &at, super::super::holders_only_probe).await;
        assert!(why.contains(&child.id().to_string()), "{why}");
        drop(child.stdin.take());
        child.wait().unwrap();
        hand_over(t.path(), &at, super::super::holders_only_probe)
            .await
            .unwrap();
    }

    /// The shapes above are made by hand: this one is what the cargo of this build writes.
    #[tokio::test]
    async fn what_cargo_itself_builds_goes() {
        let t = tempfile::tempdir().unwrap();
        let krate = t.path().join("k");
        put(
            &krate.join("Cargo.toml"),
            "[package]\nname = \"k\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
        );
        put(&krate.join("src/main.rs"), "fn main() {}\n");
        let cargo = |args: &[&str]| {
            let out = std::process::Command::new(env!("CARGO"))
                .args(args)
                .current_dir(&krate)
                // The crate's own `target`, whatever this run builds into.
                .env_remove("CARGO_TARGET_DIR")
                .env_remove("CARGO_BUILD_TARGET_DIR")
                .env_remove("CARGO_BUILD_TARGET")
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        let version = cargo(&["-vV"]);
        let host = version
            .lines()
            .find_map(|l| l.strip_prefix("host: "))
            .unwrap();
        cargo(&["build", "--offline"]);
        cargo(&["build", "--offline", "--target", host]);
        let target = krate.join("target");
        assert!(target.join("debug").is_dir() && target.join(host).is_dir());
        hand_over(t.path(), &target, idle()).await.unwrap();
        assert!(!target.exists() && krate.join("src/main.rs").exists());
    }

    /// What came in between the two proofs is judged too, and the folder is moved back whole.
    #[tokio::test]
    async fn a_folder_written_into_after_the_first_proof_stays() {
        let t = tempfile::tempdir().unwrap();
        let at = t.path().join("t");
        cargo(&at);
        let writes: Prober = |p| {
            let p = p.to_path_buf();
            Box::pin(async move {
                std::fs::write(p.join(".env"), "KEY=1").unwrap();
                Ok(Probe::default())
            })
        };
        let why = stays(t.path(), &at, writes).await;
        assert!(why.contains("secret"), "{why}");
        assert!(at.join(".rustc_info.json").is_file());
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1);
    }
}
