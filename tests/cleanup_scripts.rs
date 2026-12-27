//! `.agent-fleet/clean.sh` and `left.sh`: build output goes only from a finished worktree nobody
//! is in, an old `target/debug` from the main checkout, and a leftover folder only when it holds no
//! file. `left.sh` lists only what git no longer knows. Both run under this repository's own
//! `.gitignore` files.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime};

const OUTPUT: [&str; 3] = ["target", "web/node_modules", "desktop/target"];

fn command(program: impl AsRef<std::ffi::OsStr>, dir: &Path) -> Command {
    let mut c = Command::new(program);
    c.current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
}

fn run(mut c: Command) -> String {
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "{c:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let mut c = command("git", dir);
    c.args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com");
    run(c)
}

fn script(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(".agent-fleet")
        .join(name)
}

/// A pushed clone at `<t>/proj`, with this repository's `.gitignore` files.
fn repo(t: &Path) -> PathBuf {
    let remote = t.join("remote.git");
    fs::create_dir(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare", "-b", "main"]);
    let repo = t.join("proj");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    for file in [".gitignore", "web/.gitignore", "desktop/.gitignore"] {
        let to = repo.join(file);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(file), to).unwrap();
    }
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "root"]);
    git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&repo, &["push", "-q", "origin", "main"]);
    repo
}

/// A linked worktree at `<t>/trees/proj/<name>`.
fn worktree(t: &Path, name: &str) -> PathBuf {
    let tree = t.join("trees/proj").join(name);
    let path = tree.to_str().unwrap();
    git(
        &t.join("proj"),
        &["worktree", "add", "-q", "--detach", path],
    );
    tree
}

fn build(tree: &Path) {
    for dir in OUTPUT {
        fs::create_dir_all(tree.join(dir)).unwrap();
        fs::write(tree.join(dir).join("out"), "built").unwrap();
    }
}

/// `clean.sh` in `repo`, with a home of the test's own: `left.sh` looks for worktrees there.
fn clean(t: &Path, repo: &Path) -> String {
    let mut c = command(script("clean.sh"), repo);
    c.env("HOME", t);
    run(c)
}

/// Sets the last change of `path`, and of all in it, `days` back.
fn age(path: &Path, days: u64) {
    if path.is_dir() {
        for e in fs::read_dir(path).unwrap() {
            age(&e.unwrap().path(), days);
        }
    }
    let then = SystemTime::now() - Duration::from_secs(days * 24 * 3600);
    fs::File::open(path).unwrap().set_modified(then).unwrap();
}

/// A process of this test, ended when dropped.
struct Held(Child);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn clean_takes_build_output_only_from_a_finished_tree_nobody_is_in() {
    let t = tempfile::tempdir().unwrap();
    let t = t.path().canonicalize().unwrap();
    let repo = repo(&t);
    let finished = worktree(&t, "finished one");
    let kept = [
        "dirty",
        "untracked",
        "unpushed",
        "locked",
        "cwd",
        "open-file",
        "command-line",
        "caf\u{e9}",
        "merge-gate.result",
        "merge-gate.replay",
    ]
    .map(|name| worktree(&t, name));
    let [
        dirty,
        untracked,
        unpushed,
        locked,
        cwd,
        open_file,
        command_line,
        ..,
    ] = &kept;
    for tree in kept.iter().chain([&repo, &finished]) {
        build(tree);
    }
    fs::write(dirty.join(".gitignore"), "changed\n/target\n").unwrap();
    fs::write(untracked.join("notes"), "only copy").unwrap();
    git(unpushed, &["commit", "-q", "--allow-empty", "-m", "local"]);
    git(&repo, &["worktree", "lock", locked.to_str().unwrap()]);
    let _cwd = Held(
        command("sleep", &cwd.join("web"))
            .arg("600")
            .spawn()
            .unwrap(),
    );
    let _open = Held(
        command("sleep", &t)
            .arg("600")
            .stdin(fs::File::open(open_file.join("target/out")).unwrap())
            .spawn()
            .unwrap(),
    );
    // Waits on its pipe; only its arguments name the tree.
    let _named = Held(
        command("sh", &t)
            .args(["-c", "read x"])
            .arg(command_line.join("file"))
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );

    let said = clean(&t, &repo);

