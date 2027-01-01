//! `.agent-fleet/ready.sh`, this repository's `ready` hook (#590): each worktree keeps cargo's
//! own `target/` (never a shared one), kept small, and its `.cargo/` stays out of `git status`.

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
    String::from_utf8(out.stdout).unwrap()
}

/// A repository at `<t>/repo` with a linked worktree `<t>/wt`.
fn tree(t: &Path) -> PathBuf {
    let repo = t.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "root"]);
    let wt = t.join("wt");
    git(
        &repo,
        &["worktree", "add", "-q", "-b", "wt", wt.to_str().unwrap()],
    );
    wt
}

fn ready(wt: &Path) -> String {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join(".agent-fleet/ready.sh");
    let out = Command::new(&script)
        .arg(wt)
        .current_dir(wt)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}: {}",
        script.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read_to_string(wt.join(".cargo/config.toml")).unwrap()
}

#[test]
fn a_worktree_keeps_its_own_target_and_a_shared_one_is_dropped() {
    let t = tempfile::tempdir().unwrap();
    let wt = tree(t.path());
    std::fs::create_dir(wt.join(".cargo")).unwrap();
    std::fs::write(
        wt.join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"/shared/agent-fleet-target\"\n",
    )
    .unwrap();
    let cfg = ready(&wt);
    assert!(!cfg.contains("/shared/"), "{cfg}");
    let parsed: toml::Table = toml::from_str(&cfg).unwrap();
    // Relative to the tree: its own `target/`, over any shared one in ~/.cargo/config.toml.
    assert_eq!(parsed["build"]["target-dir"].as_str(), Some("target"));
    assert_eq!(parsed["build"]["incremental"].as_bool(), Some(false));
    // Several agents build at once on one machine: each tree's cargo is capped.
    assert_eq!(parsed["build"]["jobs"].as_integer(), Some(4));
    for p in ["dev", "test"] {
        assert_eq!(
            parsed["profile"][p]["debug"].as_str(),
            Some("line-tables-only")
        );
        // Third-party crates, which nobody debugs here, carry none (#1829).
        assert_eq!(
            parsed["profile"][p]["package"]["*"]["debug"].as_bool(),
            Some(false)
        );
    }
    // From the tree, not from where a test stands: cargo makes it absolute.
    let system = &parsed["env"]["GIT_CONFIG_SYSTEM"];
    assert_eq!(system["relative"].as_bool(), Some(true));
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(system["value"].as_str().unwrap());
    assert!(file.is_file(), "{}", file.display());
}

/// #2306: git's own upkeep outlives the call that starts it, and can write into a folder its test
/// takes away. Asked of git in a fresh clone, wherever the setting is meant to hold: on GitHub, in
/// a tree `ready.sh` has set up and in the merge gate.
#[test]
fn a_fresh_clone_of_a_test_starts_no_upkeep() {
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join(".cargo/config.toml");
    let in_tree = std::fs::read_to_string(config).is_ok_and(|c| c.contains("GIT_CONFIG_SYSTEM"));
    let named =
        std::env::var("GIT_CONFIG_SYSTEM").is_ok_and(|f| f.ends_with("no-upkeep.gitconfig"));
    if !in_tree && !named && std::env::var_os("GITHUB_ACTIONS").is_none() {
        return;
    }
    let t = tempfile::tempdir().unwrap();
    let wt = tree(t.path());
    let clone = t.path().join("a clone");
    git(&wt, &["clone", "-q", ".", clone.to_str().unwrap()]);
    let auto = [
        "config",
        "--type=bool",
        "--default=true",
        "--get",
        "maintenance.auto",
    ];
    let says = git(&clone, &auto);
    assert_eq!(says.trim(), "false", "GIT_CONFIG_SYSTEM does not reach git");
}

#[test]
fn the_cargo_dir_is_excluded_once_even_after_a_line_with_no_newline() {
    let t = tempfile::tempdir().unwrap();
    let wt = tree(t.path());
    let exclude = t.path().join("repo/.git/info/exclude");
    std::fs::write(&exclude, "x").unwrap();
    ready(&wt);
    ready(&wt);
    let ex = std::fs::read_to_string(&exclude).unwrap();
    assert_eq!(ex.lines().collect::<Vec<_>>(), ["x", ".cargo/"], "{ex:?}");
    assert_eq!(git(&wt, &["status", "--porcelain"]).trim(), "");
}
