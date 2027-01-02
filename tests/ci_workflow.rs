use std::path::Path;
use std::process::Command;

fn workflow() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/rust.yml"),
    )
    .unwrap()
}

/// The parts of the Mac job (#2916).
const MAC_PARTS: [&str; 3] = ["mac-unit", "mac-unit-2", "mac-rest"];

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
            "concurrency:\n  group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.sha }}\n  cancel-in-progress: ${{ github.event_name == 'pull_request' }}"
        ),
        "superseded runs must not keep competing for macOS runners"
    );
    let (top, _) = text.split_once("\njobs:\n").expect("jobs");
    for profile in ["DEV", "TEST"] {
        assert!(
            top.contains(&format!("  CARGO_PROFILE_{profile}_DEBUG: \"0\"\n")),
            "debug info doubles the ARM test build"
        );
    }
    // #1563: two slots on main, the second for a push whose run number is odd; a PR keeps one.
    // Emptying '-second' is the way back to one.
    let odd = [1, 3, 5, 7, 9]
        .map(|n| format!("endsWith(github.run_number, '{n}')"))
        .join(" || ");
    // Each below GitHub's 51 min, so that a slow part ends red with a log. The steps are about
    // 1.15x and 1.2x the build and the tests before the split.
    for (part, step_limit) in MAC_PARTS.into_iter().zip([45, 45, 35]) {
        let macos = job(&text, part);
        let group = format!(
            "    concurrency:\n      group: {part}-${{{{ github.event.pull_request.number || github.ref }}}}${{{{ github.event_name == 'push' && ({odd}) && '-second' || '' }}}}\n      cancel-in-progress: false\n"
        );
        assert!(
            macos.contains(&group),
            "main's {part} jobs run two at a time at most, and a running one finishes"
        );
        // Two may end in either order, and the older one's cache is then the newest: without
        // incremental results it holds the same dependencies, so a restore of it costs nothing.
        assert!(macos.contains("      CARGO_INCREMENTAL: \"0\"\n"), "{part}");
        let runner = macos
            .lines()
            .find_map(|l| l.trim().strip_prefix("runs-on:"))
            .map(str::trim)
            .expect("runs-on");
        // Intel is the way back when ARM runners cannot be had (#588): one line.
        assert!(["macos-26", "macos-26-intel"].contains(&runner), "{runner}");
        let before_steps = macos.split_once("\n    steps:\n").expect("steps").0;
        assert!(
            before_steps
                .lines()
                .any(|line| line == "    timeout-minutes: 50"),
            "{part} is bounded so an unlisted step cannot hold a scarce runner"
        );
        assert!(
            step(macos, "Run tests")
                .lines()
                .any(|line| line.trim() == format!("timeout-minutes: {step_limit}")),
            "a hung test step of {part} is bounded"
        );
        assert!(
            !macos
                .lines()
                .any(|line| line.trim().starts_with("run: cargo build")),
            "cargo test already builds what {part} runs"
        );
        // No Mac lints: the clippy job covers the Mac target at every merge (scripts/clippy-mac.sh).
        assert!(!macos.contains("cargo clippy"));
    }
}

/// #2916: what a run of the workflow says as `build-macos`: the job's own condition and script,
/// for the parts' results `parts`.
#[cfg(unix)]
fn mac_sum(event: &str, label: bool, parts: [&str; 3], run_cancelled: bool) -> &'static str {
    let text = workflow();
    let sum = job(&text, "build-macos");
    assert!(sum.contains("\n    needs: [mac-unit, mac-unit-2, mac-rest]\n"));
    let (_, condition) = sum.split_once("\n    if: ${{ ").expect("a condition");
    let mut condition = condition
        .split_once(" }}\n")
        .expect("its end")
        .0
        .to_string();
    let any = |result: &str| parts.contains(&result);
    for (atom, value) in [
        ("cancelled()", run_cancelled),
        ("github.event_name == 'push'", event == "push"),
        (
            "contains(github.event.pull_request.labels.*.name, 'mac')",
            label,
        ),
        ("contains(needs.*.result, 'cancelled')", any("cancelled")),
        ("contains(needs.*.result, 'failure')", any("failure")),
    ] {
        condition = condition.replace(atom, &value.to_string());
    }
    // `true` and `false` are commands; every mix of `&&` and `||` there is in parentheses.
    let holds = Command::new("bash")
        .args(["-c", &condition.replace('!', "! ")])
        .status()
        .unwrap();
    match holds.code() {
        Some(0) => {}
        Some(1) => return "skipped",
        code => panic!("an unknown term in {condition}: {code:?}"),
    }
    assert!(sum.contains("        RESULTS: ${{ join(needs.*.result, ' ') }}\n"));
    let (_, run) = sum.split_once("      run: |\n").expect("its script");
    let script: String = run
        .lines()
        .take_while(|l| l.starts_with("        "))
        .map(|l| format!("{}\n", &l[8..]))
        .collect();
    let out = Command::new("bash")
        .args(["-eo", "pipefail", "-c", &script])
        .env("RESULTS", parts.join(" "))
        .output()
        .unwrap();
    if out.status.success() {
        "success"
    } else {
        "failure"
    }
}

/// #2916: `release`, `publish` and the label `mac` ask `build-macos`, so it succeeds only when
/// every part did.
#[cfg(unix)]
#[test]
fn build_macos_succeeds_only_when_every_mac_part_did() {
    let ok = "success";
    for (event, label) in [("push", false), ("pull_request", true)] {
        assert_eq!(mac_sum(event, label, [ok; 3], false), "success");
        // A job over its limit reads `failure` or `cancelled`; one no machine took, `cancelled`.
        for bad in ["failure", "skipped"] {
            for parts in [[bad, ok, ok], [ok, bad, ok], [ok, ok, bad], [bad; 3]] {
                assert_eq!(mac_sum(event, label, parts, false), "failure", "{parts:?}");
            }
        }
        for parts in [["failure", "cancelled", ok], ["cancelled", ok, "failure"]] {
            assert_eq!(mac_sum(event, label, parts, false), "failure", "{parts:?}");
        }
        assert_eq!(mac_sum(event, label, [ok; 3], true), "skipped");
    }
    for parts in [
        ["cancelled", ok, ok],
        [ok, "cancelled", ok],
        ["cancelled"; 3],
    ] {
        assert_eq!(mac_sum("pull_request", true, parts, false), "failure");
        // On main a part thrown out of its slot says nothing about the commit.
        assert_eq!(mac_sum("push", false, parts, false), "skipped");
    }
    // A pull request without the label: the parts are skipped, and so is this.
    assert_eq!(
        mac_sum("pull_request", false, ["skipped"; 3], false),
        "skipped"
    );
}

