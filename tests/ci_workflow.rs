use std::path::Path;

fn workflow() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/rust.yml"),
    )
    .unwrap()
}

fn macos_job(text: &str) -> &str {
    job(text, "build-macos")
}

fn job<'a>(text: &'a str, name: &str) -> &'a str {
    let at = text
        .find(&format!("\n  {name}:\n"))
        .unwrap_or_else(|| panic!("{name} job"));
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
    let (_, step) = job
        .split_once(&format!("- name: {name}\n"))
        .unwrap_or_else(|| panic!("build-macos step {name}"));
    step.split("\n    - name:").next().unwrap()
}

#[test]
fn macos_ci_avoids_the_starved_arm64_pool_cancels_superseded_runs_and_bounds_work() {
    let text = workflow();
    assert!(
        text.contains(
            "concurrency:\n  group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}\n  cancel-in-progress: ${{ github.event_name == 'pull_request' }}"
        ),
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
    let before_steps = macos
        .split_once("\n    steps:\n")
        .map(|(before, _)| before)
        .expect("build-macos steps");
    assert!(
        before_steps
            .lines()
            .any(|line| line == "    timeout-minutes: 35"),
        "the macOS job itself is bounded so an unlisted step cannot hold a scarce runner"
    );
    assert!(
        !macos
            .lines()
            .any(|line| line.trim().starts_with("run: cargo build")),
        "cargo test already builds the crate; a separate build wastes scarce macOS runner time"
    );
    // 1.5x the cold-cache times measured in #770; together they fit the job's 35.
    for (name, limit) in [("Clippy", 10), ("Run tests", 20)] {
        assert!(
            step(macos, name)
                .lines()
                .any(|line| line.trim() == format!("timeout-minutes: {limit}")),
            "a hung macOS {name} step is bounded instead of holding a scarce runner"
        );
    }
}

#[test]
fn the_linux_job_installs_tmux_and_requires_it_for_the_live_tmux_tests() {
    let text = workflow();
    let linux = &text[..text.find("\n  build-macos:\n").expect("build-macos job")];
    // A missing tmux fails the live tmux tests there (`src/mux/tmux.rs`, `Server::start`).
    assert!(
        linux.contains("    - name: Install tmux\n"),
        "the Linux job installs tmux"
    );
    assert!(
        linux.contains("AGENT_FLEET_REQUIRE_TMUX: \"1\""),
        "the Linux tests fail without tmux instead of skipping"
    );
    // Homebrew builds tmux from source on Intel macOS: too slow for the scarce runner.
    assert!(!macos_job(&text).contains("tmux"));
}

/// #1370: a machine runs the published binary with its agents' rights.
#[test]
fn only_a_green_main_is_published_and_only_the_publish_job_can_write() {
    let text = workflow();
    let publish = job(&text, "publish");
    for line in [
        "    if: github.event_name == 'push' && github.ref == 'refs/heads/main'",
        "    needs: [build, build-macos, web, host-install, binary]",
    ] {
        assert!(publish.lines().any(|l| l == line), "publish lacks {line:?}");
    }
    let (top, _) = text.split_once("\njobs:\n").expect("jobs");
    assert!(
        top.contains("\npermissions:\n  contents: read\n"),
        "without it the jobs take the repository's default rights"
    );
    assert_eq!(
        text.matches(": write").count(),
        publish.matches(": write").count(),
        "another job may write"
    );
    let binary = job(&text, "binary");
    assert!(
        binary.contains("cargo install --locked --path . --root out --target \"$TARGET\"\n"),
        "built as a host builds it (src/update.rs)"
    );
    let code = |job: &str| -> String {
        let lines = job.lines().filter(|l| !l.trim_start().starts_with('#'));
        lines.collect::<Vec<_>>().join("\n")
    };
    assert!(!code(binary).contains("cache"), "a cache can be poisoned");
    for own in ["checkout", "cargo", "rustup"] {
        assert!(
            !code(publish).contains(own),
            "the job that can write must run no code of the crate: {own}"
        );
    }
    assert!(!text.contains("write-all"));
    // A moved tag must not reach a binary the machines run.
    for j in [binary, publish] {
        for uses in j.lines().filter_map(|l| l.split_once("uses: ")) {
            let (name, rev) = uses.1.split_once('@').expect("a pinned action");
            let rev = rev.split(' ').next().unwrap();
            assert!(name.starts_with("actions/"), "{name} is not GitHub's own");
            assert!(
                rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()),
                "{name} is pinned to a full commit, not {rev}"
            );
        }
    }
}
