//! How the fleet starts `git` on a repository it names: the one place that says what of the
//! caller's environment reaches it (#1724). What a caller makes of the answer is its own.

use std::path::Path;
use std::process::Command;

use anyhow::Context;

/// Set, these name another repository, index or object store, and git follows them over `-C`. A
/// command run from a git hook has some of them.
const ELSEWHERE: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// `cmd`, and what it starts, finds its repository by its directory alone.
pub fn by_directory(cmd: &mut Command) {
    for key in ELSEWHERE {
        cmd.env_remove(key);
    }
}

/// `git -C dir args`, on the repository at `dir` and no other. It takes no optional lock: a
/// `status` that refreshed the index would hold the lock an agent's own git may need there.
pub fn command(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    by_directory(&mut cmd);
    cmd
}

/// `command`, for a repository whose config is not trusted (an agent's own): its config names no
/// program that runs, neither a hook nor an fsmonitor.
pub fn untrusted(dir: &Path, args: &[&str]) -> Command {
    const OFF: [&str; 4] = [
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
    ];
    command(dir, &[&OFF[..], args].concat())
}

/// The default branch of the checkout at `root`, as `origin/HEAD` names it (as last cloned or
/// set); `None` where it names none.
pub(crate) fn default_branch(root: &Path) -> Option<String> {
    let head = ["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"];
    let out = untrusted(root, &head).output().ok()?;
    let name = String::from_utf8(out.stdout).ok()?;
    name.trim().strip_prefix("origin/").map(String::from)
}

/// `command`, to be awaited.
pub fn command_async(dir: &Path, args: &[&str]) -> tokio::process::Command {
    command(dir, args).into()
}

/// Environment that would point git at another repository or inject configuration. SSH and
/// credential helpers stay inherited; these never do.
pub(crate) fn scrub_git_env(cmd: &mut tokio::process::Command) {
    by_directory(cmd.as_std_mut());
    for key in ["GIT_CONFIG", "GIT_CONFIG_COUNT", "GIT_CONFIG_PARAMETERS"] {
        cmd.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy();
        if key.starts_with("GIT_CONFIG_KEY_") || key.starts_with("GIT_CONFIG_VALUE_") {
            cmd.env_remove(key.as_ref());
        }
    }
}

/// The line a sample keeps until somebody fills it in (#1902): a script that holds it is not one
/// yet, so the fleet does what it does without it.
const SAMPLE_LINE: &str = "# agent-fleet:sample";

fn is_sample(script: &str) -> bool {
    script.lines().any(|l| l.starts_with(SAMPLE_LINE))
}

/// Whether `rel`, filled in, is committed on the default branch (`origin/HEAD`, as last fetched)
/// of the repository at `root`, wherever its checkout stands.
pub(crate) fn on_default_branch(root: &Path, rel: &str) -> bool {
    untrusted(root, &["show", &format!("origin/HEAD:{rel}")])
        .output()
        .is_ok_and(|o| o.status.success() && !is_sample(&String::from_utf8_lossy(&o.stdout)))
}

