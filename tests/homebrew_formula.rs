//! `scripts/homebrew-formula.sh` fills `packaging/homebrew/agent-fleet.rb` from a release's sums
//! (#1834). Whether Homebrew takes the result is CI's Mac step to say.

use std::process::Command;

fn formula(sums: &str, base: Option<&str>) -> (bool, String) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("SHA256SUMS");
    std::fs::write(&file, sums).unwrap();
    let mut c = Command::new("sh");
    c.arg(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/scripts/homebrew-formula.sh"
    ))
    .args(["1.2.3", &file.display().to_string()])
    .args(base)
    .env_remove("MAC_TARGET");
    let out = c.output().unwrap();
    let said = if out.status.success() {
        out.stdout
    } else {
        out.stderr
    };
    (out.status.success(), String::from_utf8(said).unwrap())
}

#[test]
fn the_formula_names_each_program_of_the_release_with_its_sum() {
    let (linux, mac) = ("a".repeat(64), "b".repeat(64));
    // As `sha256sum` writes them.
    let sums = format!(
        "{mac}  agent-fleet-aarch64-apple-darwin\n{linux}  agent-fleet-x86_64-unknown-linux-gnu\n"
    );
    let (ok, f) = formula(&sums, None);
    assert!(ok, "{f}");
    let base = "https://github.com/kirmalyshev/agent-fleet/releases/download/1.2.3";
    for line in [
        format!("  url \"{base}/agent-fleet-x86_64-unknown-linux-gnu\"\n"),
        format!("  sha256 \"{linux}\"\n"),
        format!(
            "    on_arm do\n      url \"{base}/agent-fleet-aarch64-apple-darwin\"\n      sha256 \"{mac}\"\n"
        ),
        "        Hardware::CPU.arm?\n".to_string(),
    ] {
        assert!(f.contains(&line), "{line} not in:\n{f}");
    }
    let left = f.split('@').skip(1).step_by(2).next();
    assert_eq!(left, None, "a placeholder is left");
    // The release's URL says the version, a folder's does not.
    assert!(!f.contains("\n  version "), "{f}");
    let (ok, f) = formula(&sums, Some("file:///somewhere"));
    assert!(ok && f.contains("\n  version \"1.2.3\"\n"), "{f}");
}

#[test]
fn a_release_without_a_programs_sum_gives_no_formula() {
    let sums = format!("{}  agent-fleet-x86_64-unknown-linux-gnu\n", "a".repeat(64));
    let (ok, said) = formula(&sums, None);
    assert!(!ok, "{said}");
    assert!(said.contains("agent-fleet-aarch64-apple-darwin"), "{said}");
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn the_tap_takes_a_release_once_and_never_an_older_one() {
    let dir = tempfile::tempdir().unwrap();
    let tap = dir.path().join("tap");
    std::fs::create_dir(&tap).unwrap();
    git(&tap, &["init", "-q"]);
    let sums = dir.path().join("SHA256SUMS");
    let both = format!(
        "{a}  agent-fleet-aarch64-apple-darwin\n{a}  agent-fleet-x86_64-unknown-linux-gnu\n",
        a = "a".repeat(64)
    );
    std::fs::write(&sums, &both).unwrap();
    let update = |version: &str| {
        Command::new("sh")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/scripts/homebrew-tap-update.sh"
            ))
            .arg(version)
            .args([&sums, &tap])
            .env_remove("MAC_TARGET")
            .envs(["AUTHOR", "COMMITTER"].into_iter().flat_map(|who| {
                [
                    (format!("GIT_{who}_NAME"), "t"),
                    (format!("GIT_{who}_EMAIL"), "t@example.invalid"),
                ]
            }))
            .output()
            .unwrap()
            .status
            .success()
    };
    let log = || git(&tap, &["log", "--format=%s"]);
    assert!(update("0.9.0"));
    assert!(update("0.10.0"));
    // Run again, and an older release's job run again.
    assert!(update("0.10.0"));
    assert!(update("0.9.0"));
    assert_eq!(log(), "agent-fleet 0.10.0\nagent-fleet 0.9.0\n");
    std::fs::write(&sums, "").unwrap();
    assert!(!update("0.11.0"));
    let formula = std::fs::read_to_string(tap.join("Formula/agent-fleet.rb")).unwrap();
    assert!(formula.contains("/releases/download/0.10.0/"), "{formula}");
    // #2003: the tap's formula of today was made from a `v` tag, and it is read all the same.
    std::fs::write(&sums, &both).unwrap();
    let old = formula.replace("/download/0.10.0/", "/download/v0.10.0/");
    std::fs::write(tap.join("Formula/agent-fleet.rb"), &old).unwrap();
    assert!(update("0.9.0"));
    let left = std::fs::read_to_string(tap.join("Formula/agent-fleet.rb")).unwrap();
    assert_eq!(left, old, "an older release leaves a `v` formula as it is");
}