/// #2916: every test target cargo lists is run by one of the parts, so a new one falls into
/// a part with nobody editing a list. Cargo lists no doc test here: the crate has no library.
#[test]
fn every_test_binary_cargo_lists_runs_in_one_mac_part() {
    let out = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let said: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let text = workflow();
    let commands: Vec<&str> = MAC_PARTS
        .into_iter()
        .map(|part| {
            step(job(&text, part), "Run tests")
                .lines()
                .find_map(|l| l.trim().strip_prefix("run: cargo test --verbose "))
                .expect("the tests of a part")
        })
        .collect();
    // What each choice of targets takes.
    assert_eq!(
        commands,
        [
            "--bins -- $MAC_UNIT_FIRST",
            "--bins -- $(printf -- '--skip %s ' $MAC_UNIT_FIRST)",
            "--test '*'"
        ]
    );
    let (mut bins, mut tests) = (0, 0);
    for target in said["packages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|p| p["targets"].as_array().unwrap())
    {
        assert_eq!(target["doctest"], false, "no part runs doc tests: {target}");
        // Skipped by both choices unless its features are on.
        assert!(target["required-features"].is_null(), "{target}");
        match (target["kind"][0].as_str().unwrap(), target["test"] == true) {
            ("bin", true) => bins += 1,
            ("test", true) => tests += 1,
            ("custom-build", false) => {}
            _ => panic!("no part of the Mac job runs the tests of {target}"),
        }
    }
    assert!(bins == 1 && tests > 30, "{bins} and {tests}");
}

/// Each unit test runs in one of the two parts and none in both, a new or a renamed one too: the
/// second skips the very words the first asks for. Each word is a module of the program that is
/// there, so that neither part runs dry unseen.
#[cfg(unix)]
#[test]
fn the_second_part_of_the_mac_unit_tests_skips_what_the_first_runs() {
    let text = workflow();
    let (_, words) = text.split_once("\n  MAC_UNIT_FIRST: \"").expect("the list");
    let words = words.split_once("\"\n").unwrap().0;
    assert_eq!(text.matches("MAC_UNIT_FIRST:").count(), 1, "written once");
    for word in words.split(' ') {
        let module = word.strip_suffix("::").expect(word);
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        assert!(src.join(format!("{module}.rs")).is_file(), "{word}");
    }
    let args = |part: &str| {
        let run = step(job(&text, part), "Run tests");
        let (_, args) = run.split_once("cargo test --verbose --bins -- ").unwrap();
        let line = args.lines().next().unwrap();
        let out = Command::new("bash")
            .args(["-ec", &format!("printf '%s\\n' {line}")])
            .env("MAC_UNIT_FIRST", words)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let out = String::from_utf8(out.stdout).unwrap();
        out.lines().map(str::to_string).collect::<Vec<_>>()
    };
    let (first, second) = (args("mac-unit"), args("mac-unit-2"));
    assert_eq!(first, words.split(' ').collect::<Vec<_>>());
    let skips = first.iter().flat_map(|w| ["--skip", w.as_str()]);
    assert_eq!(second, skips.collect::<Vec<_>>());
}

#[test]
fn the_linux_job_installs_tmux_and_requires_it_for_the_live_tmux_tests() {
    let text = workflow();
    let linux = &text[..text.find("\n  mac-unit:\n").expect("mac-unit job")];
    // A missing tmux fails the live tmux tests there (`src/mux/tmux.rs`, `Server::start`).
    assert!(
        linux.contains("    - name: Install tmux\n"),
        "the Linux job installs tmux"
    );
    assert!(
        linux.contains("AGENT_FLEET_REQUIRE_TMUX: \"1\""),
        "the Linux tests fail without tmux instead of skipping"
    );
    assert!(
        linux.contains("        RUST_TEST_THREADS: \"32\"\n"),
        "the tests mostly wait: one a core takes three times as long"
    );
    // The distribution's tmux is older than the one that changed pastes (#1867).
    assert!(
        linux.contains("    - name: The live tmux tests on the newer tmux\n"),
        "the live tmux tests run on a newer tmux too"
    );
    // Homebrew builds tmux from source on macOS: too slow for the scarce runner.
    for part in MAC_PARTS {
        assert!(!job(&text, part).contains("tmux"));
    }
}

/// #1370: a machine runs the published binary with its agents' rights.
#[test]
fn only_a_green_main_is_published_and_only_the_publish_job_can_write() {
    let text = workflow();
    let publish = job(&text, "publish");
    // With a status function in the condition, each need's result has to be asked for by name.
    let needs = [
        "clippy",
        "test",
        "build-macos",
        "web-shard",
        "host-install",
        "setup-e2e",
        "binary",
    ];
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
    let prune = job(&text, "prune-caches");
    assert!(prune.contains("    permissions:\n      actions: write\n    steps:\n"));
    let linux = job(&text, "linux-program");
    let writers = [publish, linux, prune];
    assert_eq!(
        text.matches(": write").count(),
        writers
            .map(|j| j.matches(": write").count())
            .iter()
            .sum::<usize>(),
        "another job may write"
    );
    let code = |job: &str| -> String {
        let lines = job.lines().filter(|l| !l.trim_start().starts_with('#'));
        lines.collect::<Vec<_>>().join("\n")
    };
    let nightly = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/mac-binary.yml"),
    )
    .unwrap();
    let binaries = [job(&text, "binary"), job(&nightly, "binary")];
    for binary in binaries {
        assert!(
            binary.contains("cargo install --locked --path . --root out --target \"$TARGET\"\n"),
            "built as a host builds it (src/update.rs)"
        );
        assert!(!code(binary).contains("cache"), "a cache can be poisoned");
        assert!(
            binary.contains("      CARGO_INCREMENTAL: \"0\"\n"),
            "the shipped binary is not built incrementally"
        );
    }
    // #1563: the Mac one holds no push up: nightly, or by hand, and the leads hear of a red one.
    for line in ["\n  schedule:\n", "\n  workflow_dispatch:\n"] {
        assert!(nightly.contains(line), "{line}");
    }
    assert!(!nightly.contains(": write"));
    assert!(publish.contains("It holds no Mac program"));
    for own in ["checkout", "cargo ", "rustup"] {
        for writer in writers {
            assert!(
                !code(writer).contains(own),
                "a job that can write must run no code of the crate: {own}"
            );
        }
    }
    assert!(!text.contains("write-all"));
    // A moved tag must not reach a binary the machines run.
    for j in [binaries[0], binaries[1], publish, linux] {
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

/// #2374: the program a server may download is attested after every Linux check. #3273: with no
/// mark published the job ends red.
#[test]
fn the_linux_program_is_attested_after_every_linux_check_and_red_without_its_mark() {
    let text = workflow();
    // What `publish` asks, but the Mac: the same list, so a new check is added to both.
    let asked = |name: &str| -> Vec<String> {
        let lines = job(&text, name).lines();
        lines
            .filter(|l| l.trim_start().starts_with("needs.") && !l.contains("build-macos"))
            .map(|l| l.trim().trim_end_matches(" &&").to_string())
            .collect()
    };
    let linux = job(&text, "linux-program");
    assert_eq!(asked("linux-program"), asked("publish"));
    assert!(linux.contains("tag=\"linux-$GITHUB_SHA\""));
    assert!(
        linux.contains("startswith(\"linux-\")"),
        "cleans up its own"
    );
    for needs in text.lines().filter_map(|l| l.strip_prefix("    needs: [")) {
        assert!(
            !needs.contains("linux-program"),
            "a job waits for it: {needs}"
        );
    }
    // Only the cleanup may fail without a red job. A step after a failed one is skipped, so
    // nothing goes up that was not attested.
    let steps: Vec<&str> = linux.split("\n    - ").skip(1).collect();
    for step in &steps {
        let cleanup = step.starts_with("name: Keep the newest 20\n");
        assert_eq!(step.contains("continue-on-error"), cleanup, "{step}");
        let says = step.contains("run: echo \"::error::");
        assert_eq!(step.contains("      if: "), says, "{step}");
    }
    let at = |what: &str| steps.iter().position(|s| s.contains(what)).expect("a step");
    assert!(at("actions/attest-build-provenance@") < at("gh release create"));
}

/// A `gh` that keeps one release in files. `answers` has a line for each `release create`, the
/// last one for all later ones; `view` likewise for `release view`.
#[cfg(unix)]
const STAND_IN_GH: &str = r#"#!/bin/sh
next() {
  line=$(head -n 1 "$1" 2>/dev/null)
  if [ "$(wc -l <"$1" 2>/dev/null || echo 0)" -gt 1 ]; then sed -i.bak 1d "$1"; fi
  echo "$line"
}
fail() {
  case "$1" in
    lost) echo 'Post "https://uploads.github.com/x": read: connection reset by peer' >&2 ;;
    *) echo "HTTP $1: no (https://api.github.com/x)" >&2 ;;
  esac
  exit 1
}
echo "$1 $2" >>calls
case "$1 $2" in
"release view")
  said=$(next view)
  case "$said" in ''|ok) ;; *) fail "$said" ;; esac
  [ -f release ] || { echo 'release not found' >&2; exit 1; }
  cat release ;;
"release delete") rm release ;;
"release create")
  [ ! -f release ] || { echo 'a second release' >>calls; fail 422; }
  said=$(next answers)
  case "$said" in
    200) echo 'false agent-fleet-x86_64-unknown-linux-gnu' >release ;;
    draft-*) echo 'true ' >release; fail "${said#draft-}" ;;
    bare-*) echo 'false ' >release; fail "${said#bare-}" ;;
    made-*) echo 'false agent-fleet-x86_64-unknown-linux-gnu' >release; fail "${said#made-}" ;;
    *) fail "$said" ;;
  esac ;;
*)
  case "$2" in
    *"ref=main") echo "${MAIN_WORKFLOWS:-same}" ;;
    *) echo same ;;
  esac ;;
esac
"#;

#[cfg(unix)]
struct Published {
    ok: bool,
    said: String,
    calls: Vec<String>,
    waited: u32,
    release: Option<String>,
}

/// The `Publish` script of `linux-program`, run as the runner runs it, with `gh` and `sleep`
/// stood in for.
#[cfg(unix)]
fn publish_linux(answers: &[&str], view: &[&str], main_workflows: &str) -> Published {
    use std::os::unix::fs::PermissionsExt;
    let text = workflow();
    let (_, script) = step(job(&text, "linux-program"), "Publish")
        .split_once("      run: |\n")
        .expect("a script");
    let script: String = script
        .lines()
        .map(|l| format!("{}\n", l.strip_prefix("        ").unwrap_or(l)))
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    let lines = |of: &[&str]| of.iter().map(|l| format!("{l}\n")).collect::<String>();
    write("answers", &lines(answers));
    write("view", &lines(view));
    write("script", &script);
    write("agent-fleet-x86_64-unknown-linux-gnu", "");
    write("gh", STAND_IN_GH);
    write("sleep", "#!/bin/sh\necho \"$1\" >>waits\n");
    for tool in ["gh", "sleep"] {
        let all = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(dir.path().join(tool), all).unwrap();
    }
    let path = std::env::var("PATH").unwrap();
    let out = Command::new("bash")
        .args(["--noprofile", "--norc", "-eo", "pipefail", "script"])
        .current_dir(dir.path())
        .env("PATH", format!("{}:{path}", dir.path().display()))
        .env("GITHUB_SHA", "0123456789abcdef0123456789abcdef01234567")
        .env("GITHUB_REPOSITORY", "o/r")
        .env("MAIN_WORKFLOWS", main_workflows)
        .output()
        .unwrap();
    let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).ok();
    Published {
        ok: out.status.success(),
        said: String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned(),
        calls: read("calls")
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect(),
        waited: read("waits")
            .unwrap_or_default()
            .lines()
            .map(|l| l.parse::<u32>().unwrap())
            .sum(),
        release: read("release"),
    }
}

#[cfg(unix)]
impl Published {
    fn count(&self, call: &str) -> usize {
        self.calls.iter().filter(|c| *c == call).count()
    }

    /// One release, published, with the program.
    fn whole(&self) {
        assert!(self.ok, "{}", self.said);
        assert_eq!(
            self.release.as_deref(),
            Some("false agent-fleet-x86_64-unknown-linux-gnu\n"),
            "{}",
            self.said
        );
        assert_eq!(self.count("a second release"), 0, "{:?}", self.calls);
    }
}

/// #3273: a 5xx or a lost connection is tried again, for about 5 minutes.
#[cfg(unix)]
#[test]
fn a_linux_mark_that_gets_a_5xx_is_published_by_a_later_try() {
    for answers in [["500", "500", "200"], ["lost", "502", "200"]] {
        let p = publish_linux(&answers, &[], "same");
        p.whole();
        assert_eq!(p.count("release create"), 3, "{}", p.said);
    }
    // The question whether there is one already is asked again too, and nothing is made blind.
    let p = publish_linux(&["200"], &["503", "ok"], "same");
    p.whole();
    assert_eq!(p.calls, ["release view", "release view", "release create"]);

    let p = publish_linux(&["500"], &[], "same");
    assert!(!p.ok, "{}", p.said);
    assert_eq!(p.count("release create"), 5, "{}", p.said);
    assert!((180..=300).contains(&p.waited), "waited {} s", p.waited);
    assert_eq!(p.release, None);
}

