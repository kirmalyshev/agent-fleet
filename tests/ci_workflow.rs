use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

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
fn macos_ci_runs_without_debug_info_cancels_superseded_runs_and_bounds_work() {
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
    // Intel is the way back when ARM runners cannot be had (#588): one line.
    assert!(["macos-26", "macos-26-intel"].contains(&runner), "{runner}");
    for profile in ["DEV", "TEST"] {
        assert!(
            macos.contains(&format!("      CARGO_PROFILE_{profile}_DEBUG: \"0\"\n")),
            "debug info doubles the ARM test build"
        );
    }
    let before_steps = macos
        .split_once("\n    steps:\n")
        .map(|(before, _)| before)
        .expect("build-macos steps");
    assert!(
        before_steps
            .lines()
            .any(|line| line == "    timeout-minutes: 40"),
        "the macOS job itself is bounded so an unlisted step cannot hold a scarce runner"
    );
    assert!(
        !macos
            .lines()
            .any(|line| line.trim().starts_with("run: cargo build")),
        "cargo test already builds the crate; a separate build wastes scarce macOS runner time"
    );
    // About 1.4x the Intel times without a cache measured in #1519; together they fit the job's 40.
    for (name, limit) in [("Clippy", 10), ("Run tests", 22)] {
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
    // Homebrew builds tmux from source on macOS: too slow for the scarce runner.
    assert!(!macos_job(&text).contains("tmux"));
}

/// #1370: a machine runs the published binary with its agents' rights.
#[test]
fn only_a_green_main_is_published_and_only_the_publish_job_can_write() {
    let text = workflow();
    let publish = job(&text, "publish");
    // `changes` is skipped on a push, and a skip runs down the whole chain unless the condition
    // has a status function; with one, each need's result has to be asked for by name.
    let needs = ["build", "build-macos", "web", "host-install", "binary"];
    let green = needs.map(|n| format!("      needs.{n}.result == 'success'"));
    let condition = format!(
        "    if: >-\n      !cancelled() && github.event_name == 'push' && github.ref == 'refs/heads/main' &&\n{}\n    needs: [{}]\n",
        green.join(" &&\n"),
        needs.join(", ")
    );
    assert!(publish.contains(&condition), "publish lacks {condition}");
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

#[test]
fn every_job_and_step_is_bounded_and_a_hung_cache_is_only_a_cold_build() {
    let text = workflow();
    let jobs = text.split_once("\njobs:\n").expect("jobs").1;
    let (mut steps, mut caches) = (0, 0);
    // A step runs from its `    - ` line to the next line indented less than its keys.
    for block in jobs.split("\n    - ").skip(1) {
        let step: Vec<&str> = block
            .lines()
            .enumerate()
            .take_while(|(i, l)| *i == 0 || l.starts_with("      "))
            .map(|(_, l)| l.trim())
            .collect();
        steps += 1;
        assert!(
            step.iter().any(|l| l.starts_with("timeout-minutes: ")),
            "a step without a timeout: {step:?}"
        );
        if step[0].contains("rust-cache") {
            caches += 1;
            assert!(step.contains(&"continue-on-error: true"), "{step:?}");
        }
    }
    assert!(steps > 20 && caches == 4, "{steps} steps, {caches} caches");
    let names = jobs.lines().filter(|l| {
        l.starts_with("  ") && !l.starts_with("   ") && !l.starts_with("  #") && l.ends_with(':')
    });
    let bounded = jobs
        .lines()
        .filter(|l| l.starts_with("    timeout-minutes: "));
    assert_eq!(names.count(), bounded.count(), "a job without a timeout");
}

#[test]
fn the_macos_lint_is_a_step_of_the_build_not_a_second_macos_job() {
    let text = workflow();
    assert_eq!(text.matches("runs-on: macos").count(), 1);
    // The arm64 binary takes a second place, on a push only.
    let binary = job(&text, "binary");
    assert!(binary.starts_with("  binary:\n    if: github.event_name == 'push'\n"));
    assert!(!text.replace(binary, "").contains("matrix"));
    let lint = step(macos_job(&text), "Lint AGENTS.md rules");
    assert!(lint.contains("run: scripts/lint-agents.sh"), "{lint}");
    assert!(macos_job(&text).contains("fetch-depth: 0"));
}

#[test]
fn only_an_explicit_false_skips_the_macos_build() {
    let text = workflow();
    let macos = macos_job(&text);
    for line in [
        "    needs: changes\n",
        "    if: ${{ !cancelled() && needs.changes.outputs.macos != 'false' }}\n",
    ] {
        assert!(macos.contains(line), "{line}");
    }
    assert!(text.contains("  changes:\n    if: github.event_name == 'pull_request'\n"));
}

fn macos_needed(paths: &[&str]) -> String {
    let mut child =
        Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/ci-macos-needed.sh"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(paths.join("\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{paths:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn a_diff_of_safe_paths_skips_the_macos_build_and_anything_else_runs_it() {
    let safe = [
        "README.md",
        "docs/GUIDE.md",
        "docs/images/claim.gif",
        "web/src/findings.ts",
        "src/board-next.html",
        "src/board-next.licenses.md",
    ];
    assert_eq!(macos_needed(&safe), "false");
    for path in [
        "src/hub.rs",
        "tests/ci_workflow.rs",
        "Cargo.lock",
        "build.rs",
        ".github/workflows/rust.yml",
        "scripts/lint-agents.sh",
        "agents/coordinator.md",
        "docs/brief.example.md",
        "docs/fleet.example.toml",
        "schema/agent-fleet.schema.json",
        "a/new/thing",
    ] {
        assert_eq!(macos_needed(&["README.md", path]), "true", "{path}");
    }
    assert_eq!(macos_needed(&[]), "true", "an empty diff proves nothing");
}

/// `agent-fleet merge` rebuilds the files the web job calls stale (#1459).
#[test]
fn the_rebuild_script_names_every_file_the_web_job_proves() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join(".agent-fleet/rebuild.sh");
    let out = Command::new("sh")
        .arg(script)
        .arg("--list")
        .output()
        .unwrap();
    let listed = String::from_utf8(out.stdout).unwrap();
    let proved =
        "git diff --exit-code --stat -- . ../src/board-next.html ../src/board-next.licenses.md";
    assert!(
        workflow().contains(proved),
        "the web job changed: check --list"
    );
    for path in proved.split("../").skip(1) {
        assert!(listed.lines().any(|l| l == path.trim()), "{path}: {listed}");
    }
}
