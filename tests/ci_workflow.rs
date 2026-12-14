use std::path::Path;

fn workflow() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/rust.yml"),
    )
    .unwrap()
}

fn macos_job(text: &str) -> &str {
    let at = text.find("\n  build-macos:\n").expect("build-macos job");
    &text[at..]
}

#[test]
fn macos_ci_avoids_the_starved_arm64_pool_cancels_superseded_runs_and_bounds_tests() {
    let text = workflow();
    assert!(
        text.contains(
            "concurrency:\n  group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}\n  cancel-in-progress: true"
        ),
        "superseded runs must not keep competing for macOS runners"
    );
    let macos = macos_job(&text);
    assert!(
        macos.contains("runs-on: macos-26-intel"),
        "the macOS leg uses the Intel pool while arm64 runner acquisition is unreliable"
    );
    assert!(
        !macos.contains("runs-on: macos-latest"),
        "macos-latest currently targets the starved arm64 pool"
    );
    let tests = macos
        .split_once("- name: Run tests\n")
        .map(|(_, s)| s)
        .unwrap();
    let step = tests.split("\n    - name:").next().unwrap();
    assert!(
        step.contains("timeout-minutes: 10"),
        "a hung macOS test is bounded instead of holding a scarce runner"
    );
}