/// #3273: what an earlier try left is completed or replaced, never doubled.
#[cfg(unix)]
#[test]
fn a_half_published_linux_mark_is_replaced_and_a_whole_one_kept() {
    for half in ["draft-500", "bare-lost"] {
        let p = publish_linux(&[half, "200"], &[], "same");
        p.whole();
        assert_eq!(p.count("release delete"), 1, "{}", p.said);
    }
    // GitHub made it and the answer was lost.
    let p = publish_linux(&["made-502"], &[], "same");
    p.whole();
    assert_eq!(p.count("release create"), 1, "{}", p.said);
    assert_eq!(p.count("release delete"), 0, "{}", p.said);
}

#[cfg(unix)]
#[test]
fn a_4xx_ends_the_linux_publish_at_once() {
    for (answers, view) in [(["422"], ["ok"]), (["200"], ["403"])] {
        let p = publish_linux(&answers, &view, "same");
        assert!(!p.ok, "{}", p.said);
        assert_eq!(p.waited, 0, "{}", p.said);
        assert!(p.count("release create") <= 1, "{:?}", p.calls);
        assert!(p.said.contains("HTTP 4"), "{}", p.said);
    }
    // A commit whose workflow files are no longer main's may be refused: that is no failure.
    let p = publish_linux(&["422"], &[], "other");
    assert!(p.ok && p.said.contains("::notice::"), "{}", p.said);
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
        if step[0].contains("actions/rust-cache") {
            caches += 1;
            assert!(step.contains(&"continue-on-error: true"), "{step:?}");
        }
    }
    assert!(steps > 20 && caches == 7, "{steps} steps, {caches} caches");
    let names = jobs.lines().filter(|l| {
        l.starts_with("  ") && !l.starts_with("   ") && !l.starts_with("  #") && l.ends_with(':')
    });
    let bounded = jobs
        .lines()
        .filter(|l| l.starts_with("    timeout-minutes: "));
    // A job that calls another workflow takes no timeout: its bounds are in that file.
    let called: Vec<&str> = jobs
        .lines()
        .filter_map(|l| l.strip_prefix("    uses: ./"))
        .collect();
    assert_eq!(
        names.count(),
        bounded.count() + called.len(),
        "a job without a timeout"
    );
    for file in called {
        let text =
            std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
        let jobs = text.split_once("\njobs:\n").expect("jobs").1;
        let steps = jobs.split("\n    - ").count() - 1;
        assert!(steps > 0, "{file}");
        assert_eq!(
            jobs.matches("\n      timeout-minutes: ").count(),
            steps,
            "{file}"
        );
        assert!(jobs.contains("\n    timeout-minutes: "), "{file}");
    }
}

#[test]
fn the_macos_lint_is_a_step_of_the_build_not_a_second_macos_job() {
    let text = workflow();
    // The parts of the tests; the lint has no machine of its own.
    assert_eq!(text.matches("runs-on: macos").count(), MAC_PARTS.len());
    let binary = job(&text, "binary");
    assert!(binary.starts_with("  binary:\n    if: github.event_name == 'push'\n"));
    // The web tests' two machines are Linux.
    let shards = job(&text, "web-shard");
    assert!(shards.contains("    runs-on: ubuntu-latest\n"));
    assert!(
        !text
            .replace(binary, "")
            .replace(shards, "")
            .contains("matrix")
    );
    let rest = job(&text, "mac-rest");
    let lint = step(rest, "Lint AGENTS.md rules");
    assert!(lint.contains("run: scripts/lint-agents.sh"), "{lint}");
    assert!(rest.contains("fetch-depth: 0"));
    for name in [
        "Host install refuses off Linux",
        "The Homebrew formula installs",
    ] {
        step(rest, name);
    }
}

/// #1751: no PR waits for a Mac unless it asks. The label starts a run, and `main` always runs.
#[test]
fn a_pr_takes_the_macos_build_only_when_its_label_asks() {
    let text = workflow();
    for part in MAC_PARTS {
        let macos = job(&text, part);
        // `!cancelled()`: without it a cancelled run's Mac job ran on and held the next run back.
        assert!(macos.contains(
            "\n    if: ${{ !cancelled() && (github.event_name == 'push' || contains(github.event.pull_request.labels.*.name, 'mac')) }}\n"
        ), "{part}");
        assert!(!macos.contains("\n    needs:"), "{part}");
    }
    let desktop = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/desktop.yml"),
    )
    .unwrap();
    assert!(desktop.contains(
        "\n    if: ${{ !cancelled() && (startsWith(github.ref, 'refs/tags/') || contains(github.event.pull_request.labels.*.name, 'mac')) }}\n"
    ));
    assert!(text.contains(
        "  pull_request:\n    branches: [ \"main\" ]\n    # `labeled`: so that adding `mac` starts the run that has the Mac jobs.\n    types: [opened, synchronize, reopened, labeled]\n"
    ));
}

/// #1751: a PR takes no Mac, so what a Mac compiles is checked on Linux, in the required job.
/// #1563: one job holds every check that only reads the code, and a failure of one does not hide
/// what the others say.
#[test]
fn the_clippy_job_runs_every_code_check_whatever_failed_before() {
    let text = workflow();
    let job = job(&text, "clippy");
    // No condition on the job: a PR runs it, and main does to save the cache it restores.
    assert!(!job.contains("\n    if:") && !job.contains("needs:"));
    assert!(job.contains("\n    runs-on: ubuntu-latest\n"));
    assert!(job.contains("uses: ./.github/actions/rust-cache\n"));
    for (name, run) in [
        ("Clippy", "cargo clippy --all-targets -- -D warnings"),
        ("Clippy for the Mac target", "scripts/clippy-mac.sh"),
        ("Lint the AGENTS.md rules", "scripts/lint-agents.sh"),
    ] {
        let step = step(job, name);
        assert!(
            step.contains("      if: ${{ !cancelled()"),
            "{name}: {step}"
        );
        assert!(
            step.contains(&format!("      run: {run}")),
            "{name}: {step}"
        );
        assert!(!step.contains("continue-on-error"), "{name}");
    }
    // The lint compares with the PR's base, which needs the history.
    assert!(job.contains("fetch-depth: 0\n"));
    assert!(job.contains("AGENTS_LINT_BASE: origin/${{ github.base_ref }}\n"));
    let script = include_str!("../scripts/clippy-mac.sh");
    assert!(script.contains("cargo clippy --all-targets --target \"$target\" -- -D warnings\n"));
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
    let proved = "git diff --exit-code --stat -- . ../src/board-next.html ../src/board-csp.txt ../src/board-app/main.js ../src/board-app/tabs.js ../src/board-app/term.js ../src/board-app/rolldown-runtime.js ../src/board-font-figtree.woff2 ../src/board-font-mono.woff2 ../src/board-font-mono-cyrillic.woff2 ../src/board-next.licenses.md";
    assert!(
        workflow().contains(proved),
        "the web job changed: check --list"
    );
    for path in proved.split("../").skip(1) {
        assert!(listed.lines().any(|l| l == path.trim()), "{path}: {listed}");
    }
}

/// #1563: the merge gate reads `clippy` and `test` themselves. A skipped required job counts as
/// success, so neither may have a condition.
#[test]
fn the_required_rust_jobs_run_on_every_pr() {
    let text = workflow();
    for name in ["clippy", "test"] {
        let job = job(&text, name);
        assert!(
            !job.contains("\n    if:") && !job.contains("\n    needs:"),
            "{name}"
        );
    }
    assert!(job(&text, "clippy").contains("cargo clippy --all-targets -- -D warnings\n"));
    assert!(job(&text, "test").contains("run: scripts/ci-test.sh\n"));
    assert!(
        job(&text, "test")
            .contains("run: find target/debug -type f -executable -size +50M -delete\n"),
        "the cache keeps no linked binary"
    );
    let script =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/ci-test.sh"))
            .unwrap();
    for part in [
        "cargo test --no-fail-fast $tests >\"$log\" 2>&1 &\n",
        "first=--bins\n",
        "{ if cargo test --no-fail-fast $first 2>&1; then echo ok >\"$passed\"; fi; } |",
        "wait \"$others\" || failed=1\n",
        "exit \"$failed\"\n",
    ] {
        assert!(script.contains(part), "ci-test.sh lacks {part}");
    }
    // `--bins` and `--test '*'` are all the tests only while the crate has no other target.
    for other in ["src/lib.rs", "examples", "benches"] {
        assert!(
            !Path::new(env!("CARGO_MANIFEST_DIR")).join(other).exists(),
            "scripts/ci-test.sh does not run the tests of {other}"
        );
    }
}

