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
        .env_remove("AGENT_FLEET_RELEASE")
        // Set in the jobs that ship, and this crate has no page.
        .env_remove("AGENT_FLEET_PAGE");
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
fn the_version_is_the_tag_on_head_else_the_one_before_and_a_new_tag_alone_compiles_nothing() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path();
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir(dir.join("src")).unwrap();
    let read = [
        "build.rs",
        "src/version.rs",
        "src/page_source.rs",
        "rust-toolchain.toml",
    ];
    for file in read {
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
    assert_eq!(build(dir, None).0, "0.0.1+main");
    git(dir, &["init", "-q"]);
    std::fs::write(dir.join(".gitignore"), "target\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "one"]);
    // A checkout from here on: what was built before there was one watches nothing of git's.
    let clean = || std::fs::remove_dir_all(dir.join("target")).unwrap();
    clean();
    // No tags.
    assert_eq!(build(dir, None).0, "0.0.1+main");
    assert!(!build(dir, None).1, "nothing changed: nothing compiled");

    // A published build's tag, or any other, costs a warm tree nothing.
    git(dir, &["tag", "build-abc"]);
    assert_eq!(
        build(dir, None),
        ("0.0.1+main".into(), false),
        "build-* tag"
    );

    git(dir, &["tag", "v0.1.2"]);
    clean();
    assert_eq!(build(dir, None).0, "0.1.2");
    git(dir, &["tag", "-a", "0.1.10", "-m", "r"]);
    git(dir, &["pack-refs", "--all"]);
    clean();
    assert_eq!(build(dir, None).0, "0.1.10", "the highest, packed or not");

    assert_eq!(build(dir, Some("0.3.0")).0, "0.3.0", "the one given wins");
    assert_eq!(build(dir, None).0, "0.1.10");

    // After two releases on the way: the higher one, marked.
    git(dir, &["commit", "-qm", "two", "--allow-empty"]);
    assert_eq!(build(dir, None).0, "0.1.10+main");
}
