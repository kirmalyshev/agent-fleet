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
    git(&work, &["config", "maintenance.auto", "false"]);
    commit(&work, "base.txt", "1");
    // The gate reads its replay list out of the commits.
    std::fs::create_dir_all(work.join("scripts")).unwrap();
    let list = include_str!("../scripts/replay-files.txt");
    commit(&work, "scripts/replay-files.txt", list);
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
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/webkit-gate.sh"),
        work.join("scripts/webkit-gate.sh"),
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
        .arg("#!/bin/sh\nls >> \"$FAKE_CARGO_LOG\"\necho \"$*\" >> \"$FAKE_CARGO_LOG.args\"\necho \"${GIT_CONFIG_SYSTEM-} $*\" >> \"$FAKE_CARGO_LOG.system\"\necho \"${AGENT_FLEET_MERGE_STACK-unset}\" >> \"$FAKE_CARGO_LOG.stack\"\ncase \"$*\" in 'build -q') case $PWD in *merge-gate.replay) eval \"${FAKE_BASE-}\" ;; esac ;; clippy*) eval \"${FAKE_CLIPPY-}\" ;; 'test --no-run'*) eval \"${FAKE_COMPILE-}\" ;; esac\ncase \"$*\" in *--list*) sed 's/$/: test/' \"$FAKE_LIST\"; exit 0 ;; 'test --no-fail-fast --bin agent-fleet -- --exact'*) [ \"${FAKE_CARGO_FAIL:-}\" != short ] || exit 101; echo \"test result: ok. ${FAKE_PASSED:-9} passed; 0 failed\"; exit 0 ;; 'test --no-fail-fast --test '*) [ -n \"${FAKE_BESIDE-}\" ] || { echo \"test result: ok. ${FAKE_PASSED:-9} passed; 0 failed\"; [ \"$4\" = two_hosts ] || exit 0; } ;; esac\nsays=\ncase \"$*\" in *--exact*) says=${FAKE_AGAIN-} ;; 'test --no-fail-fast --test two_hosts'*) says=${FAKE_BESIDE-} ;; 'test --no-fail-fast --bins'*) says=${FAKE_MAIN-} ;; esac\nif [ -n \"$says\" ]; then [ \"$says\" != hang ] || sleep 30; cat \"$says\"; grep -q '^test result: FAILED\\|process didn' \"$says\" && exit 101; exit 0; fi\ncase \"$*\" in \"${FAKE_CARGO_FAIL:-none}\"*) exit 101 ;; esac\nmkdir -p target/debug\nprintf '#!/bin/sh\\necho \"%s\"\\nexit %s\\n' \"${FAKE_REPLAY_SAYS:-replay: no difference}\" \"${FAKE_REPLAY_EXIT:-0}\" > target/debug/agent-fleet\nchmod 755 target/debug/agent-fleet\n")
        .arg(&cargo)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    // No case reaches GitHub: this one records what it was asked and prints the list's comments.
    let ok = Command::new("sh")
        .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
        .arg("#!/bin/sh\necho \"$*\" >> \"$FAKE_CARGO_LOG.gh\"\n[ \"$2\" != view ] || { printf '%s\\n' \"${FAKE_SEEN-}\"; exit \"${FAKE_VIEW_EXIT:-0}\"; }\n")
        .arg(bin.join("gh"))
        .status()
        .unwrap()
        .success();
    assert!(ok);
    // The toolchain the kept program of the replay is noted with.
    let ok = Command::new("sh")
        .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
        .arg("#!/bin/sh\n[ \"${FAKE_RUSTC-}\" = none ] || echo \"rustc ${FAKE_RUSTC:-1}\"\n")
        .arg(bin.join("rustc"))
        .status()
        .unwrap()
        .success();
    assert!(ok);
    std::fs::write(t.join("list"), guards("guard_tests").join("\n") + "\n").unwrap();
    (work, head)
}