/// #1563: a test that waits a minute makes its pull request red, from either run; a failure of
/// either run is red as before.
#[cfg(target_os = "linux")]
#[test]
fn a_test_that_runs_for_over_a_minute_fails_the_test_script() {
    // `cargo` says `bins` for the crate's tests and `others` for those of tests/.
    // `chmod` is what the script's `chmod` does; none keeps the machine's.
    let run_with = |event: &str, bins: &str, others: &str, chmod: Option<&str>, mode: &str| {
        let dir = tempfile::tempdir().unwrap();
        let cargo = format!(
            "#!/bin/sh\ncase \"$*\" in\n*--bins) {bins} ;;\n*\"--test \"*) {others} ;;\nesac\n"
        );
        // A child writes it: a descriptor held here would be shared by another test's fork.
        let written = Command::new("sh")
            .args([
                "-c",
                "printf %s \"$1\" >\"$2\" && chmod 755 \"$2\"",
                "sh",
                &cargo,
            ])
            .arg(dir.path().join("cargo"))
            .status()
            .unwrap();
        assert!(written.success());
        if let Some(chmod) = chmod {
            // A link to a program no test writes, so no held descriptor can refuse the exec.
            std::os::unix::fs::symlink(chmod, dir.path().join("chmod")).unwrap();
        }
        let path = std::env::var("PATH").unwrap();
        let out = Command::new("sh")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/ci-test.sh"))
            .arg(mode)
            .env("PATH", format!("{}:{path}", dir.path().display()))
            .env("GITHUB_EVENT_NAME", event)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    let run_on = |event: &str, bins: &str, others: &str| run_with(event, bins, others, None, "");
    let run = |bins: &str, others: &str| run_on("pull_request", bins, others);
    let fine = "echo 'test a::quick ... ok'";
    let slow = "echo 'test a::waits has been running for over 60 seconds'";
    assert!(run(fine, fine).0);
    // A clean-up that fails, as when a process removes a file just then, is no red run.
    let failing = run_with("pull_request", fine, fine, Some("/bin/false"), "");
    assert!(failing.0, "{}", failing.1);
    for (bins, others) in [(slow, fine), (fine, slow)] {
        let (ok, said) = run(bins, others);
        assert!(!ok, "{said}");
        assert!(
            said.contains("::error::a::waits ran for over 60 s. Find"),
            "{said}"
        );
    }
    assert!(run_on("push", slow, fine).0, "a push is not red for it");
    assert!(!run_on("push", "exit 101", fine).0);
    assert!(!run("exit 101", fine).0);
    // Killed in the middle of a line, as for want of memory.
    assert!(!run("printf 'test a::half'; exit 137", fine).0);
    assert!(!run(fine, "exit 101").0);
    // #2306: what a test leaves in its TMPDIR is red, from either run, and is named.
    let leaves = "mkdir \"$TMPDIR/left-by-a-test\"";
    for (bins, others) in [(leaves, fine), (fine, leaves)] {
        let (ok, said) = run(bins, others);
        assert!(!ok && said.contains("::error::the tests left"), "{said}");
        assert!(said.contains("left-by-a-test"), "{said}");
        // Named, and not red: a red `main` holds every merge.
        let (ok, said) = run_on("push", bins, others);
        assert!(ok && said.contains("::warning::the tests left"), "{said}");
        assert!(said.contains("left-by-a-test"), "{said}");
    }
    // Each is listed with when it changed and, 3 deep, what it holds: names and sizes.
    let deep = "mkdir -p \"$TMPDIR/a/b/c/d/e\" \"$TMPDIR/z\" && printf secret >\"$TMPDIR/a/b/f\"";
    let (_, said) = run(deep, fine);
    let listed: Vec<Vec<&str>> = said
        .lines()
        .skip_while(|l| !l.starts_with("::error::the tests left"))
        .skip(1)
        .map(|l| l.split(' ').collect())
        .collect();
    let paths: Vec<&str> = listed.iter().map(|l| l[2]).collect();
    assert_eq!(
        paths,
        ["a", "z", "a/b", "a/b/c", "a/b/c/d", "a/b/f"],
        "{said}"
    );
    assert!(
        listed
            .iter()
            .all(|l| l[0].len() == 20 && l[0].ends_with('Z')),
        "{said}"
    );
    assert_eq!(listed[5][1], "6", "{said}");
    assert!(!said.contains("secret"), "{said}");
    // A folder full of files hides no other leftover, and the list is bounded.
    let many =
        "mkdir \"$TMPDIR/a\" \"$TMPDIR/z\" && for i in $(seq 100); do : >\"$TMPDIR/a/$i\"; done";
    let (_, said) = run(many, fine);
    assert!(said.lines().any(|l| l.ends_with(" z")), "{said}");
    // A leftover's line starts with its date and time; a line of the run of tests/ with the time
    // alone, which also starts with "20" from 20:00 to 20:59.
    let dated = |l: &&str| l.split(' ').next().is_some_and(|t| t.len() == 20);
    assert_eq!(said.lines().filter(dated).count(), 40, "{said}");
    // A line of the run of tests/ says when it was written, not when it was printed.
    let two = "echo 'test a::one ... ok'; sleep 2; echo 'test a::two ... ok'";
    let (_, said) = run("sleep 3", two);
    let at = |test: &str| {
        let line = said
            .lines()
            .find(|l| l.ends_with(&format!("test {test} ... ok")));
        let time = line.and_then(|l| l.split(' ').next()).unwrap_or_default();
        assert!(time.len() == 9 && time.ends_with('Z'), "{said}");
        time.to_string()
    };
    assert_ne!(at("a::one"), at("a::two"), "{said}");
    // A process a test leaves holds no part of the script.
    let from = std::time::Instant::now();
    assert!(run(fine, "sleep 30 & echo done").0);
    assert!(from.elapsed().as_secs() < 20, "{:?}", from.elapsed());
    // What runs in `setup-e2e` is under the same checks.
    for red in ["exit 101", slow, leaves] {
        let (ok, said) = run_with("pull_request", fine, red, None, "elsewhere");
        assert!(!ok, "{said}");
    }
    assert!(run_with("pull_request", "exit 101", fine, None, "elsewhere").0);
}

/// #2916: one part writes the Mac cache, the others only read it.
#[test]
fn one_mac_part_writes_the_cache_and_the_others_restore_it() {
    let text = workflow();
    let cache = "uses: ./.github/actions/rust-cache\n";
    for part in ["mac-unit", "mac-unit-2"] {
        let restores = format!("{cache}      with:\n        of: mac-rest\n");
        assert!(job(&text, part).contains(&restores), "{part}");
    }
    assert!(job(&text, "mac-rest").contains(&format!("{cache}      timeout-minutes: 5\n")));
}

/// #1563: what a pull request built must never be what `main` restores.
#[test]
fn only_a_push_to_main_saves_the_rust_cache() {
    let (top, _) = workflow()
        .split_once("\njobs:\n")
        .map(|(t, j)| (t.to_string(), j.len()))
        .unwrap();
    assert!(
        top.contains("  CARGO_INCREMENTAL: \"1\"\n"),
        "the cache keeps them for nothing"
    );
    let action = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/actions/rust-cache/action.yml"),
    )
    .unwrap();
    // Only main saves, and only a job's own cache.
    let main = "github.event_name == 'push' && github.ref == 'refs/heads/main' && inputs.of == ''";
    let other = "github.event_name != 'push' || github.ref != 'refs/heads/main' || inputs.of != ''";
    let all: Vec<&str> = action.split("\n  - ").skip(1).collect();
    assert_eq!(all.len(), 6);
    // The job's own cargo settings come first.
    assert!(
        all[0].starts_with("if: inputs.config != ''\n"),
        "{}",
        all[0]
    );
    // The toolchain downloads beside the restore, and is waited for even when that failed.
    assert!(
        all[1].contains("rustup toolchain install || true; touch \"$RUNNER_TEMP/rustup.done\""),
        "{}",
        all[1]
    );
    assert!(
        all[5].starts_with("if: always()\n")
            && all[5].contains("while [ ! -e \"$RUNNER_TEMP/rustup.done\" ]"),
        "{}",
        all[5]
    );
    let steps = &all[2..4];
    for (step, (condition, uses)) in steps.iter().zip([
        (main, "uses: actions/cache@"),
        (other, "uses: actions/cache/restore@"),
    ]) {
        assert!(step.starts_with(&format!("if: {condition}\n")), "{step}");
        let (_, rev) = step.split_once(uses).expect(uses);
        let rev = rev.split(' ').next().unwrap();
        assert!(
            rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()),
            "{rev}"
        );
    }
    assert!(!workflow().contains("Swatinem"));
    // Main never restores over another Cargo.*: all of it would be saved beside what is built
    // anew. A pull request saves nothing, so it may.
    let fallbacks = |step: &str| {
        let (_, keys) = step.split_once("restore-keys: |\n").expect("restore-keys");
        keys.lines()
            .take_while(|l| l.starts_with("        rust2-"))
            .map(|l| {
                l.contains("hashFiles('Cargo.toml', 'Cargo.lock', inputs.config || 'Cargo.lock')")
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(fallbacks(steps[0]), [true]);
    assert_eq!(fallbacks(steps[1]), [true, false]);
}

/// #1563: a cache that grew past its limit says so, and main drops it so as not to save it again.
#[test]
fn a_rust_cache_over_its_limit_is_named_and_main_does_not_save_it_again() {
    let action = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/actions/rust-cache/action.yml"),
    )
    .unwrap();
    let step = action.split("\n  - ").nth(5).unwrap();
    assert!(step.contains("LIMIT_MB: \""), "{step}");
    let (_, run) = step.split_once("run: |\n").expect("run");
    let script: String = run
        .lines()
        .take_while(|l| l.is_empty() || l.starts_with("      "))
        .map(|l| format!("{}\n", l.trim_start()))
        .collect();
    let restored = |limit: &str, main: &str| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("target/built"), vec![1u8; 3 << 20]).unwrap();
        let out = Command::new("bash")
            .args(["-eo", "pipefail", "-c", &script])
            .current_dir(dir.path())
            .env("LIMIT_MB", limit)
            .env("MAIN", main)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let said = String::from_utf8(out.stdout).unwrap();
        (
            said.contains("::warning "),
            dir.path().join("target").exists(),
        )
    };
    assert_eq!(restored("100", "true"), (false, true));
    assert_eq!(restored("1", "true"), (true, false));
    assert_eq!(restored("1", "false"), (true, true), "a PR saves nothing");
}

/// #1563: `web` is a sum as `build` is, of the shards and the job that tests against the hub.
#[test]
fn web_passes_only_when_every_part_succeeded() {
    let text = workflow();
    let web = job(&text, "web");
    for line in [
        "    needs: [web-shard, host-install, setup-e2e]\n",
        "    if: ${{ !cancelled() }}\n",
        "        RESULTS: ${{ join(needs.*.result, ' ') }}\n",
        "        [ \"$RESULTS\" = \"success success success\" ]\n",
    ] {
        assert!(web.contains(line), "{line}");
    }
    // `publish` asks each part itself (the list above), so that it waits for no machine of `web`'s.
    let publish = job(&text, "publish");
    for part in ["web-shard", "host-install", "setup-e2e"] {
        let asked = format!("      needs.{part}.result == 'success' &&\n");
        assert!(publish.contains(&asked), "{asked}");
    }
    assert!(!publish.contains("needs.web.result"));
}

