//! `agent-fleet dev clean` over two connected throwaway repositories and a fake `gh`.

#[allow(dead_code)]
mod common;
use common::ClosedHome as _;
use std::path::Path;
use std::process::{Command, Output};

fn ok(out: Output, what: &str) -> String {
    assert!(
        out.status.success(),
        "{what}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    ok(out, &format!("git {args:?}")).trim().to_string()
}

/// A clone of a new bare origin at `<t>/<name>`, with one commit on `main`, pushed.
fn repo(t: &Path, name: &str) -> std::path::PathBuf {
    let (origin, repo) = (t.join(format!("{name}.git")), t.join(name));
    git(
        t,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(
        t,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            repo.to_str().unwrap(),
        ],
    );
    git(&repo, &["switch", "-q", "-c", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "root"]);
    git(&repo, &["push", "-q", "origin", "main"]);
    repo
}

/// A branch with one commit of its own, optionally in a worktree beside `repo` and pushed.
fn branch(repo: &Path, name: &str, worktree: bool, push: bool) -> String {
    let dir = if worktree {
        let wt = repo.parent().unwrap().join(name);
        git(
            repo,
            &["worktree", "add", "-q", "-b", name, wt.to_str().unwrap()],
        );
        wt
    } else {
        git(repo, &["switch", "-q", "-c", name]);
        repo.to_path_buf()
    };
    std::fs::write(dir.join(name), name).unwrap();
    git(&dir, &["add", name]);
    git(&dir, &["commit", "-q", "-m", name]);
    if push {
        git(&dir, &["push", "-q", "origin", name]);
    }
    let tip = git(&dir, &["rev-parse", "HEAD"]);
    if !worktree {
        git(repo, &["switch", "-q", "main"]);
    }
    tip
}

fn pr(branch: &str, state: &str, tip: &str, n: u32) -> String {
    format!(r#"{{"headRefName":"{branch}","state":"{state}","headRefOid":"{tip}","number":{n}}}"#)
}

#[test]
fn clean_retires_finished_work_in_every_connected_repo_and_keeps_the_rest() {
    let t = tempfile::tempdir().unwrap();
    let t = t.path();
    let a = repo(t, "a");
    let merged = branch(&a, "merged", true, true); // squash-merged PR: worktree retires
    let open = branch(&a, "open", true, true); // open PR: kept
    let dirty = branch(&a, "dirty", true, true); // merged PR, uncommitted file: kept
    std::fs::write(t.join("dirty/scratch"), "x").unwrap();
    let locked = branch(&a, "locked", true, true); // merged PR, its subagent's lock: kept
    let mut gone = Command::new("true").spawn().unwrap();
    let pid = gone.id();
    gone.wait().unwrap();
    let reason = format!("claude agent a1 (pid {pid} start 1)");
    let wt = t.join("locked");
    git(
        &a,
        &[
            "worktree",
            "lock",
            "--reason",
            &reason,
            wt.to_str().unwrap(),
        ],
    );
    let busy = branch(&a, "busy", true, true); // merged PR, a leftover process: stopped, retired
    // Orphaned, as a leftover is: not under the agent that may be running this test.
    let out = Command::new("sh")
        .args(["-c", "sleep 60 >/dev/null 2>&1 & echo $!"])
        .current_dir(t.join("busy"))
        .output()
        .unwrap();
    let sleeper = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // Merged PR, a `dev up` service in its slot: `down --release`, then retired.
    // Below the ports the system gives to a `bind` of port 0 (Linux from 32768, macOS from 49152):
    // no test running beside this one can be given it before `dev up` uses it. Under `dev_env`'s
    // range, which starts at 20000.
    let port = (12000 + std::process::id() as u16 % 4000..20000)
        .find(|&p| std::net::TcpListener::bind(("127.0.0.1", p)).is_ok())
        .expect("a free port below 20000");
    let served_dir = t.join("served");
    git(
        &a,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "served",
            served_dir.to_str().unwrap(),
        ],
    );
    std::fs::create_dir_all(served_dir.join(".agent-fleet")).unwrap();
    std::fs::write(
        served_dir.join(".agent-fleet/dev.toml"),
        format!(
            "[slots]\nmax = 3\nstep = 1\nports = {{ app = {port} }}\n\
             [services.app]\nrun = \"exec sleep 60\"\n"
        ),
    )
    .unwrap();
    git(&served_dir, &["add", "."]);
    git(&served_dir, &["commit", "-q", "-m", "dev.toml"]);
    git(&served_dir, &["push", "-q", "origin", "served"]);
    let served = git(&served_dir, &["rev-parse", "HEAD"]);
    branch(&a, "local", false, false); // local-only commit: kept
    branch(&a, "pushed", false, true); // on origin: deleted
    let b = repo(t, "b");
    let closed = branch(&b, "closed", true, false); // closed PR, never pushed: retires

    let a_prs = [
        pr("merged", "MERGED", &merged, 1),
        pr("open", "OPEN", &open, 2),
        pr("dirty", "MERGED", &dirty, 3),
        pr("locked", "MERGED", &locked, 4),
        pr("busy", "MERGED", &busy, 5),
        pr("served", "MERGED", &served, 6),
    ];
    let gh = format!(
        "#!/bin/sh\ncase \"$*\" in\n\
         *owner/a*isCrossRepository*) echo '[{{\"number\":2,\"headRefName\":\"open\",\"isCrossRepository\":false}}]' ;;\n\
         *isCrossRepository*) echo '[]' ;;\n\
         *owner/a*) echo '[{}]' ;;\n*owner/b*) echo '[{}]' ;;\n\
         *) echo '[]' ;;\nesac\n",
        a_prs.join(","),
        pr("closed", "CLOSED", &closed, 9)
    );
    let gh_path = t.join("gh");
    write_script(&gh_path, &gh);

    let config = t.join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("fleet.toml"),
        format!(
            "[repos]\n\"owner/a\" = \"{}\"\n\"owner/b\" = \"{}\"\n",
            a.display(),
            b.display()
        ),
    )
    .unwrap();
    // Merged PRs count only of a repository whose origin is on GitHub (#2141). Every push is
    // done; the ssh below answers a fetch from the bare origin here, off the network. A fetch
    // that fails proves no branch pushed or in main.
    for (dir, name) in [(&a, "a"), (&b, "b")] {
        let url = format!("git@github.com:owner/{name}.git");
        git(dir, &["remote", "set-url", "origin", &url]);
    }
    // No hub answers on port 1: the command reads the (empty) local replica instead.
    let home = t.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("token"), "t").unwrap();
    std::fs::write(home.join("replica.db"), "").unwrap();
    // `ssh git@github.com "git-upload-pack 'owner/a.git'"`, served by the origin in `t`.
    let ssh = t.join("ssh");
    write_script(
        &ssh,
        &format!(
            "#!/bin/sh\nfor last; do :; done\nname=${{last#*owner/}}\nexec git-upload-pack \"{}/${{name%\\'}}\"\n",
            t.display()
        ),
    );
    let run_in = |dir: &Path, args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
            .args(["--hub", "http://127.0.0.1:1", "--host-name", "h"])
            .args(args)
            .current_dir(dir)
            .closed_home(&home)
            .env("AGENT_FLEET_HOME", &home)
            .env("AGENT_FLEET_DEV_SHARED", t.join("claims"))
            .env("AGENT_FLEET_CONFIG_DIR", &config)
            .env("AGENT_FLEET_GH", &gh_path)
            .env("GIT_SSH_COMMAND", &ssh)
            .env_remove("AGENT_FLEET_INSTANCE")
            .output()
            .unwrap();
        ok(out, &format!("agent-fleet {args:?}"))
    };
    let fleet = |args: &[&str]| run_in(&a, args);
    run_in(&served_dir, &["dev", "up", "--app"]);

    let ls = fleet(&["dev", "ls"]);
    assert!(ls.contains("owner/a") && ls.contains("owner/b"), "{ls}");
    assert!(ls.contains("#2 open"), "{ls}");
    assert!(
        ls.contains(&format!(
            "slot 1 (served), ports app {}, running app",
            port + 1
        )),
        "{ls}"
    );
    let out = fleet(&["dev", "clean"]);
    assert!(out.contains("dev down --release: slot 1 (served)"), "{out}");
    assert!(out.contains(&format!("stop {sleeper} sleep 60")), "{out}");
    assert!(out.contains(&format!("stopped {sleeper} TERM")), "{out}");
    let alive = Command::new("kill")
        .args(["-0", &sleeper])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!alive.success(), "{sleeper} still runs");
    assert!(!t.join("busy").exists(), "{out}");
    assert!(out.contains("released slot 1, stopped app"), "{out}");
    assert!(!served_dir.exists(), "{out}");
    assert!(fleet(&["dev", "prune"]).contains("nothing to prune"));
    assert!(out.contains("[merged: pr]"), "{out}");
    assert!(out.contains("[closed: pr]"), "{out}");
    assert!(out.contains("delete pushed (pushed)"), "{out}");
    assert!(out.contains("uncommitted files"), "{out}");
    assert!(
        out.contains(&format!("locked, stale (pid {pid} gone): git -C ")),
        "{out}"
    );
    let has = |repo: &Path, b: &str| {
        git(repo, &["branch", "--format=%(refname:short)"])
            .lines()
            .any(|l| l == b)
    };
    assert!(
        !has(&a, "merged") && !has(&a, "pushed") && !has(&b, "closed"),
        "{out}"
    );
    for kept in ["open", "dirty", "locked", "local", "main"] {
        assert!(has(&a, kept), "{kept}: {out}");
    }
    assert!(!t.join("merged").exists() && !t.join("closed").exists());
    assert!(t.join("open").exists() && t.join("dirty").exists() && t.join("locked").exists());

    // Without a finished PR a tree goes once it has been idle (#1229): one `in main`, and the
    // open PR's, whose branch stays. A fresh one shows when it will go.
    let idle = t.join("in-main");
    git(
        &a,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "in-main",
            idle.to_str().unwrap(),
        ],
    );
    let ls = fleet(&["dev", "ls"]);
    assert!(ls.contains("keep: goes in 71h"), "{ls}");
    backdate(&idle);
    backdate(&t.join("open"));
    let ls = fleet(&["dev", "ls"]);
    assert!(ls.contains("retire (idle 3d)"), "{ls}");
    let out = fleet(&["dev", "clean"]);
    assert!(!idle.exists() && !t.join("open").exists(), "{out}");
    assert!(!has(&a, "in-main") && has(&a, "open"), "{out}");
    assert!(t.join("dirty").exists() && t.join("locked").exists() && a.exists());

    // A connected checkout that is itself a linked worktree stays, and so does a tree while
    // another lies below it, here a locked one.
    let (linked, outer) = (t.join("linked-co"), t.join("outer"));
    let inner = outer.join("in");
    std::fs::write(a.join(".git/info/exclude"), "in/\n").unwrap();
    for (name, dir) in [("linked-co", &linked), ("outer", &outer), ("inner", &inner)] {
        git(
            &a,
            &["worktree", "add", "-q", "-b", name, dir.to_str().unwrap()],
        );
    }
    git(&a, &["worktree", "lock", inner.to_str().unwrap()]);
    let toml = std::fs::read_to_string(config.join("fleet.toml")).unwrap();
    std::fs::write(
        config.join("fleet.toml"),
        format!("{toml}\"owner/c\" = \"{}\"\n", linked.display()),
    )
    .unwrap();
    backdate(&linked);
    backdate(&outer);
    let out = fleet(&["dev", "clean"]);
    assert!(linked.exists() && outer.exists() && inner.exists(), "{out}");
    let ls = fleet(&["dev", "ls"]);
    assert!(ls.contains("a connected repository's checkout"), "{ls}");
    assert!(ls.contains("lies below it"), "{ls}");
}

