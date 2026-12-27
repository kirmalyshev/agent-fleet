//! The phone app's daily run (#2254): `.github/workflows/mobile.yml`.

/// Each job waits for the night's question, so that a night after nothing moved costs no Mac.
#[test]
fn a_night_runs_every_job_unless_its_commit_passed_already() {
    let text = include_str!("../.github/workflows/mobile.yml");
    assert!(text.contains("\n  schedule:\n") && text.contains("\n  workflow_dispatch:\n"));
    let (_, jobs) = text.split_once("\njobs:\n").expect("jobs");
    let guard = "    needs: proven\n";
    let asks = "!cancelled() && needs.proven.outputs.here != 'true'";
    let names = names(jobs).len();
    assert_eq!(jobs.matches(guard).count(), names - 1, "all but `proven`");
    assert_eq!(jobs.matches(asks).count(), names - 1, "all but `proven`");
}

fn names(jobs: &str) -> Vec<&str> {
    jobs.lines()
        .filter(|l| l.starts_with("  ") && !l.starts_with("  #") && !l.starts_with("   "))
        .filter_map(|l| l.trim().strip_suffix(':'))
        .collect()
}

/// #1563: no PR waits for a Mac. A PR runs `ios` only with the label `mac`, and adding it starts
/// nothing else and ends no run under way.
#[test]
fn a_pull_request_runs_ios_only_with_the_label_mac() {
    let text = include_str!("../.github/workflows/mobile.yml");
    assert!(text.contains("\n    types: [opened, synchronize, reopened, labeled]\n"));
    assert!(text.contains("github.event.action == 'labeled' && github.run_id ||"));
    let (before_ios, ios) = text.split_once("\n  ios:\n").expect("ios, the last job");
    assert!(ios.contains(
        "      (github.event_name != 'pull_request' || github.event.label.name == 'mac' ||\n      \
         (github.event.action != 'labeled' && contains(github.event.pull_request.labels.*.name, 'mac')))\n"
    ));
    let (_, others) = before_ios.split_once("\njobs:\n").expect("jobs");
    let left_out = others
        .matches("&& github.event.action != 'labeled' }}\n")
        .count();
    assert_eq!(
        left_out,
        names(others).len() - 1,
        "all but `proven` and `ios`"
    );
}

/// On `main` one `ios` runs and one waits.
#[test]
fn main_has_one_group_for_ios_and_never_ends_a_running_one() {
    let text = include_str!("../.github/workflows/mobile.yml");
    let (_, ios) = text.split_once("\n  ios:\n").expect("ios");
    assert!(ios.contains(
        "      group: mobile-ios-${{ github.event.pull_request.number || github.event_name == 'push' && github.ref || github.sha }}\n      \
         cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n"
    ));
}

/// A skipped job counts as passed: none of these has the name of a check `main` requires.
#[test]
fn no_job_of_the_phone_app_has_the_name_of_a_required_check() {
    let text = include_str!("../.github/workflows/mobile.yml");
    let (_, jobs) = text.split_once("\njobs:\n").expect("jobs");
    for name in names(jobs) {
        assert!(!["clippy", "test", "web"].contains(&name), "{name}");
    }
}
