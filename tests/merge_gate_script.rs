//! `scripts/merge-gate.sh` (#1084): it builds the merge of the PR head into the base tip itself,
//! so a base that moved after the PR opened is in the result and a conflict refuses.

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn commit(dir: &Path, file: &str, body: &str) -> String {
    std::fs::write(dir.join(file), body).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", file]);
    git(dir, &["rev-parse", "HEAD"])
}

/// `<t>/origin.git`, a checkout `<t>/work` on main, and a fake `cargo` that records the files of
/// the tree it runs in. Returns (work, head sha of PR #7 opened on the first base).
fn setup(t: &Path) -> (PathBuf, String) {
    let origin = t.join("origin.git");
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
    let work = t.join("work");
    git(
        t,
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    git(&work, &["checkout", "-q", "-b", "main"]);
    commit(&work, "base.txt", "1");
    git(&work, &["push", "-q", "origin", "main"]);
    git(&work, &["checkout", "-q", "-b", "pr"]);
    let head = commit(&work, "pr.txt", "pr");
    git(&work, &["push", "-q", "origin", "pr:refs/pull/7/head"]);
    git(&work, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(work.join("scripts")).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/merge-gate.sh"),
        work.join("scripts/merge-gate.sh"),
    )
    .unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/lint-agents.sh"),
        work.join("scripts/lint-agents.sh"),
    )
    .unwrap();
    std::fs::write(work.join("scripts/merge-gate.known-failures"), "").unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/gate-report.sh"),
        work.join("scripts/gate-report.sh"),
    )
    .unwrap();
    let bin = t.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let cargo = bin.join("cargo");
    // Written by a child shell, as `write_script` in main.rs does: a descriptor held here would
    // make the exec fail with "Text file busy" when another test thread forks meanwhile.
    let ok = Command::new("sh")
        .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
        .arg("#!/bin/sh\nls >> \"$FAKE_CARGO_LOG\"\necho \"$*\" >> \"$FAKE_CARGO_LOG.args\"\necho \"${AGENT_FLEET_MERGE_STACK-unset}\" >> \"$FAKE_CARGO_LOG.stack\"\ncase \"$*\" in \"${FAKE_CARGO_FAIL:-none}\"*) exit 101 ;; esac\nmkdir -p target/debug\nprintf '#!/bin/sh\\necho \"%s\"\\nexit %s\\n' \"${FAKE_REPLAY_SAYS:-replay: no difference}\" \"${FAKE_REPLAY_EXIT:-0}\" > target/debug/agent-fleet\nchmod 755 target/debug/agent-fleet\n")
        .arg(&cargo)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    (work, head)
}

fn gate(t: &Path, work: &Path, head: &str, base: &str) -> (bool, String) {
    gate_with(t, work, head, base, &[])
}

fn gate_with(
    t: &Path,
    work: &Path,
    head: &str,
    base: &str,
    env: &[(&str, &str)],
) -> (bool, String) {
    let (ok, _, err) = gate_output(t, work, head, base, env);
    (ok, err)
}

