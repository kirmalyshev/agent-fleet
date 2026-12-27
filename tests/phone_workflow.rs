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

/// The APK that gets signed is built from downloads of its own run; the debug one's cache is
/// written by `main` alone and restored under its whole key only.
#[test]
fn only_the_debug_android_job_reads_a_cache_and_main_alone_writes_it() {
    let text = include_str!("../.github/workflows/mobile.yml");
    let (before, rest) = text.split_once("\n  android:\n").expect("android");
    let (android, after) = rest
        .split_once("\n  android-release:\n")
        .expect("android-release");
    assert!(!before.contains("actions/cache") && !after.contains("actions/cache"));
    assert!(!android.contains("restore-keys"));
    assert_eq!(android.matches("uses: actions/cache").count(), 2);
    assert!(android.contains("uses: actions/cache/restore@"));
    let (step, _) = android
        .split_once("uses: actions/cache/save@")
        .expect("save");
    let (_, step) = step.rsplit_once("    - name: ").expect("step");
    assert!(
        step.contains("if: github.ref == 'refs/heads/main' &&"),
        "{step}"
    );
}