/// The names the script's list `list` holds.
fn guards(list: &str) -> Vec<String> {
    let script = include_str!("../scripts/merge-gate.sh");
    let (_, from) = script.split_once(&format!("\n{list}='")).expect("the list");
    let (names, _) = from.split_once('\'').expect("its end");
    names.split_whitespace().map(String::from).collect()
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
    let mut cmd = Command::new("sh");
    // These tests run inside a gate, which has its own settings of these.
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        if name.starts_with("AGENT_FLEET_REPLAY_") || name.starts_with("AGENT_FLEET_GATE_") {
            cmd.env_remove(name);
        }
    }
    let out = cmd
        .arg("scripts/merge-gate.sh")
        .arg(head)
        .current_dir(work)
        .env("PATH", path)
        .env("AGENT_FLEET_MERGE_PR", "o/r#7")
        .env("AGENT_FLEET_MERGE_BASE", base)
        .env_remove("AGENT_FLEET_MERGE_STACK")
        .env("FAKE_CARGO_LOG", t.join("cargo.log"))
        .env("FAKE_LIST", t.join("list"))
        // The outer gate's git settings for its test runs would pass for this one's own (#2306).
        .env_remove("GIT_CONFIG_SYSTEM")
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
            "test --no-fail-fast --bins --test a --test deep --",
            "test --no-fail-fast --test two_hosts --"
        ]
    );
    for failing in [
        "test --no-fail-fast --test two_hosts",
        "test --no-fail-fast --bins",
    ] {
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
    let run = |says: &str, body: &str| {
        let exit = if says.ends_with("no difference") {
            "0"
        } else {
            "1"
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
    let differs = |paths: &[&str]| {
        let mut says = format!("replay: {n} places differ in {n} shapes", n = paths.len());
        for p in paths {
            says.push_str(&format!("\n  1 x {p}"));
        }
        says
    };
    assert!(
        run("replay: no difference", "").0,
        "an unchanged fold passes"
    );

    let two = differs(&["/lead_load/*/waits", "/hosts/*/session"]);
    let all = "text\r\nreplay: expected /lead_load /hosts/*/session\r\n";
    assert!(run(&two, all).0, "all covered");
    let split = "replay: expected /lead_load/\nreplay: expected /hosts (a new field)";
    assert!(run(&two, split).0, "lines add up");

    // #2036: one named path lets no other difference through.
    let renamed = differs(&["/lead_load/*", "/renamed/*", "/roles/*"]);
    let (ok, err) = run(&renamed, "replay: expected /lead_load");
    assert!(
        !ok && err.contains("the fold of the event log changed"),
        "{err}"
    );
    assert!(
        err.contains("1 x /renamed/*") && err.contains("1 x /roles/*"),
        "{err}"
    );
    assert!(!err.contains("1 x /lead_load"), "{err}");

    for body in [
        "no marker",
        "replay: expected",
        "replay: expected lead_load",
        "replay: expected /",
    ] {
        let (ok, err) = run(&two, body);
        assert!(!ok, "{body} covers nothing");
        assert!(err.contains("replay: expected /path"), "{err}");
    }
    let longer = differs(&["/lead_loads"]);
    assert!(!run(&longer, "replay: expected /lead_load").0);
    // `*` is the replay's own mask: it matches that character, not any name.
    let named = differs(&["/hosts/laptop/session"]);
    assert!(!run(&named, "replay: expected /hosts/*/session").0);
    assert!(!run(&named, "replay: expected /h*").0);

    let cut = "replay: 2 places differ in 2 shapes\n  1 x /lead_load";
    assert!(
        !run(cut, "replay: expected /lead_load").0,
        "a list cut short"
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
        .env_remove("GIT_CONFIG_SYSTEM")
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

/// #2055 in a batch: every difference is named by the lines of the stacked PRs that touch the
/// reducer, taken together, and a PR that does not touch it adds none.
#[test]
fn a_stack_names_its_replay_paths_with_the_lines_of_its_reducer_prs() {
    let t = tempfile::tempdir().unwrap();
    let (work, _) = setup(t.path());
    std::fs::create_dir_all(work.join("src/state")).unwrap();
    let base = git(&work, &["rev-parse", "main"]);
    let mut heads = Vec::new();
    for (n, file) in [(7, "src/state/a.rs"), (8, "src/state/b.rs"), (9, "c.txt")] {
        git(&work, &["checkout", "-q", "-B", "s", "main"]);
        std::fs::create_dir_all(work.join("src/state")).unwrap();
        let head = commit(&work, file, "x");
        let to = format!("s:refs/pull/{n}/head");
        git(&work, &["push", "-q", "-f", "origin", &to]);
        heads.push((n, head));
    }
    git(&work, &["checkout", "-q", "main"]);
    let mut tip = base.clone();
    for (_, head) in &heads {
        let tree = git(&work, &["merge-tree", "--write-tree", &tip, head]);
        tip = git(&work, &["commit-tree", &tree, "-p", &tip, "-m", "batch"]);
    }
    script(
        &t.path().join("bin/gh"),
        "#!/bin/sh\ncat \"$BODIES/$3\" 2>/dev/null\n",
    );
    let stack: Vec<String> = heads.iter().map(|(n, h)| format!("{n}:{h}")).collect();
    let stack = stack.join(" ");
    let db = t.path().join("events.db");
    let run = |bodies: [&str; 3]| {
        for (n, body) in [7, 8, 9].iter().zip(bodies) {
            std::fs::write(t.path().join(n.to_string()), body).unwrap();
        }
        gate_with(
            t.path(),
            &work,
            &tip,
            &base,
            &[
                ("AGENT_FLEET_MERGE_STACK", stack.as_str()),
                ("AGENT_FLEET_REPLAY_DB", db.to_str().unwrap()),
                ("FAKE_REPLAY_EXIT", "1"),
                (
                    "FAKE_REPLAY_SAYS",
                    "replay: 2 places differ in 2 shapes\n  1 x /a\n  1 x /b",
                ),
                ("BODIES", t.path().to_str().unwrap()),
            ],
        )
    };
    let (ok, err) = run(["replay: expected /a", "replay: expected /b", ""]);
    assert!(ok, "{err}");
    let (ok, err) = run(["replay: expected /a /b", "", ""]);
    assert!(ok, "one PR needs no line of its own: {err}");
    let (ok, err) = run(["replay: expected /a", "", "replay: expected /b"]);
    assert!(!ok && err.contains("1 x /b"), "{err}");
}

/// An executable script, written by a child shell: a descriptor held here would make the exec
/// fail with "Text file busy" when another test thread forks meanwhile.
fn script(path: &Path, body: &str) {
    let ok = Command::new("sh")
        .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
        .arg(body)
        .arg(path)
        .status()
        .unwrap()
        .success();
    assert!(ok);
}

/// A reducer change that nothing replayed passes, and says so.
#[test]
fn a_skipped_replay_is_said_aloud_for_a_reducer_change_only() {
    let t = tempfile::tempdir().unwrap();
    let (work, head) = setup(t.path());
    let base = git(&work, &["rev-parse", "main"]);
    let (ok, err) = gate(t.path(), &work, &head, &base);
    assert!(ok && !err.contains("REPLAY SKIPPED"), "{err}");

    git(&work, &["checkout", "-q", "-b", "red", "pr"]);
    std::fs::create_dir_all(work.join("src")).unwrap();
    let head = commit(&work, "src/state.rs", "x");
    git(
        &work,
        &["push", "-q", "-f", "origin", "red:refs/pull/7/head"],
    );
    git(&work, &["checkout", "-q", "main"]);
    let unset = [("AGENT_FLEET_REPLAY_DB", "")];
    let (ok, err) = gate_with(t.path(), &work, &head, &base, &unset);
    assert!(ok && err.contains("REPLAY SKIPPED"), "{err}");
}

/// PR #7 with `file` written on top, checked out back on main.
fn pr_that_writes(work: &Path, file: &str) -> String {
    git(work, &["checkout", "-q", "-B", "page", "pr"]);
    std::fs::create_dir_all(work.join(file).parent().unwrap()).unwrap();
    let head = commit(work, file, "x");
    git(
        work,
        &["push", "-q", "-f", "origin", "page:refs/pull/7/head"],
    );
    git(work, &["checkout", "-q", "main"]);
    head
}

/// A change of the page runs WebKit in the container, five times for a change of the web
/// packages or the theme; a red run or a missing image refuses, and only a red run blames the PR.
#[test]
fn a_change_of_the_board_page_runs_webkit_before_it_passes() {
    let t = tempfile::tempdir().unwrap();
    let (work, head) = setup(t.path());
    std::fs::create_dir_all(work.join("web")).unwrap();
    let package = r#"{"packageManager": "bun@0.0.0", "playwright": "1.2.3"}"#;
    std::fs::write(work.join("web/package.json"), package).unwrap();
    git(&work, &["add", "web"]);
    git(&work, &["commit", "-q", "-m", "web"]);
    git(&work, &["push", "-q", "origin", "main"]);
    let base = git(&work, &["rev-parse", "HEAD"]);
    for (name, body) in [
        ("bun", "[ \"$1\" != --version ] || echo 0.0.0"),
        (
            "docker",
            "echo \"$*\" >> \"$FAKE_CARGO_LOG.docker\"\n\
             [ \"$1\" != image ] || exit \"${FAKE_NO_IMAGE:-0}\"\n\
             [ \"$1\" != run ] || [ -z \"$FAKE_WEBKIT_ONCE\" ] || [ -e \"$FAKE_CARGO_LOG.once\" ] || { : >\"$FAKE_CARGO_LOG.once\"; exit 1; }\n\
             [ \"$1\" != run ] || { echo \"ℹ pass ${FAKE_PASSES:-3}\"; printf 'test at test/a.ts:359:3\\n✖ a tap (7.5ms)\\n'; exit \"${FAKE_WEBKIT_EXIT:-0}\"; }",
        ),
    ] {
        let ok = Command::new("sh")
            .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
            .arg(format!("#!/bin/sh\n{body}\n"))
            .arg(t.path().join("bin").join(name))
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }
    let runs = || {
        let log = std::fs::read_to_string(t.path().join("cargo.log.docker")).unwrap_or_default();
        std::fs::remove_file(t.path().join("cargo.log.docker")).ok();
        log.lines().filter(|l| l.starts_with("run ")).count()
    };
    let gate = |head: &str, env: &[(&str, &str)]| gate_output(t.path(), &work, head, &base, env);

    let (ok, _, err) = gate(&head, &[]);
    assert!(ok && runs() == 0, "no page in it: {err}");

    let head = pr_that_writes(&work, "web/src/a.ts");
    let (ok, out, err) = gate(&head, &[]);
    assert!(ok && out.contains("WebKit passed 1 of 1"), "{out}{err}");
    assert_eq!(runs(), 1);
    for red in [("FAKE_WEBKIT_EXIT", "1"), ("FAKE_PASSES", "0")] {
        let (ok, _, err) = gate(&head, &[red]);
        assert!(!ok && err.contains("failed on the merge result"), "{err}");
        assert!(err.contains("s: test/a.ts:359 a tap\n"), "{err}");
        runs();
    }
    let (ok, _, err) = gate(&head, &[("FAKE_NO_IMAGE", "1")]);
    assert!(!ok && err.contains("image is missing"), "{err}");
    assert!(
        !err.contains("failed on the merge result") && runs() == 0,
        "{err}"
    );

    // Red beside the other steps and green alone: it passes, and says so.
    let (ok, out, err) = gate(&head, &[("FAKE_WEBKIT_ONCE", "1")]);
    assert!(ok && out.contains("one run by itself"), "{out}{err}");
    assert_eq!(runs(), 2);

    for big in ["web/bun.lock", "web/src/theme/fleetTheme.ts"] {
        let head = pr_that_writes(&work, big);
        let (ok, out, err) = gate(&head, &[]);
        assert!(ok && out.contains("passed 5 of 5"), "{big}: {out}{err}");
        assert_eq!(runs(), 5, "{big}");
    }
}

/// What `cargo test --no-fail-fast` prints for a red target, as recorded from cargo.
fn red(target: &str, names: &[&str]) -> String {
    let mut s = "     Running tests (target/debug/deps/x-1)\n\nrunning 9 tests\n\nfailures:\n\n"
        .to_string();
    for n in names {
        s += &format!(
            "---- {n} stdout ----\n\nthread '{n}' panicked at x.rs:1:1:\nboom of {n}\n\n\n"
        );
    }
    s += "failures:\n";
    for n in names {
        s += &format!("    {n}\n");
    }
    s + &format!(
        "\ntest result: FAILED. 1 passed; {} failed; 0 ignored; 0 measured; 0 filtered out\n\n\
         error: test failed, to rerun pass `{target}`\nerror: 1 target failed:\n    `{target}`\n",
        names.len()
    )
}

fn green(passed: usize) -> String {
    format!("running {passed} tests\n\ntest result: ok. {passed} passed; 0 failed; 0 ignored\n")
}

/// One gate run over a repository with a few test files, for a PR that changes `changes`.
struct Red {
    ok: bool,
    out: String,
    err: String,
    cargo: String,
    /// Each call of cargo behind git's system settings it was given.
    system: String,
    gh: String,
    flaky: String,
}

fn red_gate(changes: &[&str], env: &[(&str, &str)], says: &[(&str, &str)]) -> Red {
    let t = tempfile::tempdir().unwrap();
    let (work, _) = setup(t.path());
    let write = |f: &str, body: &str| {
        std::fs::create_dir_all(work.join(f).parent().unwrap()).unwrap();
        std::fs::write(work.join(f), body).unwrap();
    };
    for f in [
        "src/main.rs",
        "src/state.rs",
        "src/merge.rs",
        "src/hub.rs",
        "src/a/b.rs",
        "src/a/b/tests.rs",
        "tests/other.rs",
        "tests/two_hosts.rs",
        "tests/common/mod.rs",
        "Cargo.toml",
    ] {
        write(f, "base");
    }
    git(&work, &["add", "src", "tests", "Cargo.toml"]);
    git(&work, &["commit", "-q", "-m", "files"]);
    git(&work, &["push", "-q", "origin", "main"]);
    let tip = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["checkout", "-q", "-b", "change"]);
    for f in changes {
        write(f, "changed");
        git(&work, &["add", f]);
    }
    git(&work, &["commit", "-q", "--allow-empty", "-m", "change"]);
    let head = git(&work, &["rev-parse", "HEAD"]);
    git(
        &work,
        &["push", "-q", "-f", "origin", "change:refs/pull/7/head"],
    );
    git(&work, &["checkout", "-q", "main"]);
    let files: Vec<(String, String)> = says
        .iter()
        .map(|(var, body)| {
            if *body == "hang" {
                return (var.to_string(), body.to_string());
            }
            let f = t.path().join(var);
            std::fs::write(&f, body).unwrap();
            (var.to_string(), f.display().to_string())
        })
        .collect();
    // The second run is told here by the whole suite's two runs.
    let mut all: Vec<(&str, &str)> = env.to_vec();
    all.push(("AGENT_FLEET_GATE_FULL", "1"));
    all.extend(files.iter().map(|(a, b)| (a.as_str(), b.as_str())));
    let (ok, out, err) = gate_output(t.path(), &work, &head, &tip, &all);
    let read = |f: &str| std::fs::read_to_string(t.path().join(f)).unwrap_or_default();
    Red {
        ok,
        out,
        err,
        cargo: read("cargo.log.args"),
        system: read("cargo.log.system"),
        gh: read("cargo.log.gh"),
        flaky: std::fs::read_dir(t.path().join("merge-gate.logs"))
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                let name = p.file_name().unwrap().to_string_lossy();
                name.starts_with("7.") && name.ends_with(".flaky.log")
            })
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect(),
    }
}

/// The second run needs `timeout`, which a Mac has not by itself: there a red test stays red.
fn has_timeout() -> bool {
    Command::new("sh")
        .args(["-c", "command -v timeout >/dev/null"])
        .status()
        .unwrap()
        .success()
}

const BIN: &str = "--bin agent-fleet";

#[test]
fn a_test_that_passes_on_its_second_run_is_named_last_and_listed_once() {
    if !has_timeout() {
        return;
    }
    let main = red(BIN, &["merge::tests::a", "hub::served_tests::b"]);
    let beside = red("--test two_hosts", &["c"]);
    // A change of the reducer: the replay's warning comes before the last lines.
    let r = red_gate(
        &["src/state.rs"],
        &[],
        &[
            ("FAKE_MAIN", &main),
            ("FAKE_AGAIN", &green(2)),
            ("FAKE_BESIDE", &beside),
        ],
    );
    // Two targets, one fake output of two passing tests: the one of a single test is short.
    assert!(!r.ok, "{}", r.err);
    let r = red_gate(
        &["src/state.rs"],
        &[],
        &[("FAKE_MAIN", &main), ("FAKE_AGAIN", &green(2))],
    );
    assert!(r.ok, "{}{}", r.out, r.err);
    // #2306: each run of tests, the second too, has git's upkeep off by the tested tree's file.
    let (runs, others): (Vec<&str>, Vec<&str>) = (r.system.lines())
        .partition(|l| l.contains(" test --no-fail-fast ") || l.contains(" -- --exact "));
    let off = |l: &&str| l.contains("/merge-gate.result/tests/no-upkeep.gitconfig ");
    assert_eq!(runs.len(), 3, "{}", r.system);
    assert!(runs.iter().all(off), "{}", r.system);
    assert!(
        !others.is_empty() && !others.iter().any(off),
        "{}",
        r.system
    );
    assert!(
        r.cargo.contains("test --bin agent-fleet -- --exact --test-threads=1 merge::tests::a hub::served_tests::b\n"),
        "{}",
        r.cargo
    );
    assert!(r.err.contains("REPLAY SKIPPED"), "{}", r.err);
    // Last: each test with what it said on the first run, then where the whole output is.
    let mut last: Vec<&str> = r.err.lines().rev().take(7).collect();
    last.reverse();
    for (lines, test) in last
        .chunks(3)
        .zip(["merge::tests::a", "hub::served_tests::b"])
    {
        let end = format!(" merge gate: passed on a second run: --bin agent-fleet {test}");
        assert!(lines[0].ends_with(&end), "{}", r.err);
        let thread = format!("    thread '{test}' panicked at x.rs:1:1:");
        assert_eq!(
            lines[1..],
            [thread, format!("    boom of {test}")],
            "{}",
            r.err
        );
    }
    let kept = last[6]
        .split_once(" merge gate: the whole output of both runs: ")
        .unwrap_or_else(|| panic!("{}", r.err))
        .1;
    assert!(kept.ends_with(".flaky.log"), "{kept}");
    assert_eq!(
        r.gh.matches("issue comment 2536 --repo o/r").count(),
        1,
        "{}",
        r.gh
    );
    assert!(
        r.gh.contains("- `--bin agent-fleet merge::tests::a`: passed the second run, load "),
        "{}",
        r.gh
    );
    assert!(r.gh.contains(", #7\n"), "{}", r.gh);
    assert!(r.flaky.contains("boom of merge::tests::a"), "{}", r.flaky);
    assert!(r.flaky.contains("test result: ok. 2 passed"), "{}", r.flaky);
    // The other test binary's alone.
    let r = red_gate(
        &[],
        &[],
        &[("FAKE_BESIDE", &beside), ("FAKE_AGAIN", &green(1))],
    );
    assert!(r.ok, "{}", r.err);
    assert!(
        r.cargo
            .contains("test --test two_hosts -- --exact --test-threads=1 c\n"),
        "{}",
        r.cargo
    );
}

#[test]
fn a_test_that_fails_again_or_does_not_run_or_hangs_stays_red() {
    if !has_timeout() {
        return;
    }
    let main = red(BIN, &["merge::tests::a"]);
    // The same test twice; `--exact` that matched nothing; a run over its time.
    for (again, env) in [
        (main.clone(), vec![]),
        (green(0), vec![]),
        (
            "hang".to_string(),
            vec![("AGENT_FLEET_GATE_RETRY_SECS", "1")],
        ),
    ] {
        let r = red_gate(&[], &env, &[("FAKE_MAIN", &main), ("FAKE_AGAIN", &again)]);
        assert!(
            !r.ok && r.err.contains("cargo test failed"),
            "{again}: {}",
            r.err
        );
        assert!(r.err.contains("failed test: merge::tests::a"), "{}", r.err);
        assert!(r.gh.contains("`: failed the second run"), "{}", r.gh);
        assert!(
            r.err
                .contains("failed on a second run: --bin agent-fleet merge::tests::a"),
            "{}",
            r.err
        );
    }
}

#[test]
fn no_second_run_over_three_tests_for_a_crash_or_for_what_the_prs_change() {
    if !has_timeout() {
        return;
    }
    let crash = "     Running tests/other.rs (x)\n\nrunning 1 test\n\
                 error: test failed, to rerun pass `--test other`\n\nCaused by:\n  \
                 process didn't exit successfully: `x` (signal: 6)\n\
                 error: 1 target failed:\n    `--test other`\n";
    let one = |name: &str| red(BIN, &[name]);
    let cases: [(&[&str], String, &str); 10] = [
        (
            &[],
            red(BIN, &["merge::a", "merge::b", "merge::c", "merge::d"]),
            "more than 3",
        ),
        (&[], crash.to_string(), "does not name its failed tests"),
        (
            &["src/merge.rs"],
            one("merge::tests::a"),
            "is in src/merge.rs",
        ),
        (
            &["src/hub.rs"],
            one("hub::served_tests::b"),
            "is in src/hub.rs",
        ),
        (&["src/a/b.rs"], one("a::b::tests::c"), "is in src/a/b.rs"),
        (
            &["src/a/b/tests.rs"],
            one("a::b::tests::c"),
            "is in src/a/b/tests.rs",
        ),
        (
            &["tests/other.rs"],
            red("--test other", &["c"]),
            "is in tests/other.rs",
        ),
        (
            &["tests/common/mod.rs"],
            one("merge::tests::a"),
            "what the tests share",
        ),
        (
            &["Cargo.toml"],
            one("merge::tests::a"),
            "what the tests share",
        ),
        (&[], one("gone::tests::a"), "no file found"),
    ];
    for (changes, main, why) in cases {
        let r = red_gate(
            changes,
            &[],
            &[("FAKE_MAIN", &main), ("FAKE_AGAIN", &green(1))],
        );
        assert!(!r.ok && r.out.contains(why), "{why}: {}{}", r.out, r.err);
        assert!(!r.cargo.contains("--exact"), "{why}: {}", r.cargo);
        assert!(r.gh.is_empty(), "{why}: {}", r.gh);
    }
    let r = red_gate(
        &[],
        &[("FAKE_CARGO_FAIL", "clippy")],
        &[("FAKE_AGAIN", &green(1))],
    );
    assert!(!r.ok && !r.cargo.contains("--exact"), "{}", r.cargo);
}

#[test]
fn a_test_listed_before_is_said_and_an_unreadable_list_holds_nothing_up() {
    if !has_timeout() {
        return;
    }
    let main = red(BIN, &["merge::tests::a"]);
    let says = [("FAKE_MAIN", main.as_str()), ("FAKE_AGAIN", &green(1))];
    let seen = "- `--bin agent-fleet merge::tests::a`: passed the second run, load 1.0";
    let r = red_gate(&[], &[("FAKE_SEEN", seen)], &says);
    assert!(r.ok, "{}", r.err);
    assert!(
        r.err
            .contains("listed twice in 7 days: merge::tests::a: open an issue with an owner"),
        "{}",
        r.err
    );
    let r = red_gate(&[], &[("FAKE_VIEW_EXIT", "1")], &says);
    assert!(r.ok, "{}", r.err);
    assert!(r.err.contains("could not read issue #2536"), "{}", r.err);
}

#[test]
fn every_guard_of_the_short_check_exists() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let targets = guards("guard_targets");
    let tests = guards("guard_tests");
    assert!(!targets.is_empty() && !tests.is_empty());
    for t in targets {
        assert!(root.join(format!("tests/{t}.rs")).is_file(), "tests/{t}.rs");
    }
    for name in tests {
        let (module, test) = name.split_once("::tests::").expect("a module's test");
        let file = root.join(format!("src/{}.rs", module.replace("::", "/")));
        let source = std::fs::read_to_string(&file).unwrap();
        assert!(source.contains(&format!("fn {test}()")), "{name}");
    }
}