/// #1563: `setup` is proven beside the root install, not after it, and still blocks a merge
/// through `web`. It borrows the cache of `test`, so the 10 GB hold no more.
#[test]
fn setup_runs_beside_the_host_install_on_the_test_cache() {
    let text = workflow();
    let setup = job(&text, "setup-e2e");
    assert!(setup.contains("scripts/setup-e2e.sh target/debug/agent-fleet\n"));
    assert!(
        setup.contains("      with:\n        of: test\n        config: .github/cargo-test.toml\n")
    );
    assert!(setup.contains("      run: scripts/ci-test.sh elsewhere\n"));
    // Files with live tmux tests run here: tmux is installed, and missing it fails them.
    assert!(setup.contains("    - name: Install tmux\n"));
    assert!(setup.contains("        AGENT_FLEET_REQUIRE_TMUX: \"1\"\n"));
    assert!(!setup.contains("\n    needs:") && !setup.contains("\n    if:"));
    assert!(!job(&text, "host-install").contains("setup-e2e"));
}

/// The script of `publish`'s `Publish` step, run with a `gh` that answers as told. `ours` and
/// `main` are the two workflow trees, `create` how `gh release create` ends. Returns the exit
/// code and the calls that write.
fn publish_step(ours: &str, main: &str, create: i32) -> (i32, String) {
    let text = workflow();
    let (_, step) = job(&text, "publish")
        .split_once("    - name: Publish\n")
        .expect("the Publish step");
    let (_, run) = step.split_once("      run: |\n").expect("its script");
    let script: String = run
        .lines()
        .take_while(|l| l.is_empty() || l.starts_with("        "))
        .map(|l| format!("{}\n", l.get(8..).unwrap_or_default()))
        .collect();
    let gh = r#"gh() {
      case "$1 $2" in
        "api "*"ref=main") echo "$MAIN" ;;
        "api "*) echo "$OURS" ;;
        "release view") return 1 ;;
        "release create") echo "create" >&2; return "$CREATE" ;;
        *) echo "$*" >&2 ;;
      esac
    }
    "#;
    let out = Command::new("bash")
        .args(["-eo", "pipefail", "-c", &format!("{gh}{script}")])
        .env("GITHUB_SHA", "0123456789abcdef")
        .env("GITHUB_REPOSITORY", "o/r")
        .env("OURS", ours)
        .env("MAIN", main)
        .env("CREATE", create.to_string())
        .output()
        .unwrap();
    let written = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code().unwrap(), written)
}

#[test]
fn publish_asks_github_first_and_skips_only_a_refusal_of_a_commit_behind_main() {
    assert_eq!(publish_step("a", "a", 0), (0, "create\n".into()));
    // main has other workflow files: GitHub may still take the commit, and may refuse it.
    assert_eq!(publish_step("a", "b", 0), (0, "create\n".into()));
    assert_eq!(publish_step("a", "b", 1), (0, "create\n".into()));
    // Refused though the files match: a real failure.
    assert_eq!(publish_step("a", "a", 1), (1, "create\n".into()));
}

/// The cleanup of builds takes `build-*` only: a release is never deleted.
#[test]
fn the_cleanup_of_builds_never_deletes_a_release() {
    assert!(job(&workflow(), "publish").contains("select(.tagName | startswith(\"build-\"))"));
}

/// A Mac takes a release only when its commit has a `build-` tag (`update.rs`).
#[test]
fn the_cleanup_of_builds_keeps_that_of_every_released_commit() {
    let text = workflow();
    let publish = job(&text, "publish");
    for part in [
        "| .commit.sha')",
        "case \"$released\" in *\"${tag#build-}\"*) continue ;; esac",
    ] {
        assert!(publish.contains(part), "{part}");
    }
}

/// #1563: with two Mac jobs on main an older commit's build may be published last, and two
/// publishes may clean up at once. A release's `createdAt` is its commit's date, so the newest
/// commits stay whatever ended last, and a build the other one already deleted fails nothing.
#[test]
fn the_cleanup_of_builds_goes_by_the_commit_not_by_what_ended_last() {
    let text = workflow();
    let (_, step) = job(&text, "publish")
        .split_once("    - name: Keep the newest 20\n")
        .expect("the cleanup step");
    let (_, run) = step.split_once("      run: |\n").expect("its script");
    let script: String = run
        .lines()
        .take_while(|l| l.is_empty() || l.starts_with("        "))
        .map(|l| format!("{}\n", l.get(8..).unwrap_or_default()))
        .collect();
    // Commit 1 is the oldest, and its build was published last.
    let list: Vec<String> = (1..=22)
        .map(|n| {
            format!(
                r#"{{"tagName":"build-c{n:02}","createdAt":"2026-01-01T00:{n:02}:00Z","publishedAt":"2026-01-02T00:{:02}:00Z"}}"#,
                30 - n
            )
        })
        .collect();
    let gh = r#"gh() {
      case "$1 $2" in
        "api "*) ;;
        "release list") while [ "$1" != --jq ]; do shift; done; echo "$LIST" | jq -r "$2" ;;
        "release delete") echo "gone $3"; return "$DELETE" ;;
      esac
    }
    "#;
    for delete in ["0", "1"] {
        let out = Command::new("bash")
            .args(["-eo", "pipefail", "-c", &format!("{gh}{script}")])
            .env("GITHUB_REPOSITORY", "o/r")
            .env("LIST", format!("[{}]", list.join(",")))
            .env("DELETE", delete)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let said = String::from_utf8(out.stdout).unwrap();
        for tag in ["build-c02", "build-c01"] {
            assert!(said.contains(&format!("gone {tag}\n")), "{said}");
        }
        assert_eq!(said.matches("gone ").count(), 2, "{said}");
        assert_eq!(
            said.matches("::warning::").count(),
            2 * usize::from(delete == "1")
        );
    }
}

/// #1563: a closed PR's run is cancelled through its own concurrency group, never a run of main.
#[test]
fn a_closed_pr_cancels_its_run_and_runs_no_job() {
    let cancel = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/cancel-closed.yml"),
    )
    .unwrap();
    let main = workflow();
    assert!(main.starts_with("name: Rust\n"), "the group below names it");
    assert!(main.contains("group: ${{ github.workflow }}-${{ github.event.pull_request.number ||"));
    assert!(cancel.contains(
        "  group: Rust-${{ github.event.pull_request.number }}\n  cancel-in-progress: true\n"
    ));
    let (on, jobs) = cancel.split_once("\njobs:\n").expect("jobs");
    assert!(on.contains("  pull_request:\n    types: [closed]\n") && !on.contains("push:"));
    assert!(jobs.contains("\n    if: false\n"), "{jobs}");
}

/// #1563: under the step's `bash -e`, a failed toolchain download still marks itself done.
#[test]
fn a_failed_toolchain_download_is_not_waited_for() {
    let action = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/actions/rust-cache/action.yml"),
    )
    .unwrap();
    let run = action
        .lines()
        .find_map(|l| l.trim().strip_prefix("run: (rustup "))
        .expect("the download");
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new("bash")
        .args(["-eo", "pipefail", "-c"])
        .arg(format!("rustup() {{ return 1; }}\n(rustup {run}\nwait"))
        .env("RUNNER_TEMP", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(dir.path().join("rustup.done").exists(), "waited for ever");
}

/// #1488: a slow browser download made main red. The browser is cached by the Playwright version,
/// and each of two tries has a limit of its own.
#[test]
fn the_test_browser_is_cached_and_installed_in_two_bounded_tries() {
    let text = workflow();
    for name in ["web-shard", "host-install"] {
        let job = job(&text, name);
        assert!(
            job.contains("uses: ./.github/actions/playwright-cache\n"),
            "{name}"
        );
        assert!(job.contains("../scripts/playwright-install.sh\n"), "{name}");
    }
    assert!(
        !text.contains("playwright install "),
        "an unbounded install"
    );
    // WebKit takes the same tries, and stays out of the cache the shards read.
    let webkit = job(&text, "web-webkit");
    assert!(webkit.contains("run: ../scripts/playwright-install.sh --with-deps webkit\n"));
    assert!(!webkit.contains("playwright-cache"));
    let script = include_str!("../scripts/playwright-install.sh");
    assert!(script.contains("limit=${PLAYWRIGHT_TRY_SECONDS:-90}\n"));
    // A try is run again, so the script only installs: a test run until green would prove nothing.
    for line in script
        .lines()
        .filter(|l| !l.starts_with('#') && l.contains(" bun "))
    {
        assert!(line.contains("bun run --bun playwright install"), "{line}");
    }
    // Both halves, both tries and the repair fit in the step, and the step and tests in the job.
    let minutes = |from: &str| -> u64 {
        let (_, rest) = from.split_once("timeout-minutes: ").unwrap();
        rest.lines().next().unwrap().parse().unwrap()
    };
    let (_, install) = webkit.split_once("- name: Install WebKit\n").unwrap();
    let step = minutes(install);
    assert!(step * 60 >= 4 * (150 + 10) + 60, "{step}");
    assert!(minutes(webkit) >= step + 6 + 2);
}

/// The install script with a `bun` that runs `body`, where `$n` is the try. Returns the exit
/// code and the number of tries.
#[cfg(target_os = "linux")]
fn browser_install(body: &str) -> (i32, String) {
    browser_install_of(&[], body)
}