/// As `gate_with`, with stdout too.
fn gate_output(
    t: &Path,
    work: &Path,
    head: &str,
    base: &str,
    env: &[(&str, &str)],
) -> (bool, String, String) {
    let path = format!(
        "{}:{}",
        t.join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    let out = Command::new("sh")
        .arg("scripts/merge-gate.sh")
        .arg(head)
        .current_dir(work)
        .env("PATH", path)
        .env("AGENT_FLEET_MERGE_PR", "o/r#7")
        .env("AGENT_FLEET_MERGE_BASE", base)
        .env_remove("AGENT_FLEET_MERGE_STACK")
        .env("FAKE_CARGO_LOG", t.join("cargo.log"))
        .envs(env.iter().copied())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn the_gate_builds_the_head_on_a_base_that_moved_after_the_pr_opened() {
    let t = tempfile::tempdir().unwrap();
    let (work, head) = setup(t.path());
    let tip = commit(&work, "later.txt", "2");
    git(&work, &["push", "-q", "origin", "main"]);
    // The checkout's main lags origin: the gate still merges into the base it is given.
    git(&work, &["reset", "-q", "--hard", "HEAD~1"]);
    let (ok, err) = gate(t.path(), &work, &head, &tip);
    assert!(ok, "{err}");
    let seen = std::fs::read_to_string(t.path().join("cargo.log")).unwrap();
    for f in ["base.txt", "later.txt", "pr.txt"] {
        assert!(
            seen.contains(f),
            "{f} missing from the merge result: {seen}"
        );
    }
    // A second run reuses the warm tree.
    assert!(gate(t.path(), &work, &head, &tip).0);
}

#[test]
fn two_hosts_runs_beside_the_other_tests_and_either_failing_refuses() {
    let t = tempfile::tempdir().unwrap();
    let (work, head) = setup(t.path());
    std::fs::create_dir_all(work.join("tests/deep")).unwrap();
    for f in ["tests/a.rs", "tests/two_hosts.rs", "tests/deep/main.rs"] {
        std::fs::write(work.join(f), "").unwrap();
    }
    git(&work, &["add", "tests"]);
    git(&work, &["commit", "-q", "-m", "tests"]);
    git(&work, &["push", "-q", "origin", "main"]);
    let tip = git(&work, &["rev-parse", "HEAD"]);
    let (ok, err) = gate(t.path(), &work, &head, &tip);
    assert!(ok, "{err}");
    let args = std::fs::read_to_string(t.path().join("cargo.log.args")).unwrap();
    let mut ran: Vec<&str> = args
        .lines()
        .filter(|l| l.starts_with("test ") && *l != "test --no-run")
        .collect();
    ran.sort_unstable();
    assert_eq!(
        ran,
        [
            "test --bins --test a --test deep --",
            "test --test two_hosts --"
        ]
    );
    for failing in ["test --test two_hosts", "test --bins"] {
        let env = [("FAKE_CARGO_FAIL", failing)];
        let (ok, err) = gate_with(t.path(), &work, &head, &tip, &env);
        assert!(!ok && err.contains("cargo test failed"), "{failing}: {err}");
    }
}

#[test]
fn the_gates_own_target_is_removed_when_over_the_limit_and_only_then() {
    let t = tempfile::tempdir().unwrap();
    let (work, head) = setup(t.path());
    // As here: the gate's `git clean` leaves an ignored target/.
    let tip = commit(&work, ".gitignore", "target/\n");
    git(&work, &["push", "-q", "origin", "main"]);
    // The first run makes the gate's tree and, with the fake cargo, its target/.
    assert!(gate(t.path(), &work, &head, &tip).0);
    let cleaned = || {
        let args = std::fs::read_to_string(t.path().join("cargo.log.args")).unwrap();
        args.lines()
            .filter(|l| l.starts_with("clean "))
            .map(String::from)
            .collect::<Vec<_>>()
    };
    assert!(gate(t.path(), &work, &head, &tip).0);
    assert!(cleaned().is_empty(), "under 20 GB: {:?}", cleaned());
    let env = [("AGENT_FLEET_GATE_TARGET_MAX_KB", "0")];
    assert!(gate_with(t.path(), &work, &head, &tip, &env).0);
    let tree = t.path().canonicalize().unwrap().join("merge-gate.result");
    let want = format!("clean -q --target-dir {}/target", tree.display());
    assert_eq!(cleaned(), [want]);
}

#[test]
fn an_unformatted_merge_result_is_refused_before_anything_is_built() {
    let t = tempfile::tempdir().unwrap();
    let (work, head) = setup(t.path());
    let tip = git(&work, &["rev-parse", "HEAD"]);
    let env = [("FAKE_CARGO_FAIL", "fmt --check")];
    let (ok, err) = gate_with(t.path(), &work, &head, &tip, &env);
    assert!(!ok && err.contains("cargo fmt failed"), "{err}");
    let args = std::fs::read_to_string(t.path().join("cargo.log.args")).unwrap();
    assert_eq!(args, "fmt --check\n");
}

#[test]
fn a_host_without_tmux_passes_and_says_that_the_live_tests_are_skipped() {
    let t = tempfile::tempdir().unwrap();
    let (work, head) = setup(t.path());
    let tip = git(&work, &["rev-parse", "HEAD"]);
    // What the gate says on stdout, with a `tmux` that ends with `exit`.
    let said = |exit: u8| {
        let ok = Command::new("sh")
            .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
            .arg(format!("#!/bin/sh\nexit {exit}\n"))
            .arg(t.path().join("bin/tmux"))
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let (ok, out, err) = gate_output(t.path(), &work, &head, &tip, &[]);
        assert!(ok, "{err}");
        out
    };
    let line = "tmux is missing on this host";
    let without = said(127);
    assert!(without.contains(line), "{without}");
    let with = said(0);
    assert!(!with.contains(line), "{with}");
}

#[test]
fn a_conflict_refuses_and_a_moved_head_refuses() {
    let t = tempfile::tempdir().unwrap();
    let (work, head) = setup(t.path());
    let tip = commit(&work, "pr.txt", "base wrote it too");
    git(&work, &["push", "-q", "origin", "main"]);
    let (ok, err) = gate(t.path(), &work, &head, &tip);
    assert!(!ok && err.contains("does not merge cleanly"), "{err}");
    let (ok, err) = gate(t.path(), &work, &"0".repeat(40), &tip);
    assert!(!ok && err.contains("not 0000"), "{err}");
}

#[test]
fn a_reducer_pr_is_refused_on_a_changed_fold_unless_the_body_names_it() {
    let t = tempfile::tempdir().unwrap();
    let (work, _) = setup(t.path());
    git(&work, &["checkout", "-q", "-b", "red", "pr"]);
    std::fs::create_dir_all(work.join("src")).unwrap();
    let head = commit(&work, "src/state.rs", "x");
    git(
        &work,
        &["push", "-q", "-f", "origin", "red:refs/pull/7/head"],
    );
    git(&work, &["checkout", "-q", "main"]);
    let tip = git(&work, &["rev-parse", "HEAD"]);
    let gh = t.path().join("bin/gh");
    let ok = Command::new("sh")
        .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
        .arg("#!/bin/sh\nprintf '%s\\n' \"$FAKE_BODY\"\n")
        .arg(&gh)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let db = t.path().join("events.db");
    let db = db.to_str().unwrap();
    let run = |exit: &'static str, body: &'static str| {
        let says = if exit == "1" {
            "replay: 3 places differ in 1 shapes"
        } else {
            "replay: no difference"
        };
        gate_with(
            t.path(),
            &work,
            &head,
            &tip,
            &[
                ("AGENT_FLEET_REPLAY_DB", db),
                ("FAKE_REPLAY_EXIT", exit),
                ("FAKE_REPLAY_SAYS", says),
                ("FAKE_BODY", body),
            ],
        )
    };
    assert!(run("0", "").0, "an unchanged fold passes");
    let (ok, err) = run("1", "no marker");
    assert!(!ok && err.contains("replay: expected"), "{err}");
    assert!(
        run("1", "text\nreplay: expected\n").0,
        "a named change passes"
    );
}

#[test]
fn a_pr_that_trips_an_agents_rule_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let (work, _) = setup(t.path());
    git(&work, &["checkout", "-q", "-b", "bad", "pr"]);
    std::fs::create_dir_all(work.join("src")).unwrap();
    let head = commit(
        &work,
        "src/x.rs",
        "fn f() {\n    std::fs::remove_dir_all(\"x\").ok();\n}\n",
    );
    git(
        &work,
        &["push", "-q", "-f", "origin", "bad:refs/pull/7/head"],
    );
    git(&work, &["checkout", "-q", "main"]);
    let tip = git(&work, &["rev-parse", "HEAD"]);
    let (ok, err) = gate(t.path(), &work, &head, &tip);
    assert!(!ok && err.contains("lint-agents tripped"), "{err}");
}

/// #2006: a batch's stack is tested as it is, after every PR head in it was checked, and the
/// gate says which tree that was.
#[test]
fn the_gate_tests_a_stack_as_it_is_and_says_its_tree() {
    let t = tempfile::tempdir().unwrap();
    let (work, head) = setup(t.path());
    git(&work, &["checkout", "-q", "-b", "other"]);
    let other = commit(&work, "other.txt", "2");
    git(&work, &["push", "-q", "origin", "other:refs/pull/8/head"]);
    git(&work, &["checkout", "-q", "main"]);
    let base = git(&work, &["rev-parse", "HEAD"]);
    let squash = |head: &str, on: &str| {
        let tree = git(&work, &["merge-tree", "--write-tree", on, head]);
        git(&work, &["commit-tree", &tree, "-p", on, "-m", "batch"])
    };
    let tip = squash(&other, &squash(&head, &base));
    let tree = git(&work, &["rev-parse", &format!("{tip}^{{tree}}")]);
    let heads = format!("7:{head} 8:{other}");
    let env = [("AGENT_FLEET_MERGE_STACK", heads.as_str())];

    let path = format!(
        "{}:{}",
        t.path().join("bin").display(),
        std::env::var("PATH").unwrap()
    );
    let out = Command::new("sh")
        .args(["scripts/merge-gate.sh", &tip])
        .current_dir(&work)
        .env("PATH", path)
        .env("AGENT_FLEET_MERGE_PR", "o/r#8")
        .env("AGENT_FLEET_MERGE_BASE", &base)
        .env("FAKE_CARGO_LOG", t.path().join("cargo.log"))
        .envs(env)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(said.contains(&format!("passed tree {tree}")), "{said}");
    let seen = std::fs::read_to_string(t.path().join("cargo.log")).unwrap();
    assert!(
        seen.contains("pr.txt") && seen.contains("other.txt"),
        "{seen}"
    );

    // What the gate runs, this crate's own tests of the script included, gets no stack.
    let inner = std::fs::read_to_string(t.path().join("cargo.log.stack")).unwrap();
    assert!(inner.lines().all(|l| l == "unset"), "{inner}");

    // A head that moved since the stack was built refuses before anything is built.
    let stale = format!("7:{base} 8:{other}");
    let (ok, err) = gate_with(
        t.path(),
        &work,
        &tip,
        &base,
        &[("AGENT_FLEET_MERGE_STACK", stale.as_str())],
    );
    assert!(!ok && err.contains("the head of #7 is not"), "{err}");
}