/// One gate run for a PR on top of `main`'s tip that writes `changes`; `main` holds `base`.
/// Returns (passed, stdout, stderr, what cargo was asked).
fn short_gate(
    base: &[(&str, &str)],
    changes: &[(&str, &str)],
    env: &[(&str, &str)],
    listed: &[&str],
) -> (bool, String, String, String) {
    let t = tempfile::tempdir().unwrap();
    let (work, _) = setup(t.path());
    let write = |files: &[(&str, &str)]| {
        for (f, body) in files {
            std::fs::create_dir_all(work.join(f).parent().unwrap()).unwrap();
            std::fs::write(work.join(f), body).unwrap();
            git(&work, &["add", f]);
        }
        git(&work, &["commit", "-q", "--allow-empty", "-m", "files"]);
    };
    write(base);
    git(&work, &["push", "-q", "origin", "main"]);
    let tip = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["checkout", "-q", "-B", "short"]);
    write(changes);
    let head = git(&work, &["rev-parse", "HEAD"]);
    let refspec = "short:refs/pull/7/head";
    git(&work, &["push", "-q", "-f", "origin", refspec]);
    git(&work, &["checkout", "-q", "main"]);
    let mut list = guards("guard_tests");
    list.extend(listed.iter().map(|n| n.to_string()));
    std::fs::write(t.path().join("list"), list.join("\n") + "\n").unwrap();
    let env: Vec<(&str, String)> = env
        .iter()
        .map(|(k, v)| (*k, v.replace("HEAD_SHA", &head)))
        .collect();
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    // Programs of the case's own: a `gh` in place of the one `setup` wrote, and a `timeout`.
    for (key, name) in [("FAKE_GH", "gh"), ("FAKE_TIMEOUT", "timeout")] {
        for (_, body) in env.iter().filter(|(k, _)| *k == key) {
            script(&t.path().join("bin").join(name), body);
        }
    }
    // A `PATH` of the case's own, behind the fakes of `bin`.
    let path = env.iter().find(|(k, _)| *k == "ONLY_PATH");
    let path = path.map(|(_, dir)| format!("{}:{dir}", t.path().join("bin").display()));
    let mut env = env;
    if let Some(path) = &path {
        env.push(("PATH", path));
    }
    let (ok, out, err) = gate_output(t.path(), &work, &head, &tip, &env);
    let args = std::fs::read_to_string(t.path().join("cargo.log.args")).unwrap_or_default();
    (ok, out, err, args)
}

