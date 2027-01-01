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

/// Where each git of a test run was started, for a test that counts the gits of one pass.
#[cfg(test)]
pub(crate) static STARTED: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

/// `git -C dir args`, on the repository at `dir` and no other. It takes no optional lock: a
/// `status` that refreshed the index would hold the lock an agent's own git may need there. The
/// maintenance it may start in the background prunes no worktree: that takes the record of one
/// another git is adding, and the add fails (#2997).
pub fn command(dir: &Path, args: &[&str]) -> Command {
    #[cfg(test)]
    STARTED.lock().unwrap().push(dir.to_path_buf());
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir);
    cmd.args(["-c", "maintenance.worktree-prune.auto=0"]);
    cmd.args(args).env("GIT_OPTIONAL_LOCKS", "0");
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

/// The lock a gate run holds, in its checkout's git common dir.
pub(crate) const GATE_LOCK: &str = "agent-fleet-merge.lock";

/// Whether a merge gate runs from `checkout` on this machine now, whoever started it (#1285).
pub(crate) async fn gate_running(checkout: &Path) -> bool {
    let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let Ok(common) = answer(checkout, &args).await else {
        return false;
    };
    // Only a held lock is a running gate: one that cannot be opened names none (#1413).
    crate::lock::is_held(&Path::new(&common).join(GATE_LOCK))
}

/// How long `catch_up` gives a fetch.
const CATCH_UP_FETCH: std::time::Duration = std::time::Duration::from_secs(60);

/// `git fetch` in `dir`, asking nothing and bounded, its process group killed past the limit: a
/// remote that stalls must not hold the host's cleanup pass.
async fn fetch_bounded(dir: &Path) {
    let mut cmd = command_async(
        dir,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            // Its upkeep would be in the checkout at the look: `upkeep` starts it later (#3159).
            "-c",
            "maintenance.auto=false",
            "fetch",
            "--quiet",
            "origin",
        ],
    );
    scrub_git_env(&mut cmd);
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null());
    // A fetch that fails leaves what was fetched before to say it.
    let _ = crate::kill::limited(cmd, CATCH_UP_FETCH).await;
}

/// Starts the upkeep a fetch starts at its end, and neither waits for it nor ends it. It does
/// nothing where none is due, or where another holds its lock.
async fn upkeep(dir: &Path) {
    // As a fetch: the checkout's own setting can turn it off.
    let off = ["config", "--type=bool", "--get", "maintenance.auto"];
    if answer(dir, &off).await.as_deref() == Ok("false") {
        return;
    }
    let run = ["maintenance", "run", "--auto", "--quiet"];
    let off = ["-c", "core.hooksPath=/dev/null"];
    // No `--detach`: an older git has none. Nothing waits here either way.
    let mut cmd = command_async(dir, &[&off[..], &run].concat());
    scrub_git_env(&mut cmd);
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // Its own group: what ends the host's does not end it half way.
        .process_group(0);
    if let Ok(mut child) = cmd.spawn() {
        tokio::spawn(async move { child.wait().await });
    }
}

/// The kinds of what holds a checkout behind (`held_checkout`): each has its own way out.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cause {
    /// A process works in it.
    Process,
    /// It is on another branch.
    Branch,
    /// It has commits of its own.
    Commits,
    /// It has uncommitted or untracked files.
    Changes,
    Stash,
    /// A git operation is stopped in it.
    Stopped,
    /// A merge gate runs from it.
    Gate,
    /// Something that decides it could not be read.
    Unreadable,
    /// The pull itself cannot be done as it is.
    Pull,
}

/// What `catch_up` did with a checkout.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CaughtUp {
    /// Not behind, or no script of the repository waits on it.
    Not,
    /// git did not say whether it is behind.
    Unknown,
    Moved {
        from: String,
        to: String,
    },
    /// Behind, and left there for `why`.
    Held {
        cause: Cause,
        why: String,
    },
}

/// Whether a stash's own words, `WIP on <branch>: …` or `On <branch>: …`, name a branch other
/// than `main`. A detached HEAD's `(no branch)` names none: no branch name holds a space.
fn of_another_branch(words: &str, main: &str) -> bool {
    let named = words.strip_prefix("WIP on ");
    named
        .or_else(|| words.strip_prefix("On "))
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(branch, _)| !branch.contains(' ') && branch != main)
}

