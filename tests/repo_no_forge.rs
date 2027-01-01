//! `repo add --no-forge`, then what a later command reads of it: `repo add`, `coordinator` and
//! `setup` return before the context is made, and must read `[forge]` all the same (#2141).

#[allow(dead_code)]
mod common;
use common::ClosedHome as _;
use std::path::Path;
use std::process::Command;

fn run(t: &Path, program: &str, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .env("PATH", common::closed_path())
        .current_dir(t.join("co"))
        .env("AGENT_FLEET_CONFIG_DIR", t.join("cfg"))
        .env("AGENT_FLEET_HOME", t.join("data"))
        .closed_home(t)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_repository_added_with_no_forge_is_said_so() {
    let t = tempfile::tempdir().unwrap();
    let t = t.path();
    std::fs::create_dir(t.join("co")).unwrap();
    run(t, "git", &["init", "-q"]);
    let origin = "https://git.example.org/team/app.git";
    run(t, "git", &["remote", "add", "origin", origin]);
    let fleet = env!("CARGO_BIN_EXE_agent-fleet");
    run(t, fleet, &["init"]);
    let added = run(t, fleet, &["repo", "add", "team/app", "--no-forge"]);
    assert!(added.contains("no forge"), "{added}");
    let prompt = run(t, fleet, &["coordinator"]);
    assert!(prompt.contains("team/app [no forge"), "{prompt}");
    // It ends with 1 while anything is to fix, and no hub is up here. Nothing of it is about gh.
    let check = Command::new(fleet)
        .args(["--hub", "http://127.0.0.1:1", "setup", "--check"])
        .current_dir(t.join("co"))
        .env("AGENT_FLEET_CONFIG_DIR", t.join("cfg"))
        .env("AGENT_FLEET_HOME", t.join("data"))
        .closed_home(t)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&check.stdout);
    assert!(said.contains("team/app is connected"), "{said}");
    assert!(
        !said.contains("`gh") && !said.contains("gh, signed in"),
        "{said}"
    );
}