const A_TEST: &str = "#[test]\nfn t() {}\n";

#[test]
fn the_short_check_runs_the_tests_of_the_changed_files_and_the_guards() {
    let changes = [
        ("src/a/b.rs", A_TEST),
        ("src/c/mod.rs", "fn f() {}\n"),
        ("tests/x.rs", A_TEST),
        ("docs/notes.md", "n"),
        ("docs/page.md", "read by a source"),
    ];
    let base = [(
        "src/d.rs",
        "const P: &str = include_str!(\"../docs/page.md\");\n",
    )];
    let listed = [
        "a::b::tests::t",
        "xa::b::t",
        "d::tests::reads_it",
        "other::t",
    ];
    let (ok, out, err, args) = short_gate(&base, &changes, &[], &listed);
    assert!(ok, "{out}{err}");
    let run = args
        .lines()
        .find(|l| l.starts_with("test --no-fail-fast --bin agent-fleet -- --exact "))
        .unwrap_or_else(|| panic!("{args}"));
    let names: Vec<&str> = run.split(' ').skip(6).collect();
    let mut want = guards("guard_tests");
    want.extend(["a::b::tests::t".into(), "d::tests::reads_it".into()]);
    want.sort();
    assert_eq!(names, want);
    assert!(args.contains("--test module_pairs") && args.contains("--test x "));
    assert!(!args.contains("--bins"), "{args}");
    for said in [
        "tests of src/a/b.rs: 1 under a::b::",
        "src/c/mod.rs has no test of its own",
        "no test reads docs/notes.md",
        "clippy took",
    ] {
        assert!(out.contains(said), "{said}: {out}");
    }
}

#[test]
fn what_maps_to_no_test_runs_the_whole_suite_and_says_why() {
    for (file, why) in [
        ("Cargo.toml", "changes what is built or run"),
        ("programs/p.toml", "changes what is built or run"),
        ("tests/common/mod.rs", "is shared by the tests"),
        ("src/page.css", "no source includes it"),
        ("thing.bin", "is not mapped to a test"),
        ("src/e.rs", "has tests and none is named e::"),
    ] {
        let (ok, out, err, args) = short_gate(&[], &[(file, A_TEST)], &[], &[]);
        assert!(ok, "{file}: {out}{err}");
        assert!(
            out.contains("whole suite: ") && out.contains(why),
            "{file}: {out}"
        );
        assert!(
            args.contains("test --no-fail-fast --bins "),
            "{file}: {args}"
        );
    }
    let full = [("AGENT_FLEET_GATE_FULL", "1")];
    let (ok, out, err, args) = short_gate(&[], &[("src/a.rs", "")], &full, &[]);
    assert!(ok, "{out}{err}");
    assert!(
        args.contains("--bins ") && !args.contains("--exact"),
        "{args}"
    );
}