/// `dev clean` of the one repository `a` under `t`, whose `gh` calls `branch` merged.
fn clean_merged(t: &Path, a: &Path, branch: &str, tip: &str) -> impl Fn(&Path, &[&str]) -> String {
    let gh_path = t.join("gh");
    write_script(
        &gh_path,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*isCrossRepository*) echo '[]' ;;\n\
             *owner/a*) echo '[{}]' ;;\n*) echo '[]' ;;\nesac\n",
            pr(branch, "MERGED", tip, 1)
        ),
    );
    let config = t.join("config");
    std::fs::create_dir_all(&config).unwrap();
    let repos = format!("[repos]\n\"owner/a\" = \"{}\"\n", a.display());
    std::fs::write(config.join("fleet.toml"), repos).unwrap();
    let url = "git@github.com:owner/a.git";
    git(a, &["remote", "set-url", "origin", url]);
    let home = t.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("token"), "t").unwrap();
    std::fs::write(home.join("replica.db"), "").unwrap();
    let claims = t.join("claims");
    move |dir: &Path, args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_agent-fleet"))
            .args(["--hub", "http://127.0.0.1:1", "--host-name", "h"])
            .args(args)
            .current_dir(dir)
            .closed_home(&home)
            .env("AGENT_FLEET_HOME", &home)
            .env("AGENT_FLEET_DEV_SHARED", &claims)
            .env("AGENT_FLEET_CONFIG_DIR", &config)
            .env("AGENT_FLEET_GH", &gh_path)
            .env("GIT_SSH_COMMAND", "false")
            .env_remove("AGENT_FLEET_INSTANCE")
            .output()
            .unwrap();
        ok(out, &format!("agent-fleet {args:?}"))
    }
}