#[cfg(target_os = "linux")]
fn browser_install_of(args: &[&str], body: &str) -> (i32, String) {
    let dir =
        std::env::temp_dir().join(format!("pw-install-{}-{}", std::process::id(), body.len()));
    std::fs::create_dir_all(&dir).unwrap();
    let bun = format!(
        "#!/bin/sh\necho x >>'{0}/tries'\nn=$(wc -l <'{0}/tries')\n{body}\n",
        dir.display()
    );
    // The root's commands are written down, and only what `env` starts is run.
    let sudo = format!(
        "#!/bin/sh\necho \"$*\" >>'{0}/root'\n[ \"$1\" != env ] || exec \"$@\"\n",
        dir.display()
    );
    for (name, body) in [("bun", bun), ("sudo", sudo)] {
        // A child writes it: a descriptor held here would be shared by another test's fork.
        let written = Command::new("sh")
            .args([
                "-c",
                "printf %s \"$1\" >\"$2\" && chmod 755 \"$2\"",
                "sh",
                &body,
            ])
            .arg(dir.join(name))
            .status()
            .unwrap();
        assert!(written.success());
    }
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let status = Command::new("bash")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/playwright-install.sh"))
        .args(args)
        .env("PATH", path)
        .env("PLAYWRIGHT_TRY_SECONDS", "2")
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    let tries = std::fs::read_to_string(dir.join("tries")).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    (status.code().unwrap(), tries.lines().count().to_string())
}

#[cfg(target_os = "linux")]
#[test]
fn a_hung_or_failed_browser_download_gets_one_more_try_and_a_second_failure_is_red() {
    assert_eq!(browser_install("exit 0"), (0, "1".into()));
    assert_eq!(
        browser_install("[ $n = 2 ] || exec sleep 60"),
        (0, "2".into())
    );
    assert_eq!(browser_install("[ $n = 2 ] || exit 1"), (0, "2".into()));
    assert_eq!(browser_install("exit 7"), (1, "2".into()));
    let chromium = r#"[ "$*" = "run --bun playwright install --only-shell chromium" ]"#;
    assert_eq!(browser_install(chromium), (0, "1".into()));
    // With the system packages: they are one install, the browser another.
    let args = ["--with-deps", "webkit"];
    let webkit = r#"case "$*" in "run --bun playwright install-deps webkit"|"run --bun playwright install webkit") ;; *) exit 1 ;; esac"#;
    assert_eq!(browser_install_of(&args, webkit), (0, "2".into()));
    // The packages' first try hangs: the second starts, and the browser follows.
    let hung = "[ $n != 1 ] || exec sleep 60";
    assert_eq!(browser_install_of(&args, hung), (0, "3".into()));
    // Both fail: red, and no download.
    assert_eq!(browser_install_of(&args, "exit 3"), (1, "2".into()));
    // #1859: `apt-get` runs as root, out of the try's reach, and holds a lock the next try needs.
    // The first try leaves such a child; the second passes only once it is gone.
    let left = r#"d=${0%/*}; [ $n = 2 ] && { test -e "$d/done"; exit; }
setsid sh -c "sleep 4; : >'$d/done'" & exec sleep 60"#;
    assert_eq!(browser_install(left), (0, "2".into()));
}

/// #1563: only the newest 2 Rust caches of each job stay, so that the 10 GB do not fill and drop
/// the Mac's. Deleting never fails main, and nothing waits for it.
#[test]
fn superseded_rust_caches_are_deleted_and_main_never_waits_or_fails_for_it() {
    let text = workflow();
    let prune = job(&text, "prune-caches");
    assert!(prune.contains("    continue-on-error: true\n"));
    assert!(prune.contains("github.ref == 'refs/heads/main'"));
    assert!(!prune.contains("uses:"), "it runs nothing but its own step");
    for name in ["publish", "web"] {
        assert!(!job(&text, name).contains("prune"), "{name} waits for it");
    }
    let (_, run) = prune.split_once("      run: |\n").expect("run");
    let script: String = run
        .lines()
        .take_while(|l| l.starts_with("        "))
        .map(|l| format!("{}\n", &l[8..]))
        .collect();
    let ran = |gh: &str| {
        let out = Command::new("bash")
            .args([
                "-eo",
                "pipefail",
                "-c",
                &format!("gh() {{ {gh}\n}}\n{script}"),
            ])
            .env("GITHUB_REPOSITORY", "o/r")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    // Newest first: of the old prefix and the new, of two jobs whose names begin alike.
    let list = "1 rust2-clippy-Linux-X64-a1-b2-c3\n\
                2 rust2-clippy-mac-Linux-X64-a1-b2-c3\n\
                3 rust2-clippy-Linux-X64-a1-b2-c4\n\
                4 rust-clippy-Linux-X64-a1-b2-c5\n\
                5 node-modules-Linux-X64-a1\n\
                6 node-modules-Linux-X64-a2\n\
                7 node-modules-Linux-X64-a3\n\
                8 rust2-clippy-mac-Linux-X64-a1-b9-c4\n\
                9 rust-clippy-mac-Linux-X64-a1-b2-c5";
    let gh = format!(
        "case \"$*\" in *DELETE*) echo \"gone ${{4##*/}}\";; *) printf '%s\\n' '{list}';; esac"
    );
    assert_eq!(ran(&gh), "gone 4\ngone 9\n");
    assert!(ran("return 1").contains("::warning::"), "no list");
    let refused = format!("case \"$*\" in *DELETE*) return 1;; *) printf '%s\\n' '{list}';; esac");
    assert_eq!(ran(&refused).matches("::warning::").count(), 2);
}

/// #1989: one pinned Bun, in `web/package.json`; every job that installs Bun reads it there.
#[test]
fn every_job_takes_buns_version_from_the_web_package() {
    assert!(include_str!("../web/package.json").contains("\"packageManager\": \"bun@"));
    // `bunx` would fetch a tool that is not installed, unpinned, and run it where a build should
    // fail.
    assert!(!include_str!("../web/package.json").contains("bunx"));
    for text in [
        workflow(),
        include_str!("../.github/workflows/desktop.yml").into(),
    ] {
        let steps = text.matches("uses: oven-sh/setup-bun@").count();
        assert!(steps > 0);
        assert_eq!(
            text.matches("bun-version-file: web/package.json\n").count(),
            steps
        );
        assert!(!text.contains("bun-version:"));
    }
}

/// #1989: the built files are built by the pinned Bun only; a machine with another, or with
/// none, is told in one line what to install. `--list` needs no Bun.
#[cfg(unix)]
#[test]
fn the_rebuild_script_builds_with_the_pinned_bun_only() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join(".agent-fleet/rebuild.sh");
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("web")).unwrap();
    std::fs::write(
        dir.path().join("web/package.json"),
        "{\n  \"packageManager\": \"bun@1.2.3\"\n}\n",
    )
    .unwrap();
    // Only what the script runs, so that the machine's own Bun is not found.
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let sed = ["/usr/bin/sed", "/bin/sed"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .expect("sed");
    std::os::unix::fs::symlink(sed, bin.join("sed")).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("/bin/sh")
            .arg(&script)
            .args(args)
            .env("PATH", &bin)
            .env("HOME", dir.path())
            .env_remove("BUN_INSTALL")
            .current_dir(dir.path())
            .output()
            .unwrap();
        (out.status.success(), String::from_utf8(out.stderr).unwrap())
    };
    let installed = dir.path().join(".bun/bin");
    std::fs::create_dir_all(&installed).unwrap();
    let line = |found: &str, there: &str| {
        format!(
            "rebuild.sh needs Bun 1.2.3, found {found} on PATH and {there} in {}; install it: \
             curl -fsSL https://bun.sh/install | bash -s bun-v1.2.3\n",
            installed.display()
        )
    };
    assert_eq!(run(&["--list"]), (true, String::new()));
    assert_eq!(run(&[]), (false, line("none", "none")));
    // A stand-in that passes only when a `bun` the build calls by name is itself.
    // A child writes it: a descriptor held here would be shared by another test's fork.
    let fake = |at: &Path, version: &str| {
        let body = format!(
            "#!/bin/sh\ncase $1 in --version) echo {version} ;; \
             install) [ \"$(command -v bun)\" -ef \"$0\" ] ;; esac\n"
        );
        let wrote = Command::new("sh")
            .args([
                "-c",
                "printf %s \"$1\" >\"$2\" && chmod 755 \"$2\"",
                "sh",
                &body,
            ])
            .arg(at.join("bun"))
            .status()
            .unwrap();
        assert!(wrote.success());
    };
    fake(&bin, "1.0.0");
    assert_eq!(run(&[]), (false, line("1.0.0", "none")));
    fake(&installed, "1.1.0");
    assert_eq!(run(&[]), (false, line("1.0.0", "1.1.0")));
    // The pinned one is taken wherever it is, before another on the PATH.
    fake(&installed, "1.2.3");
    assert_eq!(run(&[]), (true, String::new()));
    std::fs::remove_file(bin.join("bun")).unwrap();
    assert_eq!(run(&[]), (true, String::new()));
    fake(&bin, "1.2.3");
    fake(&installed, "1.0.0");
    assert_eq!(run(&[]), (true, String::new()));
}

/// What `scripts/web-shard-skip.sh` says of a pull request whose merge commit adds `change`
/// (path, new content; `None` removes it) to its base: whether it skips, and what it printed.
fn web_skip(event: &str, change: &[(&str, Option<&str>)]) -> (bool, String) {
    let dir = merged(change);
    web_skip_in(&dir.path().join("repo"), event)
}