/// Fast-forwards the checkout `dir` to `origin/HEAD` when it is only behind it (#2011), so that
/// the repository's scripts run from the files they were merged with: on the default branch,
/// nothing uncommitted or untracked, no stash but another branch's, no commit ahead, no rebase,
/// merge or bisect stopped, and no process in it (`busy` says why not). A checked-out submodule
/// moves with it, when its new commit is there or can be fetched. No file that git ignores is
/// overwritten. Only for a repository with a `.agent-fleet` on `origin/HEAD`. One that fails a
/// condition is left as it is. `busy` is asked last, right before the merge: the fetches before
/// it take their time.
pub(crate) async fn catch_up<F, Fut>(dir: &Path, busy: F) -> CaughtUp
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Option<(Cause, String)>>,
{
    let mut fetched = Vec::new();
    let got = pull(dir, busy, &mut fetched).await;
    // After the look, whichever way it ended (#3159).
    for at in &fetched {
        upkeep(at).await;
    }
    got
}

/// `catch_up` up to its upkeep. `fetched`: the folders it fetched in.
async fn pull<F, Fut>(dir: &Path, busy: F, fetched: &mut Vec<std::path::PathBuf>) -> CaughtUp
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Option<(Cause, String)>>,
{
    // No hook or monitor of the checkout runs: the config is not the fleet's.
    let ask = |args: &'static [&'static str]| async move {
        let off = [
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ];
        answer(dir, &[&off[..], args].concat()).await
    };
    let Ok(branch) = ask(&["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).await else {
        return CaughtUp::Unknown;
    };
    fetch_bounded(dir).await;
    fetched.push(dir.to_path_buf());
    let count = |r: Result<String, String>| r.ok().and_then(|n| n.parse::<u64>().ok());
    match count(ask(&["rev-list", "--count", "HEAD..origin/HEAD"]).await) {
        Some(0) => return CaughtUp::Not,
        Some(_) => {}
        None => return CaughtUp::Unknown,
    }
    let scripts = [
        "ls-tree",
        "--full-tree",
        "origin/HEAD",
        "--",
        ".agent-fleet",
    ];
    match answer(dir, &scripts).await {
        Ok(none) if none.is_empty() => return CaughtUp::Not,
        Ok(_) => {}
        Err(_) => return CaughtUp::Unknown,
    }
    let (Ok(from), Ok(head)) = (
        ask(&["rev-parse", "HEAD"]).await,
        ask(&["rev-parse", "origin/HEAD"]).await,
    ) else {
        return CaughtUp::Unknown;
    };
    let held = |cause: Cause, why: String| CaughtUp::Held { cause, why };
    let on = ask(&["symbolic-ref", "--short", "HEAD"]).await.ok();
    let main = branch.strip_prefix("origin/");
    if on.as_deref() != main {
        return held(Cause::Branch, "it is not on the default branch".into());
    }
    if count(ask(&["rev-list", "--count", "origin/HEAD..HEAD"]).await) != Some(0) {
        return held(Cause::Commits, "it has commits of its own".into());
    }
    if ask(&["status", "--porcelain"]).await != Ok(String::new()) {
        return held(
            Cause::Changes,
            "it has uncommitted or untracked changes".into(),
        );
    }
    // git has one stash list for all worktrees of a repository, and a fast-forward touches no
    // stash: only one of the default branch, or of no branch it names, holds the pull (#2714).
    // No removal asks this: there every stash is work.
    let Ok(stashes) = ask(&["stash", "list", "--format=%gs"]).await else {
        return held(Cause::Unreadable, "its stash list cannot be read".into());
    };
    let other = |s: &str| main.is_some_and(|m| of_another_branch(s, m));
    if !stashes.lines().all(other) {
        return held(Cause::Stash, "it has a stash".into());
    }
    let Ok(git_dir) = ask(&["rev-parse", "--absolute-git-dir"]).await else {
        return held(Cause::Unreadable, "its git directory cannot be read".into());
    };
    const STOPPED: [&str; 6] = [
        "rebase-merge",
        "rebase-apply",
        "MERGE_HEAD",
        "BISECT_LOG",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
    ];
    if let Some(f) = STOPPED
        .iter()
        .find(|f| Path::new(&git_dir).join(f).exists())
    {
        return held(
            Cause::Stopped,
            format!("a git operation is stopped in it ({f})"),
        );
    }
    // A merge leaves a checked-out submodule at its old commit, which would read as a local
    // change from then on: what it moves to must be there before anything moves.
    let Ok(changes) = ask(&["diff", "--raw", "--no-abbrev", "HEAD", "origin/HEAD"]).await else {
        return held(
            Cause::Unreadable,
            "what the pull changes cannot be read".into(),
        );
    };
    let mut submodules = Vec::new();
    for line in changes.lines() {
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        let f: Vec<&str> = meta.split_whitespace().collect();
        let [old, new, _, sha, _] = f[..] else {
            continue;
        };
        let at = dir.join(path);
        if !(old == ":160000" || new == "160000") || !at.join(".git").exists() {
            continue;
        }
        if new != "160000" {
            return held(
                Cause::Pull,
                format!("the pull would remove the submodule {path}"),
            );
        }
        let commit = format!("{sha}^{{commit}}");
        let has = ["cat-file", "-e", commit.as_str()];
        if answer(&at, &has).await.is_err() {
            fetch_bounded(&at).await;
            fetched.push(at.clone());
            if answer(&at, &has).await.is_err() {
                return held(
                    Cause::Pull,
                    format!("the submodule {path} has no commit {sha} to move to"),
                );
            }
        }
        // The update is a checkout, which overwrites an ignored file without a word.
        match ignored_in_the_way(&at, sha).await {
            Ok(None) => submodules.push(path.to_string()),
            Ok(Some(file)) => {
                return held(
                    Cause::Pull,
                    format!("the pull would overwrite {path}/{file}, which git ignores"),
                );
            }
            Err(why) => {
                return held(
                    Cause::Unreadable,
                    format!("the submodule {path} cannot be read: {why}"),
                );
            }
        }
    }
    // A gate runs its scripts out of the checkout from programs that may stand elsewhere, which
    // `busy` does not see.
    if gate_running(dir).await {
        return held(Cause::Gate, "a merge gate runs from it".into());
    }
    if let Some((cause, why)) = busy().await {
        return held(cause, why);
    }
    let merge = &[
        "merge",
        "--quiet",
        "--ff-only",
        "--no-overwrite-ignore",
        "origin/HEAD",
    ];
    if let Err(why) = ask(merge).await {
        return held(Cause::Pull, format!("git merge --ff-only refused: {why}"));
    }
    if !submodules.is_empty() {
        let off = ["-c", "core.hooksPath=/dev/null"];
        let update = ["submodule", "--quiet", "update", "--no-fetch", "--"];
        let paths: Vec<&str> = submodules.iter().map(String::as_str).collect();
        if let Err(why) = answer(dir, &[&off[..], &update, &paths].concat()).await {
            eprintln!(
                "agent-fleet host: {}: submodule update: {why}",
                dir.display()
            );
        }
    }
    CaughtUp::Moved { from, to: head }
}

