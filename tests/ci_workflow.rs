use std::path::Path;

fn workflow() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/rust.yml"),
    )
    .unwrap()
}

fn macos_job(text: &str) -> &str {
    let at = text.find("\n  build-macos:\n").expect("build-macos job");
    let rest = &text[at + 1..];
    let end = rest
        .match_indices('\n')
        .map(|(i, _)| i + 1)
        .find(|&line| {
            let text = &rest[line..];
            text.starts_with("  ")
                && text
                    .as_bytes()
                    .get(2)
                    .is_some_and(|c| c.is_ascii_alphabetic())
        })
        .unwrap_or(rest.len());
    &rest[..end]
}

fn step<'a>(job: &'a str, name: &str) -> &'a str {
    let (_, step) = job.split_once(&format!("- name: {name}\n")).unwrap();
    step.split("\n    - name:").next().unwrap()
}

#[test]
fn macos_ci_avoids_the_starved_arm64_pool_cancels_superseded_runs_and_bounds_work() {
    let text = workflow();
    let concurrency = text
        .split_once("\nconcurrency:\n")
        .and_then(|(_, s)| s.split_once("\njobs:"))
        .map(|(s, _)| s)
        .expect("workflow concurrency");
    assert!(
        concurrency.contains(
            "group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}"
        ) && concurrency.contains("cancel-in-progress: true"),
        "superseded runs must not keep competing for macOS runners"
    );
    let macos = macos_job(&text);
    let runner = macos
        .lines()
        .find_map(|l| l.trim().strip_prefix("runs-on:"))
        .map(str::trim)
        .expect("build-macos runs-on");
    assert_eq!(
        runner, "macos-26-intel",
        "the macOS leg uses the Intel pool while arm64 runner acquisition is unreliable"
    );
    assert!(
        !macos.contains("- name: Build\n"),
        "cargo test already builds the crate; a separate build wastes scarce macOS runner time"
    );
    for name in ["Clippy", "Run tests"] {
        assert!(
            step(macos, name).contains("timeout-minutes: 10"),
            "a hung macOS {name} step is bounded instead of holding a scarce runner"
        );
    }
}
