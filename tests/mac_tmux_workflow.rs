//! `.github/workflows/tmux-mac.yml` and its report (#1528): the Mac's tmux tests run apart from
//! `main`'s checks, and only a run of the tests can open an issue.

use std::path::Path;
use std::process::Command;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn it_runs_daily_by_hand_and_on_a_release_never_on_main_or_a_pr() {
    let text = std::fs::read_to_string(root().join(".github/workflows/tmux-mac.yml")).unwrap();
    let (on, jobs) = text.split_once("\njobs:\n").expect("jobs");
    for trigger in [
        "  schedule:\n",
        "  workflow_dispatch:\n",
        "    tags: [ \"v*\" ]\n",
    ] {
        assert!(on.contains(trigger), "{trigger}");
    }
    assert!(!on.contains("branches:") && !on.contains("pull_request"));
    assert_eq!(jobs.matches("runs-on: macos-26\n").count(), 2);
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
