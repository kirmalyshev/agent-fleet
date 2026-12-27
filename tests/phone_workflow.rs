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