#[test]
fn a_changed_script_runs_the_tests_that_name_it() {
    let base = [
        ("tests/y.rs", "const S: &str = \"scripts/run.sh\";\n"),
        ("tests/z.rs", "const S: &str = \"scripts/outer.sh\";\n"),
        ("src/a.rs", "// scripts/run.sh\n#[test]\nfn t() {}\n"),
        ("scripts/outer.sh", "scripts/inner.sh\n"),
        (".github/workflows/w.yml", "run: scripts/ci-only.sh\n"),
    ];
    let changes = [
        ("scripts/run.sh", "x\n"),
        ("scripts/inner.sh", "x\n"),
        ("scripts/ci-only.sh", "x\n"),
        ("scripts/nobody.sh", "x\n"),
    ];
    let (ok, out, err, args) = short_gate(&base, &changes, &[], &["a::t"]);
    assert!(ok, "{out}{err}");
    assert!(!out.contains("whole suite: "), "{out}");
    assert!(out.contains("no test names scripts/nobody.sh"), "{out}");
    for target in ["--test y ", "--test z ", "--test ci_workflow "] {
        assert!(args.contains(target), "{target}: {args}");
    }
    assert!(args.contains(" a::t"), "{args}");
}

/// A list of tests/ runs the test that reads it; one no code names still runs everything.
#[test]
fn a_changed_list_of_tests_runs_the_test_that_names_it() {
    let base = [("tests/y.rs", "const L: &str = \"names.txt\";\n")];
    // It names itself, which is no test.
    let (ok, out, err, args) = short_gate(&base, &[("tests/names.txt", "names.txt\n")], &[], &[]);
    assert!(ok, "{out}{err}");
    assert!(!out.contains("whole suite: "), "{out}");
    assert!(args.contains("--test y "), "{args}");
    let (ok, out, err, _) = short_gate(&base, &[("tests/lone.txt", "lone.txt\n")], &[], &[]);
    assert!(ok, "{out}{err}");
    let said = "whole suite: tests/lone.txt is named by no test";
    assert!(out.contains(said), "{out}");
}

#[test]
fn a_changed_workflow_runs_ci_workflow_and_the_tests_that_name_it() {
    let base = [
        ("tests/w.rs", "const W: &str = \"workflows/release.yml\";\n"),
        ("tests/ci_workflow.rs", ""),
        ("tests/built_workflow.rs", "// reads a name it builds\n"),
    ];
    let change = [(".github/workflows/release.yml", "x\n")];
    let (ok, out, err, args) = short_gate(&base, &change, &[], &[]);
    assert!(ok, "{out}{err}");
    assert!(!out.contains("whole suite: "), "{out}");
    for target in ["--test ci_workflow ", "--test built_workflow ", "--test w "] {
        assert!(args.contains(target), "{target}: {args}");
    }
}

#[test]
fn a_change_of_the_gates_own_script_runs_the_whole_suite() {
    let (ok, out, err, args) = short_gate(&[], &[("scripts/webkit-gate.sh", "exit 0\n")], &[], &[]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("is the gate's own"), "{out}");
    assert!(args.contains("test --no-fail-fast --bins "), "{args}");
}

/// A file of src/platform/ for another system has tests no suite here compiles: no whole suite
/// for it. Any other file with tests and none named still gets one.
#[test]
fn a_file_of_another_system_asks_for_no_test_of_its_own() {
    let platform = "#[cfg(target_os = \"linux\")]\nmod linux;\n\
                    #[cfg(target_os = \"macos\")]\nmod macos;\n\
                    pub(crate) mod tools;\n";
    let base = [("src/platform.rs", platform)];
    let other = match std::env::consts::OS {
        "macos" => "src/platform/linux.rs",
        _ => "src/platform/macos.rs",
    };
    let seen = [("FAKE_SEEN", "mac: none, a test's own file")];
    let (ok, out, err, args) = short_gate(&base, &[(other, A_TEST)], &seen, &[]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("is of another system"), "{out}");
    assert!(!out.contains("whole suite: "), "{out}");
    assert!(!args.contains("--bins"), "{args}");
    let tools = [("src/platform/tools.rs", A_TEST)];
    let (ok, out, err, _) = short_gate(&base, &tools, &seen, &[]);
    assert!(ok, "{out}{err}");
    let said = "whole suite: src/platform/tools.rs has tests and none is named platform::tools::";
    assert!(out.contains(said), "{out}");
}

#[test]
fn a_short_check_that_fails_or_runs_nothing_is_red() {
    let change = [("src/a.rs", "")];
    for env in [("FAKE_CARGO_FAIL", "short"), ("FAKE_PASSED", "0")] {
        let (ok, out, err, _) = short_gate(&[], &change, &[env], &[]);
        assert!(!ok, "{env:?}: {out}");
        assert!(err.contains("failed on the merge result"), "{env:?}: {err}");
    }
}

#[test]
fn a_tree_github_already_passed_is_not_built_again() {
    // A Mac has no `timeout` by itself: the case brings one, which drops the seconds.
    let timeout = "#!/bin/sh\nshift\nexec \"$@\"\n";
    let gh = "#!/bin/sh\ncase \"$*\" in *baseRefName*) echo main ;; *headRefOid*) echo \"$FAKE_HEAD\" ;; api*) printf 'clippy\\ntest\\n' ;; 'pr checks'*) printf '%b' \"$FAKE_CHECKS\" ;; esac\n";
    let run = |checks: &str, head: &str| {
        let env = [
            ("FAKE_GH", gh),
            ("FAKE_TIMEOUT", timeout),
            ("FAKE_CHECKS", checks),
            ("FAKE_HEAD", head),
        ];
        let (ok, out, err, args) = short_gate(&[], &[("src/a.rs", "")], &env, &[]);
        assert!(ok, "{out}{err}");
        (out, args)
    };
    let green = "pass clippy\\nskipping test\\n";
    let (out, args) = run(green, "HEAD_SHA");
    assert!(out.contains("GitHub passed this very tree"), "{out}");
    assert_eq!(args, "", "{out}");
    // The base's lint is run even so.
    assert!(out.contains("merge gate: lint-agents"), "{out}");
    // A change of what checks or builds: GitHub ran the PR's own version of it.
    for file in [
        ".github/workflows/x.yml",
        "scripts/x.sh",
        ".agent-fleet/x.sh",
        ".cargo/config.toml",
        "desktop/Cargo.lock",
    ] {
        let env = [
            ("FAKE_GH", gh),
            ("FAKE_TIMEOUT", timeout),
            ("FAKE_CHECKS", green),
            ("FAKE_HEAD", "HEAD_SHA"),
        ];
        let (ok, out, err, args) = short_gate(&[], &[(file, "")], &env, &[]);
        assert!(ok, "{file}: {out}{err}");
        assert!(args.contains("clippy --all-targets"), "{file}: {out}");
    }
    // With no `timeout` at all GitHub is not asked, and the tree is built: every program of
    // this `PATH` but that one.
    let bare = tempfile::tempdir().unwrap();
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap()) {
        for found in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if found.file_name() != "timeout" {
                // The first of a name wins, as on `PATH`: a second link fails.
                let _ =
                    std::os::unix::fs::symlink(found.path(), bare.path().join(found.file_name()));
            }
        }
    }
    let env = [
        ("FAKE_GH", gh),
        ("ONLY_PATH", bare.path().to_str().unwrap()),
        ("FAKE_CHECKS", green),
        ("FAKE_HEAD", "HEAD_SHA"),
    ];
    let (ok, out, err, args) = short_gate(&[], &[("src/a.rs", "")], &env, &[]);
    assert!(ok, "{out}{err}");
    assert!(args.contains("clippy --all-targets"), "{out}");
    for (checks, head) in [
        ("pass clippy\\n", "HEAD_SHA"),
        ("pass clippy\\npending test\\n", "HEAD_SHA"),
        ("pass clippy\\npass test\\nfail extra\\n", "HEAD_SHA"),
        (green, "0000"),
    ] {
        let (out, args) = run(checks, head);
        assert!(
            args.contains("clippy --all-targets"),
            "{checks} {head}: {out}"
        );
    }
}