/// An ignored file of the checkout `dir` that a checkout of `sha` would write over: one at a
/// path `sha` adds, or above or below it.
async fn ignored_in_the_way(dir: &Path, sha: &str) -> Result<Option<String>, String> {
    let off = ["-c", "core.fsmonitor=false"];
    let ignored = [
        "ls-files",
        "-z",
        "--others",
        "--ignored",
        "--exclude-standard",
    ];
    let added = [
        "diff",
        "-z",
        "--name-only",
        "--no-renames",
        "--diff-filter=A",
        "HEAD",
        sha,
    ];
    let ignored = answer(dir, &[&off[..], &ignored].concat()).await?;
    let added = answer(dir, &[&off[..], &added].concat()).await?;
    let names = |list: &str| -> Vec<std::path::PathBuf> {
        list.split_terminator('\0').map(Into::into).collect()
    };
    let added = names(&added);
    Ok(names(&ignored)
        .into_iter()
        .find(|i| added.iter().any(|a| i.starts_with(a) || a.starts_with(i)))
        .map(|i| i.display().to_string()))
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
        git(&["config", "maintenance.auto", "false"]);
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

    /// #2997: since git 2.54 a fetch or a commit starts a maintenance that prunes worktrees, and
    /// takes the record of a tree another git is adding. The setting has to reach that child.
    /// git as it is shows that the child ran; an older one, whose maintenance prunes nothing here,
    /// proves nothing.
    #[test]
    fn the_maintenance_a_fetch_or_commit_starts_leaves_an_add_under_way() {
        let t = tempfile::tempdir().unwrap();
        let (origin, clone) = (t.path().join("origin"), t.path().join("clone"));
        std::fs::create_dir(&origin).unwrap();
        repo(&origin);
        let run = |mut cmd: Command| {
            let out = cmd.output().unwrap();
            let said = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(out.status.success(), "{said}");
            said
        };
        let to = [origin.to_str().unwrap(), clone.to_str().unwrap()];
        run(command(t.path(), &["clone", "-q", to[0], to[1]]));
        for (key, value) in [
            // The tests have it off (`tests/no-upkeep.gitconfig`).
            ("maintenance.auto", "true"),
            ("maintenance.strategy", "geometric"),
            ("maintenance.autoDetach", "false"),
            ("user.name", "t"),
            ("user.email", "t@example.com"),
        ] {
            run(command(&clone, &["config", key, value]));
        }
        let as_it_is = |dir: &Path, args: &[&str]| {
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(dir).args(args);
            cmd
        };
        let begun = crate::treelock::unfinished_add(&clone);
        run(as_it_is(&clone, &["maintenance", "run", "--auto"]));
        let prunes = !begun.exists();
        let commit = ["commit", "-q", "--allow-empty", "-m", "x"];
        let user = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        for args in [&["fetch", "-q"][..], &commit] {
            for ours in [true, false] {
                run(command(&origin, &[&user[..], &commit].concat()));
                let begun = crate::treelock::unfinished_add(&clone);
                match ours {
                    true => run(command(&clone, args)),
                    false => run(as_it_is(&clone, args)),
                };
                assert_eq!(begun.exists(), ours || !prunes, "{args:?}, ours: {ours}");
            }
        }
        // A key git does not know is taken in silence.
        let unknown = ["-c", "maintenance.no-such-task.auto=0", "rev-parse", "HEAD"];
        assert_eq!(run(command(&clone, &unknown)), "");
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
mod catch_up_tests {
    use super::*;

    fn free() -> std::future::Ready<Option<(Cause, String)>> {
        std::future::ready(None)
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let all = [&["-c", "user.name=t", "-c", "user.email=t@t"][..], args].concat();
        let out = command(dir, &all).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(dir: &Path, file: &str) -> String {
        std::fs::create_dir_all(dir.join(".agent-fleet")).unwrap();
        std::fs::write(dir.join(file), file).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-qm", file]);
        git(dir, &["rev-parse", "HEAD"])
    }

    /// An origin one commit ahead of its clone. Neither has an upkeep: nobody waits for that one, and
    /// its lock in `.git/objects` keeps the folder while the test's end deletes it (#2306).
    fn behind() -> (tempfile::TempDir, std::path::PathBuf, String, String) {
        let d = tempfile::tempdir().unwrap();
        let (origin, co) = (d.path().join("origin"), d.path().join("co"));
        std::fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        git(&origin, &["config", "maintenance.auto", "false"]);
        let old = commit(&origin, ".agent-fleet/a");
        git(d.path(), &["clone", "-q", "origin", "co"]);
        git(&co, &["config", "maintenance.auto", "false"]);
        let new = commit(&origin, ".agent-fleet/b");
        (d, co, old, new)
    }

    #[tokio::test]
    async fn a_clean_checkout_that_is_only_behind_is_fast_forwarded() {
        let (_d, co, old, new) = behind();
        let got = catch_up(&co, free).await;
        assert_eq!(
            got,
            CaughtUp::Moved {
                from: old,
                to: new.clone()
            }
        );
        assert_eq!(git(&co, &["rev-parse", "HEAD"]), new);
        assert_eq!(catch_up(&co, free).await, CaughtUp::Not);
    }

    /// What git does not say is not "not behind": the record of a hold rests on it (#3062).
    #[tokio::test]
    async fn a_checkout_git_cannot_answer_about_is_unknown() {
        let (_d, co, old, _new) = behind();
        git(&co, &["remote", "set-url", "origin", "/nowhere"]);
        git(&co, &["update-ref", "-d", "refs/remotes/origin/main"]);
        assert_eq!(catch_up(&co, free).await, CaughtUp::Unknown);
        git(&co, &["symbolic-ref", "-d", "refs/remotes/origin/HEAD"]);
        assert_eq!(catch_up(&co, free).await, CaughtUp::Unknown);
        assert_eq!(git(&co, &["rev-parse", "HEAD"]), old);
        // Behind, and known to have no script that waits on it.
        let (d, co, _old, _new) = behind();
        let origin = d.path().join("origin");
        git(&origin, &["rm", "-rq", ".agent-fleet"]);
        git(&origin, &["commit", "-qm", "none"]);
        assert_eq!(catch_up(&co, free).await, CaughtUp::Not);
    }

    /// A checked-out submodule moves with the pull, so the checkout stays clean for the next.
    #[tokio::test]
    async fn a_submodule_moves_with_the_pull() {
        let d = tempfile::tempdir().unwrap();
        let (lib, origin) = (d.path().join("lib"), d.path().join("origin"));
        for dir in [&lib, &origin] {
            std::fs::create_dir(dir).unwrap();
            git(dir, &["init", "-q", "-b", "main"]);
            git(dir, &["config", "maintenance.auto", "false"]);
        }
        commit(&lib, "one");
        let local = ["-c", "protocol.file.allow=always"];
        let url = lib.display().to_string();
        let add = ["submodule", "--quiet", "add", &url, "sub"];
        git(&origin, &[&local[..], &add].concat());
        commit(&origin, ".agent-fleet/a");
        let clone = ["clone", "-q", "--recurse-submodules", "origin", "co"];
        git(d.path(), &[&local[..], &clone].concat());
        let co = d.path().join("co");
        for dir in [&co, &origin.join("sub")] {
            git(dir, &["config", "maintenance.auto", "false"]);
        }
        let next = commit(&lib, "two");
        git(&origin.join("sub"), &["pull", "-q"]);
        let new = commit(&origin, ".agent-fleet/b");
        match catch_up(&co, free).await {
            CaughtUp::Moved { to, .. } => assert_eq!(to, new),
            other => panic!("{other:?}"),
        }
        assert_eq!(git(&co.join("sub"), &["rev-parse", "HEAD"]), next);
        assert_eq!(git(&co, &["status", "--porcelain"]), "");

        // The next pull would write over a file the submodule's checkout ignores.
        let sub = co.join("sub");
        let exclude = git(&sub, &["rev-parse", "--git-path", "info/exclude"]);
        std::fs::write(sub.join(exclude), "local.conf\n").unwrap();
        std::fs::write(sub.join("local.conf"), "mine").unwrap();
        commit(&lib, "local.conf");
        git(&origin.join("sub"), &["pull", "-q"]);
        commit(&origin, ".agent-fleet/c");
        match catch_up(&co, free).await {
            CaughtUp::Held { why, .. } => assert!(why.contains("sub/local.conf"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(git(&co, &["rev-parse", "HEAD"]), new);
        assert_eq!(
            std::fs::read_to_string(sub.join("local.conf")).unwrap(),
            "mine"
        );
    }

    /// A file git ignores is the person's: a pull that brings one of its name is held.
    #[tokio::test]
    async fn an_ignored_file_is_not_overwritten() {
        let (d, co, old, _new) = behind();
        std::fs::write(co.join(".git/info/exclude"), "local.conf\n").unwrap();
        std::fs::write(co.join("local.conf"), "mine").unwrap();
        commit(&d.path().join("origin"), "local.conf");
        match catch_up(&co, free).await {
            CaughtUp::Held { why, .. } => assert!(why.contains("local.conf"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(git(&co, &["rev-parse", "HEAD"]), old);
        assert_eq!(
            std::fs::read_to_string(co.join("local.conf")).unwrap(),
            "mine"
        );
    }

    /// #2714: the one stash list holds every worktree's stashes.
    #[tokio::test]
    async fn a_stash_of_another_branch_in_a_second_worktree_does_not_hold_the_pull() {
        let (d, co, _old, new) = behind();
        let side = d.path().join("side");
        let at = side.to_str().unwrap();
        git(&co, &["worktree", "add", "-q", "-b", "side", at]);
        for message in [&["stash", "-q"][..], &["stash", "push", "-q", "-m", "mine"]] {
            std::fs::write(side.join(".agent-fleet/a"), "x").unwrap();
            git(&side, message);
        }
        let before = git(&co, &["stash", "list"]);
        let got = catch_up(&co, free).await;
        assert!(matches!(got, CaughtUp::Moved { .. }), "{got:?}");
        assert_eq!(git(&co, &["rev-parse", "HEAD"]), new);
        assert_eq!(git(&co, &["stash", "list"]), before, "no stash is touched");
        assert!(!of_another_branch("WIP on main: 1a2b3c4 x", "main"));
        assert!(!of_another_branch("On main: mine", "main"));
        assert!(!of_another_branch("WIP on (no branch): 1a2b3c4 x", "main"));
        assert!(!of_another_branch("words of somebody's own", "main"));
    }

    /// Each condition alone holds the pull, and says itself.
    #[tokio::test]
    async fn anything_local_or_running_holds_the_checkout_where_it_is() {
        type Spoil = fn(&Path);
        let cases: [(Spoil, &str, Cause); 10] = [
            (
                |co| drop(git(co, &["switch", "-qc", "side"])),
                "default branch",
                Cause::Branch,
            ),
            (
                |co| drop(commit(co, "mine")),
                "commits of its own",
                Cause::Commits,
            ),
            (
                |co| std::fs::write(co.join("new"), "x").unwrap(),
                "untracked",
                Cause::Changes,
            ),
            (
                |co| {
                    std::fs::write(co.join(".agent-fleet/a"), "x").unwrap();
                    git(co, &["stash", "-q"]);
                },
                "a stash",
                Cause::Stash,
            ),
            (
                |co| std::fs::write(co.join(".git/BISECT_LOG"), "").unwrap(),
                "stopped",
                Cause::Stopped,
            ),
            (
                |co| std::fs::write(co.join(".agent-fleet/a"), "mine").unwrap(),
                "uncommitted",
                Cause::Changes,
            ),
            (
                |co| std::fs::create_dir(co.join(".git/rebase-merge")).unwrap(),
                "(rebase-merge)",
                Cause::Stopped,
            ),
            (
                |co| std::fs::create_dir(co.join(".git/rebase-apply")).unwrap(),
                "(rebase-apply)",
                Cause::Stopped,
            ),
            (
                |co| {
                    let head = git(co, &["rev-parse", "HEAD"]);
                    std::fs::write(co.join(".git/MERGE_HEAD"), head + "\n").unwrap();
                },
                "(MERGE_HEAD)",
                Cause::Stopped,
            ),
            (|_| {}, "process 7", Cause::Process),
        ];
        for (spoil, said, kind) in cases {
            let (_d, co, _old, _new) = behind();
            spoil(&co);
            let before = git(&co, &["rev-parse", "HEAD"]);
            let busy = (said == "process 7")
                .then(|| (Cause::Process, "process 7 works in it".to_string()));
            match catch_up(&co, || std::future::ready(busy.clone())).await {
                CaughtUp::Held { cause, why } => {
                    assert_eq!(cause, kind, "{said}");
                    assert!(why.contains(said), "{said}: {why}");
                }
                other => panic!("{said}: {other:?}"),
            }
            assert_eq!(git(&co, &["rev-parse", "HEAD"]), before, "{said}");
        }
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
        git(&["config", "maintenance.auto", "false"]);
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