/// A script a repository hands the fleet by its place, `rel` in its checkout `root`, with no
/// fleet.toml (#1897). Only the copy committed on the default branch (`origin/HEAD`), unmodified
/// and inside the checkout, may run. `Ok(false)`: it is neither there nor committed there, or it
/// is still the sample.
/// `Err`: one of the two, and why it may not run.
pub(crate) fn repo_script(root: &Path, rel: &str) -> Result<bool, String> {
    let ok = |args: &[&str]| {
        untrusted(root, args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let on_disk = root.join(rel).symlink_metadata().is_ok();
    let committed = ok(&["cat-file", "-e", &format!("origin/HEAD:{rel}")]);
    if !on_disk && !committed {
        return Ok(false);
    }
    // What is committed says whether it is the sample; with nothing committed, the file.
    let text = if committed {
        untrusted(root, &["show", &format!("origin/HEAD:{rel}")])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        std::fs::read_to_string(root.join(rel))
    };
    if text.is_ok_and(|t| is_sample(&t)) {
        return Ok(false);
    }
    if !committed {
        return Err(format!("{rel} is not committed on origin/HEAD"));
    }
    // A checkout on an older branch, or not pulled since the script was merged.
    let behind = |what: &str| {
        let at = root.display();
        format!("{rel} {what}: bring {at} to its default branch (`git pull`)")
    };
    if !on_disk {
        return Err(behind("is on origin/HEAD and not in the checkout"));
    }
    let file = std::fs::canonicalize(root).and_then(|r| {
        let f = std::fs::canonicalize(r.join(rel))?;
        Ok((f.starts_with(&r), std::fs::metadata(f)?))
    });
    let Ok((true, meta)) = file else {
        return Err(format!("{rel} is not a file inside the checkout"));
    };
    use std::os::unix::fs::PermissionsExt;
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        return Err(format!("{rel} is not an executable file"));
    }
    let clean = untrusted(root, &["status", "--porcelain", "--ignored", "--", rel])
        .output()
        .is_ok_and(|o| o.status.success() && o.stdout.is_empty());
    if !clean || !ok(&["diff", "--quiet", "origin/HEAD", "--", rel]) {
        return Err(behind("differs from origin/HEAD"));
    }
    Ok(true)
}

/// `git -C dir args`' stdout as it is; Err names the command and carries its stderr.
pub(crate) async fn text(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = command_async(dir, args)
        .output()
        .await
        .with_context(|| format!("run git {}", args.join(" ")))?;
    if !out.status.success() {
        anyhow::bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `git -C dir args`: Ok(stdout) on exit 0, Err(stderr) otherwise.
pub(crate) async fn answer(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = command_async(dir, args);
    cmd.stdin(std::process::Stdio::null());
    scrub_git_env(&mut cmd);
    let out = cmd
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("run git: {e}"))?;
    let said = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if out.status.success() {
        Ok(said(&out.stdout))
    } else {
        Err(said(&out.stderr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(dir: &Path) {
        let git = |args: &[&str]| {
            let out = command(dir, args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(dir.join("f"), "one").unwrap();
        git(&["add", "f"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "one",
        ]);
    }

    #[tokio::test]
    async fn a_status_in_an_agents_tree_takes_no_index_lock() {
        let t = tempfile::tempdir().unwrap();
        repo(t.path());
        let index = || std::fs::read(t.path().join(".git/index")).unwrap();
        // The same content with another time: git would like to note that in the index.
        let touch = |ago: u64| {
            let at = std::time::SystemTime::now() - std::time::Duration::from_secs(ago);
            let f = std::fs::File::options()
                .write(true)
                .open(t.path().join("f"));
            f.unwrap().set_modified(at).unwrap();
        };
        touch(1000);
        let before = index();
        let args = ["status", "--porcelain"];
        assert_eq!(crate::worktree::git(t.path(), &args).as_deref(), Some(""));
        assert_eq!(super::text(t.path(), &args).await.unwrap(), "");
        assert_eq!(index(), before, "a status of the fleet wrote the index");
        // git as it is does write it, so the lines above say something.
        let plain = Command::new("git")
            .arg("-C")
            .arg(t.path())
            .args(args)
            .output();
        assert!(plain.unwrap().status.success());
        assert_ne!(index(), before);
    }

    #[test]
    fn an_untrusted_repositorys_config_runs_nothing() {
        let t = tempfile::tempdir().unwrap();
        let (tree, hooks) = (t.path().join("tree"), t.path().join("hooks"));
        std::fs::create_dir(&tree).unwrap();
        std::fs::create_dir(&hooks).unwrap();
        repo(&tree);
        for name in ["fsmonitor", "reference-transaction"] {
            let mark = t.path().join(name);
            let script = format!("#!/bin/sh\ntouch {}\n", mark.display());
            crate::write_script(&hooks.join(name), &script);
        }
        let monitor = hooks.join("fsmonitor");
        for (key, value) in [("fsmonitor", &monitor), ("hooksPath", &hooks)] {
            let key = format!("core.{key}");
            let set = command(&tree, &["config", &key, value.to_str().unwrap()]).status();
            assert!(set.unwrap().success());
        }
        let ran = |start: fn(&Path, &[&str]) -> Command, branch: &str| {
            for args in [&["status"][..], &["branch", branch]] {
                assert!(start(&tree, args).output().unwrap().status.success());
            }
            ["fsmonitor", "reference-transaction"].map(|n| t.path().join(n).exists())
        };
        assert_eq!(ran(untrusted, "one"), [false, false]);
        assert_eq!(ran(command, "two"), [true, true], "the config names them");
    }

    /// The environment of a test cannot change under the others, so the test runs itself again
    /// as a process that has `GIT_DIR` and the rest set.
    #[tokio::test]
    async fn a_set_git_dir_does_not_redirect_it() {
        const TREE: &str = "AGENT_FLEET_TEST_GIT_TREE";
        let head = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        if let Some(tree) = std::env::var_os(TREE) {
            let tree = Path::new(&tree);
            assert!(std::env::var_os("GIT_DIR").is_some());
            let own = tree.join(".git").to_string_lossy().into_owned();
            assert_eq!(crate::worktree::git(tree, &head), Some(own.clone()));
            assert_eq!(super::text(tree, &head).await.unwrap().trim(), own);
            let status = crate::worktree::git(tree, &["status", "--porcelain"]);
            assert_eq!(status.as_deref(), Some(""));
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let (tree, other) = (root.join("tree"), root.join("other"));
        for dir in [&tree, &other] {
            std::fs::create_dir(dir).unwrap();
            repo(dir);
        }
        let set = |cmd: &mut Command| {
            cmd.env("GIT_DIR", other.join(".git"))
                .env("GIT_WORK_TREE", &other)
                .env("GIT_INDEX_FILE", other.join(".git/index"));
        };
        let mut again = Command::new(std::env::current_exe().unwrap());
        again
            .args(["--exact", "git::tests::a_set_git_dir_does_not_redirect_it"])
            .env(TREE, &tree);
        set(&mut again);
        let out = again.output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        // git as it is follows them, `-C` or not.
        let mut plain = Command::new("git");
        plain.arg("-C").arg(&tree).args(head);
        set(&mut plain);
        let said = String::from_utf8(plain.output().unwrap().stdout).unwrap();
        assert_eq!(Path::new(said.trim()), other.join(".git"));
    }
}

#[cfg(test)]
mod repo_script_tests {
    use super::*;

    #[test]
    fn only_the_committed_executable_copy_of_a_repositorys_script_qualifies() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let git = |args: &[&str]| {
            let all = [&["-c", "user.name=t", "-c", "user.email=t@t"][..], args].concat();
            let out = command(root, &all).output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        let commit = || {
            git(&["add", "-A"]);
            git(&["commit", "-qm", "c"]);
            git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        };
        git(&["init", "-q", "-b", "main"]);
        git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ]);
        std::fs::write(root.join("a"), "a").unwrap();
        commit();
        let ask = || repo_script(root, "s.sh");
        assert_eq!(ask(), Ok(false));
        crate::write_script(&root.join("s.sh"), "#!/bin/sh\n");
        assert!(ask().unwrap_err().contains("not committed"));
        commit();
        assert_eq!(ask(), Ok(true));
        std::fs::write(root.join("s.sh"), "#!/bin/sh\nexit 1\n").unwrap();
        assert!(ask().unwrap_err().contains("differs"));
        std::fs::remove_file(root.join("s.sh")).unwrap();
        let why = ask().expect_err("committed, so its absence is no `Ok(false)`");
        assert!(why.contains("git pull"), "{why}");
        // Written anew, it has no executable bit.
        std::fs::write(root.join("s.sh"), "#!/bin/sh\n").unwrap();
        commit();
        assert!(ask().unwrap_err().contains("not an executable"));
    }
}