/// The gate on a change of the reducer and of the board page, so that WebKit runs beside the
/// builds and the fold beside the tests; as `agent-fleet merge` starts it (`leads`: the leader of
/// its process group) or not. Returns (exit code, stdout, stderr, the pid the stand-in container
/// wrote, the pid a step in front wrote).
fn side_gate(leads: bool, env: &[(&str, &str)]) -> Sided {
    use std::os::unix::process::CommandExt;
    let t = tempfile::tempdir().unwrap();
    let (work, _) = setup(t.path());
    std::fs::create_dir_all(work.join("web")).unwrap();
    let package = r#"{"packageManager": "bun@0.0.0", "playwright": "1.2.3"}"#;
    commit(&work, "web/package.json", package);
    git(&work, &["push", "-q", "origin", "main"]);
    let base = git(&work, &["rev-parse", "HEAD"]);
    // From `pr`, whose `pr.txt` maps to no test, the whole suite runs; from `main`, the named tests.
    let short = env.iter().any(|(k, _)| *k == "FROM_MAIN");
    let from = if short { "main" } else { "pr" };
    git(&work, &["checkout", "-q", "-b", "red", from]);
    std::fs::create_dir_all(work.join("src")).unwrap();
    commit(&work, "src/state.rs", "x");
    std::fs::create_dir_all(work.join("web")).unwrap();
    let head = commit(&work, "web/a.ts", "x");
    let to = "red:refs/pull/7/head";
    git(&work, &["push", "-q", "-f", "origin", to]);
    git(&work, &["checkout", "-q", "main"]);
    // A stand-in container runs until it is removed.
    let docker = "[ \"$1\" != rm ] || kill \"$(cat \"$FAKE_CARGO_LOG.pid\")\"\n\
                  [ \"$1\" != run ] || { echo $$ >\"$FAKE_CARGO_LOG.pid\"; echo 'ℹ pass 1'; exec sleep ${FAKE_CONTAINER:-60}; }";
    for (name, body) in [
        ("bun", "[ \"$1\" != --version ] || echo 0.0.0"),
        ("docker", docker),
    ] {
        let ok = Command::new("sh")
            .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh"])
            .arg(format!("#!/bin/sh\n{body}\n"))
            .arg(t.path().join("bin").join(name))
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }
    let mut cmd = Command::new("sh");
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        if name.starts_with("AGENT_FLEET_REPLAY_") || name.starts_with("AGENT_FLEET_GATE_") {
            cmd.env_remove(name);
        }
    }
    if leads {
        cmd.process_group(0);
    }
    let path = std::env::var("PATH").unwrap();
    let out = cmd
        .args(["scripts/merge-gate.sh", &head])
        .current_dir(&work)
        .env("PATH", format!("{}:{path}", t.path().join("bin").display()))
        .env("AGENT_FLEET_MERGE_PR", "o/r#7")
        .env("AGENT_FLEET_MERGE_BASE", &base)
        .env("AGENT_FLEET_REPLAY_DB", t.path().join("events.db"))
        .env_remove("AGENT_FLEET_MERGE_STACK")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("FAKE_CARGO_LOG", t.path().join("cargo.log"))
        .env("FAKE_LIST", t.path().join("list"))
        .env_remove("GIT_CONFIG_SYSTEM")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        std::fs::read_to_string(t.path().join("cargo.log.pid")).ok(),
        std::fs::read_to_string(t.path().join("cargo.log.front")).ok(),
    )
}

type Sided = (Option<i32>, String, String, Option<String>, Option<String>);