/// #2034: the hook of a finished tree runs while its dev slot is still claimed, and the slot is
/// freed once the tree is gone.
#[test]
fn a_finished_trees_hook_runs_with_the_dev_slot_claimed_which_is_freed_after() {
    let t = tempfile::tempdir().unwrap();
    let t = &t.path().canonicalize().unwrap();
    let a = repo(t, "a");
    let tree = t.join("served");
    branch(&a, "served", true, true);
    let port = (12000 + std::process::id() as u16 % 4000..20000)
        .rev()
        .find(|&p| std::net::TcpListener::bind(("127.0.0.1", p)).is_ok())
        .expect("a free port below 20000");
    std::fs::create_dir_all(tree.join(".agent-fleet")).unwrap();
    std::fs::write(
        tree.join(".agent-fleet/dev.toml"),
        format!(
            "[slots]\nmax = 3\nstep = 1\nports = {{ app = {port} }}\n\
             [services.app]\nrun = \"exec sleep 60\"\n"
        ),
    )
    .unwrap();
    git(&tree, &["add", "."]);
    git(&tree, &["commit", "-q", "-m", "dev.toml"]);
    git(&tree, &["push", "-q", "origin", "served"]);
    let tip = git(&tree, &["rev-parse", "HEAD"]);
    let seen = t.join("slots-seen");
    std::fs::create_dir_all(a.join(".agent-fleet")).unwrap();
    write_script(
        &a.join(".agent-fleet/hook"),
        &format!(
            "#!/bin/sh\ncat \"$AGENT_FLEET_HOME/dev/slots.json\" > '{}'\n\
             git worktree remove \"$2\"\n",
            seen.display()
        ),
    );
    let run = clean_merged(t, &a, "served", &tip);
    run(&tree, &["dev", "up", "--app"]);
    let out = run(&a, &["dev", "clean"]);
    assert!(!tree.exists(), "{out}");
    let seen = std::fs::read_to_string(seen).unwrap();
    assert!(seen.contains(tree.to_str().unwrap()), "{seen}");
    assert!(run(&a, &["dev", "prune"]).contains("nothing to prune"));
    let slots = std::fs::read_to_string(t.join("home/dev/slots.json")).unwrap();
    assert!(!slots.contains(tree.to_str().unwrap()), "{slots}");
}