/// `repo` in the returned directory: a merge commit that adds `change` to its base.
fn merged(change: &[(&str, Option<&str>)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
            .arg(&repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    let write = |path: &str, content: &str| {
        let file = repo.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    };
    git(&["init", "-q", "-b", "main"]);
    write("web/src/a.ts", "export const a = 1;\n");
    write("src/hub.rs", "// hub\n");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    git(&["checkout", "-qb", "change"]);
    for (path, content) in change {
        match content {
            Some(content) => write(path, content),
            None => std::fs::remove_file(repo.join(path)).unwrap(),
        }
    }
    git(&["add", "-A"]);
    git(&["commit", "-qm", "change", "--allow-empty"]);
    git(&["checkout", "-q", "main"]);
    git(&["merge", "-q", "--no-ff", "-m", "merge", "change"]);
    dir
}

fn web_skip_in(at: &Path, event: &str) -> (bool, String) {
    let output = at.parent().unwrap().join("output");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/web-shard-skip.sh");
    let out = Command::new("sh")
        .arg(script)
        .current_dir(at)
        .env("GITHUB_EVENT_NAME", event)
        .env("GITHUB_OUTPUT", &output)
        .env("GIT_CEILING_DIRECTORIES", at.parent().unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let said = String::from_utf8(out.stdout).unwrap();
    let skip = std::fs::read_to_string(&output).unwrap_or_default() == "skip=true\n";
    (skip, said)
}

#[test]
fn the_web_shards_skip_only_a_change_of_files_they_are_known_not_to_read() {
    let unread = [
        ("src/hub.rs", Some("// other\n")),
        ("src/cli/new.rs", Some("x")),
        ("tests/x.rs", Some("x")),
        ("docs/GUIDE.md", Some("x")),
        ("Cargo.lock", Some("x")),
        ("README.md", Some("x")),
    ];
    let (skip, said) = web_skip("pull_request", &unread);
    assert!(skip && said.contains("skipped"), "{said}");
    for path in [
        "web/src/a.ts",
        "web/new",
        "src/board-next.html",
        "src/board-app/main.js",
        "src/board-font-mono.woff2",
        "src/board-next.licenses.md",
        "src/board-csp.txt",
        ".github/workflows/rust.yml",
        "scripts/web-shard-skip.sh",
        ".gitattributes",
        "package.json",
        "newdir/README.md",
        "src/two\nlines",
    ] {
        // One file they read, or do not know of, among ones they do not.
        let mut change = unread.to_vec();
        change.push((path, Some("x")));
        let (skip, said) = web_skip("pull_request", &change);
        assert!(!skip, "{path:?}: {said}");
    }
    // A file moved out of web/ is still a change of web/.
    let moved = [
        ("web/src/a.ts", None),
        ("src/a.ts", Some("export const a = 1;\n")),
    ];
    let (skip, said) = web_skip("pull_request", &moved);
    assert!(!skip && said.contains("web/src/a.ts"), "{said}");
}

#[test]
fn the_web_shards_run_when_the_change_cannot_be_read() {
    let change = [("tests/x.rs", Some("x"))];
    for event in ["push", "workflow_dispatch", ""] {
        let (skip, said) = web_skip(event, &change);
        assert!(!skip && said.contains("not a pull request"), "{said}");
    }
    let (skip, said) = web_skip("pull_request", &[]);
    assert!(!skip && said.contains("no changed file"), "{said}");
    // Not a repository at all, and a commit with one parent.
    let dir = tempfile::tempdir().unwrap();
    let bare = dir.path().join("nothing");
    std::fs::create_dir(&bare).unwrap();
    let (skip, said) = web_skip_in(&bare, "pull_request");
    assert!(!skip && said.contains("not a merge commit"), "{said}");
}

/// Every step of a shard after the question leaves itself out on a skip, and the checkout holds
/// each file the script calls read.
#[test]
fn a_skipping_shard_runs_no_later_step_and_checks_out_what_the_script_calls_read() {
    let text = workflow();
    let shards = job(&text, "web-shard");
    let (before, after) = shards
        .split_once("run: ../scripts/web-shard-skip.sh\n")
        .expect("the question");
    for step in after
        .split("\n    - ")
        .filter(|s| s.contains("timeout-minutes"))
    {
        assert!(
            step.contains("steps.change.outputs.skip != 'true'"),
            "{step}"
        );
    }
    let script = include_str!("../scripts/web-shard-skip.sh");
    let (_, read) = script
        .split_once("shards' sparse checkout has the same.\n")
        .expect("the list");
    let (read, _) = read.split_once(')').expect("its end");
    for file in read.split('|').map(str::trim) {
        assert!(before.contains(&format!("          /{file}\n")), "{file}");
    }
}

/// #1563: the dependencies are optimised for the `test` job, by a config its cache is keyed on, and
/// for the job that restores that cache.
#[test]
fn only_the_jobs_of_the_test_cache_optimise_the_dependencies() {
    let text = workflow();
    assert!(job(&text, "test").contains(
        "uses: ./.github/actions/rust-cache\n      with:\n        config: .github/cargo-test.toml\n"
    ));
    assert_eq!(text.matches("config: .github/").count(), 2);
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let config = std::fs::read_to_string(root.join(".github/cargo-test.toml")).unwrap();
    assert!(config.contains("[profile.dev.package.\"*\"]\nopt-level = 2\n"));
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(!manifest.contains("opt-level"), "not for every build");
}

const DESKTOP_JOBS: [&str; 3] = ["linux", "bundle-linux", "bundle-windows"];

/// What `scripts/desktop-skip.sh <job>` says of a change: whether it skips, and the line it
/// wrote to the run's summary.
fn desktop_skip(job: &str, event: &str, paths: &[&str]) -> (bool, String) {
    let change: Vec<(&str, Option<&str>)> = paths.iter().map(|p| (*p, Some("x\n"))).collect();
    let dir = merged(&change);
    let (output, summary) = (dir.path().join("output"), dir.path().join("summary"));
    let out = Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/desktop-skip.sh"))
        .arg(job)
        .current_dir(dir.path().join("repo"))
        .env("GITHUB_EVENT_NAME", event)
        .env("GITHUB_OUTPUT", &output)
        .env("GITHUB_STEP_SUMMARY", &summary)
        .env("GIT_CEILING_DIRECTORIES", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let skip = std::fs::read_to_string(&output).unwrap_or_default() == "skip=true\n";
    (skip, std::fs::read_to_string(&summary).unwrap_or_default())
}

/// The jobs of `DESKTOP_JOBS` that do not skip a pull request changing `path` alone.
fn desktop_jobs_for(path: &str) -> Vec<&'static str> {
    DESKTOP_JOBS
        .into_iter()
        .filter(|job| !desktop_skip(job, "pull_request", &[path]).0)
        .collect()
}

#[test]
fn a_desktop_job_runs_only_for_what_it_reads_or_does_not_know() {
    let all = DESKTOP_JOBS.to_vec();
    for (path, jobs) in [
        ("desktop/src/main.rs", all.clone()),
        ("desktop/Cargo.lock", all.clone()),
        ("rust-toolchain.toml", all.clone()),
        (".github/workflows/desktop.yml", all.clone()),
        ("scripts/desktop-skip.sh", all.clone()),
        ("scripts/apt-install.sh", vec!["linux", "bundle-linux"]),
        ("newdir/file", all.clone()),
        (".cargo/config.toml", all.clone()),
        (".gitattributes", all.clone()),
        ("web/index.html", vec!["linux"]),
        ("src/board-next.html", vec!["linux"]),
        ("Cargo.toml", vec!["linux", "bundle-linux"]),
        ("Cargo.lock", vec!["bundle-linux"]),
        ("build.rs", vec!["bundle-linux"]),
        ("src/version.rs", vec!["bundle-linux"]),
        ("web/package.json", vec!["bundle-linux", "bundle-windows"]),
        ("src/hub/phones.rs", vec![]),
        ("web/src/a.tsx", vec![]),
        ("desktop/README.md", vec![]),
        ("README.md", vec![]),
        ("scripts/sign/macos.sh", vec![]),
        (".github/workflows/rust.yml", vec![]),
        (".agent-fleet/rebuild.sh", vec![]),
    ] {
        assert_eq!(desktop_jobs_for(path), jobs, "{path}");
    }
    let (skip, said) = desktop_skip(
        "bundle-windows",
        "pull_request",
        &["src/hub.rs", "docs/x.md"],
    );
    assert!(skip, "{said}");
    assert_eq!(said.lines().count(), 1, "{said}");
    assert!(
        said.contains("skipped") && said.contains("docs/x.md"),
        "{said}"
    );
}

/// #1563: a push to `main` and a release's `workflow_dispatch` on its tag build everything.
#[test]
fn a_desktop_job_skips_nothing_but_a_pull_request() {
    for event in ["push", "workflow_dispatch", ""] {
        for job in DESKTOP_JOBS {
            let (skip, said) = desktop_skip(job, event, &["docs/x.md"]);
            assert!(!skip && said.contains("not a pull request"), "{said}");
        }
    }
    let (skip, said) = desktop_skip("bundle-macos", "pull_request", &["docs/x.md"]);
    assert!(!skip && said.contains("not a job"), "{said}");
}

/// Each rule against what its job reads: a file the app's code includes starts its tests, and
/// one `build.rs` takes by path starts the build of the carried agent-fleet.
#[test]
fn a_desktop_rule_names_every_file_its_job_reads_outside_desktop() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut included = Vec::new();
    for entry in std::fs::read_dir(root.join("desktop/src")).unwrap() {
        let code = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        for part in code.split("include_str!(\"../../").skip(1) {
            included.push(part.split_once('"').unwrap().0.to_string());
        }
    }
    assert!(!included.is_empty());
    for path in &included {
        assert!(desktop_jobs_for(path).contains(&"linux"), "{path}");
    }
    let build = std::fs::read_to_string(root.join("build.rs")).unwrap();
    for part in build.split("#[path = \"").skip(1) {
        let path = part.split_once('"').unwrap().0;
        assert!(desktop_jobs_for(path).contains(&"bundle-linux"), "{path}");
    }
}

/// A skipping job runs no later step and still reports; the Mac bundle, which a label asks for,
/// never asks; the board's page starts the workflow on a pull request alone.
#[test]
fn the_desktop_jobs_ask_before_they_work_and_the_mac_bundle_does_not() {
    let text = include_str!("../.github/workflows/desktop.yml");
    for name in DESKTOP_JOBS {
        let job = job(text, name);
        assert!(job.contains("\n        fetch-depth: 2\n"), "{name}");
        assert!(
            !job.contains("\n    if:"),
            "{name}: the job itself is not skipped"
        );
        let (_, after) = job
            .split_once(&format!("run: ../scripts/desktop-skip.sh {name}\n"))
            .expect("the question");
        for step in after
            .split("\n    - ")
            .filter(|s| s.contains("timeout-minutes"))
        {
            assert!(
                step.contains("steps.change.outputs.skip != 'true'"),
                "{name}: {step}"
            );
        }
    }
    assert!(!job(text, "bundle-macos").contains("desktop-skip"));
    let (push, pull) = text.split_once("\n  pull_request:\n").unwrap();
    let pull = pull.split_once("\n  workflow_dispatch:").unwrap().0;
    assert!(!push.contains("- 'src/board-next.html'"));
    for line in push.lines().filter(|l| l.starts_with("      - '")) {
        assert!(pull.contains(line), "{line}");
    }
    assert!(pull.contains("- 'src/board-next.html'"));
}

/// #1563: `tail` can end with the run beside gone and the last lines of its log unread. What the
/// stamped log lacks is printed from the log: every line once, in order.
#[cfg(target_os = "linux")]
#[test]
fn the_printed_log_of_the_run_beside_lacks_no_line() {
    // `stamping` is the fake of one program the stamping uses; `others` is the run of tests/.
    let run = |stamping: (&str, &str), others: &str| {
        let dir = tempfile::tempdir().unwrap();
        let cargo = format!("#!/bin/sh\ncase \"$*\" in\n*\"--test \"*) {others} ;;\nesac\n");
        for (name, body) in [("cargo", cargo.as_str()), stamping] {
            // A child writes it: a descriptor held here would be shared by another test's fork.
            let written = Command::new("sh")
                .args([
                    "-c",
                    "printf %s \"$1\" >\"$2\" && chmod 755 \"$2\"",
                    "sh",
                    body,
                ])
                .arg(dir.path().join(name))
                .status()
                .unwrap();
            assert!(written.success());
        }
        let path = std::env::var("PATH").unwrap();
        let out = Command::new("sh")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/ci-test.sh"))
            .env("PATH", format!("{}:{path}", dir.path().display()))
            .env("GITHUB_EVENT_NAME", "pull_request")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let (_, beside) = said
            .split_once("--- the tests of tests/ ---\n")
            .expect(&said);
        let lines: Vec<String> = beside.lines().map(String::from).collect();
        (out.status.success(), lines)
    };
    let written = [
        "test a::one ... ok",
        "test a::two has been running for over 60 seconds",
        "test a::two ... FAILED",
    ];
    // The last line has no newline, as of a run killed in the middle of it.
    let others = format!(
        "printf '%s\\n%s\\n%s' '{}' '{}' '{}'; exit 101",
        written[0], written[1], written[2]
    );
    // Ends early, after the first `bytes` of the log: a line and, the second time, part of one.
    for bytes in [written[0].len() + 1, written[0].len() + 8] {
        let tail = format!(
            "#!/bin/sh\nfor f; do :; done\n\
             until [ $(wc -c <\"$f\") -ge {bytes} ]; do sleep 0.02; done\n\
             exec head -c {bytes} \"$f\"\n"
        );
        let (ok, lines) = run(("tail", &tail), &others);
        assert!(!ok, "{lines:?}");
        for (line, expected) in lines.iter().zip(written) {
            let (time, text) = line.split_once(' ').expect(line);
            assert!(time.len() == 9 && time.ends_with('Z'), "{lines:?}");
            assert_eq!(text, expected, "{lines:?}");
        }
        assert!(
            lines[written.len()].starts_with("::error::a::two ran for over 60 s."),
            "{lines:?}"
        );
    }
    // The stamping fails altogether: the log as it is.
    let (ok, lines) = run(
        ("perl", "#!/bin/sh\nexit 1\n"),
        "printf 'test a::one ... ok\\n'",
    );
    assert!(ok, "{lines:?}");
    assert_eq!(lines, [written[0]]);
}

/// #1563: `ci-test.sh` and `ci-test.sh elsewhere` run each file of tests/ once between them.
#[test]
fn no_file_of_tests_falls_out_of_both_jobs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut all: Vec<String> = std::fs::read_dir(root.join("tests"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter_map(|p| {
            // The script reads the files alone: a folder with a main.rs would be missed.
            assert!(!p.join("main.rs").exists(), "{p:?}");
            (p.extension()? == "rs").then(|| p.file_stem().unwrap().to_str().unwrap().into())
        })
        .collect();
    all.sort();
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(
        !manifest.contains("[[test]]"),
        "a test the script does not see"
    );
    let ran = |arg: &str| {
        let dir = tempfile::tempdir().unwrap();
        let out = Command::new("sh")
            .args([
                "-c",
                "cargo() { echo \"$*\" >>\"$CALLS\"; }; . scripts/ci-test.sh",
                "sh",
            ])
            .arg(arg)
            .env("CALLS", dir.path().join("calls"))
            .current_dir(root)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        std::fs::read_to_string(dir.path().join("calls"))
            .unwrap()
            .lines()
            .flat_map(|l| {
                l.split(" --test ")
                    .skip(1)
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    let (here, elsewhere) = (ran(""), ran("elsewhere"));
    assert!(!elsewhere.is_empty());
    let mut both = [here, elsewhere].concat();
    both.sort();
    assert_eq!(both, all);
}

fn phone_workflow() -> String {
    include_str!("../.github/workflows/mobile.yml").to_string()
}

/// #1563: no PR waits for a Mac. A PR runs `ios` only with the label `mac`. A label starts no run:
/// its other jobs would be skipped on the same head, and the merge queue takes of each name the
/// newest check and counts a skipped one as passed.
#[test]
fn a_pull_request_runs_ios_only_with_the_label_mac_and_a_label_starts_no_run() {
    let text = phone_workflow();
    assert!(!text.contains("\n    types:") && !text.contains("github.event.action"));
    let (_, ios) = text.split_once("\n  ios:\n").expect("ios");
    assert!(ios.contains(
        "      (github.event_name != 'pull_request' || contains(github.event.pull_request.labels.*.name, 'mac'))\n"
    ));
}

/// On `main` one `ios` runs and one waits.
#[test]
fn main_has_one_group_for_ios_and_never_ends_a_running_one() {
    let text = phone_workflow();
    let (_, ios) = text.split_once("\n  ios:\n").expect("ios");
    assert!(ios.contains(
        "      group: mobile-ios-${{ github.event.pull_request.number || github.event_name == 'push' && github.ref || github.sha }}\n      \
         cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n"
    ));
}

/// A slow mirror: the download of a job's system packages gets three tries, each with its own
/// limit, apart from the install.
#[cfg(target_os = "linux")]
#[test]
fn system_packages_download_in_three_bounded_tries_and_then_install() {
    let ran = |body: &str| {
        let dir = tempfile::tempdir().unwrap();
        // Root's commands: the edit of the mirrors is left out, the rest runs as the test.
        let sudo = "#!/bin/sh\n[ \"$1\" = sed ] || exec \"$@\"\n";
        let apt = format!(
            "#!/bin/sh\nd='{}'\necho \"$*\" >>\"$d/ran\"\ncase $* in *--download-only*) \
             echo x >>\"$d/tries\"; n=$(wc -l <\"$d/tries\"); {body} ;; esac\n",
            dir.path().display()
        );
        for (name, body) in [("sudo", sudo), ("apt-get", apt.as_str())] {
            // A child writes it: a descriptor held here would be shared by another test's fork.
            let written = Command::new("sh")
                .args([
                    "-c",
                    "printf %s \"$1\" >\"$2\" && chmod 755 \"$2\"",
                    "sh",
                    body,
                ])
                .arg(dir.path().join(name))
                .status()
                .unwrap();
            assert!(written.success());
        }
        let path = std::env::var("PATH").unwrap();
        let status = Command::new("bash")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/apt-install.sh"))
            .arg("libx-dev")
            .env("PATH", format!("{}:{path}", dir.path().display()))
            .env("APT_TRY_SECONDS", "2")
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        let ran = std::fs::read_to_string(dir.path().join("ran")).unwrap();
        let tries = ran
            .lines()
            .filter(|l| l.contains("--download-only"))
            .count();
        let installed = ran
            .lines()
            .any(|l| l == "install -y --no-install-recommends libx-dev");
        (status.code().unwrap(), tries, installed)
    };
    assert_eq!(ran("exit 0"), (0, 1, true));
    // The first two hang or fail: the third downloads.
    assert_eq!(
        ran("[ $n != 1 ] || exec sleep 60; [ $n = 3 ]"),
        (0, 3, true)
    );
    // All three fail: red, and nothing is installed.
    assert_eq!(ran("exit 100"), (1, 3, false));
    for (text, steps) in [
        (include_str!("../.github/workflows/mobile.yml"), 1),
        (include_str!("../.github/workflows/desktop.yml"), 2),
    ] {
        assert_eq!(text.matches("/apt-install.sh libwebkit2gtk").count(), steps);
        assert!(!text.contains("apt-get"), "a download with no second try");
    }
}

/// A run of `homebrew.yml` that only checks a release starts from any branch, with that branch's
/// files: it must not come near the tap's key.
#[test]
fn a_run_that_only_checks_a_release_never_reaches_the_taps_key() {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/homebrew.yml"),
    )
    .unwrap();
    let key = job(&text, "homebrew");
    assert!(
        key.contains("\n    if: startsWith(github.ref, 'refs/tags/') && !inputs.version\n"),
        "{key}"
    );
    // What only that job may hold, held nowhere else.
    let rest = text.replace(key, "");
    for secret in ["secrets.", "environment:", "secrets: inherit"] {
        assert!(!rest.contains(secret), "{secret} outside the homebrew job");
    }
    for name in [
        "homebrew-proof",
        "homebrew-proof-mac",
        "homebrew-proof-mac-again",
    ] {
        let proof = job(&text, name);
        assert!(
            proof.contains("(inputs.version || (needs.homebrew.result == 'success'"),
            "{proof}"
        );
        assert!(
            proof.contains("VERSION: ${{ inputs.version || github.ref_name }}"),
            "{proof}"
        );
        // It is checked before anything uses it.
        let check = proof
            .find("[[ $VERSION =~ ^[0-9]+\\.[0-9]+\\.[0-9]+$ ]]")
            .unwrap();
        assert!(check < proof.find("brew install").unwrap(), "{proof}");
    }
    // What was typed reaches a shell through the environment alone.
    assert_eq!(text.matches("inputs.version").count(), 7, "{text}");
}