fn runs_still(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[test]
fn a_red_step_refuses_and_leaves_nothing_running_beside_it() {
    // Red in the chain of builds, clippy or the base tip's, while WebKit still runs. The first
    // red is told, WebKit is stopped, and the refusal keeps its exit code also where the gate
    // signals its own group.
    let waits = "while [ ! -s \"$FAKE_CARGO_LOG.pid\" ]; do sleep 0.1; done; exit 101";
    for (var, said) in [
        ("FAKE_CLIPPY", "cargo clippy"),
        ("FAKE_BASE", "cannot build the base tip"),
    ] {
        for leads in [false, true] {
            let (code, out, err, pid, _) = side_gate(leads, &[(var, waits)]);
            assert_eq!(code, Some(1), "{var} {leads}: {out}{err}");
            assert!(err.contains(said), "{out}{err}");
            assert!(out.contains("stopped: the webkit step"), "{out}{err}");
            assert!(!err.contains("WebKit tests failed"), "{err}");
            assert!(
                !runs_still(&pid.unwrap()),
                "{var} {leads}: WebKit still runs"
            );
        }
    }

    // A step killed before it could say how it ended is a refusal, not a pass. Here the fold,
    // while WebKit still runs beside it.
    let env = [("FAKE_REPLAY_SAYS", "$(kill -9 $PPID)")];
    let (code, out, err, pid, _) = side_gate(false, &env);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(
        err.contains("the fold step ended with no result"),
        "{out}{err}"
    );
    assert!(!runs_still(&pid.unwrap()), "{out}{err}");
}

/// The fold starts beside the compile where the memory is there, else after it: on the named
/// tests and on the whole suite.
#[test]
fn the_fold_runs_beside_the_compile_where_the_memory_holds_both() {
    for whole in [false, true] {
        for (min, said, early) in [
            ("0", "the fold runs beside the other steps", true),
            ("999999999", "the fold starts after the compile", false),
        ] {
            let mut env = vec![
                ("AGENT_FLEET_GATE_FOLD_MIN_MB", min),
                ("FAKE_CONTAINER", "0"),
            ];
            if !whole {
                env.push(("FROM_MAIN", "1"));
            }
            let (code, out, err, _, _) = side_gate(false, &env);
            assert_eq!(code, Some(0), "{whole} {min}: {out}{err}");
            assert_eq!(out.contains("whole suite: "), whole, "{out}");
            assert!(out.contains(said), "{out}");
            let at = |line: &str| out.find(line).unwrap_or_else(|| panic!("{line}: {out}"));
            let compile = at("merge gate: cargo test --no-run");
            assert_eq!(at("replay: the fold starts") < compile, early, "{out}");
            let clippy = at("merge gate: cargo clippy");
            assert_eq!(at("replay: the fold starts") < clippy, early, "{out}");
            at("replay: building the merged program took");
            at("replay: folding the log both ways took");
        }
    }
}

/// Started beside the compile, a fold is stopped by a red step after it, and still refuses on a
/// difference.
#[test]
fn a_fold_beside_the_compile_is_stopped_by_a_red_step_and_still_refuses() {
    let beside = ("AGENT_FLEET_GATE_FOLD_MIN_MB", "0");
    let waits = "while [ ! -s \"$FAKE_CARGO_LOG.pid\" ]; do sleep 0.1; done; exit 101";
    for red in [
        ("FAKE_CLIPPY", waits),
        ("FAKE_COMPILE", waits),
        ("FAKE_CARGO_FAIL", "test --no-fail-fast"),
    ] {
        let env = [beside, red, ("FAKE_REPLAY_SAYS", "$(sleep 60)")];
        let from = std::time::Instant::now();
        let (code, out, err, _, _) = side_gate(false, &env);
        assert_eq!(code, Some(1), "{red:?}: {out}{err}");
        assert!(err.contains("failed on the merge result"), "{err}");
        assert!(out.contains("stopped: the fold step"), "{out}{err}");
        assert!(from.elapsed().as_secs() < 40, "it waited for the fold");
    }
    let differs = "replay: 1 places differ in 1 shapes\\n  1 x /tasks";
    let env = [
        beside,
        ("FAKE_REPLAY_SAYS", differs),
        ("FAKE_REPLAY_EXIT", "1"),
        ("FAKE_CONTAINER", "0"),
    ];
    let (code, out, err, _, _) = side_gate(false, &env);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(
        err.contains("the fold of the event log changed"),
        "{out}{err}"
    );
}

/// A TERM sent to the gate alone, as `agent-fleet kill` sends it, is answered at once and not
/// when the step in front ends; that step and the one beside it are stopped.
#[test]
fn a_term_to_the_gate_alone_ends_it_at_once_with_its_steps() {
    let term = "while [ ! -s \"$FAKE_CARGO_LOG.pid\" ]; do sleep 0.1; done; \
                echo $$ >\"$FAKE_CARGO_LOG.front\"; kill -TERM $PPID; exec sleep 60";
    let from = std::time::Instant::now();
    let (code, out, err, container, front) = side_gate(false, &[("FAKE_CLIPPY", term)]);
    assert_eq!(code, Some(143), "{out}{err}");
    assert!(
        from.elapsed().as_secs() < 40,
        "it waited for the step: {out}{err}"
    );
    for pid in [container, front] {
        assert!(!runs_still(&pid.unwrap()), "{out}{err}");
    }
}

/// A PR of the reducer as the head of #7: (the checkout, its head, the base tip).
fn reducer_pr(t: &Path) -> (PathBuf, String, String) {
    let (work, _) = setup(t);
    git(&work, &["checkout", "-q", "-b", "red", "pr"]);
    std::fs::create_dir_all(work.join("src")).unwrap();
    let head = commit(&work, "src/state.rs", "x");
    git(
        &work,
        &["push", "-q", "-f", "origin", "red:refs/pull/7/head"],
    );
    git(&work, &["checkout", "-q", "main"]);
    let tip = git(&work, &["rev-parse", "HEAD"]);
    (work, head, tip)
}

/// #2997: a gate whose trees somebody deleted makes them anew, and leaves the record of a tree
/// that another git is adding in the same checkout.
#[test]
fn the_gate_makes_its_deleted_trees_anew_and_leaves_an_add_under_way() {
    let t = tempfile::tempdir().unwrap();
    let (work, head, tip) = reducer_pr(t.path());
    let db = t.path().join("events.db");
    let env = [("AGENT_FLEET_REPLAY_DB", db.to_str().unwrap())];
    let trees = ["merge-gate.result", "merge-gate.replay"].map(|n| t.path().join(n));
    let begun = work.join(".git/worktrees/other-add");
    for again in [false, true] {
        if again {
            for tree in &trees {
                std::fs::remove_dir_all(tree).unwrap();
            }
            std::fs::create_dir(&begun).unwrap();
        }
        let (ok, err) = gate_with(t.path(), &work, &head, &tip, &env);
        assert!(ok, "{err}");
        assert!(trees.iter().all(|t| t.join(".git").exists()), "{trees:?}");
        assert_eq!(begun.exists(), again);
    }
}

/// With memory to spare both programs are built before clippy, so that the fold runs beside every
/// cargo step; short of it, the merged one after the compile. A red build of it blames the PR.
#[test]
fn both_programs_of_the_replay_are_built_first_when_the_memory_holds_the_fold() {
    let t = tempfile::tempdir().unwrap();
    let (work, head, tip) = reducer_pr(t.path());
    let db = t.path().join("events.db");
    let db = db.to_str().unwrap();
    let cargo = t.path().join("cargo.log.args");
    for (min, order) in [
        ("0", ["build -q", "build -q", "clippy", "test"]),
        ("999999999", ["build -q", "clippy", "test", "build -q"]),
    ] {
        let _ = std::fs::remove_file(&cargo);
        let env = [
            ("AGENT_FLEET_REPLAY_DB", db),
            ("AGENT_FLEET_GATE_FOLD_MIN_MB", min),
        ];
        let (ok, err) = gate_with(t.path(), &work, &head, &tip, &env);
        assert!(ok, "{err}");
        let ran = std::fs::read_to_string(&cargo).unwrap();
        let at: Vec<&str> = ran
            .lines()
            .filter(|l| *l != "fmt --check")
            .take(4)
            .collect();
        for (ran, meant) in at.iter().zip(order) {
            assert!(ran.starts_with(meant), "{min}: {at:?}");
        }
    }
    let env = [
        ("AGENT_FLEET_REPLAY_DB", db),
        ("AGENT_FLEET_GATE_FOLD_MIN_MB", "0"),
        ("FAKE_CARGO_FAIL", "build -q"),
        // The base tip's build alone is let through.
        ("FAKE_BASE", "FAKE_CARGO_FAIL=none"),
    ];
    let (ok, err) = gate_with(t.path(), &work, &head, &tip, &env);
    assert!(
        !ok && err.contains("cargo build failed on the merge result"),
        "{err}"
    );
}

/// The merged program of a gate that passed is the next one's base program where its base is that
/// very tree, built by the same toolchain in the same environment, and the file is the one noted.
/// Anything else builds the base tip and says why; a red gate keeps nothing.
#[test]
fn the_kept_program_stands_for_the_base_only_where_everything_matches() {
    let t = tempfile::tempdir().unwrap();
    let (work, head, tip) = reducer_pr(t.path());
    let db = t.path().join("events.db");
    let db = db.to_str().unwrap();
    let program = t.path().join("merge-gate.program");
    let key = t.path().join("merge-gate.program.key");
    let run = |base: &str, head: &str, more: &[(&str, &str)]| {
        let mut env = vec![
            ("AGENT_FLEET_REPLAY_DB", db),
            ("AGENT_FLEET_GATE_FOLD_MIN_MB", "0"),
        ];
        env.extend_from_slice(more);
        gate_output(t.path(), &work, head, base, &env)
    };

    // A red gate keeps nothing, nor does a build from a tree that was changed.
    let differs = [("FAKE_REPLAY_EXIT", "1"), ("FAKE_REPLAY_SAYS", "no")];
    let (ok, out, err) = run(&tip, &head, &differs);
    assert!(!ok && !key.exists(), "{out}{err}");
    let dirt = [("FAKE_BASE", "echo y >>../merge-gate.result/src/state.rs")];
    let (ok, out, err) = run(&tip, &head, &dirt);
    assert!(ok && !key.exists(), "{out}{err}");
    assert!(out.contains("this program is not kept"), "{out}");

    let (ok, out, err) = run(&tip, &head, &[]);
    assert!(ok && program.exists() && key.exists(), "{out}{err}");
    assert!(out.contains("no program is kept: building"), "{out}");

    // Main takes the PR: its tree is the one that was built. The next PR is on it.
    git(&work, &["merge", "-q", "--no-ff", "--no-edit", "red"]);
    let next_base = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["checkout", "-q", "-b", "red2"]);
    let next = commit(&work, "src/state.rs", "z");
    git(
        &work,
        &["push", "-q", "-f", "origin", "red2:refs/pull/7/head"],
    );
    git(&work, &["checkout", "-q", "main"]);
    let noted = (
        std::fs::read(&program).unwrap(),
        std::fs::read(&key).unwrap(),
    );
    let restore = || {
        std::fs::write(&program, &noted.0).unwrap();
        std::fs::write(&key, &noted.1).unwrap();
    };

    // Taken: the base tip is not built, which would fail here.
    let (ok, out, err) = run(&next_base, &next, &[("FAKE_BASE", "exit 1")]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("the base program is the kept one"), "{out}");

    for (env, why) in [
        (("FAKE_RUSTC", "2"), "differs in its toolchain"),
        (("FAKE_RUSTC", "none"), "the toolchain cannot be read"),
        (("RUSTFLAGS", "-Cdebuginfo=0"), "differs in its env"),
    ] {
        restore();
        let (ok, out, err) = run(&next_base, &next, &[env]);
        assert!(ok, "{out}{err}");
        assert!(
            out.contains(why) && out.contains("building the base tip took"),
            "{out}"
        );
    }
    restore();
    let other_command = String::from_utf8_lossy(&noted.1).replace("cargo build", "cargo b");
    std::fs::write(&key, other_command).unwrap();
    let (ok, out, err) = run(&next_base, &next, &[]);
    assert!(ok && out.contains("differs in its command"), "{out}{err}");
    restore();
    let mut other = noted.0.clone();
    other.extend_from_slice(b"# touched\n");
    std::fs::write(&program, other).unwrap();
    let (ok, out, err) = run(&next_base, &next, &[]);
    assert!(
        ok && out.contains("not the one that was noted"),
        "{out}{err}"
    );
    // Another tree: the note is of the merge result, not of the tip before it.
    restore();
    git(
        &work,
        &["push", "-q", "-f", "origin", "red:refs/pull/7/head"],
    );
    let (ok, out, err) = run(&tip, &head, &[]);
    assert!(ok && out.contains("differs in its tree"), "{out}{err}");
}

