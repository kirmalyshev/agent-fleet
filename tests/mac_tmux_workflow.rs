//! `.github/workflows/tmux-mac.yml` and its report (#1528): the Mac's tmux tests run apart from
//! `main`'s checks, and only a run of the tests can open an issue.

use std::path::Path;
use std::process::Command;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn it_runs_daily_by_hand_and_when_started_never_on_a_push_or_a_pr() {
    let text = std::fs::read_to_string(root().join(".github/workflows/tmux-mac.yml")).unwrap();
    let (on, jobs) = text.split_once("\njobs:\n").expect("jobs");
    // A release starts it by hand (`release-build.yml`): the tag it makes starts no run.
    for trigger in ["  schedule:\n", "  workflow_dispatch:\n"] {
        assert!(on.contains(trigger), "{trigger}");
    }
    assert!(!on.contains("push:") && !on.contains("pull_request"));
    // The second try takes the other Mac: the two run short by turns.
    let (first, again) = jobs.split_once("\n  again:\n").expect("the second try");
    assert!(first.contains("runs-on: macos-15\n"));
    assert!(again.contains("runs-on: macos-26\n"));
    assert!(again.contains("needs.test.outputs.started != 'true'"));
    assert!(
        !jobs.contains("continue-on-error"),
        "it would hide a failure"
    );
    assert_eq!(jobs.matches("issues: write").count(), 1);
}

/// What the report asks of `gh`, with `open` as the number of the issue already open.
fn report(first: (&str, &str), again: (&str, &str), open: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let calls = dir.path().join("calls");
    let gh = format!(
        "gh() {{ echo \"$1 $2\" >>\"{}\"; [ \"$2\" != list ] || echo '{open}'; }}",
        calls.display()
    );
    let script = std::fs::read_to_string(root().join("scripts/mac-tmux-report.sh")).unwrap();
    let out = Command::new("sh")
        .args(["-c", &format!("{gh}\n{script}")])
        .env("GITHUB_REPOSITORY", "o/r")
        .env("GITHUB_RUN_ID", "1")
        .env("GITHUB_SHA", "abc")
        .env("FIRST_STARTED", first.0)
        .env("FIRST_RESULT", first.1)
        .env("AGAIN_STARTED", again.0)
        .env("AGAIN_RESULT", again.1)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    std::fs::read_to_string(calls).unwrap_or_default()
}

#[test]
fn only_tests_that_ran_and_did_not_pass_open_or_update_the_issue() {
    let none = ("", "skipped");
    let lost = ("", "cancelled");
    assert_eq!(report(("true", "success"), none, ""), "");
    assert_eq!(report(lost, lost, ""), "", "no machine is no failure");
    assert_eq!(report(lost, ("true", "success"), ""), "");
    assert_eq!(
        report(("true", "failure"), none, ""),
        "issue list\nissue create\n"
    );
    assert_eq!(
        report(lost, ("true", "failure"), "7"),
        "issue list\nissue comment\n"
    );
}

/// #3059: a red unit test kept the six files from running at all. `red` is the call that fails.
#[test]
fn the_script_runs_every_test_and_is_red_if_one_was() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let calls = dir.path().join("calls");
    let stand_in = |name: &str, text: String| {
        let at = dir.path().join(name);
        std::fs::write(&at, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    stand_in("tmux", "echo tmux 3.8a".into());
    for (red, ends_well) in [("none", true), ("--bins", false), ("--test", false)] {
        let _ = std::fs::remove_file(&calls);
        let cargo = format!(
            "echo \"$*\" >>'{}'; case \"$*\" in *' {red} '*) exit 101 ;; esac",
            calls.display()
        );
        stand_in("cargo", cargo);
        let out = Command::new("sh")
            .arg(root().join("scripts/mac-tmux-tests.sh"))
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ends_well, "{red}: {out:?}");
        let ran = std::fs::read_to_string(&calls).unwrap();
        assert!(
            ran.lines().count() == 2 && ran.contains("--bins") && ran.contains("--test watch"),
            "{red}: {ran}"
        );
    }
}

/// Every file that says tmux must be there for its tests is run by the script.
#[test]
fn the_script_runs_every_file_with_a_live_tmux_test() {
    let script = std::fs::read_to_string(root().join("scripts/mac-tmux-tests.sh")).unwrap();
    let out = Command::new("git")
        .args([
            "grep",
            "-l",
            "AGENT_FLEET_REQUIRE_TMUX",
            "--",
            "src",
            "tests/*.rs",
        ])
        .current_dir(root())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    // How the script names each; a new file takes a line here and a place in the script.
    let named = [
        ("src/cli/found/windows.rs", " tmux "),
        ("src/host/delivery.rs", "a_turn_shorter_than_a_read"),
        ("src/host/presence.rs", " lost_server_tests::"),
        ("src/hub/panes/tests/tmux.rs", " tmux "),
        ("src/mux/tmux.rs", " tmux "),
        ("src/mux/tmux/view.rs", " tmux "),
        ("src/retire/mux_left/tests.rs", " retire::mux_left::"),
        ("src/standin.rs", " standin::"),
        ("tests/dev_env.rs", "--test dev_env"),
        (
            "tests/setup_home/mod.rs",
            "--test setup_tmux --test setup_tmux_again",
        ),
        ("tests/remote_pane.rs", "--test remote_pane"),
        ("tests/two_hosts.rs", "--test two_hosts"),
        ("tests/watch.rs", "--test watch"),
    ];
    for file in String::from_utf8(out.stdout).unwrap().lines() {
        // These two only read the workflows.
        if ["tests/ci_workflow.rs", "tests/mac_tmux_workflow.rs"].contains(&file) {
            continue;
        }
        let (_, how) = named
            .iter()
            .find(|(f, _)| *f == file)
            .unwrap_or_else(|| panic!("{file}: name its tests in scripts/mac-tmux-tests.sh"));
        assert!(script.contains(how), "{file}: {how}");
    }
}

/// A file whose tests start tmux and that never asks for it would skip without it and read
/// green, and the test above would not see it.
#[test]
fn every_file_that_starts_tmux_can_be_told_that_it_must_be_there() {
    let files = |pattern: &str| {
        let out = Command::new("git")
            .args(["grep", "-lF", pattern, "--", "src", "tests/*.rs"])
            .current_dir(root())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let asking = files("AGENT_FLEET_REQUIRE_TMUX");
    // These call tmux in the program itself, and hold no test that starts a server.
    let no_tests = ["src/cli/onboard/units.rs", "src/cli/remote_board.rs"];
    for file in files(r#"Command::new("tmux")"#).lines() {
        assert!(
            no_tests.contains(&file) || asking.lines().any(|a| a == file),
            "{file}: fail without tmux under AGENT_FLEET_REQUIRE_TMUX, then name its tests in \
             scripts/mac-tmux-tests.sh"
        );
    }
}
