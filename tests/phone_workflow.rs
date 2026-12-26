//! The phone app's daily run (#2254): `.github/workflows/mobile.yml`.

/// Each job waits for the night's question, so that a night after nothing moved costs no Mac.
#[test]
fn a_night_runs_every_job_unless_its_commit_passed_already() {
    let text = include_str!("../.github/workflows/mobile.yml");
    assert!(text.contains("\n  schedule:\n") && text.contains("\n  workflow_dispatch:\n"));
    let (_, jobs) = text.split_once("\njobs:\n").expect("jobs");
    let guard =
        "    needs: proven\n    if: ${{ !cancelled() && needs.proven.outputs.here != 'true' }}\n";
    let names = jobs
        .lines()
        .filter(|l| l.starts_with("  ") && !l.starts_with("   ") && l.ends_with(':'))
        .count();
    assert_eq!(jobs.matches(guard).count(), names - 1, "all but `proven`");
}