/// `merge-gate.sh --owes <args>` in `dir` (#2836): whether it passed, and what it said.
fn owes(dir: &Path, base: &str, args: &[&str]) -> (bool, String) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/merge-gate.sh");
    let out = Command::new("sh")
        .arg(script)
        .arg("--owes")
        .args(args)
        .current_dir(dir)
        .env("AGENT_FLEET_MERGE_BASE", base)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    (out.status.success(), said.into_owned())
}

/// The lines `said` asks, in the table's order.
fn asked(said: &str) -> Vec<&str> {
    said.lines()
        .filter_map(|l| l.split_once(": asked by ").map(|(name, _)| name))
        .collect()
}

/// Each row of the table asks where its file has such a line, and is silent where it has none.
#[test]
fn each_row_of_what_a_change_owes_asks_where_it_should_and_is_silent_elsewhere() {
    const DOCS: &[&str] = &["onboarding", "documents"];
    let cases: &[(&str, &str, &[&str])] = &[
        ("docs/fleet.example.toml", "a = 1", DOCS),
        ("src/a.rs", "    #[arg(long)]", DOCS),
        ("src/a.rs", "fn f() {}", &[]),
        (
            "src/fleet_config.rs",
            "    pub quiet: bool,",
            &["onboarding", "documents", "roll back"],
        ),
        ("src/fleet_config/machine.rs", "fn f() {}", &[]),
        ("agents/coordinator.md", "Ask.", &["onboarding", "analyses"]),
        (
            "src/cli/onboard/run.rs",
            "say(\"Pick a merge mode\");",
            &["diagram", "documents"],
        ),
        ("src/setup.rs", "let a = 1;", &[]),
        (
            "web/src/A.tsx",
            "<b>Waiting for you</b>",
            &["diagram", "documents"],
        ),
        ("web/src/a.ts", "const a = 1;", &[]),
        ("src/stats.rs", "fn f() {}", &["statistics"]),
        (
            "src/state/pr.rs",
            "Known::PrState(e) => {}",
            &["statistics"],
        ),
        ("src/state.rs", "fn f() {}", &[]),
        ("src/decide.rs", "fn f() {}", &["analyses"]),
        ("schema/agent-fleet.schema.json", "{}", &["roll back"]),
        ("src/a.rs", "#[serde(default)]", &["roll back"]),
        ("src/retire.rs", "fn refuse_it() {}", &["removed later"]),
        ("src/retire.rs", "fn f() {}", &[]),
        ("src/platform/linux.rs", "fn f() {}", &["mac"]),
        ("tests/a.rs", "#[arg(long)]", &[]),
        ("src/fleet_config/tests.rs", "    pub a: u8,", &[]),
        ("docs/GUIDE.md", "words", &[]),
    ];
    let t = tempfile::tempdir().unwrap();
    git(t.path(), &["init", "-q", "-b", "main"]);
    let base = commit(t.path(), "base.txt", "1");
    for (file, line, want) in cases {
        git(t.path(), &["checkout", "-q", "-B", "change", &base]);
        std::fs::create_dir_all(t.path().join(file).parent().unwrap()).unwrap();
        commit(t.path(), file, &format!("{line}\n"));
        std::fs::write(t.path().join("body"), "").unwrap();
        // Without a body: what is owed, and nothing refused.
        let (ok, said) = owes(t.path(), &base, &[]);
        assert!(ok, "{file} {line}: {said}");
        assert_eq!(asked(&said), *want, "{file} {line}: {said}");
    }
    // For a plan, by the paths alone.
    let (ok, said) = owes(t.path(), &base, &["src/retire.rs", "docs/GUIDE.md"]);
    assert!(ok, "{said}");
    assert_eq!(asked(&said), ["removed later"], "{said}");
}

#[test]
fn a_line_that_is_missing_empty_or_none_without_a_reason_is_refused() {
    let t = tempfile::tempdir().unwrap();
    git(t.path(), &["init", "-q", "-b", "main"]);
    let base = commit(t.path(), "base.txt", "1");
    std::fs::create_dir_all(t.path().join("src")).unwrap();
    commit(t.path(), "src/stats.rs", "fn f() {}\n");
    let body = t.path().join("body");
    let run = |text: &str| {
        std::fs::write(&body, text).unwrap();
        owes(t.path(), &base, &["--body", body.to_str().unwrap()])
    };
    for (text, why) in [
        ("", "no line"),
        ("Statistics, diagram: none.", "no line"),
        ("statistics:", "an empty line"),
        ("statistics: none", "none with no reason"),
        ("- **Statistics:** none.\r", "none with no reason"),
        // One good line does not stand for a bare one.
        (
            "statistics: none, no count\nStatistics: none.",
            "none with no reason",
        ),
    ] {
        let (ok, said) = run(text);
        assert!(
            !ok && said.contains(&format!("statistics: {why}")),
            "{text}: {said}"
        );
    }
    for text in [
        "statistics: none, no count reads it",
        "Statistics: none; no event is touched.",
        "- **Statistics**: the wait of a PR, from the release",
        "## Part 1\n- Statistics: none; a.\n## Part 2\n- Statistics: none; b.",
    ] {
        let (ok, said) = run(text);
        assert!(ok, "{text}: {said}");
    }
}

#[test]
fn the_gate_refuses_a_body_without_its_lines_before_anything_is_built() {
    let t = tempfile::tempdir().unwrap();
    let (work, _) = setup(t.path());
    let head = pr_that_writes(&work, "src/stats.rs");
    let tip = git(&work, &["rev-parse", "HEAD"]);
    let (ok, err) = gate(t.path(), &work, &head, &tip);
    assert!(!ok && err.contains("statistics: no line"), "{err}");
    assert!(!t.path().join("cargo.log.args").exists(), "{err}");
    let env = [("FAKE_VIEW_EXIT", "1")];
    let (ok, err) = gate_with(t.path(), &work, &head, &tip, &env);
    assert!(!ok && err.contains("cannot read the body of #7"), "{err}");
    let env = [("FAKE_SEEN", "statistics: none, no number changes")];
    let (ok, err) = gate_with(t.path(), &work, &head, &tip, &env);
    assert!(ok, "{err}");
}

/// Git names a diff's files from the root, so a run by hand in a folder must look there too.
#[test]
fn what_is_owed_is_the_same_from_a_folder_of_the_repository() {
    let t = tempfile::tempdir().unwrap();
    git(t.path(), &["init", "-q", "-b", "main"]);
    let base = commit(t.path(), "base.txt", "1");
    for d in ["src", "web"] {
        std::fs::create_dir(t.path().join(d)).unwrap();
    }
    commit(t.path(), "src/retire.rs", "fn refuse_it() {}\n");
    let (ok, said) = owes(&t.path().join("web"), &base, &[]);
    assert!(ok, "{said}");
    assert_eq!(asked(&said), ["removed later"], "{said}");
}

/// A batch blames a PR only for a refusal that holds `tripped on the merge result`.
#[test]
fn a_stack_refused_for_a_body_names_its_pr_in_words_a_batch_blames_by() {
    let t = tempfile::tempdir().unwrap();
    let (work, _) = setup(t.path());
    let base = git(&work, &["rev-parse", "main"]);
    let mut tip = base.clone();
    let mut stack = Vec::new();
    for (n, file) in [(7, "c.txt"), (8, "src/stats.rs")] {
        git(&work, &["checkout", "-q", "-B", "s", "main"]);
        std::fs::create_dir_all(work.join(file).parent().unwrap()).unwrap();
        let head = commit(&work, file, "x");
        let to = format!("s:refs/pull/{n}/head");
        git(&work, &["push", "-q", "-f", "origin", &to]);
        git(&work, &["checkout", "-q", "main"]);
        let tree = git(&work, &["merge-tree", "--write-tree", &tip, &head]);
        tip = git(&work, &["commit-tree", &tree, "-p", &tip, "-m", "batch"]);
        stack.push(format!("{n}:{head}"));
    }
    let stack = stack.join(" ");
    let env = [("AGENT_FLEET_MERGE_STACK", stack.as_str())];
    let (ok, err) = gate_with(t.path(), &work, &tip, &base, &env);
    assert!(!ok, "{err}");
    assert!(
        err.contains("what #8 owes tripped on the merge result"),
        "{err}"
    );
    assert!(!err.contains("#7"), "{err}");
}