    for dir in OUTPUT {
        assert!(!finished.join(dir).exists(), "{dir} stayed: {said}");
        for tree in kept.iter().chain([&repo]) {
            assert!(
                tree.join(dir).join("out").exists(),
                "{} lost {dir}: {said}",
                tree.display()
            );
        }
    }
}

#[test]
fn clean_takes_an_old_debug_build_of_the_main_checkout_and_never_its_release() {
    let t = tempfile::tempdir().unwrap();
    let t = t.path().canonicalize().unwrap();
    let repo = repo(&t);
    let (debug, release) = (repo.join("target/debug"), repo.join("target/release"));
    for dir in [&debug, &release] {
        fs::create_dir_all(dir.join("deps")).unwrap();
        fs::write(dir.join("deps/out"), "built").unwrap();
    }
    age(&repo.join("target"), 30);
    age(&debug.join("deps/out"), 2);
    let said = clean(&t, &repo);
    assert!(debug.exists(), "written into 2 days ago: {said}");

    age(&debug, 30);
    let held = Held(command("sleep", &debug).arg("600").spawn().unwrap());
    let said = clean(&t, &repo);
    assert!(debug.join("deps/out").exists(), "in use: {said}");

    drop(held);
    let said = clean(&t, &repo);
    assert!(!debug.exists(), "{said}");
    assert!(release.join("deps/out").exists(), "{said}");
}

#[test]
fn clean_takes_a_leftover_folder_only_when_it_is_old_and_holds_no_file() {
    let t = tempfile::tempdir().unwrap();
    let t = t.path().canonicalize().unwrap();
    let repo = repo(&t);
    let live = worktree(&t, "live");
    let trees = t.join("trees/proj");
    let [empty, file, link, fresh, cwd] =
        ["empty one", "file", "link", "fresh", "cwd"].map(|n| trees.join(n));
    for dir in [&empty, &file, &link, &fresh, &cwd] {
        fs::create_dir_all(dir.join("a/b")).unwrap();
    }
    fs::write(file.join("a/b/notes"), "only copy").unwrap();
    std::os::unix::fs::symlink("/nowhere", link.join("a/l")).unwrap();
    for dir in [&empty, &file, &cwd] {
        age(dir, 3);
    }
    for dir in [link.join("a/b"), link.join("a"), link.clone()] {
        let then = SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
        fs::File::open(dir).unwrap().set_modified(then).unwrap();
    }
    let _cwd = Held(command("sleep", &cwd.join("a")).arg("600").spawn().unwrap());

    let said = clean(&t, &repo);

    assert!(!empty.exists(), "{said}");
    assert!(file.join("a/b/notes").exists(), "{said}");
    for dir in [link.join("a/l"), fresh.join("a/b"), cwd.join("a/b"), live] {
        assert!(
            dir.symlink_metadata().is_ok(),
            "lost {}: {said}",
            dir.display()
        );
    }
}

#[test]
fn left_lists_a_folder_git_does_not_know_and_no_live_worktree() {
    let t = tempfile::tempdir().unwrap();
    let t = t.path().canonicalize().unwrap();
    let repo = repo(&t);
    worktree(&t, "live");
    let trees = t.join("trees/proj");
    let stale = trees.join("stale");
    fs::create_dir(&stale).unwrap();
    let gitdir = repo.join(".git/worktrees/stale");
    fs::write(
        stale.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .unwrap();
    fs::create_dir(trees.join("bare-folder")).unwrap();
    // Another repository's: a clone, and a worktree of one with the same name.
    fs::create_dir_all(trees.join("clone/.git")).unwrap();
    fs::create_dir(trees.join("foreign")).unwrap();
    fs::write(
        trees.join("foreign/.git"),
        "gitdir: /elsewhere/.git/worktrees/x\n",
    )
    .unwrap();

    let mut c = command(script("left.sh"), &repo);
    c.env("HOME", &t);
    let said = run(c);

    let listed: Vec<&str> = said.lines().map(|l| l.split_once(' ').unwrap().1).collect();
    let want = ["bare-folder", "stale"].map(|n| trees.join(n).display().to_string());
    assert_eq!(listed, want, "{said}");
    assert!(stale.exists(), "left.sh deletes nothing");
}
