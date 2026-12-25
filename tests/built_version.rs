//! The version `build.rs` names (#2003), built for real: the repository's `build.rs` and
//! `src/version.rs` in a crate of their own that prints it.

use std::path::Path;
use std::process::Command;

/// What `dir`'s program says, and whether cargo had to compile it. Its own target: nothing of
/// this tree's, and nothing that outlives the test.
fn build(dir: &Path, release: Option<&str>) -> (String, bool) {
    let mut c = Command::new(env!("CARGO"));
    c.current_dir(dir)
        .args(["run", "--offline", "--target-dir", "target"])
        .env_remove("AGENT_FLEET_RELEASE");
    if let Some(release) = release {
        c.env("AGENT_FLEET_RELEASE", release);
    }
    let out = c.output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (version, said.contains("Compiling"))
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .status()
        .unwrap();
    assert!(ok.success(), "git {args:?}");
}

#[test]
fn the_version_follows_the_tag_on_head_and_a_quiet_tree_is_not_rebuilt() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir(dir.join("src")).unwrap();
    for file in ["build.rs", "src/version.rs", "rust-toolchain.toml"] {
        std::fs::copy(here.join(file), dir.join(file)).unwrap();
    }
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"named\"\nversion = \"0.0.1\"\nedition = \"2024\"\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/main.rs"),
        "fn main() { println!(\"{}\", env!(\"AGENT_FLEET_VERSION_NAME\")); }\n",
    )
    .unwrap();

    // No git at all.
    assert_eq!(build(dir, None).0, "0.0.1");
    git(dir, &["init", "-q"]);
    std::fs::write(dir.join(".gitignore"), "target\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "one"]);
    // A checkout from here on: what was built before there was one watches nothing of git's.
    std::fs::remove_dir_all(dir.join("target")).unwrap();
    // No tags.
    assert_eq!(build(dir, None).0, "0.0.1");
    assert!(!build(dir, None).1, "nothing changed: nothing compiled");

    git(dir, &["tag", "v0.1.2"]);
    git(dir, &["tag", "build-abc"]);
    assert_eq!(build(dir, None).0, "0.1.2", "a tag over a warm target");
    git(dir, &["tag", "-a", "0.1.10", "-m", "r"]);
    assert_eq!(build(dir, None).0, "0.1.10", "the highest");
    assert!(!build(dir, None).1, "nothing changed: nothing compiled");
    git(dir, &["pack-refs", "--all"]);
    build(dir, None);
    assert_eq!(build(dir, None), ("0.1.10".into(), false), "packed refs");
    git(dir, &["tag", "0.2.0"]);
    assert_eq!(build(dir, None).0, "0.2.0", "a tag beside packed ones");

    assert_eq!(build(dir, Some("0.3.0")).0, "0.3.0", "the one given wins");
    assert_eq!(build(dir, None).0, "0.2.0");
}