/// #2034: a script that may not run is found out before anything in the tree is stopped.
#[test]
fn a_script_that_may_not_run_keeps_the_tree_and_what_runs_in_it() {
    let t = tempfile::tempdir().unwrap();
    let t = &t.path().canonicalize().unwrap();
    let a = repo(t, "a");
    let tree = t.join("busy");
    let tip = branch(&a, "busy", true, true);
    // Not the default branch's: it may not run.
    std::fs::create_dir_all(a.join(".agent-fleet")).unwrap();
    write_script(&a.join(".agent-fleet/retire.sh"), "#!/bin/sh\nexit 0\n");
    let out = Command::new("sh")
        .args(["-c", "sleep 30 >/dev/null 2>&1 & echo $!"])
        .current_dir(&tree)
        .output()
        .unwrap();
    let sleeper = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let run = clean_merged(t, &a, "busy", &tip);
    let out = run(&a, &["dev", "clean"]);
    assert!(tree.exists(), "{out}");
    assert!(out.contains("keep worktree"), "{out}");
    let alive = Command::new("kill")
        .args(["-0", &sleeper])
        .status()
        .unwrap();
    assert!(alive.success(), "{sleeper} was stopped: {out}");
}

/// Makes every time the idle rule reads in `tree` ten days old.
fn backdate(tree: &Path) {
    let gitdir = std::path::PathBuf::from(git(tree, &["rev-parse", "--absolute-git-dir"]));
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 86400);
    let seconds = then
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let log = gitdir.join("logs/HEAD");
    let entries: String = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| {
            // An entry with no message has no tab.
            let (head, message) = line.split_once('\t').unwrap_or((line, ""));
            let mut words: Vec<String> = head.split(' ').map(str::to_string).collect();
            let at = words.len() - 2;
            words[at] = seconds.to_string();
            format!("{}\t{message}\n", words.join(" "))
        })
        .collect();
    std::fs::write(&log, entries).unwrap();
    for file in [gitdir.join("commondir"), gitdir.join("HEAD"), tree.into()] {
        std::fs::File::open(file)
            .unwrap()
            .set_modified(then)
            .unwrap();
    }
}

/// Writes an executable script from a child process: a write descriptor held here would be
/// inherited by a child another test thread forks, and running the script then fails with
/// "Text file busy".
fn write_script(path: &std::path::Path, body: &str) {
    let ok = std::process::Command::new("sh")
        .args([
            "-c",
            "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"",
            "sh",
            body,
        ])
        .arg(path)
        .status()
        .unwrap()
        .success();
    assert!(ok, "write {}", path.display());
}
